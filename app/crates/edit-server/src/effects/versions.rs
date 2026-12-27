//! An effect's source code follows its rendered media to another computer.
//! Only previously published files may be replaced. In-progress local work
//! wins, including changes made while a version was being downloaded.

use super::{Code, Frame};
use crate::{
    agent_library::{self as library, Version},
    App,
};
use futures_util::{stream, StreamExt};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex as AsyncMutex, Semaphore, SemaphorePermit};

/// The fonts an edit held here had when they were last synchronized, and which handoff that was in: nobody else adds
/// one until the next.
type Fonts = (u64, Vec<String>);

#[derive(Default)]
pub(super) struct Versions {
    projects: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    publishing: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    checked: Mutex<HashMap<String, Instant>>,
    fonts: Mutex<HashMap<String, (Instant, Option<Fonts>)>>,
    alike: Mutex<HashMap<String, String>>,
    slots: Slots,
    takeovers: Mutex<HashMap<String, Takeover>>,
}

/// A project may pass between editors while a query or download is in
/// flight. Never let an earlier editor's answer complete a later handoff.
#[derive(Default)]
struct Takeover {
    epoch: u64,
    finished: HashSet<String>,
}

impl Versions {
    fn took_over(&self, project: &str) {
        let mut takeovers = self.takeovers.lock();
        let change = takeovers.entry(project.to_owned()).or_default();
        change.epoch += 1;
        change.finished.clear();
    }

    fn epoch(&self, project: &str) -> u64 {
        self.takeovers.lock().get(project).map_or(0, |t| t.epoch)
    }

    fn finish(&self, project: &str, name: &str, epoch: u64) {
        if let Some(change) = self.takeovers.lock().get_mut(project) {
            if change.epoch == epoch {
                change.finished.insert(name.to_owned());
            }
        }
    }

    pub(super) fn forget(&self) {
        self.checked.lock().clear();
        let long_ago = Instant::now().checked_sub(Duration::from_secs(60));
        for (asked, _) in self.fonts.lock().values_mut() {
            *asked = long_ago.unwrap_or(*asked);
        }
    }

    pub(super) fn pending(&self, project: &str, name: &str) -> bool {
        self.takeovers
            .lock()
            .get(project)
            .is_some_and(|t| !t.finished.contains(name))
    }
}

pub(crate) fn took_over(app: &App, project: &str) {
    app.effects.versions.took_over(project);
}

struct Slots(Semaphore);
impl Default for Slots {
    fn default() -> Self {
        Self(Semaphore::new(2))
    }
}
impl Slots {
    async fn take(&self, active: impl Fn() -> bool) -> Option<SemaphorePermit<'_>> {
        while !active() {
            if let Ok(permit) = tokio::time::timeout(Duration::from_secs(1), self.0.acquire()).await
            {
                return permit.ok();
            }
        }
        None
    }
}

impl Versions {
    pub(super) fn same(&self, project: &str, name: &str, source: &str, key: &str) -> bool {
        self.alike
            .lock()
            .get(&format!("{project}/{name}/{source}"))
            .is_some_and(|known| known == key)
    }
}

/// A newer settled change can be waiting for its first render. Other saves
/// need not be newer edits, e.g. an older laptop re-publishing stale files.
fn wanted<'a>(
    versions: &'a [Version],
    current: &'a Version,
    rendered: Option<&str>,
) -> &'a Version {
    let matching = rendered.and_then(|key| {
        versions
            .iter()
            .find(|v| v.files.is_some() && v.source.as_deref() == Some(key))
    });
    match matching {
        Some(own)
            if own.n != current.n
                && !(current.n > own.n && current.reason.as_deref() == Some("settled")) =>
        {
            own
        }
        _ => current,
    }
}

