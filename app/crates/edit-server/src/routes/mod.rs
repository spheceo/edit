//! The HTTP API, by area. Every route answers as the Bun server's does
//! (routes.ts, host.ts, waits.ts, http/server.ts), field for field, so the
//! page and the `edit` command can't tell which server they're talking to.

pub mod accounts;
pub mod agent;
pub mod channels;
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
        .merge(crate::app_icon::routes())
}

/// Runs file and CPU work off the async workers; a panic in it answers 500.
pub async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> ApiResult<T> {
    tokio::task::spawn_blocking(work).await.map_err(|error| {
        failed(format!(
            "this request crashed ({error}); this is a bug in Edit"
        ))
    })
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
    let live = app
        .store
        .get(id)
        .ok_or_else(|| not_found("no such project"))?;
    if let Some(why) = app.store.unavailable(id) {
        return Err(crate::http::error::ApiError::new(
            StatusCode::FORBIDDEN,
            why,
        ));
    }
    Ok(live)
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
