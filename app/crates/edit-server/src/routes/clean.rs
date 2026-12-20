//! A project's footage cleaned of overlays (clean.ts's routes, used by `edit clean <project>`), in-process.
//!
//!   POST /api/projects/{id}/clean/start    {media?, only?, keep?, method?, …} → {key, ticket, options} | {key, ticket,
//!                                          queued: true} | {key, items: []}: the clean runs in the background
//!   POST /api/projects/{id}/clean/verify   {media?} → {items: [{sheet, windows, mediaId, cleanedMediaId, name}]}
//!   POST /api/projects/{id}/clean/preview  {…args, span: [start, end]} → {mediaId, name, file, sheet}
//!   GET  /api/projects/{id}/clean/status   the job row, with chunks {done, total} and eta_s when known
//!   POST /api/projects/{id}/clean/detect   {media?, force?} → {items}
//!   POST /api/projects/{id}/clean/remove   {…args} → {items}: the clean, held by the request (cancelled with it)

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use serde_json::{json, Map, Value};

use crate::clean::{self, Args, RunAsk};
use crate::http::body::{bad_shape, kind_of};
use crate::http::error::{bad, failed, not_found, ApiResult};
use crate::jobs::{chunk_progress, key_of};
use crate::routes::media::json_bytes;
use crate::routes::{blocking, raw_json};
use crate::App;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/projects/{id}/clean/start", post(start))
        .route("/api/projects/{id}/clean/verify", post(verify))
        .route("/api/projects/{id}/clean/preview", post(preview))
        .route("/api/projects/{id}/clean/watermark", post(watermark))
        .route("/api/projects/{id}/clean/status", get(status))
        .route("/api/projects/{id}/clean/detect", post(detect))
        .route("/api/projects/{id}/clean/remove", post(remove))
}

fn answer(value: &Value) -> Response {
    raw_json(StatusCode::OK, value.to_string())
}

/// A JSON body as an object (`readJson`, then the shape every clean route reads).
async fn args_of(request: Request) -> ApiResult<Args> {
    let bytes = json_bytes(request).await?;
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(other) => Err(bad_shape(format!(
            "invalid type: {}, expected a struct",
            kind_of(&other)
        ))),
        Err(error) => Err(bad(error.to_string())),
    }
}

fn project_exists(app: &App, id: &str) -> ApiResult<()> {
    app.store
        .get(id)
        .map(|_| ())
        .ok_or_else(|| not_found("no such project"))
}

async fn start(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    {
        let (app, id) = (Arc::clone(&app), id.clone());
        blocking(move || project_exists(&app, &id)).await??;
    }
    let args = args_of(request).await?;
    let started = blocking(move || clean::start(&app, &id, args)).await?;
    Ok(answer(&started.map_err(failed)?))
}

async fn verify(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let args = args_of(request).await?;
    let media = args.get("media").and_then(Value::as_str).map(str::to_owned);
    let items = blocking(move || clean::verify_project_media(&app, &id, media.as_deref()))
        .await?
        .map_err(bad)?;
    Ok(answer(&json!({ "items": items })))
}

async fn preview(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let mut args = args_of(request).await?;
    let span = args.remove("span");
    let span = span
        .as_ref()
        .and_then(Value::as_array)
        .and_then(|span| Some([span.first()?.as_f64()?, span.get(1)?.as_f64()?]))
        .ok_or_else(|| bad("span must be [start, end] in seconds"))?;
    let previewed = blocking(move || clean::preview_project_clean(&app, &id, &args, span))
        .await?
        .map_err(bad)?;
    Ok(answer(&previewed))
}

async fn status(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let job = app
        .jobs
        .get(&key_of("clean", &id, ""))
        .ok_or_else(|| not_found("clean job no longer available"))?;
    let now = chunk_progress(&job, crate::files::now_ms());
    let mut row = serde_json::to_value(&job).map_err(|error| failed(error.to_string()))?;
    if let (Some(now), Value::Object(row)) = (now, &mut row) {
        if let Some((done, total)) = now.chunks {
            row.insert("chunks".to_owned(), json!({"done": done, "total": total}));
        }
        if let Some(eta) = now.eta_s {
            row.insert("eta_s".to_owned(), json!(eta));
        }
    }
    Ok(answer(&row))
}

async fn watermark(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let args = args_of(request).await?;
    let media = args
        .get("media")
        .and_then(Value::as_str)
        .ok_or_else(|| bad("name one footage item with --media"))?;
    let span = serde_json::from_value(args.get("span").cloned().unwrap_or_default())
        .map_err(|_| bad("span must be [start, end] in seconds"))?;
    let flag = Arc::new(AtomicBool::new(false));
    let _held = CancelOnDrop(Some(flag.clone()));
    let with_astra = args.get("astra").and_then(Value::as_bool).unwrap_or(false);
    let made = clean::watermark::preview(app, id, media.to_owned(), span, with_astra, flag)
        .await
        .map_err(bad)?;
    Ok(answer(&made))
}

async fn detect(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    {
        let (app, id) = (Arc::clone(&app), id.clone());
        blocking(move || project_exists(&app, &id)).await??;
    }
    // Any body at all: one that isn't an object reads as none.
    let body: Map<String, Value> = args_of(request).await.unwrap_or_default();
    let media = body.get("media").and_then(Value::as_str).map(str::to_owned);
    let force = body.get("force").and_then(Value::as_bool) == Some(true);
    let items = blocking(move || clean::detect_project_media(&app, &id, media.as_deref(), force))
        .await?
        .map_err(bad)?;
    Ok(answer(&json!({ "items": items })))
}

/// Cancels a run when the request holding it goes away (the caller hung up), as a fetch's abort signal does.
struct CancelOnDrop(Option<Arc<AtomicBool>>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(flag) = self.0.take() {
            flag.store(true, Ordering::Release);
        }
    }
}

async fn remove(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    {
        let (app, id) = (Arc::clone(&app), id.clone());
        blocking(move || project_exists(&app, &id)).await??;
    }
    let args = args_of(request).await?;
    let flag = Arc::new(AtomicBool::new(false));
    let mut held = CancelOnDrop(Some(Arc::clone(&flag)));
    let asked = RunAsk {
        flag: Some(flag),
        ..RunAsk::default()
    };
    let items = blocking(move || clean::clean_project_media(&app, &id, &args, asked)).await?;
    // Answered: the run is over, so letting go of it cancels nothing.
    held.0 = None;
    Ok(answer(&json!({ "items": items.map_err(bad)? })))
}
