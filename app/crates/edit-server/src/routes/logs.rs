//! The log, the timings and what a problem report reads (routes.ts, log_read.ts `routes`):
//!
//!   GET  /api/logs?since=                 {lines}: the Logs window, the lines after `since` (ms)
//!   POST /api/logs/reveal                 the log file shown in the file manager
//!   GET  /api/host/logs?since=&level=&area=&grep=&job=&lines=   `edit logs`: {matched, lines, job, notes, entries}
//!   GET  /api/diagnostics                 what a problem report needs from the server
//!   POST /api/diagnostics/client          {level, message}: the UI's own problems, in the same log
//!   POST /api/diagnostics/timings         {timings: [{name, ms: [..]}]}: the window's playback timings, as "ui: <name>"
//!   GET  /api/trace/open                  {spans}: the spans open now
//!   GET  /api/trace/timeline?id=&since=&width=   `edit timeline`: {job: null} or the job, rows, where, text
//!   GET  /api/trace/timings?since=&category=&name=   `edit timings`: {jobs, stages}
//!   GET  /api/reports · /api/reports/latest   the team's problem reports (an admin's)
//!
//! Only signed-in admins can read another Mac's shipped logs and timings or the team's reports.
//! Resolve names against latest reports before reading any cached chunks in this Edit home.
//! What leaves through the tunnel goes through `diag::for_team`, as what's sent does (`through_the_door`).

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use regex::Regex;
use serde_json::{json, Value};

use crate::config::current_build;
use crate::diag;
use crate::files::now_ms;
use crate::http::body::Body;
use crate::http::error::{bad, failed, ApiResult};
use crate::log_read::{self, LogQuery};
use crate::routes::blocking;
use crate::trace;
use crate::trace_read::{self, Filter};
use crate::App;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/logs", get(logs))
        .route("/api/logs/reveal", post(reveal))
        .route("/api/host/logs", get(host_logs))
        .route("/api/diagnostics", get(diagnostics))
        .route("/api/diagnostics/client", post(client_log))
        .route("/api/diagnostics/timings", post(client_timings))
        .route("/api/trace/open", get(trace_open))
        .route("/api/trace/timeline", get(timeline))
        .route("/api/trace/timings", get(timings))
        .route("/api/reports", get(reports))
        .route("/api/reports/latest", get(latest_reports))
        .route_layer(axum::middleware::from_fn(through_the_door))
}

/// An answer to someone at another computer says what Edit was doing and nothing else of this one.
async fn through_the_door(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let away = request
        .extensions()
        .get::<crate::tunnel::ThroughDoor>()
        .is_some();
    let response = next.run(request).await;
    if !away {
        return response;
    }
    let status = response.status();
    let told = match axum::body::to_bytes(response.into_body(), usize::MAX).await {
        Ok(bytes) => blocking(move || {
            serde_json::from_slice::<Value>(&bytes)
                .ok()
                .map(diag::value_for_team)
        })
        .await
        .ok()
        .flatten(),
        Err(_) => None,
    };
    match told {
        Some(value) => (status, Json(value)).into_response(),
        None => failed("Edit couldn't read its own log.").into_response(),
    }
}

type Asked = Query<HashMap<String, String>>;

/// `Number(text) || 0`, as the Bun server reads a number in a query.
fn number(text: Option<&String>) -> f64 {
    text.and_then(|text| {
        let text = text.trim();
        if text.is_empty() {
            Some(0.0)
        } else {
            text.parse::<f64>().ok()
        }
    })
    .filter(|value| value.is_finite())
    .unwrap_or(0.0)
}

async fn logs(Query(query): Asked) -> Response {
    let since = number(query.get("since"));
    let lines: Vec<diag::Line> = diag::lines(2000)
        .into_iter()
        .filter(|line| line.at as f64 > since)
        .collect();
    Json(json!({ "lines": lines })).into_response()
}

