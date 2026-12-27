//! The everyday editing tools (edit_tools.ts): the project read whole or a page of it, a clip added, patched or a
//! batch of them patched by a pick, clips deleted (their gap closed), keyframes set, the in and out points, gaps
//! closed, time removed, tracks tidied, media taken out, a still grabbed, and marked moments (markers.ts).
//!
//! A clip added or changed is held to what Edit sets by itself, and the answer says so: a zoom capped at what its
//! source's resolution holds (sharpness.rs), a box blur over a moving picture moving with it (checks/blurs.rs), and a
//! sound that plays only a silent stretch of its file named (checks/sounds.rs).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use edit_core::{
    Clip, ClipContent, Keyframe, Marker, MediaKind, Project, ScriptBlock, TimelineMarker, TrackKind,
};
use serde_json::{json, Map, Value};

use super::common::{
    self, blocking, clip_from, clip_json, fixed, live, object_of, round, save, strings,
};
use super::project::{
    close_gaps, free_track, gap_on_track, gaps_of, linked_with, merge_clip, play_key, runs_out,
    tidy_tracks, touches_people, track_above,
};
use crate::mcp::path_guard::{self, Want};
use crate::mcp::registry::{text, Answer, ToolCall};
use crate::mcp::stable_stringify;
use crate::media::{is_image_path, is_media_path};
use crate::people;

/// How much of a project get_project sends at once (characters).
const BUDGET: usize = 36_000;

pub async fn list_projects(call: ToolCall) -> Answer {
    let visible = call.app.store.visible();
    Ok(text(
        serde_json::to_string_pretty(&visible).unwrap_or_default(),
    ))
}

/// Another of the team's edits or scripts, when the person points at one (other_projects.rs).
pub async fn other_projects(call: ToolCall) -> Answer {
    let ToolCall {
        app, project, args, ..
    } = call;
    let said = blocking(move || {
        crate::other_projects::answer(&app, &args, &project, crate::other_projects::Asker::Edit)
    })
    .await?;
    Ok(text(said))
}

/// The project as JSON, a page of its clips at a time when it's big (getProject).
pub async fn get_project(call: ToolCall) -> Answer {
    let found = live(&call.app, &call.project)?;
    call.app.mcp.show_agent(&found, true);
    let project = &found.project;
    let fps = project.fps();
    let mut labels = Map::new();
    for track in &project.tracks {
        labels.insert(
            track.id.clone(),
            project
                .track_label(&track.id)
                .map_or(Value::Null, Value::String),
        );
    }
    let total = project.duration();
    let first = call
        .number("start")
        .map_or(i64::MIN, |from| round(from * fps));
    let last = call.number("end").map_or(i64::MAX, |to| round(to * fps));
    let clips: Vec<&Clip> = project
        .clips
        .iter()
        .filter(|clip| clip.start < last && clip.end() > first)
        .collect();
    #[allow(clippy::cast_precision_loss)]
    let mut head = json!({
        "rev": found.rev,
        "duration_frames": total,
        "duration_seconds": total as f64 / fps,
        "track_labels": labels,
        "sections": serde_json::to_value(edit_core::sections(project)).unwrap_or(Value::Null),
        "smoothing": super::footage::smoothing_pending(&call.app, &call.project),
    });
    super::work::report_background(&call.app, &call.project, &mut head);
    let mut whole = serde_json::to_value(&**project).unwrap_or(Value::Null);
    let with_clips = |whole: &mut Value, clips: &[&Clip]| {
        if let Some(fields) = whole.as_object_mut() {
            fields.insert(
                "clips".to_owned(),
                Value::Array(clips.iter().map(|clip| clip_json(clip)).collect()),
            );
        }
    };
    with_clips(&mut whole, &clips);
    let joined = |head: &Value, project: &Value| {
        let mut all = head.clone();
        if let Some(fields) = all.as_object_mut() {
            fields.insert("project".to_owned(), project.clone());
        }
        stable_stringify(&all)
    };
    let said = joined(&head, &whole);
    if said.len() <= BUDGET {
        return Ok(text(said));
    }
    with_clips(&mut whole, &[]);
    let mut room = BUDGET.saturating_sub(joined(&head, &whole).len()) as i64;
    let mut ordered = clips.clone();
    ordered.sort_by_key(|clip| clip.start);
    let mut shown: Vec<&Clip> = Vec::new();
    for clip in &ordered {
        room -= i64::try_from(stable_stringify(&clip_json(clip)).len()).unwrap_or(i64::MAX) + 1;
        if room < 0 && !shown.is_empty() {
            break;
        }
        shown.push(clip);
    }
    #[allow(clippy::cast_precision_loss)]
    let next = ordered
        .get(shown.len())
        .map_or(Value::Null, |next| json!(next.start as f64 / fps));
    if let Some(fields) = head.as_object_mut() {
        fields.insert(
            "clips_shown".to_owned(),
            json!({
                "shown": shown.len(),
                "of": clips.len(),
                "next_start_seconds": next,
                "note": "The project is too big to send whole: call again with start (seconds) for the clips after these, or use get_edit_context.",
            }),
        );
    }
    with_clips(&mut whole, &shown);
    Ok(text(joined(&head, &whole)))
}

fn kind_of_fields(fields: &Map<String, Value>) -> TrackKind {
    if fields.get("type").and_then(Value::as_str) == Some("audio") {
        TrackKind::Audio
    } else {
        TrackKind::Video
    }
}

