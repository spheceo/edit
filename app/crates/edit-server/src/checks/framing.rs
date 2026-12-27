//! What fills the frame (framing.ts). A picture at scale 1 fits the frame, so a 3:2 tape, a 4:3 interview or a
//! portrait photo shows black round it, and many tapes carry a black edge of their own.
//! - `borders`: a file's own black edges, found once in the background (`borders-v2.json` in its cache folder): the
//!   rows and columns at an edge that stay black through a dozen frames, words in a bar or not.
//! - `letterboxed`: a picture on screen with black round it and nothing beneath filling the frame.
//! - the plan's `fill_frame` (every one scaled up to fill, its pushes kept) and `blur_bars` (shown whole over a blurred
//!   copy of itself).
//! - an interrogation's framing (`interrogation-structure`): teasers or the room under a narration held too wide, the
//!   first hook unmarked, the person questioned not introduced, a prologue with no map, a bridge showing only the
//!   room. How close is the channel's to set (`punch_in`, `room_share`), never past what's subtle.

use crate::fields::Fields as _;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use edit_core::{
    Clip, ClipContent, Media, MediaKind, Project, Section, SectionKind, Track, TrackKind,
};
use parking_lot::Mutex;
use serde_json::{json, Value};

use super::view::{
    float, is_text, is_video, joined, name, opacity_of, pattern, text_of, two, whole, View,
};

/// Shares of a picture that are black border on each side.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Borders {
    pub left: f64,
    pub right: f64,
    pub top: f64,
    pub bottom: f64,
}

/// A border thinner than this share is noise; thicker, a dark picture.
const THIN: f64 = 0.004;
const THICK: f64 = 0.3;
/// Darker than this (of 255) is black; black in this share of the frames stays; this share of a line makes it border.
const DARK: u8 = 24;
const STAYS: f64 = 0.8;
const MOSTLY: f64 = 0.8;
/// Frames looked at through a file, and how wide they're read (their height is kept, so a bar's rows are exact).
const LOOKS: u32 = 12;
const READ_WIDTH: usize = 320;
const FILE: &str = "borders-v2.json";

/// A punch-in this close (÷ the filled frame) is subtle, held by any source.
const SUBTLE: f64 = 1.15;
/// How close the teasers and the room reach, and how much of each bridge's room, unless the channel sets its own.
const CLOSE: f64 = 1.08;
const ROOM_SHARE: f64 = 0.3;
/// A bridge at least this long (s) shows pictures of what's said this share of its time.
const BRIDGE_SECONDS: f64 = 8.0;
const BRIDGE_PICTURES: f64 = 0.4;

pattern!(CUT_IN, r"^(Cut-in \d+)");
pattern!(MAP, r"^map-");
pattern!(SPOKEN, r"^(Subtitle|Caption)");
pattern!(
    NO_PICTURE,
    r"^(Subtitle|Caption|Countdown|Film look · tag|Closing line)"
);
pattern!(GRAPHIC, r"Desktop · |File Viewer");
pattern!(
    NO_NAME,
    r"(?i)^(suspect|man|woman|young (man|woman)|unknown|speaker[ _]?\d*)( \d+)?$"
);

static KNOWN: LazyLock<Mutex<HashMap<String, Borders>>> = LazyLock::new(Mutex::default);

fn four(value: f64) -> f64 {
    (value * 10000.0).round() / 10000.0
}

// ------------------------------------------------------------------- borders

/// A media's black borders when they've been found.
pub fn borders(media: &Media) -> Option<Borders> {
    KNOWN.lock().get(&media.path).copied()
}

fn load(file: &Path) -> Option<Borders> {
    let given: Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    let side = |name: &str| given.number(name).unwrap_or(0.0);
    Some(Borders {
        left: side("left"),
        right: side("right"),
        top: side("top"),
        bottom: side("bottom"),
    })
}

