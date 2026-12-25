//! The bots a person connected to Edit (Grok Bot, ChatGPT, Claude: any MCP client), as this computer sees them.
//!
//! A bot never speaks to a computer itself. It calls Edit's MCP server (the relay's `/mcp`, apps/relay/src/bots/),
//! which reaches the person's computers through their tunnels with the bot's own access token. That token is made for
//! the MCP server alone (its audience is the server's address, not "edit"), so the door (tunnel.rs) tells a bot from
//! the person and holds it to what's here:
//!
//!  - its person's own computers only, an admin's bot too, and always the computer the call names;
//!  - the routes in `ALLOWED` only: starting work, talking to the in-app agent, its frames and clips, exports and
//!    sharing, how Edit runs on the computer, and what its channels are taught. Nothing that signs out, deletes, changes
//!    people or other settings, or reads files. A route added to Edit is closed to bots until it's written here;
//!  - the fields in `FIELDS` only, so a bot can't use a route's file paths or attachments.
//!
//! What the person may not do (their channels, their kinds of video) is refused by the routes themselves, as it is
//! for them.
//!
//!   GET  /api/bots/computer                  what this computer is, how busy it is and how free (`score`, 0..100)
//!   PUT  /api/bots/computer                  {start_at_login?, show_in?} → {start_at_login, show_in}: how Edit runs here
//!   POST /api/bots/update                    {pause?} → {updating, now}: this computer's Edit updated once idle, or now
//!                                            with its agents paused for it (update_paused.rs)
//!   POST /api/bots/restart                   {now?} → {restarting, now}: Edit quit and opened again here, what was
//!                                            running carrying on after (update_paused.rs `restart`)
//!   GET  /api/bots/disk                      the disk's room, what Edit holds on it by project, and how much could go
//!   POST /api/bots/disk                      {freed, free}: that much let go now, as Settings > Storage's Free up
//!                                            space does it (cache_cleanup/by_hand.rs: only what comes back)
//!   GET  /api/bots/projects/{id}/frame       ?at=seconds&max=px: the edit's frame then, as a JPEG (`x-edit-length`)
//!   POST /api/bots/projects/{id}/clip        {start, end, kind: video|audio}: that stretch as a file, `{file, …}`
//!   POST /api/bots/lessons/{channel}         {lane?, name, text | change, note?, reason, for?, settled?} → {said}: a
//!                                            lesson added or changed (#226), as the channel's own agent keeps one with
//!                                            `remember`: a teacher's to do, refused when it clashes or reaches past the
//!                                            person's words. None is ever put away here. What's there is read with
//!                                            GET /api/host/lessons/{channel} (teaching_read.rs)
//!   POST /api/bots/diagnostics               {why}: this computer's report sent to the team's cloud, `{report}`
//!   POST /api/report                         {title, what, work?}: a problem filed on Edit's GitHub (`edit report`)
//!   GET  /files/{ticket}/{name}              a clip, by the unguessable ticket its answer gave (an hour), through the
//!                                            tunnel's door with no sign-in: bots download with nothing but a link
//!
//! Clips are rendered to a temporary folder and sent through the tunnel; nothing goes to R2.
//!
//! What a bot is told of (`attach`): each thing Edit tells the person of (`Window::notify`: a turn, idea, thumbnail,
//! script, share ended, with its review link), the feed's exports, notes and trouble that won't pass by itself, and an
//! import's questions (footage that couldn't be fetched), each once. Each goes to the relay (`POST /v1/bots/events`),
//! which wakes the bots that asked. Work Edit tries again by itself is never sent.
//!
//! What a project's agent makes and breaks while it works is its own to deal with (Dec 24: one edit woke its bot 38
//! times with graphics the agent was already mending, and six times with exports it made to check itself). Its exports
//! aren't told, and what fails is kept (`Troubles`) until its turn ends: then only what's still broken is told, in one
//! event for each cause.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use edit_engine::export::{ExportOptions, Format, Quality};
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use tokio::sync::mpsc;

use crate::events::{EditEvent, Severity};
use crate::files::now_ms;
use crate::headroom::{Headroom, Power};
use crate::http::body::Body;
use crate::http::error::{bad, failed, ApiResult};
use crate::routes::{blocking, live_or_404};
use crate::window::Notice;
use crate::{diag, App};

/// The bot a token was made for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bot {
    pub name: String,
    pub connection: String,
}

/// The MCP server's address, which a bot's token is made for: the team's own for the team's relay.
pub fn resource(relay: &str) -> String {
    if relay == crate::relay::DEFAULT_RELAY {
        "https://edit.spheceo.com/mcp".to_owned()
    } else {
        format!("{relay}/mcp")
    }
}

// ------------------------------------------------------------------------------------------------ what a bot may ask

/// Every route a bot's call may reach (`*`: one part of the path).
const ALLOWED: &[(&str, &str)] = &[
    ("GET", "/api/bots/computer"),
    ("PUT", "/api/bots/computer"),
    ("POST", "/api/bots/update"),
    ("POST", "/api/bots/restart"),
    ("GET", "/api/bots/disk"),
    ("POST", "/api/bots/disk"),
    ("GET", "/api/bots/projects/*/frame"),
    ("POST", "/api/bots/projects/*/clip"),
    ("POST", "/api/bots/diagnostics"),
    ("POST", "/api/bots/lessons/*"),
    ("GET", "/api/host/lessons/*"),
    ("GET", "/api/channels"),
    ("GET", "/api/host/projects"),
    ("GET", "/api/host/projects/*/state"),
    ("GET", "/api/host/projects/*/feedback"),
    ("GET", "/api/host/projects/*/chat"),
    ("POST", "/api/host/projects/*/answer"),
    ("GET", "/api/host/inflight"),
    ("GET", "/api/host/jobs"),
    ("GET", "/api/host/scripts"),
    ("GET", "/api/host/scripts/*/feedback"),
    ("GET", "/api/host/scripts/*/outline"),
    ("POST", "/api/host/scripts/pull"),
    ("POST", "/api/scripts/preview"),
    ("POST", "/api/projects"),
    ("POST", "/api/projects/*/script"),
    ("POST", "/api/projects/*/first-prompt"),
    ("GET", "/api/projects/*/agent"),
    ("POST", "/api/projects/*/agent"),
    ("POST", "/api/projects/*/agent/stop"),
    ("POST", "/api/projects/*/agent/pause"),
    ("POST", "/api/projects/*/agent/resume"),
    ("POST", "/api/projects/*/agent/queue/*/steer"),
    ("POST", "/api/projects/*/agent/queue/*/cancel"),
    ("GET", "/api/projects/*/export"),
    ("POST", "/api/projects/*/export"),
    ("POST", "/api/projects/*/export/cancel"),
    ("GET", "/api/projects/*/exports"),
    ("GET", "/api/projects/*/review"),
    ("POST", "/api/projects/*/share"),
    ("POST", "/api/projects/*/cloud/take"),
    ("POST", "/api/projects/*/cloud/open"),
    ("POST", "/api/projects/*/cloud/release"),
    ("POST", "/api/projects/*/footage/pull"),
    ("GET", "/api/projects/*/cloud"),
    ("POST", "/api/script/scripts/youtube"),
    ("POST", "/api/script/scripts/drive"),
    ("POST", "/api/script/scripts/compilation"),
    ("GET", "/api/script/scripts/*"),
    ("GET", "/api/script/scripts/*/chat"),
    ("POST", "/api/script/scripts/*/build"),
    ("POST", "/api/script/scripts/*/revise"),
    ("POST", "/api/script/scripts/*/stop"),
    ("POST", "/api/script/scripts/*/share"),
    ("POST", "/api/script/scripts/*/auto-edit"),
    ("POST", "/api/script/handoff/*/import"),
    ("POST", "/api/script/trello/card"),
    ("GET", "/api/ideas"),
    ("POST", "/api/ideas"),
    ("GET", "/api/ideas/*"),
    ("POST", "/api/ideas/*/chat"),
    ("POST", "/api/ideas/*/stop"),
    ("GET", "/api/thumbnails"),
    ("POST", "/api/thumbnails"),
    ("GET", "/api/thumbnails/*"),
    ("GET", "/api/thumbnails/*/render"),
    ("POST", "/api/thumbnails/*/chat"),
    ("POST", "/api/thumbnails/*/stop"),
    ("POST", "/api/thumbnails/*/share"),
];

