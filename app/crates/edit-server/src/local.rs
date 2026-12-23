//! This machine's own small state around its projects (reset.ts,
//! background.ts, first_prompt.ts, store.ts `keepNow`/`keepAside`/`kept`):
//! - a reset the agent asks for, waiting on the person's answer in the chat;
//! - the lines of background work under way on a project, and their Stop;
//! - first messages waiting for their project's import (`first-prompts.json`),
//!   sent once the agent runs here;
//! - a project's versions kept now in its history (the edit before a reset)
//!   or kept aside for good (`projects/kept/<id>/`: this machine's version
//!   the cloud overtook, an old conflicted copy folded in), out of the
//!   history's rotation and the cache cleaner's reach.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use edit_core::Project;
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::sync::oneshot;

use crate::files::{now_ms, write_atomic};
use crate::store::{compact, parse, valid_id};

// ---------------------------------------------------------------------------
// Resets asked (reset.ts)

/// The reset each project's chat is asking about, until it's answered.
#[derive(Default)]
pub struct Resets {
    asked: Mutex<HashMap<String, (u64, oneshot::Sender<bool>)>>,
}

impl Resets {
    /// A reset waiting on the person's answer: since when (ms).
    pub fn pending(&self, project: &str) -> Option<u64> {
        let mut asked = self.asked.lock();
        if asked
            .get(project)
            .is_some_and(|(_, sender)| sender.is_closed())
        {
            asked.remove(project);
        }
        asked.get(project).map(|(at, _)| *at)
    }

    /// The person's answer; false when nothing was asking.
    pub fn answer(&self, project: &str, accepted: bool) -> bool {
        let Some((_, answer)) = self.asked.lock().remove(project) else {
            return false;
        };
        answer.send(accepted).is_ok()
    }

    /// Asks the person (an ask before it is declined); the answer comes on the receiver.
    pub fn ask(&self, project: &str) -> oneshot::Receiver<bool> {
        let (answer, answered) = oneshot::channel();
        if let Some((_, old)) = self
            .asked
            .lock()
            .insert(project.to_owned(), (now_ms(), answer))
        {
            let _ = old.send(false);
        }
        answered
    }
}

// ---------------------------------------------------------------------------
// Background work (background.ts)

/// One line: what, how far (`total` 0: nothing to count), since when.
#[derive(Clone, Debug, Serialize)]
pub struct Line {
    pub label: String,
    pub done: u64,
    pub total: u64,
    pub started_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
}

/// A kind of background work: its line for a project, and its Stop.
pub trait Kind: Send + Sync {
    fn line(&self, project: &str) -> Option<Line>;
    /// What the Stop kept and what it didn't, in words (`{}` when there's nothing to say).
    fn stop(&self, project: &str) -> Map<String, Value>;
    /// Whether it's under way for the project.
    fn under_way(&self, project: &str) -> bool;
}

/// The kinds of background work, by key (registered again, the newer wins).
#[derive(Default)]
pub struct Background {
    kinds: Mutex<Vec<(String, Arc<dyn Kind>)>>,
}

impl Background {
    pub fn provide(&self, key: &str, kind: Arc<dyn Kind>) {
        let mut kinds = self.kinds.lock();
        match kinds.iter_mut().find(|(one, _)| one == key) {
            Some(slot) => slot.1 = kind,
            None => kinds.push((key.to_owned(), kind)),
        }
    }

    fn all(&self) -> Vec<(String, Arc<dyn Kind>)> {
        self.kinds.lock().clone()
    }

    pub fn under_way(&self, project: &str) -> bool {
        self.all().iter().any(|(_, kind)| kind.under_way(project))
    }

    /// The project's lines under way, the older first, each with its kind's key.
    pub fn lines(&self, project: &str) -> Vec<Value> {
        let mut lines: Vec<(String, Line)> = self
            .all()
            .into_iter()
            .filter_map(|(key, kind)| Some((key, kind.line(project)?)))
            .collect();
        lines.sort_by_key(|(_, line)| line.started_at);
        lines
            .into_iter()
            .map(|(key, line)| {
                let mut value = serde_json::to_value(line).unwrap_or(Value::Null);
                if let Value::Object(map) = &mut value {
                    map.insert("key".to_owned(), Value::String(key));
                }
                value
            })
            .collect()
    }