/// The borders of grey `frames`: from each edge, the rows or columns that stay black through them.
pub fn borders_of(frames: &[Vec<u8>], width: usize, height: usize) -> Borders {
    if frames.is_empty() || width == 0 || height == 0 {
        return Borders::default();
    }
    #[allow(clippy::cast_precision_loss)]
    let share = |count: usize, of: usize| count as f64 / of as f64;
    let black: Vec<bool> = (0..width * height)
        .map(|at| {
            let dark = frames
                .iter()
                .filter(|frame| frame.get(at).is_some_and(|pixel| *pixel < DARK))
                .count();
            share(dark, frames.len()) >= STAYS
        })
        .collect();
    let is_black = |x: usize, y: usize| black.get(y * width + x) == Some(&true);
    let row = |y: usize| share((0..width).filter(|x| is_black(*x, y)).count(), width) >= MOSTLY;
    let column =
        |x: usize| share((0..height).filter(|y| is_black(x, *y)).count(), height) >= MOSTLY;
    let side = |lines: usize, of: usize| {
        let share = share(lines, of);
        if (THIN..=THICK).contains(&share) {
            four(share)
        } else {
            0.0
        }
    };
    Borders {
        left: side((0..width).take_while(|x| column(*x)).count(), width),
        right: side((0..width).rev().take_while(|x| column(*x)).count(), width),
        top: side((0..height).take_while(|y| row(*y)).count(), height),
        bottom: side((0..height).rev().take_while(|y| row(*y)).count(), height),
    }
}

/// Reads a dozen frames through the file and keeps its borders. Blocking.
fn find(media: &Media, file: &Path) -> Result<(), String> {
    let height = usize::try_from(media.height).unwrap_or(0);
    let looks = if media.kind == MediaKind::Video {
        LOOKS
    } else {
        1
    };
    let mut frames = Vec::new();
    for look in 0..looks {
        let seconds = if looks == 1 {
            0.0
        } else {
            media.duration * (0.05 + 0.9 * f64::from(look) / f64::from(looks - 1))
        };
        let mut command = edit_engine::util::ffmpeg_command();
        edit_engine::util::background_command(&mut command);
        let path = Path::new(&media.path);
        command
            .args(["-hide_banner", "-nostdin", "-loglevel", "error"])
            .args(["-ss", &format!("{seconds:.3}")])
            .args(edit_engine::util::url_args(path))
            .arg("-i")
            .arg(path)
            .args(["-an", "-frames:v", "1", "-vf"])
            .arg(format!("scale={READ_WIDTH}:{height}"))
            .args(["-f", "rawvideo", "-pix_fmt", "gray", "-"]);
        let read =
            edit_engine::media::run_paused(&mut command, edit_engine::media::Pause::ForPlays);
        if let Ok(frame) = read.map(|mut frame| {
            frame.truncate(READ_WIDTH * height);
            frame
        }) {
            if frame.len() == READ_WIDTH * height {
                frames.push(frame);
            }
        }
    }
    // Too few read (a cloud file out of reach): nothing kept.
    if frames.len() * 2 < usize::try_from(looks).unwrap_or(0) {
        return Err("too few of its frames could be read for its borders".to_owned());
    }
    let found = borders_of(&frames, READ_WIDTH, height);
    KNOWN.lock().insert(media.path.clone(), found);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    }
    let kept = json!({ "left": found.left, "right": found.right, "top": found.top, "bottom": found.bottom });
    edit_engine::util::write_atomic(file, kept.to_string().as_bytes())
        .map_err(|error| error.to_string())
}

/// A picture over its alpha (a cleaned strip, an effect's subtitles) is see-through round what it draws.
fn see_through(media: &Media) -> bool {
    media.stacked_alpha || media.cleans.is_some() || media.effect.is_some()
}

