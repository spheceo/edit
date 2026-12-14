//! The team's own notes on an edit, left in Edit at the playhead (edit_notes.ts). Each is pinned to the frame it was
//! written at, the clip under the playhead then (the topmost footage) and how far into its footage, with the box drawn
//! on the picture if there is one, so it still finds its moment after the edit moves. Kept in the cloud
//! (`edit:*Note*`, through the relay, which stamps who left it), never on the review.
//!
//!   GET    /api/projects/{id}/notes         the notes, each with `now`/`nowEnd`: where it is on the timeline now
//!   POST   /api/projects/{id}/notes         {text, frame, end_frame?, box?}; without end_frame, the In–Out span when
//!                                           the frame is in it
//!   PUT    /api/projects/{id}/notes/{note}  {text}
//!   DELETE /api/projects/{id}/notes/{note}  {removed: true}
//!
//! A note is one-shot: nothing keeps it to send later. While Edit's cloud moves it's refused with "try again in a
//! minute" (503). Signed out, every route says notes need the cloud (400). Sending notes to the agent and settling
//! them (`take`, `done`, `left`, `reopen`) are the agent's (Slice 6).

use std::sync::Arc;

use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Json, Router};
use edit_core::{Clip, ClipContent, Project};
use serde_json::{json, Map, Value};

use crate::cloud::ConvexFailure;
use crate::http::body::Body;
use crate::http::error::{bad, not_found, ApiError, ApiResult};
use crate::routes::blocking;
use crate::App;

/// What a note says signed out.
pub const NOTES_NEED_CLOUD: &str = "notes on an edit need Edit's cloud: sign in first";
/// What a note (or its change) says while the cloud moves: it wasn't kept, so it's said again by the person.
pub const ONE_SHOT_PAUSED: &str = "Edit's cloud is updating: try again in a minute.";

/// The footage under `frame` that's on top (the highest video track's), or `None`.
pub fn footage_at(project: &Project, frame: i64) -> Option<&Clip> {
    let order = |track: &str| {
        project
            .tracks
            .iter()
            .position(|one| one.id == track)
            .unwrap_or(0)
    };
    let hidden = |track: &str| {
        project
            .tracks
            .iter()
            .any(|one| one.id == track && one.hidden)
    };
    project
        .clips
        .iter()
        .filter(|clip| matches!(clip.content, ClipContent::Video { .. }))
        .filter(|clip| !hidden(&clip.track) && clip.contains(frame))
        .fold(None, |top: Option<&Clip>, clip| match top {
            Some(top) if order(&clip.track) <= order(&top.track) => Some(top),
            _ => Some(clip),
        })
}

/// Where a note at `frame` is pinned: the clip there, its footage's name and how far into it (ms).
pub fn pin_at(project: &Project, frame: i64) -> Map<String, Value> {
    let mut pin = Map::new();
    let Some(clip) = footage_at(project, frame) else {
        return pin;
    };
    let ClipContent::Video {
        media,
        source_in,
        speed,
        ..
    } = &clip.content
    else {
        return pin;
    };
    let seconds = source_in + ((frame - clip.start) as f64 / project.fps()) * speed;
    pin.insert("clipId".to_owned(), json!(clip.id));
    pin.insert(
        "source".to_owned(),
        json!(project
            .media(media)
            .map_or(media.as_str(), |one| one.name.as_str())),
    );
    pin.insert(
        "sourceMs".to_owned(),
        json!((seconds * 1000.0).round().max(0.0) as i64),
    );
    pin
}

/// A note's frame on the timeline now: its clip's, while that clip still shows that moment of its footage; else the
/// frame it was written at.
pub fn frame_now(
    project: &Project,
    frame: i64,
    clip_id: Option<&str>,
    source_ms: Option<f64>,
) -> i64 {
    let (Some(clip_id), Some(source_ms)) = (clip_id, source_ms) else {
        return frame;
    };
    let Some(clip) = project.clips.iter().find(|one| one.id == clip_id) else {
        return frame;
    };
    let ClipContent::Video {
        source_in, speed, ..
    } = &clip.content
    else {
        return frame;
    };
    let at =
        clip.start + (((source_ms / 1000.0 - source_in) / speed) * project.fps()).round() as i64;
    if clip.contains(at) {
        at
    } else {
        frame
    }
}

/// The note with where it is on the timeline now (`now`, `nowEnd`).
fn placed(project: Option<&Project>, note: Value) -> Value {
    let Value::Object(mut note) = note else {
        return note;
    };
    let frame = note.get("frame").and_then(Value::as_f64).unwrap_or(0.0) as i64;
    let end = note
        .get("endFrame")
        .and_then(Value::as_f64)
        .map(|end| end as i64);
    let now = project.map_or(frame, |project| {
        frame_now(
            project,
            frame,
            note.get("clipId").and_then(Value::as_str),
            note.get("sourceMs").and_then(Value::as_f64),
        )
    });
    note.insert("now".to_owned(), json!(now));
    note.insert(
        "nowEnd".to_owned(),
        end.map_or(Value::Null, |end| json!(now + (end - frame))),
    );
    Value::Object(note)
}

/// Why a note's call failed, as the route says it.
fn refused(failure: &ConvexFailure) -> ApiError {
    if failure.paused {
        ApiError::new(StatusCode::SERVICE_UNAVAILABLE, ONE_SHOT_PAUSED)
    } else {
        bad(failure.message())
    }
}

fn need(app: &App) -> ApiResult<()> {
    if app.cloud.enabled() {
        Ok(())
    } else {
        Err(bad(NOTES_NEED_CLOUD))
    }
}

