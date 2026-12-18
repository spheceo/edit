//! The `edit` command's and the window's asks of the server itself (host.ts):
//!
//!   POST /api/host/mode         {on} → {host}: host mode on or off (`edit host on|off`, its own process)
//!   POST /api/host/stop         → {stopping, pid, home}: the window quits first, the server 300 ms later
//!   POST /api/host/open         {path} → {shown}: a page of Edit's brought up in the window
//!   GET  /api/host/cache        what the cache holds by area and by project, and why
//!   POST /api/host/cache/clean  {project?, older_than_ms?, need_bytes?} → {files, bytes, kept, held, view}

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::cache_cleanup::CleanAsk;
use crate::files::now_ms;
use crate::http::body::Body;
use crate::http::error::{bad, failed, ApiResult};
use crate::platform::{cache_context, host_on, service};
use crate::routes::blocking;
use crate::App;

/// How long `edit host on|off` may take.
const HOST_COMMAND_TIME: Duration = Duration::from_secs(60);
/// The window goes first; the server this long after.
const STOP_AFTER: Duration = Duration::from_millis(300);

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/host/mode", post(mode))
        .route("/api/host/stop", post(stop))
        .route("/api/host/open", post(open))
        .route("/api/host/cache", get(cache))
        .route("/api/host/cache/clean", post(cache_clean))
}

/// A field as JSON, whatever its type (`None`: not there or unreadable).
fn field(body: &Body, name: &str) -> Option<Value> {
    serde_json::from_str(body.raw(name)?.get()).ok()
}

/// The `edit` command: beside this server's binary, else on PATH.
fn edit_command() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("edit")))
        .filter(|path| path.is_file())
        .or_else(|| crate::process::which("edit"))
}

/// `edit host on|off --home <home> --port <port>`, its last line said when it fails (blocking).
fn run_host_command(home: &std::path::Path, port: u16, what: &str) -> Result<(), String> {
    let program = edit_command()
        .ok_or_else(|| format!("edit host {what}: the edit command isn't installed"))?;
    let argv = vec![
        program.to_string_lossy().into_owned(),
        "host".to_owned(),
        what.to_owned(),
        "--home".to_owned(),
        home.to_string_lossy().into_owned(),
        "--port".to_owned(),
        port.to_string(),
    ];
    let output =
        crate::process::run(&argv, HOST_COMMAND_TIME).map_err(|error| error.to_string())?;
    if output.status.success() {
        return Ok(());
    }
    let said = if output.stderr_text().trim().is_empty() {
        output.stdout_text()
    } else {
        output.stderr_text()
    };
    Err(crate::process::last_line(
        &said,
        &format!("edit host {what} failed ({})", output.status),
    ))
}

async fn mode(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let Some(on) = field(&body, "on").and_then(|on| on.as_bool()) else {
        return Err(bad("on: true or false"));
    };
    let home = app.store.home().to_path_buf();
    if service(&home).is_none() {
        return Err(bad("Running in the background is for a Mac or Linux."));
    }
    let port = app.port();
    let host = blocking(move || {
        run_host_command(&home, port, if on { "on" } else { "off" })?;
        Ok::<bool, String>(host_on(&home))
    })
    .await?
    .map_err(failed)?;
    crate::diag::info(
        "host",
        &format!(
            "host mode turned {} from the window",
            if on { "on" } else { "off" }
        ),
    );
    Ok(Json(json!({ "host": host })).into_response())
}

async fn stop(State(app): State<Arc<App>>) -> Response {
    // The window goes first (it doesn't start the server again, and quits its own once told), then the server.
    app.platform.window.quit();
    let later = Arc::clone(&app);
    tokio::spawn(async move {
        tokio::time::sleep(STOP_AFTER).await;
        crate::diag::info("edit", "asked to stop (edit stop, or Quit)");
        later.platform.ask_stop();
    });
    Json(json!({ "stopping": true, "pid": std::process::id(), "home": app.store.home() }))
        .into_response()
}

async fn open(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    if field(&body, "focus") == Some(Value::Bool(true)) {
        return Ok(Json(json!({ "shown": app.platform.window.show_desktop("") })).into_response());
    }
    let Some(path) = field(&body, "path")
        .and_then(|path| path.as_str().map(str::to_owned))
        .filter(|path| path.starts_with('/'))
    else {
        return Err(bad("path is a page of Edit's, starting with /"));
    };
    Ok(Json(json!({ "shown": app.platform.window.open(&path) })).into_response())
}

async fn cache(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let done = crate::cache_cleanup::Cleaner::done_on_home(&app).await;
    let view = blocking(move || {
        let mut ctx = cache_context(&app);
        ctx.done = done;
        app.platform.cleaner.view(&ctx, now_ms())
    })
    .await?;
    Ok(Json(view).into_response())
}

/// A positive number, as a whole count.
fn positive(value: Option<Value>) -> Option<u64> {
    value
        .and_then(|value| value.as_f64())
        .filter(|value| value.is_finite() && *value > 0.0)
        .map(|value| value as u64)
}

async fn cache_clean(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    // An older client posts nothing: the pass now.
    let json_body = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|kind| kind.to_str().ok())
        .is_some_and(|kind| kind.contains("json"));
    let body = if json_body {
        Some(Body::read(request).await?)
    } else {
        None
    };
    let ask = CleanAsk {
        project: body
            .as_ref()
            .and_then(|body| field(body, "project"))
            .and_then(|project| project.as_str().map(str::to_owned))
            .filter(|project| !project.is_empty()),
        older_than_ms: positive(body.as_ref().and_then(|body| field(body, "older_than_ms"))),
        need_bytes: positive(body.as_ref().and_then(|body| field(body, "need_bytes"))),
    };
    let done = crate::cache_cleanup::Cleaner::done_on_home(&app).await;
    let answer = blocking(move || {
        let mut ctx = cache_context(&app);
        ctx.done = done;
        if let Some(project) = &ask.project {
            if !ctx.names.contains_key(project) {
                return Err(bad(format!("no project {project} here")));
            }
        }
        Ok(app.platform.cleaner.clean_now(&ctx, &ask, now_ms()))
    })
    .await??;
    Ok(Json(answer).into_response())
}