/// Every field a bot's call may carry. Never a path, a file, attachments, a model or export options.
const FIELDS: &[&str] = &[
    "text",
    "send_id",
    "name",
    "title",
    "channel",
    "style",
    "url",
    "urls",
    "link",
    "links",
    "steer",
    "footage",
    "brief",
    "build",
    "note",
    "request",
    "question",
    "value",
    "start",
    "end",
    "kind",
    "person",
    "trello",
    "why",
    "ref",
    "case",
    "prompt",
    "card",
    "start_at_login",
    "show_in",
    "pause",
    "now",
    "lane",
    "change",
    "reason",
    "for",
    "settled",
];

/// The most a bot's call may send.
pub const BODY: usize = 256 * 1024;

/// Whether a bot's call may reach `path`.
pub fn permitted(method: &Method, path: &str) -> bool {
    let fits = |pattern: &str| {
        let mut asked = path.split('/');
        for part in pattern.split('/') {
            match asked.next() {
                Some(given) if part == "*" && !given.is_empty() => {}
                Some(given) if part == given => {}
                _ => return false,
            }
        }
        asked.next().is_none()
    };
    // The router reads an encoded path decoded; none a bot needs has anything encoded.
    !path.contains('%')
        && ALLOWED
            .iter()
            .any(|(verb, pattern)| *verb == method.as_str() && fits(pattern))
}

/// A bot's JSON with only the fields it may send; `None` when it isn't a JSON object.
pub fn only_fields(body: &[u8]) -> Option<Vec<u8>> {
    if body.is_empty() {
        return Some(Vec::new());
    }
    let given: Map<String, Value> = serde_json::from_slice(body).ok()?;
    let kept: Map<String, Value> = given
        .into_iter()
        .filter(|(name, _)| FIELDS.contains(&name.as_str()))
        .collect();
    serde_json::to_vec(&kept).ok()
}

// ------------------------------------------------------------------------------------------------ this App's side

/// A clip waiting to be fetched: its folder goes with it.
struct Ticket {
    dir: Arc<tempfile::TempDir>,
    name: String,
    until: u64,
}

/// How often projects are looked at for a new question of their import's.
const QUESTIONS_EVERY: Duration = Duration::from_secs(15);

/// Something a bot may be told of.
enum Heard {
    Notice(Notice),
    Feed(EditEvent),
}

#[derive(Default)]
pub struct Bots {
    tickets: Mutex<HashMap<String, Ticket>>,
    /// One clip is made at a time.
    making: tokio::sync::Mutex<()>,
    /// Whether this Edit tells bots anything (`attach`; a trial server doesn't).
    telling: AtomicBool,
}

/// How long a clip's link works.
const TICKET_MS: u64 = 60 * 60_000;
/// The most clips kept at once.
const TICKETS: usize = 12;

impl Bots {
    fn keep(&self, dir: tempfile::TempDir, name: &str) -> Result<String, String> {
        let mut bytes = [0_u8; 32];
        getrandom::fill(&mut bytes).map_err(|_| "no randomness for a link".to_owned())?;
        let ticket = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        let now = now_ms();
        let mut tickets = self.tickets.lock();
        tickets.retain(|_, one| one.until > now);
        while tickets.len() >= TICKETS {
            let oldest = tickets
                .iter()
                .min_by_key(|(_, one)| one.until)
                .map(|(key, _)| key.clone());
            let Some(oldest) = oldest else { break };
            tickets.remove(&oldest);
        }
        tickets.insert(
            ticket.clone(),
            Ticket {
                dir: Arc::new(dir),
                name: name.to_owned(),
                until: now + TICKET_MS,
            },
        );
        Ok(ticket)
    }

    /// The clip `path` (`/files/{ticket}/{name}`) names, while its link works.
    fn found(&self, path: &str) -> Option<(Arc<tempfile::TempDir>, PathBuf)> {
        let (ticket, name) = path.strip_prefix("/files/")?.split_once('/')?;
        let mut tickets = self.tickets.lock();
        let now = now_ms();
        tickets.retain(|_, one| one.until > now);
        let one = tickets.get(ticket).filter(|one| one.name == name)?;
        Some((Arc::clone(&one.dir), one.dir.path().join(&one.name)))
    }
}

/// A clip by its link, for the door: no sign-in, the ticket is the key.
pub async fn file(app: &App, method: &Method, headers: &HeaderMap, path: &str) -> Response {
    let Some((held, file)) = app.bots.found(path) else {
        return (StatusCode::NOT_FOUND, "This link has expired.").into_response();
    };
    let mut answer = crate::http::files::serve_file(method, headers, file).await;
    // Opened by now: its folder may go while it's still being read.
    drop(held);
    answer.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    answer
}

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/bots/computer", get(computer).put(change_computer))
        .route("/api/bots/update", post(update))
        .route("/api/bots/restart", post(restart))
        .route("/api/bots/disk", get(disk).post(free_disk))
        .route("/api/bots/projects/{id}/frame", get(frame))
        .route("/api/bots/projects/{id}/clip", post(clip))
        .route("/api/bots/diagnostics", post(diagnostics))
        .route("/api/bots/lessons/{channel}", post(teach))
        .route("/api/report", post(report))
}

// ------------------------------------------------------------------------------------------------ this computer

/// What doesn't change while Edit runs.
#[derive(Clone, Default)]
struct Specs {
    os: Option<String>,
    chip: Option<String>,
    gpu: Vec<String>,
}

/// `PRETTY_NAME` of /etc/os-release.
fn linux_name(release: &str) -> Option<String> {
    release
        .lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="))
        .map(|name| name.trim_matches('"').to_owned())
        .filter(|name| !name.is_empty())
}

/// `model name` of /proc/cpuinfo.
fn linux_chip(info: &str) -> Option<String> {
    info.lines()
        .find(|line| line.starts_with("model name"))
        .and_then(|line| line.split_once(':'))
        .map(|(_, name)| name.trim().to_owned())
        .filter(|name| !name.is_empty())
}

fn read_specs() -> Specs {
    let time = Duration::from_secs(5);
    let said = |command: &[&str]| {
        crate::process::output_of(command, time)
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
    };
    if cfg!(target_os = "macos") {
        let chip = said(&["sysctl", "-n", "machdep.cpu.brand_string"]);
        return Specs {
            os: said(&["sw_vers", "-productVersion"]).map(|version| format!("macOS {version}")),
            // Apple silicon's graphics are the chip's own.
            gpu: chip.clone().into_iter().collect(),
            chip,
        };
    }
    Specs {
        os: std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|text| linux_name(&text)),
        chip: std::fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|text| linux_chip(&text)),
        gpu: crate::process::which("nvidia-smi")
            .and_then(|_| {
                said(&[
                    "nvidia-smi",
                    "--query-gpu=name,memory.total",
                    "--format=csv,noheader",
                ])
            })
            .map(|text| text.lines().map(|line| line.trim().to_owned()).collect())
            .unwrap_or_default(),
    }
}

async fn specs() -> Specs {
    static READ: OnceLock<Specs> = OnceLock::new();
    if let Some(read) = READ.get() {
        return read.clone();
    }
    let read = tokio::task::spawn_blocking(read_specs)
        .await
        .unwrap_or_default();
    READ.get_or_init(|| read).clone()
}

