//! What an agent reads before and after it edits (edit_tools.ts, edit_plan.ts `audit`): the project brief
//! (`get_project_brief`, also MCP's `prompts/get edit_project`), the edit's context (`get_edit_context`: tracks,
//! media, script blocks and clip rows within a budget, narrowed by span, section or clips), the mechanical audit
//! (`review_edit`, with a sheet of review frames when asked) and `finish_edit`.
//!
//! The audit here is edit_plan.ts's core: picture gaps, footage played past its end, the same picture shown in more
//! than one place, clips overlapping on a track, and footage zoomed past what its source holds (sharpness.rs: a soft,
//! upscaled re-upload by its real resolution). The Bun server's further checks (transcripts heard against the
//! edit, captions, faces, sound-effect timing, picture scans, levels, censoring, the channels' lessons, a Short's
//! own) rest on modules this server doesn't have yet. The brief's skills and memories come with the channels'
//! teaching (agent_library.ts), and its instructions are the MCP server's own (agent.ts's are S6b's).

use std::collections::{BTreeMap, HashSet};

use edit_core::{Clip, ClipContent, MediaKind, Project, ScriptBlock};
use serde_json::{json, Map, Value};

use super::common::{fixed, live, round};
use super::edit::marker_listing;
use super::look::draw;
use crate::mcp::registry::{image, int_of, text, Answer, Content, ToolCall};
use crate::mcp::{instructions::INSTRUCTIONS, stable_stringify};
use crate::store::Live;
use crate::App;

/// How much context an answer carries at most (characters).
pub const BUDGET: usize = 36_000;

// ------------------------------------------------------------------ the audit

/// Issues in the order the agent reads them: by where they are, then kind.
fn sort_issues(issues: &mut [Value]) {
    let at = |issue: &Value| {
        ["at", "start", "frame"]
            .iter()
            .find_map(|key| issue.get(*key).and_then(Value::as_i64))
            .unwrap_or(i64::MAX)
    };
    issues.sort_by(|a, b| {
        at(a).cmp(&at(b)).then_with(|| {
            a.get("kind")
                .and_then(Value::as_str)
                .cmp(&b.get("kind").and_then(Value::as_str))
        })
    });
}

