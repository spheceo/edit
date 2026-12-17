//! What Edit does to an edit itself when an agent's turn on it ends, one project at a time, in order: its one-sided
//! speech put in both ears (ears.rs), then, when the turn changed the edit, the house words muted and starred
//! (house_pass.rs), which the person reads in one line when it did something. `finish_edit` does the same two.
//!
//! The agent says when a turn starts and ends (agent/mod.rs). A turn that ends while another of the project's chats
//! is still going leaves the house words to that one's end.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;

use crate::{diag, App};

/// Each project's revision when the earliest turn not yet gone over began.
static BEGAN: LazyLock<Mutex<HashMap<String, u64>>> = LazyLock::new(Mutex::default);
/// One project's pass at a time: each reads sound off the disk.
static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A turn on `project` started.
pub fn started(app: &App, project: &str) {
    if let Some(live) = app.store.get(project) {
        BEGAN.lock().entry(project.to_owned()).or_insert(live.rev);
    }
}

/// A turn on `project` ended: its passes run behind it.
pub fn ended(app: &Arc<App>, project: &str) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let (app, project) = (Arc::clone(app), project.to_owned());
    runtime.spawn(async move {
        let _turn = ONE.lock().await;
        if let Err(error) = run(&app, &project).await {
            diag::warn("turn end", &format!("{project}: {error}"));
        }
    });
}

async fn run(app: &Arc<App>, project: &str) -> Result<(), String> {
    crate::ears::fix(app, project).await?;
    if app
        .agent
        .running_projects()
        .iter()
        .any(|one| one == project)
    {
        return Ok(());
    }
    let from = BEGAN.lock().remove(project);
    let changed = |live: &crate::store::Live| from.is_some_and(|rev| rev != live.rev);
    if !app.store.get(project).as_ref().is_some_and(changed) {
        return Ok(());
    }
    if let Some(passed) = crate::house_pass::pass(app, project).await? {
        let said = passed.line();
        diag::info("house words", &format!("{project}: {said}"));
        crate::agent::note(app, project, &said);
    }
    Ok(())
}
