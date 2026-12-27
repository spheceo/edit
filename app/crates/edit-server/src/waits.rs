//! `edit wait` and `edit wait … --detach` on the server (apps/server/src/waits.ts, #38): nobody polls Edit to learn
//! that something is done. The routes are in routes/waits.rs:
//!
//!   GET  /api/wait?what=&project=&script=&task=&job=&effect=&since=&send=   one thing waited on, as NDJSON: `{hello}`, its
//!        state as it changes (`{status}`), the warnings and errors around it (`{event}`), then one `{end}` (done,
//!        failed or none); `{beat}` after 15 s of quiet
//!   GET  /api/watches · POST /api/watches · DELETE /api/watches/{id}   the same wait held here: the shell returns, and
//!        the desktop is told when it ends; kept in `<home>/watches.json`, looked at every 10 s and as events come
//!
//! A wait reads the state itself (`check`), never only the events: a client that attaches after the thing ended, or
//! comes back after a restart, gets its outcome. It ends as failed as soon as the thing fails, waits on something it
//! can't get (the job table's `waiting`, other than its turn at the encoder), or nothing has moved for 15 minutes.
//!
//! An agent's turn is read from the agent here (`turn_now`); with `send` (`edit do --wait`'s message id, #195) the
//! turn waited on is that message's own, queued behind another or not.
//! `connect` links waits to the same live state as the project, script and review routes.

mod live;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::broadcast::error::RecvError;

use crate::events::{EditEvent, Severity};
use crate::files::now_ms;
use crate::jobs::{self, key_of, Job, State, Until};
use crate::App;

/// What a wait can be on.
pub const WHATS: [&str; 14] = [
    "render", "renders", "export", "review", "full", "task", "agent", "notes", "feedback", "idle",
    "import", "script", "clean", "job",
];

/// Default quiet period for `edit wait feedback` (30 minutes of no new reviewer comments or replies).
pub const DEFAULT_FEEDBACK_IDLE_MS: f64 = 30.0 * 60_000.0;
/// Work that ended this long before the wait began still counts as the one waited on (`edit export` then `edit wait`).
const RECENT_MS: u64 = 10 * 60_000;
/// How long a wait goes on not being able to tell before it ends as failed.
const UNTELLABLE_MS: u64 = 3 * 60_000;
/// A review's cloud versions are read at most this often per project.
const VERSIONS_FOR_MS: u64 = 15_000;
/// After this long with no share or upload moving anywhere, `full` stops waiting for one (#166).
const HANDOFF_GRACE_MS: u64 = 30_000;
/// This computer, as the refusals say it.
pub const THE_MACHINE: &str = if cfg!(target_os = "macos") {
    "the Mac"
} else {
    "the PC"
};

fn lenient_ms<'de, D: Deserializer<'de>>(from: D) -> Result<u64, D::Error> {
    Ok(Value::deserialize(from)?
        .as_f64()
        .filter(|ms| ms.is_finite() && *ms > 0.0)
        .map_or(0, |ms| ms as u64))
}

fn lenient_ms_opt<'de, D: Deserializer<'de>>(from: D) -> Result<Option<u64>, D::Error> {
    Ok(Value::deserialize(from)?
        .as_f64()
        .filter(|ms| ms.is_finite() && *ms > 0.0)
        .map(|ms| ms as u64))
}

/// What's waited on (waits.ts `Spec`), as watches.json keeps it.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct Spec {
    pub what: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// A script's id (`script`, and `notes`/`feedback` on a script).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// A row `edit jobs` lists, by its key (`job`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<String>,
    /// Quiet (ms) after the last reviewer comment or reply before `notes`/`feedback` is done (0: at once).
    #[serde(default, rename = "idleMs", skip_serializing_if = "Option::is_none")]
    pub idle_ms: Option<f64>,
    /// `notes`/`feedback`: also count open reviewer notes from before `since`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open: bool,
    /// When the wait began (ms).
    #[serde(default, deserialize_with = "lenient_ms")]
    pub since: u64,
    /// `agent`: the id the message was sent with (`edit do --wait`, #195): its own turn is the one waited on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send: Option<String>,
}

/// Where a wait stands.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum OutcomeState {
    /// Still to come.
    Pending,
    Done,
    /// Failed, or stalled.
    Failed,
    /// Nothing there to wait on.
    None,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Outcome {
    pub state: OutcomeState,
    pub line: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl Outcome {
    fn new(state: OutcomeState, line: impl Into<String>) -> Self {
        Self {
            state,
            line: line.into(),
            data: None,
        }
    }

    pub fn pending(line: impl Into<String>) -> Self {
        Self::new(OutcomeState::Pending, line)
    }

    pub fn done(line: impl Into<String>) -> Self {
        Self::new(OutcomeState::Done, line)
    }

    pub fn failed(line: impl Into<String>) -> Self {
        Self::new(OutcomeState::Failed, line)
    }

    pub fn none(line: impl Into<String>) -> Self {
        Self::new(OutcomeState::None, line)
    }

    pub fn with(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
}

// ---------------------------------------------------------------- what other areas tell

/// An effect's render on a project's timeline.
#[derive(Clone, Debug, Default)]
pub struct RenderState {
    pub name: String,
    /// Where its render is (`None`: not queued or running).
    pub state: Option<String>,
    /// What plays and exports is current.
    pub fresh: bool,
    pub note: Option<String>,
}

/// One version of a review page, as the cloud has it.
#[derive(Clone, Debug, Default)]
pub struct Version {
    pub n: u64,
    pub deleted: bool,
    pub meta: Map<String, Value>,
}

/// A project's review page, as the cloud has it.
#[derive(Clone, Debug, Default)]
pub struct CloudReview {
    pub versions: Option<Vec<Version>>,
    pub url: Option<String>,
}

/// A reviewer's note or reply, or the app's.
#[derive(Clone, Debug, Default)]
pub struct Note {
    pub id: String,
    pub parent_id: Option<String>,
    pub status: String,
    pub from_app: bool,
    pub author: String,
    pub text: String,
    pub created_at: u64,
    pub updated_at: u64,
}

/// A project's or a script's review notes.
#[derive(Clone, Debug, Default)]
pub struct Notes {
    pub has_review: bool,
    pub url: Option<String>,
    pub items: Vec<Note>,
}

/// A file going up.
#[derive(Clone, Debug, Default)]
pub struct Upload {
    pub done: u64,
    pub total: u64,
    pub left_ms: Option<u64>,
}

/// A project's review link here: its url and newest version.
#[derive(Clone, Debug, Default)]
pub struct Shared {
    pub url: Option<String>,
    pub newest: Option<u64>,
}

/// Keep the app alive only for a check, never through its own wait registry.
pub fn connect(app: &Arc<App>) {
    app.waits
        .use_others(Arc::new(live::Live(Arc::downgrade(app))));
}

/// Live work observed by waits. Tests can supply just the pieces they exercise.
pub trait Others: Send + Sync {
    fn render_states(&self, _project: &str) -> Vec<RenderState> {
        Vec::new()
    }
    /// Projects with an effect's render under way.
    fn rendering_projects(&self) -> Vec<String> {
        Vec::new()
    }
    fn rendering_line(&self, _project: &str, _names: &[String]) -> Option<String> {
        None
    }
    /// Starts the waiting renders that aren't queued or running.
    fn ensure_rendering(&self, _project: &str, _effect: Option<&str>) -> Result<(), String> {
        Ok(())
    }
    /// Effects drawing now, in words (for `idle`).
    fn drawing(&self) -> Vec<String> {
        Vec::new()
    }
    /// What an export or share of the project still waits on of its graphics before it starts: its line and data.
    fn graphics(&self, _project: &str) -> Option<(String, Value)> {
        None
    }
    /// The review page's versions in the cloud. `Err`: it can't be told now.
    fn cloud_review(&self, _project: &str) -> Result<Option<CloudReview>, String> {
        Ok(None)
    }
    /// A share's own word for where it is.
    fn share_line(&self, _project: &str) -> Option<String> {
        None
    }
    fn shared(&self, _project: &str) -> Option<Shared> {
        None
    }
    /// The project's full-quality file going up from here.
    fn upload(&self, _project: &str) -> Option<Upload> {
        None
    }
    /// The notes on a project's or script's review. `Err`: the outcome at once (no such script).
    fn notes(&self, spec: &Spec) -> Result<Notes, Outcome> {
        match &spec.script {
            Some(script) => Err(Outcome::none(format!("no script {script}"))),
            None => Ok(Notes::default()),
        }
    }
    /// A script's import, build or share.
    fn script(&self, spec: &Spec) -> Outcome {
        let id = spec
            .script
            .as_deref()
            .or(spec.project.as_deref())
            .unwrap_or("");
        Outcome::none(format!("no script {id} (edit scripts lists them)"))
    }
    fn script_title(&self, _script: &str) -> Option<String> {
        None
    }
    /// A project's import as `edit new --wait` waits on it (`None`: none known here).
    fn import(&self, _project: &str) -> Option<Outcome> {
        None
    }
    /// Other work running here, in words (for `idle`).
    fn running(&self) -> Vec<String> {
        Vec::new()
    }
}

struct Nothing;
impl Others for Nothing {}

/// What timing tests change.
pub struct Timing {
    /// How often a wait looks again with no event to wake it.
    pub look_ms: AtomicU64,
    /// A line sent with nothing else to say, so a client knows the server is there.
    pub beat_ms: AtomicU64,
    /// How often the watches held here are looked at.
    pub watch_ms: AtomicU64,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            look_ms: AtomicU64::new(3_000),
            beat_ms: AtomicU64::new(15_000),
            watch_ms: AtomicU64::new(10_000),
        }
    }
}

