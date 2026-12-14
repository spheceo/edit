//! A project's small asks on this machine, answered as the Bun server answers
//! them signed out (dev_projects.ts, reset.ts, first_prompt.ts, seen.ts,
//! later.ts, background.ts, edit_notes.ts):
//!
//!   POST /api/projects/{id}/promote|test|show|hide     {ok}: a test project's mark
//!   GET  /api/projects/{id}/reset                      {pending: {asked_ms} | null}
//!   POST /api/projects/{id}/reset                      {accept} → {answered}
//!   POST /api/projects/{id}/first-prompt               {text} → {ok}: sent once its import is done
//!   GET  /api/seen  POST /api/seen                     {on: false, seen: {}} / {ok: false}: the marks are the cloud's
//!   GET  /api/later POST /api/later                    {entries: []} / 409: Done is the team's, in the cloud
//!   GET  /api/projects/{id}/background                 {lines}
//!   POST /api/projects/{id}/background/{key}/stop      {lines, said}
//!   GET|POST /api/projects/{id}/notes, PUT|DELETE …/notes/{note}: notes need Edit's cloud

use std::sync::Arc;

use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use edit_core::Project;
use serde_json::{json, Value};

use crate::http::body::Body;
use crate::http::error::{bad, not_found, ApiError, ApiResult};
use crate::routes::blocking;
use crate::App;

/// What a note says signed out (edit_notes.ts `need`).
const NOTES_NEED_CLOUD: &str = "notes on an edit need Edit's cloud: sign in first";

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/projects/{id}/promote", post(promote))
        .route("/api/projects/{id}/test", post(mark_test))
        .route("/api/projects/{id}/show", post(show))
        .route("/api/projects/{id}/hide", post(hide))
        .route(
            "/api/projects/{id}/reset",
            get(reset_pending).post(reset_answer),
        )
        .route("/api/projects/{id}/first-prompt", post(first_prompt))
        .route("/api/seen", get(seen).post(mark_seen))
        .route("/api/later", get(later).post(mark_later))
        .route("/api/projects/{id}/background", get(background))
        .route(
            "/api/projects/{id}/background/{key}/stop",
            post(background_stop),
        )
        .route("/api/projects/{id}/notes", get(notes).post(add_note))
        .route("/api/projects/{id}/notes/{note}", put(notes).delete(notes))
}

/// A field as JSON, whatever its type (`None`: not there or unreadable).
fn field(body: &Body, name: &str) -> Option<Value> {
    serde_json::from_str(body.raw(name)?.get()).ok()
}

/// A body read leniently: what isn't a JSON object is an empty one.
async fn lenient(request: Request) -> Option<Body> {
    Body::read(request).await.ok()
}

fn lenient_field(body: Option<&Body>, name: &str) -> Option<Value> {
    body.and_then(|body| field(body, name))
}

/// Whether project `id` is here (blocking).
async fn here(app: &Arc<App>, id: &str) -> ApiResult<()> {
    let app = Arc::clone(app);
    let id = id.to_owned();
    if blocking(move || app.store.get(&id).is_some()).await? {
        Ok(())
    } else {
        Err(not_found("no such project"))
    }
}

/// A test project's mark changed (dev_projects.ts): `{ok}`, what stopped it a 409.
async fn marked(
    app: Arc<App>,
    id: String,
    origin: &'static str,
    change: fn(&mut Project),
    test_only: bool,
) -> ApiResult<Response> {
    blocking(move || {
        let live = app
            .store
            .get(&id)
            .ok_or_else(|| not_found("no such project"))?;
        if test_only && live.project.origin.as_deref() != Some("dev") {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "not a test project: it's on Home already",
            ));
        }
        app.store
            .update(&id, origin, |project| {
                change(project);
                Ok(())
            })
            .map_err(|error| ApiError::new(StatusCode::CONFLICT, error))?;
        Ok(Json(json!({ "ok": true })).into_response())
    })
    .await?
}

async fn promote(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    marked(
        app,
        id,
        "promote",
        |project| {
            project.origin = None;
            project.shown = false;
        },
        false,
    )
    .await
}

