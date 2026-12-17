//! A plan of operations applied as one change (edit_plan.ts `applyWith`, edit_tools.ts `applyEditPlan`): every
//! operation on a copy of the project, an operation's result kept under its alias (`as`) for a later one's
//! `{"$ref": "alias/pointer"}`, then the post-passes (clips a plan left overlapping moved onto their own track, words
//! lifted over blurs, the tracks the plan used packed down), the project validated and checked for footage played past
//! its end, and saved at once or not at all ("nothing saved"). A plan read on a revision since overtaken by work that
//! changed nothing it changes still saves (`seen`), up to `PLAN_SAVE_TRIES` saves landing meanwhile.
//!
//! The operations here: `add`, `update` (a linked pair moved together), `delete`, `keyframes`, `markers`,
//! `tidy_tracks`, and the picture's own (`checks/framing.rs`, `checks/vignettes.rs`): `fill_frame`, `blur_bars`,
//! `ease_vignettes`. The graphics and sound operations (`cover_cut_in`, `transition`, `evidence_board`, `film_look`,
//! `red_quote`, `annotate`, `call`, `both_ears`) rest on modules not ported yet and refuse the plan saying so; V1's
//! hardcoded graphics are refused as retired, as the Bun server does.
//!
//! Every plan is also held to what Edit sets by itself: zooms inside what their source holds, the vignettes it laid
//! fading in and out, typing sounds exactly as long as their lines type.

use std::collections::{BTreeSet, HashMap};

use edit_core::{Clip, ClipContent, Keyframe, Project, TrackKind};
use serde_json::{json, Map, Value};

use super::common::{clip_from, clip_json, live};
use super::edit::with_sound;
use super::project::{
    every_overlap, free_track, merge_clip, placed_key, play_key, runs_out, separate_overlaps,
    tidy_tracks, touches_people, track_above,
};
use super::review::{scoped_audit, with_review};
use crate::checks::{framing, sounds, vignettes};
use crate::mcp::registry::{int_of, Answer, ToolCall};
use crate::store::UpdateError;

/// How many times a plan's save goes on over Edit's own saves landing while it's made.
pub const PLAN_SAVE_TRIES: usize = 8;

/// V1's hardcoded graphics operations, retired for coded effects.
const RETIRED: [&str; 17] = [
    "desktop",
    "file_viewer",
    "desktop_profile",
    "evidence_card",
    "photo_inset",
    "map_pin",
    "split_screen",
    "date_title",
    "intro_captions",
    "countdown",
    "fast_forward",
    "pause",
    "disclaimer",
    "text_slam",
    "timeline_bar",
    "title_collage",
    "place_label",
];

/// Operations the Bun server has that rest on modules this server doesn't yet.
const NOT_HERE: [&str; 8] = [
    "cover_cut_in",
    "transition",
    "evidence_board",
    "film_look",
    "red_quote",
    "annotate",
    "call",
    "both_ears",
];

/// What a plan did.
pub struct Applied {
    pub results: Vec<Value>,
    pub separated: Vec<String>,
    pub zoom_capped: Vec<crate::sharpness::ZoomCap>,
    /// Box blurs now moving with the picture they cover.
    pub bound: Vec<String>,
}

/// serde_json's `Value::pointer` (RFC 6901).
fn pointer_of<'a>(value: &'a Value, pointer: &str) -> Option<&'a Value> {
    if pointer.is_empty() {
        return Some(value);
    }
    value.pointer(pointer)
}

/// `{"$ref": "name/pointer"}` replaced by what that alias's operation returned.
fn resolve(value: Value, refs: &HashMap<String, Value>) -> Result<Value, String> {
    match value {
        Value::Object(fields) => {
            if fields.len() == 1 {
                if let Some(Value::String(reference)) = fields.get("$ref") {
                    let (name, pointer) = match reference.split_once('/') {
                        Some((name, rest)) => (name, format!("/{rest}")),
                        None => (reference.as_str(), String::new()),
                    };
                    return refs
                        .get(name)
                        .and_then(|found| pointer_of(found, &pointer))
                        .cloned()
                        .ok_or_else(|| {
                            format!(
                                "unknown reference {reference}; use an earlier operation's alias"
                            )
                        });
                }
            }
            let mut out = Map::new();
            for (key, value) in fields {
                out.insert(key, resolve(value, refs)?);
            }
            Ok(Value::Object(out))
        }
        Value::Array(items) => Ok(Value::Array(
            items
                .into_iter()
                .map(|item| resolve(item, refs))
                .collect::<Result<_, _>>()?,
        )),
        other => Ok(other),
    }
}

