//! The picture, read off the timeline alone (edit_plan.ts `audit`): frames nothing covers, footage played past its
//! end, the same picture or moment shown again, pictures glimpsed, shots held too long, transitions and pop-ups that
//! repeat or land together, a pause that jumps, copies stacked on themselves, stills with nothing designed round them.

use crate::patterns::PatternExt as _;
use edit_formats::JoinText as _;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use edit_core::{Clip, ClipContent, Media, MediaKind, ScriptBlock};
use serde_json::{json, Value};

use super::view::{is_narration, joined, name, one, pattern, shared, two, uncovered, whole, View};

/// Seconds a B-roll shot may hold before the check asks for a new one.
const LONGEST_BROLL_SHOT: f64 = 4.5;
/// A picture seen for less than this between two others reads as a glitch.
const GLIMPSE_SECONDS: f64 = 0.5;
/// More video tracks than this (and than the most clips on screen at once) is too many.
const MOST_VIDEO_TRACKS: i64 = 12;

pattern!(GRAPHICS, r"[\\/]graphics[\\/]");
pattern!(FACE_WINDOW, r"^(File Viewer|Photo inset)");
pattern!(HOUSE_PICTURE, r"^(desktop|frame|board|paper|map)-");
pattern!(MEANT_QUICK, r"(?i)flash|dissolve|glitch|whip|shutter");
pattern!(MAP_STAND_IN, r"^map-\w+(-wait)?-first\.jpg$");
pattern!(OWN_STILL, r" \d+\.\d{2}s\.png$");
pattern!(WORDS_ONLY, r"^(Subtitle|Caption|Countdown|Film look · tag)");

/// What every edit is checked for, a Short's too: frames with no picture, files played past their end or gone.
pub fn basics(view: &View) -> Vec<Value> {
    let mut issues = Vec::new();
    let covered: Vec<(i64, i64)> = view
        .shown()
        .filter(|clip| {
            matches!(
                clip.content,
                ClipContent::Video { .. } | ClipContent::Solid { .. }
            )
        })
        .map(|clip| (clip.start, clip.end()))
        .collect();
    for (from, to) in uncovered(0, view.total, covered) {
        let fix = if to == view.total {
            "no picture covers the frame at the end: extend the last shot or end the edit where its picture ends"
        } else {
            "no picture covers the frame here: extend the neighbouring shot, place one over the gap, or close the gap"
        };
        issues.push(json!({ "kind": "picture_gap", "start": from, "end": to, "fix": fix }));
    }
    for clip in view.clips() {
        let Some((source_in, speed)) = clip.source_timing() else {
            continue;
        };
        let Some(media) = view.media(clip) else {
            issues.push(json!({ "kind": "missing_media", "clip": clip.id, "start": clip.start, "fix": "its media isn't in the project: delete the clip or import the file again" }));
            continue;
        };
        if media.kind != MediaKind::Image
            && source_in + view.seconds(clip.duration) * speed > media.duration + 1.0 / view.fps
        {
            issues
                .push(json!({ "kind": "source_exhausted", "clip": clip.id, "start": clip.start }));
        }
    }
    for track in &view.project.tracks {
        let mut on: Vec<&Clip> = view.clips().filter(|clip| clip.track == track.id).collect();
        on.sort_by_key(|clip| clip.start);
        for pair in on.windows(2) {
            if let [a, b] = pair {
                if b.start < a.end() {
                    issues.push(json!({ "kind": "overlap", "clips": [a.id, b.id], "start": b.start, "end": a.end().min(b.end()) }));
                }
            }
        }
    }
    issues
}

