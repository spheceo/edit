//! The subtitles' MCP tools and routes (subtitles_tools.ts and captions_tools.ts' word list): `repack_subtitles`,
//! `place_subtitles`, `one_line_subtitles`, `set_segments` and `mute_house_words` (`add_subtitles` and
//! `redo_speakers` are captions.rs'); `POST /api/projects/{id}/repack-subtitles`, and `GET
//! /api/host/channels/{channel}/words`, the word list a channel's captions and subtitles are held to as `edit words`
//! reads it.
//!
//! `repack_subtitles` with `interrogation` subtitles the whole span the plain way, then each stretch again the
//! interrogation way: people talking over each other stacked, each speaker's lines under their face on a moving camera.

use std::sync::Arc;

use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use edit_core::{ClipContent, Project, Segment, SegmentKind};
use serde_json::{json, Value};

use crate::burned_subtitles::BurnedIn;
use crate::http::body::{bad_shape, kind_of, Body};
use crate::http::error::{bad, ApiResult};
use crate::mcp::registry::{text, Answer, ToolCall};
use crate::mcp::stable_stringify;
use crate::mcp::tools::common::{live, save};
use crate::routes::{live_or_404, raw_json};
use crate::subtitles::{self, Options, UnderFaces, DEFAULT_HOLD_MS};
use crate::App;

/// Seconds on the timeline as a frame.
fn frame_of(seconds: f64, fps: f64) -> i64 {
    (seconds * fps).round() as i64
}

/// The span asked for (`start` / `end`, seconds), else `from`–`to`.
fn span(call: &ToolCall, fps: f64, from: i64, to: i64) -> (i64, i64) {
    (
        call.number("start").map_or(from, |at| frame_of(at, fps)),
        call.number("end").map_or(to, |at| frame_of(at, fps)),
    )
}

/// `hold_ms` when it's a number from 0 to 3000, else the default.
fn hold_ms(value: Option<f64>) -> f64 {
    value
        .filter(|hold| hold.is_finite() && (0.0..=3000.0).contains(hold))
        .unwrap_or(DEFAULT_HOLD_MS)
}

/// The interrogation stretches ([start, end] seconds each) as frames inside `from`–`to`, sorted.
pub fn questioning(
    given: Option<&Value>,
    fps: f64,
    from: i64,
    to: i64,
) -> Result<Vec<(i64, i64)>, String> {
    let Some(given) = given else {
        return Ok(Vec::new());
    };
    let Some(list) = given.as_array() else {
        return Err("interrogation: a list of [start, end] seconds".into());
    };
    let mut out = Vec::new();
    for stretch in list {
        let pair = match stretch.as_array().map(Vec::as_slice) {
            Some([start, end]) => start.as_f64().zip(end.as_f64()),
            _ => None,
        };
        let Some((start, end)) = pair.filter(|(start, end)| start.is_finite() && end.is_finite())
        else {
            return Err("interrogation: each stretch is [start, end] in seconds".into());
        };
        let (start, end) = (frame_of(start, fps).max(from), frame_of(end, fps).min(to));
        if end > start {
            out.push((start, end));
        }
    }
    out.sort_by_key(|stretch| stretch.0);
    Ok(out)
}