fn code(files: &[library::File]) -> Vec<Code> {
    let mut files: Vec<_> = files
        .iter()
        .filter(|f| super::is_code(&f.path))
        .map(|f| Code {
            path: f.path.clone(),
            sha256: f.sha256.clone(),
        })
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

fn replace_known(
    local: &[Code],
    target: &[library::File],
    history: &[Version],
    allowed: bool,
) -> bool {
    allowed
        && local != code(target)
        && history
            .iter()
            .any(|v| v.files.as_ref().is_some_and(|f| code(f) == local))
}

fn remember(app: &App, project: &str, name: &str, source: &str, local: &str) {
    app.effects
        .versions
        .alike
        .lock()
        .insert(format!("{project}/{name}/{source}"), local.to_owned());
}

async fn one(app: &Arc<App>, project: &str, own: &super::Needed) -> Result<(), String> {
    let name = &own.name;
    let dir = super::folder(&app.store, project, name)?;
    // Matching saved source files can bridge old file keys, but can't make a native shadow
    // render current once the same source is served with the shared roof glow.
    let can_bridge = || super::map::roof_glow_key(&dir).is_none();
    let rendered = own.media.effect_key.as_deref();
    let here = own.current.as_ref().map(|e| e.key.as_str());
    let state = &app.effects.versions;
    let epoch = state.epoch(project);
    let editing = app.cloud_projects.holds_here(project);
    // Nobody else publishes a graphic of an edit held here, and nothing kept may replace the code here once it was
    // looked at since the handoff (`replace_known`): one whose render is of that code has nothing to ask. An export
    // asked twice for each, a minute after the last time.
    if editing && own.fresh && here.is_some() && !state.pending(project, name) {
        return Ok(());
    }
    let item = library::effect_key(project, name);
    let asked = format!("{item}/{rendered:?}/{here:?}/{editing}/{epoch}");
    if app
        .effects
        .versions
        .checked
        .lock()
        .get(&asked)
        .is_some_and(|at| at.elapsed() < Duration::from_secs(60))
    {
        return Ok(());
    }
    // A folder without an entry is still being written.
    if here.is_none() && dir.exists() {
        return Ok(());
    }
    let current = library::version(app, &item, None).await?;
    let missing = current.is_none();
    if let Some(found) = current {
        let versions = if here.is_some()
            || (rendered.is_some() && rendered != found.version.source.as_deref())
        {
            library::versions(app, &item, false).await?
        } else {
            Vec::new()
        };
        let target = wanted(&versions, &found.version, rendered);
        let Some(files) = target.files.as_ref() else {
            return Ok(());
        };
        if !files
            .iter()
            .any(|f| f.path == super::ENTRY || f.path == super::FAST_ENTRY)
        {
            return Err("the saved version has no scene".into());
        }
        let local = if here.is_some() {
            let (worker, dir) = (app.clone(), dir.clone());
            let read = tokio::task::spawn_blocking(move || worker.effects.code_in(&dir))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            if app
                .effects
                .code_now(&app.store, project, name, true)
                .as_deref()
                != here
            {
                return Ok(());
            }
            if let (Some(source), Some(key)) = (rendered, here) {
                if can_bridge()
                    && versions.iter().any(|v| {
                        v.source.as_deref() == Some(source)
                            && v.files.as_ref().is_some_and(|kept| code(kept) == read)
                    })
                {
                    remember(app, project, name, source, key);
                }
            }
            Some(read)
        } else {
            None
        };
        let replace = match local.as_ref() {
            None => true,
            Some(local) => replace_known(
                local,
                files,
                &versions,
                !editing || state.pending(project, name),
            ),
        };
        if replace {
            let installed = library::get_files_if(app, files, &dir, || {
                if app.effects.renders.stopped()
                    || state.epoch(project) != epoch
                    || !crate::cloud_media::cloud_project(app, project)
                    || app.cloud_projects.holds_here(project) != editing
                {
                    return false;
                }
                let unchanged = app.store.get(project).is_some_and(|live| {
                    live.project.media(&own.media.id).is_some_and(|m| {
                        m.effect == own.media.effect && m.effect_key == own.media.effect_key
                    })
                });
                unchanged
                    && match &local {
                        None => !dir.exists(),
                        Some(old) => app.effects.code_in(&dir).is_ok_and(|now| &now == old),
                    }
            })
            .await?;
            if !installed {
                return Ok(());
            }
            if let Some(source) =
                rendered.filter(|source| Some(*source) == target.source.as_deref())
            {
                if let Some(live) = app.store.get(project).filter(|_| can_bridge()) {
                    let key = app.effects.code_key(
                        &code(files),
                        Frame::of(&live.project),
                        &app.effects.render_inputs(&app.store, project, &dir),
                    );
                    remember(app, project, name, source, &key);
                }
            }
        }
    }
    if editing && app.cloud_projects.holds_here(project) {
        state.finish(project, name, epoch);
        if missing && own.fresh {
            if let Some(key) = here {
                keep(app, project, name, key, "rendered");
            }
        }
    }
    let mut checked = app.effects.versions.checked.lock();
    checked.retain(|_, at| at.elapsed() < Duration::from_secs(60));
    checked.insert(asked, Instant::now());
    Ok(())
}

pub(crate) async fn bring(app: &Arc<App>, project: &str) {
    if !crate::cloud_media::cloud_project(app, project) || app.effects.renders.stopped() {
        return;
    }
    let state = &app.effects.versions;
    let gate = state
        .projects
        .lock()
        .entry(project.to_owned())
        .or_default()
        .clone();
    let _guard = gate.lock().await;
    let _turn = state
        .slots
        .take(|| {
            app.cloud_projects.holds_here(project)
                || app
                    .platform
                    .cleaner
                    .recent(crate::files::now_ms())
                    .iter()
                    .any(|id| id == project)
                || app.agent.running_projects().iter().any(|id| id == project)
        })
        .await;
    let fonts = app.cloud_projects.holds_here(project).then(|| {
        let own = super::fonts::project_fonts(&app.store, project);
        (
            state.epoch(project),
            own.into_iter().map(|font| font.slug).collect::<Vec<_>>(),
        )
    });
    let fonts_due = state.fonts.lock().get(project).is_none_or(|(asked, had)| {
        asked.elapsed() >= Duration::from_secs(60) && (fonts.is_none() || *had != fonts)
    });
    if fonts_due {
        let synced = super::fonts::project::sync_project(app, project).await;
        if let Err(why) = &synced {
            crate::diag::warn("effects", &format!("{project}: synchronizing fonts: {why}"));
        }
        let done = (Instant::now(), fonts.filter(|_| synced.is_ok()));
        state.fonts.lock().insert(project.into(), done);
    }
    let (worker, id) = (app.clone(), project.to_owned());
    let Ok(needed) =
        tokio::task::spawn_blocking(move || worker.effects.needed(&worker.store, &id)).await
    else {
        return;
    };
    stream::iter(needed)
        .for_each_concurrent(4, |own| async move {
            if let Err(why) = one(app, project, &own).await {
                crate::diag::warn(
                    "effects",
                    &format!("{project}: {} couldn't be brought down: {why}", own.name),
                );
            }
        })
        .await;
}

pub(super) fn keep(app: &Arc<App>, project: &str, name: &str, key: &str, reason: &'static str) {
    if !crate::cloud_media::cloud_project(app, project) {
        return;
    }
    let Ok(dir) = super::folder(&app.store, project, name) else {
        return;
    };
    let item = library::effect_key(project, name);
    let gate = app
        .effects
        .versions
        .publishing
        .lock()
        .entry(item.clone())
        .or_default()
        .clone();
    let (app, project, name, key) = (
        app.clone(),
        project.to_owned(),
        name.to_owned(),
        key.to_owned(),
    );
    tokio::spawn(async move {
        let _guard = gate.lock().await;
        let still = || {
            !app.effects.renders.stopped()
                && app.cloud_projects.holds_here(&project)
                && !app.effects.versions.pending(&project, &name)
                && app
                    .effects
                    .code_now(&app.store, &project, &name, true)
                    .as_ref()
                    == Some(&key)
        };
        for delay in [0, 2, 10] {
            if delay > 0 {
                tokio::time::sleep(Duration::from_secs(delay)).await;
            }
            if !still() {
                return;
            }
            let save = library::Saving {
                source: Some(key.clone()),
                reason: Some(reason.into()),
                ..Default::default()
            };
            let result = library::save_if(&app, &item, &name, &dir, save, None, |files| {
                still()
                    && app.store.get(&project).is_some_and(|live| {
                        app.effects.code_key(
                            &code(files),
                            Frame::of(&live.project),
                            &app.effects.render_inputs(&app.store, &project, &dir),
                        ) == key
                    })
            })
            .await;
            match result {
                Ok(_) => return,
                Err(why) => {
                    crate::diag::warn("effects", &format!("{project}: keeping {name}: {why}"))
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn two_background_projects_and_immediate_foreground_access() {
        let slots = Slots::default();
        let first = slots.take(|| false).await.unwrap();
        let _second = slots.take(|| false).await.unwrap();
        let third = slots.take(|| false);
        tokio::pin!(third);
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut third)
            .await
            .is_err());
        assert!(slots.take(|| true).await.is_none());
        drop(first);
        assert!(third.await.is_some());
    }

    #[test]
    fn takeover_replaces_only_published_work_once_per_effect() {
        let state = Versions::default();
        let old = library::File {
            path: "scene.html".into(),
            sha256: "old".into(),
            size: 5,
        };
        let new = library::File {
            sha256: "new".into(),
            ..old.clone()
        };
        let local = code(std::slice::from_ref(&old));
        let history = [serde_json::from_value::<Version>(
            serde_json::json!({"key":"effect:p/title","n":1,"files":[old]}),
        )
        .unwrap()];
        assert!(!state.pending("p", "title"));
        state.took_over("p");
        let first = state.epoch("p");
        let target = [new];
        assert!(replace_known(
            &local,
            &target,
            &history,
            state.pending("p", "title")
        ));
        assert!(!replace_known(
            &[Code {
                path: "scene.html".into(),
                sha256: "unpublished".into()
            }],
            &target,
            &history,
            true
        ));
        state.finish("p", "title", first);
        assert!(!replace_known(
            &local,
            &target,
            &history,
            state.pending("p", "title")
        ));
        assert!(state.pending("p", "map"));
        state.took_over("p");
        state.finish("p", "title", first);
        assert!(state.pending("p", "title"));
    }

    #[test]
    fn prefer_the_render_unless_the_newer_version_is_settled() {
        let make = |n, source: &str, reason: &str| {
            serde_json::from_value::<Version>(serde_json::json!({"key":"effect:p/title","n":n,"source":source,"reason":reason,"files":[]})).unwrap()
        };
        let versions = [make(7, "correct", "rendered")];
        let old = make(8, "stale", "rendered");
        assert_eq!(wanted(&versions, &old, Some("correct")).n, 7);
        let settled = make(9, "work", "settled");
        assert_eq!(wanted(&versions, &settled, Some("correct")).n, 9);
        assert_eq!(wanted(&versions, &old, None).n, 8);
    }
}