/// The rest of the picture's checks, for a full edit.
pub fn issues(view: &View, varied_transitions: bool, held_broll: bool) -> Vec<Value> {
    let mut issues = Vec::new();
    let faces: HashSet<&str> = view
        .clips()
        .filter(|clip| clip.is_video() && FACE_WINDOW.is(name(clip)))
        .filter_map(Clip::media_id)
        .collect();
    repeated_pictures(view, &faces, &mut issues);
    faces_overused(view, &faces, &mut issues);
    windows_overused(view, &mut issues);
    links_misaligned(view, &mut issues);
    for clip in view.clips() {
        let shortest = if clip.is_video() { 8 } else { 3 };
        if clip.duration < shortest
            && !clip.is_audio()
            && !matches!(clip.content, ClipContent::Adjustment { .. })
        {
            issues.push(json!({ "kind": "sliver", "clip": clip.id, "start": clip.start, "frames": clip.duration }));
        }
    }
    issues.extend(glimpses(view));
    repeated_broll(view, &mut issues);
    popups_together(view, &mut issues);
    bare_cards(view, &mut issues);
    if varied_transitions {
        repetitive_transitions(view, &mut issues);
    }
    if !held_broll {
        long_broll(view, &mut issues);
    }
    pause_jumps(view, &mut issues);
    stacked_copies(view, &mut issues);
    bare_stills(view, &mut issues);
    too_many_tracks(view, &mut issues);
    issues
}

/// The same picture in more than one place. House pictures don't count, nor a person's photo in their window: each
/// person keeps the one they were introduced with. The same picture brought in twice is one picture.
fn repeated_pictures(view: &View, faces: &HashSet<&str>, issues: &mut Vec<Value>) {
    type Places<'a> = (&'a str, Vec<(i64, i64)>);
    let mut shown: BTreeMap<String, Places> = BTreeMap::new();
    for clip in view.shown().filter(|clip| clip.is_video()) {
        let Some(media) = view.media(clip).filter(|media| {
            media.kind == MediaKind::Image
                && !GRAPHICS.is(&media.path)
                && !faces.contains(media.id.as_str())
        }) else {
            continue;
        };
        shown
            .entry(format!("{}|{}x{}", media.name, media.width, media.height))
            .or_insert_with(|| (media.id.as_str(), Vec::new()))
            .1
            .push((clip.start, clip.end()));
    }
    for (media, spans) in shown.into_values() {
        let places = joined(spans, view.frames(2.0));
        if let Some((second, _)) = places.get(1) {
            issues.push(json!({
                "kind": "repeated_picture",
                "media": media,
                "start": second,
                "at": places.iter().map(|(from, _)| *from).collect::<Vec<_>>(),
                "fix": "the same picture shows in more than one place: use another picture for all but one",
            }));
        }
    }
}

/// A person's photo in narration after narration.
fn faces_overused(view: &View, faces: &HashSet<&str>, issues: &mut Vec<Value>) {
    let second = view.frames(1.0);
    let voiced: Vec<(i64, i64)> = view
        .shown()
        .filter(|clip| is_narration(clip))
        .map(|clip| (clip.start - second, clip.end()))
        .collect();
    if voiced.len() < 4 {
        return;
    }
    let mut seen: BTreeMap<&str, BTreeSet<usize>> = BTreeMap::new();
    for clip in view.shown().filter(|clip| clip.is_video()) {
        // The window's own frame (a File Viewer's chrome) is no one's face.
        let Some(media) = view.media(clip).filter(|media| {
            faces.contains(media.id.as_str())
                && media.kind == MediaKind::Image
                && !GRAPHICS.is(&media.path)
                && !HOUSE_PICTURE.is(&media.name)
        }) else {
            continue;
        };
        if let Some(index) = voiced
            .iter()
            .position(|(from, to)| clip.start >= *from && clip.start < *to)
        {
            seen.entry(media.id.as_str()).or_default().insert(index);
        }
    }
    for (media, cut_ins) in seen {
        if cut_ins.len() > 2 {
            issues.push(json!({
                "kind": "face_overused",
                "media": media,
                "cut_ins": cut_ins.len(),
                "fix": "keep this photo where the person is first named and where the story turns on them (two cut-ins at most); elsewhere show what the words say: the room, the place, a record, a line of the case written out",
            }));
        }
    }
}

