//! An admin on a computer that isn't theirs, through its tunnel (tunnel.rs): only while its owner lets admins in
//! ("Let admins access my computers", on the accounts site: off until a teammate turns it on, on for an admin's own
//! computers until they turn it off). The person signed in here never passes through this: their website, phone, bots,
//! CLI and own admin commands work as they do.
//!
//! This Edit asks the accounts site itself (`POST /app/support`, with the owner's token and who is knocking): the
//! caller's token alone isn't enough, since it can be up to ten minutes old. A yes stands for `YES_MS`; anything but
//! a yes is a no, an accounts site that can't be reached too. Asked again every `AGAIN` while something of theirs is
//! still going, so a stream, a socket or a command ends within half a minute of the owner turning it off, the admin
//! no longer being one, or the owner signing out (that one at once).
//!
//! The owner sees it: a notice here (once in ten minutes for each admin), and the accounts site keeps who, on which
//! computer, for what (`USES`) and when. Never the command or what was read.
//!
//! What an admin left going (an update when idle, work held back, an agent they sent something) is theirs in
//! `<home>/admin-asked.json`, and goes with their access: looked at every minute with the idle watch
//! (remote_actions.rs). Only a definite no takes it back, never a site that can't be reached; the update waits too then.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::files::now_ms;
use crate::{diag, App};

const YES_MS: u64 = 10_000;
const AGAIN: Duration = Duration::from_secs(15);
const TOLD_MS: u64 = 10 * 60_000;
/// A web view an admin opened on someone else's computer: shorter than the accounts site remembers a sign-out for.
pub const SESSION_MS: u64 = 60 * 60_000;

/// An admin who isn't the person signed in here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guest {
    pub sub: String,
    /// When their token was made (seconds): one from before they were signed out is refused.
    pub issued: u64,
    pub name: String,
}

/// Why they're not let in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The accounts site says no.
    No(&'static str),
    /// It couldn't be asked.
    Unknown,
}

impl Refused {
    pub fn words(&self) -> &'static str {
        match self {
            Self::No(why) => why,
            Self::Unknown => {
                "Couldn't check whether admins may access this computer, so nobody was let in. Try again."
            }
        }
    }
}

struct Yes {
    until: u64,
    uses: HashSet<&'static str>,
}

/// Who has been let in lately.
pub struct Support {
    yes: Mutex<HashMap<(String, u64), Yes>>,
    told: Mutex<HashMap<String, u64>>,
    /// One question at a time: a page's fifty requests are answered by the first one's.
    asking: tokio::sync::Mutex<()>,
    /// One change to what's left for later at a time.
    later: Mutex<()>,
    again_ms: AtomicU64,
}

impl Default for Support {
    fn default() -> Self {
        Self {
            yes: Mutex::default(),
            told: Mutex::default(),
            asking: tokio::sync::Mutex::default(),
            later: Mutex::default(),
            again_ms: AtomicU64::new(u64::try_from(AGAIN.as_millis()).unwrap_or(15_000)),
        }
    }
}

impl Support {
    /// Tests: asked again this often, and no yes kept.
    pub fn ask_every_for_tests(&self, ms: u64) {
        self.again_ms.store(ms, Ordering::Release);
        self.yes.lock().clear();
    }

    /// Nobody is let in on an answer from before (a sign-in change).
    pub fn forget(&self) {
        self.yes.lock().clear();
    }
}

/// What a request is, as the owner reads it (the accounts site's `USES`).
pub fn use_of(method: &axum::http::Method, path: &str) -> &'static str {
    let writes = !matches!(*method, axum::http::Method::GET | axum::http::Method::HEAD);
    match path {
        "/remote/diagnostics" | "/api/diagnostics" | "/api/memory" => "diagnostics",
        "/remote/logs" | "/api/logs" | "/api/host/logs" => "logs",
        "/api/exports/folder" | "/api/exports/list" => "files",
        "/api/agent" if writes => "agent",
        _ if writes
            && (agent_asked(path).is_some()
                || path.ends_with("/chat")
                || path.contains("/tools/")) =>
        {
            "agent"
        }
        _ => "edit",
    }
}

