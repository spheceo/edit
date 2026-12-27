//! What Edit does to an edit itself when an agent's turn on it ends, one project at a time, in order: its one-sided
//! speech put in both ears (ears.rs), then, when the turn changed the edit, the house words muted and starred
//! (house_pass.rs) and the gunfire lowered (gunfire_pass.rs), each of which the person reads in one line when it did
//! something. `finish_edit` does the same three. The exports the agent made only to check its
//! work go too (exports/managed.rs `drop_checks`).
//!
//! The agent says when a turn starts and ends (agent/mod.rs). A turn that ends while another of the project's chats
//! is still going leaves the house words to that one's end.

use std::sync::Arc;

use crate::{diag, App};

/// One project's pass at a time: each reads sound off the disk.
static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A turn on `project` started.
pub fn started(app: &App, project: &str) {
    if let Some(live) = app.store.get(project) {
        app.agent.checks.started(project, live);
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
        match run(&app, &project).await {
            Ok(true) => return, // The background check owns the completion notice.
            Ok(false) => {}
            Err(error) => diag::warn("turn end", &format!("{project}: {error}")),
        }
        crate::agent::settle_later(&app, &project);
    });
}

async fn drop_checks(app: &Arc<App>, project: &str) {
    let (worker, id) = (Arc::clone(app), project.to_owned());
    let freed = tokio::task::spawn_blocking(move || {
        let Some(live) = worker.store.get(&id) else {
            return 0;
        };
        worker
            .exports
            .drop_checks(worker.store.home(), &id, |path| {
                live.project.media.iter().any(|media| media.path == path)
            })
    })
    .await
    .unwrap_or(0);
    if freed > 0 {
        diag::info(
            "export",
            &format!(
                "{project}: {} MB of the agent's own checks deleted",
                freed / 1_000_000
            ),
        );
    }
}

async fn run(app: &Arc<App>, project: &str) -> Result<bool, String> {
    crate::ears::fix(app, project).await?;
    if crate::agent::work_continues(app, project) {
        return Ok(false);
    }
    drop_checks(app, project).await;
    let Some(from) = app.agent.checks.take(project) else {
        return Ok(false);
    };
    let changed = |live: &crate::store::Live| from.rev != live.rev;
    if !app.store.get(project).as_ref().is_some_and(changed) {
        return Ok(false);
    }
    if let Some(passed) = crate::house_pass::pass(app, project).await? {
        let said = passed.line();
        diag::info("house words", &format!("{project}: {said}"));
        crate::agent::note(app, project, &said);
    }
    if let Some(passed) = crate::gunfire_pass::pass(app, project).await? {
        let said = passed.line();
        diag::info("gunfire", &format!("{project}: {said}"));
        crate::agent::note(app, project, &said);
    }
    crate::effects::render::render_soon(app, project);
    Ok(crate::end_check::launch(app, project, from))
}