/// How free this computer is for more work, 0 (full) to 100 (nothing on it): the tighter of its processors and its
/// memory counts most, then its graphics and the agents already on it; a laptop on its battery comes later.
pub fn score(room: &Headroom, agents: usize, exports: usize) -> u8 {
    let share = |used: f64, of: f64| {
        if of > 0.0 {
            (used / of).clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    let cpu = share(room.load.now, room.load.cores as f64);
    let total = room.memory.total_bytes as f64;
    let memory = share(total - room.memory.available_bytes as f64, total);
    let gpu = room.gpu_busy.unwrap_or(0.0).clamp(0.0, 1.0);
    let work = (agents as f64 * 0.25 + exports as f64 * 0.35).min(1.0);
    let busy = 0.45 * cpu.max(memory) + 0.15 * cpu.min(memory) + 0.15 * gpu + 0.25 * work;
    let battery = if room.power == Power::Battery {
        0.15
    } else {
        0.0
    };
    ((1.0 - busy - battery).clamp(0.0, 1.0) * 100.0).round() as u8
}

async fn computer(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let (kind, model) = crate::tunnel::hardware().await;
    let specs = specs().await;
    let working = crate::project_state::in_flight_all(&app).await?;
    let worker = Arc::clone(&app);
    let (machine, disk, agents, exports, login) = blocking(move || {
        (
            crate::accounts::machine_id(),
            crate::cache_cleanup::disk_space(worker.store.home()),
            worker.agent.running_projects().len(),
            worker.exports.running().len(),
            crate::platform::host_on(worker.store.home()),
        )
    })
    .await?;
    let room = app.platform.headroom.headroom();
    let used = room
        .memory
        .total_bytes
        .saturating_sub(room.memory.available_bytes);
    Ok(Json(json!({
        "machine": machine,
        "name": app.machine,
        "kind": kind,
        "model": model,
        "build": crate::config::current_build(),
        "os": specs.os,
        "chip": specs.chip,
        "cores": room.load.cores,
        "gpu": specs.gpu,
        "memory": { "used": used, "total": room.memory.total_bytes, "level": room.memory.level },
        "storage": disk.map(|(free, total)| json!({ "free": free, "total": total })),
        "load": { "cpu": room.load.now / room.load.cores.max(1) as f64, "trend": room.load.trend, "gpu": room.gpu_busy },
        "power": room.power,
        "start_at_login": login,
        "show_in": crate::show_in::read(app.store.home()),
        "score": score(&room, agents, exports),
        "agents": agents,
        "exports": exports,
        "needs_you": needs_you(&app, &working),
        "update": crate::update_paused::standing(&app),
        "restarts": true,
        "disk": true,
        "teaches": true,
        "working": working,
    }))
    .into_response())
}

/// The edits here that wait on the person: what an agent asked at the end of its turn in the last days, and the
/// questions of those with something going on.
fn needs_you(app: &App, working: &[Value]) -> Vec<Value> {
    let said = |id: &str, name: &str, asks: &str| json!({ "work": format!("edit:{id}"), "name": name, "asks": asks });
    let mut out: Vec<Value> = app
        .agent
        .all_asks(now_ms().saturating_sub(crate::project_state::RECENT_MS))
        .into_iter()
        .filter_map(|(id, asks)| Some(said(&id, &app.store.get(&id)?.project.name, &asks)))
        .collect();
    for one in working {
        let field = |name: &str| one.get(name).and_then(Value::as_str).unwrap_or_default();
        let questions = one.get("questions").and_then(Value::as_array);
        for question in questions.into_iter().flatten() {
            let asks = question.get("asks").and_then(Value::as_str);
            out.push(said(field("id"), field("name"), asks.unwrap_or_default()));
        }
    }
    out
}

/// The projects said by name of what Edit holds: the largest.
const DISK_PROJECTS: usize = 15;

/// What fills this computer's disk (#234), read as Settings > Storage reads it. Nothing is deleted.
async fn disk(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let done = crate::cache_cleanup::Cleaner::done_on_home(&app).await;
    let could = crate::cache_cleanup::by_hand::free_up(&app, true)
        .await
        .map_err(failed)?;
    let worker = Arc::clone(&app);
    let (view, space) = blocking(move || {
        let mut ctx = crate::platform::cache_context(&worker);
        ctx.done = done;
        (
            worker.platform.cleaner.view(&ctx, now_ms()),
            crate::cache_cleanup::disk_space(worker.store.home()),
        )
    })
    .await?;
    let bytes_of = |one: &Value| one.get("bytes").and_then(Value::as_u64).unwrap_or(0);
    let projects: Vec<Value> = view
        .get("projects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|one| one.get("name").is_some_and(Value::is_string) && bytes_of(one) > 0)
        .take(DISK_PROJECTS)
        .map(|one| {
            json!({
                "work": format!("edit:{}", one.get("id").and_then(Value::as_str).unwrap_or_default()),
                "name": one.get("name"),
                "bytes": bytes_of(one),
                "state": one.get("state"),
                "why": one.get("why"),
            })
        })
        .collect();
    let (free, total) = space.map_or((None, None), |(free, total)| (Some(free), Some(total)));
    Ok(Json(json!({
        "free": free,
        "total": total,
        "keeps_free": view.get("keepFree"),
        "held": bytes_of(&view),
        "could_free": could.bytes,
        "areas": view.get("areas"),
        "projects": projects,
    }))
    .into_response())
}

/// How long a bot's call waits for it: it goes on by itself after, well within what the relay waits for an answer.
const FREE_ANSWER: Duration = Duration::from_secs(15);

async fn free_disk(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let worker = Arc::clone(&app);
    let mut freeing =
        tokio::spawn(async move { crate::cache_cleanup::by_hand::free_up(&worker, false).await });
    let answer = match tokio::time::timeout(FREE_ANSWER, &mut freeing).await {
        Ok(done) => {
            let freed = done
                .map_err(|error| failed(error.to_string()))?
                .map_err(failed)?;
            json!({ "freed": freed.bytes, "free": freed.free })
        }
        Err(_) => json!({ "freeing": true }),
    };
    Ok(Json(answer).into_response())
}

async fn update(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let body = Body::optional(request).await?;
    let pause = body.boolean("pause")?.unwrap_or(false);
    let said = crate::update_paused::ask(&app, pause)
        .await
        .map_err(failed)?;
    Ok(Json(said).into_response())
}

async fn restart(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let body = Body::optional(request).await?;
    let now = body.boolean("now")?.unwrap_or(false);
    let said = crate::update_paused::restart(&app, now).map_err(failed)?;
    Ok(Json(said).into_response())
}

/// A lesson of a channel's, or its group's, added or changed as its person asked their bot, without a project's agent to
/// carry it (#226).
async fn teach(
    State(app): State<Arc<App>>,
    Path(channel): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let mut args = Map::new();
    for (name, kept) in [
        ("name", "skill"),
        ("text", "text"),
        ("change", "change"),
        ("note", "note"),
        ("reason", "reason"),
        ("for", "for"),
        ("settled", "settled"),
    ] {
        let given = body
            .raw(name)
            .and_then(|raw| serde_json::from_str::<Value>(raw.get()).ok());
        if let Some(value) = given.filter(|value| !value.is_null()) {
            args.insert(kept.to_owned(), value);
        }
    }
    let args = Value::Object(args);
    let lane = body.string("lane")?.unwrap_or_else(|| "edit".to_owned());
    let found = crate::channels::read(&app, &channel).await?;
    let key = crate::channels::key_of(&found).to_owned();
    let said = if lane == "edit" {
        crate::library_tools::remember_edit_lesson(&app, "", args, Some(&key)).await
    } else {
        let place = crate::lanes::Place::named(&key, &lane, "")
            .ok_or_else(|| bad("lane is edit, script, ideas or thumbnails"))?;
        crate::lanes::remember(&app, &place, &args).await
    }
    .map_err(bad)?;
    diag::info("bots", &format!("a bot taught {key}'s {lane}: {said}"));
    Ok(Json(json!({ "said": said.trim() })).into_response())
}

/// How Edit runs on this computer, as its person asked their bot. Never what would leave the computer out of reach: an
/// Edit that's only running because it starts at login would stop, and nothing here could start it again.
async fn change_computer(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let given = |name: &str| {
        body.raw(name)
            .and_then(|raw| serde_json::from_str::<Value>(raw.get()).ok())
    };
    let login = match given("start_at_login") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(on)) => Some(on),
        Some(_) => return Err(bad("start_at_login is true or false")),
    };
    let place = body.string("show_in")?;
    if login == Some(false) && std::env::args_os().any(|arg| arg == "--service") {
        return Err(bad(format!(
            "Edit is only running on {0} because it starts at login. Turning that off would close it, and it couldn't be opened from here again. Turn it off in Edit's Settings on {0}.",
            app.machine
        )));
    }
    if let Some(place) = place.as_deref() {
        crate::show_in::set(&app, place)?;
    }
    let home = app.store.home().to_path_buf();
    let mut on = blocking(move || crate::platform::host_on(&home)).await?;
    if let Some(login) = login.filter(|login| *login != on) {
        on = crate::routes::host_ops::set_mode(&app, login, "a bot").await?;
    }
    Ok(
        Json(json!({ "start_at_login": on, "show_in": crate::show_in::read(app.store.home()) }))
            .into_response(),
    )
}

// ------------------------------------------------------------------------------------------------ frames and clips

/// The most a frame's longest side is, in pixels.
const FRAME_MOST: u32 = 1920;

async fn frame(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> ApiResult<Response> {
    let asked = |name: &str| {
        query
            .as_deref()
            .and_then(|query| crate::http::host::query_param(query, name))
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|value| value.is_finite() && *value >= 0.0)
    };
    let at = asked("at").ok_or_else(|| bad("at is a time in seconds"))?;
    let max = asked("max").map_or(1024, |max| (max as u32).clamp(160, FRAME_MOST));
    let live = {
        let app = Arc::clone(&app);
        blocking(move || live_or_404(&app, &id)).await??
    };
    let fps = live.project.fps();
    let length = live.project.duration();
    let number = (at * fps).round() as i64;
    if number >= length {
        return Err(bad(format!(
            "the edit is {:.1} seconds long",
            length as f64 / fps
        )));
    }
    let (images, _) = crate::render::frames_with_effects(&app, &live, vec![number], max)
        .await
        .map_err(failed)?;
    let image = images
        .into_iter()
        .next()
        .ok_or_else(|| failed("the frame didn't render"))?;
    let (bytes, mime) = blocking(move || edit_engine::render::encode_for_agent(&image))
        .await?
        .map_err(failed)?;
    let mut answer = ([(header::CONTENT_TYPE, mime)], bytes).into_response();
    if let Ok(length) = HeaderValue::from_str(&format!("{:.2}", length as f64 / fps)) {
        answer.headers_mut().insert("x-edit-length", length);
    }
    Ok(answer)
}

/// The longest clips a bot is made, in seconds.
pub const VIDEO_SECONDS: f64 = 60.0;
pub const AUDIO_SECONDS: f64 = 600.0;
/// A clip not made by now is given up on.
const CLIP_WAIT: Duration = Duration::from_secs(240);

/// Stops the render when nobody waits for it any more.
struct Stop(Arc<AtomicBool>);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

async fn clip(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: axum::extract::Request,
) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let number = |name: &str| -> ApiResult<f64> {
        body.value(name)?
            .and_then(|value| value.as_f64())
            .filter(|value| value.is_finite() && *value >= 0.0)
            .ok_or_else(|| bad(format!("{name} is a time in seconds")))
    };
    let (start, end) = (number("start")?, number("end")?);
    let sound = match body.string("kind")?.as_deref() {
        None | Some("video") => false,
        Some("audio") => true,
        Some(_) => return Err(bad("kind is video or audio")),
    };
    let most = if sound { AUDIO_SECONDS } else { VIDEO_SECONDS };
    if end <= start {
        return Err(bad("end comes after start"));
    }
    if end - start > most {
        return Err(bad(format!(
            "that's {:.0} seconds: {} clips go up to {most:.0}",
            end - start,
            if sound { "audio" } else { "video" }
        )));
    }
    let live = {
        let (app, id) = (Arc::clone(&app), id.clone());
        blocking(move || live_or_404(&app, &id)).await??
    };
    let fps = live.project.fps();
    let from = (start * fps).round() as i64;
    let to = live.project.duration().min((end * fps).round() as i64);
    if to <= from {
        return Err(bad(format!(
            "the edit is {:.1} seconds long",
            live.project.duration() as f64 / fps
        )));
    }
    let _turn =
        app.bots.making.try_lock().map_err(|_| {
            bad("another clip is being made on this computer: ask again in a moment")
        })?;
    if !app.exports.running().is_empty() {
        return Err(bad(
            "an export is running on this computer: ask for the clip once it's done, or for frames now",
        ));
    }
    let options = ExportOptions {
        format: if sound { Format::Mp3 } else { Format::H264 },
        size: Some(480),
        range: Some([from, to]),
        quality: Quality::Balanced,
        audio: true,
        loudness: None,
        ..Default::default()
    };
    let name = if sound { "clip.mp3" } else { "clip.mp4" };
    let stop = Stop(Arc::default());
    let cancel = Arc::clone(&stop.0);
    let worker = Arc::clone(&app);
    let project = Arc::clone(&live.project);
    let made = tokio::time::timeout(
        CLIP_WAIT,
        blocking(move || -> Result<(tempfile::TempDir, u64), String> {
            let dir = tempfile::Builder::new()
                .prefix("edit-clip-")
                .tempdir()
                .map_err(|error| error.to_string())?;
            let project = crate::missing_media::playable(worker.store.home(), &project);
            let project = crate::cloud_media::for_export_checked(&worker, &project)?;
            let plan = edit_engine::render::export_plan(&project, &options)?;
            let out = dir.path().join(name);
            edit_engine::media::as_background(|| {
                edit_engine::render::export_file_of(
                    &project,
                    &options,
                    &plan,
                    &out,
                    &worker.store.cache_dir(),
                    &Default::default(),
                    &crate::exports::contents_of(&project),
                    &cancel,
                    |_| {},
                )
            })?;
            let bytes = std::fs::metadata(&out)
                .map_err(|error| error.to_string())?
                .len();
            Ok((dir, bytes))
        }),
    )
    .await
    .map_err(|_| failed("the clip took too long to make: ask for a shorter one"))??;
    let (dir, bytes) = made.map_err(failed)?;
    let ticket = app.bots.keep(dir, name).map_err(failed)?;
    Ok(Json(json!({
        "file": format!("{ticket}/{name}"),
        "kind": if sound { "audio" } else { "video" },
        "bytes": bytes,
        "start": from as f64 / fps,
        "end": to as f64 / fps,
        "expires_in": TICKET_MS / 1000,
    }))
    .into_response())
}

