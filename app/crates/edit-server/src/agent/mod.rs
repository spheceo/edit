//! Edit's built-in agent (agent.ts): the person's own Claude Code (claude.rs), one process per turn over its
//! stream-json wire, resuming the chat's conversation by its id so a restart picks it back up. Edit's MCP server is
//! its only tool server (`/mcp?project=<id>&by=edit`, pre-approved), plus the file tools held to the project's effects
//! folder, ToolSearch, and Agent for building a full edit's sections at once (sections.rs): nothing of the person's own
//! Claude setup is loaded.
//!
//! Per chat (a project's, or a sub-agent's `<project>~<name>`): one turn at a time (`sending`), a queue of the
//! person's messages sent while it runs (each goes when the turn before it ends as it should, or now by Steer), Stop
//! (the queue goes with it), Pause and Resume (#134: the turn interrupted, its conversation and queue kept; resume
//! is a new turn told to carry on), and Edit's own turns: carrying on a turn a restart cut short (jobs.json kind
//! `turn`), trying again after a busy model (three times, 20 s more each), a new conversation when Claude Code no
//! longer has the old one (told what was said, `chat::fresh_prompt`), starting again when Edit's own tools didn't
//! connect, and a message held for a sign-in or for the plan's reset (`agent/claude-pending.json`) that goes by itself
//! once Claude is back. A turn that says nothing for 25 minutes is ended; one whose stop isn't answered in 15 s too.
//!
//! The chat is kept beside the project (`projects/<id>.chat.json`, chat.rs) in the Bun server's format and mirrored to
//! the team's cloud (chat_sync.rs); every change is an `agent` event on `/api/ws` (`entry`, `delta`, `status`,
//! `model`, `queue`, `thinking`, `reset`, `claude`).
//!
//! The files a person names in a message sent on this computer are kept apart from the chat (typed.rs), as that's what
//! lets the agent open them (mcp/path_guard.rs).
//!
//! Review fixes and their automatic follow-ups use tighter tool, call and spending limits (review_guard).

pub mod chat;
pub mod context;
pub mod disk;
pub mod first_prompt;
pub mod follow;
pub mod instructions;
pub mod models;
pub mod pictures;
pub mod plan;
pub mod plan_use;
mod sections;
pub mod sessions;
pub mod slots;
pub mod support;
pub(crate) mod typed;
pub(crate) mod wake;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use serde_json::{json, Map, Value};
use tokio::sync::oneshot;

use crate::claude;
use crate::codex;
use crate::diag;
use crate::files::now_ms;
use crate::jobs::{self, Job, Resume, Resumer, Resumers};
use crate::opencode;
use crate::App;
use chat::{Attached, Chat, Entry, Queued, ToolSchema};
use follow::{agent_event, ClaudeTurn};
use models::{ModelChoice, TurnUse, Used};

/// A sub-agent's chat is its project's id, this, and its name.
pub const SUB: &str = "~";

/// The project a chat key belongs to.
pub fn project_of(key: &str) -> &str {
    key.split(SUB).next().unwrap_or(key)
}

/// A sub-agent's chat key (`name` lowercase letters).
pub fn sub_key(project: &str, name: &str) -> Result<String, String> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_lowercase()) {
        return Err("a sub-agent's name is lowercase letters".to_owned());
    }
    Ok(format!("{project}{SUB}{name}"))
}

/// The first words of a turn Edit started on a background event (edit_event.ts): shown as Edit's own.
pub const EDIT_EVENT: &str = "(Edit, background)";
/// Said in a turn's chat when the last run's turn won't be carried on.
pub const TURN_LOST: &str = "Edit closed during this turn: send a message to carry on.";
/// The chat's words for a message held for the plan's reset.
const PLAN_HELD: &str = "Your Claude plan is used up until";
/// The chat's words while Edit waits out a busy model.
const BUSY_RETRY: &str = "Claude is busy.";
/// The turn that carries on one a restart cut short.
const RESUMED: &str =
    "(Edit, automatically) Edit restarted while you were working, which cut your last turn off";
const RESUMED_THEN: &str = "Carry on from where you stopped: get_edit_context shows what's already done; then finish the task.";

/// What a turn a restart cut off is told as it carries on: why Edit restarted, and the tool call that was going, which
/// it looks at first instead of finding out what was lost (#241).
fn resumed_words(why: &str, cut: Option<&Entry>) -> String {
    let why = if why.is_empty() {
        String::new()
    } else {
        format!(" ({why})")
    };
    let call = cut.map_or_else(
        || "your last tool call may not have finished".to_owned(),
        |one| {
            let mut asked: String = one.text.chars().take(300).collect();
            if asked.len() < one.text.len() {
                asked.push('…');
            }
            format!(
                "your last tool call was {} {asked}: see whether it finished, and make it again if it didn't",
                one.tool.as_deref().unwrap_or("a tool")
            )
        },
    );
    format!("{RESUMED}{why}; {call}. {RESUMED_THEN}")
}

/// How many times in a row a turn cut off by a busy model is restarted.
pub const MAX_RETRIES: u32 = 3;
/// Times a turn is started again when Edit's own tools didn't connect.
const EDIT_TOOLS_RETRIES: u32 = 2;
/// How many times one message is held for the plan's reset before it's left to the person.
const MAX_PLAN_HOLDS: u32 = 3;
/// The built-in file tools, held to the effects folder (effects.ts `FILE_TOOLS`).
pub const FILE_TOOLS: [&str; 5] = ["Read", "Write", "Edit", "Glob", "Grep"];

/// The longest any agent turn runs (`Timing::longest`), and how long what follows one (a review's fix) follows it.
pub const TURN_LONGEST_MS: u64 = 12 * 3_600_000;

/// How time passes and work waits (tests shorten them).
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// How long a stopped turn may take to end before Edit ends it itself.
    pub stop_grace: Duration,
    /// How long a turn may go with nothing from its agent (no message, no tool call) and none of Edit's tools working
    /// for it before it's ended: a long build that keeps working is never cut off by the clock (#195).
    pub stall: Duration,
    /// The longest a turn runs, however busy (a safety cap well past any real build: a 50-minute video's took 3.5 h).
    pub longest: Duration,
    /// How often running turns are looked at for a stall.
    pub watch_every: Duration,
    /// How long after a turn ends the person is told.
    pub settle: Duration,
    /// The wait before a turn whose tools didn't connect starts again.
    pub edit_tools_wait: Duration,
    /// A busy model's wait, times the try.
    pub busy_unit: Duration,
    /// A message held for the plan and read back at start goes no sooner than this.
    pub plan_after_start: Duration,
    /// How long a model list is trusted before a background refresh.
    pub models_ttl: Duration,
    /// How long after the start the model list is asked again.
    pub models_delay: Duration,
    /// How long a "ready" status is answered from memory.
    pub ready_for: Duration,
    /// How often waiting first messages are looked at.
    pub first_prompt_every: Duration,
    /// How often the work a wake is for is looked at, and how long it has to be over (tests); `None`: wake.rs's.
    pub wake: Option<(Duration, Duration)>,
    /// The most turns nobody is watching start at once, memory taken as fine (tests); `None`: this machine's.
    pub slots: Option<usize>,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            stop_grace: Duration::from_secs(15),
            stall: Duration::from_secs(45 * 60),
            longest: Duration::from_millis(TURN_LONGEST_MS),
            watch_every: Duration::from_secs(60),
            settle: Duration::from_secs(3),
            edit_tools_wait: Duration::from_secs(5),
            busy_unit: Duration::from_secs(20),
            plan_after_start: Duration::from_secs(30),
            models_ttl: Duration::from_secs(24 * 3600),
            models_delay: Duration::from_secs(20),
            ready_for: Duration::from_secs(300),
            first_prompt_every: Duration::from_secs(5),
            wake: None,
            slots: None,
        }
    }
}

/// A message waiting for Claude: for a sign-in, or (`until`, ms) the plan's reset. Saved in this field order.
#[derive(Clone, Debug, Serialize)]
struct Pending {
    text: String,
    /// The person's message it answers: one sent since takes its place.
    user: String,
    model: Option<String>,
    effort: Option<String>,
    /// The turn had done work: it goes as a carry-on.
    continued: bool,
    retried: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    until: Option<u64>,
}

impl Pending {
    fn read(value: &Value) -> Option<Self> {
        Some(Self {
            text: value.get("text")?.as_str()?.to_owned(),
            user: value.get("user")?.as_str()?.to_owned(),
            model: value
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_owned),
            effort: value
                .get("effort")
                .and_then(Value::as_str)
                .map(str::to_owned),
            continued: value
                .get("continued")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            retried: value
                .get("retried")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            until: value.get("until").and_then(Value::as_u64),
        })
    }
}

/// Claude Code's models as last asked.
#[derive(Clone, Debug)]
pub struct Catalog {
    pub fetched_ms: u64,
    pub models: Vec<Value>,
}

/// A chat's running turn: Claude Code, OpenCode or Codex.
#[derive(Clone)]
enum Running {
    Claude(Arc<claude::Session>),
    OpenCode(Arc<opencode::Session>),
    Codex(Arc<codex::Session>),
}

impl Running {
    async fn interrupt(&self, time: Duration) -> Result<(), String> {
        match self {
            Self::Claude(session) => session.interrupt(time).await,
            Self::OpenCode(session) => session.interrupt(time).await,
            Self::Codex(session) => session.interrupt(time).await,
        }
    }

    fn close(&self) {
        match self {
            Self::Claude(session) => session.close(),
            Self::OpenCode(session) => session.close(),
            Self::Codex(session) => session.close(),
        }
    }

    fn is_claude(&self, session: &Arc<claude::Session>) -> bool {
        matches!(self, Self::Claude(one) if Arc::ptr_eq(one, session))
    }

    fn is_opencode(&self, session: &Arc<opencode::Session>) -> bool {
        matches!(self, Self::OpenCode(one) if Arc::ptr_eq(one, session))
    }

    fn is_codex(&self, session: &Arc<codex::Session>) -> bool {
        matches!(self, Self::Codex(one) if Arc::ptr_eq(one, session))
    }
}

#[derive(Default)]
struct State {
    chats: HashMap<String, Chat>,
    /// Immutable chat picture keys already confirmed in this app's cloud.
    shared_pictures: HashSet<String>,
    /// Messages waiting for Claude, by chat, in the order they were held.
    pending: Vec<(String, Pending)>,
    auth_retried: HashSet<String>,
    plan_holds: HashMap<String, u32>,
    /// Chats whose queued message is about to go (counted as running).
    queued: HashSet<String>,
    /// Chats waiting to try a turn again after a busy model.
    retrying: HashSet<String>,
    /// Chats whose turn is being stopped to send a queued message in its place: the stop isn't said.
    steering: HashSet<String>,
    /// Waiting for a chat's running turn to end.
    ending: HashMap<String, Vec<oneshot::Sender<()>>>,
    /// Each project's message the person was last told about, and how it went.
    noticed: HashMap<String, String>,
    /// What each project's agent asked at the end of its last turn, and when (`asks.json`).
    asks: BTreeMap<String, (String, u64)>,
    /// Chats that go when their turn ends (`new_chat`).
    reset_after: HashSet<String>,
    next_generation: u64,
    ready: Option<(Instant, Value)>,
    catalog: Option<Catalog>,
    /// Each chat's running agent process.
    queries: HashMap<String, Running>,
    /// The turn jobs this run listed (and so may cross off).
    noted: HashSet<String>,
    quitting: bool,
    watching: bool,
    paused: BTreeSet<String>,
    choice: ModelChoice,
    used: Used,
    /// Projects whose turn waits on renders now, with how many such waits are open (turn_status.ts).
    waits: HashMap<String, usize>,
    /// Slots taken for turns about to start (agent_slots.ts), by ticket.
    slots: HashMap<u64, String>,
    next_slot: u64,
    /// Why each waiting first message was last held ("" when it wasn't).
    first_held: HashMap<String, String>,
    first_sending: bool,
    /// The send ids being taken now, by chat (media_tools.ts `sending`).
    sending_ids: HashSet<String>,
}

/// The agents of a home (App's `agent`).
pub struct Agents {
    pub(crate) checks: Arc<crate::end_check::Checks>,
    home: PathBuf,
    dir: PathBuf,
    state: Mutex<State>,
    sending: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    timing: RwLock<Timing>,
    /// The `claude` to run, named outright (tests' stand-ins); else `EDIT_CLAUDE`, then where it's installed.
    claude: RwLock<Option<PathBuf>>,
    /// The binary last found, and when.
    found: Mutex<Option<(Instant, PathBuf)>>,
    /// The `opencode` to run, named outright (tests' stand-ins); else `EDIT_OPENCODE`, then where it's installed.
    opencode: RwLock<Option<PathBuf>>,
    /// The OpenCode binary last found, and when.
    found_opencode: Mutex<Option<(Instant, PathBuf)>>,
    /// The `codex` to run, named outright (tests' stand-ins); else `EDIT_CODEX`, then where it's installed.
    codex: RwLock<Option<PathBuf>>,
    /// The Codex binary last found, and when.
    found_codex: Mutex<Option<(Instant, PathBuf)>>,
    /// Optional providers' status as the agent panel reads it, cached briefly by provider.
    provider_status: Mutex<HashMap<&'static str, (Instant, Value)>>,
    pub limit: plan::Limit,
    pub support: support::Support,
    disk: disk::Writer,
    /// The files and projects the person named here (typed.rs).
    typed: typed::Typed,
    /// Long work the agents aren't staying up for (wake.rs).
    wakes: wake::Wakes,
}

static ENTRIES: AtomicU64 = AtomicU64::new(0);

/// A new entry's id: "<kind>-<ms>-<n>".
pub fn new_id(kind: &str) -> String {
    let n = ENTRIES.fetch_add(1, Ordering::Relaxed) + 1;
    format!("{kind}-{}-{n}", now_ms())
}

fn read_json(path: &Path) -> Option<Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
}

impl Agents {
    /// The agents of `home`, what they keep read back (blocking: small files, once at the start).
    pub fn open(home: &Path) -> Self {
        let dir = home.join("agent");
        let _ = std::fs::create_dir_all(dir.join("workspace"));
        let mut state = State {
            next_generation: 1,
            ..State::default()
        };
        if let Some(Value::Array(saved)) = read_json(&dir.join("claude-pending.json")) {
            for pair in saved {
                let (Some(chat), Some(pending)) = (
                    pair.get(0).and_then(Value::as_str),
                    pair.get(1).and_then(Pending::read),
                ) else {
                    continue;
                };
                state.pending.push((chat.to_owned(), pending));
            }
        }
        if let Some(value) = read_json(&dir.join("claude-models.json")) {
            if let (Some(fetched_ms), Some(models)) = (
                value.get("fetched_ms").and_then(Value::as_u64),
                value.get("models").and_then(Value::as_array),
            ) {
                state.catalog = Some(Catalog {
                    fetched_ms,
                    models: models.clone(),
                });
            }
        }
        // A project a person paused stays paused across a restart (#134).
        if let Some(Value::Array(saved)) = read_json(&home.join("paused.json")) {
            state.paused = saved
                .iter()
                .filter_map(Value::as_str)
                .filter(|one| !one.is_empty())
                .map(str::to_owned)
                .collect();
        }
        state.asks = read_json(&home.join("asks.json"))
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or_default();
        state.choice = read_json(&home.join("models.json"))
            .map(|value| ModelChoice::read(&value))
            .unwrap_or_default();
        state.used = std::fs::read_to_string(dir.join("turns-used.json"))
            .map(|text| Used::read(&text))
            .unwrap_or_default();
        Self {
            support: support::Support::open(home),
            typed: typed::Typed::open(&dir),
            wakes: wake::Wakes::open(&dir),
            home: home.to_path_buf(),
            dir,
            state: Mutex::new(state),
            checks: Default::default(),
            sending: Mutex::default(),
            timing: RwLock::new(Timing::default()),
            claude: RwLock::new(None),
            found: Mutex::new(None),
            opencode: RwLock::new(None),
            found_opencode: Mutex::new(None),
            codex: RwLock::new(None),
            found_codex: Mutex::new(None),
            provider_status: Mutex::new(HashMap::new()),
            limit: plan::Limit::default(),
            disk: disk::Writer::default(),
        }
    }

    /// Runs `binary` as Claude Code (tests' stand-in); `None`: the installed one.
    pub fn use_claude(&self, binary: Option<PathBuf>) {
        *self.claude.write() = binary;
        *self.found.lock() = None;
        let mut state = self.state.lock();
        state.ready = None;
        state.catalog = None;
    }

    /// Runs `binary` as OpenCode (tests' stand-in); `None`: the installed one.
    pub fn use_opencode(&self, binary: Option<PathBuf>) {
        *self.opencode.write() = binary;
        *self.found_opencode.lock() = None;
        self.provider_status.lock().remove("opencode");
    }

    /// Runs `binary` as Codex (tests' stand-in); `None`: the installed one.
    pub fn use_codex(&self, binary: Option<PathBuf>) {
        *self.codex.write() = binary;
        *self.found_codex.lock() = None;
        self.provider_status.lock().remove("codex");
    }

    /// The `opencode` to run: the one named for this server, else found.
    pub async fn binary_opencode(&self) -> Option<PathBuf> {
        if let Some((at, path)) = self.found_opencode.lock().clone() {
            if at.elapsed() < Duration::from_secs(300) {
                return Some(path);
            }
        }
        let given = self.opencode.read().clone();
        let found = tokio::task::spawn_blocking(move || opencode::find(given.as_deref()))
            .await
            .ok()
            .flatten();
        if let Some(path) = &found {
            *self.found_opencode.lock() = Some((Instant::now(), path.clone()));
        }
        found
    }