fn clip_type(clip: &Clip) -> &'static str {
    match &clip.content {
        ClipContent::Video { .. } => "video",
        ClipContent::Audio { .. } => "audio",
        ClipContent::Text { .. } => "text",
        ClipContent::Adjustment { .. } => "adjustment",
        ClipContent::Solid { .. } => "solid",
        ClipContent::Waveform { .. } => "waveform",
    }
}

/// The clips a selector picks, sorted (edit_plan.ts `selected`).
pub fn selected(project: &Project, select: Option<&Value>) -> Result<Vec<String>, String> {
    const FIELDS: [&str; 8] = [
        "ids",
        "track",
        "label",
        "media",
        "name_prefix",
        "type",
        "start",
        "end",
    ];
    let select = select.cloned().unwrap_or(Value::Null);
    let Some(picked) = select.as_object() else {
        return Err(format!(
            "select: invalid type: {}, expected struct Selector",
            if select.is_null() {
                "null".to_owned()
            } else {
                "a value".to_owned()
            }
        ));
    };
    if let Some(unknown) = picked.keys().find(|key| !FIELDS.contains(&key.as_str())) {
        return Err(format!(
            "select: unknown field `{unknown}`, expected one of `ids`, `track`, `label`, `media`, `name_prefix`, `type`, `start`, `end`"
        ));
    }
    let string = |key: &str| picked.get(key).and_then(Value::as_str).map(str::to_owned);
    let ids: Option<Vec<String>> = match picked.get("ids").filter(|ids| !ids.is_null()) {
        None => None,
        Some(ids) => {
            Some(serde_json::from_value(ids.clone()).map_err(|error| format!("select: {error}"))?)
        }
    };
    let (track, label, media, prefix, kind) = (
        string("track"),
        string("label"),
        string("media"),
        string("name_prefix"),
        string("type"),
    );
    let start = picked.get("start").and_then(int_of);
    let end = picked.get("end").and_then(int_of);
    if ids.is_none()
        && track.is_none()
        && label.is_none()
        && media.is_none()
        && prefix.is_none()
        && kind.is_none()
        && start.is_none()
        && end.is_none()
    {
        return Err("select needs at least one filter".to_owned());
    }
    if let Some(ids) = &ids {
        if let Some(missing) = ids.iter().find(|id| project.clip(id).is_none()) {
            return Err(format!("no clip {missing}"));
        }
    }
    let mut matched_media: Option<BTreeSet<String>> =
        media.as_ref().map(|one| BTreeSet::from([one.clone()]));
    if let (Some(matched), Some(source)) = (&mut matched_media, &media) {
        for own in &project.media {
            if crate::slowed::smoothed_info(own)
                .and_then(|info| info.of)
                .as_deref()
                == Some(source.as_str())
            {
                matched.insert(own.id.clone());
            }
        }
    }
    let mut out: BTreeSet<String> = BTreeSet::new();
    for clip in &project.clips {
        if ids.as_ref().is_some_and(|ids| !ids.contains(&clip.id))
            || track.as_ref().is_some_and(|track| &clip.track != track)
            || label.as_ref().is_some_and(|label| {
                !matches!(&clip.content, ClipContent::Text { style, .. } if style.label.as_ref().is_some_and(|own| &own.text == label))
            })
            || matched_media
                .as_ref()
                .is_some_and(|matched| clip.media_id().is_none_or(|media| !matched.contains(media)))
            || prefix
                .as_ref()
                .is_some_and(|prefix| !clip.name.as_deref().is_some_and(|name| name.starts_with(prefix.as_str())))
            || start.is_some_and(|start| clip.start < start)
            || end.is_some_and(|end| clip.start >= end)
            || kind.as_ref().is_some_and(|kind| clip_type(clip) != kind)
        {
            continue;
        }
        out.insert(clip.id.clone());
    }
    if out.is_empty() {
        return Err("no clips matched; check the selector in get_edit_context".to_owned());
    }
    Ok(out.into_iter().collect())
}

