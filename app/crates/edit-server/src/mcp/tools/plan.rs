//! A plan of operations applied as one change (edit_plan.ts `applyWith`, edit_tools.ts `applyEditPlan`): every
//! operation on a copy of the project, an operation's result kept under its alias (`as`) for a later one's
//! `{"$ref": "alias/pointer"}`, then the post-passes (clips a plan left overlapping moved onto their own track, words
//! lifted over blurs, the tracks the plan used packed down), the project validated and checked for footage played past
//! its end, and saved at once or not at all ("nothing saved"). A plan read on a revision since overtaken by work that
//! changed nothing it changes still saves (`seen`), up to `PLAN_SAVE_TRIES` saves landing meanwhile.
//!
//! The operations here: `add`, `update` (a linked pair moved together), `delete`, `keyframes`, `markers`,
//! `tidy_tracks`, and the picture's own (`checks/framing.rs`, `checks/vignettes.rs`): `fill_frame`, `blur_bars`,
//! `ease_vignettes`. Sound, transitions and graphics are built on the same
//! copy, and any requested smoothing starts only once a plan lands.
//! V1 hardcoded graphics are refused as retired, as the Bun server does.
//!
//! A refused plan says every operation that's wrong, not only the first, and is kept: the next call gives `fixes` (the
//! corrected operations by number) in place of the whole plan. Written out again a plan is thousands of tokens, 20 to
//! 60 s each time, and 46 of 201 were refused (December, eight edits).
//!
//! An edit's sections are built side by side (agent/sections.rs): a plan with `section`, the frames it's for, is refused
//! whole when it touches a clip outside them, and is kept apart from the other sections' when it's refused. Plans of
//! one edit are worked out one at a time, each on the edit the last one left, so two never give two clips one id.
//!
//! Every plan is also held to what Edit sets by itself: zooms inside what their source holds, the vignettes it laid
//! fading in and out, typing sounds exactly as long as their lines type.

#[path = "looks.rs"]
mod looks;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use edit_core::{Clip, ClipContent, Keyframe, Project, SoundChannel, TrackKind};
use parking_lot::Mutex;
use serde_json::{json, Map, Value};

use super::common::{clip_from, clip_json, live};
use super::edit::with_sound;
use super::project::{
    every_overlap, free_track, merge_clip, placed_key, play_key, runs_out, separate_overlaps,
    tidy_tracks, touches_people, track_above,
};
use super::review::{scoped_audit, section_audit, with_review};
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

/// What a refusal ends with once its plan is kept.
pub const KEPT: &str = "The plan is kept: call again with base_rev and fixes, an object of operation number to that whole operation corrected (or null to leave it out); don't write the others again";
/// Wrong operations a refused plan says at most.
const SAID: usize = 12;

/// Each edit's last refused plan, or each of its sections', for `fixes` (`Section::key`).
static REFUSED: LazyLock<Mutex<HashMap<String, Vec<Value>>>> = LazyLock::new(Mutex::default);

/// One plan of an edit at a time: the next waits until it's saved or refused.
static PLANNING: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

/// Keeps `operations` as the refused plan of `key`.
pub fn keep(key: &str, operations: Vec<Value>) {
    REFUSED.lock().insert(key.to_owned(), operations);
}

/// The stretch of the edit a call is for, in frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Section {
    pub start: i64,
    pub end: i64,
}

impl Section {
    /// `section` as a call gives it, if it does.
    pub fn of(call: &ToolCall) -> Result<Option<Self>, String> {
        let Some(given) = call.arg("section") else {
            return Ok(None);
        };
        let at = |name: &str| given.get(name).and_then(int_of);
        match (at("start"), at("end")) {
            (Some(start), Some(end)) if start >= 0 && end > start => Ok(Some(Self { start, end })),
            _ => Err("section: {start, end} in timeline frames, end past start".to_owned()),
        }
    }

    pub fn value(self) -> Value {
        json!({ "start": self.start, "end": self.end })
    }

    /// What the plans refused of `section` (the whole edit's without one) are kept by.
    pub fn key(project: &str, section: Option<Self>) -> String {
        section.map_or_else(
            || project.to_owned(),
            |one| format!("{project} {}-{}", one.start, one.end),
        )
    }