/// The edit's mechanical audit (edit_plan.ts `audit`'s core): `{issues, frames, clips}`.
pub fn audit(project: &Project) -> Value {
    let fps = project.fps();
    let total = project.duration();
    let visible = |track: &str| project.track(track).is_some_and(|own| !own.hidden);
    let mut issues: Vec<Value> = Vec::new();
    let mut picture: Vec<(i64, i64)> = project
        .clips
        .iter()
        .filter(|clip| {
            visible(&clip.track)
                && matches!(
                    clip.content,
                    ClipContent::Video { .. } | ClipContent::Solid { .. }
                )
        })
        .map(|clip| (clip.start, clip.end()))
        .collect();
    picture.sort_unstable();
    let mut end = 0;
    for (start, to) in picture {
        if start > end {
            issues.push(json!({ "kind": "picture_gap", "start": end, "end": start, "fix": "no picture covers the frame here: extend the neighbouring shot, place one over the gap, or close the gap" }));
        }
        end = end.max(to);
    }
    if end < total {
        issues.push(json!({ "kind": "picture_gap", "start": end, "end": total, "fix": "no picture covers the frame at the end: extend the last shot or end the edit where its picture ends" }));
    }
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
        let Some(media) = project.media(media) else {
            issues.push(json!({ "kind": "missing_media", "clip": clip.id, "start": clip.start, "fix": "its media isn't in the project: delete the clip or import the file again" }));
            continue;
        };
        if media.kind == MediaKind::Image {
            continue;
        }
        #[allow(clippy::cast_precision_loss)]
        if source_in + (clip.duration as f64 / fps) * speed > media.duration + 1.0 / fps {
            issues
                .push(json!({ "kind": "source_exhausted", "clip": clip.id, "start": clip.start }));
        }
    }
    // The same picture in more than one place (house pictures and a person's own photo don't count).
    let faces: HashSet<&str> = project
        .clips
        .iter()
        .filter(|clip| {
            clip.name.as_deref().is_some_and(|name| {
                name.starts_with("File Viewer") || name.starts_with("Photo inset")
            })
        })
        .filter_map(Clip::media_id)
        .collect();
    let mut shown: BTreeMap<String, (String, Vec<(i64, i64)>)> = BTreeMap::new();
    for clip in &project.clips {
        let ClipContent::Video { media, .. } = &clip.content else {
            continue;
        };
        if !visible(&clip.track) {
            continue;
        }
        let Some(media) = project.media(media) else {
            continue;
        };
        if media.kind != MediaKind::Image
            || media.path.contains("/graphics/")
            || media.path.contains("\\graphics\\")
            || faces.contains(media.id.as_str())
        {
            continue;
        }
        let same = format!("{}|{}x{}", media.name, media.width, media.height);
        shown
            .entry(same)
            .or_insert_with(|| (media.id.clone(), Vec::new()))
            .1
            .push((clip.start, clip.end()));
    }
    for (media, mut spans) in shown.into_values() {
        spans.sort_unstable();
        let mut places: Vec<(i64, i64)> = Vec::new();
        for (start, end) in spans {
            match places.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => places.push((start, end)),
            }
        }
        if let Some((second, _)) = places.get(1) {
            issues.push(json!({
                "kind": "repeated_picture",
                "media": media,
                "start": second,
                "at": places.iter().map(|(start, _)| *start).collect::<Vec<_>>(),
                "fix": "the same picture shows in more than one place: use another picture for all but one",
            }));
        }
    }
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
                issues.push(json!({
                    "kind": "overlap",
                    "clips": [a.id, b.id],
                    "start": b.start,
                    "end": a.end().min(b.end()),
                }));
            }
        }
    }
    // Footage closer than its source holds, by its declared size or (a soft re-upload) its real one (#161).
    issues.extend(crate::sharpness::zoom_past_source_issues(project));
    sort_issues(&mut issues);
    json!({ "issues": issues, "frames": total, "clips": project.clips.len() })
}

/// An audit narrowed to what a plan changed (`span`): the issues there, the rest counted by kind
/// (edit_tools.ts `scopedAudit`).
pub fn scoped_audit(audit: &Value, span: Option<(i64, i64)>, fps: f64) -> Value {
    let issues = audit
        .get("issues")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let margin = round(fps * 2.0);
    let near = |issue: &Value| -> bool {
        let Some((from, to)) = span else {
            return false;
        };
        let points: Vec<i64> = ["at", "start", "end", "frame"]
            .iter()
            .filter_map(|key| issue.get(*key).and_then(Value::as_i64))
            .collect();
        let (Some(low), Some(high)) = (points.iter().min(), points.iter().max()) else {
            return false;
        };
        *low <= to + margin && *high >= from - margin
    };
    let here: Vec<Value> = issues.iter().filter(|issue| near(issue)).cloned().collect();
    let mut elsewhere: BTreeMap<String, u64> = BTreeMap::new();
    for issue in issues.iter().filter(|issue| !near(issue)) {
        let kind = issue
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        *elsewhere.entry(kind).or_default() += 1;
    }
    let mut out = audit.clone();
    if let Some(fields) = out.as_object_mut() {
        fields.insert("issues".to_owned(), Value::Array(here));
        if !elsewhere.is_empty() {
            fields.insert("elsewhere".to_owned(), json!(elsewhere));
            fields.insert(
                "elsewhere_note".to_owned(),
                json!("issues away from what this plan changed, counted by kind: review_edit lists each"),
            );
        }
    }
    out
}

// ------------------------------------------------------------------ the brief