/// Shows `path` in the file manager: Finder on a Mac, the desktop's file manager (or its folder) elsewhere.
fn show_in_files(path: &std::path::Path) -> bool {
    let ran = |command: &str, args: &[&str]| {
        std::process::Command::new(command)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    };
    let shown = path.to_string_lossy();
    if cfg!(target_os = "macos") {
        return ran("open", &["-R", &shown]);
    }
    let uri: String = shown
        .split('/')
        .map(|part| {
            part.bytes()
                .map(|byte| match byte {
                    b'A'..=b'Z'
                    | b'a'..=b'z'
                    | b'0'..=b'9'
                    | b'-'
                    | b'_'
                    | b'.'
                    | b'!'
                    | b'~'
                    | b'*'
                    | b'('
                    | b')' => char::from(byte).to_string(),
                    other => format!("%{other:02X}"),
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/");
    let item = format!("['file://{}']", uri.replace('\'', "%27"));
    ran(
        "gdbus",
        &[
            "call",
            "--session",
            "--dest",
            "org.freedesktop.FileManager1",
            "--object-path",
            "/org/freedesktop/FileManager1",
            "--method",
            "org.freedesktop.FileManager1.ShowItems",
            &item,
            "",
        ],
    ) || ran(
        "xdg-open",
        &[&path.parent().map_or_else(
            || shown.to_string(),
            |dir| dir.to_string_lossy().into_owned(),
        )],
    )
}

async fn reveal(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let path = app.store.home().join("logs").join("edit.log");
    if !blocking(move || show_in_files(&path)).await? {
        return Err(failed("couldn't open a file browser on this machine"));
    }
    Ok(Json(json!({ "ok": true })).into_response())
}

/// `since=` as a time back from now; `fallback` ms back when it isn't given (`None`: from the start).
fn since(query: &HashMap<String, String>, fallback: Option<u64>) -> ApiResult<u64> {
    let now = now_ms();
    match query.get("since") {
        None => Ok(fallback.map_or(0, |back| now.saturating_sub(back))),
        Some(given) => log_read::duration(given)
            .map(|back| now.saturating_sub(back))
            .ok_or_else(|| bad(format!("since={given} isn't a time: 30m, 2h, 1d, 1w"))),
    }
}

const MAC_BACK_MS: u64 = 7 * 86_400_000;

fn named_mac(name: &str, macs: &[String]) -> ApiResult<String> {
    log_read::named_mac(name, macs).map_err(bad)
}

async fn mac_of(app: &App, query: &HashMap<String, String>) -> ApiResult<Option<String>> {
    let Some(name) = query.get("mac").filter(|name| !name.is_empty()) else {
        return Ok(None);
    };
    let status = app.accounts.status_json();
    if status.get("signed_in") != Some(&Value::Bool(true)) {
        return Err(bad(log_read::NOT_SIGNED_IN));
    }
    if status.get("admin") != Some(&Value::Bool(true)) {
        let who = status
            .pointer("/person/email")
            .and_then(Value::as_str)
            .unwrap_or("this sign-in");
        return Err(bad(format!(
            "{who} isn't an admin: only an admin reads another computer's log"
        )));
    }
    let prefix = "edit/reports/latest/";
    let objects = app
        .cloud
        .list(prefix)
        .await
        .map_err(|error| bad(error.message().to_owned()))?;
    let macs: Vec<_> = objects
        .iter()
        .filter_map(|object| log_read::report_machine(&object.key))
        .collect();
    named_mac(name, &macs).map(Some)
}

async fn shipped(
    app: &App,
    mac: &str,
    from: u64,
    ending: &str,
) -> ApiResult<Vec<std::path::PathBuf>> {
    let dir = app.store.home().join("reports-inbox/logs").join(mac);
    crate::log_ship::pull(app, crate::log_ship::LOGS, mac, from, &dir, ending)
        .await
        .map_err(bad)
}

async fn read_spans(
    app: &App,
    mac: Option<&str>,
    from: u64,
) -> ApiResult<Vec<crate::trace::SpanRecord>> {
    if let Some(mac) = mac {
        let paths = shipped(app, mac, from, ".timings.gz").await?;
        return blocking(move || log_read::sent_spans(&paths))
            .await?
            .map_err(bad);
    }
    let home = app.store.home().to_path_buf();
    blocking(move || log_read::spans(&home, from)).await
}

async fn remote_logs(app: &App, mac: &str, asked: LogQuery) -> ApiResult<log_read::Picked> {
    let job = if let Some(named) = asked.job.clone() {
        let all = read_spans(app, Some(mac), asked.from).await?;
        let machine = mac.to_owned();
        Some(
            blocking(move || log_read::find_job(&all, &named, Some(&machine)))
                .await?
                .map_err(bad)?,
        )
    } else {
        None
    };
    let from = job.as_ref().map_or(asked.from, |job| job.1.from);
    let paths = shipped(app, mac, from, ".log.gz").await?;
    log_read::require_logs(&paths, mac, from).map_err(bad)?;
    blocking(move || log_read::sent_logs(&paths, &asked, job))
        .await?
        .map_err(bad)
}

async fn host_logs(State(app): State<Arc<App>>, Query(query): Asked) -> ApiResult<Response> {
    let mac = mac_of(&app, &query).await?;
    let wanted = |name: &str| query.get(name).cloned();
    let lines = number(query.get("lines"));
    let asked = LogQuery {
        // A job's lines: from its start.
        from: since(
            &query,
            if query.contains_key("job") {
                mac.as_ref().map(|_| MAC_BACK_MS)
            } else {
                Some(2 * 3_600_000)
            },
        )?,
        level: wanted("level"),
        area: wanted("area"),
        grep: wanted("grep"),
        job: wanted("job"),
        limit: if lines >= 1.0 { lines as usize } else { 500 },
    };
    let picked = if let Some(mac) = mac {
        remote_logs(&app, &mac, asked).await?
    } else {
        let home = app.store.home().to_path_buf();
        blocking(move || log_read::logs(&home, &asked))
            .await?
            .map_err(bad)?
    };
    let mut answer = serde_json::to_value(&picked).unwrap_or(Value::Null);
    if let Some(map) = answer.as_object_mut() {
        map.insert(
            "entries".to_owned(),
            serde_json::to_value(log_read::entries(&picked.lines)).unwrap_or(Value::Null),
        );
    }
    Ok(Json(answer).into_response())
}

/// The first line `<tool> -version` says, or `None` when it can't be run.
fn tool_version(tool: &std::ffi::OsStr) -> Option<String> {
    let output = std::process::Command::new(tool)
        .arg("-version")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    Some(
        text.split('\n')
            .next()
            .unwrap_or("")
            .trim_end_matches('\r')
            .to_owned(),
    )
}

async fn diagnostics(State(app): State<Arc<App>>) -> ApiResult<Response> {
    // Looking for the packaged copy also touches the disk. Do that on the same worker as -version.
    let ffmpeg = blocking(|| {
        let tool = crate::config::tool("ffmpeg");
        let origin = if std::path::Path::new(&tool).is_absolute() {
            "shipped with Edit"
        } else {
            "from PATH"
        };
        tool_version(&tool).map(|version| format!("{version} ({origin})"))
    })
    .await?;
    Ok(Json(json!({
        "ffmpeg": ffmpeg,
        "home": app.store.home(),
        "lines": diag::lines(400),
        "machine": app.machine,
        "os": format!("{} {}", diag::os_name(), diag::arch_name()),
        "timings": diag::timings(),
        "uptime": diag::human(diag::uptime()),
        "version": current_build(),
        // The agent's setup comes with the agent panel.
        "claude": null,
    }))
    .into_response())
}

async fn client_log(request: axum::extract::Request) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let level = body.required_string("level")?;
    let message: String = body
        .required_string("message")?
        .chars()
        .take(2000)
        .collect();
    match level.as_str() {
        "error" => diag::error("ui", &message),
        "warn" => diag::warn("ui", &message),
        _ => diag::info("ui", &message),
    }
    Ok(Json(json!({ "ok": true })).into_response())
}

async fn client_timings(request: axum::extract::Request) -> ApiResult<Response> {
    static NAME: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"^(preview|script preview): [\w ,()]{1,80}$").ok());
    let body = Body::read(request).await?;
    let list = match body.value("timings")? {
        Some(Value::Array(list)) => list,
        _ => Vec::new(),
    };
    for one in list.iter().take(40) {
        let (Some(name), Some(Value::Array(samples))) =
            (one.get("name").and_then(Value::as_str), one.get("ms"))
        else {
            continue;
        };
        if !NAME.as_ref().is_some_and(|re| re.is_match(name)) {
            continue;
        }
        for sample in samples.iter().take(200).filter_map(Value::as_f64) {
            if sample.is_finite() && (0.0..=3_600_000.0).contains(&sample) {
                diag::record("ui", &format!("ui: {name}"), sample, None);
            }
        }
    }
    Ok(Json(json!({ "ok": true })).into_response())
}

async fn trace_open() -> ApiResult<Response> {
    let spans = blocking(|| {
        trace::flush();
        trace::open_records()
    })
    .await?;
    Ok(Json(json!({ "spans": spans })).into_response())
}

async fn timeline(State(app): State<Arc<App>>, Query(query): Asked) -> ApiResult<Response> {
    let id = query
        .get("id")
        .filter(|id| !id.trim().is_empty())
        .cloned()
        .ok_or_else(|| {
            bad("id= names the job: an export's or turn's id, a task id, a job key or a project")
        })?;
    let mac = mac_of(&app, &query).await?;
    let from = since(&query, mac.as_ref().map(|_| MAC_BACK_MS))?;
    let width = query.get("width").map_or(100.0, |width| {
        width.trim().parse::<f64>().unwrap_or(f64::NAN)
    });
    let width = if width.is_finite() && width >= 40.0 {
        width as usize
    } else {
        100
    };
    let all = read_spans(&app, mac.as_deref(), from).await?;
    let answer = blocking(move || match trace_read::timeline(&all, &id) {
        None => json!({ "job": null }),
        Some(line) => log_read::timeline_answer(&line, width),
    })
    .await?;
    Ok(Json(answer).into_response())
}

async fn timings(State(app): State<Arc<App>>, Query(query): Asked) -> ApiResult<Response> {
    let mac = mac_of(&app, &query).await?;
    let from = since(&query, Some(86_400_000))?;
    let filter = Filter {
        since: Some(from),
        category: query.get("category").cloned(),
        name: query.get("name").cloned(),
    };
    let all = read_spans(&app, mac.as_deref(), from).await?;
    let found = blocking(move || trace_read::stats(&all, &filter)).await?;
    Ok(Json(found).into_response())
}

/// The team's problem reports of the last `days` (7 unless said), an admin's to read (problem_reports.rs).
async fn reports(State(app): State<Arc<App>>, Query(query): Asked) -> ApiResult<Response> {
    let days = query
        .get("days")
        .and_then(|days| days.trim().parse::<f64>().ok())
        .filter(|days| days.is_finite())
        .unwrap_or(7.0);
    if !app.accounts.status().signed_in() {
        return Err(bad(crate::problem_reports::ADMINS_ONLY));
    }
    let pulled = crate::problem_reports::pull(&app, days.max(0.0) as u64)
        .await
        .map_err(bad)?;
    Ok(Json(json!({ "reports": pulled })).into_response())
}

/// Every Mac's latest report, whether it's on or not.
async fn latest_reports(State(app): State<Arc<App>>) -> ApiResult<Response> {
    if !app.accounts.status().signed_in() {
        return Err(bad(crate::problem_reports::ADMINS_ONLY));
    }
    let pulled = crate::problem_reports::latest(&app).await.map_err(bad)?;
    Ok(Json(json!({ "reports": pulled })).into_response())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn remote_names_prefer_exact_slugs_and_reject_ambiguous_or_missing_matches() {
        let names = ["studio", "studio-pro", "edit-pro"].map(str::to_owned);
        assert_eq!(named_mac("Studio", &names).unwrap(), "studio");
        assert_eq!(named_mac("dio pro", &names).unwrap(), "studio-pro");
        assert_eq!(
            named_mac("pro", &names).unwrap_err().message,
            "pro could be studio-pro or edit-pro"
        );
        assert_eq!(
            named_mac("unknown", &[]).unwrap_err().message,
            "no computer called unknown has sent a report: none have"
        );
    }
}
