//! How many agent turns run at once on this machine, and what a running one is doing (agent_slots.ts,
//! turn_status.ts). One turn for every 8 GB of memory (an 8 GB Air one, a 16 GB Mac two, at most four), none new
//! while memory is short. What waits for a slot is work nobody is watching start (a new project's first message);
//! a person's own message is never held. A slot is taken in the same step as it's found free, and held until the
//! turn shows as running or its start failed. A turn blocked on renders (`agent::while_waiting`) lends its slot: up
//! to one lent turn per slot.
//!
//! A running turn in one line, for `edit tasks`, `/api/host/agents` and Home: how long it has run, whether it waits
//! on renders now, and the agent's latest words ("working · 34 min so far · waiting on renders · last: “…”").

use std::sync::Arc;

use serde_json::{json, Value};

use crate::files::now_ms;
use crate::memory::Level;
use crate::App;

const GB: u64 = 1_000_000_000;
/// Memory a turn is given, for the cap.
const PER_TURN_BYTES: u64 = 8 * GB;
const MOST: usize = 4;
/// Turns a slot holds at most: its own and the one it lends while that one waits.
const LENT_PER_SLOT: usize = 2;
/// The longest the agent's latest words run in a line.
const LAST_MOST: usize = 90;

/// The most agent turns this machine runs at once.
pub fn agent_cap(total_bytes: u64) -> usize {
    usize::try_from(total_bytes / PER_TURN_BYTES)
        .unwrap_or(MOST)
        .clamp(1, MOST)
}

/// This machine's cap.
pub fn cap() -> usize {
    agent_cap(crate::memory::total_memory())
}

/// The cap and memory a turn nobody is watching starts against (a test's own, when it set one).
pub fn limits(app: &App) -> (usize, Level) {
    match app.agent.timing().slots {
        Some(cap) => (cap, Level::Ok),
        None => (cap(), app.platform.headroom.headroom().memory.level),
    }
}

/// Why a turn nobody is watching start can't start now, or `None` (`running`: the projects with turns).
pub fn slot_why(running: usize, cap: usize, memory: Level) -> Option<String> {
    if running >= cap {
        return Some(format!(
            "{running} agent turn{} running here, the most this machine runs at once",
            if running == 1 { "" } else { "s" }
        ));
    }
    match memory {
        Level::Ok => None,
        Level::Tight => Some("memory is nearly out here".to_owned()),
        Level::Low => Some("memory is short here".to_owned()),
    }
}

/// A slot held for a turn being started: let go once it's running or its start failed.
pub struct Slot {
    app: Option<Arc<App>>,
    ticket: u64,
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Some(app) = self.app.take() {
            app.agent.release_slot(self.ticket);
        }
    }
}

/// A slot for a new turn on `project`, taken now, or why it waits (`cap` and `memory` stand in, in tests).
pub fn take_slot(app: &Arc<App>, project: &str, cap: usize, memory: Level) -> Result<Slot, String> {
    let _claim = app.scheduler.agent_claim.lock();
    let running = app.agent.running_projects();
    if running.iter().any(|one| one == project) {
        app.scheduler.memory_wait(project, false);
        return Ok(Slot {
            app: None,
            ticket: 0,
        });
    }
    let mut all: Vec<String> = running.clone();
    for one in app.agent.slots_taken() {
        if !all.contains(&one) {
            all.push(one);
        }
    }
    // A turn waiting on renders doesn't count against the cap; the lent turns it allows do.
    let busy = all
        .iter()
        .filter(|one| !app.agent.waits_now(one) || !running.contains(one))
        .count();
    let lent = all.len() - busy;
    let why = slot_why(busy, cap, memory).or_else(|| {
        (all.len() >= cap * LENT_PER_SLOT).then(|| {
            format!(
                "{} agent turns running here, {lent} of them waiting on renders: the most this machine runs at once",
                all.len()
            )
        })
    });
    if let Some(mut why) = why {
        why.push_str(
            &app.scheduler
                .memory_wait(project, busy < cap && memory != Level::Ok),
        );
        return Err(why);
    }
    app.scheduler.memory_wait(project, false);
    Ok(Slot {
        ticket: app.agent.take_slot_ticket(project),
        app: Some(Arc::clone(app)),
    })
}