    /// The `codex` to run: the one named for this server, else found.
    pub async fn binary_codex(&self) -> Option<PathBuf> {
        if let Some((at, path)) = self.found_codex.lock().clone() {
            if at.elapsed() < Duration::from_secs(300) {
                return Some(path);
            }
        }
        let given = self.codex.read().clone();
        let found = tokio::task::spawn_blocking(move || codex::find(given.as_deref()))
            .await
            .ok()
            .flatten();
        if let Some(path) = &found {
            *self.found_codex.lock() = Some((Instant::now(), path.clone()));
        }
        found
    }

    pub fn timing(&self) -> Timing {
        *self.timing.read()
    }

    /// Tests: time moved.
    pub fn set_timing(&self, timing: Timing) {
        *self.timing.write() = timing;
    }

    /// `<home>/agent`.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The agent's own working folder (`<home>/agent/workspace`): model lists and one-off questions run there.
    pub fn workspace(&self) -> PathBuf {
        self.dir.join("workspace")
    }

    /// Waits until everything the agent handed to disk is written (blocking).
    pub fn flush(&self) {
        self.disk.flush();
    }

    /// Whether a project's chat has been loaded here (a cloud copy must not land over it).
    pub fn chat_loaded(&self, key: &str) -> bool {
        self.state.lock().chats.contains_key(key)
    }

    /// How many messages the person sent in chat `key` (Edit's own left out): a narration hold's turns.
    pub fn person_messages(&self, key: &str) -> usize {
        self.state.lock().chats.get(key).map_or(0, |chat| {
            chat.entries
                .iter()
                .filter(|one| {
                    one.kind == "user"
                        && one.by.as_deref() != Some("edit")
                        && !one.text.starts_with("(Edit, ")
                })
                .count()
        })
    }

    /// Whether chat `key`'s turn runs now (a chat not loaded runs none).
    pub fn running(&self, key: &str) -> bool {
        self.state
            .lock()
            .chats
            .get(key)
            .is_some_and(|chat| chat.running)
    }

    /// Chat `key` as `edit project` reads it, nothing loaded: whether its turn runs, when that turn's message was
    /// sent, and how many messages wait in its queue.
    pub fn chat_brief(&self, key: &str) -> (bool, Option<u64>, usize) {
        let state = self.state.lock();
        let Some(chat) = state.chats.get(key) else {
            return (false, None, 0);
        };
        let since = chat
            .running
            .then(|| chat.entries.iter().rev().find(|one| one.kind == "user"))
            .flatten()
            .map(|one| one.at);
        (chat.running, since, chat.queue.len())
    }

    /// Chat `key`'s entries as held here, nothing loaded (`None` when it isn't): whether its turn runs, and each entry
    /// as it's kept.
    pub fn held_entries(&self, key: &str) -> Option<(bool, Vec<Value>)> {
        let state = self.state.lock();
        let chat = state.chats.get(key)?;
        Some((
            chat.running,
            chat.entries
                .iter()
                .filter_map(|entry| serde_json::to_value(entry).ok())
                .collect(),
        ))
    }

    /// Active agent projects excluding those waiting on work, and paused projects.
    pub(crate) fn heavy_projects(&self) -> (Vec<String>, BTreeSet<String>) {
        let state = self.state.lock();
        let active = state
            .chats
            .iter()
            .filter(|(_, chat)| chat.running)
            .map(|(key, _)| project_of(key))
            .filter(|id| !state.waits.contains_key(*id))
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        (active.into_iter().collect(), state.paused.clone())
    }

    /// The projects whose agent turn runs now.
    pub fn running_projects(&self) -> Vec<String> {
        let state = self.state.lock();
        let set: BTreeSet<String> = state
            .chats
            .iter()
            .filter(|(_, chat)| chat.running)
            .map(|(key, _)| project_of(key).to_owned())
            .collect();
        set.into_iter().collect()
    }

    /// The chats whose turn runs now.
    pub fn running_chats(&self) -> Vec<String> {
        let state = self.state.lock();
        state
            .chats
            .iter()
            .filter(|(_, chat)| chat.running)
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// What `project`'s agent asked the person at the end of its last turn, and when, until its next one starts.
    pub fn asks(&self, project: &str) -> Option<(String, u64)> {
        self.state.lock().asks.get(project).cloned()
    }

    /// Every project whose agent asked something since `since`, latest first.
    pub fn all_asks(&self, since: u64) -> Vec<(String, String)> {
        let state = self.state.lock();
        let mut all: Vec<(&String, &(String, u64))> = state
            .asks
            .iter()
            .filter(|(_, (_, at))| *at >= since)
            .collect();
        all.sort_by_key(|(_, (_, at))| std::cmp::Reverse(*at));
        all.into_iter()
            .map(|(project, (asks, _))| (project.clone(), asks.clone()))
            .collect()
    }

    /// Whether any agent turn runs, or one is about to (a queued message, a retry, a turn a restart cut short and
    /// listed still): updates and restarts wait for them.
    pub fn has_running_turns(&self, jobs: &jobs::Jobs) -> bool {
        let noted = {
            let state = self.state.lock();
            if state.chats.values().any(|chat| chat.running)
                || !state.queued.is_empty()
                || !state.retrying.is_empty()
            {
                return true;
            }
            state.noted.clone()
        };
        let now = now_ms();
        jobs.list_kind("turn").iter().any(|job| {
            job.live()
                && !noted.contains(&job.key)
                && now.saturating_sub(job.updated_ms) <= jobs::TURN_RESUME_MS
        })
    }

    /// Whether a project's agent work is paused (#134).
    pub fn paused(&self, project: &str) -> bool {
        self.state.lock().paused.contains(project)
    }

    /// The person's choice in the model menu.
    pub fn choice(&self) -> ModelChoice {
        self.state.lock().choice.clone()
    }

    /// The model an edit's turn runs on when its chat names none.
    pub fn turn_model(&self, key: &str) -> String {
        self.state
            .lock()
            .choice
            .project_model(project_of(key))
            .id
            .to_owned()
    }

    /// What `chat`'s latest turn ran on, and its spend.
    pub fn turn_use(&self, chat: &str) -> Option<TurnUse> {
        self.state.lock().used.turn_of(chat).cloned()
    }

    /// Every chat's latest turn, the newest first.
    pub fn turns_used(&self) -> Vec<TurnUse> {
        self.state.lock().used.newest_first()
    }

    /// A running turn's state, read only (nothing loaded): running, its message's time, the agent's latest words.
    pub fn turn_now(&self, key: &str) -> Option<(u64, Option<String>)> {
        let state = self.state.lock();
        let chat = state.chats.get(key).filter(|chat| chat.running)?;
        let asked = chat.entries.iter().rposition(|one| one.kind == "user");
        let since = asked.and_then(|at| chat.entries.get(at)).map(|one| one.at);
        let said = chat
            .entries
            .iter()
            .skip(asked.map_or(0, |at| at + 1))
            .rev()
            .find(|one| one.kind == "assistant" && !one.text.trim().is_empty())
            .map(|one| one.text.clone());
        Some((since.unwrap_or(0), said))
    }

    fn save_pending(&self, state: &State) {
        let list: Vec<Value> = state
            .pending
            .iter()
            .map(|(chat, pending)| {
                json!([chat, serde_json::to_value(pending).unwrap_or(Value::Null)])
            })
            .collect();
        // `[[chat, {text, user, model, effort, continued, retried, until?}]]`, its fields in that order.
        let text = format!(
            "[{}]",
            state
                .pending
                .iter()
                .map(|(chat, pending)| format!(
                    "[{},{}]",
                    json!(chat),
                    serde_json::to_string(pending).unwrap_or_else(|_| "null".to_owned())
                ))
                .collect::<Vec<_>>()
                .join(",")
        );
        drop(list);
        self.disk.write(self.dir.join("claude-pending.json"), text);
    }

    fn save_paused(&self, state: &State) {
        let list: Vec<&String> = state.paused.iter().collect();
        self.disk.write(
            self.home.join("paused.json"),
            serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_owned()),
        );
    }

    /// What `project`'s agent asks now (`None`: nothing), kept across a restart.
    fn set_asks(&self, state: &mut State, project: &str, asks: Option<String>) {
        let changed = match asks {
            Some(asks) => state
                .asks
                .insert(project.to_owned(), (asks.clone(), now_ms()))
                .is_none_or(|(before, _)| before != asks),
            None => state.asks.remove(project).is_some(),
        };
        if changed {
            self.disk.write(
                self.home.join("asks.json"),
                serde_json::to_string(&state.asks).unwrap_or_else(|_| "{}".to_owned()),
            );
        }
    }

    fn save_used(&self, state: &State) {
        self.disk
            .write(self.dir.join("turns-used.json"), state.used.text());
    }

    /// Saves the person's model choice; every open chat shows who answers next.
    pub fn save_choice(&self, choice: ModelChoice) {
        let text = choice.file_text();
        self.state.lock().choice = choice;
        self.disk.write(self.home.join("models.json"), text);
    }
}

// ---------------------------------------------------------------------------------------------- the chats

/// A chat from disk: beside the project, or where Edit used to keep chats. One that can't be read is set aside and
/// a fresh one started (never written over).
fn load_chat(app: &App, key: &str) -> Chat {
    let path = app.store.chat_path(key);
    let old = app.agent.dir.join("chats").join(format!("{key}.json"));
    if !path.exists() && old.exists() {
        let _ = std::fs::rename(&old, &path);
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Chat::default();
    };
    match chat::read_chat(&text) {
        Ok(mut chat) => {
            // A turn saved mid-tool died with the Edit that ran it.
            for entry in &mut chat.entries {
                if entry.status.as_deref() == Some("running") {
                    entry.status = Some("stopped".to_owned());
                }
            }
            chat
        }
        Err(error) => {
            diag::warn("agent", &format!("agent chat {}: {error}", path.display()));
            let aside = path.with_extension(format!("unreadable-{}", now_ms()));
            let _ = std::fs::rename(&path, aside);
            Chat::default()
        }
    }
}

fn chat_mut<'a>(state: &'a mut State, app: &App, key: &str) -> &'a mut Chat {
    state
        .chats
        .entry(key.to_owned())
        .or_insert_with(|| load_chat(app, key))
}

/// A chat's latest turn, or the turn of one message, read for a wait (waits.rs `turn_now`).
#[derive(Clone, Debug, Default)]
pub struct TurnView {
    /// The turn read runs now.
    pub running: bool,
    /// The message asked for is still in the chat's queue, with this many before it.
    pub queued: Option<usize>,
    /// The message asked for is out of the queue and about to start its turn.
    pub starting: bool,
    /// The turn's entries: its message (the person's latest, or the one sent with the `send_id` asked for) and what
    /// came after it, up to the next message.
    pub entries: Vec<Entry>,
    /// With a `send_id`: whether its message is in the chat (or its queue) at all.
    pub found: bool,
}

// Dec 18: Home lost the workflow completion marker from earlier turns.
pub(crate) fn workflow_finished(app: &App, project: &str) -> bool {
    let mut state = app.agent.state.lock();
    let chat = chat_mut(&mut state, app, project);
    !chat.running
        && chat.entries.iter().any(|entry| {
            entry.kind == "tool"
                && matches!(
                    entry.tool.as_deref(),
                    Some("skill" | "Skill" | "read_skill" | "mcp__edit__read_skill")
                )
                && ["edit-workflow", "final-pass", "feedback"]
                    .iter()
                    .any(|skill| {
                        entry.text.contains(skill)
                            || entry
                                .detail
                                .as_deref()
                                .is_some_and(|detail| detail.contains(skill))
                    })
        })
}

/// Chat `key`'s latest turn, or (`send_id`, `edit do --wait`, #195) the turn of the message sent with that id: still
/// queued behind another turn, about to start, running, or ended. Loads the chat when it isn't (a blocking read: call
/// off the async workers).
pub fn turn_view(app: &App, key: &str, send_id: Option<&str>) -> TurnView {
    let mut state = app.agent.state.lock();
    let starting = state.queued.contains(key);
    let chat = chat_mut(&mut state, app, key);
    let user = |one: &Entry| one.kind == "user";
    let Some(send_id) = send_id else {
        let from = chat.entries.iter().rposition(user).unwrap_or(0);
        return TurnView {
            running: chat.running,
            entries: chat.entries.get(from..).unwrap_or_default().to_vec(),
            found: true,
            ..TurnView::default()
        };
    };
    if let Some(ahead) = chat
        .queue
        .iter()
        .position(|one| one.send_id.as_deref() == Some(send_id))
    {
        return TurnView {
            running: chat.running,
            queued: Some(ahead),
            found: true,
            ..TurnView::default()
        };
    }
    let Some(from) = chat
        .entries
        .iter()
        .rposition(|one| user(one) && one.send_id.as_deref() == Some(send_id))
    else {
        // Taken out of the queue, its user entry not in the chat yet: the gap before its turn starts.
        return TurnView {
            starting,
            found: starting,
            ..TurnView::default()
        };
    };
    let next = chat
        .entries
        .get(from + 1..)
        .unwrap_or_default()
        .iter()
        .position(|one| user(one) && !one.text.starts_with(wake::GOES_ON));
    let end = next.map_or(chat.entries.len(), |at| from + 1 + at);
    TurnView {
        // Its turn runs while it's the chat's latest message and the chat's turn runs.
        running: chat.running && next.is_none(),
        entries: chat.entries.get(from..end).unwrap_or_default().to_vec(),
        found: true,
        ..TurnView::default()
    }
}

/// Loads chat `key` off the async workers, when it isn't yet.
pub async fn ensure_loaded(app: &Arc<App>, key: &str) {
    if app.agent.chat_loaded(key) {
        return;
    }
    let (app2, key2) = (Arc::clone(app), key.to_owned());
    let loaded = tokio::task::spawn_blocking(move || load_chat(&app2, &key2))
        .await
        .unwrap_or_default();
    app.agent
        .state
        .lock()
        .chats
        .entry(key.to_owned())
        .or_insert(loaded);
}

fn emit(app: &App, events: Vec<Value>) {
    for event in events {
        app.store.events.emit_value(&event);
    }
}

/// Saves chat `key` (its file, then the cloud's copy shortly).
fn save(app: &Arc<App>, key: &str) {
    let text = {
        let mut state = app.agent.state.lock();
        chat_mut(&mut state, app, key).snapshot(now_ms())
    };
    app.agent.disk.write(app.store.chat_path(key), text);
    crate::chat_sync::push_soon(app, key);
}

/// An entry into chat `key`, shown everywhere.
fn upsert(app: &App, key: &str, entry: Entry) {
    let event = {
        let mut state = app.agent.state.lock();
        follow::upsert(chat_mut(&mut state, app, key), key, entry, now_ms())
    };
    emit(app, vec![event]);
}

/// The chat as the panel reads it: `{entries, running, model, effort, model_name, queue}`.
pub async fn chat_json(app: &Arc<App>, key: &str) -> Value {
    ensure_loaded(app, key).await;
    let fallback = app.agent.turn_model(key);
    let state = app.agent.state.lock();
    let Some(chat) = state.chats.get(key) else {
        return json!({});
    };
    json!({
        "entries": chat.entries.iter().map(chat::entry_json).collect::<Vec<_>>(),
        "running": chat.running,
        "model": chat.model,
        "effort": chat.effort,
        "model_name": models::name_of(chat.model.as_deref().unwrap_or(&fallback)),
        "queue": chat.queue_json(),
    })
}

/// One plain line of Edit's own at the end of a chat: the person's alone, never sent to the agent.
pub fn note(app: &Arc<App>, key: &str, text: &str) {
    upsert(
        app,
        key,
        Entry::new(new_id("note"), "note", text).with_status("done"),
    );
    save(app, key);
}

/// The agent's `new_chat`: this chat goes when the turn now running ends.
pub fn reset_after_turn(app: &App, key: &str) {
    app.agent.state.lock().reset_after.insert(key.to_owned());
}

/// The project's next turn is a new conversation (it moved to another channel's edit): its entries stay.
pub fn new_conversation(app: &Arc<App>, project: &str) -> Result<(), String> {
    for key in [project.to_owned(), format!("{project}{SUB}review")] {
        let known = app.agent.chat_loaded(&key) || app.store.chat_path(&key).exists();
        if !known {
            continue;
        }
        {
            let mut state = app.agent.state.lock();
            let chat = chat_mut(&mut state, app, &key);
            if chat.running {
                return Err("Its agent is working: move it once the turn is done.".to_owned());
            }
            chat.provider = None;
            chat.thread = None;
            chat.tools = None;
            chat.model = None;
            chat.effort = None;
        }
        save(app, &key);
    }
    Ok(())
}

/// A new chat: the turn running stopped, the chat and its file gone.
pub fn reset(app: &Arc<App>, key: &str) {
    app.agent.checks.cancel(project_of(key));
    let running = {
        let mut state = app.agent.state.lock();
        state.reset_after.remove(key);
        state.pending.retain(|(one, _)| one != key);
        app.agent.save_pending(&state);
        state.auth_retried.remove(key);
        let chat = chat_mut(&mut state, app, key);
        if chat.running {
            chat.halted = true;
        }
        chat.running
    };
    // A turn still running would go on editing with nothing on screen to show it.
    if running {
        abandon(app, key, "Stopped.");
    }
    app.agent
        .state
        .lock()
        .chats
        .insert(key.to_owned(), Chat::default());
    app.agent.disk.remove(app.store.chat_path(key));
    app.agent.typed.forget(&app.agent.disk, key);
    emit(app, vec![agent_event(key, "reset", json!({}))]);
}

/// The person changed the model menu: every open chat shows who answers next.
pub fn choice_changed(app: &App) {
    let keys: Vec<String> = app.agent.state.lock().chats.keys().cloned().collect();
    let events = keys
        .iter()
        .map(|key| agent_event(key, "model", json!({ "model_name": model_name(app, key) })))
        .collect();
    emit(app, events);
}

/// The model selected for the chat's next turn, by name.
pub fn model_name(app: &App, key: &str) -> String {
    let fallback = app.agent.turn_model(key);
    let model = app
        .agent
        .state
        .lock()
        .chats
        .get(key)
        .and_then(|chat| chat.model.clone())
        .unwrap_or(fallback);
    models::name_of(&model).to_owned()
}