/// Brings in the borders already found of every picture on the timeline and starts finding the rest; the files still
/// being read.
pub fn pending(view: &View, folder_of: impl Fn(&str) -> PathBuf) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for media in view
        .clips()
        .filter(|clip| is_video(clip))
        .filter_map(|clip| view.media(clip))
    {
        if seen.contains(&media.path.as_str())
            || media.kind == MediaKind::Audio
            || media.height == 0
            || see_through(media)
            || borders(media).is_some()
        {
            continue;
        }
        seen.push(&media.path);
        let file = folder_of(&media.path).join(FILE);
        if let Some(found) = load(&file) {
            KNOWN.lock().insert(media.path.clone(), found);
            continue;
        }
        if !super::reading::readable(media) {
            continue;
        }
        let own = media.clone();
        if super::reading::start(format!("borders/{}", media.path), &media.name, move || {
            find(&own, &file)
        }) {
            out.push(media.name.clone());
        }
    }
    out
}

// ------------------------------------------------------------------- filling

/// The transform that fills the frame with a picture, its borders cropped past, centred: scale, x, y. A photo taller
/// than the frame keeps its top, where the faces are.
pub fn fill(view: &View, media: &Media, cut: Borders) -> (f64, f64, f64) {
    let (width, height) = view.frame();
    let (fit, w, h) = view.fit(media);
    let (kept_w, kept_h) = (
        w * (1.0 - cut.left - cut.right),
        h * (1.0 - cut.top - cut.bottom),
    );
    // A hair over, so a rounding pixel never shows at an edge.
    let scale = (width / (kept_w * fit)).max(height / (kept_h * fit)) * 1.004;
    let x = -((cut.left - cut.right) / 2.0) * w * fit * scale;
    let mut y = -((cut.top - cut.bottom) / 2.0) * h * fit * scale;
    if media.kind == MediaKind::Image {
        let shown = kept_h * fit * scale;
        y += (shown * 0.15).min(((shown - height) / 2.0).max(0.0));
    }
    (
        four(scale),
        (x * 10.0).round() / 10.0,
        (y * 10.0).round() / 10.0,
    )
}

/// What's cut off a clip's picture: its media's borders or its own crop, whichever is more.
fn cut_of(clip: &Clip, media: &Media) -> Borders {
    let own = borders(media).unwrap_or_default();
    let ClipContent::Video { crop, .. } = &clip.content else {
        return own;
    };
    Borders {
        left: own.left.max(f64::from(crop.left)),
        right: own.right.max(f64::from(crop.right)),
        top: own.top.max(f64::from(crop.top)),
        bottom: own.bottom.max(f64::from(crop.bottom)),
    }
}

/// Whether a clip's picture covers the whole frame at every key.
pub fn covers(view: &View, clip: &Clip, media: &Media) -> bool {
    if clip
        .transform()
        .is_some_and(|own| own.rotation.abs() > 0.01)
    {
        return true;
    }
    let (width, height) = view.frame();
    let (fit, w, h) = view.fit(media);
    let cut = cut_of(clip, media);
    let mut frames = vec![0, (clip.duration - 1).max(0)];
    #[allow(clippy::cast_possible_truncation)]
    for param in ["x", "y", "scale"] {
        let keys = clip.keyframes.get(param).into_iter().flatten();
        frames.extend(keys.map(|key| key.frame.round() as i64));
    }
    frames.into_iter().all(|frame| {
        let (x, y, scale) = View::framing(clip, frame);
        let (across, down) = (w * scale * fit, h * scale * fit);
        x + (cut.left - 0.5) * across <= 1.0 - width / 2.0
            && x + (0.5 - cut.right) * across >= width / 2.0 - 1.0
            && y + (cut.top - 0.5) * down <= 1.0 - height / 2.0
            && y + (0.5 - cut.bottom) * down >= height / 2.0 - 1.0
    })
}

/// A solid that's a picture of its own, not a black backing or a dip.
fn is_backing(clip: &Clip) -> bool {
    matches!(&clip.content, ClipContent::Solid { fill, .. } if { let [r, g, b, _] = fill.0; r.max(g).max(b) <= 0.08 })
}

fn graded(clip: &Clip) -> bool {
    matches!(
        &clip.content,
        ClipContent::Solid {
            gradient: Some(_),
            ..
        }
    )
}