/// The sound already linked to the picture an audio clip asks to be linked to (edit_plan.ts `soundOf`).
pub(super) fn sound_of(project: &Project, fields: &Map<String, Value>) -> Option<String> {
    let link = fields.get("link")?.as_str()?;
    let picture = project.clips.iter().find(|clip| {
        matches!(clip.content, ClipContent::Video { .. })
            && (clip.id == link || clip.link.as_deref() == Some(link))
    })?;
    let picture_link = picture.link.as_deref()?;
    let start = fields
        .get("start")
        .and_then(Value::as_i64)
        .unwrap_or(picture.start);
    let from = fields
        .get("source_in")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let media = fields.get("media").and_then(Value::as_str);
    project
        .clips
        .iter()
        .find(|clip| {
            matches!(&clip.content, ClipContent::Audio { media: own, source_in, .. }
                if Some(own.as_str()) == media && (source_in - from).abs() < 1e-6)
                && clip.link.as_deref() == Some(picture_link)
                && clip.start == start
        })
        .map(|clip| clip.id.clone())
}

/// An operation's `clips`: the ids it's kept to, `None` for all of them.
fn clips_of(args: &Map<String, Value>) -> Option<Vec<String>> {
    let given = args.get("clips")?.as_array()?;
    Some(
        given
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
    )
}

/// An operation's `start` and `end` frames, either left out for no bound.
fn span_of(args: &Map<String, Value>) -> (Option<i64>, Option<i64>) {
    let frame = |key: &str| args.get(key).and_then(int_of);
    (frame("start"), frame("end"))
}

