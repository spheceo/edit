//! A YouTube Short's own checks (shorts.ts `issues`), in place of the police edits' (no teaser, map or outro here):
//! one video's highlights in 45–60 seconds of a 9:16 frame, reframed on the subject, subtitled, with a song under it
//! all. The song is brought in by short_music.rs.
//! - `short_not_vertical`, `short_length`: the frame isn't 9:16, or it runs outside 40–62 s.
//! - `short_unfilled`: a shot that leaves the frame showing, with no blurred copy behind it.
//! - `short_subject_off`: the faces at a shot's middle are all at the frame's edge.
//! - `short_unsubtitled`, `short_no_music`, `short_music_stops`.

use edit_core::{Clip, MediaKind};
use serde_json::{json, Value};

use super::framing::BLUR_PLATE;
use super::onscreen::Files;
use super::view::{is_audio, name, one, source_of, whole, View};
use crate::house_rules::fills_frame;
use crate::mcp::tools::shots::shows;

/// A Short's length (seconds): the team's 45–60, with a little give either side.
const SHORTEST: f64 = 40.0;
const LONGEST: f64 = 62.0;
/// A face this share of the biggest there is one of the shot's own, not someone behind.
const MAIN_FACE: f64 = 0.6;
/// A face further than this share of the width from the middle is at the edge.
const EDGE: f64 = 0.35;

/// Whether something through the clip's middle, on a track `over` accepts, fills the frame for it.
fn filled_by(view: &View, clip: &Clip) -> bool {
    let (own, middle) = (view.level(clip), clip.start + clip.duration / 2);
    view.clips()
        .filter(|other| other.start <= middle && middle < other.end() && other.id != clip.id)
        .any(|other| {
            let level = view.level(other);
            (level < own && super::view::is_video(other) && fills_frame(view.project, other))
                || (level > own && shows(view.project, other, &["shorts-blur-bars"]))
        })
}

/// Whether every main face at the clip's middle is at the frame's edge.
fn subject_off(view: &View, clip: &Clip, files: &Files) -> bool {
    let (Some(media), Some((source_in, speed))) = (view.media(clip), source_of(clip)) else {
        return false;
    };
    let middle = clip.duration / 2;
    let sample = whole((source_in + view.seconds(middle) * speed) * 2.0);
    let faces = files
        .get(&media.id)
        .and_then(|file| file.faces.as_ref()?.get(&sample))
        .map_or(&[][..], Vec::as_slice);
    let tall = |face: &[f32; 4]| f64::from(face[3] - face[1]);
    let biggest = faces.iter().map(tall).fold(0.0, f64::max);
    let (x, _, scale) = View::framing(clip, middle);
    let (fit, width, _) = view.fit(media);
    !faces.is_empty()
        && faces
            .iter()
            .filter(|face| tall(face) >= biggest * MAIN_FACE)
            .all(|face| {
                let centre = f64::from(face[0] + face[2]) / 2.0 - 0.5;
                (centre * width * fit * scale + x).abs() > view.frame().0 * EDGE
            })
}

pub fn issues(view: &View, files: &Files) -> Vec<Value> {
    let mut out = Vec::new();
    let (width, height) = view.frame();
    let seconds = view.seconds(view.total);
    if height <= width {
        out.push(json!({ "kind": "short_not_vertical", "start": 0, "fix": "a Short is 1080×1920: make a new Shorts project" }));
    }
    if !(SHORTEST..=LONGEST).contains(&seconds) {
        out.push(json!({ "kind": "short_length", "start": 0, "seconds": one(seconds), "fix": format!("cut it to 45–60 s of the video's highlights (it's {} s)", whole(seconds)) }));
    }
    for clip in view.shown() {
        if !view.is_footage(clip) || name(clip).starts_with(BLUR_PLATE) {
            continue;
        }
        if !fills_frame(view.project, clip) {
            if !filled_by(view, clip) {
                out.push(json!({ "kind": "short_unfilled", "clip": clip.id, "start": clip.start, "fix": "reframe it (fills the 9:16 frame and follows the subject), or blur_bars to show it whole over its blurred copy" }));
            }
        } else if subject_off(view, clip, files) {
            out.push(json!({ "kind": "short_subject_off", "clip": clip.id, "start": clip.start, "fix": "the face there is at the frame's edge: reframe it again, or with centres where the subject is" }));
        }
    }
    if !view.shown().any(|clip| name(clip).starts_with("Subtitle")) {
        out.push(json!({ "kind": "short_unsubtitled", "start": 0, "fix": "add_subtitles over the whole Short (the house subtitles)" }));
    }
    let music_ends = view
        .shown()
        .filter(|clip| is_audio(clip) && !name(clip).starts_with("Voice"))
        .filter(|clip| {
            view.source(clip)
                .is_some_and(|media| media.kind == MediaKind::Audio)
        })
        .map(Clip::end)
        .max();
    match music_ends {
        None => out.push(json!({ "kind": "short_no_music", "start": 0, "fix": "import_music one of the Shorts songs and lay it under the whole Short, low" })),
        Some(end) if end < view.total - view.frames(1.0) => out.push(json!({ "kind": "short_music_stops", "start": end, "fix": "the music ends before the Short does: run it to the end and fade it out over the last second" })),
        Some(_) => {}
    }
    out
}
