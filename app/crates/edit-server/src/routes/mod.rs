//! The HTTP API, by area. Every route answers as the Bun server's does
//! (routes.ts, host.ts, waits.ts, http/server.ts), field for field, so the
//! page and the `edit` command can't tell which server they're talking to.

pub mod accounts;
pub mod agent;
pub mod channels;
pub(crate) mod chat_queue;
pub mod clean;
pub mod cloud;
pub(crate) mod devices;
pub mod effects;
pub mod exports;
pub mod hearing;
pub mod host;
pub mod host_ops;
pub mod ideas;
pub mod local;
pub mod logs;
pub mod media;
pub mod playback;
pub mod projects;
pub mod reviews;
pub mod script;
pub mod scripts;
pub mod shell;
pub mod streams;
pub mod thumbnails;
pub(crate) mod transfers;
pub mod waits;
pub mod youtube;

use std::sync::Arc;

use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;

use crate::http::error::{failed, not_found, ApiResult};
use crate::store::Live;
use crate::App;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .merge(projects::routes())
        .merge(agent::routes())
        .merge(chat_queue::routes())
        .merge(exports::routes())
        .merge(playback::routes())
        .merge(host::routes())
        .merge(streams::routes())
        .merge(logs::routes())
        .merge(waits::routes())
        .merge(shell::routes())
        .merge(host_ops::routes())
        .merge(local::routes())
        .merge(accounts::routes())
        .merge(channels::routes())
        .merge(youtube::routes())
        .merge(media::routes())
        .merge(transfers::routes())
        .merge(clean::routes())
        .merge(effects::routes())
        .merge(cloud::routes())
        .merge(hearing::routes())
        .merge(script::routes())
        .merge(crate::script_agent::routes())
        .merge(crate::script_handoff::routes())
        .merge(scripts::routes())
        .merge(crate::mcp::routes())
        .merge(crate::edit_notes::routes())
        .merge(reviews::routes())
        .merge(crate::languages::routes())
        .merge(crate::subtitles_tools::routes())
        .merge(crate::speaker_captions::routes())
        .merge(crate::watch::routes())
        .merge(ideas::routes())
        .merge(thumbnails::routes())
        .merge(crate::folders::routes())
        .merge(crate::local_files::routes())
        .merge(crate::take_voice::routes())
        .merge(crate::project_state::routes())
        .merge(crate::teaching_read::routes())
        .merge(crate::lessons_export::routes())
        .merge(crate::asked_before::routes())
        .merge(crate::app_icon::routes())
        .merge(crate::show_in::routes())
        .merge(crate::bots::routes())
}

/// Runs file and CPU work off the async workers; a panic in it answers 500.
pub async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> ApiResult<T> {
    crate::spawn_blocking(work).await.map_err(request_failure)
}

fn request_failure(error: impl std::fmt::Display) -> crate::http::error::ApiError {
    failed(format!(
        "this request crashed ({error}); this is a bug in Edit"
    ))
}

/// JSON text answered as it is.
pub fn raw_json(status: StatusCode, text: String) -> Response {
    (status, [(header::CONTENT_TYPE, "application/json")], text).into_response()
}

