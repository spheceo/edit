//! The server's own side for the `edit` command (host.ts, routes.ts `health`):
//! who answers and what it's busy with, its projects with short ids, and the
//! job table.
//!
//!   GET  /api/health             {machine, name: "edit", version, busy}
//!   GET  /api/host/status        what `edit status` shows (Slice 1's honest defaults for what isn't here yet)
//!   GET  /api/host/projects      {projects: [{id, short, name, channel, cloud, here, locked_by, modified_ms, script_source}]}
//!   GET  /api/host/jobs          {jobs: [job + short]}
//!   POST /api/host/jobs/cancel   {key} → {cancelled, ended, kept?}: the work stopped, not only its row crossed off

use std::sync::Arc;

use axum::extract::{RawQuery, Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::config::current_build;
use crate::http::body::Body;
use crate::http::error::{bad, ApiResult};
use crate::http::host::query_param;
use crate::routes::{blocking, short_id};
use crate::App;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/host/status", get(status))
        .route("/api/host/projects", get(projects))
        .route("/api/host/jobs", get(jobs))
        .route("/api/host/jobs/cancel", post(cancel_job))
}

/// What's running now, by job key: the dev server's runner waits for none before a restart.
fn busy(app: &App) -> Vec<String> {
    let mut out: Vec<String> = app
        .exports
        .running()
        .into_iter()
        .map(|id| format!("export:{id}"))
        .collect();
    out.extend(
        app.effects
            .renders
            .busy_projects()
            .into_iter()
            .map(|id| format!("effects:{id}")),
    );
    // Agent turns this run holds in memory (the job table's are their resumer's).
    out.extend(
        app.agent
            .running_projects()
            .into_iter()
            .map(|id| format!("agent:{id}")),
    );
    // scripts importing or written by Claude here: `edit jobs cancel script:<id>` stops either.
    let mut scripts: Vec<String> = app
        .script
        .progress()
        .iter()
        .filter(|one| one.get("queued") != Some(&json!(true)))
        .filter_map(|one| one.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    scripts.extend(
        app.script
            .jobs
            .running_list()
            .into_iter()
            .map(|(id, _, _)| id),
    );
    scripts.sort();
    scripts.dedup();
    out.extend(scripts.into_iter().map(|id| format!("script:{id}")));
    out
}

fn systemd_unit(cgroups: &str) -> Option<&str> {
    let last = cgroups.trim().lines().last()?.rsplit('/').next()?;
    let stem = last.strip_suffix(".service")?;
    if stem
        .strip_prefix("user@")
        .is_some_and(|id| id.parse::<u32>().is_ok())
    {
        None
    } else {
        Some(last)
    }
}

fn started_by(home: &std::path::Path) -> Value {
    let service = crate::platform::service(home);
    let mut unit = if cfg!(target_os = "linux") {
        std::fs::read_to_string("/proc/self/cgroup")
            .ok()
            .and_then(|text| systemd_unit(&text).map(str::to_owned))
    } else {
        std::env::var("XPC_SERVICE_NAME")
            .ok()
            .filter(|name| !name.is_empty() && name != "0" && !name.starts_with("application."))
    };
    let once = service.as_ref().map(|s| {
        if s.systemd {
            format!("{}-once.service", s.name)
        } else {
            format!("{}.once", s.name)
        }
    });
    let how = if std::env::args_os().any(|arg| arg == "--service") {
        unit = unit.or_else(|| service.map(|s| s.name));
        "service"
    } else if once.is_some() && once == unit {
        "start"
    } else if std::env::current_exe()
        .ok()
        .is_some_and(|exe| exe.file_name().is_some_and(|name| name == "edit-window"))
        && std::env::args_os().nth(1).is_none_or(|arg| arg != "serve")
    {
        "app"
    } else if unit.is_some() {
        "unit"
    } else {
        "serve"
    };
    json!({"how":how,"unit":unit})
}

async fn health(State(app): State<Arc<App>>) -> Response {
    Json(json!({ "machine": app.machine, "name": "edit", "version": current_build(), "busy": busy(&app) }))
        .into_response()
}

/// The system's one-minute load.
fn load() -> f64 {
    #[cfg(unix)]
    {
        let mut loads = [0.0_f64; 3];
        // SAFETY: getloadavg writes at most `nelem` doubles into the array we own.
        let got = unsafe { libc::getloadavg(loads.as_mut_ptr(), 1) };
        if got >= 1 {
            return loads.first().copied().unwrap_or(0.0);
        }
    }
    0.0
}

/// This process's resident memory, in bytes.
fn rss() -> u64 {
    #[cfg(target_os = "linux")]
    {
        let pages = std::fs::read_to_string("/proc/self/statm")
            .ok()
            .and_then(|text| {
                text.split_whitespace()
                    .nth(1)
                    .and_then(|pages| pages.parse::<u64>().ok())
            });
        // SAFETY: sysconf only reads a constant of the system.
        let size = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(4096);
        if let Some(pages) = pages {
            return pages * size;
        }
    }
    #[cfg(unix)]
    {
        // SAFETY: getrusage fills the struct we own; zeroed is a valid rusage.
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) } == 0 {
            let peak = u64::try_from(usage.ru_maxrss).unwrap_or(0);
            // macOS says bytes, Linux kilobytes.
            return if cfg!(target_os = "macos") {
                peak
            } else {
                peak * 1024
            };
        }
    }
    0
}

