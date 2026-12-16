//! The window's and the page's own calls around the editor (routes.ts
//! `setup`, window_focus.ts, presence.ts, memory.ts, memory_record.ts,
//! folder_access.ts):
//!
//!   GET  /fonts/{file}               a bundled font, kept a year
//!   GET  /api/setup                  {checks: [{fix, id, ok, title, why}]}: FFmpeg, Claude Code, Chrome
//!   GET  /api/access                 {waiting: [{root, name, since}]}: places the system is asking about
//!   GET  /api/window/next            the window's long poll (25 s): {focus, notices, badge?, icon?, open?, quit?, relaunch?, build}
//!   POST /api/notifications/reopen   {reopening: false}: nothing here reopens a notification's page
//!   POST /api/presence               {ok: true}: the window was used now
//!   GET  /api/memory                 {low: false} or {low: true, critical, app}
//!   GET  /api/memory/record          the memory record: now, peak, snapshot, isolation, estimates

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, RawQuery, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::config::BUILD;
use crate::http::error::{not_found, ApiResult};
use crate::http::host::query_param;
use crate::routes::blocking;
use crate::window::Asking;
use crate::App;

/// How long a setup check's command may take.
const CHECK_TIME: Duration = Duration::from_secs(10);

/// Chrome where its installers put it (broll.ts `CHROMES`; never Ubuntu's snap Chromium).
const CHROMES: [&str; 8] = [
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    "/opt/google/chrome/chrome",
    "/usr/bin/google-chrome-stable",
    "/usr/bin/google-chrome",
    "/usr/bin/chromium",
    "/usr/bin/microsoft-edge",
];

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/fonts/{file}", get(font))
        .route("/api/setup", get(setup))
        .route("/api/access", get(access))
        .route("/api/window/next", get(window_next))
        .route("/api/notifications/reopen", post(reopen))
        .route("/api/presence", post(presence))
        .route("/api/memory", get(memory))
        .route("/api/memory/record", get(memory_record))
}

async fn font(Path(file): Path<String>) -> ApiResult<Response> {
    let bytes =
        edit_render::text::bundled_font_bytes(&file).ok_or_else(|| not_found("no such font"))?;
    let kind = if file.ends_with(".otf") {
        "font/otf"
    } else {
        "font/ttf"
    };
    Ok((
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        bytes,
    )
        .into_response())
}

/// Whether `argv` runs and exits 0 within the check's time (blocking).
fn runs(argv: &[&str]) -> bool {
    let argv: Vec<String> = argv.iter().map(|one| (*one).to_owned()).collect();
    crate::process::run(&argv, CHECK_TIME).is_ok_and(|output| output.status.success())
}

async fn setup(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let ffmpeg = tokio::task::spawn_blocking(|| {
        let tool = crate::config::tool("ffmpeg").to_string_lossy().into_owned();
        runs(&[&tool, "-version"])
    });
    let chrome = tokio::task::spawn_blocking(|| {
        CHROMES
            .iter()
            .any(|path| crate::files::is_file(std::path::Path::new(path)))
    });
    let ffmpeg = ffmpeg.await.unwrap_or(false);
    let chrome = chrome.await.unwrap_or(false);
    // Claude Code as the agent panel sees it (agent.rs `status`, claude.rs).
    let agent = crate::agent::status(&app).await;
    let ready = agent.get("ready").and_then(Value::as_bool) == Some(true);
    let logged_out = agent.get("state").and_then(Value::as_str) == Some("logged_out");
    Ok(Json(json!({ "checks": [
        {
            "fix": "curl -fsSL https://raw.githubusercontent.com/spheceo/edit/main/install.sh | sh",
            "id": "ffmpeg",
            "ok": ffmpeg,
            "title": "FFmpeg",
            "why": "Importing footage, previews and export. Reinstalling Edit brings it back.",
        },
        {
            "fix": if logged_out { "claude auth login" } else { "curl -fsSL https://claude.ai/install.sh | bash && claude auth login" },
            "id": "claude",
            "ok": ready,
            "title": if logged_out { "Claude Code sign-in" } else { "Claude Code" },
            "why": "The agent panel (on your own Claude plan or API key).",
        },
        {
            "fix": "https://www.google.com/chrome/",
            "id": "chrome",
            "ok": chrome,
            "title": "Google Chrome (or Chromium)",
            "why": "Map shots and research.",
        },
    ] }))
    .into_response())
}

async fn access(State(app): State<Arc<App>>) -> Response {
    Json(json!({ "waiting": app.platform.access.waiting() })).into_response()
}

async fn window_next(State(app): State<Arc<App>>, RawQuery(query): RawQuery) -> Response {
    let query = query.unwrap_or_default();
    let asking = Asking {
        build: query_param(&query, "build").filter(|build| !build.is_empty()),
        badge: query_param(&query, "badge").and_then(|badge| badge.parse().ok()),
        icon: query_param(&query, "icon"),
        busy: !app.exports.running().is_empty(),
    };
    // Answered at once when the server stops, so the stop doesn't wait out the poll.
    let answer = tokio::select! {
        answer = app.platform.window.next(asking, BUILD) => answer,
        () = app.platform.closing() => crate::window::Answer::default(),
    };
    let mut value = serde_json::to_value(answer).unwrap_or_else(|_| json!({}));
    if let Value::Object(map) = &mut value {
        map.insert("build".to_owned(), Value::String(BUILD.to_owned()));
    }
    Json(value).into_response()
}

async fn reopen() -> Response {
    Json(json!({ "reopening": false })).into_response()
}

async fn presence(State(app): State<Arc<App>>) -> Response {
    app.platform.used();
    Json(json!({ "ok": true })).into_response()
}

async fn memory(State(app): State<Arc<App>>) -> Response {
    Json(app.platform.memory.answer().await).into_response()
}

async fn memory_record(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let record = Arc::clone(&app.platform.record);
    let view = blocking(move || record.view()).await?;
    Ok((StatusCode::OK, Json(view)).into_response())
}
