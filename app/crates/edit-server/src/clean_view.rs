//! What of a footage the edit ever shows, for its clean (apps/server/src/clean_view.ts; #66, mjso6: every use of the
//! Drunk Trooper footage was zoomed `scale 1.4, y +76`, so viewers saw only source y 0.093–0.807, x 0.14–0.86, yet
//! the 82-minute clean inpainted the burned subtitle band below that and smeared faces at the top edge removing a
//! label nobody could see).
//!
//! - Where in the picture: each clip of the footage shows a box of its source, from the renderer's own placement (the
//!   picture fitted inside the frame, scaled about its centre, moved by x/y in project pixels, its crop cut off its
//!   edges), the box widened by `MARGIN` of the frame. A clip whose framing moves (x, y, scale or crop keyframes eased
//!   by a preset, never past their values) shows the union of its extremes. Anything not worked out exactly here
//!   counts as the whole picture: a turn, a shake, a parent it moves with, bezier handles that could overshoot, a
//!   footage or project of unknown size.
//! - When: a clip's stretches not wholly covered by a clip above it (`covers_of`): a video, opaque, full-frame, plain
//!   (no keyframes, crop, turn, shake, border, blend, fade or see-through file), on a shown track. Its fades and one
//!   frame either side of it are counted as showing what's beneath.
//! - Derived uses (clean.rs `derived_of`: a still grabbed from it, footage or a frame given to an effect) see the whole
//!   picture over what they took.
//!
//! A detection or region is left out of the clean only when no view sees any of it at any moment it's there; a
//! footage with no clips at all is all seen (its clean is the whole file).

use std::collections::HashSet;

use edit_core::{BlendMode, Clip, ClipContent, Media, MediaKind, Project, TrackKind};

/// [x0, y0, x1, y1] as shares of the source picture, from its top left.
pub type Rect = [f64; 4];

/// Seconds of a source seen through `rect`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub from: f64,
    pub to: f64,
    pub rect: Rect,
}

pub const WHOLE: Rect = [0.0, 0.0, 1.0, 1.0];
/// Share of the frame a clip's box is widened by on every side.
const MARGIN: f64 = 0.02;
/// Seconds either side of a view a thing on screen still counts as seen in it.
const PAD: f64 = 0.5;

/// Every value `path` takes over the clip (its own and its keyframes'), or `None` when an eased curve may pass them.
fn values_of(clip: &Clip, path: &str, base: f64) -> Option<Vec<f64>> {
    let keys = clip.keyframes.get(path).map(Vec::as_slice).unwrap_or(&[]);
    if keys
        .iter()
        .any(|key| key.handle_in.is_some() || key.handle_out.is_some())
    {
        return None;
    }
    let mut out = vec![base];
    out.extend(keys.iter().map(|key| f64::from(key.value)));
    Some(out)
}

fn least(values: &[f64]) -> f64 {
    values.iter().copied().fold(f64::INFINITY, f64::min)
}

fn most(values: &[f64]) -> f64 {
    values.iter().copied().fold(f64::NEG_INFINITY, f64::max)
}

