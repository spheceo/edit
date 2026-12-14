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
//!   client that attaches late.

use std::collections::VecDeque;
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::broadcast;

use crate::store::Live;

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

/// The feed (`/api/events`).
pub struct Feed {
    kept: Mutex<Kept>,
    sender: broadcast::Sender<EditEvent>,
}

impl Default for Feed {
    fn default() -> Self {
        Self {
            kept: Mutex::new(Kept {
                seq: 0,
                events: VecDeque::new(),
            }),
            sender: broadcast::channel(BACKLOG).0,
        }
    }
}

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
}

/// Whether a client asking about `project` hears `event`: that project's, or the machine's own.
pub fn matches(event: &EditEvent, project: Option<&str>) -> bool {
    match (project, &event.project) {
        (None, _) | (_, None) => true,
        (Some(wanted), Some(named)) => named.id == wanted,
    }
}
