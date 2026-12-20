//! The cloud's routes (cloud_projects.ts, cloud_media.ts's reader and
//! preview, archive.ts, footage_map.ts, and reviews.ts's project statuses):
//!
//!   GET  /api/cloud/projects                  the cloud's projects for Home
//!   GET  /api/projects/{id}/cloud             this machine's sync state of one
//!   POST /api/projects/{id}/cloud/open        {client, heartbeat}: the editor opened it (every 30 s while open)
//!   POST /api/projects/{id}/cloud/close       {client}
//!   POST /api/projects/{id}/cloud/takeover    take the lock from whoever holds it
//!   POST /api/projects/{id}/cloud/upload      [{footage}]: a project only here, moved to the cloud
//!   POST /api/projects/{id}/cloud/backfill    put what it uses in the cloud now
//!   GET  /api/cloud/held                      the projects this machine holds the lock of
//!   POST /api/projects/{id}/cloud/release     let its lock go
//!   POST /api/projects/{id}/cloud/take        take it here
//!   GET  /api/cloud/preview?key=…             a cloud medium's credential-free stream
//!   GET  /api/cloud/reader/{id}/{name}        the reader an export's FFmpeg cuts originals through
//!   GET  /api/projects/status                 each project's line on Home
//!   GET  /api/projects/{id}/footage           whether its footage was cleared, and its bringing back
//!   POST /api/projects/{id}/footage/check     what can't be fetched again
//!   POST /api/projects/{id}/footage/back      {leave}: bring it back
//!   POST /api/projects/{id}/restore           an archived project's footage back
//!   GET  /api/footage/held                    what this machine holds of each project's footage
//!   GET  /api/footage/idle[?fresh=1]          the cloud's report of footage nobody uses
//!   GET  /api/projects/{id}/footage/where     where the team holds its footage
//!   POST /api/projects/{id}/footage/pull[?force=1]   its originals brought here
//!   POST /api/projects/{id}/footage/evict     its footage here let go

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Map, Value};

use crate::cloud_projects::{self, Refused};
use crate::http::body::Body;
use crate::http::error::{bad, not_found, ApiError, ApiResult};
use crate::http::host::query_param;
use crate::routes::blocking;
use crate::{archive, cloud_media, footage_map, App};

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/cloud/projects", get(cloud_list))
        .route("/api/projects/{id}/cloud", get(cloud_status))
        .route("/api/projects/{id}/cloud/open", post(open))
        .route("/api/projects/{id}/cloud/close", post(close))
        .route("/api/projects/{id}/cloud/takeover", post(take_over))
        .route("/api/projects/{id}/cloud/upload", post(upload))
        .route("/api/projects/{id}/cloud/backfill", post(backfill))
        .route("/api/cloud/held", get(held))
        .route("/api/projects/{id}/cloud/release", post(release))
        .route("/api/projects/{id}/cloud/take", post(take))
        .route(crate::http::host::PLAYBACK_ROUTE, get(preview))
        .route("/api/cloud/reader/{id}/{name}", get(reader))
        .route("/api/projects/status", get(statuses))
        .route("/api/projects/{id}/footage", get(footage))
        .route("/api/projects/{id}/footage/check", post(footage_check))
        .route("/api/projects/{id}/footage/back", post(footage_back))
        .route("/api/projects/{id}/restore", post(restore))
        .route("/api/footage/held", get(footage_held))
        .route("/api/footage/idle", get(footage_idle))
        .route("/api/projects/{id}/footage/where", get(footage_where))
        .route("/api/projects/{id}/footage/pull", post(footage_pull))
        .route("/api/projects/{id}/footage/evict", post(footage_evict))
}

