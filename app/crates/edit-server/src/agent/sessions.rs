//! The agent's conversations Claude Code keeps on this computer, kept to the ones a chat can go on with
//! (agent_sessions.ts). Claude Code writes each session to `<config>/projects/<its folder, as a name>/<id>.jsonl`, with
//! a folder beside it for sub-agents and the tool results it put aside, and keeps them a month; Edit's chats go on
//! with one each (a chat's `thread`). So, five minutes after the start and then hourly: in the agent's own folders
//! (its workspace, and each project's effects folder, which only Edit's agent works in), every session no chat goes
//! on with that nothing has written to for two hours goes, and a deleted project's folder with it. Nothing outside
//! those folders is touched: the person's own Claude Code sessions are theirs.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::Value;

use crate::{diag, App};

/// A session nothing wrote to for this long isn't one a turn is in.
pub const IDLE_MS: u64 = 2 * 3600 * 1000;
const FIRST: Duration = Duration::from_secs(5 * 60);
const EVERY: Duration = Duration::from_secs(3600);

/// Where Claude Code keeps its sessions, by folder.
pub fn sessions_root() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::files::user_home().join(".claude"))
        .join("projects")
}

/// The name Claude Code gives a working folder's sessions folder (every character but a letter or digit a dash).
pub fn folder_name(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// The session every chat goes on with (`<home>/projects/*.chat.json`'s thread).
pub fn threads(home: &Path) -> HashSet<String> {
    let mut out = HashSet::new();
    let Ok(names) = std::fs::read_dir(home.join("projects")) else {
        return out;
    };
    for entry in names.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".chat.json") {
            continue;
        }
        let thread = std::fs::read_to_string(entry.path())
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| {
                value
                    .get("thread")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            });
        if let Some(thread) = thread.filter(|one| !one.is_empty()) {
            out.insert(thread);
        }
    }
    out
}

fn ms_of(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Walks `path` (no links followed): its total size and newest write.
fn walk(path: &Path) -> (u64, u64) {
    let mut total = 0;
    let mut newest = 0;
    let mut stack = vec![path.to_path_buf()];
    while let Some(at) = stack.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&at) else {
            continue;
        };
        newest = newest.max(meta.modified().map(ms_of).unwrap_or(0));
        if !meta.is_dir() {
            total += meta.len();
            continue;
        }
        if let Ok(names) = std::fs::read_dir(&at) {
            stack.extend(names.flatten().map(|entry| entry.path()));
        }
    }
    (total, newest)
}

/// What a sweep removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Swept {
    pub sessions: usize,
    pub bytes: u64,
}

fn remove(path: &Path) {
    if path.is_dir() {
        let _ = std::fs::remove_dir_all(path);
    } else {
        let _ = std::fs::remove_file(path);
    }
}

/// Removes, from each of `folders`, every session not in `keep` that nothing has written to since `IDLE_MS` before
/// `now`.
pub fn sweep_folders(
    folders: &[PathBuf],
    keep: &HashSet<String>,
    now: u64,
    dry_run: bool,
) -> Swept {
    static SESSION: std::sync::LazyLock<Option<Regex>> = std::sync::LazyLock::new(|| {
        Regex::new(r"^([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})(\.jsonl)?$")
            .ok()
    });
    let mut out = Swept::default();
    let Some(session) = SESSION.as_ref() else {
        return out;
    };
    for folder in folders {
        let Ok(names) = std::fs::read_dir(folder) else {
            continue;
        };
        let mut ids: Vec<String> = names
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                session
                    .captures(&name)
                    .and_then(|found| found.get(1))
                    .map(|one| one.as_str().to_owned())
            })
            .collect();
        ids.sort();
        ids.dedup();
        for id in ids {
            if keep.contains(&id) {
                continue;
            }
            let paths: Vec<PathBuf> = [folder.join(format!("{id}.jsonl")), folder.join(&id)]
                .into_iter()
                .filter(|path| path.exists())
                .collect();
            let (bytes, newest) = paths.iter().fold((0, 0), |(bytes, newest), path| {
                let (size, written) = walk(path);
                (bytes + size, newest.max(written))
            });
            if now.saturating_sub(newest) < IDLE_MS {
                continue;
            }
            if !dry_run {
                paths.iter().for_each(|path| remove(path));
            }
            out.sessions += 1;
            out.bytes += bytes;
        }
    }
    out
}