/// `{rev, project}`, the project as saved.
pub fn live_json(live: &Live) -> Response {
    raw_json(
        StatusCode::OK,
        format!(r#"{{"rev":{},"project":{}}}"#, live.rev, live.json),
    )
}

/// The project, or 404 "no such project"; 403 when it's of a kind the signed-in person can't work on (hidden, not
/// read-only: kinds.rs).
pub fn live_or_404(app: &App, id: &str) -> ApiResult<Live> {
    accessible(app, app.store.get(id))
}

pub(crate) async fn load_or_404(app: &App, id: &str) -> ApiResult<Live> {
    accessible(app, read_project(app, id).await?)
}

pub(crate) async fn read_project(app: &App, id: &str) -> ApiResult<Option<Live>> {
    app.store.read_live(id).await.map_err(request_failure)
}

fn accessible(app: &App, live: Option<Live>) -> ApiResult<Live> {
    let live = live.ok_or_else(|| not_found("no such project"))?;
    if let Some(why) = app.store.unavailable_of(&live.project) {
        return Err(crate::http::error::ApiError::forbidden(why));
    }
    Ok(live)
}

/// Use the same path segment for permission checks and folder access as the handler.
pub(crate) fn project_in_path(pattern: &str, path: &str) -> Option<String> {
    if !pattern.starts_with("/api/projects/{id}") {
        return None;
    }
    let segment = path.strip_prefix("/api/projects/")?.split('/').next()?;
    Some(crate::http::uri::decode_segment(segment))
}

/// Before every `/api/projects/{id}/…` route: a project the signed-in person
/// may not work on (kinds.rs) is refused here, in one place, so a chat, its
/// playback or its exports never answer for a project hidden from them, even
/// one cached here from before their permissions changed.
pub async fn project_guard(
    axum::extract::State(app): axum::extract::State<Arc<App>>,
    matched: Option<axum::extract::MatchedPath>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let pattern = matched
        .as_ref()
        .map_or("", axum::extract::MatchedPath::as_str);
    let who = app.accounts.who();
    if who == crate::accounts::who::Who::Nobody && work_of_the_team(pattern) {
        return crate::http::error::ApiError::new(
            StatusCode::UNAUTHORIZED,
            "Sign in to Edit first.",
        )
        .into_response();
    }
    if let Some(reason) = app.storage.pause().filter(|_| {
        !matches!(pattern, "/api/bots/drives" | "/api/health" | "/api/status")
            && !pattern.starts_with("/api/accounts/")
            && !pattern.starts_with("/api/auth/")
    }) {
        return (
            StatusCode::LOCKED,
            axum::Json(serde_json::json!({"error":reason,"storage_paused":true})),
        )
            .into_response();
    }
    let Some(id) = project_in_path(pattern, request.uri().path()) else {
        return next.run(request).await;
    };
    if app.cloud_projects.someone_elses(&id, &who) {
        return crate::http::error::ApiError::forbidden("Someone else signed out here with changes to this that aren't in the cloud yet. They need to sign in here once.",
        )
        .into_response();
    }
    if !app.store.restricted() {
        return next.run(request).await;
    }
    let live = match read_project(&app, &id).await {
        Ok(live) => live,
        Err(error) => return error.into_response(),
    };
    if let Some(why) = live.and_then(|live| app.store.unavailable_of(&live.project)) {
        return crate::http::error::ApiError::forbidden(why).into_response();
    }
    next.run(request).await
}

/// The routes that read or change the team's work: nobody's once this Edit is signed out.
fn work_of_the_team(pattern: &str) -> bool {
    [
        "/api/projects",
        "/api/script",
        "/api/ideas",
        "/api/thumbnails",
        "/api/exports",
        "/api/library",
        "/api/writer",
        "/api/effects",
        "/api/agent",
        "/api/cloud",
        "/api/footage",
        "/api/channels",
        "/api/groups",
        "/mcp",
    ]
    .iter()
    .any(|start| pattern.starts_with(start))
}

/// Whether an export of `project` (from exports.json) may be shown, fetched,
/// copied or deleted by the signed-in person: never one of a hidden project.
pub fn export_allowed(app: &App, project: &str) -> bool {
    !app.store.restricted() || app.store.unavailable(project).is_none()
}

/// A five-letter name for a project id that's easy to type (short_id.ts): the first 25 bits of its sha256, base32.
pub fn short_id(id: &str) -> String {
    use sha2::{Digest, Sha256};
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let digest = Sha256::digest(id.as_bytes());
    let bits = digest
        .iter()
        .take(4)
        .fold(0_u32, |bits, byte| (bits << 8) | u32::from(*byte));
    (0..5)
        .map(|at| {
            let index = usize::try_from((bits >> (27 - at * 5)) & 31).unwrap_or(0);
            char::from(ALPHABET.get(index).copied().unwrap_or(b'a'))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_project_is_one_path_segment_even_with_a_nested_route() {
        let pattern = "/api/projects/{id}/media/{file}";
        assert_eq!(
            project_in_path(pattern, "/api/projects/cut%2D1/media/name").as_deref(),
            Some("cut-1")
        );
        assert_eq!(
            project_in_path("/api/projects/{id}", "/api/projects/a+b").as_deref(),
            Some("a+b")
        );
        assert_eq!(project_in_path("/api/projects", "/api/projects"), None);
    }

    #[test]
    fn short_ids_are_five_base32_letters() {
        let short = short_id("p1794436996566-38");
        assert_eq!(short.len(), 5);
        assert!(short
            .chars()
            .all(|char| "abcdefghijklmnopqrstuvwxyz234567".contains(char)));
        // As the Bun server's short_id.ts names them.
        assert_eq!(short, "kx7jh");
        assert_eq!(short_id("abc"), "xj4bn");
    }
}
