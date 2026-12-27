//! MCP (streamable HTTP, JSON responses) so Codex / Claude Code can edit (mcp/index.ts). Every mutation goes through
//! the store, so the open UI updates live.
//!
//! This is the protocol half: JSON-RPC 2.0 over `POST /mcp` (one message or a batch, 202 for notifications), the
//! `Mcp-Session-Id` of each outside client (the newest 500, so its saves say who made them), protocol versions
//! 2024-11-05 … 2025-11-25, `?project=` pinning a connection to one project and `?by=edit` for Edit's own agent, the
//! tool list (`registry`), the `edit_project` prompt, and the preamble every tool call shares (which project it
//! works on, add-on gating, media swapped for what replaced it, pictures kept as files, long tools run once). The
//! tools themselves are `tools`; the per-token servers of script mode, Ideas and Thumbnails are `scoped`.
//! Tool arguments are owned by their call. Update old media ids in place, and keep each image once,
//! at the tool that drew it, even when its answer is part of a batch.
//!
//! Guest-driven turns are limited by review_guard, and the files Edit's agents name by path by path_guard. Footage
//! looks bring a cloud-only project here through the same read-only fetch as the editor before they start drawing.

pub mod instructions;
mod look_wait;
pub(crate) mod path_guard;
pub mod registry;
mod review_guard;
pub mod scoped;
pub mod tools;

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use parking_lot::Mutex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

pub use registry::{Answer, Caller, Content, Failure, ToolCall};

use crate::http::error::text as plain;
use crate::App;

/// Who agent edits come from (clients skip their own echo by it).
pub const ORIGIN: &str = "agent";

/// The protocol versions answered, newest first; one not known is answered with 2025-06-18.
pub const PROTOCOLS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// The outside clients' sessions kept.
pub const SESSIONS_KEPT: usize = 500;

/// Tools a scoped connection may point at another project: they only read it.
const READ_ELSEWHERE: [&str; 3] = ["get_edit_context", "get_project", "look_at_effect"];

/// Tools that can outlast an agent's wait for one call (~5 min): one with the same project and arguments runs once
/// (`once`).
pub const LONG: [&str; 10] = [
    "build_edit_stage",
    "caption_speakers",
    "lower_gunfire",
    "mute_house_words",
    "transcribe",
    "add_subtitles",
    "repack_subtitles",
    "import_broll",
    "import_link",
    "share_for_review",
];

/// The job each job-starting tool starts: a person's cancel of that job holds the tool until they speak again (#134).
const CANCELLABLE_BY_TOOL: [(&str, &str); 3] = [
    ("clean_footage", "clean"),
    ("export", "export"),
    ("share_for_review", "share"),
];

/// What the agent does while a pasted link comes in.
const LINK_MEANWHILE: &str = "It downloads whole, then is transcribed whole: as long as it takes. Tell the person in one short line that it's downloading, then wait {for: [\"link\"], at_most: 60} and each time tell them in one short line how far it is (the wait says: the stage, the size and the share done); go on with anything else they asked meanwhile. Once the wait says done, call import_link again with the same url for its media id and words, then place it as they asked";

/// Where the pictures tools show an agent are kept (chat_pictures.ts `TOOL_PICTURES`).
pub const TOOL_PICTURES: &str = "tool-pictures";

/// How long a long tool's caller waits before it's told the run goes on, and how long a finished run nobody collected
/// is kept (index.ts `longTiming`).
#[derive(Clone, Copy, Debug)]
pub struct LongTiming {
    pub answer_after: Duration,
    pub import_answer_after: Duration,
    pub keep: Duration,
}

impl Default for LongTiming {
    fn default() -> Self {
        Self {
            answer_after: Duration::from_secs(4 * 60),
            import_answer_after: Duration::from_millis(1500),
            keep: Duration::from_secs(15 * 60),
        }
    }
}

/// A long tool's run, shared by every call asking the same.
struct Flight {
    started: Instant,
    waiting: usize,
    done: Option<(Instant, Answer)>,
    answer: watch::Receiver<Option<Answer>>,
}

/// A revision the agent was shown (edit_tools.ts `seen`).
#[derive(Clone)]
pub struct Seen {
    pub live: crate::store::Live,
    pub read: bool,
}

