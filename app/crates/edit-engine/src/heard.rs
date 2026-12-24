//! What a stretch of the edit really sounds like, for an agent that can't hear it (#237: a typing sound passed every
//! level check and was missing from the export; each check of a fix ended in "please listen", or in a 20-minute export
//! to look at 3 seconds, #230).
//!
//! The stretch is mixed exactly as its export mixes it (`mix`), then each clip alone: taken from the whole, that says
//! how loud the clip is against everything else at the same moment, and when it's first heard. With a file already
//! exported, its sound over the same seconds is matched against the mix (`Found`): how much of each clip is in it
//! (`a` and `b` of file ≈ a·clip + b·the rest, by least squares) and how far off in time it sits.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use edit_core::Project;

use crate::mix::{self, Part, RATE};

/// The longest stretch at once: 48 kHz stereo floats of it are held a few times over.
pub const MOST_SECONDS: f64 = 120.0;
/// Levels are of windows this long.
pub const STEP: f64 = 0.05;
/// Under this (dBFS, RMS) a clip isn't heard at all.
pub const SILENT_DB: f64 = -60.0;
/// The furthest a file's sound is looked for from where it should be, each way.
const LAG_SECONDS: f64 = 0.5;
/// What's matched is brought down to this rate first (speech and effects are nearly all under 3 kHz).
const COARSE: usize = 8_000;

#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    pub id: String,
    pub media: String,
    /// Where it's on the timeline within the stretch, in seconds.
    pub start: f64,
    pub end: f64,
    /// When it's first and last heard, in timeline seconds; none when it's silent throughout.
    pub heard: Option<(f64, f64)>,
    /// Its loudest moment, its level there and everything else's (dBFS, RMS).
    pub loudest_at: f64,
    pub level: f64,
    pub rest: f64,
    /// The most it stands over everything else at any moment it's heard, in dB (negative: always under it).
    pub over: f64,
    /// Its share of the file: 1 is as loud against the rest as the edit has it, 0 is not in it.
    pub in_file: Option<f64>,
}

/// A stretch silenced in a clip, and what's still heard there (dBFS, RMS, the loudest moment).
#[derive(Clone, Debug, PartialEq)]
pub struct Muted {
    pub clip: String,
    pub start: f64,
    pub end: f64,
    pub level: f64,
}

/// How a file's sound over the stretch compares with the edit's.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// Seconds the file's sound comes later than the edit's.
    pub late: f64,
    /// How alike the two are, 0 to 1. Low: the file isn't of the edit as it is now.
    pub alike: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Heard {
    /// The level (dBFS, RMS) of each `STEP`.
    pub levels: Vec<f64>,
    /// The highest sample (dBFS), and how many are at or past full scale before the export's limiter.
    pub peak: f64,
    pub clipped: usize,
    pub clips: Vec<Clip>,
    pub muted: Vec<Muted>,
    pub file: Option<Found>,
}

/// Mixes `[start, end)` seconds of `project` as its export does and measures it, against `file` (an export of it, with
/// the timeline second it begins at) when there is one.
pub fn check(
    project: &Project,
    start: f64,
    end: f64,
    file: Option<(&Path, f64)>,
    cancel: &AtomicBool,
) -> Result<Heard, String> {
    let fps = project.fps();
    let length = project.duration() as f64 / fps;
    let (start, end) = (start.max(0.0), end.min(length));
    if end - start < STEP {
        return Err(format!("the edit is {length:.1} seconds long"));
    }
    if end - start > MOST_SECONDS {
        return Err(format!("at most {MOST_SECONDS:.0} seconds at a time"));
    }
    #[allow(clippy::cast_possible_truncation)]
    let frames = ((start * fps).floor() as i64, (end * fps).ceil() as i64);
    let none = HashMap::new();
    let parts = mix::parts(
        &crate::render::heard_segments(project, frames.0, frames.1),
        |media| crate::render::sound_path(project, &none, media),
        start,
        end - start,
    );
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let total = ((end - start) * RATE as f64).round() as usize;
    let whole = mixed(&parts, total, cancel)?;
    let theirs = file
        .map(|(path, begins)| {
            if start + 1e-3 < begins {
                return Err(format!("that file begins at {begins:.1} s of the edit"));
            }
            sound_of(path, start - begins, total, cancel)
        })
        .transpose()?;
    let file = theirs.as_ref().map(|theirs| place(&whole, theirs));

    let mut ids: Vec<&str> = Vec::new();
    for part in &parts {
        if !ids.contains(&part.segment.clip.as_str()) {
            ids.push(&part.segment.clip);
        }
    }
    let mut clips = Vec::new();
    for id in ids {
        let alone: Vec<Part> = parts
            .iter()
            .filter(|part| part.segment.clip == id)
            .cloned()
            .collect();
        let own = mixed(&alone, total, cancel)?;
        clips.push(clip_of(
            &alone,
            &own,
            &whole,
            start,
            theirs.as_deref().zip(file.as_ref()),
        ));
    }
    let levels = levels(&whole);
    let muted = parts
        .iter()
        .flat_map(|part| muted(part, start, &levels))
        .collect();
    let peak = whole
        .iter()
        .fold(0.0_f32, |most, sample| most.max(sample.abs()));
    Ok(Heard {
        peak: db(f64::from(peak)),
        clipped: whole.iter().filter(|sample| sample.abs() >= 1.0).count(),
        levels,
        clips,
        muted,
        file,
    })
}

