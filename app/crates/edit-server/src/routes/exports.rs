//! Exports' routes (routes.ts, local_files.ts, exports_view.ts, ranges.ts): starting, following, retrying and cancelling
//! an export (exports.rs), the files it made, the exports folder, Home's Exports view, Settings → Storage's exports,
//! batches of marked stretches (ranges.rs), and frames drawn into a folder.
//!
//!   POST   /api/projects/{id}/export            {path?, options?, drive?, keepLocal?, watermark?, language?} → {path}
//!   GET    /api/projects/{id}/export            {export: {state, progress, path, error?, waiting?, phase?, steps?} | null}
//!   POST   /api/projects/{id}/export/cancel     {cancelled}
//!   POST   /api/projects/{id}/export/retry      {path}; 400 "nothing to retry"
//!   GET    /api/projects/{id}/exports           [record + missing, on_disk, place, file_url, version, upload, revision, stale]
//!   GET    /api/projects/{id}/exports/file      ?path= its file, inline, with byte ranges
//!   POST   /api/projects/{id}/exports/delete    {path} → the list as GET …/exports
//!   GET|POST|DELETE /api/projects/{id}/export-ranges   the batch | {mode: each|joined, options?, watermark?} | {cancelled}
//!   POST   /api/projects/{id}/frames            {frames: [1..48], dir, prefix?} → {files}: `<dir>/<prefix>f000123.png`
//!   GET    /api/exports/activity                the Exports queue, going ones first, each with its steps
//!   GET    /api/exports/folder                  {path, shown, chosen, suggested, suggestedShown, home}
//!   POST   /api/exports/folder                  {path} → the same
//!   GET    /api/exports/file                    ?path= a finished export, as a download
//!   GET    /api/exports/list                    {viewed_ms, exports}: every export here whose file is, newest first
//!   POST   /api/exports/viewed                  {viewed_ms}
//!   POST   /api/exports/copy                    {path, folder} → {path}
//!   GET    /api/storage/exports                 {exports, free}
//!   POST   /api/storage/exports/delete          {paths} → {files, bytes, refused}
//!
//! Only listed exports may redirect to their own signed cloud copy.

use std::collections::HashSet;
use std::path::{Path as FilePath, PathBuf};
use std::sync::Arc;

use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{header, HeaderValue, Method};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Serialize;
use serde_json::{json, Value};

use crate::export_capacity::THIS_MACHINE;
use crate::exports::{self, Extra};
use crate::files::{expand_home, is_file, now_ms, write_atomic};
use crate::http::body::{bad_shape, kind_of, Body};
use crate::http::error::{bad, bad_query, not_found, ApiError, ApiResult};
use crate::http::host::query_param;
use crate::ranges::{self, Mode};
use crate::routes::{blocking, live_or_404};
use crate::App;

/// The most frames `frames` draws in one call: a few seconds' work, a few hundred MB at most.
const FRAMES_AT_ONCE: usize = 48;
/// An export-like file in Edit's export folders.
const EXPORTED: [&str; 9] = [
    "mp4", "mov", "m4v", "mp3", "wav", "m4a", "aac", "gif", "png",
];
/// When Home's Exports view was last opened, beside the exports.
const VIEWED: &str = "exports-viewed.json";

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route(
            "/api/projects/{id}/export",
            post(start_export).get(export_now),
        )
        .route("/api/projects/{id}/export/cancel", post(cancel_export))
        .route("/api/projects/{id}/export/retry", post(retry_export))
        .route("/api/projects/{id}/exports", get(project_exports))
        .route("/api/projects/{id}/exports/file", get(project_export_file))
        .route(
            "/api/projects/{id}/exports/delete",
            post(delete_project_export),
        )
        .route(
            "/api/projects/{id}/export-ranges",
            get(latest_batch).post(export_ranges).delete(cancel_ranges),
        )
        .route("/api/projects/{id}/frames", post(frames_to_folder))
        .route("/api/exports/activity", get(activity))
        .route(
            "/api/exports/folder",
            get(export_folder).post(set_export_folder),
        )
        .route("/api/exports/file", get(exported_file))
        .route("/api/exports/list", get(exports_list))
        .route("/api/exports/viewed", post(exports_viewed))
        .route("/api/exports/copy", post(copy_export))
        .route("/api/storage/exports", get(stored))
        .route("/api/storage/exports/delete", post(delete_stored))
}