/// The MCP server's state: sessions, long runs, what each project's agent was shown, the scoped servers.
#[derive(Default)]
pub struct Mcp {
    pub(crate) review_guard: review_guard::Guard,
    sessions: Mutex<VecDeque<(String, String)>>,
    flights: Mutex<HashMap<String, Flight>>,
    pub timing: Mutex<LongTiming>,
    /// The revisions the agent was last shown, per project (a few), so a plan based on one still saves when only
    /// background work wrote since.
    pub seen: Mutex<HashMap<String, Vec<Seen>>>,
    /// Script mode's, Ideas' and Thumbnails' per-token servers.
    pub scoped: scoped::Servers,
    /// Each project's tool calls running now, and when one last began or ended: a turn whose agent is quiet while
    /// Edit's tools work for it (an export, a render, a long wait) isn't stalled (agent/mod.rs `check_stalls`).
    working: Mutex<HashMap<String, (usize, Instant)>>,
    /// The looks drawing now, at most `DRAWING_AT_ONCE` on this computer: Claude Code sends up to ten calls that only
    /// look side by side (registry.rs `LOOK_TOOLS`), which a small Mac's memory can't draw together.
    drawing: Drawing,
}

struct Drawing(Arc<tokio::sync::Semaphore>);

impl Default for Drawing {
    fn default() -> Self {
        Self(Arc::new(tokio::sync::Semaphore::new(DRAWING_AT_ONCE)))
    }
}

/// As many as a batch looks at together (tools/batch.rs).
const DRAWING_AT_ONCE: usize = 3;

/// The looks that decode or draw pictures, or listen to a stretch of sound.
const DRAWS: [&str; 6] = [
    "render_frame",
    "contact_sheet",
    "look_at_media",
    "look_at_effect",
    "check_shots",
    "listen",
];

/// A tool call working for a project, counted while it runs (`Mcp::working`).
pub struct Working {
    app: Arc<App>,
    project: String,
}

impl Working {
    pub fn begin(app: &Arc<App>, project: &str) -> Self {
        let mut working = app.mcp.working.lock();
        let one = working
            .entry(project.to_owned())
            .or_insert((0, Instant::now()));
        one.0 += 1;
        one.1 = Instant::now();
        Self {
            app: Arc::clone(app),
            project: project.to_owned(),
        }
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        let mut working = self.app.mcp.working.lock();
        if let Some(one) = working.get_mut(&self.project) {
            one.0 = one.0.saturating_sub(1);
            one.1 = Instant::now();
        }
    }
}

/// How many revisions shown to the agent are kept a project.
const SEEN_KEPT: usize = 3;
/// More are kept while they're small: an edit's sections built side by side (agent/sections.rs) each plan on what they
/// read before the others saved.
const SEEN_MOST: usize = 32;
const SEEN_BYTES: usize = 12 * 1024 * 1024;

impl Mcp {
    /// How long since Edit's tools last worked for `project`: zero while one runs, `None` when none has since Edit
    /// started.
    pub fn tools_quiet(&self, project: &str) -> Option<Duration> {
        let working = self.working.lock();
        let (running, at) = working.get(project)?;
        Some(if *running > 0 {
            Duration::ZERO
        } else {
            at.elapsed()
        })
    }

    /// The client's name for a session (`Mcp-Session-Id`); None when it isn't known (a restart since).
    pub fn session(&self, id: &str) -> Option<String> {
        self.sessions
            .lock()
            .iter()
            .find(|(session, _)| session == id)
            .map(|(_, name)| name.clone())
    }

    fn begin_session(&self, name: String) -> String {
        let mut bytes = [0_u8; 16];
        let _ = getrandom::fill(&mut bytes);
        // A v4 UUID, as crypto.randomUUID makes.
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        let mut id = String::with_capacity(36);
        for (at, byte) in bytes.iter().enumerate() {
            if matches!(at, 4 | 6 | 8 | 10) {
                id.push('-');
            }
            id.push_str(&format!("{byte:02x}"));
        }
        let mut sessions = self.sessions.lock();
        sessions.push_back((id.clone(), name));
        while sessions.len() > SESSIONS_KEPT {
            sessions.pop_front();
        }
        id
    }

    /// How many sessions are kept (tests).
    pub fn sessions_kept(&self) -> usize {
        self.sessions.lock().len()
    }

    /// `live`, noted as shown to the agent (`showAgent`).
    pub fn show_agent(&self, live: &crate::store::Live, read: bool) {
        let id = live.project.id.clone();
        let mut seen = self.seen.lock();
        let kept = seen.entry(id).or_default();
        kept.retain(|one| one.live.rev != live.rev);
        kept.push(Seen {
            live: live.clone(),
            read,
        });
        while kept.len() > SEEN_KEPT
            && (kept.len() > SEEN_MOST
                || kept.iter().map(|one| one.live.json.len()).sum::<usize>() > SEEN_BYTES)
        {
            // A batch may save dozens of times without telling the agent; its latest explicit read stays.
            let last_read = kept.iter().rposition(|one| one.read);
            kept.remove(if last_read == Some(0) { 1 } else { 0 });
        }
    }