/// The waits' side of an Edit (`App.waits`).
pub struct Waits {
    others: RwLock<Arc<dyn Others>>,
    /// When this run started: a table row running from before it is its resumer's (`idle`).
    started_ms: u64,
    versions_seen: Mutex<HashMap<String, (u64, CloudReview)>>,
    uploads: Mutex<HashMap<String, live::UploadMeter>>,
    /// Watches being looked at now, and each one's first moment it couldn't tell.
    looking: Mutex<HashSet<String>>,
    untellable: Mutex<HashMap<String, Option<u64>>>,
    pub timing: Timing,
}

impl Default for Waits {
    fn default() -> Self {
        Self {
            others: RwLock::new(Arc::new(Nothing)),
            started_ms: now_ms(),
            versions_seen: Mutex::new(HashMap::new()),
            uploads: Mutex::default(),
            looking: Mutex::new(HashSet::new()),
            untellable: Mutex::new(HashMap::new()),
            timing: Timing::default(),
        }
    }
}

fn get(value: &AtomicU64) -> u64 {
    value.load(Ordering::Relaxed)
}

fn chars(text: &str, most: usize) -> String {
    text.chars().take(most).collect()
}

/// Runs of white space as one space.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// "about 20 s", "about 4 min" (progress.ts `about`).
pub fn about(ms: u64) -> String {
    if ms < 60_000 {
        let fives = ((ms as f64 / 5000.0).round() as u64 * 5).max(5);
        return format!("about {fives} s");
    }
    format!("about {} min", (ms as f64 / 60_000.0).round())
}

fn size_of(bytes: u64) -> String {
    if bytes as f64 >= 1e9 {
        format!("{:.1} GB", bytes as f64 / 1e9)
    } else {
        format!("{} MB", (bytes as f64 / 1e6).round())
    }
}

/// "30m", "1h 15m", "45s".
fn quiet_words(ms: u64) -> String {
    let seconds = (ms as f64 / 1000.0).round() as u64;
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let minutes = (seconds as f64 / 60.0).round() as u64;
    if minutes < 60 {
        return format!("{minutes}m");
    }
    match minutes % 60 {
        0 => format!("{}h", minutes / 60),
        rest => format!("{}h {rest}m", minutes / 60),
    }
}

/// Effect names in a wait's line: a few in full, then a count instead of a line of dozens (#177).
pub fn effect_names(names: &[String]) -> String {
    if names.len() <= 5 {
        return names.join(", ");
    }
    format!(
        "{} and {} more ({} effects)",
        names.iter().take(3).cloned().collect::<Vec<_>>().join(", "),
        names.len() - 3,
        names.len()
    )
}

impl Waits {
    /// What the other areas tell from now on.
    pub fn use_others(&self, others: Arc<dyn Others>) {
        *self.others.write() = others;
    }

    pub fn others(&self) -> Arc<dyn Others> {
        Arc::clone(&self.others.read())
    }

    /// A review's versions as the cloud has them, read at most once in 15 s per project.
    fn cloud_versions(&self, project: &str) -> Result<CloudReview, String> {
        let now = now_ms();
        if let Some((at, seen)) = self.versions_seen.lock().get(project) {
            if now.saturating_sub(*at) < VERSIONS_FOR_MS {
                return Ok(seen.clone());
            }
        }
        let seen = self.others().cloud_review(project)?.unwrap_or_default();
        self.versions_seen
            .lock()
            .insert(project.to_owned(), (now, seen.clone()));
        Ok(seen)
    }
}

/// A project's agent here (agent/mod.rs, in this server since S6b): working, or how its last turn ended. With `since`
/// (a wait's start), a last turn begun more than `RECENT_MS` before it, or none at all, isn't the one waited on.
/// With `send` (`edit do --wait`'s message id, #195), the turn waited on is that message's own: queued behind a turn
/// already running, about to start, running, or ended; never the turn before it.
pub fn turn_now(app: &App, project: &str, since: Option<u64>, send: Option<&str>) -> Outcome {
    let view = crate::agent::turn_view(app, project, send);
    if send.is_some() {
        if let Some(ahead) = view.queued {
            return Outcome::pending(if ahead == 0 {
                "its message is queued: it goes once the agent's turn now ends".to_owned()
            } else {
                format!(
                    "its message is queued: {ahead} message{} before it",
                    if ahead == 1 { "" } else { "s" }
                )
            });
        }
        if view.starting && view.entries.is_empty() {
            return Outcome::pending("its message's turn is starting");
        }
        if !view.found {
            return Outcome::none(
                "its message isn't queued or in the chat any more (taken out of the queue, or the agent was stopped)",
            );
        }
    }
    if view.running {
        let status = crate::agent::slots::turn_status(app, project);
        let line = crate::agent::slots::working_line(
            status.get("since").and_then(Value::as_u64),
            status.get("last").and_then(Value::as_str),
            status.get("waiting").and_then(Value::as_bool) == Some(true),
            now_ms(),
        );
        return Outcome::pending(format!("the agent is {line}"));
    }
    let entries = &view.entries;
    if let Some((was, asked)) = crate::agent::wake::waiting(app, project) {
        if send.is_none() || entries.iter().any(|entry| entry.id == asked) {
            return Outcome::pending(format!("the agent goes on once this is over: {was}"));
        }
    }
    let asked = entries.iter().rposition(|entry| entry.kind == "user");
    if let (None, Some(since)) = (send, since) {
        let old = asked
            .and_then(|at| entries.get(at))
            .is_none_or(|entry| entry.at < since.saturating_sub(RECENT_MS));
        if old {
            return Outcome::none(
                "no agent turn of it is running or just ended (edit do starts one)",
            );
        }
    }
    let after = entries
        .get(asked.map_or(0, |at| at + 1)..)
        .unwrap_or_default();
    let error = after.iter().rposition(|entry| entry.kind == "error");
    let said = after
        .iter()
        .rposition(|entry| entry.kind == "assistant" || entry.kind == "text");
    if let Some(error) = error {
        if said.is_none_or(|said| error > said) {
            let text = after.get(error).map_or("", |entry| entry.text.as_str());
            return Outcome::failed(format!(
                "the agent's turn ended with an error: {}",
                chars(text, 300)
            ));
        }
    }
    let text = said
        .and_then(|at| after.get(at))
        .map(|entry| entry.text.clone())
        .filter(|text| !text.is_empty());
    let line = match text.as_deref() {
        Some(text) => format!("the agent's turn ended: {}", chars(&one_line(text), 400)),
        None => "the agent isn't working on it".to_owned(),
    };
    Outcome::done(line).with(json!({ "said": text }))
}

/// A new project's first message still to go: `Some(None)` waits for its import, `Some(Some(why))` for an agent slot.
fn first_message_waits(app: &App, project: &str) -> Option<Option<String>> {
    crate::agent::first_prompt::waiting_all(app)
        .into_iter()
        .find(|(one, _, _)| one == project)
        .map(|(_, _, why)| why)
}

// ---------------------------------------------------------------- checks