/// The full operating brief for an agent working on `project` (edit_tools.ts `buildProjectBrief`).
pub async fn build(app: &App, project: &str, include_skills: bool) -> Result<Value, String> {
    let current = app.store.get(project).ok_or("no such project")?;
    let found = &current.project;
    let effects_dir = crate::effects::root(&app.store, project);
    let channel = found
        .channel
        .as_deref()
        .filter(|key| !key.is_empty())
        .map(|key| {
            let known = app.channels.channel_of(Some(key));
            let group = crate::addons::places_of(key, "edit").get(1).cloned();
            json!({
                "key": key,
                "name": known.as_ref().map_or(key, crate::channels::title_of),
                "group": group,
            })
        })
        .unwrap_or(Value::Null);
    let addons: Vec<Value> = crate::addons::CATALOGUE
        .iter()
        .filter(|addon| crate::addons::has(found, addon.name))
        .map(|addon| json!({ "name": addon.name, "title": addon.title, "description": addon.description }))
        .collect();
    let _ = include_skills;
    Ok(json!({
        "project": {
            "id": found.id,
            "short_id": crate::routes::short_id(&found.id),
            "name": found.name,
            "style": found.style,
            "settings": found.settings,
            "rev": current.rev,
        },
        "channel": channel,
        "effects_dir": effects_dir.to_string_lossy(),
        "addons": addons,
        "memories": [],
        "skills": [],
        "required_intro_sounds": [],
        "open_notes": [],
        "instructions": INSTRUCTIONS,
        "workflow": [
            "1. Call get_edit_context to inspect base_rev, tracks, media, script blocks, script comments, and current audit issues.",
            "2. Call read_skill for any channel skill relevant to the part of the edit you are about to work on (or pass include_skills: true to get_project_brief).",
            "3. Plan the full story. Register custom effects with add_effect, then use build_edit_stage for each stage with one focused context read and one plan. Use apply_edit_plan for individual revisions.",
            "4. Inspect the returned sheet across cuts, graphics and subtitle boundaries. Resolve audit findings and verify fixes, including audio and any pending checks.",
            "5. Use finish:true in the final stage or call finish_edit when done so Edit runs stereo speech routing, house-word muting/starring, local preview warming, and returns the final mechanical audit.",
        ],
    }))
}

