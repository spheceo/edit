//! What the checks read off the footage's own picture (onscreen.ts), from files filled in the background:
//! - `source_cta`: a channel's "subscribe" or bell burned into it, with the box to blur.
//! - `burned_subtitles`: another channel's subtitles in it, under ours.
//! - `broll_creator_text`: B-roll inside the uploader's own title card, captions or typed lines.
//! - `broll_crosses_cut`: a B-roll shot that runs across a cut in its footage; `broll_recut` (held-broll): one fixed
//!   camera's picture cut up into short shots.
//! - `source_censor`: the source's own flat censor box, to be replaced by a tracked blur.
//! - `adult_covered`: a prominent face hidden by a logo or label cover, or one far bigger than it. Nothing flags a face
//!   for being left visible: a face is blurred only when the person asks.
//! - `track_lost`: a stretch `track_region` lost its target on.
//!
//! Text is the engine's (screen_text.rs, a frame a second), faces its (faces.rs, two a second); the cuts
//! (`cuts-v1.json`) and the censor boxes (`source-censor-v1.json`) are found here, each once a file.

use crate::patterns::PatternExt as _;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use edit_core::{BlurPurpose, Clip, ClipContent, Media, MediaKind};
use edit_engine::media::{run_paused, Pause};
use edit_engine::screen_text::{Seen, Texts};
use edit_engine::seats;
use serde_json::{json, Value};

use super::blurs::{area, box_at, covers_a_mark, purpose, share, Rect};
use super::view::{float, head, name, one, pattern, whole, View};
use crate::clean::Looked;
use crate::clean_view::{covers_of, pieces_of, seen_rect, Cover};
use crate::speaker_captions::{in_frame, RATE};

// A channel's call to action: "SUBSCRIBE", the bell, "like and subscribe".
pattern!(
    CTA,
    r"(?i)subscrib|notification|hit the bell|turn on the bell|like (and|&) share"
);
pattern!(BROLL, r"B-roll");

/// A burned-in subtitle is low in the picture (its top below this), centred within this of the middle…
const SUBTITLE_TOP: f64 = 0.72;
const SUBTITLE_CENTRE: f64 = 0.2;
/// …and up for this many seconds, this share of them with new words (a credit doesn't change).
const SUBTITLE_SECONDS: usize = 3;
const SUBTITLE_CHANGING: f64 = 0.3;
/// Seconds at either end of a shot where a cut is the shot's own.
const EDGE: f64 = 0.3;
/// A fixed camera's shot shorter than this before another of the same picture is the picture cut up.
const RECUT: f64 = 5.0;
/// An edit's cut has no other within this; a bodycam walking changes as much every half second.
const LONE: f64 = 1.5;

// A camera's or recorder's own stamp: its clock, its make and serial ("2024-01-11 09:55:58 -0500", "AXON BODY 3
// X60AC1210"), also as misread ("AX0N B0DY").
pattern!(
    STAMP,
    r"(?i)(?:19|20)\d\d ?[-/.] ?\d\d|\b\d\d?[-/]\d\d?[-/](?:19|20)?\d\d\b|\d\d ?[:.] ?\d\d ?[:.] ?\d\d|\bA[XK][O0]N\b|\bB[O0]DY ?\d|\b[XD]\d[0-9A-Z]{6}\b|WATCHGUARD"
);
/// It's in this much of the picture's top or bottom…
const STAMP_EDGE: f64 = 0.14;
/// …with no more plain words than this ("Interview Room 2 …"): with more, somebody typed on that row.
const STAMP_WORDS: usize = 2;

/// The first seconds of a file where a large centred title is the uploader's own card.
const CREATOR_INTRO: i64 = 12;
const CREATOR_LINE: (f64, f64, f64) = (0.24, 0.03, 0.012);
const CREATOR_FRAME: f64 = 0.035;

const CENSOR_WIDE: usize = 96;
const CENSOR_HIGH: usize = 54;
const CENSOR_FILE: &str = "source-censor-v1.json";
const CUTS_FILE: &str = "cuts-v1.json";

type Faces = BTreeMap<i64, Vec<[f32; 4]>>;
/// Boxes as shares of the picture, by second.
type Boxes = BTreeMap<i64, Vec<[f64; 4]>>;

/// What's been found in one file so far.
#[derive(Clone, Default)]
pub struct File {
    pub text: Texts,
    pub looked: Vec<Looked>,
    pub faces: Option<Faces>,
    pub cuts: Option<Vec<f64>>,
    pub openings: BTreeMap<String, Option<f64>>,
    pub censors: Option<Boxes>,
}

/// By media id.
pub type Files = HashMap<String, File>;

/// The source seconds a clip plays.
fn played(view: &View, clip: &Clip) -> (f64, f64) {
    let (from, speed) = clip.source_timing().unwrap_or((0.0, 1.0));
    (from, from + view.seconds(clip.duration) * speed)
}

#[allow(clippy::cast_possible_truncation)]
fn seconds_of((from, to): (f64, f64)) -> std::ops::Range<i64> {
    from.floor() as i64..to.ceil() as i64
}

/// The footage seen: not pictures, not Edit's own graphics.
fn footage<'a>(view: &View<'a>) -> Vec<(&'a Clip, &'a Media)> {
    view.shown()
        .filter(|clip| clip.is_video())
        .filter_map(|clip| Some((clip, view.media(clip)?)))
        .filter(|(_, media)| {
            media.kind == MediaKind::Video && media.duration >= 2.0 && media.effect.is_none()
        })
        .collect()
}