/// A table row stopped short (`waiting` on something other than its turn at the encoder), failed, or still for 15
/// minutes: what a wait ends on.
fn stalled(app: &App, job: Option<&Job>, what: &str) -> Option<Outcome> {
    let job = job?;
    let now = now_ms();
    if job.state == State::Waiting && job.until != Some(Until::Encoder) {
        let why = job.why.as_deref().or(job.step.as_deref()).unwrap_or("?");
        let again = job
            .retry_at
            .filter(|at| *at > 0)
            .map_or_else(String::new, |at| {
                format!(" (tried again by itself at {})", crate::events::clock(at))
            });
        return Some(
            Outcome::failed(format!("{what} is waiting: {why}{again}"))
                .with(json!({ "job": job.key, "why": job.why })),
        );
    }
    if job.state == State::GivenUp {
        return Some(
            Outcome::failed(format!(
                "{what} was given up: {}",
                job.given_up.as_deref().unwrap_or("?")
            ))
            .with(json!({"job":job.key})),
        );
    }
    if job.state == State::Failed {
        return Some(
            Outcome::failed(format!(
                "{what} failed: {}",
                job.error.as_deref().unwrap_or("?")
            ))
            .with(json!({ "job": job.key })),
        );
    }
    let still = get(&app.jobs.timing.still_ms);
    if job.state == State::Running && now.saturating_sub(job.updated_ms) > still {
        let at = job
            .step
            .as_ref()
            .map_or_else(String::new, |step| format!(" (at {step})"));
        return Some(
            Outcome::failed(format!(
                "{what} has stalled: nothing moved for {} min{at}",
                (now.saturating_sub(job.updated_ms) as f64 / 60_000.0).round()
            ))
            .with(json!({ "job": job.key })),
        );
    }
    None
}

/// `stalled`, unless it's a failure from before the wait began (by more than `RECENT_MS`).
fn stalled_since(app: &App, job: Option<&Job>, what: &str, since: u64) -> Option<Outcome> {
    let stop = stalled(app, job, what)?;
    let old_failure = job.is_some_and(|job| {
        matches!(job.state, State::Failed | State::GivenUp)
            && job.updated_ms < since.saturating_sub(RECENT_MS)
    });
    (!old_failure).then_some(stop)
}

/// A live row's share done and seconds left, where it measures them.
fn progress_of(job: &Job) -> (Option<f64>, Option<jobs::ChunkProgress>) {
    let now = jobs::chunk_progress(job, now_ms());
    let share = job
        .args
        .get("percent")
        .and_then(Value::as_f64)
        .map(|percent| percent / 100.0)
        .or_else(|| now.as_ref().map(|now| now.fraction));
    (share, now)
}

/// A live row in words: where it is, how far, and its time left at its own measured pace.
fn job_line(job: &Job, what: &str) -> String {
    let (share, now) = progress_of(job);
    let at = if job.state == State::Queued {
        "queued".to_owned()
    } else {
        job.step
            .clone()
            .unwrap_or_else(|| job.state.name().to_owned())
    };
    let share = share.map_or_else(String::new, |share| {
        format!(" {}%", (share * 100.0).round())
    });
    let chunks = now
        .as_ref()
        .and_then(|now| now.chunks)
        .map_or_else(String::new, |(done, total)| {
            format!(", {done} of {total} chunks")
        });
    let left = now
        .as_ref()
        .and_then(|now| now.eta_s)
        .map_or_else(String::new, |eta| format!(" · {} left", about(eta * 1000)));
    format!("{what}: {at}{share}{chunks}{left}")
}

fn job_data(job: &Job) -> Value {
    let (share, now) = progress_of(job);
    let mut data = json!({ "job": job.key });
    if let Some(map) = data.as_object_mut() {
        if let Some(share) = share {
            map.insert("progress".to_owned(), json!(share));
        }
        if let Some(eta) = now.and_then(|now| now.eta_s) {
            map.insert("eta_s".to_owned(), json!(eta));
        }
    }
    data
}

/// Review feedback on a project or a script. With `idle_ms` (30 min for `feedback` by default), it waits until
/// a reviewer's open note is there and nothing new has come for that long (overnight work).
pub fn check_feedback(app: &App, spec: &Spec, now: u64) -> Outcome {
    let idle_ms = spec.idle_ms.unwrap_or(if spec.what == "feedback" {
        DEFAULT_FEEDBACK_IDLE_MS
    } else {
        0.0
    });
    let idle = idle_ms.max(0.0) as u64;
    let notes = match app.waits.others().notes(spec) {
        Ok(notes) => notes,
        Err(outcome) => return outcome,
    };
    let reviewer: Vec<&Note> = notes.items.iter().filter(|note| !note.from_app).collect();
    // Any reviewer reply since `since` counts as fresh activity on its thread too.
    let fresh_parents: HashSet<&str> = reviewer
        .iter()
        .filter(|note| note.created_at >= spec.since)
        .filter_map(|note| note.parent_id.as_deref())
        .collect();
    let roots: Vec<&Note> = reviewer
        .iter()
        .copied()
        .filter(|note| {
            note.parent_id.is_none()
                && note.status == "open"
                && (spec.open
                    || note.created_at >= spec.since
                    || fresh_parents.contains(note.id.as_str()))
        })
        .collect();
    if roots.is_empty() {
        if !notes.has_review {
            return Outcome::none(if spec.script.is_some() {
                "that script has no review link yet (edit script share makes one)"
            } else {
                "it has no review link here (edit export --review makes one)"
            });
        }
        return Outcome::pending(if idle > 0 {
            format!(
                "waiting for feedback (will wait {} of quiet after the last comment)",
                quiet_words(idle)
            )
        } else {
            "no new notes yet (Edit looks every 2 minutes)".to_owned()
        });
    }
    let root_ids: HashSet<&str> = roots.iter().map(|note| note.id.as_str()).collect();
    let last_at = reviewer
        .iter()
        .filter(|note| {
            root_ids.contains(note.id.as_str())
                || note
                    .parent_id
                    .as_deref()
                    .is_some_and(|parent| root_ids.contains(parent))
                || note.created_at >= spec.since
        })
        .map(|note| note.created_at.max(note.updated_at))
        .max()
        .unwrap_or(0);
    let mut authors: Vec<&str> = Vec::new();
    for note in &roots {
        if !authors.contains(&note.author.as_str()) {
            authors.push(note.author.as_str());
        }
    }
    let named: Vec<&str> = authors
        .iter()
        .copied()
        .filter(|one| !one.is_empty())
        .collect();
    let who = if named.is_empty() {
        "reviewer".to_owned()
    } else {
        named.join(", ")
    };
    let quiet = now.saturating_sub(last_at);
    let count = roots.len();
    let plural = if count == 1 { "" } else { "s" };
    let ids: Vec<&str> = roots.iter().map(|note| note.id.as_str()).collect();
    if idle > 0 && quiet < idle {
        let left = idle - quiet;
        return Outcome::pending(format!(
            "{count} note{plural} from {who} (last {} ago); waiting {} more of quiet",
            quiet_words(quiet),
            quiet_words(left)
        ))
        .with(json!({ "notes": ids, "count": count, "lastAt": last_at, "quietMs": quiet, "remainingMs": left, "url": notes.url }));
    }
    let first = roots
        .first()
        .map_or_else(String::new, |note| chars(&one_line(&note.text), 200));
    Outcome::done(format!(
        "{count} {} note{plural} from {who}{}: “{first}”{}",
        if spec.open { "open" } else { "new" },
        if idle > 0 {
            format!(" (quiet {})", quiet_words(quiet))
        } else {
            String::new()
        },
        if count > 1 { " …" } else { "" }
    ))
    .with(json!({ "notes": ids, "count": count, "authors": authors, "lastAt": last_at, "quietMs": quiet, "url": notes.url }))
}

fn failed_render(state: Option<&str>) -> bool {
    state.is_some_and(|state| {
        state.starts_with("its render failed") || state.starts_with("not made yet")
    })
}