fn db(level: f64) -> f64 {
    20.0 * level.max(1e-6).log10()
}

/// `parts` mixed: 48 kHz stereo, interleaved.
fn mixed(parts: &[Part], total: usize, cancel: &AtomicBool) -> Result<Vec<f32>, String> {
    let mut out = Vec::with_capacity(total * 2);
    if parts.is_empty() {
        out.resize(total * 2, 0.0);
        return Ok(out);
    }
    mix::mix(
        parts,
        total,
        cancel,
        |_| {},
        |window| {
            out.extend_from_slice(window);
            Ok(())
        },
    )?;
    out.resize(total * 2, 0.0);
    Ok(out)
}

/// The RMS level (dBFS) of each `STEP` of interleaved stereo.
fn levels(samples: &[f32]) -> Vec<f64> {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let window = (STEP * RATE as f64) as usize * 2;
    samples
        .chunks(window)
        .map(|chunk| {
            let power: f64 = chunk.iter().map(|sample| f64::from(*sample).powi(2)).sum();
            db((power / chunk.len().max(1) as f64).sqrt())
        })
        .collect()
}

fn clip_of(
    parts: &[Part],
    own: &[f32],
    whole: &[f32],
    start: f64,
    file: Option<(&[f32], &Found)>,
) -> Clip {
    let rest: Vec<f32> = whole.iter().zip(own).map(|(all, one)| all - one).collect();
    let (levels, others) = (levels(own), levels(&rest));
    let at = |index: usize| start + index as f64 * STEP;
    let audible = |level: &f64| *level > SILENT_DB;
    let heard = levels
        .iter()
        .position(audible)
        .zip(levels.iter().rposition(audible))
        .map(|(first, last)| (at(first), at(last + 1)));
    let (loudest, level) = levels
        .iter()
        .copied()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap_or((0, -120.0));
    let over = levels
        .iter()
        .zip(&others)
        .filter(|(level, _)| audible(level))
        .map(|(level, other)| level - other.max(-90.0))
        .fold(f64::NEG_INFINITY, f64::max);
    let in_file = heard
        .zip(file)
        .and_then(|(_, (theirs, found))| share(own, &rest, theirs, found));
    let first = parts.first();
    Clip {
        id: first
            .map(|part| part.segment.clip.clone())
            .unwrap_or_default(),
        media: first
            .map(|part| part.segment.media.clone())
            .unwrap_or_default(),
        start: start
            + parts
                .iter()
                .map(|part| part.segment.start)
                .fold(f64::MAX, f64::min),
        end: start
            + parts
                .iter()
                .map(|part| part.segment.start + part.segment.duration)
                .fold(0.0, f64::max),
        heard,
        loudest_at: at(loudest),
        level,
        rest: others.get(loudest).copied().unwrap_or(-120.0),
        over,
        in_file,
    }
}