async fn status(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let account = app.accounts.status_json();
    let service = std::env::args_os().any(|arg| arg == "--service");
    let (jobs, host, stale, heavy, gpu) = {
        let app = Arc::clone(&app);
        blocking(move || {
            let jobs = app.jobs.list().iter().filter(|job| job.live()).count();
            let home = app.store.home();
            let host = crate::platform::host_on(home);
            let stale = crate::platform::service(home)
                .filter(|one| !host && one.file.exists())
                .map(|one| one.file);
            let cores = std::thread::available_parallelism().map_or(1, usize::from);
            let heavy = app.scheduler.snapshot(&app).for_status(&app, load(), cores);
            let gpu = edit_engine::gpu::down().map(|since| {
                format!(
                    "GPU not responding since {}. Restart this computer.",
                    crate::events::clock(since)
                )
            });
            (jobs, host, stale, heavy, gpu)
        })
        .await?
    };
    Ok(Json(json!({
        "pid": std::process::id(),
        "build": current_build(),
        "port": app.port(),
        "home": app.store.home(),
        "machine": app.machine,
        "up_ms": u64::try_from(app.started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "host": host,
        "show_in": crate::show_in::read(app.store.home()),
        "os": std::env::consts::OS,
        "tunnel": app.tunnel.reported(),
        "service": service,
        "started": started_by(app.store.home()),
        "stale_unit": stale,
        "window": app.platform.window.attached(),
        "bundle": crate::update::running_bundle(),
        "signed_in": account.get("signed_in"),
        "sign_in_restoring": account.get("restoring"),
        "person": account.get("person").and_then(|v| v.get("email")),
        "admin": account.get("admin"),
        "sign_in_problem": account.get("problem"),
        "sign_in_renewal": account.get("renewal").and_then(|v| v.get("words")),
        "running": busy(&app),
        "jobs": jobs,
        "heavy": heavy,
        "memory": app.platform.record.view(),
        "rss": rss(),
        "gpu": gpu,
        "cache": null,
        "replaced": [],
    }))
    .into_response())
}

async fn projects(State(app): State<Arc<App>>, RawQuery(query): RawQuery) -> ApiResult<Response> {
    let machines = query
        .as_deref()
        .and_then(|query| query_param(query, "machines"))
        .as_deref()
        == Some("1");
    let worker = Arc::clone(&app);
    let mut rows = blocking(move || {
        let app = worker;
        app.store
            .visible()
            .into_iter()
            .map(|one| {
                let mut row = json!({
                    "id": one.id,
                    "short": short_id(&one.id),
                    "name": one.name,
                    "channel": one.channel,
                    "cloud": false,
                    "here": true,
                    "locked_by": null,
                    "modified_ms": one.modified_ms,
                    "script_source": one.script_source,
                });
                // Where each project's footage is, machine by machine, comes with cloud media (Slice 5).
                if let (true, Some(row)) = (machines, row.as_object_mut()) {
                    row.insert("machines".to_owned(), json!([]));
                }
                row
            })
            .collect::<Vec<Value>>()
    })
    .await?;
    // The cloud's projects (Slice 5a): each one's lock and whether it's here, those only there too.
    if app.cloud_projects.on() {
        let listed = crate::cloud_projects::list(&app).await;
        for item in listed
            .get("projects")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
            if id.is_empty() {
                continue;
            }
            let at = rows
                .iter()
                .position(|row| row.get("id").and_then(Value::as_str) == Some(id));
            let local = at.and_then(|at| rows.get(at)).cloned();
            let field = |name: &str| {
                local
                    .as_ref()
                    .and_then(|row| row.get(name))
                    .filter(|value| !value.is_null())
                    .cloned()
            };
            let channel = field("channel").or_else(|| {
                item.get("summary")
                    .and_then(|summary| summary.get("channel"))
                    .filter(|value| value.is_string())
                    .cloned()
            });
            let updated = item.get("updated_ms").and_then(Value::as_u64).unwrap_or(0);
            let modified = local
                .as_ref()
                .and_then(|row| row.get("modified_ms"))
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .max(updated);
            let edited_on = if item.get("updated_here") == Some(&Value::Bool(true)) {
                json!("here")
            } else {
                item.get("updated_by")
                    .filter(|by| by.as_str().is_some_and(|by| !by.is_empty()))
                    .cloned()
                    .unwrap_or(Value::Null)
            };
            let mut row = json!({
                "id": id,
                "short": short_id(id),
                "name": field("name").or_else(|| item.get("name").filter(|name| name.is_string()).cloned()).unwrap_or_else(|| json!(id)),
                "channel": channel,
                "cloud": true,
                "here": local.is_some(),
                "locked_by": item.get("holder").cloned().unwrap_or(Value::Null),
                "modified_ms": if modified == 0 { Value::Null } else { json!(modified) },
                "edited_on": edited_on,
            });
            if let (Some(source), Some(row)) = (field("script_source"), row.as_object_mut()) {
                row.insert("script_source".to_owned(), source);
            }
            if let (true, Some(row)) = (machines, row.as_object_mut()) {
                row.insert("machines".to_owned(), json!([]));
            }
            match at.and_then(|at| rows.get_mut(at)) {
                Some(slot) => *slot = row,
                None => rows.push(row),
            }
        }
        rows.sort_by_key(|row| {
            std::cmp::Reverse(row.get("modified_ms").and_then(Value::as_u64).unwrap_or(0))
        });
    }
    Ok(Json(json!({ "projects": rows })).into_response())
}