    /// The revision `rev` of `project` as the agent was shown it, if it was.
    pub fn shown(&self, project: &str, rev: u64) -> Option<crate::store::Live> {
        self.seen
            .lock()
            .get(project)
            .and_then(|kept| kept.iter().find(|one| one.live.rev == rev))
            .map(|one| one.live.clone())
    }
}

/// Who's on a connection: Edit's own agent (`?by=edit`) or another client by its session; `session` is the one its
/// `initialize` just began, said back in the `Mcp-Session-Id` header.
#[derive(Clone, Debug)]
pub struct Who {
    pub caller: Caller,
    pub session: Option<String>,
}

/// The client's own name from `initialize` (clientInfo.name), short and plain; "mcp" when it gave none; never "edit".
pub fn client_name(params: &Value) -> String {
    let given = params
        .get("clientInfo")
        .and_then(|info| info.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let kept: String = given
        .chars()
        .filter(|char| {
            char.is_alphanumeric() || *char == '_' || matches!(char, ' ' | '.' | '@' | '/' | '-')
        })
        .collect();
    let name: String = kept.trim().chars().take(60).collect();
    if name.is_empty() {
        "mcp".to_owned()
    } else if name == registry::IN_APP_KEY {
        format!("{name} (mcp)")
    } else {
        name
    }
}

/// Who's calling on this request.
pub fn who_of(app: &App, by: Option<&str>, session: Option<&str>) -> Who {
    if by == Some(registry::IN_APP_KEY) {
        return Who {
            caller: Caller::in_app(),
            session: None,
        };
    }
    let key = session
        .and_then(|session| app.mcp.session(session))
        .unwrap_or_else(|| "mcp".to_owned());
    Who {
        caller: Caller::outside(key),
        session: None,
    }
}

/// The tools the `edit` command runs on another of the person's computers (`--machine`): a computer's tunnel doesn't
/// carry `/mcp`, so each has a project route of its own, and nothing else the agent can do is reachable that way.
const REMOTE_TOOLS: [&str; 4] = [
    "render_frame",
    "feedback_done",
    "feedback_unfixed",
    "feedback_answer",
];

/// `/mcp` (POST JSON-RPC; GET refused as Bun refuses it), a project's remote tools and the scoped per-token servers.
pub fn routes() -> axum::Router<Arc<App>> {
    axum::Router::new()
        .route("/mcp", axum::routing::post(handle).get(reject_get))
        .route(
            "/api/projects/{id}/tools/{name}",
            axum::routing::post(remote_tool),
        )
        .merge(scoped::routes())
}

/// `POST /api/projects/{id}/tools/{name}`: one of `REMOTE_TOOLS` on this project, its arguments as the body, answered
/// as `/mcp`'s result (`{content, isError}`), pictures as their bytes.
async fn remote_tool(
    State(app): State<Arc<App>>,
    Path((id, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !REMOTE_TOOLS.contains(&name.as_str()) {
        return plain(StatusCode::NOT_FOUND, "No such project tool.");
    }
    let args = match read_json(&headers, &body) {
        Ok(args) => args,
        Err(refused) => return *refused,
    };
    let who = who_of(&app, None, None);
    let result = run_tool(&app, &name, args, Some(id), who.caller).await;
    axum::Json(result).into_response()
}

/// `GET /mcp`.
pub async fn reject_get() -> Response {
    plain(StatusCode::METHOD_NOT_ALLOWED, "POST JSON-RPC to /mcp")
}

/// `POST /mcp`: one message or a batch.
pub async fn handle(
    State(app): State<Arc<App>>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let message = match read_json(&headers, &body) {
        Ok(message) => message,
        Err(refused) => return *refused,
    };
    let scope = query.get("project").cloned();
    let session = headers
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok());
    let mut who = who_of(&app, query.get("by").map(String::as_str), session);
    let reply = if let Value::Array(batch) = message {
        let mut out = Vec::new();
        for one in batch {
            if let Some(reply) = dispatch(&app, one, scope.clone(), &mut who).await {
                out.push(reply);
            }
        }
        (!out.is_empty()).then_some(Value::Array(out))
    } else {
        dispatch(&app, message, scope, &mut who).await
    };
    match reply {
        None => StatusCode::ACCEPTED.into_response(),
        Some(reply) => {
            let mut response = axum::Json(reply).into_response();
            if let Some(session) = who
                .session
                .as_deref()
                .and_then(|one| HeaderValue::from_str(one).ok())
            {
                response.headers_mut().insert("mcp-session-id", session);
            }
            response
        }
    }
}

/// A JSON body as `readJson` reads it: 415 without a JSON content type, 400 when it doesn't parse.
pub fn read_json(headers: &HeaderMap, body: &[u8]) -> Result<Value, Box<Response>> {
    let kind = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let mime = kind.split(';').next().unwrap_or("").trim().to_lowercase();
    if !(mime == "application/json"
        || (mime.starts_with("application/") && mime.ends_with("+json")))
    {
        return Err(Box::new(plain(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Expected request with `Content-Type: application/json`",
        )));
    }
    if body.len() > crate::http::body::BODY_LIMIT {
        return Err(Box::new(plain(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Failed to buffer the request body: length limit exceeded",
        )));
    }
    serde_json::from_slice(body).map_err(|error| {
        Box::new(plain(
            StatusCode::BAD_REQUEST,
            format!("Failed to parse the request body as JSON: {error}"),
        ))
    })
}

fn error(id: &Value, code: i64, message: impl Into<String>) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message.into() } })
}