/// The agent's `repack_subtitles`.
pub async fn repack_subtitles(call: ToolCall) -> Answer {
    let project = live(&call.app, &call.project)?.project;
    let fps = project.fps();
    let (from, to) = span(&call, fps, 0, project.duration());
    let burned_in = BurnedIn::of(call.arg("burned_in"))?;
    let overlap = call.flag("overlap") == Some(true);
    let options = Options {
        from,
        to,
        neglect: call.flag("neglect") == Some(true),
        hold_ms: hold_ms(call.number("hold_ms")),
        overlap,
        faces: UnderFaces::when(call.flag("faces").unwrap_or(overlap)),
        burned_in,
    };
    let stretches = questioning(call.arg("interrogation"), fps, from, to)?;
    let mut summary =
        subtitles::repack_subtitles(&call.app, &call.project, options.clone()).await?;
    // Then each questioning stretch again, the interrogation way (each run replaces only its own span).
    let mut questioned: Vec<Value> = Vec::new();
    for (start, end) in stretches {
        let stretch = Options {
            from: start,
            to: end,
            overlap: true,
            faces: UnderFaces::Moving,
            ..options.clone()
        };
        let mut again = subtitles::repack_subtitles(&call.app, &call.project, stretch).await?;
        let seconds = |frame: i64| Some(json!(format!("{:.2}", frame as f64 / fps)));
        subtitles::note(&mut again, "start", seconds(start));
        subtitles::note(&mut again, "end", seconds(end));
        questioned.push(again);
    }
    if !questioned.is_empty() {
        subtitles::note(&mut summary, "interrogation", Some(json!(questioned)));
    }
    Ok(text(format!(
        "subtitled {:.2}–{:.2}s: {}",
        from as f64 / fps,
        to as f64 / fps,
        stable_stringify(&summary)
    )))
}

/// Where every subtitle sits unless moved: the bottom middle.
fn bottom_middle(project: &Project) -> (f32, f32) {
    let (width, height) = (project.settings.width, project.settings.height);
    (
        0.0,
        crate::captions_core::subtitle_row((width as f32, height as f32)).round(),
    )
}

/// Puts every subtitle in `from`..`to` that's off the bottom middle back there; how many moved.
pub fn lock_subtitles(project: &mut Project, from: i64, to: i64) -> usize {
    let (x, y) = bottom_middle(project);
    let mut moved = 0;
    for clip in &mut project.clips {
        let subtitle = clip
            .name
            .as_deref()
            .is_some_and(|name| name.starts_with("Subtitle"));
        if !subtitle || clip.start >= to || clip.end() <= from {
            continue;
        }
        let keyed = clip.keyframes.get("x").is_some_and(|keys| !keys.is_empty())
            || clip.keyframes.get("y").is_some_and(|keys| !keys.is_empty());
        let ClipContent::Text { transform, .. } = &mut clip.content else {
            continue;
        };
        if (transform.x - x).abs() <= 1.0 && (transform.y - y).abs() <= 1.0 && !keyed {
            continue;
        }
        transform.x = x;
        transform.y = y;
        clip.keyframes.remove("x");
        clip.keyframes.remove("y");
        moved += 1;
    }
    moved
}

/// The agent's `place_subtitles`: an edit's (it has a script) subtitles back at the bottom middle; a subtitled video's
/// off the faces under them (`faces::place_subtitles`).
pub async fn place_subtitles(call: ToolCall) -> Answer {
    let project = live(&call.app, &call.project)?.project;
    let (from, to) = span(&call, project.fps(), 0, project.duration());
    if project.script.is_none() {
        let report = crate::faces::place_subtitles(&call.app, &call.project, from, to).await?;
        return Ok(text(stable_stringify(&report)));
    }
    let (_, moved) = save(&call, |project| Ok(lock_subtitles(project, from, to)))?;
    Ok(text(stable_stringify(
        &json!({ "moved_back_to_bottom_middle": moved }),
    )))
}

/// The subtitles that take two lines on screen: id, start, text.
fn two_line_subtitles(project: &Project) -> Vec<(String, i64, String)> {
    project
        .clips
        .iter()
        .filter(|clip| crate::house_rules::is_subtitle(clip))
        .filter(|clip| crate::house_rules::lines_of(clip).len() > 1)
        .map(|clip| {
            let said = match &clip.content {
                ClipContent::Text { text, .. } => text.clone(),
                _ => String::new(),
            };
            (clip.id.clone(), clip.start, said)
        })
        .collect()
}

/// The agent's `one_line_subtitles`: every subtitle that takes two lines split into one-line cues.
pub async fn one_line_subtitles(call: ToolCall) -> Answer {
    let (_, report) = save(&call, |project| {
        let before = two_line_subtitles(project);
        for (id, ..) in &before {
            if let Some(index) = project.clips.iter().position(|clip| &clip.id == id) {
                crate::house_rules::split_to_one_line(project, index);
            }
        }
        let left = two_line_subtitles(project);
        let listed: Vec<Value> = left
            .iter()
            .map(|(clip, start, said)| json!({"clip": clip, "start": start, "text": said}))
            .collect();
        Ok(json!({ "split": before.len().saturating_sub(left.len()), "left": listed }))
    })?;
    Ok(text(stable_stringify(&report)))
}