/// The Windows screen on most cut-ins: about half at most.
fn windows_overused(view: &View, issues: &mut Vec<Value>) {
    let cut_ins = view.cut_ins();
    let desktops = view
        .clips()
        .filter(|clip| name(clip).ends_with("Desktop · wallpaper"))
        .count();
    if cut_ins >= 4 && desktops > cut_ins.div_ceil(2).max(2) {
        issues
            .push(json!({ "kind": "windows_overused", "desktops": desktops, "cut_ins": cut_ins }));
    }
}

fn links_misaligned(view: &View, issues: &mut Vec<Value>) {
    let mut links: BTreeMap<&str, Vec<&Clip>> = BTreeMap::new();
    for clip in view.clips() {
        if let Some(link) = clip.link.as_deref() {
            links.entry(link).or_default().push(clip);
        }
    }
    for (link, clips) in links {
        for video in clips.iter().filter(|clip| clip.is_video()) {
            for audio in clips.iter().filter(|clip| clip.is_audio()) {
                if video.start != audio.start || video.duration != audio.duration {
                    issues.push(json!({ "kind": "linked_audio_misaligned", "link": link, "video": video.id, "audio": audio.id, "start": video.start }));
                }
            }
        }
    }
}

/// The picture actually on top between each pair of boundaries. A transition and the shots underneath
/// it have separate jobs. When checking the cut we need the layers *below* the effect.
type Shot<'a> = (i64, i64, Option<&'a Clip>);
fn shots<'a>(view: &View<'a>, underlying: bool) -> Vec<Shot<'a>> {
    shots_of(view, |clip| {
        !underlying || !super::transitions::is_one(view, clip)
    })
}

fn shots_of<'a>(view: &View<'a>, counts: impl Fn(&Clip) -> bool) -> Vec<Shot<'a>> {
    let (width, height) = view.frame();
    let fills = |clip: &Clip| {
        let ClipContent::Video {
            transform, opacity, ..
        } = &clip.content
        else {
            return false;
        };
        let Some(media) = view.media(clip) else {
            return false;
        };
        if *opacity < 0.9 || media.kind == MediaKind::Audio {
            return false;
        }
        let (fit, w, h) = view.fit(media);
        let scale = fit * f64::from(transform.scale);
        let (cx, cy) = (
            width / 2.0 + f64::from(transform.x),
            height / 2.0 + f64::from(transform.y),
        );
        cx - w * scale / 2.0 <= width * 0.02
            && cx + w * scale / 2.0 >= width * 0.98
            && cy - h * scale / 2.0 <= height * 0.02
            && cy + h * scale / 2.0 >= height * 0.98
    };
    // Sweep once, even on an hour-long edit. Track level and then clip order break ties as in the player.
    let mut events = BTreeMap::<i64, Vec<_>>::new();
    events.entry(0).or_default();
    events.entry(view.total).or_default();
    for (i, clip) in view.shown().enumerate() {
        if !clip.overlaps(0, view.total) || clip.duration <= 0 || !fills(clip) || !counts(clip) {
            continue;
        }
        let key = (view.level(clip), i);
        events
            .entry(clip.start.max(0))
            .or_default()
            .push((key, Some(clip)));
        events
            .entry(clip.end().min(view.total))
            .or_default()
            .push((key, None));
    }
    let mut active = BTreeMap::new();
    let mut runs: Vec<Shot<'a>> = Vec::new();
    for (at, events) in events {
        for (key, clip) in events {
            if let Some(clip) = clip {
                active.insert(key, clip);
            } else {
                active.remove(&key);
            }
        }
        let top = active.last_key_value().map(|(_, clip)| *clip);
        if let Some(last) = runs.last_mut() {
            if last.2.map(|c| &c.id) == top.map(|c| &c.id) {
                continue;
            }
            last.1 = at;
        }
        if at < view.total {
            runs.push((at, view.total, top));
        }
    }
    runs
}

