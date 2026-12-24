//! The two streams of what happens in Edit.
//!
//! - `Events` (store.ts `Events`): everything the page hears over `/api/ws`:
//!   project saves, exports, jobs. Each event's JSON text is made once
//!   however many listen; a project save also carries the revision before it,
//!   so a connection that takes patches (`?patches=1`) gets only what changed
//!   (made once too, the first time a connection asks).
//! - `Feed` (events.ts): one line per thing worth telling a person or the
//!   `edit` command (`/api/events`, `edit events`, `edit wait`): an export
//!   done, a job failed. Numbered, and kept 15 minutes (2,000 at most) for a
//!   client that attaches late. Work moving says so by tenths (`progress`),
//!   a job row that stops where people wait on it says why (`job`), and the
//!   page's events are said on it as they happen (`attach`, waits.ts
//!   `fromStore`): exports, agent turns, locks, the sign-in.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, OnceLock, Weak};

use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::broadcast;

use crate::jobs::{Notice, State};
use crate::store::Live;
use crate::App;

/// Events a slow connection may fall behind by before it's told to resync.
const BACKLOG: usize = 1024;

/// One event for the page.
pub struct Event {
    /// The event as JSON, as every connection that takes it whole is sent it.
    pub text: String,
    /// A project save: what it was and what it is, for connections taking patches.
    pub change: Option<ProjectChange>,
    patch_text: OnceLock<Option<String>>,
}

/// A project saved from `before` to `after` by `origin`.
pub struct ProjectChange {
    pub id: String,
    pub origin: String,
    pub before: Live,
    pub after: Live,
}

impl Event {
    /// An event of any kind but a project save.
    pub fn new(value: &Value) -> Self {
        Self {
            text: value.to_string(),
            change: None,
            patch_text: OnceLock::new(),
        }
    }

    /// A project save: `{type: "project", id, rev, origin, project}`.
    pub fn project(change: ProjectChange) -> Self {
        let text = format!(
            r#"{{"type":"project","id":{},"rev":{},"origin":{},"project":{}}}"#,
            Value::String(change.id.clone()),
            change.after.rev,
            Value::String(change.origin.clone()),
            change.after.json
        );
        Self {
            text,
            change: Some(change),
            patch_text: OnceLock::new(),
        }
    }

    /// The save as a patch against the revision before it
    /// (`{type, id, rev, base_rev, origin, patch}`), or the whole event when
    /// it isn't a save or can't be said as one.
    pub fn patch_text(&self) -> &str {
        let made = self.patch_text.get_or_init(|| {
            let change = self.change.as_ref()?;
            let before = serde_json::to_value(&*change.before.project).ok()?;
            let after = serde_json::to_value(&*change.after.project).ok()?;
            let patch = crate::patch::diff(&before, &after);
            Some(
                json!({
                    "type": "project",
                    "id": change.id,
                    "rev": change.after.rev,
                    "base_rev": change.before.rev,
                    "origin": change.origin,
                    "patch": patch,
                })
                .to_string(),
            )
        });
        made.as_deref().unwrap_or(&self.text)
    }
}

/// The page's events: every connection subscribes.
#[derive(Clone)]
pub struct Events {
    sender: broadcast::Sender<Arc<Event>>,
}

impl Default for Events {
    fn default() -> Self {
        Self {
            sender: broadcast::channel(BACKLOG).0,
        }
    }
}

impl Events {
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Event>> {
        self.sender.subscribe()
    }

    pub fn emit(&self, event: Event) {
        // No one listening is fine.
        let _ = self.sender.send(Arc::new(event));
    }