async fn mark_test(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    marked(
        app,
        id,
        "test",
        |project| {
            project.origin = Some("dev".to_owned());
            project.shown = false;
        },
        false,
    )
    .await
}

async fn show(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    marked(app, id, "show", |project| project.shown = true, true).await
}

async fn hide(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    marked(app, id, "hide", |project| project.shown = false, true).await
}

async fn reset_pending(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    let pending = app
        .platform
        .resets
        .pending(&id)
        .map(|asked_ms| json!({ "asked_ms": asked_ms }));
    Json(json!({ "pending": pending })).into_response()
}

async fn reset_answer(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = lenient(request).await;
    let Some(accept) = lenient_field(body.as_ref(), "accept").and_then(|accept| accept.as_bool())
    else {
        return Err(bad("accept: true or false"));
    };
    if !app.platform.resets.answer(&id, accept) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "nothing is asking to reset this project",
        ));
    }
    Ok(Json(json!({ "answered": true })).into_response())
}

async fn first_prompt(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    here(&app, &id).await?;
    let body = Body::read(request).await?;
    let text = field(&body, "text")
        .and_then(|text| text.as_str().map(|text| text.trim().to_owned()))
        .unwrap_or_default();
    if text.is_empty() {
        return Err(bad("say something"));
    }
    blocking(move || crate::local::give_first_prompt(app.store.home(), &id, &text))
        .await?
        .map_err(|error| crate::http::error::failed(error.to_string()))?;
    Ok(Json(json!({ "ok": true })).into_response())
}

/// `edit:`, `script:` or `idea:` and an id (seen.ts `KEY`).
fn seen_key(key: &str) -> bool {
    let Some((kind, id)) = key.split_once(':') else {
        return false;
    };
    matches!(kind, "edit" | "script" | "idea")
        && (1..=120).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

async fn seen() -> Response {
    Json(json!({ "on": false, "seen": {} })).into_response()
}

async fn mark_seen(request: Request) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let key = field(&body, "key").and_then(|key| key.as_str().map(str::to_owned));
    if !key.as_deref().is_some_and(seen_key) {
        return Err(bad("key is edit:, script: or idea: and an id."));
    }
    Ok(Json(json!({ "ok": false })).into_response())
}

async fn later() -> Response {
    Json(json!({ "entries": [] })).into_response()
}

async fn mark_later() -> ApiResult<Response> {
    Err(ApiError::new(
        StatusCode::CONFLICT,
        "Sign in to mark things done: Done is the team's, kept in the cloud.",
    ))
}

async fn background(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    here(&app, &id).await?;
    Ok(Json(json!({ "lines": app.platform.background.lines(&id) })).into_response())
}

async fn background_stop(
    State(app): State<Arc<App>>,
    Path((id, key)): Path<(String, String)>,
) -> ApiResult<Response> {
    here(&app, &id).await?;
    let said = app
        .platform
        .background
        .stop(&key, &id)
        .ok_or_else(|| not_found("nothing of that kind runs in the background"))?;
    Ok(Json(json!({ "lines": app.platform.background.lines(&id), "said": said })).into_response())
}

async fn notes() -> ApiResult<Response> {
    Err(bad(NOTES_NEED_CLOUD))
}

async fn add_note(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = lenient(request).await;
    here(&app, &id).await?;
    let frame = lenient_field(body.as_ref(), "frame")
        .and_then(|frame| frame.as_f64())
        .filter(|frame| frame.is_finite());
    if frame.is_none() {
        return Err(bad("frame (a number) is required"));
    }
    Err(bad(NOTES_NEED_CLOUD))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seen_keys_are_a_kind_and_an_id() {
        assert!(seen_key("edit:p1-2"));
        assert!(seen_key("idea:abc_D"));
        assert!(!seen_key("card:x"));
        assert!(!seen_key("edit:"));
        assert!(!seen_key("edit:a b"));
        assert!(!seen_key(&format!("edit:{}", "x".repeat(121))));
    }
}
