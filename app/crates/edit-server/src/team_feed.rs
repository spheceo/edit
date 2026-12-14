//! The team's feed on this Edit (team_feed.ts; the relay's db/topics.ts): when a teammate's write changes a topic
//! ("projects", "later", "reviews"…), the relay says so on the socket this Edit already keeps open to its `Machines`
//! object (machines_line.rs), and the topic is read again at once instead of at its next poll.
//!
//! - A notice runs the topic's own refreshes (`on`: a poller's existing refresh, never a second way to read) and tells
//!   the pages (`{type: "team", topics}` on /api/ws). A burst is one read: 250 ms after its first notice, and no
//!   sooner than the topic's gap after its last read (projects and scripts 15 s, ideas and thumbnails 5 s, the rest
//!   2 s).
//! - `every(topic, old)`: how often a poller reads now: the old rate while the feed isn't live, ten minutes (its
//!   reconciliation) while it is, so a notice lost on the way still heals. The pages hear whether it's live in
//!   /api/ws's ping (`{type: "ping", team: true}`).
//! - A line that drops and comes back says anything may have changed: every topic is read once.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::json;

use crate::files::now_ms;
use crate::machines_line::FollowHandle;
use crate::App;

pub const TOPICS: [&str; 8] = [
    "projects",
    "scripts",
    "seen",
    "later",
    "notes",
    "reviews",
    "ideas",
    "thumbnails",
];
/// Each topic's reconciliation read while the feed is live.
pub const RECONCILE_MS: u64 = 10 * 60_000;
/// A notice's read waits this long for the rest of its burst.
pub const DEBOUNCE_MS: u64 = 250;

/// The least time between a topic's reads on notices.
pub fn gap_ms(topic: &str) -> u64 {
    match topic {
        "projects" | "scripts" => 15_000,
        "ideas" | "thumbnails" => 5_000,
        _ => 2_000,
    }
}

pub type Refresh = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct State {
    followed: Option<String>,
    following: Option<FollowHandle>,
    /// Per topic: whether a read is waiting, and when it last ran.
    pending: HashMap<&'static str, (bool, u64)>,
    refreshes: HashMap<String, Vec<(u64, Refresh)>>,
}

#[derive(Default)]
pub struct TeamFeed {
    state: Mutex<State>,
    started: AtomicBool,
    next: AtomicU64,
}

/// A refresh until dropped.
pub struct On {
    app: std::sync::Weak<App>,
    topic: String,
    id: u64,
}

impl Drop for On {
    fn drop(&mut self) {
        if let Some(app) = self.app.upgrade() {
            if let Some(list) = app.team_feed.state.lock().refreshes.get_mut(&self.topic) {
                list.retain(|(id, _)| *id != self.id);
            }
        }
    }
}

/// Follows the feed for this server, on its relay's line, for as long as it runs.
pub fn start(app: &Arc<App>) {
    app.team_feed.started.store(true, Ordering::Release);
    connect(app);
}

/// Stops following (the server is stopping).
pub fn stop(app: &App) {
    app.team_feed.started.store(false, Ordering::Release);
    let mut state = app.team_feed.state.lock();
    state.following = None;
    state.followed = None;
}

/// The line to this Edit's relay, followed once (and again if the relay it's pointed at changes).
fn connect(app: &Arc<App>) {
    if !app.team_feed.started.load(Ordering::Acquire) || !app.relay.cloud_enabled() {
        return;
    }
    let base = app.relay.url();
    if app.team_feed.state.lock().followed.as_deref() == Some(base.as_str()) {
        return;
    }
    let weak = Arc::downgrade(app);
    let handle = crate::machines_line::line(app, &base).follow(Arc::new(move |topics| {
        if let Some(app) = weak.upgrade() {
            heard(&app, topics.as_deref());
        }
    }));
    let mut state = app.team_feed.state.lock();
    state.followed = Some(base);
    state.following = Some(handle);
}

/// A notice as the line hears it (`None`: anything may have changed).
pub fn heard(app: &Arc<App>, topics: Option<&[String]>) {
    for topic in TOPICS {
        if topics.is_none_or(|topics| topics.iter().any(|one| one == topic)) {
            schedule(app, topic);
        }
    }
}

/// The topic's read: 250 ms from now, or its gap after its last, whichever is later (one at a time).
fn schedule(app: &Arc<App>, topic: &'static str) {
    let wait = {
        let mut state = app.team_feed.state.lock();
        let one = state.pending.entry(topic).or_insert((false, 0));
        if one.0 {
            return;
        }
        one.0 = true;
        DEBOUNCE_MS.max((one.1 + gap_ms(topic)).saturating_sub(now_ms()))
    };
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(wait)).await;
        let Some(app) = weak.upgrade() else { return };
        let refreshes: Vec<Refresh> = {
            let mut state = app.team_feed.state.lock();
            state.pending.insert(topic, (false, now_ms()));
            state
                .refreshes
                .get(topic)
                .map(|list| {
                    list.iter()
                        .map(|(_, refresh)| Arc::clone(refresh))
                        .collect()
                })
                .unwrap_or_default()
        };
        app.store
            .events
            .emit_value(&json!({ "type": "team", "topics": [topic] }));
        for refresh in refreshes {
            refresh();
        }
    });
}

/// `refresh` on each notice of `topic` (after its debounce and gap) until the handle is dropped.
pub fn on(app: &Arc<App>, topic: &str, refresh: Refresh) -> On {
    let id = app.team_feed.next.fetch_add(1, Ordering::Relaxed);
    app.team_feed
        .state
        .lock()
        .refreshes
        .entry(topic.to_owned())
        .or_default()
        .push((id, refresh));
    On {
        app: Arc::downgrade(app),
        topic: topic.to_owned(),
        id,
    }
}

/// Whether the feed is live now: this Edit's relay sends it and the line is healthy.
pub fn live(app: &Arc<App>) -> bool {
    connect(app);
    let followed = app.team_feed.state.lock().followed.clone();
    followed.is_some_and(|base| crate::machines_line::line(app, &base).feed_live())
}

/// How often a poller of a topic reads now: `old` without the feed, the reconciliation rate with it.
pub fn every(app: &Arc<App>, old: u64) -> u64 {
    if live(app) {
        old.max(RECONCILE_MS)
    } else {
        old
    }
}

/// Whether a poller ticking every `old` reads on this tick, its last read at `last`.
pub fn due(app: &Arc<App>, old: u64, last: u64, now: u64) -> bool {
    now.saturating_sub(last) >= every(app, old).saturating_sub(1_000.min(old / 2))
}