async fn project_of(app: &Arc<App>, id: &str) -> ApiResult<Option<Arc<Project>>> {
    let (app, id) = (Arc::clone(app), id.to_owned());
    blocking(move || app.store.get(&id).map(|live| live.project)).await
}

fn changed(app: &App, project: &str) {
    app.store
        .events
        .emit_value(&json!({ "type": "notes", "id": project }));
}

/// The project's notes, each placed on the timeline now.
pub async fn list(app: &Arc<App>, project: &str) -> ApiResult<Vec<Value>> {
    need(app)?;
    let rows = app
        .cloud
        .query("edit:listNotes", &json!({ "projectId": project }))
        .await
        .map_err(|failure| refused(&failure))?;
    let live = project_of(app, project).await?;
    Ok(rows
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|note| placed(live.as_deref(), note))
        .collect())
}

/// What a new note says.
pub struct Given {
    pub text: String,
    pub frame: f64,
    pub end_frame: Option<f64>,
    pub box_: Option<Value>,
}

/// Leaves a note at `frame` (and to `end_frame`), pinned to the footage there.
pub async fn add(app: &Arc<App>, project: &str, given: Given) -> ApiResult<Value> {
    need(app)?;
    let live = project_of(app, project)
        .await?
        .ok_or_else(|| bad("no such project"))?;
    let text = given.text.trim();
    if text.is_empty() {
        return Err(bad("a note needs words"));
    }
    let frame = given.frame.round().max(0.0) as i64;
    let mut args = Map::new();
    args.insert("projectId".to_owned(), json!(project));
    args.insert("text".to_owned(), json!(text));
    args.insert("frame".to_owned(), json!(frame));
    if let Some(end) = given.end_frame.map(|end| end.round() as i64) {
        if end > frame {
            args.insert("endFrame".to_owned(), json!(end));
        }
    }
    args.insert("fps".to_owned(), json!(live.fps()));
    args.extend(pin_at(&live, frame));
    if let Some(box_) = given.box_ {
        args.insert("box".to_owned(), box_);
    }
    let row = app
        .cloud
        .mutation("edit:addNote", &Value::Object(args))
        .await
        .map_err(|failure| refused(&failure))?;
    changed(app, project);
    Ok(placed(Some(&live), row))
}

pub async fn edit(app: &Arc<App>, project: &str, id: &str, text: &str) -> ApiResult<Value> {
    need(app)?;
    let row = app
        .cloud
        .mutation(
            "edit:editNote",
            &json!({ "projectId": project, "id": id, "text": text }),
        )
        .await
        .map_err(|failure| refused(&failure))?;
    changed(app, project);
    let live = project_of(app, project).await?;
    Ok(placed(live.as_deref(), row))
}

pub async fn remove(app: &Arc<App>, project: &str, id: &str) -> ApiResult<()> {
    need(app)?;
    app.cloud
        .mutation(
            "edit:removeNote",
            &json!({ "projectId": project, "id": id }),
        )
        .await
        .map_err(|failure| refused(&failure))?;
    changed(app, project);
    Ok(())
}

// ── Routes ──

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/projects/{id}/notes", get(listed).post(added))
        .route(
            "/api/projects/{id}/notes/{note}",
            put(edited).delete(removed),
        )
}

/// A body read leniently: what isn't a JSON object is an empty one.
async fn lenient(request: Request) -> Option<Body> {
    Body::read(request).await.ok()
}

fn field(body: Option<&Body>, name: &str) -> Option<Value> {
    body.and_then(|body| serde_json::from_str(body.raw(name)?.get()).ok())
}

fn number(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite())
}

fn as_box(value: Option<Value>) -> Option<Value> {
    let value = value?;
    let part = |name: &str| number(value.get(name));
    Some(json!({ "x": part("x")?, "y": part("y")?, "w": part("w")?, "h": part("h")? }))
}

async fn listed(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    Ok(Json(list(&app, &id).await?).into_response())
}

async fn added(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = lenient(request).await;
    let live = project_of(&app, &id)
        .await?
        .ok_or_else(|| not_found("no such project"))?;
    let Some(frame) = number(field(body.as_ref(), "frame").as_ref()) else {
        return Err(bad("frame (a number) is required"));
    };
    let given_end = field(body.as_ref(), "end_frame");
    let mut end_frame = number(given_end.as_ref());
    let span = live.in_out();
    if let (None, None, Some((start, end))) = (&given_end, end_frame, span) {
        if frame >= start as f64 && frame < end as f64 {
            end_frame = Some(end as f64);
        }
    }
    let frame = match span {
        Some((start, end)) if end_frame == Some(end as f64) => start as f64,
        _ => frame,
    };
    let text = field(body.as_ref(), "text")
        .and_then(|text| text.as_str().map(str::to_owned))
        .unwrap_or_default();
    let note = add(
        &app,
        &id,
        Given {
            text,
            frame,
            end_frame,
            box_: as_box(field(body.as_ref(), "box")),
        },
    )
    .await?;
    Ok(Json(note).into_response())
}

async fn edited(
    State(app): State<Arc<App>>,
    Path((id, note)): Path<(String, String)>,
    request: Request,
) -> ApiResult<Response> {
    let body = lenient(request).await;
    let text = field(body.as_ref(), "text")
        .and_then(|text| text.as_str().map(str::to_owned))
        .unwrap_or_default();
    Ok(Json(edit(&app, &id, &note, &text).await?).into_response())
}

async fn removed(
    State(app): State<Arc<App>>,
    Path((id, note)): Path<(String, String)>,
) -> ApiResult<Response> {
    remove(&app, &id, &note).await?;
    Ok(Json(json!({ "removed": true })).into_response())
}
