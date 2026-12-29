//! Blurs sized to what they hide, and gone with the shot they hide it in (blur_size.ts, pointers.ts). Still region
//! blurs (a box or an oval that stays put; a tracked one is sized to what it follows):
//! - `blur_too_big`: wider than `WIDE` or taller than `TALL` of the frame, or over `AREA` of it.
//! - `blur_heavy`: a stretch where they cover more than `HEAVY` of the picture together.
//! - `blur_over_face`, `blur_over_graphic`: a logo or label cover over a face in the footage beneath it, or over our
//!   own text or picture.
//!
//! And what points at someone or follows them: `pointer_off_target` (a callout or spotlight up past its shot's cut),
//! `blur_off_shot` (a tracked blur that stays put across one).
//!
//! `bind` is a plan's own rule: a box blur laid over a picture that moves (a card sliding in, a push) moves with it and
//! is cut to its edges.

use crate::patterns::PatternExt as _;
use std::collections::BTreeSet;

use edit_core::{BlurPurpose, BlurShape, BlurStyle, Clip, ClipContent, MediaKind, Project};
use serde_json::{json, Value};

use super::onscreen::Files;
use super::view::{float, name, pattern, two, whole, View};
use crate::speaker_captions::RATE;

pub const WIDE: f64 = 0.75;
pub const TALL: f64 = 0.35;
pub const AREA: f64 = 0.2;
pub const HEAVY: f64 = 0.25;
/// Cells across and down the frame the covered share is measured on.
const GRID: (i32, i32) = (64, 36);

/// x0, y0, x1, y1 in project pixels from the frame's centre.
pub type Rect = [f64; 4];

pattern!(LOGO, r"(?i)logo|watermark|mark blur");
pattern!(LABEL, r"(?i)label|subtitle|text blur|burned-in");
pattern!(CHILD, r"(?i)child");
pattern!(FACE, r"(?i)face|censor|redaction");

pattern!(
    PRIVATE,
    r"(?i)\b(names?|address|numbers?|plates?|phones?|e-?mails?|schools?|house|homes?|street|town|posters?|notepad|licen[cs]es?|birth|dob|ssn|private|privacy)\b"
);

/// A cover that has to stay: a blur of the whole frame is the backdrop our words stand on, and one named for what
/// identifies someone hides it on purpose (79 of one edit's flags before its share, #310).
fn meant(view: &View, clip: &Clip, rect: Rect) -> bool {
    let (width, height) = view.frame();
    let frame = [-width / 2.0, -height / 2.0, width / 2.0, height / 2.0];
    // A clip the agent left unnamed says what it is in its id ("plate_a").
    let said = format!("{} {}", name(clip), clip.id).replace('_', " ");
    share(frame, rect) >= 0.9 || PRIVATE.is(&said)
}

/// What a cover is for: its own `purpose`, else what its name says (older projects have no such field).
pub fn purpose(clip: &Clip) -> Option<BlurPurpose> {
    if let ClipContent::Adjustment { blur, .. } = &clip.content {
        if blur.purpose.is_some() {
            return blur.purpose;
        }
    }
    [
        (&LOGO, BlurPurpose::Logo),
        (&LABEL, BlurPurpose::Label),
        (&CHILD, BlurPurpose::Child),
        (&FACE, BlurPurpose::Face),
    ]
    .into_iter()
    .find(|(says, _)| says.is(name(clip)))
    .map(|(_, purpose)| purpose)
}

pub fn covers_a_mark(clip: &Clip) -> bool {
    matches!(purpose(clip), Some(BlurPurpose::Logo | BlurPurpose::Label))
}

/// A blur's box at a timeline frame, its tracking followed; `None` where it isn't up or has no strength.
#[allow(clippy::cast_precision_loss)]
pub fn box_at(view: &View, clip: &Clip, frame: i64) -> Option<Rect> {
    let ClipContent::Adjustment { blur, .. } = &clip.content else {
        return None;
    };
    if !(clip.start..clip.end()).contains(&frame) {
        return None;
    }
    let local = (frame - clip.start) as f32;
    let at = |param: &str, base: f32| View::keyed(clip, param, local, base);
    if at("blur", blur.radius) <= 0.0 && blur.mosaic <= 0.0 && blur.style != BlurStyle::Smooth {
        return None;
    }
    let (width, height) = (at("blur.width", blur.width), at("blur.height", blur.height));
    if width <= 0.0 || height <= 0.0 {
        let (w, h) = view.frame();
        return Some([-w / 2.0, -h / 2.0, w / 2.0, h / 2.0]);
    }
    let (x, y) = (at("blur.x", blur.x), at("blur.y", blur.y));
    Some(around(x, y, width, height))
}