/// One project's effect renders (`render`): all of them, or one by name.
fn render_project(app: &App, project: &str, effect: Option<&str>, start: bool) -> Outcome {
    let others = app.waits.others();
    let all = others.render_states(project);
    let mine: Vec<&RenderState> = all
        .iter()
        .filter(|one| effect.is_none_or(|effect| one.name == effect))
        .collect();
    if let (Some(effect), true) = (effect, mine.is_empty()) {
        return Outcome::none(format!("the {effect} effect isn't on the timeline"));
    }
    if mine.is_empty() {
        return Outcome::done("no effects on the timeline to render");
    }
    if let Some(failed) = mine.iter().find(|one| failed_render(one.state.as_deref())) {
        return Outcome::failed(format!(
            "{}: {}",
            failed.name,
            failed.state.as_deref().unwrap_or("")
        ))
        .with(json!({ "effect": failed.name }));
    }
    let names = |list: &[&RenderState]| list.iter().map(|one| one.name.clone()).collect::<Vec<_>>();
    if mine.iter().all(|one| one.fresh) {
        // A forced redraw leaves the render current while its replacement draws (#147): a wait on the render follows it.
        let active: Vec<&RenderState> = mine
            .iter()
            .copied()
            .filter(|one| one.state.is_some() && !failed_render(one.state.as_deref()))
            .collect();
        if !active.is_empty() {
            let active_names = names(&active);
            let line = others
                .rendering_line(project, &active_names)
                .unwrap_or_else(|| format!("{} rendering again", effect_names(&active_names)));
            return Outcome::pending(line).with(json!({ "count": active.len() }));
        }
        let notes: Vec<String> = mine
            .iter()
            .filter_map(|one| {
                one.note
                    .as_ref()
                    .map(|note| format!("{}: {note}", one.name))
            })
            .collect();
        let mut data = json!({ "effects": names(&mine) });
        if let (false, Some(map)) = (notes.is_empty(), data.as_object_mut()) {
            map.insert("notes".to_owned(), json!(notes));
        }
        return Outcome::done(format!(
            "{} rendered: what plays and exports is current{}",
            effect_names(&names(&mine)),
            if notes.is_empty() {
                String::new()
            } else {
                format!(" ({})", notes.join("; "))
            }
        ))
        .with(data);
    }
    let waiting: Vec<&RenderState> = mine.iter().copied().filter(|one| !one.fresh).collect();
    // Starts any waiting render that isn't queued or running, so a wait never sits idle (#53).
    if start && waiting.iter().any(|one| one.state.is_none()) {
        if let Err(why) = others.ensure_rendering(project, effect) {
            return Outcome::failed(why);
        }
    }
    let waiting_names = names(&waiting);
    let line = others
        .rendering_line(project, &waiting_names)
        .unwrap_or_else(|| format!("{} waiting to render", effect_names(&waiting_names)));
    Outcome::pending(line).with(json!({ "count": waiting.len() }))
}

/// How far back a project's last change makes it worth looking at for stale effects.
const RENDER_SCAN_RECENT_MS: u64 = 3 * 86_400_000;

/// Every project's effect renders (`renders`): done only when none is stale or under way.
fn renders_everywhere(app: &App, now: u64) -> Outcome {
    let active: Vec<String> = app.waits.others().rendering_projects();
    let mut rows: Vec<(String, String)> = app
        .store
        .visible()
        .into_iter()
        .filter(|one| {
            active.contains(&one.id) || now.saturating_sub(one.modified_ms) < RENDER_SCAN_RECENT_MS
        })
        .map(|one| (one.id, one.name))
        .collect();
    for id in &active {
        if !rows.iter().any(|(one, _)| one == id) {
            rows.push((id.clone(), id.clone()));
        }
    }
    let mut pending = Vec::new();
    let mut failed = Vec::new();
    let mut effects = 0;
    for (id, name) in &rows {
        let outcome = render_project(app, id, None, false);
        match outcome.state {
            OutcomeState::Failed => failed.push(format!("{name}: {}", outcome.line)),
            OutcomeState::Pending => {
                effects += outcome
                    .data
                    .as_ref()
                    .and_then(|data| data.get("count"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                pending.push(format!("{name}: {}", outcome.line));
            }
            _ => {}
        }
    }
    if let Some(first) = failed.first() {
        return Outcome::failed(first.clone()).with(json!({ "failed": failed }));
    }
    if pending.is_empty() {
        return Outcome::done(if rows.is_empty() {
            "no projects here to render"
        } else {
            "every project's effects are rendered"
        });
    }
    let shown = pending
        .iter()
        .take(3)
        .cloned()
        .collect::<Vec<_>>()
        .join("; ");
    let more = if pending.len() > 3 {
        format!("; and {} more", pending.len() - 3)
    } else {
        String::new()
    };
    Outcome::pending(format!(
        "{effects} effect{} rendering or queued in {} project{}: {shown}{more}",
        if effects == 1 { "" } else { "s" },
        pending.len(),
        if pending.len() == 1 { "" } else { "s" }
    ))
    .with(json!({ "projects": pending.len(), "effects": effects }))
}

/// What runs on this computer now, in a word each (busy.ts `runningNow`).
pub fn running_now(app: &App) -> Vec<String> {
    let mut said: Vec<String> = Vec::new();
    if app
        .cloud_media
        .importing
        .load(std::sync::atomic::Ordering::Acquire)
        > 0
    {
        said.push("an import".to_owned());
    }
    if !app.exports.running().is_empty() {
        said.push("an export".to_owned());
    }
    let table = app.jobs.list();
    let shares = table
        .iter()
        .filter(|job| job.kind == "share" && matches!(job.state, State::Running | State::Queued))
        .count();
    match shares {
        0 => {}
        1 => said.push("a share".to_owned()),
        many => said.push(format!("{many} shares")),
    }
    said.extend(app.waits.others().running());
    // What the table holds as running, written by this run (one from before a restart is its resumer's to start).
    for job in &table {
        if job.state != State::Running || job.updated_ms < app.waits.started_ms {
            continue;
        }
        if let Some(word) = busy_word(&job.kind) {
            said.push(word.to_owned());
        }
    }
    let mut seen = HashSet::new();
    said.retain(|one| !one.is_empty() && seen.insert(one.clone()));
    said
}

/// Each kind of table row, in a word (busy.ts `WORDS`).
fn busy_word(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "export" => "an export",
        "archive" => "an export going up to the cloud",
        "drive" => "an upload to Drive",
        "smooth" => "smoothing",
        "watch" => "a watch",
        "upload" => "an upload",
        "map" => "a map shot",
        "case" | "footage" | "media" => "a footage import",
        "full" => "a share's full-quality file",
        "share" => "a share",
        "fix" => "a feedback fix",
        "turn" => "an agent turn",
        "idea" => "Claude on an idea",
        "thumbnail" => "Claude on a thumbnail",
        "playback" => "a smooth playback render",
        "clean" => "cleaning overlays",
        "writer" => "Claude on a script",
        "script" | "missing" => "a script's import",
        "hunt" => "a script's footage search",
        _ => return None,
    })
}

fn share_said(replaced: bool, unchanged: bool) -> &'static str {
    if replaced {
        "replaced in place (it had no notes, so the same number with a new video)"
    } else if unchanged {
        "again (the edit hasn't changed)"
    } else {
        "a new version"
    }
}

fn check_export(app: &App, spec: &Spec, project: &str) -> Outcome {
    let job = app.jobs.get(&key_of("export", project, ""));
    if let Some(stop) = stalled_since(app, job.as_ref(), "the export", spec.since) {
        return stop;
    }
    let row = app.exports.now(project);
    let going = row
        .as_ref()
        .is_some_and(|row| row.state == "queued" || row.state == "running");
    // One held for its graphics' renders before it starts isn't on the export line yet.
    if !going {
        if let Some((line, data)) = app.waits.others().graphics(project) {
            let mut data = match data {
                Value::Object(map) => map,
                _ => Map::new(),
            };
            data.insert("progress".to_owned(), json!(0));
            return Outcome::pending(format!("queued: {line}")).with(Value::Object(data));
        }
    }
    if let Some(row) = row {
        if going {
            return Outcome::pending(if row.state == "queued" {
                "queued".to_owned()
            } else {
                format!("exporting {}%", (row.progress * 100.0).round())
            })
            .with(json!({ "progress": row.progress }));
        }
        if row.updated_ms >= spec.since.saturating_sub(RECENT_MS) {
            return match row.state {
                "done" => Outcome::done(row.path.clone()).with(json!({ "path": row.path })),
                "cancelled" => Outcome::failed("the export was cancelled"),
                _ => Outcome::failed(format!(
                    "the export failed: {}",
                    row.error.as_deref().unwrap_or("?")
                )),
            };
        }
    }
    Outcome::none("no export of it is running or just ended (edit export starts one)")
}

