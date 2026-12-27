//! An Edit project's chat, carried in the team's cloud so the conversation continues on any Mac (chat_sync.ts). The
//! chat lives in its file beside the project (`projects/<id>.chat.json`); this only mirrors it to
//! `edit/chats/<id>.json`: a save uploads it once the saves settle (1.5 s), and bringing a project here takes the
//! cloud's copy when it's newer than this Mac's (`savedAt`), never over a chat this server has loaded.
//!
//! Here a chat goes up after each push of its project, when its file changed since it last went, and after each of
//! the agent's saves (agent/mod.rs calls `push_soon`); the chat's pictures go up as they're shown (agent/pictures.rs).

use crate::fields::Fields as _;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::Value;

use crate::App;

/// How long a chat's saves settle before it goes up.
const SETTLE: Duration = Duration::from_millis(1500);

/// The chat's cloud key for a project (or a sub-agent's chat of it).
pub fn chat_key(project: &str) -> String {
    format!("edit/chats/{project}.json")
}

/// When a chat snapshot says it was saved (0 when it doesn't say).
pub fn saved_at_of(text: &str) -> f64 {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|value| value.number("savedAt"))
        .unwrap_or(0.0)
}

/// What went up last per chat (its size and mtime), and the uploads waiting to settle.
#[derive(Default)]
struct State {
    sent: HashMap<String, (u64, u128)>,
    waiting: HashMap<String, u64>,
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(Mutex::default)
}

fn stamp(path: &std::path::Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((meta.len(), modified))
}

/// A chat was saved here (or its project pushed): upload it shortly, once the saves settle, if it changed.
pub fn push_soon(app: &Arc<App>, project: &str) {
    let owner = project.split('~').next().unwrap_or(project);
    if !app.cloud.enabled() || !crate::store::valid_id(owner) {
        return;
    }
    let ticket = {
        let mut state = state().lock();
        let next = state.waiting.get(project).copied().unwrap_or(0) + 1;
        state.waiting.insert(project.to_owned(), next);
        next
    };
    let (app, project) = (Arc::clone(app), project.to_owned());
    tokio::spawn(async move {
        tokio::time::sleep(SETTLE).await;
        {
            let mut state = state().lock();
            if state.waiting.get(&project) != Some(&ticket) {
                return;
            }
            state.waiting.remove(&project);
        }
        let path = app.store.chat_path(&project);
        let Some(now) = stamp(&path) else {
            return;
        };
        if state().lock().sent.get(&project) == Some(&now) {
            return;
        }
        // Recover local pictures in parallel so a slow picture never delays the chat.
        let (pictures_app, key, file) = (Arc::clone(&app), project.clone(), path.clone());
        tokio::spawn(async move {
            crate::agent::pictures::share_with_chat(&pictures_app, &key, &file).await;
        });
        // Offline or signed out: the next save tries again.
        if app
            .cloud
            .upload_file(&path, &chat_key(&project), None, None)
            .await
            .is_ok()
        {
            state().lock().sent.insert(project, now);
        }
    });
}

/// Takes the cloud's chat for a project when it's newer than this Mac's; never over a loaded chat (`loaded`).
pub async fn pull(app: &Arc<App>, project: &str, loaded: bool) -> Result<(), String> {
    let (draft, chat) = tokio::join!(
        crate::teaching::pull_draft(app, project),
        pull_chat(app, project, loaded)
    );
    if let Err(error) = draft {
        crate::diag::warn(
            "teaching",
            &format!("{project}: reading the teaching draft from the cloud: {error}"),
        );
    }
    chat
}

async fn pull_chat(app: &Arc<App>, project: &str, loaded: bool) -> Result<(), String> {
    if loaded || !app.cloud.enabled() || !crate::store::valid_id(project) {
        return Ok(());
    }
    let dest = app.store.chat_path(project);
    let temp = std::path::PathBuf::from(format!("{}.cloud", dest.display()));
    let got = app.cloud.download(&chat_key(project), &temp, None).await;
    let result = match got {
        // No chat in the cloud (or offline): nothing to take.
        Err(_) => Ok(()),
        Ok(()) => {
            let (temp, dest) = (temp.clone(), dest.clone());
            let (app, project) = (Arc::clone(app), project.to_owned());
            tokio::task::spawn_blocking(move || {
                let cloud = std::fs::read_to_string(&temp).unwrap_or_default();
                let local = std::fs::read_to_string(&dest).unwrap_or_default();
                // A chat may have loaded while the cloud download was in flight.
                if saved_at_of(&cloud) > saved_at_of(&local)
                    && crate::agent::chat::read_chat(&cloud).is_ok()
                    && !app.agent.chat_loaded(&project)
                {
                    std::fs::rename(&temp, &dest).map_err(|error| error.to_string())?;
                    if let Some(now) = stamp(&dest) {
                        if let Some(name) = dest
                            .file_name()
                            .and_then(|name| name.to_str())
                            .and_then(|name| name.strip_suffix(".chat.json"))
                        {
                            state().lock().sent.insert(name.to_owned(), now);
                        }
                    }
                }
                Ok(())
            })
            .await
            .map_err(|error| error.to_string())?
        }
    };
    let _ = std::fs::remove_file(&temp);
    let _ = std::fs::remove_file(crate::cloud::partial_path(&temp));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chat_says_when_it_was_saved() {
        assert!((saved_at_of(r#"{"savedAt": 12}"#) - 12.0).abs() < f64::EPSILON);
        assert!(saved_at_of("nope").abs() < f64::EPSILON);
        assert_eq!(chat_key("p1"), "edit/chats/p1.json");
    }
}
