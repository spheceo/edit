//! What a project has going on, for the `edit` command (project_state.ts, #36, #39, #40): one answer to "how is it
//! doing?" Its import and the questions it asks the person, its agent's turn (and a first message waiting for its
//! import or a free slot), who holds its edit lock, its effects rendering, its export and its share; `edit status` the
//! same for every project in flight. And the CLI's reads of a review (the project a review link is, its notes, read
//! only) and of scripts (listed, resolved by any name, outlined, their review notes).
//!
//!   GET  /api/host/projects/{id}/state         this project's state (`edit project`)
//!   POST /api/host/projects/{id}/answer        {question, value} → {done}: answers one of its questions (`edit answer`)
//!   GET  /api/host/inflight                    {projects}: every project with something going on (`edit status`)
//!   GET  /api/host/review-project?link=        {id, name}: the project a review link (feedback…/r/…) is
//!   GET  /api/host/projects/{id}/feedback      {notes}: its review's notes and the team's own, read only
//!   GET  /api/host/note-project?note=          {id, note}: the project a review note is on
//!   GET  /api/host/scripts[?all=1]      {scripts}: this machine's scripts (and the cloud's with `all`)
//!   POST /api/host/scripts/pull         {ref} → the script, brought down from the cloud when it isn't here
//!   GET  /api/host/scripts/resolve?ref= the script a link, id, short id, prefix or title names
//!   GET  /api/host/scripts/{id}/outline its cut-ins (role, narration) and clips (length, words)
//!   GET  /api/host/scripts/{id}/feedback {script, notes}: its review notes, read only
//!   POST /api/host/scripts/{id}/feedback {note, action: done|unfixed|answer, words, replace?}: one marked (#209)
//!
//! A question is something the app would ask the person and the import waits on (or, laid out already, keeps asking):
//! footage it couldn't fetch (another link for it, or go on without it), an import that stopped (try again). Each has
//! an id that's the same every time it's asked (its file's short id), so `edit answer <p> <id> <value>` finds it.
//! `/api/host/agents` is the agent's (routes/agent.rs).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use axum::extract::{Path as UrlPath, RawQuery, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use edit_core::{ClipContent, Project, ScriptBlock};
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::files::now_ms;
use crate::http::body::Body;
use crate::http::error::{bad, not_found, ApiError, ApiResult};
use crate::http::host::query_param;
use crate::project_script::GONE_WITHOUT_NOTE;
use crate::routes::{blocking, short_id};
use crate::script::preview::review_code;
use crate::script::store as script_store;
use crate::{diag, App};

/// Beside `GONE_WITHOUT_NOTE` on a range the import laid out without by itself, the person not answered yet: why.
pub const UNANSWERED_NOTE: &str = "Laid out without it, the person not answered yet: ";
/// Read routes answer from a snapshot this fresh (#175: `edit project` asked again and again).
const SNAPSHOT: Duration = Duration::from_secs(2);
/// How far back a project's last change still makes it worth a look for `edit status`.
pub(crate) const RECENT_MS: u64 = 3 * 86_400_000;
/// The edit notes' ids, as the team's own notes are told apart from a review's.
const APP_PREFIX: &str = "app:";

type Holders = Option<HashMap<String, (Option<String>, bool)>>;

/// The cloud's locks as last read, by app (a short-lived snapshot).
static HOLDERS: LazyLock<Mutex<HashMap<usize, (Instant, Holders)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/host/projects/{id}/state", get(state_route))
        .route("/api/host/projects/{id}/answer", post(answer_route))
        .route("/api/host/inflight", get(inflight_route))
        .route("/api/host/note-project", get(note_project_route))
        .route("/api/host/review-project", get(review_project_route))
        .route("/api/host/projects/{id}/feedback", get(feedback_route))
        .route("/api/host/scripts", get(scripts_route))
        .route("/api/host/scripts/pull", post(script_pull_route))
        .route("/api/host/scripts/resolve", get(script_resolve_route))
        .route("/api/host/scripts/{id}/outline", get(script_outline_route))
        .route(
            "/api/host/scripts/{id}/feedback",
            get(script_feedback_route).post(script_mark_route),
        )
}

fn pct(fraction: f64) -> String {
    format!("{}%", (fraction.clamp(0.0, 1.0) * 100.0).round())
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn one_space(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ------------------------------------------------------------------------------------------------ questions

/// What a footage file is called in the script: its case and source notes, else its link.
pub fn footage_label(project: &Project, file: &str) -> String {
    let blocks: Vec<(&str, &[String])> = project
        .script
        .iter()
        .flat_map(|script| &script.blocks)
        .filter_map(|block| match block {
            ScriptBlock::Footage {
                file: own,
                url,
                notes,
                ..
            } if own == file => Some((url.as_str(), notes.as_slice())),
            _ => None,
        })
        .collect();
    let notes: Vec<&String> = blocks.iter().flat_map(|(_, notes)| notes.iter()).collect();
    let named = notes.iter().find_map(|note| note.strip_prefix("Source: "));
    static CASE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^Case [^:]+:").ok());
    let case = notes
        .iter()
        .find(|note| CASE.as_ref().is_some_and(|pattern| pattern.is_match(note)))
        .and_then(|note| note.split(':').next());
    let label = [case, named]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    if label.is_empty() {
        blocks
            .first()
            .map_or_else(|| file.to_owned(), |(url, _)| (*url).to_owned())
    } else {
        label
    }
}

/// The black cards standing in for footage file `file`, those still on the timeline.
pub fn cards_of<'a>(project: &'a Project, file: &str) -> HashSet<&'a str> {
    project
        .script
        .iter()
        .flat_map(|script| &script.blocks)
        .filter_map(|block| match block {
            ScriptBlock::Footage {
                file: own,
                clip: Some(clip),
                ..
            } if own == file => black_card(project, clip),
            _ => None,
        })
        .collect()
}

fn black_card<'a>(project: &'a Project, clip: &str) -> Option<&'a str> {
    project
        .clip(clip)
        .filter(|clip| matches!(clip.content, ClipContent::Solid { .. }))
        .map(|clip| clip.id.as_str())
}

/// The files the import laid out without by itself, the person not answered yet: file, name, why. One whose cards were
/// all taken out or covered with something else is answered.
pub fn unanswered_files(project: &Project) -> Vec<(String, String, String)> {
    let mut out: Vec<(String, String, String)> = Vec::new();
    for block in project.script.iter().flat_map(|script| &script.blocks) {
        let ScriptBlock::Footage {
            file, notes, clip, ..
        } = block
        else {
            continue;
        };
        if clip
            .as_deref()
            .is_some_and(|clip| black_card(project, clip).is_none())
        {
            continue;
        }
        if out.iter().any(|(one, _, _)| one == file) {
            continue;
        }
        let gone = notes
            .iter()
            .find_map(|note| note.strip_prefix(GONE_WITHOUT_NOTE));
        let why = notes
            .iter()
            .find_map(|note| note.strip_prefix(UNANSWERED_NOTE));
        if let (Some(gone), Some(why)) = (gone, why) {
            let name = if gone.is_empty() {
                footage_label(project, file)
            } else {
                gone.to_owned()
            };
            out.push((file.clone(), name, why.to_owned()));
        }
    }
    out
}