/// The first line of what the agent said, cut to a line's length.
pub fn last_line(text: &str) -> String {
    let first = text.trim().lines().next().unwrap_or("");
    let cleaned: String = first
        .chars()
        .filter(|c| !matches!(c, '*' | '_' | '`' | '#' | '>'))
        .collect();
    let line = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > LAST_MOST {
        format!(
            "{}…",
            super::chat::take_chars(&line, LAST_MOST - 1).trim_end()
        )
    } else {
        line
    }
}

/// "<1 min", "34 min", "1 h 5 min": how long, by the minute.
pub fn span(ms: u64) -> String {
    let minutes = ms / 60_000;
    if minutes < 1 {
        return "<1 min".to_owned();
    }
    if minutes < 60 {
        return format!("{minutes} min");
    }
    let rest = minutes % 60;
    if rest == 0 {
        format!("{} h", minutes / 60)
    } else {
        format!("{} h {rest} min", minutes / 60)
    }
}

/// `project`'s turn now: `{running, since, last, waiting}`.
pub fn turn_status(app: &App, project: &str) -> Value {
    match app.agent.turn_now(project) {
        None => json!({ "running": false, "since": null, "last": null, "waiting": false }),
        Some((since, said)) => json!({
            "running": true,
            "since": (since > 0).then_some(since),
            "last": said.map(|said| last_line(&said)),
            "waiting": app.agent.waits_now(project),
        }),
    }
}

/// "working · 34 min so far · waiting on renders · last: “…”".
pub fn working_line(since: Option<u64>, last: Option<&str>, waiting: bool, now: u64) -> String {
    let mut parts = vec!["working".to_owned()];
    if let Some(since) = since {
        parts.push(format!("{} so far", span(now.saturating_sub(since))));
    }
    if waiting {
        parts.push("waiting on renders".to_owned());
    }
    if let Some(last) = last {
        parts.push(format!("last: “{last}”"));
    }
    parts.join(" · ")
}

/// `/api/host/agents`: the cap, each turn running here, and each first message waiting for a slot (project_state.ts).
pub fn host_agents(app: &App) -> Value {
    let now = now_ms();
    let name_of = |project: &str| {
        app.store
            .get(project)
            .map(|live| live.project.name.clone())
            .unwrap_or_default()
    };
    let running: Vec<Value> = app
        .agent
        .running_projects()
        .into_iter()
        .map(|project| {
            let status = turn_status(app, &project);
            let since = status.get("since").and_then(Value::as_u64);
            let last = status
                .get("last")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let waiting = status.get("waiting").and_then(Value::as_bool) == Some(true);
            let turn = app
                .agent
                .turn_use(&project)
                .map(|one| super::models::use_json(&one));
            json!({
                "project": project,
                "short": crate::routes::short_id(&project),
                "name": name_of(&project),
                "since": since,
                "line": working_line(since, last.as_deref(), waiting, now),
                "budget": app.agent.budget_of(&project).map(super::chat::js_number),
                "turn": turn,
            })
        })
        .collect();
    let waiting: Vec<Value> = super::first_prompt::waiting_all(app)
        .into_iter()
        .map(|(project, at, why)| {
            json!({
                "project": project,
                "short": crate::routes::short_id(&project),
                "name": name_of(&project),
                "since": at,
                "why": why,
            })
        })
        .collect();
    json!({ "cap": limits(app).0, "running": running, "waiting": waiting })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_turn_for_every_eight_gigabytes() {
        assert_eq!(agent_cap(8 * GB), 1);
        assert_eq!(agent_cap(4 * GB), 1);
        assert_eq!(agent_cap(16 * GB), 2);
        assert_eq!(agent_cap(128 * GB), 4);
        assert_eq!(
            slot_why(1, 1, Level::Ok).as_deref(),
            Some("1 agent turn running here, the most this machine runs at once")
        );
        assert_eq!(
            slot_why(0, 1, Level::Low).as_deref(),
            Some("memory is short here")
        );
        assert_eq!(slot_why(0, 2, Level::Ok), None);
    }

    #[test]
    fn a_running_turn_reads_in_a_line() {
        assert_eq!(span(30_000), "<1 min");
        assert_eq!(span(34 * 60_000), "34 min");
        assert_eq!(span(65 * 60_000), "1 h 5 min");
        assert_eq!(span(120 * 60_000), "2 h");
        assert_eq!(
            last_line("**Graphics** are done.\nMore"),
            "Graphics are done."
        );
        assert_eq!(
            working_line(Some(0), Some("Done"), true, 34 * 60_000),
            "working · 34 min so far · waiting on renders · last: “Done”"
        );
        assert_eq!(last_line(&"a".repeat(200)).chars().count(), 90);
    }
}
