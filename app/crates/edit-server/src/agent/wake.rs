//! A turn doesn't stay up for hours watching a render (#233): `wait` on work with a long time left (`LONG`) leaves a
//! wake here and tells the agent to end its turn. Edit starts the next one itself once that work is done or has
//! stopped, and tells the person nothing until then. A message, a Stop or a pause since takes the wake's place, and it
//! goes when `wait` finds the work done in the same turn. Kept in `agent/wakes.json`, so a restart doesn't lose it.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::{last_asked, send_turn, Turn};
use crate::{diag, App};

/// Work with this long left is handed to a wake. A shorter wait costs less than starting a turn again.
pub const LONG: Duration = Duration::from_secs(10 * 60);
/// How Edit's message begins when it starts the agent again: the turn is still the person's message's.
pub const GOES_ON: &str = "(Edit, automatically) What you were waiting for is over";
/// How often the work is looked at.
const EVERY: Duration = Duration::from_secs(3);
/// How long it has to be over: a render that failed can be starting again, and after a restart it hasn't yet.
const OVER: Duration = Duration::from_secs(20);

/// What a project's agent is to be told about.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
struct Wake {
    /// The person's message whose work this is.
    asked: String,
    /// `wait`'s kinds.
    kinds: Vec<String>,
    /// The work, as `wait` said it.
    was: String,
}

#[derive(Default)]
pub struct Wakes(Mutex<BTreeMap<String, Wake>>);

impl Wakes {
    pub fn open(dir: &Path) -> Self {
        let saved = std::fs::read(dir.join("wakes.json")).ok();
        let saved = saved.and_then(|text| serde_json::from_slice(&text).ok());
        Self(Mutex::new(saved.unwrap_or_default()))
    }

    fn change(&self, app: &App, change: impl FnOnce(&mut BTreeMap<String, Wake>)) {
        let text = {
            let mut all = self.0.lock();
            let before = all.clone();
            change(&mut all);
            if *all == before {
                return;
            }
            serde_json::to_string(&*all).unwrap_or_default()
        };
        app.agent
            .disk
            .write(app.agent.dir().join("wakes.json"), text);
    }
}

/// The person's last message to the project's agent, while nothing has stopped it since.
fn asked(app: &App, project: &str) -> Option<String> {
    let state = app.agent.state.lock();
    let chat = state.chats.get(project)?;
    if chat.halted || state.paused.contains(project) || state.quitting {
        return None;
    }
    Some(chat.entries.get(last_asked(&chat.entries)?)?.id.clone())
}

/// What the project's agent goes on by itself after, when it does, and the message that is for.
pub fn waiting(app: &App, project: &str) -> Option<(String, String)> {
    let wake = app.agent.wakes.0.lock().get(project).cloned()?;
    (asked(app, project)? == wake.asked).then_some((wake.was, wake.asked))
}

pub fn pending(app: &App, project: &str) -> bool {
    waiting(app, project).is_some()
}

/// `kinds` were seen to be over in the turn itself.
pub fn forget(app: &App, project: &str, kinds: &[&str]) {
    app.agent.wakes.change(app, |all| {
        if let Some(wake) = all.get_mut(project) {
            wake.kinds.retain(|kind| !kinds.contains(&kind.as_str()));
            if wake.kinds.is_empty() {
                all.remove(project);
            }
        }
    });
}

/// `wake` is used or of no use any more; false when another took its place.
fn done(app: &App, project: &str, wake: &Wake) -> bool {
    let mut mine = false;
    app.agent.wakes.change(app, |all| {
        mine = all.get(project) == Some(wake);
        if mine {
            all.remove(project);
        }
    });
    mine
}

/// The project's agent is started again once `kinds` are over. False when it isn't the project's own chat that waits.
pub fn set(app: &Arc<App>, project: &str, kinds: &[&str], was: &str) -> bool {
    let chats = app.agent.running_chats();
    let mut mine = chats.iter().filter(|key| super::project_of(key) == project);
    if mine.next().map(String::as_str) != Some(project) || mine.next().is_some() {
        return false;
    }
    let Some(asked) = asked(app, project) else {
        return false;
    };
    let wake = Wake {
        asked,
        kinds: kinds.iter().map(|kind| (*kind).to_owned()).collect(),
        was: was.to_owned(),
    };
    let mut known = false;
    app.agent.wakes.change(app, |all| {
        let mut wake = wake;
        if let Some(before) = all.get(project) {
            known = true;
            // Two waits in one turn, each on its own work.
            let more = |kind: &&String| !wake.kinds.contains(kind);
            let kept = before
                .kinds
                .iter()
                .filter(more)
                .cloned()
                .collect::<Vec<_>>();
            if before.asked == wake.asked && !kept.is_empty() {
                wake.kinds.extend(kept);
                wake.was = format!("{}; {}", before.was, wake.was);
            }
        }
        all.insert(project.to_owned(), wake);
    });
    if !known {
        watch(app, project);
    }
    true
}

pub fn attach(app: &Arc<App>) {
    let saved = app.agent.wakes.0.lock().keys().cloned().collect::<Vec<_>>();
    for project in saved {
        watch(app, &project);
    }
}

/// Ends when the wake is used or dropped, or its place taken by a message, a Stop or a pause.
fn watch(app: &Arc<App>, project: &str) {
    let (weak, project) = (Arc::downgrade(app), project.to_owned());
    tokio::spawn(async move {
        let (every, long) = weak.upgrade().map_or((EVERY, OVER), |app| {
            app.agent.timing().wake.unwrap_or((EVERY, OVER))
        });
        let mut over: Option<Instant> = None;
        loop {
            tokio::time::sleep(every).await;
            let Some(app) = weak.upgrade() else { return };
            if app.agent.state.lock().quitting {
                return;
            }
            super::ensure_loaded(&app, &project).await;
            let Some(wake) = app.agent.wakes.0.lock().get(&project).cloned() else {
                return;
            };
            if app.store.get(&project).is_none() || !pending(&app, &project) {
                if done(&app, &project, &wake) {
                    return;
                }
                continue;
            }
            let kinds = wake.kinds.iter().map(String::as_str).collect::<Vec<_>>();
            if crate::mcp::tools::work::running_line(&app, &project, &kinds).is_some() {
                over = None;
                continue;
            }
            if over.get_or_insert_with(Instant::now).elapsed() < long {
                continue;
            }
            // Its turn is still doing something else, or a check of it is.
            let (busy, generation) = {
                let state = app.agent.state.lock();
                let generation = state.chats.get(&project).map(|chat| chat.generation);
                (super::busy(&state, &project), generation)
            };
            if busy {
                continue;
            }
            if !done(&app, &project, &wake) {
                continue;
            }
            diag::info(
                "agent",
                &format!("{project}: going on, as this is over: {}", wake.was),
            );
            let ended = crate::mcp::tools::work::ended_lines(&app, &project, &kinds);
            let text = format!(
                "{GOES_ON} (it was {}).{ended} See how it came out, then finish the task.",
                wake.was
            );
            let turn = Turn {
                text,
                generation,
                ..Turn::default()
            };
            if let Err(error) = send_turn(&app, &project, turn).await {
                diag::warn("agent", &format!("going on in {project}: {error}"));
                super::settle_later(&app, &project);
            }
            return;
        }
    });
}