fn changed(view: &View, before: &Clip, after: &Clip, at: i64) -> bool {
    let moment = |clip: &Clip| {
        let (source, speed) = clip.source_timing()?;
        Some(source + view.seconds(at - clip.start) * speed)
    };
    match (
        before.media_id(),
        after.media_id(),
        moment(before),
        moment(after),
    ) {
        (Some(a), Some(b), Some(from), Some(to)) => {
            view.footage_id(a) != view.footage_id(b) || (from - to).abs() > view.seconds(1)
        }
        _ => before.id != after.id,
    }
}

/// The shots up while `fx` plays, and the one before it.
fn beside<'r, 'a>(runs: &'r [Shot<'a>], fx: &Clip) -> &'r [Shot<'a>] {
    let start = runs
        .partition_point(|(_, to, _)| *to < fx.start)
        .saturating_sub(1);
    let stop = runs.partition_point(|(from, _, _)| *from <= fx.end() + 1);
    runs.get(start..stop).unwrap_or_default()
}

pub(super) fn check_transitions(view: &View, effects: &[&Clip], issues: &mut Vec<Value>) {
    if effects.is_empty() {
        return;
    }
    let runs = shots(view, true);
    // Our own graphics fill the frame but can be see-through (captions, key lines), with the real cut under them.
    let footage = shots_of(view, |clip| {
        !super::transitions::is_one(view, clip)
            && view.media(clip).is_none_or(|media| media.effect.is_none())
    });
    for fx in effects {
        // A fade in from or out to black (including the opening dip) needs no second picture.
        if fx.start <= 0 || fx.end() >= view.total || name(fx).eq_ignore_ascii_case("Opening dip") {
            continue;
        }
        let at = fx.start + fx.duration / 2;
        let around = beside(&runs, fx);
        // A one- or two-frame gap or sliver between shots is still a glitch under a transition.
        if let Some((frame, _, _)) = around.iter().find(|(from, to, _)| {
            *from > 0 && *to < view.total && *from <= fx.end() && *to >= fx.start && to - from <= 2
        }) {
            issues.push(json!({"kind":"transition_glitch","clip":fx.id,"at":frame,
                "fix":"A stray frame or gap shows through this transition. Trim the shots to meet on one cut and check it with the sound."}));
            continue;
        }
        let cuts = |shots: &[Shot]| {
            shots.windows(2).any(|pair| match pair {
                [(_, _, before), (frame, _, after)] if (fx.start..=fx.end()).contains(frame) => {
                    // A picture that comes or goes (a card over a smaller shot) is a change too.
                    before
                        .zip(*after)
                        .is_none_or(|(before, after)| changed(view, before, after, *frame))
                }
                _ => false,
            })
        };
        let cut = cuts(around) || cuts(beside(&footage, fx));
        // If there is no picture either side (title over black), a transition may be intentional.
        if !cut
            && around
                .iter()
                .any(|(from, to, clip)| *from <= at && *to > at && clip.is_some())
        {
            issues.push(json!({"kind":"transition_without_cut","clip":fx.id,"at":at,
                "fix":"This transition plays over continuous footage. Move it and its sound to a real change of shot, or remove both."}));
        }
    }
}

/// Pictures on screen for under half a second between two others, however long the clip, because the rest of it is
/// under something else. Flashes, dissolves and glitches are meant to be quick.
pub fn glimpses(view: &View) -> Vec<Value> {
    let runs = shots(view, false);
    let shortest = view.frames(GLIMPSE_SECONDS);
    runs.windows(3)
        .filter_map(|three| {
            let [(_, _, Some(_)), (start, end, Some(clip)), (_, _, Some(_))] = three else {
                return None;
            };
            (end - start < shortest && !MEANT_QUICK.is(name(clip))).then(|| {
                json!({ "kind": "glimpse", "clip": clip.id, "start": start, "frames": end - start, "fix": "a picture seen this briefly reads as a glitch: end the shot where the one over it starts (or start it where that ends), or hold the shot either side over it" })
            })
        })
        .collect()
}