fn is_broll(clip: &Clip) -> bool {
    BROLL.is(name(clip))
}

// ------------------------------------------------------------------ the files

fn kept<T: serde::de::DeserializeOwned>(source: &Path, file: &str) -> Option<T> {
    let path = edit_engine::util::media_cache(source)?.join(file);
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn keep(source: &Path, file: &str, value: &Value) -> Result<(), String> {
    let dir = edit_engine::util::media_cache(source).ok_or("no media cache")?;
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    edit_engine::util::write_atomic(&dir.join(file), value.to_string().as_bytes())
        .map_err(|error| error.to_string())
}

#[derive(serde::Deserialize)]
struct Censors {
    seconds: Boxes,
}

fn opening_key(start: f64) -> String {
    ((start * 1000.).round() / 1000.).to_string()
}

/// Every file of the timeline as it's been read so far, and the names of those still being read: what's missing (the
/// seconds it plays, its cuts when B-roll uses it) starts reading in the background.
pub fn files(app: &crate::App, view: &View) -> (Files, Vec<String>, Vec<String>) {
    let mut unread = Vec::new();
    let mut wanted: BTreeMap<&str, (&Media, BTreeSet<i64>, bool)> = BTreeMap::new();
    let mut openings: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for (clip, media) in footage(view) {
        if is_broll(clip) {
            openings
                .entry(&media.id)
                .or_default()
                .insert(opening_key(played(view, clip).0));
        }
        let entry = wanted
            .entry(&media.id)
            .or_insert_with(|| (media, BTreeSet::new(), false));
        entry.1.extend(seconds_of(played(view, clip)));
        entry.2 |= is_broll(clip);
    }
    let (mut out, mut pending) = (Files::new(), Vec::new());
    for (id, (media, seconds, broll)) in wanted {
        let source = Path::new(&media.path);
        let file = File {
            looked: media
                .cleaned_from
                .as_deref()
                .and_then(|id| view.project.media(id))
                .map(|original| crate::clean::looked_for(app, &view.project.id, original))
                .unwrap_or_default(),
            text: edit_engine::screen_text::cached(source).unwrap_or_default(),
            faces: edit_engine::faces::cached(source),
            cuts: kept(source, CUTS_FILE),
            openings: if broll {
                kept(source, "opening-cuts-v1.json").unwrap_or_default()
            } else {
                BTreeMap::new()
            },
            censors: kept::<Censors>(source, CENSOR_FILE).map(|found| found.seconds),
        };
        // Two samples a second cannot detect a flash lasting one frame.
        // Share the full-rate, half-second scan with cover_cut_in and only
        // inspect local footage or a preview already on disk.
        if let (Some(starts), Ok(runtime), Some(dir)) = (
            openings.get(id),
            tokio::runtime::Handle::try_current(),
            edit_engine::util::media_cache(source),
        ) {
            let missing: Vec<_> = starts
                .iter()
                .filter(|s| !file.openings.contains_key(*s))
                .filter_map(|s| s.parse::<f64>().ok())
                .collect();
            if !missing.is_empty() && (source.is_file() || dir.join("preview-light.mp4").is_file())
            {
                let own = media.clone();
                if super::reading::start(
                    format!("openings/{}", media.path),
                    &media.name,
                    move || {
                        runtime.block_on(async {
                            for start in missing {
                                crate::mcp::tools::cutin::scan(&own, start).await;
                            }
                        });
                        if !dir.join("opening-cuts-v1.json").is_file() {
                            return Err("could not read opening frames".into());
                        }
                        Ok(())
                    },
                ) {
                    pending.push(media.name.clone());
                }
            }
        }
        let text: BTreeSet<i64> = seconds
            .iter()
            .copied()
            .filter(|second| !file.text.contains_key(second))
            .collect();
        if !text.is_empty() {
            unread.push(media.name.clone());
        }
        let faces: BTreeSet<i64> = seconds
            .iter()
            .flat_map(|second| samples(*second))
            .filter(|index| {
                file.faces
                    .as_ref()
                    .is_none_or(|faces| !faces.contains_key(index))
            })
            .collect();
        let (censors, cuts) = (file.censors.is_none(), broll && file.cuts.is_none());
        if (censors || cuts || !text.is_empty() || !faces.is_empty())
            && super::reading::readable(media)
        {
            let own = media.clone();
            if super::reading::start(format!("picture/{}", media.path), &media.name, move || {
                read(&own, &text, &faces, censors, cuts)
            }) {
                pending.push(media.name.clone());
            }
        }
        out.insert(id.to_owned(), file);
    }
    (out, pending, unread)
}

/// The face samples of a second.
#[allow(clippy::cast_possible_truncation)]
fn samples(second: i64) -> [i64; 2] {
    let first = (float(second) * RATE).floor() as i64;
    [first, first + 1]
}

fn read(
    media: &Media,
    text: &BTreeSet<i64>,
    faces: &BTreeSet<i64>,
    censors: bool,
    cuts: bool,
) -> Result<(), String> {
    let source = Path::new(&media.path);
    let size = (
        if media.width == 0 { 1920 } else { media.width },
        if media.height == 0 {
            1080
        } else {
            media.height
        },
    );
    if !text.is_empty() {
        edit_engine::screen_text::detect(source, size, text)?;
    }
    if !faces.is_empty() {
        edit_engine::faces::detect(source, size, faces)?;
    }
    if censors {
        let frames = small_frames(
            source,
            &format!("fps=1,scale={CENSOR_WIDE}:{CENSOR_HIGH},format=rgb24"),
        )?;
        let found = censor_boxes(&frames, CENSOR_WIDE, CENSOR_HIGH);
        keep(source, CENSOR_FILE, &json!({ "seconds": found }))?;
    }
    if cuts {
        let shape = format!(
            "fps={},scale={}:{},format=gray",
            seats::FPS,
            seats::WIDE,
            seats::HIGH
        );
        let (scenes, _) = seats::scenes(&small_frames(source, &shape)?);
        let cuts: Vec<f64> = scenes.iter().skip(1).map(|scene| scene.0).collect();
        keep(source, CUTS_FILE, &json!(cuts))?;
    }
    Ok(())
}

/// The whole file's picture, small, from its light preview when there is one.
fn small_frames(source: &Path, filter: &str) -> Result<Vec<u8>, String> {
    let light = edit_engine::util::media_cache(source)
        .map(|dir| dir.join("preview-light.mp4"))
        .filter(|light| light.is_file());
    let input = light.as_deref().unwrap_or(source);
    let mut command = edit_engine::util::ffmpeg_command();
    edit_engine::util::background_command(&mut command);
    command
        .args(["-hide_banner", "-nostdin", "-loglevel", "error"])
        .args(edit_engine::util::url_args(input))
        .arg("-i")
        .arg(input)
        .args(["-map", "0:v:0", "-vf", filter, "-f", "rawvideo", "pipe:1"]);
    run_paused(&mut command, Pause::ForPlays)
}

/// The cuts that stand alone.
pub fn lone(cuts: &[f64]) -> Vec<f64> {
    let mut sorted = cuts.to_vec();
    sorted.sort_by(f64::total_cmp);
    let far = |a: Option<&f64>, b: f64| a.is_none_or(|a| (b - a).abs() > LONE);
    sorted
        .iter()
        .enumerate()
        .filter(|(at, cut)| {
            let before = at.checked_sub(1).and_then(|at| sorted.get(at));
            far(before, **cut) && far(sorted.get(at + 1), **cut)
        })
        .map(|(_, cut)| *cut)
        .collect()
}

// ----------------------------------------------------------- the censor boxes

/// Whether two boxes are one rectangle a second apart.
fn same_box(a: &[f64; 4], b: &[f64; 4]) -> bool {
    let size = |r: &[f64; 4]| (r[2] - r[0], r[3] - r[1]);
    let ((aw, ah), (bw, bh)) = (size(a), size(b));
    let near = [aw, ah, bw, bh].into_iter().fold(0.01, f64::max) * 0.35;
    let away =
        f64::midpoint(a[0] - b[0], a[2] - b[2]).hypot(f64::midpoint(a[1] - b[1], a[3] - b[3]));
    away < near && (aw - bw).abs() < near && (ah - bh).abs() < near
}

/// The flat boxes in RGB `frames` a second apart that are there two seconds running: a flat wall or sleeve is one
/// frame's noise, a redaction stays put.
pub fn censor_boxes(frames: &[u8], wide: usize, high: usize) -> Boxes {
    let found: Vec<Vec<[f64; 4]>> = frames
        .chunks_exact((wide * high * 3).max(1))
        .map(|frame| flat_boxes(frame, wide, high))
        .collect();
    let none = Vec::new();
    let mut out = Boxes::new();
    for (second, (at, boxes)) in (0_i64..).zip(found.iter().enumerate()) {
        let before = at
            .checked_sub(1)
            .and_then(|at| found.get(at))
            .unwrap_or(&none);
        let after = found.get(at + 1).unwrap_or(&none);
        let stays: Vec<[f64; 4]> = boxes
            .iter()
            .filter(|own| before.iter().chain(after).any(|other| same_box(own, other)))
            .copied()
            .collect();
        if !stays.is_empty() {
            out.insert(second, stays);
        }
    }
    out
}

/// Low-detail, low-colour, well-filled rectangles with an edge against the picture. Sky, walls and dark clothes run to
/// the frame's edge or don't fill their box so cleanly.
#[allow(clippy::cast_precision_loss)]
fn flat_boxes(pixels: &[u8], wide: usize, high: usize) -> Vec<[f64; 4]> {
    let mut light = Vec::with_capacity(wide * high);
    let mut colour = Vec::with_capacity(wide * high);
    for pixel in pixels.as_chunks::<3>().0 {
        let [r, g, b] = pixel.map(f64::from);
        light.push(0.2126 * r + 0.7152 * g + 0.0722 * b);
        colour.push(r.max(g).max(b) - r.min(g).min(b));
    }
    let light_at = |x: usize, y: usize| light.get(y * wide + x).copied().unwrap_or(0.0);
    let mut flat = vec![false; wide * high];
    for y in 1..high.saturating_sub(1) {
        for x in 1..wide.saturating_sub(1) {
            let (mut low, mut top) = (255.0_f64, 0.0_f64);
            for near in (y - 1..=y + 1).flat_map(|y| (x - 1..=x + 1).map(move |x| (x, y))) {
                let value = light_at(near.0, near.1);
                (low, top) = (low.min(value), top.max(value));
            }
            let own = y * wide + x;
            let plain = colour.get(own).is_some_and(|colour| *colour <= 24.0);
            if let Some(flat) = flat.get_mut(own) {
                *flat = top - low <= 6.0 && plain && (8.0..=245.0).contains(&light_at(x, y));
            }
        }
    }
    let mut out = Vec::new();
    for start in 0..flat.len() {
        // Taken off `flat` as it's walked, so each is counted once.
        let mut take = |at: usize| flat.get_mut(at).is_some_and(std::mem::take);
        if !take(start) {
            continue;
        }
        let mut stack = vec![start];
        let (mut x0, mut x1, mut y0, mut y1) = (wide, 0, high, 0);
        let (mut count, mut sum, mut squares, mut tint) = (0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64);
        while let Some(at) = stack.pop() {
            let (x, y) = (at % wide, at / wide);
            (x0, x1, y0, y1) = (x0.min(x), x1.max(x), y0.min(y), y1.max(y));
            let value = light_at(x, y);
            count += 1.0;
            sum += value;
            squares += value * value;
            tint += colour.get(at).copied().unwrap_or(0.0);
            // Never at the frame's edge (the edge is never flat), so a step across stays on its row.
            for next in [at - 1, at + 1, at - wide, at + wide] {
                if take(next) {
                    stack.push(next);
                }
            }
        }
        let (w, h) = ((x1 - x0 + 1) as f64, (y1 - y0 + 1) as f64);
        let (across, down) = (wide as f64, high as f64);
        let mean = sum / count;
        if count < 18.0
            || w < 5.0
            || h < 4.0
            || w > across * 0.65
            || h > down * 0.65
            || count / (w * h) < 0.48
            || squares / count - mean * mean > 36.0
            || tint / count > 22.0
        {
            continue;
        }
        let (left, top) = (x0.saturating_sub(2), y0.saturating_sub(2));
        let (mut ring, mut contrast) = (0.0, 0.0);
        for y in top..=(y1 + 2).min(high - 1) {
            for x in left..=(x1 + 2).min(wide - 1) {
                if !((x0..=x1).contains(&x) && (y0..=y1).contains(&y)) {
                    ring += 1.0;
                    contrast += (light_at(x, y) - mean).abs();
                }
            }
        }
        if ring == 0.0 || contrast / ring < 9.0 {
            continue;
        }
        // The flat inside ends short of the box's edge: that edge given back, so a cover leaves no dark rim.
        let of = |value: usize, size: f64| (value as f64 / size * 1000.0).round() / 1000.0;
        out.push([
            of(left, across),
            of(top, down),
            of((x1 + 3).min(wide), across),
            of((y1 + 3).min(high), down),
        ]);
    }
    out
}

// -------------------------------------------------------- the uploader's text

/// A source stretch with the uploader's own large text on screen.
#[derive(Debug, PartialEq)]
pub struct CreatorText {
    pub from: f64,
    pub to: f64,
    pub text: String,
}

/// The first such stretch over [from, to): large lines and stacked captions anywhere, a large centred title in the
/// file's opening. A bodycam's small clock in the corner is the footage's own record.
pub fn creator_text(text: &Texts, (from, to): (f64, f64)) -> Option<CreatorText> {
    creator_text_ranges(text)
        .into_iter()
        .find(|range| range.from < to && from < range.to)
}

/// Whether `line` is the recording's own stamp, which every frame of it carries: never the uploader's text, however
/// wide it is (cover_cut_in refused whole body camera files for it).
pub(crate) fn camera_stamp(line: &Seen) -> bool {
    let words = line
        .t
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() >= 3 && word.chars().all(char::is_alphabetic))
        .filter(|word| !["AXON", "BODY", "CAM"].contains(&word.to_uppercase().as_str()))
        .count();
    (line.b[3] <= STAMP_EDGE || line.b[1] >= 1.0 - STAMP_EDGE)
        && words <= STAMP_WORDS
        && STAMP.is(&line.t)
}

