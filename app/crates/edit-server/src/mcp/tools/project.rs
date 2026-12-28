//! The project helpers the editing tools and plans share (project.ts, @edit/types marks.ts): free tracks, a track just
//! above a shot, packing tracks down, clips a plan left overlapping moved onto their own track, JSON merge patches of
//! clips, gaps and closing them, and what a clip plays.

use super::common::{clip_from, clip_json};
use crate::fields::{Fields as _, ObjectField as _};
use std::collections::{BTreeSet, HashMap, HashSet};

use edit_core::{Clip, ClipContent, MediaKind, Project, Track, TrackKind};
use serde_json::{Map, Value};

/// How the intro's speaker captions are named ("Caption · <who>").
pub const CAPTION_PREFIX: &str = "Caption · ";

pub fn kind_of(clip: &Clip) -> TrackKind {
    if clip.is_audio() {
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
    let busy: HashSet<_> = project
        .clips
        .iter()
        .filter(|c| c.overlaps(start, end))
        .map(|c| c.track.as_str())
        .collect();
    let available = project
        .tracks
        .iter()
        .filter(|t| t.kind == kind && !t.subtitles)
        .skip(skip)
        .filter(|t| kind != TrackKind::Audio || (!t.locked && !t.muted))
        .find(|t| !busy.contains(t.id.as_str()))
        .map(|t| t.id.clone());
    available.unwrap_or_else(|| project.add_track(kind))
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
            .skip(at + 1)
            .find(|t| t.kind == TrackKind::Video)
    });
    if let Some(above) =
        next.filter(|t| !t.subtitles && !t.locked && project.track_free(&t.id, start, end))
    {
        return above.id.clone();
    }
    insert_above(project, at, TrackKind::Video)
}

fn insert_above(project: &mut Project, at: Option<usize>, kind: TrackKind) -> String {
    let (hidden, muted) = at
        .and_then(|at| project.tracks.get(at))
        .map_or((false, false), |own| (own.hidden, own.muted));
    let pos = at.map_or(project.tracks.len(), |i| i + 1);
    project.insert_track(pos, kind, |track| {
        track.hidden = hidden;
        track.muted = muted;
    })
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
            let tracks: Vec<_> = project
                .tracks
                .iter()
                .filter(|t| t.kind == kind && !t.subtitles)
                .collect();
            for pair in tracks.windows(2).skip(1) {
                let [below, here] = pair else { continue };
                if below.locked
                    || here.locked
                    || below.hidden != here.hidden
                    || below.muted != here.muted
                {
                    continue;
                }
                let (below, here) = (&below.id, &here.id);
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
                                .is_some_and(|other| other.overlaps(start, end))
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
    let used: HashSet<_> = project
        .clips
        .iter()
        .map(|clip| clip.track.as_str())
        .collect();
    project.tracks.retain(|track| {
        firsts.contains(&track.id)
            || used.contains(track.id.as_str())
            || track.subtitles
            || remove.is_some_and(|remove| !remove(track))
    });
    (moved, before - project.tracks.len())
}

type Indexed<'a> = (usize, &'a Clip);

/// An overlap first appears between neighbors. If an earlier clip still
/// covers this start, it already covered the intervening clip's start.
/// A stable sort preserves project order when two clips start together.
fn overlaps<'a>(
    project: &'a Project,
    track: &Track,
) -> impl Iterator<Item = (Indexed<'a>, Indexed<'a>)> {
    let mut clips: Vec<_> = project
        .clips
        .iter()
        .enumerate()
        .filter(|(_, clip)| clip.track == track.id)
        .collect();
    clips.sort_by_key(|(_, clip)| clip.start);
    let mut last = None;
    clips.into_iter().filter_map(move |next| {
        let previous = last.replace(next)?;
        (next.1.start < previous.1.end()).then_some((previous, next))
    })
}

/// Two clips a plan left overlapping on one track: the one the plan placed goes onto a new track just above its own.
pub fn separate_overlaps(project: &mut Project, touched: impl Fn(&Clip) -> bool) -> Vec<String> {
    let mut moved = Vec::new();
    for _ in 0..200 {
        let conflict = project
            .tracks
            .iter()
            .filter(|t| !t.subtitles)
            .find_map(|track| overlaps(project, track).next());
        let Some(((i, a), (j, b))) = conflict else {
            break;
        };
        let found = if touched(b) || !touched(a) { j } else { i };
        let Some((own, track)) = project
            .tracks
            .iter()
            .enumerate()
            .find(|(_, track)| track.id == a.track)
        else {
            break;
        };
        let kind = track.kind;
        let id = insert_above(project, Some(own), kind);
        if let Some(clip) = project.clips.get_mut(found) {
            clip.track = id;
            moved.push(clip.id.clone());
        }
    }
    moved
}