/// The agent's `set_segments`: what each stretch of a subtitled video is; the gaps are footage.
pub async fn set_segments(call: ToolCall) -> Answer {
    let project = live(&call.app, &call.project)?.project;
    let fps = project.fps();
    let total = project.duration();
    let Some(list) = call.arg("segments").and_then(Value::as_array) else {
        return Err("segments must be a list".into());
    };
    let mut given: Vec<Segment> = Vec::new();
    for item in list {
        let at = |key: &str| -> Result<i64, String> {
            let seconds = item
                .get(key)
                .and_then(Value::as_f64)
                .ok_or_else(|| format!("each segment needs {key} (seconds)"))?;
            Ok(frame_of(seconds, fps).clamp(0, total.max(0)))
        };
        let start = at("start")?;
        let end = at("end")?;
        let kind = match item.get("kind").and_then(Value::as_str) {
            Some("footage") => SegmentKind::Footage,
            Some("captioned") => SegmentKind::Captioned,
            Some("narration") => SegmentKind::Narration,
            Some("other") => SegmentKind::Other,
            _ => return Err("kind is footage, captioned, narration or other".into()),
        };
        let note = item
            .get("note")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        given.push(Segment {
            start,
            end,
            kind,
            note,
        });
    }
    given.retain(|segment| segment.end > segment.start);
    given.sort_by_key(|segment| segment.start);
    let segments = subtitles::fill_segments(given, total);
    let count = segments.len();
    save(&call, move |project| {
        project.segments = segments;
        Ok(())
    })?;
    Ok(text(format!("{count} segments set (gaps are footage)")))
}

/// The agent's `mute_house_words`.
pub async fn mute_house_words(call: ToolCall) -> Answer {
    let project = live(&call.app, &call.project)?.project;
    let fps = project.fps();
    let (from, to) = span(&call, fps, 0, project.duration());
    let neglect = call.flag("neglect") == Some(true);
    let words: Vec<String> = match call.arg("words") {
        None => Vec::new(),
        Some(Value::Array(list)) if list.iter().all(Value::is_string) => list
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|word| !word.is_empty())
            .map(str::to_owned)
            .collect(),
        Some(_) => return Err("words must be a list of words or phrases".into()),
    };
    let keep: Vec<f64> = match call.arg("keep") {
        None => Vec::new(),
        Some(Value::Array(list)) if list.iter().all(Value::is_number) => {
            list.iter().filter_map(Value::as_f64).collect()
        }
        Some(_) => return Err("keep must be a list of timeline seconds".into()),
    };
    let summary =
        subtitles::mute_house_words(&call.app, &call.project, from, to, neglect, &words, &keep)
            .await?;
    Ok(text(format!(
        "muted {:.2}–{:.2}s: {}",
        from as f64 / fps,
        to as f64 / fps,
        stable_stringify(&summary)
    )))
}

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/projects/{id}/repack-subtitles", post(repack_route))
        .route("/api/host/channels/{channel}/words", get(words_route))
}

/// A body field serde reads as `Option<f64>`.
fn optional_number(body: &Body, key: &str) -> ApiResult<Option<f64>> {
    match body.value(key)? {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => Ok(number.as_f64()),
        Some(other) => Err(bad_shape(format!(
            "{key}: invalid type: {}, expected f64",
            kind_of(&other)
        ))),
    }
}

