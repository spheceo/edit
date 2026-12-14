//! The project helpers the editing tools and plans share (project.ts, @edit/types marks.ts): free tracks, a track just
//! above a shot, packing tracks down, clips a plan left overlapping moved onto their own track, JSON merge patches of
//! clips, gaps and closing them, and what a clip plays.

use std::collections::HashMap;

use edit_core::{Clip, ClipContent, MediaKind, Project, Track, TrackKind};
use serde_json::{Map, Value};

/// How the intro's speaker captions are named ("Caption · <who>").
pub const CAPTION_PREFIX: &str = "Caption · ";

pub fn kind_of(clip: &Clip) -> TrackKind {
    if matches!(clip.content, ClipContent::Audio { .. }) {
        TrackKind::Audio
    } else {
        TrackKind::Video
    }
}

/// The lowest track of `kind` free over [start, end) after the first `skip` of them; a new one when none is.
pub fn free_track_from(
    project: &mut Project,
    kind: TrackKind,
    skip: usize,
    start: i64,
    end: i64,
) -> String {
    let busy = |project: &Project, track: &str| {
        project
            .clips
            .iter()
            .any(|clip| clip.track == track && clip.start < end && start < clip.end())
    };
    let candidates: Vec<String> = project
        .tracks
        .iter()
        .filter(|track| track.kind == kind && !track.subtitles)
        .skip(skip)
        .map(|track| track.id.clone())
        .collect();
    for track in candidates {
        if !busy(project, &track) {
            return track;
        }
    }
    project.add_track(kind)
}

/// Lowest track of `kind` free over [start, end); text and graphics prefer tracks above the main footage.
pub fn free_track(project: &mut Project, kind: TrackKind, start: i64, end: i64) -> String {
    free_track_from(
        project,
        kind,
        usize::from(kind == TrackKind::Video),
        start,
        end,
    )
}

/// The track for a clip laid over `parent` given no track of its own: the next video track above the parent's when
/// it's free and isn't the subtitles', else a new one just above the parent's.
pub fn track_above(project: &mut Project, parent_track: &str, start: i64, end: i64) -> String {
    let at = project
        .tracks
        .iter()
        .position(|track| track.id == parent_track);
    let next = at.and_then(|at| {
        project
            .tracks
            .iter()
            .enumerate()
            .skip(at + 1)
            .find(|(_, track)| track.kind == TrackKind::Video)
            .map(|(index, _)| index)
    });
    if let Some(above) = next.and_then(|next| project.tracks.get(next)) {
        if !above.subtitles
            && !above.locked
            && !project
                .clips
                .iter()
                .any(|clip| clip.track == above.id && clip.start < end && start < clip.end())
        {
            return above.id.clone();
        }
    }
    let id = project.fresh_id("v");
    let (hidden, muted) = at
        .and_then(|at| project.tracks.get(at))
        .map_or((false, false), |own| (own.hidden, own.muted));
    let track = Track {
        id: id.clone(),
        kind: TrackKind::Video,
        hidden,
        muted,
        locked: false,
        subtitles: false,
    };
    match at {
        Some(at) => project.tracks.insert(at + 1, track),
        None => project.tracks.push(track),
    }
    id
}

