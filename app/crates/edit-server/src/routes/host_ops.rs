//! The `edit` command's and the window's asks of the server itself (host.ts):
//!
//!   POST /api/host/mode         {on} → {host}: host mode on or off (`edit host on|off`, its own process)
//!   POST /api/host/stop         → {stopping, pid, home}: the window quits first, the server 300 ms later
//!   POST /api/host/open         {path} → {shown}: a page of Edit's brought up in the window
//!   GET  /api/host/cache        what the cache holds by area and by project, and the scripts' footage, and why
//!   POST /api/host/cache/clean  {project?, script?, older_than_ms?, need_bytes?} → {files, bytes, kept, held, view}
//!   GET  /api/storage/space     {bytes, free}: about what Settings > Storage's Free up space would free
//!   POST /api/storage/space     {bytes, free}: frees it (cache_cleanup/by_hand.rs)

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::cache_cleanup::{by_hand, CleanAsk};
use crate::files::now_ms;
use crate::http::body::Body;
use crate::http::error::{bad, failed, ApiResult};
use crate::platform::{cache_context, host_on, service};
use crate::routes::blocking;
use crate::script::storage;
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
        .route("/api/storage/space", get(space).post(free_space))
}

/// A field as JSON, whatever its type (`None`: not there or unreadable).
fn field(body: &Body, name: &str) -> Option<Value> {
    serde_json::from_str(body.raw(name)?.get()).ok()
}

/// The `edit` command: this program's own, else the one on PATH.
fn edit_command() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| edit_of(&exe))
        .or_else(|| crate::process::which("edit"))
}

/// The `edit` that came with the server `exe`: beside it, or in Edit.app's `Contents/Resources` (the server is
/// `Contents/MacOS/edit-window` there). Not found there, Start at login ran whichever `edit` PATH had, so another copy
/// of Edit served from login on, and failed on a Mac without one.
fn edit_of(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let bundled = (dir.file_name()? == "MacOS").then(|| dir.with_file_name("Resources"));
    std::iter::once(dir.to_path_buf())
        .chain(bundled)
        .map(|dir| dir.join("edit"))
        .find(|path| path.is_file())
}

/// `edit host on|off --home <home> --port <port>`, its last line said when it fails (blocking).
fn run_host_command(home: &Path, port: u16, what: &str) -> Result<(), String> {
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
    let host = set_mode(&app, on, "the window").await?;
    Ok(Json(json!({ "host": host })).into_response())
}

/// Whether Edit starts at login and keeps running (host mode), as `by` asked. Answers how it is now.
pub(crate) async fn set_mode(app: &Arc<App>, on: bool, by: &str) -> ApiResult<bool> {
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
            "host mode turned {} from {by}",
            if on { "on" } else { "off" }
        ),
    );
    Ok(host)
}

async fn stop(State(app): State<Arc<App>>) -> Response {
    // The window goes first (it doesn't start the server again, and quits its own once told), then the server.
    app.platform.window.quit();
    let later = Arc::clone(&app);
    tokio::spawn(async move {
        tokio::time::sleep(STOP_AFTER).await;
        crate::diag::info("edit", "asked to stop (edit stop, or Quit)");
        later
            .platform
            .ask_stop("somebody quit Edit (its Quit, or `edit stop`)");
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
        with_scripts(&app, app.platform.cleaner.view(&ctx, now_ms()), &ctx.done)
    })
    .await?;
    Ok(Json(view).into_response())
}

/// The cache's view with the footage each script holds here (blocking).
fn with_scripts(app: &App, mut view: Value, done: &HashSet<String>) -> Value {
    let data = crate::script::data_of(app);
    if let Some(view) = view.as_object_mut() {
        view.insert(
            "scripts".to_owned(),
            json!(storage::held_here(app, &data, done, now_ms())),
        );
    }
    view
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
    let script = body
        .as_ref()
        .and_then(|body| field(body, "script"))
        .and_then(|script| script.as_str().map(str::to_owned))
        .filter(|script| !script.is_empty());
    let done = crate::cache_cleanup::Cleaner::done_on_home(&app).await;
    let answer = blocking(move || {
        let mut ctx = cache_context(&app);
        ctx.done = done;
        if let Some(project) = &ask.project {
            if !ctx.names.contains_key(project) {
                return Err(bad(format!("no project {project} here")));
            }
        }
        let data = crate::script::data_of(&app);
        if let Some(script) = &script {
            if !crate::script::store::ids(&data).contains(script) {
                return Err(bad(format!("no script {script} here")));
            }
            let cleaned = storage::clean_one(&app, &data, script).map_err(bad)?;
            let view = app.platform.cleaner.view(&ctx, now_ms());
            return Ok(json!({
                "files": cleaned.files,
                "bytes": cleaned.bytes,
                "kept": cleaned.kept,
                "held": [],
                "view": with_scripts(&app, view, &ctx.done),
            }));
        }
        let number = |of: &Value, at: &str| of.pointer(at).and_then(Value::as_u64);
        let mut answer = app.platform.cleaner.clean_now(&ctx, &ask, now_ms());
        if ask.project.is_none() {
            // The scripts' footage after the copies, which are the cheaper to have again.
            let free = number(&answer, "/view/free").unwrap_or(0);
            let target = ask
                .need_bytes
                .or_else(|| number(&answer, "/view/keepFree"))
                .unwrap_or(0);
            if ask.need_bytes.is_none_or(|need| free < need) {
                let over = i64::try_from(target.saturating_sub(free)).unwrap_or(i64::MAX);
                let cleaned = storage::clean(&app, &data, &ctx.done, ask.older_than_ms, over);
                let files = number(&answer, "/files").unwrap_or(0) + cleaned.files;
                let bytes = number(&answer, "/bytes").unwrap_or(0) + cleaned.bytes;
                if let Some(fields) = answer.as_object_mut() {
                    fields.insert("files".into(), json!(files));
                    fields.insert("bytes".into(), json!(bytes));
                }
                if let Some(free) = answer.pointer_mut("/view/free") {
                    if cleaned.bytes > 0 {
                        *free = json!(crate::cache_cleanup::free_bytes(&ctx.cache));
                    }
                }
            }
        }
        if let Some(view) = answer.get_mut("view") {
            *view = with_scripts(&app, view.take(), &ctx.done);
        }
        Ok(answer)
    })
    .await??;
    Ok(Json(answer).into_response())
}

async fn space(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let could = by_hand::free_up(&app, true).await.map_err(failed)?;
    Ok(Json(json!(could)).into_response())
}

async fn free_space(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let freed = by_hand::free_up(&app, false).await.map_err(failed)?;
    Ok(Json(json!(freed)).into_response())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn the_edit_command_is_the_one_this_server_came_with() {
        let there = tempfile::tempdir().unwrap();
        let app = there.path().join("Edit.app/Contents");
        for dir in ["MacOS", "Resources"] {
            std::fs::create_dir_all(app.join(dir)).unwrap();
        }
        let window = app.join("MacOS/edit-window");
        assert_eq!(edit_of(&window), None);
        std::fs::write(app.join("Resources/edit"), "").unwrap();
        assert_eq!(edit_of(&window), Some(app.join("Resources/edit")));
        // A folder of programs, as an update unpacks them: beside it.
        std::fs::write(there.path().join("edit"), "").unwrap();
        assert_eq!(
            edit_of(&there.path().join("edit-window")),
            Some(there.path().join("edit"))
        );
    }
}