pub fn around(x: f64, y: f64, width: f64, height: f64) -> Rect {
    [
        x - width / 2.0,
        y - height / 2.0,
        x + width / 2.0,
        y + height / 2.0,
    ]
}

pub fn area([x0, y0, x1, y1]: Rect) -> f64 {
    (x1 - x0).max(0.0) * (y1 - y0).max(0.0)
}

/// How much of `what` `cover` covers.
pub fn share(what: Rect, cover: Rect) -> f64 {
    let both = [
        what[0].max(cover[0]),
        what[1].max(cover[1]),
        what[2].min(cover[2]),
        what[3].min(cover[3]),
    ];
    area(both) / area(what).max(1.0)
}

/// The frame box a picture takes at `frame`, or our own words do.
#[allow(clippy::cast_precision_loss)]
fn drawn_at(view: &View, clip: &Clip, frame: i64) -> Option<Rect> {
    let (x, y, scale) = View::framing(clip, frame - clip.start);
    match &clip.content {
        ClipContent::Text { text, style, .. } => {
            let (w, h) = crate::captions_core::caption_size(text, style);
            let sized = if style.size > 0.0 {
                View::keyed(clip, "size", (frame - clip.start) as f32, style.size)
                    / f64::from(style.size)
            } else {
                1.0
            };
            let by = scale * sized;
            Some(around(x, y, f64::from(w) * by, f64::from(h) * by))
        }
        ClipContent::Video { .. } => {
            let (fit, w, h) = view.fit(view.media(clip)?);
            Some(around(x, y, w * fit * scale, h * fit * scale))
        }
        _ => None,
    }
}

/// A still region blur's largest box, as shares of the frame from its top left.
fn still_box(view: &View, clip: &Clip) -> Option<Rect> {
    let ClipContent::Adjustment { blur, .. } = &clip.content else {
        return None;
    };
    let moves = |param: &str| {
        clip.keyframes
            .get(param)
            .is_some_and(|keys| !keys.is_empty())
    };
    if blur.is_off() || moves("blur.x") || moves("blur.y") {
        return None;
    }
    let most = |param: &str, base: f32| {
        let keys = clip.keyframes.get(param).into_iter().flatten();
        f64::from(keys.map(|key| key.value).fold(base, f32::max))
    };
    let (width, height) = (
        most("blur.width", blur.width),
        most("blur.height", blur.height),
    );
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let (w, h) = view.frame();
    Some(around(
        0.5 + f64::from(blur.x) / w,
        0.5 + f64::from(blur.y) / h,
        width / w,
        height / h,
    ))
}

/// Share of the frame the boxes cover together.
fn covered(boxes: &[Rect]) -> f64 {
    let (columns, rows) = GRID;
    let on = (0..rows * columns)
        .filter(|at| {
            let x = (f64::from(at % columns) + 0.5) / f64::from(columns);
            let y = (f64::from(at / columns) + 0.5) / f64::from(rows);
            boxes
                .iter()
                .any(|b| x >= b[0] && x < b[2] && y >= b[1] && y < b[3])
        })
        .count();
    #[allow(clippy::cast_precision_loss)]
    let on = on as f64;
    on / f64::from(rows * columns)
}

