//! Reviews, shares, the export's cloud copy, Drive and self-update (reviews.ts `routes`, routes.ts, media_tools.ts):
//!
//!   GET    /api/projects/{id}/review          the review for the UI (reviews.rs `view`)
//!   POST   /api/projects/{id}/share           {options?, watermark?, languages?, into?}: export the whole edit, share it
//!   POST   /api/projects/{id}/share/cancel    {cancelled}
//!   POST   /api/projects/{id}/review/share    {path?}: share an export already made
//!   POST   /api/projects/{id}/review/pull     the reviewer's own file, downloaded
//!   POST   /api/projects/{id}/review/approve  {version, deleted}
//!   DELETE /api/projects/{id}/review          the review link deleted for good
//!   POST   /api/projects/{id}/exports/fetch   an export only the cloud still holds, brought back
//!   GET    /api/projects/{id}/exports/cloud?path=|name=   {url, bytes}: its cloud copy, signed
//!   GET    /api/projects/{id}/drive           {drive}: its Drive link, checked still there
//!   POST   /api/projects/{id}/drive           {path}: an export uploaded to Drive again
//!   POST   /api/projects/{id}/exports/drive   {path, folder, replace?}: an export to a Drive folder
//!   POST   /api/projects/{id}/import-drive    {url, place?, origin?}: footage from a Drive link
//!   GET    /api/update · POST /api/update · PUT /api/update/channel   self-update (update.rs)
//!
//! A share answers at once when it's refused (no cloud, one going) or done within its first moments (300 ms for the
//! Share button, 1.5 s for an export already made); else `{started: true}` and it runs on, its job saying how.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, RawQuery, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde_json::{json, Map, Value};
use tokio::task::JoinHandle;

use crate::http::body::Body;
use crate::http::error::{bad, bad_query, not_found, ApiError, ApiResult};
use crate::http::host::query_param;
use crate::reviews::{self, Published};
use crate::App;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route(
            "/api/projects/{id}/review",
            get(review).delete(remove_review),
        )
        .route("/api/projects/{id}/share", post(share))
        .route("/api/projects/{id}/share/cancel", post(cancel))
        .route("/api/projects/{id}/review/share", post(review_share))
        .route("/api/projects/{id}/review/pull", post(review_pull))
        .route("/api/projects/{id}/review/approve", post(approve))
        .route("/api/projects/{id}/exports/fetch", post(fetch_export))
        .route("/api/projects/{id}/exports/cloud", get(export_in_cloud))
        .route(
            "/api/projects/{id}/drive",
            get(drive_link).post(drive_again),
        )
        .route("/api/projects/{id}/exports/drive", post(export_to_drive))
        .route("/api/projects/{id}/import-drive", post(import_drive))
        .route("/api/update", get(update_status).post(update_install))
        .route("/api/update/channel", put(update_channel))
}

fn here(app: &App, id: &str) -> ApiResult<()> {
    if app.store.get(id).is_some() {
        Ok(())
    } else {
        Err(not_found("no such project"))
    }
}

async fn review(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    Json(reviews::view(&app, &id).await).into_response()
}

/// A share's first moments: done or refused within `wait` is answered as such; else it runs on.
async fn first(
    started: JoinHandle<Result<Published, String>>,
    wait: Duration,
) -> ApiResult<Response> {
    let mut started = started;
    match tokio::time::timeout(wait, &mut started).await {
        Err(_) => Ok(Json(json!({ "started": true })).into_response()),
        Ok(Ok(Ok(done))) => Ok(Json(done.json()).into_response()),
        Ok(Ok(Err(error))) => Err(bad(error)),
        Ok(Err(error)) => Err(bad(error.to_string())),
    }
}