/// The same moment of footage as B-roll in two places (cuts of one moment butted together are one shot).
fn repeated_broll(view: &View, issues: &mut Vec<Value>) {
    let apart = view.frames(2.0);
    let shots: Vec<(&Clip, &str, f64, f64)> = view
        .clips()
        .filter(|clip| clip.is_video() && !view.on_base(clip))
        .filter_map(|clip| {
            let media = view
                .media(clip)
                .filter(|media| media.kind == MediaKind::Video)?;
            let (from, speed) = clip.source_timing()?;
            Some((
                clip,
                media.id.as_str(),
                from,
                from + view.seconds(clip.duration) * speed,
            ))
        })
        .collect();
    for (index, (clip, media, from, to)) in shots.iter().enumerate() {
        for (other, other_media, other_from, other_to) in shots.iter().skip(index + 1) {
            let overlap = to.min(*other_to) - from.max(*other_from);
            let gap = (other.start - clip.end()).max(clip.start - other.end());
            if media == other_media && overlap >= 1.0 && gap > apart {
                issues.push(json!({ "kind": "repeated_broll", "clips": [clip.id, other.id], "media": media, "start": clip.start.max(other.start), "seconds_shared": one(overlap) }));
            }
        }
    }
}

/// Two windows or insets opening under half a second apart.
fn popups_together(view: &View, issues: &mut Vec<Value>) {
    let mut pops: Vec<&Clip> = view
        .clips()
        .filter(|clip| matches!(name(clip), "File Viewer" | "Photo inset"))
        .collect();
    pops.sort_by_key(|clip| clip.start);
    for pair in pops.windows(2) {
        if let [a, b] = pair {
            if b.start - a.start < view.frames(0.5) {
                issues.push(json!({ "kind": "popups_together", "clips": [a.id, b.id], "at": b.start, "fix": "open them at least a second apart, each on its own words" }));
            }
        }
    }
}

/// A narration card with nothing over it is a black screen with words.
fn bare_cards(view: &View, issues: &mut Vec<Value>) {
    let blocks = view
        .project
        .script_blocks()
        .iter()
        .filter_map(|block| match block {
            ScriptBlock::Narration { clip, .. } => Some(clip),
            ScriptBlock::Footage { .. } => None,
        });
    for (number, card) in (1..).zip(blocks) {
        let Some(card) = card.as_deref().and_then(|id| view.project.clip(id)) else {
            continue;
        };
        let bottom = view.level(card);
        let over = view
            .shown()
            .filter(|clip| clip.is_video() && view.level(clip) > bottom)
            .map(|clip| (clip.start, clip.end()))
            .collect();
        let bare: i64 = uncovered(card.start, card.end(), over)
            .iter()
            .map(|(from, to)| to - from)
            .sum();
        if bare >= 6 {
            issues.push(json!({ "kind": "bare_card", "cut_in": number, "card": card.id, "start": card.start, "uncovered_frames": bare }));
        }
    }
}

/// A run of four transitions alike, or of eight alternating between two, reads as a template.
fn repetitive_transitions(view: &View, issues: &mut Vec<Value>) {
    let mut cuts: Vec<(i64, &str)> = view
        .clips()
        .filter_map(|clip| {
            let kind = match name(clip) {
                "Dip" => "dip",
                "Flash" => "flash",
                "Drop" => "drop",
                other if other.ends_with("vertical drop") => "drop",
                other if other.to_lowercase().contains("glitch") => "glitch",
                _ => return None,
            };
            Some((clip.start + clip.duration / 2, kind))
        })
        .collect();
    cuts.sort_unstable();
    let mut at = 0;
    while at < cuts.len() {
        let alike = |period: usize| {
            let mut stop = at + period;
            while stop < cuts.len()
                && cuts.get(stop).map(|cut| cut.1) == cuts.get(stop - period).map(|cut| cut.1)
            {
                stop += 1;
            }
            stop.min(cuts.len())
        };
        let (same, alternating) = (alike(1), alike(2));
        let stop = if same - at >= 4 {
            same
        } else if alternating - at >= 8 {
            alternating
        } else {
            at += 1;
            continue;
        };
        let run = cuts.get(at..stop).unwrap_or_default();
        issues.push(json!({
            "kind": "repetitive_transitions",
            "start": run.first().map(|cut| cut.0),
            "end": run.last().map(|cut| cut.0),
            "count": run.len(),
            "pattern": run.iter().take(2).map(|cut| cut.1).join_text(", "),
            "fix": "vary them for their moments: flash or shutter, crossfade, dip, drop",
        }));
        at = stop;
    }
}