/// The stretches silenced in `part` within the span, and the loudest thing still heard in each.
fn muted(part: &Part, start: f64, levels: &[f64]) -> Vec<Muted> {
    let segment = &part.segment;
    let speed = segment.speed.max(1e-6);
    segment
        .mutes
        .iter()
        .filter_map(|mute| {
            let on = |source: f64| segment.start + (source - segment.source_in) / speed;
            let from = on(mute.from).max(segment.start);
            let to = on(mute.to).min(segment.start + segment.duration);
            // Its fades aside.
            let (inner_from, inner_to) = (from + STEP, to - STEP);
            if inner_to <= inner_from {
                return None;
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let (first, last) = (
                (inner_from / STEP).ceil() as usize,
                (inner_to / STEP).floor() as usize,
            );
            let level = levels
                .get(first..last.min(levels.len()))?
                .iter()
                .copied()
                .fold(f64::NEG_INFINITY, f64::max);
            level.is_finite().then(|| Muted {
                clip: segment.clip.clone(),
                start: start + from,
                end: start + to,
                level,
            })
        })
        .collect()
}

/// `total` frames of a file's sound from `start` seconds, as the mix is.
fn sound_of(
    path: &Path,
    start: f64,
    total: usize,
    cancel: &AtomicBool,
) -> Result<Vec<f32>, String> {
    let segment = edit_core::AudioSegment {
        clip: String::new(),
        media: String::new(),
        start: 0.0,
        duration: total as f64 / RATE as f64,
        source_in: start,
        speed: 1.0,
        volume_db: 0.0,
        volume_keys: Vec::new(),
        fps: 30.0,
        fade_in: 0.0,
        fade_out: 0.0,
        lead: 0.0,
        cross_in: 0.0,
        cross_out: 0.0,
        mutes: Vec::new(),
        lowered: Vec::new(),
        channel: None,
        voice: None,
    };
    let part = Part {
        path: path.to_path_buf(),
        elapsed: 0.0,
        original: segment.duration,
        segment,
    };
    mixed(&[part], total, cancel)
}

/// One channel at `COARSE`: each run of samples averaged.
fn coarse(samples: &[f32]) -> Vec<f32> {
    let run = RATE / COARSE * 2;
    samples
        .chunks(run)
        .map(|chunk| chunk.iter().sum::<f32>() / chunk.len().max(1) as f32)
        .collect()
}

fn dot(a: &[f32], b: &[f32]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(a, b)| f64::from(*a) * f64::from(*b))
        .sum()
}

/// `later` frames into `samples` (padded by nothing: the two are compared where both are).
fn moved(samples: &[f32], later: isize) -> &[f32] {
    samples
        .get(later.max(0).unsigned_abs()..)
        .unwrap_or_default()
}