    /// The clips changed between two looks at the edit that aren't this section's. A transition reaches a little over
    /// its cut.
    fn outside(
        self,
        before: &HashMap<String, (i64, i64, String)>,
        after: &HashMap<String, (i64, i64, String)>,
        fps: f64,
    ) -> Vec<String> {
        #[allow(clippy::cast_possible_truncation)]
        let over = fps.round() as i64;
        let within = |one: Option<&(i64, i64, String)>| {
            one.is_none_or(|(from, to, _)| *from >= self.start - over && *to <= self.end + over)
        };
        let mut out: Vec<(i64, String)> = before
            .iter()
            .chain(after)
            .filter(|(id, _)| before.get(*id) != after.get(*id))
            .filter(|(id, _)| !within(before.get(*id)) || !within(after.get(*id)))
            .map(|(id, (from, to, _))| (*from, format!("{id} (frames {from} to {to})")))
            .collect();
        out.sort();
        out.dedup_by(|a, b| a.1.split(' ').next() == b.1.split(' ').next());
        out.into_iter().map(|(_, said)| said).collect()
    }

    /// Whether anything of this section changed between two looks at the edit.
    pub fn changed(self, before: &Project, after: &Project) -> bool {
        let (before, after) = (clip_spans(before), clip_spans(after));
        let here = |one: Option<&(i64, i64, String)>| {
            one.is_some_and(|(from, to, _)| *from < self.end && *to > self.start)
        };
        before
            .keys()
            .chain(after.keys())
            .filter(|id| before.get(*id) != after.get(*id))
            .any(|id| here(before.get(id)) || here(after.get(id)))
    }
}

/// The operations a call asks for: its own, or the refused plan's with its `fixes` in place (null leaves one out, its
/// number kept so the next refusal still counts from the same plan).
fn asked(call: &ToolCall) -> Result<Vec<Value>, String> {
    let Some(fixes) = call.arg("fixes") else {
        return call
            .args
            .get("operations")
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| "operations must be a list".to_owned());
    };
    if call.arg("operations").is_some() {
        return Err(
            "give operations (a new plan) or fixes (to the one refused), not both".to_owned(),
        );
    }
    let section = Section::of(call)?;
    let mut operations = REFUSED
        .lock()
        .get(&Section::key(&call.project, section))
        .cloned()
        .ok_or(if section.is_some() {
            "no refused plan is kept for this section (it saved, or its start and end aren't those it was given with): give operations"
        } else {
            "no refused plan is kept for this edit (it saved, or Edit restarted): give operations"
        })?;
    let fixes = fixes
        .as_object()
        .ok_or("fixes: an object of operation number to the corrected operation, or null")?;
    for (number, fixed) in fixes {
        let place = number
            .parse::<usize>()
            .ok()
            .and_then(|number| operations.get_mut(number.checked_sub(1)?))
            .ok_or_else(|| format!("fixes: the refused plan has no operation {number}"))?;
        *place = fixed.clone();
    }
    Ok(operations)
}

/// The aliases `value` refers to.
fn refers_to<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::Object(fields) => {
            if let (1, Some(Value::String(reference))) = (fields.len(), fields.get("$ref")) {
                out.push(
                    reference
                        .split_once('/')
                        .map_or(reference, |(name, _)| name),
                );
            }
            fields.values().for_each(|one| refers_to(one, out));
        }
        Value::Array(items) => items.iter().for_each(|one| refers_to(one, out)),
        _ => {}
    }
}