fn check_review(app: &App, spec: &Spec, project: &str) -> Outcome {
    let others = app.waits.others();
    let job = app.jobs.get(&key_of("share", project, ""));
    if let Some(stop) = stalled_since(app, job.as_ref(), "the share", spec.since) {
        return stop;
    }
    if let Some(job) = job.as_ref().filter(|job| job.live()) {
        let line = others
            .share_line(project)
            .or_else(|| job.step.clone())
            .unwrap_or_else(|| "sharing".to_owned());
        // Before its export: the graphics it waits on (#73).
        let before_export = job.args.contains_key("export") && !job.args.contains_key("path");
        let graphics = (before_export && !app.exports.busy(project))
            .then(|| others.graphics(project))
            .flatten();
        return match graphics {
            None => Outcome::pending(line),
            Some((said, data)) => Outcome::pending(format!("{line} · {said}")).with(data),
        };
    }
    if let Some(job) = job.as_ref().filter(|job| {
        job.state == State::Done && job.updated_ms >= spec.since.saturating_sub(RECENT_MS)
    }) {
        let shared = others.shared(project).unwrap_or_default();
        let published = job.args.get("published");
        let flag = |name: &str| published.and_then(|one| one.get(name)) == Some(&Value::Bool(true));
        let version = published
            .and_then(|one| one.get("version"))
            .and_then(Value::as_u64)
            .or(shared.newest);
        let said = share_said(flag("replaced"), flag("unchanged"));
        let mut data = json!({ "url": shared.url, "version": version, "said": said });
        if let (true, Some(map)) = (flag("replaced"), data.as_object_mut()) {
            map.insert("replaced".to_owned(), Value::Bool(true));
        }
        return Outcome::done(format!(
            "{}{}",
            shared.url.as_deref().unwrap_or("on the link"),
            version.map_or_else(String::new, |version| format!(" v{version} {said}"))
        ))
        .with(data);
    }
    Outcome::none("no share of it is running or just ended (edit export --review starts one)")
}

fn check_full(app: &App, spec: &Spec, project: &str) -> Result<Outcome, String> {
    let others = app.waits.others();
    let recent = spec.since.saturating_sub(RECENT_MS);
    let share = app.jobs.get(&key_of("share", project, ""));
    if let Some(stop) = stalled_since(app, share.as_ref(), "the share", spec.since) {
        return Ok(stop);
    }
    if let Some(share) = share
        .as_ref()
        .filter(|job| job.live() && job.state != State::Waiting)
    {
        let line = others
            .share_line(project)
            .or_else(|| share.step.clone())
            .unwrap_or_else(|| "sharing".to_owned());
        return Ok(Outcome::pending(format!("the review isn't up yet: {line}")));
    }
    // Every language's file is its own row: one still going is what's waited on.
    let mut fulls: Vec<Job> = app
        .jobs
        .list_kind("full")
        .into_iter()
        .filter(|one| one.project == project)
        .collect();
    fulls.sort_by_key(|one| std::cmp::Reverse(one.started_ms));
    let full = fulls
        .iter()
        .find(|one| one.live())
        .or_else(|| fulls.first())
        .cloned();
    // A newer language finishing must not hide another file failing or
    // stalling in the same review. Ignore failures from older versions.
    let version = full.as_ref().and_then(|job| job.args.get("version"));
    let source = full.as_ref().and_then(|job| job.args.get("sourceId"));
    for job in &fulls {
        let sibling = version.is_some()
            && job.args.get("version") == version
            && job.args.get("sourceId") == source;
        if job.live()
            || sibling
            || full
                .as_ref()
                .is_some_and(|selected| selected.key == job.key)
        {
            if let Some(stop) = stalled_since(app, Some(job), "the full-quality upload", spec.since)
            {
                return Ok(stop);
            }
        }
    }
    if full.as_ref().is_some_and(Job::live) {
        let moving = others.upload(project).filter(|upload| upload.total > 0);
        return Ok(match moving {
            Some(upload) => Outcome::pending(format!(
                "the full-quality file going up: {} of {} ({}%){}",
                size_of(upload.done),
                size_of(upload.total),
                (upload.done as f64 / upload.total as f64 * 100.0).round(),
                upload
                    .left_ms
                    .filter(|left| *left > 0)
                    .map_or_else(String::new, |left| format!(" · {} left", about(left)))
            ))
            .with(json!({ "progress": upload.done as f64 / upload.total as f64 })),
            None => Outcome::pending("the full-quality file going up"),
        });
    }
    // Once the full-quality job here finishes, a cached listing from before it is stale (#166).
    let local_done = full
        .as_ref()
        .is_some_and(|full| full.state == State::Done && full.updated_ms >= recent);
    if local_done {
        app.waits.versions_seen.lock().remove(project);
    }
    // The review page's own word, wherever the share ran: its newest version's file named, or why it isn't.
    let review = app.waits.cloud_versions(project)?;
    let newest = review
        .versions
        .iter()
        .flatten()
        .filter(|one| !one.deleted)
        .max_by_key(|one| one.n);
    let url = review.url.clone();
    let at_url = url
        .as_ref()
        .map_or_else(String::new, |url| format!(": {url}"));
    let Some(newest) = newest else {
        if local_done {
            return Ok(Outcome::done("the full-quality file finished uploading")
                .with(json!({ "url": null, "version": null })));
        }
        return Ok(Outcome::none(
            "it has no review link yet (edit export --review makes one)",
        ));
    };
    let n = newest.n;
    let data = json!({ "url": url, "version": n });
    if newest.meta.get("fullKey").is_some_and(Value::is_string) {
        return Ok(Outcome::done(format!(
            "the full-quality file is up for Download (v{n}){at_url}"
        ))
        .with(data));
    }
    if local_done {
        return Ok(Outcome::done(format!(
            "the full-quality file finished uploading (v{n}){at_url}"
        ))
        .with(data));
    }
    let upload = newest.meta.get("fullUpload").filter(|one| one.is_object());
    let field = |name: &str| upload.and_then(|one| one.get(name));
    if let Some(failed) = field("failed")
        .and_then(Value::as_str)
        .filter(|one| !one.is_empty())
    {
        return Ok(
            Outcome::failed(format!("v{n}'s full-quality file didn't go up: {failed}")).with(data),
        );
    }
    if let (Some(sent), Some(total)) = (
        field("sent").and_then(Value::as_f64),
        field("total")
            .and_then(Value::as_f64)
            .filter(|total| *total > 0.0),
    ) {
        let now = now_ms();
        if let Some(at) = field("at").and_then(Value::as_f64) {
            let still = get(&app.jobs.timing.still_ms) as f64;
            if now as f64 - at > still {
                return Ok(Outcome::failed(format!(
                    "v{n}'s full-quality upload from another machine stalled ({} min without progress)",
                    ((now as f64 - at) / 60_000.0).round()
                ))
                .with(data));
            }
        }
        return Ok(Outcome::pending(format!(
            "the full-quality file going up from another machine: {} of {}",
            size_of(sent.max(0.0) as u64),
            size_of(total as u64)
        ))
        .with(json!({ "progress": sent / total })));
    }
    // No share or upload running here or in the cloud's word after a brief handoff: don't wait forever (#166).
    let last = spec
        .since
        .max(share.as_ref().map_or(0, |share| share.updated_ms));
    if now_ms().saturating_sub(last) > HANDOFF_GRACE_MS {
        return Ok(Outcome::none(format!("v{n} has no full-quality upload running")).with(data));
    }
    Ok(Outcome::pending(format!(
        "v{n}'s full-quality file isn't up yet"
    )))
}

fn check_clean(app: &App, spec: &Spec, project: &str) -> Outcome {
    let key = key_of("clean", project, "");
    let detect = key_of("clean", project, "detect");
    let recent = spec.since.saturating_sub(RECENT_MS);
    // Either operation can be running while the other still has a result on disk.
    let job = [&detect, &key]
        .into_iter()
        .filter_map(|key| app.jobs.get(key))
        .filter(|job| job.live() || job.updated_ms >= recent)
        .max_by_key(|job| (job.live(), job.updated_ms));
    let off = [&detect, &key]
        .into_iter()
        .filter_map(|id| {
            app.jobs
                .crossed_off_lately(id)
                .map(|(at, cancelled)| (at, cancelled, id))
        })
        .filter(|(at, _, _)| {
            *at >= recent
                && job
                    .as_ref()
                    .is_none_or(|row| !row.live() && row.updated_ms < *at)
        })
        .max_by_key(|(at, _, _)| *at);
    if let Some((_, cancelled, id)) = off {
        let what = if id == &detect {
            "the scan"
        } else {
            "the removal"
        };
        return if cancelled {
            Outcome::failed(format!("{what} was cancelled"))
        } else {
            Outcome::done(format!("{what} is done"))
        };
    }
    let Some(job) = job else {
        return Outcome::none(
            "no scan or removal is running or just ended (edit clean detect or remove starts one)",
        );
    };
    let (what, doing) = if job.key == detect {
        ("the scan", "detecting")
    } else {
        ("the removal", "removing")
    };
    match job.state {
        State::Done if job.key == key => removal_said(&job),
        State::Done => Outcome::done(format!(
            "{what} is done{}",
            job.step
                .as_ref()
                .map_or_else(String::new, |step| format!(": {step}"))
        ))
        .with(json!({ "job": job.key })),
        State::GivenUp => Outcome::failed(format!(
            "{what} was given up: {}",
            job.given_up.as_deref().unwrap_or("?")
        ))
        .with(json!({ "job": job.key })),
        _ => stalled(app, Some(&job), what)
            .unwrap_or_else(|| Outcome::pending(job_line(&job, doing)).with(job_data(&job))),
    }
}