/// Pictures on screen with black round them: footage or a photo that doesn't fill the frame while nothing beneath it
/// does. Framed pictures, windows, and a page with a gradient over it are designed that way.
pub fn letterboxed<'a>(view: &View<'a>) -> Vec<(&'a Clip, &'a Media)> {
    let pictures: Vec<(&Clip, i64, bool)> = view
        .shown()
        .filter(|clip| is_video(clip) || matches!(clip.content, ClipContent::Solid { .. }))
        .map(|clip| {
            let fills = opacity_of(clip) >= 0.99
                && match view.media(clip) {
                    Some(media) => media.kind != MediaKind::Audio && covers(view, clip, media),
                    None => !is_video(clip) && !is_backing(clip) && !graded(clip),
                };
            (clip, view.level(clip), fills)
        })
        .collect();
    let filling: Vec<&(&Clip, i64, bool)> = pictures.iter().filter(|one| one.2).collect();
    let mut out = Vec::new();
    for (clip, level, fills) in &pictures {
        let (ClipContent::Video { frame: None, .. }, Some(media)) =
            (&clip.content, view.media(clip))
        else {
            continue;
        };
        if *fills
            || media.kind == MediaKind::Audio
            || see_through(media)
            || name(clip).contains("Desktop · ")
            || opacity_of(clip) < 0.5
        {
            continue;
        }
        let designed = media.kind == MediaKind::Image
            && pictures
                .iter()
                .any(|(other, ..)| graded(other) && super::view::shared(other, clip) > 0);
        if designed {
            continue;
        }
        let bare = [0.1, 0.35, 0.65, 0.9]
            .iter()
            .map(|share| clip.start + super::view::whole((float(clip.duration) * share).floor()))
            .filter(|frame| {
                !filling
                    .iter()
                    .any(|(other, under, _)| under < level && other.contains(*frame))
            })
            .count();
        if bare >= 2 {
            out.push((*clip, media));
        }
    }
    out
}

/// One issue a file: an edit's footage is hundreds of clips.
pub fn issues(view: &View) -> Vec<Value> {
    let mut files: BTreeMap<&str, (&Media, Vec<&Clip>)> = BTreeMap::new();
    for (clip, media) in letterboxed(view) {
        files
            .entry(media.id.as_str())
            .or_insert_with(|| (media, Vec::new()))
            .1
            .push(clip);
    }
    files
        .into_values()
        .map(|(media, mut clips)| {
            clips.sort_by_key(|clip| clip.start);
            let first: Vec<&str> = clips.iter().take(8).map(|clip| clip.id.as_str()).collect();
            json!({
                "kind": "letterboxed",
                "media": media.id,
                "name": media.name,
                "clips": clips.len(),
                "first": first,
                "start": clips.first().map(|clip| clip.start),
                "fill_scale": fill(view, media, borders(media).unwrap_or_default()).0,
                "fix": "op fill_frame (every clip of it, keeping each push and punch-in), or put a photo in a designed graphic (an effect of its own, or film_look full frame)",
            })
        })
        .collect()
}