fn refused(refused: Refused) -> ApiError {
    ApiError::new(
        StatusCode::from_u16(refused.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        refused.message,
    )
}

fn status_of(status: u16) -> StatusCode {
    StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

fn json_of(value: Value) -> Response {
    Json(value).into_response()
}

async fn cloud_list(State(app): State<Arc<App>>) -> Response {
    json_of(cloud_projects::list(&app).await)
}

async fn cloud_status(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    json_of(app.cloud_projects.status(&id))
}

/// `{client, heartbeat}`, both defaulted.
fn client_of(body: &Body) -> ApiResult<(String, bool)> {
    Ok((
        body.string("client")?.unwrap_or_default(),
        body.boolean("heartbeat")?.unwrap_or(false),
    ))
}

/// Notes a project's open here (`<home>/opened.json`), at most once a minute.
fn mark_opened(app: &App, id: &str) {
    if id.is_empty() {
        return;
    }
    // Concurrent heartbeat requests must preserve each other's timestamps.
    static OPENED: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _held = OPENED.lock();
    let file = app.store.home().join("opened.json");
    let mut times: Map<String, Value> = std::fs::read_to_string(&file)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let now = crate::files::now_ms();
    app.platform.cleaner.worked_on(id, now);
    crate::cloud_media::open_heartbeat(app, id, now);
    let last = times.get(id).and_then(Value::as_u64).unwrap_or(0);
    if now.saturating_sub(last) < 60_000 {
        return;
    }
    times.insert(id.to_owned(), json!(now));
    let _ = crate::files::write_atomic(
        &file,
        serde_json::to_string(&times).unwrap_or_default().as_bytes(),
    );
}

async fn open(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let (client, heartbeat) = client_of(&body)?;
    {
        let (app, id) = (Arc::clone(&app), id.clone());
        blocking(move || mark_opened(&app, &id)).await?;
    }
    if heartbeat {
        app.cloud_projects.viewing(&id, &client);
        return Ok(json_of(app.cloud_projects.status(&id)));
    }
    cloud_projects::open(&app, &id, &client)
        .await
        .map(json_of)
        .map_err(refused)
}

async fn close(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let (client, _) = client_of(&body)?;
    app.cloud_projects.closed(&id, &client);
    Ok(json_of(json!({ "ok": true })))
}

async fn take_over(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    cloud_projects::take_over(&app, &id)
        .await
        .map(json_of)
        .map_err(refused)
}

async fn upload(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::optional(request).await?;
    let footage = body.boolean("footage")? != Some(false);
    cloud_projects::move_to_cloud(&app, &id, footage)
        .await
        .map(json_of)
        .map_err(refused)
}

async fn backfill(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    cloud_media::backfill(&app, &id)
        .await
        .map(json_of)
        .map_err(|why| ApiError::new(StatusCode::BAD_REQUEST, why))
}

async fn held(State(app): State<Arc<App>>) -> Response {
    json_of(json!({ "held": cloud_projects::held_here(&app) }))
}

async fn release(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    cloud_projects::release_here(&app, &id)
        .await
        .map(json_of)
        .map_err(refused)
}

async fn take(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    cloud_projects::take_here(&app, &id)
        .await
        .map(json_of)
        .map_err(refused)
}

/// `GET /api/cloud/preview?key=…`: FFmpeg seeks by reopening the loopback input, so each answer closes its connection.
async fn preview(
    State(app): State<Arc<App>>,
    RawQuery(query): RawQuery,
    method: Method,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let key = query
        .as_deref()
        .and_then(|query| query_param(query, "key"))
        .unwrap_or_default();
    if !crate::cloud::valid_key(&key) {
        return Err(bad("invalid cloud preview key"));
    }
    if !cloud_media::previewable(&key) {
        if key.starts_with("edit/exports/") || key.starts_with("edit/reviews/") {
            return Err(bad("export and review files aren't served through /api/cloud/preview: use /api/projects/{id}/exports/file or edit review pull [--full]"));
        }
        return Err(bad("invalid cloud preview key"));
    }
    let Some(mut response) =
        cloud_media::stream_key_from_cloud(&app, &method, &headers, &key).await
    else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "cloud previews need Edit's cloud connection",
        ));
    };
    response
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    Ok(response)
}

async fn reader(
    State(app): State<Arc<App>>,
    Path((id, _name)): Path<(String, String)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let value = |field| query_param(query.as_deref()?, field)?.parse::<f64>().ok();
    cloud_media::answer_window(&app, &id, &headers, value("from").zip(value("to"))).await
}

// Dec 18: Home lost the import progress, review stage and new-export indicator.
fn importing(job: &Value) -> Option<Value> {
    let state = job.get("state")?.as_str()?;
    if state == "done" {
        return None;
    }
    let files = job
        .get("files")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let mut ready = 0;
    let mut total = 0.0;
    let mut received = 0.0;
    for file in files {
        let done = file.get("state").and_then(Value::as_str) == Some("done");
        ready += usize::from(done);
        let size = file
            .get("total")
            .and_then(Value::as_f64)
            .unwrap_or_default();
        if size > 0.0 {
            total += size;
            received += if done {
                size
            } else {
                file.get("bytes")
                    .and_then(Value::as_f64)
                    .unwrap_or_default()
                    .min(size)
            };
        }
    }
    // A private or missing recording can still carry a retry time. Its question takes
    // precedence over any automatic retry in the same batch.
    let waiting_on = match state {
        "waiting"
            if files
                .iter()
                .any(|f| f.get("state").and_then(Value::as_str) == Some("failed")) =>
        {
            Some("person")
        }
        "waiting" => job.get("waiting_on").and_then(Value::as_str).or_else(|| {
            files
                .iter()
                .find(|f| f.get("state").and_then(Value::as_str) == Some("waiting"))
                .and_then(|f| f.get("why")?.as_str())
        }),
        // Older versions saved disk pressure as a terminal failure with only its message.
        "failed" => job
            .get("error")
            .and_then(Value::as_str)
            .and_then(crate::failure::surely_words)
            .filter(|kind| *kind == crate::failure::Kind::Room)
            .map(crate::failure::Kind::name),
        _ => None,
    };
    let mut status = json!({
        "state": state, "ready": ready, "files": files.len(),
        "share": (total > 0.0).then(|| received / total), "error": job.get("error"),
    });
    let fields = status.as_object_mut()?;
    if let Some(why) = waiting_on {
        fields.insert("waiting_on".into(), json!(why));
    }
    for name in ["retry_at", "preparing"] {
        if let Some(value) = job.get(name).filter(|v| !v.is_null()) {
            fields.insert(name.into(), value.clone());
        }
    }
    Some(status)
}