/// Repack's subtitles and mutes for a span (all of it by default), as the agent's repack_subtitles tool.
async fn repack_route(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::optional(request).await?;
    let start = optional_number(&body, "start")?;
    let end = optional_number(&body, "end")?;
    let neglect = body.boolean("neglect")?.unwrap_or(false);
    let hold = optional_number(&body, "hold_ms")?;
    let overlap = body.boolean("overlap")?.unwrap_or(false);
    let project = live_or_404(&app, &id)?.project;
    let fps = project.fps();
    let options = Options {
        from: start.map_or(0, |at| frame_of(at, fps)),
        to: end.map_or(project.duration(), |at| frame_of(at, fps)),
        neglect,
        hold_ms: hold_ms(hold),
        overlap,
        faces: UnderFaces::when(overlap),
        burned_in: BurnedIn::LeaveOff,
    };
    let summary = subtitles::repack_subtitles(&app, &id, options)
        .await
        .map_err(bad)?;
    Ok(raw_json(StatusCode::OK, stable_stringify(&summary)))
}

/// The channel word list as `edit words` reads it: the house list, and this channel's extra-list settings.
async fn words_route(
    State(app): State<Arc<App>>,
    Path(channel): Path<String>,
) -> ApiResult<Response> {
    crate::channels::refresh(&app).await;
    let effective = crate::addons::of_channel(&channel, "edit")
        .into_iter()
        .find(|one| one.name == "muted-words");
    let on = effective.as_ref().is_some_and(|one| one.on);
    let setting = |key: &str| {
        effective
            .as_ref()
            .and_then(|one| one.settings.get(key).cloned())
    };
    let strings = |key: &str| -> Vec<String> {
        setting(key)
            .and_then(|value| value.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|one| one.as_str().map(str::to_owned))
            .collect()
    };
    let own = strings("words");
    let starred_own = strings("starred");
    let listed = subtitles::listed_terms();
    let built_in: Vec<String> = subtitles::HOUSE_TERMS
        .iter()
        .map(|one| (*one).to_owned())
        .collect();
    let mut muted_extras = listed.clone();
    muted_extras.extend(own.iter().cloned());
    let mut starred_extras = muted_extras.clone();
    starred_extras.extend(starred_own.iter().cloned());
    let with = |extras: &[String]| -> Vec<String> {
        let mut out = built_in.clone();
        if on {
            out.extend(extras.iter().cloned());
        }
        out
    };
    let answer = json!({
        "channel": channel,
        "on": on,
        "built_in": built_in,
        "list_additions": listed,
        "channel_additions": own,
        "starred_additions": starred_own,
        "muted": with(&muted_extras),
        "starred": with(&starred_extras),
    });
    Ok(raw_json(StatusCode::OK, stable_stringify(&answer)))
}

#[test]
fn position_lock_leaves_captions_and_drops_only_subtitle_position_keys() {
    let mut p = Project::new("subtitle-lock".into(), "bodycam".into(), Default::default());
    for (id, name, x, y) in [
        ("kept", "Subtitle · Officer", 0, 432),
        ("top", "Subtitle · Officer", 0, -331),
        ("side", "Subtitle · Kenya", 390, 432),
        ("cap", "Caption · Officer", 300, 200),
    ] {
        let mut text = json!({"id":id,"name":name,"track":"v1","type":"text","text":"Nader? Yeah,","start":0,"duration":30,
        "style":{"font":"Geist","weight":600,"size":40,"color":[1,1,1,1]},"transform":{"x":x,"y":y,"scale":1,"rotation":0},"opacity":1});
        if id == "side" {
            text["keyframes"] =
                json!({"x":[{"frame":0,"value":x}],"opacity":[{"frame":0,"value":1}]});
        }
        p.clips.push(serde_json::from_value(text).unwrap());
    }
    let run = subtitles::begin_run(&p.id);
    let before = p.clone();
    assert_eq!(lock_subtitles(&mut p, 0, 30), 2);
    assert_eq!(lock_subtitles(&mut p, 0, 30), 0);
    assert!(subtitles::check_inputs(&p.id, run, &before, &p).is_ok());
    let side = p.clips.iter().find(|clip| clip.id == "side").unwrap();
    assert!(!side.keyframes.contains_key("x"));
    assert!(side.keyframes.contains_key("opacity"));
    assert_eq!(p.clips.last(), before.clips.last());
    p.settings.fps = 60;
    assert!(subtitles::check_inputs(&p.id, run, &before, &p).is_err());
}