async fn jobs(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let rows = blocking(move || {
        let mut rows=app.jobs
            .list()
            .into_iter()
            .map(|job| {
                let progress = (job.kind == "export")
                    .then(|| app.exports.now(&job.project))
                    .flatten()
                    .filter(|now| now.state == "running")
                    .map(|now| now.progress);
                let short = short_id(&job.project);
                let mut row = serde_json::to_value(&job).unwrap_or_else(|_| json!({}));
                if let Some(row) = row.as_object_mut() {
                    if let Some(progress) = progress {
                        row.insert("progress".to_owned(), json!(progress));
                    }
                    row.insert("short".to_owned(), Value::String(short));
                }
                row
            })
            .collect::<Vec<Value>>();
        let mut memory=app.scheduler.snapshot(&app).memory;
        for (project,_,why) in crate::agent::first_prompt::waiting_all(&app) {
            memory.retain(|one| one!=&project);
            if let Some(why)=why {
                rows.push(json!({"key":format!("agent:{project}:first-message"), "kind":"agent","project":project,"state":"waiting","step":"its first message waits for an agent slot","why":why,"updated_ms":crate::files::now_ms(),"short":short_id(&project)}));
            }
        }
        for project in memory {
            rows.push(json!({"key":format!("agent:{project}:memory"), "kind":"agent","project":project,"state":"waiting","step":"an agent turn waits for memory","why":"memory is short here","updated_ms":crate::files::now_ms(),"short":short_id(&project)}));
        }
        rows
    })
    .await?;
    Ok(Json(json!({ "jobs": rows })).into_response())
}