// ---------------------------------------------------------------------------------------- Claude Code itself

/// The `claude` to run: the one named for this server, else found (blocking work off the async workers).
pub async fn binary(app: &App) -> Option<PathBuf> {
    if let Some((at, path)) = app.agent.found.lock().clone() {
        if at.elapsed() < Duration::from_secs(300) {
            return Some(path);
        }
    }
    let given = app.agent.claude.read().clone();
    let found = tokio::task::spawn_blocking(move || claude::find(given.as_deref()))
        .await
        .ok()
        .flatten();
    if let Some(path) = &found {
        *app.agent.found.lock() = Some((Instant::now(), path.clone()));
    }
    found
}

/// Whether Claude Code is installed and signed in, plus each optional CLI provider's readiness for the model menu.
pub async fn status(app: &Arc<App>) -> Value {
    let mut status = claude_status(app).await;
    let (opencode, codex) = tokio::join!(
        optional_provider_status(app, "opencode"),
        optional_provider_status(app, "codex"),
    );
    if let Some(fields) = status.as_object_mut() {
        fields.insert("opencode".into(), opencode);
        fields.insert("codex".into(), codex);
    }
    status
}

/// An optional provider's CLI status, cached briefly so polling `/api/agent` doesn't rerun its checks.
async fn optional_provider_status(app: &Arc<App>, provider: &'static str) -> Value {
    let ready_for = app.agent.timing().ready_for;
    if let Some((at, cached)) = app.agent.provider_status.lock().get(provider).cloned() {
        let age = at.elapsed();
        let fresh = if cached.get("ready").and_then(Value::as_bool) == Some(true) {
            age < ready_for
        } else {
            age < Duration::from_secs(10)
        };
        if fresh {
            return cached;
        }
    }
    let status = match provider {
        "opencode" => {
            let binary = app.agent.binary_opencode().await;
            tokio::task::spawn_blocking(move || opencode::check(binary))
                .await
                .unwrap_or_else(
                    |_| json!({ "provider": "opencode", "ready": false, "state": "missing" }),
                )
        }
        "codex" => {
            let binary = app.agent.binary_codex().await;
            tokio::task::spawn_blocking(move || codex::check(binary))
                .await
                .unwrap_or_else(
                    |_| json!({ "provider": "codex", "ready": false, "state": "missing" }),
                )
        }
        _ => json!({ "ready": false, "state": "missing" }),
    };
    app.agent
        .provider_status
        .lock()
        .insert(provider, (Instant::now(), status.clone()));
    status
}

/// Claude Code's own readiness: `{provider, ready, state, error?, support?}`.
async fn claude_status(app: &Arc<App>) -> Value {
    let support = app.agent.support.status();
    let phase = support
        .get("phase")
        .and_then(Value::as_str)
        .unwrap_or("idle");
    if ["updating", "checking", "signing_in", "needs_login", "error"].contains(&phase) {
        return json!({ "provider": "claude", "ready": false, "state": phase, "error": support.get("error"), "support": support });
    }
    let ready_for = app.agent.timing().ready_for;
    if let Some((at, cached)) = app.agent.state.lock().ready.clone() {
        if at.elapsed() < ready_for {
            return cached;
        }
    }
    let found = binary(app).await;
    let status = tokio::task::spawn_blocking(move || claude::check(found))
        .await
        .unwrap_or_else(|_| json!({ "provider": "claude", "ready": false, "state": "missing" }));
    if status.get("ready").and_then(Value::as_bool) == Some(true) {
        app.agent.state.lock().ready = Some((Instant::now(), status.clone()));
    } else if status.get("state").and_then(Value::as_str) == Some("logged_out") {
        // Signed out since setup last passed: setup says so, so the panel offers Sign in.
        app.agent.support.authentication_failed(app);
        let setup = app.agent.support.status();
        if setup.get("phase").and_then(Value::as_str) == Some("needs_login") {
            return json!({ "provider": "claude", "ready": false, "state": "needs_login", "error": setup.get("error"), "support": setup });
        }
    }
    status
}

/// Claude Code's setup: its status, or an action started (`cancel` drops the messages waiting for it too).
pub fn setup(app: &Arc<App>, action: Option<&str>) -> Value {
    match action {
        Some("cancel") => {
            {
                let mut state = app.agent.state.lock();
                state.pending.clear();
                app.agent.save_pending(&state);
            }
            app.agent.support.cancel(app)
        }
        Some(action) => app.agent.support.start(app, action),
        None => app.agent.support.status(),
    }
}

/// Claude Code's models, cached a day (refreshed in the background once it's older, or now with `refresh`).
async fn claude_models(app: &Arc<App>, refresh: bool) -> Result<Catalog, String> {
    let cached = app.agent.state.lock().catalog.clone();
    let ttl = app.agent.timing().models_ttl;
    if let Some(cached) = cached.filter(|cached| !refresh && !cached.models.is_empty()) {
        if now_ms().saturating_sub(cached.fetched_ms)
            > u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX)
        {
            let app = Arc::clone(app);
            tokio::spawn(async move {
                if let Err(error) = fetch_models(&app).await {
                    diag::warn(
                        "agent",
                        &format!("refreshing Claude Code's models: {error}"),
                    );
                }
            });
        }
        return Ok(cached);
    }
    fetch_models(app).await
}

async fn fetch_models(app: &Arc<App>) -> Result<Catalog, String> {
    let found = binary(app)
        .await
        .ok_or_else(|| "Claude Code isn't installed".to_owned())?;
    let workspace = app.agent.workspace();
    let models = claude::list_models(&found, &workspace, claude::MODELS_TIME).await?;
    let catalog = Catalog {
        fetched_ms: now_ms(),
        models,
    };
    app.agent.state.lock().catalog = Some(catalog.clone());
    let text = serde_json::to_string_pretty(
        &json!({ "fetched_ms": catalog.fetched_ms, "models": catalog.models }),
    )
    .unwrap_or_default();
    app.agent
        .disk
        .write(app.agent.dir.join("claude-models.json"), text);
    Ok(catalog)
}

/// The models route: the menu's rows, Edit's default for an edit's turn, what each chat's latest turn ran on.
pub async fn models(app: &Arc<App>, refresh: bool) -> Result<Value, String> {
    let found = claude_models(app, refresh).await?;
    let choice = app.agent.choice();
    let model = choice.project_model("").id;
    let mut rows = models::rows(&found.models);
    rows.extend(models::unlisted_rows(&found.models));
    let (opencode, codex) = tokio::join!(
        optional_provider_status(app, "opencode"),
        optional_provider_status(app, "codex"),
    );
    if opencode.get("ready").and_then(Value::as_bool) == Some(true) {
        rows.extend(models::opencode_rows());
    }
    if codex.get("ready").and_then(Value::as_bool) == Some(true) {
        rows.extend(models::codex_rows());
    }
    Ok(json!({
        "models": claude::catalog(&found.models),
        "rows": rows,
        "default": { "model": model, "name": models::name_of(model), "effort": choice.edit_effort },
        "used": app.agent.turns_used().iter().map(models::use_json).collect::<Vec<_>>(),
        "fetched_ms": found.fetched_ms,
        "provider": "claude",
    }))
}

/// Why a turn can't run on `model` at `effort`, said with the names it takes; `None` when it can.
pub async fn check_turn(
    app: &Arc<App>,
    model: Option<&str>,
    effort: Option<&str>,
    project: &str,
) -> Option<String> {
    if model.is_none() && effort.is_none() {
        return None;
    }
    let kept = app
        .agent
        .state
        .lock()
        .catalog
        .as_ref()
        .is_some_and(|catalog| !catalog.models.is_empty());
    let models = if kept {
        claude_models(app, false)
            .await
            .map(|catalog| catalog.models)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    models::check_turn(&models, model, effort, &app.agent.turn_model(project))
}

/// At the start: the model list asked again in the background once it's a day old. A home that never listed them
/// (a new install, a test's) asks when the model menu first does, so Claude Code isn't started unasked.
fn freshen_models(app: &Arc<App>) {
    let timing = app.agent.timing();
    let stale = app
        .agent
        .state
        .lock()
        .catalog
        .as_ref()
        .is_some_and(|catalog| {
            catalog.models.is_empty()
                || now_ms().saturating_sub(catalog.fetched_ms)
                    > u64::try_from(timing.models_ttl.as_millis()).unwrap_or(u64::MAX)
        });
    if !stale {
        return;
    }
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        tokio::time::sleep(timing.models_delay).await;
        let Some(app) = weak.upgrade() else { return };
        match fetch_models(&app).await {
            Ok(found) => diag::info(
                "agent",
                &format!("Claude Code's models: {}", models::names(&found.models)),
            ),
            Err(error) => diag::warn(
                "agent",
                &format!("refreshing Claude Code's models: {error}"),
            ),
        }
    });
}

// ------------------------------------------------------------------------------------------- holds for Claude

fn sign_in_line(retried: bool) -> &'static str {
    if retried {
        "Claude still rejected its sign-in. Your message is saved: sign in to Claude again (Sign in, on the line about Claude) and it goes on by itself."
    } else {
        "Claude needs to sign in again. Your message is saved and will continue after sign-in."
    }
}

fn auth_failure(entry: &Entry) -> bool {
    entry.kind == "error"
        && (claude::sign_in_problem(&entry.text)
            || entry.text == claude::SIGN_IN_AGAIN
            || entry.text.starts_with("Claude needs to sign in again")
            || entry.text.starts_with("Claude still rejected its sign-in"))
}

/// The turn's message waits for a sign-in; the first time Edit opens Claude's sign-in itself.
fn wait_for_login(app: &Arc<App>, key: &str, generation: u64, text: &str, continued: bool) -> bool {
    let retried = {
        let mut state = app.agent.state.lock();
        let quitting = state.quitting;
        let retried = state.auth_retried.contains(key);
        let chat = chat_mut(&mut state, app, key);
        if chat.generation != generation || chat.halted || quitting {
            return false;
        }
        let Some(user) = chat.last_user().map(|one| one.id.clone()) else {
            return false;
        };
        let pending = Pending {
            text: text.to_owned(),
            user,
            model: chat.model.clone(),
            effort: chat.effort.clone(),
            continued,
            retried,
            until: None,
        };
        state.pending.retain(|(one, _)| one != key);
        state.pending.push((key.to_owned(), pending));
        app.agent.save_pending(&state);
        retried
    };
    finish(app, key, Some(sign_in_line(retried)), None);
    app.agent.support.authentication_failed(app);
    // One automatic recovery per request; a second failure is the person's.
    if !retried {
        app.agent.support.start(app, "login");
    }
    true
}

/// Claude's sign-in is back: each message waiting for it goes.
pub async fn resume_after_login(app: &Arc<App>) {
    let waiting: Vec<(String, Pending)> = {
        let mut state = app.agent.state.lock();
        state.ready = None;
        state.catalog = None;
        state.pending.clone()
    };
    for (key, pending) in waiting {
        if app.agent.state.lock().quitting {
            return;
        }
        // One held for the plan goes at its reset, not at a sign-in.
        if pending.until.is_some() {
            continue;
        }
        resume_pending(app, &key, pending, false).await;
    }
}

/// The plan is used up: the person's message is held and goes by itself at the reset. False when it can't wait.
async fn hold_for_plan(
    app: &Arc<App>,
    key: &str,
    generation: u64,
    text: &str,
    continued: bool,
    said: Option<&str>,
) -> bool {
    if let Some(said) = said {
        let offset = plan::offset_for(said).await;
        if app.agent.limit.note(said, now_ms(), offset) {
            let home = app.store.home().to_path_buf();
            let _ = tokio::task::spawn_blocking(move || plan::limit_hit(&home, now_ms())).await;
        }
    }
    let now = now_ms();
    let Some(until) = app.agent.limit.until(now) else {
        return false;
    };
    {
        let mut state = app.agent.state.lock();
        let quitting = state.quitting;
        let holds = state.plan_holds.get(key).copied().unwrap_or(0) + 1;
        let chat = chat_mut(&mut state, app, key);
        if chat.generation != generation || chat.halted || quitting {
            return false;
        }
        let Some(user) = chat.last_user().map(|one| one.id.clone()) else {
            return false;
        };
        if until.saturating_sub(now) > plan::MAX_WAIT_MS || holds > MAX_PLAN_HOLDS {
            return false;
        }
        let pending = Pending {
            text: text.to_owned(),
            user,
            model: chat.model.clone(),
            effort: chat.effort.clone(),
            continued,
            retried: false,
            until: Some(until),
        };
        state.plan_holds.insert(key.to_owned(), holds);
        state.pending.retain(|(one, _)| one != key);
        state.pending.push((key.to_owned(), pending));
        app.agent.save_pending(&state);
    }
    let said = format!(
        "{PLAN_HELD} {}. Your message goes then.",
        plan::when(until, now_ms())
    );
    finish(app, key, Some(&said), None);
    plan_later(
        app,
        key,
        until,
        Duration::from_millis(until.saturating_sub(now_ms())),
    );
    true
}

/// Why a turn ended when the plan is used up and the message can't be held.
fn plan_used_up(app: &App) -> String {
    match app.agent.limit.until(now_ms()) {
        None => "Your Claude plan is used up. Send your message again once it's back.".to_owned(),
        Some(until) => format!(
            "{PLAN_HELD} {}. Send your message again then.",
            plan::when(until, now_ms())
        ),
    }
}

/// The message held for the plan's reset `until` goes in `wait` (unless it was cancelled or held again).
fn plan_later(app: &Arc<App>, key: &str, until: u64, wait: Duration) {
    let (weak, key) = (Arc::downgrade(app), key.to_owned());
    tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        let Some(app) = weak.upgrade() else { return };
        let (pending, running) = {
            let mut state = app.agent.state.lock();
            if state.quitting {
                return;
            }
            let pending = state
                .pending
                .iter()
                .find(|(one, _)| *one == key)
                .map(|(_, pending)| pending.clone());
            let running = chat_mut(&mut state, &app, &key).running;
            (pending, running)
        };
        let Some(pending) = pending.filter(|pending| pending.until == Some(until)) else {
            return;
        };
        // Another Claude call heard of a later reset meanwhile, or a turn is running: a little later.
        if let Some(later) = app.agent.limit.until(now_ms()) {
            return plan_later(
                &app,
                &key,
                until,
                Duration::from_millis(later.saturating_sub(now_ms())),
            );
        }
        if running {
            return plan_later(&app, &key, until, Duration::from_secs(60));
        }
        resume_pending(&app, &key, pending, true).await;
    });
}

/// A message that waited for Claude (a sign-in, the plan's reset) goes now, once, unless the person moved on.
async fn resume_pending(app: &Arc<App>, key: &str, pending: Pending, plan: bool) {
    {
        let mut state = app.agent.state.lock();
        if state.quitting || chat_mut(&mut state, app, key).running {
            return;
        }
        state.pending.retain(|(one, _)| one != key);
        app.agent.save_pending(&state);
        let chat = chat_mut(&mut state, app, key);
        if chat.halted || chat.last_user().map(|one| one.id.as_str()) != Some(pending.user.as_str())
        {
            return;
        }
    }
    if app.store.get(project_of(key)).is_none() {
        return;
    }
    let outcome: Result<(), String> = async {
        // A cloud lock may have moved while the browser was open (or the plan was out).
        may_write(app, project_of(key)).await?;
        let (generation, updates) = {
            let mut state = app.agent.state.lock();
            if !plan {
                state.auth_retried.insert(key.to_owned());
            }
            let chat = chat_mut(&mut state, app, key);
            if chat.halted || chat.running || chat.last_user().map(|one| one.id.as_str()) != Some(pending.user.as_str()) {
                return Ok(());
            }
            let at = chat
                .entries
                .iter()
                .position(|one| one.id == pending.user)
                .unwrap_or(0);
            let updates: Vec<Entry> = chat
                .entries
                .iter()
                .skip(at + 1)
                .filter(|one| one.status.as_deref() != Some("done") && one.kind == "error")
                .filter_map(|one| {
                    let text = if !plan && auth_failure(one) {
                        "Claude sign-in restored. Continuing your message."
                    } else if plan && one.text.starts_with(PLAN_HELD) {
                        "Your Claude plan is back. Your message went."
                    } else {
                        return None;
                    };
                    let mut done = one.clone();
                    done.status = Some("done".to_owned());
                    done.detail = Some(one.detail.clone().unwrap_or_else(|| one.text.clone()));
                    done.text = text.to_owned();
                    Some(done)
                })
                .collect();
            chat.model.clone_from(&pending.model);
            chat.effort.clone_from(&pending.effort);
            (chat.generation, updates)
        };
        for entry in updates {
            upsert(app, key, entry);
        }
        save(app, key);
        let renewed = if plan {
            "The Claude plan, used up, is back"
        } else {
            "Claude's sign-in was renewed"
        };
        let prompt = if pending.continued {
            format!("(Edit, automatically) {renewed} after this turn stopped. Continue the user's request below. Read get_edit_context first and check what is already done before making changes; do not repeat completed work.\n\n{}", pending.text)
        } else {
            pending.text.clone()
        };
        send_turn(
            app,
            key,
            Turn {
                text: prompt,
                model: pending.model.clone(),
                effort: pending.effort.clone(),
                generation: Some(generation),
                replay: true,
                ..Turn::default()
            },
        )
        .await
        .map(|_| ())
    }
    .await;
    if let Err(said) = outcome {
        let text = if plan {
            format!("Your Claude plan is back, but your message couldn't go: {said}")
        } else {
            format!("Claude is signed in, but the message could not continue: {said}")
        };
        upsert(app, key, Entry::new(new_id("error"), "error", text));
        save(app, key);
    }
}