/// A clip added (addClip): its track picked when not given, its length its media's when left out.
pub async fn add_clip(call: ToolCall) -> Answer {
    let Some(given) = call.args.get("clip").and_then(Value::as_object).cloned() else {
        return Err("clip must be an object".into());
    };
    let (after, (id, sound, bound, capped)) = save(&call, |project| {
        let mut fields = given;
        let id = project.fresh_id("c");
        fields.insert("id".to_owned(), Value::String(id.clone()));
        let kind = kind_of_fields(&fields);
        let number = |fields: &Map<String, Value>, key: &str, fallback: i64| {
            fields
                .get(key)
                .and_then(crate::mcp::registry::int_of)
                .unwrap_or(fallback)
        };
        if !fields.contains_key("duration") {
            let media = fields
                .get("media")
                .and_then(Value::as_str)
                .and_then(|id| project.media(id));
            let speed = fields
                .get("speed")
                .and_then(Value::as_f64)
                .filter(|speed| *speed > 0.0)
                .unwrap_or(1.0);
            let from = fields
                .get("source_in")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let frames = media
                .filter(|media| media.kind != MediaKind::Image && media.duration > from)
                .map_or(0, |media| {
                    common::floor(((media.duration - from) / speed) * project.fps() + 1e-4)
                });
            if frames < 1 {
                return Err("duration is required here: the clip's length in frames at the edit's fps (only a clip of footage or sound can leave it out, to run to its media's end)".to_owned());
            }
            fields.insert("duration".to_owned(), json!(frames));
        }
        match fields.get("track").and_then(Value::as_str) {
            Some("new") => {
                let track = project.add_track(kind);
                fields.insert("track".to_owned(), Value::String(track));
            }
            Some(_) => {}
            None => {
                let start = number(&fields, "start", 0);
                let end = start + number(&fields, "duration", 1);
                let parent = (kind == TrackKind::Video)
                    .then(|| fields.get("parent").and_then(Value::as_str))
                    .flatten()
                    .and_then(|parent| project.clip(parent))
                    .filter(|parent| matches!(parent.content, ClipContent::Video { .. }))
                    .map(|parent| parent.track.clone());
                let track = match parent {
                    Some(parent) => track_above(project, &parent, start, end),
                    None => free_track(project, kind, start, end),
                };
                fields.insert("track".to_owned(), Value::String(track));
            }
        }
        let asked = fields.remove("sound") == Some(Value::Bool(true));
        // The sound a picture already carries is that one, not a second copy.
        if kind == TrackKind::Audio {
            if let Some(carried) = super::plan::sound_of(project, &fields) {
                return Ok((carried, None, None, None));
            }
        }
        let adding = clip_from(Value::Object(fields), "clip: ")?;
        if let Some(compounded) = crate::slowed::compounded_slowdown(project, &adding, None) {
            return Err(compounded);
        }
        project.clips.push(adding);
        let capped = crate::sharpness::cap_zoom(project, &id);
        let sound = if asked {
            with_sound(project, &id)
        } else {
            None
        };
        let bound = !crate::checks::blurs::bind(project, std::slice::from_ref(&id)).is_empty();
        Ok((id, sound, Some(bound), capped))
    })?;
    let Some(bound) = bound else {
        return Ok(text(format!(
            "clip {id} is already that picture's sound (it came with it), so nothing was added"
        )));
    };
    let mut placed = vec![id.clone()];
    placed.extend(sound.iter().map(|(sound, _)| sound.clone()));
    let silent = silent_note(&call, &after.project, placed).await;
    Ok(text(format!(
        "added clip {id}{}{}{}{silent}",
        sound.map_or_else(String::new, |(sound, track)| format!(
            " with its sound, clip {sound} on {track}, linked to it"
        )),
        if bound {
            " (it blurs part of a picture that moves, so it moves with it and stops at its edges)"
        } else {
            ""
        },
        capped_note(capped.as_ref()),
    )))
}

/// The sound of a footage clip `id` laid under it on a free audio track and linked to it (edit_plan.ts `withSound`):
/// (the sound's clip, its track), or None when its media has no sound.
pub fn with_sound(project: &mut Project, id: &str) -> Option<(String, String)> {
    let clip = project.clip(id)?.clone();
    let ClipContent::Video {
        media,
        source_in,
        speed,
        ..
    } = &clip.content
    else {
        return None;
    };
    let has_audio = project
        .media(media)
        .is_some_and(|media| media.kind == MediaKind::Video && media.has_audio);
    if !has_audio {
        return None;
    }
    let track = free_track(project, TrackKind::Audio, clip.start, clip.end());
    let link = clip.link.clone().unwrap_or_else(|| project.fresh_id("l"));
    let sound_id = project.fresh_id("c");
    let value = json!({
        "id": sound_id,
        "track": track,
        "start": clip.start,
        "duration": clip.duration,
        "type": "audio",
        "media": media,
        "source_in": source_in,
        "speed": speed,
        "link": link,
    });
    let sound = serde_json::from_value::<Clip>(value).ok()?;
    if let Some(own) = project.clips.iter_mut().find(|own| own.id == id) {
        own.link = Some(link);
    }
    project.clips.push(sound);
    Some((sound_id, track))
}

/// What placing or moving `ids` should be told of sounds that play only silence there ("" for none).
async fn silent_note(
    call: &ToolCall,
    project: &std::sync::Arc<Project>,
    ids: Vec<String>,
) -> String {
    let (app, project) = (
        std::sync::Arc::clone(&call.app),
        std::sync::Arc::clone(project),
    );
    blocking(move || Ok(crate::checks::sounds::silent_note(&app, &project, &ids)))
        .await
        .unwrap_or_default()
}

/// " (zoom capped …)" when a clip's was.
fn capped_note(capped: Option<&crate::sharpness::ZoomCap>) -> String {
    capped.map_or_else(String::new, |capped| {
        format!(
            " (zoom capped at ×{}, what its source's resolution holds)",
            capped.to
        )
    })
}