/// What a plan did.
pub struct Applied {
    pub results: Vec<Value>,
    pub smooth: Vec<String>,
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

type Sides = BTreeMap<String, Option<SoundChannel>>;
fn ears_ids(project: &Project, select: Option<&Value>) -> Result<BTreeSet<String>, String> {
    let ids = selected(project, select)?;
    let links: BTreeSet<_> = project
        .clips
        .iter()
        .filter(|c| ids.contains(&c.id))
        .filter_map(|c| c.link.as_ref())
        .collect();
    Ok(project
        .clips
        .iter()
        .filter(|c| {
            matches!(c.content, ClipContent::Audio { .. })
                && (ids.contains(&c.id) || c.link.as_ref().is_some_and(|link| links.contains(link)))
        })
        .map(|c| c.id.clone())
        .collect())
}
#[allow(clippy::cast_precision_loss)]
async fn measure(call: &ToolCall, project: &Project, operations: &[Value]) -> Sides {
    let mut wanted: BTreeMap<String, crate::ears::Spans> = BTreeMap::new();
    for op in operations.iter().filter(|op| {
        op.get("op").and_then(Value::as_str) == Some("both_ears")
            && op.get("side").is_none_or(Value::is_null)
    }) {
        let Ok(ids) = ears_ids(project, op.get("select")) else {
            continue;
        };
        for c in project.clips.iter().filter(|c| ids.contains(&c.id)) {
            if let ClipContent::Audio {
                media,
                source_in,
                speed,
                ..
            } = &c.content
            {
                wanted
                    .entry(media.clone())
                    .or_default()
                    .push((*source_in, c.duration as f64 / project.fps() * speed));
            }
        }
    }
    crate::ears::sides(&call.app, project, &wanted).await
}
fn both_ears(
    project: &mut Project,
    args: &Map<String, Value>,
    sides: &Sides,
) -> Result<Value, String> {
    let ids = ears_ids(project, args.get("select"))?;
    if ids.is_empty() {
        return Err("no sound among the selected clips (pick audio clips, or pictures with their sound linked)".into());
    }
    let given = args
        .get("side")
        .filter(|v| !v.is_null())
        .map(|v| {
            serde_json::from_value::<SoundChannel>(v.clone())
                .map_err(|_| "side must be left, right, both, or stereo")
        })
        .transpose()?;
    let mut changed = Vec::new();
    let mut found = Map::new();
    let mut already = 0;
    for clip in project.clips.iter_mut().filter(|c| ids.contains(&c.id)) {
        if let ClipContent::Audio { media, channel, .. } = &mut clip.content {
            let side = if let Some(side) = given {
                side
            } else {
                let measured = sides
                    .get(media)
                    .ok_or_else(|| format!("the sides of {media} weren't measured"))?;
                found.insert(
                    media.clone(),
                    match measured {
                        None => json!("both sides already"),
                        Some(SoundChannel::Both) => json!("split between the sides: both mixed"),
                        _ => json!(measured),
                    },
                );
                let Some(side) = measured else {
                    already += 1;
                    continue;
                };
                *side
            };
            if *channel != Some(side) {
                *channel = Some(side);
                changed.push(clip.id.clone());
            }
        }
    }
    changed.sort();
    let mut out = Map::new();
    out.insert("clips".into(), json!(changed));
    if !found.is_empty() {
        out.insert("sound_on".into(), Value::Object(found));
    }
    if already > 0 {
        out.insert("already_both".into(), json!(already));
    }
    Ok(Value::Object(out))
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

fn operation_on(
    project: &mut Project,
    args: &Map<String, Value>,
    sides: &Sides,
    smooth: &mut Vec<String>,
    shutter: Option<&(String, f64)>,
) -> Result<Value, String> {
    let Some(op) = args.get("op").and_then(Value::as_str) else {
        return Err("op is required".to_owned());
    };
    match op {
        "evidence_board" => looks::board(project, args, shutter),
        "cover_cut_in" => super::cutin::operation(project, args, smooth),
        "film_look" | "red_quote" | "annotate" | "call" => looks::place(project, op, args),
        "transition" => super::transitions::place(project, args),
        "both_ears" => both_ears(project, args, sides),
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
                let mut next = clip_from(value, "clip: ")?;
                keep_left_edge(&clip, &mut next, &patch);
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
            "{op} is retired: V1 hardcoded graphics were removed in favor of V2 coded effects (find one in the library, or write it and add_effect, then place it with op add)"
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
#[cfg(test)]
pub fn apply_with(project: &mut Project, operations: &[Value]) -> Result<Applied, String> {
    apply_measured(
        project,
        operations,
        &Sides::new(),
        None,
        &sounds::Waves::new(),
    )
}
/// The operations one after another on `project`, those in `skip` (and any that lean on them) left out; the first that
/// can't be done, by its place, with why.
fn run_operations(
    project: &mut Project,
    operations: &[Value],
    skip: &BTreeSet<usize>,
    sides: &Sides,
    shutter: Option<&(String, f64)>,
    smooth: &mut Vec<String>,
) -> Result<Vec<Value>, (usize, String)> {
    let mut refs: HashMap<String, Value> = HashMap::new();
    let mut gone: HashSet<&str> = HashSet::new();
    let mut results = Vec::with_capacity(operations.len());
    for (index, original) in operations.iter().enumerate() {
        let alias = original.get("as").and_then(Value::as_str);
        let mut leans_on = Vec::new();
        if !gone.is_empty() {
            refers_to(original, &mut leans_on);
        }
        if original.is_null()
            || skip.contains(&index)
            || leans_on.iter().any(|name| gone.contains(name))
        {
            gone.extend(alias);
            results.push(Value::Null);
            continue;
        }
        let applied = (|| -> Result<Value, String> {
            let operation = resolve(original.clone(), &refs)?;
            let empty = Map::new();
            let fields = operation.as_object().unwrap_or(&empty);
            let result = operation_on(project, fields, sides, smooth, shutter)?;
            if let Some(alias) = alias {
                if alias.is_empty() || refs.contains_key(alias) {
                    return Err(format!("duplicate or empty alias {alias}"));
                }
                refs.insert(alias.to_owned(), result.clone());
            }
            Ok(result)
        })();
        results.push(applied.map_err(|error| (index, error))?);
    }
    Ok(results)
}

fn apply_measured(
    project: &mut Project,
    operations: &[Value],
    sides: &Sides,
    shutter: Option<&(String, f64)>,
    waves: &sounds::Waves,
) -> Result<Applied, String> {
    if operations.is_empty() || operations.len() > 2000 {
        return Err("give 1 to 2000 operations".to_owned());
    }
    let mut smooth = Vec::new();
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
    let fresh = project.clone();
    let mut wrong = BTreeSet::new();
    let ran = run_operations(project, operations, &wrong, sides, shutter, &mut smooth);
    let results = match ran {
        Ok(results) => results,
        Err((index, error)) => {
            // The others that can't be done said with it, each found on the plan without the ones before.
            let mut said = vec![format!("operation {}: {error}", index + 1)];
            wrong.insert(index);
            while said.len() < SAID {
                let mut trial = fresh.clone();
                let Err((index, error)) = run_operations(
                    &mut trial,
                    operations,
                    &wrong,
                    sides,
                    shutter,
                    &mut Vec::new(),
                ) else {
                    break;
                };
                said.push(format!("operation {}: {error}", index + 1));
                if !wrong.insert(index) {
                    break;
                }
            }
            return Err(format!("{}; nothing saved", said.join("; ")));
        }
    };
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
    sounds::fit_typing(project, waves);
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
        smooth,
        results,
        separated,
        zoom_capped,
        bound,
    })
}

/// Each clip's place and contents, to see what a plan changed.
pub(crate) fn clip_spans(project: &Project) -> HashMap<String, (i64, i64, String)> {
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
pub(crate) fn changed_span(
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
    let operations = asked(&call)?;
    let section = Section::of(&call)?;
    let key = Section::key(&call.project, section);
    let mut landed = false;
    let answer = {
        let turn = Arc::clone(PLANNING.lock().entry(call.project.clone()).or_default());
        let _turn = turn.lock().await;
        apply(&call, operations.clone(), section, &mut landed).await
    };
    let mut kept = REFUSED.lock();
    match answer {
        Err(failure) if !landed => {
            kept.insert(key, operations);
            Err(format!("{}. {KEPT}", failure.message().trim_end_matches('.')).into())
        }
        answer => {
            if landed {
                kept.remove(&key);
            }
            answer
        }
    }
}

/// Applies `operations` as one save; `landed` once it's saved.
async fn apply(
    call: &ToolCall,
    mut operations: Vec<Value>,
    section: Option<Section>,
    landed: &mut bool,
) -> Answer {
    let Some(base) = call.int("base_rev").filter(|base| *base >= 0) else {
        return Err("base_rev is required".into());
    };
    let base = u64::try_from(base).unwrap_or(0);
    let frames = review_frames_of(call)?;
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
    if operations.len() > 2000 {
        return Err("give 1 to 2000 operations".into());
    }
    for args in operations.iter_mut().filter_map(Value::as_object_mut) {
        if args.get("op").and_then(Value::as_str) == Some("cover_cut_in") {
            super::cutin::trim_openings(&project, args).await?;
        }
    }
    let sides = measure(call, &project, &operations).await;
    let shutter = if operations.iter().any(|op| {
        op.get("op").and_then(Value::as_str) == Some("evidence_board")
            && op.get("shutters") != Some(&Value::Bool(false))
    }) {
        let app = call.app.clone();
        let (prepared, sound) = super::common::blocking(move || {
            let sound = looks::shutter(&app, &mut project)?;
            Ok((project, sound))
        })
        .await?;
        project = prepared;
        Some(sound)
    } else {
        None
    };
    let waves = {
        let (app, project) = (call.app.clone(), project.clone());
        super::common::blocking(move || Ok(sounds::typing_waves(&app, &project))).await?
    };
    let applied = apply_measured(&mut project, &operations, &sides, shutter.as_ref(), &waves)?;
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
    let now = clip_spans(&project);
    if let Some(section) = section {
        let outside = section.outside(&spans, &now, fps);
        if !outside.is_empty() {
            return Err(format!(
                "this section is frames {} to {}, and the plan changes {}{}: leave what's in another section to it; nothing saved",
                section.start,
                section.end,
                outside.iter().take(6).cloned().collect::<Vec<_>>().join(", "),
                if outside.len() > 6 { format!(" and {} more", outside.len() - 6) } else { String::new() },
            )
            .into());
        }
    }
    let audit = crate::checks::of_copy(&call.app, project.clone()).await?;
    let scoped = match section {
        Some(section) => section_audit(&audit, section, fps),
        None => scoped_audit(&audit, changed_span(&spans, &now), fps),
    };
    let dry_run = call.flag("dry_run").unwrap_or(false);
    let saved = if dry_run {
        crate::store::Live {
            rev: current.rev,
            json: std::sync::Arc::from(serde_json::to_string(&project).unwrap_or_default()),
            project: std::sync::Arc::new(project),
        }
    } else {
        let saved = save_plan(call, current.rev, (*before).clone(), project, base)?;
        *landed = true;
        call.app.mcp.show_agent(&saved, false);
        saved
    };
    let smoothing = if dry_run || applied.smooth.is_empty() {
        Vec::new()
    } else {
        super::footage::smooth_in_background(&call.app, &call.project, &applied.smooth)
    };
    let mut report = json!({
        "rev": saved.rev,
        "saved": !dry_run,
        "results": applied.results,
        "audit": scoped,
        "smoothing_started": smoothing,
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

    #[test]
    fn a_refusal_says_everything_wrong_once() {
        let clip = |start: i64| json!({"type":"solid","track":"v1","start":start,"duration":10});
        let mut p = Project::new("p".into(), "one".into(), Default::default());
        let refused = apply_with(
            &mut p,
            &[
                json!({"op":"add","as":"a","clip":clip(0)}),
                json!({"op":"desktop","as":"screen","start":0}),
                json!({"op":"update","select":{"ids":[{"$ref":"screen"}]},"patch":{"start":5}}),
                json!({"op":"spin"}),
                json!({"op":"update","select":{"ids":[{"$ref":"a"}]},"patch":{"start":20}}),
            ],
        )
        .err()
        .unwrap();
        assert!(
            refused.starts_with("operation 2: desktop is retired"),
            "{refused}"
        );
        assert!(
            refused.contains("; operation 4: unknown op spin"),
            "{refused}"
        );
        assert!(
            !refused.contains("operation 3") && !refused.contains("operation 5"),
            "{refused}"
        );
        assert!(refused.ends_with("; nothing saved"));
    }

    /// The guide offers nothing the tool always refuses.
    #[test]
    fn no_retired_operation_is_offered() {
        let declared: Value = serde_json::from_str(include_str!("../tools.json")).unwrap();
        for name in ["apply_edit_plan", "build_edit_stage"] {
            let tool = declared
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["name"] == name)
                .unwrap();
            let words = tool.to_string();
            for op in RETIRED.iter().filter(|op| op.contains('_')) {
                assert!(!words.contains(op), "{name} offers {op}");
            }
        }
    }

    #[test]
    fn restored_plan_operations_are_offered() {
        let declared: Value = serde_json::from_str(include_str!("../tools.json")).unwrap();
        let plan = declared
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "apply_edit_plan")
            .unwrap();
        let offered =
            &plan["inputSchema"]["properties"]["operations"]["items"]["properties"]["op"]["enum"];
        for op in [
            "both_ears",
            "transition",
            "cover_cut_in",
            "film_look",
            "red_quote",
            "annotate",
            "call",
            "evidence_board",
        ] {
            assert!(offered.as_array().unwrap().contains(&json!(op)), "{op}");
        }
        assert!(!plan["description"]
            .as_str()
            .unwrap()
            .contains("NOT HERE YET"));
    }
    #[test]
    fn house_looks_and_dips_make_valid_clips() {
        for op in [
            json!({"op":"film_look","start":0,"end":60,"soft_edges":true,"tag":"hello"}),
            json!({"op":"call","start":0,"end":60}),
            json!({"op":"red_quote","face":[0,20],"text":"hello","start":0,"duration":60}),
            json!({"op":"annotate","notes":[{"point":[10,20],"text":"hello"}],"start":0,"duration":60}),
        ] {
            let mut p = Project::new("p".into(), "one".into(), Default::default());
            apply_with(&mut p, &[op]).unwrap();
            assert!(p.clips.len() >= 2);
        }
        for kind in [
            "dip",
            "open",
            "flash",
            "red_flash",
            "burn",
            "light_leak",
            "drop",
        ] {
            let mut p = Project::new("p".into(), "one".into(), Default::default());
            apply_with(&mut p, &[json!({"op":"transition","at":30,"kind":kind})]).unwrap();
            assert_eq!(p.clips.len(), 1);
            if kind == "dip" {
                assert_eq!(p.clips[0].keyframes["opacity"][1].value, 0.92);
            }
        }
    }
    #[test]
    fn selected_picture_moves_its_linked_audio_to_the_measured_side_or_stereo() {
        let mut p = Project::new("p".into(), "paired".into(), Default::default());
        for (kind, track, id) in [("video", "v1", "picture"), ("audio", "a1", "sound")] {
            p.clips.push(clip_from(json!({"id":id,"type":kind,"media":"interview","source_in":0,"track":track,"start":0,"duration":60,"link":"pair"}),"clip").unwrap());
        }
        let mut args = json!({"select":{"ids":["picture"]}});
        let sides = Sides::from([("interview".into(), Some(SoundChannel::Right))]);
        let result = both_ears(&mut p, args.as_object().unwrap(), &sides).unwrap();
        assert_eq!(result["clips"], json!(["sound"]));
        assert_eq!(clip_json(p.clip("sound").unwrap())["channel"], "right");
        args["side"] = json!("stereo");
        both_ears(&mut p, args.as_object().unwrap(), &Sides::new()).unwrap();
        assert_eq!(clip_json(p.clip("sound").unwrap())["channel"], "stereo");
    }
    #[test]
    fn board_keeps_centres_and_notes() {
        let mut p = Project::new("p".into(), "board".into(), Default::default());
        p.media.push(serde_json::from_value(json!({"id":"photo","name":"face","kind":"image","width":1280,"height":720,"duration":0,"path":"face.jpg"})).unwrap());
        let result=apply_with(&mut p,&[json!({"op":"evidence_board","items":[{"media":"photo","at":30,"label":"one"},{"media":"photo","at":60,"label":"two"}],"start":10,"end":120,"illustrative":true,"title":"Photos"})]).unwrap();
        assert_eq!(result.results[0]["centred"], json!([30, 60]));
        assert_eq!(p.markers.len(), 2);
    }
}