/// The brief as markdown (edit_tools.ts `formatProjectBrief`).
pub fn format(brief: &Value) -> String {
    let get = |path: &[&str]| -> Value {
        let mut at = brief;
        for key in path {
            at = at.get(*key).unwrap_or(&Value::Null);
        }
        at.clone()
    };
    let words = |value: Value| match value {
        Value::String(text) => text,
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let mut lines = vec![
        format!("# Edit Project Brief: {}", words(get(&["project", "name"]))),
        format!(
            "Project: {} ({}) · rev {} · {}x{}",
            words(get(&["project", "id"])),
            words(get(&["project", "short_id"])),
            words(get(&["project", "rev"])),
            words(get(&["project", "settings", "width"])),
            words(get(&["project", "settings", "height"])),
        ),
    ];
    let channel = get(&["channel"]);
    if channel.is_null() {
        lines.push("Channel: none (unassigned project)".to_owned());
    } else {
        let group = words(get(&["channel", "group"]));
        lines.push(format!(
            "Channel: {} ({}{})",
            words(get(&["channel", "name"])),
            words(get(&["channel", "key"])),
            if group.is_empty() {
                String::new()
            } else {
                format!(", group {group}")
            }
        ));
    }
    lines.push(format!(
        "Effects directory: {}",
        words(get(&["effects_dir"]))
    ));
    lines.push(String::new());
    lines.push(words(get(&["instructions"])));
    let skills = get(&["skills"]);
    let full: Vec<&Value> = skills
        .as_array()
        .map(|skills| {
            skills
                .iter()
                .filter(|skill| {
                    skill
                        .get("text")
                        .and_then(Value::as_str)
                        .is_some_and(|text| !text.is_empty())
                })
                .collect()
        })
        .unwrap_or_default();
    if !full.is_empty() {
        lines.push(String::new());
        lines.push("## Channel Skills (full text)".to_owned());
        for skill in full {
            lines.push(String::new());
            lines.push(format!(
                "### {} ({})",
                skill.get("name").and_then(Value::as_str).unwrap_or(""),
                skill.get("scope").and_then(Value::as_str).unwrap_or("")
            ));
            lines.push(
                skill
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            );
        }
    }
    lines.push(String::new());
    lines.push("## Workflow".to_owned());
    for step in get(&["workflow"]).as_array().cloned().unwrap_or_default() {
        lines.push(words(step));
    }
    lines.join("\n")
}

pub async fn get_project_brief(call: ToolCall) -> Answer {
    let brief = build(
        &call.app,
        &call.project,
        call.flag("include_skills") == Some(true),
    )
    .await?;
    Ok(text(stable_stringify(&brief)))
}

// ------------------------------------------------------------------ the context

/// A clip in one line (edit_tools.ts `clipRow`).
pub fn clip_row(project: &Project, clip: &Clip) -> String {
    let kind = match &clip.content {
        ClipContent::Video { .. } => "video",
        ClipContent::Audio { .. } => "audio",
        ClipContent::Text { .. } => "text",
        ClipContent::Adjustment { .. } => "adjustment",
        ClipContent::Solid { .. } => "solid",
        ClipContent::Waveform { .. } => "waveform",
    };
    let mut row = format!(
        "{} {} {kind} [{},{})",
        clip.id,
        project
            .track_label(&clip.track)
            .unwrap_or_else(|| clip.track.clone()),
        clip.start,
        clip.end()
    );
    if let Some(name) = &clip.name {
        row.push_str(&format!(" \"{name}\""));
    }
    match &clip.content {
        ClipContent::Video {
            media,
            source_in,
            speed,
            ..
        } => {
            row.push_str(&format!(" {media}@{}s", fixed(*source_in, 2)));
            if (speed - 1.0).abs() > 1e-6 {
                row.push_str(&format!(" x{}", fixed(*speed, 2)));
            }
        }
        ClipContent::Audio {
            media,
            source_in,
            speed,
            volume_db,
            ..
        } => {
            row.push_str(&format!(
                " {media}@{}s {}{}dB",
                fixed(*source_in, 2),
                if *volume_db >= 0.0 { "+" } else { "" },
                fixed(f64::from(*volume_db), 1)
            ));
            if (speed - 1.0).abs() > 1e-6 {
                row.push_str(&format!(" x{}", fixed(*speed, 2)));
            }
        }
        ClipContent::Text { text, style, .. } => {
            let short: String = text.chars().take(70).collect();
            row.push_str(&format!(" {:?}", short.replace('\n', " / ")));
            if let Some(label) = &style.label {
                row.push_str(&format!(" label {:?}", label.text));
            }
        }
        _ => {}
    }
    if let Some(link) = &clip.link {
        row.push_str(&format!(" link {link}"));
    }
    if !clip.keyframes.is_empty() {
        let params: Vec<&str> = clip.keyframes.keys().map(String::as_str).collect();
        row.push_str(&format!(" kf {}", params.join(",")));
    }
    row
}

fn media_kind(media: &edit_core::Media) -> &'static str {
    match media.kind {
        MediaKind::Video => "video",
        MediaKind::Audio => "audio",
        MediaKind::Image => "image",
    }
}