/// Report missing clips in the order given and do membership checks once per selection.
pub(super) fn checked_ids(
    project: &Project,
    ids: Option<Vec<String>>,
) -> Result<Option<HashSet<String>>, String> {
    let Some(ids) = ids else {
        return Ok(None);
    };
    let known: HashSet<_> = project.clips.iter().map(|c| &c.id).collect();
    if let Some(missing) = ids.iter().find(|id| !known.contains(*id)) {
        return Err(format!("no clip {missing}"));
    }
    Ok(Some(ids.into_iter().collect()))
}

#[allow(clippy::cast_possible_truncation)]
fn keep_left_edge(before: &Clip, after: &mut Clip, patch: &Value) {
    let (
        ClipContent::Text { text: old, .. },
        ClipContent::Text {
            text,
            style,
            transform,
            ..
        },
    ) = (&before.content, &mut after.content)
    else {
        return;
    };
    if text == old
        || style.align != edit_core::TextAlign::Left
        || patch.get("transform").is_some()
        || patch.pointer("/keyframes/x").is_some()
    {
        return;
    }
    let grow = ((crate::languages::width_of(text, style) - crate::languages::width_of(old, style))
        / 2.) as f32;
    if !grow.is_finite() || grow.abs() < 0.5 {
        return;
    }
    transform.x += grow * transform.scale;
    let scales = after.keyframes.get("scale").cloned().unwrap_or_default();
    if let Some(xs) = after.keyframes.get_mut("x") {
        for key in xs {
            key.value += grow
                * scales
                    .iter()
                    .find(|s| s.frame == key.frame)
                    .map_or(transform.scale, |s| s.value);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Patch {
    One,
    Batch,
    Plan,
}

/// Apply in timeline storage order. A plan can fix a short source in a later
/// operation, so only direct changes enforce the source length here.
pub(super) fn patch_selected(
    project: &mut Project,
    ids: &BTreeSet<String>,
    patch: &Value,
    mode: Patch,
    mut changed: impl FnMut(&Clip, &Clip),
) -> Result<(), String> {
    let mut assigned;
    let patch = if mode != Patch::Batch && patch.string("track") == Some("new") {
        let kind = project
            .clips
            .iter()
            .find(|c| ids.contains(&c.id))
            .map_or(TrackKind::Video, kind_of);
        assigned = patch.clone();
        assigned.put_if_object("track", Value::String(project.add_track(kind)));
        &assigned
    } else {
        patch
    };
    let mut shortage = None;
    for i in 0..project.clips.len() {
        let Some(current) = project.clips.get(i).filter(|c| ids.contains(&c.id)) else {
            continue;
        };
        let mut value = clip_json(current);
        merge_clip(&mut value, patch);
        value.put_if_object("id", Value::String(current.id.clone()));
        let batch_error;
        let prefix = match mode {
            Patch::One => "patched clip is invalid: ",
            Patch::Batch => {
                batch_error = format!("patched {} is invalid: ", current.id);
                &batch_error
            }
            Patch::Plan => "clip: ",
        };
        let mut next = clip_from(value, prefix)?;
        if mode == Patch::Plan {
            keep_left_edge(current, &mut next, patch);
        }
        if let Some(why) = crate::slowed::compounded_slowdown(project, &next, Some(current)) {
            return Err(why);
        }
        if mode != Patch::Plan && shortage.is_none() {
            shortage = runs_out(project, &next, Some(current));
        }
        changed(current, &next);
        if let Some(slot) = project.clips.get_mut(i) {
            *slot = next;
        }
    }
    shortage.map_or(Ok(()), Err)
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
        .string("name")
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
    patch.object("style").is_some_and(|style| {
        style.get("label").is_some_and(|one| !one.is_null())
            || style.get("color").is_some_and(|one| !one.is_null())
    })
}

/// A number as JavaScript prints it in a template.
pub fn js_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e21 {
        format!("{value:.0}")
    } else {
        format!("{value}")
    }
}

/// A clip that now plays past its source. Changing only its position or look
/// must not make an existing short source block an unrelated edit.
pub fn runs_out(project: &Project, clip: &Clip, before: Option<&Clip>) -> Option<String> {
    let (media_id, source_in, speed) = clip.playback()?;
    if before.is_some_and(|was| {
        was.duration == clip.duration
            && was.playback().is_some_and(|(id, from, rate)| {
                id == media_id
                    && from.to_bits() == source_in.to_bits()
                    && rate.to_bits() == speed.to_bits()
            })
    }) {
        return None;
    }
    let media = project.media(media_id)?;
    if media.kind == MediaKind::Image || media.duration.is_nan() || media.duration <= 0.0 {
        return None;
    }
    let fps = project.fps();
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
    None
}

/// Every pair of clips overlapping on a track, to go with the first one the check names (edit_plan.ts `everyOverlap`).
pub fn every_overlap(project: &Project) -> String {
    let mut shown = Vec::new();
    let mut count = 0;
    let span = |clip: &Clip| format!("{} [{},{})", clip.id, clip.start, clip.end());
    for track in &project.tracks {
        for ((_, a), (_, b)) in overlaps(project, track) {
            count += 1;
            if shown.len() < 24 {
                let label = project
                    .track_label(&track.id)
                    .unwrap_or_else(|| track.id.clone());
                shown.push(format!("{} and {} on {label}", span(a), span(b)));
            }
        }
    }
    if count < 2 {
        return String::new();
    }
    let more = if count > shown.len() {
        format!("; and {} more", count - shown.len())
    } else {
        String::new()
    };
    format!(" ({count} overlaps in all, as [start,end) frames: {}{more}. Fix every one in the next plan)",shown.join("; "))
}

/// The empty stretches of the timeline, between its first frame and its last clip's end (frames, in order).
pub fn gaps_of(project: &Project) -> Vec<(i64, i64)> {
    let spans = project
        .clips
        .iter()
        .map(|clip| (clip.start, clip.end()))
        .collect();
    crate::spans::uncovered(0, project.duration(), spans)
}

/// The empty stretch on `track` at `frame`; None on a clip or after its last.
pub fn gap_on_track(project: &Project, track: &str, frame: i64) -> Option<(i64, i64)> {
    let mut start = 0;
    let mut end = i64::MAX;
    for clip in project.clips.iter().filter(|clip| clip.track == track) {
        if clip.contains(frame) {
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
    let merged = crate::spans::frames(gone.to_vec(), 0);
    let mut closed = 0;
    for (start, end) in merged.into_iter().rev() {
        if project.clips.iter().any(|clip| clip.overlaps(start, end)) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn clip(id: &str, start: i64, duration: i64) -> Clip {
        serde_json::from_value(
            json!({"type":"solid","id":id,"track":"v1","start":start,"duration":duration}),
        )
        .unwrap()
    }

    #[test]
    fn separation_keeps_untouched_neighbors_including_equal_starts() {
        let mut project = Project::new("p".into(), "test".into(), Default::default());
        project.tracks[0].hidden = true;
        project.clips = vec![clip("a", 0, 10), clip("b", 10, 10), clip("c", 20, 5)];
        let added = |c: &Clip| matches!(c.id.as_str(), "new" | "other");
        project.clips.insert(1, clip("new", 10, 80));
        project.clips.push(clip("other", 22, 1));
        assert!(every_overlap(&project).contains("2 overlaps in all"));
        assert_eq!(separate_overlaps(&mut project, added), ["new", "other"]);
        assert_eq!(project.clips.iter().filter(|c| c.track == "v1").count(), 3);
        assert!(project.tracks.iter().take(3).all(|t| t.hidden));
        assert!(separate_overlaps(&mut project, added).is_empty());
    }

    #[test]
    fn track_choice_skips_muted_audio_and_respects_touching_cuts() {
        let mut project = Project::new("p".into(), "test".into(), Default::default());
        project.tracks[3].muted = true;
        project.clips.push(clip("one", 0, 10));
        assert_eq!(
            free_track_from(&mut project, TrackKind::Audio, 0, 1, 2),
            "a5"
        );
        assert_eq!(
            free_track_from(&mut project, TrackKind::Video, 0, 10, 12),
            "v1"
        );
        assert_eq!(
            free_track_from(&mut project, TrackKind::Video, 0, 9, 12),
            "v2"
        );
        assert!(!project.holds_only("v2", |_| true));
    }
}
