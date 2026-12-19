//! The rendered frames themselves (picture_scan.ts, #136), beside the checks that only read the timeline: up to eight
//! windows of three frames (spread through the edit, plus coded graphics' middles) drawn small and read as grey.
//! - `rendered_black_frame`, `rendered_black_area`, `rendered_edge_bar`: black the footage under it doesn't explain.
//! - `rendered_frame_pop`: one frame unlike both its neighbours, which are alike.
//! - `graphic_under_footage`: a graphic or words behind an opaque full-frame shot (read off the timeline).
//!
//! The scan runs in the background, once for each state of the picture (a sound moved starts none); until it's done
//! the audit counts the files under its frames as pending. Windows in a transition, a fade, a cut or a black card
//! with words on it aren't looked at, nor the edit's first and last seconds. A dark find is dropped when the source
//! frame under it, through the clip's framing, is as dark: night footage explains itself. It samples, so a fault
//! between windows can be missed.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use edit_core::{BlendMode, Clip, ClipContent, Crop, Media, MediaKind, Project, TrackKind};
use futures_util::StreamExt;
use parking_lot::Mutex;
use serde_json::{json, Value};

use super::view::{float, is_audio, is_text, is_video, opacity_of, source_of, two, View};
use crate::store::Live;
use crate::App;

/// Windows drawn for a scan, and how many of them graphics' middles can take.
const WINDOWS: usize = 8;
const GRAPHICS: usize = 4;
/// The width the frames are read at: small enough to be quick, big enough for bars and boxes.
const WIDE: usize = 160;
/// A pixel under this (of 255) is black; a frame this dark nearly everywhere is a black frame.
const BLACK: u8 = 14;
const BLACK_MEAN: f64 = 7.0;
const BLACK_SHARE: f64 = 0.985;
/// A black box is at least this share of the frame, this much of it filled, and this share of each side.
const AREA_SHARE: f64 = 0.16;
const AREA_FILL: f64 = 0.72;
const AREA_SIDE: f64 = 0.18;
/// An edge run up to this share of the frame is a bar; thicker is a dark picture or a crop.
const BAR_MOST: f64 = 0.14;
/// The longest drawing the frames may take, and reading the footage under one find.
const DRAW_TIME: Duration = Duration::from_secs(60);
const READ_TIME: Duration = Duration::from_secs(10);
/// Source frames read at once (a flagged scan's can be cloud files).
const READS: usize = 4;
/// A scan not over by now never will be (its task died): another is started.
const LONGEST: Duration = Duration::from_secs(300);
/// A scan that failed isn't tried again for this long.
const RETRY: Duration = Duration::from_secs(300);

pub type Window = [i64; 3];

// --------------------------------------------------------------- the timeline

/// A clip's opacity at a timeline frame: its keys and its fades.
#[allow(clippy::cast_precision_loss)]
fn opacity_at(clip: &Clip, frame: i64) -> f64 {
    let local = frame - clip.start;
    let mut opacity = View::keyed(clip, "opacity", local as f32, opacity_of(clip));
    let fade = |done: i64, over: i64| (float(done) / float(over + 1)).clamp(0.0, 1.0);
    if clip.fade_in > 0 {
        opacity = opacity.min(fade(local + 1, clip.fade_in));
    }
    if clip.fade_out > 0 {
        opacity = opacity.min(fade(clip.duration - local, clip.fade_out));
    }
    opacity
}

fn is_graphic(view: &View, clip: &Clip) -> bool {
    is_video(clip) && view.media(clip).is_some_and(|media| media.effect.is_some())
}

/// The first stretch of three frames or more of [from, to) where the clip is opaque.
fn opaque(clip: &Clip, from: i64, to: i64) -> Option<(i64, i64)> {
    let mut start = None;
    for frame in from..=to {
        let solid = frame < to && opacity_at(clip, frame) >= 0.9;
        match start {
            None if solid => start = Some(frame),
            Some(since) if !solid => {
                if frame - since >= 3 {
                    return Some((since, frame));
                }
                start = None;
            }
            _ => {}
        }
    }
    None
}