/// Aggregate the samples once when searching multiple phrases in one source.
pub(crate) fn creator_text_ranges(text: &Texts) -> Vec<CreatorText> {
    let mut out: Vec<CreatorText> = Vec::new();
    for (second, lines) in text {
        let lines: Vec<&Seen> = lines.iter().filter(|line| !camera_stamp(line)).collect();
        let (mut total, mut heavy) = (0.0, false);
        for line in &lines {
            let (w, h) = (
                (line.b[2] - line.b[0]).max(0.0),
                (line.b[3] - line.b[1]).max(0.0),
            );
            let own = w * h;
            total += own;
            let centred = (f64::midpoint(line.b[0], line.b[2]) - 0.5).abs() < 0.22;
            let card = *second < CREATOR_INTRO && centred && own >= 0.008 && w >= 0.16;
            let (wide, high, large) = CREATOR_LINE;
            heavy |= card
                || (w >= wide && h >= high && own >= large * 0.5)
                || (own >= large && (w >= 0.16 || h >= 0.05));
        }
        if !heavy && total < CREATOR_FRAME {
            continue;
        }
        let said: Vec<&str> = lines
            .iter()
            .map(|line| line.t.trim())
            .filter(|line| !line.is_empty())
            .take(3)
            .collect();
        let (said, at) = (head(&said.join(" / "), 80), float(*second));
        match out.last_mut() {
            Some(last) if at <= last.to + 0.51 => {
                last.to = last.to.max(at + 1.0);
                if !said.is_empty() && !last.text.contains(&said) {
                    let joint = if last.text.is_empty() { "" } else { " / " };
                    last.text = head(&format!("{}{joint}{said}", last.text), 100);
                }
            }
            _ => out.push(CreatorText {
                from: at,
                to: at + 1.0,
                text: said,
            }),
        }
    }
    out
}

