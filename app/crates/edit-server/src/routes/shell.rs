//! The window's and the page's own calls around the editor (routes.ts
//! `setup`, window_focus.ts, presence.ts, memory.ts, memory_record.ts,
//! folder_access.ts):
//!
//!   GET  /fonts/{file}               a bundled font, kept a year
//!   GET  /api/setup                  {checks: [{fix, id, ok, title, why}]}: FFmpeg, Claude Code, Chrome
//!   GET  /api/access                 {waiting: [{root, name, since}]}: places the system is asking about
//!   GET  /api/window/next            the window's long poll (25 s): {focus, notices, badge?, icon?, show?, open?, quit?, relaunch?, build}
//!   POST /api/notifications/reopen   {reopening}: Turn on in Edit's Linux Chrome profile
//!   POST /api/presence               {ok: true}: the window was used now
//!   GET  /api/memory                 {low: false} or {low: true, critical, app}; app is null through the tunnel
//!   GET  /api/memory/record          the memory record: now, peak, snapshot, isolation, estimates

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Extension, Path, RawQuery, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::config::current_build;
use crate::http::error::{not_found, ApiResult};
use crate::http::host::query_param;
use crate::routes::blocking;
use crate::tunnel::ThroughDoor;
use crate::window::Asking;
use crate::App;

/// How long a setup check's command may take.
const CHECK_TIME: Duration = Duration::from_secs(10);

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

/// Whether FFmpeg is there. Only a missing or unrunnable file says so: a check that
/// couldn't start it for another reason (too many open files, a busy machine) isn't
/// proof it's gone, and the work that needs it says that reason itself.
fn ffmpeg_present() -> bool {
    let tool = crate::config::tool("ffmpeg").to_string_lossy().into_owned();
    present(crate::process::run(
        &[tool, "-version".to_owned()],
        CHECK_TIME,
    ))
}

fn present(ran: std::io::Result<crate::process::Output>) -> bool {
    match ran {
        Ok(output) => output.status.success(),
        Err(error) => !matches!(
            error.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
        ),
    }
}

async fn setup(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let ffmpeg = tokio::task::spawn_blocking(ffmpeg_present);
    // Research and map shots can also use Edit's signed Headless Shell on macOS.
    let browsers = Arc::clone(&app.effects.browsers);
    let chrome = tokio::task::spawn_blocking(move || browsers.has_chrome());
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
        show: query_param(&query, "show"),
        busy: !app.exports.running().is_empty(),
    };
    // Answered at once when the server stops, so the stop doesn't wait out the poll.
    let answer = tokio::select! {
        answer = app.platform.window.next(asking, current_build()) => answer,
        () = app.platform.closing() => crate::window::Answer::default(),
    };
    let mut value = serde_json::to_value(answer).unwrap_or_else(|_| json!({}));
    if let Value::Object(map) = &mut value {
        map.insert(
            "build".to_owned(),
            Value::String(current_build().to_owned()),
        );
    }
    Json(value).into_response()
}

/// The CLI owns Chrome. Its per-child socket accepts one local path and
/// acknowledges a matching live child before the window closes.
async fn request_reopen(profile: &std::path::Path, port: u16, path: &str) -> Option<bool> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    if path.len() > 4096
        || !path.starts_with('/')
        || path.starts_with("//")
        || path.contains('\\')
        || path.chars().any(char::is_control)
    {
        return None;
    }
    let lock = tokio::fs::read_link(profile.join("SingletonLock"))
        .await
        .ok()?;
    let pid = lock.to_str()?.rsplit_once('-')?.1.parse::<u32>().ok()?;
    let mut stream =
        tokio::net::UnixStream::connect(profile.join(format!(".notifications-{port}-{pid}")))
            .await
            .ok()?;
    // SAFETY: geteuid has no preconditions.
    if stream.peer_cred().ok()?.uid() != unsafe { libc::geteuid() } {
        return None;
    }
    stream.write_all(path.as_bytes()).await.ok()?;
    stream.shutdown().await.ok()?;
    Some(stream.read_u8().await.ok()? == b'1')
}