/// The edit's context (edit_tools.ts `editContext`).
pub fn edit_context(found: &Live, args: &Value) -> Value {
    let project = &found.project;
    let fps = project.fps();
    let total = project.duration();
    let sections = edit_core::sections(project);
    let sections_json = serde_json::to_value(&sections).unwrap_or(Value::Null);
    let span_of = |key: &str| -> Option<(i64, i64)> {
        let at = sections_json.get(key)?.as_array()?;
        Some((at.first()?.as_i64()?, at.get(1)?.as_i64()?))
    };
    let span = match args.get("section").and_then(Value::as_str) {
        Some("intro") => span_of("intro"),
        Some("outro") => span_of("outro"),
        Some("story") => Some((
            span_of("intro").map_or(0, |(_, end)| end),
            span_of("outro").map_or(total, |(start, _)| start),
        )),
        _ => None,
    };
    let from = args
        .get("start")
        .and_then(Value::as_f64)
        .map(|seconds| round(seconds * fps))
        .or(span.map(|(start, _)| start));
    let to = args
        .get("end")
        .and_then(Value::as_f64)
        .map(|seconds| round(seconds * fps))
        .or(span.map(|(_, end)| end));
    let ids: Option<Vec<String>> = args.get("clip_ids").and_then(Value::as_array).map(|ids| {
        ids.iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    });
    let inside = |start: i64, end: i64| {
        !(from.is_some_and(|from| end <= from) || to.is_some_and(|to| start >= to))
    };
    let full_audit = audit(project);
    let mut clips: Vec<Value> = Vec::new();
    let mut subtitles = 0;
    for clip in &project.clips {
        if ids.as_ref().is_some_and(|ids| !ids.contains(&clip.id))
            || !inside(clip.start, clip.end())
        {
            continue;
        }
        if ids.is_some() {
            clips.push(super::common::clip_json(clip));
        } else if project
            .track(&clip.track)
            .is_some_and(|track| track.subtitles)
        {
            subtitles += 1;
        } else {
            clips.push(Value::String(clip_row(project, clip)));
        }
    }
    if ids.is_some() {
        return json!({ "rev": found.rev, "duration_frames": total, "clips": clips, "audit": full_audit });
    }
    let mut cut_ins: Vec<Value> = Vec::new();
    let mut footage: Vec<Value> = Vec::new();
    let mut comments: Vec<Value> = Vec::new();
    if let Some(script) = &project.script {
        for (index, block) in script.blocks.iter().enumerate() {
            match block {
                ScriptBlock::Narration {
                    text,
                    notes,
                    comments: said,
                    clip,
                    voiceover,
                    ..
                } => {
                    let number = cut_ins.len() + 1;
                    let placed = clip
                        .as_deref()
                        .and_then(|id| project.clip(id))
                        .or_else(|| voiceover.as_deref().and_then(|id| project.clip(id)));
                    if placed.is_some_and(|placed| !inside(placed.start, placed.end())) {
                        cut_ins.push(Value::Null);
                        continue;
                    }
                    for comment in said {
                        let mut row = Map::new();
                        row.insert(
                            "at".to_owned(),
                            placed.map_or(Value::Null, |placed| json!(placed.start)),
                        );
                        row.insert("cut_in".to_owned(), json!(number));
                        if let Some(on) = &comment.on {
                            row.insert("on".to_owned(), json!(on));
                        }
                        row.insert("text".to_owned(), json!(comment.text));
                        comments.push(Value::Object(row));
                    }
                    cut_ins.push(json!({
                        "cut_in": number,
                        "text": text,
                        "notes": notes,
                        "card": clip,
                        "voiceover": voiceover,
                        "start": placed.map(|placed| placed.start),
                        "end": placed.map(Clip::end),
                        "words": null,
                    }));
                }
                ScriptBlock::Footage {
                    label,
                    notes,
                    clip,
                    comments: said,
                    ..
                } => {
                    let Some(placed) = clip.as_deref().and_then(|id| project.clip(id)) else {
                        continue;
                    };
                    if !inside(placed.start, placed.end()) {
                        continue;
                    }
                    for comment in said {
                        let mut row = Map::new();
                        row.insert("at".to_owned(), json!(placed.start));
                        row.insert("footage_block".to_owned(), json!(index));
                        if let Some(on) = &comment.on {
                            row.insert("on".to_owned(), json!(on));
                        }
                        row.insert("text".to_owned(), json!(comment.text));
                        comments.push(Value::Object(row));
                    }
                    footage.push(json!({
                        "block": index,
                        "label": label,
                        "notes": notes,
                        "clip": clip,
                        "start": placed.start,
                        "end": placed.end(),
                    }));
                }
            }
        }
    }
    let tracks: Vec<String> = project
        .tracks
        .iter()
        .map(|track| {
            let mut row = format!(
                "{} {}",
                track.id,
                project.track_label(&track.id).unwrap_or_default()
            );
            for (on, word) in [
                (track.subtitles, "subtitles"),
                (track.hidden, "hidden"),
                (track.muted, "muted"),
                (track.locked, "locked"),
            ] {
                if on {
                    row.push(' ');
                    row.push_str(word);
                }
            }
            row
        })
        .collect();
    let narrowed = from.is_some() || to.is_some();
    let used: HashSet<&str> = project
        .clips
        .iter()
        .filter(|clip| inside(clip.start, clip.end()))
        .filter_map(Clip::media_id)
        .collect();
    let listed: Vec<&edit_core::Media> = project
        .media
        .iter()
        .filter(|media| !narrowed || used.contains(media.id.as_str()))
        .collect();
    let mut media: Vec<String> = listed
        .iter()
        .map(|own| {
            format!(
                "{} {} {}s{} \"{}\"{}",
                own.id,
                media_kind(own),
                fixed(own.duration, 1),
                if own.has_audio { " sound" } else { "" },
                own.name.chars().take(60).collect::<String>(),
                crate::burned_subtitles::row(own)
            )
        })
        .collect();
    if narrowed && listed.len() < project.media.len() {
        media.push(format!(
            "({} more media not used here)",
            project.media.len() - listed.len()
        ));
    }
    let audit_shown = if narrowed {
        let mut narrowed_audit = full_audit.clone();
        let issues: Vec<Value> = full_audit
            .get("issues")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|issue| {
                ["at", "start"]
                    .iter()
                    .find_map(|key| issue.get(*key).and_then(Value::as_i64))
                    .is_none_or(|at| inside(at, at + 1))
            })
            .collect();
        if let Some(fields) = narrowed_audit.as_object_mut() {
            fields.insert("issues".to_owned(), Value::Array(issues));
            fields.insert(
                "span_only".to_owned(),
                json!("issues in this span (and those with no time); get_edit_context with no span for all"),
            );
        }
        narrowed_audit
    } else {
        full_audit
    };
    comments.sort_by_key(|comment| comment.get("at").and_then(Value::as_i64).unwrap_or(0));
    let mut context = json!({
        "rev": found.rev,
        "id": project.id,
        "style": project.style,
        "settings": project.settings,
        "duration_frames": total,
        "times": "clip rows are `id track type [start,end) frames …`; cut-in words are word@timeline-seconds",
        "tracks": tracks,
        "sections": sections_json,
        "media": media,
        "subtitles_in_span": subtitles,
        "footage_blocks": footage,
        "cut_ins": cut_ins.into_iter().filter(|one| !one.is_null()).collect::<Vec<_>>(),
        "audit": audit_shown,
        "smoothing": [],
    });
    let marker_span =
        (from.is_some() || to.is_some()).then(|| (from.unwrap_or(0), to.unwrap_or(i64::MAX)));
    let marked = marker_listing(project, marker_span);
    if let Some(fields) = context.as_object_mut() {
        if !comments.is_empty() {
            fields.insert("script_comments".to_owned(), Value::Array(comments));
        }
        if let Some((start, end)) = project.in_out() {
            fields.insert("in_out".to_owned(), json!([start, end]));
        }
        if !project.people.is_empty() {
            fields.insert(
                "people".to_owned(),
                serde_json::to_value(&project.people).unwrap_or(Value::Null),
            );
        }
        // Each label: its lines, colour and the transcript voices it covers.
        fields.insert(
            "speaker_line_counts".to_owned(),
            crate::people::summary(project),
        );
        if !marked.is_empty() {
            fields.insert("markers".to_owned(), json!(marked));
        }
        if let Some(burned) =
            crate::burned_subtitles::context(project, from.unwrap_or(0), to.unwrap_or(i64::MAX))
        {
            fields.insert("burned_subtitles".to_owned(), burned);
        }
    }
    // Clips last, cut to what fits.
    let mut room = BUDGET.saturating_sub(stable_stringify(&context).len());
    let mut kept = Vec::new();
    for clip in &clips {
        let size = stable_stringify(clip).len() + 1;
        if size > room {
            break;
        }
        room -= size;
        kept.push(clip.clone());
    }
    let Some(fields) = context.as_object_mut() else {
        return context;
    };
    if kept.len() < clips.len() {
        fields.insert(
            "clips_cut".to_owned(),
            json!(format!(
                "{} of {} clips shown; narrow with section, start/end or clip_ids",
                kept.len(),
                clips.len()
            )),
        );
    }
    fields.insert("clips".to_owned(), Value::Array(kept));
    #[allow(clippy::cast_precision_loss)]
    fields.insert("duration_seconds".to_owned(), json!(total as f64 / fps));
    context
}