// ---------------------------------------------------------------- the checks

/// Boxes over a stretch, grown as it goes on.
struct Run {
    start: i64,
    end: i64,
    rect: Rect,
    text: String,
}

impl Run {
    fn grow(&mut self, end: i64, rect: Rect) {
        self.end = end;
        self.rect = [
            self.rect[0].min(rect[0]),
            self.rect[1].min(rect[1]),
            self.rect[2].max(rect[2]),
            self.rect[3].max(rect[3]),
        ];
    }

    /// Its box as the agent gives one: centre x, y, width, height.
    fn given(&self) -> Value {
        let [x0, y0, x1, y1] = self.rect;
        json!([
            whole(f64::midpoint(x0, x1)),
            whole(f64::midpoint(y0, y1)),
            whole(x1 - x0),
            whole(y1 - y0)
        ])
    }
}

/// A box of a clip's picture on the frame, its moves followed.
fn placed(view: &View, clip: &Clip, media: &Media, part: [f64; 4], frame: i64) -> Rect {
    let (x, y, scale) = View::framing(clip, frame - clip.start);
    let (fit, w, h) = view.fit(media);
    let across = |share: f64| (share - 0.5) * w * fit * scale + x;
    let down = |share: f64| (share - 0.5) * h * fit * scale + y;
    [
        across(part[0]),
        down(part[1]),
        across(part[2]),
        down(part[3]),
    ]
}

