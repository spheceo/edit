//! What the agent checks its finished work with, so nobody has to sweep frames or play the edit for it (#230, #235,
//! #236, #237):
//!
//! `find_leftover_text` reads the footage as the timeline shows it (the cleaned copies, unless told which), every half
//! second and every frame around the edges of what a clean removed, where a pop-up flashes for a frame or two. It says
//! what's still readable, where, and how each thing the clean looked for came out: gone, or still there and when.
//!
//! `check_sound` mixes a stretch as the export does and says how loud it is moment by moment, where it's silent, and
//! for each clip whether it's heard over the rest. Given a finished file (the review's, or an export) it finds that
//! clip's sound in the file's own, so a sound that's on the timeline and missing from the file is told. `words` hears
//! the stretch, which is how a mute is checked.
//!
//! Both read a stretch at a time, off the async workers, with the turn's slot lent meanwhile.

use crate::fields::Fields as _;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use edit_core::{ClipContent, MediaKind, Project};
use edit_engine::find_sound::{find, Placed};
use edit_engine::mix::{self, RATE};
use edit_engine::screen_text::{self, Seen};

use super::common::{blocking, fixed};
use crate::checks::onscreen::{is_of, showings, CLEAN_EDGE as EDGE};
use crate::clean::Looked;
use crate::clean_view::{covers_of, pieces_of, seen_rect, Rect};
use crate::mcp::path_guard::{self, Want};
use crate::mcp::registry::{text, Answer, ToolCall};
use crate::{App, ResultMessage};

// ---------------------------------------------------------------------------
// Text left on screen

/// Seconds between the frames read through a stretch.
const EVERY: f64 = 0.5;
/// Frames read in one call: a minute or two of reading.
const MOST_FRAMES: usize = 1500;
/// Text there this long (s) in one place is probably the scene's or the camera's.
const LONG: f64 = 20.0;

/// A stretch of footage on screen, to read.
struct Stretch {
    media: String,
    path: PathBuf,
    size: (u32, u32),
    fps: f64,
    from: f64,
    to: f64,
    /// The timeline second `from` plays at, and the clip's speed.
    at: f64,
    speed: f64,
    view: Rect,
    looked: Arc<Vec<Looked>>,
}

impl Stretch {
    fn on_timeline(&self, source: f64) -> f64 {
        self.at + (source - self.from) / self.speed.max(0.01)
    }

    /// The seconds to read: a grid, its first and last frames, and every frame round the edges of what was removed.
    fn times(&self) -> Vec<f64> {
        let last = (self.to - 0.5 / self.fps).max(self.from);
        let mut frames: Vec<i64> = Vec::new();
        #[allow(clippy::cast_possible_truncation)]
        let frame = |time: f64| (time * self.fps + 0.001).floor() as i64;
        let mut at = self.from;
        while at < last {
            frames.push(frame(at));
            at += EVERY;
        }
        frames.push(frame(last));
        for edge in self.looked.iter().flat_map(|one| [one.from, one.to]) {
            let (from, to) = ((edge - EDGE).max(self.from), (edge + EDGE).min(last));
            if from <= to {
                frames.extend(frame(from)..=frame(to));
            }
        }
        frames.sort_unstable();
        frames.dedup();
        // A quarter into each frame, so a time on its edge can't land on its neighbour.
        #[allow(clippy::cast_precision_loss)]
        frames
            .into_iter()
            .map(|frame| (frame as f64 + 0.25) / self.fps)
            .collect()
    }
}

/// The stretches of the project's footage on screen in [from, to) (timeline seconds): the cleaned copies, or `wanted`
/// (an original's id takes its cleaned copies too).
fn stretches(
    app: &App,
    id: &str,
    project: &Project,
    wanted: Option<&str>,
    (from, to): (f64, f64),
) -> Vec<Stretch> {
    let covers = covers_of(project);
    let fps = project.fps();
    let mut looked: std::collections::HashMap<String, Arc<Vec<Looked>>> = Default::default();
    let mut out = Vec::new();
    for clip in &project.clips {
        let ClipContent::Video { media, speed, .. } = &clip.content else {
            continue;
        };
        let Some(media) = project.media(media) else {
            continue;
        };
        let picked = match wanted {
            Some(wanted) => media.id == wanted || media.cleaned_from.as_deref() == Some(wanted),
            None => media.cleaned_from.is_some(),
        };
        if !picked || media.kind != MediaKind::Video || *speed <= 0.0 {
            continue;
        }
        let known = looked.entry(media.id.clone()).or_insert_with(|| {
            let original = media
                .cleaned_from
                .as_deref()
                .and_then(|original| project.media(original))
                .unwrap_or(media);
            Arc::new(crate::clean::looked_for(app, id, original))
        });
        for piece in pieces_of(project, clip, &covers, fps) {
            // The part of it in the stretch asked for.
            let at = piece.at / fps;
            let begin = piece.from + (from - at).max(0.0) * speed;
            let end = piece.to.min(piece.from + (to - at) * speed);
            if end <= begin {
                continue;
            }
            out.push(Stretch {
                media: media.id.clone(),
                path: PathBuf::from(&media.path),
                size: (media.width, media.height),
                fps: if media.fps > 0.0 { media.fps } else { fps },
                from: begin,
                to: end,
                at: at + (begin - piece.from) / speed,
                speed: *speed,
                view: seen_rect(project, clip, Some(media)),
                looked: Arc::clone(known),
            });
        }
    }
    out.sort_by(|a, b| a.at.total_cmp(&b.at));
    out
}