/// Graphics and words nobody can see: an opaque full-frame shot is on a track above them.
pub fn under_footage(view: &View) -> Vec<Value> {
    let normal = |clip: &Clip| matches!(&clip.content, ClipContent::Video { blend, .. } if *blend == BlendMode::Normal);
    let covers: Vec<&Clip> = view
        .shown()
        .filter(|clip| {
            view.is_footage(clip)
                && normal(clip)
                && opacity_of(clip) >= 0.9
                && crate::house_rules::fills_frame(view.project, clip)
        })
        .collect();
    let mut out = Vec::new();
    for clip in view
        .shown()
        .filter(|clip| is_text(clip) || is_graphic(view, clip))
    {
        // A dissolve or a fade over a graphic is meant to show it through: only an opaque stretch hides it.
        let hidden = covers
            .iter()
            .filter(|cover| view.level(cover) > view.level(clip))
            .find_map(|cover| {
                let span = opaque(
                    cover,
                    clip.start.max(cover.start),
                    clip.end().min(cover.end()),
                )?;
                Some((cover.id.as_str(), span))
            });
        if let Some((over, (start, end))) = hidden {
            out.push(json!({ "kind": "graphic_under_footage", "clip": clip.id, "over": over, "start": start, "end": end, "fix": "move the graphic or text onto a track above the footage (or the footage below it): it is behind an opaque full-frame picture here, so nobody can see it" }));
        }
    }
    out
}

/// The windows across the timeline and at graphics' middles.
pub fn windows(view: &View) -> Vec<Window> {
    let total = view.total;
    if total < 3 {
        return Vec::new();
    }
    let coded = view
        .project
        .media
        .iter()
        .filter(|media| media.effect.is_some());
    let spread = WINDOWS - coded.count().min(GRAPHICS);
    let middle = |frame: i64| frame.clamp(1, total - 2);
    let parts = i64::try_from(spread).unwrap_or(1);
    let mut centres: Vec<i64> = (0..parts)
        .map(|at| middle((2 * at + 1) * total / (2 * parts)))
        .collect();
    let mut graphics: Vec<&Clip> = view.shown().filter(|clip| is_graphic(view, clip)).collect();
    graphics.sort_by_key(|clip| clip.start);
    for clip in graphics
        .iter()
        .step_by(graphics.len().div_ceil(GRAPHICS).max(1))
    {
        let at = middle(clip.start + clip.duration / 2);
        if centres.iter().all(|one| (one - at).abs() >= 3) {
            centres.push(at);
        }
    }
    centres.truncate(WINDOWS);
    centres.into_iter().map(|at| [at - 1, at, at + 1]).collect()
}

/// Whether a fade or an opacity move of the clip touches [from, to).
fn fading(clip: &Clip, from: i64, to: i64) -> bool {
    let touches = |start: i64, end: i64| from < end && start < to;
    if clip.fade_in > 0 && touches(clip.start, clip.start + clip.fade_in + 1)
        || clip.fade_out > 0 && touches(clip.end() - clip.fade_out - 1, clip.end())
    {
        return true;
    }
    if clip
        .keyframes
        .get("opacity")
        .is_none_or(|keys| keys.len() < 2)
    {
        return false;
    }
    let still = |frame: i64| opacity_at(clip, frame.clamp(clip.start, clip.end() - 1));
    let values = [
        still(from),
        still(i64::midpoint(from, to - 1)),
        still(to - 1),
    ];
    let most = values.iter().copied().fold(f64::MIN, f64::max);
    let least = values.iter().copied().fold(f64::MAX, f64::min);
    most - least > 0.02
}

