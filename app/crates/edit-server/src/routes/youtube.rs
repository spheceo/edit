//! The YouTube sign-in from Chrome (youtube_auth.rs): how it stands, turning it on (which reads it once and brings up
//! the Mac's Keychain dialog; a check again is the same call) and off; and what waits on YouTube turning Edit away, for the window's "Waiting on YouTube" chip.
//!
//!   GET  /api/youtube/sign-in         {on, chrome, profile, allowed, problem}
//!   POST /api/youtube/sign-in/check   the same, once turned on: yt-dlp has read the sign-in, or it says why not
//!   POST /api/youtube/sign-in/off     the same, once turned off
//!   GET  /api/youtube/waiting         {waiting: {count, until} | null}

use std::sync::Arc;

use axum::extract::{Extension, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::http::error::{bad, failed, ApiResult};
use crate::routes::blocking;
use crate::{youtube_auth, App};

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/youtube/sign-in", get(sign_in))
        .route("/api/youtube/sign-in/check", post(check))
        .route("/api/youtube/sign-in/off", post(off))
        .route("/api/youtube/waiting", get(waiting))
}

async fn sign_in(State(app): State<Arc<App>>) -> ApiResult<Json<youtube_auth::SignIn>> {
    let home = app.store.home().to_path_buf();
    Ok(Json(blocking(move || youtube_auth::status(&home)).await?))
}

/// Turned on only at the computer itself: it's that person's Chrome, and their Keychain that asks.
async fn check(
    State(app): State<Arc<App>>,
    away: Option<Extension<crate::tunnel::ThroughDoor>>,
) -> ApiResult<Json<youtube_auth::SignIn>> {
    let home = app.store.home().to_path_buf();
    let checked = blocking(move || {
        (away.is_none() || youtube_auth::is_on(&home)).then(|| youtube_auth::turn_on(&home))
    });
    checked.await?.map(Json).ok_or_else(|| {
        bad(format!(
            "Turn on Sign-in from Chrome on {} itself.",
            app.machine
        ))
    })
}

async fn off(State(app): State<Arc<App>>) -> ApiResult<Json<youtube_auth::SignIn>> {
    let home = app.store.home().to_path_buf();
    let off = blocking(move || youtube_auth::turn_off(&home).map(|()| youtube_auth::status(&home)));
    Ok(Json(off.await?.map_err(failed)?))
}

/// The first retry across all parked imports and ideas.
async fn waiting(State(app): State<Arc<App>>) -> Json<Value> {
    Json(json!({ "waiting": app.ideas.downloads.status() }))
}