/// Whether this machine may change the project now (a cloud project's lock), asked off the async workers.
pub async fn may_write(app: &Arc<App>, project: &str) -> Result<(), String> {
    let (projects, id) = (Arc::clone(&app.cloud_projects), project.to_owned());
    tokio::task::spawn_blocking(move || projects.may_write_blocking(&id, false, false))
        .await
        .map_err(|error| format!("checking the project's lock crashed: {error}"))?
}

// ------------------------------------------------------------------------------------------- sending a turn

/// One turn to send.
#[derive(Clone, Debug, Default)]
pub struct Turn {
    pub text: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Edit's own next step of a turn (a retry, a resume): only while that turn's generation is the chat's.
    pub generation: Option<u64>,
    /// Its user entry is already in the chat.
    pub replay: bool,
    /// What the agent reads after the message but the chat doesn't show.
    pub context: String,
    pub attached: Vec<Attached>,
    /// The person's message to the chat: queued (at the end, or first for one taken out of the queue) while a turn
    /// runs or the project is paused.
    pub queue: Option<(bool, Queued)>,
}

/// Sends a message, starting or resuming the chat's conversation.
pub async fn send(
    app: &Arc<App>,
    key: &str,
    text: &str,
    model: Option<String>,
    effort: Option<String>,
    context: &str,
    attached: Vec<Attached>,
) -> Result<(), String> {
    send_turn(
        app,
        key,
        Turn {
            text: text.to_owned(),
            model,
            effort,
            context: context.to_owned(),
            attached,
            ..Turn::default()
        },
    )
    .await
    .map(|_| ())
}

/// The person's message from the chat: sent now, or queued (and returned) while a turn runs. `here`: they sent it on
/// this computer, so the files it names are theirs to open (typed.rs).
#[allow(clippy::too_many_arguments)]
pub async fn message(
    app: &Arc<App>,
    key: &str,
    text: &str,
    model: Option<String>,
    effort: Option<String>,
    context: &str,
    attached: Vec<Attached>,
    playhead: Option<f64>,
    send_id: Option<String>,
    here: bool,
) -> Result<Option<Queued>, String> {
    let item = Queued {
        id: new_id("queued"),
        text: text.to_owned(),
        at: now_ms(),
        playhead,
        attachments: (!attached.is_empty()).then(|| attached.clone()),
        model: model.clone(),
        effort: effort.clone(),
        send_id,
    };
    if here && key == project_of(key) {
        typed::note(app, key, &item).await;
    }
    send_turn(
        app,
        key,
        Turn {
            text: text.to_owned(),
            model,
            effort,
            context: context.to_owned(),
            attached,
            queue: Some((false, item)),
            ..Turn::default()
        },
    )
    .await
}

/// Whether this send is the person's message to a chat whose turn is running (or whose project is paused).
fn queueing(state: &mut State, app: &App, key: &str, turn: &Turn) -> bool {
    turn.queue.is_some()
        && turn.generation.is_none()
        && !turn.replay
        && (chat_mut(state, app, key).running || state.paused.contains(project_of(key)))
}

/// Into the chat's queue, saved and shown everywhere.
fn enqueue(app: &Arc<App>, key: &str, front: bool, item: Queued) -> Queued {
    {
        let mut state = app.agent.state.lock();
        let chat = chat_mut(&mut state, app, key);
        if front {
            chat.queue.insert(0, item.clone());
        } else {
            chat.queue.push(item.clone());
        }
    }
    save(app, key);
    emit_queue(app, key);
    item
}

fn emit_queue(app: &App, key: &str) {
    let queue = {
        let mut state = app.agent.state.lock();
        chat_mut(&mut state, app, key).queue_json()
    };
    emit(
        app,
        vec![agent_event(key, "queue", json!({ "queue": queue }))],
    );
}

fn chat_lock(app: &App, key: &str) -> Arc<tokio::sync::Mutex<()>> {
    Arc::clone(
        app.agent
            .sending
            .lock()
            .entry(key.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
    )
}

/// Sends a turn (agent.ts `sendTurn`): queued while one runs, else started and followed in the background.
pub async fn send_turn(app: &Arc<App>, key: &str, turn: Turn) -> Result<Option<Queued>, String> {
    if app.store.get(project_of(key)).is_none() {
        return Err("no such project".to_owned());
    }
    ensure_loaded(app, key).await;
    {
        let mut state = app.agent.state.lock();
        if queueing(&mut state, app, key, &turn) {
            drop(state);
            if let Some((front, item)) = turn.queue {
                return Ok(Some(enqueue(app, key, front, item)));
            }
        }
    }
    // A very short turn can end before its start is handled: one start of a chat at a time.
    let guard = chat_lock(app, key).lock_owned().await;
    let current = {
        let mut state = app.agent.state.lock();
        let next = state.next_generation;
        let chat = chat_mut(&mut state, app, key);
        if turn
            .generation
            .is_some_and(|generation| chat.generation != generation || chat.halted)
        {
            return Ok(None);
        }
        if chat.running {
            if queueing(&mut state, app, key, &turn) {
                drop(state);
                drop(guard);
                if let Some((front, item)) = turn.queue {
                    return Ok(Some(enqueue(app, key, front, item)));
                }
            }
            return Err("the agent is still working; stop it or wait".to_owned());
        }
        // Nothing starts on a paused project but its resume (which unpauses it first): what Edit sends by itself (the
        // case's research once footage is in) waits in the queue with the person's own messages (#246).
        if state.paused.contains(project_of(key)) {
            drop(state);
            drop(guard);
            if turn.generation.is_some() || turn.replay {
                return Ok(None);
            }
            let (front, item) = turn.queue.unwrap_or_else(|| {
                let item = Queued {
                    id: new_id("queued"),
                    text: turn.text.clone(),
                    at: now_ms(),
                    playhead: None,
                    attachments: (!turn.attached.is_empty()).then(|| turn.attached.clone()),
                    model: turn.model.clone(),
                    effort: turn.effort.clone(),
                    send_id: None,
                };
                (false, item)
            });
            return Ok(Some(enqueue(app, key, front, item)));
        }
        if turn.generation.is_none() {
            state.pending.retain(|(one, _)| one != key);
            app.agent.save_pending(&state);
            state.auth_retried.remove(key);
            state.plan_holds.remove(key);
            state.next_generation = next + 1;
            let chat = chat_mut(&mut state, app, key);
            chat.generation = next;
            chat.halted = false;
            chat.retries = 0;
            // Edit picks the model: a caller naming one gets it, and Edit's own retries stay on it.
            chat.model.clone_from(&turn.model);
            chat.effort.clone_from(&turn.effort);
        }
        let chat = chat_mut(&mut state, app, key);
        chat.running = true;
        chat.started = Some(Instant::now());
        chat.heard = Instant::now();
        chat.dropped = false;
        let current = chat.generation;
        if key == project_of(key) {
            app.agent.set_asks(&mut state, key, None);
        }
        current
    };
    if turn.generation.is_none() && !turn.replay && !turn.text.starts_with("(Edit, ") {
        // Only the person's own message ends what their cancel said (#134).
        app.jobs.clear_person_cancels(project_of(key));
        wake::cancel(app, key);
    }
    note_running(app);
    watch(app);
    let model_shown = model_name(app, key);
    if key == project_of(key) && turn.generation.is_none() && !turn.replay {
        app.mcp.review_guard.start(key, &turn.text);
    }
    // A retry after a restart may only carry the instruction to continue.
    if turn.replay || turn.text.starts_with("(Edit,") || key != project_of(key) {
        let mut state = app.agent.state.lock();
        let project = project_of(key);
        app.mcp
            .review_guard
            .restore(project, &chat_mut(&mut state, app, project).entries);
    }
    // A saved replay may have the invisible context appended to its text.
    if turn.context.contains(crate::feedback::UNTRUSTED_OPEN)
        || turn.text.contains(crate::feedback::UNTRUSTED_OPEN)
    {
        app.mcp.review_guard.restrict(project_of(key));
    }
    crate::turn_end::started(app, project_of(key));
    emit(
        app,
        vec![
            agent_event(key, "status", json!({ "running": true })),
            agent_event(key, "model", json!({ "model_name": model_shown })),
        ],
    );
    let text = turn.text.clone();
    let send_id = turn
        .queue
        .as_ref()
        .and_then(|(_, item)| item.send_id.clone());
    match claude_turn(app, key, &turn, current, guard, send_id).await {
        Ok(()) => Ok(None),
        Err(said) => {
            if claude::sign_in_problem(&said) && wait_for_login(app, key, current, &text, false) {
                return Ok(None);
            }
            let still = {
                let mut state = app.agent.state.lock();
                let chat = chat_mut(&mut state, app, key);
                chat.generation == current && chat.running
            };
            if still {
                finish(app, key, Some(&said), None);
            }
            Err(said)
        }
    }
}

/// Whether the chat's turn `generation` is still the one running, not stopped or ended by Edit.
fn still_on(app: &App, key: &str, generation: u64) -> bool {
    let mut state = app.agent.state.lock();
    let chat = chat_mut(&mut state, app, key);
    chat.generation == generation && chat.running && !chat.halted && !chat.dropped
}

/// The project's effects folder, made and watched, by the name the disk gives it, with no link left leading out of it.
async fn workshop(app: &Arc<App>, project: &str) -> PathBuf {
    let dir = crate::effects::root(&app.store, project);
    let made = dir.clone();
    let real = tokio::task::spawn_blocking(move || {
        let _ = std::fs::create_dir_all(&made);
        match std::fs::canonicalize(&made) {
            Ok(real) => {
                crate::effects::drop_links_out(&real);
                real
            }
            Err(_) => made,
        }
    })
    .await
    .unwrap_or(dir);
    crate::effects::watch::watch(app, project);
    real
}

/// A turn on Claude Code (agent.ts `claudeTurn`): the chat's session resumed, Edit's MCP server its only tools.
async fn claude_turn(
    app: &Arc<App>,
    key: &str,
    turn: &Turn,
    generation: u64,
    guard: tokio::sync::OwnedMutexGuard<()>,
    send_id: Option<String>,
) -> Result<(), String> {
    let project = project_of(key).to_owned();
    let live = app
        .store
        .get(&project)
        .ok_or_else(|| "no such project".to_owned())?;
    // The attached pictures as pictures, the rest named.
    let given = pictures::attached(app, &live.project, &turn.attached).await;
    let shown: Vec<String> = given.iter().map(|one| one.media.clone()).collect();
    let about = chat::attached_text(&turn.attached, &shown);
    let context = format!("{}{about}", turn.context);
    if !turn.replay {
        let mut entry = Entry::new(new_id("user"), "user", turn.text.clone());
        if !turn.attached.is_empty() {
            entry.attachments = Some(turn.attached.clone());
        }
        entry.send_id = send_id;
        if turn.text.starts_with(EDIT_EVENT) {
            entry.by = Some("edit".to_owned());
        }
        if let Some((_, item)) = &turn.queue {
            app.agent
                .typed
                .landed(&app.agent.disk, key, &item.id, &entry.id);
        }
        upsert(app, key, entry);
    }
    save(app, key);
    let fallback = app.agent.turn_model(key);
    let model = {
        let mut state = app.agent.state.lock();
        let chat = chat_mut(&mut state, app, key);
        if turn.model.is_some() {
            chat.model.clone_from(&turn.model);
        }
        chat.model.clone().unwrap_or_else(|| fallback.clone())
    };
    if opencode::is_model(&model) {
        drop(guard);
        return opencode_turn(app, key, turn, generation, model, given, context).await;
    }
    if codex::is_model(&model) {
        drop(guard);
        return codex_turn(app, key, turn, generation, model, given, context).await;
    }
    {
        let mut state = app.agent.state.lock();
        let chat = chat_mut(&mut state, app, key);
        if chat.provider.as_deref() != Some("claude") {
            chat.thread = None;
            chat.model.clone_from(&turn.model);
            chat.effort.clone_from(&turn.effort);
            chat.provider = Some("claude".to_owned());
        }
    }
    save(app, key);
    // Claude Code's setup finishes before a new run starts; the chat's slot isn't held through it.
    if app.agent.support.busy() {
        drop(guard);
        app.agent.support.settled().await;
    } else {
        drop(guard);
    }
    if !still_on(app, key, generation) {
        return Err("Stopped.".to_owned());
    }
    if app.agent.support.phase() == "needs_login" {
        return Err("Claude authentication_error: sign-in required".to_owned());
    }
    // The plan is known to be used up for this turn's model: the message waits for the reset, not asked into it.
    if app.agent.limit.until_for(&model, now_ms()).is_some() {
        if hold_for_plan(
            app,
            key,
            generation,
            &format!("{}{context}", turn.text),
            false,
            None,
        )
        .await
        {
            return Ok(());
        }
        return Err(plan_used_up(app));
    }
    let found = binary(app)
        .await
        .ok_or_else(|| "Claude Code isn't installed. Choose Set up Claude.".to_owned())?;
    let code = workshop(app, &project).await;
    let choice = app.agent.choice();
    let (model, effort, thread, old_tools, entries) = {
        let mut state = app.agent.state.lock();
        let chat = chat_mut(&mut state, app, key);
        if turn.model.is_some() {
            chat.model.clone_from(&turn.model);
        }
        if turn.effort.is_some() {
            chat.effort.clone_from(&turn.effort);
        }
        (
            chat.model.clone().unwrap_or(fallback),
            chat.effort.clone().unwrap_or(choice.edit_effort.clone()),
            chat.thread.clone(),
            chat.tools.clone(),
            chat.entries.clone(),
        )
    };
    let mut options = claude::base(&found, &code);
    options.model = Some(model.clone());
    // Only the project's file tools, ToolSearch (for deferred edit tools) and Edit's MCP tools.
    let mut tools: Vec<String> = FILE_TOOLS.iter().map(|one| (*one).to_owned()).collect();
    tools.push("ToolSearch".to_owned());
    options.tools = Some(tools);
    let dir = code.to_string_lossy().into_owned();
    options.allowed_tools = vec![
        "mcp__edit".to_owned(),
        "ToolSearch".to_owned(),
        format!("Read(/{dir}/**)"),
        format!("Edit(/{dir}/**)"),
        format!("Write(/{dir}/**)"),
    ];
    options.permission_mode = Some("dontAsk".to_owned());
    // `by=edit`: its calls are Edit's own agent's, told apart from an outside client's.
    let mut server = json!({
        "type": "http",
        "url": format!("http://127.0.0.1:{}/mcp?project={project}&by=edit", app.port()),
        "alwaysLoad": true,
    });
    if let (Some(token), Some(fields)) = (app.api_token.as_deref(), server.as_object_mut()) {
        fields.insert("headers".into(), json!({ "X-Edit-Token": token }));
    }
    options.mcp_servers.insert("edit".to_owned(), server);
    // The channel's lessons and add-ons as they are now (each read at most once a while, and never waited on long).
    tokio::join!(crate::skills::refresh(app), crate::channels::refresh(app));
    let instructions = instructions::agent_instructions(app, &live.project);
    if sections::OFFERED {
        sections::offer(&mut options, &instructions);
    } else {
        options.system_prompt = Some(instructions);
    }
    options.include_partial_messages = true;
    // Compact at Claude Code's 400k window, and non-core MCP schemas deferred behind ToolSearch.
    options.set_env(
        "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
        claude::EDIT_COMPACT_WINDOW.to_string(),
    );
    options.set_env("ENABLE_TOOL_SEARCH", "true");
    if claude::EFFORTS.contains(&effort.as_str()) {
        options.effort = Some(effort.clone());
    }
    {
        let mut state = app.agent.state.lock();
        state.used.note_turn(
            TurnUse {
                chat: key.to_owned(),
                project: project.clone(),
                model: model.clone(),
                effort: options.effort.clone(),
                spent_usd: None,
                started: now_ms(),
                ended: None,
            },
            generation,
        );
        app.agent.save_used(&state);
    }
    options.resume.clone_from(&thread);
    // A resumed session keeps the tool schemas it read: tell it once what this build changed.
    let tools_now = ToolSchema::current();
    let updated = match (&thread, &old_tools) {
        (Some(_), Some(before)) => before.changes(&tools_now),
        _ => String::new(),
    };
    {
        let mut state = app.agent.state.lock();
        let chat = chat_mut(&mut state, app, key);
        chat.tools = Some(tools_now);
    }
    if !still_on(app, key, generation) {
        return Err("Stopped.".to_owned());
    }
    {
        let mut state = app.agent.state.lock();
        chat_mut(&mut state, app, key).provider = Some("claude".to_owned());
    }
    save(app, key);
    crate::turn_end::started(app, project_of(key));
    emit(
        app,
        vec![agent_event(key, "status", json!({ "running": true }))],
    );
    if !updated.is_empty() {
        diag::info(
            "agent",
            &format!("{key}: told the resumed session what changed in the tools"),
        );
    }
    let mut prompt = if updated.is_empty() {
        format!("{}{context}", turn.text)
    } else {
        format!("{updated}\n\n{}{context}", turn.text)
    };
    // A chat whose Claude thread didn't come over: don't start blind.
    if thread.is_none() {
        let brief =
            chat::handoff_brief(app.store.get(&project).map(|live| live.project).as_deref());
        let own = entries.iter().rposition(|one| one.kind == "user");
        let before = own.unwrap_or(entries.len().saturating_sub(1));
        let prior = entries
            .iter()
            .take(before)
            .any(|one| matches!(one.kind.as_str(), "user" | "assistant" | "tool"));
        if prior {
            prompt = chat::fresh_prompt(&entries, &prompt, &brief);
        } else if !brief.is_empty() {
            prompt =
                format!("(Edit, automatically) Where the edit stands now:\n{brief}\n\n{prompt}");
        }
    }
    let pictures: Vec<(String, String)> = given
        .iter()
        .map(|one| (one.data.clone(), one.mime.clone()))
        .collect();
    run_claude(app, key, generation, prompt, options, 0, pictures).await
}

/// Starts the turn's Claude Code and follows it in the background.
fn run_claude<'a>(
    app: &'a Arc<App>,
    key: &'a str,
    generation: u64,
    text: String,
    options: claude::Options,
    attempt: u32,
    pictures: Vec<(String, String)>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
    Box::pin(async move {
        let session = claude::Session::start(&options)
            .map_err(|error| format!("Claude Code couldn't start: {error}"))?;
        session
            .send(&claude::user_message(&text, &pictures))
            .await
            .inspect_err(|_| session.close())?;
        app.agent
            .state
            .lock()
            .queries
            .insert(key.to_owned(), Running::Claude(Arc::clone(&session)));
        let follow = Follow {
            key: key.to_owned(),
            generation,
            text,
            options,
            attempt,
            pictures,
        };
        tokio::spawn(follow_claude(Arc::clone(app), follow, Arc::clone(&session)));
        // Stop can arrive while it starts.
        if !still_on(app, key, generation) {
            let grace = app.agent.timing().stop_grace;
            let _ = session.interrupt(grace).await;
        }
        Ok(())
    })
}