/// A dark design: black, or a darkening adjustment, with words meant to be read over it.
fn black_card(view: &View, frame: i64) -> bool {
    let on = |clip: &&Clip| frame >= clip.start && frame < clip.end();
    let keyed = |clip: &Clip, param: &str| -> Vec<f32> {
        let keys = clip.keyframes.get(param);
        keys.map(|keys| keys.iter().map(|key| key.value).collect())
            .unwrap_or_default()
    };
    view.shown()
        .filter(on)
        .any(|clip| is_text(clip) && opacity_at(clip, frame) > 0.2)
        && view
            .shown()
            .filter(on)
            .filter(|clip| opacity_at(clip, frame) >= 0.5)
            .any(|clip| match &clip.content {
                ClipContent::Solid {
                    fill: edit_core::Rgba([r, g, b, a]),
                    ..
                } => r.max(*g).max(*b) <= 0.06 && *a >= 0.9,
                ClipContent::Adjustment { grade, .. } => {
                    let least = keyed(clip, "exposure")
                        .into_iter()
                        .fold(grade.exposure, f32::min);
                    let most = keyed(clip, "vignette")
                        .into_iter()
                        .fold(grade.vignette, f32::max);
                    least <= -0.45 || most >= 0.35
                }
                _ => false,
            })
}

/// Whether a window is black, a flash or a cut on purpose (or the edit's first or last second).
pub fn skipped(view: &View, [from, middle, to]: Window) -> bool {
    let second = view.frames(1.0).max(1);
    if from <= second || to >= view.total - second {
        return true;
    }
    view.shown().filter(|clip| !is_audio(clip)).any(|clip| {
        (clip.start - middle).abs() <= 1
            || (clip.end() - middle).abs() <= 1
            || (from < clip.end()
                && clip.start <= to
                && (super::transitions::is_one(view, clip) || fading(clip, from, to + 1)))
    }) || black_card(view, middle)
}

/// The files drawn in the windows.
fn under<'a>(view: &View<'a>, windows: &[Window]) -> Vec<&'a Media> {
    let mut found: BTreeMap<&str, &Media> = BTreeMap::new();
    for clip in view.shown().filter(|clip| is_video(clip)) {
        let drawn = |[from, _, to]: &Window| *from < clip.end() && clip.start <= *to;
        if let Some(media) = view.media(clip).filter(|_| windows.iter().any(drawn)) {
            found.insert(&media.name, media);
        }
    }
    found.into_values().collect()
}

// ----------------------------------------------------------------- the pixels

/// A frame as grey pixels.
pub struct Grey {
    pub pixels: Vec<u8>,
    pub wide: usize,
    pub high: usize,
}

/// A part of the frame, its sides as shares of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Region {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

pub const WHOLE: Region = Region {
    x0: 0.0,
    y0: 0.0,
    x1: 1.0,
    y1: 1.0,
};

/// Dark pixels found in one frame, before the footage under them is looked at.
#[derive(Clone, Debug, PartialEq)]
pub struct Dark {
    pub kind: &'static str,
    pub frame: i64,
    pub region: Region,
    pub mean: f64,
    /// A black box's share of the frame, or the side a bar is on.
    pub share: f64,
    pub side: &'static str,
}

#[allow(clippy::cast_precision_loss)]
fn of(part: usize, whole: usize) -> f64 {
    part as f64 / whole.max(1) as f64
}

fn mean(pixels: impl Iterator<Item = u8> + Clone) -> f64 {
    let sum: usize = pixels.clone().map(usize::from).sum();
    of(sum, pixels.count())
}