/// One clip patched (a JSON merge patch; `{"track": "new"}` gives it a track of its own).
pub async fn update_clip(call: ToolCall) -> Answer {
    let Some(clip_id) = call.string("clip_id").map(str::to_owned) else {
        return Err("clip_id is required".into());
    };
    let patch = call.args.get("patch").cloned().unwrap_or(Value::Null);
    let id = clip_id.clone();
    let (after, capped) = save(&call, |project| {
        let current = project
            .clip(&id)
            .cloned()
            .ok_or_else(|| format!("no clip {id}"))?;
        let before: HashMap<String, Option<String>> =
            HashMap::from([(id.clone(), play_key(&current))]);
        let mut asked = patch.clone();
        if asked.get("track").and_then(Value::as_str) == Some("new") {
            let kind = super::project::kind_of(&current);
            let track = project.add_track(kind);
            if let Some(fields) = asked.as_object_mut() {
                fields.insert("track".to_owned(), Value::String(track));
            }
        }
        let mut value = clip_json(&current);
        merge_clip(&mut value, &asked);
        if let Some(fields) = value.as_object_mut() {
            fields.insert("id".to_owned(), Value::String(id.clone()));
        }
        let next = clip_from(value, "patched clip is invalid: ")?;
        if let Some(compounded) = crate::slowed::compounded_slowdown(project, &next, Some(&current))
        {
            return Err(compounded);
        }
        if let Some(slot) = project.clips.iter_mut().find(|clip| clip.id == id) {
            *slot = next.clone();
        }
        let capped = crate::sharpness::cap_zoom(project, &id);
        let mut alone = project.clone();
        alone.clips = vec![next];
        if let Some(short) = runs_out(&alone, &before) {
            return Err(short);
        }
        if touches_people(&patch) {
            people::one_colour_per_person(project);
        }
        crate::checks::blurs::bind(project, std::slice::from_ref(&id));
        Ok(capped)
    })?;
    let clip = after.project.clip(&clip_id).map_or(Value::Null, clip_json);
    let patched = object_of(Some(&patch));
    let timing: Vec<&str> = ["start", "duration", "source_in", "speed"]
        .into_iter()
        .filter(|field| patched.contains_key(*field))
        .collect();
    let partners = if timing.is_empty() {
        Vec::new()
    } else {
        linked_with(&after.project, &clip_id)
    };
    let note = if partners.is_empty() {
        String::new()
    } else {
        format!(
            " (its linked {} kept its own {}: patch it too, or use set_in_out or extend_clip, which move both)",
            partners.join(", "),
            timing.join(", ")
        )
    };
    let silent = silent_note(&call, &after.project, vec![clip_id.clone()]).await;
    Ok(text(format!(
        "updated {clip_id}: {}{note}{}{silent}",
        serde_json::to_string(&clip).unwrap_or_default(),
        capped_note(capped.as_ref())
    )))
}

const PERSON_ROLES: [&str; 8] = [
    "officer",
    "leader",
    "suspect",
    "victim",
    "witness",
    "medic",
    "bystander",
    "other",
];

fn label_text(clip: &Clip) -> Option<&str> {
    match &clip.content {
        ClipContent::Text { style, .. } => style.label.as_ref().map(|label| label.text.as_str()),
        _ => None,
    }
}

/// Who a text clip's words are (its label, or a subtitle's or quote's name), as people are keyed.
fn words_key(clip: &Clip) -> Option<String> {
    if !matches!(clip.content, ClipContent::Text { .. }) {
        return None;
    }
    relabel_key(label_text(clip), clip.name.as_deref())
}

fn relabel_key(label: Option<&str>, name: Option<&str>) -> Option<String> {
    let said = label.filter(|label| !label.trim().is_empty()).or_else(|| {
        let name = name?;
        name.strip_prefix(people::SUBTITLE_PREFIX)
            .or_else(|| name.strip_prefix(people::QUOTE_PREFIX))
    });
    said.map(people::person_key).filter(|key| !key.is_empty())
}

/// A relabel that would put one person's `picked` lines under another of the cast, refused in words.
fn merges(project: &Project, picked: &HashSet<String>, patch: &Value) -> Option<String> {
    let field = |path: &str| patch.pointer(path).and_then(Value::as_str);
    let key = relabel_key(field("/style/label/text"), field("/name"))?;
    let answers_to = |person: &edit_core::Person, key: &str| {
        [&person.id, &person.name, &person.label]
            .into_iter()
            .chain(&person.names)
            .any(|one| people::person_key(one) == key)
    };
    let shown = |person: &edit_core::Person| {
        if person.label.is_empty() {
            person.name.clone()
        } else {
            person.label.clone()
        }
    };
    let target = project.people.iter().find(|one| answers_to(one, &key))?;
    let mut merging: Vec<(String, String)> = Vec::new();
    for clip in project
        .clips
        .iter()
        .filter(|clip| picked.contains(&clip.id))
    {
        let Some(from) = words_key(clip).filter(|from| *from != key) else {
            continue;
        };
        let own = project
            .people
            .iter()
            .find(|one| Some(&one.id) == clip.person.as_ref());
        if own.is_some_and(|own| own.id == target.id)
            || answers_to(target, &from)
            || merging.iter().any(|(one, _)| *one == from)
        {
            continue;
        }
        let who = own.map_or_else(|| from.clone(), shown);
        merging.push((from, who));
    }
    let who: Vec<String> = merging.into_iter().take(4).map(|(_, who)| who).collect();
    (!who.is_empty()).then(|| {
        format!(
            "relabel would merge {} into {}; nothing changed. If they are the same person, call update_clips again with merge: true",
            who.join(", "),
            shown(target)
        )
    })
}