/// The plan's `fill_frame` (`clips`, or `start`/`end` frames): every picture with black round it scaled up to fill
/// the frame, every scale key times the same factor, its x/y kept inside the picture.
pub fn fill_frame(
    project: &mut Project,
    only: Option<&[String]>,
    span: (Option<i64>, Option<i64>),
) -> Value {
    let mut changed: Vec<Clip> = Vec::new();
    {
        let view = View::new(project);
        let (width, height) = view.frame();
        for (given, media) in letterboxed(&view) {
            if only.is_some_and(|ids| !ids.contains(&given.id))
                || span.0.is_some_and(|from| given.end() <= from)
                || span.1.is_some_and(|to| given.start >= to)
            {
                continue;
            }
            let cut = cut_of(given, media);
            let want = fill(&view, media, cut);
            let mut clip = given.clone();
            let smallest = super::picture::smallest_scale(
                &clip,
                clip.transform().map_or(1.0, |own| own.scale),
            );
            let factor = (want.0 / smallest.max(0.01)).max(1.0);
            let photo_still =
                media.kind == MediaKind::Image && clip.keyframes.get("y").is_none_or(Vec::is_empty);
            #[allow(clippy::cast_possible_truncation)]
            let grown = |value: f32| four(f64::from(value) * factor) as f32;
            if let Some(keys) = clip.keyframes.get_mut("scale") {
                for key in keys {
                    key.value = grown(key.value);
                }
            }
            let (fit, w, h) = view.fit(media);
            let clamp = |value: f64, scale: f64, across: bool| -> f32 {
                let (size, frame, low, high) = if across {
                    (w, width, cut.left, cut.right)
                } else {
                    (h, height, cut.top, cut.bottom)
                };
                let centre = ((low - high) / 2.0) * size * fit * scale;
                let room = (((1.0 - low - high) * size * fit * scale - frame) / 2.0).max(0.0);
                let kept = value.max(-centre - room).min(-centre + room);
                #[allow(clippy::cast_possible_truncation)]
                let kept = ((kept * 10.0).round() / 10.0) as f32;
                kept
            };
            if let ClipContent::Video { transform, .. } = &mut clip.content {
                transform.scale = grown(transform.scale);
            }
            let own = clip.transform().copied().unwrap_or_default();
            let rest = super::picture::smallest_scale(&clip, own.scale);
            let y = if photo_still {
                want.2
            } else {
                f64::from(own.y)
            };
            let scales = clip.keyframes.get("scale").cloned().unwrap_or_default();
            for (param, across) in [("x", true), ("y", false)] {
                for key in clip.keyframes.get_mut(param).into_iter().flatten() {
                    let scale = edit_core::sample(&scales, key.frame).unwrap_or(own.scale);
                    key.value = clamp(f64::from(key.value), f64::from(scale), across);
                }
            }
            if let ClipContent::Video { transform, .. } = &mut clip.content {
                transform.x = clamp(f64::from(own.x), rest, true);
                transform.y = clamp(y, rest, false);
            }
            changed.push(clip);
        }
    }
    let ids: Vec<String> = changed.iter().map(|clip| clip.id.clone()).collect();
    for clip in changed {
        if let Some(own) = project.clips.iter_mut().find(|own| own.id == clip.id) {
            *own = clip;
        }
    }
    json!({ "filled": ids.len(), "clips": ids.iter().take(40).collect::<Vec<_>>() })
}

/// The name of a copy `blur_bars` put behind a sharp picture: this, then the sharp clip's id.
pub const BLUR_PLATE: &str = "Blur plate · ";
/// The bars' blur at a 1080-wide frame.
const BAR_BLUR: f32 = 48.0;