impl Grey {
    /// A drawn frame, brought down to `WIDE` by averaging.
    pub fn of_image(image: &edit_engine::render::RgbaImage) -> Self {
        let size = |value: u32| usize::try_from(value).unwrap_or(0).max(1);
        let (w, h) = (size(image.width), size(image.height));
        let wide = WIDE.min(w);
        let high = (h * wide / w).max(2).min(h);
        let mut pixels = Vec::with_capacity(wide * high);
        for y in 0..high {
            let rows = (y * h / high)..((y + 1) * h / high);
            for x in 0..wide {
                let columns = (x * w / wide)..((x + 1) * w / wide);
                let (mut sum, mut count) = (0usize, 0usize);
                for row in rows.clone() {
                    let at = (row * w + columns.start) * 4..(row * w + columns.end) * 4;
                    for pixel in image.pixels.get(at).unwrap_or_default().as_chunks::<4>().0 {
                        let [r, g, b, _] = pixel;
                        sum +=
                            usize::from(*r) * 299 + usize::from(*g) * 587 + usize::from(*b) * 114;
                        count += 1000;
                    }
                }
                pixels.push(u8::try_from(sum / count.max(1)).unwrap_or(u8::MAX));
            }
        }
        Self { pixels, wide, high }
    }

    fn at(&self, x: usize, y: usize) -> u8 {
        self.pixels
            .get(y * self.wide + x)
            .copied()
            .unwrap_or(u8::MAX)
    }

    fn row(&self, y: usize) -> impl Iterator<Item = u8> + Clone + '_ {
        (0..self.wide).map(move |x| self.at(x, y))
    }

    fn column(&self, x: usize) -> impl Iterator<Item = u8> + Clone + '_ {
        (0..self.high).map(move |y| self.at(x, y))
    }

    /// The mean of a part of it.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn mean_in(&self, region: Region) -> f64 {
        let span = |from: f64, to: f64, size: usize| {
            (from * size as f64).floor().max(0.0) as usize
                ..((to * size as f64).ceil() as usize).min(size)
        };
        let (xs, ys) = (
            span(region.x0, region.x1, self.wide),
            span(region.y0, region.y1, self.high),
        );
        mean(ys.flat_map(move |y| xs.clone().map(move |x| self.at(x, y))))
    }

    /// The thickest bar along an edge: rows or columns all one black or dark grey.
    pub fn edge_bar(&self) -> Option<(&'static str, f64)> {
        fn flat(line: impl Iterator<Item = u8> + Clone) -> bool {
            let middle = mean(line.clone());
            let count = line.clone().count().max(1);
            let off: f64 = line.map(|one| (f64::from(one) - middle).powi(2)).sum();
            // A little variance is the encoder's, not a picture's.
            middle < 95.0 && off * of(1, count) < 120.0
        }
        let (w, h) = (self.wide, self.high);
        let run = |size: usize, dark: &dyn Fn(usize) -> bool| {
            of((0..size).take_while(|at| dark(*at)).count(), size)
        };
        let mut found = [
            ("left", run(w, &|at| flat(self.column(at)))),
            ("right", run(w, &|at| flat(self.column(w - 1 - at)))),
            ("top", run(h, &|at| flat(self.row(at)))),
            ("bottom", run(h, &|at| flat(self.row(h - 1 - at)))),
        ];
        found.sort_by(|a, b| b.1.total_cmp(&a.1));
        found
            .into_iter()
            .find(|(_, share)| *share > 0.002 && *share <= BAR_MOST + 1e-9)
    }

    /// The largest black patch that's a box: its share of the frame and where it is.
    pub fn black_area(&self) -> Option<(f64, Region)> {
        let (w, h) = (self.wide, self.high);
        let mut seen = vec![false; self.pixels.len()];
        let mut best: Option<(f64, Region)> = None;
        for start in 0..self.pixels.len() {
            let mut stack = vec![start];
            let (mut count, mut left, mut top, mut right, mut bottom) = (0, w, h, 0, 0);
            while let Some(at) = stack.pop() {
                let (x, y) = (at % w, at / w);
                let Some(new) = seen.get_mut(at).filter(|seen| !**seen) else {
                    continue;
                };
                if self.at(x, y) >= BLACK {
                    continue;
                }
                *new = true;
                count += 1;
                (left, right) = (left.min(x), right.max(x));
                (top, bottom) = (top.min(y), bottom.max(y));
                if x > 0 {
                    stack.push(at - 1);
                }
                if x + 1 < w {
                    stack.push(at + 1);
                }
                if y > 0 {
                    stack.push(at - w);
                }
                if y + 1 < h {
                    stack.push(at + w);
                }
            }
            if count == 0 {
                continue;
            }
            let (across, down) = (right + 1 - left, bottom + 1 - top);
            let share = of(count, w * h);
            let boxy = of(count, across * down) >= AREA_FILL
                && of(across, w) >= AREA_SIDE
                && of(down, h) >= AREA_SIDE;
            if share >= AREA_SHARE && boxy && best.is_none_or(|(most, _)| share > most) {
                let region = Region {
                    x0: of(left, w),
                    y0: of(top, h),
                    x1: of(right + 1, w),
                    y1: of(bottom + 1, h),
                };
                best = Some((share, region));
            }
        }
        best
    }
}