fn operation_on(project: &mut Project, args: &Map<String, Value>) -> Result<Value, String> {
    let Some(op) = args.get("op").and_then(Value::as_str) else {
        return Err("op is required".to_owned());
    };
    match op {
        "add" => {
            let Some(given) = args.get("clip").and_then(Value::as_object) else {
                return Err("clip must be an object".to_owned());
            };
            let mut fields = given.clone();
            let id = match fields.get("id").and_then(Value::as_str) {
                Some(id) => id.to_owned(),
                None => project.fresh_id("c"),
            };
            if project.clip(&id).is_some() {
                return Err(format!("clip {id} already exists; use update"));
            }
            if project.tracks.iter().any(|track| track.id == id)
                || project.media.iter().any(|media| media.id == id)
                || project.clips.iter().any(|clip| clip.link.as_deref() == Some(id.as_str()))
                || project.people.iter().any(|person| person.id == id)
            {
                return Err(format!(
                    "id {id} is already used by a track, media, link or person; pick another id"
                ));
            }
            fields.insert("id".to_owned(), json!(id));
            let kind = if fields.get("type").and_then(Value::as_str) == Some("audio") {
                TrackKind::Audio
            } else {
                TrackKind::Video
            };
            let Some(start) = fields.get("start").and_then(int_of) else {
                return Err("clip.start is required (frames)".to_owned());
            };
            let Some(length) = fields.get("duration").and_then(int_of) else {
                return Err("clip.duration is required (frames)".to_owned());
            };
            let end = start + length;
            let parent = (kind == TrackKind::Video)
                .then(|| fields.get("parent").and_then(Value::as_str))
                .flatten()
                .and_then(|parent| project.clip(parent))
                .filter(|parent| matches!(parent.content, ClipContent::Video { .. }))
                .map(|parent| parent.track.clone());
            match fields.get("track").and_then(Value::as_str) {
                Some("new") => {
                    let track = project.add_track(kind);
                    fields.insert("track".to_owned(), json!(track));
                }
                Some(_) => {}
                None => {
                    let track = match parent {
                        Some(parent) => track_above(project, &parent, start, end),
                        None => free_track(project, kind, start, end),
                    };
                    fields.insert("track".to_owned(), json!(track));
                }
            }
            let asked = fields.remove("sound") == Some(Value::Bool(true));
            if kind == TrackKind::Audio && given.get("id").and_then(Value::as_str).is_none() {
                if let Some(carried) = sound_of(project, &fields) {
                    return Ok(json!(carried));
                }
            }
            let adding = clip_from(Value::Object(fields), "clip: ")?;
            if let Some(compounded) = crate::slowed::compounded_slowdown(project, &adding, None) {
                return Err(compounded);
            }
            project.clips.push(adding);
            if asked {
                with_sound(project, &id);
            }
            Ok(json!(id))
        }
        "update" => {
            let ids = selected(project, args.get("select"))?;
            let Some(given) = args.get("patch").and_then(Value::as_object) else {
                return Err("patch must be an object".to_owned());
            };
            let mut patch = given.clone();
            if patch.get("track").and_then(Value::as_str) == Some("new") {
                let audio = project
                    .clips
                    .iter()
                    .find(|clip| ids.contains(&clip.id))
                    .is_some_and(|clip| matches!(clip.content, ClipContent::Audio { .. }));
                let track = project.add_track(if audio { TrackKind::Audio } else { TrackKind::Video });
                patch.insert("track".to_owned(), json!(track));
            }
            let patch = Value::Object(patch);
            let mut moved: Vec<(String, i64, i64, i64)> = Vec::new();
            let order: Vec<String> = project.clips.iter().map(|clip| clip.id.clone()).collect();
            for id in order {
                if !ids.contains(&id) {
                    continue;
                }
                let Some(clip) = project.clip(&id).cloned() else {
                    continue;
                };
                let (start, duration) = (clip.start, clip.duration);
                let mut value = clip_json(&clip);
                merge_clip(&mut value, &patch);
                if let Some(fields) = value.as_object_mut() {
                    fields.insert("id".to_owned(), json!(clip.id));
                }
                let next = clip_from(value, "clip: ")?;
                if let Some(compounded) = crate::slowed::compounded_slowdown(project, &next, Some(&clip)) {
                    return Err(compounded);
                }
                if let Some(link) = &next.link {
                    if next.start != start || next.duration != duration {
                        moved.push((link.clone(), next.start - start, duration, next.duration));
                    }
                }
                if let Some(slot) = project.clips.iter_mut().find(|one| one.id == id) {
                    *slot = next;
                }
            }
            let mut partners = Vec::new();
            if args.get("unlinked") != Some(&Value::Bool(true)) {
                let mut shifted = BTreeSet::new();
                for (link, shift, before, after) in moved {
                    if !shifted.insert(link.clone()) {
                        continue;
                    }
                    for clip in &mut project.clips {
                        if clip.link.as_deref() != Some(link.as_str()) || ids.contains(&clip.id) {
                            continue;
                        }
                        clip.start += shift;
                        if clip.duration == before {
                            clip.duration = after;
                        }
                        partners.push(clip.id.clone());
                    }
                }
            }
            Ok(json!({ "clips": ids, "linked_moved": partners }))
        }
        "delete" => {
            let mut ids: BTreeSet<String> = selected(project, args.get("select"))?.into_iter().collect();
            if args.get("unlinked") != Some(&Value::Bool(true)) {
                let links: BTreeSet<String> = project
                    .clips
                    .iter()
                    .filter(|clip| ids.contains(&clip.id))
                    .filter_map(|clip| clip.link.clone())
                    .collect();
                for clip in &project.clips {
                    if clip.link.as_ref().is_some_and(|link| links.contains(link)) {
                        ids.insert(clip.id.clone());
                    }
                }
            }
            project.clips.retain(|clip| !ids.contains(&clip.id));
            Ok(json!({ "clips": ids }))
        }
        "keyframes" => {
            let ids = selected(project, args.get("select"))?;
            let Some(param) = args.get("param").and_then(Value::as_str) else {
                return Err("param is required".to_owned());
            };
            let mut keys: Vec<Keyframe> = super::common::keyframes_from(args.get("keyframes"))?;
            keys.sort_by(|a, b| a.frame.partial_cmp(&b.frame).unwrap_or(std::cmp::Ordering::Equal));
            // Two keys on one frame: the later one given wins.
            keys.reverse();
            keys.dedup_by(|later, earlier| later.frame == earlier.frame);
            keys.reverse();
            for clip in &mut project.clips {
                if !ids.contains(&clip.id) {
                    continue;
                }
                if !edit_core::animatable_params(&clip.content).contains(&param) {
                    return Err(format!("{param} is not animatable on {}", clip.id));
                }
                if keys.is_empty() {
                    clip.keyframes.remove(param);
                } else {
                    clip.keyframes.insert(param.to_owned(), keys.clone());
                }
            }
            Ok(json!({ "clips": ids }))
        }
        "tidy_tracks" => {
            let (moved, removed) = tidy_tracks(project, None, None);
            Ok(json!({ "moved": moved, "removed_tracks": removed }))
        }
        "markers" => super::edit::edit_markers(project, &Value::Object(args.clone())),
        "fill_frame" => Ok(framing::fill_frame(project, clips_of(args).as_deref(), span_of(args))),
        "blur_bars" => Ok(framing::blur_bars(project, clips_of(args).as_deref())),
        "ease_vignettes" => {
            let (from, to) = span_of(args);
            Ok(vignettes::ease(project, from, to))
        }
        "blur_marks" => Err("blur_marks was retired. For recurring source marks use the separate media_masks tool with measured source boxes and times. Keep wanted masks when replacing the list.".to_owned()),
        op if RETIRED.contains(&op) => Err(format!(
            "{op} is retired: V1 hardcoded graphics were removed in favor of V2 coded effects (use make_effect)"
        )),
        op if NOT_HERE.contains(&op) => Err(format!(
            "{op} isn't on this Edit server yet: make it with add, update and coded effects instead"
        )),
        op if ["drop", "flash", "red_flash", "dip", "open", "light_leak", "burn"].contains(&op) => Err(format!(
            "unknown op {op}: it's a transition, {{\"op\": \"transition\", \"kind\": \"{op}\", \"at\": <frame>}}"
        )),
        op => Err(format!(
            "unknown op {op}; use add, update, delete, keyframes, cover_cut_in, film_look, fill_frame, blur_bars, ease_vignettes, red_quote, annotate, call, transition, evidence_board, markers, both_ears, tidy_tracks"
        )),
    }
}