/// Packs clips down onto lower tracks where they fit and drops the empty tracks (project.ts `tidyTracks`): `only`
/// limits which clips move, `remove` which empty tracks may go. Answers (moved, removed).
pub fn tidy_tracks(
    project: &mut Project,
    only: Option<&dyn Fn(&Clip) -> bool>,
    remove: Option<&dyn Fn(&Track) -> bool>,
) -> (usize, usize) {
    let mut moved = 0;
    let mut on_track: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, clip) in project.clips.iter().enumerate() {
        on_track.entry(clip.track.clone()).or_default().push(index);
    }
    loop {
        let mut changed = false;
        for kind in [TrackKind::Video, TrackKind::Audio] {
            let tracks: Vec<(String, bool, (bool, bool))> = project
                .tracks
                .iter()
                .filter(|track| track.kind == kind && !track.subtitles)
                .map(|track| (track.id.clone(), track.locked, (track.hidden, track.muted)))
                .collect();
            for pair in tracks.windows(2).skip(1) {
                let [(below, below_locked, below_state), (here, here_locked, here_state)] = pair
                else {
                    continue;
                };
                if *below_locked || *here_locked || below_state != here_state {
                    continue;
                }
                let mut from = on_track.remove(here).unwrap_or_default();
                if from.is_empty() {
                    continue;
                }
                from.sort_unstable();
                let mut into = on_track.remove(below).unwrap_or_default();
                let mut stayed = Vec::new();
                for clip_index in from {
                    let Some(clip) = project.clips.get(clip_index) else {
                        continue;
                    };
                    let (start, end) = (clip.start, clip.end());
                    let blocked = only.is_some_and(|only| !only(clip))
                        || into.iter().any(|other| {
                            project
                                .clips
                                .get(*other)
                                .is_some_and(|other| other.start < end && start < other.end())
                        });
                    if blocked {
                        stayed.push(clip_index);
                        continue;
                    }
                    if let Some(clip) = project.clips.get_mut(clip_index) {
                        clip.track = below.clone();
                    }
                    into.push(clip_index);
                    moved += 1;
                    changed = true;
                }
                on_track.insert(below.clone(), into);
                on_track.insert(here.clone(), stayed);
            }
        }
        if !changed {
            break;
        }
    }
    let before = project.tracks.len();
    let firsts: Vec<String> = [TrackKind::Video, TrackKind::Audio]
        .iter()
        .filter_map(|kind| {
            project
                .tracks
                .iter()
                .find(|track| track.kind == *kind)
                .map(|track| track.id.clone())
        })
        .collect();
    let used: std::collections::HashSet<String> = project
        .clips
        .iter()
        .map(|clip| clip.track.clone())
        .collect();
    project.tracks.retain(|track| {
        firsts.contains(&track.id)
            || used.contains(&track.id)
            || track.subtitles
            || remove.is_some_and(|remove| !remove(track))
    });
    (moved, before - project.tracks.len())
}

/// Where a clip was placed: its track, start and length.
pub fn placed_key(clip: &Clip) -> String {
    format!("{}/{}/{}", clip.track, clip.start, clip.duration)
}

/// Two clips a plan left overlapping on one track: the one the plan placed goes onto a new track just above its own.
pub fn separate_overlaps(project: &mut Project, placed: &HashMap<String, String>) -> Vec<String> {
    let mut moved = Vec::new();
    let touched =
        |clip: &Clip| placed.get(&clip.id).map(String::as_str) != Some(placed_key(clip).as_str());
    for _ in 0..200 {
        let mut found: Option<usize> = None;
        for track in &project.tracks {
            if track.subtitles {
                continue;
            }
            let mut here: Vec<usize> = project
                .clips
                .iter()
                .enumerate()
                .filter(|(_, clip)| clip.track == track.id)
                .map(|(index, _)| index)
                .collect();
            here.sort_by_key(|index| project.clips.get(*index).map_or(0, |clip| clip.start));
            'pairs: for (at, &b_index) in here.iter().enumerate().skip(1) {
                for &a_index in here.iter().take(at).rev() {
                    let (Some(a), Some(b)) =
                        (project.clips.get(a_index), project.clips.get(b_index))
                    else {
                        continue;
                    };
                    if a.end() <= b.start {
                        continue;
                    }
                    found = Some(if touched(b) {
                        b_index
                    } else if touched(a) {
                        a_index
                    } else {
                        b_index
                    });
                    break 'pairs;
                }
            }
            if found.is_some() {
                break;
            }
        }
        let Some(found) = found else {
            break;
        };
        let Some(own_track) = project.clips.get(found).map(|clip| clip.track.clone()) else {
            break;
        };
        let Some((own, track)) = project
            .tracks
            .iter()
            .enumerate()
            .find(|(_, track)| track.id == own_track)
        else {
            break;
        };
        let (kind, hidden, muted) = (track.kind, track.hidden, track.muted);
        let id = project.fresh_id(if kind == TrackKind::Video { "v" } else { "a" });
        project.tracks.insert(
            own + 1,
            Track {
                id: id.clone(),
                kind,
                hidden,
                muted,
                locked: false,
                subtitles: false,
            },
        );
        if let Some(clip) = project.clips.get_mut(found) {
            clip.track = id;
            moved.push(clip.id.clone());
        }
    }
    moved
}