// ------------------------------------------------------------------------------------------------ problems

/// This computer's report in the team's cloud (admins read it). What's returned names it in the public issue: the
/// number its file's name ends in, without the computer's name before it.
async fn send_diagnostics(app: &App, why: &str) -> Result<String, String> {
    let report = crate::remote_actions::report_for_team(app, why).await;
    let key = crate::problem_reports::send_agent(app, &report).await?;
    Ok(report_id(&key))
}

fn report_id(key: &str) -> String {
    let name = key.strip_suffix(".txt").unwrap_or(key);
    name.rsplit('-').next().unwrap_or(name).to_owned()
}

async fn diagnostics(
    State(app): State<Arc<App>>,
    request: axum::extract::Request,
) -> ApiResult<Response> {
    let why = Body::optional(request)
        .await?
        .string("why")?
        .unwrap_or_default();
    let why: String = why.chars().take(4_000).collect();
    let report = send_diagnostics(&app, &format!("A bot reported a problem: {why}"))
        .await
        .map_err(failed)?;
    Ok(Json(json!({ "report": report })).into_response())
}

/// `edit report`: the diagnostics sent, then the issue filed by the relay, which holds the GitHub key.
async fn report(
    State(app): State<Arc<App>>,
    request: axum::extract::Request,
) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let title = body.required_string("title")?;
    let what = body.string("what")?.unwrap_or_default();
    let work = body.string("work")?;
    if title.trim().is_empty() {
        return Err(bad("say what's wrong in a few words"));
    }
    // Names the public issue mustn't have; the relay takes them out.
    let mut hide = vec![app.machine.clone()];
    if let Some(id) = work.as_deref().and_then(|work| work.strip_prefix("edit:")) {
        if let Some(live) = app.store.get(id) {
            hide.push(live.project.name.clone());
        }
    }
    let sent = send_diagnostics(&app, &format!("Reported: {title}\n{what}")).await;
    if let Err(why) = &sent {
        diag::warn("bots", &format!("a problem report's diagnostics: {why}"));
    }
    let issue = app
        .relay
        .json(
            reqwest::Method::POST,
            "/v1/bots/report",
            Some(&json!({
                "title": diag::for_team(&title),
                "what": diag::for_team(&what),
                "work": work,
                "hide": hide,
                "report": sent.ok(),
                "build": crate::config::current_build(),
            })),
            "problem reports",
            Duration::from_secs(30),
        )
        .await
        .map_err(|error| failed(error.message()))?;
    Ok(Json(issue).into_response())
}