/// The blurs over the frame strong enough to hide anything.
fn strong_blurs<'a>(view: &View<'a>) -> Vec<&'a Clip> {
    view.shown()
        .filter(|clip| {
            let ClipContent::Adjustment { blur, .. } = &clip.content else {
                return false;
            };
            blur.radius >= 15.0
                || blur.mosaic > 0.0
                || blur.style == edit_core::BlurStyle::Smooth
                || clip
                    .keyframes
                    .get("blur")
                    .is_some_and(|keys| keys.iter().any(|key| key.value >= 15.0))
        })
        .collect()
}

/// Whether a blur covers `rect` whole at `frame`, with an 8 px margin.
fn blurred(view: &View, blurs: &[&Clip], rect: Rect, frame: i64) -> bool {
    blurs.iter().any(|clip| {
        box_at(view, clip, frame).is_some_and(|cover| {
            cover[0] <= rect[0] + 8.0
                && cover[1] <= rect[1] + 8.0
                && cover[2] >= rect[2] - 8.0
                && cover[3] >= rect[3] - 8.0
        })
    })
}

/// Reads of one text this far apart (s) are one showing.
const SAME_SHOWING: f64 = 1.2;
/// Every frame is read this close (s) to where something removed starts or ends.
pub(crate) const CLEAN_EDGE: f64 = 0.3;

/// One showing of a text.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Showing {
    pub text: String,
    pub area: Rect,
    pub from: f64,
    pub to: f64,
    pub reads: usize,
}