    /// The person's Stop of `key`'s work on `project`; `None`: no such kind.
    pub fn stop(&self, key: &str, project: &str) -> Option<Map<String, Value>> {
        let kind = self
            .all()
            .into_iter()
            .find(|(one, _)| one == key)
            .map(|(_, kind)| kind)?;
        Some(kind.stop(project))
    }
}

// ---------------------------------------------------------------------------
// First messages (first_prompt.ts)

fn first_prompts_file(home: &Path) -> PathBuf {
    home.join("first-prompts.json")
}

/// Held over each change to the file: one given while another's is being forgotten was written over, and its edit
/// never started.
static FIRST_PROMPTS: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

pub(crate) fn read_first_prompts(home: &Path) -> Map<String, Value> {
    std::fs::read_to_string(first_prompts_file(home))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Notes `text` as `project`'s first message, sent when its import is done (blocking).
pub fn give_first_prompt(home: &Path, project: &str, text: &str) -> std::io::Result<()> {
    let _one = FIRST_PROMPTS.lock();
    let mut waiting = read_first_prompts(home);
    waiting.insert(
        project.to_owned(),
        serde_json::json!({ "text": text, "at": now_ms() }),
    );
    write_atomic(
        &first_prompts_file(home),
        Value::Object(waiting).to_string().as_bytes(),
    )
}

/// `project`'s first message went, or its project did (blocking).
pub fn forget_first_prompt(home: &Path, project: &str) -> std::io::Result<()> {
    let _one = FIRST_PROMPTS.lock();
    let mut waiting = read_first_prompts(home);
    if waiting.remove(project).is_none() {
        return Ok(());
    }
    write_atomic(
        &first_prompts_file(home),
        Value::Object(waiting).to_string().as_bytes(),
    )
}

/// The first message still waiting for `project`, if any (blocking).
pub fn first_prompt(home: &Path, project: &str) -> Option<String> {
    read_first_prompts(home)
        .get(project)?
        .get("text")?
        .as_str()
        .map(str::to_owned)
}

// ---------------------------------------------------------------------------
// Versions kept (store.ts)

/// Why a version is kept aside.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Kept {
    pub name: String,
    pub at: u64,
    pub why: &'static str,
}

/// A file name in `dir` free for `<ms>.json`, from now on.
fn free_stem(dir: &Path) -> u64 {
    let mut at = now_ms();
    while dir.join(format!("{at}.json")).exists() {
        at += 1;
    }
    at
}

/// Keeps `project` in `id`'s history now, whatever the history's pace (the
/// edit before a reset); it rotates out with the rest. The file's path.
pub fn keep_now(home: &Path, id: &str, project: &Project) -> Result<PathBuf, String> {
    if !valid_id(id) {
        return Err(format!("not a project id: {id:?}"));
    }
    let dir = home.join("projects").join("history").join(id);
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let path = dir.join(format!("{}.json", free_stem(&dir)));
    write_atomic(&path, compact(project)?.as_bytes()).map_err(|error| error.to_string())?;
    Ok(path)
}

/// Keeps `project` aside for good as a version of `id` (`name`: the file's
/// stem, a copy's id; the time when not given). The kept version's name.
pub fn keep_aside(
    home: &Path,
    id: &str,
    project: &Project,
    name: Option<&str>,
) -> Result<String, String> {
    if !valid_id(id) {
        return Err(format!("not a project id: {id:?}"));
    }
    if let Some(name) = name.filter(|name| !valid_id(name)) {
        return Err(format!("not a kept version's name: {name:?}"));
    }
    let dir = home.join("projects").join("kept").join(id);
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let stem = name.map_or_else(|| free_stem(&dir).to_string(), str::to_owned);
    write_atomic(
        &dir.join(format!("{stem}.json")),
        compact(project)?.as_bytes(),
    )
    .map_err(|error| error.to_string())?;
    Ok(stem)
}

