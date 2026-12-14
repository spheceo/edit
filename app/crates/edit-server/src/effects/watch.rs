//! Each project's effects folder watched while Edit runs (effects.ts `watch`), so a file the agent writes is on
//! screen at once: every change tells the open editors (`{type: "effects", id, effects}`), which load the page again,
//! and brings its renders up to date once its code settles (`render::render_soon`). A save is several events (the
//! write, the rename into place): one message for them all, 40 ms after the first. A fetch's folder beside an
//! effect's (`<name>.incoming-…`, `.outgoing-…`) is no change to it: only its swap into place is.
//!
//! Watched by notify (inotify on Linux, FSEvents on a Mac), recursively; the watchers are dropped as the server stops.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use notify::{RecursiveMode, Watcher};
use parking_lot::Mutex;
use serde_json::json;

use crate::App;

/// How long a burst of events is gathered into one message.
const GATHER: Duration = Duration::from_millis(40);

/// The watchers, by project.
#[derive(Default)]
pub struct Watchers {
    watched: Mutex<HashMap<String, notify::RecommendedWatcher>>,
    stopped: AtomicBool,
}

impl Watchers {
    /// Whether `project`'s effects are watched.
    pub fn watching(&self, project: &str) -> bool {
        self.watched.lock().contains_key(project)
    }

    /// Every watcher closed, and none started again.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.watched.lock().clear();
    }

    fn forget(&self, project: &str) {
        self.watched.lock().remove(project);
    }
}

/// Whether an event's path (inside the effects folder) is a fetch's folder beside an effect's.
fn is_fetch(root: &Path, path: &Path) -> bool {
    let Ok(inside) = path.strip_prefix(root) else {
        return false;
    };
    let first = inside
        .components()
        .next()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .unwrap_or_default();
    first.contains(".incoming-") || first.contains(".outgoing-")
}

/// Watches `project`'s effects from here on (made first if it has none yet); started by whoever needs it (the list
/// asked for, a change to the project with an effect in it) and kept while Edit runs.
pub fn watch(app: &Arc<App>, project: &str) {
    let watchers = &app.effects.watched;
    if watchers.stopped.load(Ordering::Acquire) || watchers.watching(project) {
        return;
    }
    let root = super::root(&app.store, project);
    if let Err(error) = std::fs::create_dir_all(&root) {
        crate::diag::warn(
            "effects",
            &format!("{project}: its effects can't be watched: {error}"),
        );
        return;
    }
    let Some(runtime) = app.effects.runtime() else {
        return;
    };
    let pending = Arc::new(AtomicBool::new(false));
    let weak = Arc::downgrade(app);
    let id = project.to_owned();
    let seen_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let made = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let event = match event {
            Ok(event) => event,
            Err(error) => {
                crate::diag::warn("effects", &format!("{id}: watching its effects: {error}"));
                return;
            }
        };
        if matches!(event.kind, notify::EventKind::Access(_)) {
            return;
        }
        if !event.paths.is_empty()
            && event
                .paths
                .iter()
                .all(|path| is_fetch(&seen_root, path) || is_fetch(&root_of(&weak, &id), path))
        {
            return;
        }
        if pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending = Arc::clone(&pending);
        let weak = weak.clone();
        let id = id.clone();
        runtime.spawn(async move {
            tokio::time::sleep(GATHER).await;
            pending.store(false, Ordering::Release);
            let Some(app) = weak.upgrade() else {
                return;
            };
            if app.effects.watched.stopped.load(Ordering::Acquire) {
                return;
            }
            let listed = {
                let app = Arc::clone(&app);
                let id = id.clone();
                tokio::task::spawn_blocking(move || app.effects.list(&app.store, &id)).await
            };
            let Ok(listed) = listed else {
                return;
            };
            app.store
                .events
                .emit_value(&json!({ "type": "effects", "id": id, "effects": listed }));
            super::render::render_soon(&app, &id);
        });
    });
    let mut watcher = match made {
        Ok(watcher) => watcher,
        Err(error) => {
            crate::diag::warn(
                "effects",
                &format!("{project}: its effects can't be watched: {error}"),
            );
            return;
        }
    };
    if let Err(error) = watcher.watch(&root, RecursiveMode::Recursive) {
        crate::diag::warn(
            "effects",
            &format!("{project}: its effects can't be watched: {error}"),
        );
        watchers.forget(project);
        return;
    }
    let mut watched = watchers.watched.lock();
    if !watchers.stopped.load(Ordering::Acquire) {
        watched.entry(project.to_owned()).or_insert(watcher);
    }
}

fn root_of(weak: &std::sync::Weak<App>, project: &str) -> std::path::PathBuf {
    weak.upgrade()
        .map(|app| super::root(&app.store, project))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fetchs_folder_is_no_change() {
        let root = Path::new("/m/p/effects");
        assert!(is_fetch(
            root,
            Path::new("/m/p/effects/title.incoming-123/scene.html")
        ));
        assert!(is_fetch(root, Path::new("/m/p/effects/.outgoing-9")));
        assert!(!is_fetch(root, Path::new("/m/p/effects/title/scene.html")));
    }
}