/// "0:41.20–0:41.90 on the timeline (212.40–213.10 s of m3)".
fn place(stretch: &Stretch, from: f64, to: f64) -> String {
    format!(
        "{}–{} s on the timeline ({}–{} s of {})",
        fixed(stretch.on_timeline(from), 2),
        fixed(stretch.on_timeline(to), 2),
        fixed(from, 2),
        fixed(to, 2),
        stretch.media
    )
}

fn percents(area: Rect) -> String {
    let [a, b, c, d] = area.map(|side| fixed(side, 3));
    format!("[{a}, {b}, {c}, {d}]")
}

pub async fn find_leftover_text(call: ToolCall) -> Answer {
    let project = call.live().await?.project;
    let from = call.number_or_zero("start").max(0.0);
    #[allow(clippy::cast_precision_loss)]
    let whole = project.duration() as f64 / project.fps();
    let to = call.number("end").unwrap_or(whole).min(whole);
    crate::reject_if(to <= from, "end has to be after start, inside the edit")?;
    let wanted = call.owned_string("media_id");
    if let Some(wanted) = &wanted {
        if project.media(wanted).is_none() {
            return Err(format!("no media {wanted}").into());
        }
    }
    let (app, id) = (Arc::clone(&call.app), call.project.clone());
    let reading = blocking(move || {
        let project = crate::cloud_media::for_export_checked(&app, &project)?;
        let found = stretches(&app, &id, &project, wanted.as_deref(), (from, to));
        if found.is_empty() {
            return Err(match wanted {
                Some(wanted) => format!("{wanted} isn't on screen in that stretch"),
                None => "no cleaned footage is on screen in that stretch: name the media_id to read footage as it is".to_owned(),
            });
        }
        report_text(&found)
    });
    let said = crate::agent::while_waiting(&call.app, &call.project, reading).await?;
    Ok(text(said))
}

fn report_text(found: &[Stretch]) -> Result<String, String> {
    let mut left = MOST_FRAMES;
    let (mut frames, mut carry_on) = (0, None);
    let (mut there, mut scene): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    // Each thing the clean looked for (by footage and place in its list): whether it's still seen.
    let mut results: std::collections::BTreeMap<(String, usize), Vec<String>> = Default::default();
    for stretch in found {
        let mut times = stretch.times();
        if times.len() > left {
            carry_on = Some(
                times
                    .get(left)
                    .map_or(stretch.at, |time| stretch.on_timeline(*time)),
            );
            times.truncate(left);
        }
        left -= times.len();
        frames += times.len();
        let Some(last) = times.last().copied() else {
            break;
        };
        let reads = screen_text::read_at(
            &stretch.path,
            stretch.size,
            stretch.fps,
            [0.0, 0.0, 1.0, 1.0],
            &times,
        )
        .map_err(|error| format!("{}'s frames couldn't be read: {error}", stretch.media))?;
        let reads: Vec<(f64, Vec<Seen>)> = times.into_iter().zip(reads).collect();
        for (index, one) in stretch.looked.iter().enumerate() {
            if one.from < last && one.to > stretch.from {
                results.entry((stretch.media.clone(), index)).or_default();
            }
        }
        for shown in showings(
            reads.iter().map(|(time, lines)| (*time, lines.as_slice())),
            stretch.view,
        ) {
            let where_ = place(stretch, shown.from, shown.to);
            let line = format!(
                "\"{}\" at {} {where_}, {} read{}",
                shown.text,
                percents(shown.area),
                shown.reads,
                if shown.reads == 1 { "" } else { "s" }
            );
            if let Some(index) = is_of(&shown, &stretch.looked) {
                let name = stretch
                    .looked
                    .get(index)
                    .map_or("", |one| one.name.as_str());
                results
                    .entry((stretch.media.clone(), index))
                    .or_default()
                    .push(where_.clone());
                there.push(format!("{line}: still there, {name}"));
            } else if shown.to - shown.from >= LONG {
                scene.push(line);
            } else {
                there.push(line);
            }
        }
        if carry_on.is_some() {
            break;
        }
    }
    let still = results.values().filter(|places| !places.is_empty()).count();
    let mut out = format!(
        "Read {frames} frames: one every {EVERY} s, and every frame within {EDGE} s of where something removed starts or ends."
    );
    if !results.is_empty() {
        let _ = write!(
            out,
            "\nOf {} things the clean looked for on screen here, {} left no readable text and {still} still show some.",
            results.len(),
            results.len() - still
        );
    }
    if there.is_empty() {
        out.push_str("\nNo text left over.");
    } else {
        let _ = write!(
            out,
            "\nStill readable ({}; boxes are left, top, right, bottom as shares of the footage's picture, as clean_footage's guides take):\n- {}",
            there.len(),
            there.join("\n- ")
        );
    }
    if !scene.is_empty() {
        let _ = write!(
            out,
            "\nThere for {LONG} s or more in one place, so probably the scene's own or the camera's (look once):\n- {}",
            scene.join("\n- ")
        );
    }
    out.push_str("\nThis reads words: a logo with none in it has to be looked at. The camera's own clock and ID are left out.");
    if let Some(at) = carry_on {
        let _ = write!(
            out,
            "\nNOT ALL READ: it stopped at {} s on the timeline. Call it again with start {} for the rest.",
            fixed(at, 2),
            fixed((at - EVERY).max(0.0), 2)
        );
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// What's heard

/// The longest stretch listened to in one call (s): what a mix holds in memory.
const LONGEST: f64 = 120.0;
/// Quieter than this (dBFS) is silence.
const SILENT_DB: f64 = -60.0;
/// The moments a sound is weighed against the rest in: 50 ms of stereo samples.
const MOMENT: usize = RATE / 20 * 2;
/// This far under everything else (dB) at its best moment, a sound isn't heard.
const BURIED_DB: f64 = -14.0;
/// The most a file's sound may sit off the timeline's (s): an encoder's lead-in.
const MOST_LAG: f64 = 0.15;
/// Samples averaged for the first look for that lag.
const COARSE: usize = 6;

fn db(power: f64) -> f64 {
    10.0 * power.max(1e-12).log10()
}

#[allow(clippy::cast_precision_loss)]
fn power(samples: &[f32]) -> f64 {
    samples
        .iter()
        .map(|one| f64::from(*one).powi(2))
        .sum::<f64>()
        / samples.len().max(1) as f64
}

fn dot(a: &[f32], b: &[f32]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(a, b)| f64::from(*a) * f64::from(*b))
        .sum()
}

/// How a clip's sound (`solo`) stands in the whole mix.
#[derive(Debug, PartialEq)]
enum Heard {
    Silent,
    /// Its loudest moment (dBFS), and the most it's over (or under) the rest at one of its loud moments.
    Over(f64, f64),
}

fn heard(solo: &[f32], mix: &[f32]) -> Heard {
    let moments: Vec<(f64, f64)> = solo
        .chunks(MOMENT)
        .zip(mix.chunks(MOMENT))
        .map(|(solo, mix)| {
            let rest: Vec<f32> = mix.iter().zip(solo).map(|(mix, solo)| mix - solo).collect();
            (db(power(solo)), db(power(&rest)))
        })
        .collect();
    let loudest = moments
        .iter()
        .map(|one| one.0)
        .fold(f64::NEG_INFINITY, f64::max);
    if loudest < SILENT_DB {
        return Heard::Silent;
    }
    let over = moments
        .iter()
        .filter(|one| one.0 > loudest - 12.0)
        .map(|(solo, rest)| solo - rest.max(SILENT_DB))
        .fold(f64::NEG_INFINITY, f64::max);
    Heard::Over(loudest, over)
}

/// Whether the file is silent wherever `solo` plays.
fn silent_there(file: &[f32], solo: &[f32]) -> bool {
    file.chunks(MOMENT)
        .zip(solo.chunks(MOMENT))
        .filter(|(_, solo)| db(power(solo)) >= SILENT_DB)
        .all(|(file, _)| db(power(file)) < SILENT_DB)
}

/// Mono at a sixth of the rate, for the first look at a lag.
fn coarse(samples: &[f32]) -> Vec<f32> {
    samples
        .chunks(COARSE * 2)
        .map(|some| some.iter().sum::<f32>())
        .collect()
}

/// How far (frames) `file` starts after `mix`, where the two match best.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn lag(file: &[f32], mix: &[f32]) -> i64 {
    let best = |file: &[f32], mix: &[f32], about: i64, reach: i64, wide: usize| {
        (about - reach..=about + reach)
            .map(|lag| {
                let (file_from, mix_from) = (lag.max(0) as usize, (-lag).max(0) as usize);
                let score = dot(
                    file.get(file_from * wide..).unwrap_or_default(),
                    mix.get(mix_from * wide..).unwrap_or_default(),
                );
                (score, lag)
            })
            .max_by(|a, b| a.0.total_cmp(&b.0).then(b.1.abs().cmp(&a.1.abs())))
            .map_or(0, |one| one.1)
    };
    // Twenty seconds tell it.
    let some = RATE * 2 * 20;
    let (file, mix) = (
        file.get(..some).unwrap_or(file),
        mix.get(..some).unwrap_or(mix),
    );
    let reach = (MOST_LAG * RATE as f64 / COARSE as f64) as i64;
    let about = best(&coarse(file), &coarse(mix), 0, reach, 1) * COARSE as i64;
    best(file, mix, about, COARSE as i64 + 1, 2)
}

