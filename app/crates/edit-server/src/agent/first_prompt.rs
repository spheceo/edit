//! The first message to a project's agent, given when the project is made (`POST /api/projects/{id}/first-prompt`,
//! local.rs keeps it in `<home>/first-prompts.json`) and sent once its import is done (first_prompt.ts): a new project
//! needs nothing more from anyone until it's ready to check. Looked at every few seconds; one goes when its project
//! is imported, its agent isn't on a turn, and the machine has an agent slot free (slots.rs), oldest first. A project
//! that's gone takes its message with it.
//!
//! A script still being imported or laid out holds it too (its job, or blocks not placed yet). Left for a later
//! slice: a channel not taught yet (the teaching gate, S6a-2) holding it.

use std::path::Path;
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::{diag, App};

fn file_of(home: &Path) -> std::path::PathBuf {
    home.join("first-prompts.json")
}

fn read(home: &Path) -> Map<String, Value> {
    std::fs::read_to_string(file_of(home))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Every first message still waiting, oldest first: its project, since when, and why it hasn't gone (`None`: its
/// import).
pub fn waiting_all(app: &App) -> Vec<(String, u64, Option<String>)> {
    let held = app.agent.first_held();
    let mut out: Vec<(String, u64, Option<String>)> = read(app.store.home())
        .into_iter()
        .map(|(project, given)| {
            let at = given.get("at").and_then(Value::as_u64).unwrap_or(0);
            let why = held.get(&project).filter(|why| !why.is_empty()).cloned();
            (project, at, why)
        })
        .collect();
    out.sort_by_key(|(_, at, _)| *at);
    out
}

fn forget(app: &App, project: &str) {
    app.agent.state.lock().first_held.remove(project);
    let home = app.store.home();
    let mut now = read(home);
    if now.remove(project).is_some() {
        if let Err(error) =
            crate::files::write_atomic(&file_of(home), Value::Object(now).to_string().as_bytes())
        {
            diag::warn(
                "agent",
                &format!("forgetting {project}'s first message: {error}"),
            );
        }
    }
}

/// Whether a project's import is still under way (or waits on the person).
fn importing(app: &App, project: &str) -> bool {
    let durable = app.jobs.list().iter().any(|job| {
        job.live()
            && job.project == project
            && (job.kind == "import" || job.kind == crate::script_import::KIND)
    });
    // A script's import, until it's done (failed or waiting on the person too), and a script not laid out yet.
    let script = app
        .project_scripts
        .get(project)
        .is_some_and(|job| job.get("state").and_then(serde_json::Value::as_str) != Some("done"));
    durable
        || script
        || app
            .store
            .get(project)
            .is_some_and(|live| crate::project_script::unfinished(&live.project))
}

/// Sends each waiting message whose project is ready: imported, and its agent not on a turn.
pub async fn send_ready(app: &Arc<App>) {
    {
        let mut state = app.agent.state.lock();
        if state.first_sending {
            return;
        }
        state.first_sending = true;
    }
    let home = app.store.home().to_path_buf();
    let waiting = tokio::task::spawn_blocking(move || read(&home))
        .await
        .unwrap_or_default();
    let mut order: Vec<(String, String, u64)> = waiting
        .into_iter()
        .filter_map(|(project, given)| {
            let text = given.get("text")?.as_str()?.to_owned();
            Some((
                project,
                text,
                given.get("at").and_then(Value::as_u64).unwrap_or(0),
            ))
        })
        .collect();
    order.sort_by_key(|(_, _, at)| *at);
    for (project, text, _) in order {
        let Some(live) = app.store.get(&project) else {
            // The project went: its message goes with it.
            let (app, project) = (Arc::clone(app), project.clone());
            let _ = tokio::task::spawn_blocking(move || forget(&app, &project)).await;
            continue;
        };
        if importing(app, &project) {
            continue;
        }
        super::ensure_loaded(app, &project).await;
        if app.agent.running(&project) {
            continue;
        }
        // The machine's agent turns at their most: it starts as one frees, oldest first.
        let (cap, level) = super::slots::limits(app);
        let slot = match super::slots::take_slot(app, &project, cap, level) {
            Ok(slot) => {
                app.agent
                    .state
                    .lock()
                    .first_held
                    .insert(project.clone(), String::new());
                slot
            }
            Err(why) => {
                app.agent
                    .state
                    .lock()
                    .first_held
                    .insert(project.clone(), why);
                continue;
            }
        };
        let sent = async {
            super::may_write(app, &project).await?;
            super::send(app, &project, &text, None, None, "", Vec::new()).await
        }
        .await;
        drop(slot);
        match sent {
            Ok(()) => {
                diag::info(
                    "agent",
                    &format!(
                        "{}: its import is done, so its first message went to the agent",
                        live.project.name
                    ),
                );
                let (app, project) = (Arc::clone(app), project.clone());
                let _ = tokio::task::spawn_blocking(move || forget(&app, &project)).await;
            }
            Err(error) => diag::warn(
                "agent",
                &format!(
                    "{}: sending its first message: {error}; trying again",
                    live.project.name
                ),
            ),
        }
    }
    app.agent.state.lock().first_sending = false;
}

/// Looks at the waiting messages every few seconds while the app lives.
pub fn start(app: &Arc<App>) {
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        loop {
            let every = match weak.upgrade() {
                Some(app) => app.agent.timing().first_prompt_every,
                None => return,
            };
            tokio::time::sleep(every).await;
            let Some(app) = weak.upgrade() else { return };
            if app.agent.state.lock().quitting {
                return;
            }
            send_ready(&app).await;
        }
    });
}
