//! What an edit goes out with is ready (effects.ts `waitForRenders`, broll.ts `waitForMaps`/`waitForSmoothing`): an
//! export, a share or a language's copy never goes out with a clear picture where a graphic is, or a slowed shot still
//! stuttering. The renders it waits on are started here; one drawn over another goes once that one has landed (a look
//! every `LOOK`, which starts whatever has come to need drawing). Ends once every one is of its code, one failed, the
//! asker's Cancel, or `most` with none of them getting any further. However long a graphic takes, one still being drawn
//! is waited for (#332: an export gave up after 20 minutes on one that was done 38 minutes later, and never went).

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{render, Needed};
use crate::App;

/// How long an export or a share waits for graphics that get no further (each share's try: it goes on by itself after).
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
    if let Some(live) = app.store.load(project).await {
        if live.project.media.iter().any(|m| m.effect.is_some()) {
            super::versions::bring(app, project).await;
        }
    }
    let (worker, id) = (Arc::clone(app), project.to_owned());
    let only = only.cloned();
    let needed = crate::blocking(move || {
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
        worker.effects.needed_for(&worker.store, &id, |name| {
            only.as_ref().is_none_or(|names| names.contains(name))
        })
    })
    .await?;
    Ok(needed.into_iter().filter(|one| !one.fresh).collect())
}

/// How long it's been since anything that's waited for got further.
struct Further {
    at: Instant,
    seen: Vec<String>,
}

impl Further {
    fn new() -> Self {
        Self {
            at: Instant::now(),
            seen: Vec::new(),
        }
    }

    /// Whether nothing of `now` (how far each is) has changed for `most`.
    fn stuck(&mut self, now: Vec<String>, most: Duration) -> bool {
        if self.seen != now {
            *self = Self {
                at: Instant::now(),
                seen: now,
            };
        }
        self.at.elapsed() > most
    }
}

/// How far each of `todo` is, and while one waits its turn, how far what's ahead of it is.
fn how_far(app: &Arc<App>, project: &str, todo: &[Needed]) -> Vec<String> {
    let mut said: Vec<String> = todo
        .iter()
        .map(|one| {
            let state = one
                .current
                .as_ref()
                .and_then(|current| app.render_state(project, &one.name, &current.key));
            format!("{}: {}", one.name, state.unwrap_or_default())
        })
        .collect();
    if said.iter().any(|one| one.contains("waiting behind")) {
        said.extend(
            render::under_way(app)
                .iter()
                .map(|row| format!("{} {} {}", row["project"], row["effect"], row["drawn"])),
        );
    }
    said
}

/// Waits for `project`'s graphics (only those in `only` when given), starting any not under way.
pub async fn renders(
    app: &Arc<App>,
    project: &str,
    only: Option<&HashSet<String>>,
    most: Duration,
    stop: Option<&AtomicBool>,
) -> Result<(), String> {
    let mut further = Further::new();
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
        let stuck = further.stuck(how_far(app, project, &todo), most);
        for one in &todo {
            let Some(current) = &one.current else {
                return Err(format!(
                    "The {} effect was made on another computer and never rendered there: open the project there to render it.",
                    one.name
                ));
            };
            let state = app.render_state(project, &one.name, &current.key);
            match state {
                // Room is made by a person: said now, not after an hour's wait, and tried again by itself as any
                // full disk is.
                Some(said) if !first && said.starts_with(render::NO_ROOM) => {
                    return Err(format!("The {} effect is {said}", one.name));
                }
                Some(said) if !first && said.starts_with("its render failed") => {
                    return Err(format!("The {} effect: {said}", one.name));
                }
                Some(said) if stuck => {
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
        if stuck {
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
    use super::*;

    #[test]
    fn a_graphic_still_being_drawn_is_waited_for_however_long_it_takes() {
        let most = Duration::from_millis(40);
        let mut further = Further::new();
        for frames in 0..6 {
            std::thread::sleep(Duration::from_millis(20));
            let now = vec![format!("map: rendering, {frames} of 6 frames")];
            assert!(!further.stuck(now, most), "{frames}");
        }
        std::thread::sleep(Duration::from_millis(60));
        assert!(further.stuck(vec!["map: rendering, 5 of 6 frames".into()], most));
    }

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