// ------------------------------------------------------------------------------------------------ what a bot is told of

/// The work a page's path names, as bots name it.
fn work_of(path: &str) -> Option<String> {
    let mut parts = path.trim_start_matches('/').split(['/', '?']);
    let kind = match parts.next()? {
        "p" => "edit",
        "scripts" => "script",
        "ideas" => "idea",
        "thumbnails" => "thumbnail",
        _ => return None,
    };
    let id = parts.next().filter(|id| !id.is_empty())?;
    Some(format!("{kind}:{id}"))
}

/// A notice as an event: `None` for one about no work.
fn event_of_notice(notice: &Notice) -> Option<Value> {
    let work = work_of(&notice.path)?;
    let title = notice.title.to_lowercase();
    let what = if title.contains("needs you") || title.contains("has a question") {
        "needs_answer"
    } else if ["stopped", "failed", "couldn't", "didn't"]
        .iter()
        .any(|word| title.contains(word))
    {
        "failed"
    } else {
        "finished"
    };
    Some(json!({
        "id": notice.key,
        "what": what,
        "work": work,
        "text": format!("{}: {}", notice.title, notice.body),
    }))
}

/// A line of the feed as an event: exports, notes, and trouble that needs somebody. Everything else is progress, or
/// something Edit tries again by itself.
fn event_of_feed(event: &EditEvent) -> Option<Value> {
    let project = event.project.as_ref()?;
    let field = |name: &str| event.data.as_ref().and_then(|data| data.get(name));
    let state = field("state").and_then(Value::as_str);
    let what = match (event.kind.as_str(), event.severity) {
        // The turn's end is a notice's to say.
        ("agent", _) if state.is_none() => return None,
        ("notes", _) => "feedback",
        // A share's file and a batch's stretches are told of by what they're part of.
        ("export", Severity::Info)
            if field("path").is_some() && field("part") != Some(&json!(true)) =>
        {
            "finished"
        }
        // The version's own file, not each other language's.
        ("full", Severity::Info)
            if field("done") == Some(&json!(true))
                && field("language").is_none_or(Value::is_null) =>
        {
            "finished"
        }
        _ if state == Some("waiting") && field("retry_at").is_none() => "needs_answer",
        (_, Severity::Error) if field("retry_at").is_none() => "failed",
        _ => return None,
    };
    let text = if event.kind == "full" && what == "finished" {
        "its review link has the full-quality video to download now".to_owned()
    } else if what == "finished" {
        "the export is done".to_owned()
    } else {
        event.text.clone()
    };
    Some(json!({
        "id": format!("feed:{}:{}:{}", project.id, event.at, event.seq),
        "what": what,
        "work": format!("edit:{}", project.id),
        "text": format!("{}: {text}", project.name),
    }))
}

/// How long a failure is kept with no agent at work on it: what fails for one cause fails together.
const TROUBLE_MS: u64 = 15_000;
/// How often what's kept is looked at.
const TROUBLES_EVERY: Duration = Duration::from_secs(5);
/// How many times a graphic Edit tries again by itself fails before somebody is told (it's tried every 5 minutes).
const TRIES: u32 = 4;

/// One thing that failed and hasn't come right.
struct Trouble {
    name: String,
    project: String,
    /// The graphic it is, when it's one's render.
    effect: Option<String>,
    why: String,
    since: u64,
    times: u32,
    again: bool,
}

/// What failed, kept while its project's agent works on it or Edit tries it again.
#[derive(Default)]
struct Troubles {
    open: BTreeMap<(String, String), Trouble>,
    /// The graphics bots were told of, and why, until they render: the same news isn't told twice.
    told: HashMap<(String, String), String>,
}

impl Troubles {
    /// Takes `event` when it's a failure to keep (`true`), and lets go of what it says came right.
    fn heard(&mut self, event: &EditEvent, now: u64) -> bool {
        let Some(project) = &event.project else {
            return false;
        };
        let field = |name: &str| event.data.as_ref().and_then(|data| data.get(name));
        let effect = field("effect").and_then(Value::as_str);
        let key = (
            project.id.clone(),
            format!("{}:{}", event.kind, effect.unwrap_or_default()),
        );
        let right = match event.kind.as_str() {
            "render" => field("done") == Some(&json!(true)),
            "export" => field("path").is_some(),
            _ => false,
        };
        if event.severity != Severity::Error {
            if right {
                self.open.remove(&key);
                self.told.remove(&key);
            }
            return false;
        }
        if event_of_feed(event).is_none() {
            return false;
        }
        let why = effect
            .and(field("why"))
            .and_then(Value::as_str)
            .map_or_else(|| event.text.clone(), str::to_owned);
        let before = self.open.get(&key);
        let trouble = Trouble {
            name: project.name.clone(),
            project: project.id.clone(),
            effect: effect.map(str::to_owned),
            why,
            since: before.map_or(now, |one| one.since),
            times: before.map_or(1, |one| one.times.saturating_add(1)),
            again: field("again") == Some(&json!(true)),
        };
        self.open.insert(key, trouble);
        true
    }

    /// The events for what's still broken where no agent is at work (`busy`), one for each project and cause.
    fn due(&mut self, busy: &HashSet<String>, now: u64) -> Vec<Value> {
        let ready: Vec<(String, String)> = self
            .open
            .iter()
            .filter(|(_, one)| {
                !busy.contains(&one.project)
                    && now.saturating_sub(one.since) >= TROUBLE_MS
                    && (!one.again || one.times >= TRIES)
            })
            .map(|(key, _)| key.clone())
            .collect();
        let mut causes: BTreeMap<(String, String), Vec<Trouble>> = BTreeMap::new();
        for key in ready {
            let Some(one) = self.open.remove(&key) else {
                continue;
            };
            if one.effect.is_some()
                && self.told.insert(key, one.why.clone()).as_ref() == Some(&one.why)
            {
                continue;
            }
            causes
                .entry((one.project.clone(), one.why.clone()))
                .or_default()
                .push(one);
        }
        causes
            .into_iter()
            .filter_map(|((project, why), all)| {
                let first = all.first()?;
                let names: Vec<&str> = all.iter().filter_map(|one| one.effect.as_deref()).collect();
                let text = match names.as_slice() {
                    [] => why,
                    [one] if first.times > 1 => {
                        format!("{one} didn't render in {} tries: {why}", first.times)
                    }
                    [one] => format!("{one} didn't render: {why}"),
                    many => format!(
                        "{} graphics didn't render ({}): {why}",
                        many.len(),
                        some_of(many)
                    ),
                };
                Some(json!({
                    "id": format!("trouble:{project}:{}:{now}", names.first().unwrap_or(&"")),
                    "what": "failed",
                    "work": format!("edit:{project}"),
                    "text": format!(
                        "{}: {text}{}",
                        first.name,
                        if all.iter().all(|one| one.again) { ". Edit keeps trying" } else { "" }
                    ),
                }))
            })
            .collect()
    }
}