/// A removal whose row ended well, by what it left: the footage cleaned and what was skipped, the ones still queued
/// behind it, or one that never began and why. A bare "done" read as cleaned when nothing was (#240).
fn removal_said(job: &Job) -> Outcome {
    let list = |name: &str| job.args.get(name).and_then(Value::as_array);
    let data = json!({ "job": job.key });
    let queued = list("queue").map_or(0, Vec::len);
    if queued > 0 {
        return Outcome::pending(format!(
            "one removal is done, {queued} more asked for {} next",
            if queued == 1 { "starts" } else { "start" }
        ))
        .with(data);
    }
    // One crossed off without running is listed after the row's own run (`clean::drain_clean_queue`).
    let own = job.args.get("ticket");
    let last = list("ended").and_then(|ended| ended.last());
    if let Some(crossed) = last.filter(|one| own.is_some() && one.get("ticket") != own) {
        let ran =
            list("ended").is_some_and(|ended| ended.iter().any(|one| one.get("ticket") == own));
        if let (true, Some(why)) = (ran, crossed.get("error").and_then(Value::as_str)) {
            return Outcome::failed(format!(
                "the last removal asked for never started, nothing was changed: {why}"
            ))
            .with(data);
        }
    }
    let said = match list("items") {
        None => "the removal is done".to_owned(),
        Some(items) => {
            let of = |one: &Value, name: &str| one.get(name).cloned().unwrap_or(Value::Null);
            let (cleaned, as_is): (Vec<&Value>, Vec<&Value>) = items
                .iter()
                .partition(|one| of(one, "cleanedMediaId") != of(one, "originalMediaId"));
            let clips: u64 = cleaned
                .iter()
                .filter_map(|one| of(one, "clipsUpdated").as_u64())
                .sum();
            match (cleaned.len(), as_is.len()) {
                (0, 0) => "the removal ended with nothing to clean: no footage was changed".to_owned(),
                (0, _) => "the removal is done: nothing was removed, the footage is as it was (each file's notes say why)".to_owned(),
                (done, 0) => format!("the removal is done: {done} cleaned, {clips} clips moved onto the cleaned copies"),
                (done, left) => format!("the removal is done: {done} cleaned, {clips} clips moved onto the cleaned copies, {left} with nothing removed (their notes say why)"),
            }
        }
    };
    Outcome::done(said).with(data)
}

fn check_job(app: &App, spec: &Spec) -> Outcome {
    let key = spec.job.clone().unwrap_or_default();
    if let Some(job) = app.jobs.get(&key) {
        return match job.state {
            State::Done => Outcome::done(format!(
                "{key} done{}",
                job.step
                    .as_ref()
                    .map_or_else(String::new, |step| format!(": {step}"))
            ))
            .with(json!({ "job": key })),
            State::GivenUp => Outcome::failed(format!(
                "{key} was given up: {}",
                job.given_up.as_deref().unwrap_or("?")
            ))
            .with(json!({ "job": key })),
            _ => stalled(app, Some(&job), &key)
                .unwrap_or_else(|| Outcome::pending(job_line(&job, &key)).with(job_data(&job))),
        };
    }
    if let Some(shown) = app.jobs.shown_now().into_iter().find(|one| one.key == key) {
        let at = shown
            .why
            .clone()
            .or_else(|| shown.step.clone())
            .unwrap_or_else(|| shown.state.name().to_owned());
        let left = shown
            .eta_s
            .map_or_else(String::new, |eta| format!(" · {} left", about(eta * 1000)));
        return Outcome::pending(format!("{key}: {at}{left}")).with(json!({ "job": key }));
    }
    if let Some((_, cancelled)) = app.jobs.crossed_off_lately(&key) {
        return if cancelled {
            Outcome::failed(format!("{key} was cancelled"))
        } else {
            Outcome::done(format!("{key} ended: crossed off the list as it finished"))
                .with(json!({ "job": key }))
        };
    }
    Outcome::none(format!("no job {key} (edit jobs lists them)"))
}

/// Where what's waited on stands now. Reads files: off the async workers. `Err`: it can't be told now.
pub fn check(app: &App, spec: &Spec) -> Result<Outcome, String> {
    let project = spec.project.as_deref().unwrap_or("");
    let others = app.waits.others();
    Ok(match spec.what.as_str() {
        "render" => render_project(app, project, spec.effect.as_deref(), true),
        "renders" => match &spec.project {
            None => renders_everywhere(app, now_ms()),
            Some(project) => {
                let outcome = render_project(app, project, None, true);
                if outcome.state == OutcomeState::Done
                    && outcome.line == "no effects on the timeline to render"
                {
                    Outcome::none("it has no effects on the timeline to render")
                } else {
                    outcome
                }
            }
        },
        "export" => check_export(app, spec, project),
        "review" => check_review(app, spec, project),
        "full" => check_full(app, spec, project)?,
        "task" => Outcome::none(format!(
            "no task {} (render farm retired)",
            spec.task.as_deref().unwrap_or("")
        )),
        "agent" => {
            let turn = turn_now(app, project, Some(spec.since), spec.send.as_deref());
            if turn.state == OutcomeState::Pending || spec.send.is_some() {
                return Ok(turn);
            }
            // A new project's first message still to go: its turn is the one to come.
            match first_message_waits(app, project) {
                Some(None) => Outcome::pending("its first message waits for its import"),
                Some(Some(why)) => {
                    Outcome::pending(format!("its first message waits for an agent slot: {why}"))
                }
                None => turn,
            }
        }
        "notes" | "feedback" => check_feedback(app, spec, now_ms()),
        "script" => others.script(spec),
        "import" => match app.store.get(project) {
            None => Outcome::none("it isn't on this machine"),
            Some(live) => others.import(project).unwrap_or_else(|| {
                if live
                    .project
                    .script
                    .as_ref()
                    .is_some_and(|script| !script.blocks.is_empty())
                {
                    Outcome::done("imported")
                } else {
                    Outcome::none("it has no import (edit new makes one)")
                }
            }),
        },
        "clean" => check_clean(app, spec, project),
        "job" => check_job(app, spec),
        "idle" => {
            let mut running = running_now(app);
            running.extend(others.drawing());
            if running.is_empty() {
                Outcome::done("nothing running on this machine")
            } else {
                Outcome::pending(format!("running: {}", running.join("; ")))
            }
        }
        other => Outcome::none(format!("can't wait for {other}")),
    })
}

/// `check`, with what keeps it from telling ended as a failure: at once when it needs a sign-in, after
/// `UNTELLABLE_MS` of anything else. `since` holds when it first couldn't.
pub fn checked(app: &App, spec: &Spec, since: &mut Option<u64>) -> Outcome {
    match check(app, spec) {
        Ok(outcome) => {
            *since = None;
            outcome
        }
        Err(said) => {
            let now = now_ms();
            let at = *since.get_or_insert(now);
            if said.to_lowercase().contains("sign in") {
                return Outcome::failed(format!("can't tell without a sign-in: {said}"));
            }
            if now.saturating_sub(at) > UNTELLABLE_MS {
                return Outcome::failed(format!(
                    "couldn't tell for {} min: {said}",
                    (now.saturating_sub(at) as f64 / 60_000.0).round()
                ));
            }
            Outcome::pending(format!("can't tell: {said}"))
        }
    }
}

/// A JSON value as JavaScript's `Number()` reads it (`None`: NaN).
fn number(value: Option<&Value>) -> Option<f64> {
    match value {
        None => None,
        Some(Value::Null) => Some(0.0),
        Some(Value::Bool(on)) => Some(if *on { 1.0 } else { 0.0 }),
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::String(text)) => {
            let text = text.trim();
            if text.is_empty() {
                Some(0.0)
            } else {
                text.parse::<f64>().ok()
            }
        }
        Some(_) => None,
    }
}

