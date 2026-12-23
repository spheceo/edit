//! The agent panel's routes (media_tools.ts, project_state.ts), answered as the Bun server answers them:
//!
//!   GET  /api/agent                                  Claude Code's status ({ready, state, …}) plus the optional CLI providers' readiness, `{ready: false}` failing
//!   GET  /api/agent/claude · POST {action}           Claude Code's setup: its status, or diagnose|repair|login|cancel
//!   GET  /api/agent/models?refresh=                  Claude Code's models, as the model menu lists them
//!   GET  /api/models · PUT                           the person's pick: {revision, effort, edit_effort} or {project, model}
//!   GET  /api/projects/{id}/agent?chat=              the chat (the project's own, or a sub-agent's)
//!   POST /api/projects/{id}/agent                    {text, attachments?, effort?, model?, playhead?, send_id?}
//!   GET  /api/projects/{id}/chat-pictures/{name}     a picture in the chat, kept by content (a year's cache)
//!   POST /api/projects/{id}/agent/stop?chat=         {ok, dropped}: the turn stopped, its queue dropped
//!   POST /api/projects/{id}/agent/pause · resume     {ok, paused}
//!   POST /api/projects/{id}/agent/queue/{qid}/cancel {ok, cancelled}
//!   POST /api/projects/{id}/agent/queue/{qid}/steer  {ok}: the turn stopped and that message sent in its place
//!   GET  /api/host/agents                            the turns running here and the ones waiting (`edit agents`)
//!
//! A message sent again with the same `send_id` (its answer lost on the way) gets the first one's answer, not a
//! second message.

use std::sync::Arc;
use std::sync::LazyLock;

use axum::body::Body as AxumBody;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::agent::{self, chat, context, models::ModelChoice, pictures, slots};
use crate::http::body::Body;
use crate::http::error::{bad, failed, not_found, ApiError, ApiResult};
use crate::http::host::query_param;
use crate::App;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/agent", get(status))
        .route("/api/agent/claude", get(claude_setup).post(claude_action))
        .route("/api/agent/models", get(models))
        .route("/api/models", get(model_choice).put(pick_model))
        .route("/api/projects/{id}/agent", get(chat_route).post(send))
        .route("/api/projects/{id}/chat-pictures/{name}", get(picture))
        .route("/api/projects/{id}/agent/stop", post(stop))
        .route("/api/projects/{id}/agent/pause", post(pause))
        .route("/api/projects/{id}/agent/resume", post(resume))
        .route(
            "/api/projects/{id}/agent/queue/{qid}/cancel",
            post(cancel_queued),
        )
        .route("/api/projects/{id}/agent/queue/{qid}/steer", post(steer))
        .route("/api/host/agents", get(host_agents))
}

fn here(app: &App, id: &str) -> ApiResult<()> {
    if app.store.get(id).is_some() {
        Ok(())
    } else {
        Err(not_found("no such project"))
    }
}

/// The chat a request names: the project's own, or one of its sub-agents' (`?chat=review`).
fn chat_key(id: &str, query: Option<&str>) -> ApiResult<String> {
    match query
        .and_then(|query| query_param(query, "chat"))
        .filter(|sub| !sub.is_empty())
    {
        Some(sub) => agent::sub_key(id, &sub).map_err(bad),
        None => Ok(id.to_owned()),
    }
}

/// The agent edits the project: a cloud project needs this machine's lock (423 without it).
async fn may_write(app: &Arc<App>, id: &str) -> ApiResult<()> {
    agent::may_write(app, id)
        .await
        .map_err(|why| ApiError::new(StatusCode::LOCKED, why))
}

async fn status(State(app): State<Arc<App>>) -> Response {
    Json(agent::status(&app).await).into_response()
}

async fn claude_setup(State(app): State<Arc<App>>) -> Response {
    Json(agent::setup(&app, None)).into_response()
}

async fn claude_action(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let action = body.required_string("action")?;
    if !["diagnose", "repair", "login", "cancel"].contains(&action.as_str()) {
        return Err(bad("action: expected diagnose, repair, login or cancel"));
    }
    Ok(Json(agent::setup(&app, Some(&action))).into_response())
}

async fn models(State(app): State<Arc<App>>, RawQuery(query): RawQuery) -> ApiResult<Response> {
    let refresh = query
        .as_deref()
        .and_then(|query| query_param(query, "refresh"))
        .is_some_and(|given| given == "true" || given == "1");
    agent::models(&app, refresh)
        .await
        .map(|value| Json(value).into_response())
        .map_err(failed)
}

async fn model_choice(State(app): State<Arc<App>>) -> Response {
    Json(app.agent.choice().json()).into_response()
}