/// The plan's `blur_bars`: a picture of another shape than the frame shown whole and centred over a blurred copy of
/// itself that fills the bars. Its pan and punch-in go; a designed still stays as it is.
pub fn blur_bars(project: &mut Project, only: Option<&[String]>) -> Value {
    let mut chosen: Vec<(Clip, (f64, f64, f64))> = Vec::new();
    let mut under = usize::MAX;
    {
        let view = View::new(project);
        let (width, height) = view.frame();
        for clip in view.clips().filter(|clip| is_video(clip)) {
            let Some(media) = view
                .media(clip)
                .filter(|media| media.kind == MediaKind::Video)
            else {
                continue;
            };
            let (fit, w, h) = view.fit(media);
            let has_bars = w * fit < width - 4.0 || h * fit < height - 4.0;
            let plate = format!("{BLUR_PLATE}{}", clip.id);
            if !has_bars
                || only.is_some_and(|ids| !ids.contains(&clip.id))
                || name(clip).starts_with(BLUR_PLATE)
                || matches!(&clip.content, ClipContent::Video { frame: Some(_), .. })
                || view.clips().any(|other| name(other) == plate)
            {
                continue;
            }
            under = under.min(usize::try_from(view.level(clip)).unwrap_or(0));
            let place = fill(&view, media, borders(media).unwrap_or_default());
            chosen.push((clip.clone(), place));
        }
    }
    if chosen.is_empty() {
        return json!({ "plates": 0, "clips": [] });
    }
    let (plates, blurs) = (project.fresh_id("v"), project.fresh_id("v"));
    for id in [&blurs, &plates] {
        project.tracks.insert(
            under.min(project.tracks.len()),
            Track {
                id: id.clone(),
                kind: TrackKind::Video,
                hidden: false,
                muted: false,
                locked: false,
                subtitles: false,
            },
        );
    }
    let still = |clip: &mut Clip| {
        for param in ["x", "y", "scale"] {
            clip.keyframes.remove(param);
        }
    };
    let mut made = Vec::new();
    let mut spans = Vec::new();
    for (clip, (scale, x, y)) in chosen {
        spans.push((clip.start, clip.end()));
        let mut plate = clip.clone();
        plate.id = project.fresh_id("c");
        plate.track.clone_from(&plates);
        plate.name = Some(format!("{BLUR_PLATE}{}", clip.id));
        plate.link = None;
        still(&mut plate);
        #[allow(clippy::cast_possible_truncation)]
        if let ClipContent::Video { transform, .. } = &mut plate.content {
            (transform.x, transform.y, transform.scale) = (x as f32, y as f32, scale as f32);
            transform.rotation = 0.0;
        }
        project.clips.push(plate);
        if let Some(own) = project.clips.iter_mut().find(|own| own.id == clip.id) {
            still(own);
            if let ClipContent::Video {
                transform, crop, ..
            } = &mut own.content
            {
                *transform = edit_core::Transform::default();
                *crop = edit_core::Crop::default();
            }
        }
        made.push(clip.id);
    }
    #[allow(clippy::cast_precision_loss)]
    let radius = (BAR_BLUR * project.settings.width as f32 / 1080.0).round();
    let mut laid = Vec::new();
    for (start, end) in joined(spans, 0) {
        let id = project.fresh_id("c");
        let blur = json!({ "id": id, "track": blurs, "start": start, "duration": end - start, "name": "Blur bars", "type": "adjustment", "blur": { "radius": radius } });
        if let Ok(clip) = serde_json::from_value(blur) {
            project.clips.push(clip);
            laid.push(id);
        }
    }
    json!({ "plates": made.len(), "clips": made, "blurs": laid })
}

// ------------------------------------------------------------- interrogation

/// A clip's largest scale ÷ the filled frame's.
fn reach(view: &View, clip: &Clip, media: &Media) -> f64 {
    let own = clip.transform().map_or(1.0, |own| own.scale);
    let largest = clip
        .keyframes
        .get("scale")
        .filter(|keys| !keys.is_empty())
        .map_or(own, |keys| {
            keys.iter().map(|key| key.value).fold(f32::MIN, f32::max)
        });
    f64::from(largest) / fill(view, media, borders(media).unwrap_or_default()).0
}