/// `file` moved by `lag` frames onto the mix's clock, `long` samples of it.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn moved(file: &[f32], lag: i64, long: usize) -> Vec<f32> {
    let mut out = vec![0.0; (-lag).max(0) as usize * 2];
    out.extend_from_slice(file.get(lag.max(0) as usize * 2..).unwrap_or_default());
    out.resize(long, 0.0);
    out
}

/// The stretch's levels, a row of moments a line, and where it's silent.
#[allow(clippy::cast_precision_loss)]
fn levels(samples: &[f32], start: f64) -> String {
    let seconds = samples.len() as f64 / (RATE * 2) as f64;
    let step = [0.1, 0.25, 0.5, 1.0, 2.0]
        .into_iter()
        .find(|step| seconds / step <= 60.0)
        .unwrap_or(2.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let size = (step * RATE as f64) as usize * 2;
    let each: Vec<f64> = samples.chunks(size).map(|some| db(power(some))).collect();
    let mut out = format!("Level (dBFS) every {step} s:");
    for (row, some) in each.chunks(10).enumerate() {
        let said: Vec<String> = some
            .iter()
            .map(|one| {
                if *one < SILENT_DB {
                    "silent".to_owned()
                } else {
                    fixed(*one, 0)
                }
            })
            .collect();
        let _ = write!(
            out,
            "\n  {} s: {}",
            fixed(start + (row * 10) as f64 * step, 1),
            said.join(" ")
        );
    }
    let peak = samples
        .iter()
        .fold(0.0_f32, |peak, one| peak.max(one.abs()));
    let _ = write!(
        out,
        "\nLoudest sample {} dBFS.",
        fixed(db(f64::from(peak).powi(2)), 1)
    );
    let mut quiet: Vec<(f64, f64)> = Vec::new();
    for (index, some) in samples.chunks(MOMENT).enumerate() {
        if db(power(some)) >= SILENT_DB {
            continue;
        }
        let long = MOMENT as f64 / (RATE * 2) as f64;
        let at = start + index as f64 * long;
        match quiet.last_mut() {
            Some(last) if at - last.1 < 0.001 => last.1 = at + long,
            _ => quiet.push((at, at + long)),
        }
    }
    let quiet: Vec<String> = quiet
        .into_iter()
        .filter(|(from, to)| to - from >= 0.25)
        .map(|(from, to)| format!("{}–{}", fixed(from, 2), fixed(to, 2)))
        .collect();
    if !quiet.is_empty() {
        let _ = write!(out, "\nSilent at {} s.", quiet.join(", "));
    }
    out
}

/// Where a file's sound isn't the mix's (seconds from `start`), and the share of it that is.
#[allow(clippy::cast_precision_loss)]
fn differs(file: &[f32], mix: &[f32], gain: f64, start: f64) -> Vec<(f64, f64)> {
    let size = RATE / 2 * 2;
    let mut out: Vec<(f64, f64)> = Vec::new();
    for (index, (file, mix)) in file.chunks(size).zip(mix.chunks(size)).enumerate() {
        #[allow(clippy::cast_possible_truncation)]
        let off: Vec<f32> = file
            .iter()
            .zip(mix)
            .map(|(file, mix)| file - mix * gain as f32)
            .collect();
        let louder = power(file).max(power(mix) * gain * gain);
        if db(louder) < SILENT_DB || power(&off) < louder * 0.3 {
            continue;
        }
        let at = start + index as f64 * 0.5;
        match out.last_mut() {
            Some(last) if at - last.1 < 0.001 => last.1 = at + 0.5,
            _ => out.push((at, at + 0.5)),
        }
    }
    out
}

/// A stretch of a file's sound, as the mix is (48 kHz stereo).
/// Seek to a packet before the requested time, then cut against the original timestamps.
/// Seeking straight to a video frame can drop the start of an AAC packet and shift the whole comparison.
fn read_file(path: &Path, start: f64, seconds: f64) -> Result<Vec<f32>, String> {
    let read = edit_engine::util::ffmpeg_command()
        .args([
            "-hide_banner",
            "-nostdin",
            "-loglevel",
            "error",
            "-copyts",
            "-start_at_zero",
        ])
        .args(["-ss", &format!("{:.6}", (start - 0.25).max(0.))])
        .arg("-i")
        .arg(path)
        .args(["-map", "0:a:0", "-vn", "-ac", "2", "-ar", &RATE.to_string()])
        .args([
            "-af",
            &format!("atrim=start={start:.8}:duration={seconds:.8}"),
        ])
        .args(["-f", "f32le", "-"])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| format!("ffmpeg: {error}"))?;
    if !read.status.success() {
        let said = String::from_utf8_lossy(&read.stderr);
        return Err(format!(
            "{}'s sound couldn't be read: {}",
            path.display(),
            said.lines().last().unwrap_or("it has none")
        ));
    }
    Ok(edit_engine::pcm::samples(&read.stdout).into_owned())
}