fn letters(said: &str) -> String {
    said.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The share of the smaller box the two have in common.
fn overlap(a: Rect, b: Rect) -> f64 {
    let wide = (a[2].min(b[2]) - a[0].max(b[0])).max(0.0);
    let high = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    let size = |one: Rect| ((one[2] - one[0]) * (one[3] - one[1])).max(1e-9);
    wide * high / size(a).min(size(b))
}

/// Whether two reads are of the same words, a letter misread here and there: most of their letter pairs the same.
fn alike(a: &str, b: &str) -> bool {
    let pairs =
        |said: &str| -> Vec<(char, char)> { said.chars().zip(said.chars().skip(1)).collect() };
    let (a, mut b) = (pairs(a), pairs(b));
    let all = a.len() + b.len();
    let shared = a
        .iter()
        .filter(|pair| {
            let at = b.iter().position(|one| one == *pair);
            at.map(|at| b.swap_remove(at)).is_some()
        })
        .count();
    shared * 4 >= all
}

/// What was read, in time order, as showings: the same words in the same place, a moment apart. The camera's own
/// clock and ID, what the clip crops away and stray marks are left out.
pub(crate) fn showings<'a>(
    reads: impl IntoIterator<Item = (f64, &'a [Seen])>,
    view: Rect,
) -> Vec<Showing> {
    let mut out: Vec<Showing> = Vec::new();
    // A long edit can have thousands of unrelated words. Compare only against showings still open.
    let mut active: Vec<usize> = Vec::new();
    for (time, lines) in reads {
        active.retain(|&i| out.get(i).is_some_and(|one| time - one.to <= SAME_SHOWING));
        for line in lines {
            let word = letters(&line.t);
            if word.chars().count() < 3 || camera_stamp(line) || overlap(line.b, view) < 0.3 {
                continue;
            }
            let same = active.iter().rev().copied().find(|&i| {
                out.get(i).is_some_and(|one| {
                    overlap(one.area, line.b) > 0.5 && alike(&letters(&one.text), &word)
                })
            });
            match same.and_then(|i| out.get_mut(i)) {
                Some(one) => {
                    if line.t.len() > one.text.len() {
                        one.text.clone_from(&line.t);
                        one.area = line.b;
                    }
                    one.to = time;
                    one.reads += 1;
                }
                None => {
                    active.push(out.len());
                    out.push(Showing {
                        text: line.t.clone(),
                        area: line.b,
                        from: time,
                        to: time,
                        reads: 1,
                    })
                }
            }
        }
    }
    out
}

/// The thing a clean looked for that `shown` is, if any.
pub(crate) fn is_of(shown: &Showing, looked: &[Looked]) -> Option<usize> {
    looked.iter().position(|one| {
        shown.from <= one.to + CLEAN_EDGE
            && one.from <= shown.to + CLEAN_EDGE
            && overlap(shown.area, one.area) > 0.3
    })
}

/// Use the same OCR grouping and crop as find_leftover_text. A mark is a likely publisher credit
/// fixed near the edge, or words in an area the clean was explicitly asked to repair.
fn leftover(
    view: &View,
    clip: &Clip,
    media: &Media,
    file: &File,
    covers: &[Cover],
    blurs: &[&Clip],
) -> Option<Value> {
    if file.text.is_empty() {
        return None;
    }
    let (_, speed) = clip.source_timing()?;
    if speed <= 0.0 {
        return None;
    }
    let visible = seen_rect(view.project, clip, Some(media));
    for piece in pieces_of(view.project, clip, covers, view.fps) {
        let reads = seconds_of((piece.from, piece.to))
            .filter_map(|t| Some((float(t), file.text.get(&t)?.as_slice())));
        for mark in showings(reads, visible) {
            let [left, top, right, bottom] = mark.area;
            let corner = (right < 0.46 || left > 0.54) && (bottom < 0.24 || top > 0.76);
            let credit = corner
                && mark.to - mark.from >= 3.0
                && mark.text.chars().filter(|c| c.is_alphabetic()).count() >= 5;
            if !credit && is_of(&mark, &file.looked).is_none() {
                continue;
            }
            let at = whole(piece.at + ((mark.from - piece.from) / speed).max(0.0) * view.fps);
            if blurred(view, blurs, placed(view, clip, media, mark.area, at), at) {
                continue;
            }
            return Some(
                json!({"kind":"source_watermark","clip":clip.id,"start":at,"text":mark.text,
                "fix":"Check this possible source mark with find_leftover_text and preview_overlays. Remove confirmed publisher marks with clean_footage. Preserve camera stamps and scene text."}),
            );
        }
    }
    None
}

pub fn issues(view: &View, files: &Files, held: bool) -> Vec<Value> {
    let covers = covers_of(view.project);
    let blurs = strong_blurs(view);
    let clips = footage(view);
    let reused = crate::clean::reused_media(view.project);
    let ours: Vec<&Clip> = view
        .clips()
        .filter(|clip| {
            clip.is_text() && (view.on_subtitles(clip) || name(clip).starts_with("Subtitle"))
        })
        .collect();
    let unread = File::default();
    let mut issues = Vec::new();
    // One issue a file (a tape plays in many clips), its clips listed.
    let mut subtitled: Vec<(&str, &str, Burned, Vec<&str>)> = Vec::new();
    for (clip, media) in &clips {
        let file = files.get(&media.id).unwrap_or(&unread);
        let span = played(view, clip);
        issues.extend(calls_to_action(view, &blurs, clip, media, &file.text));
        // Two sets at once only while ours are up over it.
        let under_ours = ours
            .iter()
            .any(|one| one.start < clip.end() && clip.start < one.end());
        if !reused.contains(&media.id) {
            issues.extend(leftover(view, clip, media, file, &covers, &blurs));
            if let Some(found) = burned(view, &blurs, clip, media, &file.text) {
                let kind = if under_ours {
                    "burned_subtitles"
                } else {
                    "source_subtitles"
                };
                match subtitled
                    .iter_mut()
                    .find(|(id, issue, ..)| *id == media.id && *issue == kind)
                {
                    Some((_, _, whole, clips)) => {
                        clips.push(&clip.id);
                        whole.seconds += found.seconds;
                        whole.end = whole.end.max(found.end);
                    }
                    None => subtitled.push((&media.id, kind, found, vec![&clip.id])),
                }
            }
        }
        issues.extend(source_censors(view, &blurs, clip, media, file));
        issues.extend(covered_adult(view, &blurs, clip, media, file));
        if !is_broll(clip) {
            continue;
        }
        if let Some(text) = creator_text(&file.text, span) {
            issues.push(json!({
                "kind": "broll_creator_text", "clip": clip.id, "start": clip.start,
                "source_in": span.0.max(text.from), "source_out": span.1.min(text.to), "text": text.text,
                "fix": "choose another stretch of this source (or another shot): this one is inside the uploader's own intro, captions or typed lines, which read as the source video rather than evidence",
            }));
        }
        if let Some(cut) = file
            .openings
            .get(&opening_key(span.0))
            .copied()
            .flatten()
            .filter(|cut| *cut > 0. && *cut <= 0.500001 && span.0 + cut < span.1)
        {
            issues.push(json!({"kind":"broll_opening_glimpse","clip":clip.id,"start":clip.start,"source_in":span.0,"seconds":super::view::two(cut),"fix":"start this shot after the opening scene cut"}));
        }
        let cut = lone(file.cuts.as_deref().unwrap_or_default())
            .into_iter()
            .find(|cut| *cut > span.0 + EDGE && *cut < span.1 - EDGE);
        if let Some(cut) = cut {
            let speed = clip.source_timing().map_or(1.0, |(_, speed)| speed);
            let at = clip.start + whole((cut - span.0) / speed * view.fps);
            issues.push(json!({
                "kind": "broll_crosses_cut", "clip": clip.id, "at": at, "cut_seconds": cut,
                "fix": "the footage itself cuts inside this shot: move its source_in or shorten it so it stays in one picture",
            }));
        }
    }
    issues.extend(subtitled.into_iter().map(|(media,kind, found, clips)| {
        json!({
            "kind": kind, "media": view.project.media(media).map(|media| &media.name),
            "start": found.start, "end": found.end, "seconds": found.seconds, "band_top": found.top, "clips": clips,
            "fix": "Call clean_footage on the played footage. Check the transitions. If any burned-in subtitles remain, verify a tight subtitle guide with preview_overlays in excerpt seconds, then pass it to clean_footage on that media in source seconds. Preserve the camera stamp. Avoid blurring a band, zooming or cropping.",
        })
    }));
    issues.extend(lost(view));
    if held {
        issues.extend(recut(view, files, &clips));
    }
    issues
}

/// Each second of source a clip plays, with its timeline frame.
fn each_second<'v>(view: &'v View, clip: &'v Clip) -> impl Iterator<Item = (i64, i64)> + 'v {
    let span = played(view, clip);
    let speed = clip.source_timing().map_or(1.0, |(_, speed)| speed);
    seconds_of(span)
        .map(move |second| {
            let frame = whole((float(second) - span.0) / speed * view.fps).max(0);
            (second, clip.start + frame)
        })
        .take_while(move |(_, frame)| *frame < clip.end())
}

/// The frame a second's stretch ends on.
fn second_after(view: &View, clip: &Clip, frame: i64) -> i64 {
    let speed = clip.source_timing().map_or(1.0, |(_, speed)| speed);
    (frame + whole(view.fps / speed)).min(clip.end())
}

/// Stretches of a clip where `find` sees a box, second by second.
fn runs(view: &View, clip: &Clip, find: impl Fn(i64, i64) -> Option<(Rect, String)>) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    let mut open = false;
    for (second, frame) in each_second(view, clip) {
        let Some((rect, text)) = find(second, frame) else {
            open = false;
            continue;
        };
        let end = second_after(view, clip, frame);
        match out.last_mut().filter(|_| open) {
            Some(run) => run.grow(end, rect),
            None => out.push(Run {
                start: frame,
                end,
                rect,
                text,
            }),
        }
        open = true;
    }
    out
}