/// The same for an admin command (`POST /remote/admin`).
pub fn use_of_action(action: &str) -> &'static str {
    match action {
        "sh" => "command",
        "restart" => "restart",
        "update" | "update-when-idle" => "update",
        "unstick" | "resume" | "hold" | "release" => "work",
        "say" => "message",
        _ => "edit",
    }
}

async fn ask(app: &Arc<App>, guest: &Guest, what: &str) -> Result<(), Refused> {
    let token = app
        .accounts
        .token_when_ready()
        .await
        .ok_or(Refused::Unknown)?;
    let machine = tokio::task::spawn_blocking(crate::accounts::machine_id)
        .await
        .unwrap_or_default();
    let question = json!({
        "caller": guest.sub,
        "issued": guest.issued.to_string(),
        "what": what,
        "machine": machine,
        "computer": app.machine,
    });
    let answer = app
        .relay
        .http()
        .post(format!("{}/app/support", app.accounts.url()))
        .bearer_auth(token)
        .timeout(Duration::from_secs(10))
        .header("content-type", "application/json")
        .body(question.to_string())
        .send()
        .await
        .map_err(|_| Refused::Unknown)?;
    if answer.status() != reqwest::StatusCode::OK {
        return Err(Refused::Unknown);
    }
    let said: Value = answer
        .text()
        .await
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .ok_or(Refused::Unknown)?;
    match (
        said.get("allowed").and_then(Value::as_bool),
        said.get("why").and_then(Value::as_str),
    ) {
        (Some(true), _) => Ok(()),
        (Some(false), Some("off")) => Err(Refused::No(
            "The person on this computer doesn't let admins access it.",
        )),
        (Some(false), _) => Err(Refused::No(
            "Sign in to Edit again as an admin to reach this computer.",
        )),
        _ => Err(Refused::Unknown),
    }
}

/// Whether `guest` may do `what` here now (`None`: only whether they're still allowed, written down nowhere).
pub async fn let_in(
    app: &Arc<App>,
    guest: &Guest,
    what: Option<&'static str>,
) -> Result<(), Refused> {
    let key = (guest.sub.clone(), guest.issued);
    let known = || {
        app.support.yes.lock().get(&key).is_some_and(|yes| {
            yes.until > now_ms() && what.is_none_or(|what| yes.uses.contains(what))
        })
    };
    if known() {
        return Ok(());
    }
    let _one = app.support.asking.lock().await;
    if known() {
        return Ok(());
    }
    let asked = now_ms();
    if let Err(refused) = ask(app, guest, what.unwrap_or("")).await {
        app.support.yes.lock().remove(&key);
        return Err(refused);
    }
    {
        let mut yes = app.support.yes.lock();
        yes.retain(|_, one| one.until > asked);
        let one = yes.entry(key).or_insert_with(|| Yes {
            until: 0,
            uses: HashSet::new(),
        });
        // Each use is written down again once the last yes has run out.
        if one.until <= asked {
            one.uses.clear();
        }
        one.until = asked + YES_MS;
        one.uses.extend(what);
    }
    if what.is_some() {
        tell(app, guest);
    }
    Ok(())
}

/// The owner told an admin is here, once in ten minutes for each.
fn tell(app: &App, guest: &Guest) {
    let now = now_ms();
    {
        let mut told = app.support.told.lock();
        told.retain(|_, at| now.saturating_sub(*at) < TOLD_MS);
        if told.contains_key(&guest.sub) {
            return;
        }
        told.insert(guest.sub.clone(), now);
    }
    diag::info(
        "support",
        "an admin was let in: its owner allows it, and was told",
    );
    app.platform.window.notify(crate::window::Notice {
        key: format!("admin-access:{}", guest.sub),
        title: format!("{} is accessing this computer", guest.name),
        body: "They're using Edit's admin access. You can turn it off in your account.".to_owned(),
        path: "/".to_owned(),
    });
}