async fn share(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    // A body that won't read is as none (Home's Share sends none).
    let given = Body::optional(request).await.ok();
    here(&app, &id)?;
    let value = |name: &str| {
        given
            .as_ref()
            .and_then(|body| body.value(name).ok().flatten())
    };
    let options = match value("options") {
        Some(Value::Object(options)) => options,
        _ => reviews::next_share_options(&app, &id),
    };
    // Comments decide: no comment on the latest version, this replaces it; any comment, the next version.
    let (_, replace) = reviews::next_share(&app, &id);
    let watermark = match value("watermark") {
        Some(Value::String(mark)) if !mark.is_empty() => Some(Some(mark)),
        Some(Value::Null) => Some(None),
        _ => None,
    };
    if let Some(asked) = value("languages") {
        let codes: Vec<&str> = asked
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let listed = asked.as_array().map_or(0, Vec::len);
        let mut unique = codes.clone();
        unique.dedup();
        if codes.is_empty()
            || codes.len() != listed
            || unique.len() != codes.len()
            || codes
                .iter()
                .any(|code| *code != reviews::ORIGINAL && !crate::in_language::known(code))
        {
            return Err(bad(
                "languages: a list of the languages to share in, each once (en, es, de…)",
            ));
        }
        if codes.iter().any(|code| *code != reviews::ORIGINAL) {
            return Err(ApiError::new(
                StatusCode::NOT_IMPLEMENTED,
                "sharing in other languages is done by the Bun server until Slice 6",
            ));
        }
    }
    if let Some(Value::String(into)) =
        value("into").filter(|into| into.as_str().is_some_and(|text| !text.trim().is_empty()))
    {
        let source = reviews::review_target(&app, &into).await.map_err(bad)?;
        if source != id {
            return Err(ApiError::new(
                StatusCode::NOT_IMPLEMENTED,
                "sharing into another project's review is done by the Bun server until Slice 6",
            ));
        }
    }
    let started = reviews::export_and_share(&app, &id, options, replace, watermark)
        .await
        .map_err(bad)?;
    first(started, Duration::from_millis(300)).await
}

async fn cancel(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    here(&app, &id)?;
    Ok(Json(json!({ "cancelled": reviews::cancel_share(&app, &id) })).into_response())
}

async fn review_share(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let given = Body::optional(request).await.ok();
    let path = given
        .as_ref()
        .and_then(|body| body.value("path").ok().flatten())
        .and_then(|path| path.as_str().map(str::to_owned));
    let (_, replace) = reviews::next_share(&app, &id);
    let started = reviews::share(&app, &id, path.as_deref(), replace).map_err(bad)?;
    first(started, Duration::from_millis(1500)).await
}

async fn review_pull(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let pulled = reviews::pull_review_file(&app, &id).await.map_err(bad)?;
    Ok(Json(pulled).into_response())
}

async fn approve(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let approved = reviews::approve(&app, &id).await.map_err(bad)?;
    Ok(Json(approved).into_response())
}

async fn remove_review(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    here(&app, &id)?;
    let removed = reviews::remove_link(&app, &id).await.map_err(bad)?;
    Ok(Json(removed).into_response())
}

async fn fetch_export(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let fetched = reviews::fetch_export(&app, &id).await.map_err(bad)?;
    Ok(Json(fetched).into_response())
}