fn calls_to_action(
    view: &View,
    blurs: &[&Clip],
    clip: &Clip,
    media: &Media,
    text: &Texts,
) -> Vec<Value> {
    runs(view, clip, |second, frame| {
        let seen = text.get(&second)?.iter().find(|one| CTA.is(&one.t))?;
        let rect = placed(view, clip, media, seen.b, frame);
        (!blurred(view, blurs, rect, frame)).then(|| (rect, seen.t.clone()))
    })
    .into_iter()
    .map(|run| {
        json!({
            "kind": "source_cta", "clip": clip.id, "start": run.start, "end": run.end, "text": run.text, "blur_box": run.given(),
            "fix": "another channel's call to action is burned in: blur blur_box over this stretch (an adjustment, rect) or clean_footage it",
        })
    })
    .collect()
}

/// Words, not a camera's clock: mostly letters, two words or more.
#[allow(clippy::cast_precision_loss)]
fn subtitle_like(line: &Seen) -> bool {
    let letters = line.t.chars().filter(|one| one.is_alphabetic()).count();
    let solid = line.t.chars().filter(|one| !one.is_whitespace()).count();
    letters >= 6
        && letters as f64 >= solid as f64 * 0.6
        && line.t.split_whitespace().count() >= 2
        && line.b[1] >= SUBTITLE_TOP
        && (f64::midpoint(line.b[0], line.b[2]) - 0.5).abs() <= SUBTITLE_CENTRE
}

struct Burned {
    start: i64,
    end: i64,
    seconds: usize,
    top: f64,
}

/// Another channel's subtitles in what a clip plays, unless they're placed, cropped or blurred off it already.
#[allow(clippy::cast_precision_loss)]
fn burned(
    view: &View,
    blurs: &[&Clip],
    clip: &Clip,
    media: &Media,
    text: &Texts,
) -> Option<Burned> {
    let (mut seconds, mut top) = (0, 1.0_f64);
    let mut words: BTreeSet<String> = BTreeSet::new();
    for second in seconds_of(played(view, clip)) {
        let lines: Vec<&Seen> = text
            .get(&second)
            .into_iter()
            .flatten()
            .filter(|line| subtitle_like(line))
            .collect();
        seconds += usize::from(!lines.is_empty());
        for line in lines {
            top = top.min(line.b[1]);
            let letters = line.t.to_lowercase();
            words.insert(letters.chars().filter(|one| one.is_alphabetic()).collect());
        }
    }
    if seconds < SUBTITLE_SECONDS
        || (words.len() as f64) < (seconds as f64 * SUBTITLE_CHANGING).max(2.0)
    {
        return None;
    }
    if let ClipContent::Video { crop, .. } = &clip.content {
        if f64::from(crop.bottom) >= 1.0 - top {
            return None;
        }
    }
    let band = placed(
        view,
        clip,
        media,
        [0.2, top, 0.8, (top + 0.08).min(1.0)],
        clip.start,
    );
    if band[1] >= view.frame().1 / 2.0 - 2.0
        || blurred(view, blurs, band, clip.start + clip.duration / 2)
    {
        return None;
    }
    Some(Burned {
        start: clip.start,
        end: clip.end(),
        seconds,
        top: (top * 1000.0).round() / 1000.0,
    })
}