/// How far `theirs` is from `ours` in time, and how alike they are there.
fn place(ours: &[f32], theirs: &[f32]) -> Found {
    let (ours, theirs) = (coarse(ours), coarse(theirs));
    #[allow(clippy::cast_possible_truncation)]
    let most = (LAG_SECONDS * COARSE as f64) as isize;
    // The loudest ten seconds of a long stretch say it as well as all of it.
    let take = COARSE * 10;
    let from = (0..ours.len().saturating_sub(take))
        .step_by(COARSE)
        .max_by(|a, b| {
            let power = |at: usize| ours.get(at..at + take).map_or(0.0, |run| dot(run, run));
            power(*a).total_cmp(&power(*b))
        })
        .unwrap_or(0);
    let alike = |lag: isize| {
        let a = moved(ours.get(from..).unwrap_or_default(), -lag);
        let b = moved(theirs.get(from..).unwrap_or_default(), lag);
        let both = a.len().min(b.len()).min(take);
        let (a, b) = (
            a.get(..both).unwrap_or_default(),
            b.get(..both).unwrap_or_default(),
        );
        dot(a, b) / (dot(a, a) * dot(b, b)).sqrt().max(1e-12)
    };
    let best = (-most..=most)
        .map(|lag| (lag, alike(lag)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap_or((0, 0.0));
    Found {
        late: best.0 as f64 / COARSE as f64,
        alike: best.1.clamp(0.0, 1.0),
    }
}

/// How much of `own` is in `theirs`, against `rest`: `a / b` of theirs ≈ a·own + b·rest.
fn share(own: &[f32], rest: &[f32], theirs: &[f32], found: &Found) -> Option<f64> {
    #[allow(clippy::cast_possible_truncation)]
    let lag = (found.late * COARSE as f64).round() as isize;
    let (own, rest) = (coarse(own), coarse(rest));
    let theirs = coarse(theirs);
    let own = moved(&own, -lag);
    let rest = moved(&rest, -lag);
    let theirs = moved(&theirs, lag);
    // Only where it sounds: the rest of the stretch says nothing of it.
    let step = COARSE / 20;
    let (mut oo, mut rr, mut or, mut to, mut tr) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for ((own, rest), theirs) in own
        .chunks(step)
        .zip(rest.chunks(step))
        .zip(theirs.chunks(step))
    {
        let power = dot(own, own);
        if db((power / own.len().max(1) as f64).sqrt()) <= SILENT_DB {
            continue;
        }
        oo += power;
        rr += dot(rest, rest);
        or += dot(own, rest);
        to += dot(theirs, own);
        tr += dot(theirs, rest);
    }
    let det = oo * rr - or * or;
    if oo <= 0.0 {
        return None;
    }
    // Alone there, it's judged by its own gain (an export brings the whole up or down, never by 20 dB).
    if rr < oo * 1e-4 || det <= oo * rr * 1e-6 {
        return Some((to / oo).clamp(0.0, 2.0));
    }
    let (a, b) = ((to * rr - tr * or) / det, (tr * oo - to * or) / det);
    (b > 1e-3).then(|| (a / b).clamp(0.0, 4.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tone at `level`, silent outside `[from, to)` seconds of `seconds`.
    fn tone(hz: f32, level: f32, from: f64, to: f64, seconds: f64) -> Vec<f32> {
        (0..(seconds * RATE as f64) as usize)
            .flat_map(|frame| {
                let at = frame as f64 / RATE as f64;
                let on = at >= from && at < to;
                let value = (at as f32 * hz * std::f32::consts::TAU).sin() * level;
                [if on { value } else { 0.0 }; 2]
            })
            .collect()
    }

    fn sum(a: &[f32], b: &[f32], gain: f32) -> Vec<f32> {
        a.iter().zip(b).map(|(a, b)| (a + b) * gain).collect()
    }

    fn part(id: &str) -> Part {
        Part {
            path: "x".into(),
            elapsed: 0.0,
            original: 1.0,
            segment: edit_core::AudioSegment {
                clip: id.to_owned(),
                media: "m".to_owned(),
                start: 0.0,
                duration: 3.0,
                source_in: 10.0,
                speed: 1.0,
                volume_db: 0.0,
                volume_keys: Vec::new(),
                fps: 30.0,
                fade_in: 0.0,
                fade_out: 0.0,
                lead: 0.0,
                cross_in: 0.0,
                cross_out: 0.0,
                mutes: vec![edit_core::Mute {
                    from: 11.0,
                    to: 11.5,
                }],
                lowered: Vec::new(),
                channel: None,
                voice: None,
            },
        }
    }

    #[test]
    fn a_sound_in_the_mix_and_missing_from_the_file_is_told() {
        let voice = tone(220.0, 0.3, 0.0, 3.0, 3.0);
        let typing = tone(1_300.0, 0.05, 1.0, 1.4, 3.0);
        let whole = sum(&voice, &typing, 1.0);
        let with = sum(&voice, &typing, 1.6);
        let without = sum(&voice, &vec![0.0; voice.len()], 1.6);

        for (file, there) in [(with, true), (without, false)] {
            let found = place(&whole, &file);
            assert!(found.alike > 0.95, "{found:?}");
            assert!(found.late.abs() < 0.001, "{found:?}");
            let clip = clip_of(&[part("c1")], &typing, &whole, 40.0, Some((&file, &found)));
            let (first, last) = clip.heard.unwrap();
            assert!(
                (first - 41.0).abs() < 0.06 && (last - 41.4).abs() < 0.06,
                "{clip:?}"
            );
            assert!((-17.0..-14.0).contains(&clip.over), "{clip:?}");
            let share = clip.in_file.unwrap();
            assert_eq!(share > 0.9, there, "{share}");
            assert_eq!(share < 0.1, !there, "{share}");
        }
    }

    #[test]
    fn a_file_that_runs_late_says_how_late() {
        // A chirp: a steady tone looks alike at every whole turn of itself.
        let whole: Vec<f32> = (0..RATE * 3)
            .flat_map(|frame| {
                let at = frame as f32 / RATE as f32;
                [((200.0 + 300.0 * at) * at * std::f32::consts::TAU).sin() * 0.3; 2]
            })
            .collect();
        let mut late = vec![0.0; RATE / 10 * 2];
        late.extend_from_slice(&whole);
        late.truncate(whole.len());
        let found = place(&whole, &late);
        assert!((found.late - 0.1).abs() < 0.001, "{found:?}");
        let other = tone(90.0, 0.3, 0.0, 3.0, 3.0);
        assert!(place(&whole, &other).alike < 0.4);
    }

    #[test]
    fn whats_still_heard_in_a_mute_is_told() {
        let quiet = levels(&tone(220.0, 0.3, 0.0, 1.0, 3.0));
        let one = muted(&part("c1"), 40.0, &quiet);
        assert_eq!(one.len(), 1);
        assert!((one[0].start - 41.0).abs() < 1e-9 && (one[0].end - 41.5).abs() < 1e-9);
        assert!(one[0].level < SILENT_DB);
        let loud = levels(&tone(220.0, 0.3, 0.0, 3.0, 3.0));
        assert!(muted(&part("c1"), 40.0, &loud)[0].level > -20.0);
    }
}
