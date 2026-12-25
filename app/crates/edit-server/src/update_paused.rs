//! An update a person asked for from afar (their bot's `update_computer`, bots.rs `POST /api/bots/update`).
//!
//! Without `pause`, it goes in once nobody uses this computer and nothing runs (remote_actions.rs `watch_idle`). With
//! it, the update is brought down first; then the agents working here are paused after what they're doing, what can't be
//! paused (an export, a script's build, a share) finishes, and Edit starts again on the new build, where the same
//! agents carry on. They're kept in `update-paused.json` before they're paused, so they carry on however Edit went.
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

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::config::current_build;
use crate::remote_actions::{busy_with, forget_update_when_idle, idle_now, update_when_idle};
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
    std::fs::read_to_string(kept(app))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn text<'a>(status: &'a Value, name: &str) -> &'a str {
    status.get(name).and_then(Value::as_str).unwrap_or("")
}

/// How this computer's Edit stands with updates, for a bot: read from what's known, nothing asked for.
pub fn standing(app: &App) -> Value {
    let status = update::snapshot(app);
    let latest = text(&status, "latest");
    let enabled = status.get("enabled") == Some(&Value::Bool(true));
    json!({
        "enabled": enabled,
        "available": (enabled && !latest.is_empty() && latest != current_build()).then_some(latest),
        "phase": status.get("phase"),
        "error": status.get("error"),
        "waits_for_idle": crate::remote_actions::update_waits_for_idle(app),
    })
}

/// Asks for the update: `{updating, now}`, `now` said to the person.
pub async fn ask(app: &Arc<App>, pause: bool) -> Result<Value, String> {
    let status = update::refreshed(app)
        .await
        .map_err(|error| format!("couldn't look for an update just now: {error}"))?;
    let latest = text(&status, "latest").to_owned();
    let no = |now: String| Ok(json!({ "updating": false, "build": current_build(), "now": now }));
    if status.get("enabled") != Some(&Value::Bool(true)) {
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
            format!("Updating to {latest}: it's brought down first, then the agents are paused, anything else finishes, and Edit starts again and the agents carry on. Running now: {}.", running.join(", "))
        }
    } else {
        match idle_now(app) {
            (true, _) => format!("It's idle, so it updates to {latest} in the next few minutes."),
            (false, why) => format!("It updates to {latest} by itself once idle (nobody using it for 20 minutes and nothing running). Now: {why}."),
        }
    };
    diag::info(
        "remote",
        &format!("a bot asked for {latest} (pause: {pause})"),
    );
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
        let may = if app.updater.pausing.load(Ordering::Acquire) {
            busy_with(&app).is_empty()
        } else {
            idle_now(&app).0
        };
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
            match text(&update::snapshot(&app), "phase") {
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
                diag::warn(
                    "remote",
                    &format!(
                        "the update waits for idle after all: {} still running after an hour",
                        busy_with(&app).join(", ")
                    ),
                );
                carry_on(&app).await;
                return;
            }
            pause_agents(&app, &mut asked).await;
        }
    });
}

/// What a restart waits for: everything running but graphics, which keep each part they've drawn, and may be what hangs.
fn worth_waiting_for(running: Vec<String>) -> Vec<String> {
    running
        .into_iter()
        .filter(|one| !one.starts_with("effects for "))
        .collect()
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
    if held && !now {
        return Ok(
            json!({ "restarting": true, "running": running, "now": "It's already getting ready to start again." }),
        );
    }
    diag::warn("remote", &format!("a bot asked for a restart (now: {now})"));
    let said = if now || worth_waiting_for(running.clone()).is_empty() {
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
            if worth_waiting_for(busy_with(&app)).is_empty() {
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
    Ok(json!({ "restarting": true, "running": running, "now": said }))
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
    let all: Vec<&String> = asked.iter().collect();
    if let Err(error) = std::fs::write(kept(app), json!(all).to_string()) {
        diag::warn(
            "remote",
            &format!("agents not paused for the update: {error}"),
        );
        return;
    }
    for key in &new {
        diag::info("remote", &format!("{key}: paused for the update"));
        if let Err(error) = crate::agent::pause(app, key).await {
            diag::warn("remote", &format!("pausing {key} for the update: {error}"));
        }
    }
}

/// The agents paused for an update carry on; one that can't is said to the person.
pub async fn carry_on(app: &Arc<App>) {
    let keys = read_kept(app);
    for (key, error) in crate::agent::carry_on(app, &keys).await {
        diag::warn(
            "remote",
            &format!("carrying on {key} after the update: {error}"),
        );
        let project = crate::agent::project_of(&key).to_owned();
        let Some(live) = app.store.get(&project) else {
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
        diag::warn("effects", &format!("graphics to draw again: {error}"));
    }
}

/// The graphics a restart stopped, drawn on from the chunks they kept. Said once per project when it can't be: an
/// edit another computer took meanwhile is that one's to draw.
async fn draw_on(app: &Arc<App>, projects: Vec<String>) {
    use crate::effects::render::{start_renders, Trigger};
    for project in projects {
        if app.store.get(&project).is_none() {
            continue;
        }
        let mut why = String::new();
        for wait in [0, 20, 60] {
            tokio::time::sleep(Duration::from_secs(wait)).await;
            match start_renders(app, &project, None, Trigger::Manual { force: false }).await {
                Ok(_) => {
                    why.clear();
                    diag::info(
                        "effects",
                        &format!("{project}: drawing its graphics on after the restart"),
                    );
                    break;
                }
                Err(error) => why = error.to_string(),
            }
        }
        if !why.is_empty() {
            diag::warn(
                "effects",
                &format!("{project}: its graphics weren't drawn on after the restart: {why}"),
            );
        }
    }
}

/// Edit started: agents an update paused carry on, and graphics a restart stopped are drawn on.
pub fn start(app: &Arc<App>) {
    let renders: Vec<String> = std::fs::read_to_string(kept_renders(app))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let _ = std::fs::remove_file(kept_renders(app));
    if !renders.is_empty() {
        let weak = Arc::downgrade(app);
        tokio::spawn(async move {
            tokio::time::sleep(AFTER_START).await;
            if let Some(app) = weak.upgrade() {
                draw_on(&app, renders).await;
            }
        });
    }
    if !kept(app).exists() {
        return;
    }
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        tokio::time::sleep(AFTER_START).await;
        if let Some(app) = weak.upgrade() {
            carry_on(&app).await;
        }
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

    #[test]
    fn a_restart_never_waits_for_graphics() {
        let running = vec!["an export".to_owned(), "effects for p1".to_owned()];
        assert_eq!(worth_waiting_for(running), ["an export"]);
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