fn source_censors(
    view: &View,
    blurs: &[&Clip],
    clip: &Clip,
    media: &Media,
    file: &File,
) -> Vec<Value> {
    let Some(censors) = file.censors.as_ref().filter(|found| !found.is_empty()) else {
        return Vec::new();
    };
    runs(view, clip, |second, frame| {
        // Several at once are one: a cover has to hide them all.
        let all = censors.get(&second)?.iter().copied().reduce(|a, b| {
            [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]
        })?;
        let rect = placed(view, clip, media, all, frame);
        let replaced = blurs.iter().any(|cover| {
            !covers_a_mark(cover)
                && box_at(view, cover, frame).is_some_and(|cover| share(rect, cover) >= 0.6)
        });
        (!replaced).then(|| (rect, String::new()))
    })
    .into_iter()
    .map(|run| {
        json!({
            "kind": "source_censor", "clip": clip.id, "start": run.start, "end": run.end, "cover_box": run.given(),
            "fix": "the footage already has a flat censor box here: replace it with a tracked blur (track_region, purpose child/face) sized to what it hides",
        })
    })
    .collect()
}

/// Whether the blurs at `frame` hide a face they weren't laid for: a mark's cover, or one three times its size.
fn wrongly_covered(view: &View, blurs: &[&Clip], face: Rect, frame: i64) -> bool {
    let mut wrong = false;
    for clip in blurs {
        let Some(cover) = box_at(view, clip, frame).filter(|cover| share(face, *cover) >= 0.55)
        else {
            continue;
        };
        if covers_a_mark(clip) || area(cover) / area(face).max(1.0) > 3.2 {
            wrong = true;
        } else if matches!(
            purpose(clip),
            None | Some(BlurPurpose::Child | BlurPurpose::Face)
        ) {
            return false;
        }
    }
    wrong
}

fn covered_adult(
    view: &View,
    blurs: &[&Clip],
    clip: &Clip,
    media: &Media,
    file: &File,
) -> Option<Value> {
    let faces = file.faces.as_ref()?;
    if !blurs
        .iter()
        .any(|blur| blur.start < clip.end() && clip.start < blur.end())
    {
        return None;
    }
    let (first, mut count) = (std::cell::Cell::new(None), 0);
    for (second, frame) in each_second(view, clip) {
        let (x, y, scale) = View::framing(clip, frame - clip.start);
        #[allow(clippy::cast_possible_truncation)]
        let transform = edit_core::Transform {
            x: x as f32,
            y: y as f32,
            scale: scale as f32,
            ..edit_core::Transform::default()
        };
        for face in samples(second)
            .iter()
            .filter_map(|index| faces.get(index))
            .flatten()
        {
            let size = (media.width, media.height);
            let face = in_frame(size, &transform, view.frame(), face).map(f64::from);
            let prominent = face[3] - face[1] >= view.frame().1 * 0.12;
            if prominent && wrongly_covered(view, blurs, face, frame) {
                first.set(first.get().or(Some(frame)));
                count += 1;
            }
        }
    }
    let start = first.get()?;
    Some(json!({
        "kind": "adult_covered", "clip": clip.id, "start": start, "samples": count,
        "fix": "an adult-sized face is hidden by a logo/label or overwide cover: shrink or retarget that blur; use purpose child/face only where a face really needs covering",
    }))
}

/// The stretches a tracker lost its target on, until it's tracked again.
#[allow(clippy::cast_possible_truncation)]
fn lost(view: &View) -> Vec<Value> {
    let mut issues = Vec::new();
    for clip in view.clips() {
        for (from, to) in clip.track_lost.iter().flatten() {
            let (start, end) = (
                clip.start + from.floor() as i64,
                clip.start + to.ceil() as i64,
            );
            if end <= clip.start || start >= clip.end() || end <= start {
                continue;
            }
            issues.push(json!({
                "kind": "track_lost", "clip": clip.id, "start": start, "end": end, "seconds": one(view.seconds(end - start)),
                "fix": "the tracker lost its target here and the clip rode with the camera: look at these frames and track that stretch again (track_region with a box there), or cut the cover shorter",
            }));
        }
    }
    issues
}

/// B-roll shots back to back in one camera picture of one file, one of them under `RECUT`: the cut only changes the
/// framing. A file whose cuts aren't read yet is skipped.
fn recut(view: &View, files: &Files, clips: &[(&Clip, &Media)]) -> Vec<Value> {
    let mut shots: Vec<&(&Clip, &Media)> =
        clips.iter().filter(|(clip, _)| is_broll(clip)).collect();
    shots.sort_by(|(a, _), (b, _)| (a.start, &a.id).cmp(&(b.start, &b.id)));
    let mut issues = Vec::new();
    for ((before, media), (after, other)) in shots.iter().zip(shots.iter().skip(1)) {
        if media.id != other.id || after.start <= before.start || after.start > before.end() + 1 {
            continue;
        }
        let shortest = view.seconds((after.start - before.start).min(after.duration));
        let Some(cuts) = files.get(&media.id).and_then(|file| file.cuts.as_ref()) else {
            continue;
        };
        let (a, b) = (played(view, before), played(view, after));
        let (from, to) = (a.0.min(b.0), a.1.max(b.1));
        if shortest >= RECUT
            || lone(cuts)
                .iter()
                .any(|cut| *cut > from + EDGE && *cut < to - EDGE)
        {
            continue;
        }
        issues.push(json!({
            "kind": "broll_recut", "clip": after.id, "start": after.start, "after": before.id, "seconds": one(shortest),
            "fix": "one camera picture cut up: hold one shot across both (cover_cut_in with one shot there, its push doing the zoom), cutting only to a picture that's new (another camera, a tease, the Windows screen)",
        }));
    }
    issues
}