/// Mix the same samples for a tool check and for the share check. The segment times remain on the edit's clock.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn mixed(
    project: &Project,
    segments: &[edit_core::AudioSegment],
    start: f64,
    seconds: f64,
    stop: &AtomicBool,
) -> Result<Vec<f32>, String> {
    let total = (seconds * RATE as f64).round() as usize;
    let path = |id: &str| project.media(id).map(|m| PathBuf::from(&m.path));
    let mut out = Vec::with_capacity(total * 2);
    mix::mix(
        &mix::parts(segments, path, start, seconds),
        total,
        stop,
        |_| {},
        |window| {
            out.extend_from_slice(window);
            Ok(())
        },
    )?;
    out.resize(total * 2, 0.);
    Ok(out)
}

struct Recording {
    /// The file's own, from where it was asked for.
    read: Vec<f32>,
    /// The same moved onto the mix's clock.
    samples: Vec<f32>,
    gain: f64,
    alike: f64,
}

impl Recording {
    fn compare(path: &Path, from: f64, seconds: f64, mix: &[f32]) -> Result<Self, String> {
        let read = read_file(path, from, seconds)?;
        if read.is_empty() {
            return Err(format!(
                "{} ends before {} s",
                path.display(),
                fixed(from, 1)
            ));
        }
        let offset = lag(&read, mix);
        let samples = moved(&read, offset, mix.len());
        let whole = dot(mix, mix);
        let source = dot(&samples, &samples);
        let overlap = dot(&samples, mix);
        // One gain brings the mix to the file's level: the export's loudness.
        let gain = if whole > 0. { overlap / whole } else { 0. };
        let alike = if source > 0. {
            gain * overlap / source
        } else {
            0.
        };
        Ok(Self {
            read,
            samples,
            gain,
            alike,
        })
    }
    /// How much louder than the mix the file is. The fit reads low where one of its sounds sits a few
    /// milliseconds off the mix's, and their energies don't.
    fn louder(&self, mix: &[f32]) -> f64 {
        let whole = dot(mix, mix);
        if whole > 0. {
            self.gain.max((dot(&self.read, &self.read) / whole).sqrt())
        } else {
            0.
        }
    }

    /// Where `solo`, one of the sounds of `mix`, is in the file. Anything wrong is believed only when the same look
    /// at the mix itself finds the sound in its place: 0.7 s of quiet typing was "146 ms late" in a good export, as in
    /// the edit's own mix, where the narration over it happens to match the keys better than they do (#327).
    fn find(&self, solo: &[f32], mix: &[f32]) -> Placed {
        if silent_there(&self.read, solo) {
            return Placed::Missing;
        }
        let there = find(&self.read, solo, self.louder(mix));
        if in_place(there) || in_place(find(mix, solo, 1.0)) {
            there
        } else {
            Placed::Unsure
        }
    }
}