/// Blurs bigger than what they hide, and covers over a face (as `files` has found them) or our own graphics.
pub fn issues(view: &View, files: &Files) -> Vec<Value> {
    let mut issues = Vec::new();
    let still: Vec<(&Clip, Rect)> = view
        .shown()
        .filter_map(|clip| Some((clip, still_box(view, clip)?)))
        .collect();
    let (width, height) = view.frame();
    for (clip, rect) in &still {
        let (w, h) = (rect[2] - rect[0], rect[3] - rect[1]);
        if w > WIDE || h > TALL || w * h > AREA {
            issues.push(json!({
                "kind": "blur_too_big",
                "clip": clip.id,
                "start": clip.start,
                "size": format!("{}×{} px, {}% × {}% of the frame", whole(w * width), whole(h * height), whole(w * 100.0), whole(h * 100.0)),
                "fix": "size it to the text or mark it covers with a small margin (look at the frame), or remove the overlay from the footage with clean_footage instead",
            }));
        }
    }
    issues.extend(heavy(&still));
    for cover in view.shown().filter(|clip| {
        matches!(clip.content, ClipContent::Adjustment { .. }) && covers_a_mark(clip)
    }) {
        let level = view.level(cover);
        if box_at(view, cover, cover.start + cover.duration / 2)
            .is_some_and(|rect| !meant(view, cover, rect))
        {
            issues.push(json!({"kind":"source_mark_blurred","clip":cover.id,"start":cover.start,
                "fix":"Check the covered mark. Prefer clean_footage in short sections, preserving the camera stamp. Keep a tight blur only when removal fails or privacy requires it."}));
        }
        if let Some((footage, at)) = over_face(view, files, cover, level) {
            issues.push(json!({
                "kind": "blur_over_face", "clip": cover.id, "start": cover.start, "at": at, "over": footage,
                "fix": "this logo/label blur overlaps a face: shrink or move it to the mark or words it covers (a face cover needs purpose face or child in track_region)",
            }));
        }
        if let Some((graphic, at)) = over_graphic(view, cover, level) {
            issues.push(json!({
                "kind": "blur_over_graphic", "clip": cover.id, "start": cover.start, "at": at, "over": graphic,
                "fix": "this logo/label blur overlaps our own text or graphic underneath it: shrink or move the blur, or put our graphic on a lane above it",
            }));
        }
    }
    issues
}

/// Stretches between any still blur starting or ending, each judged once.
fn heavy(still: &[(&Clip, Rect)]) -> Vec<Value> {
    struct Run<'a> {
        span: (i64, i64),
        covered: f64,
        clips: Vec<&'a str>,
    }
    let edges: BTreeSet<i64> = still
        .iter()
        .flat_map(|(clip, _)| [clip.start, clip.end()])
        .collect();
    let mut runs: Vec<Run> = Vec::new();
    for (from, to) in edges.iter().zip(edges.iter().skip(1)) {
        let on: Vec<&(&Clip, Rect)> = still
            .iter()
            .filter(|(clip, _)| clip.start <= *from && *from < clip.end())
            .collect();
        let boxes: Vec<Rect> = on.iter().map(|(_, rect)| *rect).collect();
        let share = covered(&boxes);
        if share <= HEAVY {
            continue;
        }
        if runs.last().is_none_or(|run| run.span.1 != *from) {
            runs.push(Run {
                span: (*from, *to),
                covered: 0.0,
                clips: Vec::new(),
            });
        }
        let Some(run) = runs.last_mut() else {
            continue;
        };
        run.span.1 = *to;
        run.covered = run.covered.max(share);
        for (clip, _) in on {
            crate::push_unique(&mut run.clips, clip.id.as_str());
        }
    }
    runs.into_iter()
        .map(|run| {
            json!({
                "kind": "blur_heavy", "start": run.span.0, "end": run.span.1, "covered": two(run.covered),
                "clips": run.clips.iter().take(8).collect::<Vec<_>>(),
                "fix": format!("blurs cover {}% of the picture here: shrink each to what it hides, drop ones over nothing, or clean the footage (clean_footage)", whole(run.covered * 100.0)),
            })
        })
        .collect()
}