/// "a, b, c and 13 more".
fn some_of(names: &[&str]) -> String {
    let shown: Vec<&str> = names.iter().take(3).copied().collect();
    let more = names.len().saturating_sub(shown.len());
    if more == 0 {
        shown.join(", ")
    } else {
        format!("{} and {more} more", shown.join(", "))
    }
}

/// Whether `event` is a file its project's agent made while still at work: the end of its turn is what's told.
fn agents_own(event: &EditEvent, busy: &HashSet<String>) -> bool {
    event.kind == "export"
        && event.severity == Severity::Info
        && event.data.as_ref().and_then(|data| data.get("by_agent")) == Some(&json!(true))
        && event
            .project
            .as_ref()
            .is_some_and(|project| busy.contains(&project.id))
}

/// The questions imports ask that bots have been told of, by project and question.
#[derive(Default)]
struct Asked(HashMap<(String, String), bool>);

impl Asked {
    /// The events for what `project` asks now (`questions_of`'s rows) and hadn't when last looked at. One's id is the
    /// same from any computer and after a restart, so the relay tells it once; asked again after it was answered, it's
    /// a new one. An import that stopped is the feed's to say.
    fn new_ones(&mut self, project: &str, name: &str, questions: &[Value], now: u64) -> Vec<Value> {
        let field = |row: &Value, key: &str| row[key].as_str().unwrap_or_default().to_owned();
        let mut open = HashSet::new();
        let mut out = Vec::new();
        for question in questions.iter().filter(|one| one["kind"] == "footage") {
            let asks = field(question, "asks");
            // While it waits, and once laid out without it: the same file, asked anew.
            let stage = if asks.starts_with("Laid out") {
                "laid"
            } else {
                "waits"
            };
            let which = format!("{}:{stage}", field(question, "id"));
            open.insert(which.clone());
            let before = self.0.insert((project.to_owned(), which.clone()), true);
            if before == Some(true) {
                continue;
            }
            let again = before.map_or_else(String::new, |_| format!(":{now}"));
            out.push(json!({
                "id": format!("question:{project}:{which}{again}"),
                "what": "needs_answer",
                "work": format!("edit:{project}"),
                "text": format!("{name}: {asks}"),
            }));
        }
        for ((of, which), asking) in &mut self.0 {
            if of == project && !open.contains(which) {
                *asking = false;
            }
        }
        out
    }
}

/// Looks for new questions on the projects saved since the last look and those with an import here. Ends with the app.
fn watch_questions(app: &Arc<App>) {
    let mut heard = app.store.events.subscribe();
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        use tokio::sync::broadcast::error::RecvError;
        let mut asked = Asked::default();
        let mut saved: HashSet<String> = HashSet::new();
        let mut look = tokio::time::interval(QUESTIONS_EVERY);
        look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                event = heard.recv() => match event {
                    Ok(event) => {
                        saved.extend(event.change.as_ref().map(|change| change.id.clone()));
                        continue;
                    }
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => return,
                },
                _ = look.tick() => {}
            }
            let Some(app) = weak.upgrade() else { return };
            if !app.accounts.has_session() {
                continue;
            }
            saved.extend(app.project_scripts.ids());
            let (worker, ids) = (Arc::clone(&app), std::mem::take(&mut saved));
            let found = blocking(move || {
                ids.into_iter()
                    .filter_map(|id| {
                        let live = worker.store.get(&id)?;
                        let asks = crate::project_state::questions_of(&worker, &live.project);
                        Some((id, live.project.name.clone(), asks))
                    })
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default();
            for (id, name, questions) in found {
                for mut event in asked.new_ones(&id, &name, &questions, now_ms()) {
                    if let Some(event) = event.as_object_mut() {
                        event.insert("at".to_owned(), json!(now_ms()));
                    }
                    send_on(&app, event);
                }
            }
        }
    });
}

/// Starts telling the relay what the person's bots may want to know. Ends with the app.
pub fn attach(app: &Arc<App>) {
    app.bots.telling.store(true, Ordering::Relaxed);
    watch_questions(app);
    let (send, mut heard) = mpsc::unbounded_channel();
    app.platform.window.on_notice({
        let send = send.clone();
        move |notice| {
            let _ = send.send(Heard::Notice(notice.clone()));
        }
    });
    let mut feed = app.feed.subscribe();
    tokio::spawn(async move {
        loop {
            match feed.recv().await {
                Ok(event) => {
                    if send.send(Heard::Feed(event)).is_err() {
                        return;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            }
        }
    });
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        let busy =
            |app: &App| -> HashSet<String> { app.agent.running_projects().into_iter().collect() };
        let mut troubles = Troubles::default();
        let mut look = tokio::time::interval(TROUBLES_EVERY);
        look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Ends when the app, which holds the sender, is dropped.
        loop {
            let one = tokio::select! {
                one = heard.recv() => match one {
                    Some(one) => one,
                    None => return,
                },
                _ = look.tick() => {
                    let Some(app) = weak.upgrade() else { return };
                    if troubles.open.is_empty() || !app.accounts.has_session() {
                        continue;
                    }
                    for mut event in troubles.due(&busy(&app), now_ms()) {
                        if let Some(fields) = event.as_object_mut() {
                            fields.insert("at".to_owned(), json!(now_ms()));
                        }
                        send_on(&app, event);
                    }
                    continue;
                }
            };
            let event = match &one {
                Heard::Notice(notice) => event_of_notice(notice),
                Heard::Feed(event) if troubles.heard(event, now_ms()) => None,
                Heard::Feed(event) => event_of_feed(event),
            };
            let Some(mut event) = event else { continue };
            let Some(app) = weak.upgrade() else { return };
            if !app.accounts.has_session()
                || matches!(&one, Heard::Feed(event) if agents_own(event, &busy(&app)))
            {
                continue;
            }
            if let Some(fields) = event.as_object_mut() {
                fields.insert("at".to_owned(), json!(now_ms()));
                if let Some((link, full)) = shared_link(&app, &one) {
                    fields.insert("review_link".to_owned(), json!(link));
                    fields.insert("full_quality".to_owned(), json!(full));
                }
            }
            send_on(&app, event);
        }
    });
}

/// The review link an edit's share just put up or brought up to date, and whether the full-quality video is on it: a
/// share's link comes first with the copy people watch, and its file lands behind it.
fn shared_link(app: &App, heard: &Heard) -> Option<(String, bool)> {
    let (project, full) = match heard {
        Heard::Notice(notice) => {
            if !notice.key.starts_with("share:") || notice.title != crate::reviews::SHARED {
                return None;
            }
            (notice.path.strip_prefix("/p/")?, false)
        }
        Heard::Feed(event) => {
            if event.kind != "full" {
                return None;
            }
            (
                event.project.as_ref()?.id.as_str(),
                event.severity == Severity::Info,
            )
        }
    };
    Some((crate::reviews::link_of(app, project)?, full))
}

/// A script that became an edit by itself: a bot that started the script is told of the edit from here on.
pub fn became(app: &Arc<App>, script: &str, project: &str) {
    if app.bots.telling.load(Ordering::Relaxed) && app.accounts.has_session() {
        send_on(
            app,
            json!({ "work": format!("edit:{project}"), "of": format!("script:{script}") }),
        );
    }
}

/// Tells the relay on its own time, with which computer this is: one that doesn't answer holds back nothing after it.
fn send_on(app: &Arc<App>, mut event: Value) {
    if let Some(fields) = event.as_object_mut() {
        fields.insert("machine".to_owned(), json!(crate::accounts::machine_id()));
        fields.insert("computer".to_owned(), json!(app.machine));
        if let Some(Value::String(text)) = fields.get_mut("text") {
            *text = diag::for_team(text);
        }
    }
    let app = Arc::clone(app);
    tokio::spawn(async move { tell(&app, &event).await });
}