/// An interrogation's opening and bridges, by its sections' parts.
pub fn interrogation(view: &View, parts: &[Section]) -> Vec<Value> {
    let setting = |key: &str, default: f64| {
        crate::addons::setting(view.project, "interrogation-structure", key)
            .and_then(|value| value.as_f64())
            .unwrap_or(default)
    };
    let close = setting("punch_in", CLOSE).min(SUBTLE);
    let share = setting("room_share", ROOM_SHARE);
    let own_lessons = "where the channel's lessons frame it otherwise they win, and are set once so this stops asking (set_addon interrogation-structure punch_in, room_share)";
    let intro: Vec<&Section> = parts
        .iter()
        .filter(|part| part.kind == SectionKind::Intro)
        .collect();
    let mut issues = Vec::new();

    // Teasers too wide or held still. At 1 the channel rests at fill and is asked for nothing.
    let teasers: Vec<(&Clip, &Media)> = view
        .clips()
        .filter(|clip| {
            is_video(clip)
                && view.on_base(clip)
                && intro
                    .iter()
                    .any(|part| clip.start >= part.start && clip.start < part.end)
        })
        .filter_map(|clip| Some((clip, view.media(clip)?)))
        .filter(|(_, media)| media.kind == MediaKind::Video)
        .collect();
    let mut wide: Vec<(&str, f64, bool)> = Vec::new();
    for (clip, media) in teasers.iter().filter(|_| close > 1.0) {
        let mut scales: Vec<i64> = clip
            .keyframes
            .get("scale")
            .into_iter()
            .flatten()
            .map(|key| whole(f64::from(key.value) * 1000.0))
            .collect();
        scales.sort_unstable();
        scales.dedup();
        let (still, closest) = (scales.len() < 2, reach(view, clip, media));
        if still || closest < close - 0.001 {
            wide.push((&clip.id, closest, still));
        }
    }
    if let Some((start, _)) = intro
        .first()
        .map(|part| (part.start, part.end))
        .filter(|_| !wide.is_empty())
    {
        let mut closes: Vec<f64> = wide.iter().map(|one| one.1).collect();
        closes.sort_by(f64::total_cmp);
        issues.push(json!({
            "kind": "teaser_wide",
            "start": start,
            "clips": wide.len(),
            "of": teasers.len(),
            "first": wide.iter().take(8).map(|one| one.0).collect::<Vec<_>>(),
            "closeness_median": closes.get(closes.len() / 2).map(|one| two(*one)),
            "static": wide.iter().filter(|one| one.2).count(),
            "fix": format!("rest at fill and move subtly: a slow push or a punch-in on the line that lands, {close}–{SUBTLE}× the filled frame, x/y on the person questioned, never past what the source holds (zoom_past_source); {own_lessons}"),
        }));
    }

    // The room under a narration: each bridge's share of it that comes close enough.
    let mut rooms: BTreeMap<String, (i64, i64, i64)> = BTreeMap::new();
    for clip in view.clips().filter(|clip| {
        close > 1.0
            && share > 0.0
            && is_video(clip)
            && !view.on_base(clip)
            && name(clip).contains("B-roll:")
    }) {
        let Some(media) = view
            .media(clip)
            .filter(|media| media.kind == MediaKind::Video)
        else {
            continue;
        };
        let want = (close - 0.001) * fill(view, media, borders(media).unwrap_or_default()).0;
        let bridge = CUT_IN.group(name(clip)).unwrap_or(&clip.id).to_owned();
        let own = rooms.entry(bridge).or_insert((0, 0, clip.start));
        for frame in (0..clip.duration).step_by(3) {
            own.1 += 1;
            own.0 += i64::from(View::framing(clip, frame).2 >= want);
        }
        own.2 = own.2.min(clip.start);
    }
    rooms.retain(|_, (near, total, _)| *total > 0 && float(*near) / float(*total) < share);
    if !rooms.is_empty() {
        issues.push(json!({
            "kind": "room_wide",
            "start": rooms.values().map(|one| one.2).min(),
            "bridges": rooms.keys().collect::<Vec<_>>(),
            "fix": format!("the room under a narration moves in a little: at least {}% of each bridge's room time at {close}× the filled frame or more (a subtle push or punch-in on the person questioned, never past what the source holds: zoom_past_source); {own_lessons}", whole(share * 100.0)),
        }));
    }

    // The first hook: the first narration after the first teaser.
    let hook = intro.first().and_then(|first| {
        parts
            .iter()
            .find(|part| part.kind == SectionKind::Broll && part.start >= first.end)
    });
    if let Some(hook) = hook {
        let missing = super::sounds::cut_sounds(view, hook.start);
        if !missing.is_empty() {
            issues.push(json!({ "kind": "hook_unmarked", "at": hook.start, "missing": missing, "fix": "the first cut into the narration is felt: a riser building into it, a hit on it, and the music changing there" }));
        }
    }
    issues.extend(not_introduced(view));

    // Each case's prologue (the narration after its teasers, up to the tape) shows its place on a map.
    for (at, part) in parts.iter().enumerate() {
        let before = at.checked_sub(1).and_then(|at| parts.get(at));
        let is_intro =
            |part: Option<&Section>| part.is_some_and(|part| part.kind == SectionKind::Intro);
        if part.kind != SectionKind::Broll || !is_intro(before) || is_intro(parts.get(at + 1)) {
            continue;
        }
        let mapped = view.clips().any(|clip| {
            is_video(clip)
                && clip.end() > part.start
                && clip.start < part.end
                && view.media(clip).is_some_and(|media| MAP.is(&media.name))
        });
        if !mapped {
            issues.push(json!({ "kind": "prologue_without_map", "start": part.start, "end": part.end, "fix": "map_view of the case's place (tone dark, the building glowing or a dot) with the date and the place named over it: the intro skill's THE MAP" }));
        }
    }

    // Bridges, from the first hook on, that are the room again instead of what's said.
    for part in parts.iter().filter(|part| {
        part.kind == SectionKind::Broll
            && hook.is_some_and(|hook| part.start >= hook.start)
            && view.seconds(part.end - part.start) >= BRIDGE_SECONDS
    }) {
        let spans: Vec<(i64, i64)> = view
            .shown()
            .filter(|clip| clip.start < part.end && clip.end() > part.start && pictures(view, clip))
            .map(|clip| (clip.start.max(part.start), clip.end().min(part.end)))
            .collect();
        let shown: i64 = joined(spans, 0).iter().map(|(from, to)| to - from).sum();
        let share = float(shown) / float(part.end - part.start);
        if share < BRIDGE_PICTURES {
            issues.push(json!({ "kind": "bridge_unillustrated", "start": part.start, "end": part.end, "pictures_share": two(share), "fix": "show what it names as it's said: people (their photo with their name), places (map_view), records and articles, their words (red_quote); collect_images / use_found for what you don't have" }));
        }
    }
    issues
}