/// The questions `project`'s import asks the person now.
pub fn questions_of(app: &App, project: &Project) -> Vec<Value> {
    let job = app.project_scripts.get(&project.id);
    let state = job
        .as_ref()
        .and_then(|job| text(job, "state"))
        .unwrap_or("");
    let mut out = Vec::new();
    if state == "waiting" {
        for file in job
            .as_ref()
            .and_then(|job| job.get("files"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|file| text(file, "state") == Some("failed"))
        {
            let id = text(file, "file").unwrap_or_default();
            let name = text(file, "name")
                .map(str::to_owned)
                .unwrap_or_else(|| footage_label(project, id));
            let error = text(file, "error")
                .filter(|error| !error.is_empty())
                .map(|error| {
                    format!(
                        " ({})",
                        one_space(error).chars().take(160).collect::<String>()
                    )
                })
                .unwrap_or_default();
            out.push(json!({
                "id": short_id(id),
                "kind": "footage",
                "file": id,
                "asks": format!("“{name}” couldn't be fetched{error}: is there another link for it, or should the edit go on without it?"),
                "answers": "another link (a Drive file or YouTube video of the same recording), or skip (its parts laid out as black cards)",
            }));
        }
    }
    if job.is_none() || state == "done" {
        for (file, name, why) in unanswered_files(project) {
            out.push(json!({
                "id": short_id(&file),
                "kind": "footage",
                "file": file,
                "asks": format!("Laid out without “{name}” ({why}): its parts are black cards. Is there another link for it?"),
                "answers": "another link (fills its cards in place), or keep (they stay black)",
            }));
        }
    }
    if state == "failed" && !app.project_scripts.working(&project.id) {
        let error = job
            .as_ref()
            .and_then(|job| text(job, "error"))
            .unwrap_or("it failed");
        out.push(json!({
            "id": "import",
            "kind": "import",
            "asks": format!("The import stopped: {error}."),
            "answers": "retry",
        }));
    }
    out
}

/// What the import is doing, in a line, with its files in.
fn import_of(app: &App, project: &Project) -> Value {
    let Some(job) = app.project_scripts.get(&project.id) else {
        return Value::Null;
    };
    let state = text(&job, "state").unwrap_or("").to_owned();
    let files = job
        .get("files")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let done = files
        .iter()
        .filter(|file| text(file, "state") == Some("done"))
        .count();
    let fetching: Vec<&Value> = files
        .iter()
        .filter(|file| matches!(text(file, "state"), Some("downloading" | "cutting")))
        .collect();
    let number = |file: &Value, key: &str| file.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    let bytes: f64 = fetching.iter().map(|file| number(file, "bytes")).sum();
    let of: f64 = fetching.iter().map(|file| number(file, "total")).sum();
    let error = text(&job, "error");
    let line = match state.as_str() {
        "done" => "imported".to_owned(),
        "downloading" => format!(
            "fetching footage: {done} of {} files in{}",
            files.len(),
            if of > 0.0 {
                format!(", {} of the rest", pct(bytes / of))
            } else {
                String::new()
            }
        ),
        "waiting"
            if files
                .iter()
                .any(|file| text(file, "state") == Some("failed")) =>
        {
            "waiting for an answer (edit answer)".to_owned()
        }
        "waiting" => format!("waiting: {}", error.unwrap_or("it carries on by itself")),
        "failed" => format!("stopped: {}", error.unwrap_or("it failed")),
        other => other.to_owned(),
    };
    json!({ "state": state, "done": done, "total": files.len(), "line": line })
}

// ------------------------------------------------------------------------------------------------ the cloud's locks

/// Who holds each cloud project's lock, by id (`None`: the cloud can't be read now, or it's off).
async fn holders_now(app: &Arc<App>) -> Holders {
    let listed = crate::cloud_projects::list(app).await;
    if listed.get("on") != Some(&Value::Bool(true)) {
        return None;
    }
    if let Some(error) = text(&listed, "error") {
        diag::warn("host", &format!("reading the cloud's locks: {error}"));
        return None;
    }
    let rows = listed.get("projects")?.as_array()?;
    Some(
        rows.iter()
            .filter_map(|row| {
                Some((
                    text(row, "id")?.to_owned(),
                    (
                        text(row, "holder").map(str::to_owned),
                        row.get("here") == Some(&Value::Bool(true)),
                    ),
                ))
            })
            .collect(),
    )
}

/// The cloud's locks as a short-lived snapshot: one read shared by the read routes that ask together.
async fn holders_snapshot(app: &Arc<App>) -> Holders {
    let me = Arc::as_ptr(app) as usize;
    if let Some((at, value)) = HOLDERS.lock().get(&me) {
        if at.elapsed() < SNAPSHOT {
            return value.clone();
        }
    }
    let value = holders_now(app).await;
    HOLDERS.lock().insert(me, (Instant::now(), value.clone()));
    value
}

fn lock_of(id: &str, holders: &Holders) -> Value {
    let Some(holders) = holders else {
        return Value::Null;
    };
    match holders.get(id) {
        None => json!({ "cloud": false, "holder": null, "here": true }),
        Some((holder, here)) => json!({ "cloud": true, "holder": holder, "here": here }),
    }
}

// ------------------------------------------------------------------------------------------------ a project's state

/// Whether a graphic whose render isn't of the code as this computer has it is still rendered: the edit is another
/// computer's now, and that one's render is in it. The fonts each computer has are part of the code's name, so the
/// same graphic said "not rendered" on every computer but the one that drew it (#219).
fn rendered_there(held_here: bool, effect_key: Option<&str>) -> bool {
    !held_here && effect_key.is_some()
}

/// What its effects' renders are doing, in a line: one rendering, and those not rendered that nothing renders.
fn renders_of(app: &App, id: &str) -> Value {
    let running: Vec<Value> = crate::effects::render::under_way(app)
        .into_iter()
        .filter(|one| text(one, "project") == Some(id))
        .collect();
    let rendering = running.first().map(|now| {
        let name = text(now, "effect").unwrap_or("");
        let (drawn, frames) = (
            now.get("drawn").and_then(Value::as_u64).unwrap_or(0),
            now.get("frames").and_then(Value::as_u64).unwrap_or(0),
        );
        let more = if running.len() > 1 {
            format!(" (then {} more)", running.len() - 1)
        } else {
            String::new()
        };
        let holding = match text(now, "holding") {
            Some(why) if !why.is_empty() => format!(" ({why})"),
            _ => String::new(),
        };
        if frames > 0 {
            format!("rendering the {name} effect · {drawn} of {frames} frames{holding}{more}")
        } else {
            format!("rendering the {name} effect{holding}{more}")
        }
    });
    let held = app.cloud_projects.holds_here(id);
    let unrendered: Vec<(String, Option<String>)> = app
        .effects
        .needed(&app.store, id)
        .into_iter()
        .filter(|one| !one.fresh && !rendered_there(held, one.media.effect_key.as_deref()))
        .map(|one| {
            let state = one
                .current
                .as_ref()
                .and_then(|current| app.effects.renders.state(id, &one.name, &current.key));
            (one.name, state)
        })
        .collect();
    let unattended = unrendered
        .iter()
        .filter(|(_, state)| {
            state.as_deref().is_none_or(|state| {
                state.starts_with("its render failed") || state.starts_with("not made yet")
            })
        })
        .count();
    let short = short_id(id);
    let said = |count: usize| {
        format!(
            "{count} graphic{} not rendered (edit render {short} starts {})",
            if count == 1 { "" } else { "s" },
            if count == 1 { "it" } else { "them" }
        )
    };
    let unrendered_line = if unattended > 0 {
        Some(said(unattended))
    } else if !unrendered.is_empty() && rendering.is_none() {
        Some(said(unrendered.len()))
    } else {
        None
    };
    let parts: Vec<String> = [rendering, unrendered_line].into_iter().flatten().collect();
    if parts.is_empty() {
        Value::Null
    } else {
        json!(parts.join("; "))
    }
}

/// Work here that counts how far it is, in numbers (#232): `{what, name?, state?, done, total, unit, percent,
/// per_second?, eta_seconds?, at}`. Graphics (the one drawing first), then the export and the clean. An ETA is this
/// computer's own pace on this work so far, absent until it has one.
fn progress_of(app: &App, id: &str) -> Vec<Value> {
    let now = now_ms();
    let round = |value: f64| (value * 10.0).round() / 10.0;
    let mut renders: Vec<_> = app
        .effects
        .renders
        .all()
        .into_iter()
        .filter(|one| one.project == id)
        .collect();
    renders.sort_by_key(|one| (!one.at_work(), one.name.clone()));
    let mut out: Vec<Value> = renders
        .iter()
        .map(|one| {
            let pace = one.pace();
            let mut row = json!({
                "what": "render",
                "name": one.name,
                "state": if one.at_work() { one.held() } else { "waiting its turn" },
                "done": pace.drawn,
                "total": pace.frames,
                "unit": "frames",
                "percent": if pace.frames > 0 { round(pace.drawn as f64 * 100.0 / pace.frames as f64) } else { 0.0 },
                "at": now,
            });
            if let Some(row) = row.as_object_mut() {
                if row["state"] == "" {
                    row.insert("state".into(), json!("drawing"));
                }
                if let Some(fps) = pace.fps {
                    row.insert("per_second".into(), json!(round(fps)));
                }
                if let Some(left) = pace.left_s {
                    row.insert("eta_seconds".into(), json!(left));
                }
                let (times, why) = one.started_over();
                if times > 0 {
                    row.insert("started_over".into(), json!({ "times": times, "why": why }));
                }
            }
            row
        })
        .collect();
    if let Some(export) = app
        .exports
        .now(id)
        .filter(|one| one.state == "running" || one.state == "queued")
    {
        out.push(json!({
            "what": "export",
            "state": export.waiting.clone().or(export.phase.clone()).unwrap_or_else(|| export.state.to_owned()),
            "percent": round(export.progress * 100.0),
            "eta_seconds": export.eta_s,
            "at": export.updated_ms,
        }));
    }
    if let Some((label, share, left)) = app.scheduler.clean_of(id) {
        out.push(json!({
            "what": "clean",
            "state": label,
            "percent": share.map(|share| round(share * 100.0)),
            "eta_seconds": left,
            "at": now,
        }));
    }
    out
}

/// `id`'s state now (`holders`: the cloud's locks, read once for many projects). Blocking (reads the effects).
pub fn state_of(app: &App, id: &str, holders: &Holders, share: Option<String>) -> Option<Value> {
    let live = app.store.get(id)?;
    let project = &live.project;
    let (running, since, queued) = app.agent.chat_brief(id);
    let first = crate::agent::first_prompt::waiting_all(app)
        .into_iter()
        .find(|(project, _, _)| project == id);
    let job = app.project_scripts.get(id);
    let job_state = job
        .as_ref()
        .and_then(|job| text(job, "state"))
        .unwrap_or("");
    let mut waiting: Vec<String> = Vec::new();
    if job_state == "waiting" {
        let failed = job
            .as_ref()
            .and_then(|job| job.get("files"))
            .and_then(Value::as_array)
            .is_some_and(|files| {
                files
                    .iter()
                    .any(|file| text(file, "state") == Some("failed"))
            });
        if let Some(error) = job.as_ref().and_then(|job| text(job, "error")) {
            if !failed && !error.is_empty() {
                waiting.push(error.to_owned());
            }
        }
    }
    if let Some((_, _, Some(why))) = &first {
        waiting.push(format!("its first message waits for an agent slot: {why}"));
    }
    let exporting = crate::export_steps::export_now(app, id).and_then(|row| {
        let state = text(&row, "state")?.to_owned();
        if state != "queued" && state != "running" {
            return None;
        }
        let progress = row.get("progress").and_then(Value::as_f64).unwrap_or(0.0);
        let line = if state == "queued" {
            text(&row, "waiting").unwrap_or("queued").to_owned()
        } else {
            text(&row, "phase")
                .map(str::to_owned)
                .unwrap_or_else(|| format!("exporting {}", pct(progress)))
        };
        Some(json!({ "state": state, "progress": progress, "line": line }))
    });
    // Dec 18: active projects stopped saying that a stalled GPU may hold up work.
    if let Some(since) = edit_engine::gpu::down() {
        if (job.is_some() && !matches!(job_state, "done" | "failed"))
            || exporting.is_some()
            || app
                .effects
                .renders
                .busy_projects()
                .iter()
                .any(|project| project == id)
        {
            waiting.push(format!(
                "GPU not responding since {}. Restart this computer.",
                crate::events::clock(since)
            ));
        }
    }
    let line = running.then(|| {
        let status = crate::agent::slots::turn_status(app, id);
        crate::agent::slots::working_line(
            status.get("since").and_then(Value::as_u64),
            status.get("last").and_then(Value::as_str),
            status.get("waiting").and_then(Value::as_bool) == Some(true),
            now_ms(),
        )
    });
    let first = first.map(|(_, at, why)| {
        let why = why.unwrap_or_else(|| {
            if job.is_some() && job_state != "done" {
                "waits for its import".to_owned()
            } else {
                "about to go".to_owned()
            }
        });
        json!({ "at": at, "why": why })
    });
    Some(json!({
        "id": id,
        "short": short_id(id),
        "name": project.name,
        "import": import_of(app, project),
        "questions": questions_of(app, project),
        "agent": {
            "running": running,
            "paused": app.agent.paused(id),
            "since": since,
            "line": line,
            "queued": queued,
            "first": first,
            "asks": app.agent.asks(id).map(|(asks, _)| asks),
        },
        "lock": lock_of(id, holders),
        "renders": renders_of(app, id),
        "progress": progress_of(app, id),
        "library": [],
        "export": exporting,
        "share": share,
        "waiting": waiting,
    }))
}

/// A project's share in a line, while one goes (reviews.rs `view`'s `sharing`).
async fn share_of(app: &Arc<App>, id: &str) -> Option<String> {
    let view = crate::reviews::view(app, id).await;
    text(&view, "sharing")
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
}

/// `id`'s state, the cloud's locks and its share read first.
async fn state_now(app: &Arc<App>, id: &str, holders: Holders) -> ApiResult<Option<Value>> {
    if app.store.get(id).is_none() {
        return Ok(None);
    }
    let share = share_of(app, id).await;
    let (worker, project) = (Arc::clone(app), id.to_owned());
    blocking(move || state_of(&worker, &project, &holders, share)).await
}

/// Whether anything goes on in `state` (or waits on the person).
pub fn in_flight(state: &Value) -> bool {
    let import = state.get("import").filter(|import| !import.is_null());
    let agent = state.get("agent");
    import.is_some_and(|import| text(import, "state") != Some("done"))
        || state
            .get("questions")
            .and_then(Value::as_array)
            .is_some_and(|questions| !questions.is_empty())
        || agent.and_then(|agent| agent.get("running")) == Some(&Value::Bool(true))
        || agent
            .and_then(|agent| agent.get("queued"))
            .and_then(Value::as_u64)
            .is_some_and(|queued| queued > 0)
        || agent
            .and_then(|agent| agent.get("first"))
            .is_some_and(|first| !first.is_null())
        || state
            .get("renders")
            .is_some_and(|renders| !renders.is_null())
        || state
            .get("library")
            .and_then(Value::as_array)
            .is_some_and(|library| !library.is_empty())
        || state.get("export").is_some_and(|export| !export.is_null())
        || state.get("share").is_some_and(|share| !share.is_null())
}

/// Every project with something going on here, newest change first.
pub async fn in_flight_all(app: &Arc<App>) -> ApiResult<Vec<Value>> {
    let now = now_ms();
    let worker = Arc::clone(app);
    let (ids, changed) = blocking(move || {
        let mut ids: Vec<String> = Vec::new();
        let mut add = |id: &str| {
            if !id.is_empty() && !ids.iter().any(|one| one == id) {
                ids.push(id.to_owned());
            }
        };
        for job in worker.jobs.list().iter().filter(|job| job.live()) {
            add(&job.project);
        }
        for id in worker.agent.running_projects() {
            add(&id);
        }
        for (id, _, _) in crate::agent::first_prompt::waiting_all(&worker) {
            add(&id);
        }
        for id in worker.exports.running() {
            add(&id);
        }
        let summaries = worker.store.visible();
        for summary in &summaries {
            if now.saturating_sub(summary.modified_ms) < RECENT_MS {
                add(&summary.id);
            }
        }
        let changed: HashMap<String, u64> = summaries
            .into_iter()
            .map(|one| (one.id, one.modified_ms))
            .collect();
        (ids, changed)
    })
    .await?;
    let holders = if ids.is_empty() {
        None
    } else {
        holders_snapshot(app).await
    };
    let mut out = Vec::new();
    for id in ids {
        if let Some(state) = state_now(app, &id, holders.clone()).await? {
            if in_flight(&state) {
                out.push(state);
            }
        }
    }
    out.sort_by_key(|state| {
        std::cmp::Reverse(
            text(state, "id")
                .and_then(|id| changed.get(id))
                .copied()
                .unwrap_or(0),
        )
    });
    Ok(out)
}

async fn state_route(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
) -> ApiResult<Response> {
    let holders = holders_snapshot(&app).await;
    let state = state_now(&app, &id, holders)
        .await?
        .ok_or_else(|| not_found("no such project"))?;
    Ok(Json(state).into_response())
}

async fn inflight_route(State(app): State<Arc<App>>) -> ApiResult<Response> {
    Ok(Json(json!({ "projects": in_flight_all(&app).await? })).into_response())
}

// ------------------------------------------------------------------------------------------------ answers

/// Answers question `question` of project `id` with `value`, as the app's buttons would: what was done, in a line.
pub async fn answer(app: &Arc<App>, id: &str, question: &str, value: &str) -> ApiResult<String> {
    let live = app
        .store
        .get(id)
        .ok_or_else(|| not_found("no such project"))?;
    let asked = questions_of(app, &live.project);
    let wanted = question.trim().to_lowercase();
    let Some(found) = asked
        .iter()
        .find(|one| text(one, "id") == Some(wanted.as_str()))
    else {
        return Err(bad(if asked.is_empty() {
            "Nothing is asked of this project now.".to_owned()
        } else {
            format!(
                "No question {question} here: {}.",
                asked
                    .iter()
                    .filter_map(|one| text(one, "id"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }));
    };
    let said = value.trim().to_owned();
    crate::agent::may_write(app, id)
        .await
        .map_err(|why| ApiError::new(StatusCode::LOCKED, why))?;
    let lower = said.to_lowercase();
    if text(found, "kind") == Some("import") {
        if !matches!(lower.as_str(), "retry" | "again" | "yes") {
            return Err(bad("Answer retry to start the import again."));
        }
        crate::project_script::start(app, id, false);
        return Ok("the import starts again".to_owned());
    }
    let file = text(found, "file").unwrap_or_default().to_owned();
    if matches!(lower.as_str(), "skip" | "keep" | "black" | "without" | "no") {
        let (worker, project, named) = (Arc::clone(app), id.to_owned(), file.clone());
        blocking(move || crate::project_script::skip_footage(&worker, &project, &named))
            .await?
            .map_err(bad)?;
        return Ok(if crate::project_script::laid_out(&live.project) {
            "its parts stay black".to_owned()
        } else {
            "going on without it: its parts are laid out as black cards".to_owned()
        });
    }
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(bad(
            "Answer with another link (a Drive file or YouTube video), or skip.",
        ));
    }
    let (worker, project) = (Arc::clone(app), id.to_owned());
    blocking(move || crate::project_script::replace_footage(&worker, &project, &file, &said))
        .await?
        .map_err(bad)?;
    Ok("fetching it from the new link".to_owned())
}

async fn answer_route(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let (Some(Value::String(question)), Some(Value::String(value))) =
        (body.value("question")?, body.value("value")?)
    else {
        return Err(bad("question (its id) and value (the answer) are required"));
    };
    if value.trim().is_empty() {
        return Err(bad("question (its id) and value (the answer) are required"));
    }
    let done = answer(&app, &id, &question, &value).await?;
    Ok(Json(json!({ "done": done })).into_response())
}

// ------------------------------------------------------------------------------------------------ reviews

/// The project a review note is on (its whole id, or a unique start of six letters or more), from what's heard here.
pub fn note_project(app: &App, given: &str) -> ApiResult<Value> {
    let id = given
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let state = crate::reviews::read(app);
    let notes: Vec<&Value> = state
        .get("notes")
        .and_then(Value::as_object)
        .map(|notes| notes.values().collect())
        .unwrap_or_default();
    let exact: Vec<&&Value> = notes
        .iter()
        .filter(|note| text(note, "id") == Some(id.as_str()))
        .collect();
    let starting: Vec<&&Value> = if !exact.is_empty() {
        exact
    } else if id.chars().count() >= 6 {
        notes
            .iter()
            .filter(|note| text(note, "id").is_some_and(|one| one.starts_with(&id)))
            .collect()
    } else {
        Vec::new()
    };
    let mut projects: Vec<&str> = Vec::new();
    for note in &starting {
        if let Some(project) = text(note, "project") {
            if !projects.contains(&project) {
                projects.push(project);
            }
        }
    }
    match projects.as_slice() {
        [one] => Ok(json!({
            "id": one,
            "note": match starting.as_slice() {
                [only] => text(only, "id").unwrap_or(&id).to_owned(),
                _ => id,
            },
        })),
        [] => match script_note_named(app, &id)? {
            Some((script, note)) => Ok(json!({ "script": script, "note": note })),
            None => Err(not_found(format!(
                "No review note {given} is known here: give --project <p>, or --script <s> for a script's (edit feedback <p> lists its notes)."
            ))),
        },
        many => Err(bad(format!(
            "{given} could be a note on {} projects: give its whole id, or --project",
            many.len()
        ))),
    }
}

/// The script whose review note `id` names (its whole id, or 6 or more characters of its start), and that note.
fn script_note_named(app: &App, id: &str) -> ApiResult<Option<(String, String)>> {
    let data = script_store::data_dir(app.store.home());
    let known = known_script_notes(&data);
    let found = named_notes(known.iter().map(|(_, note)| note), id);
    match found.as_slice() {
        [] => Ok(None),
        [one] => Ok(known
            .iter()
            .find(|(_, note)| text(note, "id") == Some(one.as_str()))
            .and_then(|(script, _)| script.clone())
            .map(|script| (script, one.clone()))),
        many => Err(bad(format!(
            "{id} could be {} script notes: give its whole id",
            many.len()
        ))),
    }
}

/// The ids of the notes `id` names: that one, else those it starts (6 characters or more).
fn named_notes<'a>(notes: impl Iterator<Item = &'a Value>, id: &str) -> Vec<String> {
    let roots: Vec<&str> = notes
        .filter(|note| note.get("parentId").is_none_or(Value::is_null))
        .filter(|note| note.get("deleted") != Some(&Value::Bool(true)))
        .filter_map(|note| text(note, "id"))
        .collect();
    if roots.contains(&id) {
        return vec![id.to_owned()];
    }
    if id.chars().count() < 6 {
        return Vec::new();
    }
    roots
        .into_iter()
        .filter(|one| one.starts_with(id))
        .map(str::to_owned)
        .collect()
}

async fn note_project_route(
    State(app): State<Arc<App>>,
    RawQuery(query): RawQuery,
) -> ApiResult<Response> {
    let note = query_param(query.as_deref().unwrap_or(""), "note").unwrap_or_default();
    Ok(Json(note_project(&app, &note)?).into_response())
}

/// The project a review link is: one shared from here, else the team's open reviews, else a script's.
pub async fn review_project(app: &Arc<App>, link: &str) -> ApiResult<Value> {
    let link = link.trim();
    let Some(code) = review_code(link) else {
        return Err(bad("That isn't a review link (feedback…/r/…)."));
    };
    let name_of = |id: &str, otherwise: &str| {
        app.store
            .get(id)
            .map_or_else(|| otherwise.to_owned(), |live| live.project.name.clone())
    };
    let state = crate::reviews::read(app);
    if let Some(shared) = state.get("shared").and_then(Value::as_object) {
        for (id, one) in shared {
            if text(one, "url").and_then(review_code).as_deref() == Some(code.as_str()) {
                return Ok(json!({ "id": id, "name": name_of(id, id) }));
            }
        }
    }
    if app.relay.cloud_enabled() {
        if let Ok(rows) = app.cloud.query("reviews:open", &json!({})).await {
            let found = rows.as_array().into_iter().flatten().find(|row| {
                text(row, "url").and_then(review_code).as_deref() == Some(code.as_str())
            });
            if let Some(source) = found.and_then(|row| text(row, "sourceId")) {
                let title = found.and_then(|row| text(row, "title")).unwrap_or(source);
                return Ok(json!({ "id": source, "name": name_of(source, title) }));
            }
        }
    }
    if let Some(script) = resolve_script(app, link).await? {
        if let Some(project) = script.get("editProject").filter(|one| !one.is_null()) {
            return Ok(json!({ "id": project.get("id"), "name": project.get("name") }));
        }
        return Err(not_found(format!(
            "a script (\"{}\"), no edit yet: edit new {link} starts one",
            text(&script, "title").unwrap_or("")
        )));
    }
    Err(not_found(
        "No project of Edit's has that review link (only a video or script shared for review from Edit has one).",
    ))
}

async fn review_project_route(
    State(app): State<Arc<App>>,
    RawQuery(query): RawQuery,
) -> ApiResult<Response> {
    let link = query_param(query.as_deref().unwrap_or(""), "link").unwrap_or_default();
    Ok(Json(review_project(&app, &link).await?).into_response())
}

/// A note's earlier fixes' summaries, oldest first (#112).
fn earlier_of(state: &Value, key: &str) -> Value {
    state
        .get("earlier")
        .and_then(|earlier| earlier.get(key))
        .cloned()
        .filter(Value::is_array)
        .unwrap_or_else(|| json!([]))
}

fn round_tenth(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

/// `id`'s notes, read only: the review's and the team's own in Edit, by where they are in the edit. Nothing is taken.
pub async fn feedback_of(app: &Arc<App>, id: &str) -> ApiResult<Vec<Value>> {
    let live = app
        .store
        .get(id)
        .ok_or_else(|| not_found("no such project"))?;
    let project = &live.project;
    let fps = project.fps();
    let clip_at = |frame: Option<f64>| -> Value {
        #[allow(clippy::cast_possible_truncation)]
        let Some(clip) =
            frame.and_then(|frame| crate::edit_notes::footage_at(project, frame.floor() as i64))
        else {
            return Value::Null;
        };
        if let Some(name) = &clip.name {
            return json!(name);
        }
        match &clip.content {
            ClipContent::Video { media, .. } | ClipContent::Audio { media, .. } => project
                .media(media)
                .map_or(Value::Null, |media| json!(media.name)),
            _ => Value::Null,
        }
    };
    let view = crate::reviews::view(app, id).await;
    let state = crate::reviews::read(app);
    let notes: Vec<Value> = view
        .get("notes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|note| note.get("text").is_some_and(|one| !one.is_null()))
        .collect();
    let mut out: Vec<Value> = notes
        .iter()
        .filter(|note| note.get("reply_to").is_none_or(Value::is_null))
        .map(|note| {
            let frame = note.get("frame").and_then(Value::as_f64);
            let status = text(note, "status").unwrap_or("open");
            let fix = note.get("fix").filter(|fix| !fix.is_null());
            let unfixed = text(note, "unfixed");
            let shown = if status != "open" {
                status.to_owned()
            } else if fix.is_some() {
                "fixed here, not shared yet".to_owned()
            } else if let Some(why) = unfixed {
                format!("left open: {why}")
            } else {
                "open".to_owned()
            };
            let id = text(note, "id").unwrap_or_default();
            json!({
                "id": id,
                "on": "review",
                "at": frame.map(|frame| round_tenth(frame / fps)),
                "clip": clip_at(frame),
                "author": text(note, "author").unwrap_or(""),
                "text": text(note, "text").unwrap_or(""),
                "status": shown,
                "replies": notes
                    .iter()
                    .filter(|reply| text(reply, "reply_to") == Some(id))
                    .map(|reply| json!({ "author": text(reply, "author").unwrap_or(""), "text": text(reply, "text").unwrap_or("") }))
                    .collect::<Vec<_>>(),
                "fix": fix.and_then(|fix| fix.get("summary")).cloned().unwrap_or(Value::Null),
                "earlier": earlier_of(&state, id),
            })
        })
        .collect();
    if app.relay.cloud_enabled() {
        match crate::edit_notes::list(app, id).await {
            Ok(rows) => {
                for note in rows {
                    let now = note.get("now").and_then(Value::as_f64);
                    let key = format!("{APP_PREFIX}{}", text(&note, "id").unwrap_or_default());
                    let status = match text(&note, "status").unwrap_or("") {
                        "left" => format!("left open: {}", text(&note, "reason").unwrap_or("")),
                        "sent" => "with the agent".to_owned(),
                        "queued" => "open".to_owned(),
                        other => other.to_owned(),
                    };
                    out.push(json!({
                        "id": key,
                        "on": "app",
                        "at": now.map(|frame| round_tenth(frame / fps)),
                        "clip": clip_at(now),
                        "author": note.get("by").and_then(|by| text(by, "name")).unwrap_or(""),
                        "text": text(&note, "text").unwrap_or(""),
                        "status": status,
                        "replies": [],
                        "fix": note.get("fix").and_then(|fix| fix.get("summary")).cloned().unwrap_or(Value::Null),
                        "earlier": earlier_of(&state, &key),
                    }));
                }
            }
            Err(error) => diag::warn(
                "host",
                &format!(
                    "{}: reading the team's notes: {}",
                    project.name, error.message
                ),
            ),
        }
    }
    out.sort_by(|a, b| {
        let at = |note: &Value| {
            note.get("at")
                .and_then(Value::as_f64)
                .unwrap_or(f64::INFINITY)
        };
        at(a).total_cmp(&at(b))
    });
    Ok(out)
}

async fn feedback_route(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
) -> ApiResult<Response> {
    Ok(Json(json!({ "notes": feedback_of(&app, &id).await? })).into_response())
}

// ------------------------------------------------------------------------------------------------ scripts

/// One of this machine's scripts as the CLI lists it.
fn script_row(app: &App, data: &Path, script: &Value) -> Option<Value> {
    let id = text(script, "id")?.to_owned();
    let dir = script_store::script_dir(data, &id).ok()?;
    let title = text(script, "title").unwrap_or("").to_owned();
    let linked = script
        .get("edit")
        .and_then(|edit| text(edit, "project"))
        .map(str::to_owned)
        .or_else(|| crate::script_handoff::project_for(app, &id));
    let edit_project = linked.map(|project| {
        let name = app
            .store
            .get(&project)
            .map_or_else(|| title.clone(), |live| live.project.name.clone());
        json!({ "id": project, "short": short_id(&project), "name": name })
    });
    let building = app.script.jobs.running(&id);
    let share = app.script.share_state(&id);
    let failed = script_store::run_failed(&dir).is_some();
    let review = script.get("review");
    let review_text = |key: &str| {
        review
            .and_then(|review| review.get(key))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let sharing = share
        .get("sharing")
        .filter(|sharing| !sharing.is_null() && *sharing != &Value::Bool(false))
        .map(|sharing| match sharing {
            Value::String(text) => json!(text),
            other => json!(other.to_string()),
        })
        .unwrap_or(Value::Null);
    // Its footage still coming in: how far it is, and what it waits for.
    let importing = (text(script, "status") != Some("ready"))
        .then(|| {
            crate::script::imports::progress(app)
                .into_iter()
                .find(|one| text(one, "id") == Some(id.as_str()))
        })
        .flatten()
        .map(|one| {
            json!({ "stage": one.get("stage"), "percent": one.get("percent"), "detail": one.get("detail") })
        });
    Some(json!({
        "id": id,
        "short": short_id(&id),
        "title": title,
        "channel": script.get("channel").cloned().unwrap_or(Value::Null),
        "trello": script.get("trello").cloned().unwrap_or(Value::Null),
        "status": script_store::writing_state(script, building, failed),
        "stage": script.get("stage").cloned().unwrap_or(Value::Null),
        "revision": script.get("revision").and_then(Value::as_u64).unwrap_or(0),
        "reviewUrl": review_text("url"),
        "reviewToken": review_text("token"),
        "reviewVersion": review_text("version"),
        "proposalsCount": script.get("proposals").and_then(Value::as_array).map_or(0, Vec::len),
        "building": building,
        "sharing": sharing,
        "importing": importing,
        "editProject": edit_project,
        "updatedAt": script.get("updatedAt").and_then(Value::as_f64).unwrap_or(0.0),
        "here": true,
        "holder": null,
    }))
}

/// One of the cloud's scripts not on this machine as the CLI lists it (#196).
fn cloud_row(raw: &Value) -> Option<Value> {
    let id = text(raw, "scriptId")?.to_owned();
    let empty = Map::new();
    let summary = raw
        .get("summary")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let from_summary = |key: &str| summary.get(key).cloned().filter(|one| !one.is_null());
    let holder = raw
        .get("lock")
        .and_then(|lock| text(lock, "holder"))
        .filter(|holder| !holder.trim().is_empty())
        .or_else(|| text(raw, "updatedBy").filter(|by| !by.trim().is_empty()));
    let title = text(raw, "title")
        .filter(|title| !title.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            summary
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| id.clone());
    Some(json!({
        "id": id,
        "short": short_id(&id),
        "title": title,
        "channel": raw.get("channel").filter(|one| one.is_string()).cloned().or_else(|| from_summary("channel").filter(Value::is_string)).unwrap_or(Value::Null),
        "trello": from_summary("trello").filter(Value::is_string).unwrap_or(Value::Null),
        "status": from_summary("status").filter(Value::is_string).unwrap_or_else(|| json!("cloud")),
        "stage": from_summary("stage").filter(Value::is_string).unwrap_or(Value::Null),
        "revision": raw.get("rev").and_then(Value::as_u64).unwrap_or(0),
        "reviewUrl": from_summary("reviewUrl").filter(Value::is_string).unwrap_or(Value::Null),
        "reviewToken": null,
        "reviewVersion": from_summary("reviewVersion").filter(Value::is_number).unwrap_or(Value::Null),
        "proposalsCount": summary.get("proposalsCount").and_then(Value::as_u64).unwrap_or(0),
        "building": false,
        "sharing": null,
        "editProject": null,
        "updatedAt": raw.get("updatedAt").and_then(Value::as_f64).or_else(|| summary.get("updatedAt").and_then(Value::as_f64)).unwrap_or(0.0),
        "here": false,
        "holder": holder,
    }))
}

/// The cloud's scripts (`scripts:listScripts`), not deleted: `None` when the cloud can't be asked.
async fn cloud_scripts(app: &App) -> Option<Vec<Value>> {
    if !app.relay.cloud_enabled() {
        return None;
    }
    match crate::script::cloud::convex(app, "query", "scripts:listScripts", json!({})).await {
        Ok(crate::script::cloud::Answer::Ok(Value::Array(rows))) => Some(
            rows.into_iter()
                .filter(|row| row.get("deletedAt").is_none_or(Value::is_null))
                .collect(),
        ),
        _ => None,
    }
}

/// Every script on this machine, newest change first; with `cloud`, the cloud's not here yet too (#196).
pub async fn list_scripts(app: &Arc<App>, cloud: bool) -> ApiResult<Vec<Value>> {
    let worker = Arc::clone(app);
    let mut rows = blocking(move || {
        let data = script_store::data_dir(worker.store.home());
        script_store::ids(&data)
            .into_iter()
            .filter_map(|id| {
                let dir = script_store::script_dir(&data, &id).ok()?;
                // Unreadable or being written: skipped.
                let script = script_store::read(&dir).ok()?;
                script_row(&worker, &data, &script)
            })
            .collect::<Vec<Value>>()
    })
    .await?;
    if cloud {
        let here: HashSet<String> = rows
            .iter()
            .filter_map(|row| text(row, "id").map(str::to_owned))
            .collect();
        for raw in cloud_scripts(app).await.unwrap_or_default() {
            if text(&raw, "scriptId").is_some_and(|id| !here.contains(id)) {
                rows.extend(cloud_row(&raw));
            }
        }
    }
    rows.sort_by(|a, b| {
        let at = |row: &Value| row.get("updatedAt").and_then(Value::as_f64).unwrap_or(0.0);
        at(b).total_cmp(&at(a))
    });
    Ok(rows)
}

fn names_of(rows: &[&Value]) -> String {
    rows.iter()
        .map(|row| {
            format!(
                "{} ({})",
                text(row, "short").unwrap_or(""),
                text(row, "title").unwrap_or("")
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The script `query` names among `rows`: its review link, id, short id, title, a unique prefix (3+) or a unique
/// title match; several matches are refused, naming them.
pub fn pick_script<'a>(rows: &'a [Value], query: &str) -> ApiResult<Option<&'a Value>> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(None);
    }
    if let Some(code) = review_code(query) {
        return Ok(rows.iter().find(|row| {
            text(row, "reviewToken") == Some(code.as_str())
                || text(row, "reviewUrl").and_then(review_code).as_deref() == Some(code.as_str())
        }));
    }
    let low = query.to_lowercase();
    let lowered = |row: &Value, key: &str| text(row, key).unwrap_or("").to_lowercase();
    let refuse = |found: &[&Value]| {
        bad(format!(
            "\"{query}\" matches {} scripts: {}",
            found.len(),
            names_of(found)
        ))
    };
    let exact: Vec<&Value> = rows
        .iter()
        .filter(|row| {
            lowered(row, "id") == low
                || lowered(row, "short") == low
                || lowered(row, "title") == low
        })
        .collect();
    match exact.as_slice() {
        [one] => return Ok(Some(one)),
        [] => {}
        many => return Err(refuse(many)),
    }
    if low.chars().count() >= 3 {
        let prefix: Vec<&Value> = rows
            .iter()
            .filter(|row| {
                lowered(row, "id").starts_with(&low) || lowered(row, "short").starts_with(&low)
            })
            .collect();
        match prefix.as_slice() {
            [one] => return Ok(Some(one)),
            [] => {}
            many => return Err(refuse(many)),
        }
        let titled: Vec<&Value> = rows
            .iter()
            .filter(|row| lowered(row, "title").contains(&low))
            .collect();
        match titled.as_slice() {
            [one] => return Ok(Some(one)),
            [] => {}
            many => return Err(refuse(many)),
        }
    }
    Ok(None)
}

/// The id of the cloud's script `query` names (its review link, id, short id, or a title only it has).
async fn script_in_cloud(app: &App, query: &str) -> Option<String> {
    if let Some(code) = review_code(query) {
        let open = crate::script::cloud::convex(app, "query", "reviews:open", json!({})).await;
        let Ok(crate::script::cloud::Answer::Ok(Value::Array(rows))) = open else {
            return None;
        };
        return rows
            .iter()
            .find(|row| text(row, "url").and_then(review_code).as_deref() == Some(code.as_str()))
            .and_then(|row| text(row, "sourceId"))
            .map(str::to_owned);
    }
    let rows: Vec<(String, String)> = cloud_scripts(app)
        .await?
        .iter()
        .filter_map(|row| {
            Some((
                text(row, "scriptId")?.to_owned(),
                text(row, "title").unwrap_or("").to_owned(),
            ))
        })
        .collect();
    let low = query.to_lowercase();
    let exact: Vec<&(String, String)> = rows
        .iter()
        .filter(|(id, title)| {
            id.to_lowercase() == low || short_id(id) == low || title.trim().to_lowercase() == low
        })
        .collect();
    if exact.len() == 1 {
        return exact.first().map(|(id, _)| id.clone());
    }
    if exact.len() > 1 || low.chars().count() < 3 {
        return None;
    }
    let prefix: Vec<&(String, String)> = rows
        .iter()
        .filter(|(id, _)| id.to_lowercase().starts_with(&low) || short_id(id).starts_with(&low))
        .collect();
    if !prefix.is_empty() {
        return (prefix.len() == 1)
            .then(|| prefix.first().map(|(id, _)| id.clone()))
            .flatten();
    }
    let titled: Vec<&(String, String)> = rows
        .iter()
        .filter(|(_, title)| title.to_lowercase().contains(&low))
        .collect();
    (titled.len() == 1)
        .then(|| titled.first().map(|(id, _)| id.clone()))
        .flatten()
}

/// Resolves a script by review link, full id, short id, unique prefix (3+) or title (#50, #54). One the cloud
/// has and this Edit doesn't yet is asked of the cloud and brought down first.
pub async fn resolve_script(app: &Arc<App>, query: &str) -> ApiResult<Option<Value>> {
    let rows = list_scripts(app, false).await?;
    if let Some(found) = pick_script(&rows, query)? {
        return Ok(Some(found.clone()));
    }
    if !app.relay.cloud_enabled() || query.trim().is_empty() {
        return Ok(None);
    }
    let Some(id) = script_in_cloud(app, query.trim()).await else {
        return Ok(None);
    };
    let data = script_store::data_dir(app.store.home());
    if !crate::script::cloud::bring_first(app, &data, &id, Duration::from_secs(120)).await {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "That script is in the cloud but didn't come down to this computer within 2 minutes: try again shortly.",
        ));
    }
    Ok(list_scripts(app, false)
        .await?
        .into_iter()
        .find(|row| text(row, "id") == Some(id.as_str())))
}

async fn scripts_route(
    State(app): State<Arc<App>>,
    RawQuery(query): RawQuery,
) -> ApiResult<Response> {
    let all = query_param(query.as_deref().unwrap_or(""), "all").as_deref() == Some("1");
    Ok(Json(json!({ "scripts": list_scripts(&app, all).await? })).into_response())
}

async fn script_pull_route(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let bytes = axum::body::to_bytes(request.into_body(), crate::http::body::BODY_LIMIT)
        .await
        .unwrap_or_default();
    let given: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let reference = text(&given, "ref").unwrap_or("").trim().to_owned();
    if reference.is_empty() {
        return Err(bad(
            "ref (a script id, short id, title, or review link) is required",
        ));
    }
    let found = resolve_script(&app, &reference).await?.ok_or_else(|| {
        not_found(format!(
            "no script matches \"{reference}\" (edit scripts --all lists scripts across machines)"
        ))
    })?;
    Ok(Json(found).into_response())
}

async fn script_resolve_route(
    State(app): State<Arc<App>>,
    RawQuery(query): RawQuery,
) -> ApiResult<Response> {
    let reference = query_param(query.as_deref().unwrap_or(""), "ref").unwrap_or_default();
    let found = resolve_script(&app, &reference).await?.ok_or_else(|| {
        not_found(format!(
            "no script matches \"{reference}\" (edit scripts lists them)"
        ))
    })?;
    Ok(Json(found).into_response())
}

/// The roles a script's cut-ins play, in order (script/plan.ts `purposes`, its format read from the script).
pub fn purposes(script: &Value) -> Vec<String> {
    let clips = script_store::clips(script);
    let mut bare: Vec<bool> = Vec::new();
    let mut footage = false;
    for clip in clips {
        if script_store::is_cut_in(clip) {
            bare.push(!footage);
            footage = false;
        } else {
            footage = true;
        }
    }
    let taught = text(script, "channel").is_some_and(|channel| !channel.is_empty());
    let kind = text(script, "kind").unwrap_or("interrogation");
    let kind = if taught { "interrogation" } else { kind };
    let compilation = script.get("compilation") == Some(&Value::Bool(true));
    let when =
        text(script, "title").is_some_and(|title| title.trim().to_lowercase().starts_with("when "));
    let foia = kind == "foia" && !compilation;
    let courtroom = kind == "courtroom" && !compilation;
    let opening = opening_of(clips, foia || taught);
    let count = bare.len();
    let at = |index: usize| bare.get(index).copied().unwrap_or(false);
    (0..count)
        .map(|index| {
            let role = if compilation {
                if at(index) {
                    "transition"
                } else if index == 0 {
                    if when {
                        "hook"
                    } else {
                        "intro"
                    }
                } else if index == 1 && !at(0) {
                    if when {
                        "title-line"
                    } else {
                        "case-opening"
                    }
                } else if at(index - 1) {
                    "case-opening"
                } else if index == count - 1 || at(index + 1) {
                    "outro"
                } else {
                    "story-development"
                }
            } else if index == count - 1 && index > 0 {
                "conclusion"
            } else if foia || taught {
                match (index, opening) {
                    (0, true) => "intro",
                    (0, false) | (1, true) => "case-opening",
                    _ => "story-development",
                }
            } else if courtroom {
                if index == 0 {
                    "intro-and-case-opening"
                } else {
                    "story-development"
                }
            } else {
                match index {
                    0 => "intro",
                    1 => "case-opening",
                    _ => "story-development",
                }
            };
            role.to_owned()
        })
        .collect()
}

/// Whether a channel's (or FOIA) script opens split in two (an intro, then the case opening replayed later: script/
/// revise.ts `openingOf`'s "two-split").
fn opening_of(clips: &[Value], applies: bool) -> bool {
    if !applies {
        return false;
    }
    let mut runs: Vec<Vec<&Value>> = vec![Vec::new()];
    for clip in clips {
        if script_store::is_cut_in(clip) {
            runs.push(Vec::new());
        } else if let Some(run) = runs.last_mut() {
            run.push(clip);
        }
    }
    if runs.len() < 3 || runs.get(1).is_none_or(Vec::is_empty) {
        return false;
    }
    let ms = |clip: &Value, key: &str| clip.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    let later: Vec<&Value> = runs.iter().skip(2).flatten().copied().collect();
    runs.get(1).into_iter().flatten().all(|clip| {
        let (start, end) = (ms(clip, "startMs"), ms(clip, "endMs"));
        let mut spans: Vec<(f64, f64)> = later
            .iter()
            .map(|other| (ms(other, "startMs").max(start), ms(other, "endMs").min(end)))
            .filter(|(a, b)| b > a)
            .collect();
        spans.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.1.total_cmp(&y.1)));
        let (mut total, mut reached) = (0.0, start);
        for (a, b) in spans {
            total += (b - a.max(reached)).max(0.0);
            reached = reached.max(b);
        }
        total * 2.0 >= end - start
    })
}

/// A script's outline: cut-ins with role and narration, and clips with length and words (#54).
pub fn script_outline(data: &Path, id: &str) -> ApiResult<Value> {
    let dir = script_store::script_dir(data, id)?;
    let script = script_store::read(&dir)?;
    let title = text(&script, "title").unwrap_or("");
    let notes_of = |clip: &Value| -> Vec<Value> {
        clip.get("notes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|note| note.get("text").cloned())
            .collect()
    };
    let roles = purposes(&script);
    let parts = script_store::parts(&script);
    let words = script_store::words(&script);
    let corrections = script.get("corrections").and_then(Value::as_object);
    let ms = |value: &Value, key: &str| value.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    let shown_word = |word: &Value| -> String {
        let id = text(word, "id").unwrap_or("");
        corrections
            .and_then(|corrections| corrections.get(id))
            .and_then(Value::as_str)
            .or_else(|| text(word, "text"))
            .unwrap_or("")
            .to_owned()
    };
    let proposals = script
        .get("proposals")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut cue = 0;
    let clips = script_store::clips(&script);
    let items: Vec<Value> = clips
        .iter()
        .enumerate()
        .map(|(index, clip)| {
            let id = clip.get("id").cloned().unwrap_or(Value::Null);
            if script_store::is_cut_in(clip) {
                let role = roles
                    .get(cue)
                    .cloned()
                    .unwrap_or_else(|| "story-development".to_owned());
                cue += 1;
                let mut item = json!({
                    "index": index + 1,
                    "id": id,
                    "kind": "cut-in",
                    "role": role,
                    "narration": text(clip, "narration").unwrap_or("").trim(),
                });
                if let Some(proposal) = proposals
                    .iter()
                    .find(|one| one.get("cutIn") == clip.get("id"))
                {
                    if let Some(fields) = item.as_object_mut() {
                        fields.insert(
                            "proposal".to_owned(),
                            json!({ "id": proposal.get("id"), "after": proposal.get("after") }),
                        );
                    }
                }
                if let Some(fields) = item.as_object_mut() {
                    fields.insert("notes".to_owned(), json!(notes_of(clip)));
                }
                return item;
            }
            let (start, end) = (ms(clip, "startMs"), ms(clip, "endMs"));
            let mut said: Vec<String> = Vec::new();
            for word in words {
                let mid = ((ms(word, "startMs") + ms(word, "endMs")) / 2.0).floor();
                if mid >= start && mid < end {
                    said.push(shown_word(word));
                } else if ms(word, "startMs") >= end {
                    break;
                }
            }
            let part = if parts.len() > 1 {
                parts
                    .iter()
                    .find(|part| {
                        start >= ms(part, "startMs")
                            && start < ms(part, "startMs") + ms(part, "durationMs")
                    })
                    .and_then(|part| part.get("title").cloned())
                    .unwrap_or(Value::Null)
            } else {
                parts
                    .first()
                    .and_then(|part| part.get("title").cloned())
                    .unwrap_or(Value::Null)
            };
            json!({
                "index": index + 1,
                "id": id,
                "kind": "clip",
                "startMs": start,
                "endMs": end,
                "durationMs": (end - start).max(0.0),
                "part": part,
                "words": said.join(" "),
                "wordCount": said.len(),
                "notes": notes_of(clip),
            })
        })
        .collect();
    let total: f64 = clips
        .iter()
        .filter(|clip| !script_store::is_cut_in(clip))
        .map(|clip| (ms(clip, "endMs") - ms(clip, "startMs")).max(0.0))
        .sum();
    Ok(
        json!({ "id": id, "short": short_id(id), "title": title, "durationMs": total, "items": items }),
    )
}

async fn script_outline_route(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
) -> ApiResult<Response> {
    let data = script_store::data_dir(app.store.home());
    let outline = blocking(move || script_outline(&data, &id)).await??;
    Ok(Json(outline).into_response())
}

/// Every review note script mode keeps (`<data>/reviews/notes.json`), each with the script it's on.
fn known_script_notes(data: &Path) -> Vec<(Option<String>, Value)> {
    let known: Value = std::fs::read_to_string(data.join("reviews").join("notes.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null);
    let links = known.get("links").and_then(Value::as_object);
    known
        .get("notes")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(Map::values)
        .map(|note| {
            let script = text(note, "scriptId").or_else(|| {
                text(note, "reviewId")
                    .and_then(|review| links.and_then(|links| links.get(review)))
                    .and_then(Value::as_str)
            });
            (script.map(str::to_owned), note.clone())
        })
        .collect()
}

/// The review notes of script `id`, oldest first.
fn script_notes(data: &Path, id: &str) -> Vec<Value> {
    let mut notes: Vec<Value> = known_script_notes(data)
        .into_iter()
        .filter(|(script, _)| script.as_deref() == Some(id))
        .map(|(_, note)| note)
        .collect();
    notes.sort_by(|a, b| {
        let at = |note: &Value| note.get("createdAt").and_then(Value::as_f64).unwrap_or(0.0);
        at(a).total_cmp(&at(b))
    });
    notes
}

/// A script's review notes in a clean CLI-friendly shape (#50).
pub async fn script_feedback(app: &Arc<App>, reference: &str) -> ApiResult<Value> {
    let row = resolve_script(app, reference)
        .await?
        .ok_or_else(|| not_found("no such script"))?;
    let id = text(&row, "id").unwrap_or_default().to_owned();
    let data = script_store::data_dir(app.store.home());
    let all = blocking(move || script_notes(&data, &id)).await?;
    let deleted = |note: &Value| note.get("deleted") == Some(&Value::Bool(true));
    let notes: Vec<Value> = all
        .iter()
        .filter(|note| note.get("parentId").is_none_or(Value::is_null) && !deleted(note))
        .map(|note| {
            let anchor = note.get("anchor").filter(|anchor| anchor.is_object());
            let id = note.get("id").cloned().unwrap_or(Value::Null);
            json!({
                "id": id,
                "version": note.get("version").cloned().unwrap_or(Value::Null),
                "author": note.get("author").cloned().unwrap_or(Value::Null),
                "text": note.get("text").cloned().unwrap_or(Value::Null),
                "quote": anchor.and_then(|anchor| anchor.get("quote")).filter(|one| one.is_string()).cloned().unwrap_or(Value::Null),
                "blockId": anchor.and_then(|anchor| anchor.get("blockId")).filter(|one| one.is_string()).cloned().unwrap_or(Value::Null),
                "intent": note.get("intent").cloned().unwrap_or(Value::Null),
                "replacement": note.get("replacement").cloned().unwrap_or(Value::Null),
                "status": note.get("status").cloned().unwrap_or(Value::Null),
                "fix": note.get("fixSummary").cloned().unwrap_or(Value::Null),
                "createdAt": note.get("createdAt").cloned().unwrap_or(Value::Null),
                "updatedAt": note.get("updatedAt").cloned().unwrap_or(Value::Null),
                "replies": all
                    .iter()
                    .filter(|reply| reply.get("parentId") == Some(&id) && !deleted(reply))
                    .map(|reply| json!({ "author": reply.get("author"), "text": reply.get("text"), "createdAt": reply.get("createdAt") }))
                    .collect::<Vec<_>>(),
            })
        })
        .collect();
    Ok(json!({ "script": row, "notes": notes }))
}

async fn script_feedback_route(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
) -> ApiResult<Response> {
    Ok(Json(script_feedback(&app, &id).await?).into_response())
}

/// The version a fix is in: the one shared last, or the next one when the script changed since.
fn fixed_in(script: &Value) -> i64 {
    let review = script.get("review");
    let number = |value: Option<&Value>| value.and_then(Value::as_i64);
    let shared = number(review.and_then(|review| review.get("version"))).unwrap_or(0);
    let changed = number(script.get("revision")).unwrap_or(0)
        > number(review.and_then(|review| review.get("revision"))).unwrap_or(0);
    if shared == 0 || changed {
        shared + 1
    } else {
        shared
    }
}

/// One of a script's review notes marked from a shell, as the script's own agent marks it (script/fixing.rs `finish`):
/// `done` (what changed for it) and `answer` settle it on the review, `unfixed` says why it's left open.
async fn script_mark(app: &Arc<App>, reference: &str, given: &Value) -> ApiResult<Value> {
    use crate::script::reviews;
    let row = resolve_script(app, reference)
        .await?
        .ok_or_else(|| not_found("no such script"))?;
    let id = text(&row, "id").unwrap_or_default().to_owned();
    let data = script_store::data_dir(app.store.home());
    app.script.check_for(app, &data, &id)?;
    let field = |name: &str| text(given, name).unwrap_or("").trim().to_owned();
    let (action, words, wanted) = (field("action"), field("words"), field("note"));
    if !matches!(action.as_str(), "done" | "unfixed" | "answer") {
        return Err(bad("action is done, unfixed or answer"));
    }
    if words.is_empty() {
        return Err(bad("say what changed, why it's left, or the answer"));
    }
    // As it stands now: a note marked on another computer isn't marked over.
    if let Err(error) = reviews::poll(app, &data).await {
        diag::warn("script", &format!("review notes: {error}"));
    }
    let (notes_of, script_id) = (data.clone(), id.clone());
    let notes = blocking(move || script_notes(&notes_of, &script_id)).await?;
    let wanted = wanted.trim_start_matches('[').trim_end_matches(']');
    let found = named_notes(notes.iter(), wanted);
    let [note_id] = found.as_slice() else {
        return Err(if found.is_empty() {
            not_found(format!(
                "No review note {wanted} on that script (edit feedback {} lists them).",
                short_id(&id)
            ))
        } else {
            bad(format!(
                "{wanted} could be {} notes: give its whole id",
                found.len()
            ))
        });
    };
    let note = notes
        .iter()
        .find(|note| text(note, "id") == Some(note_id.as_str()))
        .cloned()
        .unwrap_or(Value::Null);
    if !reviews::is_open(&note) && given.get("replace") != Some(&Value::Bool(true)) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!(
                "That note is done already: \"{}\" (--replace marks it again).",
                text(&note, "fixSummary").unwrap_or("")
            ),
        ));
    }
    if action == "unfixed" {
        reviews::agent_reply(app, &data, note_id, &words)
            .await
            .map_err(|why| ApiError::new(StatusCode::BAD_GATEWAY, why))?;
        return Ok(json!({ "note": note_id, "script": id, "status": "left open" }));
    }
    let dir = script_store::script_dir(&data, &id)?;
    let script = blocking(move || script_store::read(&dir)).await??;
    let mark = reviews::Mark {
        version: fixed_in(&script),
        ranges: Vec::new(),
        summary: words,
        outcome: (text(&note, "intent") == Some("suggestion")).then_some(if action == "done" {
            "accepted"
        } else {
            "rejected"
        }),
    };
    let landed = reviews::resolve(app, &data, note_id, &mark).await;
    let mut answer = json!({ "note": note_id, "script": id, "status": if action == "done" { "done" } else { "answered" } });
    if !landed {
        script_store::object(&mut answer).insert(
            "warning".to_owned(),
            json!("The review couldn't be told just now: Edit tries again by itself."),
        );
    }
    Ok(answer)
}

async fn script_mark_route(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    request: Request,
) -> ApiResult<Response> {
    let bytes = axum::body::to_bytes(request.into_body(), crate::http::body::BODY_LIMIT)
        .await
        .unwrap_or_default();
    let given: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Ok(Json(script_mark(&app, &id, &given).await?).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_note_is_named_by_its_start_and_fixed_in_the_version_that_has_it() {
        let notes = [
            json!({ "id": "note-alpha-1" }),
            json!({ "id": "note-beta-2", "parentId": null }),
            json!({ "id": "note-beta-3", "parentId": "note-beta-2" }),
            json!({ "id": "note-gone-4", "deleted": true }),
        ];
        let named = |id: &str| named_notes(notes.iter(), id);
        assert_eq!(named("note-alpha-1"), ["note-alpha-1"]);
        assert_eq!(named("note-b"), ["note-beta-2"], "never a reply");
        assert_eq!(named("note-").len(), 0, "too short to name one");
        assert_eq!(named("note-g").len(), 0);
        let script = |revision: i64| json!({ "revision": revision, "review": { "version": 2, "revision": 7 } });
        assert_eq!(fixed_in(&script(7)), 2, "shared since the fix");
        assert_eq!(fixed_in(&script(8)), 3, "not shared yet");
        assert_eq!(fixed_in(&json!({ "revision": 3 })), 1);
    }

    #[test]
    fn a_graphic_another_computer_rendered_is_rendered() {
        assert!(rendered_there(false, Some("09e8daa1e87c")));
        assert!(!rendered_there(false, None), "never rendered anywhere");
        assert!(!rendered_there(true, Some("09e8daa1e87c")), "changed here");
    }

    #[test]
    fn a_script_is_picked_by_any_of_its_names() {
        let rows = vec![
            json!({ "id": "6f1c2a9e-1d2b-4c3d-8e9f-0a1b2c3d4e50", "short": "abcde", "title": "Six Cases", "reviewUrl": null, "reviewToken": null }),
            json!({ "id": "7a000000-1d2b-4c3d-8e9f-0a1b2c3d4e51", "short": "fghij", "title": "Six Cases Two", "reviewUrl": null, "reviewToken": null }),
        ];
        let id = |query: &str| {
            pick_script(&rows, query)
                .unwrap()
                .and_then(|row| text(row, "id"))
                .map(str::to_owned)
        };
        assert_eq!(
            id("abcde").as_deref(),
            Some("6f1c2a9e-1d2b-4c3d-8e9f-0a1b2c3d4e50")
        );
        assert_eq!(
            id("six cases").as_deref(),
            Some("6f1c2a9e-1d2b-4c3d-8e9f-0a1b2c3d4e50")
        );
        assert_eq!(
            id("7a00").as_deref(),
            Some("7a000000-1d2b-4c3d-8e9f-0a1b2c3d4e51")
        );
        assert_eq!(
            id("two").as_deref(),
            Some("7a000000-1d2b-4c3d-8e9f-0a1b2c3d4e51")
        );
        assert!(pick_script(&rows, "cases").is_err());
        assert_eq!(id("zz"), None);
    }

    #[test]
    fn cut_ins_play_their_roles() {
        let script = json!({ "title": "A case", "clips": [
            { "id": "c1", "kind": "cut-in", "narration": "First." },
            { "id": "f1", "kind": "clip", "startMs": 0, "endMs": 1000 },
            { "id": "c2", "kind": "cut-in", "narration": "Then." },
            { "id": "f2", "kind": "clip", "startMs": 1000, "endMs": 2000 },
            { "id": "c3", "kind": "cut-in", "narration": "More." },
            { "id": "f3", "kind": "clip", "startMs": 2000, "endMs": 3000 },
            { "id": "c4", "kind": "cut-in", "narration": "The end." },
        ] });
        assert_eq!(
            purposes(&script),
            vec!["intro", "case-opening", "story-development", "conclusion"]
        );
    }
}