/// Resolves when `guest` may no longer be here: the owner signed out, or the accounts site no longer says yes.
pub async fn ended(app: Arc<App>, guest: Guest) {
    let owner = app.accounts.person().map(|person| person.sub);
    let mut changes = app.accounts.subscribe();
    let every = Duration::from_millis(app.support.again_ms.load(Ordering::Acquire));
    let still = || owner.is_some() && app.accounts.person().map(|person| person.sub) == owner;
    let mut unknown = false;
    let mut next = tokio::time::Instant::now() + every;
    while still() {
        tokio::select! {
            change = changes.recv() => {
                if matches!(change, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                    return;
                }
                continue;
            }
            () = tokio::time::sleep_until(next) => {}
        }
        match let_in(&app, &guest, None).await {
            Ok(()) => unknown = false,
            Err(Refused::No(_)) => return,
            // One question that got lost doesn't cut a command short; two do.
            Err(Refused::Unknown) if unknown => return,
            Err(Refused::Unknown) => unknown = true,
        }
        next = tokio::time::Instant::now() + if unknown { every / 3 } else { every };
    }
}

// ── What an admin left for later ──

/// What one admin left going here.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Later {
    #[serde(flatten)]
    guest: Guest,
    /// Work held back, or an update when idle.
    #[serde(default)]
    held: bool,
    /// Whose agent they sent something (`agent_asked`).
    #[serde(default)]
    agents: Vec<String>,
}

fn asked_file(app: &App) -> PathBuf {
    app.store.home().join("admin-asked.json")
}

