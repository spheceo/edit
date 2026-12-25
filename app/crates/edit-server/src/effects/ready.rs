//! What an edit goes out with is ready (effects.ts `waitForRenders`, broll.ts `waitForMaps`/`waitForSmoothing`): an
//! export, a share or a language's copy never goes out with a clear picture where a graphic is, or a slowed shot still
//! stuttering. The renders it waits on are started here; one drawn over another goes once that one has landed (a look
//! every `LOOK`, which starts whatever has come to need drawing). Ends once every one is of its code, one failed, the
//! asker's Cancel, or past `most`.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{render, Needed};
use crate::App;

/// How long an export or a share waits for its graphics (each share's try: it goes on by itself after).
pub const MOST: Duration = Duration::from_secs(20 * 60);
const LOOK: Duration = Duration::from_secs(1);
const STILL: &str = "still rendering";

/// Whether `message` says the graphics weren't done in time: they finish by themselves, so a share waits and goes on.
pub fn still_rendering(message: &str) -> bool {
    message.contains(STILL) || message.contains("effect is waiting behind")
}

/// The graphics on `project`'s timeline not rendered from their code as it is (only those in `only` when given).
pub async fn unready(
    app: &Arc<App>,
    project: &str,
    only: Option<&HashSet<String>>,
) -> Result<Vec<Needed>, String> {
    if let Some(live) = app.store.get(project) {
        if live.project.media.iter().any(|m| m.effect.is_some()) {
            super::versions::bring(app, project).await;
        }
    }
    let (worker, id) = (Arc::clone(app), project.to_owned());
    let only = only.cloned();
    let (needed, only) = tokio::task::spawn_blocking(move || {
        let mut only = only;
        if let (Some(names), Some(live)) = (&mut only, worker.store.get(&id)) {
            let mut queue = names.iter().cloned().collect::<Vec<_>>();
            while let Some(name) = queue.pop() {
                if super::folder(&worker.store, &id, &name)
                    .is_ok_and(|dir| dir.join(super::BENEATH_MARK).is_file())
                {
                    for below in crate::effect_beneath::graphics_below(&live.project, &name) {
                        if names.insert(below.clone()) {
                            queue.push(below);
                        }
                    }
                }
            }
        }
        (worker.effects.needed(&worker.store, &id), only)
    })
    .await
    .map_err(|error| error.to_string())?;
    Ok(needed
        .into_iter()
        .filter(|one| !one.fresh && only.as_ref().is_none_or(|only| only.contains(&one.name)))
        .collect())
}

/// Waits for `project`'s graphics (only those in `only` when given), starting any not under way.
pub async fn renders(
    app: &Arc<App>,
    project: &str,
    only: Option<&HashSet<String>>,
    most: Duration,
    stop: Option<&AtomicBool>,
) -> Result<(), String> {
    let began = Instant::now();
    let mut first = true;
    let mut _request = None;
    let mut _waiting = None;
    loop {
        if stop.is_some_and(|stop| stop.load(Ordering::Acquire)) {
            return Err("cancelled while waiting for its graphics".into());
        }
        let todo = unready(app, project, only).await?;
        if todo.is_empty() {
            return Ok(());
        }
        // Exports and reviews boost only their outstanding effects. Dropping
        // the wait (including timeout or cancellation) removes the boost.
        _waiting = Some(
            app.effects
                .renders
                .turns
                .waiting(project, todo.iter().map(|one| one.name.clone()).collect()),
        );
        let mut idle = false;
        for one in &todo {
            let Some(current) = &one.current else {
                return Err(format!(
                    "The {} effect was made on another computer and never rendered there: open the project there to render it.",
                    one.name
                ));
            };
            let state = app.effects.renders.state(project, &one.name, &current.key);
            match state {
                // Room is made by a person: said now, not after an hour's wait, and tried again by itself as any
                // full disk is.
                Some(said) if !first && said.starts_with(render::NO_ROOM) => {
                    return Err(format!("The {} effect is {said}", one.name));
                }
                Some(said) if !first && said.starts_with("its render failed") => {
                    return Err(format!("The {} effect: {said}", one.name));
                }
                Some(said) if began.elapsed() > most => {
                    return Err(match said.strip_prefix("rendering, ") {
                        _ if said.starts_with("waiting behind") => {
                            format!(
                                "The {} effect is {said}: export again once it's done.",
                                one.name
                            )
                        }
                        Some(frames) => format!(
                            "The {} effect is {STILL} ({frames}): export again in a minute or two.",
                            one.name
                        ),
                        None => format!(
                            "The {} effect is {STILL}: export again in a minute or two.",
                            one.name
                        ),
                    });
                }
                Some(_) => {}
                None => idle = true,
            }
        }
        if began.elapsed() > most {
            return Err(format!(
                "Its graphics are {STILL}: export again in a minute or two."
            ));
        }
        // One that failed before is tried again once for this; one that only now needs drawing is started as it does.
        if first {
            _request = render::request(app, project).await?;
        }
        if first || idle {
            let targets: Vec<_> = if only.is_some() {
                todo.iter().map(|one| Some(one.name.as_str())).collect()
            } else {
                vec![None]
            };
            for target in targets {
                render::start_renders(app, project, target, render::Trigger::Export { first })
                    .await
                    .map_err(|error| error.to_string())?;
            }
        }
        first = false;
        rest(stop).await?;
    }
}

/// Whether `project` has slowed shots smoothing in the background now.
pub fn smoothing_now(app: &App, project: &str) -> bool {
    crate::mcp::tools::footage::smoothing_count(app, project) > 0
}

/// Waits for `project`'s slowed shots still smoothing in the background to be swapped in. Past `most` the edit goes as
/// it is: a slowed shot plays, only less smoothly.
pub async fn smoothing(
    app: &Arc<App>,
    project: &str,
    most: Duration,
    stop: Option<&AtomicBool>,
) -> Result<(), String> {
    let began = Instant::now();
    while began.elapsed() < most && smoothing_now(app, project) {
        rest(stop).await?;
    }
    Ok(())
}

async fn rest(stop: Option<&AtomicBool>) -> Result<(), String> {
    if stop.is_some_and(|stop| stop.load(Ordering::Acquire)) {
        return Err("cancelled while waiting for its graphics".to_owned());
    }
    tokio::time::sleep(LOOK).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_graphics_still_rendering_wait() {
        for said in [
            "The map effect is still rendering (3 of 90 frames): export again in a minute or two.",
            "The map effect is waiting behind another effect's render: export again once it's done.",
            "Its graphics are still rendering: export again in a minute or two.",
        ] {
            assert!(super::still_rendering(said), "{said}");
        }
        assert!(!super::still_rendering(
            "The map effect: its render failed: Chrome never answered"
        ));
    }
}