/// A wait's spec from a request's query or body; `Err` says what it needs.
pub fn spec_of(given: &Map<String, Value>) -> Result<Spec, String> {
    let what = given.get("what").and_then(Value::as_str).unwrap_or("");
    if !WHATS.contains(&what) {
        return Err(format!("wait for one of: {}", WHATS.join(", ")));
    }
    let text = |name: &str| {
        given
            .get(name)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    let (project, script, task, job) = (text("project"), text("script"), text("task"), text("job"));
    if what == "task" && task.is_none() {
        return Err("Name the task.".to_owned());
    }
    if what == "job" && job.is_none() {
        return Err("Name the job (its key, as edit jobs lists it).".to_owned());
    }
    if what == "script" && script.is_none() && project.is_none() {
        return Err("Name the script.".to_owned());
    }
    if what == "notes" || what == "feedback" {
        if project.is_none() && script.is_none() {
            return Err("Name the project or script.".to_owned());
        }
    } else if !["task", "job", "idle", "script", "renders"].contains(&what) && project.is_none() {
        return Err("Name the project.".to_owned());
    }
    let since = number(given.get("since")).filter(|since| since.is_finite() && *since > 0.0);
    let idle = match given.get("idle_ms").or_else(|| given.get("idleMs")) {
        None => None,
        Some(Value::String(text)) if text.is_empty() => None,
        Some(value) => number(Some(value)).filter(|idle| idle.is_finite() && *idle >= 0.0),
    };
    let open = matches!(given.get("open"), Some(Value::Bool(true)))
        || matches!(
            given.get("open").and_then(Value::as_str),
            Some("1" | "true")
        );
    Ok(Spec {
        what: what.to_owned(),
        project,
        script,
        task,
        job,
        effect: text("effect"),
        idle_ms: idle,
        open,
        since: since.map_or_else(now_ms, |since| since as u64),
        send: text("send"),
    })
}

/// Whether an event should wake a wait on `spec`.
pub fn wakes(event: &EditEvent, spec: &Spec) -> bool {
    let project = event.project.as_ref().map(|named| named.id.as_str());
    match spec.what.as_str() {
        "idle" => true,
        "renders" if spec.project.is_none() => {
            matches!(event.kind.as_str(), "render" | "task" | "machine")
        }
        "task" => {
            let said = |name: &str| {
                event
                    .data
                    .as_ref()
                    .and_then(|data| data.get(name))
                    .and_then(Value::as_str)
            };
            event.kind == "task"
                && spec
                    .task
                    .as_deref()
                    .is_some_and(|task| said("task") == Some(task) || said("short") == Some(task))
        }
        "job" => project == spec.job.as_deref().unwrap_or("").split(':').nth(1),
        _ => project == spec.project.as_deref(),
    }
}

// ---------------------------------------------------------------- watches

/// A wait held here (`edit wait … --detach`).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Watch {
    pub id: String,
    pub spec: Spec,
    #[serde(default)]
    pub notify: bool,
    #[serde(default, deserialize_with = "lenient_ms")]
    pub made: u64,
    /// When it gives up (ms), if it was given a timeout.
    #[serde(
        default,
        deserialize_with = "lenient_ms_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub until: Option<u64>,
    /// Where it stood when last looked at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
}

fn watches_file(home: &Path) -> PathBuf {
    home.join("watches.json")
}

/// Held around every read-then-write of watches.json: the 10 s look keeps a watch's line while a `DELETE` takes it
/// away, and one writing back what it read before the other wrote brought a removed watch back (CI: s2a's second
/// delete found it). Each holder only reads and writes one small file.
static WATCHES_FILE: Mutex<()> = Mutex::new(());

/// The watches held here.
pub fn read_watches(home: &Path) -> Vec<Watch> {
    held_watches(home).unwrap_or_default()
}

/// The watches held here, or `None` when the file couldn't be read just now: nothing may write over it then.
fn held_watches(home: &Path) -> Option<Vec<Watch>> {
    let value = match crate::files::read_state(&watches_file(home)) {
        Ok(value) => value,
        Err(error) => {
            crate::diag::warn("events", &error);
            return None;
        }
    };
    let Some(Value::Array(all)) = value else {
        return Some(Vec::new());
    };
    Some(
        all.into_iter()
            .filter(|one| {
                one.get("id").is_some_and(Value::is_string)
                    && one.pointer("/spec/what").is_some_and(Value::is_string)
            })
            .filter_map(|one| serde_json::from_value(one).ok())
            .collect(),
    )
}

fn write_watches(home: &Path, watches: &[Watch]) {
    let mut text = Vec::new();
    let mut writer = serde_json::Serializer::with_formatter(
        &mut text,
        serde_json::ser::PrettyFormatter::with_indent(b" "),
    );
    let written = watches
        .serialize(&mut writer)
        .map_err(|error| error.to_string())
        .and_then(|()| std::fs::create_dir_all(home).map_err(|error| error.to_string()))
        .and_then(|()| {
            crate::files::write_atomic(&watches_file(home), &text)
                .map_err(|error| error.to_string())
        });
    if let Err(error) = written {
        crate::diag::warn("events", &format!("couldn't keep the watches: {error}"));
    }
}

/// What a watch is of, in words: "review of Boyfriends".
pub fn watch_title(app: &App, spec: &Spec) -> String {
    let name = match (&spec.project, &spec.script) {
        (Some(project), _) => Some(
            app.store
                .get(project)
                .map_or_else(|| project.clone(), |live| live.project.name.clone()),
        ),
        (None, Some(script)) => Some(
            app.waits
                .others()
                .script_title(script)
                .unwrap_or_else(|| script.clone()),
        ),
        (None, None) => None,
    };
    match spec.what.as_str() {
        "task" => format!("task {}", spec.task.as_deref().unwrap_or("")),
        "job" => format!("job {}", spec.job.as_deref().unwrap_or("")),
        "idle" => "this machine going idle".to_owned(),
        "renders" if spec.project.is_none() => "every project's renders".to_owned(),
        what => format!(
            "{what}{} of {}",
            spec.effect
                .as_ref()
                .map_or_else(String::new, |effect| format!(" ({effect})")),
            name.as_deref().unwrap_or("?")
        ),
    }
}

/// A watch as the routes answer it: with its title.
pub fn titled(app: &App, watch: &Watch) -> Value {
    let mut value = serde_json::to_value(watch).unwrap_or(Value::Null);
    if let Some(map) = value.as_object_mut() {
        map.insert(
            "title".to_owned(),
            Value::String(watch_title(app, &watch.spec)),
        );
    }
    value
}

/// Holds a new watch here.
pub fn add_watch(app: &App, spec: Spec, notify: bool, until: Option<u64>) -> Watch {
    let mut id = String::new();
    let mut bytes = [0_u8; 4];
    let _ = getrandom::fill(&mut bytes);
    for byte in bytes {
        id.push_str(&format!("{byte:02x}"));
    }
    let watch = Watch {
        id,
        spec,
        notify,
        made: now_ms(),
        until,
        line: None,
    };
    let home = app.store.home();
    let _file = WATCHES_FILE.lock();
    if let Some(mut all) = held_watches(home) {
        all.push(watch.clone());
        write_watches(home, &all);
    }
    watch
}

/// Takes a watch away by its id or a unique start of it; `Err` is the 404's words.
pub fn remove_watch(app: &App, id: &str) -> Result<String, String> {
    let home = app.store.home();
    let _file = WATCHES_FILE.lock();
    let all = held_watches(home).ok_or("Edit couldn't read its watches just now; try again")?;
    let found: Vec<&Watch> = all
        .iter()
        .filter(|watch| {
            watch.id == id || watch.id.starts_with(if id.is_empty() { "-" } else { id })
        })
        .collect();
    let [one] = found.as_slice() else {
        return Err(if found.is_empty() {
            format!("no watch {id} (edit watches lists them)")
        } else {
            format!("\"{id}\" matches {} watches", found.len())
        });
    };
    let removed = one.id.clone();
    write_watches(
        home,
        &all.iter()
            .filter(|watch| watch.id != removed)
            .cloned()
            .collect::<Vec<_>>(),
    );
    app.waits.untellable.lock().remove(&removed);
    Ok(removed)
}