/// RFC 7386 JSON merge patch (project.ts `merge`).
pub fn merge(target: &mut Value, patch: &Value) {
    let Some(fields) = patch.as_object() else {
        if !patch.is_null() {
            *target = patch.clone();
        }
        return;
    };
    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    if let Some(object) = target.as_object_mut() {
        for (key, value) in fields {
            if value.is_null() {
                object.remove(key);
            } else {
                let slot = object.entry(key.clone()).or_insert(Value::Null);
                merge(slot, value);
            }
        }
    }
}

/// A clip (as JSON) changed by a merge patch; the intro's speaker captions never carry a name label.
pub fn merge_clip(clip: &mut Value, patch: &Value) {
    merge(clip, patch);
    let caption = clip
        .get("name")
        .and_then(Value::as_str)
        .is_some_and(|name| name.starts_with(CAPTION_PREFIX));
    if caption {
        if let Some(style) = clip.get_mut("style").and_then(Value::as_object_mut) {
            style.remove("label");
        }
    }
}

/// Whether a patch can change whose words a clip is or their colour.
pub fn touches_people(patch: &Value) -> bool {
    if patch.get("name").is_some_and(|name| !name.is_null()) {
        return true;
    }
    patch
        .get("style")
        .and_then(Value::as_object)
        .is_some_and(|style| {
            style.get("label").is_some_and(|one| !one.is_null())
                || style.get("color").is_some_and(|one| !one.is_null())
        })
}

/// What a clip plays of its media (which, from where, how fast, how long).
pub fn play_key(clip: &Clip) -> Option<String> {
    match &clip.content {
        ClipContent::Video {
            media,
            source_in,
            speed,
            ..
        }
        | ClipContent::Audio {
            media,
            source_in,
            speed,
            ..
        } => Some(format!(
            "{media}/{}/{}/{}",
            js_number(*source_in),
            js_number(*speed),
            clip.duration
        )),
        _ => None,
    }
}

/// A number as JavaScript prints it in a template.
pub fn js_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e21 {
        format!("{value:.0}")
    } else {
        format!("{value}")
    }
}

/// A clip the plan added or changed that plays past the end of its media, said; else None (edit_plan.ts `runsOut`).
pub fn runs_out(project: &Project, before: &HashMap<String, Option<String>>) -> Option<String> {
    let fps = project.fps();
    for clip in &project.clips {
        let (media_id, source_in, speed) = match &clip.content {
            ClipContent::Video {
                media,
                source_in,
                speed,
                ..
            }
            | ClipContent::Audio {
                media,
                source_in,
                speed,
                ..
            } => (media, *source_in, *speed),
            _ => continue,
        };
        if before.get(&clip.id) == Some(&play_key(clip)) {
            continue;
        }
        let Some(media) = project.media(media_id) else {
            continue;
        };
        if media.kind == MediaKind::Image || media.duration.is_nan() || media.duration <= 0.0 {
            continue;
        }
        #[allow(clippy::cast_precision_loss)]
        let needs = (clip.duration as f64 / fps) * speed;
        if source_in + needs > media.duration + 0.1 {
            let effect = media.effect.as_ref().map_or_else(String::new, |effect| {
                format!(
                    " ({media_id} is effect {effect}'s render, as long as its window.duration: lengthen that in its code, or keep the clip to {:.2} s)",
                    media.duration
                )
            });
            let tail = if source_in >= media.duration {
                " (source_in is in seconds of this media, from its start)".to_owned()
            } else {
                effect
            };
            return Some(format!(
                "{}: {media_id} runs out at {:.2} s; from {source_in:.2} s it needs {needs:.2} s of it{tail}",
                clip.id, media.duration
            ));
        }
    }
    None
}