/// Whether a sound is whole and within 50 ms of its place.
fn in_place(placed: Placed) -> bool {
    matches!(placed, Placed::There { late, cut: false, .. } if late.unsigned_abs() <= RATE as u64 / 20)
}

/// How `review_typing`'s refusal starts. The same file shared again asks the person instead (`reviews::share`).
pub(crate) const TYPING_WRONG: &str =
    "The review file is missing typing audio or plays it out of time";

/// Before publishing, look for every stretch of typing in the actual review audio. Use
/// the same source levels, fades and mutes as the export. A voice or music can keep a file
/// loud when just the keys have disappeared. Unrelated sections need no decoding.
pub(crate) fn review_typing(
    project: &Project,
    path: &Path,
    stop: &AtomicBool,
) -> Result<(), String> {
    use crate::checks::{sounds, view::View};
    let view = View::new(project);
    let spans = sounds::typing_spans(&view);
    if spans.is_empty() {
        return Ok(());
    }
    let ids: std::collections::HashSet<_> = view
        .clips()
        .filter(|c| sounds::typing_sound(&view, c))
        .map(|c| c.id.as_str())
        .collect();
    let segments = edit_engine::render::heard_segments(project, 0, project.duration());
    let keys: Vec<_> = segments
        .iter()
        .filter(|s| ids.contains(s.clip.as_str()))
        .cloned()
        .collect();
    // The project audit already reports unplaced or muted sounds and allows a deliberate exception.
    if keys.is_empty() {
        return Ok(());
    }
    let mut missing = Vec::new();
    for (mut from, end) in crate::spans::frames(spans, view.frames(0.5)) {
        // Cap memory, including for a page with minutes of continuous typing.
        while from < end {
            if stop.load(std::sync::atomic::Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            let to = (from + view.frames(10.).max(1)).min(end);
            let start = view.seconds(from);
            let seconds = view.seconds(to - from);
            let solo = mixed(project, &keys, start, seconds, stop)?;
            if solo
                .chunks(MOMENT)
                .any(|piece| db(power(piece)) >= SILENT_DB)
            {
                let mix = mixed(project, &segments, start, seconds, stop)?;
                let recording = Recording::compare(path, start, seconds, &mix)?;
                let wrong = match recording.find(&solo, &mix) {
                    Placed::Unsure => None,
                    Placed::Missing => Some("missing".to_owned()),
                    found if in_place(found) => None,
                    Placed::There { cut: true, .. } => Some("part of it missing".to_owned()),
                    Placed::There { late, .. } => {
                        let ms = late.unsigned_abs() * 1000 / RATE as u64;
                        Some(format!(
                            "{ms} ms {}",
                            if late < 0 { "early" } else { "late" }
                        ))
                    }
                };
                if let Some(wrong) = wrong {
                    missing.push(format!("{} ({wrong})", edit_formats::time::clock(start)));
                }
            }
            from = to;
        }
    }
    if missing.is_empty() {
        Ok(())
    } else {
        let n = missing.len();
        missing.truncate(6);
        Err(format!("{TYPING_WRONG} in {n} section(s), starting at {}. Listen to them in the file. If something is wrong, fix the typing sounds and export again. If it sounds right, share this same file again to approve it.",missing.join(", ")))
    }
}

/// One clip heard in the stretch.
struct Sound {
    said: String,
    segments: Vec<edit_core::AudioSegment>,
}

/// What `check_sound` listened to, and what it says.
struct Listened {
    said: String,
    samples: Vec<f32>,
}

fn listen(
    project: &Project,
    file: Option<(&Path, f64)>,
    start: f64,
    end: f64,
) -> Result<Listened, String> {
    let fps = project.fps();
    let seconds = end - start;
    #[allow(clippy::cast_possible_truncation)]
    let segments = edit_engine::render::heard_segments(
        project,
        (start * fps).floor() as i64,
        (end * fps).ceil() as i64,
    );
    let mix_stretch = |segments: &[edit_core::AudioSegment]| {
        mixed(project, segments, start, seconds, &AtomicBool::new(false))
    };
    let mix = mix_stretch(&segments)?;
    let mut by_clip = std::collections::HashMap::<String, Vec<_>>::new();
    for part in segments {
        by_clip.entry(part.clip.clone()).or_default().push(part);
    }
    let mut sounds: Vec<Sound> = Vec::new();
    for clip in &project.clips {
        let Some(own) = by_clip.remove(&clip.id) else {
            continue;
        };
        let Some(first) = own.first() else {
            continue;
        };
        let name = clip.name.clone().unwrap_or_else(|| {
            project
                .media(&first.media)
                .map_or_else(|| first.media.clone(), |media| media.name.clone())
        });
        let until = own
            .iter()
            .map(|one| one.start + one.duration)
            .fold(0.0, f64::max);
        sounds.push(Sound {
            said: format!(
                "{} {name}, {}–{} s",
                clip.id,
                fixed(first.start, 2),
                fixed(until, 2)
            ),
            segments: own,
        });
    }
    let mut out = String::new();
    let mut from_file = None;
    if let Some((path, from)) = file {
        let recording = Recording::compare(path, from, seconds, &mix)?;
        let _ = writeln!(
            out,
            "{} from {} s, set against the edit as it is now: {}% of its sound is this mix's.",
            path.display(),
            fixed(from, 2),
            fixed(recording.alike.max(0.0) * 100., 0)
        );
        let off = differs(&recording.samples, &mix, recording.gain, start);
        if !off.is_empty() {
            let off: Vec<String> = off
                .iter()
                .map(|(from, to)| format!("{}–{}", fixed(*from, 1), fixed(*to, 1)))
                .collect();
            let _ = writeln!(
                out,
                "It differs at {} s: a sound missing or added there, or the edit has changed since the file was made.",
                off.join(", ")
            );
        }
        from_file = Some(recording);
    }
    let listened = from_file.as_ref().map_or(&mix, |one| &one.samples);
    out.push_str(&levels(listened, start));
    if sounds.is_empty() {
        out.push_str("\nNo sound clip plays in this stretch of the timeline.");
    } else {
        out.push_str("\nEach sound here, against everything else playing with it:");
    }
    for sound in &sounds {
        let solo = mix_stretch(&sound.segments)?;
        let verdict = match heard(&solo, &mix) {
            Heard::Silent => "SILENT: nothing of it is heard (its volume, mutes, fades, or that stretch of its source)".to_owned(),
            Heard::Over(loudest, over) => {
                let level = format!("loudest {} dBFS", fixed(loudest, 0));
                let mut said = if over < BURIED_DB {
                    format!("BURIED: {level}, never closer than {} dB under the rest", fixed(-over, 0))
                } else if over < 0.0 {
                    format!("heard under the rest: {level}, {} dB under it at best", fixed(-over, 0))
                } else {
                    format!("heard: {level}, {} dB over the rest at best", fixed(over, 0))
                };
                if let Some(recording)=&from_file{
                    said.push_str(&match recording.find(&solo, &mix) {
                        Placed::Unsure => "; whether it's in the file can't be told".to_owned(),
                        Placed::Missing => "; NOT IN THE FILE".to_owned(),
                        Placed::There { level, .. } => {
                            let share = level / recording.louder(&mix).max(1e-9);
                            if share < 0.7 {
                                format!("; in the file, {} dB quieter than on the timeline", fixed(-20.0 * share.log10(), 0))
                            } else {
                                "; in the file".to_owned()
                            }
                        }
                    });
                }
                said
            }
        };
        let _ = write!(out, "\n- {}: {verdict}", sound.said);
    }
    Ok(Listened {
        said: out,
        samples: from_file.map_or(mix, |recording| recording.samples),
    })
}

/// What's said in the stretch, as the transcriber hears the finished sound.
async fn words_in(app: &Arc<App>, samples: Vec<f32>, start: f64) -> Result<String, String> {
    let dir = tempfile::Builder::new()
        .prefix("edit-listen-")
        .tempdir()
        .or_message()?;
    let (sound, target) = (dir.path().join("mix.wav"), dir.path().join("heard.json"));
    // Written here, not by FFmpeg: the one Edit ships can't read "-", so no mix was ever heard outside dev (#310).
    let ears: [Vec<f32>; 2] =
        [0, 1].map(|ear| samples.iter().skip(ear).step_by(2).copied().collect());
    let file = sound.clone();
    blocking(move || std::fs::write(file, crate::effect_sound::wav(&ears)).or_message()).await?;
    crate::transcribe::transcribe_file(app, &sound.to_string_lossy(), &target, &[], false)
        .await
        .map_err(|error| error.message().to_owned())?;
    let heard = crate::transcribe::Transcript::read(&target).unwrap_or_default();
    let words: Vec<String> = heard
        .words
        .iter()
        .map(|word| format!("{}@{}", word.text.trim(), fixed(start + word.start, 1)))
        .collect();
    let events: Vec<String> = heard
        .events
        .iter()
        .map(|event| {
            format!(
                "{} {}–{}",
                event.label,
                fixed(start + event.start, 1),
                fixed(start + event.end, 1)
            )
        })
        .collect();
    let mut out = edit_formats::list_note!(words, " ", "Words heard (word@second): {}")
        .unwrap_or_else(|| "No words are heard.".to_owned());
    if !events.is_empty() {
        let _ = write!(out, "\nOther sounds heard: {}.", events.join(", "));
    }
    Ok(out)
}

pub async fn check_sound(call: ToolCall) -> Answer {
    let project = call.live().await?.project;
    #[allow(clippy::cast_precision_loss)]
    let whole = project.duration() as f64 / project.fps();
    let start = call.number("start").ok_or("start is required")?.max(0.0);
    let end = call.number("end").unwrap_or(start + 10.0).min(whole);
    if end - start < 0.1 {
        return Err(format!(
            "give at least 0.1 s inside the edit, which is {} s long",
            fixed(whole, 1)
        )
        .into());
    }
    if end - start > LONGEST {
        return Err(format!("at most {LONGEST} s at a time: check where the sounds are").into());
    }
    let of = call.string("of").map_or("edit", str::trim);
    let file = match of {
        "" | "edit" => None,
        "review" => {
            let path =
                crate::reviews::newest_version(&crate::reviews::read(&call.app), &call.project)
                    .and_then(|one| Some(PathBuf::from(one.string("path")?)))
                    .ok_or("this edit hasn't been shared for review from this computer")?;
            Some(path)
        }
        path if call.caller.in_app => {
            Some(path_guard::allowed(&call.app, &call.project, path, Want::Read).await?)
        }
        path => Some(crate::files::expand_home(path)),
    };
    if let Some(file) = &file {
        if !crate::drives::present(file).await.or_message()? {
            return Err(format!("{} isn't on this computer any more", file.display()).into());
        }
    }
    let from = call.number("file_start").unwrap_or(start).max(0.0);
    let app = Arc::clone(&call.app);
    let listening = async {
        let found = blocking(move || {
            let project = crate::cloud_media::for_export_checked(&app, &project)?;
            listen(
                &project,
                file.as_deref().map(|file| (file, from)),
                start,
                end,
            )
        })
        .await?;
        let mut said = found.said;
        if call.flag("words") == Some(true) {
            let heard = words_in(&call.app, found.samples, start)
                .await
                .unwrap_or_else(|why| format!("Its words couldn't be heard: {why}"));
            let _ = write!(said, "\n{heard}");
        }
        Ok::<String, String>(said)
    };
    let said = crate::agent::while_waiting(&call.app, &call.project, listening).await?;
    Ok(text(said))
}

#[cfg(test)]
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
mod tests {
    use super::*;

    fn line(t: &str, b: Rect) -> Seen {
        Seen { b, t: t.to_owned() }
    }

    const POPUP: Rect = [0.1, 0.4, 0.4, 0.5];

    #[test]
    fn a_text_left_over_is_one_showing_with_when_and_where() {
        let reads = [
            (1.0, vec![line("SUBSCRIBE NOW", POPUP)]),
            (1.5, vec![line("SUBSCRIBE NOW", POPUP), line("ok", POPUP)]),
            // The camera's own clock, and a word the clip crops away.
            (
                2.0,
                vec![
                    line("2024-01-11 09:55:58", [0.7, 0.02, 0.95, 0.06]),
                    line("CHANNEL", [0.0, 0.9, 0.05, 0.95]),
                ],
            ),
            // Other words in its place are another showing, a letter misread isn't.
            (6.0, vec![line("SUBSCRIBE NOW", POPUP)]),
            (6.5, vec![line("SUBSCRlBE NOW", POPUP)]),
            (7.0, vec![line("Watch till the end", POPUP)]),
        ];
        let found = showings(
            reads.iter().map(|(time, lines)| (*time, lines.as_slice())),
            [0.1, 0.0, 1.0, 0.85],
        );
        let when: Vec<_> = found
            .iter()
            .map(|one| (one.text.as_str(), one.from, one.to, one.reads))
            .collect();
        assert_eq!(
            when,
            [
                ("SUBSCRIBE NOW", 1.0, 1.5, 2),
                ("SUBSCRIBE NOW", 6.0, 6.5, 2),
                ("Watch till the end", 7.0, 7.0, 1)
            ]
        );
        // It's the pop-up the clean looked for, a moment before its removal starts.
        let looked = [Looked {
            name: "d3".to_owned(),
            area: POPUP,
            from: 1.7,
            to: 4.0,
        }];
        assert_eq!(is_of(&found[0], &looked), Some(0));
        assert_eq!(is_of(&found[1], &looked), None);
    }

    #[test]
    fn every_frame_is_read_where_a_removal_starts_and_ends() {
        let stretch = Stretch {
            media: "m1".to_owned(),
            path: PathBuf::new(),
            size: (1920, 1080),
            fps: 30.0,
            from: 10.0,
            to: 20.0,
            at: 100.0,
            speed: 2.0,
            view: [0.0, 0.0, 1.0, 1.0],
            looked: Arc::new(vec![Looked {
                name: String::new(),
                area: POPUP,
                from: 13.0,
                to: 30.0,
            }]),
        };
        let times = stretch.times();
        let near = times.iter().filter(|at| (**at - 13.0).abs() < 0.3).count();
        assert!(near >= 17, "{near} frames round the edge");
        assert!(times.len() < 45, "{} frames in all", times.len());
        assert!(*times.last().unwrap() > 19.9);
        assert!((stretch.on_timeline(14.0) - 102.0).abs() < 1e-9);
    }

    /// A tone in stereo over `[from, to)` of `seconds`.
    fn tone(hz: f64, level: f64, seconds: f64, from: f64, to: f64) -> Vec<f32> {
        (0..(seconds * RATE as f64) as usize)
            .flat_map(|frame| {
                let at = frame as f64 / RATE as f64;
                let on = at >= from && at < to;
                // A sweep, so only one lag fits it.
                let wave = (std::f64::consts::TAU * (hz + 90.0 * at) * at).sin();
                let one = if on { (wave * level) as f32 } else { 0.0 };
                [one, one]
            })
            .collect()
    }

    fn sum(a: &[f32], b: &[f32]) -> Vec<f32> {
        a.iter().zip(b).map(|(a, b)| a + b).collect()
    }

    // Seeking to a frame in the middle of an AAC packet used to lose up to 1,023 samples.
    // Starting the comparison on the wrong sample can hide quiet keys under louder speech.
    #[test]
    fn hearing_an_export_starts_at_the_requested_sample_inside_an_aac_packet() {
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("sound.wav");
        let encoded = folder.path().join("sound.m4a");
        let reference = tone(120., 0.16, 12., 0., 12.);
        std::fs::write(
            &source,
            crate::effect_sound::wav(&[reference.iter().step_by(2).copied().collect()]),
        )
        .unwrap();
        let made = edit_engine::util::quiet_ffmpeg()
            .arg("-i")
            .arg(&source)
            .args(["-c:a", "aac", "-b:a", "128k"])
            .arg(&encoded)
            .output()
            .unwrap();
        assert!(
            made.status.success(),
            "{}",
            String::from_utf8_lossy(&made.stderr)
        );
        let read = read_file(&encoded, 10.5, 1.).unwrap();
        let wanted = &reference[21 * RATE..23 * RATE];
        assert_eq!(read.len(), wanted.len());
        assert!(dot(&read, wanted) > dot(wanted, wanted) * 0.9);
    }
    #[test]
    fn review_checks_the_end_of_typing_even_under_other_audio() {
        let folder = tempfile::tempdir().unwrap();
        let save = |name: &str, signal: &[f32]| {
            let path = folder.path().join(name);
            let mono = signal.iter().step_by(2).copied().collect();
            std::fs::write(&path, crate::effect_sound::wav(&[mono])).unwrap();
            path
        };
        let keys = tone(1670., 0.12, 2., 0., 2.);
        let bed = tone(230., 0.32, 2., 0., 2.);
        let keys_path = save("keys.wav", &keys);
        let bed_path = save("speech.wav", &bed);
        let p:Project=serde_json::from_value(serde_json::json!({
            "version":1,"id":"p","name":"Title","next_id":100,
            "settings":{"width":1920,"height":1080,"fps":30},
            "tracks":[{"id":"v","kind":"video"},{"id":"t","kind":"audio"},{"id":"b","kind":"audio"}],
            "media":[
                {"id":"keys","kind":"audio","name":"Typewriter","path":keys_path,"duration":2.,"has_audio":true},
                {"id":"b","kind":"audio","name":"Speech","path":bed_path,"duration":2.,"has_audio":true}
            ],
            "clips":[
                {"id":"title","track":"v","type":"text","start":0,"duration":60,"text":"Title","animation":{"preset":"typewriter","stagger":14,"duration":1}},
                {"id":"sound","track":"t","type":"audio","start":0,"duration":57,"media":"keys"},
                {"id":"voice","track":"b","type":"audio","start":0,"duration":60,"media":"b"}
            ]
        })).unwrap();
        let stop = AtomicBool::new(false);
        let correct = save("good.wav", &sum(&bed, &tone(1670., 0.12, 2., 0., 1.9)));
        let partly = save("partial.wav", &sum(&bed, &tone(1670., 0.12, 2., 0., 1.)));
        review_typing(&p, &correct, &stop).unwrap();
        // The louder sound 21 ms early: the keys are where they belong (#317 to #322).
        let early = moved(&bed, 1025, bed.len());
        let early = save("early.wav", &sum(&early, &tone(1670., 0.12, 2., 0., 1.9)));
        review_typing(&p, &early, &stop).unwrap();
        for path in [bed_path, partly] {
            let why = review_typing(&p, &path, &stop).unwrap_err();
            assert!(
                why.contains("starting at 0:00 (") && why.contains("missing). "),
                "{why}"
            );
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(review_typing(&p, &correct, &stop).unwrap_err(), "cancelled");
    }

    /// Quiet keys under a narration that matches them better 146 ms on than they do in place, as 0.7 s of typing did in
    /// the edit's own mix: a good export was "out of time" there, and kept off its link (#327).
    #[test]
    fn a_file_isnt_blamed_for_what_its_own_mix_cant_tell() {
        let keys = tone(1670., 0.01, 1., 0., 0.7);
        let voice = |level: f32| -> Vec<f32> {
            let loud: Vec<f32> = keys.iter().map(|one| one * level).collect();
            moved(&loud, -7020, keys.len())
        };
        let placed = |file: &[f32], mix: &[f32]| {
            let recording = Recording {
                read: file.to_vec(),
                samples: file.to_vec(),
                gain: 1.,
                alike: 1.,
            };
            recording.find(&keys, mix)
        };
        let mix = sum(&keys, &voice(4.));
        assert!(!in_place(find(&mix, &keys, 1.)), "what the check went by");
        assert_eq!(placed(&mix, &mix), Placed::Unsure);
        // Where the mix tells, keys that are late or gone in the file still are.
        let mix = sum(&keys, &voice(0.2));
        assert!(in_place(placed(&mix, &mix)));
        let late = sum(&moved(&keys, -4800, keys.len()), &voice(0.2));
        assert!(matches!(
            placed(&late, &mix),
            Placed::There { late: 4800, .. }
        ));
        let gone = tone(230., 0.3, 1., 0., 1.);
        assert_eq!(placed(&gone, &sum(&keys, &gone)), Placed::Missing);
    }

    #[test]
    fn a_sound_is_silent_buried_or_heard() {
        let bed = tone(200.0, 0.3, 2.0, 0.0, 2.0);
        let typing = tone(900.0, 0.2, 2.0, 0.5, 1.0);
        let faint = tone(900.0, 0.01, 2.0, 0.5, 1.0);
        let none = vec![0.0; bed.len()];
        assert_eq!(heard(&none, &bed), Heard::Silent);
        let Heard::Over(_, over) = heard(&typing, &sum(&bed, &typing)) else {
            panic!("it's heard");
        };
        assert!((over + 3.5).abs() < 1.0, "{over}");
        let Heard::Over(_, over) = heard(&faint, &sum(&bed, &faint)) else {
            panic!("it's there");
        };
        assert!(over < BURIED_DB, "{over}");
    }

    #[test]
    fn a_sound_missing_from_the_file_is_told_whatever_the_files_level_and_lead_in() {
        let bed = tone(200.0, 0.3, 2.0, 0.0, 2.0);
        let typing = tone(900.0, 0.1, 2.0, 0.5, 1.0);
        let mix = sum(&bed, &typing);
        // The file: 6 dB quieter, and 1024 frames late.
        let file = |sound: &[f32]| {
            let mut out = vec![0.0; 2048];
            out.extend(sound.iter().map(|one| one * 0.5));
            out.truncate(mix.len());
            out
        };
        assert_eq!(lag(&file(&mix), &mix), 1024);
        let found = find(&file(&mix), &typing, 0.5);
        assert!(
            matches!(found, Placed::There { late: 1024, cut: false, level } if (level - 0.5).abs() < 0.1),
            "{found:?}"
        );
        assert_eq!(find(&file(&bed), &typing, 0.5), Placed::Missing);
        // The only sound there, and the file has none of it.
        let quiet = vec![0.0; mix.len()];
        assert!(silent_there(&quiet, &typing) && !silent_there(&mix, &typing));
        assert_eq!(
            differs(&quiet, &typing, 1.0, 10.0),
            [(10.5, 11.0)],
            "where it's missing"
        );
    }

    #[test]
    fn silence_is_told_with_its_seconds() {
        let said = levels(&tone(300.0, 0.2, 2.0, 0.0, 1.0), 40.0);
        assert!(said.contains("Silent at 41.00–42.00 s."), "{said}");
    }
}
