//! A project's script and research routes (script_tools.ts `routes` and `researchRoutes`):
//!
//!   POST /api/projects/{id}/script                  {url, recording_error?}: the script read, attached, and its import started
//!   POST /api/projects/{id}/narration-hold          {hold?}: the narration held, or let go (`hold: false`)
//!   GET  /api/projects/{id}/script/job              {job, unfinished}
//!   POST /api/projects/{id}/script/job[?recut=true] the import carried on (or the edit laid out again)
//!   GET  /api/projects/{id}/script/pull             what changed in the script Doc since the edit was made
//!   POST /api/projects/{id}/script/pull             {apply?}: the Doc read again; `apply` takes its changed ranges
//!   POST /api/projects/{id}/script/footage          {file, url | skip}: another link for footage, or go on without
//!   POST /api/projects/{id}/script/detach           {detached: {source, blocks}, scripts, rev}: the edit let go of its
//!                                                   script (#195), its clips and media kept, a revision of its own
//!   GET  /api/projects/{id}/research                {articles, collecting, items}
//!   POST /api/projects/{id}/research                {queries, per_query?}: images collected for review
//!   POST /api/projects/{id}/research/{item}         {status, origin}: a found image kept, rejected or new again
//!   GET  /api/projects/{id}/research/{item}/image   the found image (from the cloud the first time on another Mac)

use std::sync::Arc;

use axum::extract::{Path as UrlPath, RawQuery, Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::http::body::{bad_shape, Body};
use crate::http::error::{bad, bad_query, not_found, ApiError, ApiResult};
use crate::routes::live_or_404;
use crate::script::preview;
use crate::{project_script, research, App};

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/projects/{id}/script", post(attach))
        .route("/api/projects/{id}/narration-hold", post(narration_hold))
        .route("/api/projects/{id}/script/job", get(job).post(resume))
        .route(
            "/api/projects/{id}/script/pull",
            get(pull_changes).post(pull),
        )
        .route("/api/projects/{id}/script/footage", post(footage))
        .route("/api/projects/{id}/script/detach", post(detach))
        .route(
            "/api/projects/{id}/research",
            get(research_list).post(research_collect),
        )
        .route("/api/projects/{id}/research/{item}", post(research_review))
        .route(
            "/api/projects/{id}/research/{item}/image",
            get(research_image),
        )
}

/// Whether this machine may change the project now (its cloud lock), asked off the async workers.
async fn may_write(app: &Arc<App>, id: &str) -> ApiResult<Result<(), String>> {
    let (projects, id) = (Arc::clone(&app.cloud_projects), id.to_owned());
    crate::routes::blocking(move || projects.may_write_blocking(&id, false, false)).await
}

fn job_of(app: &App, id: &str) -> Value {
    app.project_scripts.get(id).unwrap_or(Value::Null)
}

/// A JSON body read as `readJson` reads it: none (or not an object) is no fields.
async fn loose(request: Request) -> Value {
    let bytes = axum::body::to_bytes(request.into_body(), crate::http::body::BODY_LIMIT)
        .await
        .unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

/// The script read and attached to the project, its import started.
async fn attach(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let url = body.required_string("url")?;
    let recording_error = body
        .string("recording_error")?
        .filter(|error| !error.is_empty());
    // One script per edit: never over one importing or already laid out (it would double the timeline).
    if app.project_scripts.working(&id) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "a script is importing into this project: wait for it, or make a new project",
        ));
    }
    if let Some(live) = app.store.get(&id) {
        if project_script::laid_out(&live.project) {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "this project already has a script laid out: make a new project for another script, or Re-cut this one",
            ));
        }
        let given = app.store.signed.granted();
        if !crate::kinds::may_edit_on(
            live.project.style,
            live.project.channel.as_deref(),
            given.as_deref(),
        ) {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                crate::kinds::CANT_MAKE,
            ));
        }
    }
    let parsed = preview::read(&app, &url).await.map_err(bad)?;
    let source = url.trim().to_owned();
    let (live, ()) = app
        .store
        .update(&id, "script", move |project| {
            project_script::attach(project, &source, parsed);
            Ok(())
        })
        .map_err(bad)?;
    let prior = recording_error.map(
        |error| json!({"recording_upload_error": error.chars().take(500).collect::<String>()}),
    );
    project_script::start_with(&app, &id, false, prior.as_ref());
    Ok(project_reply(&app, &id, &live))
}