/// A folder a path given is in reached first (a drive, Desktop: macOS may ask), as folder_access.rs does a route's.
async fn reach(app: &App, paths: &[&str]) -> ApiResult<()> {
    for path in paths {
        crate::drives::require(FilePath::new(path))
            .await
            .map_err(bad)?;
    }
    let access = Arc::clone(&app.platform.access);
    let roots: Vec<String> = paths
        .iter()
        .filter_map(|path| access.root_of(path))
        .collect();
    if roots.is_empty() {
        return Ok(());
    }
    access.capped(roots).await.map_err(|response| {
        ApiError::new(
            response.status(),
            "that folder isn't reachable now: allow Edit to use it, then try again",
        )
    })
}

/// The options asked, over the engine's defaults; a shape refused as serde refuses it.
fn options_from(body: &Body) -> ApiResult<edit_engine::export::ExportOptions> {
    let asked = body.value("options")?;
    if let Some(asked) = asked.as_ref().filter(|asked| !asked.is_object()) {
        return Err(bad_shape(format!(
            "options: invalid type: {}, expected struct ExportOptions",
            kind_of(asked)
        )));
    }
    exports::options_of(asked.as_ref()).map_err(|error| bad_shape(format!("options: {error}")))
}

/// The watermark an export carries, resolved to its picture here: a channel's project its channel's own logo.
async fn mark_of(
    app: &App,
    project: &edit_core::Project,
    picked: Option<&str>,
) -> ApiResult<(Option<String>, Option<exports::Mark>)> {
    let Some(mark) = exports::watermark_for(app, project, picked).await else {
        return Ok((None, None));
    };
    let resolved = exports::resolve_mark(app, &mark).await.map_err(bad)?;
    Ok((Some(mark), Some(resolved)))
}

async fn start_export(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::optional(request).await?;
    let path = body.string("path")?;
    let drive = body.boolean("drive")?;
    let keep_local = body.boolean("keepLocal")? == Some(true);
    let watermark = body.string("watermark")?.filter(|mark| !mark.is_empty());
    let language = body.string("language")?.filter(|code| !code.is_empty());
    if let Some(code) = &language {
        if !crate::in_language::known(code) {
            return Err(bad(format!("Edit doesn't make edits in \"{code}\"")));
        }
    }
    let options = options_from(&body)?;
    let live = {
        let app = Arc::clone(&app);
        let id = id.clone();
        blocking(move || live_or_404(&app, &id)).await??
    };
    let own = match path.filter(|path| !path.trim().is_empty()) {
        Some(path) => expand_home(&path),
        None => exports::default_export_path(app.store.home(), &live.project),
    };
    let output = PathBuf::from(crate::in_language::path_in(
        &own.to_string_lossy(),
        language.as_deref(),
    ));
    reach(&app, &[&output.to_string_lossy()]).await?;
    let (watermark, mark) = mark_of(&app, &live.project, watermark.as_deref()).await?;
    let extra = Extra {
        rev: Some(live.rev),
        drive,
        keep_local,
        watermark,
        language,
        ..Extra::default()
    };
    start_now(app, id, options, output, extra, mark).await
}

async fn export_now(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let now = blocking(move || crate::export_steps::export_now(&app, &id)).await?;
    Ok(Json(json!({ "export": now })).into_response())
}

async fn cancel_export(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    let cancelled = app.exports.cancel(&id) || {
        let key = crate::jobs::key_of("export", &id, "");
        if app
            .jobs
            .get(&key)
            .is_some_and(|job| job.live() && exports::graphics_wait(&job))
        {
            app.jobs.end(&key);
            true
        } else {
            false
        }
    };
    Json(json!({ "cancelled": cancelled })).into_response()
}

/// Runs a failed or cancelled export again, the way it was started, with the edit as it is now.
async fn retry_export(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let live = {
        let app = Arc::clone(&app);
        let id = id.clone();
        blocking(move || live_or_404(&app, &id)).await??
    };
    let Some((options, output, extra)) = app.exports.replay(&id).or_else(|| {
        let job = app.jobs.get(&crate::jobs::key_of("export", &id, ""))?;
        (job.state == crate::jobs::State::Failed && !ranges::is_batch(&job))
            .then(|| exports::request(&job).ok())
            .flatten()
    }) else {
        return Err(bad("nothing to retry"));
    };
    if extra.share {
        return Err(bad("retry this export from Share"));
    }
    let (watermark, mark) = mark_of(&app, &live.project, extra.watermark.as_deref()).await?;
    let extra = Extra { watermark, ..extra };
    start_now(app, id, options, output, extra, mark).await
}