/// The box of its source `clip` shows over its length (shares, `MARGIN` added); `WHOLE` when it can't be known exactly.
pub fn seen_rect(project: &Project, clip: &Clip, media: Option<&Media>) -> Rect {
    let (
        ClipContent::Video {
            transform, crop, ..
        },
        Some(media),
    ) = (&clip.content, media)
    else {
        return WHOLE;
    };
    let width = f64::from(project.settings.width);
    let height = f64::from(project.settings.height);
    if !(width > 0.0 && height > 0.0 && media.width > 0 && media.height > 0)
        || clip.parent.is_some()
    {
        return WHOLE;
    }
    let (Some(rotation), Some(shake)) = (
        values_of(clip, "rotation", f64::from(transform.rotation)),
        values_of(clip, "shake", f64::from(transform.shake)),
    ) else {
        return WHOLE;
    };
    if rotation.iter().any(|one| *one != 0.0) || shake.iter().any(|one| *one != 0.0) {
        return WHOLE;
    }
    let (Some(xs), Some(ys), Some(scales)) = (
        values_of(clip, "x", f64::from(transform.x)),
        values_of(clip, "y", f64::from(transform.y)),
        values_of(clip, "scale", f64::from(transform.scale)),
    ) else {
        return WHOLE;
    };
    if scales.iter().any(|one| one.is_nan() || *one <= 0.0) {
        return WHOLE;
    }
    let mut sides = Vec::with_capacity(4);
    for (name, value) in [
        ("left", crop.left),
        ("right", crop.right),
        ("top", crop.top),
        ("bottom", crop.bottom),
    ] {
        let Some(values) = values_of(clip, &format!("crop.{name}"), f64::from(value)) else {
            return WHOLE;
        };
        sides.push(least(&values).clamp(0.0, 1.0));
    }
    let Ok([left, right, top, bottom]) = <[f64; 4]>::try_from(sides) else {
        return WHOLE;
    };
    let (media_w, media_h) = (f64::from(media.width), f64::from(media.height));
    let fit = (width / media_w).min(height / media_h);
    // The source's share at the frame's edges, for each extreme of the framing (each bound is monotone in x, y and
    // scale).
    let (mut u0, mut v0, mut u1, mut v1) = (1.0_f64, 1.0_f64, 0.0_f64, 0.0_f64);
    for scale in [least(&scales), most(&scales)] {
        let (shown_w, shown_h) = (media_w * fit * scale, media_h * fit * scale);
        for x in [least(&xs), most(&xs)] {
            let left_edge = width / 2.0 + x - shown_w / 2.0;
            u0 = u0.min(-left_edge / shown_w);
            u1 = u1.max((width - left_edge) / shown_w);
        }
        for y in [least(&ys), most(&ys)] {
            let top_edge = height / 2.0 + y - shown_h / 2.0;
            v0 = v0.min(-top_edge / shown_h);
            v1 = v1.max((height - top_edge) / shown_h);
        }
    }
    let clamp = |value: f64| value.clamp(0.0, 1.0);
    [
        clamp(u0.max(left) - MARGIN),
        clamp(v0.max(top) - MARGIN),
        clamp(u1.min(1.0 - right) + MARGIN),
        clamp(v1.min(1.0 - bottom) + MARGIN),
    ]
}

/// Whether `clip` hides everything beneath it for its length (see the top): a plain, opaque, full-frame video.
fn hides_beneath(project: &Project, clip: &Clip) -> bool {
    let ClipContent::Video {
        media,
        transform,
        opacity,
        crop,
        frame,
        blend,
        ..
    } = &clip.content
    else {
        return false;
    };
    if clip.parent.is_some() {
        return false;
    }
    let Some(media) = project.media(media) else {
        return false;
    };
    if media.kind != MediaKind::Video
        || media.stacked_alpha
        || media.effect.is_some()
        || media.cleans.is_some()
        || media.width == 0
        || media.height == 0
    {
        return false;
    }
    if clip.keyframes.values().any(|keys| !keys.is_empty()) {
        return false;
    }
    if *opacity < 0.999 || *blend != BlendMode::Normal || frame.is_some() {
        return false;
    }
    if crop.left > 0.0 || crop.right > 0.0 || crop.top > 0.0 || crop.bottom > 0.0 {
        return false;
    }
    if transform.rotation != 0.0 || transform.shake != 0.0 {
        return false;
    }
    let width = f64::from(project.settings.width);
    let height = f64::from(project.settings.height);
    if !(width > 0.0 && height > 0.0) {
        return false;
    }
    let (media_w, media_h) = (f64::from(media.width), f64::from(media.height));
    let fit = (width / media_w).min(height / media_h) * f64::from(transform.scale);
    let (half_w, half_h) = (media_w * fit / 2.0, media_h * fit / 2.0);
    let (cx, cy) = (
        width / 2.0 + f64::from(transform.x),
        height / 2.0 + f64::from(transform.y),
    );
    cx - half_w <= 0.5
        && cx + half_w >= width - 0.5
        && cy - half_h <= 0.5
        && cy + half_h >= height - 0.5
}

/// A covering clip: the video track it's on (its place in the stack) and the timeline frames it hides wholly.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cover {
    pub level: usize,
    pub from: f64,
    pub to: f64,
}

/// The video tracks, bottom first, with whether each is hidden.
fn video_tracks(project: &Project) -> Vec<(&str, bool)> {
    project
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video)
        .map(|track| (track.id.as_str(), track.hidden))
        .collect()
}