/// Every pair of clips overlapping on a track, to go with the first one the check names (edit_plan.ts `everyOverlap`).
pub fn every_overlap(project: &Project) -> String {
    let mut pairs = Vec::new();
    let span = |clip: &Clip| format!("{} [{},{})", clip.id, clip.start, clip.end());
    for track in &project.tracks {
        let mut on: Vec<&Clip> = project
            .clips
            .iter()
            .filter(|clip| clip.track == track.id)
            .collect();
        on.sort_by_key(|clip| clip.start);
        for pair in on.windows(2) {
            let [a, b] = pair else {
                continue;
            };
            if b.start < a.end() {
                pairs.push(format!(
                    "{} and {} on {}",
                    span(a),
                    span(b),
                    project
                        .track_label(&track.id)
                        .unwrap_or_else(|| track.id.clone())
                ));
            }
        }
    }
    if pairs.len() < 2 {
        return String::new();
    }
    let shown: Vec<String> = pairs.iter().take(24).cloned().collect();
    format!(
        " ({} overlaps in all, as [start,end) frames: {}{}. Fix every one in the next plan)",
        pairs.len(),
        shown.join("; "),
        if pairs.len() > shown.len() {
            format!("; and {} more", pairs.len() - shown.len())
        } else {
            String::new()
        }
    )
}

/// The empty stretches of the timeline, between its first frame and its last clip's end (frames, in order).
pub fn gaps_of(project: &Project) -> Vec<(i64, i64)> {
    let mut spans: Vec<(i64, i64)> = project
        .clips
        .iter()
        .map(|clip| (clip.start, clip.end()))
        .collect();
    spans.sort_unstable();
    let mut out = Vec::new();
    let mut reached = 0;
    for (start, end) in spans {
        if start > reached {
            out.push((reached, start));
        }
        reached = reached.max(end);
    }
    out
}

/// The empty stretch on `track` at `frame`; None on a clip or after its last.
pub fn gap_on_track(project: &Project, track: &str, frame: i64) -> Option<(i64, i64)> {
    let mut start = 0;
    let mut end = i64::MAX;
    for clip in project.clips.iter().filter(|clip| clip.track == track) {
        if clip.start <= frame && clip.end() > frame {
            return None;
        }
        if clip.end() <= frame {
            start = start.max(clip.end());
        }
        if clip.start > frame {
            end = end.min(clip.start);
        }
    }
    (end != i64::MAX && end > start).then_some((start, end))
}

/// Moves what's marked for frames [start, end) taken out (marks.ts `closeMarks`).
pub fn close_marks(project: &mut Project, start: i64, end: i64) {
    let length = end - start;
    if length <= 0 {
        return;
    }
    let warp = |frame: i64| {
        if frame >= end {
            frame - length
        } else if frame > start {
            start
        } else {
            frame
        }
    };
    project.mark_in = project.mark_in.map(warp);
    project.mark_out = project.mark_out.map(warp);
    for marker in &mut project.markers {
        marker.frame = warp(marker.frame);
    }
    for range in &mut project.ranges {
        range.start = warp(range.start);
        range.end = warp(range.end);
    }
    project.ranges.retain(|range| range.end > range.start);
}

/// Closes the spans `gone` left where nothing else plays: everything after each slides back. Returns frames closed.
pub fn close_gaps(project: &mut Project, gone: &[(i64, i64)]) -> i64 {
    let mut spans = gone.to_vec();
    spans.sort_unstable();
    let mut merged: Vec<(i64, i64)> = Vec::new();
    for (start, end) in spans {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    let mut closed = 0;
    for (start, end) in merged.into_iter().rev() {
        if project
            .clips
            .iter()
            .any(|clip| clip.start < end && clip.end() > start)
        {
            continue;
        }
        let length = end - start;
        for clip in &mut project.clips {
            if clip.start >= end {
                clip.start -= length;
            }
        }
        close_marks(project, start, end);
        closed += length;
    }
    closed
}

/// The clips linked with `id` (its picture or sound), not itself.
pub fn linked_with(project: &Project, id: &str) -> Vec<String> {
    let Some(link) = project.clip(id).and_then(|clip| clip.link.clone()) else {
        return Vec::new();
    };
    project
        .clips
        .iter()
        .filter(|clip| clip.id != id && clip.link.as_deref() == Some(link.as_str()))
        .map(|clip| clip.id.clone())
        .collect()
}

/// The media a video or audio clip plays.
pub fn clip_media(clip: &Clip) -> Option<&str> {
    match &clip.content {
        ClipContent::Video { media, .. } | ClipContent::Audio { media, .. } => Some(media.as_str()),
        _ => None,
    }
}