fn read_later(app: &App) -> Vec<Later> {
    std::fs::read_to_string(asked_file(app))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_later(app: &App, all: &[Later]) {
    let file = asked_file(app);
    if all.is_empty() {
        let _ = std::fs::remove_file(&file);
        return;
    }
    let text = serde_json::to_vec(all).unwrap_or_default();
    if let Err(error) = crate::files::write_atomic(&file, &text) {
        diag::warn("support", &format!("what an admin asked for: {error}"));
    }
}

/// `guest` left something going here: work held back or an update when idle, or an `agent` with something to do.
pub fn left_for_later(app: &App, guest: &Guest, agent: Option<&str>) {
    let _one = app.support.later.lock();
    let mut all = read_later(app);
    let at = all
        .iter()
        .position(|one| one.guest.sub == guest.sub)
        .unwrap_or_else(|| {
            all.push(Later {
                guest: guest.clone(),
                held: false,
                agents: Vec::new(),
            });
            all.len() - 1
        });
    if let Some(one) = all.get_mut(at) {
        one.guest = guest.clone();
        match agent {
            None => one.held = true,
            Some(id) if !one.agents.iter().any(|kept| kept == id) => one.agents.push(id.to_owned()),
            Some(_) => {}
        }
    }
    write_later(app, &all);
}

/// Whose agent a request sends something to: "projects/p1", "scripts/s1", "ideas/i1" or "thumbnails/t1".
pub fn agent_asked(path: &str) -> Option<String> {
    let (kind, rest) = path
        .strip_prefix("/api/script/")
        .or_else(|| path.strip_prefix("/api/"))?
        .split_once('/')?;
    let (id, does) = rest.split_once('/')?;
    let asks = match kind {
        "projects" => does == "first-prompt" || does == "agent" || does.starts_with("agent/"),
        "scripts" => matches!(does, "revise" | "build" | "auto-edit"),
        "ideas" => matches!(does, "chat" | "repackage"),
        "thumbnails" => does == "chat",
        _ => false,
    };
    asks.then(|| format!("{kind}/{id}"))
}

/// Whether that agent has something going.
fn agent_going(app: &App, agent: &str, projects: &[String]) -> bool {
    match agent.split_once('/') {
        Some(("projects", id)) => projects.iter().any(|one| one == id),
        Some(("scripts", id)) => app.script.working(id),
        Some(("ideas", id)) => crate::ideas::run::is_running(app, id),
        Some(("thumbnails", id)) => crate::thumbnails::run::is_running(app, id),
        _ => false,
    }
}

async fn stop_agent(app: &Arc<App>, agent: &str) {
    match agent.split_once('/') {
        Some(("projects", id)) => {
            crate::agent::stop(app, id, true, true).await;
        }
        Some(("scripts", id)) => {
            if let Err(error) = crate::script::recovery::stop(app, id) {
                diag::warn(
                    "support",
                    &format!("stopping what an admin started: {error}"),
                );
            }
        }
        Some(("ideas", id)) => {
            crate::ideas::run::stop(app, id);
        }
        Some(("thumbnails", id)) => {
            crate::thumbnails::run::stop(app, id);
        }
        _ => {}
    }
}

/// Whether what's left for later may go ahead (the update waiting for idle). An admin who may no longer be here has
/// theirs taken back: held work goes on, the update isn't waited for, and the agents they set going stop. A site that
/// can't be asked takes nothing back, and nothing goes ahead on it.
pub async fn later_allowed(app: &Arc<App>) -> bool {
    let holding =
        || !app.jobs.held().is_empty() || crate::remote_actions::update_waits_for_idle(app);
    let all = {
        let _one = app.support.later.lock();
        let before = read_later(app);
        if before.is_empty() {
            return true;
        }
        let holding = holding();
        let running = app.agent.running_projects();
        let mut all = before.clone();
        for one in &mut all {
            one.held &= holding;
            one.agents.retain(|agent| agent_going(app, agent, &running));
        }
        all.retain(|one| one.held || !one.agents.is_empty());
        write_later(app, &all);
        all
    };
    let mut allowed = true;
    for one in all {
        match let_in(app, &one.guest, None).await {
            Ok(()) => {}
            Err(Refused::Unknown) => allowed &= !one.held,
            Err(Refused::No(_)) => {
                diag::info(
                    "support",
                    "an admin's access ended: what they left going here is taken back",
                );
                if one.held {
                    crate::remote_actions::forget_update_when_idle(app);
                    app.jobs.release().await;
                    allowed = false;
                }
                for agent in &one.agents {
                    stop_agent(app, agent).await;
                }
                let _one = app.support.later.lock();
                let mut left = read_later(app);
                left.retain(|kept| kept.guest.sub != one.guest.sub);
                write_later(app, &left);
            }
        }
    }
    allowed
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Method;

    #[test]
    fn a_request_is_named_for_what_it_does_and_never_says_more() {
        for (method, path, what) in [
            (Method::GET, "/", "edit"),
            (Method::GET, "/api/projects/p1", "edit"),
            (Method::GET, "/api/projects/p1/agent", "edit"),
            (Method::POST, "/api/projects/p1/agent", "agent"),
            (Method::POST, "/api/script/scripts/s1/chat", "agent"),
            (Method::GET, "/remote/logs", "logs"),
            (Method::GET, "/api/logs", "logs"),
            (Method::GET, "/remote/diagnostics", "diagnostics"),
            (Method::GET, "/api/exports/list", "files"),
        ] {
            assert_eq!(use_of(&method, path), what, "{path}");
        }
        for (path, agent) in [
            ("/api/projects/p1/agent", Some("projects/p1")),
            ("/api/projects/p1/agent/queue/q1/steer", Some("projects/p1")),
            ("/api/script/scripts/s1/revise", Some("scripts/s1")),
            ("/api/ideas/i1/chat", Some("ideas/i1")),
            ("/api/thumbnails/t1/chat", Some("thumbnails/t1")),
            ("/api/projects/p1/media", None),
            ("/api/projects/p1", None),
        ] {
            assert_eq!(agent_asked(path).as_deref(), agent, "{path}");
        }
        assert_eq!(use_of_action("sh"), "command");
        assert_eq!(use_of_action("made up"), "edit");
    }
}