/// Every clip that hides what's beneath it (`hides_beneath`), with the frames it does: its fades and a frame each side
/// left out.
pub fn covers_of(project: &Project) -> Vec<Cover> {
    let levels = video_tracks(project);
    let mut out = Vec::new();
    for clip in &project.clips {
        let Some((level, (_, hidden))) = levels
            .iter()
            .enumerate()
            .find(|(_, (id, _))| *id == clip.track)
        else {
            continue;
        };
        if *hidden || !hides_beneath(project, clip) {
            continue;
        }
        let from = (clip.start + clip.fade_in.max(0) + 1) as f64;
        let to = (clip.start + clip.duration - clip.fade_out.max(0) - 1) as f64;
        if to > from {
            out.push(Cover { level, from, to });
        }
    }
    out
}

/// A stretch of a clip's source that shows on screen: its seconds, earliest first, and the timeline frame it plays at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Piece {
    pub from: f64,
    pub to: f64,
    pub at: f64,
}

/// The stretches of `clip`'s source that show on screen (`covers` from `covers_of`): all of it but what a clip above
/// hides.
pub fn pieces_of(project: &Project, clip: &Clip, covers: &[Cover], rate: f64) -> Vec<Piece> {
    let ClipContent::Video {
        source_in, speed, ..
    } = &clip.content
    else {
        return Vec::new();
    };
    let level = video_tracks(project)
        .iter()
        .position(|(id, _)| *id == clip.track);
    let start = clip.start as f64;
    let end = (clip.start + clip.duration) as f64;
    // The frames hidden, merged.
    let mut hidden: Vec<(f64, f64)> = covers
        .iter()
        .filter(|cover| {
            level.is_some_and(|level| cover.level > level) && cover.to > start && cover.from < end
        })
        .map(|cover| (cover.from.max(start), cover.to.min(end)))
        .collect();
    hidden.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut shown = Vec::new();
    let mut at = start;
    for (from, to) in hidden {
        if from > at {
            shown.push((at, from));
        }
        at = at.max(to);
    }
    if at < end {
        shown.push((at, end));
    }
    let rate = if rate > 0.0 { rate } else { 30.0 };
    shown
        .into_iter()
        .map(|(from, to)| {
            let a = source_in + ((from - start) / rate) * speed;
            let b = source_in + ((to - start) / rate) * speed;
            Piece {
                from: a.min(b),
                to: a.max(b),
                at: from,
            }
        })
        .collect()
}

/// How a media's source (or a cleaned copy's: `ids`) is seen.
#[derive(Clone, Debug, Default)]
pub struct Seen {
    pub views: Vec<View>,
    pub pieces: Vec<Piece>,
    pub clips: usize,
}

/// How `ids`' sources are seen: each clip's pieces on screen through the box it shows.
pub fn views_of(project: &Project, ids: &HashSet<String>, covers: &[Cover]) -> Seen {
    let rate = project.fps();
    let mut seen = Seen::default();
    for clip in &project.clips {
        let ClipContent::Video { media, .. } = &clip.content else {
            continue;
        };
        if !ids.contains(media) {
            continue;
        }
        seen.clips += 1;
        let shown = pieces_of(project, clip, covers, rate);
        if shown.is_empty() {
            continue;
        }
        let rect = seen_rect(project, clip, project.media(media));
        for piece in shown {
            seen.pieces.push(piece);
            seen.views.push(View {
                from: piece.from,
                to: piece.to,
                rect,
            });
        }
    }
    seen
}

/// Why a box isn't seen in any view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unseen {
    /// On screen then, but never in the box any view shows.
    Cropped,
    /// Never on screen then.
    NotShown,
}

/// Whether a box (shares) on screen from `from` to `to` (s) is seen in any view (`None`); else why not.
pub fn unseen(views: &[View], area: Rect, from: f64, to: f64) -> Option<Unseen> {
    let mut then = false;
    for view in views {
        if view.from > to + PAD || from > view.to + PAD {
            continue;
        }
        then = true;
        let [x0, y0, x1, y1] = view.rect;
        if area[0] < x1 && area[2] > x0 && area[1] < y1 && area[3] > y0 {
            return None;
        }
    }
    Some(if then {
        Unseen::Cropped
    } else {
        Unseen::NotShown
    })
}

