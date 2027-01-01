//! An update a person asked for from afar (their bot's `update_computer`, bots.rs `POST /api/bots/update`).
//!
//! Without `pause`, it goes in once nobody uses this computer and nothing runs (remote_actions.rs `watch_idle`). With
//! it, the update is brought down first; then the agents working here are paused after what they're doing, what can't be
//! paused (an export, a script's build, a share) finishes, and Edit starts again on the new build. Saved
//! uploads and agents carry on. They're kept in `update-paused.json` before they're paused, so they carry on however Edit went.
//!
//! What ends the wait: everything else is done, or `MOST` has passed; then the agents carry on at once and the update
//! waits for idle instead. Each chat is paused once: a person who resumes one meanwhile is waited for.
//!
//! Edit is quit and opened again the same way (`restart`, bots.rs `POST /api/bots/restart`, #220): the way out of a
//! hang from afar, so it always ends in a restart. What's running gets `TIDY` to finish; whatever is still going then
//! (or at once, with `now`) is cut off as an update would and carries on once Edit is back: agents their turn, exports
//! and graphics from the parts they've kept.
//!
//! Graphics being drawn when Edit starts again (an update's restart too) are noted in `renders-paused.json`
//! (`keep_renders`) and started again after: nothing else did, and they stood "not rendered" until somebody asked.

use crate::fields::{Fields as _, ObjectField as _};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::config::current_build;
use crate::remote_actions::{
    busy_with, forget_update_when_idle, idle_now, restart_blockers, update_when_idle,
};
use crate::{diag, update, App};

/// The longest agents are held paused for what can't be paused.
const MOST: Duration = Duration::from_secs(60 * 60);
/// How long a restart waits for exports and such to finish: a hung one never does.
const TIDY: Duration = Duration::from_secs(10 * 60);
/// How long after Edit starts its paused agents carry on: the server answers their tools by then.
const AFTER_START: Duration = Duration::from_secs(5);

fn kept(app: &App) -> PathBuf {
    app.store.home().join("update-paused.json")
}

fn read_kept(app: &App) -> Vec<String> {
    crate::files::optional_json(kept(app)).unwrap_or_default()
}

/// How this computer's Edit stands with updates, for a bot: read from what's known, nothing asked for.
pub fn standing(app: &App) -> Value {
    let status = update::snapshot(app);
    let latest = status.text("latest");
    let enabled = status.is_true("enabled");
    let mut state = json!({
        "enabled": enabled,
        "available": (enabled && !latest.is_empty() && latest != current_build()).then_some(latest),
        "phase": status.get("phase"),
        "error": status.get("error"),
        "waits_for_idle": crate::remote_actions::update_waits_for_idle(app),
    });
    if status.text("phase") == "restarting" && !update::restarting() {
        state.put_if_object("waiting_for", json!(waiting_for(app)));
    }
    state
}

fn waiting_for(app: &App) -> Vec<String> {
    if app.updater.pausing.load(Ordering::Acquire) {
        return restart_blockers(app);
    }
    let (idle, why) = idle_now(app);
    if idle {
        vec![]
    } else {
        vec![why]
    }
}

/// Asks for the update: `{updating, now}`, `now` said to the person.
pub async fn ask(app: &Arc<App>, pause: bool) -> Result<Value, String> {
    let status = update::refreshed(app)
        .await
        .map_err(|error| format!("couldn't look for an update just now: {error}"))?;
    let latest = status.text("latest").to_owned();
    let no = |now: String| Ok(json!({ "updating": false, "build": current_build(), "now": now }));
    if !status.is_true("enabled") {
        return no("This Edit runs from its source, so it doesn't update itself.".to_owned());
    }
    if latest.is_empty() || latest == current_build() {
        return no("It has the latest Edit already.".to_owned());
    }
    // Kept first: should anything below fail, the update still goes in once idle.
    update_when_idle(app)?;
    let running = busy_with(app);
    let said = if pause {
        update::install(app, Some(may_restart(app))).await?;
        hold(app);
        if running.is_empty() {
            format!("Updating to {latest} now: Edit starts again by itself in a few minutes.")
        } else {
            format!("Downloading {latest}. Edit pauses the agents, waits for work like exports and shares to finish, then restarts. The agents and background uploads resume automatically. Running now: {}.", running.join(", "))
        }
    } else {
        match idle_now(app) {
            (true, _) => format!("It's idle, so it updates to {latest} in the next few minutes."),
            (false, why) => format!("It updates to {latest} by itself once idle (nobody using it for 20 minutes and nothing running). Now: {why}."),
        }
    };
    diag::info!("remote", "a bot asked for {latest} (pause: {pause})");
    Ok(
        json!({ "updating": true, "build": current_build(), "to": latest, "running": running, "now": said }),
    )
}