/// `id`'s versions kept aside, oldest first.
pub fn kept(home: &Path, id: &str) -> Vec<Kept> {
    if !valid_id(id) {
        return Vec::new();
    }
    let Ok(names) = std::fs::read_dir(home.join("projects").join("kept").join(id)) else {
        return Vec::new();
    };
    let mut out: Vec<Kept> = names
        .flatten()
        .filter_map(|entry| {
            let file = entry.file_name().to_string_lossy().into_owned();
            let name = file.strip_suffix(".json")?.to_owned();
            if !valid_id(&name) {
                return None;
            }
            // A copy's id (`p<ms>-<n>`) says when it was made; the time is a stem of its own.
            let copy = name
                .strip_prefix('p')
                .and_then(|rest| rest.split_once('-'))
                .map(|(ms, _)| ms)
                .filter(|ms| !ms.is_empty() && ms.bytes().all(|byte| byte.is_ascii_digit()));
            let at = if !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_digit()) {
                name.parse().unwrap_or(0)
            } else {
                copy.and_then(|ms| ms.parse().ok()).unwrap_or(0)
            };
            Some(Kept {
                at,
                why: if copy.is_some() { "copy" } else { "overtaken" },
                name,
            })
        })
        .collect();
    out.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.name.cmp(&b.name)));
    out
}

/// One of `id`'s versions kept aside, as it was kept.
pub fn kept_version(home: &Path, id: &str, name: &str) -> Result<Project, String> {
    if !valid_id(id) || !valid_id(name) {
        return Err(format!("no kept version {name:?}"));
    }
    let text = std::fs::read_to_string(
        home.join("projects")
            .join("kept")
            .join(id)
            .join(format!("{name}.json")),
    )
    .map_err(|_| format!("no kept version {name:?}: edit_history lists them"))?;
    parse(&text).map_err(|problem| format!("kept version {name} won't read: {problem}"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn first_messages_given_and_forgotten_at_once_are_all_kept() {
        let home = tempfile::tempdir().unwrap();
        for one in 0..20 {
            give_first_prompt(home.path(), &format!("old{one}"), "Start").unwrap();
        }
        std::thread::scope(|scope| {
            for one in 0..20 {
                let home = home.path();
                scope
                    .spawn(move || give_first_prompt(home, &format!("new{one}"), "Start").unwrap());
                scope.spawn(move || forget_first_prompt(home, &format!("old{one}")).unwrap());
            }
        });
        let left = read_first_prompts(home.path());
        assert_eq!(left.len(), 20);
        assert!(left.keys().all(|key| key.starts_with("new")));
    }

    #[test]
    fn a_reset_is_answered_once() {
        let resets = Resets::default();
        assert!(!resets.answer("p1", true));
        let mut answered = resets.ask("p1");
        assert!(resets.pending("p1").is_some());
        assert!(resets.answer("p1", true));
        assert!(answered.try_recv().unwrap());
        assert!(resets.pending("p1").is_none());
    }

    #[test]
    fn only_the_current_reset_can_be_answered() {
        let resets = Resets::default();
        let mut old = resets.ask("p");
        let mut new = resets.ask("p");
        assert!(!old.try_recv().unwrap());
        assert!(resets.pending("p").is_some());
        assert!(resets.answer("p", true));
        assert!(new.try_recv().unwrap());
        drop(resets.ask("p"));
        assert!(resets.pending("p").is_none());
        assert!(!resets.answer("p", true));
    }

    #[test]
    fn kept_versions_are_listed_oldest_first() {
        let home = tempfile::tempdir().unwrap();
        let project = Project::new("p1-1".into(), "One".into(), edit_core::Settings::default());
        let first = keep_aside(home.path(), "p1-1", &project, Some("p100-2")).unwrap();
        assert_eq!(first, "p100-2");
        let second = keep_aside(home.path(), "p1-1", &project, None).unwrap();
        let listed = kept(home.path(), "p1-1");
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].name, "p100-2");
        assert_eq!(listed[0].why, "copy");
        assert_eq!(listed[1].name, second);
        assert_eq!(listed[1].why, "overtaken");
        assert_eq!(
            kept_version(home.path(), "p1-1", "p100-2").unwrap().name,
            "One"
        );
        assert!(keep_aside(home.path(), "p1-1", &project, Some("../x")).is_err());
        let path = keep_now(home.path(), "p1-1", &project).unwrap();
        assert!(path.starts_with(home.path().join("projects").join("history").join("p1-1")));
    }
}