/// An export's cloud copy, by its path (the key its record names) or its file name (where an export of that name
/// goes): a signed link and its bytes, 404 while it isn't up.
async fn export_in_cloud(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> ApiResult<Response> {
    let query = query.unwrap_or_default();
    let path = query_param(&query, "path");
    let record = path.as_deref().and_then(|path| {
        app.exports
            .list(app.store.home(), &id)
            .into_iter()
            .map(|(record, _)| record)
            .find(|record| record.path == path)
    });
    let given = match &path {
        Some(path) => path.clone(),
        None => query_param(&query, "name").ok_or_else(|| bad_query("missing field `name`"))?,
    };
    let name = std::path::Path::new(&given)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if name.is_empty() {
        return Err(bad("name: the export's file name, or path: its path"));
    }
    let key = record
        .and_then(|record| record.cloud_key)
        .unwrap_or_else(|| format!("edit/exports/{id}/{name}"));
    let Some(there) = app.cloud.head(&key).await.ok().flatten() else {
        return Err(not_found(format!("{name} isn't in the cloud yet")));
    };
    let url = app
        .cloud
        .presign(&key, crate::cloud::Verb::Get, None, false)
        .await
        .map_err(|error| bad(error.to_string()))?;
    Ok(Json(json!({ "url": url, "bytes": there.size })).into_response())
}

// ── Drive ──

async fn drive_link(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let file = crate::drive::checked(&app, &id).await.map_err(not_found)?;
    Ok(Json(json!({ "drive": file })).into_response())
}

async fn drive_again(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let path = body.required_string("path")?;
    let Some(live) = app.store.get(&id) else {
        return Err(not_found("no such project"));
    };
    if !app.exports.exported(app.store.home(), &path) {
        return Err(not_found("not an export from this session"));
    }
    crate::drive::start(&app, &live.project, &path);
    Ok(Json(json!({ "ok": true })).into_response())
}

async fn export_to_drive(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let path = body.required_string("path")?;
    let folder = body.required_string("folder")?;
    let replace = body.boolean("replace")? == Some(true);
    let listed = app
        .exports
        .list(app.store.home(), &id)
        .into_iter()
        .any(|(record, missing)| record.path == path && !missing);
    if !listed || !std::path::Path::new(&path).is_file() {
        return Err(bad(
            "that isn't one of this project's exports on this computer",
        ));
    }
    let Some(into) = crate::drive::folder_id(&folder) else {
        return Err(bad("the Drive folder as its link or id"));
    };
    let Some(live) = app.store.get(&id) else {
        return Err(not_found("no such project"));
    };
    let ext = std::path::Path::new(&path).extension().map_or_else(
        || "mp4".to_owned(),
        |ext| ext.to_string_lossy().into_owned(),
    );
    let name = crate::drive::upload_name(&live.project.name, &ext);
    let replacing = if replace {
        crate::drive::replace_id(app.store.home(), &id, &into, &name)
    } else {
        None
    };
    let uploaded = crate::drive::upload(
        &app,
        std::path::Path::new(&path),
        &name,
        &into,
        replacing,
        None,
        None,
    )
    .await
    .map_err(bad)?;
    crate::drive::note_uploaded(app.store.home(), &id, &into, &name, &uploaded.file_id);
    Ok(Json(json!(uploaded)).into_response())
}

async fn import_drive(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let url = body.required_string("url")?;
    let place = body.boolean("place")?.unwrap_or(true);
    let origin = body.string("origin")?.unwrap_or_default();
    here(&app, &id)?;
    let imported = crate::drive_import::import(&app, &id, &url, place, &origin)
        .await
        .map_err(bad)?;
    let project = app.store.get(&id).map(|live| live.json.clone());
    let mut out = Map::new();
    out.insert("rev".to_owned(), json!(imported.rev));
    out.insert("added".to_owned(), json!(imported.added));
    out.insert("errors".to_owned(), json!(imported.errors));
    out.insert(
        "project".to_owned(),
        project
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .unwrap_or(Value::Null),
    );
    Ok(Json(Value::Object(out)).into_response())
}

// ── Self-update ──

async fn update_status(State(app): State<Arc<App>>) -> Response {
    Json(crate::update::status(&app).await).into_response()
}

/// Installs the newest release. Edit starts again on it once no agent turn or script build runs (#195), or at once
/// with `?now=1` (or `{now: true}`).
async fn update_install(
    State(app): State<Arc<App>>,
    RawQuery(query): RawQuery,
    request: Request,
) -> ApiResult<Response> {
    let asked = query
        .as_deref()
        .and_then(|query| crate::http::host::query_param(query, "now"))
        .is_some_and(|now| now == "1" || now == "true");
    let bytes = axum::body::to_bytes(request.into_body(), crate::http::body::BODY_LIMIT)
        .await
        .unwrap_or_default();
    let said = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|body| body.get("now").and_then(Value::as_bool))
        .unwrap_or(false);
    let restart = if asked || said {
        crate::update::at_once()
    } else {
        None
    };
    let installed = crate::update::install(&app, restart).await.map_err(bad)?;
    Ok(Json(installed).into_response())
}

async fn update_channel(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let channel = body.string("channel")?.unwrap_or_default();
    let set = crate::update::set_channel(&app, &channel)
        .await
        .map_err(bad)?;
    Ok(Json(set).into_response())
}