/// What a turn's follower needs to start it again.
struct Follow {
    key: String,
    generation: u64,
    text: String,
    options: claude::Options,
    attempt: u32,
    pictures: Vec<(String, String)>,
}

/// Reads a turn's messages until its result, then ends the turn.
async fn follow_claude(app: Arc<App>, run: Follow, session: Arc<claude::Session>) {
    let key = run.key.as_str();
    let mut turn = ClaudeTurn::new(now_ms());
    let mut result: Option<Value> = None;
    let mut tools_missing = false;
    while let Some(message) = session.next().await {
        if message.get("type").and_then(Value::as_str) == Some("result") {
            result = Some(message.clone());
        }
        if run.attempt < EDIT_TOOLS_RETRIES
            && (chat::edit_tools_failed(&message)
                || chat::edit_tool_missing(&message, turn.succeeded))
        {
            tools_missing = true;
            let _ = session.interrupt(Duration::from_secs(5)).await;
            break;
        }
        let done = {
            let mut state = app.agent.state.lock();
            let chat = chat_mut(&mut state, &app, key);
            if chat.generation != run.generation {
                None
            } else {
                chat.heard = Instant::now();
                Some(follow::on_message(chat, key, &mut turn, &message, now_ms()))
            }
        };
        if let Some(done) = done {
            emit(&app, done.events);
            if let Some(line) = done.log {
                diag::info("agent", &line);
            }
            if done.save {
                save(&app, key);
            }
            if let Some(id) = done.pictures {
                let (app, key) = (Arc::clone(&app), key.to_owned());
                tokio::spawn(async move { pictures::show(&app, &key, &id).await });
            }
        }
        if result.is_some() {
            break;
        }
    }
    {
        let mut state = app.agent.state.lock();
        if state
            .queries
            .get(key)
            .is_some_and(|running| running.is_claude(&session))
        {
            state.queries.remove(key);
        }
    }
    let stderr = session.stderr();
    // Its input closed and its exit waited for in the background: the turn ends now.
    tokio::spawn({
        let session = Arc::clone(&session);
        async move { session.finish().await }
    });
    if tools_missing {
        diag::warn(
            "agent",
            &format!(
                "{key}: Edit's tools didn't connect for this turn; starting it again ({} of {EDIT_TOOLS_RETRIES})",
                run.attempt + 1
            ),
        );
        tokio::time::sleep(app.agent.timing().edit_tools_wait).await;
        let on = {
            let mut state = app.agent.state.lock();
            let chat = chat_mut(&mut state, &app, key);
            chat.generation == run.generation && !chat.halted && chat.running
        };
        if !on {
            return;
        }
        match run_claude(
            &app,
            key,
            run.generation,
            run.text.clone(),
            run.options.clone(),
            run.attempt + 1,
            run.pictures.clone(),
        )
        .await
        {
            Ok(()) => return,
            Err(error) => return turn_ended(&app, key, Some(error)),
        }
    }
    let mut error: Option<String>;
    match &result {
        Some(result) => {
            error = claude::result_error(result);
            // The chat's own turn ran the plan out: Edit's other Claude work waits for the reset too.
            if let Some(said) = error.as_deref().filter(|said| plan::is_limit(said)) {
                let offset = plan::offset_for(said).await;
                app.agent.limit.note(said, now_ms(), offset);
            }
            if error.is_none() {
                app.agent.support.turn_worked(&app);
            }
            let spent = match result.get("total_cost_usd").and_then(Value::as_f64) {
                Some(total) => {
                    let model = result
                        .get("model")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .unwrap_or_else(|| app.agent.turn_model(key));
                    let label = format!("edit chat {model}");
                    let ms = result
                        .get("duration_ms")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let session_id = result
                        .get("session_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let home = app.store.home().to_path_buf();
                    tokio::task::spawn_blocking(move || {
                        plan::record(&home, &label, total, now_ms(), ms, session_id.as_deref())
                    })
                    .await
                    .ok()
                }
                None => None,
            };
            {
                let mut state = app.agent.state.lock();
                if state.used.note_end(key, spent, now_ms()) {
                    app.agent.save_used(&state);
                }
            }
            let usage = result.get("usage");
            let tokens = |name: &str| {
                usage
                    .and_then(|usage| usage.get(name))
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            };
            let read = tokens("input_tokens")
                + tokens("cache_creation_input_tokens")
                + tokens("cache_read_input_tokens");
            let cost =
                spent.map_or_else(String::new, |spent| format!("; ${spent:.2} at API prices"));
            diag::info(
                "agent",
                &format!(
                    "{key}: the Claude turn took {} over {} model calls and {} tool calls, reading {read} tokens ({} cached) and writing {}{cost}",
                    diag::human(f64::from(u32::try_from(now_ms().saturating_sub(turn.started)).unwrap_or(u32::MAX))),
                    turn.calls,
                    turn.tools,
                    tokens("cache_read_input_tokens"),
                    tokens("output_tokens"),
                ),
            );
        }
        None => {
            {
                let mut state = app.agent.state.lock();
                if state.used.note_end(key, None, now_ms()) {
                    app.agent.save_used(&state);
                }
            }
            if !stderr.is_empty() {
                diag::warn(
                    "agent",
                    &format!(
                        "{key}: Claude Code ended without a result: {}",
                        diag::gist(&stderr, 300)
                    ),
                );
            }
            error = Some(
                "Claude Code stopped before the turn finished; send your message again.".to_owned(),
            );
        }
    }
    if let Some(said) = error.clone() {
        if claude::sign_in_problem(&said)
            && wait_for_login(&app, key, run.generation, &run.text, turn.tools > 0)
        {
            return;
        }
        // The plan ran out: the message goes again at the reset, said plainly.
        if plan::is_limit(&said) {
            if hold_for_plan(
                &app,
                key,
                run.generation,
                &run.text,
                turn.tools > 0,
                Some(&said),
            )
            .await
            {
                return;
            }
            let ending = {
                let mut state = app.agent.state.lock();
                let chat = chat_mut(&mut state, &app, key);
                chat.generation == run.generation && chat.running && !chat.halted
            };
            if ending {
                error = Some(plan_used_up(&app));
            }
        }
    }
    let (on, halted, steering) = {
        let mut state = app.agent.state.lock();
        let steering = state.steering.contains(key);
        let chat = chat_mut(&mut state, &app, key);
        (
            chat.generation == run.generation && chat.running,
            chat.halted,
            steering,
        )
    };
    if !on {
        return;
    }
    // Stopped to steer: the queued message that follows says it all.
    if halted && error.is_some() {
        error = if steering {
            None
        } else {
            Some("Stopped.".to_owned())
        };
    }
    if let Some(said) = error.clone() {
        let gone = said.to_lowercase().contains("no conversation found");
        let fresh = run.options.resume.is_some();
        if gone || (fresh && turn.calls == 0 && chat::stuck_conversation(&said)) {
            {
                let mut state = app.agent.state.lock();
                chat_mut(&mut state, &app, key).thread = None;
            }
            save(&app, key);
            if fresh && turn.calls == 0 {
                diag::warn(
                    "agent",
                    &if gone {
                        format!(
                            "{key}: Claude Code no longer has the conversation; starting a new one"
                        )
                    } else {
                        format!(
                            "{key}: Claude refused to go on with the conversation ({}); starting a new one",
                            chat::take_chars(&said, 200)
                        )
                    },
                );
                let mut options = run.options.clone();
                options.resume = None;
                let entries = {
                    let mut state = app.agent.state.lock();
                    chat_mut(&mut state, &app, key).entries.clone()
                };
                let brief = chat::handoff_brief(
                    app.store
                        .get(project_of(key))
                        .map(|live| live.project)
                        .as_deref(),
                );
                let prompt = chat::fresh_prompt(&entries, &run.text, &brief);
                match run_claude(
                    &app,
                    key,
                    run.generation,
                    prompt,
                    options,
                    0,
                    run.pictures.clone(),
                )
                .await
                {
                    Ok(()) => return,
                    Err(failed) => error = Some(failed),
                }
            } else {
                error = Some("The earlier conversation couldn't be picked up again; send your message again to start a new one.".to_owned());
            }
        }
    }
    turn_ended(&app, key, error);
}

/// A turn on OpenCode (a model whose id is OpenCode's): the project's generated OpenCode config, Edit's MCP server
/// as its only tool server, the chat's OpenCode session resumed, and its translated events followed like Claude's.
#[allow(clippy::too_many_arguments)]
async fn opencode_turn(
    app: &Arc<App>,
    key: &str,
    turn: &Turn,
    generation: u64,
    model: String,
    given: Vec<pictures::Picture>,
    context: String,
) -> Result<(), String> {
    let project = project_of(key).to_owned();
    let live = app
        .store
        .get(&project)
        .ok_or_else(|| "no such project".to_owned())?;
    let choice = app.agent.choice();
    let (effort, thread, old_tools, entries) = {
        let mut state = app.agent.state.lock();
        let chat = chat_mut(&mut state, app, key);
        if chat.provider.as_deref() != Some("opencode") {
            chat.thread = None;
            chat.model.clone_from(&turn.model);
            chat.effort.clone_from(&turn.effort);
            chat.provider = Some("opencode".to_owned());
        } else if turn.model.is_some() {
            chat.model.clone_from(&turn.model);
        }
        if turn.effort.is_some() {
            chat.effort.clone_from(&turn.effort);
        }
        (
            chat.effort
                .clone()
                .unwrap_or_else(|| choice.edit_effort.clone()),
            chat.thread.clone(),
            chat.tools.clone(),
            chat.entries.clone(),
        )
    };
    save(app, key);
    if !still_on(app, key, generation) {
        return Err("Stopped.".to_owned());
    }
    let found = app
        .agent
        .binary_opencode()
        .await
        .ok_or_else(|| opencode::NOT_INSTALLED.to_owned())?;
    let code = workshop(app, &project).await;
    tokio::join!(crate::skills::refresh(app), crate::channels::refresh(app));
    let system = instructions::agent_instructions_for(app, &live.project, "opencode");
    let (config_path, config_dir) = write_opencode_config(app, &project, &system).await?;
    let selector = opencode::selector(&model, &effort);
    let mut options = opencode::Options::base(&found, &code, &config_path, &config_dir, &selector);
    options.resume = thread.clone();
    let scratch = if given.is_empty() {
        None
    } else {
        let cache = app.store.cache_dir();
        let (scratch, files) = tokio::task::spawn_blocking(move || {
            use base64::Engine as _;
            let scratch = crate::effects::Scratch::new(&cache, "opencode-")
                .map_err(|error| format!("a folder for OpenCode's pictures: {error}"))?;
            let mut files = Vec::new();
            for (at, picture) in given.iter().enumerate() {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(picture.data.as_bytes())
                    .map_err(|error| format!("an attached picture for OpenCode: {error}"))?;
                let extension = if picture.mime.contains("png") {
                    "png"
                } else {
                    "jpg"
                };
                let path = scratch
                    .path()
                    .join(format!("picture-{}.{extension}", at + 1));
                std::fs::write(&path, bytes)
                    .map_err(|error| format!("an attached picture for OpenCode: {error}"))?;
                files.push(path);
            }
            Ok::<_, String>((scratch, files))
        })
        .await
        .map_err(|error| error.to_string())??;
        options.files = files;
        Some(scratch)
    };
    {
        let mut state = app.agent.state.lock();
        state.used.note_turn(
            TurnUse {
                chat: key.to_owned(),
                project: project.clone(),
                model: model.clone(),
                effort: Some(effort.clone()),
                spent_usd: None,
                started: now_ms(),
                ended: None,
            },
            generation,
        );
        app.agent.save_used(&state);
    }
    let tools_now = ToolSchema::current();
    let updated = match (&thread, &old_tools) {
        (Some(_), Some(before)) => before.changes(&tools_now),
        _ => String::new(),
    };
    {
        let mut state = app.agent.state.lock();
        let chat = chat_mut(&mut state, app, key);
        chat.tools = Some(tools_now);
    }
    save(app, key);
    let mut prompt = if updated.is_empty() {
        format!("{}{context}", turn.text)
    } else {
        format!("{updated}\n\n{}{context}", turn.text)
    };
    if thread.is_none() {
        let brief =
            chat::handoff_brief(app.store.get(&project).map(|live| live.project).as_deref());
        let own = entries.iter().rposition(|one| one.kind == "user");
        let before = own.unwrap_or(entries.len().saturating_sub(1));
        let prior = entries
            .iter()
            .take(before)
            .any(|one| matches!(one.kind.as_str(), "user" | "assistant" | "tool"));
        if prior {
            prompt = chat::fresh_prompt(&entries, &prompt, &brief);
        } else if !brief.is_empty() {
            prompt =
                format!("(Edit, automatically) Where the edit stands now:\n{brief}\n\n{prompt}");
        }
    }
    run_opencode(
        app, key, generation, prompt, options, scratch, model, effort,
    )
}

/// Writes the project's OpenCode config: Edit's instructions, its MCP server and the tool permissions.
async fn write_opencode_config(
    app: &Arc<App>,
    project: &str,
    system: &str,
) -> Result<(PathBuf, PathBuf), String> {
    let root = app.agent.dir().join("opencode").join(project);
    let config_dir = root.join("config");
    let config_path = root.join("opencode.json");
    let url = format!(
        "http://127.0.0.1:{}/mcp?project={project}&by=edit",
        app.port()
    );
    let text =
        serde_json::to_string_pretty(&opencode::config(system, &url, app.api_token.as_deref()))
            .map_err(|error| format!("OpenCode's config: {error}"))?;
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&config_dir)
            .map_err(|error| format!("OpenCode's config folder: {error}"))?;
        crate::files::write_atomic(&config_path, text.as_bytes())
            .map_err(|error| format!("OpenCode's config: {error}"))?;
        Ok::<_, String>((config_path, config_dir))
    })
    .await
    .map_err(|error| error.to_string())?
}

/// What an OpenCode turn's follower needs to start it again.
struct OpencodeFollow {
    key: String,
    generation: u64,
    text: String,
    options: opencode::Options,
    scratch: Option<crate::effects::Scratch>,
    model: String,
    effort: String,
}

/// Starts an OpenCode turn, sends its prompt and follows it in the background.
#[allow(clippy::too_many_arguments)]
fn run_opencode(
    app: &Arc<App>,
    key: &str,
    generation: u64,
    text: String,
    options: opencode::Options,
    scratch: Option<crate::effects::Scratch>,
    model: String,
    effort: String,
) -> Result<(), String> {
    let session = opencode::Session::start(&options)
        .map_err(|error| format!("OpenCode couldn't start: {error}"))?;
    {
        let session = Arc::clone(&session);
        let text = text.clone();
        tokio::spawn(async move {
            let sent = tokio::time::timeout(Duration::from_secs(60), session.send(&text)).await;
            if !matches!(sent, Ok(Ok(()))) {
                session.close();
            }
        });
    }
    app.agent
        .state
        .lock()
        .queries
        .insert(key.to_owned(), Running::OpenCode(Arc::clone(&session)));
    let follow = OpencodeFollow {
        key: key.to_owned(),
        generation,
        text,
        options,
        scratch,
        model,
        effort,
    };
    tokio::spawn(follow_opencode(
        Arc::clone(app),
        follow,
        Arc::clone(&session),
    ));
    if !still_on(app, key, generation) {
        let grace = app.agent.timing().stop_grace;
        tokio::spawn(async move {
            let _ = session.interrupt(grace).await;
        });
    }
    Ok(())
}