async fn project_exports(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let rows = blocking(move || exports::exports_of(&app, &id)).await?;
    Ok(Json(Value::Array(rows)).into_response())
}

fn required_query(query: Option<&str>, name: &str) -> ApiResult<String> {
    query
        .and_then(|query| query_param(query, name))
        .filter(|value| !value.is_empty())
        .ok_or_else(|| bad_query(&format!("missing field `{name}`")))
}

/// Local byte ranges or a short-lived URL for the exact listed version.
/// Never sign a key supplied by the request.
async fn file_response(
    app: &App,
    method: &Method,
    headers: &axum::http::HeaderMap,
    path: &str,
    disposition: &str,
    archive: Option<(String, String)>,
) -> ApiResult<Response> {
    let available = crate::drives::settled(path).await;
    let there = available && {
        let path = PathBuf::from(path);
        blocking(move || is_file(&path)).await?
    };
    if !there {
        if let Some((id, key)) = archive {
            let own_archive = key.starts_with(&format!("edit/exports/{id}/"));
            let own_full = key.starts_with(&format!("edit/reviews/{id}/"))
                && key
                    .rsplit_once('/')
                    .is_some_and(|(prefix, _)| crate::reviews::full_key_of(prefix, path) == key);
            if crate::cloud::valid_key(&key) && (own_archive || own_full) {
                let url = app
                    .cloud
                    .presign(&key, crate::cloud::Verb::Get, Some(3600), false)
                    .await
                    .map_err(|_| bad("could not reach this export's cloud copy"))?;
                let location =
                    HeaderValue::from_str(&url).map_err(|_| bad("invalid export URL"))?;
                return Ok((
                    axum::http::StatusCode::FOUND,
                    [
                        (header::LOCATION, location),
                        (
                            header::CACHE_CONTROL,
                            HeaderValue::from_static("private, no-store"),
                        ),
                    ],
                )
                    .into_response());
            }
        }
        if !available {
            return Err(bad("the export drive is unavailable"));
        }
        return Err(not_found(
            "its file isn't on this computer, and it has no cloud copy",
        ));
    }
    let name = FilePath::new(path).file_name().map_or_else(
        || "export".to_owned(),
        |name| name.to_string_lossy().replace('"', "'"),
    );
    let mut response = crate::http::files::serve_file(method, headers, PathBuf::from(path)).await;
    if let Ok(value) = HeaderValue::from_str(&format!("{disposition}; filename=\"{name}\"")) {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, value);
    }
    Ok(response)
}

async fn project_export_file(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    request: Request,
) -> ApiResult<Response> {
    let path = required_query(query.as_deref(), "path")?;
    let listed = {
        let app = Arc::clone(&app);
        let path = path.clone();
        blocking(move || {
            app.exports
                .list(app.store.home(), &id)
                .into_iter()
                .find(|(record, _)| record.path == path)
                .map(|(record, _)| (id, record.cloud_key))
        })
        .await?
    };
    let (project, key) = listed.ok_or_else(|| not_found("not one of this project's exports"))?;
    file_response(
        &app,
        request.method(),
        request.headers(),
        &path,
        "inline",
        key.map(|key| (project, key)),
    )
    .await
}

async fn delete_project_export(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let path = body.required_string("path")?;
    let rows = blocking(move || {
        app.exports
            .delete(app.store.home(), &id, &path)
            .map_err(bad)?;
        Ok::<_, ApiError>(exports::exports_of(&app, &id))
    })
    .await??;
    Ok(Json(Value::Array(rows)).into_response())
}

async fn latest_batch(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let batch = blocking(move || ranges::latest_batch(&app, &id)).await?;
    Ok(Json(json!(batch)).into_response())
}