/// Whether a clip is a picture of what's said rather than the room.
fn pictures(view: &View, clip: &Clip) -> bool {
    if is_text(clip) {
        return !NO_PICTURE.is(name(clip));
    }
    let (ClipContent::Video { frame, .. }, Some(media)) = (&clip.content, view.media(clip)) else {
        return false;
    };
    media.kind == MediaKind::Image
        || media.effect.is_some()
        || MAP.is(&media.name)
        || GRAPHIC.is(name(clip))
        || (frame.is_some() && !view.on_base(clip))
}

/// The person questioned introduced by a small boxed name beside them, or their photo with the name under it; never
/// big faint letters across the room.
fn not_introduced(view: &View) -> Vec<Value> {
    let scale = f64::from(view.project.settings.height) / 1080.0;
    let mut issues = Vec::new();
    for person in view.project.people.iter().filter(|person| {
        // A voice the transcriber only knows by its role isn't anyone to introduce.
        person.role == "suspect" && !NO_NAME.is(person.name.trim())
    }) {
        let words: Vec<String> = person
            .name
            .split_whitespace()
            .filter(|word| word.chars().count() > 2)
            .map(str::to_lowercase)
            .collect();
        let named = |text: &str| {
            let text = text.to_lowercase();
            words.iter().any(|word| text.contains(word))
        };
        let mut introduced = false;
        let mut faint = Vec::new();
        for clip in view.clips() {
            // On a channel a name callout is an effect: its clip says whose it is.
            if is_video(clip)
                && view.media(clip).is_some_and(|media| media.effect.is_some())
                && named(name(clip))
            {
                introduced = true;
            }
            let ClipContent::Text { style, opacity, .. } = &clip.content else {
                continue;
            };
            if SPOKEN.is(name(clip)) || view.on_subtitles(clip) || !named(text_of(clip)) {
                continue;
            }
            let size = f64::from(style.size);
            introduced |= (size <= 44.0 * scale && style.background.is_some())
                || name(clip).starts_with("File Viewer name");
            if size >= 70.0 * scale && *opacity < 0.85 && style.background.is_none() {
                faint.push(&clip.id);
            }
        }
        if !introduced || !faint.is_empty() {
            issues.push(json!({ "kind": "name_not_introduced", "person": person.name, "faint": faint, "fix": "THE NAME where the narration first names them over the room: their photo beside them with the name and age under it, or with no photo a small black name box beside their head with a thin line from their shoulder; no big faint name" }));
        }
    }
    issues
}
