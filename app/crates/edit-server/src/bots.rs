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
//!   GET  /api/bots/projects/{id}/frame       ?at=seconds&max=px: the edit's frame then, as a JPEG (`x-edit-length`)
//!   POST /api/bots/projects/{id}/clip        {start, end, kind: video|audio}: that stretch as a file, `{file, …}`
//!   GET  /api/bots/projects/{id}/timeline, POST …/look: what an edit is reviewed by (bots/timeline.rs)
//!   GET  /api/bots/scripts/{id}/frame        ?at=&max=: a script as its review link plays it (script/rough_cut.rs)
//!   POST /api/bots/scripts/{id}/clip         {start, end | cut_in, kind, captions?, cut_ins?}: a stretch of that, or a cut-in
//!                                            with the footage before it, `{file, script, …}`: what's in it, by timestamp
//!   POST /api/bots/lessons/{channel}         {lane?, name, text | change, note?, reason, for?, settled?} → {said}: a
//!                                            lesson added or changed (#226), as the channel's own agent keeps one with
//!                                            `remember`: a teacher's to do, refused when it clashes or reaches past the
//!                                            person's words. None is ever put away here. What's there is read with
//!                                            GET /api/host/lessons/{channel} (teaching_read.rs)
//!   POST /api/projects/{id}/agent/pause      {over}: a pause here ended by the edit's move to another computer, its
//!                                            first message handed over with it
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
//! which wakes the bots that asked. Work Edit tries again by itself is never sent, until it stands still (stalls.rs),
//! and neither are the exports an agent makes on its turn: `finished` is the turn over, or an export the person asked
//! for. Each says whether the edit's agent is still at work (`agent_working`) and the edit's revision (`rev`).
//!
//! One thing that happened is one event, as each wakes a bot that costs its person money (#328). A share or export that
//! failed is its job's line or its page's, never both; a share's own export is the share's to tell; a version an agent
//! shares as it ends its turn is on the turn's `finished` (`PutUp`), and a draft shared as it's ready on the share's
//! (`Bots::drafts`). The full-quality file landing is `full_quality`, which the relay wakes only who asked for it with.

use crate::fields::{Fields as _, ObjectField as _, WriteFields as _};
use crate::http::host::QueryParams as _;
use crate::http::{Reply, Target};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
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
use crate::http::error::{bad, bad_if, failed, ApiResult};
use crate::routes::{blocking, load_or_404};
use crate::script::rough_cut::{tenths, RoughCut, Shown};
use crate::window::Notice;
use crate::{diag, App, ResultMessage};

mod timeline;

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
    ("GET", "/api/bots/drives"),
    ("POST", "/api/bots/drives"),
    ("GET", "/api/bots/space"),
    ("POST", "/api/bots/space"),
    ("GET", "/api/bots/projects/*/frame"),
    ("POST", "/api/bots/projects/*/clip"),
    ("GET", "/api/bots/projects/*/timeline"),
    ("POST", "/api/bots/projects/*/look"),
    ("GET", "/api/bots/scripts/*/frame"),
    ("POST", "/api/bots/scripts/*/clip"),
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
    ("PUT", "/api/projects/*/name"),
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
    ("POST", "/api/script/scripts/*/proposals"),
    ("POST", "/api/script/scripts/*/stop"),
    ("POST", "/api/script/scripts/*/resume"),
    ("PUT", "/api/script/scripts/*/title"),
    ("POST", "/api/script/scripts/*/share"),
    ("POST", "/api/script/scripts/*/auto-edit"),
    ("POST", "/api/script/scripts/*/channel"),
    ("POST", "/api/channels/*/projects/*"),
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
    "reviewed",
    "drive",
    "confirm",
    "revision",
    "proposals",
    "accept",
    "cut_in",
    "cut_ins",
    "captions",
    "over",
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
    /// Time to look at the graphics of a project that failed.
    Broken(String),
    /// Time to look at the version a project's agent shared (`PutUp`).
    Shared(String),
}

#[derive(Default)]
pub struct Bots {
    tickets: Mutex<HashMap<String, Ticket>>,
    /// One clip is made at a time.
    making: tokio::sync::Mutex<()>,
    /// Whether this Edit tells bots anything (`attach`; a trial server doesn't).
    telling: AtomicBool,
    /// How scripts being shared as soon as they're written came out, by script: their share's event says it too.
    drafts: Mutex<HashMap<String, Value>>,
}

/// How long a clip's link works.
const TICKET_MS: u64 = 60 * 60_000;
/// The most clips kept at once.
const TICKETS: usize = 12;