async fn reopen(State(app): State<Arc<App>>, request: axum::extract::Request) -> Response {
    let mut reopening = false;
    if request
        .extensions()
        .get::<crate::http::host::LocalWindow>()
        .is_some()
    {
        let body = axum::body::to_bytes(request.into_body(), 8192)
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        let path = body
            .as_ref()
            .and_then(|v| v.get("path"))
            .and_then(Value::as_str)
            .unwrap_or("/");
        reopening = matches!(
            tokio::time::timeout(
                Duration::from_secs(2),
                request_reopen(&app.store.home().join("window"), app.port(), path)
            )
            .await,
            Ok(Some(true))
        );
    }
    Json(json!({ "reopening": reopening })).into_response()
}

async fn presence(State(app): State<Arc<App>>) -> Response {
    app.platform.used();
    Json(json!({ "ok": true })).into_response()
}

/// Which other app holds the most is for the person at this computer only, never through the tunnel.
fn memory_answer(mut answer: Value, away: bool) -> Value {
    if let Some(app) = answer.get_mut("app").filter(|_| away) {
        *app = Value::Null;
    }
    answer
}

async fn memory(State(app): State<Arc<App>>, away: Option<Extension<ThroughDoor>>) -> Response {
    let answer = app.platform.memory.answer().await;
    Json(memory_answer(answer, away.is_some())).into_response()
}

async fn memory_record(
    State(app): State<Arc<App>>,
    away: Option<Extension<ThroughDoor>>,
) -> ApiResult<Response> {
    let record = Arc::clone(&app.platform.record);
    let view = blocking(move || {
        let view = record.view();
        if away.is_some() {
            crate::diag::value_for_team(view)
        } else {
            view
        }
    })
    .await?;
    Ok((StatusCode::OK, Json(view)).into_response())
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_biggest_app_is_named_only_at_the_computer() {
        let low = json!({ "low": true, "critical": false, "app": { "name": "Chat", "bytes": 5 } });
        assert_eq!(memory_answer(low.clone(), false), low);
        assert_eq!(
            memory_answer(low, true),
            json!({ "low": true, "critical": false, "app": null })
        );
        assert_eq!(
            memory_answer(json!({ "low": false }), true),
            json!({ "low": false })
        );
    }

    #[test]
    fn only_a_missing_ffmpeg_reads_as_missing() {
        use std::io::{Error, ErrorKind};
        assert!(!super::present(Err(Error::from(ErrorKind::NotFound))));
        assert!(!super::present(Err(Error::from(
            ErrorKind::PermissionDenied
        ))));
        // EMFILE: the check couldn't start it, which says nothing of FFmpeg.
        assert!(super::present(Err(Error::from_raw_os_error(24))));
        assert!(super::present(Err(Error::from(ErrorKind::TimedOut))));
    }

    use super::*;

    #[tokio::test]
    async fn only_an_attached_window_can_acknowledge_a_reopen() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = tempfile::tempdir().unwrap();
        assert!(request_reopen(dir.path(), 7700, "/p/test").await.is_none());
        std::os::unix::fs::symlink("localhost-123", dir.path().join("SingletonLock")).unwrap();
        let listener =
            tokio::net::UnixListener::bind(dir.path().join(".notifications-7700-123")).unwrap();
        assert!(request_reopen(dir.path(), 7700, "//other.test")
            .await
            .is_none());
        let receive = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut path = String::new();
            stream.read_to_string(&mut path).await.unwrap();
            assert_eq!(path, "/p/test");
            stream.write_all(b"1").await.unwrap();
        };
        let (answer, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(request_reopen(dir.path(), 7700, "/p/test"), receive)
        })
        .await
        .unwrap();
        assert_eq!(answer, Some(true));
    }
}
