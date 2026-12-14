//! A file's words on request (captions_tools.ts `transcribeRoute`): transcription costs money through the relay, so it
//! starts only when asked.
//!
//!   POST /api/projects/{id}/media/{media}/transcribe   → {status}: the file's processing status, its transcript
//!                                                         pending or working
//!
//! The captions package's other routes (`/captions`, `/watch`, `/api/host/channels/{channel}/words`) and the edit in
//! other languages (`/languages`) rest on the speaker captions, the watcher, the subtitles' house words and the
//! translation, which this server doesn't have yet.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::post;
use axum::Router;
use serde_json::json;

use crate::http::error::{bad, not_found, ApiResult};
use crate::routes::raw_json;
use crate::App;

pub fn routes() -> Router<Arc<App>> {
    Router::new().route(
        "/api/projects/{id}/media/{media}/transcribe",
        post(transcribe),
    )
}

async fn transcribe(
    State(app): State<Arc<App>>,
    Path((id, media)): Path<(String, String)>,
) -> ApiResult<Response> {
    let live = app
        .store
        .get(&id)
        .ok_or_else(|| not_found("no such project"))?;
    let media = live
        .project
        .media(&media)
        .ok_or_else(|| not_found("no such media"))?;
    if !media.has_audio {
        return Err(bad(format!("{} has no audio to transcribe", media.name)));
    }
    if media.is_sound_effect() {
        return Err(bad(format!(
            "{} is a sound effect; there's nothing said to transcribe",
            media.name
        )));
    }
    let status = crate::hearing::transcribe(&app, &media.path, media.has_audio, &[], false, false);
    let body = json!({ "status": status });
    Ok(raw_json(
        StatusCode::OK,
        crate::mcp::stable_stringify(&body),
    ))
}