/// Whether an operation places text or changes whose words a clip is.
fn says_who(operation: &Value) -> bool {
    let field = |name: &str| operation.get(name).unwrap_or(&Value::Null);
    match field("op").as_str() {
        Some("add") => field("clip").get("type") == Some(&json!("text")),
        Some("update") => touches_people(field("patch")),
        _ => false,
    }
}

/// Applies `operations` to `project` (edit_plan.ts `applyWith`): every one or none.
pub fn apply_with(project: &mut Project, operations: &[Value]) -> Result<Applied, String> {
    if operations.is_empty() || operations.len() > 2000 {
        return Err("give 1 to 2000 operations".to_owned());
    }
    let mut refs: HashMap<String, Value> = HashMap::new();
    let mut results = Vec::with_capacity(operations.len());
    let placed: HashMap<String, String> = project
        .clips
        .iter()
        .map(|clip| (clip.id.clone(), placed_key(clip)))
        .collect();
    let played: HashMap<String, Option<String>> = project
        .clips
        .iter()
        .map(|clip| (clip.id.clone(), play_key(clip)))
        .collect();
    let looks: HashMap<String, Clip> = project
        .clips
        .iter()
        .filter(|clip| matches!(clip.content, ClipContent::Adjustment { .. }))
        .map(|clip| (clip.id.clone(), clip.clone()))
        .collect();
    // Clips already over their source's resolution come back inside it before the plan's own fitting: a fill placed
    // from here works with the scale that will really play, not one undone after its x/y were clamped.
    let mut zoom_capped = crate::sharpness::cap_zooms(project);
    for (index, original) in operations.iter().enumerate() {
        let applied = (|| -> Result<Value, String> {
            let operation = resolve(original.clone(), &refs)?;
            let empty = Map::new();
            let fields = operation.as_object().unwrap_or(&empty);
            let result = operation_on(project, fields)?;
            if let Some(alias) = fields.get("as").and_then(Value::as_str) {
                if alias.is_empty() || refs.contains_key(alias) {
                    return Err(format!("duplicate or empty alias {alias}"));
                }
                refs.insert(alias.to_owned(), result.clone());
            }
            Ok(result)
        })();
        match applied {
            Ok(result) => results.push(result),
            Err(error) => return Err(format!("operation {}: {error}; nothing saved", index + 1)),
        }
    }
    // Text placed or relabelled (a quote, a caption's speaker): one colour per person, as add_subtitles leaves it.
    if operations.iter().any(says_who) {
        crate::people::one_colour_per_person(project);
    }
    let separated = separate_overlaps(project, &placed);
    // A box blur the plan placed over a card sliding in moves with the card.
    let blurs: Vec<String> = project
        .clips
        .iter()
        .filter(|clip| {
            matches!(clip.content, ClipContent::Adjustment { .. })
                && looks.get(&clip.id) != Some(clip)
        })
        .map(|clip| clip.id.clone())
        .collect();
    let bound = crate::checks::blurs::bind(project, &blurs);
    vignettes::ease_changed(project, |clip| looks.get(&clip.id) != Some(clip));
    crate::house_rules::lift_text_over_blurs(project);
    sounds::fit_typing(project);
    // No zoom the plan set resolves a source pixel over more frame pixels than it holds (#161).
    zoom_capped.extend(crate::sharpness::cap_zooms(project));
    let moved = |clip: &Clip| placed.get(&clip.id) != Some(&placed_key(clip));
    tidy_tracks(project, Some(&moved), None);
    if let Err(invalid) = project.validate() {
        let more = if invalid.contains(" overlap on track ") {
            every_overlap(project)
        } else {
            String::new()
        };
        return Err(format!(
            "final plan is invalid: {invalid}{more}; nothing saved"
        ));
    }
    if let Some(short) = runs_out(project, &played) {
        return Err(format!("final plan is invalid: {short}; nothing saved"));
    }
    Ok(Applied {
        results,
        separated,
        zoom_capped,
        bound,
    })
}

