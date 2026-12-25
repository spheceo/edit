//! The first message to a project's agent, given when the project is made (`POST /api/projects/{id}/first-prompt`,
//! local.rs keeps it in `<home>/first-prompts.json`) and sent once its import is done (first_prompt.ts): a new project
//! needs nothing more from anyone until it's ready to check. Looked at every few seconds; one goes when its project
//! is imported, its agent isn't on a turn, and the machine has an agent slot free (slots.rs), oldest first. A project
//! that's gone takes its message with it.
//!
//! A script still being imported or laid out holds it too, as does a channel known to have no teaching yet, and a
//! project paused before it started.
//! Manual requests and tools remain available so the team can teach the channel.

use std::sync::Arc;

use serde_json::Value;

use crate::local::read_first_prompts as read;
use crate::{diag, App};

/// What starts an edit off, as New's Auto-start says it (`NewProject.tsx`, `edit new --start`).
pub const START: &str = "Start the editing workflow.";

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
    app.scheduler.memory_wait(project, false);
    app.agent.state.lock().first_held.remove(project);
    if let Err(error) = crate::local::forget_first_prompt(app.store.home(), project) {
        diag::warn(
            "agent",
            &format!("forgetting {project}'s first message: {error}"),
        );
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

/// An initial cloud read that failed or timed out is not evidence of an empty lane.
fn untaught(app: &App, places: &[String]) -> bool {
    !places.is_empty() && crate::skills::known(app) && !crate::skills::taught_anything(app, places)
}

async fn waiting_for_teaching(app: &Arc<App>, project: &edit_core::Project) -> bool {
    if !crate::agent_library::enabled(app) || project.channel.as_deref().is_none_or(str::is_empty) {
        return false;
    }
    // Group membership can change while the first message is waiting. Refresh
    // the two cached reads together before resolving the edit lane and its group.
    tokio::join!(crate::channels::refresh(app), crate::skills::refresh(app));
    untaught(app, &crate::skills::places_of_project(project))
}

/// One look at a time; let go however it ends.
struct Sending(Arc<App>);
impl Drop for Sending {
    fn drop(&mut self) {
        self.0.agent.state.lock().first_sending = false;
    }
}

/// Sends each waiting message whose project is ready: imported, taught, and its agent not on a turn.
pub async fn send_ready(app: &Arc<App>) {
    {
        let mut state = app.agent.state.lock();
        if state.first_sending {
            return;
        }
        state.first_sending = true;
    }
    let _sending = Sending(Arc::clone(app));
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
        crate::clean::prepare::voicing(app, &live.project);
        if importing(app, &project) {
            continue;
        }
        super::ensure_loaded(app, &project).await;
        if app.agent.running(&project) {
            continue;
        }
        // Paused before it started, while its footage came in (#246): the message goes once it's resumed.
        if app.agent.paused(&project) {
            app.agent
                .state
                .lock()
                .first_held
                .insert(project.clone(), "waiting: the project is paused".to_owned());
            continue;
        }
        if waiting_for_teaching(app, &live.project).await {
            app.agent.state.lock().first_held.insert(
                project.clone(),
                "waiting for the channel to be taught".to_owned(),
            );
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
            // On its own task: a look that breaks is said, and the next still comes.
            if let Err(error) = tokio::spawn(async move { send_ready(&app).await }).await {
                diag::error("agent", &format!("sending the first messages: {error}"));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        agent_library::{own_key, GLOBAL},
        skills::{use_for_tests, Skill},
    };

    #[tokio::test]
    async fn only_a_known_untaught_channel_holds_the_first_message() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let places = vec!["channel--edit".to_owned(), "group--edit".to_owned()];
        use_for_tests(&app, vec![], vec![], false);
        assert!(!untaught(&app, &places));
        use_for_tests(&app, vec![Skill::new(GLOBAL, "Shared")], vec![], true);
        assert!(untaught(&app, &places));
        assert!(!untaught(&app, &[]));
        let mut lesson = Skill::new("pins", "Red");
        lesson.key = Some(own_key("skill", &places[0], "pins"));
        use_for_tests(&app, vec![lesson], vec![], true);
        assert!(!untaught(&app, &places));
        use_for_tests(
            &app,
            vec![],
            vec![(own_key("sound", &places[1], "rise"), "rise".into())],
            true,
        );
        assert!(!untaught(&app, &places));
    }
}