async fn export_ranges(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let live = {
        let app = Arc::clone(&app);
        blocking(move || app.store.get(&id)).await?
    }
    .ok_or_else(|| bad("no such project"))?;
    let body = Body::read(request).await?;
    let mode = match body.value("mode")?.as_ref().and_then(Value::as_str) {
        Some("each") => Mode::Each,
        Some("joined") => Mode::Joined,
        _ => return Err(bad("mode is each or joined")),
    };
    let asked = body.value("options")?.filter(|asked| asked.is_object());
    let options = exports::options_of(asked.as_ref()).map_err(bad)?;
    let picked = body
        .value("watermark")?
        .and_then(|mark| mark.as_str().map(str::to_owned))
        .filter(|mark| !mark.is_empty());
    let (watermark, mark) = mark_of(&app, &live.project, picked.as_deref()).await?;
    let batch = blocking(move || {
        ranges::export_ranges(
            &app,
            (*live.project).clone(),
            options,
            mode,
            watermark,
            mark,
        )
        .map_err(bad)
    })
    .await??;
    Ok(Json(json!(batch)).into_response())
}

async fn cancel_ranges(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let cancelled = blocking(move || ranges::cancel(&app, &id)).await?;
    Ok(Json(json!({ "cancelled": cancelled })).into_response())
}

/// `edit frames`: frames of the edit drawn in one pass and written as PNGs into `dir` on this machine.
async fn frames_to_folder(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let wanted = || bad(format!("frames: 1 to {FRAMES_AT_ONCE} frame numbers"));
    let frames: Vec<i64> = match body.value("frames")? {
        Some(Value::Array(list)) if !list.is_empty() && list.len() <= FRAMES_AT_ONCE => list
            .iter()
            .map(|one| one.as_i64().filter(|frame| *frame >= 0))
            .collect::<Option<Vec<i64>>>()
            .ok_or_else(wanted)?,
        _ => return Err(wanted()),
    };
    let dir = expand_home(&body.required_string("dir")?);
    let prefix = body
        .string("prefix")?
        .unwrap_or_default()
        .replace(['/', '\\'], "-");
    let live = {
        let app = Arc::clone(&app);
        blocking(move || live_or_404(&app, &id)).await??
    };
    reach(&app, &[&dir.to_string_lossy()]).await?;
    crate::cloud_media::restore_stills(&app, &live.project).await;
    let images = app
        .frames
        .renderer()
        .map_err(crate::http::error::failed)?
        .render((*live.project).clone(), frames.clone(), 0)
        .await
        .map_err(crate::http::error::failed)?;
    let files = blocking(move || {
        std::fs::create_dir_all(&dir).map_err(|error| bad(error.to_string()))?;
        frames
            .iter()
            .zip(images)
            .map(|(frame, image)| {
                let png =
                    edit_engine::render::encode_png(&image).map_err(crate::http::error::failed)?;
                let file = dir.join(format!("{prefix}f{frame:06}.png"));
                std::fs::write(&file, png).map_err(|error| bad(error.to_string()))?;
                Ok(file.to_string_lossy().into_owned())
            })
            .collect::<ApiResult<Vec<String>>>()
    })
    .await??;
    Ok(Json(json!({ "files": files })).into_response())
}

async fn activity(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let rows = blocking(move || {
        let visible: HashSet<String> = app
            .store
            .visible()
            .into_iter()
            .map(|summary| summary.id)
            .collect();
        crate::export_steps::activity(&app, &visible, now_ms())
    })
    .await?;
    Ok(Json(Value::Array(rows)).into_response())
}

async fn export_folder(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let folder =
        blocking(move || crate::export_folder::read_export_folder(app.store.home())).await?;
    Ok(Json(json!(folder)).into_response())
}

async fn set_export_folder(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let path = body.required_string("path")?;
    reach(&app, &[&expand_home(path.trim()).to_string_lossy()]).await?;
    let folder = blocking(move || {
        crate::export_folder::save_export_folder(app.store.home(), &path).map_err(bad)
    })
    .await??;
    Ok(Json(json!(folder)).into_response())
}