/// The script a key names, when it's one this computer has: `script:<id>` (its import's row, or Claude's work
/// on it) or `script-import:<id>`.
fn script_of(app: &App, key: &str) -> Option<String> {
    let id = key
        .strip_prefix("script:")
        .or_else(|| key.strip_prefix("script-import:"))?;
    // `script:<id>:exact` and the like are other work on the script, ended as their own rows.
    if id.contains(':') {
        return None;
    }
    let data = crate::script::data_of(app);
    crate::script::store::script_dir(&data, id)
        .ok()
        .filter(|dir| dir.join("script.json").is_file())
        .map(|_| id.to_owned())
}

/// Stops the work `key` names and crosses its row off (host.ts `POST /api/host/jobs/cancel`). A script's
/// import (running or in line) and Claude's work on it end at once and the script is marked stopped, so it neither
/// finishes into a build nor comes back after a restart (#202); an export, an agent's turn (`turn:` or `agent:<project>`)
/// and a share stop as their own Stop stops them; work listed beside the table is stopped by what lists it.
async fn cancel_job(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let key = match body.value("key")? {
        Some(Value::String(key)) if !key.is_empty() => key,
        _ => return Err(bad("key: one of those edit jobs lists")),
    };
    if let Some(id) = script_of(&app, &key) {
        let worker = Arc::clone(&app);
        let (asked, script) = (key.clone(), id.clone());
        let stopped = blocking(move || {
            let data = crate::script::data_of(&worker);
            crate::script::imports::stop(&worker, &data, &script, "cancelled from the edit command")
        })
        .await??;
        let ran = stopped.get("import") == Some(&json!(true))
            || stopped.get("claude") == Some(&json!(true));
        app.jobs.note_person_cancel(&asked);
        if !ran && app.jobs.get(&asked).is_none() {
            return Ok(Json(json!({ "cancelled": asked, "ended": true })).into_response());
        }
        crate::diag::info(
            "jobs",
            &format!("{asked} cancelled from the edit command: the script is stopped"),
        );
        let mut kept = Vec::new();
        if stopped.get("import") == Some(&json!(true)) {
            kept.push("its import stopped; Retry on the script starts it again");
        }
        if stopped.get("claude") == Some(&json!(true)) {
            kept.push("Claude stopped on it; what it saved is kept");
        }
        return Ok(
            Json(json!({ "cancelled": asked, "ended": false, "kept": kept.join("; ") }))
                .into_response(),
        );
    }
    // An agent's work on a project, as `/api/health` names it: the chat's Stop.
    if let Some(project) = key.strip_prefix("agent:") {
        if !app.agent.running(project) && app.jobs.get(&key).is_none() {
            return Err(bad(format!("no job {key} (edit jobs lists them)")));
        }
        let dropped = crate::agent::stop(&app, project, true, false).await;
        app.jobs.note_person_cancel(&key);
        crate::diag::info(
            "jobs",
            &format!("{key} cancelled from the edit command: its turn stopped"),
        );
        return Ok(Json(dropped_answer(&key, dropped)).into_response());
    }
    let worker = Arc::clone(&app);
    let asked = key.clone();
    let found = blocking(move || worker.jobs.get(&asked)).await?;
    let Some(job) = found else {
        if app.jobs.crossed_off_recently(&key) {
            return Ok(Json(json!({ "cancelled": key, "ended": true })).into_response());
        }
        // Work listed beside the table: stopped by the module that lists it.
        if let Some(done) = app.jobs.cancel_shown(&key) {
            app.jobs.note_person_cancel(&key);
            crate::diag::info("jobs", &format!("{key} cancelled from the edit command"));
            let mut answer =
                serde_json::to_value(&done).unwrap_or_else(|_| json!({ "cancelled": key }));
            if let Some(fields) = answer.as_object_mut() {
                fields.insert("ended".to_owned(), json!(false));
            }
            return Ok(Json(answer).into_response());
        }
        return Err(bad(format!("no job {key} (edit jobs lists them)")));
    };
    // An ended row cancelled again says so plainly; nothing is stopped twice.
    if !job.live() {
        return Ok(Json(json!({ "cancelled": job.key, "ended": true })).into_response());
    }
    match job.kind.as_str() {
        "export" => {
            app.exports.cancel(&job.project);
        }
        // A turn is stopped as the chat's Stop stops it, its queued messages with it.
        "turn" => {
            let chat = job
                .args
                .get("chat")
                .and_then(Value::as_str)
                .filter(|chat| !chat.is_empty())
                .unwrap_or(&job.project)
                .to_owned();
            let dropped = crate::agent::stop(&app, &chat, true, false).await;
            app.jobs.cancelled(&job.key);
            app.jobs.end(&job.key);
            app.jobs.note_person_cancel(&job.key);
            crate::diag::info(
                "jobs",
                &format!(
                    "{} cancelled from the edit command: its turn stopped",
                    job.key
                ),
            );
            return Ok(Json(dropped_answer(&job.key, dropped)).into_response());
        }
        "share" => {
            crate::reviews::cancel_share(&app, &job.project);
        }
        _ => {}
    }
    blocking(move || {
        // A wait on it (`edit wait <key>`) says it was cancelled, not that it ended well.
        app.jobs.cancelled(&job.key);
        app.jobs.note_person_cancel(&job.key);
        let done = app.jobs.cancel_shown(&job.key);
        app.jobs.end(&job.key);
        crate::diag::info(
            "jobs",
            &format!("{} cancelled from the edit command", job.key),
        );
        let mut answer = done
            .and_then(|done| serde_json::to_value(done).ok())
            .unwrap_or_else(|| json!({ "cancelled": job.key }));
        if let Some(fields) = answer.as_object_mut() {
            fields.insert("ended".to_owned(), json!(false));
        }
        Ok(Json(answer).into_response())
    })
    .await?
}

fn dropped_answer(key: &str, dropped: usize) -> Value {
    let mut answer = json!({ "cancelled": key, "ended": false });
    if dropped > 0 {
        if let Some(fields) = answer.as_object_mut() {
            fields.insert(
                "kept".to_owned(),
                json!(format!(
                    "{dropped} queued message{} dropped with it",
                    if dropped == 1 { "" } else { "s" }
                )),
            );
        }
    }
    answer
}

#[cfg(test)]
mod launch_tests {
    #[test]
    fn the_user_manager_is_not_edits_service() {
        assert_eq!(
            super::systemd_unit("0::/user.slice/user@1000.service"),
            None
        );
        assert_eq!(super::systemd_unit("0::/user.slice/session-7.scope"), None);
        assert_eq!(
            super::systemd_unit("0::/user.slice/user@1000.service/app.slice/edit-once.service\n"),
            Some("edit-once.service")
        );
    }
}