/// Each project's line on Home. Include turns in any chat on the project,
/// using the same live snapshot as the host's running agents.
async fn statuses(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let answer = blocking(move || {
        let home = app.store.home().to_path_buf();
        let here = archive::archived(&home);
        let open = crate::reviews::open_counts(&app);
        let running = app.agent.running_projects();
        let queued = crate::cloud_media::previews_coming(&app);
        let at = crate::files::now_ms();
        let viewed = super::exports::viewed_at(&home, at);
        let exported_new: std::collections::HashSet<String> = super::exports::exports_here(&app)
            .into_iter()
            .filter(|row| {
                row.get("whole").and_then(Value::as_bool) == Some(true)
                    && row
                        .get("finished_ms")
                        .and_then(Value::as_f64)
                        .unwrap_or_default()
                        > viewed as f64
            })
            .filter_map(|row| {
                row.get("project")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect();
        let mut out = Map::new();
        for summary in app.store.visible() {
            if summary.problem.is_some() {
                continue;
            }
            let Some(live) = app.store.get(&summary.id) else {
                continue;
            };
            let working = running.contains(&summary.id);
            let line = working.then(|| {
                let status = crate::agent::slots::turn_status(&app, &summary.id);
                crate::agent::slots::working_line(
                    status.get("since").and_then(Value::as_u64),
                    status.get("last").and_then(Value::as_str),
                    status.get("waiting").and_then(Value::as_bool) == Some(true),
                    at,
                )
            });
            let job = app.project_scripts.get(&summary.id);
            let complete = !working && crate::agent::workflow_finished(&app, &summary.id);
            let now = crate::exports::timeline_hash(&live.project);
            let exported =
                app.exports
                    .list(&home, &summary.id)
                    .into_iter()
                    .any(|(record, missing)| {
                        record.whole && !missing && record.timeline.as_deref() == Some(now.as_str())
                    });
            let archived = here
                .get(&summary.id)
                .map(|one| json!({ "restoring": one.restoring == Some(true), "error": one.error }));
            out.insert(
                summary.id.clone(),
                json!({
                    "approved": crate::reviews::approved_version(&app, &summary.id),
                    "archived": archived,
                    "complete": complete,
                    "exported": exported,
                    "exported_new": exported_new.contains(&summary.id),
                    "feedback": open.get(&summary.id).copied().unwrap_or(0),
                    "footage": crate::routes::media::readiness::coming(&app,&live.project,&queued),
                    "imported_ms": job.as_ref().and_then(|job| job.get("done_at")),
                    "importing": job.as_ref().and_then(importing),
                    "sharing": crate::reviews::share_now(&app, &summary.id, None).0,
                    "working": working,
                    "working_line": line,
                }),
            );
        }
        Value::Object(out)
    })
    .await?;
    Ok(json_of(answer))
}

async fn here_or_404(app: &Arc<App>, id: &str) -> ApiResult<()> {
    let (app, id) = (Arc::clone(app), id.to_owned());
    let here = blocking(move || app.store.get(&id).is_some()).await?;
    if here {
        Ok(())
    } else {
        Err(not_found("no such project"))
    }
}

async fn footage(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    here_or_404(&app, &id).await?;
    let running = archive::back_running(&app, &id);
    let job = archive::back_job(&app, &id);
    let cleared = if running {
        archive::cleared_of(&app, &id)
    } else {
        archive::look_up(&app, &id).await
    };
    Ok(json_of(json!({ "cleared": cleared, "job": job })))
}

async fn footage_check(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    here_or_404(&app, &id).await?;
    let missing = cloud_media::unfetchable(&app, &id)
        .await
        .map_err(|why| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, why))?;
    Ok(json_of(json!({ "missing": missing })))
}

async fn footage_back(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    here_or_404(&app, &id).await?;
    if archive::back_running(&app, &id) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Its footage is already coming back.",
        ));
    }
    {
        let (projects, id) = (Arc::clone(&app.cloud_projects), id.clone());
        blocking(move || projects.may_write_blocking(&id, false, false))
            .await?
            .map_err(|why| ApiError::new(StatusCode::LOCKED, why))?;
    }
    let body = Body::optional(request).await?;
    let replacements: BTreeMap<String, String> = body
        .value("replacements")?
        .unwrap_or(Value::Null)
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(source, url)| Some((source.clone(), url.as_str()?.trim().to_owned())))
        .filter(|(_, url)| !url.is_empty())
        .collect();
    // A link for footage that can't be fetched again: one Edit fetches from (Drive, YouTube, a post), checked there.
    if let Some((_, url)) = replacements
        .iter()
        .find(|(_, url)| crate::refetch::of_link(url).is_none())
    {
        return Err(bad(format!(
            "{url} isn't a Google Drive file, a YouTube video or a post."
        )));
    }
    let leave: HashSet<String> = body
        .value("leave")?
        .and_then(|leave| leave.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|one| one.as_str().map(str::to_owned))
        .collect();
    let worker =
        archive::reserve_back(&app, &id).map_err(|why| ApiError::new(StatusCode::CONFLICT, why))?;
    tokio::spawn(async move {
        if let Err(why) = worker.run(&leave, &replacements).await {
            crate::diag::warn("cloud", &format!("{id}: bringing its footage back: {why}"));
        }
    });
    Ok(json_of(json!({ "started": true })))
}