/// The share of pixels that differ plainly between two frames.
pub fn difference(a: &Grey, b: &Grey) -> f64 {
    let pairs = a.pixels.iter().zip(&b.pixels);
    let count = pairs.len();
    of(pairs.filter(|(a, b)| a.abs_diff(**b) > 35).count(), count)
}

pub type Frames = BTreeMap<i64, Grey>;

/// Every black frame, black box and edge bar in the frames.
pub fn dark(frames: &Frames) -> Vec<Dark> {
    let mut out = Vec::new();
    for (&frame, grey) in frames {
        let middle = mean(grey.pixels.iter().copied());
        let black = grey.pixels.iter().filter(|one| **one < BLACK).count();
        if middle < BLACK_MEAN && of(black, grey.pixels.len()) >= BLACK_SHARE {
            out.push(Dark {
                kind: "rendered_black_frame",
                frame,
                region: WHOLE,
                mean: middle,
                share: 1.0,
                side: "",
            });
            continue;
        }
        if let Some((share, region)) = grey.black_area() {
            out.push(Dark {
                kind: "rendered_black_area",
                frame,
                region,
                mean: grey.mean_in(region),
                share,
                side: "",
            });
        }
        if let Some((side, share)) = grey.edge_bar() {
            let region = match side {
                "left" => Region { x1: share, ..WHOLE },
                "right" => Region {
                    x0: 1.0 - share,
                    ..WHOLE
                },
                "top" => Region { y1: share, ..WHOLE },
                _ => Region {
                    y0: 1.0 - share,
                    ..WHOLE
                },
            };
            out.push(Dark {
                kind: "rendered_edge_bar",
                frame,
                region,
                mean: grey.mean_in(region),
                share,
                side,
            });
        }
    }
    out
}

/// One issue a kind, with the frames it's on.
pub fn grouped(found: &[Dark]) -> Vec<Value> {
    let mut out = Vec::new();
    for (kind, fix) in [
        ("rendered_black_frame", "look at the frame and the timeline there: fill the gap with the neighbouring shot or remove it; if it is a transition, keep it above black rather than fully black"),
        ("rendered_black_area", "a large hard black rectangle covers the rendered picture: look at the frame, find the tile, blur, placeholder or uncovered gap causing it, and replace or remove it"),
        ("rendered_edge_bar", "the rendered frame has a thin black edge bar: fill the frame (fill_frame) or crop/scale the picture causing it rather than leaving the bar"),
    ] {
        let own: Vec<&Dark> = found.iter().filter(|one| one.kind == kind).collect();
        let worst = if kind == "rendered_black_area" {
            own.iter().copied().max_by(|a, b| a.share.total_cmp(&b.share))
        } else {
            own.first().copied()
        };
        let Some(worst) = worst else {
            continue;
        };
        let frames: Vec<i64> = own.iter().map(|one| one.frame).take(12).collect();
        let mut issue = json!({ "kind": kind, "start": worst.frame, "frames": frames, "count": own.len(), "fix": fix });
        if let Some(fields) = issue.as_object_mut() {
            match kind {
                "rendered_black_area" => fields.insert("share".into(), json!(two(worst.share))),
                "rendered_edge_bar" => fields.insert("side".into(), json!(worst.side)),
                _ => None,
            };
        }
        out.push(issue);
    }
    out
}