/// Clips picked by ids, label, person, track or a span, patched alike (updateClips).
pub async fn update_clips(call: ToolCall) -> Answer {
    let role = call.string("role").map(str::to_owned);
    if let Some(role) = &role {
        if !PERSON_ROLES.contains(&role.as_str()) {
            return Err(format!("role is one of {}", PERSON_ROLES.join(", ")).into());
        }
        if call.arg("person").is_none() {
            return Err("role needs person: whose role it is".into());
        }
    }
    let color = call.string("color").map(str::to_lowercase);
    if let Some(color) = &color {
        if edit_core::parse_hex(color).is_none() {
            return Err("color is #rrggbb".into());
        }
        if call.arg("person").is_none() {
            return Err("color needs person: whose colour it is".into());
        }
    }
    let patch = match call.args.get("patch") {
        None if role.is_some() || color.is_some() => json!({}),
        Some(patch) if patch.is_object() => patch.clone(),
        _ => return Err("patch must be an object".into()),
    };
    let ids = match call.arg("clip_ids") {
        None => None,
        Some(value) => Some(strings(Some(value), "")?),
    };
    let label = call.string("label").map(str::to_owned);
    let track = call.string("track").map(str::to_owned);
    let who = call.string("person").map(str::to_owned);
    if ids.is_none() && label.is_none() && track.is_none() && who.is_none() {
        return Err("pick the clips: clip_ids, label, person or track".into());
    }
    let (from_given, to_given) = (call.number("start"), call.number("end"));
    let merge = call.flag("merge") == Some(true);
    let (after, (changed, cast, capped)) = save(&call, |project| {
        let before: HashMap<String, Option<String>> = project
            .clips
            .iter()
            .map(|clip| (clip.id.clone(), play_key(clip)))
            .collect();
        let mut person_id = None;
        if let Some(who) = &who {
            let wanted = who.to_lowercase();
            let wanted = wanted.trim_end_matches(':');
            let found = project.people.iter_mut().find(|one| {
                [&one.id, &one.name, &one.label]
                    .into_iter()
                    .chain(one.names.iter())
                    .any(|name| name.to_lowercase().trim_end_matches(':') == wanted)
            });
            let Some(found) = found else {
                let cast: Vec<String> = project
                    .people
                    .iter()
                    .map(|one| {
                        if one.label.is_empty() {
                            one.name.clone()
                        } else {
                            one.label.clone()
                        }
                    })
                    .collect();
                return Err(format!(
                    "no person {who} in the cast{}",
                    if cast.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", cast.join(", "))
                    }
                ));
            };
            person_id = Some(found.id.clone());
            if let Some(role) = &role {
                found.role.clone_from(role);
                found.chosen = false;
            }
            if let Some(color) = &color {
                found.color.clone_from(color);
                found.chosen = true;
            }
        }
        let fps = project.fps();
        let from = from_given.map(|seconds| round(seconds * fps));
        let to = to_given.map(|seconds| round(seconds * fps));
        if let Some(ids) = &ids {
            if let Some(missing) = ids.iter().find(|id| project.clip(id).is_none()) {
                return Err(format!("no clip {missing}"));
            }
        }
        let picked: HashSet<String> = project
            .clips
            .iter()
            .filter(|clip| {
                ids.as_ref().is_none_or(|ids| ids.contains(&clip.id))
                    && track.as_ref().is_none_or(|track| &clip.track == track)
                    && from.is_none_or(|from| clip.start >= from)
                    && to.is_none_or(|to| clip.start < to)
                    && label
                        .as_ref()
                        .is_none_or(|label| label_text(clip) == Some(label.as_str()))
                    && person_id
                        .as_ref()
                        .is_none_or(|person| clip.person.as_deref() == Some(person.as_str()))
            })
            .map(|clip| clip.id.clone())
            .collect();
        if !merge {
            if let Some(refused) = merges(project, &picked, &patch) {
                return Err(refused);
            }
        }
        let mut changed = Vec::new();
        let mut capped = Vec::new();
        let order: Vec<String> = project.clips.iter().map(|clip| clip.id.clone()).collect();
        for id in order {
            if !picked.contains(&id) {
                continue;
            }
            let Some(current) = project.clip(&id).cloned() else {
                continue;
            };
            let mut value = clip_json(&current);
            merge_clip(&mut value, &patch);
            if let Some(fields) = value.as_object_mut() {
                fields.insert("id".to_owned(), Value::String(id.clone()));
            }
            let next = clip_from(value, &format!("patched {id} is invalid: "))?;
            if let Some(compounded) =
                crate::slowed::compounded_slowdown(project, &next, Some(&current))
            {
                return Err(compounded);
            }
            if let Some(slot) = project.clips.iter_mut().find(|clip| clip.id == id) {
                *slot = next;
            }
            capped.extend(crate::sharpness::cap_zoom(project, &id));
            changed.push(id);
        }
        if let Some(short) = runs_out(project, &before) {
            return Err(short);
        }
        // A relabel, recolour or role: one colour per person, everywhere.
        let cast = ((touches_people(&patch) || role.is_some() || color.is_some())
            && !changed.is_empty())
        .then(|| people::one_colour_per_person(project));
        Ok((changed, cast, capped))
    })?;
    if changed.is_empty() {
        return Ok(text("no clips matched; nothing changed"));
    }
    // The colour code said as it is: "one colour each, kept apart" had the agent recolouring people who share a role's
    // colour minutes apart, each try put back.
    let mut said = String::new();
    if let Some(cast) = cast {
        said = format!(
            "\npeople (each in their role's colour, or the one picked for them, everywhere; two share one only when their lines are never within {} minutes of each other, so never on screen near each other): {}",
            people::APART_IN_TIME / 60.0,
            stable_stringify(&cast)
        );
        let colour = ["/style/color", "/style/label/color"]
            .iter()
            .any(|path| patch.pointer(path).is_some());
        let recoloured = cast.as_array().into_iter().flatten();
        if colour
            && recoloured
                .into_iter()
                .any(|one| one["recoloured"] != json!(0))
        {
            said.push_str("\nA colour set by hand that isn't the person's role's goes back to it: that's the team's colour code, not a fault. For another colour, give the person another role (person + role), or pick theirs (person + color) when the channel or the team asks for it: that one stays.");
        }
    }
    let zoom = if capped.is_empty() {
        String::new()
    } else {
        let each: Vec<String> = capped
            .iter()
            .map(|one| format!("{} at ×{}", one.clip, one.to))
            .collect();
        format!(
            " (zoom capped on {}, what each source's resolution holds)",
            each.join(", ")
        )
    };
    let silent = silent_note(&call, &after.project, changed.clone()).await;
    Ok(text(format!(
        "updated {} clip(s): {}{zoom}{silent}{said}",
        changed.len(),
        changed.join(", ")
    )))
}

