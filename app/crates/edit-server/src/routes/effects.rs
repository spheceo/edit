//! A project's coded effects (effects.ts `routes`), and the files their pages read.
//!
//!   GET  /api/projects/{id}/effects          {effects: [{name, changed, page, key, old}]}: the project's effects
//!                                            folder watched from then on (a change renders what's on the timeline)
//!   POST /api/projects/{id}/effects/render   {name?, force?} → {started, rendering, fresh, failed, fonts_missing?}:
//!                                            failed ones tried again; `force` draws them again whatever is made
//!   POST /api/projects/{id}/effects/cancel   {name?} → {cancelled}: none named is all of the project's
//!   GET  /api/effects/{key}/{id}/{name}/…    an effect's files, its runtime put into its page (effects/serve.rs);
//!                                            the one path a page with no origin may read (http/host.rs), and only
//!                                            with this start's key
//!   GET  /v1/3dtiles/…                       the map page's tiles, through the relay with this Edit's sign-in

use crate::fields::Fields as _;
use std::sync::Arc;

use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use serde_json::{json, Value};

use crate::effects::{self, render, watch};
use crate::http::error::{bad, failed, ApiResult};
use crate::routes::{blocking, live_or_404, raw_json};
use crate::App;

/// The most a render or cancel body is read to (a name and a flag).
const BODY_LIMIT: usize = 64 * 1024;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/projects/{id}/effects", get(list))
        .route("/api/projects/{id}/effects/render", post(start))
        .route("/api/projects/{id}/effects/cancel", post(cancel))
        .route("/api/effects/{*rest}", get(file).post(picture))
        .route("/v1/3dtiles/{*rest}", get(tiles))
}

/// `{name?, force?}` read as effects.ts does: a body that's empty or isn't JSON is none.
async fn asked(request: Request) -> (Option<String>, bool) {
    let Ok(bytes) = axum::body::to_bytes(request.into_body(), BODY_LIMIT).await else {
        return (None, false);
    };
    let Ok(body) = serde_json::from_slice::<Value>(&bytes) else {
        return (None, false);
    };
    let name = body
        .string("name")
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    (name, body.get("force") == Some(&Value::Bool(true)))
}

async fn list(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    crate::effects::versions::bring(&app, &id).await;
    let effects = blocking(move || -> ApiResult<Value> {
        live_or_404(&app, &id)?;
        watch::watch(&app, &id);
        Ok(json!({ "effects": app.effects.list(&app.store, &id) }))
    })
    .await??;
    Ok(raw_json(StatusCode::OK, effects.to_string()))
}

async fn start(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    {
        let (app, id) = (Arc::clone(&app), id.clone());
        blocking(move || live_or_404(&app, &id).map(|_| ())).await??;
    }
    let (name, force) = asked(request).await;
    let started = render::start_renders(
        &app,
        &id,
        name.as_deref(),
        render::Trigger::Manual { force },
    )
    .await
    .map_err(|error| match error {
        render::StartError::NotOnTimeline(why) => bad(why),
        render::StartError::Failed(why) => failed(why),
    })?;
    Ok(raw_json(StatusCode::OK, started.to_string()))
}

async fn cancel(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    {
        let (app, id) = (Arc::clone(&app), id.clone());
        blocking(move || live_or_404(&app, &id).map(|_| ())).await??;
    }
    let (name, _) = asked(request).await;
    let cancelled = app.effects.renders.cancel(&id, name.as_deref());
    Ok(raw_json(
        StatusCode::OK,
        json!({ "cancelled": cancelled }).to_string(),
    ))
}

/// The deepest an effect's file is asked for: three folders in its own, eight in the map's (effects.ts `PARTS`).
const DEEPEST: usize = 3 + 8;

async fn file(
    State(app): State<Arc<App>>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
) -> ApiResult<Response> {
    let rest = uri.path().strip_prefix("/api/effects/").unwrap_or("");
    let segments: Vec<String> = rest.split('/').map(effects::decode_segment).collect();
    // As Bun's router: `{key}/{id}/{name}` and one to `DEEPEST` parts after, none of them empty.
    if segments.len() < 4 || segments.len() > DEEPEST || segments.iter().any(String::is_empty) {
        return Err(crate::http::error::not_found("no such effect"));
    }
    effects::serve::file(
        &app,
        &method,
        &headers,
        uri.query().unwrap_or(""),
        &segments,
    )
    .await
}

/// A frame a render's own page hands back.
async fn picture(State(app): State<Arc<App>>, uri: Uri, request: Request) -> ApiResult<Response> {
    let rest = uri.path().strip_prefix("/api/effects/").unwrap_or("");
    let segments: Vec<String> = rest.split('/').map(effects::decode_segment).collect();
    effects::serve::picture(&app, &segments, request.into_body()).await
}

async fn tiles(State(app): State<Arc<App>>, headers: HeaderMap, uri: Uri) -> Response {
    let folder = crate::map_tiles::folder_of(&app.store.cache_dir());
    crate::map_tiles::forward_tiles(
        &app.relay,
        &headers,
        uri.path(),
        uri.query().unwrap_or(""),
        Some(folder),
    )
    .await
}