/// `{revision, effort, edit_effort}` merged into the pick, or `{project, model}`: that project's own model.
async fn pick_model(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let bytes = axum::body::to_bytes(request.into_body(), crate::http::body::BODY_LIMIT)
        .await
        .map_err(|_| bad("expected {revision, effort}"))?;
    let given: Value =
        serde_json::from_slice(&bytes).map_err(|_| bad("expected {revision, effort}"))?;
    let Value::Object(mut given) = given else {
        return Err(bad("expected {revision, effort}"));
    };
    let project = given.remove("project");
    let model = given.remove("model");
    given.remove("projects");
    let current = app.agent.choice();
    let saved = match project {
        Some(project) => {
            let (Some(project), Some(model)) = (
                project.as_str().filter(|one| !one.is_empty()),
                model.as_ref().and_then(Value::as_str),
            ) else {
                return Err(bad("expected {project, model}"));
            };
            current.with_project_pick(project, model)
        }
        None => {
            let mut merged = match current.json() {
                Value::Object(map) => map,
                _ => Map::new(),
            };
            if let Some(model) = model {
                merged.insert("model".to_owned(), model);
            }
            merged.extend(given);
            ModelChoice::read(&Value::Object(merged))
        }
    };
    let answer = saved.json();
    let home = Arc::clone(&app);
    crate::routes::blocking(move || home.agent.save_choice(saved)).await?;
    agent::choice_changed(&app);
    Ok(Json(answer).into_response())
}

async fn chat_route(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> ApiResult<Response> {
    here(&app, &id)?;
    let key = chat_key(&id, query.as_deref())?;
    Ok(Json(agent::chat_json(&app, &key).await).into_response())
}

/// A send already being taken with this id lets go of it when done, whatever happened.
struct Sending<'a> {
    app: &'a App,
    key: String,
}

impl Drop for Sending<'_> {
    fn drop(&mut self) {
        self.app.agent.drop_send_id(&self.key);
    }
}

static SEND_ID: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^[\w-]{1,100}$").ok());

async fn send(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let here = sent_here(&request);
    let body = Body::read(request).await?;
    let text = body.required_string("text")?;
    let attachments = body.string("attachments")?;
    let effort = body.string("effort")?;
    let model = body.string("model")?;
    let playhead = body.string("playhead")?;
    let send_id = body.string("send_id")?;
    let said = text.trim().to_owned();
    if said.is_empty() {
        return Err(bad("say something"));
    }
    // A model or effort named (`edit do --model --effort`) is one Claude Code takes here: refused now, never once the
    // turn starts.
    if let Some(refused) = agent::check_turn(&app, model.as_deref(), effort.as_deref(), &id).await {
        return Err(bad(refused));
    }
    let given = Given {
        said,
        attachments,
        effort,
        model,
        playhead,
        here,
    };
    let Some(send_id) = send_id else {
        return take_message(&app, &id, given, None)
            .await
            .map(|taken| Json(taken).into_response());
    };
    if !SEND_ID
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(&send_id))
    {
        return Err(bad(
            "send_id is up to 100 letters, digits, dashes and underscores",
        ));
    }
    let key = format!("{id}\n{send_id}");
    // The same message already on its way (its first answer lost): wait for it to be in the chat, then answer as it.
    let mut waited = 0;
    while !app.agent.take_send_id(&key) {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        waited += 1;
        if waited > 1200 {
            return Err(failed("that message is still being taken; try again"));
        }
    }
    let _sending = Sending {
        app: &app,
        key: key.clone(),
    };
    if app.store.get(&id).is_some() {
        agent::ensure_loaded(&app, &id).await;
        if let Some(before) = app.agent.sent_before(&id, &send_id) {
            return Ok(Json(taken_json(before)).into_response());
        }
    }
    take_message(&app, &id, given, Some(send_id))
        .await
        .map(|taken| Json(taken).into_response())
}

/// Whether a request was made on this computer, by Edit's own page or command: not one the tunnel let in (a person
/// elsewhere, an admin, a bot), nor one passed on to the loopback port or addressed to this computer by a network name.
fn sent_here(request: &Request) -> bool {
    const PASSED_ON: [&str; 6] = [
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-host",
        "x-real-ip",
        "cf-connecting-ip",
        "tailscale-user-login",
    ];
    let extensions = request.extensions();
    let headers = request.headers();
    extensions.get::<crate::tunnel::ThroughDoor>().is_none()
        && extensions.get::<crate::tunnel::Caller>().is_none()
        && !PASSED_ON.iter().any(|name| headers.contains_key(*name))
        && headers
            .get(axum::http::header::HOST)
            .and_then(|host| host.to_str().ok())
            .and_then(crate::http::host::authority)
            .is_some_and(|(host, _)| {
                matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]")
                    || host.ends_with(".localhost")
            })
}