/// The sessions folders of Edit's agent here: its workspace's, and every project's effects folder's (a deleted one's
/// too), under `root`.
pub fn agent_folders(app: &App, root: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let home = app.store.home();
    let workspace = home.join("agent").join("workspace");
    let workspace = std::fs::canonicalize(&workspace).unwrap_or(workspace);
    let mut live = vec![root.join(folder_name(&workspace.to_string_lossy()))];
    let projects: HashSet<String> = app
        .store
        .list()
        .into_iter()
        .map(|summary| folder_name(&summary.id))
        .collect();
    // Each project works in <home>/media/<id>/effects, named by its real path.
    let media = home.join("media");
    let media = std::fs::canonicalize(&media).unwrap_or(media);
    let prefix = format!("{}-", folder_name(&media.to_string_lossy()));
    let mut gone = Vec::new();
    let Ok(names) = std::fs::read_dir(root) else {
        return (live, gone);
    };
    for entry in names.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name
            .strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix("-effects"))
        else {
            continue;
        };
        if projects.contains(id) {
            live.push(root.join(&name));
        } else {
            gone.push(root.join(&name));
        }
    }
    (live, gone)
}

/// One pass under `root`: the sessions no chat goes on with, and a deleted project's folder once nothing has written
/// to it a while (blocking).
pub fn sweep(app: &App, root: &Path, now: u64, dry_run: bool) -> Swept {
    let (live, gone) = agent_folders(app, root);
    let mut out = sweep_folders(&live, &threads(app.store.home()), now, dry_run);
    for folder in gone {
        let (bytes, newest) = walk(&folder);
        if now.saturating_sub(newest) < IDLE_MS {
            continue;
        }
        out.bytes += bytes;
        out.sessions += 1;
        if !dry_run {
            remove(&folder);
        }
    }
    out
}

/// Sweeps a few minutes after the start, then hourly, while the app lives.
pub fn start(app: &Arc<App>) {
    if std::env::var("EDIT_TRIALS").as_deref() == Ok("1") {
        return;
    }
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        tokio::time::sleep(FIRST).await;
        loop {
            let Some(app) = weak.upgrade() else { return };
            let swept = tokio::task::spawn_blocking(move || {
                sweep(&app, &sessions_root(), crate::files::now_ms(), false)
            })
            .await
            .unwrap_or_default();
            if swept.sessions > 0 {
                diag::info(
                    "agent",
                    &format!(
                        "{} of the agent's old sessions removed ({} MB)",
                        swept.sessions,
                        swept.bytes / 1_000_000
                    ),
                );
            }
            tokio::time::sleep(EVERY).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_are_named_as_claude_code_names_them() {
        assert_eq!(
            folder_name("/Users/a/.edit/agent/workspace"),
            "-Users-a--edit-agent-workspace"
        );
    }

    #[test]
    fn only_idle_sessions_no_chat_goes_on_with_are_removed() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("ws");
        std::fs::create_dir_all(&folder).unwrap();
        let kept = "11111111-1111-1111-1111-111111111111";
        let old = "22222222-2222-2222-2222-222222222222";
        for id in [kept, old] {
            std::fs::write(folder.join(format!("{id}.jsonl")), "{}\n").unwrap();
        }
        std::fs::create_dir_all(folder.join(old).join("subagents")).unwrap();
        std::fs::write(folder.join(old).join("subagents").join("a.jsonl"), "x").unwrap();
        std::fs::write(folder.join("notes.txt"), "not a session").unwrap();
        let keep: HashSet<String> = [kept.to_owned()].into_iter().collect();
        let now = crate::files::now_ms();
        // Written just now: nothing goes.
        assert_eq!(
            sweep_folders(std::slice::from_ref(&folder), &keep, now, false),
            Swept::default()
        );
        let later = now + IDLE_MS + 1000;
        let swept = sweep_folders(std::slice::from_ref(&folder), &keep, later, false);
        assert_eq!(swept.sessions, 1);
        assert!(swept.bytes >= 4);
        assert!(folder.join(format!("{kept}.jsonl")).exists());
        assert!(!folder.join(format!("{old}.jsonl")).exists());
        assert!(!folder.join(old).exists());
        assert!(folder.join("notes.txt").exists());
    }
}