fn project_reply(app: &App, id: &str, live: &crate::store::Live) -> Response {
    let job = job_of(app, id);
    crate::routes::raw_json(
        StatusCode::OK,
        format!(
            r#"{{"job":{job},"project":{},"rev":{}}}"#,
            live.json, live.rev
        ),
    )
}

/// The edit let go of its script (#195: a wrong edit that would otherwise sync back over the script it came from).
/// `project.script` is cleared, with nothing else: its clips, media, captions and voice-overs stay as they are, and the
/// save is a revision of its own (undo brings the script back). A script it was made from no longer names
/// it as its edit, and its import's job is forgotten; the script itself is never touched.
async fn detach(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> ApiResult<Response> {
    live_or_404(&app, &id)?;
    if app.project_scripts.working(&id) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "its script is importing now: wait for it (edit wait import), then detach",
        ));
    }
    may_write(&app, &id)
        .await?
        .map_err(|why| ApiError::new(StatusCode::LOCKED, why))?;
    let worker = Arc::clone(&app);
    let project = id.clone();
    let (live, (source, blocks), scripts) = crate::routes::blocking(move || {
        let (live, detached) = worker.store.update(&project, "script-detach", |project| {
            let Some(script) = project.script.take() else {
                return Err("this project has no script to detach".to_owned());
            };
            Ok((script.source, script.blocks.len()))
        })?;
        worker.project_scripts.forget(&project);
        let scripts = crate::script_handoff::forget_project(worker.store.home(), &project)?;
        crate::diag::info(
            "script",
            &format!(
                "{}: detached from its script ({}, {} blocks); its clips stay",
                live.project.name,
                detached.0.as_deref().unwrap_or("pasted"),
                detached.1
            ),
        );
        Ok::<_, String>((live, detached, scripts))
    })
    .await?
    .map_err(|why| {
        if why == "this project has no script to detach" {
            ApiError::new(StatusCode::CONFLICT, why)
        } else {
            bad(why)
        }
    })?;
    Ok(Json(json!({
        "detached": { "source": source, "blocks": blocks },
        "scripts": scripts,
        "rev": live.rev,
    }))
    .into_response())
}

/// The narration held, or let go: a yes isn't held again by the channel's add-on.
async fn narration_hold(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    request: Request,
) -> ApiResult<Response> {
    live_or_404(&app, &id)?;
    let given = loose(request).await;
    let hold = given.get("hold") != Some(&json!(false));
    let home = app.store.home().to_path_buf();
    let id_done = id.clone();
    crate::routes::blocking(move || {
        if hold {
            project_script::hold(&home, &id_done)
        } else {
            project_script::approve(&home, &id_done)
        }
    })
    .await?
    .map_err(crate::http::error::failed)?;
    Ok(Json(json!({"hold": hold, "ok": true})).into_response())
}

async fn job(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> ApiResult<Response> {
    let live = live_or_404(&app, &id)?;
    Ok(Json(
        json!({"job": job_of(&app, &id), "unfinished": project_script::unfinished(&live.project)}),
    )
    .into_response())
}

/// `?recut=`, read as `#[serde(default)] bool`.
fn recut_of(query: Option<&str>) -> ApiResult<bool> {
    let last = query
        .unwrap_or("")
        .split('&')
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (key == "recut").then_some(value)
        })
        .next_back();
    match last {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(_) => Err(bad_query(
            "recut: provided string was not `true` or `false`",
        )),
    }
}

/// The import carried on, or the edit laid out again (`recut`).
async fn resume(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    RawQuery(query): RawQuery,
) -> ApiResult<Response> {
    let recut = recut_of(query.as_deref())?;
    live_or_404(&app, &id)?;
    may_write(&app, &id)
        .await?
        .map_err(|why| ApiError::new(StatusCode::LOCKED, why))?;
    let live = live_or_404(&app, &id)?;
    if !recut
        && project_script::laid_out(&live.project)
        && !project_script::pending_case(&live.project)
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "this script's import finished: Re-cut to lay it out again",
        ));
    }
    project_script::start(&app, &id, recut);
    Ok(Json(json!({"job": job_of(&app, &id)})).into_response())
}

async fn pull_changes(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
) -> ApiResult<Response> {
    let report = project_script::changes(&app, &id).await.map_err(bad)?;
    Ok(Json(report).into_response())
}

async fn pull(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    request: Request,
) -> ApiResult<Response> {
    let given = loose(request).await;
    let apply = given.get("apply") == Some(&json!(true));
    let report = project_script::pull(&app, &id, apply).await.map_err(bad)?;
    Ok(Json(report).into_response())
}