/// The `edit_project` prompt.
fn prompts() -> Value {
    json!([{
        "name": "edit_project",
        "description": "Load the full project brief: channel edit style, active add-ons, effects_dir path, and operating instructions.",
        "arguments": [
            {"name":"include_skills","description":"Include full channel skill text","required":false},
            {
                "name": "project_id",
                "description": "Target project ID (defaults to the project open in the UI or the scoped ?project=).",
                "required": false
            }
        ]
    }])
}

/// The answer to one JSON-RPC message; None for a notification (no id).
pub async fn dispatch(
    app: &Arc<App>,
    message: Value,
    scope: Option<String>,
    who: &mut Who,
) -> Option<Value> {
    let fields = message.as_object()?;
    let id = fields.get("id")?.clone();
    let method = fields.get("method").and_then(Value::as_str).unwrap_or("");
    let given = fields
        .get("params")
        .filter(|params| params.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let result = match method {
        "initialize" => {
            let requested = given
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2025-06-18");
            let version = if PROTOCOLS.contains(&requested) {
                requested
            } else {
                PROTOCOLS[1]
            };
            // An outside client's session, so its calls say who made them.
            if !who.caller.in_app {
                let name = client_name(&given);
                let session = app.mcp.begin_session(name.clone());
                who.session = Some(session);
                who.caller = Caller::outside(name);
            }
            json!({
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": false }, "prompts": { "listChanged": false } },
                "serverInfo": { "name": "edit", "version": crate::config::current_build() },
                "instructions": instructions::INSTRUCTIONS,
            })
        }
        "ping" => json!({}),
        "tools/list" => {
            let tools = match scope.as_deref() {
                None => registry::all_tools(),
                Some(scope) => {
                    registry::tools_for(app.store.get(scope).map(|live| live.project).as_deref())
                }
            };
            json!({ "tools": tools })
        }
        "prompts/list" => json!({ "prompts": prompts() }),
        "prompts/get" => {
            let name = given.get("name").and_then(Value::as_str).unwrap_or("");
            if name != "edit_project" {
                return Some(error(&id, -32602, format!("unknown prompt {name}")));
            }
            let arguments = given.get("arguments").cloned().unwrap_or(Value::Null);
            let asked = arguments.get("project_id").and_then(Value::as_str);
            let brief = async {
                let named = target_project(scope.as_deref(), asked, "get_project_brief")?;
                let project = app.store.resolve(named.as_deref())?;
                let brief = tools::brief::build(
                    app,
                    &project,
                    arguments
                        .get("include_skills")
                        .is_some_and(|v| v == true || v == "true"),
                )
                .await?;
                Ok::<_, String>(brief)
            }
            .await;
            match brief {
                Ok(brief) => json!({
                    "description": format!(
                        "Edit project brief for {}",
                        brief.pointer("/project/name").and_then(Value::as_str).unwrap_or("")
                    ),
                    "messages": [{ "role": "user", "content": { "type": "text", "text": tools::brief::format(&brief) } }],
                }),
                Err(said) => return Some(error(&id, -32602, said)),
            }
        }
        "tools/call" => {
            let tool = given
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let args = match given.get("arguments") {
                None | Some(Value::Null) => json!({}),
                Some(args) => args.clone(),
            };
            run_tool(app, &tool, args, scope.clone(), who.caller.clone()).await
        }
        _ => return Some(error(&id, -32601, format!("unknown method {method}"))),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

/// Tool `name` run, as an MCP result: `{content, isError}`.
async fn run_tool(
    app: &Arc<App>,
    name: &str,
    args: Value,
    scope: Option<String>,
    caller: Caller,
) -> Value {
    let started = Instant::now();
    let answer = call(app, name, args, scope, caller).await;
    crate::diag::info(
        "agent",
        &format!("tool {name} ({} ms)", started.elapsed().as_millis()),
    );
    match answer {
        Ok(content) => json!({ "content": registry::content_json(&content), "isError": false }),
        Err(Failure::Refused(content)) => {
            json!({ "content": registry::content_json(&content), "isError": true })
        }
        Err(Failure::Said(said)) => {
            json!({ "content": [{ "type": "text", "text": said }], "isError": true })
        }
    }
}

/// The project a call works on. A scoped connection edits only its own project but may read another with
/// READ_ELSEWHERE; anything else naming another project is refused.
pub fn target_project(
    scope: Option<&str>,
    asked: Option<&str>,
    tool: &str,
) -> Result<Option<String>, String> {
    let named = asked.filter(|one| !one.is_empty());
    if let (Some(scope), Some(named)) = (scope, named) {
        if named != scope {
            if READ_ELSEWHERE.contains(&tool) {
                return Ok(Some(named.to_owned()));
            }
            return Err(format!(
                "this chat works on project {scope} only: {tool} can't touch {named} (get_edit_context, get_project and look_at_effect can read it)"
            ));
        }
    }
    if let Some(scope) = scope {
        return Ok(Some(scope.to_owned()));
    }
    Ok(named.map(str::to_owned))
}

/// `value` with each id of media dropped for another that took its place (`Media::replaced`), and which were swapped.
pub fn with_successors(
    project: &edit_core::Project,
    mut value: Value,
) -> (Value, Vec<(String, String)>) {
    let mut taking: HashMap<&str, &str> = HashMap::new();
    for media in &project.media {
        for id in media.replaced.iter().flatten() {
            taking.insert(id.as_str(), media.id.as_str());
        }
    }
    if taking.is_empty() {
        return (value, Vec::new());
    }
    let here: std::collections::HashSet<&str> = project
        .media
        .iter()
        .map(|one| one.id.as_str())
        .chain(project.clips.iter().map(|one| one.id.as_str()))
        .chain(project.tracks.iter().map(|one| one.id.as_str()))
        .collect();
    let mut swapped: Vec<(String, String)> = Vec::new();
    fn walk(
        one: &mut Value,
        taking: &HashMap<&str, &str>,
        here: &std::collections::HashSet<&str>,
        swapped: &mut Vec<(String, String)>,
    ) {
        match one {
            Value::String(id) if !here.contains(id.as_str()) => {
                if let Some(now) = taking.get(id.as_str()) {
                    let old = std::mem::replace(id, (*now).to_owned());
                    if !swapped.iter().any(|(one, _)| *one == old) {
                        swapped.push((old, id.clone()));
                    }
                }
            }
            Value::Array(list) => {
                for item in list {
                    walk(item, taking, here, swapped);
                }
            }
            Value::Object(fields) => {
                for item in fields.values_mut() {
                    walk(item, taking, here, swapped);
                }
            }
            _ => {}
        }
    }
    walk(&mut value, &taking, &here, &mut swapped);
    (value, swapped)
}

/// Runs tool `name`: the shared preamble (which project), then its handler.
pub async fn call(
    app: &Arc<App>,
    name: &str,
    args: Value,
    scope: Option<String>,
    caller: Caller,
) -> Answer {
    if let Some(project) = scope.as_deref() {
        if let Err(reason) = app
            .mcp
            .review_guard
            .check_for(Some(&app.store), project, name, &args)
        {
            crate::diag::warn("review", &format!("{project}: {reason}"));
            app.store.events.emit_value(&json!({"type":"review-refused","id":project,"project":project,"tool":name,"message":format!("Blocked {name} while fixing review notes. Reviewers can only ask for changes to this video.")}));
            return Err(reason.into());
        }
    }
    let registered = registry::handler_for(name);
    let asked = args
        .get("project_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(registered) = registered.filter(|one| one.no_project) {
        let call = ToolCall {
            app: Arc::clone(app),
            tool: name.to_owned(),
            caller,
            args,
            project: String::new(),
            scope,
        };
        return run_guarded(name, registered.handler, call).await;
    }
    let named = target_project(scope.as_deref(), asked.as_deref(), name)?;
    let look = matches!(name, "contact_sheet" | "render_frame" | "look_at_media");
    let project = if look {
        let worker = Arc::clone(app);
        look_wait::until(
            app,
            tokio::time::Instant::now() + look_wait::LOOK_WAIT,
            &[],
            async move {
                if let Some(id) = named.as_deref() {
                    if worker.cloud_projects.on() {
                        crate::cloud_projects::fetch_here(&worker, id)
                            .await
                            .map_err(|why| why.message)?;
                    }
                }
                tokio::task::spawn_blocking(move || worker.store.resolve(named.as_deref()))
                    .await
                    .map_err(|why| why.to_string())?
            },
        )
        .await?
    } else {
        app.store.resolve(named.as_deref())?
    };
    let Some(registered) = registered else {
        if registry::is_declared(name) {
            return Err(format!("{name} is not available").into());
        }
        return Err(format!("unknown tool {name}").into());
    };
    let live = app.store.get(&project);
    if let Some(refused) = registry::withheld(live.as_ref().map(|live| live.project.as_ref()), name)
    {
        return Err(refused.into());
    }
    // An id of media since replaced: the media that took its place, said.
    let (given, swapped) = match &live {
        Some(live) => with_successors(&live.project, args),
        None => (args, Vec::new()),
    };
    let swap_note = swapped
        .iter()
        .map(|(old, now)| format!("{old} was replaced by {now}; used {now}"))
        .collect::<Vec<_>>()
        .join("; ");
    if caller.in_app {
        if let Some((_, kind)) = CANCELLABLE_BY_TOOL.iter().find(|(tool, _)| *tool == name) {
            if app
                .jobs
                .person_cancelled(&crate::jobs::key_of(kind, &project, ""))
            {
                return Err("a person cancelled this job; ask before starting it again".into());
            }
        }
    }
    app.platform
        .cleaner
        .worked_on(&project, crate::files::now_ms());
    let key = LONG.contains(&name).then(|| {
        let mut keyed = given.clone();
        if let Some(fields) = keyed.as_object_mut() {
            fields.insert("project_id".to_owned(), Value::Null);
        }
        format!("{project}|{name}|{}", stable_stringify(&keyed))
    });
    let call = ToolCall {
        app: Arc::clone(app),
        tool: name.to_owned(),
        caller,
        args: given,
        project: project.clone(),
        scope,
    };
    let handler = registered.handler;
    let tool = name.to_owned();
    let pictures = app.store.cache_dir().join(TOOL_PICTURES);
    let for_project = project.clone();
    let working = Working::begin(app, &project);
    let most = if call.caller.in_app {
        ANSWER_TOKENS
    } else {
        ANSWER_TOKENS_OUTSIDE
    };
    let drawing = DRAWS
        .contains(&name)
        .then(|| Arc::clone(&app.mcp.drawing.0));
    let work = async move {
        // Counted while it runs, a long tool's run in the background too.
        let _working = working;
        // Its turn ends with the look, and every look has its own time limit.
        let _turn = match drawing {
            Some(drawing) => drawing.acquire_owned().await.ok(),
            None => None,
        };
        let answer = run_guarded(&tool, handler, call).await;
        let note = swap_note;
        match answer {
            Ok(content) => {
                let mut content = tokio::task::spawn_blocking(move || {
                    let content = fitted(content, most);
                    // Nested calls already saved their pictures under the right project.
                    if tool == "batch" {
                        content
                    } else {
                        with_picture_files(&pictures.join(for_project), content)
                    }
                })
                .await
                .map_err(|why| why.to_string())?;
                if !note.is_empty() {
                    content.push(Content::Text(format!("({note})")));
                }
                Ok(content)
            }
            Err(Failure::Said(said)) if !note.is_empty() => {
                Err(Failure::Said(format!("{said} ({note})")))
            }
            Err(other) => Err(other),
        }
    };
    match key {
        Some(key) => once(app, key, name, Box::pin(work)).await,
        None => work.await,
    }
}

/// A tool's handler, a panic in it said as a bug (guard.ts `crashed`).
async fn run_guarded(name: &str, handler: registry::Handler, call: ToolCall) -> Answer {
    let project = call
        .app
        .store
        .get(&call.project)
        .map(|live| crate::agent_library::KeptFrom::new(&call.project, &live.project.name));
    let work = crate::agent_library::KEPT_FROM.scope(project, handler(call));
    let task = tokio::spawn(crate::library_tools::with_template_source(name, work));
    match task.await {
        Ok(answer) => answer,
        Err(error) => {
            let said = if error.is_panic() {
                let payload = error.into_panic();
                payload
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| payload.downcast_ref::<&str>().map(|one| (*one).to_owned()))
                    .unwrap_or_else(|| "a panic".to_owned())
            } else {
                error.to_string()
            };
            crate::diag::error("crash", &format!("tool {name} crashed: {said}"));
            Err(format!("tool {name} crashed ({said}); this is a bug in Edit").into())
        }
    }
}

/// The most one tool's answer may hold for Edit's own agent, as Claude Code counts it (`MAX_MCP_OUTPUT_TOKENS`).
pub const ANSWER_TOKENS: usize = 64_000;
/// The same for another client: what Claude Code allows unless it's told otherwise.
const ANSWER_TOKENS_OUTSIDE: usize = 25_000;
/// What Claude Code counts a picture as, whatever its size.
const PICTURE_TOKENS: usize = 1_600;
/// Claude Code reads nothing of an answer over 16 MB.
const ANSWER_BYTES: usize = 15_000_000;

/// `content` in one answer the agent gets whole: what's past a limit is cut off without a word on which looks went, or
/// all of them are refused together (#235). A picture there's no room for says so in its place.
fn fitted(content: Vec<Content>, tokens: usize) -> Vec<Content> {
    let said = |one: &Content| match one {
        Content::Text(text) => text.len(),
        Content::Image { .. } => 0,
    };
    let text: usize = content.iter().map(said).sum();
    // Some left for the files' names.
    let mut tokens = tokens.saturating_sub(text / 3 + 1_000);
    let mut bytes = ANSWER_BYTES.saturating_sub(text * 2);
    content
        .into_iter()
        .map(|one| {
            let Content::Image { data, .. } = &one else {
                return one;
            };
            // As base64, its file's name with it.
            let (takes, long) = (PICTURE_TOKENS + 60, data.len() / 3 * 4 + 400);
            if takes > tokens || long > bytes {
                (tokens, bytes) = (0, 0);
                return Content::Text(
                    "NOT SHOWN: this answer is full. Look at it again in a call of its own.".into(),
                );
            }
            tokens -= takes;
            bytes -= long;
            one
        })
        .collect()
}

/// Each picture a tool shows the agent, kept as a file in `folder` and named under it, so the agent can show it to the
/// person. Not made sure of on the disk: under a render that took over five seconds, and the look with it (#235).
fn with_picture_files(folder: &std::path::Path, content: Vec<Content>) -> Vec<Content> {
    if !content
        .iter()
        .any(|one| matches!(one, Content::Image { .. }))
    {
        return content;
    }
    content
        .into_iter()
        .flat_map(|one| match &one {
            Content::Image { data, mime } => {
                let extension = match *mime {
                    "image/jpeg" => "jpg",
                    "image/webp" => "webp",
                    "image/gif" => "gif",
                    _ => "png",
                };
                let digest = Sha256::digest(data);
                let name: String = digest
                    .iter()
                    .take(8)
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                let out = folder.join(format!("{name}.{extension}"));
                let there = std::fs::metadata(&out).is_ok_and(|one| one.len() == data.len() as u64);
                let kept = if there {
                    Ok(())
                } else {
                    std::fs::create_dir_all(folder)
                        .and_then(|()| crate::files::write_cache(&out, data))
                };
                match kept {
                    Ok(()) => vec![one, Content::Text(format!("(file: {})", out.display()))],
                    Err(error) => {
                        crate::diag::warn("agent", &format!("a picture for the chat: {error}"));
                        vec![one]
                    }
                }
            }
            Content::Text(_) => vec![one],
        })
        .collect()
}

/// What a run still going in the background waits on in the cloud, said with "still working" (index.ts `cloudWaits`).
pub fn cloud_waits(app: &App) -> String {
    let reach = app.relay.reach();
    if reach.failed_at > reach.answered_at {
        return "; its cloud work is waiting on Edit's relay, which can't be reached now, and goes on by itself once it answers".to_owned();
    }
    String::new()
}

/// One long tool's run, shared by every call asking the same: a repeat joins the run in progress, a run past
/// `answer_after` answers that it's still working, and the result waits for the next call to collect it.
pub async fn once(app: &Arc<App>, key: String, name: &str, work: registry::BoxAnswer) -> Answer {
    let timing = *app.mcp.timing.lock();
    let mut answer = {
        let mut flights = app.mcp.flights.lock();
        let now = Instant::now();
        flights.retain(|_, flight| {
            flight
                .done
                .as_ref()
                .is_none_or(|(at, _)| now.duration_since(*at) < timing.keep)
        });
        if let Some((at, done)) = flights.get(&key).and_then(|flight| flight.done.clone()) {
            // Finished while nobody was waiting: this call collects it.
            flights.remove(&key);
            if now.duration_since(at) < timing.keep {
                return done;
            }
        }
        if !flights.contains_key(&key) {
            let (send, answer) = watch::channel(None);
            flights.insert(
                key.clone(),
                Flight {
                    started: now,
                    waiting: 0,
                    done: None,
                    answer,
                },
            );
            let app = Arc::clone(app);
            let key = key.clone();
            tokio::spawn(async move {
                let result = work.await;
                {
                    let mut flights = app.mcp.flights.lock();
                    if let Some(flight) = flights.get_mut(&key) {
                        if flight.waiting > 0 {
                            flights.remove(&key);
                        } else {
                            flight.done = Some((Instant::now(), result.clone()));
                        }
                    }
                }
                let _ = send.send(Some(result));
            });
        }
        let Some(flight) = flights.get_mut(&key) else {
            return Err("the run went missing; this is a bug in Edit".into());
        };
        flight.waiting += 1;
        flight.answer.clone()
    };
    let after = if name == "import_broll" || name == "import_link" {
        timing.import_answer_after
    } else {
        timing.answer_after
    };
    let waited = tokio::time::timeout(after, answer.wait_for(Option::is_some)).await;
    let started = {
        let mut flights = app.mcp.flights.lock();
        let flight = flights.get_mut(&key);
        let started = flight.as_ref().map(|flight| flight.started);
        if let Some(flight) = flight {
            flight.waiting = flight.waiting.saturating_sub(1);
        }
        started
    };
    if let Ok(Ok(done)) = waited {
        if let Some(answer) = done.clone() {
            return answer;
        }
    }
    let seconds = started.map_or(0, |started| started.elapsed().as_secs_f64().round() as u64);
    let meanwhile = match name {
        "import_link" => format!(". {LINK_MEANWHILE}"),
        "import_broll" => ". search_broll {queries:[]} lists completed ranges as they arrive; inspect those or existing source footage and compose the current chapter while the rest download (YouTube takes one to four minutes a video), then wait {for: [\"import\"]} rather than giving up on them".to_owned(),
        _ => String::new(),
    };
    Ok(vec![Content::Text(format!(
        "{name} is still working in the background ({seconds} s so far){}: call {name} again with the same arguments in a minute or two; it answers with this run's result and never runs it twice{meanwhile}",
        cloud_waits(app)
    ))])
}

/// JSON with object keys sorted (stable.ts `stableStringify`), as the Bun server keys and says its answers.
pub fn stable_stringify(value: &Value) -> String {
    let mut out = String::new();
    write_stable(value, &mut out);
    out
}

fn write_stable(value: &Value, out: &mut String) {
    match value {
        Value::Object(fields) => {
            let mut keys: Vec<&String> = fields.keys().collect();
            keys.sort_by(|a, b| compare_keys(a, b));
            out.push('{');
            for (at, key) in keys.into_iter().enumerate() {
                if at > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                if let Some(inner) = fields.get(key) {
                    write_stable(inner, out);
                }
            }
            out.push('}');
        }
        Value::Array(list) => {
            out.push('[');
            for (at, inner) in list.iter().enumerate() {
                if at > 0 {
                    out.push(',');
                }
                write_stable(inner, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// Keys in the order serde_json's maps keep them: by UTF-16 code units, as JavaScript compares strings.
pub fn compare_keys(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// The value as indented, key-sorted JSON (`stableStringify(value, 2)`).
pub fn stable_pretty(value: &Value) -> String {
    let sorted: Value = serde_json::from_str(&stable_stringify(value)).unwrap_or(Value::Null);
    serde_json::to_string_pretty(&sorted).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaced_media_are_rewritten_once_and_current_ids_are_left_alone() {
        let mut project = edit_core::Project::new("p".into(), "Test".into(), Default::default());
        let track = project.tracks.first().unwrap().id.clone();
        project.media.push(
            serde_json::from_value(json!({
                "id": "new", "name": "shot", "path":"video.mp4", "kind":"video", "duration":1.0,
                "replaced":["old", track]
            }))
            .unwrap(),
        );
        let args = json!({"media":"old", "nested":[{"id":"old"}, track, "other"]});
        let (changed, swaps) = with_successors(&project, args);
        assert_eq!(
            changed,
            json!({"media":"new", "nested":[{"id":"new"}, track, "other"]})
        );
        assert_eq!(swaps, [("old".to_owned(), "new".to_owned())]);
    }

    #[test]
    fn a_full_answer_says_which_looks_it_left_out() {
        let look = |n: usize, size: usize| {
            [
                Content::Text(format!("[{n}] render_frame: frame {n}")),
                Content::Image {
                    data: vec![0; size],
                    mime: "image/jpeg",
                },
            ]
        };
        let shown = |content: &[Content]| {
            let image = |one: &&Content| matches!(one, Content::Image { .. });
            content.iter().filter(image).count()
        };
        let small: Vec<Content> = (0..30).flat_map(|n| look(n, 1000)).collect();
        assert_eq!(shown(&fitted(small.clone(), ANSWER_TOKENS)), 30);
        // Another client is told of the ones its own limit would have cut off.
        let outside = fitted(small, ANSWER_TOKENS_OUTSIDE);
        assert_eq!(shown(&outside), 14);
        assert_eq!(outside.len(), 60);
        assert!(matches!(&outside[29], Content::Text(said) if said.starts_with("NOT SHOWN")));
        // Under 16 MB in all.
        let large = (0..30).flat_map(|n| look(n, 900_000)).collect();
        let kept = fitted(large, ANSWER_TOKENS);
        assert_eq!(shown(&kept), 12);
        let sent: usize = kept.iter().map(|one| one.to_json().to_string().len()).sum();
        assert!(sent < 16_000_000);
    }
}