/// The in and out points (seconds; given as null: cleared).
pub async fn set_in_out(call: ToolCall) -> Answer {
    let fps = live(&call.app, &call.project)?.project.fps();
    let frame = |key: &str| -> Option<Option<i64>> {
        let given = call.args.as_object()?.get(key)?;
        Some(given.as_f64().map(|seconds| round(seconds * fps).max(0)))
    };
    let (start, end) = (frame("in"), frame("out"));
    let (after, span) = save(&call, |project| {
        if let Some(start) = start {
            project.mark_in = start;
        }
        if let Some(end) = end {
            project.mark_out = end;
        }
        Ok(project.in_out())
    })?;
    let Some((from, to)) = span else {
        return Ok(text("in and out points cleared"));
    };
    let others = after.project.ranges.len();
    #[allow(clippy::cast_precision_loss)]
    Ok(text(format!(
        "in/out: {}s to {}s ({} frames), marked to export as \"In–out\"{}",
        fixed(from as f64 / fps, 2),
        fixed(to as f64 / fps, 2),
        to - from,
        if others > 0 {
            format!(
                ", with {others} other marked stretch{} (set_ranges [] clears those and this; set_ranges with only the ones to keep)",
                if others == 1 { "" } else { "es" }
            )
        } else {
            String::new()
        }
    )))
}

pub async fn delete_clips(call: ToolCall) -> Answer {
    let ids = strings(call.args.get("clip_ids"), "")?;
    let close_gap = call.flag("close_gap").unwrap_or(false);
    let drop_from_script = call.flag("drop_from_script").unwrap_or(false);
    let (_, (removed, closed)) = save(&call, |project| {
        let gone: Vec<(i64, i64)> = project
            .clips
            .iter()
            .filter(|clip| ids.contains(&clip.id))
            .map(|clip| (clip.start, clip.end()))
            .collect();
        project.clips.retain(|clip| !ids.contains(&clip.id));
        if drop_from_script {
            if let Some(script) = &mut project.script {
                script.blocks.retain(|block| {
                    !matches!(block, ScriptBlock::Narration { clip: Some(clip), .. } if ids.contains(clip))
                });
            }
        }
        let closed = if close_gap {
            close_gaps(project, &gone)
        } else {
            0
        };
        Ok((gone.len(), closed))
    })?;
    Ok(text(if closed > 0 {
        format!("deleted {removed} clip(s); closed {closed} frame(s) of gap")
    } else {
        format!("deleted {removed} clip(s)")
    }))
}

/// The empty stretch at `at`, or every one in the edit, closed (closeGapsTool).
pub async fn close_gaps_tool(call: ToolCall) -> Answer {
    let at = call.number("at");
    let track = call.string("track").map(str::to_owned);
    let (_, (said, frames, fps)) = save(&call, |project| {
        let fps = project.fps();
        #[allow(clippy::cast_precision_loss)]
        let label = |(start, end): (i64, i64)| {
            format!(
                "{}–{} s",
                fixed(start as f64 / fps, 2),
                fixed(end as f64 / fps, 2)
            )
        };
        let Some(at) = at else {
            let gaps = gaps_of(project);
            let said: Vec<String> = gaps.iter().copied().map(label).collect();
            let closed = close_gaps(project, &gaps);
            return Ok((said, closed, fps));
        };
        let frame = round(at * fps);
        let slack = round(fps);
        let whole = gaps_of(project)
            .into_iter()
            .find(|(start, end)| frame >= start - slack && frame <= end + slack);
        let on = track.clone().or_else(|| {
            project
                .tracks
                .iter()
                .find(|one| one.kind == TrackKind::Video)
                .map(|one| one.id.clone())
        });
        let gap = whole.or_else(|| on.and_then(|on| gap_on_track(project, &on, frame)));
        let Some(gap) = gap else {
            return Ok((Vec::new(), 0, fps));
        };
        let done = edit_core::remove_time(project, gap.0, gap.1);
        Ok((vec![label(gap)], done.frames, fps))
    })?;
    if said.is_empty() {
        return Ok(text(match at {
            None => "no gaps: something plays at every moment of the edit".to_owned(),
            Some(at) => format!(
                "no gap at {} s{}",
                fixed(at, 2),
                track.map_or_else(String::new, |track| format!(" on {track}"))
            ),
        }));
    }
    #[allow(clippy::cast_precision_loss)]
    Ok(text(format!(
        "closed {} gap{} ({}): {} s, everything after moved up",
        said.len(),
        if said.len() == 1 { "" } else { "s" },
        said.join(", "),
        fixed(frames as f64 / fps, 2)
    )))
}