/// Footage the import couldn't fetch: another link for it (`url`), or go on without it (`skip`).
async fn footage(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    request: Request,
) -> ApiResult<Response> {
    live_or_404(&app, &id)?;
    let given = loose(request).await;
    let file = given
        .get("file")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    may_write(&app, &id).await?.map_err(bad)?;
    if given.get("skip") == Some(&json!(true)) {
        project_script::skip_footage(&app, &id, &file).map_err(bad)?;
    } else if let Some(url) = given.get("url").and_then(Value::as_str) {
        project_script::replace_footage(&app, &id, &file, url).map_err(bad)?;
    } else {
        return Err(bad("give url (another link) or skip: true"));
    }
    Ok(Json(json!({"job": job_of(&app, &id)})).into_response())
}

async fn research_list(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
) -> ApiResult<Response> {
    live_or_404(&app, &id)?;
    let home = app.store.home().to_path_buf();
    let collecting = app.research.collecting(&id);
    let id_read = id.clone();
    let (articles, items) = crate::routes::blocking(move || {
        (
            research::articles(&home, &id_read),
            research::items(&home, &id_read),
        )
    })
    .await?;
    Ok(
        Json(json!({"articles": articles, "collecting": collecting, "items": items}))
            .into_response(),
    )
}

/// Images collected for the project's review, in the background.
async fn research_collect(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let queries = match body.value("queries")? {
        None => return Err(bad_shape("missing field `queries`")),
        Some(Value::Array(list)) => list
            .iter()
            .map(|one| {
                one.as_str()
                    .map(|query| query.trim().to_owned())
                    .ok_or_else(|| {
                        bad_shape(format!(
                            "queries: invalid type: {}, expected a string",
                            crate::http::body::kind_of(one)
                        ))
                    })
            })
            .collect::<ApiResult<Vec<String>>>()?,
        Some(other) => {
            return Err(bad_shape(format!(
                "queries: invalid type: {}, expected a sequence",
                crate::http::body::kind_of(&other)
            )))
        }
    };
    let per_query = body.u64("per_query")?;
    live_or_404(&app, &id)?;
    let queries: Vec<String> = queries
        .into_iter()
        .filter(|query| !query.is_empty())
        .collect();
    if queries.is_empty() {
        return Err(bad("say what to search for"));
    }
    if app.research.collecting(&id) {
        return Err(bad("already collecting images for this project"));
    }
    let per_query = usize::try_from(per_query.unwrap_or(40).clamp(1, 150)).unwrap_or(40);
    let app_run = Arc::clone(&app);
    tokio::spawn(async move {
        if let Err(error) = research::collect(&app_run, &id, &queries, per_query).await {
            crate::diag::warn(
                "research",
                &format!("{id}: collecting images failed: {error}"),
            );
        }
    });
    Ok(Json(json!({"started": true})).into_response())
}

async fn research_review(
    State(app): State<Arc<App>>,
    UrlPath((id, item)): UrlPath<(String, String)>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let status = body.required_string("status")?;
    let origin = body.required_string("origin")?;
    if !["new", "kept", "rejected"].contains(&status.as_str()) {
        return Err(bad("status is new, kept or rejected"));
    }
    let item = research::review_found(&app, &id, &item, &status, &origin)
        .await
        .map_err(bad)?;
    let live = live_or_404(&app, &id)?;
    Ok(crate::routes::raw_json(
        StatusCode::OK,
        format!(
            r#"{{"item":{item},"project":{},"rev":{}}}"#,
            live.json, live.rev
        ),
    ))
}

async fn research_image(
    State(app): State<Arc<App>>,
    UrlPath((id, item)): UrlPath<(String, String)>,
    method: Method,
    headers: HeaderMap,
) -> ApiResult<Response> {
    live_or_404(&app, &id)?;
    let found = research::items(app.store.home(), &id)
        .into_iter()
        .find(|own| own.get("id").and_then(Value::as_str) == Some(item.as_str()))
        .ok_or_else(|| not_found("no such found image"))?;
    let file = std::path::PathBuf::from(found.get("file").and_then(Value::as_str).unwrap_or(""));
    let path = crate::research_cloud::image(&app, &file)
        .await
        .map_err(crate::http::error::failed)?;
    Ok(crate::http::files::serve_file(&method, &headers, path).await)
}