impl Bots {
    /// `event`, unless it's a script that's ready and its share (`sharing`) will say so.
    fn draft(&self, event: Value, sharing: impl Fn(&str) -> bool) -> Option<Value> {
        let Some(id) = event
            .text("work")
            .strip_prefix("script:")
            .map(str::to_owned)
        else {
            return Some(event);
        };
        // Kept before it's asked: a share that ends in between finds it, or is seen to be over here.
        self.drafts.lock().insert(id.clone(), event.clone());
        if !sharing(&id) {
            return self.drafts.lock().remove(&id);
        }
        (event.text("what") != "finished").then_some(event)
    }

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
        .route("/api/bots/drives", get(drives).post(move_storage))
        .route("/api/bots/space", get(space).post(free_space))
        .route("/api/bots/projects/{id}/frame", get(frame))
        .route("/api/bots/projects/{id}/clip", post(clip))
        .route("/api/bots/projects/{id}/timeline", get(timeline::timeline))
        .route("/api/bots/projects/{id}/look", post(timeline::look))
        .route("/api/bots/scripts/{id}/frame", get(script_frame))
        .route("/api/bots/scripts/{id}/clip", post(script_clip))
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
    let read = crate::blocking_default(read_specs).await;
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

async fn computer(State(app): State<Arc<App>>) -> Reply {
    let (kind, model) = crate::tunnel::hardware().await;
    let specs = specs().await;
    let working = crate::project_state::in_flight_all(&app).await?;
    let worker = Arc::clone(&app);
    let (machine, disk, agents, exports, login) = blocking(move || {
        (
            crate::accounts::machine_id(),
            crate::cache_cleanup::disk_space(&worker.store.cache_dir()),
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
        "storage": disk.map(|(free, total)| json!({ "free": free, "total": total, "usable":crate::cache_cleanup::usable(&app,free) })),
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
        "frees": true,
        "frees_one": true,
        "teaches": true,
        "resolves": true,
        "plays_scripts": true,
        "reviews_edits": true,
        "moves_channels": true,
        "renames": true,
        "resumes": true,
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
        let field = |name: &str| one.text(name);
        let questions = one.array("questions");
        for question in questions.into_iter().flatten() {
            let asks = question.string("asks");
            out.push(said(field("id"), field("name"), asks.unwrap_or_default()));
        }
    }
    out
}

async fn update(State(app): State<Arc<App>>, request: Request) -> Reply {
    let body = Body::optional(request).await?;
    let pause = body.boolean("pause")?.unwrap_or(false);
    let said = crate::update_paused::ask(&app, pause)
        .await
        .map_err(failed)?;
    Ok(Json(said).into_response())
}

async fn restart(State(app): State<Arc<App>>, request: Request) -> Reply {
    let body = Body::optional(request).await?;
    let now = body.boolean("now")?.unwrap_or(false);
    let said = crate::update_paused::restart(&app, now).map_err(failed)?;
    Ok(Json(said).into_response())
}

/// The relay authenticates the person, and the tunnel checks both the owner and machine again.
async fn drives(State(app): State<Arc<App>>) -> Reply {
    let report = app
        .storage
        .report()
        .await
        .map_err(|e| failed(e.to_string()))?;
    Ok(Json(report).into_response())
}
async fn move_storage(State(app): State<Arc<App>>, request: Request) -> Reply {
    let caller = request.extensions().get::<crate::tunnel::Caller>();
    if !caller.is_some_and(|who| {
        who.bot.is_some()
            && app
                .accounts
                .person()
                .is_some_and(|person| person.sub == who.sub)
    }) {
        return Err(crate::http::error::ApiError::forbidden(
            "Only the signed-in person's bot on this computer can move its storage.",
        ));
    }
    let body = Body::read(request).await?;
    if body.boolean("confirm")? != Some(true) {
        return Err(bad(
            "Confirm the drive with the person before moving Edit's files.",
        ));
    }
    let drive = body.required_string("drive")?;
    // Once confirmed, finish recording and scheduling the move even if the tool disconnects.
    let answer = tokio::spawn(async move { crate::storage::select(&app, &drive).await })
        .await
        .map_err(|e| failed(e.to_string()))?
        .map_err(bad)?;
    Ok(Json(answer).into_response())
}

/// The projects named when a computer's room is asked after: those that hold the most.
const SPACE_PROJECTS: usize = 15;

/// This computer's room: what its disk has free, what Free up space would give back now, and what holds the most.
async fn space(State(app): State<Arc<App>>) -> Reply {
    let could = crate::cache_cleanup::by_hand::free_up(&app, true)
        .await
        .map_err(failed)?;
    let said = blocking(move || {
        let view = &could.view;
        let projects: Vec<Value> = view.items("projects").iter()
            .filter(|one| !one["id"].as_str().unwrap_or_default().is_empty())
            .take(SPACE_PROJECTS)
            .map(|one| {
                json!({
                    "work": format!("edit:{}", one["id"].as_str().unwrap_or_default()),
                    "name": one["name"],
                    "bytes": one["bytes"],
                    "state": one["state"],
                    "why": one["why"],
                })
            })
            .collect();
        json!({
            "free": could.free,
            "usable":crate::cache_cleanup::usable(&app,could.free),
            "total": crate::cache_cleanup::disk_space(&app.store.cache_dir()).map(|(_, total)| total),
            "could_free": could.bytes,
            "kept": could.kept,
            "held": view.get("bytes"),
            "projects": projects,
        })
    })
    .await?;
    Ok(Json(said).into_response())
}

/// Settings > Storage's Free up space, by its rules (cache_cleanup/by_hand.rs): never work, and never the only copy.
/// With `project`, that one's alone, however lately it was worked on, as `edit cache clean <project>` does it: a queue
/// of videos on a small disk makes room for the next as each is finished (#267).
async fn free_space(State(app): State<Arc<App>>, body: Body) -> Reply {
    if let Some(project) = body.string("project")? {
        load_or_404(&app, &project).await?;
        let let_go = blocking(move || {
            let mut said = crate::footage_map::evict(&app, &project);
            if let Some(said) = said.as_object_mut() {
                let free = crate::cache_cleanup::free_bytes(&app.store.cache_dir());
                said.put("free", json!(free));
            }
            said
        });
        return Ok(Json(let_go.await?).into_response());
    }
    let freed = crate::cache_cleanup::by_hand::free_up(&app, false)
        .await
        .map_err(failed)?;
    Ok(
        Json(json!({ "freed": freed.bytes, "free": freed.free, "kept": freed.kept }))
            .into_response(),
    )
}

/// A lesson of a channel's, or its group's, added or changed as its person asked their bot, without a project's agent to
/// carry it (#226).
async fn teach(Target(app, channel): Target, body: Body) -> Reply {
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
    diag::info!("bots", "a bot taught {key}'s {lane}: {said}");
    Ok(Json(json!({ "said": said.trim() })).into_response())
}

/// How Edit runs on this computer, as its person asked their bot. Never what would leave the computer out of reach: an
/// Edit that's only running because it starts at login would stop, and nothing here could start it again.
async fn change_computer(State(app): State<Arc<App>>, body: Body) -> Reply {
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

/// The moment a frame is asked at, in seconds, and its longest side.
fn moment(uri: &Uri) -> ApiResult<(f64, u32)> {
    let asked = |name| uri.finite_param(name).filter(|&value| value >= 0.0);
    let at = asked("at").ok_or_else(|| bad("at is a time in seconds"))?;
    let max = asked("max").map_or(1024, |max| (max as u32).clamp(160, FRAME_MOST));
    Ok((at, max))
}

/// The one frame rendered, as a JPEG that says how long what it's of is.
async fn pictured(images: Vec<edit_engine::render::RgbaImage>, seconds: f64) -> Reply {
    let image = images
        .into_iter()
        .next()
        .ok_or_else(|| failed("the frame didn't render"))?;
    let (bytes, mime) = blocking(move || edit_engine::render::encode_for_agent(&image))
        .await?
        .map_err(failed)?;
    let mut answer = ([(header::CONTENT_TYPE, mime)], bytes).into_response();
    if let Ok(length) = HeaderValue::from_str(&format!("{seconds:.2}")) {
        answer.headers_mut().insert("x-edit-length", length);
    }
    Ok(answer)
}

fn too_late(what: &str, seconds: f64) -> crate::http::error::ApiError {
    bad(format!("the {what} is {seconds:.1} seconds long"))
}

async fn frame(Target(app, id): Target, uri: Uri) -> Reply {
    let (at, max) = moment(&uri)?;
    let live = load_or_404(&app, &id).await?;
    let fps = live.project.fps();
    let length = live.project.duration();
    let number = (at * fps).round() as i64;
    if number >= length {
        return Err(too_late("edit", length as f64 / fps));
    }
    let (images, _) = crate::render::frames_with_effects(&app, &live, vec![number], max)
        .await
        .map_err(failed)?;
    pictured(images, length as f64 / fps).await
}

/// A script the person may see, as its review link plays it.
async fn rough_cut(app: &Arc<App>, id: &str, shown: Shown) -> ApiResult<RoughCut> {
    let data = crate::script::data_of(app);
    let script = {
        let (app, data, id) = (Arc::clone(app), data.clone(), id.to_owned());
        blocking(move || app.script.read_for(&app, &data, &id)).await??
    };
    let source = crate::script::window::preview(app, &data, id)
        .await
        .map_err(failed)?
        .ok_or_else(|| {
            bad("its footage preview isn't on this computer or in the cloud: once the script has been opened in Edit it comes back")
        })?;
    blocking(move || RoughCut::new(&script, &source, shown))
        .await?
        .map_err(failed)
}

/// What went wrong reading a script's preview: FFmpeg names the address it read, which has this server's token in it.
fn preview_failed(error: String) -> crate::http::error::ApiError {
    failed(if error.contains("://") {
        "its footage preview couldn't be read from the cloud: ask again in a moment".to_owned()
    } else {
        error
    })
}

async fn script_frame(Target(app, id): Target, uri: Uri) -> Reply {
    let (at, max) = moment(&uri)?;
    let cut = rough_cut(&app, &id, Shown::ALL).await?;
    let length = cut.length() / 1000.0;
    if at >= length {
        return Err(too_late("script", length));
    }
    let number = cut.frame_at(at * 1000.0).min(cut.project.duration() - 1);
    let renderer = app.frames.renderer().map_err(failed)?;
    let images = renderer
        .render(cut.project, vec![number], max)
        .await
        .map_err(preview_failed)?;
    pictured(images, length).await
}

/// The longest clips a bot is made, in seconds. The call that asks for one has 100 s to answer (Cloudflare's end of the
/// tunnel), so a video is as long as a busy computer still makes well within that.
pub const VIDEO_SECONDS: f64 = 120.0;
pub const AUDIO_SECONDS: f64 = 600.0;
/// A clip not made by now is given up on, while there's still somebody to say so to.
const CLIP_WAIT: Duration = Duration::from_secs(90);

/// Whether a clip is asked for as its sound alone, and the most seconds one may have.
fn clip_kind(body: &Body) -> ApiResult<(bool, f64)> {
    match body.string("kind")?.as_deref() {
        None | Some("video") => Ok((false, VIDEO_SECONDS)),
        Some("audio") => Ok((true, AUDIO_SECONDS)),
        Some(_) => Err(bad("kind is video or audio")),
    }
}

/// The stretch a clip is asked for, in seconds.
fn stretch(body: &Body, sound: bool, most: f64) -> ApiResult<(f64, f64)> {
    let number = |name: &str| -> ApiResult<f64> {
        body.value(name)?
            .and_then(|value| value.as_f64())
            .filter(|value| value.is_finite() && *value >= 0.0)
            .ok_or_else(|| bad(format!("{name} is a time in seconds")))
    };
    let (start, end) = (number("start")?, number("end")?);
    bad_if(end <= start, "end comes after start")?;
    if end - start > most {
        return Err(bad(format!(
            "that's {:.0} seconds: {} clips go up to {most:.0}",
            end - start,
            if sound { "audio" } else { "video" }
        )));
    }
    Ok((start, end))
}

async fn clip(Target(app, id): Target, body: Body) -> Reply {
    let (sound, most) = clip_kind(&body)?;
    let (start, end) = stretch(&body, sound, most)?;
    let live = load_or_404(&app, &id).await?;
    let fps = live.project.fps();
    let from = (start * fps).round() as i64;
    let to = live.project.duration().min((end * fps).round() as i64);
    if to <= from {
        return Err(too_late("edit", live.project.duration() as f64 / fps));
    }
    let (worker, project) = (Arc::clone(&app), Arc::clone(&live.project));
    let mut made = cut(&app, sound, 480, [from, to], move || {
        let project = crate::missing_media::playable(worker.store.home(), &project);
        crate::cloud_media::for_export_checked(&worker, &project)
    })
    .await?
    .map_err(failed)?;
    made.put_if_object("start", json!(from as f64 / fps));
    made.put_if_object("end", json!(to as f64 / fps));
    Ok(Json(made).into_response())
}

async fn script_clip(Target(app, id): Target, body: Body) -> Reply {
    let (sound, most) = clip_kind(&body)?;
    let number = body.u32("cut_in")?;
    let asked = match number {
        Some(_) => None,
        None => Some(stretch(&body, sound, most)?),
    };
    let shown = Shown {
        captions: body.boolean("captions")?.unwrap_or(true),
        cut_ins: body.boolean("cut_ins")?.unwrap_or(true),
    };
    let script = rough_cut(&app, &id, shown).await?;
    let length = script.length();
    let (start, end) = match (asked, number) {
        (Some((start, end)), _) => (
            script.on_cut(start * 1000.0),
            script.on_cut(end * 1000.0).min(length),
        ),
        (None, number) => script
            .around(number.unwrap_or(0) as usize, most * 1000.0)
            .ok_or_else(|| bad("there's no cut-in of that number with words in it"))?,
    };
    if start >= length {
        return Err(too_late("script", length / 1000.0));
    }
    bad_if(end <= start, "that's too short a stretch to show")?;
    let from = script.frame_at(start);
    let to = script.frame_at(end);
    bad_if(
        to <= from,
        "there's nothing to show there with the cut-ins left out",
    )?;
    let fps = script.project.fps();
    let plays = script.script(start, end);
    let mut made = cut(&app, sound, 720, [from, to], move || Ok(script.project))
        .await?
        .map_err(preview_failed)?;
    made.put_if_object("start", json!(tenths(start)));
    made.put_if_object("end", json!(tenths(end)));
    made.put_if_object("seconds", json!(tenths((to - from) as f64 * 1000.0 / fps)));
    made.put_if_object("script", json!(plays));
    Ok(Json(made).into_response())
}

/// Frames `range` of the project `ready` gives, as a file with its short side `size` that a link gets for an hour. One
/// at a time, and none beside an export. Refused (`ApiError`), or why it couldn't be made.
async fn cut(
    app: &Arc<App>,
    sound: bool,
    size: u32,
    range: [i64; 2],
    ready: impl FnOnce() -> Result<edit_core::Project, String> + Send + 'static,
) -> ApiResult<Result<Value, String>> {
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
        size: Some(size),
        range: Some(range),
        quality: Quality::Balanced,
        audio: true,
        loudness: None,
        ..Default::default()
    };
    let name = if sound { "clip.mp3" } else { "clip.mp4" };
    let (_guard, cancel) = crate::stop::CancelOnDrop::pair();
    let worker = Arc::clone(app);
    let made = tokio::time::timeout(
        CLIP_WAIT,
        blocking(move || -> Result<(tempfile::TempDir, u64), String> {
            let dir = tempfile::Builder::new()
                .prefix("edit-clip-")
                .tempdir()
                .or_message()?;
            let project = ready()?;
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
            let bytes = std::fs::metadata(&out).or_message()?.len();
            Ok((dir, bytes))
        }),
    )
    .await
    .map_err(|_| failed("the clip took too long to make: ask for a shorter one"))??;
    Ok(made.and_then(|(dir, bytes)| {
        let ticket = app.bots.keep(dir, name)?;
        Ok(json!({
            "file": format!("{ticket}/{name}"),
            "kind": if sound { "audio" } else { "video" },
            "bytes": bytes,
            "expires_in": TICKET_MS / 1000,
        }))
    }))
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

async fn diagnostics(State(app): State<Arc<App>>, request: axum::extract::Request) -> Reply {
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
async fn report(State(app): State<Arc<App>>, body: Body) -> Reply {
    let title = body.required_string("title")?;
    let what = body.string("what")?.unwrap_or_default();
    let work = body.string("work")?;
    bad_if(title.trim().is_empty(), "say what's wrong in a few words")?;
    // Names the public issue mustn't have; the relay takes them out.
    let mut hide = vec![app.machine.clone()];
    if let Some(id) = work.as_deref().and_then(|work| work.strip_prefix("edit:")) {
        if let Some(live) = app.store.load(id).await {
            hide.push(live.project.name.clone());
        }
    }
    let sent = send_diagnostics(&app, &format!("Reported: {title}\n{what}")).await;
    diag::warn_on_err!("bots", &sent, "a problem report's diagnostics");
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

/// A notice as an event: `None` for one about no work. `working`: the edit's agent is still on its turn, so a review
/// link it put up is `shared`, not the work finished (#228).
fn event_of_notice(notice: &Notice, working: bool) -> Option<Value> {
    let work = work_of(&notice.path)?;
    // A share that stopped is its job's line on the feed, with the whole reason.
    if notice.key.starts_with("share:") && notice.title != crate::reviews::SHARED {
        return None;
    }
    let title = notice.title.to_lowercase();
    let what = if title.contains("needs you") || title.contains("has a question") {
        "needs_answer"
    } else if ["stopped", "failed", "couldn't", "didn't"]
        .iter()
        .any(|word| title.contains(word))
    {
        "failed"
    } else if working && notice.title == crate::reviews::SHARED {
        "shared"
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

/// A line of the feed as an event: exports, notes, work that stands still, and trouble that needs somebody. Everything
/// else is progress, or something Edit tries again by itself. While the edit's agent is on its turn (`working`) its
/// exports are its own checks and their failures its own to deal with: neither is told (#228). Graphics and cleans that
/// failed are `Broken`'s to tell.
fn event_of_feed(event: &EditEvent, working: bool) -> Option<Value> {
    let project = event.project.as_ref()?;
    let field = |name: &str| event.data.as_ref().and_then(|data| data.get(name));
    let state = field("state").and_then(Value::as_str);
    let what = match (event.kind.as_str(), event.severity) {
        // The turn's end is a notice's to say.
        ("agent", _) if state.is_none() => return None,
        ("notes", _) => "feedback",
        ("stalled", _) => "stalled",
        ("render" | "clean", Severity::Error) => return None,
        ("export", _) if field("share") == Some(&json!(true)) => return None,
        // The page's line says it, and whose it was.
        ("export", Severity::Error) if field("job").is_some() => return None,
        ("export", _) if working && field("by_agent") == Some(&json!(true)) => return None,
        ("export", Severity::Info) if field("path").is_some() => "finished",
        // The version's own file, not each other language's.
        ("full", Severity::Info)
            if field("done") == Some(&json!(true))
                && field("language").is_none_or(Value::is_null) =>
        {
            "full_quality"
        }
        _ if state == Some("waiting") && field("retry_at").is_none() => "needs_answer",
        (_, Severity::Error) if field("retry_at").is_none() => "failed",
        _ => return None,
    };
    let sound = field("path")
        .and_then(Value::as_str)
        .and_then(|path| std::path::Path::new(path).extension()?.to_str())
        .is_some_and(|kind| ["mp3", "wav", "m4a", "aac", "flac"].contains(&kind));
    let text = if what == "full_quality" {
        "its review link has the full-quality video to download now".to_owned()
    } else if what == "finished" && sound {
        "the export of its sound is done".to_owned()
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

/// Graphics and cleans that failed for good, told together: one bug failed sixteen graphics at once, and one graphic
/// failed eleven times while its agent was mending it (#238). They're gathered until the agent's turn is over, or for
/// `GATHER` with none, and only those still broken then are told, by cause. A clean is here by its job's key: its agent
/// deals with one that fails, and until Dec 30 one it left failed was never told, only that its changes were done.
#[derive(Default)]
struct Broken(HashMap<String, BTreeMap<String, String>>);

const GATHER: Duration = Duration::from_secs(60);

impl Broken {
    /// A graphic or clean that failed: its project, when that's the first one gathered there.
    fn failed(&mut self, event: &EditEvent) -> Option<String> {
        let project = event.project.as_ref()?;
        let data = event.data.as_ref()?;
        if event.severity != Severity::Error {
            return None;
        }
        let (name, lead) = match event.kind.as_str() {
            "render" => (data.string("effect")?, " didn't render: "),
            "clean" => (data.string("job")?, " failed: "),
            _ => return None,
        };
        let text = event.text.as_str();
        let why = text.split_once(lead).map_or(text, |(_, why)| why);
        let of = self.0.entry(project.id.clone()).or_default();
        let first = of.is_empty();
        of.insert(name.to_owned(), why.to_owned());
        first.then(|| project.id.clone())
    }

    /// What's gathered of `project` as one event, and forgotten. `still`: which version of that graphic's code, or which
    /// run of that clean, it is that's failed now; `None` when it isn't any more.
    fn told(
        &mut self,
        project: &str,
        name: &str,
        still: impl Fn(&str) -> Option<String>,
    ) -> Option<Value> {
        let gathered = self.0.remove(project)?;
        let mut id = String::new();
        let mut causes: BTreeMap<(bool, String), Vec<String>> = BTreeMap::new();
        for (graphic, why) in gathered {
            let Some(key) = still(&graphic) else { continue };
            id.push_str(&format!("{graphic}-{key} "));
            let clean = graphic.starts_with("clean:");
            causes.entry((clean, why)).or_default().push(graphic);
        }
        if causes.is_empty() {
            return None;
        }
        let parts: Vec<String> = causes
            .iter()
            .map(|((clean, why), names)| {
                let why = why.trim_end_matches('.');
                if *clean {
                    return format!("cleaning its footage failed: {why}");
                }
                match names.as_slice() {
                    [one] => format!("the {one} graphic didn't render: {why}"),
                    many => format!(
                        "{} graphics didn't render ({}): {why}",
                        many.len(),
                        many.join(", ")
                    ),
                }
            })
            .collect();
        // The same graphics broken the same way are told once, however often they're tried.
        let id = hash_of(&id);
        Some(json!({
            "id": format!("render:{project}:{id}"),
            "what": "failed",
            "work": format!("edit:{project}"),
            "text": format!("{name}: {}", parts.join("; ")),
        }))
    }
}

/// The versions agents shared on their turns. Most end the turn a moment later, and its `finished` then says both, with
/// the link. One whose agent works on is told as `shared` after `HOLD`.
#[derive(Default)]
struct PutUp(HashMap<String, Version>);

struct Version {
    event: Value,
    since: Instant,
    told: bool,
}

const HOLD: Duration = Duration::from_secs(5 * 60);
/// How long after a turn its notice has surely come (agent/mod.rs `Timing::settle`), when it has one.
const TURN_TOLD: Duration = Duration::from_secs(10);

impl PutUp {
    fn hold(&mut self, project: &str, event: Value, now: Instant) {
        // A newer version waits no longer than the one before it would have.
        let since = self
            .0
            .get(project)
            .filter(|one| !one.told)
            .map_or(now, |one| one.since);
        self.0.insert(
            project.to_owned(),
            Version {
                event,
                since,
                told: false,
            },
        );
    }

    fn untold(&self, project: &str) -> bool {
        self.0.get(project).is_some_and(|one| !one.told)
    }

    /// Its full-quality file is up before its turn is over.
    fn full(&mut self, project: &str) {
        if let Some(one) = self.0.get_mut(project) {
            one.event.put_if_object("full_quality", json!(true));
        }
    }

    /// The turn that shared it is over: `event` says so, and where to watch it.
    fn ended(&mut self, project: &str, event: &mut Value) {
        if let Some(one) = self.0.remove(project) {
            for name in ["review_link", "full_quality"] {
                if let Some(value) = one.event.get(name) {
                    event.put_if_object(name, value.clone());
                }
            }
        }
    }

    /// The version to tell of by itself now: its agent works on, or ended with nothing more to say.
    fn due(&mut self, project: &str, working: bool, now: Instant) -> Option<Value> {
        let one = self.0.get_mut(project).filter(|one| !one.told)?;
        if working && now.duration_since(one.since) < HOLD {
            return None;
        }
        one.told = true;
        let mut event = one.event.clone();
        event.put_if_object("what", json!(if working { "shared" } else { "finished" }));
        event.put_if_object("agent_working", json!(working));
        Some(event)
    }
}

fn hash_of(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = crate::ids::hex(&Sha256::digest(text.as_bytes()));
    hash.truncate(16);
    hash
}

/// The version of `graphic`'s code when that is on `project`'s timeline and still what failed; for a clean's job, when
/// it failed, while that's how it still stands.
fn still_broken(app: &App, project: &str, graphic: &str) -> Option<String> {
    if graphic.starts_with("clean:") {
        let job = app.jobs.get(graphic)?;
        return (job.state == crate::jobs::State::Failed).then(|| job.updated_ms.to_string());
    }
    let current = app
        .effects
        .needed_for(&app.store, project, |name| name == graphic)
        .into_iter()
        .find(|one| !one.fresh)?
        .current?;
    app.effects
        .renders
        .running(project, graphic, &current.key)
        .is_none()
        .then_some(current.key)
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
                        saved.extend(event.change().map(|change| change.id.clone()));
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
                    event.put_if_object("at", json!(now_ms()));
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
    let later = send.downgrade();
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
        let mut broken = Broken::default();
        let mut put_up = PutUp::default();
        // Ends when the app, which holds the sender, is dropped.
        while let Some(one) = heard.recv().await {
            let Some(app) = weak.upgrade() else { return };
            if !app.accounts.has_session() {
                continue;
            }
            let project = match &one {
                Heard::Notice(notice) => work_of(&notice.path)
                    .and_then(|work| work.strip_prefix("edit:").map(str::to_owned)),
                Heard::Feed(event) => event.project.as_ref().map(|project| project.id.clone()),
                Heard::Broken(project) | Heard::Shared(project) => Some(project.clone()),
            };
            // Between turns too, when it goes on as soon as something is over.
            let working = project.as_deref().is_some_and(|project| {
                app.agent.running(project) || crate::agent::wake::pending(&app, project)
            });
            // Gathered graphics are looked at a while after the first of them, and as the agent's turn ends.
            let look = match &one {
                Heard::Feed(event) => broken.failed(event).map(|id| (id, GATHER)).or_else(|| {
                    let id = event.project.as_ref()?.id.clone();
                    (event.kind == "agent" && !working && broken.0.contains_key(&id))
                        .then_some((id, Duration::from_secs(5)))
                }),
                _ => None,
            };
            if let (Some((id, wait)), Some(send)) = (look, later.upgrade()) {
                tokio::spawn(async move {
                    tokio::time::sleep(wait).await;
                    let _ = send.send(Heard::Broken(id));
                });
            }
            let again = |id: &str, wait: Duration| {
                let (id, later) = (id.to_owned(), later.clone());
                tokio::spawn(async move {
                    tokio::time::sleep(wait).await;
                    if let Some(send) = later.upgrade() {
                        let _ = send.send(Heard::Shared(id));
                    }
                });
            };
            if let (Heard::Feed(event), Some(id)) = (&one, &project) {
                if event.kind == "agent" && !working && put_up.untold(id) {
                    again(id, TURN_TOLD);
                }
            }
            let event = match &one {
                Heard::Shared(id) => {
                    if let Some(mut event) = put_up.due(id, working, Instant::now()) {
                        event.put_if_object("at", json!(now_ms()));
                        send_on(&app, event);
                    }
                    continue;
                }
                Heard::Notice(notice) => event_of_notice(notice, working),
                Heard::Feed(event) => event_of_feed(event, working),
                Heard::Broken(_) if working => None,
                Heard::Broken(id) => {
                    let (worker, id) = (Arc::clone(&app), id.clone());
                    let name = app.feed.named(&id).name;
                    let mut gathered = std::mem::take(&mut broken);
                    let looked = blocking(move || {
                        let event = gathered
                            .told(&id, &name, |graphic| still_broken(&worker, &id, graphic));
                        (gathered, event)
                    })
                    .await;
                    match looked {
                        Ok((rest, event)) => {
                            broken = rest;
                            event
                        }
                        Err(_) => None,
                    }
                }
            };
            let Some(mut event) = event else { continue };
            if let Some(fields) = event.as_object_mut() {
                fields.put("at", json!(now_ms()));
                if let Some(project) = &project {
                    fields.put("agent_working", json!(working));
                    if let Some(live) = app.store.cached(project) {
                        fields.put("rev", json!(live.rev));
                    }
                }
                if let Some((link, full)) = shared_link(&app, &one) {
                    fields.put("review_link", json!(link));
                    fields.put("full_quality", json!(full));
                }
            }
            if let Some(project) = &project {
                match event.text("what") {
                    "shared" => {
                        put_up.hold(project, event, Instant::now());
                        again(project, HOLD);
                        continue;
                    }
                    "full_quality" => put_up.full(project),
                    _ if matches!(&one, Heard::Notice(notice) if notice.key.starts_with("agent:")) =>
                    {
                        put_up.ended(project, &mut event);
                    }
                    _ => {}
                }
            }
            if let Some(event) = app
                .bots
                .draft(event, |id| app.script.reviews.sharing_now(id))
            {
                send_on(&app, event);
            }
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
        Heard::Broken(_) | Heard::Shared(_) => return None,
    };
    Some((crate::reviews::link_of(app, project)?, full))
}

/// A script that became an edit by itself: a bot that started the script is told of the edit from here on.
pub fn became(app: &Arc<App>, script: &str, project: &str) {
    send_on(
        app,
        json!({ "work": format!("edit:{project}"), "of": format!("script:{script}") }),
    );
}

/// Publishing a script can outlive the request. Only the final outcome goes
/// to the bot, once, after cancellation and the local save have been resolved.
pub(crate) fn script_share(
    app: &Arc<App>,
    id: &str,
    result: &Result<Value, crate::script::reviews::Stopped>,
) {
    let draft = app.bots.drafts.lock().remove(id);
    for event in script_share_events(draft, script_share_event(id, now_ms(), result)) {
        send_on(app, event);
    }
}

/// A script's share and the `draft` it waited for, told once: a draft that's ready on its share's event, and one that
/// isn't by its own, as that's all that stopped the share.
fn script_share_events(draft: Option<Value>, mut share: Value) -> Vec<Value> {
    let Some(draft) = draft else {
        return vec![share];
    };
    match (draft.text("what"), share.text("what")) {
        ("finished", "finished") => {
            let text = draft.text("text").trim_end_matches('.');
            let text = format!("{text}. {}", share.text("text"));
            share.put_if_object("text", json!(text));
            vec![share]
        }
        ("finished", _) => vec![draft, share],
        (_, "finished") => vec![share],
        _ => Vec::new(),
    }
}

fn script_share_event(
    id: &str,
    at: u64,
    result: &Result<Value, crate::script::reviews::Stopped>,
) -> Value {
    let mut event =
        json!({"id":format!("script-share:{id}:{at}"),"work":format!("script:{id}"),"at":at});
    let (what, text) = match result {
        Ok(script) => {
            event.put_if_object("review_link", script.child("review").value_or_null("url"));
            ("finished", "Script shared for review.".to_owned())
        }
        Err(why) => (
            "failed",
            format!("Script sharing stopped: {}", why.message()),
        ),
    };
    event.put_if_object("what", json!(what));
    event.put_if_object("text", json!(text));
    event
}

/// Tells the relay on its own time, with which computer this is: one that doesn't answer holds back nothing after it.
fn send_on(app: &Arc<App>, mut event: Value) {
    if !app.bots.telling.load(Ordering::Relaxed) || !app.accounts.has_session() {
        return;
    }
    if let Some(fields) = event.as_object_mut() {
        fields.put("machine", json!(crate::accounts::machine_id()));
        fields.put("computer", json!(app.machine));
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
    diag::warn!("bots", "telling the person's bots: {said}");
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
            (Method::POST, "/api/script/scripts/s1/proposals"),
            (Method::GET, "/api/bots/drives"),
            (Method::POST, "/api/bots/drives"),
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
            br#"{"text":"hi","reviewed":"review-key","attachments":"[\"/etc/passwd\"]","path":"~/x.mp4","options":{},"model":"x","file":"y"}"#,
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&kept).unwrap(),
            json!({ "text": "hi", "reviewed":"review-key" })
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
            event_of_feed(event, false).map(|event| event["what"].as_str().unwrap().to_owned())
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
        // A review's full-quality file landing: the version's own, not each other language's.
        let full = |language: Value| {
            feed(
                "full",
                Severity::Info,
                Some(json!({ "version": 2, "language": language, "done": true })),
            )
        };
        assert_eq!(what(&full(Value::Null)).as_deref(), Some("full_quality"));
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
        let done = event_of_notice(&notice("Changes are done", "/p/p1"), false).unwrap();
        assert_eq!(done["what"], "finished");
        assert_eq!(done["work"], "edit:p1");
        for title in ["The agent has a question", "Claude has a question"] {
            let asked = event_of_notice(&notice(title, "/p/p1"), false).unwrap();
            assert_eq!(asked["what"], "needs_answer");
        }
        let stopped =
            event_of_notice(&notice("Claude stopped on the idea", "/ideas/i1"), false).unwrap();
        assert_eq!(stopped["what"], "failed");
        assert_eq!(stopped["work"], "idea:i1");
        assert!(event_of_notice(&notice("Hello", "/"), false).is_none());
    }

    #[test]
    fn a_script_share_reports_its_final_link_or_the_actual_failure() {
        use crate::script::reviews::Stopped;
        let script = json!({"review":{"url":"https://example.test/r/watch"}});
        let shared = script_share_event("s", 42, &Ok(script));
        assert_eq!(shared["work"], "script:s");
        assert_eq!(shared["what"], "finished");
        assert_eq!(shared["review_link"], "https://example.test/r/watch");
        assert!(shared.get("full_quality").is_none());
        for failure in [
            Stopped::PreviewNotUp("Still uploading.".into()),
            Stopped::Failed("Timed out.".into()),
            Stopped::Cancelled,
        ] {
            let why = failure.message();
            let stopped = script_share_event("s", 43, &Err(failure));
            assert_eq!(stopped["what"], "failed");
            assert!(stopped.text("text").contains(&why));
            assert!(stopped.get("review_link").is_none());
            assert_ne!(shared["id"], stopped["id"]);
        }
    }

    /// One turn's six test exports each woke a bot with "finished", then the share did, all before it was done (#228).
    #[test]
    fn an_agents_own_exports_and_share_arent_the_work_finished() {
        let export = |by_agent: bool| {
            feed(
                "export",
                Severity::Info,
                Some(json!({ "path": "/x.mp3", "by_agent": by_agent })),
            )
        };
        assert!(event_of_feed(&export(true), true).is_none());
        let asked = event_of_feed(&export(false), true).unwrap();
        assert_eq!(asked["what"], "finished", "a person's own export");
        assert_eq!(asked["text"], "Case: the export of its sound is done");
        assert_eq!(
            event_of_feed(&export(true), false).unwrap()["what"],
            "finished"
        );
        let shared = Notice {
            key: "share:p1:1".into(),
            title: crate::reviews::SHARED.into(),
            body: "Case v2".into(),
            path: "/p/p1".into(),
        };
        assert_eq!(event_of_notice(&shared, true).unwrap()["what"], "shared");
        assert_eq!(event_of_notice(&shared, false).unwrap()["what"], "finished");
        assert_eq!(
            event_of_feed(&feed("stalled", Severity::Warn, None), true).unwrap()["what"],
            "stalled"
        );
    }

    /// A failed share was "the share failed" and "Sharing stopped" in the same millisecond, and a failed export its
    /// job's line and its page's (#328).
    #[test]
    fn a_failure_is_told_once() {
        let stopped = Notice {
            key: "share:p1:1".into(),
            title: "Sharing stopped".into(),
            body: "Case: no room".into(),
            path: "/p/p1".into(),
        };
        assert!(event_of_notice(&stopped, false).is_none());
        let jobs = crate::events::Feed::default();
        let mut heard = jobs.subscribe();
        for key in ["share:p1", "export:p1"] {
            jobs.job(&crate::jobs::Notice {
                key: key.into(),
                state: crate::jobs::State::Failed,
                why: Some("no room".into()),
                retry_at: None,
            });
        }
        let share = event_of_feed(&heard.try_recv().unwrap(), true).unwrap();
        assert_eq!(share["what"], "failed");
        assert!(share.text("text").ends_with("the share failed: no room"));
        assert!(event_of_feed(&heard.try_recv().unwrap(), false).is_none());
        let page = |share: bool| {
            let data = json!({ "by_agent": false, "share": share });
            event_of_feed(&feed("export", Severity::Error, Some(data)), false)
        };
        assert_eq!(page(false).unwrap()["what"], "failed");
        assert!(page(true).is_none(), "its share says so");
        let made = json!({ "path": "/x.mp4", "by_agent": false, "share": true });
        assert!(event_of_feed(&feed("export", Severity::Info, Some(made)), false).is_none());
    }

    #[test]
    fn a_version_shared_on_a_turn_waits_for_the_turns_end_but_not_for_ever() {
        let version = |n: u32| json!({ "what": "shared", "text": format!("v{n}"), "review_link": "l", "full_quality": false });
        let mut put_up = PutUp::default();
        let start = Instant::now();
        let (half, whole) = (start + HOLD / 2, start + HOLD);
        put_up.hold("p1", version(1), start);
        assert!(put_up.due("p1", true, half).is_none());
        put_up.hold("p1", version(2), half);
        let told = put_up.due("p1", true, whole).unwrap();
        assert_eq!((told.text("what"), told.text("text")), ("shared", "v2"));
        assert!(put_up.due("p1", true, whole).is_none(), "once");
        // The turn's end still says where to watch it, and that its file is up by now.
        put_up.full("p1");
        let mut done = json!({ "what": "finished" });
        put_up.ended("p1", &mut done);
        assert_eq!(
            done,
            json!({ "what": "finished", "review_link": "l", "full_quality": true })
        );
        // A turn that ended with nothing more to say leaves the version to say it's finished.
        put_up.hold("p1", version(3), whole);
        assert_eq!(put_up.due("p1", false, whole).unwrap()["what"], "finished");
    }

    /// The draft's "finished", then "Script shared for review." a minute later (#328).
    #[test]
    fn a_draft_shared_as_its_ready_is_told_with_its_share() {
        let bots = Bots::default();
        let draft = |what: &str| json!({ "work": "script:s", "what": what, "text": "First draft is ready: Case" });
        let ready = draft("finished");
        assert_eq!(bots.draft(ready.clone(), |_| false), Some(ready.clone()));
        assert!(bots.drafts.lock().is_empty());
        assert_eq!(bots.draft(ready.clone(), |_| true), None);
        let kept = bots.drafts.lock().remove("s");
        let share = |what: &str| json!({ "what": what, "text": "Script shared for review." });
        let told = script_share_events(kept.clone(), share("finished"));
        assert_eq!(told.len(), 1);
        assert_eq!(
            told[0]["text"],
            "First draft is ready: Case. Script shared for review."
        );
        // A share that fails says so after the draft; a draft that stopped has said all there is.
        let apart = script_share_events(kept, share("failed"));
        assert_eq!(apart, [ready, share("failed")]);
        let stopped = draft("failed");
        assert!(bots.draft(stopped.clone(), |_| true).is_some());
        let kept = bots.drafts.lock().remove("s");
        assert_eq!(kept, Some(stopped));
        assert!(script_share_events(kept, share("failed")).is_empty());
        assert_eq!(script_share_events(None, share("failed")).len(), 1);
    }

    #[tokio::test]
    async fn an_edit_shared_as_its_turn_ends_wakes_a_bot_once() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("reviews.json"),
            r#"{"shared":{"p1":{"url":"https://example.test/r/1"}}}"#,
        )
        .unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (send, mut receive) = mpsc::unbounded_channel();
        let router = Router::new().route(
            "/v1/bots/events",
            post(move |Json(event): Json<Value>| async move {
                send.send(event).unwrap();
                Json(json!({}))
            }),
        );
        app.relay
            .set_url(&format!("http://{}", socket.local_addr().unwrap()));
        app.accounts.hold_token_for_tests("local");
        app.relay.set_unchecked_wait(Duration::ZERO);
        let relay = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
        attach(&app);
        let tell = |key: &str, title: &str| {
            app.platform.window.notify(Notice {
                key: key.into(),
                title: title.into(),
                body: "Case".into(),
                path: "/p/p1".into(),
            });
        };
        app.agent.run_for_tests(&app, "p1", true);
        tell("share:p1:1", crate::reviews::SHARED);
        let early = tokio::time::timeout(Duration::from_millis(300), receive.recv()).await;
        assert!(early.is_err(), "its turn isn't over: {early:?}");
        app.agent.run_for_tests(&app, "p1", false);
        tell("agent:p1:m1:done", "Changes are done");
        let told = tokio::time::timeout(Duration::from_secs(5), receive.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(told["what"], "finished");
        assert_eq!(told["id"], "agent:p1:m1:done");
        assert_eq!(told["review_link"], "https://example.test/r/1");
        assert_eq!(told["full_quality"], false);
        let more = tokio::time::timeout(Duration::from_millis(300), receive.recv()).await;
        assert!(more.is_err(), "once: {more:?}");
        relay.abort();
    }

    /// Sixteen graphics broken by one mistake were sixteen events, and each try at one its own (#238).
    #[test]
    fn broken_graphics_are_told_together_and_only_while_theyre_broken() {
        let failed = |name: &str, why: &str| {
            let mut event = feed(
                "render",
                Severity::Error,
                Some(json!({ "effect": name, "state": "failed" })),
            );
            event.text = format!("{name} didn't render: {why}");
            event
        };
        assert!(event_of_feed(&failed("a", "it threw"), false).is_none());
        let mut broken = Broken::default();
        assert_eq!(
            broken.failed(&failed("a", "clips overlap")).as_deref(),
            Some("p1")
        );
        assert!(broken.failed(&failed("a", "clips overlap")).is_none());
        assert!(broken.failed(&failed("b", "clips overlap")).is_none());
        assert!(broken.failed(&failed("c", "it threw")).is_none());
        let told = broken
            .told("p1", "Case", |name| (name != "c").then(|| "k1".to_owned()))
            .unwrap();
        assert_eq!(told["what"], "failed");
        assert_eq!(
            told["text"],
            "Case: 2 graphics didn't render (a, b): clips overlap"
        );
        assert!(broken.told("p1", "Case", |_| None).is_none());
        // The same ones again are the same event, which the relay tells once.
        broken.failed(&failed("b", "clips overlap"));
        broken.failed(&failed("a", "clips overlap"));
        let again = broken
            .told("p1", "Case", |_| Some("k1".to_owned()))
            .unwrap();
        assert_eq!(again["id"], told["id"]);
    }

    /// An agent said its changes were done with a clean left failed for a full disk, and that was all a bot heard.
    #[test]
    fn a_clean_that_stays_failed_is_told() {
        let feed_of_jobs = crate::events::Feed::default();
        let mut heard = feed_of_jobs.subscribe();
        let ended = |why: &str| crate::jobs::Notice {
            key: "clean:p1:detect".into(),
            state: crate::jobs::State::Failed,
            why: Some(why.into()),
            retry_at: None,
        };
        feed_of_jobs.job(&ended("cancelled: stopped by the person"));
        feed_of_jobs.job(&ended("not enough disk space."));
        let event = heard.try_recv().unwrap();
        assert!(
            event.text.ends_with("not enough disk space."),
            "a stop is no failure"
        );
        assert!(event_of_feed(&event, true).is_none());
        let mut broken = Broken::default();
        assert_eq!(broken.failed(&event).as_deref(), Some("p1"));
        let told = broken.told("p1", "Case", |job| {
            assert_eq!(job, "clean:p1:detect");
            Some("1".to_owned())
        });
        let told = told.unwrap();
        assert_eq!(told["what"], "failed");
        assert_eq!(
            told["text"],
            "Case: cleaning its footage failed: not enough disk space"
        );
        broken.failed(&event);
        assert!(
            broken.told("p1", "Case", |_| None).is_none(),
            "cleaned since"
        );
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

    /// What a bot is answered through the door: the status, and the body.
    async fn through_the_door(
        app: &Arc<App>,
        method: Method,
        path: &str,
        body: Value,
    ) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let request = axum::extract::Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", "Bearer bot")
            .header("content-type", "application/json")
            .header("x-edit-device", crate::accounts::machine_id())
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        let answer = crate::tunnel::door_router(Arc::clone(app))
            .oneshot(request)
            .await
            .unwrap();
        let (head, body) = answer.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        (head.status, head.headers, bytes.to_vec())
    }

    /// A bot saw frames and clips but not what was on the timeline, so it couldn't say a sound was off.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_edit_is_reviewed_through_the_door() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        app.accounts.signed_in_for_tests(&["use"], true);
        app.tunnel.trust_bot_for_tests("bot", "person-test", true);
        app.store.put(timeline::tests::project(), "test").unwrap();
        let edit = "/api/bots/projects/p1";
        let asked = format!("{edit}/timeline?start=9&end=12&only=sound_effect");
        let (status, _, body) = through_the_door(&app, Method::GET, &asked, json!({})).await;
        assert_eq!(status, StatusCode::OK);
        let told: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(told["rows"].as_array().unwrap().len(), 2, "{told}");
        assert!(told["problems"].is_array());
        let look = format!("{edit}/look");
        for wrong in [
            json!({ "kind": "smell", "start": 0, "end": 5 }),
            json!({ "kind": "shots", "start": 0, "end": 500 }),
        ] {
            let (status, _, body) = through_the_door(&app, Method::POST, &look, wrong).await;
            let said = String::from_utf8_lossy(&body).into_owned();
            assert_eq!(status, StatusCode::BAD_REQUEST, "{said}");
        }
    }

    /// Only edits had clips, so a script's opening couldn't be sent to anyone without opening Edit (#323).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_script_is_seen_and_heard_as_its_review_link_plays_it() {
        if let Err(error) = edit_engine::render::new_renderer(64, 64) {
            eprintln!("skipped: no GPU here ({error})");
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        app.accounts
            .signed_in_for_tests(&["use", "scripts.interrogation"], false);
        app.tunnel.trust_bot_for_tests("bot", "person-test", false);
        let dir =
            crate::script::store::script_dir(&crate::script::data_of(&app), "a1b2c3d4").unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let script = json!({
            "id": "a1b2c3d4", "title": "Case", "status": "ready", "revision": 1,
            "clips": [
                {"id": "f1", "startMs": 1_000, "endMs": 3_000},
                {"id": "n1", "kind": "cut-in", "startMs": 0, "endMs": 3_000, "narration": "Five words said in two."},
            ],
            "words": [{"id": "w1", "text": "Hello.", "startMs": 1_200, "endMs": 1_600}],
        });
        std::fs::write(dir.join("script.json"), script.to_string()).unwrap();
        // Its words are read without its preview: read_script's.
        let outline = "/api/host/scripts/a1b2c3d4/outline";
        let read = through_the_door(&app, Method::GET, outline, json!({})).await;
        let read: Value = serde_json::from_slice(&read.2).unwrap();
        assert_eq!(read["items"][0]["range"], "0:01–0:03", "{read}");
        assert_eq!(read["items"][1]["narration"], "Five words said in two.");
        let clip = "/api/bots/scripts/a1b2c3d4/clip";
        let gone =
            through_the_door(&app, Method::POST, clip, json!({ "start": 0, "end": 4 })).await;
        assert_eq!(gone.0, StatusCode::BAD_REQUEST);
        assert!(String::from_utf8_lossy(&gone.2).contains("preview isn't"));

        let made = edit_engine::util::ffmpeg_command()
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=red:s=854x480:r=30",
            ])
            .args([
                "-f", "lavfi", "-i", "sine", "-t", "4", "-pix_fmt", "yuv420p",
            ])
            .arg(dir.join("proxy.mp4"))
            .status();
        assert!(made.unwrap().success());
        for asked in [json!({ "start": 0, "end": 60 }), json!({ "cut_in": 1 })] {
            let (status, _, bytes) = through_the_door(&app, Method::POST, clip, asked).await;
            let answer: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(status, StatusCode::OK, "{answer}");
            // Two seconds of footage, and one of the card for two of the clock.
            assert_eq!(answer["end"], 4.0);
            assert_eq!(answer["seconds"], 3.0);
            assert_eq!(answer["script"][0]["footage"], "0:01–0:03");
            assert_eq!(answer["script"][1]["words"], "Five words said in two.");
            let file = app.bots.found(&format!("/files/{}", answer.text("file")));
            let (_held, file) = file.unwrap();
            let found = crate::script::media::streams(&file).await.unwrap();
            assert!(found.video && found.audio);
            assert!((found.duration_ms - 3_000.0).abs() < 100.0, "{found:?}");
        }
        let bare = |start: f64| {
            let app = Arc::clone(&app);
            let asked = json!({ "start": start, "end": 4, "cut_ins": false });
            async move { through_the_door(&app, Method::POST, clip, asked).await }
        };
        let (status, _, bytes) = bare(0.0).await;
        let answer: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!((status, &answer["seconds"]), (StatusCode::OK, &json!(2.0)));
        assert_eq!(answer["script"].as_array().unwrap().len(), 1);
        assert_eq!(bare(2.0).await.0, StatusCode::BAD_REQUEST, "a cut-in alone");
        let frame = "/api/bots/scripts/a1b2c3d4/frame?at=";
        let shown = |at: &'static str| {
            let app = Arc::clone(&app);
            async move { through_the_door(&app, Method::GET, &format!("{frame}{at}"), json!({})).await }
        };
        let (status, headers, footage) = shown("1").await;
        assert_eq!(
            (status, headers["x-edit-length"].to_str().unwrap()),
            (StatusCode::OK, "4.00")
        );
        assert_ne!(footage, shown("3").await.2, "then the card");
        assert_eq!(shown("4").await.0, StatusCode::BAD_REQUEST);
        assert_eq!(
            through_the_door(&app, Method::POST, clip, json!({ "cut_in": 2 }))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        app.accounts.signed_in_for_tests(&["use"], false);
        assert_eq!(
            shown("1").await.0,
            StatusCode::FORBIDDEN,
            "a script they may not see"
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