/// B-roll that holds one shot too long: the longest stretch of it with nothing over it.
fn long_broll(view: &View, issues: &mut Vec<Value>) {
    let longest = view.frames(LONGEST_BROLL_SHOT);
    let over: Vec<&Clip> = view
        .shown()
        .filter(|clip| {
            (clip.is_video() && !name(clip).contains("B-roll:"))
                || (clip.is_text() && !WORDS_ONLY.is(name(clip)) && !view.on_subtitles(clip))
        })
        .collect();
    for clip in view.clips().filter(|clip| {
        clip.is_video()
            && !view.on_base(clip)
            && name(clip).contains("B-roll:")
            && clip.duration > longest
    }) {
        let own = view.level(clip);
        let covers = over
            .iter()
            .filter(|other| view.level(other) > own && shared(clip, other) > 0)
            .map(|other| (other.start, other.end()))
            .collect();
        let most = uncovered(clip.start, clip.end(), covers)
            .iter()
            .map(|(from, to)| to - from)
            .max()
            .unwrap_or(0);
        if most > longest {
            issues.push(json!({
                "kind": "long_broll_shot",
                "clip": clip.id,
                "start": clip.start,
                "seconds": one(view.seconds(most)),
                "fix": "a new shot every ~3–4 s (cover_cut_in again with more shots: other moments, a punch-in on a face), or a picture over the stretch",
            }));
        }
    }
}

/// A pause that doesn't start at the zoom of the shot it cuts from.
fn pause_jumps(view: &View, issues: &mut Vec<Value>) {
    for pause in view
        .shown()
        .filter(|clip| clip.is_video() && name(clip) == "Pause")
    {
        let before = view
            .shown()
            .filter(|clip| {
                clip.is_video()
                    && clip.media_id() == pause.media_id()
                    && (clip.end() - pause.start).abs() <= 1
                    && name(clip) != "Pause"
            })
            .max_by_key(|clip| view.level(clip));
        let Some(before) = before else { continue };
        let from = View::framing(before, before.duration - 1).2;
        let to = View::framing(pause, 0).2;
        if (from - to).abs() / from.max(to).max(f64::EPSILON) > 0.05 {
            let three = |value: f64| (value * 1000.0).round() / 1000.0;
            issues.push(json!({ "kind": "pause_jump", "clip": pause.id, "at": pause.start, "from": two(from), "to": two(to), "fix": format!("start the pause at the shot's zoom: its scale keys from {} to about {}", three(from), three(from * 1.08)) }));
        }
    }
}

/// One clip copied onto other tracks at the same frames, which doubles its shadow and every later edit.
fn stacked_copies(view: &View, issues: &mut Vec<Value>) {
    let mut seen: HashSet<String> = HashSet::new();
    let mut copies: Vec<&Clip> = Vec::new();
    for clip in view.shown() {
        let ClipContent::Video {
            media,
            source_in,
            transform,
            crop,
            ..
        } = &clip.content
        else {
            continue;
        };
        let key = json!([
            media,
            clip.start,
            clip.duration,
            whole(source_in * 1000.0),
            transform,
            clip.keyframes,
            crop
        ])
        .to_string();
        if !seen.insert(key) {
            copies.push(clip);
        }
    }
    if let Some(first) = copies.first() {
        issues.push(json!({ "kind": "stacked_copies", "clips": copies.iter().take(12).map(|clip| &clip.id).collect::<Vec<_>>(), "start": first.start, "count": copies.len(), "fix": "delete these: each is an exact copy of a clip already there at the same frames" }));
    }
}