/// One frame unlike both its neighbours while they're alike: a flicker, not a cut or a camera moving.
pub fn pops(frames: &Frames, windows: &[Window]) -> Vec<Value> {
    let mut out = Vec::new();
    for [a, b, c] in windows {
        let (Some(first), Some(own), Some(last)) = (frames.get(a), frames.get(b), frames.get(c))
        else {
            continue;
        };
        let (before, after) = (difference(first, own), difference(own, last));
        let across = difference(first, last);
        let least = before.min(after);
        if least > 0.08 && least > across * 2.5 {
            out.push(json!({ "kind": "rendered_frame_pop", "start": b, "before": two(before), "after": two(after), "neighbours": two(across), "fix": "one rendered frame flickers away from the frames on both sides: look there and fix the graphic or effect frame (often a missing tile, font or first/last-frame state), never export the single-frame pop" }));
        }
    }
    out
}

// ---------------------------------------------------------- the footage under it

/// The topmost footage or picture drawn at `frame`, and the source second it plays (a coded graphic has no source).
fn source_at<'a>(view: &View<'a>, frame: i64) -> Option<(&'a Clip, &'a Media, f64)> {
    let clip = view
        .shown()
        .filter(|clip| is_video(clip) && frame >= clip.start && frame < clip.end())
        .filter(|clip| opacity_at(clip, frame) > 0.05)
        .filter(|clip| {
            view.media(clip).is_some_and(|media| {
                media.effect.is_none()
                    && matches!(media.kind, MediaKind::Video | MediaKind::Image)
                    && media.width > 0
                    && media.height > 0
            })
        })
        .max_by_key(|clip| view.level(clip))?;
    let (source_in, speed) = source_of(clip)?;
    let time = source_in + view.seconds(frame - clip.start) * speed.max(0.05);
    Some((clip, view.media(clip)?, time))
}

/// Whether the source picture under a find is dark enough to be it. The find is mapped back through the clip's crop,
/// size, turn and place; where that leaves the source, the black is uncovered. Shake is left out: it's noise, and
/// this only drops false finds.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub fn explained(view: &View, clip: &Clip, media: &Media, source: &Grey, found: &Dark) -> bool {
    const STEPS: u8 = 9;
    let ClipContent::Video { crop, .. } = &clip.content else {
        return false;
    };
    let Crop {
        left,
        right,
        top,
        bottom,
        ..
    } = *crop;
    let local = found.frame - clip.start;
    let key = |param: &str, own: f32| View::keyed(clip, param, local as f32, own);
    let (left, right) = (key("crop.left", left), key("crop.right", right));
    let (top, bottom) = (key("crop.top", top), key("crop.bottom", bottom));
    let (x, y, scale) = View::framing(clip, local);
    let turn = key("rotation", clip.transform().map_or(0.0, |own| own.rotation)).to_radians();
    let (sin, cos) = turn.sin_cos();
    let (fit, width, height) = view.fit(media);
    let scale = scale.max(0.01);
    let (width, height) = (width * fit * scale, height * fit * scale);
    let shift = ((left - right) / 2.0 * width, (top - bottom) / 2.0 * height);
    let centre = (
        x + shift.0 * cos - shift.1 * sin,
        y + shift.0 * sin + shift.1 * cos,
    );
    let kept = (
        (1.0 - left - right).max(0.01),
        (1.0 - top - bottom).max(0.01),
    );
    let frame = view.frame();
    let (mut inside, mut sum) = (0u32, 0.0);
    for step in 0..STEPS * STEPS {
        let along = |step: u8, from: f64, to: f64| {
            from + (f64::from(step) + 0.5) / f64::from(STEPS) * (to - from)
        };
        let dx = (along(step % STEPS, found.region.x0, found.region.x1) - 0.5) * frame.0 - centre.0;
        let dy = (along(step / STEPS, found.region.y0, found.region.y1) - 0.5) * frame.1 - centre.1;
        let across = (dx * cos + dy * sin) / (width * kept.0).max(1.0) + 0.5;
        let down = (dy * cos - dx * sin) / (height * kept.1).max(1.0) + 0.5;
        if !(0.0..1.0).contains(&across) || !(0.0..1.0).contains(&down) {
            continue;
        }
        let (u, v) = (left + across * kept.0, top + down * kept.1);
        inside += 1;
        let at =
            |share: f64, size: usize| ((share * size as f64) as usize).min(size.saturating_sub(1));
        sum += f64::from(source.at(at(u, source.wide), at(v, source.high)));
    }
    // Darker than the file is a grade or a vignette; a black box over bright footage is neither.
    let covered = f64::from(inside) / f64::from(STEPS * STEPS);
    covered >= 0.55 && sum / f64::from(inside.max(1)) <= found.mean * 1.8 + 10.0
}