/// The first footage clip under `cover` with a face under its box, and the frame.
fn over_face<'a>(
    view: &View<'a>,
    files: &Files,
    cover: &Clip,
    level: i64,
) -> Option<(&'a str, i64)> {
    view.shown()
        .filter(|clip| clip.is_video() && view.level(clip) < level)
        .find_map(|clip| {
            let media = view
                .media(clip)
                .filter(|media| media.kind == MediaKind::Video)?;
            let faces = files.get(&media.id)?.faces.as_ref()?;
            let (start, end) = (cover.start.max(clip.start), cover.end().min(clip.end()));
            if end <= start {
                return None;
            }
            let (source_in, speed) = clip.source_timing()?;
            let source = |frame: i64| source_in + view.seconds(frame - clip.start) * speed;
            #[allow(clippy::cast_possible_truncation)]
            let (first, last) = (
                (source(start) * RATE).floor().max(0.0) as i64,
                (source(end) * RATE).ceil() as i64,
            );
            faces
                .range(first..=last.max(first))
                .find_map(|(index, seen)| {
                    let frame =
                        float(clip.start) + (float(*index) / RATE - source_in) / speed * view.fps;
                    if frame < float(start) || frame >= float(end) {
                        return None;
                    }
                    let at = whole(frame);
                    let cover = box_at(view, cover, at.min(end - 1))?;
                    let whole_picture = drawn_at(view, clip, at.min(clip.end() - 1))?;
                    seen.iter()
                        .any(|face| share(within(whole_picture, *face), cover) >= 0.2)
                        .then_some((clip.id.as_str(), at))
                })
        })
}

/// A box given as shares of a picture, in the frame box that picture takes.
pub fn within(picture: Rect, part: [f32; 4]) -> Rect {
    let [x0, y0, x1, y1] = picture;
    let [a, b, c, d] = part.map(f64::from);
    [
        x0 + a * (x1 - x0),
        y0 + b * (y1 - y0),
        x0 + c * (x1 - x0),
        y0 + d * (y1 - y0),
    ]
}

/// The first text or still of ours under `cover` with its box over it: five moments across the overlap are enough.
fn over_graphic<'a>(view: &View<'a>, cover: &Clip, level: i64) -> Option<(&'a str, i64)> {
    view.shown()
        .filter(|clip| {
            let ours = clip.is_text()
                || view
                    .media(clip)
                    .is_some_and(|media| clip.is_video() && media.kind == MediaKind::Image);
            ours && clip.id != cover.id && view.level(clip) < level
        })
        .find_map(|clip| {
            let (start, end) = (cover.start.max(clip.start), cover.end().min(clip.end()));
            if end <= start {
                return None;
            }
            (0..=4)
                .map(|quarter| (start + (end - start) * quarter / 4).min(end - 1))
                .find(|frame| {
                    let boxes = box_at(view, cover, *frame).zip(drawn_at(view, clip, *frame));
                    boxes.is_some_and(|(cover, own)| {
                        share(own, cover) >= 0.15 || share(cover, own) >= 0.25
                    })
                })
                .map(|frame| (clip.id.as_str(), frame))
        })
}

/// Pointers still up across a cut, and tracked blurs that don't move at one.
pub fn off_shot(view: &View) -> Vec<Value> {
    let mut issues = Vec::new();
    for clip in view.shown() {
        if crate::house_rules::is_pointer(clip) {
            if let Some(cut) = crate::house_rules::first_cut(view.project, clip) {
                issues.push(json!({
                    "kind": "pointer_off_target", "clip": clip.id, "start": clip.start, "cut": cut, "name": name(clip),
                    "fix": format!("end it at {cut} (its shot's cut), or move it onto its person in the next shot"),
                }));
            }
            continue;
        }
        let ClipContent::Adjustment { blur, .. } = &clip.content else {
            continue;
        };
        let keys = |param: &str| clip.keyframes.get(param).into_iter().flatten();
        let still = blur.shape == BlurShape::Rect
            && keys("blur.x").next().is_none()
            && keys("blur.y").next().is_none();
        if blur.radius <= 0.0 || still {
            continue;
        }
        let Some(cut) = crate::house_rules::first_cut(view.project, clip) else {
            continue;
        };
        // One that moves where its target goes has a key at the cut.
        let into = float(cut - clip.start);
        if keys("blur.x")
            .chain(keys("blur.y"))
            .any(|key| (f64::from(key.frame) - into).abs() <= 2.0)
        {
            continue;
        }
        issues.push(json!({
            "kind": "blur_off_shot", "clip": clip.id, "start": clip.start, "cut": cut,
            "fix": format!("end it at {cut}, or key it onto its target in the next shot"),
        }));
    }
    issues
}

// ------------------------------------------------------------------- binding