async fn restore(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let home = app.store.home().to_path_buf();
    let archived = blocking(move || archive::archived(&home)).await?;
    if !archived.contains_key(&id) {
        return Err(bad("this project isn't archived"));
    }
    tokio::spawn(async move { archive::restore(&app, &id).await });
    Ok(json_of(json!({ "started": true })))
}

async fn footage_held(State(app): State<Arc<App>>) -> Response {
    json_of(footage_map::footage_held(&app).await)
}

async fn footage_idle(
    State(app): State<Arc<App>>,
    RawQuery(query): RawQuery,
) -> ApiResult<Response> {
    let fresh = query
        .as_deref()
        .and_then(|query| query_param(query, "fresh"))
        .as_deref()
        == Some("1");
    footage_map::idle_report(&app, fresh)
        .await
        .map(json_of)
        .map_err(|why| ApiError::new(StatusCode::BAD_GATEWAY, why))
}

async fn footage_where(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    let held = footage_map::footage_held(&app).await;
    let here = held
        .get("projects")
        .and_then(|projects| projects.get(&id))
        .cloned()
        .unwrap_or_else(|| json!({ "bytes": 0, "complete": false }));
    let (place, error) = match footage_map::footage_where(&app, &id) {
        Ok(place) => (json!(place), Value::Null),
        Err(why) => (Value::Null, json!(why)),
    };
    json_of(json!({
        "here": here,
        "where": place,
        "whereError": error,
        "pulling": app.footage.pull_state(&id),
    }))
}

async fn footage_pull(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> ApiResult<Response> {
    let force = query
        .as_deref()
        .and_then(|query| query_param(query, "force"))
        .as_deref()
        == Some("1");
    let here = {
        let (app, id) = (Arc::clone(&app), id.clone());
        blocking(move || app.store.get(&id).is_some()).await?
    };
    if !here {
        if let Err(why) = cloud_projects::fetch_here(&app, &id).await {
            crate::diag::warn(
                "cloud",
                &format!("bringing {id} here for its footage: {}", why.message),
            );
        }
    }
    let worker = Arc::clone(&app);
    let pulled = blocking(move || footage_map::pull(&worker, &id, force)).await?;
    match pulled {
        Ok(state) => Ok(json_of(json!(state))),
        Err(why) => Err(ApiError::new(status_of(why.status), why.message)),
    }
}

async fn footage_evict(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let answer = blocking(move || footage_map::evict(&app, &id)).await?;
    Ok(json_of(answer))
}

#[cfg(test)]
mod home_status_tests {
    use super::*;

    #[test]
    fn import_progress_counts_completed_files_and_caps_downloaded_bytes() {
        let job = json!({"state":"failed","error":"offline","files":[
            {"state":"done","total":50},
            {"state":"downloading","total":100,"bytes":120},
            {"state":"downloading","total":50,"bytes":10},
            {"state":"downloading","bytes":1000}
        ]});
        assert_eq!(
            importing(&job),
            Some(json!({"state":"failed","error":"offline","files":4,"ready":1,"share":0.8}))
        );
        assert_eq!(importing(&json!({"state":"done"})), None);
    }
}