/// A clip's keyframes for one parameter (none: its keyframes for it cleared).
pub async fn set_keyframes(call: ToolCall) -> Answer {
    let Some(clip_id) = call.string("clip_id").map(str::to_owned) else {
        return Err("clip_id is required".into());
    };
    let Some(param) = call.string("param").map(str::to_owned) else {
        return Err("param is required".into());
    };
    let mut keys: Vec<Keyframe> = common::keyframes_from(call.args.get("keyframes"))?;
    keys.sort_by(|a, b| {
        a.frame
            .partial_cmp(&b.frame)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let (_, capped) = save(&call, |project| {
        let clip = project
            .clips
            .iter_mut()
            .find(|clip| clip.id == clip_id)
            .ok_or_else(|| format!("no clip {clip_id}"))?;
        let allowed = edit_core::animatable_params(&clip.content);
        if !allowed.contains(&param.as_str()) {
            return Err(format!(
                "{param} is not animatable here; use one of {}",
                allowed.join(", ")
            ));
        }
        if keys.is_empty() {
            clip.keyframes.remove(&param);
        } else {
            clip.keyframes.insert(param.clone(), keys);
        }
        Ok(crate::sharpness::cap_zoom(project, &clip_id))
    })?;
    Ok(text(format!(
        "set {param} keyframes on {clip_id}{}",
        capped_note(capped.as_ref())
    )))
}

/// Files brought into the project (placed at the end when asked). Edit's own agents only bring in what path_guard
/// lets them read.
pub async fn import_media(call: ToolCall) -> Answer {
    let mut paths = strings(call.args.get("paths"), "")?;
    let place = call.flag("place").unwrap_or(false);
    let mut refused = Vec::new();
    if call.caller.in_app {
        let checked = path_guard::allowed_each(&call.app, &call.project, paths, Want::Read).await;
        paths = Vec::new();
        for one in checked {
            match one {
                Ok(path) => paths.push(path.to_string_lossy().into_owned()),
                Err(why) => refused.push(why),
            }
        }
        if paths.is_empty() && !refused.is_empty() {
            return Err(refused.join("; ").into());
        }
    }
    let tool = call.clone();
    let mut imported = blocking(move || {
        let paths = if tool.caller.in_app {
            keep_generated(&tool, paths)?
        } else {
            paths
        };
        crate::changes::as_call(&tool.tool, &tool.caller.key, || {
            crate::import::import_paths(&tool.app, &tool.project, &paths, place, crate::mcp::ORIGIN)
        })
    })
    .await?;
    imported.errors.splice(0..0, refused);
    Ok(text(format!(
        "imported media {:?}{}",
        imported.added,
        if imported.errors.is_empty() {
            String::new()
        } else {
            format!("; errors: {:?}", imported.errors)
        }
    )))
}

/// Effects can be edited and previews cleared. Import a stable project copy.
/// A portion folder names only after.mp4. Never expand an arbitrary directory.
fn keep_generated(call: &ToolCall, paths: Vec<String>) -> Result<Vec<String>, String> {
    let store = &call.app.store;
    let effects = path_guard::real(&crate::effects::root(store, &call.project)).ok();
    let previews = store.clean_previews(&call.project).ok();
    paths
        .into_iter()
        .map(|given| {
            let mut path = Path::new(&given).to_path_buf();
            let folder = if previews.as_ref().is_some_and(|root| path.starts_with(root)) {
                if path.is_dir() {
                    path.push("after.mp4");
                }
                "from-clean"
            } else if effects.as_ref().is_some_and(|root| path.starts_with(root)) {
                "from-effects"
            } else {
                return Ok(given);
            };
            if !(is_media_path(&path) || is_image_path(&path)) {
                return Ok(given);
            }
            let dir = store.uploads_dir(&call.project).join(folder);
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            crate::uploads::keep_file(&dir, &path, &name, false)
                .map(|kept| kept.to_string_lossy().into_owned())
                .map_err(|error| format!("{name} couldn't be kept: {error}"))
        })
        .collect()
}

/// Media no clip plays taken out of the project.
pub async fn remove_media(call: ToolCall) -> Answer {
    let ids = strings(call.args.get("media_ids"), "")?;
    if ids.is_empty() {
        return Err("media_ids must list at least one media id".into());
    }
    let (_, removed) = save(&call, |project| {
        let missing: Vec<&String> = ids
            .iter()
            .filter(|id| project.media(id).is_none())
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "no media {}",
                missing
                    .iter()
                    .map(|id| id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let mut in_use: Vec<(String, Vec<String>)> = Vec::new();
        let mut note =
            |media: &str, what: String| match in_use.iter_mut().find(|(id, _)| id == media) {
                Some((_, list)) => list.push(what),
                None => in_use.push((media.to_owned(), vec![what])),
            };
        for clip in &project.clips {
            if let Some(media) = clip
                .media_id()
                .filter(|media| ids.iter().any(|id| id == media))
            {
                note(media, clip.id.clone());
            }
        }
        for (code, language) in &project.languages {
            for (clip, entry) in &language.clips {
                if let Some(media) = entry
                    .media
                    .as_deref()
                    .filter(|media| ids.iter().any(|id| id == media))
                {
                    note(media, format!("{clip} in {code}"));
                }
            }
        }
        if !in_use.is_empty() {
            let detail: Vec<String> = in_use
                .iter()
                .map(|(id, clips)| {
                    format!(
                        "{id} (clips: {}{})",
                        clips.iter().take(5).cloned().collect::<Vec<_>>().join(", "),
                        if clips.len() > 5 { ", …" } else { "" }
                    )
                })
                .collect();
            return Err(format!(
                "cannot remove media still used on the timeline: {}. Delete those clips first.",
                detail.join("; ")
            ));
        }
        project.media.retain(|one| !ids.contains(&one.id));
        Ok(ids.clone())
    })?;
    Ok(text(format!(
        "removed {} unused media item(s): {}",
        removed.len(),
        removed.join(", ")
    )))
}

/// A frame of footage (or a region of it) saved as image media.
pub async fn still_frame(call: ToolCall) -> Answer {
    let Some(media_id) = call.string("media_id").map(str::to_owned) else {
        return Err("media_id is required".into());
    };
    let Some(time) = call.number("time") else {
        return Err("time is required".into());
    };
    let found = common::live_or(&call.app, &call.project, "no such project")?;
    let Some(media) = found.project.media(&media_id).cloned() else {
        return Err(format!("no media {media_id}").into());
    };
    if !(time >= 0.0 && time <= media.duration) {
        return Err(format!("time must be 0 to {} s", fixed(media.duration, 2)).into());
    }
    let crop = match call.arg("crop") {
        None => None,
        Some(crop) => {
            let side = |key: &str| {
                crop.get(key)
                    .and_then(Value::as_f64)
                    .filter(|value| value.is_finite())
                    .map(|value| value.round())
            };
            let (Some(x), Some(y), Some(w), Some(h)) =
                (side("x"), side("y"), side("width"), side("height"))
            else {
                return Err(
                    "crop is {x,y,width,height} in the media's own pixels, inside the frame".into(),
                );
            };
            let most_w = if media.width == 0 {
                f64::INFINITY
            } else {
                f64::from(media.width)
            };
            let most_h = if media.height == 0 {
                f64::INFINITY
            } else {
                f64::from(media.height)
            };
            if x < 0.0
                || y < 0.0
                || w < 8.0
                || h < 8.0
                || x + w > most_w + 1.0
                || y + h > most_h + 1.0
            {
                return Err(
                    "crop is {x,y,width,height} in the media's own pixels, inside the frame".into(),
                );
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            Some(crate::stills::Crop {
                x: x as u32,
                y: y as u32,
                width: w as u32,
                height: h as u32,
            })
        }
    };
    let label = crate::stills::still_label(call.string("name").unwrap_or("still"));
    let tool = call.clone();
    let still = blocking(move || {
        crate::changes::as_call(&tool.tool, &tool.caller.key, || {
            crate::stills::grab_still(
                &tool.app,
                &tool.project,
                &media,
                time,
                &label,
                crop,
                crate::mcp::ORIGIN,
            )
        })
    })
    .await?;
    Ok(text(format!(
        "saved the frame at {} s as image media {still}",
        fixed(time, 2)
    )))
}

/// Takes `[start, end)` seconds out of the whole timeline (removeTime).
pub async fn remove_time(call: ToolCall) -> Answer {
    let (Some(start), Some(end)) = (call.number("start"), call.number("end")) else {
        return Err("start and end (seconds) are required".into());
    };
    if end <= start {
        return Err("end must come after start".into());
    }
    let (_, (rippled, fps)) = save(&call, |project| {
        let fps = project.fps();
        let rippled = edit_core::remove_time(project, round(start * fps), round(end * fps));
        Ok((rippled, fps))
    })?;
    #[allow(clippy::cast_precision_loss)]
    Ok(text(format!(
        "removed {} s: {} clip(s) deleted, {} cut, {} moved up",
        fixed(rippled.frames as f64 / fps, 2),
        rippled.deleted,
        rippled.cut,
        rippled.moved
    )))
}

/// Packs clips down onto lower tracks where they fit and drops the empty ones.
pub async fn tidy_tracks_tool(call: ToolCall) -> Answer {
    let all = call.flag("move_others") == Some(true);
    let entries = call.app.store.changes.of(&call.project);
    let turn = call
        .app
        .agent
        .turn_now(&call.project)
        .map(|(at, _)| at.saturating_sub(1000));
    let mut clips = HashSet::new();
    let mut tracks = HashSet::new();
    for change in entries.iter().rev() {
        if turn.is_none() && change.by != "agent" {
            break;
        }
        if change.by != "agent" || turn.is_some_and(|at| change.at < at) {
            continue;
        }
        clips.extend(
            change
                .touched
                .iter()
                .filter_map(|key| key.strip_prefix("clips:")),
        );
        tracks.extend(change.tracks.iter().flatten().map(String::as_str));
    }
    let (_, (moved, removed)) = save(&call, |project| {
        Ok(tidy_tracks(
            project,
            Some(&|clip| all || clips.contains(clip.id.as_str())),
            Some(&|track| all || tracks.contains(track.id.as_str())),
        ))
    })?;
    let scope = if all {
        ""
    } else {
        "; only clips and tracks touched this turn (move_others: true packs the whole edit)"
    };
    Ok(text(format!(
        "moved {moved} clip(s) down, removed {removed} empty track(s){scope}"
    )))
}

// ------------------------------------------------------------------ markers (markers.ts)

const SMOOTHED: &str = crate::slowed::SMOOTHED;

fn is_sound_hit(media: &edit_core::Media, marker: &Marker) -> bool {
    marker.name == SMOOTHED
        || (media.kind == MediaKind::Audio
            && (marker.name == crate::library::HIT || marker.name == crate::library::OTHER_HIT))
}

fn same(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// Where a media's moment shows on the timeline (one frame per clip playing it).
fn shown_at(project: &Project, media_id: &str, time: f64) -> Vec<i64> {
    let fps = project.fps();
    let mut frames = Vec::new();
    for clip in &project.clips {
        let (media, source_in, speed) = match &clip.content {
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
        if media != media_id || speed <= 0.0 {
            continue;
        }
        let frame = clip.start + round(((time - source_in) / speed) * fps);
        if clip.contains(frame) {
            frames.push(frame);
        }
    }
    frames.sort_unstable();
    frames.dedup();
    frames
}

/// Every marker in one line each (markers.ts `listing`).
pub fn marker_listing(project: &Project, span: Option<(i64, i64)>) -> Vec<String> {
    let inside = |frame: i64| span.is_none_or(|(start, end)| frame >= start && frame < end);
    let note = |text: &str| {
        if text.is_empty() {
            String::new()
        } else {
            format!(" ({text})")
        }
    };
    let mut rows: Vec<(i64, String)> = project
        .markers
        .iter()
        .filter(|marker| inside(marker.frame))
        .map(|marker| {
            (
                marker.frame,
                format!("{}@{}{}", marker.name, marker.frame, note(&marker.note)),
            )
        })
        .collect();
    for media in &project.media {
        for marker in &media.markers {
            if is_sound_hit(media, marker) {
                continue;
            }
            let shown: Vec<i64> = shown_at(project, &media.id, marker.time)
                .into_iter()
                .filter(|frame| inside(*frame))
                .collect();
            if span.is_some() && shown.is_empty() {
                continue;
            }
            let at = shown.first().copied().unwrap_or(i64::MAX);
            let place = if shown.is_empty() {
                "not on the timeline".to_owned()
            } else {
                shown
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            };
            rows.push((
                at,
                format!(
                    "{} {}@{}s → {place}{}",
                    marker.name,
                    media.id,
                    fixed(marker.time, 2),
                    note(&marker.note)
                ),
            ));
        }
    }
    rows.sort_by_key(|(at, _)| *at);
    rows.into_iter().map(|(_, row)| row).collect()
}

pub(super) fn add_timeline_marker(project: &mut Project, frame: i64, name: &str, note: &str) {
    project
        .markers
        .retain(|marker| !(same(&marker.name, name) && (marker.frame - frame).abs() <= 1));
    project.markers.push(TimelineMarker {
        frame,
        name: name.to_owned(),
        note: note.to_owned(),
    });
    project.markers.sort_by_key(|marker| marker.frame);
}

pub fn edit_markers(project: &mut Project, args: &Value) -> Result<Value, String> {
    let fps = project.fps();
    let mut added = Vec::new();
    let mut removed = 0;
    let none = Vec::new();
    let removes = args
        .get("remove")
        .and_then(Value::as_array)
        .unwrap_or(&none);
    for (index, raw) in removes.iter().enumerate() {
        let name = raw.get("name").and_then(Value::as_str);
        let media = raw.get("media").and_then(Value::as_str);
        let frame = raw.get("frame").and_then(crate::mcp::registry::int_of);
        if name.is_none() && media.is_none() && frame.is_none() {
            return Err(format!("remove {}: give name, media or frame", index + 1));
        }
        let wanted = |own: &str| name.is_none_or(|name| same(name, own));
        if media.is_none() {
            let before = project.markers.len();
            project.markers.retain(|marker| {
                !(wanted(&marker.name) && frame.is_none_or(|frame| frame == marker.frame))
            });
            removed += before - project.markers.len();
        }
        if frame.is_none() {
            for own in project
                .media
                .iter_mut()
                .filter(|own| media.is_none_or(|media| own.id == media))
            {
                let before = own.markers.len();
                let sound = own.kind == MediaKind::Audio;
                own.markers.retain(|marker| {
                    let hit = sound && marker.name == crate::library::HIT && media.is_none();
                    hit || marker.name == SMOOTHED || !wanted(&marker.name)
                });
                removed += before - own.markers.len();
            }
        }
    }
    let adds = args.get("add").and_then(Value::as_array).unwrap_or(&none);
    for (index, raw) in adds.iter().enumerate() {
        let fail = |what: &str| format!("add {}: {what}", index + 1);
        let name = raw
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if name.is_empty() {
            return Err(fail("name is required (\"door slam\")"));
        }
        let note = raw
            .get("note")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let mut on_media: Option<(String, f64)> = None;
        if let Some(media) = raw.get("media").and_then(Value::as_str) {
            let time = raw
                .get("time")
                .and_then(Value::as_f64)
                .filter(|time| time.is_finite() && *time >= 0.0);
            let Some(time) = time else {
                return Err(fail("time (source seconds) is required with media"));
            };
            on_media = Some((media.to_owned(), time));
        } else if let Some(clip_id) = raw.get("clip").and_then(Value::as_str) {
            let Some(frame) = raw.get("frame").and_then(crate::mcp::registry::int_of) else {
                return Err(fail("frame (timeline) is required with clip"));
            };
            let Some(clip) = project.clip(clip_id) else {
                return Err(fail(&format!("no clip {clip_id}")));
            };
            let (media, source_in, speed) = match &clip.content {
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
                } => (media.clone(), *source_in, *speed),
                _ => return Err(fail("clip must be a video, image or audio clip")),
            };
            if !clip.contains(frame) {
                return Err(fail(&format!(
                    "frame {frame} is outside clip {} [{}, {})",
                    clip.id,
                    clip.start,
                    clip.end()
                )));
            }
            #[allow(clippy::cast_precision_loss)]
            let time = source_in + ((frame - clip.start) as f64 / fps) * speed;
            on_media = Some((media, time));
        }
        if let Some((id, time)) = on_media {
            let Some(media) = project.media.iter_mut().find(|media| media.id == id) else {
                return Err(fail(&format!("no media {id}")));
            };
            if media.kind != MediaKind::Image && time > media.duration + 0.05 {
                return Err(fail(&format!(
                    "time {} is past the end of {id} ({} s)",
                    fixed(time, 2),
                    fixed(media.duration, 2)
                )));
            }
            media.markers.retain(|marker| {
                !(same(&marker.name, &name) && (marker.time - time).abs() < 1.0 / 30.0)
            });
            media.markers.push(Marker {
                time,
                name: name.clone(),
                note,
            });
            media.markers.sort_by(|a, b| {
                a.time
                    .partial_cmp(&b.time)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            #[allow(clippy::cast_precision_loss)]
            added.push(
                json!({ "name": name, "media": id, "time": round(time * 100.0) as f64 / 100.0 }),
            );
        } else {
            let frame = raw
                .get("frame")
                .and_then(crate::mcp::registry::int_of)
                .filter(|frame| *frame >= 0);
            let Some(frame) = frame else {
                return Err(fail(
                    "frame (timeline, from 0) is required, or media and time",
                ));
            };
            add_timeline_marker(project, frame, &name, &note);
            added.push(json!({ "name": name, "frame": frame }));
        }
    }
    let absent = |key: &str| args.get(key).is_none_or(Value::is_null);
    if added.is_empty() && removed == 0 && absent("add") && absent("remove") {
        return Err("give add and/or remove".to_owned());
    }
    Ok(json!({ "added": added, "removed": removed, "markers": marker_listing(project, None) }))
}

/// Marked moments: listed, added and removed (markersTool).
pub async fn markers(call: ToolCall) -> Answer {
    if call.arg("add").is_none() && call.arg("remove").is_none() {
        let found = live(&call.app, &call.project)?;
        return Ok(text(stable_stringify(
            &json!({ "markers": marker_listing(&found.project, None) }),
        )));
    }
    let args = call.args.clone();
    let (_, report) = save(&call, |project| edit_markers(project, &args))?;
    Ok(text(stable_stringify(&report)))
}
