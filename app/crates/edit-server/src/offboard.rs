//! Someone was removed from the team: this Edit clears the team's files it keeps on their computer.
//!
//! The only thing that starts it is the accounts site's answer to this Edit's own renewal (`removed` beside
//! `invalid_grant`, accounts.rs), made for this one sign-in when an admin removed its person. Nobody can ask for it
//! over the tunnel, name a path or start it early; a sign-out, a permission taken away, a site that's down or a sign-in
//! that ran out never are one. A computer that's off is left alone: it's told when its Edit next asks.
//!
//! 1. The order is kept (`<home>/leaving.json`), then the sign-in goes and Edit starts over (accounts/who.rs).
//! 2. Before the next start opens anything (`clear_if_told`), the copies go: only Edit's own, in its own home, and
//!    never what isn't in the cloud yet, a file saved anywhere else, or anything another person left here
//!    (offboard/clear.rs says what's what). Cut off, or a drive with Edit's cache not there: it goes on at the next start.
//! 3. The accounts site is told how it went (`POST /app/removed`, with the order's own ticket), again every few minutes
//!    until it has heard. Admins see "removed" only from this.
//!
//! Someone signing in here before it's done (they were added again, or it's someone else's now) ends it: nothing more
//! is cleared.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::accounts::who::{self, Who};
use crate::{diag, App};

mod clear;
pub use clear::{clear, Cleared};

/// What the accounts site says of a removal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Order {
    pub id: String,
    pub ticket: String,
    pub person: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum State {
    /// Not begun, or cut off.
    Told,
    Cleared,
    /// Cleared but for work that isn't in the cloud.
    Kept,
    /// Not all of it: tried again at the next start.
    Failed,
    /// Ended by someone signing in here.
    Over,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Leaving {
    #[serde(flatten)]
    order: Order,
    state: State,
    #[serde(default)]
    kept: u32,
    /// The accounts site has heard `state`.
    #[serde(default)]
    said: bool,
}

const AGAIN: Duration = Duration::from_secs(5 * 60);

fn file(home: &Path) -> PathBuf {
    home.join("leaving.json")
}

fn read(home: &Path) -> Option<Leaving> {
    serde_json::from_str(&std::fs::read_to_string(file(home)).ok()?).ok()
}

fn write(home: &Path, leaving: &Leaving) -> Result<(), String> {
    let text = serde_json::to_vec(leaving).map_err(|error| error.to_string())?;
    crate::files::write_atomic(&file(home), &text).map_err(|error| error.to_string())
}

/// Keeps the order, before the sign-in it came for goes. The same one again changes nothing.
pub fn keep(home: &Path, order: &Order) -> Result<(), String> {
    if read(home).is_some_and(|leaving| leaving.order.id == order.id) {
        return Ok(());
    }
    write(
        home,
        &Leaving {
            order: order.clone(),
            state: State::Told,
            kept: 0,
            said: false,
        },
    )
}

/// Someone signed in here: what wasn't cleared stays.
pub fn signed_in(home: &Path) {
    let Some(mut leaving) = read(home) else {
        return;
    };
    if matches!(leaving.state, State::Told | State::Failed) {
        leaving.state = State::Over;
        leaving.said = false;
        if let Err(error) = write(home, &leaving) {
            diag::warn("offboard", &format!("keeping that it's over: {error}"));
        }
    }
}

/// Before this home is opened: clears the team's files here when its person was removed.
pub fn clear_if_told(home: &Path) {
    let Some(mut leaving) = read(home) else {
        return;
    };
    if !matches!(leaving.state, State::Told | State::Failed) {
        return;
    }
    // The home is the removed person's still, or nobody's: never someone else's.
    let theirs = who::read(home)
        .and_then(|kept| kept.sub)
        .is_none_or(|sub| sub == leaving.order.person);
    if !theirs {
        signed_in(home);
        return;
    }
    let done = clear(home);
    leaving.state = if !done.failed.is_empty() || done.waiting {
        State::Failed
    } else if done.kept > 0 {
        State::Kept
    } else {
        State::Cleared
    };
    leaving.kept = done.kept;
    leaving.said = false;
    if let Err(error) = write(home, &leaving) {
        eprintln!("edit: keeping how clearing the team's files went: {error}");
    }
}

/// Marks what the last person left here as theirs, when nobody is signed in now (accounts/who.rs).
pub fn mark_left(app: &App) {
    if app.accounts.who() != Who::Nobody {
        return;
    }
    if let Some(last) = who::read(app.store.home()).and_then(|kept| kept.last) {
        app.jobs.left_by(&last);
        app.cloud_projects.left_by(&last);
    }
}

/// Tells the accounts site how clearing went, until it has heard.
pub fn attach(app: &Arc<App>) {
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        loop {
            {
                let Some(app) = weak.upgrade() else { return };
                if said(&app).await {
                    return;
                }
            }
            tokio::time::sleep(AGAIN).await;
        }
    });
}

/// Whether there's nothing left to say.
async fn said(app: &Arc<App>) -> bool {
    let home = app.store.home().to_path_buf();
    let Some(mut leaving) = read(&home).filter(|leaving| !leaving.said) else {
        return true;
    };
    let state = match leaving.state {
        State::Told => "clearing",
        State::Cleared => "cleared",
        State::Kept => "kept",
        State::Failed | State::Over => "failed",
    };
    let news = json!({
        "id": leaving.order.id,
        "ticket": leaving.order.ticket,
        "state": state,
        "kept": leaving.kept.to_string(),
    });
    let answer = app
        .relay
        .http()
        .post(format!("{}/app/removed", app.accounts.url()))
        .timeout(Duration::from_secs(20))
        .header("content-type", "application/json")
        .body(news.to_string())
        .send()
        .await;
    let heard = answer.is_ok_and(|answer| {
        answer.status().is_success() || answer.status() == reqwest::StatusCode::NOT_FOUND
    });
    if !heard {
        return false;
    }
    diag::info(
        "offboard",
        &format!("the accounts site knows: {state}, {} kept", leaving.kept),
    );
    if matches!(leaving.state, State::Cleared | State::Kept | State::Over) {
        let _ = std::fs::remove_file(file(&home));
    } else {
        leaving.said = true;
        if let Err(error) = write(&home, &leaving) {
            diag::warn("offboard", &format!("keeping that it's said: {error}"));
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(person: &str) -> Order {
        Order {
            id: "r1".to_owned(),
            ticket: "t1".to_owned(),
            person: person.to_owned(),
        }
    }

    #[test]
    fn nothing_is_cleared_without_an_order_or_once_someone_signed_in() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let project = home.join("projects/p1.json");
        std::fs::create_dir_all(project.parent().unwrap()).unwrap();
        std::fs::write(&project, "{}").unwrap();
        clear_if_told(home);
        assert!(project.exists(), "no order");

        // Someone else is signed in here now.
        who::write(home, Some("a")).unwrap();
        who::write(home, Some("b")).unwrap();
        keep(home, &order("a")).unwrap();
        clear_if_told(home);
        assert!(project.exists(), "someone else's now");
        assert_eq!(read(home).unwrap().state, State::Over);

        // Added again and signed in before it was done.
        std::fs::remove_file(file(home)).unwrap();
        keep(home, &order("b")).unwrap();
        signed_in(home);
        clear_if_told(home);
        assert!(project.exists(), "they're back");
        // The same order told again starts nothing over.
        keep(home, &order("b")).unwrap();
        assert_eq!(read(home).unwrap().state, State::Over);
    }
}