pub async fn get_edit_context(call: ToolCall) -> Answer {
    let found = live(&call.app, &call.project)?;
    call.app.mcp.show_agent(&found, true);
    // The first time, the timeline's footage is looked at for subtitles of its own.
    crate::burned_subtitles::prepare(
        &call.app,
        &found.project,
        0,
        i64::MAX,
        crate::burned_subtitles::CONTEXT_WAIT,
    )
    .await;
    let args = call.args.clone();
    let context =
        super::common::blocking(move || Ok(stable_stringify(&edit_context(&found, &args)))).await?;
    Ok(text(context))
}

/// The frames a review shows (at most 24).
fn review_frames(value: Option<&Value>) -> Result<Vec<i64>, String> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(Vec::new());
    };
    let frames: Vec<i64> = value
        .as_array()
        .ok_or("frames: invalid type: expected a sequence")?
        .iter()
        .map(|one| int_of(one).ok_or_else(|| "frames: invalid type: expected i64".to_owned()))
        .collect::<Result<_, _>>()?;
    if frames.len() > 24 || frames.iter().any(|frame| *frame < 0) {
        return Err("give at most 24 nonnegative integer frames".to_owned());
    }
    Ok(frames)
}

/// The report as text, then (asked for) one sheet of the review frames; a render that fails says so in the report.
pub async fn with_review(
    app: &std::sync::Arc<App>,
    found: &Live,
    frames: Vec<i64>,
    mut report: Value,
) -> Answer {
    let mut content: Vec<Content> = Vec::new();
    if !frames.is_empty() {
        let sheet = review_sheet(app, found, &frames).await;
        match sheet {
            Ok(picture) => content.extend(picture),
            Err(error) => {
                if let Some(fields) = report.as_object_mut() {
                    fields.insert("review_error".to_owned(), json!(error));
                }
            }
        }
    }
    content.insert(0, Content::Text(stable_stringify(&report)));
    Ok(content)
}