/// Reads an OpenCode turn's translated messages until its result, then ends the turn.
async fn follow_opencode(app: Arc<App>, mut run: OpencodeFollow, session: Arc<opencode::Session>) {
    let key = run.key.clone();
    let mut turn = ClaudeTurn::new(now_ms());
    let mut result: Option<Value> = None;
    while let Some(message) = session.next().await {
        if message.get("type").and_then(Value::as_str) == Some("result") {
            result = Some(message.clone());
        }
        let done = {
            let mut state = app.agent.state.lock();
            let chat = chat_mut(&mut state, &app, &key);
            if chat.generation != run.generation {
                None
            } else {
                chat.heard = Instant::now();
                Some(follow::on_message(
                    chat,
                    &key,
                    &mut turn,
                    &message,
                    now_ms(),
                ))
            }
        };
        if let Some(done) = done {
            emit(&app, done.events);
            if let Some(line) = done.log {
                diag::info("agent", &line);
            }
            if done.save {
                save(&app, &key);
            }
            if let Some(id) = done.pictures {
                let (app, key) = (Arc::clone(&app), key.clone());
                tokio::spawn(async move { pictures::show(&app, &key, &id).await });
            }
        }
        if result.is_some() {
            break;
        }
    }
    {
        let mut state = app.agent.state.lock();
        if state
            .queries
            .get(&key)
            .is_some_and(|running| running.is_opencode(&session))
        {
            state.queries.remove(&key);
        }
    }
    let stderr = session.stderr();
    tokio::spawn({
        let session = Arc::clone(&session);
        async move { session.finish().await }
    });
    let mut error: Option<String>;
    match &result {
        Some(result) => {
            error = opencode::result_error(result);
            let spent = result.get("total_cost_usd").and_then(Value::as_f64);
            {
                let mut state = app.agent.state.lock();
                if state.used.note_end(&key, spent, now_ms()) {
                    app.agent.save_used(&state);
                }
            }
            let usage = result.get("usage");
            let tokens = |name: &str| {
                usage
                    .and_then(|usage| usage.get(name))
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            };
            let read = tokens("input_tokens")
                + tokens("cache_creation_input_tokens")
                + tokens("cache_read_input_tokens");
            let cost =
                spent.map_or_else(String::new, |spent| format!("; ${spent:.2} at API prices"));
            diag::info(
                "agent",
                &format!(
                    "{key}: the OpenCode turn ({}) took {} over {} model calls and {} tool calls, reading {read} tokens ({} cached) and writing {}{cost}",
                    run.model,
                    diag::human(f64::from(
                        u32::try_from(now_ms().saturating_sub(turn.started)).unwrap_or(u32::MAX)
                    )),
                    turn.calls,
                    turn.tools,
                    tokens("cache_read_input_tokens"),
                    tokens("output_tokens"),
                ),
            );
        }
        None => {
            {
                let mut state = app.agent.state.lock();
                if state.used.note_end(&key, None, now_ms()) {
                    app.agent.save_used(&state);
                }
            }
            if !stderr.is_empty() {
                diag::warn(
                    "agent",
                    &format!(
                        "{key}: OpenCode ended without a result: {}",
                        diag::gist(&stderr, 300)
                    ),
                );
            }
            error = Some(
                "OpenCode stopped before the turn finished; send your message again.".to_owned(),
            );
        }
    }
    let (on, halted, steering) = {
        let mut state = app.agent.state.lock();
        let steering = state.steering.contains(&key);
        let chat = chat_mut(&mut state, &app, &key);
        (
            chat.generation == run.generation && chat.running,
            chat.halted,
            steering,
        )
    };
    if !on {
        return;
    }
    if halted && error.is_some() {
        error = if steering {
            None
        } else {
            Some("Stopped.".to_owned())
        };
    }
    if let Some(said) = error.clone() {
        let lower = said.to_lowercase();
        let gone = (lower.contains("session")
            && (lower.contains("not found")
                || lower.contains("does not exist")
                || lower.contains("unknown")
                || lower.contains("no such")))
            || lower.contains("no conversation found");
        let fresh = run.options.resume.is_some();
        if gone || (fresh && turn.calls == 0 && chat::stuck_conversation(&said)) {
            {
                let mut state = app.agent.state.lock();
                chat_mut(&mut state, &app, &key).thread = None;
            }
            save(&app, &key);
            if fresh && turn.calls == 0 {
                diag::warn(
                    "agent",
                    &format!("{key}: OpenCode no longer has the conversation; starting a new one"),
                );
                let mut options = run.options.clone();
                options.resume = None;
                let entries = {
                    let mut state = app.agent.state.lock();
                    chat_mut(&mut state, &app, &key).entries.clone()
                };
                let brief = chat::handoff_brief(
                    app.store
                        .get(project_of(&key))
                        .map(|live| live.project)
                        .as_deref(),
                );
                let prompt = chat::fresh_prompt(&entries, &run.text, &brief);
                match run_opencode(
                    &app,
                    &key,
                    run.generation,
                    prompt,
                    options,
                    run.scratch.take(),
                    run.model.clone(),
                    run.effort.clone(),
                ) {
                    Ok(()) => return,
                    Err(failed) => error = Some(failed),
                }
            } else {
                error = Some("The earlier conversation couldn't be picked up again; send your message again to start a new one.".to_owned());
            }
        }
    }
    turn_ended(&app, &key, error);
}

/// A turn on Codex (the model whose id is Codex's): Edit's MCP server as the thread's only configured MCP server,
/// Codex's app server in the project's effects folder and held to the project's files, the chat's Codex thread
/// resumed, and its translated notifications followed like Claude's.
#[allow(clippy::too_many_arguments)]
async fn codex_turn(
    app: &Arc<App>,
    key: &str,
    turn: &Turn,
    generation: u64,
    model: String,
    given: Vec<pictures::Picture>,
    context: String,
) -> Result<(), String> {
    let project = project_of(key).to_owned();
    let live = app
        .store
        .get(&project)
        .ok_or_else(|| "no such project".to_owned())?;
    let (thread, old_tools, entries) = {
        let mut state = app.agent.state.lock();
        let chat = chat_mut(&mut state, app, key);
        if chat.provider.as_deref() != Some("codex") {
            chat.thread = None;
            chat.model.clone_from(&turn.model);
            chat.provider = Some("codex".to_owned());
        } else if turn.model.is_some() {
            chat.model.clone_from(&turn.model);
        }
        chat.effort = Some(codex::EFFORT.to_owned());
        (
            chat.thread.clone(),
            chat.tools.clone(),
            chat.entries.clone(),
        )
    };
    save(app, key);
    if !still_on(app, key, generation) {
        return Err("Stopped.".to_owned());
    }
    let found = app
        .agent
        .binary_codex()
        .await
        .ok_or_else(|| codex::NOT_INSTALLED.to_owned())?;
    let code = workshop(app, &project).await;
    tokio::join!(crate::skills::refresh(app), crate::channels::refresh(app));
    let system = instructions::agent_instructions_for(app, &live.project, "codex");
    let mcp_url = format!(
        "http://127.0.0.1:{}/mcp?project={project}&by=edit",
        app.port()
    );
    let mut options = codex::Options::base(
        &found,
        &code,
        codex::API_MODEL,
        &system,
        &mcp_url,
        app.api_token.as_deref(),
    );
    options.resume = thread.clone();
    let scratch = {
        let cache = app.store.cache_dir();
        let shown = cache.join(crate::mcp::TOOL_PICTURES).join(&project);
        let media = app.store.uploads_dir(&project);
        let (scratch, images, files) = tokio::task::spawn_blocking(move || {
            use base64::Engine as _;
            let scratch = crate::effects::Scratch::new(&cache, "codex-")
                .map_err(|error| format!("a folder for Codex's temporary files: {error}"))?;
            let mut images = Vec::new();
            for (at, picture) in given.iter().enumerate() {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(picture.data.as_bytes())
                    .map_err(|error| format!("an attached picture for Codex: {error}"))?;
                let extension = if picture.mime.contains("png") {
                    "png"
                } else {
                    "jpg"
                };
                let path = scratch
                    .path()
                    .join(format!("picture-{}.{extension}", at + 1));
                std::fs::write(&path, bytes)
                    .map_err(|error| format!("an attached picture for Codex: {error}"))?;
                images.push(path);
            }
            // There before the turn, so what its tools show is readable as soon as it's kept.
            let _ = std::fs::create_dir_all(&shown);
            let files = codex::confine::Files {
                read: [media, shown]
                    .iter()
                    .filter_map(|folder| folder.canonicalize().ok())
                    .collect(),
                scratch: scratch
                    .path()
                    .canonicalize()
                    .map_err(|error| format!("a folder for Codex's temporary files: {error}"))?,
            };
            Ok::<_, String>((scratch, images, files))
        })
        .await
        .map_err(|error| error.to_string())??;
        options.images = images;
        options.files = Some(files);
        Some(scratch)
    };
    {
        let mut state = app.agent.state.lock();
        state.used.note_turn(
            TurnUse {
                chat: key.to_owned(),
                project: project.clone(),
                model: model.clone(),
                effort: Some(codex::EFFORT.to_owned()),
                spent_usd: None,
                started: now_ms(),
                ended: None,
            },
            generation,
        );
        app.agent.save_used(&state);
    }
    let tools_now = ToolSchema::current();
    let updated = match (&thread, &old_tools) {
        (Some(_), Some(before)) => before.changes(&tools_now),
        _ => String::new(),
    };
    {
        let mut state = app.agent.state.lock();
        let chat = chat_mut(&mut state, app, key);
        chat.tools = Some(tools_now);
    }
    save(app, key);
    let mut prompt = if updated.is_empty() {
        format!("{}{context}", turn.text)
    } else {
        format!("{updated}\n\n{}{context}", turn.text)
    };
    if thread.is_none() {
        let brief =
            chat::handoff_brief(app.store.get(&project).map(|live| live.project).as_deref());
        let own = entries.iter().rposition(|one| one.kind == "user");
        let before = own.unwrap_or(entries.len().saturating_sub(1));
        let prior = entries
            .iter()
            .take(before)
            .any(|one| matches!(one.kind.as_str(), "user" | "assistant" | "tool"));
        if prior {
            prompt = chat::fresh_prompt(&entries, &prompt, &brief);
        } else if !brief.is_empty() {
            prompt =
                format!("(Edit, automatically) Where the edit stands now:\n{brief}\n\n{prompt}");
        }
    }
    run_codex(app, key, generation, prompt, options, scratch, model)
}

/// What a Codex turn's follower needs to start it again.
struct CodexFollow {
    key: String,
    generation: u64,
    text: String,
    options: codex::Options,
    scratch: Option<crate::effects::Scratch>,
    model: String,
}

/// Starts a Codex turn, sends its prompt and follows it in the background.
#[allow(clippy::too_many_arguments)]
fn run_codex(
    app: &Arc<App>,
    key: &str,
    generation: u64,
    text: String,
    options: codex::Options,
    scratch: Option<crate::effects::Scratch>,
    model: String,
) -> Result<(), String> {
    let session = codex::Session::start(&options)
        .map_err(|error| format!("Codex couldn't start: {error}"))?;
    {
        let session = Arc::clone(&session);
        let text = text.clone();
        tokio::spawn(async move {
            let sent = tokio::time::timeout(Duration::from_secs(90), session.send(&text)).await;
            match sent {
                Ok(Ok(())) | Ok(Err(_)) => {}
                Err(_) => session.fail("Codex didn't start in time."),
            }
        });
    }
    app.agent
        .state
        .lock()
        .queries
        .insert(key.to_owned(), Running::Codex(Arc::clone(&session)));
    let follow = CodexFollow {
        key: key.to_owned(),
        generation,
        text,
        options,
        scratch,
        model,
    };
    tokio::spawn(follow_codex(Arc::clone(app), follow, Arc::clone(&session)));
    if !still_on(app, key, generation) {
        let grace = app.agent.timing().stop_grace;
        tokio::spawn(async move {
            let _ = session.interrupt(grace).await;
        });
    }
    Ok(())
}

/// Reads a Codex turn's translated messages until its result, then ends the turn.
async fn follow_codex(app: Arc<App>, mut run: CodexFollow, session: Arc<codex::Session>) {
    let key = run.key.clone();
    let mut turn = ClaudeTurn::new(now_ms());
    let mut result: Option<Value> = None;
    while let Some(message) = session.next().await {
        if message.get("type").and_then(Value::as_str) == Some("result") {
            result = Some(message.clone());
        }
        let done = {
            let mut state = app.agent.state.lock();
            let chat = chat_mut(&mut state, &app, &key);
            if chat.generation != run.generation {
                None
            } else {
                chat.heard = Instant::now();
                Some(follow::on_message(
                    chat,
                    &key,
                    &mut turn,
                    &message,
                    now_ms(),
                ))
            }
        };
        if let Some(done) = done {
            emit(&app, done.events);
            if let Some(line) = done.log {
                diag::info("agent", &line);
            }
            if done.save {
                save(&app, &key);
            }
            if let Some(id) = done.pictures {
                let (app, key) = (Arc::clone(&app), key.clone());
                tokio::spawn(async move { pictures::show(&app, &key, &id).await });
            }
        }
        if result.is_some() {
            break;
        }
    }
    {
        let mut state = app.agent.state.lock();
        if state
            .queries
            .get(&key)
            .is_some_and(|running| running.is_codex(&session))
        {
            state.queries.remove(&key);
        }
    }
    let stderr = session.stderr();
    tokio::spawn({
        let session = Arc::clone(&session);
        async move { session.finish().await }
    });
    let mut error: Option<String>;
    match &result {
        Some(result) => {
            error = codex::result_error(result);
            let spent = result
                .get("total_cost_usd")
                .and_then(Value::as_f64)
                .filter(|spent| *spent > 0.0);
            {
                let mut state = app.agent.state.lock();
                if state.used.note_end(&key, spent, now_ms()) {
                    app.agent.save_used(&state);
                }
            }
            let usage = result.get("usage");
            let tokens = |name: &str| {
                usage
                    .and_then(|usage| usage.get(name))
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            };
            let read = tokens("input_tokens")
                + tokens("cache_creation_input_tokens")
                + tokens("cache_read_input_tokens");
            let cost =
                spent.map_or_else(String::new, |spent| format!("; ${spent:.2} at API prices"));
            diag::info(
                "agent",
                &format!(
                    "{key}: the Codex turn ({}) took {} over {} model calls and {} tool calls, reading {read} tokens ({} cached) and writing {}{cost}",
                    run.model,
                    diag::human(f64::from(
                        u32::try_from(now_ms().saturating_sub(turn.started)).unwrap_or(u32::MAX)
                    )),
                    turn.calls,
                    turn.tools,
                    tokens("cache_read_input_tokens"),
                    tokens("output_tokens"),
                ),
            );
        }
        None => {
            {
                let mut state = app.agent.state.lock();
                if state.used.note_end(&key, None, now_ms()) {
                    app.agent.save_used(&state);
                }
            }
            if !stderr.is_empty() {
                diag::warn(
                    "agent",
                    &format!(
                        "{key}: Codex ended without a result: {}",
                        diag::gist(&stderr, 300)
                    ),
                );
            }
            error =
                Some("Codex stopped before the turn finished; send your message again.".to_owned());
        }
    }
    let (on, halted, steering) = {
        let mut state = app.agent.state.lock();
        let steering = state.steering.contains(&key);
        let chat = chat_mut(&mut state, &app, &key);
        (
            chat.generation == run.generation && chat.running,
            chat.halted,
            steering,
        )
    };
    if !on {
        return;
    }
    if halted && error.is_some() {
        error = if steering {
            None
        } else {
            Some("Stopped.".to_owned())
        };
    }
    if let Some(said) = error.clone() {
        let lower = said.to_lowercase();
        let gone = ((lower.contains("thread")
            || lower.contains("session")
            || lower.contains("rollout")
            || lower.contains("conversation"))
            && (lower.contains("not found")
                || lower.contains("does not exist")
                || lower.contains("unknown")
                || lower.contains("no such")
                || lower.contains("could not find")
                || lower.contains("failed to read")
                || lower.contains("no rollout")))
            || lower.contains("no conversation found")
            || lower.contains("no rollout found");
        let fresh = run.options.resume.is_some();
        if gone || (fresh && turn.calls == 0 && chat::stuck_conversation(&said)) {
            {
                let mut state = app.agent.state.lock();
                chat_mut(&mut state, &app, &key).thread = None;
            }
            save(&app, &key);
            if fresh && turn.calls == 0 {
                diag::warn(
                    "agent",
                    &format!("{key}: Codex no longer has the conversation; starting a new one"),
                );
                let mut options = run.options.clone();
                options.resume = None;
                let entries = {
                    let mut state = app.agent.state.lock();
                    chat_mut(&mut state, &app, &key).entries.clone()
                };
                let brief = chat::handoff_brief(
                    app.store
                        .get(project_of(&key))
                        .map(|live| live.project)
                        .as_deref(),
                );
                let prompt = chat::fresh_prompt(&entries, &run.text, &brief);
                match run_codex(
                    &app,
                    &key,
                    run.generation,
                    prompt,
                    options,
                    run.scratch.take(),
                    run.model.clone(),
                ) {
                    Ok(()) => return,
                    Err(failed) => error = Some(failed),
                }
            } else {
                error = Some("The earlier conversation couldn't be picked up again; send your message again to start a new one.".to_owned());
            }
        }
    }
    turn_ended(&app, &key, error);
}

// ------------------------------------------------------------------------------------------- a turn's end

/// A turn over: `error` is what the chat says when it failed (`detail` the words it came from, kept off screen).
fn finish(app: &Arc<App>, key: &str, error: Option<&str>, detail: Option<&str>) {
    if let Some(error) = error {
        let mut entry = Entry::new(new_id("error"), "error", error);
        entry.detail = detail.map(str::to_owned);
        upsert(app, key, entry);
    }
    let (started, quitting) = {
        let mut state = app.agent.state.lock();
        let quitting = state.quitting;
        let waiting = state.ending.remove(key).unwrap_or_default();
        let chat = chat_mut(&mut state, app, key);
        if error.is_none() {
            chat.retries = 0;
        }
        let started = chat.started.take();
        chat.running = false;
        let now = now_ms();
        if let Some(last) = chat.entries.last_mut() {
            last.updated = last.updated.max(now);
        }
        // A turn that ended mid-tool leaves it unresolved; mark it.
        for entry in &mut chat.entries {
            if entry.status.as_deref() == Some("running") && entry.kind != "subagent" {
                entry.status = Some("stopped".to_owned());
            }
        }
        for waiter in waiting {
            let _ = waiter.send(());
        }
        (started, quitting)
    };
    if let Some(started) = started {
        diag::record(
            "agent",
            "agent turn",
            started.elapsed().as_secs_f64() * 1000.0,
            detail.or(error),
        );
    }
    save(app, key);
    if !quitting {
        note_running(app);
    }
    emit(
        app,
        vec![agent_event(key, "status", json!({ "running": false }))],
    );
    if !quitting {
        crate::turn_end::ended(app, project_of(key));
    }
}