/// While agents are held paused (`hold`), as soon as nothing runs; after that, once idle.
fn may_restart(app: &Arc<App>) -> update::CanRestart {
    let weak = Arc::downgrade(app);
    Arc::new(move || {
        let Some(app) = weak.upgrade() else {
            return false;
        };
        let may = waiting_for(&app).is_empty();
        if may {
            forget_update_when_idle(&app);
        }
        may
    })
}

/// Pauses the agents once the update is in place, until Edit starts again on it. One at a time.
fn hold(app: &Arc<App>) {
    if app.updater.pausing.swap(true, Ordering::AcqRel) {
        return;
    }
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        let mut asked = BTreeSet::new();
        let mut since: Option<Instant> = None;
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let Some(app) = weak.upgrade() else { return };
            if update::restarting() {
                return;
            }
            match update::snapshot(&app).text("phase") {
                "downloading" => continue,
                "restarting" => {}
                // It didn't go in: nothing was paused yet, and it's tried again once idle.
                _ => {
                    app.updater.pausing.store(false, Ordering::Release);
                    return;
                }
            }
            if since.get_or_insert_with(Instant::now).elapsed() > MOST {
                app.updater.pausing.store(false, Ordering::Release);
                diag::warn!(
                    "remote",
                    "the update waits for idle after all: {} still running after an hour",
                    busy_with(&app).join(", ")
                );
                carry_on(&app).await;
                return;
            }
            pause_agents(&app, &mut asked).await;
        }
    });
}

/// Quits Edit and opens it again: `{restarting, running, now}`, `now` said to the person.
pub fn restart(app: &Arc<App>, now: bool) -> Result<Value, String> {
    let exe = update::restart_program()
        .map_err(|error| format!("Edit can't open itself again here: {error}"))?;
    if update::restarting() {
        return Ok(json!({ "restarting": true, "now": "It's already starting again." }));
    }
    let running = busy_with(app);
    // An update holding the agents ends in a restart too, but one that hangs is what this is for.
    let held = app.updater.pausing.swap(true, Ordering::AcqRel);
    let waiting = if now { vec![] } else { restart_blockers(app) };
    if held && !now {
        let reason = if waiting.is_empty() {
            "Edit is preparing to restart. Saved transfers resume afterwards.".to_owned()
        } else {
            format!(
                "Edit will restart once this work finishes: {}.",
                waiting.join(", ")
            )
        };
        return Ok(json!({"restarting":true,"running":running,"waiting_for":waiting,"now":reason}));
    }
    diag::warn!("remote", "a bot asked for a restart (now: {now})");
    let said = if waiting.is_empty() {
        let within = if crate::paid::count() > 0 {
            "within 3 minutes (a paid request gets its answer first)"
        } else {
            "in under a minute"
        };
        format!(
            "Edit is closing and opens again by itself {within}. What was running carries on then."
        )
    } else {
        format!("The agents are paused and what's running gets up to {} minutes to finish; then Edit closes, opens again by itself, and everything carries on. Running now: {}.", TIDY.as_secs() / 60, running.join(", "))
    };
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        // The answer goes back first.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let began = Instant::now();
        let mut asked = BTreeSet::new();
        while !now && began.elapsed() < TIDY {
            let Some(app) = weak.upgrade() else { return };
            if update::restarting() {
                return;
            }
            pause_agents(&app, &mut asked).await;
            if restart_blockers(&app).is_empty() {
                break;
            }
            drop(app);
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let Some(app) = weak.upgrade() else { return };
        if !update::restarting() {
            let why = if now {
                "a bot asked for a restart now"
            } else {
                "a bot asked for a restart, and what ran got ten minutes to finish"
            };
            update::restart_into(&app, exe, why);
        }
    });
    Ok(json!({ "restarting": true, "running": running,"waiting_for":waiting, "now": said }))
}