/// A box in source pixels (or shares, when every value is at most 1) as shares of a `width`×`height` picture; `None`
/// when the size isn't known.
pub fn share_of(area: &[f64], width: f64, height: f64) -> Option<Rect> {
    let [a, b, c, d] = <[f64; 4]>::try_from(area).ok()?;
    if area.iter().all(|value| *value <= 1.0) {
        return Some([a, b, c, d]);
    }
    if !(width > 0.0 && height > 0.0) {
        return None;
    }
    Some([a / width, b / height, c / width, d / height])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn project(clips: serde_json::Value) -> Project {
        serde_json::from_value(json!({
            "version": 1,
            "id": "p1",
            "name": "t",
            "settings": {"width": 1920, "height": 1080, "fps": 30},
            "tracks": [
                {"id": "v1", "kind": "video"},
                {"id": "v2", "kind": "video"},
                {"id": "a1", "kind": "audio"}
            ],
            "media": [
                {"id": "m1", "name": "a.mp4", "path": "/a.mp4", "kind": "video", "duration": 60, "width": 1920, "height": 1080, "fps": 30},
                {"id": "m2", "name": "b.mp4", "path": "/b.mp4", "kind": "video", "duration": 60, "width": 1920, "height": 1080, "fps": 30}
            ],
            "clips": clips
        }))
        .unwrap()
    }

    #[test]
    fn a_plain_clip_sees_the_whole_picture_with_its_margin() {
        let p = project(json!([
            {"id": "c1", "track": "v1", "start": 0, "duration": 300, "type": "video", "media": "m1"}
        ]));
        let rect = seen_rect(&p, &p.clips[0], p.media("m1"));
        assert_eq!(rect, [0.0, 0.0, 1.0, 1.0]);
    }

    #[test]
    fn a_zoomed_clip_sees_only_its_middle() {
        let p = project(json!([
            {"id": "c1", "track": "v1", "start": 0, "duration": 300, "type": "video", "media": "m1",
             "transform": {"x": 0, "y": 76, "scale": 1.4, "rotation": 0}}
        ]));
        let rect = seen_rect(&p, &p.clips[0], p.media("m1"));
        assert!((rect[0] - (0.142_857 - MARGIN)).abs() < 1e-3, "{rect:?}");
        assert!(rect[1] > 0.05 && rect[1] < 0.1, "{rect:?}");
        assert!(rect[3] < 0.85, "{rect:?}");
        // A subtitle band at the bottom of the source isn't seen through it.
        let views = views_of(&p, &HashSet::from(["m1".to_owned()]), &covers_of(&p)).views;
        assert_eq!(
            unseen(&views, [0.2, 0.88, 0.8, 0.95], 1.0, 2.0),
            Some(Unseen::Cropped)
        );
        assert_eq!(
            unseen(&views, [0.2, 0.88, 0.8, 0.95], 100.0, 102.0),
            Some(Unseen::NotShown)
        );
        assert_eq!(unseen(&views, [0.4, 0.4, 0.6, 0.6], 1.0, 2.0), None);
    }

    #[test]
    fn a_clip_above_covers_what_it_hides() {
        let p = project(json!([
            {"id": "c1", "track": "v1", "start": 0, "duration": 300, "type": "video", "media": "m1"},
            {"id": "c2", "track": "v2", "start": 90, "duration": 60, "type": "video", "media": "m2"}
        ]));
        let covers = covers_of(&p);
        // Both are plain full-frame footage: each hides what's beneath it.
        assert_eq!(
            covers,
            vec![
                Cover {
                    level: 0,
                    from: 1.0,
                    to: 299.0
                },
                Cover {
                    level: 1,
                    from: 91.0,
                    to: 149.0
                }
            ]
        );
        let pieces = pieces_of(&p, &p.clips[0], &covers, 30.0);
        assert_eq!(pieces.len(), 2);
        assert_eq!(pieces[0].from, 0.0);
        assert!((pieces[0].to - 91.0 / 30.0).abs() < 1e-9);
        assert!((pieces[1].from - 149.0 / 30.0).abs() < 1e-9);
        assert_eq!(pieces[1].to, 10.0);
        assert_eq!(pieces[1].at, 149.0);
    }

    #[test]
    fn boxes_are_shares_of_the_picture() {
        assert_eq!(
            share_of(&[0.1, 0.2, 0.3, 0.4], 0.0, 0.0),
            Some([0.1, 0.2, 0.3, 0.4])
        );
        assert_eq!(
            share_of(&[192.0, 108.0, 960.0, 540.0], 1920.0, 1080.0),
            Some([0.1, 0.1, 0.5, 0.5])
        );
        assert_eq!(share_of(&[192.0, 108.0, 960.0, 540.0], 0.0, 0.0), None);
    }
}