/// Each clip's place and contents, to see what a plan changed.
fn clip_spans(project: &Project) -> HashMap<String, (i64, i64, String)> {
    project
        .clips
        .iter()
        .map(|clip| {
            (
                clip.id.clone(),
                (
                    clip.start,
                    clip.end(),
                    serde_json::to_string(clip).unwrap_or_default(),
                ),
            )
        })
        .collect()
}

/// The frames a plan touched: every clip added, removed or changed, where it was and where it is.
fn changed_span(
    before: &HashMap<String, (i64, i64, String)>,
    after: &HashMap<String, (i64, i64, String)>,
) -> Option<(i64, i64)> {
    let mut span: Option<(i64, i64)> = None;
    let mut take = |one: Option<&(i64, i64, String)>| {
        if let Some((start, end, _)) = one {
            span = Some(span.map_or((*start, *end), |(from, to)| {
                (from.min(*start), to.max(*end))
            }));
        }
    };
    for (id, was) in before {
        if after.get(id).map(|now| &now.2) != Some(&was.2) {
            take(Some(was));
            take(after.get(id));
        }
    }
    for (id, now) in after {
        if !before.contains_key(id) {
            take(Some(now));
        }
    }
    span
}

/// Whether only media (and Drive) changed between two versions (edit_tools.ts `onlyMediaChanged`).
fn only_media_changed(before: &Project, now: &Project) -> bool {
    let (Ok(Value::Object(mut a)), Ok(Value::Object(mut b))) =
        (serde_json::to_value(before), serde_json::to_value(now))
    else {
        return false;
    };
    for key in ["media", "drive"] {
        a.remove(key);
        b.remove(key);
    }
    a == b
        && before
            .media
            .iter()
            .all(|media| now.media.iter().any(|still| still.id == media.id))
}