/// A finished export, downloaded to the device the editor is open on: one of this session's, or any project lists.
async fn exported_file(
    State(app): State<Arc<App>>,
    RawQuery(query): RawQuery,
    request: Request,
) -> ApiResult<Response> {
    let path = required_query(query.as_deref(), "path")?;
    let (known, archive) = {
        let app = Arc::clone(&app);
        let path = path.clone();
        blocking(move || {
            let rec = app.exports.record_of(app.store.home(), &path);
            if rec
                .as_ref()
                .is_some_and(|(id, _)| !crate::routes::export_allowed(&app, id))
            {
                return (false, None);
            }
            (
                rec.is_some() || app.exports.exported(app.store.home(), &path),
                rec.and_then(|(id, r)| r.cloud_key.map(|key| (id, key))),
            )
        })
        .await?
    };
    if !known {
        return Err(not_found("not one of Edit's exports"));
    }
    file_response(
        &app,
        request.method(),
        request.headers(),
        &path,
        "attachment",
        archive,
    )
    .await
}

/// When Home's Exports view was last opened; the first ask starts it now.
pub(super) fn viewed_at(home: &FilePath, now: u64) -> u64 {
    std::fs::read(home.join(VIEWED))
        .ok()
        .and_then(|text| serde_json::from_slice::<Value>(&text).ok())
        .and_then(|value| value.get("at").and_then(Value::as_f64))
        .filter(|at| at.is_finite())
        .map_or_else(|| mark_viewed(home, now), |at| at as u64)
}

fn mark_viewed(home: &FilePath, now: u64) -> u64 {
    let _ = write_atomic(
        &home.join(VIEWED),
        json!({ "at": now }).to_string().as_bytes(),
    );
    now
}

/// Every export on this computer whose file is still here, newest first (exports_view.ts `exportsHere`).
pub(super) fn exports_here(app: &App) -> Vec<Value> {
    let home = app.store.home();
    let records: serde_json::Map<String, Value> = std::fs::read(home.join("exports.json"))
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok())
        .unwrap_or_default();
    let mut seen = HashSet::new();
    let mut out: Vec<(f64, Value)> = Vec::new();
    for (project, own) in records {
        let Value::Array(own) = own else {
            continue;
        };
        if !crate::routes::export_allowed(app, &project) {
            continue;
        }
        let live = app.store.get(&project);
        let fps = live.as_ref().map_or(30.0, |live| live.project.fps());
        for record in own {
            let Some(path) = record.get("path").and_then(Value::as_str) else {
                continue;
            };
            if !crate::drives::answering(path) {
                continue;
            }
            let Ok(meta) = std::fs::metadata(path) else {
                continue;
            };
            if !meta.is_file() || !seen.insert(path.to_owned()) {
                continue;
            }
            let finished = record
                .get("finished_ms")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let frames = record.get("frames").and_then(Value::as_f64).unwrap_or(0.0);
            let channel = live
                .as_ref()
                .and_then(|live| live.project.channel.clone())
                .filter(|channel| !channel.is_empty());
            out.push((
                finished,
                json!({
                    "project": project,
                    "name": live.as_ref().map_or_else(
                        || record.get("name").and_then(Value::as_str).unwrap_or("").to_owned(),
                        |live| live.project.name.clone(),
                    ),
                    "path": path,
                    "shown": crate::export_folder::home_path(FilePath::new(path)),
                    "finished_ms": record.get("finished_ms").cloned().unwrap_or(json!(0)),
                    "seconds": (frames / fps.max(1.0)).round(),
                    "whole": record.get("whole") != Some(&Value::Bool(false)),
                    "bytes": meta.len(),
                    "channel": channel,
                    // Shares and their review versions are Slice 5's.
                    "on_review": false,
                }),
            ));
        }
    }
    out.sort_by(|a, b| b.0.total_cmp(&a.0));
    out.into_iter().map(|(_, value)| value).collect()
}

async fn exports_list(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let answer = blocking(move || {
        json!({ "viewed_ms": viewed_at(app.store.home(), now_ms()), "exports": exports_here(&app) })
    })
    .await?;
    Ok(Json(answer).into_response())
}

async fn exports_viewed(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let at = blocking(move || mark_viewed(app.store.home(), now_ms())).await?;
    Ok(Json(json!({ "viewed_ms": at })).into_response())
}