/// Tells the relay, again for an hour and a half while it can't be reached (a laptop's connection gone for a while):
/// the bot waits for this and nothing else says it.
async fn tell(app: &Arc<App>, event: &Value) {
    let mut said = String::new();
    for wait in [0, 5, 20, 60, 300, 1_200, 3_600] {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        match app
            .relay
            .json(
                reqwest::Method::POST,
                "/v1/bots/events",
                Some(event),
                "bots' notifications",
                Duration::from_secs(15),
            )
            .await
        {
            Ok(_) => return,
            Err(error) => said = error.message().to_owned(),
        }
    }
    diag::warn("bots", &format!("telling the person's bots: {said}"));
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::headroom::{Load, MemoryNow, Trend};
    use crate::memory::Level;
    use tower::ServiceExt;

    #[test]
    fn a_reports_public_name_says_nothing_of_the_computer() {
        assert_eq!(
            report_id("edit/reports/2026-12-22/jos-macbook-1797949038915.txt"),
            "1797949038915"
        );
    }

    #[test]
    fn a_bot_reaches_only_what_is_listed() {
        for (method, path) in [
            (Method::POST, "/api/projects"),
            (Method::POST, "/api/projects/p1/agent"),
            (Method::POST, "/api/projects/p1/agent/queue/q1/steer"),
            (Method::GET, "/api/bots/projects/p1/frame"),
            (Method::POST, "/api/script/scripts/youtube"),
            (Method::POST, "/api/bots/update"),
            (Method::POST, "/api/bots/restart"),
            (Method::GET, "/api/host/lessons/c1"),
            (Method::POST, "/api/bots/lessons/c1"),
        ] {
            assert!(permitted(&method, path), "{path}");
        }
        for (method, path) in [
            // Projects, scripts, ideas and thumbnails: never deleted, never written by hand.
            (Method::DELETE, "/api/projects/p1"),
            (Method::PUT, "/api/projects/p1"),
            (Method::GET, "/api/projects/p1"),
            (Method::DELETE, "/api/script/scripts/s1"),
            (Method::DELETE, "/api/ideas/i1"),
            (Method::DELETE, "/api/projects/p1/agent"),
            // Lessons: added and changed, never put away or written without the checks.
            (Method::DELETE, "/api/bots/lessons/c1"),
            (Method::POST, "/api/host/lessons/c1"),
            (Method::POST, "/api/host/lessons/c1/check"),
            // The account, the computer and people.
            (Method::POST, "/api/account/sign-out"),
            (Method::POST, "/api/shell/open"),
            (Method::POST, "/api/channels"),
            (Method::PUT, "/api/channels/c1"),
            (Method::POST, "/mcp"),
            (Method::POST, "/api/mcp"),
            (Method::GET, "/remote/diagnostics"),
            (Method::POST, "/remote/admin"),
            (Method::POST, "/remote/session"),
            // This computer's files.
            (Method::GET, "/api/projects/p1/exports/file"),
            (Method::POST, "/api/projects/p1/upload"),
            (Method::POST, "/api/projects/p1/exports/delete"),
            // Ways round the list.
            (Method::POST, "/api/projects/"),
            (Method::POST, "/api/projects//agent"),
            (Method::POST, "/api/projects/p1/agent/"),
            (
                Method::GET,
                "/api/bots/projects/p1/frame/../../exports/file",
            ),
            (Method::GET, "/api/bots/projects/p1%2Fx/frame"),
            (Method::GET, "/"),
        ] {
            assert!(!permitted(&method, path), "{method} {path}");
        }
    }

    #[test]
    fn a_bot_sends_only_plain_fields() {
        let kept = only_fields(
            br#"{"text":"hi","attachments":"[\"/etc/passwd\"]","path":"~/x.mp4","options":{},"model":"x","file":"y"}"#,
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&kept).unwrap(),
            json!({ "text": "hi" })
        );
        assert!(only_fields(b"[1]").is_none());
        assert_eq!(only_fields(b"").unwrap(), b"");
    }

    fn room(load: f64, available: u64) -> Headroom {
        Headroom {
            load: Load {
                now: load,
                trend: Trend::Flat,
                cores: 10,
            },
            memory: MemoryNow {
                available_bytes: available,
                total_bytes: 100,
                level: Level::Ok,
            },
            power: Power::Mains,
            ..Headroom::default()
        }
    }

    #[test]
    fn a_freer_computer_scores_higher() {
        let idle = score(&room(0.0, 100), 0, 0);
        assert_eq!(idle, 100);
        let half = score(&room(5.0, 50), 0, 0);
        assert!(half < idle);
        assert!(score(&room(5.0, 50), 2, 0) < half);
        assert!(score(&room(1.0, 5), 0, 0) < half, "memory nearly gone");
        assert_eq!(score(&room(40.0, 0), 4, 2), 15);
        let mut laptop = room(0.0, 100);
        laptop.power = Power::Battery;
        assert_eq!(score(&laptop, 0, 0), 85);
    }

    fn feed(kind: &str, severity: Severity, data: Option<Value>) -> EditEvent {
        EditEvent {
            seq: 1,
            at: 2,
            severity,
            kind: kind.to_owned(),
            project: Some(crate::events::Named {
                id: "p1".to_owned(),
                name: "Case".to_owned(),
            }),
            text: "said".to_owned(),
            data,
        }
    }

    #[test]
    fn only_what_needs_somebody_wakes_a_bot() {
        let what = |event: &EditEvent| {
            event_of_feed(event).map(|event| event["what"].as_str().unwrap().to_owned())
        };
        let waiting = |retry: Option<u64>| {
            let mut data = json!({ "state": "waiting" });
            if let Some(at) = retry {
                data["retry_at"] = json!(at);
            }
            feed("export", Severity::Warn, Some(data))
        };
        assert_eq!(what(&waiting(Some(5))), None, "Edit tries again by itself");
        assert_eq!(what(&waiting(None)).as_deref(), Some("needs_answer"));
        assert_eq!(
            what(&feed(
                "export",
                Severity::Info,
                Some(json!({ "path": "/x" }))
            ))
            .as_deref(),
            Some("finished")
        );
        assert_eq!(what(&feed("export", Severity::Info, None)), None);
        assert_eq!(
            what(&feed(
                "export",
                Severity::Info,
                Some(json!({ "path": "/x", "part": true }))
            )),
            None,
            "a share's file: the share says it"
        );
        // A review's full-quality file landing: the version's own, not each other language's.
        let full = |language: Value| {
            feed(
                "full",
                Severity::Info,
                Some(json!({ "version": 2, "language": language, "done": true })),
            )
        };
        assert_eq!(what(&full(Value::Null)).as_deref(), Some("finished"));
        assert_eq!(what(&full(json!("es"))), None);
        assert_eq!(
            what(&feed("import", Severity::Error, None)).as_deref(),
            Some("failed")
        );
        assert_eq!(
            what(&feed(
                "agent",
                Severity::Error,
                Some(json!({ "ended": true }))
            )),
            None,
            "its notice says it"
        );
        assert_eq!(
            what(&feed("notes", Severity::Info, None)).as_deref(),
            Some("feedback")
        );
        let notice = |title: &str, path: &str| Notice {
            key: "k".into(),
            title: title.into(),
            body: "Case".into(),
            path: path.into(),
        };
        let done = event_of_notice(&notice("Changes are done", "/p/p1")).unwrap();
        assert_eq!(done["what"], "finished");
        assert_eq!(done["work"], "edit:p1");
        for title in ["The agent has a question", "Claude has a question"] {
            let asked = event_of_notice(&notice(title, "/p/p1")).unwrap();
            assert_eq!(asked["what"], "needs_answer");
        }
        let stopped = event_of_notice(&notice("Claude stopped on the idea", "/ideas/i1")).unwrap();
        assert_eq!(stopped["what"], "failed");
        assert_eq!(stopped["work"], "idea:i1");
        assert!(event_of_notice(&notice("Hello", "/")).is_none());
    }

    /// Dec 23: 22 maps and 16 key-line effects failed while the agent mended them, one event each.
    #[test]
    fn what_fails_is_told_once_its_agent_is_done_and_once_for_each_cause() {
        let failed = |effect: &str, why: &str, again: bool| {
            let data = json!({ "effect": effect, "why": why, "again": again });
            feed("render", Severity::Error, Some(data))
        };
        let drawn = |effect: &str| {
            let data = json!({ "effect": effect, "done": true });
            feed("render", Severity::Info, Some(data))
        };
        let busy = HashSet::from(["p1".to_owned()]);
        let idle = HashSet::new();
        let mut troubles = Troubles::default();
        let overlap = "clips c1 and c2 overlap";
        for effect in ["line-1", "line-2", "line-3", "line-4", "map-2", "map-2"] {
            let why = if effect == "map-2" {
                "no WebGL"
            } else {
                overlap
            };
            assert!(troubles.heard(&failed(effect, why, false), 0));
        }
        assert!(
            troubles.due(&busy, 60_000).is_empty(),
            "its agent works on it"
        );
        assert!(troubles.due(&idle, 1_000).is_empty(), "more may follow");
        assert!(!troubles.heard(&drawn("line-4"), 2_000), "mended");
        let events = troubles.due(&idle, 60_000);
        let texts: Vec<&str> = events
            .iter()
            .map(|one| one["text"].as_str().unwrap())
            .collect();
        assert_eq!(
            texts,
            [
                "Case: 3 graphics didn't render (line-1, line-2, line-3): clips c1 and c2 overlap",
                "Case: map-2 didn't render in 2 tries: no WebGL",
            ]
        );
        assert!(troubles.due(&idle, 120_000).is_empty(), "told once");
        troubles.heard(&failed("map-2", "no WebGL", false), 130_000);
        assert!(troubles.due(&idle, 200_000).is_empty(), "the same news");
        troubles.heard(&drawn("map-2"), 200_000);
        troubles.heard(&failed("map-2", "no WebGL", false), 210_000);
        assert_eq!(troubles.due(&idle, 300_000).len(), 1, "broken anew");

        // One Edit tries again by itself is told when it goes on failing.
        for tried in 1..=TRIES {
            assert!(troubles.due(&idle, 400_000).is_empty(), "try {tried}");
            troubles.heard(&failed("map-3", "Google's quota", true), 300_000);
        }
        let events = troubles.due(&idle, 400_000);
        assert_eq!(
            events[0]["text"],
            "Case: map-3 didn't render in 4 tries: Google's quota. Edit keeps trying"
        );

        // Trouble Edit waits out is nobody's.
        let waits = json!({ "state": "failed", "retry_at": 5 });
        assert!(!troubles.heard(&feed("export", Severity::Error, Some(waits)), 0));
    }

    /// Dec 24: six "the export is done" from exports an agent made to check its own work, before it was done.
    #[test]
    fn an_export_the_agent_makes_while_it_works_is_not_told() {
        let done = |by_agent: bool| {
            let data = json!({ "path": "/x", "part": false, "by_agent": by_agent });
            feed("export", Severity::Info, Some(data))
        };
        let busy = HashSet::from(["p1".to_owned()]);
        assert!(agents_own(&done(true), &busy));
        assert!(
            !agents_own(&done(true), &HashSet::new()),
            "it ended its turn first"
        );
        assert!(!agents_own(&done(false), &busy), "a person's");
    }

    /// Dec 23: an edit laid out without a video it couldn't fetch asked for another link for hours, and no bot was told.
    #[test]
    fn an_imports_question_is_told_once_and_again_when_its_asked_again() {
        let mut asked = Asked::default();
        let row = |asks: &str| json!({ "id": "q1", "kind": "footage", "asks": asks });
        let waits = row("“a” couldn't be fetched: is there another link for it?");
        let laid = row("Laid out without “a” (sign in): is there another link for it?");
        let stopped = json!({ "id": "import", "kind": "import", "asks": "The import stopped." });
        let mut ids = |questions: &[Value]| -> Vec<String> {
            asked
                .new_ones("p1", "Case", questions, 7)
                .iter()
                .map(|event| event["id"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(ids(&[waits.clone(), stopped]), ["question:p1:q1:waits"]);
        assert!(ids(&[row("“a” couldn't be fetched (another reason)")]).is_empty());
        assert_eq!(ids(std::slice::from_ref(&laid)), ["question:p1:q1:laid"]);
        assert!(ids(std::slice::from_ref(&laid)).is_empty());
        assert!(ids(&[]).is_empty(), "answered");
        assert_eq!(ids(std::slice::from_ref(&laid)), ["question:p1:q1:laid:7"]);

        let event = &Asked::default().new_ones("p1", "Case", &[laid], 7)[0];
        assert_eq!(event["what"], "needs_answer");
        assert_eq!(event["work"], "edit:p1");
        assert!(event["text"]
            .as_str()
            .unwrap()
            .starts_with("Case: Laid out"));
    }

    #[test]
    fn a_bots_token_is_for_the_mcp_server_of_its_relay() {
        assert_eq!(
            resource(crate::relay::DEFAULT_RELAY),
            "https://edit.spheceo.com/mcp"
        );
        assert_eq!(resource("https://dev.example"), "https://dev.example/mcp");
    }

    #[tokio::test]
    async fn the_door_holds_a_bot_to_its_list_and_its_person() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        app.accounts.signed_in_for_tests(&["use"], false);
        app.tunnel.trust_bot_for_tests("bot", "person-test", false);
        app.tunnel.trust_bot_for_tests("stranger", "someone", true);
        let door = crate::tunnel::door_router(Arc::clone(&app));
        let ask = |token: &'static str, method: Method, path: &'static str, device: bool| {
            let door = door.clone();
            async move {
                let mut request = axum::extract::Request::builder()
                    .method(method)
                    .uri(path)
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json");
                if device {
                    request = request.header("x-edit-device", crate::accounts::machine_id());
                }
                door.oneshot(request.body(axum::body::Body::from("{}")).unwrap())
                    .await
                    .unwrap()
                    .status()
            }
        };
        assert_eq!(
            ask("bot", Method::GET, "/api/bots/computer", true).await,
            StatusCode::OK
        );
        assert_eq!(
            ask("bot", Method::GET, "/api/bots/computer", false).await,
            StatusCode::FORBIDDEN,
            "a bot names its computer"
        );
        assert_eq!(
            ask("bot", Method::PUT, "/api/bots/computer", true).await,
            StatusCode::OK
        );
        for closed in ["/api/show-in", "/api/icon"] {
            assert_eq!(
                ask("bot", Method::PUT, closed, true).await,
                StatusCode::FORBIDDEN,
                "{closed}"
            );
        }
        assert_eq!(
            ask("bot", Method::DELETE, "/api/projects/p1", true).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            ask("bot", Method::POST, "/remote/session", true).await,
            StatusCode::FORBIDDEN,
            "a bot can't turn its token into the person's session"
        );
        assert_eq!(
            ask("stranger", Method::GET, "/api/bots/computer", true).await,
            StatusCode::FORBIDDEN,
            "an admin's bot has only the admin's own computers"
        );
        assert_eq!(
            ask("bot", Method::GET, "/files/guess/clip.mp4", true).await,
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn a_clips_link_is_its_ticket_and_name() {
        let bots = Bots::default();
        let ticket = bots.keep(tempfile::tempdir().unwrap(), "clip.mp4").unwrap();
        assert!(ticket.len() >= 43);
        assert!(bots.found(&format!("/files/{ticket}/clip.mp4")).is_some());
        assert!(bots.found(&format!("/files/{ticket}/other")).is_none());
        assert!(bots.found("/files/x/clip.mp4").is_none());
        for _ in 0..TICKETS {
            bots.keep(tempfile::tempdir().unwrap(), "clip.mp4").unwrap();
        }
        assert_eq!(bots.tickets.lock().len(), TICKETS);
    }

    #[test]
    fn linux_specs_are_read() {
        assert_eq!(
            linux_name("NAME=x\nPRETTY_NAME=\"Omarchy\"\n").as_deref(),
            Some("Omarchy")
        );
        assert_eq!(
            linux_chip("processor : 0\nmodel name\t: AMD Ryzen 9\n").as_deref(),
            Some("AMD Ryzen 9")
        );
    }
}