/// A turn ended (`error` `None` when it finished): a busy model's turn is picked up again a few times, else done.
fn turn_ended(app: &Arc<App>, key: &str, error: Option<String>) {
    let (halted, generation, tries) = {
        let mut state = app.agent.state.lock();
        let chat = chat_mut(&mut state, app, key);
        (chat.halted, chat.generation, chat.retries)
    };
    if let Some(failure) = error
        .clone()
        .filter(|said| claude::busy_model(said) && !halted)
    {
        let tries = tries + 1;
        if tries <= MAX_RETRIES {
            {
                let mut state = app.agent.state.lock();
                chat_mut(&mut state, app, key).retries = tries;
                state.retrying.insert(key.to_owned());
            }
            let unit = app.agent.timing().busy_unit;
            let wait = unit * tries;
            let seconds = wait.as_secs();
            finish(
                app,
                key,
                Some(&format!(
                    "{BUSY_RETRY} Trying again in {seconds} s ({tries} of {MAX_RETRIES})."
                )),
                Some(&failure),
            );
            let (weak, key) = (Arc::downgrade(app), key.to_owned());
            tokio::spawn(async move {
                tokio::time::sleep(wait).await;
                let Some(app) = weak.upgrade() else { return };
                let go = {
                    let mut state = app.agent.state.lock();
                    let chat = chat_mut(&mut state, &app, &key);
                    !chat.running && !chat.halted && chat.generation == generation
                };
                if go {
                    let text = format!("(Edit, automatically) Your last turn was cut off by an error (\"{failure}\") before you finished. Carry on from where you stopped: get_edit_context shows what's already done; then finish the task.");
                    if let Err(error) = send_turn(
                        &app,
                        &key,
                        Turn {
                            text,
                            generation: Some(generation),
                            ..Turn::default()
                        },
                    )
                    .await
                    {
                        diag::warn("agent", &format!("retrying the turn in {key}: {error}"));
                    }
                }
                app.agent.state.lock().retrying.remove(&key);
                settle_later(&app, &key);
            });
            return;
        }
    }
    finish(app, key, error.as_deref(), None);
    // A retry after a busy model went through: its "trying again" lines are answered.
    if error.is_none() {
        retries_done(app, key);
    }
    let reset_after = app.agent.state.lock().reset_after.contains(key);
    if reset_after {
        // What they queued after asking goes to the new chat.
        let waiting = {
            let mut state = app.agent.state.lock();
            std::mem::take(&mut chat_mut(&mut state, app, key).queue)
        };
        reset(app, key);
        if !waiting.is_empty() {
            {
                let mut state = app.agent.state.lock();
                chat_mut(&mut state, app, key).queue = waiting;
            }
            save(app, key);
            emit_queue(app, key);
            if error.is_none() && !halted {
                send_queued(app, key);
            }
        }
        return;
    }
    // Only a turn that ended as it should sends the queue on.
    if error.is_none() && !halted {
        send_queued(app, key);
    }
}

/// Where the person's last message is in a chat's entries: Edit's own don't count.
fn last_asked(entries: &[Entry]) -> Option<usize> {
    entries.iter().rposition(|one| {
        one.kind == "user"
            && one.by.as_deref() != Some("edit")
            && !one.text.starts_with("(Edit, automatically)")
    })
}

fn retries_done(app: &Arc<App>, key: &str) {
    let updates: Vec<Entry> = {
        let mut state = app.agent.state.lock();
        let chat = chat_mut(&mut state, app, key);
        let from = last_asked(&chat.entries).map_or(0, |at| at + 1);
        chat.entries
            .iter()
            .skip(from)
            .filter(|one| {
                one.kind == "error"
                    && one.status.as_deref() != Some("done")
                    && one.text.starts_with(BUSY_RETRY)
            })
            .map(|one| {
                let mut done = one.clone();
                done.status = Some("done".to_owned());
                done.detail = Some(one.detail.clone().unwrap_or_else(|| one.text.clone()));
                done.text = "Claude was busy for a moment; Edit tried again and it went through."
                    .to_owned();
                done
            })
            .collect()
    };
    if updates.is_empty() {
        return;
    }
    for entry in updates {
        upsert(app, key, entry);
    }
    save(app, key);
}

/// Whether the project's agent has more coming: a turn of its chats running, or Edit's own next one about to start.
fn busy(state: &State, root: &str) -> bool {
    let mine = |key: &str| key == root || key.starts_with(&format!("{root}{SUB}"));
    state
        .chats
        .iter()
        .any(|(key, chat)| mine(key) && chat.running)
        || state.queued.iter().any(|key| mine(key))
        || state.retrying.iter().any(|key| mine(key))
}

/// A turn ended: once its project's agent has nothing more coming, the person is told how it went.
pub(crate) fn settle_later(app: &Arc<App>, key: &str) {
    if app.agent.state.lock().quitting {
        return;
    }
    let (weak, root) = (Arc::downgrade(app), project_of(key).to_owned());
    let wait = app.agent.timing().settle;
    tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        if let Some(app) = weak.upgrade() {
            settled(&app, &root);
        }
    });
}

/// The first line of `text`, short enough for a notice.
fn notice_line(text: &str) -> String {
    crate::window::notices::line(text)
}

/// The project's agent is done with the person's last message: they hear the changes are done, or why it stopped.
fn settled(app: &Arc<App>, root: &str) {
    if crate::local::Kind::under_way(app.agent.checks.as_ref(), root) || wake::pending(app, root) {
        return;
    }
    let notice = {
        let mut state = app.agent.state.lock();
        if state.quitting || busy(&state, root) {
            return;
        }
        let Some(chat) = state.chats.get(root) else {
            return;
        };
        if chat.halted {
            return;
        }
        let asked = last_asked(&chat.entries);
        let Some(message) = chat.entries.get(asked.unwrap_or(0)) else {
            return;
        };
        let since: Vec<&Entry> = chat
            .entries
            .iter()
            .skip(asked.map_or(1, |at| at + 1))
            .collect();
        let last = since.last();
        let failed =
            last.is_some_and(|last| last.kind == "error" && last.status.as_deref() != Some("done"));
        let outcome = format!("{}:{}", message.id, if failed { "stopped" } else { "done" });
        let said = if failed {
            last.map(|last| last.text.clone()).unwrap_or_default()
        } else {
            since
                .iter()
                .rev()
                .find(|one| one.kind == "assistant" && !one.text.trim().is_empty())
                .map(|one| one.text.clone())
                .unwrap_or_default()
        };
        let asks = if failed {
            None
        } else {
            crate::window::notices::question(&said)
        };
        app.agent.set_asks(&mut state, root, asks.clone());
        if state.noticed.get(root) == Some(&outcome) {
            return;
        }
        state.noticed.insert(root.to_owned(), outcome.clone());
        (outcome, failed, said, asks)
    };
    let Some(live) = app.store.get(root) else {
        return;
    };
    let name = if live.project.name.is_empty() {
        "Untitled".to_owned()
    } else {
        live.project.name.clone()
    };
    let (outcome, failed, said, asks) = notice;
    let body = if let Some(asks) = &asks {
        format!("{name}: {asks}")
    } else if said.is_empty() {
        name.clone()
    } else {
        format!("{name}: {}", notice_line(&said))
    };
    app.platform.window.notify(crate::window::Notice {
        key: format!("agent:{root}:{outcome}"),
        title: if failed {
            "The agent stopped"
        } else if asks.is_some() {
            "The agent has a question"
        } else {
            "Changes are done"
        }
        .to_owned(),
        body,
        path: format!("/p/{root}"),
    });
}

// --------------------------------------------------------------------------------------------------- the queue

/// A queued message taken out (Cancel): whether it was still there.
pub fn cancel_queued(app: &Arc<App>, key: &str, id: &str) -> bool {
    unqueue(app, key, id).is_some()
}

fn unqueue(app: &Arc<App>, key: &str, id: &str) -> Option<Queued> {
    let item = {
        let mut state = app.agent.state.lock();
        let chat = chat_mut(&mut state, app, key);
        let at = chat.queue.iter().position(|one| one.id == id)?;
        chat.queue.remove(at)
    };
    save(app, key);
    emit_queue(app, key);
    Some(item)
}

/// A turn that ended as it should: the queue's first message goes as the next turn. False when nothing's queued.
fn send_queued(app: &Arc<App>, key: &str) -> bool {
    // Taken out and counted as running until it starts, under one lock: no restart lands in the gap, and a wait
    // reading between the two never finds its message neither queued nor starting (and ends, saying it was taken out).
    let next = {
        let mut state = app.agent.state.lock();
        let queue = &mut chat_mut(&mut state, app, key).queue;
        let next = (!queue.is_empty()).then(|| queue.remove(0));
        if next.is_some() {
            state.queued.insert(key.to_owned());
        }
        next
    };
    let Some(next) = next else { return false };
    save(app, key);
    emit_queue(app, key);
    let (app, key) = (Arc::clone(app), key.to_owned());
    tokio::spawn(async move {
        if let Err(error) = send_queued_now(&app, &key, next).await {
            diag::warn("agent", &format!("sending {key}'s queued message: {error}"));
        }
        app.agent.state.lock().queued.remove(&key);
    });
    true
}

/// A message out of the queue, sent as a new turn: what's at its playhead read now. Back first in line when a turn
/// started meanwhile or it never reached the chat.
async fn send_queued_now(app: &Arc<App>, key: &str, item: Queued) -> Result<(), String> {
    let context = context::message_context(app, project_of(key), item.playhead, true).await;
    let since = now_ms();
    let sent = send_turn(
        app,
        key,
        Turn {
            text: item.text.clone(),
            model: item.model.clone(),
            effort: item.effort.clone(),
            context,
            attached: item.attachments.clone().unwrap_or_default(),
            queue: Some((true, item.clone())),
            ..Turn::default()
        },
    )
    .await;
    if let Err(error) = sent {
        let put_back = {
            let mut state = app.agent.state.lock();
            let chat = chat_mut(&mut state, app, key);
            let landed = chat
                .entries
                .iter()
                .any(|one| one.kind == "user" && one.text == item.text && one.at >= since);
            if !landed && !chat.queue.iter().any(|one| one.id == item.id) {
                chat.queue.insert(0, item);
                true
            } else {
                false
            }
        };
        if put_back {
            save(app, key);
            emit_queue(app, key);
        }
        return Err(error);
    }
    Ok(())
}

/// Resolves once the chat's running turn has ended (a stop's grace ends it in 15 s at most).
async fn until_ended(app: &Arc<App>, key: &str) -> Result<(), String> {
    let waiting = {
        let mut state = app.agent.state.lock();
        if !chat_mut(&mut state, app, key).running {
            return Ok(());
        }
        let (sender, receiver) = oneshot::channel();
        state.ending.entry(key.to_owned()).or_default().push(sender);
        receiver
    };
    let grace = app.agent.timing().stop_grace + Duration::from_secs(5);
    let _ = tokio::time::timeout(grace, waiting).await;
    if app.agent.running(key) {
        return Err("the running turn didn't stop".to_owned());
    }
    Ok(())
}

/// Steer: the running turn stopped, and once it has ended the queued message `id` sent at once, in the same
/// conversation. With nothing running it's sent now.
pub async fn steer(app: &Arc<App>, key: &str, id: &str) -> Result<(), String> {
    if app.store.get(project_of(key)).is_none() {
        return Err("no such project".to_owned());
    }
    ensure_loaded(app, key).await;
    {
        let mut state = app.agent.state.lock();
        if state.steering.contains(key) {
            return Err("already steering; a moment".to_owned());
        }
        if !chat_mut(&mut state, app, key)
            .queue
            .iter()
            .any(|one| one.id == id)
        {
            return Err("that message isn't queued any more".to_owned());
        }
        state.steering.insert(key.to_owned());
        // Counted as running from here: a restart in the gap mustn't cut the steered turn.
        state.queued.insert(key.to_owned());
    }
    let outcome = async {
        if app.agent.running(key) {
            stop(app, key, false, true).await;
            until_ended(app, key).await?;
        }
        app.agent.state.lock().steering.remove(key);
        let item =
            unqueue(app, key, id).ok_or_else(|| "that message isn't queued any more".to_owned())?;
        send_queued_now(app, key, item).await
    }
    .await;
    let mut state = app.agent.state.lock();
    state.steering.remove(key);
    state.queued.remove(key);
    outcome
}

// ------------------------------------------------------------------------------------- stop, pause, resume

/// Stop pressed: the turn ends, and messages queued behind it go too (`clear_queue`); the number dropped.
pub async fn stop(app: &Arc<App>, key: &str, clear_queue: bool, cancel_renders: bool) -> usize {
    app.agent.checks.cancel(project_of(key));
    if cancel_renders {
        let cancelled = app.effects.renders.cancel(project_of(key), None);
        if cancelled > 0 {
            diag::info(
                "agent",
                &format!("{key}: cancelled {cancelled} effect render(s) on stop"),
            );
        }
    }
    ensure_loaded(app, key).await;
    let (dropped, running, generation) = {
        let mut state = app.agent.state.lock();
        state.pending.retain(|(one, _)| one != key);
        app.agent.save_pending(&state);
        let chat = chat_mut(&mut state, app, key);
        let dropped = if clear_queue {
            std::mem::take(&mut chat.queue).len()
        } else {
            0
        };
        chat.halted = true;
        (dropped, chat.running, chat.generation)
    };
    wake::cancel(app, key);
    if dropped > 0 {
        emit_queue(app, key);
    }
    save(app, key);
    let grace = app.agent.timing().stop_grace;
    if running {
        // Should the agent never end it (an interrupt lost, a process hung), the turn is ended here.
        let (weak, key) = (Arc::downgrade(app), key.to_owned());
        tokio::spawn(async move {
            tokio::time::sleep(grace).await;
            let Some(app) = weak.upgrade() else { return };
            let stuck = {
                let mut state = app.agent.state.lock();
                let chat = chat_mut(&mut state, &app, &key);
                chat.generation == generation && chat.running
            };
            if stuck {
                diag::warn(
                    "agent",
                    &format!(
                        "{key}: the turn didn't end {} s after stop; ending it here",
                        grace.as_secs()
                    ),
                );
                abandon(&app, &key, "Stopped.");
            }
        });
    }
    let session = app.agent.state.lock().queries.get(key).cloned();
    if let Some(session) = session {
        if let Err(error) = session.interrupt(grace).await {
            // The agent couldn't be told: end the turn here rather than leave it running on screen.
            diag::warn(
                "agent",
                &format!("stopping the turn in {key}: {error}; ending it here"),
            );
            abandon(app, key, "Stopped.");
        }
    }
    dropped
}

/// Ends a running turn from Edit's side: its Claude Code closed. For a stop not answered, a stall, Edit quitting.
fn abandon(app: &Arc<App>, key: &str, error: &str) {
    let session = {
        let mut state = app.agent.state.lock();
        let chat = chat_mut(&mut state, app, key);
        if !chat.running {
            return;
        }
        chat.dropped = true;
        state.queries.remove(key)
    };
    if let Some(session) = session {
        session.close();
    }
    finish(app, key, Some(error), None);
}

/// Pause (#134): the running turn interrupted after its current call, its conversation and queue kept.
pub async fn pause(app: &Arc<App>, key: &str) -> Result<(), String> {
    let root = project_of(key).to_owned();
    if app.store.get(&root).is_none() {
        return Err("no such project".to_owned());
    }
    {
        let mut state = app.agent.state.lock();
        state.paused.insert(root);
        app.agent.save_paused(&state);
    }
    wake::cancel(app, project_of(key));
    ensure_loaded(app, key).await;
    if app.agent.running(key) {
        app.agent.state.lock().steering.insert(key.to_owned());
        // Renders already under way finish: only the turn is interrupted.
        stop(app, key, false, false).await;
        let ended = until_ended(app, key).await;
        app.agent.state.lock().steering.remove(key);
        ended?;
    }
    Ok(())
}

/// Resume a paused project: a new turn on the same conversation, told what it was doing.
pub async fn resume(app: &Arc<App>, key: &str) -> Result<(), String> {
    if !unpause(app, project_of(key)) {
        return Err("the agent isn't paused".to_owned());
    }
    carry_on_chat(app, key).await
}

/// The chats an update paused (update_paused.rs) carry on, but for a project a person resumed meanwhile: those that
/// couldn't, and why.
pub async fn carry_on(app: &Arc<App>, keys: &[String]) -> Vec<(String, String)> {
    let projects: BTreeSet<&str> = keys.iter().map(|key| project_of(key)).collect();
    let paused: BTreeSet<&str> = projects
        .into_iter()
        .filter(|project| unpause(app, project))
        .collect();
    let mut failed = Vec::new();
    for key in keys.iter().filter(|key| paused.contains(project_of(key))) {
        if let Err(error) = carry_on_chat(app, key).await {
            failed.push((key.clone(), error));
        }
    }
    failed
}

/// False when `project` wasn't paused.
fn unpause(app: &App, project: &str) -> bool {
    let mut state = app.agent.state.lock();
    let was = state.paused.remove(project);
    if was {
        app.agent.save_paused(&state);
    }
    was
}

async fn carry_on_chat(app: &Arc<App>, key: &str) -> Result<(), String> {
    ensure_loaded(app, key).await;
    let last = {
        let mut state = app.agent.state.lock();
        chat_mut(&mut state, app, key)
            .last_user()
            .map(|one| one.text.clone())
    };
    // Paused before its first turn: what was sent meanwhile goes now, and a first message goes by itself.
    let Some(last) = last else {
        send_queued(app, key);
        return Ok(());
    };
    send_turn(
        app,
        key,
        Turn {
            text: format!("(Edit, automatically) You were paused while working on this request: {last}\nCarry on from where you stopped. Read get_edit_context first and do not repeat completed work."),
            replay: true,
            ..Turn::default()
        },
    )
    .await
    .map(|_| ())
}

/// Someone else took over `project` on their computer: a turn running on it here is stopped, said in the chat.
pub fn lock_lost(app: &Arc<App>, project: &str, holder: &str) {
    let keys: Vec<String> = app
        .agent
        .state
        .lock()
        .chats
        .iter()
        .filter(|(key, chat)| chat.running && project_of(key) == project)
        .map(|(key, _)| key.clone())
        .collect();
    for key in keys {
        upsert(app, &key, Entry::new(new_id("error"), "error", format!("{holder} took over this project, so this turn stopped: nothing more can be saved here. Take over in the editor to carry on.")));
        let app = Arc::clone(app);
        tokio::spawn(async move {
            stop(&app, &key, false, true).await;
        });
    }
}