/// What both of two patches change.
fn overlap(a: &Value, b: &Value) -> Vec<String> {
    let mine = crate::patch::touched(b);
    crate::patch::touched(a)
        .into_iter()
        .filter(|name| mine.contains(name))
        .collect()
}

fn revision_conflict(read: u64, current: u64, clash: &[String]) -> String {
    let named: Vec<String> = clash
        .iter()
        .take(6)
        .map(|name| name.replacen(':', " ", 1))
        .collect();
    format!(
        "revision conflict: expected {read}, current {current}; {}{} changed since you read {}; nothing saved; refresh get_edit_context",
        named.join(", "),
        if clash.len() > 6 { format!(" and {} more", clash.len() - 6) } else { String::new() },
        if clash.len() == 1 { "it" } else { "them" }
    )
}

fn as_value(project: &Project) -> Value {
    serde_json::to_value(project).unwrap_or(Value::Null)
}

pub async fn apply_edit_plan(call: ToolCall) -> Answer {
    let Some(base) = call.int("base_rev").filter(|base| *base >= 0) else {
        return Err("base_rev is required".into());
    };
    let base = u64::try_from(base).unwrap_or(0);
    let Some(operations) = call
        .args
        .get("operations")
        .and_then(Value::as_array)
        .cloned()
    else {
        return Err("operations must be a list".into());
    };
    let frames = review_frames_of(&call)?;
    let current = live(&call.app, &call.project)?;
    let was = call.app.mcp.shown(&call.project, base);
    if current.rev != base && was.is_none() {
        return Err(format!(
            "revision conflict: expected {base}, current {}; nothing saved; refresh get_edit_context",
            current.rev
        )
        .into());
    }
    let before = current.project.clone();
    let mut project = (*current.project).clone();
    let spans = clip_spans(&project);
    let applied = apply_with(&mut project, &operations)?;
    // The files whose real resolution isn't measured yet are, in the background, for the next plan and the audit.
    {
        let (app, measured) = (std::sync::Arc::clone(&call.app), (*current.project).clone());
        tokio::spawn(async move { crate::sharpness::ensure(&app, &measured).await });
    }
    if let Some(was) = &was {
        if *was.project != *before {
            let background = only_media_changed(&was.project, &before);
            if !background {
                let clash = overlap(
                    &crate::patch::diff(&as_value(&was.project), &as_value(&before)),
                    &crate::patch::diff(&as_value(&before), &as_value(&project)),
                );
                if !clash.is_empty() {
                    return Err(revision_conflict(base, current.rev, &clash).into());
                }
            }
        }
    }
    if let Some(reserved) = crate::house_rules::reserved_name_refusal(Some(&before), &project) {
        return Err(format!("{reserved} Nothing saved.").into());
    }
    let fps = project.fps();
    let scoped = scoped_audit(
        &crate::checks::of_copy(&call.app, project.clone()).await?,
        changed_span(&spans, &clip_spans(&project)),
        fps,
    );
    let dry_run = call.flag("dry_run").unwrap_or(false);
    let saved = if dry_run {
        crate::store::Live {
            rev: current.rev,
            json: std::sync::Arc::from(serde_json::to_string(&project).unwrap_or_default()),
            project: std::sync::Arc::new(project),
        }
    } else {
        let landed = save_plan(&call, current.rev, (*before).clone(), project, base)?;
        call.app.mcp.show_agent(&landed, false);
        landed
    };
    let mut report = json!({
        "rev": saved.rev,
        "saved": !dry_run,
        "results": applied.results,
        "audit": scoped,
        "smoothing_started": [],
    });
    if !applied.zoom_capped.is_empty() {
        if let Some(fields) = report.as_object_mut() {
            fields.insert(
                "zoom_capped".to_owned(),
                json!(applied
                    .zoom_capped
                    .iter()
                    .map(crate::sharpness::ZoomCap::said)
                    .collect::<Vec<_>>()),
            );
        }
    }
    if !applied.bound.is_empty() {
        if let Some(fields) = report.as_object_mut() {
            fields.insert(
                "moving_with_picture".to_owned(),
                json!(format!(
                    "{} blur part of a picture that moves, so each now moves with it (parent) and stops at its edges",
                    applied.bound.join(", ")
                )),
            );
        }
    }
    if !applied.separated.is_empty() {
        if let Some(fields) = report.as_object_mut() {
            fields.insert(
                "moved_to_own_track".to_owned(),
                json!(format!(
                    "{} overlapped another clip on its track, so each went onto a track of its own just above",
                    applied.separated.join(", ")
                )),
            );
        }
    }
    with_review(&call.app, &saved, frames, report).await
}