/// One source frame as grey, or nothing when it can't be read.
async fn source_frame(media: &Media, time: f64) -> Option<Grey> {
    let high = usize::try_from(u64::from(media.height) * 160 / u64::from(media.width.max(1)))
        .ok()?
        .max(2);
    let at = if media.kind == MediaKind::Image {
        0.0
    } else {
        time.max(0.0)
    };
    let mut command = tokio::process::Command::from(edit_engine::util::ffmpeg_command());
    command
        .args([
            "-hide_banner",
            "-nostdin",
            "-v",
            "error",
            "-ss",
            &format!("{at:.3}"),
            "-i",
            &media.path,
        ])
        .args([
            "-frames:v",
            "1",
            "-vf",
            &format!("scale={WIDE}:{high},format=gray"),
            "-f",
            "rawvideo",
            "-",
        ])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let read = tokio::time::timeout(READ_TIME, command.output())
        .await
        .ok()?
        .ok()?;
    let mut pixels = read.stdout;
    if pixels.len() < WIDE * high {
        return None;
    }
    pixels.truncate(WIDE * high);
    Some(Grey {
        pixels,
        wide: WIDE,
        high,
    })
}

/// The finds the footage under them doesn't explain.
async fn unexplained(project: &Project, found: Vec<Dark>) -> Vec<Dark> {
    let view = View::new(project);
    let mut kept = Vec::new();
    let mut looked = futures_util::stream::iter(found.into_iter().map(|one| {
        let under = source_at(&view, one.frame);
        async move {
            let source = match under {
                Some((_, media, time)) => source_frame(media, time).await,
                None => None,
            };
            (one, under, source)
        }
    }))
    .buffered(READS);
    while let Some((one, under, source)) = looked.next().await {
        let dark = under
            .zip(source)
            .is_some_and(|((clip, media, _), source)| explained(&view, clip, media, &source, &one));
        if !dark {
            kept.push(one);
        }
    }
    kept
}

// ---------------------------------------------------------------------- scans

enum State {
    Running(Instant),
    Done(Vec<Value>),
    Failed(Instant),
}

/// The last scan of each project: the picture it was of, and how it stands.
static SCANS: LazyLock<Mutex<HashMap<String, (u64, State)>>> = LazyLock::new(Mutex::default);