// ----------------------------------------------------------------------------------- the watch and the restarts

/// A chat's turn in jobs.json.
fn turn_key(key: &str) -> String {
    let project = project_of(key);
    jobs::key_of("turn", project, if key == project { "" } else { key })
}

/// Notes the running turns in jobs.json (kind `turn`): one starting listed, one running touched, one ended crossed
/// off. Only this run's: a turn the last run left stays listed for its resumer.
fn note_running(app: &App) {
    let (running, noted) = {
        let state = app.agent.state.lock();
        let running: Vec<String> = state
            .chats
            .iter()
            .filter(|(_, chat)| chat.running && !chat.halted)
            .map(|(key, _)| key.clone())
            .collect();
        (running, state.noted.clone())
    };
    let keys: HashSet<String> = running.iter().map(|key| turn_key(key)).collect();
    let mut kept = noted.clone();
    for key in &noted {
        if keys.contains(key) {
            continue;
        }
        app.jobs.end(key);
        kept.remove(key);
    }
    for chat in &running {
        let job = turn_key(chat);
        if kept.contains(&job) && app.jobs.get(&job).is_some() {
            app.jobs.touch(&job);
        } else {
            let project = project_of(chat);
            let mut args = Map::new();
            args.insert("chat".into(), json!(chat));
            app.jobs.begin(
                "turn",
                project,
                args,
                if chat == project { "" } else { chat },
                Some("working"),
            );
            kept.insert(job);
        }
    }
    app.agent.state.lock().noted = kept;
}

/// Starts looking for stalled turns (once).
fn watch(app: &Arc<App>) {
    {
        let mut state = app.agent.state.lock();
        if state.watching {
            return;
        }
        state.watching = true;
    }
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        loop {
            let every = match weak.upgrade() {
                Some(app) => app.agent.timing().watch_every,
                None => return,
            };
            tokio::time::sleep(every).await;
            let Some(app) = weak.upgrade() else { return };
            if app.agent.state.lock().quitting {
                return;
            }
            check_stalls(&app);
            note_running(&app);
        }
    });
}

/// Ends every running turn that has gone quiet for the stall time: nothing from its agent (every message, tool call
/// and result it streams counts) and none of Edit's tools working for it (a tool call running, or one ended within
/// that time: an export or render the agent waits on keeps it alive). A turn past `longest` ends however busy.
pub fn check_stalls(app: &Arc<App>) {
    let timing = app.agent.timing();
    let running: Vec<(String, Duration, Option<Duration>)> = app
        .agent
        .state
        .lock()
        .chats
        .iter()
        .filter(|(_, chat)| chat.running)
        .map(|(key, chat)| {
            (
                key.clone(),
                chat.heard.elapsed(),
                chat.started.map(|at| at.elapsed()),
            )
        })
        .collect();
    for (key, heard, ran) in running {
        if ran.is_some_and(|ran| ran >= timing.longest) {
            diag::warn(
                "agent",
                &format!(
                    "{key}: the turn has run {}, Edit's longest; ending it",
                    diag::human(timing.longest.as_secs_f64() * 1000.0)
                ),
            );
            abandon(
                app,
                &key,
                &format!(
                    "This turn ran for {} hours, the longest Edit lets one run, so Edit ended it; send a message to carry on.",
                    timing.longest.as_secs() / 3600
                ),
            );
            continue;
        }
        let tools = app.mcp.tools_quiet(project_of(&key));
        let quiet = tools.map_or(heard, |tools| tools.min(heard));
        if quiet < timing.stall {
            continue;
        }
        diag::warn(
            "agent",
            &format!(
                "{key}: nothing from the agent or Edit's tools for {}; ending the turn",
                diag::human(quiet.as_secs_f64() * 1000.0)
            ),
        );
        abandon(
            app,
            &key,
            &format!(
                "The agent stopped answering (nothing for {} minutes), so Edit ended the turn; send a message to carry on.",
                timing.stall.as_secs() / 60
            ),
        );
    }
}

/// Edit is quitting: each running turn ends and says so, and Claude Code is closed. They stay noted as running, so
/// a restart carries them on.
pub fn shutdown(app: &Arc<App>, said: Option<&str>) {
    app.agent.support.close();
    note_running(app);
    let running: Vec<String> = {
        let mut state = app.agent.state.lock();
        state.quitting = true;
        let keys: Vec<String> = state
            .chats
            .iter()
            .filter(|(_, chat)| chat.running)
            .map(|(key, _)| key.clone())
            .collect();
        for key in &keys {
            if let Some(chat) = state.chats.get_mut(key) {
                chat.halted = true;
            }
        }
        keys
    };
    let minutes = jobs::TURN_RESUME_MS / 60_000;
    let words = said.map_or_else(
        || format!("Edit was closed during this turn. Back within {minutes} minutes (a restart), it carries on by itself; otherwise send a message to carry on."),
        str::to_owned,
    );
    for key in running {
        abandon(app, &key, &words);
    }
    let sessions: Vec<Running> = app
        .agent
        .state
        .lock()
        .queries
        .drain()
        .map(|(_, one)| one)
        .collect();
    for session in sessions {
        session.close();
    }
}

/// The chat a turn job was running in.
fn chat_of_job(job: &Job) -> String {
    job.args
        .get("chat")
        .and_then(Value::as_str)
        .map_or_else(|| job.project.clone(), str::to_owned)
}

/// The turn resumer: each turn the last run left running carries on, as a new turn of the same conversation.
pub fn resumers(app: &Arc<App>) -> Resumers {
    let weak: Weak<App> = Arc::downgrade(app);
    let resumer: Resumer = Arc::new(move |job: Job| {
        let weak = weak.clone();
        Box::pin(async move {
            let Some(app) = weak.upgrade() else {
                return Err(Resume::Gone("Edit is stopping".to_owned()));
            };
            resume_turn(&app, &job).await
        })
    });
    let mut out = HashMap::new();
    out.insert("turn".to_owned(), resumer);
    out
}

async fn resume_turn(app: &Arc<App>, job: &Job) -> Result<(), Resume> {
    let key = chat_of_job(job);
    if app.store.get(project_of(&key)).is_none() {
        return Err(Resume::Gone("the project is gone".to_owned()));
    }
    let away = now_ms().saturating_sub(job.updated_ms);
    if away > jobs::TURN_RESUME_MS {
        turn_lost(app, &key);
        return Err(Resume::Gone(format!(
            "Edit was away {}, not a restart",
            diag::human(f64::from(u32::try_from(away).unwrap_or(u32::MAX)))
        )));
    }
    ensure_loaded(app, &key).await;
    if app.agent.running(&key) {
        return Ok(());
    }
    diag::info(
        "agent",
        &format!("{key}: carrying on the turn the restart cut short"),
    );
    let updates: Vec<Entry> = {
        let mut state = app.agent.state.lock();
        chat_mut(&mut state, app, &key)
            .entries
            .iter()
            .filter(|one| {
                one.kind == "error"
                    && one.status.as_deref() != Some("done")
                    && one.text.starts_with("Edit was closed during this turn")
            })
            .map(|one| {
                let mut done = one.clone();
                done.status = Some("done".to_owned());
                done.detail = Some(one.detail.clone().unwrap_or_else(|| one.text.clone()));
                done.text = "Edit restarted; the agent carried on where it stopped.".to_owned();
                done
            })
            .collect()
    };
    for entry in updates {
        upsert(app, &key, entry);
    }
    let words = {
        let mut state = app.agent.state.lock();
        let entries = &chat_mut(&mut state, app, &key).entries;
        // The call it stopped in: the last thing it did, nothing said after it.
        let cut = entries
            .iter()
            .rev()
            .find(|one| matches!(one.kind.as_str(), "tool" | "assistant" | "user"))
            .filter(|one| one.kind == "tool");
        resumed_words(&app.platform.last_stop(), cut)
    };
    let app = Arc::clone(app);
    tokio::spawn(async move {
        if let Err(error) = send(&app, &key, &words, None, None, "", Vec::new()).await {
            diag::warn("agent", &format!("carrying on the turn in {key}: {error}"));
        }
    });
    Ok(())
}

/// A turn the last run left running that won't be carried on: its chat says so, and the person hears.
fn turn_lost(app: &Arc<App>, key: &str) {
    let root = project_of(key).to_owned();
    let Some(live) = app.store.get(&root) else {
        return;
    };
    let told = {
        let mut state = app.agent.state.lock();
        let chat = chat_mut(&mut state, app, key);
        if chat.running {
            return;
        }
        chat.entries.last().is_some_and(|last| {
            last.kind == "error"
                && last.status.as_deref() != Some("done")
                && (last.text == TURN_LOST
                    || last.text.starts_with("Edit was closed during this turn"))
        })
    };
    if !told {
        upsert(app, key, Entry::new(new_id("error"), "error", TURN_LOST));
        save(app, key);
    }
    if key != root {
        return;
    }
    let last = {
        let mut state = app.agent.state.lock();
        chat_mut(&mut state, app, key)
            .entries
            .last()
            .map(|one| one.id.clone())
            .unwrap_or_default()
    };
    let name = if live.project.name.is_empty() {
        "Untitled".to_owned()
    } else {
        live.project.name.clone()
    };
    app.platform.window.notify(crate::window::Notice {
        key: format!("agent:{root}:lost:{last}"),
        title: "The agent stopped".to_owned(),
        body: format!("{name}: {}", notice_line(TURN_LOST)),
        path: format!("/p/{root}"),
    });
}

/// The agents' start: a turn given up on says so, held messages re-armed, the model list freshened, the first
/// messages and the sessions' sweep begun.
pub fn attach(app: &Arc<App>) {
    let weak = Arc::downgrade(app);
    app.jobs.when_given_up("turn", move |job| {
        if let Some(app) = weak.upgrade() {
            turn_lost(&app, &chat_of_job(job));
        }
    });
    let held: Vec<(String, u64)> = app
        .agent
        .state
        .lock()
        .pending
        .iter()
        .filter_map(|(key, pending)| pending.until.map(|until| (key.clone(), until)))
        .collect();
    let after = app.agent.timing().plan_after_start;
    for (key, until) in held {
        let wait = Duration::from_millis(until.saturating_sub(now_ms())).max(after);
        plan_later(app, &key, until, wait);
    }
    app.agent.support.attach(app);
    crate::end_check::attach(app);
    freshen_models(app);
    first_prompt::start(app);
    wake::attach(app);
    pictures::start_pruning(app);
    sessions::start(app);
}

// ------------------------------------------------------------------------------------------- one-off questions

/// Asks a Claude model ("claude-…") one question through the person's Claude Code, outside any chat and with no
/// tools: text and images (`{type: "image", data, mime}`) in, its answer out, held to `schema` when given.
pub async fn ask(
    app: &Arc<App>,
    model: &str,
    effort: &str,
    instructions: &str,
    input: &[Value],
    schema: Option<Value>,
    time: Duration,
) -> Result<String, String> {
    if !model.starts_with("claude-") {
        return Err(format!(
            "{model} isn't a Claude model: Edit asks Claude only"
        ));
    }
    let mut texts = Vec::new();
    let mut images = Vec::new();
    for item in input {
        match (
            item.get("type").and_then(Value::as_str),
            item.get("text").and_then(Value::as_str),
            item.get("data").and_then(Value::as_str),
        ) {
            (Some("text"), Some(text), _) => texts.push(text.to_owned()),
            (Some("image"), _, Some(data)) => images.push((
                data.to_owned(),
                item.get("mime")
                    .and_then(Value::as_str)
                    .unwrap_or("image/jpeg")
                    .to_owned(),
            )),
            _ => {
                return Err(format!(
                    "{model} through Claude Code takes text and images (base64 data) only"
                ))
            }
        }
    }
    let found = binary(app)
        .await
        .ok_or_else(|| claude::NOT_INSTALLED.to_owned())?;
    let workspace = app.agent.workspace();
    let shape = schema.filter(Value::is_object);
    let asked = claude::Ask {
        model: model.to_owned(),
        effort: effort.to_owned(),
        instructions: instructions.to_owned(),
        text: texts.join("\n\n"),
        schema: shape,
        time,
        pictures: images,
    };
    let slot = app.platform.memory.claude_turn(model).await;
    let (answer, result) = claude::ask(&found, &workspace, &asked).await;
    drop(slot);
    if let Some(total) = result
        .as_ref()
        .and_then(|result| result.get("total_cost_usd"))
        .and_then(Value::as_f64)
    {
        let home = app.store.home().to_path_buf();
        let label = format!("ask {model}");
        let ms = result
            .as_ref()
            .and_then(|result| result.get("duration_ms"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let _ = tokio::task::spawn_blocking(move || {
            plan::record(&home, &label, total, now_ms(), ms, None)
        })
        .await;
    }
    answer
}

// ---------------------------------------------------------------------------------- slots and waits (state)

impl Agents {
    /// A turn of `project` waits on work it doesn't do itself (renders, an export): its slot is lent meanwhile.
    pub fn wait_began(&self, project: &str) {
        *self
            .state
            .lock()
            .waits
            .entry(project.to_owned())
            .or_default() += 1;
    }

    pub fn wait_ended(&self, project: &str) {
        let mut state = self.state.lock();
        let left = state
            .waits
            .get(project)
            .copied()
            .unwrap_or(1)
            .saturating_sub(1);
        if left == 0 {
            state.waits.remove(project);
        } else {
            state.waits.insert(project.to_owned(), left);
        }
    }

    /// Whether `project`'s turn is blocked now on work it waits for.
    pub fn waits_now(&self, project: &str) -> bool {
        self.state.lock().waits.contains_key(project)
    }

    fn take_slot_ticket(&self, project: &str) -> u64 {
        let mut state = self.state.lock();
        state.next_slot += 1;
        let ticket = state.next_slot;
        state.slots.insert(ticket, project.to_owned());
        ticket
    }

    fn release_slot(&self, ticket: u64) {
        self.state.lock().slots.remove(&ticket);
    }

    fn slots_taken(&self) -> Vec<String> {
        self.state.lock().slots.values().cloned().collect()
    }

    /// Notes a send id as being taken now; false when one is already.
    pub fn take_send_id(&self, key: &str) -> bool {
        self.state.lock().sending_ids.insert(key.to_owned())
    }

    pub fn drop_send_id(&self, key: &str) {
        self.state.lock().sending_ids.remove(key);
    }

    /// The answer for a message already in chat `key` by its send id: `Some(queued or null)`, `None` when not there.
    pub fn sent_before(&self, key: &str, send_id: &str) -> Option<Option<Value>> {
        let state = self.state.lock();
        let chat = state.chats.get(key)?;
        if let Some(queued) = chat
            .queue
            .iter()
            .find(|one| one.send_id.as_deref() == Some(send_id))
        {
            return Some(Some(serde_json::to_value(queued).unwrap_or(Value::Null)));
        }
        chat.entries
            .iter()
            .any(|one| one.send_id.as_deref() == Some(send_id))
            .then_some(None)
    }

    fn first_held(&self) -> HashMap<String, String> {
        self.state.lock().first_held.clone()
    }
}

/// Runs `work`, a wait of `project`'s turn on work it doesn't do itself, its agent slot lent meanwhile.
pub async fn while_waiting<T>(
    app: &App,
    project: &str,
    work: impl std::future::Future<Output = T>,
) -> T {
    struct Waiting<'a>(&'a App, &'a str);
    impl Drop for Waiting<'_> {
        fn drop(&mut self) {
            self.0.agent.wait_ended(self.1);
            self.0.scheduler.wake();
        }
    }
    app.agent.wait_began(project);
    let _waiting = Waiting(app, project);
    app.scheduler.wake();
    work.await
}

/// The pending messages as kept (tests).
pub fn pending_chats(app: &App) -> Vec<String> {
    app.agent
        .state
        .lock()
        .pending
        .iter()
        .map(|(key, _)| key.clone())
        .collect()
}

/// Only a completed turn the person started is eligible for an automatic
/// follow-up. The generation also protects against a new turn during the audit.
pub(crate) fn check_generation(app: &App, id: &str) -> Option<u64> {
    let state = app.agent.state.lock();
    let chat = state.chats.get(id)?;
    if state.quitting
        || busy(&state, id)
        || chat.halted
        || !chat.queue.is_empty()
        || chat
            .entries
            .last()
            .is_some_and(|e| e.kind == "error" && e.status.as_deref() != Some("done"))
    {
        return None;
    }
    let user = chat.entries.iter().rev().find(|e| e.kind == "user")?;
    (user.by.as_deref() != Some("edit") && !user.text.starts_with(EDIT_EVENT))
        .then_some(chat.generation)
}

/// A queued turn continues the same changes, so keep the original snapshot. So does one a wake starts.
pub(crate) fn work_continues(app: &App, id: &str) -> bool {
    if wake::pending(app, id) {
        return true;
    }
    let state = app.agent.state.lock();
    busy(&state, id)
        || state
            .chats
            .get(id)
            .is_some_and(|chat| !chat.queue.is_empty() && !chat.halted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_carried_on_is_told_why_edit_restarted_and_what_it_was_doing() {
        let mut call = Entry::new("t1".to_owned(), "tool", "m3, 12 to 40 s");
        call.tool = Some("clean_footage".to_owned());
        let said = resumed_words("it updated to nightly-9", Some(&call));
        assert!(
            said.contains("Edit restarted while you were working, which cut your last turn off (it updated to nightly-9); your last tool call was clean_footage m3, 12 to 40 s: see whether it finished"),
            "{said}"
        );
        let said = resumed_words("", None);
        assert!(
            said.contains(
                "cut your last turn off; your last tool call may not have finished. Carry on"
            ),
            "{said}"
        );
    }
}