async fn copy_export(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let (Some(path), Some(folder)) = (body.string("path")?, body.string("folder")?) else {
        return Err(bad("path and folder are required"));
    };
    reach(&app, &[&folder]).await?;
    let to = blocking(move || {
        if !app.exports.exported(app.store.home(), &path)
            || app
                .exports
                .record_of(app.store.home(), &path)
                .is_some_and(|(id, _)| !crate::routes::export_allowed(&app, &id))
        {
            return Err(bad("not one of Edit's exports"));
        }
        let folder = PathBuf::from(&folder);
        if !folder.is_dir() {
            return Err(bad("pick a folder"));
        }
        crate::drives::require_blocking(FilePath::new(&path)).map_err(bad)?;
        if !is_file(FilePath::new(&path)) {
            return Err(bad(format!("that export isn't on {THIS_MACHINE} any more")));
        }
        let name = FilePath::new(&path).file_name().map_or_else(
            || "export.mp4".to_owned(),
            |name| name.to_string_lossy().into_owned(),
        );
        let to = crate::local_files::free_path(&folder, &name);
        std::fs::copy(&path, &to).map_err(|error| bad(error.to_string()))?;
        // Theirs to show in Finder now (local_files.rs).
        crate::local_files::remember(&to);
        Ok(to)
    })
    .await??;
    Ok(Json(json!({ "path": to.to_string_lossy() })).into_response())
}

/// An export file Settings → Storage lists (local_files.ts `StoredExport`).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    path: String,
    shown: String,
    name: String,
    bytes: u64,
    at: f64,
    project: Option<String>,
    project_name: Option<String>,
    newest: bool,
    in_cloud: bool,
    busy: bool,
}

fn busy(app: &App, project: Option<&str>, path: &str) -> bool {
    project
        .and_then(|project| app.exports.running_for(project))
        .is_some_and(|(output, _, _)| output == path)
}

/// Every export file here Edit knows of: each project's listed exports still here, then any other export-like file in
/// Edit's export folders. Largest first.
fn stored_exports(app: &App) -> Vec<Stored> {
    let home = app.store.home();
    let records: serde_json::Map<String, Value> = std::fs::read(home.join("exports.json"))
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok())
        .unwrap_or_default();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (project, own) in &records {
        let Value::Array(own) = own else {
            continue;
        };
        // A hidden project's exports aren't theirs to see or delete, and
        // aren't listed as loose files in the export folder either.
        if !crate::routes::export_allowed(app, project) {
            seen.extend(
                own.iter()
                    .filter_map(|record| record.get("path").and_then(Value::as_str))
                    .map(str::to_owned),
            );
            continue;
        }
        let at = |record: &Value| {
            record
                .get("finished_ms")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
        };
        let newest = own
            .iter()
            .max_by(|a, b| at(a).total_cmp(&at(b)))
            .and_then(|record| record.get("path"))
            .and_then(Value::as_str);
        for record in own {
            let Some(path) = record.get("path").and_then(Value::as_str) else {
                continue;
            };
            if !crate::drives::answering(path) {
                continue;
            }
            let Ok(meta) = std::fs::metadata(path) else {
                continue;
            };
            if !meta.is_file() || !seen.insert(path.to_owned()) {
                continue;
            }
            let name = record
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    FilePath::new(path)
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                })
                .unwrap_or_else(|| path.to_owned());
            out.push(Stored {
                path: path.to_owned(),
                shown: crate::export_folder::home_path(FilePath::new(path)),
                name,
                bytes: meta.len(),
                at: at(record),
                project: Some(project.clone()),
                project_name: app.store.get(project).map(|live| live.project.name.clone()),
                newest: newest == Some(path),
                in_cloud: record.get("cloudKey").is_some(),
                busy: busy(app, Some(project), path),
            });
        }
    }
    for root in crate::export_folder::export_roots(home) {
        let Ok(names) = std::fs::read_dir(&root) else {
            continue;
        };
        for entry in names.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            let shown_path = path.to_string_lossy().into_owned();
            let exported = name
                .rsplit_once('.')
                .is_some_and(|(_, ext)| EXPORTED.contains(&ext.to_lowercase().as_str()));
            if seen.contains(&shown_path) || name.starts_with('.') || !exported {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            seen.insert(shown_path.clone());
            let at = meta
                .modified()
                .ok()
                .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0.0, |at| at.as_secs_f64() * 1000.0);
            out.push(Stored {
                shown: crate::export_folder::home_path(&path),
                name,
                bytes: meta.len(),
                at,
                project: None,
                project_name: None,
                newest: false,
                in_cloud: false,
                busy: busy(app, None, &shown_path),
                path: shown_path,
            });
        }
    }
    out.sort_by_key(|one| std::cmp::Reverse(one.bytes));
    out
}

