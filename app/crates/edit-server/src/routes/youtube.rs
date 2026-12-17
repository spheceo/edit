//! The YouTube sign-in from Chrome (youtube_auth.rs): how it stands, and a check that brings up the Mac's Keychain
//! dialog; and what waits on YouTube turning Edit away, for the window's "Waiting on YouTube" chip.
//!
//!   GET  /api/youtube/sign-in         {chrome, profile, profiles, allowed, problem}
//!   POST /api/youtube/sign-in/check   the same, after yt-dlp has tried to read the sign-in
//!   GET  /api/youtube/waiting         {waiting: {count, until} | null}

use std::sync::Arc;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::http::error::ApiResult;
use crate::routes::blocking;
use crate::{youtube_auth, App};

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/youtube/sign-in", get(sign_in))
        .route("/api/youtube/sign-in/check", post(check))
        .route("/api/youtube/waiting", get(waiting))
}

async fn sign_in() -> ApiResult<Json<youtube_auth::SignIn>> {
    Ok(Json(blocking(youtube_auth::status).await?))
}

async fn check(State(app): State<Arc<App>>) -> ApiResult<Json<youtube_auth::SignIn>> {
    let home = app.store.home().to_path_buf();
    Ok(Json(blocking(move || youtube_auth::check(&home)).await?))
}

/// The first retry across all parked imports and ideas.
async fn waiting(State(app): State<Arc<App>>) -> Json<Value> {
    Json(json!({ "waiting": app.ideas.downloads.status() }))
}