/// Everything that changes what the timeline draws.
fn signature(project: &Project) -> u64 {
    let mut key = DefaultHasher::new();
    let mut add = |value: Option<String>| value.hash(&mut key);
    add(serde_json::to_string(&project.settings).ok());
    for track in project
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video)
    {
        add(Some(format!("{} {}", track.id, track.hidden)));
    }
    for clip in project.clips.iter().filter(|clip| !is_audio(clip)) {
        add(serde_json::to_string(clip).ok());
    }
    let used: BTreeSet<&str> = project
        .clips
        .iter()
        .filter(|clip| is_video(clip))
        .filter_map(Clip::media_id)
        .collect();
    for media in used.iter().filter_map(|id| project.media(id)) {
        add(Some(format!(
            "{} {} {:?} {:?} {:?}",
            media.id, media.path, media.effect, media.effect_key, media.masks
        )));
    }
    key.finish()
}

async fn scan(app: &Arc<App>, live: &Live, windows: &[Window]) -> Result<Vec<Value>, String> {
    let wanted: BTreeSet<i64> = windows.iter().flatten().copied().collect();
    let wanted: Vec<i64> = wanted.into_iter().collect();
    let drawing = crate::render::frames_with_effects(app, live, wanted.clone(), 320);
    let (images, _) = tokio::time::timeout(DRAW_TIME, drawing)
        .await
        .map_err(|_| {
            format!(
                "drawing the sampled frames took over {} s",
                DRAW_TIME.as_secs()
            )
        })??;
    if images.len() != wanted.len() {
        return Err(format!(
            "drew {} of {} sampled frames",
            images.len(),
            wanted.len()
        ));
    }
    let own = windows.to_vec();
    let (found, popped) = crate::mcp::tools::common::blocking(move || {
        let frames: Frames = wanted
            .into_iter()
            .zip(images.iter().map(Grey::of_image))
            .collect();
        Ok((dark(&frames), pops(&frames, &own)))
    })
    .await?;
    let mut out = grouped(&unexplained(&live.project, found).await);
    out.extend(popped);
    Ok(out)
}

/// What the last scan of this picture found, and the files under its frames while it's still being made. `live`: the
/// revision to scan when none has been (None for a plan's unsaved copy, which is never scanned).
pub fn issues(app: &Arc<App>, view: &View, live: Option<&Live>) -> (Vec<Value>, Vec<String>) {
    let key = signature(view.project);
    let windows: Vec<Window> = windows(view)
        .into_iter()
        .filter(|one| !skipped(view, *one))
        .collect();
    let media = under(view, &windows);
    let names = || {
        media
            .iter()
            .take(8)
            .map(|media| media.name.clone())
            .collect()
    };
    let mut scans = SCANS.lock();
    match scans.get(&view.project.id) {
        Some((of, State::Done(found))) if *of == key => return (found.clone(), Vec::new()),
        Some((of, State::Running(since))) if *of == key && since.elapsed() < LONGEST => {
            return (Vec::new(), names())
        }
        Some((of, State::Failed(at))) if *of == key && at.elapsed() < RETRY => {
            return Default::default()
        }
        _ => {}
    }
    // Footage that isn't here draws as black: nothing to learn from looking.
    let there = media.iter().all(|media| super::reading::readable(media));
    let (Some(live), Ok(runtime)) = (live.cloned(), tokio::runtime::Handle::try_current()) else {
        return Default::default();
    };
    if windows.is_empty() || !there {
        return Default::default();
    }
    let id = view.project.id.clone();
    scans.insert(id.clone(), (key, State::Running(Instant::now())));
    drop(scans);
    let app = Arc::clone(app);
    runtime.spawn(async move {
        let state = match scan(&app, &live, &windows).await {
            Ok(found) => State::Done(found),
            Err(error) => {
                crate::diag::warn("picture scan", &format!("{id}: {error}"));
                State::Failed(Instant::now())
            }
        };
        let mut scans = SCANS.lock();
        if scans.get(&id).is_some_and(|(of, _)| *of == key) {
            scans.insert(id, (key, state));
        }
    });
    (Vec::new(), names())
}