/// The files Settings → Storage lists now (what `/api/files/reveal` may show).
pub fn stored_paths(app: &App) -> Vec<String> {
    stored_exports(app)
        .into_iter()
        .map(|one| one.path)
        .collect()
}

async fn stored(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let answer = blocking(move || {
        let free = crate::cache_cleanup::free_bytes(app.store.home());
        json!({ "exports": stored_exports(&app), "free": free })
    })
    .await?;
    Ok(Json(answer).into_response())
}

/// Deletes export files picked in Settings → Storage: only one that list shows, never one in use. A listed export
/// with a cloud copy keeps its entry; one without goes from the list with its file.
async fn delete_stored(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let paths: Vec<String> = match body.value("paths")? {
        Some(Value::Array(list)) => list
            .iter()
            .map(|one| one.as_str().map(str::to_owned))
            .collect::<Option<Vec<String>>>()
            .ok_or_else(|| bad("paths is a list of files"))?,
        _ => return Err(bad("paths is a list of files")),
    };
    let answer = blocking(move || {
        let known: std::collections::HashMap<String, Stored> = stored_exports(&app)
            .into_iter()
            .map(|one| (one.path.clone(), one))
            .collect();
        let mut refused = Vec::new();
        let mut gone = HashSet::new();
        let mut bytes = 0;
        for path in &paths {
            let Some(one) = known.get(path) else {
                refused.push(format!(
                    "{}: not one of Edit's exports on {THIS_MACHINE}",
                    crate::export_folder::home_path(FilePath::new(path))
                ));
                continue;
            };
            if one.busy {
                refused.push(format!(
                    "{}: in use (exporting, sharing or uploading)",
                    one.name
                ));
                continue;
            }
            match crate::drives::remove_blocking(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    refused.push(format!("{}: {error}", one.name));
                    continue;
                }
            }
            gone.insert(path.clone());
            bytes += one.bytes;
            crate::diag::info(
                "export",
                &format!(
                    "deleted {} ({:.2} GB) from Settings → Storage{}",
                    one.shown,
                    one.bytes as f64 / 1e9,
                    one.project_name
                        .as_ref()
                        .map(|name| format!(", an export of {name}"))
                        .unwrap_or_default()
                ),
            );
        }
        if !gone.is_empty() {
            for (project, own) in app.exports.all_listed(app.store.home()) {
                let dropped: Vec<String> = own
                    .into_iter()
                    .filter(|record| gone.contains(&record.path) && record.cloud_key.is_none())
                    .map(|record| record.path)
                    .collect();
                if !dropped.is_empty() {
                    app.exports.unlist(app.store.home(), &project, &dropped);
                }
            }
        }
        json!({ "files": gone.len(), "bytes": bytes, "refused": refused })
    })
    .await?;
    Ok(Json(answer).into_response())
}

/// Starts an export of the edit once what it shows is made (exports.rs `start_ready`): `{path}`, and `started` when it
/// waits for something first, its row in the Exports queue saying what.
async fn start_now(
    app: Arc<App>,
    id: String,
    options: edit_engine::export::ExportOptions,
    output: PathBuf,
    extra: Extra,
    mark: Option<exports::Mark>,
) -> ApiResult<Response> {
    crate::drives::require(&output).await.map_err(bad)?;
    let asked = exports::start_ready(&app, &id, options, output, extra, mark)
        .await
        .map_err(bad)?;
    let mut said = json!({ "path": asked.path.to_string_lossy() });
    if let (Some(said), Some(_)) = (said.as_object_mut(), asked.waits) {
        said.insert("started".to_owned(), json!(true));
    }
    Ok(Json(said).into_response())
}

#[cfg(test)]
mod tests {
    use crate::local_files::free_path;

    #[test]
    fn a_copy_takes_a_free_name() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(free_path(dir.path(), "a.mp4"), dir.path().join("a.mp4"));
        std::fs::write(dir.path().join("a.mp4"), b"x").unwrap();
        assert_eq!(free_path(dir.path(), "a.mp4"), dir.path().join("a (2).mp4"));
        assert_eq!(free_path(dir.path(), "a/b:c"), dir.path().join("a b c"));
    }
}