/// Each box blur in `ids` with no parent and no path of its own takes the topmost picture under its centre as it
/// starts, when that picture moves, as its parent, and is cut to that picture's edges so it never blurs what's round
/// it (project.ts `bindBlurs`). One given a parent is only cut to it. The blurs changed.
pub fn bind(project: &mut Project, ids: &[String]) -> Vec<String> {
    let mut changes = Vec::new();
    {
        let view = View::new(project);
        for id in ids {
            let Some(clip) = project.clip(id) else {
                continue;
            };
            if let Some((parent, region)) = bound_to(&view, clip) {
                changes.push((id.clone(), parent, region));
            }
        }
    }
    let mut bound = Vec::new();
    for (id, parent, region) in changes {
        let Some(clip) = project.clip_mut(&id) else {
            continue;
        };
        clip.parent = Some(parent);
        if let (ClipContent::Adjustment { blur, .. }, Some(region)) = (&mut clip.content, region) {
            *blur = region;
            bound.push(id);
        }
    }
    bound
}

/// The picture a blur moves with, and its box cut to it (`None`: it leaves nothing of the box, or a given parent
/// already holds it).
fn bound_to(view: &View, clip: &Clip) -> Option<(String, Option<edit_core::Blur>)> {
    let ClipContent::Adjustment { blur, .. } = &clip.content else {
        return None;
    };
    if blur.radius <= 0.0
        || blur.is_whole_frame()
        || clip.keyframes.contains_key("blur.x")
        || clip.keyframes.contains_key("blur.y")
    {
        return None;
    }
    let given = clip.parent.as_deref();
    let level = view.level(clip);
    let (cx, cy) = (f64::from(blur.x), f64::from(blur.y));
    let mut top: Option<(&Clip, Rect)> = None;
    for under in view.clips() {
        let ClipContent::Video {
            transform,
            crop,
            blend,
            ..
        } = &under.content
        else {
            continue;
        };
        if let Some(parent) = given {
            if under.id != parent {
                continue;
            }
        } else if !view.visible(under)
            || view.level(under) >= level
            || !(under.start..under.end()).contains(&clip.start)
            || *blend != edit_core::BlendMode::Normal
        {
            continue;
        }
        let Some(media) = view.media(under) else {
            continue;
        };
        let (fit, w, h) = view.fit(media);
        let (w, h) = (
            w * fit * f64::from(transform.scale),
            h * fit * f64::from(transform.scale),
        );
        let (x, y) = (f64::from(transform.x), f64::from(transform.y));
        let rect = [
            x - w * (0.5 - f64::from(crop.left)),
            y - h * (0.5 - f64::from(crop.top)),
            x + w * (0.5 - f64::from(crop.right)),
            y + h * (0.5 - f64::from(crop.bottom)),
        ];
        let inside = cx >= rect[0] && cx <= rect[2] && cy >= rect[1] && cy <= rect[3];
        if given.is_none() && !inside {
            continue;
        }
        if top.is_none_or(|(best, _)| view.level(under) > view.level(best)) {
            top = Some((under, rect));
        }
    }
    let (picture, rect) = top?;
    let moves = picture.transform().is_some_and(|own| own.shake > 0.0)
        || ["x", "y", "scale", "rotation", "shake"]
            .iter()
            .any(|param| {
                picture
                    .keyframes
                    .get(*param)
                    .is_some_and(|keys| !keys.is_empty())
            });
    if given.is_none() && !moves {
        return None;
    }
    let own = around(cx, cy, f64::from(blur.width), f64::from(blur.height));
    let cut = [
        own[0].max(rect[0]),
        own[1].max(rect[1]),
        own[2].min(rect[2]),
        own[3].min(rect[3]),
    ];
    let parent = picture.id.clone();
    let whole_box = cut == own;
    if cut[2] <= cut[0] || cut[3] <= cut[1] || (given.is_some() && whole_box) {
        return Some((parent, None));
    }
    let mut region = *blur;
    #[allow(clippy::cast_possible_truncation)]
    {
        region.x = f64::midpoint(cut[0], cut[2]) as f32;
        region.y = f64::midpoint(cut[1], cut[3]) as f32;
        region.width = (cut[2] - cut[0]) as f32;
        region.height = (cut[3] - cut[1]) as f32;
        // A soft edge reaches past the box: cut to the picture's edge, a wide one would blur its border.
        if !whole_box {
            region.feather = region.feather.min((4.0 * view.frame().1 / 1080.0) as f32);
        }
    }
    Some((parent, Some(region)))
}