async fn review_sheet(
    app: &std::sync::Arc<App>,
    found: &Live,
    frames: &[i64],
) -> Result<Vec<Content>, String> {
    if frames
        .iter()
        .any(|frame| *frame >= found.project.duration())
    {
        return Err("a review frame is past the timeline's end".to_owned());
    }
    let fps = found.project.fps();
    let count = frames.len();
    let settings = &found.project.settings;
    let plan = edit_engine::sheet::plan(
        count,
        (settings.width, settings.height),
        edit_engine::sheet::budget_for(count, false),
        None,
        true,
    );
    let (images, _) = draw(
        app,
        found,
        frames.to_vec(),
        plan.cell_width.max(plan.cell_height),
    )
    .await?;
    #[allow(clippy::cast_precision_loss)]
    let times: Vec<f64> = frames.iter().map(|frame| *frame as f64 / fps).collect();
    let caption = format!(
        "Review frames, left to right then down: {}",
        serde_json::to_string(frames).unwrap_or_default()
    );
    super::common::blocking(move || {
        let labels: Vec<String> = (1..=images.len()).map(|n| n.to_string()).collect();
        let composed = edit_engine::sheet::compose(&images, &labels, Some(&times), &plan);
        let (data, mime) = edit_engine::render::encode_for_agent(&composed)?;
        Ok(image(data, caption, mime))
    })
    .await
}

pub async fn review_edit(call: ToolCall) -> Answer {
    let frames = review_frames(call.args.get("frames"))?;
    let found = live(&call.app, &call.project)?;
    // Its footage's real sharpness measured first (bounded), so the audit's zoom check knows a soft source (#161).
    crate::sharpness::ensure(&call.app, &found.project).await;
    call.app.mcp.show_agent(&found, true);
    let report = json!({
        "rev": found.rev,
        "audit": audit(&found.project),
        "smoothing": [],
    });
    with_review(&call.app, &found, frames, report).await
}

pub async fn finish_edit(call: ToolCall) -> Answer {
    let latest = live(&call.app, &call.project)?;
    crate::sharpness::ensure(&call.app, &latest.project).await;
    call.app.media.ensure_project(&latest.project);
    Ok(text(stable_stringify(&json!({
        "rev": latest.rev,
        "stereo_clips_fixed": 0,
        "house_words": null,
        "audit": audit(&latest.project),
    }))))
}