/// Looks at every watch held here (or those `only` names); one that ended is told (the feed, the desktop) and let
/// go. Reads files: off the async workers.
pub fn look_at_watches(app: &App, only: Option<&HashSet<String>>) {
    let home = app.store.home();
    for watch in read_watches(home) {
        if only.is_some_and(|only| !only.contains(&watch.id))
            || !app.waits.looking.lock().insert(watch.id.clone())
        {
            continue;
        }
        let mut untold = app
            .waits
            .untellable
            .lock()
            .get(&watch.id)
            .copied()
            .flatten();
        let mut outcome = checked(app, &watch.spec, &mut untold);
        if outcome.state == OutcomeState::Pending
            && watch.until.is_some_and(|until| now_ms() > until)
        {
            outcome = Outcome::failed(format!("timed out; still {}", outcome.line));
        }
        let title = watch_title(app, &watch.spec);
        {
            let _file = WATCHES_FILE.lock();
            let Some(mut kept) = held_watches(home) else {
                app.waits.looking.lock().remove(&watch.id);
                continue;
            };
            // The owner may have removed this watch while we checked the
            // cloud. In that case neither resurrect it nor notify them.
            let Some(one) = kept.iter_mut().find(|other| other.id == watch.id) else {
                app.waits.looking.lock().remove(&watch.id);
                continue;
            };
            if outcome.state == OutcomeState::Pending {
                app.waits.untellable.lock().insert(watch.id.clone(), untold);
                if one.line.as_deref() != Some(outcome.line.as_str()) {
                    one.line = Some(outcome.line.clone());
                    write_watches(home, &kept);
                }
                app.waits.looking.lock().remove(&watch.id);
                continue;
            }
            kept.retain(|other| other.id != watch.id);
            write_watches(home, &kept);
        }
        app.waits.untellable.lock().remove(&watch.id);
        let ok = outcome.state == OutcomeState::Done;
        let lead = match outcome.state {
            OutcomeState::Done => "",
            OutcomeState::None => "nothing to wait for: ",
            _ => "failed: ",
        };
        let state = serde_json::to_value(outcome.state).unwrap_or(Value::Null);
        app.feed.publish_about(
            "watch",
            &format!("{title}: {lead}{}", outcome.line),
            watch.spec.project.as_deref(),
            if ok { Severity::Info } else { Severity::Error },
            Some(json!({ "watch": watch.id, "state": state })),
        );
        if watch.notify {
            let head = if ok {
                format!("Edit: {title} done")
            } else {
                format!("Edit: {title} failed")
            };
            crate::events::notify(&head, &outcome.line);
        }
        app.waits.looking.lock().remove(&watch.id);
    }
}

/// `look_at_watches` off the async workers.
pub async fn look_soon(app: Arc<App>, only: Option<HashSet<String>>) {
    let _ = tokio::task::spawn_blocking(move || look_at_watches(&app, only.as_ref())).await;
}

/// How long events are gathered before the watches they wake are looked at (so what's said has landed).
const WOKEN_AFTER: Duration = Duration::from_millis(500);

/// Starts the watches' side of this Edit: each looked at every `watch_ms`, and those an event wakes a beat after it.
/// Both end once the app is let go of.
pub fn attach(app: &Arc<App>) {
    let weak: Weak<App> = Arc::downgrade(app);
    tokio::spawn({
        let weak = weak.clone();
        async move {
            loop {
                let every = weak
                    .upgrade()
                    .map_or(10_000, |app| get(&app.waits.timing.watch_ms))
                    .max(10);
                // Ends when the app is let go of.
                tokio::time::sleep(Duration::from_millis(every)).await;
                let Some(app) = weak.upgrade() else {
                    return;
                };
                look_soon(app, None).await;
            }
        }
    });
    let mut heard = app.feed.subscribe();
    tokio::spawn(async move {
        loop {
            // Ends when the feed's sender is gone (the app dropped).
            let first = match heard.recv().await {
                Ok(event) if event.kind != "watch" => event,
                Ok(_) | Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return,
            };
            let mut batch = vec![first];
            let until = tokio::time::Instant::now() + WOKEN_AFTER;
            loop {
                tokio::select! {
                    event = heard.recv() => match event {
                        Ok(event) if event.kind != "watch" => batch.push(event),
                        Ok(_) | Err(RecvError::Lagged(_)) => {}
                        Err(RecvError::Closed) => return,
                    },
                    () = tokio::time::sleep_until(until) => break,
                }
            }
            let Some(app) = weak.upgrade() else {
                return;
            };
            let _ = tokio::task::spawn_blocking(move || {
                let woken: HashSet<String> = read_watches(app.store.home())
                    .into_iter()
                    .filter(|watch| batch.iter().any(|event| wakes(event, &watch.spec)))
                    .map(|watch| watch.id)
                    .collect();
                if !woken.is_empty() {
                    look_at_watches(&app, Some(&woken));
                }
            })
            .await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn given(pairs: &[(&str, Value)]) -> Map<String, Value> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone()))
            .collect()
    }

    #[test]
    fn a_removal_that_removed_nothing_or_never_began_says_so() {
        let row = |args: Value| -> Job {
            serde_json::from_value(json!({
                "key": "clean:p", "kind": "clean", "project": "p", "state": "done", "step": "cleaning 1 file",
                "args": args, "started_ms": 1, "updated_ms": 1, "attempts": 0
            }))
            .unwrap()
        };
        let item = |cleaned: &str, clips: u64| json!({"originalMediaId":"m","cleanedMediaId":cleaned,"clipsUpdated":clips});
        let said = removal_said(&row(json!({"ticket":"a","items":[item("m2", 3)]})));
        assert!(said.state == OutcomeState::Done && said.line.contains("1 cleaned, 3 clips"));
        let said = removal_said(&row(json!({"ticket":"a","items":[item("m", 0)]})));
        assert!(said.line.contains("nothing was removed"), "{}", said.line);
        let said = removal_said(&row(
            json!({"ticket":"a","items":[item("m2", 3)],"queue":[{}]}),
        ));
        assert!(said.state == OutcomeState::Pending);
        // The queued one behind it was refused before it began.
        let said = removal_said(&row(json!({"ticket":"a","items":[item("m2", 3)],"ended":[
            {"ticket":"a","items":[]},{"ticket":"b","items":[],"state":"failed","error":"no such footage"}]})));
        assert!(
            said.state == OutcomeState::Failed
                && said.line.contains("never started")
                && said.line.contains("no such footage")
        );
        // One that failed before this row's own run began isn't this one's end.
        let said = removal_said(&row(json!({"ticket":"b","items":[item("m2", 3)],"ended":[
            {"ticket":"a","items":[],"state":"failed","error":"cancelled"}]})));
        assert!(said.state == OutcomeState::Done);
    }

    #[test]
    fn a_spec_says_what_it_needs() {
        assert_eq!(
            spec_of(&given(&[("what", json!("soon"))])).unwrap_err(),
            format!("wait for one of: {}", WHATS.join(", "))
        );
        assert_eq!(
            spec_of(&given(&[("what", json!("export"))])).unwrap_err(),
            "Name the project."
        );
        assert_eq!(
            spec_of(&given(&[("what", json!("task"))])).unwrap_err(),
            "Name the task."
        );
        assert_eq!(
            spec_of(&given(&[("what", json!("notes"))])).unwrap_err(),
            "Name the project or script."
        );
        let spec = spec_of(&given(&[
            ("what", json!("feedback")),
            ("script", json!("s1")),
            ("since", json!("1700000000000")),
            ("idle_ms", json!("0")),
            ("open", json!("1")),
        ]))
        .unwrap();
        assert_eq!(spec.since, 1_700_000_000_000);
        assert_eq!(spec.idle_ms, Some(0.0));
        assert!(spec.open);
        let kept = serde_json::to_value(&spec).unwrap();
        assert_eq!(kept["idleMs"], json!(0.0));
        assert_eq!(serde_json::from_value::<Spec>(kept).unwrap(), spec);
        assert!(spec_of(&given(&[("what", json!("idle"))])).unwrap().since > 0);
    }

    #[test]
    fn words_as_the_bun_server_says_them() {
        assert_eq!(about(12_000), "about 10 s");
        assert_eq!(about(1_000), "about 5 s");
        assert_eq!(about(150_000), "about 3 min");
        assert_eq!(quiet_words(45_000), "45s");
        assert_eq!(quiet_words(75 * 60_000), "1h 15m");
        assert_eq!(quiet_words(120 * 60_000), "2h");
        assert_eq!(size_of(2_500_000_000), "2.5 GB");
        assert_eq!(size_of(120_400_000), "120 MB");
        let names: Vec<String> = (1..=7).map(|n| format!("e{n}")).collect();
        assert_eq!(effect_names(&names), "e1, e2, e3 and 4 more (7 effects)");
    }
}
