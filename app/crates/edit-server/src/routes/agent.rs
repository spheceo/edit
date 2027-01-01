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
//!   POST /api/projects/{id}/agent/pause · resume     {ok, paused}; pause with {over} → {ok, paused: false, first}
//!   POST /api/projects/{id}/agent/queue/{qid}/cancel {ok, cancelled}
//!   POST /api/projects/{id}/agent/queue/{qid}/steer  {ok}: the turn stopped and that message sent in its place
//!   GET  /api/host/agents                            the turns running here and the ones waiting (`edit agents`)
//!
//! A message sent again with the same `send_id` (its answer lost on the way) gets the first one's answer, not a
//! second message.

use crate::fields::WriteFields as _;
use crate::http::host::QueryParams as _;
use crate::http::{Reply, Target};
use std::sync::Arc;

use axum::body::Body as AxumBody;
use axum::extract::{Request, State};
use axum::http::{header, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Map, Value};

use crate::agent::{self, chat, models::ModelChoice, pictures, slots};
use crate::http::body::Body;
use crate::http::error::{bad, bad_if, failed, not_found, ApiError, ApiResult};
use crate::stop::By;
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
fn chat_key(id: &str, query: &Uri) -> ApiResult<String> {
    match query.param("chat").filter(|sub| !sub.is_empty()) {
        Some(sub) => agent::sub_key(id, &sub).map_err(bad),
        None => Ok(id.to_owned()),
    }
}

/// The agent edits the project: a cloud project needs this machine's lock (423 without it).
async fn may_write(app: &Arc<App>, id: &str) -> ApiResult<()> {
    agent::may_write(app, id).await.map_err(ApiError::locked)
}

async fn status(State(app): State<Arc<App>>) -> Response {
    Json(agent::status(&app).await).into_response()
}

async fn claude_setup(State(app): State<Arc<App>>) -> Response {
    Json(agent::setup(&app, None)).into_response()
}

async fn claude_action(State(app): State<Arc<App>>, body: Body) -> Reply {
    let action = body.required_string("action")?;
    if !["diagnose", "repair", "login", "cancel"].contains(&action.as_str()) {
        return Err(bad("action: expected diagnose, repair, login or cancel"));
    }
    Ok(Json(agent::setup(&app, Some(&action))).into_response())
}

async fn models(State(app): State<Arc<App>>, uri: Uri) -> Reply {
    let refresh = uri
        .param("refresh")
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
async fn pick_model(State(app): State<Arc<App>>, request: Request) -> Reply {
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
            merged.put_value("model", model);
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

async fn chat_route(Target(app, id): Target, uri: Uri) -> Reply {
    here(&app, &id)?;
    let key = chat_key(&id, &uri)?;
    Ok(Json(agent::chat_json(&app, &key).await).into_response())
}

crate::re!(SEND_ID, r"^[\w-]{1,100}$");

async fn send(Target(app, id): Target, request: Request) -> ApiResult<Json<Value>> {
    let here = sent_here(&request);
    let body = Body::read(request).await?;
    let text = body.required_string("text")?;
    let attachments = body.string("attachments")?;
    let effort = body.string("effort")?;
    let model = body.string("model")?;
    let playhead = body.string("playhead")?;
    let send_id = body.string("send_id")?;
    let said = text.trim().to_owned();
    bad_if(said.is_empty(), "say something")?;
    // A model or effort named (`edit do --model --effort`) is one Claude Code takes here: refused now, never once the
    // turn starts.
    if let Some(refused) = agent::check_turn(&app, model.as_deref(), effort.as_deref(), &id).await {
        return Err(bad(refused));
    }
    let _sending = if let Some(token) = send_id.as_deref() {
        if !SEND_ID
            .as_ref()
            .is_some_and(|pattern| pattern.is_match(token))
        {
            return Err(bad(
                "send_id is up to 100 letters, digits, dashes and underscores",
            ));
        }
        // Concurrent retries wait for the first answer or the one-minute deadline.
        // Cancellation of either future drops its place in line.
        let guard = tokio::time::timeout(
            std::time::Duration::from_secs(60),
            app.agent.sending_ids.lock((id.clone(), token.to_owned())),
        )
        .await
        .map_err(|_| failed("that message is still being taken; try again"))?;
        if app.store.load(&id).await.is_some() {
            agent::ensure_loaded(&app, &id).await;
            if let Some(before) = app.agent.sent_before(&id, token) {
                return Ok(Json(taken_json(before)));
            }
        }
        Some(guard)
    } else {
        None
    };
    let attached = chat::read_attached(attachments.as_deref()).map_err(bad)?;
    may_write(&app, &id).await?;
    let item = chat::Queued {
        model,
        effort,
        send_id,
        playhead: playhead
            .and_then(|frame| frame.trim().parse::<f64>().ok())
            .filter(|frame| frame.is_finite()),
        attachments: (!attached.is_empty()).then_some(attached),
        ..chat::Queued::new(said)
    };
    let queued = agent::message(&app, &id, item, here)
        .await
        .map_err(failed)?;
    Ok(Json(taken_json(queued.map(|item| json!(item)))))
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

fn taken_json(queued: Option<Value>) -> Value {
    match queued {
        Some(queued) => json!({ "ok": true, "queued": queued }),
        None => json!({ "ok": true }),
    }
}

/// A picture in Edit's chat: kept by content, so it never changes; one shown on another computer comes from the
/// cloud.
async fn picture(Target(app, (id, name)): Target<(String, String)>) -> Reply {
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

async fn stop(Target(app, id): Target, by: By, uri: Uri) -> Reply {
    let key = chat_key(&id, &uri)?;
    let dropped = agent::stop(&app, &key, true, true, &by).await;
    Ok(Json(json!({ "ok": true, "dropped": dropped })).into_response())
}

/// `over`: the edit goes on on another computer, so the pause here ends with nothing started.
async fn pause(Target(app, id): Target, request: Request) -> Reply {
    let over = Body::optional(request).await?.boolean("over")? == Some(true);
    let id = app
        .store
        .resolve_async(Some(&id))
        .await
        .map_err(|_| not_found("no such project"))?;
    if over {
        let first = agent::hand_over(&app, &id).await;
        return Ok(Json(json!({ "ok": true, "paused": false, "first": first })).into_response());
    }
    crate::update_paused::leave_paused(&app, &id);
    agent::pause(&app, &id).await.map_err(failed)?;
    Ok(Json(json!({ "ok": true, "paused": true })).into_response())
}

async fn resume(Target(app, id): Target) -> Reply {
    let id = app
        .store
        .resolve_async(Some(&id))
        .await
        .map_err(|_| not_found("no such project"))?;
    agent::resume(&app, &id).await.map_err(failed)?;
    Ok(Json(json!({ "ok": true, "paused": false })).into_response())
}

async fn cancel_queued(Target(app, (id, qid)): Target<(String, String)>) -> Reply {
    here(&app, &id)?;
    agent::ensure_loaded(&app, &id).await;
    let cancelled = agent::cancel_queued(&app, &id, &qid);
    Ok(Json(json!({ "ok": true, "cancelled": cancelled })).into_response())
}

async fn steer(Target(app, (id, qid)): Target<(String, String)>) -> Reply {
    here(&app, &id)?;
    may_write(&app, &id).await?;
    agent::steer(&app, &id, &qid).await.map_err(failed)?;
    Ok(Json(json!({ "ok": true })).into_response())
}

async fn host_agents(State(app): State<Arc<App>>) -> Response {
    Json(slots::host_agents(&app)).into_response()
}