/// Whether something designed is over a still: a framed picture, a gradient, a blur or the film look.
fn designed_over(view: &View, clip: &Clip) -> bool {
    let own = view.level(clip);
    view.clips().any(|other| {
        other.id != clip.id
            && view.level(other) > own
            && shared(other, clip) > 0
            && match &other.content {
                ClipContent::Video { frame, .. } => frame.is_some(),
                ClipContent::Solid { gradient, .. } => gradient.is_some(),
                ClipContent::Adjustment { blur, grade, .. } => {
                    blur.radius > 0.0 || grade.grain > 0.0
                }
                _ => false,
            }
    })
}

/// A found photo or still as plain B-roll, `letterboxed` when it doesn't even fill the frame.
fn bare_stills(view: &View, issues: &mut Vec<Value>) {
    let (width, height) = view.frame();
    for clip in view.shown() {
        let ClipContent::Video {
            transform,
            frame: None,
            ..
        } = &clip.content
        else {
            continue;
        };
        let Some(media) = view.media(clip).filter(|media| still(media)) else {
            continue;
        };
        // A dissolve's copy of a shot is judged as that shot.
        if name(clip).starts_with("Dissolve ·") || designed_over(view, clip) {
            continue;
        }
        let (fit, w, h) = view.fit(media);
        let smallest = smallest_scale(clip, transform.scale);
        let (half_w, half_h) = (w * smallest * fit / 2.0, h * smallest * fit / 2.0);
        let letterboxed = f64::from(transform.x).abs() + width / 2.0 > half_w + 1.0
            || f64::from(transform.y).abs() + height / 2.0 > half_h + 1.0;
        // A frame of the project's own footage filling the frame is the tape's picture held, not a found photo.
        if !letterboxed && OWN_STILL.is(&media.name) {
            continue;
        }
        issues.push(json!({ "kind": "bare_still", "clip": clip.id, "start": clip.start, "media": media.id, "letterboxed": letterboxed, "fix": "a found photo goes on screen inside a designed graphic of yours (a framed card, a board), or give it a frame or the film look" }));
    }
}

/// A picture file that's one a person would see as a photo: not an effect's stand-in, nor a moving map's.
fn still(media: &Media) -> bool {
    media.kind == MediaKind::Image && media.effect.is_none() && !MAP_STAND_IN.is(&media.name)
}

pub fn smallest_scale(clip: &Clip, own: f32) -> f64 {
    clip.keyframes
        .get("scale")
        .and_then(|keys| {
            keys.iter()
                .map(|key| f64::from(key.value))
                .min_by(f64::total_cmp)
        })
        .unwrap_or_else(|| f64::from(own))
}

/// An edit taller than it needs: more tracks than clips ever on screen at once.
fn too_many_tracks(view: &View, issues: &mut Vec<Value>) {
    let tracks: HashSet<&str> = view
        .project
        .tracks
        .iter()
        .filter(|track| track.kind == edit_core::TrackKind::Video)
        .map(|track| track.id.as_str())
        .collect();
    let mut edges: Vec<(i64, i64)> = view
        .clips()
        .filter(|clip| tracks.contains(clip.track.as_str()))
        .flat_map(|clip| [(clip.start, 1), (clip.end(), -1)])
        .collect();
    edges.sort_unstable();
    let (mut open, mut peak) = (0, 0);
    for (_, step) in edges {
        open += step;
        peak = peak.max(open);
    }
    let needed = (peak + 1).max(MOST_VIDEO_TRACKS);
    let count = i64::try_from(tracks.len()).unwrap_or(i64::MAX);
    if count > needed {
        issues.push(json!({ "kind": "too_many_tracks", "video_tracks": count, "needed": needed, "fix": "tidy_tracks" }));
    }
}