/// A plan's save made on the project as it was read: another save landing in between, the plan goes on the newer
/// version as long as it changes nothing that one changed (edit_tools.ts `savePlan`).
fn save_plan(
    call: &ToolCall,
    read_rev: u64,
    read: Project,
    planned: Project,
    base: u64,
) -> Result<crate::store::Live, String> {
    let (mut on_rev, mut on) = (read_rev, read);
    let mut project = planned;
    for tries in 1.. {
        match super::common::replace(call, on_rev, project.clone()) {
            Ok(landed) => return Ok(landed),
            Err(UpdateError::NotFound(_)) => {
                return Err("project was deleted; nothing saved".to_owned())
            }
            Err(UpdateError::Conflict(_, live)) => {
                if tries >= PLAN_SAVE_TRIES {
                    return Err(format!(
                        "revision conflict: current {}; nothing saved",
                        live.rev
                    ));
                }
                let now = call
                    .app
                    .store
                    .get(&call.project)
                    .ok_or("project was deleted; nothing saved")?;
                let (on_value, now_value) = (as_value(&on), as_value(&now.project));
                let between = crate::patch::diff(&on_value, &now_value);
                let mine = crate::patch::diff(&on_value, &as_value(&project));
                let background = only_media_changed(&on, &now.project);
                if !background {
                    let clash = overlap(&between, &mine);
                    if !clash.is_empty() {
                        return Err(revision_conflict(base, now.rev, &clash));
                    }
                }
                let mut next = now_value;
                edit_core::patch::apply(&mut next, &mine)?;
                let mut next: Project = serde_json::from_value(next)
                    .map_err(|error| format!("the plan doesn't fit the newer edit: {error}"))?;
                next.next_id = now.project.next_id.max(project.next_id);
                on_rev = now.rev;
                on = (*now.project).clone();
                project = next;
            }
            Err(other) => return Err(other.to_string()),
        }
    }
    Err("revision conflict; nothing saved".to_owned())
}

fn review_frames_of(call: &ToolCall) -> Result<Vec<i64>, String> {
    let Some(value) = call.arg("review_frames") else {
        return Ok(Vec::new());
    };
    let frames: Vec<i64> = value
        .as_array()
        .ok_or("review_frames: invalid type: expected a sequence")?
        .iter()
        .map(|one| {
            int_of(one).ok_or_else(|| "review_frames: invalid type: expected i64".to_owned())
        })
        .collect::<Result<_, _>>()?;
    if frames.len() > 24 || frames.iter().any(|frame| *frame < 0) {
        return Err("give at most 24 nonnegative integer frames".to_owned());
    }
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An operation that isn't here is never offered: not in the plan's list, and said to be refused in its words.
    #[test]
    fn operations_not_here_are_said_not_offered() {
        let declared: Value = serde_json::from_str(include_str!("../tools.json")).unwrap();
        let tools = declared
            .as_array()
            .or_else(|| declared["tools"].as_array())
            .unwrap();
        let plan = tools
            .iter()
            .find(|tool| tool["name"] == "apply_edit_plan")
            .unwrap();
        let offered =
            &plan["inputSchema"]["properties"]["operations"]["items"]["properties"]["op"]["enum"];
        assert!(offered.as_array().is_some_and(|ops| !ops.is_empty()));
        assert!(
            NOT_HERE
                .iter()
                .all(|op| !offered.to_string().contains(&format!("\"{op}\""))),
            "{offered}"
        );
        let said = format!("the operations {}, described below", NOT_HERE.join(", "));
        assert!(plan["description"].as_str().unwrap().contains(&said));
    }
}