/// Pauses each running chat not asked before, noted on disk first.
pub async fn pause_agents(app: &Arc<App>, asked: &mut BTreeSet<String>) {
    let new: Vec<String> = app
        .agent
        .running_chats()
        .into_iter()
        .filter(|key| asked.insert(key.clone()))
        .collect();
    if new.is_empty() {
        return;
    }
    // With those noted before, but for any a person paused themselves since (`leave_paused`).
    let mut all = read_kept(app);
    all.extend(new.iter().cloned());
    if let Err(error) = std::fs::write(kept(app), json!(all).to_string()) {
        diag::warn!("remote", "agents not paused for the update: {error}");
        return;
    }
    for key in &new {
        diag::info!("remote", "{key}: paused for the update");
        if let Err(error) = crate::agent::pause(app, key).await {
            diag::warn!("remote", "pausing {key} for the update: {error}");
        }
    }
}

/// A person paused `project` themselves while an update held it: it stays paused after.
pub fn leave_paused(app: &App, project: &str) {
    let keys = read_kept(app);
    let left: Vec<&String> = keys
        .iter()
        .filter(|key| crate::agent::project_of(key) != project)
        .collect();
    if left.len() == keys.len() {
        return;
    }
    if let Err(error) = std::fs::write(kept(app), json!(left).to_string()) {
        diag::warn!(
            "remote",
            "keeping {project} paused after the update: {error}"
        );
    }
}

/// The agents paused for an update carry on; one that can't is said to the person.
pub async fn carry_on(app: &Arc<App>) {
    let keys = read_kept(app);
    for (key, error) in crate::agent::carry_on(app, &keys).await {
        diag::warn!("remote", "carrying on {key} after the update: {error}");
        let project = crate::agent::project_of(&key).to_owned();
        let Some(live) = app.store.load(&project).await else {
            continue;
        };
        app.platform.window.notify(crate::window::Notice {
            key: format!("agent:{key}:after-update:{}", crate::files::now_ms()),
            title: "The agent stopped".to_owned(),
            body: format!(
                "{}: paused for an update, and it couldn't carry on: {error}",
                live.project.name
            ),
            path: format!("/p/{project}"),
        });
    }
    let _ = std::fs::remove_file(kept(app));
}

fn kept_renders(app: &App) -> PathBuf {
    app.store.home().join("renders-paused.json")
}

/// Edit is starting again: whose graphics are being drawn, before they're stopped.
pub fn keep_renders(app: &App) {
    let projects = app.effects.renders.busy_projects();
    if projects.is_empty() {
        return;
    }
    if let Err(error) = std::fs::write(kept_renders(app), json!(projects).to_string()) {
        diag::warn!("effects", "graphics to draw again: {error}");
    }
}

/// The graphics a restart stopped, drawn on from the chunks they kept. Said once per project when it can't be: an
/// edit another computer took meanwhile is that one's to draw.
async fn draw_on(app: &Arc<App>, projects: Vec<String>) {
    use crate::effects::render::{start_renders, Trigger};
    for project in projects {
        if app.store.load(&project).await.is_none() {
            continue;
        }
        let mut why = String::new();
        for wait in [0, 20, 60] {
            tokio::time::sleep(Duration::from_secs(wait)).await;
            match start_renders(app, &project, None, Trigger::Manual { force: false }).await {
                Ok(_) => {
                    why.clear();
                    diag::info!(
                        "effects",
                        "{project}: drawing its graphics on after the restart"
                    );
                    break;
                }
                Err(error) => why = error.to_string(),
            }
        }
        if !why.is_empty() {
            diag::warn!(
                "effects",
                "{project}: its graphics weren't drawn on after the restart: {why}"
            );
        }
    }
}