struct Given {
    said: String,
    attachments: Option<String>,
    effort: Option<String>,
    model: Option<String>,
    playhead: Option<String>,
    here: bool,
}

fn taken_json(queued: Option<Value>) -> Value {
    match queued {
        Some(queued) => json!({ "ok": true, "queued": queued }),
        None => json!({ "ok": true }),
    }
}

/// The person's message taken into the chat: sent now, or (a turn running) queued.
async fn take_message(
    app: &Arc<App>,
    id: &str,
    given: Given,
    send_id: Option<String>,
) -> ApiResult<Value> {
    // Files attached to it, already in the project: a JSON list, as the fields here are strings.
    let attached = chat::read_attached(given.attachments.as_deref()).map_err(bad)?;
    may_write(app, id).await?;
    // Sent from the editor: where its playhead is, read to the agent with the message.
    let playhead = given
        .playhead
        .and_then(|frame| frame.trim().parse::<f64>().ok())
        .filter(|frame| frame.is_finite());
    // One that will queue (a turn running) reads its context when it goes, not now.
    let read = if app.agent.running(id) {
        String::new()
    } else {
        context::message_context(app, id, playhead, true).await
    };
    let queued = agent::message(
        app,
        id,
        &given.said,
        given.model,
        given.effort,
        &read,
        attached,
        playhead,
        send_id,
        given.here,
    )
    .await
    .map_err(failed)?;
    Ok(taken_json(queued.map(|queued| {
        serde_json::to_value(queued).unwrap_or(Value::Null)
    })))
}

/// A picture in Edit's chat: kept by content, so it never changes; one shown on another computer comes from the
/// cloud.
async fn picture(
    State(app): State<Arc<App>>,
    Path((id, name)): Path<(String, String)>,
) -> ApiResult<Response> {
    let valid = !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '-');
    if !valid {
        return Err(not_found("No such picture."));
    }
    let folder = app.store.uploads_dir(&id).join(pictures::CHAT_PICTURES);
    let kept = {
        let (folder, name) = (folder.clone(), name.clone());
        crate::routes::blocking(move || pictures::kept_picture(&folder, &name)).await?
    };
    let file = match kept {
        Some(file) => Some(file),
        None => pictures::fetch_picture(&app, &id, &folder, &name).await,
    };
    let file = file.ok_or_else(|| not_found("No such picture."))?;
    let bytes = tokio::fs::read(&file)
        .await
        .map_err(|_| not_found("No such picture."))?;
    let mime = match file.extension().and_then(|one| one.to_str()).unwrap_or("") {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => "application/octet-stream",
    };
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, mime),
            (
                header::CACHE_CONTROL,
                "private, max-age=31536000, immutable",
            ),
        ],
        AxumBody::from(bytes),
    )
        .into_response())
}

async fn stop(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> ApiResult<Response> {
    let key = chat_key(&id, query.as_deref())?;
    let dropped = agent::stop(&app, &key, true, true).await;
    Ok(Json(json!({ "ok": true, "dropped": dropped })).into_response())
}

async fn pause(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let id = app
        .store
        .resolve(Some(&id))
        .map_err(|_| not_found("no such project"))?;
    agent::pause(&app, &id).await.map_err(failed)?;
    Ok(Json(json!({ "ok": true, "paused": true })).into_response())
}

async fn resume(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let id = app
        .store
        .resolve(Some(&id))
        .map_err(|_| not_found("no such project"))?;
    agent::resume(&app, &id).await.map_err(failed)?;
    Ok(Json(json!({ "ok": true, "paused": false })).into_response())
}

async fn cancel_queued(
    State(app): State<Arc<App>>,
    Path((id, qid)): Path<(String, String)>,
) -> ApiResult<Response> {
    here(&app, &id)?;
    agent::ensure_loaded(&app, &id).await;
    let cancelled = agent::cancel_queued(&app, &id, &qid);
    Ok(Json(json!({ "ok": true, "cancelled": cancelled })).into_response())
}

async fn steer(
    State(app): State<Arc<App>>,
    Path((id, qid)): Path<(String, String)>,
) -> ApiResult<Response> {
    here(&app, &id)?;
    may_write(&app, &id).await?;
    agent::steer(&app, &id, &qid).await.map_err(failed)?;
    Ok(Json(json!({ "ok": true })).into_response())
}

async fn host_agents(State(app): State<Arc<App>>) -> Response {
    Json(slots::host_agents(&app)).into_response()
}