    /// An event of any kind but a project save.
    pub fn emit_value(&self, value: &Value) {
        self.emit(Event::new(value));
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warn,
    Error,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Named {
    pub id: String,
    pub name: String,
}

/// One line of the feed (events.ts `EditEvent`).
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct EditEvent {
    pub seq: u64,
    pub at: u64,
    pub severity: Severity,
    pub kind: String,
    pub project: Option<Named>,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// How long, and how many, events are kept for a late client.
const KEEP_MS: u64 = 15 * 60_000;
const KEEP_MOST: usize = 2_000;

struct Kept {
    seq: u64,
    events: VecDeque<EditEvent>,
}

/// A project's name by its id (`attach` gives the store's).
type Naming = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The feed (`/api/events`).
pub struct Feed {
    kept: Mutex<Kept>,
    sender: broadcast::Sender<EditEvent>,
    naming: RwLock<Option<Naming>>,
    /// Where each progress said last was: its tenth and when.
    told: Mutex<HashMap<String, (u64, u64)>>,
    /// When each refusal from the relay was last said, by status.
    refused: Mutex<HashMap<u16, u64>>,
}

impl Default for Feed {
    fn default() -> Self {
        Self {
            kept: Mutex::new(Kept {
                seq: 0,
                events: VecDeque::new(),
            }),
            sender: broadcast::channel(BACKLOG).0,
            naming: RwLock::new(None),
            told: Mutex::new(HashMap::new()),
            refused: Mutex::new(HashMap::new()),
        }
    }
}

/// Progress is said at the next tenth, or this long after it was last said.
const PROGRESS_EVERY_MS: u64 = 60_000;

impl Feed {
    /// Tells everyone listening, and keeps it for those who come later.
    pub fn publish(
        &self,
        kind: &str,
        text: &str,
        project: Option<Named>,
        severity: Severity,
        data: Option<Value>,
    ) -> EditEvent {
        let event = {
            let mut kept = self.kept.lock();
            kept.seq += 1;
            let event = EditEvent {
                seq: kept.seq,
                at: crate::files::now_ms(),
                severity,
                kind: kind.to_owned(),
                project,
                text: text.to_owned(),
                data,
            };
            kept.events.push_back(event.clone());
            let old = event.at.saturating_sub(KEEP_MS);
            while kept.events.len() > KEEP_MOST
                || kept.events.front().is_some_and(|first| first.at < old)
            {
                kept.events.pop_front();
            }
            event
        };
        let _ = self.sender.send(event.clone());
        event
    }

    /// The events kept from `since` (ms) on: one project's (and the machine's own) when given.
    pub fn recent(&self, since: u64, project: Option<&str>) -> Vec<EditEvent> {
        self.kept
            .lock()
            .events
            .iter()
            .filter(|event| event.at >= since && matches(event, project))
            .cloned()
            .collect()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EditEvent> {
        self.sender.subscribe()
    }

    /// How many are listening.
    pub fn listening(&self) -> usize {
        self.sender.receiver_count()
    }

    /// Names projects by their id from now on (`attach`: the store's).
    pub fn use_naming(&self, naming: impl Fn(&str) -> Option<String> + Send + Sync + 'static) {
        *self.naming.write() = Some(Arc::new(naming));
    }

    /// A project by its id, with its name (its id when it has none here).
    pub fn named(&self, project: &str) -> Named {
        let naming = self.naming.read().clone();
        let name = naming.and_then(|naming| naming(project));
        Named {
            id: project.to_owned(),
            name: name.unwrap_or_else(|| project.to_owned()),
        }
    }

    /// `publish` about a project by its id (events.ts `publish(kind, text, {project, severity, data})`).
    pub fn publish_about(
        &self,
        kind: &str,
        text: &str,
        project: Option<&str>,
        severity: Severity,
        data: Option<Value>,
    ) -> EditEvent {
        let named = project.map(|project| self.named(project));
        self.publish(kind, text, named, severity, data)
    }

    /// Work moving (`fraction` of it done): said when it reaches the next tenth, or a minute after it was last
    /// said, never on every tick. `key` is the work's own (a job's key). Whether it was said.
    pub fn progress(
        &self,
        kind: &str,
        key: &str,
        project: Option<&str>,
        fraction: f64,
        text: &str,
        data: Option<Value>,
    ) -> bool {
        let tenth = (fraction.clamp(0.0, 1.0) * 10.0).floor() as u64;
        let now = crate::files::now_ms();
        {
            let mut told = self.told.lock();
            if let Some((was, at)) = told.get(key) {
                if tenth <= *was && now.saturating_sub(*at) < PROGRESS_EVERY_MS {
                    return false;
                }
            }
            told.insert(key.to_owned(), (tenth, now));
            told.retain(|_, (_, at)| now.saturating_sub(*at) <= 3_600_000);
        }
        let mut data = match data {
            Some(Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        };
        data.insert(
            "progress".to_owned(),
            json!((fraction * 1000.0).round() / 1000.0),
        );
        self.publish_about(
            kind,
            text,
            project,
            Severity::Info,
            Some(Value::Object(data)),
        );
        true
    }

    /// A row of the job table stopped (jobs.rs): failed, or waiting to be tried again, with why. Only the kinds
    /// people wait on; the rest stay in the log.
    pub fn job(&self, notice: &Notice) {
        let mut parts = notice.key.split(':');
        let kind = parts.next().unwrap_or("");
        let project = parts.next().unwrap_or("");
        let Some((named, what)) = job_words(kind) else {
            return;
        };
        let why = notice.why.as_deref().unwrap_or("?");
        let failed = notice.state == State::Failed;
        let text = if failed {
            format!("{what} failed: {why}")
        } else {
            let when = notice.retry_at.map_or_else(String::new, |at| {
                format!("; tried again by itself at {}", clock(at))
            });
            format!("{what} is waiting: {why}{when}")
        };
        let mut data =
            json!({ "job": notice.key, "state": if failed { "failed" } else { "waiting" } });
        if let Some(map) = data.as_object_mut() {
            if let Some(why) = &notice.why {
                map.insert("why".to_owned(), Value::String(why.clone()));
            }
            if let Some(at) = notice.retry_at.filter(|at| *at > 0) {
                map.insert("retry_at".to_owned(), json!(at));
            }
        }
        self.publish_about(
            named,
            &text,
            (!project.is_empty()).then_some(project),
            if failed {
                Severity::Error
            } else {
                Severity::Warn
            },
            Some(data),
        );
    }

    /// The relay answered 401 or a 5xx: said once in five minutes per status.
    pub fn relay_refused(&self, route: &str, status: u16) {
        let now = crate::files::now_ms();
        {
            let mut refused = self.refused.lock();
            if refused
                .get(&status)
                .is_some_and(|at| now.saturating_sub(*at) < 5 * 60_000)
            {
                return;
            }
            refused.insert(status, now);
        }
        let route = route.split('?').next().unwrap_or(route);
        let what = if status == 401 {
            "refused the sign-in".to_owned()
        } else {
            format!("answered {status}")
        };
        self.publish(
            "cloud",
            &format!("Edit's relay {what} ({route})"),
            None,
            if status == 401 {
                Severity::Error
            } else {
                Severity::Warn
            },
            Some(json!({ "status": status, "route": route })),
        );
    }
}

/// A job table row's kind as the stream names it, and what it is in a word or two (events.ts `JOB_KINDS`, `JOB_WORDS`).
fn job_words(kind: &str) -> Option<(&'static str, &'static str)> {
    Some(match kind {
        "export" => ("export", "the export"),
        "share" => ("review", "the share"),
        "full" => ("full", "the full-quality upload"),
        "archive" => ("upload", "the export's cloud copy"),
        "upload" => ("upload", "an upload"),
        "turn" => ("agent", "the agent's turn"),
        "fix" => ("review", "the review fix"),
        "case" => ("import", "an import"),
        "footage" => ("import", "footage from Drive"),
        "media" => ("media", "missing footage"),
        "drive" => ("upload", "the upload to Drive"),
        _ => return None,
    })
}

/// "22:27:58", this computer's local time.
pub fn clock(ms: u64) -> String {
    let stamp = crate::diag::stamp(ms);
    // "2026-10-22 21:23:05.123" → "21:23:05".
    stamp
        .split(' ')
        .nth(1)
        .and_then(|time| time.split('.').next())
        .unwrap_or("00:00:00")
        .to_owned()
}

/// An event as one line: `22:27:58 ERROR export  71-Year-Old…  disk full: …`.
pub fn line(event: &EditEvent) -> String {
    let name = event.project.as_ref().map_or_else(String::new, |project| {
        if project.name.chars().count() > 28 {
            format!("{}…", project.name.chars().take(27).collect::<String>())
        } else {
            project.name.clone()
        }
    });
    let severity = match event.severity {
        Severity::Info => "INFO",
        Severity::Warn => "WARN",
        Severity::Error => "ERROR",
    };
    format!(
        "{} {severity:<5} {:<7} {name:<28} {}",
        clock(event.at),
        event.kind,
        event.text
    )
    .trim_end()
    .to_owned()
}

/// Set by the tests' servers (`quiet`): a test's "Spanish is ready" never reaches the desktop it runs on.
static QUIET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// No desktop notifications from this process (the integration tests' homes, tests/common).
pub fn quiet() {
    QUIET.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// A desktop notification, as far as this machine has one: macOS's (osascript), Linux's notify-send where it's
/// installed; nothing elsewhere. Never waits on it, never fails.
pub fn notify(title: &str, body: &str) {
    if cfg!(test) || QUIET.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let clean = |text: &str| -> String {
        text.chars()
            .map(|char| {
                if char == '"' || char == '\\' {
                    '\''
                } else {
                    char
                }
            })
            .take(240)
            .collect()
    };
    let mut command = if cfg!(target_os = "macos") {
        let mut command = std::process::Command::new("/usr/bin/osascript");
        command.arg("-e").arg(format!(
            "display notification \"{}\" with title \"{}\"",
            clean(body),
            clean(title)
        ));
        command
    } else if cfg!(target_os = "linux") {
        let mut command = std::process::Command::new("notify-send");
        command.arg("--app-name=Edit").arg(title).arg(body);
        command
    } else {
        return;
    };
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    match command.spawn() {
        // Reaped on a thread of its own: nothing waits on it.
        Ok(mut child) => {
            let _ = std::thread::Builder::new()
                .name("notify".to_owned())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
        // notify-send not installed: nothing to tell it with.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => crate::diag::warn("events", &format!("a desktop notification: {error}")),
    }
}

// ---------------------------------------------------------------- the page's events on the feed

/// What the bridge remembers so a change is said once: each project's last export state, each lock's holder, and
/// whether someone was signed in.
#[derive(Default)]
struct Bridge {
    last_export: HashMap<String, String>,
    last_holder: HashMap<String, Option<String>>,
    signed_in: Option<bool>,
}

fn words(value: Option<&Value>) -> String {
    value.and_then(Value::as_str).unwrap_or("").to_owned()
}

impl Bridge {
    /// One of the page's events said on the feed (waits.ts `fromStore`).
    fn heard(&mut self, app: &App, event: &Value) {
        let feed = &app.feed;
        let id = event
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| event.get("project").and_then(Value::as_str))
            .map(str::to_owned);
        match event.get("type").and_then(Value::as_str).unwrap_or("") {
            "export" => {
                let Some(id) = id else {
                    return;
                };
                let state = words(event.get("state"));
                let waiting = words(event.get("waiting"));
                let now = format!("{state}:{waiting}");
                let was = self.last_export.insert(id.clone(), now.clone());
                if state == "running" {
                    let share = event.get("progress").and_then(Value::as_f64).unwrap_or(0.0);
                    if !was.is_some_and(|was| was.starts_with("running")) {
                        feed.publish_about("export", "exporting", Some(&id), Severity::Info, None);
                    }
                    let phase = event
                        .get("phase")
                        .and_then(Value::as_str)
                        .map_or_else(String::new, |phase| format!(" · {phase}"));
                    feed.progress(
                        "export",
                        &format!("export:{id}"),
                        Some(&id),
                        share,
                        &format!("exporting {}%{phase}", (share * 100.0).round()),
                        None,
                    );
                    return;
                }
                if was.as_deref() == Some(now.as_str()) {
                    return;
                }
                match state.as_str() {
                    "queued" => {
                        let room = ["room", "disk", "space", "full"]
                            .iter()
                            .any(|word| waiting.to_lowercase().contains(word));
                        let text = if waiting.is_empty() {
                            "export queued".to_owned()
                        } else {
                            format!("export queued: {waiting}")
                        };
                        feed.publish_about(
                            "export",
                            &text,
                            Some(&id),
                            if room { Severity::Warn } else { Severity::Info },
                            None,
                        );
                    }
                    "done" => {
                        let path = event.get("path").cloned().unwrap_or(Value::Null);
                        feed.publish_about(
                            "export",
                            &format!("export done: {}", words(event.get("path"))),
                            Some(&id),
                            Severity::Info,
                            Some(json!({
                                "path": path,
                                "part": event.get("part") == Some(&Value::Bool(true)),
                                "by_agent": event.get("by_agent") == Some(&Value::Bool(true)),
                            })),
                        );
                    }
                    "failed" => {
                        let error = words(event.get("error"));
                        feed.publish_about(
                            "export",
                            &format!(
                                "export failed: {}",
                                if error.is_empty() { "?" } else { &error }
                            ),
                            Some(&id),
                            Severity::Error,
                            None,
                        );
                    }
                    "cancelled" => {
                        feed.publish_about(
                            "export",
                            "export cancelled",
                            Some(&id),
                            Severity::Warn,
                            None,
                        );
                    }
                    _ => {}
                }
            }
            "agent" => {
                let Some(id) = id.filter(|id| !id.is_empty()) else {
                    return;
                };
                if event.get("event").and_then(Value::as_str) != Some("status") {
                    return;
                }
                if event.get("running") == Some(&Value::Bool(true)) {
                    feed.publish_about(
                        "agent",
                        "the agent's turn started",
                        Some(&id),
                        Severity::Info,
                        None,
                    );
                    return;
                }
                let outcome = crate::waits::turn_now(app, &id, None, None);
                let text = if outcome.state == crate::waits::OutcomeState::Pending {
                    "the agent's turn ended".to_owned()
                } else {
                    outcome.line.clone()
                };
                feed.publish_about(
                    "agent",
                    &text,
                    Some(&id),
                    if outcome.state == crate::waits::OutcomeState::Failed {
                        Severity::Error
                    } else {
                        Severity::Info
                    },
                    Some(json!({ "ended": true })),
                );
            }
            "cloud" => {
                let Some(id) = id else {
                    return;
                };
                let status = event.get("status").cloned().unwrap_or(Value::Null);
                let Some(lock) = status.get("lock").and_then(Value::as_str) else {
                    return;
                };
                let holder = if lock == "held" {
                    Some("this machine".to_owned())
                } else {
                    status
                        .get("holder")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                };
                let Some(was) = self.last_holder.get(&id).cloned() else {
                    self.last_holder.insert(id, holder);
                    return;
                };
                if was == holder {
                    return;
                }
                self.last_holder.insert(id.clone(), holder.clone());
                let (text, severity) = match holder.as_deref() {
                    None => ("the edit lock was let go".to_owned(), Severity::Info),
                    Some("this machine") => (
                        "editing it here now (lock taken)".to_owned(),
                        Severity::Info,
                    ),
                    Some(other) => (
                        format!("{other} is editing it now (read-only here)"),
                        Severity::Warn,
                    ),
                };
                feed.publish_about("lock", &text, Some(&id), severity, None);
            }
            "cloud-lost" | "cloud-conflict" => {
                if let Some(id) = id {
                    let said = words(event.get("message"));
                    let text = if said.is_empty() {
                        "the lock changed hands".to_owned()
                    } else {
                        said
                    };
                    feed.publish_about("lock", &text, Some(&id), Severity::Warn, None);
                }
            }
            "review-missed" => {
                if let Some(id) = id {
                    let said = words(event.get("message"));
                    let text = if said.is_empty() {
                        "notes came in late".to_owned()
                    } else {
                        said
                    };
                    feed.publish_about("notes", &text, Some(&id), Severity::Warn, None);
                }
            }
            "account" => {
                let account = event.get("account").cloned().unwrap_or(Value::Null);
                let now = account.get("signed_in") == Some(&Value::Bool(true));
                if self.signed_in.is_some_and(|was| was != now) {
                    let text = if now {
                        let email = account
                            .pointer("/person/email")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        format!("signed in as {email}")
                    } else {
                        match account.get("problem").and_then(Value::as_str) {
                            Some(problem) if !problem.is_empty() => {
                                format!("signed out: {problem}")
                            }
                            _ => "signed out".to_owned(),
                        }
                    };
                    feed.publish(
                        "account",
                        &text,
                        None,
                        if now { Severity::Info } else { Severity::Error },
                        None,
                    );
                }
                self.signed_in = Some(now);
            }
            _ => {}
        }
    }
}

/// Starts the feed's side of this Edit: projects named by the store, job rows that stop said, and the page's
/// events said as they happen. Runs until the app is let go of (the server stopped and dropped it).
pub fn attach(app: &Arc<App>) {
    let weak: Weak<App> = Arc::downgrade(app);
    app.feed.use_naming({
        let weak = weak.clone();
        move |id| {
            weak.upgrade()
                .and_then(|app| app.store.get(id).map(|live| live.project.name.clone()))
        }
    });
    app.jobs.on_notice({
        let weak = weak.clone();
        move |notice| {
            if let Some(app) = weak.upgrade() {
                app.feed.job(notice);
            }
        }
    });
    let mut heard = app.store.events.subscribe();
    tokio::spawn(async move {
        let mut bridge = Bridge::default();
        loop {
            // Ends when the store's sender is gone (the app dropped).
            let event = match heard.recv().await {
                Ok(event) => event,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return,
            };
            // A project's save is the page's alone.
            if event.change.is_some() {
                continue;
            }
            let Some(app) = weak.upgrade() else {
                return;
            };
            let Ok(value) = serde_json::from_str::<Value>(&event.text) else {
                continue;
            };
            bridge.heard(&app, &value);
        }
    });
}

/// Whether a client asking about `project` hears `event`: that project's, or the machine's own.
pub fn matches(event: &EditEvent, project: Option<&str>) -> bool {
    match (project, &event.project) {
        (None, _) | (_, None) => true,
        (Some(wanted), Some(named)) => named.id == wanted,
    }
}