/// Edit started: agents an update paused carry on, and graphics a restart stopped are drawn on.
pub fn start(app: &Arc<App>) {
    let renders: Vec<String> = crate::files::optional_json(kept_renders(app)).unwrap_or_default();
    let _ = std::fs::remove_file(kept_renders(app));
    if !renders.is_empty() {
        app.after(AFTER_START, async move |app| {
            draw_on(&app, renders).await;
        });
    }
    if !kept(app).exists() {
        return;
    }
    app.after(AFTER_START, async move |app| {
        carry_on(&app).await;
    });
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_source_build_says_it_does_not_update_itself() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let said = ask(&app, true).await.unwrap();
        assert_eq!(said["updating"], false);
        assert!(!crate::remote_actions::update_waits_for_idle(&app));
        assert_eq!(standing(&app)["available"], Value::Null);
    }

    #[tokio::test]
    async fn what_was_paused_is_let_go_once() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        std::fs::write(kept(&app), r#"["gone"]"#).unwrap();
        // Its project was resumed by a person, or deleted: nothing to carry on, and nothing kept.
        carry_on(&app).await;
        assert!(!kept(&app).exists());
    }

    #[tokio::test]
    async fn graphics_a_restart_stopped_are_noted_and_taken_up_once() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        keep_renders(&app);
        assert!(!kept_renders(&app).exists(), "nothing was being drawn");
        let work = app.effects.renders.begin_preparation("p1").unwrap();
        keep_renders(&app);
        drop(work);
        assert_eq!(
            std::fs::read_to_string(kept_renders(&app)).unwrap(),
            r#"["p1"]"#
        );
        start(&app);
        assert!(!kept_renders(&app).exists());
    }

    #[tokio::test]
    async fn an_explicit_update_can_resume_uploads_but_waits_for_the_share_and_export() {
        let home = tempfile::tempdir().unwrap();
        let config = crate::Config::new(home.path());
        let app = App::open(&config).unwrap();
        let begin = |kind, fields: Value| {
            app.jobs.begin(
                kind,
                "p",
                fields.as_object().unwrap().clone(),
                "part",
                Some("uploading"),
            )
        };
        let full = begin(
            "full",
            json!({"name":"review","key":"edit/reviews/p/full.mp4","path":"clip.mp4","bytes":56000000,"version":1}),
        );
        let original = begin(
            "upload",
            json!({"file":"clip.mp4","source":"sha256:a","originalKey":"edit/originals/a.mp4","uploadOriginal":true}),
        );
        let active = busy_with(&app);
        assert!(active
            .iter()
            .any(|one| one == "a share's full-quality file"));
        assert!(active.iter().any(|one| one == "an upload"));
        let may = may_restart(&app);
        assert!(!may(), "an idle update still waits for uploads");
        app.updater.pausing.store(true, Ordering::Release);
        let share = begin("share", json!({}));
        let render = begin("export", json!({}));
        assert!(!may());
        app.jobs.end(&share);
        assert!(!may());
        app.jobs.end(&render);
        assert!(may(), "only saved transfers remain");
        let again = App::open(&config).unwrap();
        for key in [full, original] {
            let saved = again.jobs.get(&key).unwrap();
            assert!(saved.live());
            assert_eq!(saved.args, app.jobs.get(&key).unwrap().args);
        }
    }

    #[tokio::test]
    async fn a_restart_never_waits_for_graphics_or_skips_an_unrecoverable_transfer() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let _work = app.effects.renders.begin_preparation("p1").unwrap();
        app.jobs
            .begin("export", "p1", Default::default(), "a", None);
        let upload = app.jobs.begin(
            "upload",
            "-",
            Default::default(),
            "partial",
            Some("preparing"),
        );
        assert!(restart_blockers(&app).contains(&"an upload".to_owned()));
        app.jobs.end(&upload);
        assert_eq!(restart_blockers(&app), ["an export"]);
    }

    #[tokio::test]
    async fn a_restart_waits_for_idle_unless_agents_are_held() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        app.platform.used();
        let may = may_restart(&app);
        assert!(!may(), "somebody uses it");
        app.updater.pausing.store(true, Ordering::Release);
        assert!(may(), "asked for now, and nothing runs");
    }
}
