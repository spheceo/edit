//! Edit V2's effect renders in the cloud, kept to what an edit can use (effect_cloud.ts). A render is the project's
//! own file, `edit/exports/<project>/effect-<name>-<key>.mp4`, its own preview whatever its size, and the cache's
//! copy is the render itself, hard-linked there. An effect keeps two renders in the cloud (the one in use and the one
//! before it); older ones are deleted as each new one goes up, from this computer's list of the ones it knows of
//! (`<home>/cloud/effect-renders.json`, `{project: {effect: [keys…]}}`), but never one the project still names (its
//! body here, or the cloud's body, which another computer may have saved since). A deleted project's go with it.
//!
//! Render files here (`<home>/media/<project>/effect-renders/`) no edit plays from are swept 4 minutes after the
//! start and hourly: a render replaced by one in the cloud, of an effect no longer on the timeline, or of a deleted
//! project; and what a render that stopped left (its frames, a join cut short), an hour on.
//!
//! Manual replacements use a new cloud object. When R2 loses a named render,
//! its project's lock holder can redraw it at the original key, at most once an hour.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::files::{now_ms, write_atomic};
use crate::{diag, App};

/// Renders an effect keeps in the cloud: the one in use and the one before it.
pub const KEPT: usize = 2;
/// Work of a render that stopped, untouched this long, goes.
const WORK_LEFT_MS: u64 = 3_600_000;
/// A render placed this recently may not be in its project's file yet.
const SETTLED_MS: u64 = 3_600_000;
/// How long a look for a render in the cloud may take.
const LOOK: Duration = Duration::from_secs(5);
const REPAIR_AGAIN: Duration = Duration::from_secs(3600);

#[derive(Default)]
pub(crate) struct Repairs(parking_lot::Mutex<BTreeMap<String, Instant>>);

/// A confirmed project lease, including one held while the project is only being viewed.
pub(crate) fn may_repair(app: &App, project: &str) -> bool {
    let projects = &app.cloud_projects;
    let (now, timing) = (projects.now(), projects.timing());
    projects.with(project, |entry| {
        entry.lock == crate::cloud_projects::Lock::Held
            && entry
                .background_refusal(app.cloud.enabled(), true, now, &timing)
                .is_none()
    }) == Some(true)
}

pub(crate) fn render_project(key: &str) -> Option<&str> {
    let (project, _) = key.strip_prefix("edit/exports/")?.split_once('/')?;
    is_render(project, key).then_some(project)
}

/// A HEAD or range read missed. Check R2 itself before drawing, since the edge can also answer 404.
pub(crate) fn lost(app: &Arc<App>, key: &str) {
    let Some(project) = render_project(key) else {
        return;
    };
    if !may_repair(app, project) {
        return;
    }
    let Some(name) = effect_of(key) else {
        return;
    };
    let Some(live) = app.store.cached(project) else {
        return;
    };
    if !live
        .project
        .media
        .iter()
        .any(|media| names_render(media, &name, key))
    {
        return;
    }
    {
        let mut tried = app.effects.renders.repairs.0.lock();
        tried.retain(|_, at| at.elapsed() < REPAIR_AGAIN);
        if tried.contains_key(key) {
            return;
        }
        tried.insert(key.to_owned(), Instant::now());
    }
    let (app, project, key) = (Arc::clone(app), project.to_owned(), key.to_owned());
    tokio::spawn(async move {
        if missing(&app, &key).await {
            crate::effects::render::repair_missing(&app, &project, &name, &key).await;
        } else {
            app.effects.renders.repairs.0.lock().remove(&key);
        }
    });
}

pub(crate) fn names_render(media: &edit_core::Media, name: &str, key: &str) -> bool {
    media.effect.as_deref() == Some(name)
        && media.effect_key.is_some()
        && media
            .cloud
            .as_ref()
            .is_some_and(|cloud| cloud.original == key)
}

pub(crate) async fn missing(app: &App, key: &str) -> bool {
    matches!(
        tokio::time::timeout(LOOK, head(app, key)).await,
        Ok(Ok(None))
    )
}

pub(crate) async fn head(
    app: &App,
    key: &str,
) -> Result<Option<crate::cloud::Head>, crate::cloud::CloudError> {
    match app.cloud.head(key).await {
        Err(crate::cloud::CloudError::Service(error))
            if error.status() == Some(404) && render_project(key).is_some() =>
        {
            Ok(None)
        }
        answer => answer,
    }
}

/// A look can draw these frames from code even on a machine that does not hold the write lock.
pub(crate) async fn missing_for_look(
    app: &Arc<App>,
    project: &str,
    media: &edit_core::Media,
) -> bool {
    let Some(key) = media.cloud.as_ref().map(|cloud| cloud.original.as_str()) else {
        return media.effect.is_some() && !crate::files::is_file(Path::new(&media.path));
    };
    if media.effect.is_none()
        || !is_render(project, key)
        || crate::files::is_file(Path::new(&media.path))
        || crate::files::is_file(&cache_path(&app.store.cache_dir(), key))
        || !app.cloud.enabled()
        || !missing(app, key).await
    {
        return false;
    }
    lost(app, key);
    true
}

type Known = BTreeMap<String, BTreeMap<String, Vec<String>>>;

/// One change of the list at a time (and the deletes behind it).
fn chain() -> &'static tokio::sync::Mutex<()> {
    static CHAIN: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    CHAIN.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn file_of(home: &Path) -> PathBuf {
    home.join("cloud").join("effect-renders.json")
}

/// Where a project's render `file` (`<name>-<key>.mp4`) is kept in R2.
pub fn key_of(project: &str, file: &str) -> String {
    format!("edit/exports/{project}/effect-{file}")
}

/// Repair objects must match the relay sweeper's `effect-<name>-<12 hex>.mp4`
/// convention. The caller checks for an existing object before publishing.
pub(crate) fn repair_key(project: &str, file: &str) -> Result<String, String> {
    let name = render_effect(file)
        .filter(|name| !name.contains(['/', '\\']))
        .ok_or_else(|| "invalid render filename".to_owned())?;
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|error| format!("naming the repair: {error}"))?;
    let revision = u64::from_be_bytes(bytes) >> 16;
    let repaired = format!("{name}-{revision:012x}.mp4");
    if repaired == file {
        return Err("the replacement needs a different object key".to_owned());
    }
    Ok(key_of(project, &repaired))
}

/// Whether `key` is one of `project`'s effect renders.
pub fn is_render(project: &str, key: &str) -> bool {
    let prefix = format!("edit/exports/{project}/");
    key.strip_prefix(&prefix)
        .is_some_and(|rest| rest.starts_with("effect-") && !rest.contains('/'))
}

/// The effect a render key is of, by its file's name (`effect-<name>-<12 hex>.mp4`).
pub fn effect_of(key: &str) -> Option<String> {
    let name = key.rsplit('/').next()?.strip_prefix("effect-")?;
    render_effect(name)
}

/// The effect of a render file `<name>-<12 hex>.mp4`.
fn render_effect(file: &str) -> Option<String> {
    let stem = file.strip_suffix(".mp4")?;
    let (name, hex) = stem.rsplit_once('-')?;
    (hex.len() == 12
        && hex
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        && !name.is_empty())
    .then(|| name.to_owned())
}

/// What a render leaves while it's under way: `<name>-<12 hex>.frames` or `.partial.mp4`.
fn render_work(file: &str) -> bool {
    let stem = file
        .strip_suffix(".frames")
        .or_else(|| file.strip_suffix(".chunks"))
        .or_else(|| file.strip_prefix('.')?.strip_suffix(".replacing"))
        .or_else(|| file.strip_suffix(".partial.mp4"));
    stem.and_then(|stem| render_effect(&format!("{stem}.mp4")))
        .is_some()
}

fn read(home: &Path) -> Known {
    std::fs::read_to_string(file_of(home))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write(home: &Path, known: &Known) {
    let _ = std::fs::create_dir_all(home.join("cloud"));
    let text = serde_json::to_string(known).unwrap_or_else(|_| "{}".to_owned());
    if let Err(error) = write_atomic(&file_of(home), text.as_bytes()) {
        diag::warn("effects", &format!("keeping the renders' list: {error}"));
    }
}

/// Adds `key` as `name`'s newest render (once).
fn remember(known: &mut Known, project: &str, name: &str, key: &str) -> Vec<String> {
    let list = known
        .entry(project.to_owned())
        .or_default()
        .entry(name.to_owned())
        .or_default();
    list.retain(|one| one != key);
    list.push(key.to_owned());
    list.clone()
}

/// Says that render `key` was in use for effect `name` until a new one replaced it (or went up unplaced).
pub fn replaced(home: &Path, project: &str, name: &str, key: &str) {
    if !is_render(project, key) {
        return;
    }
    let mut known = read(home);
    remember(&mut known, project, name, key);
    write(home, &known);
}

/// This computer's copy of a cloud key.
pub fn cache_path(cache: &Path, key: &str) -> PathBuf {
    crate::media::cloud_local_path(cache, key)
}

/// Every render key `project` still names: its body here and the cloud's (`None`: the cloud's couldn't be read).
pub async fn still_named(app: &Arc<App>, project: &str) -> Option<BTreeSet<String>> {
    let mut named = app
        .store
        .cached(project)
        .map(|live| crate::cloud_projects::export_keys(&live.json))
        .unwrap_or_default();
    if app.cloud.enabled() {
        match crate::cloud_projects::cloud_body(app, project).await {
            Ok(Some(body)) => named.extend(body.exports),
            Ok(None) => {}
            Err(why) => {
                diag::warn(
                    "cloud",
                    &format!("{project}: its body in the cloud wasn't read: {why}"),
                );
                return None;
            }
        }
    }
    Some(named)
}

/// Effect `name`'s render `key` is now in use: its older renders but the one before it are deleted.
pub async fn in_use(app: &Arc<App>, project: &str, name: &str, key: &str) {
    let _turn = chain().lock().await;
    let home = app.store.home().to_path_buf();
    let mut known = read(&home);
    let list = remember(&mut known, project, name, key);
    write(&home, &known);
    let old: Vec<String> = list
        .iter()
        .take(list.len().saturating_sub(KEPT))
        .cloned()
        .collect();
    if old.is_empty() {
        return;
    }
    let Some(named) = still_named(app, project).await else {
        diag::warn(
            "effects",
            &format!(
                "{project}: {} old render(s) kept in the cloud for now: whether its body still names them couldn't be read",
                old.len()
            ),
        );
        return;
    };
    let unnamed: Vec<String> = old
        .iter()
        .filter(|one| !named.contains(*one))
        .cloned()
        .collect();
    if unnamed.len() < old.len() {
        diag::info(
            "effects",
            &format!(
                "{project}: {} old render(s) kept in the cloud: its body still names them",
                old.len() - unnamed.len()
            ),
        );
    }
    if !unnamed.is_empty() {
        retire(app, project, &unnamed).await;
    }
}

/// Deletes `keys` (a project's renders) from the cloud and the cache, and from the list once gone.
async fn retire(app: &Arc<App>, project: &str, keys: &[String]) {
    let ours: Vec<String> = keys
        .iter()
        .filter(|key| is_render(project, key))
        .cloned()
        .collect();
    if ours.is_empty() {
        return;
    }
    if let Err(error) = app.cloud.remove(&ours).await {
        diag::warn(
            "effects",
            &format!(
                "{project}: {} old render(s) left in the cloud: {error}",
                ours.len()
            ),
        );
        return;
    }
    let cache = app.store.cache_dir();
    for key in &ours {
        let path = cache_path(&cache, key);
        if !crate::file_pins::pinned(&path) {
            let _ = std::fs::remove_file(path);
        }
    }
    let home = app.store.home();
    let mut known = read(home);
    if let Some(effects) = known.get_mut(project) {
        effects.retain(|_, list| {
            list.retain(|key| !ours.contains(key));
            !list.is_empty()
        });
        if effects.is_empty() {
            known.remove(project);
        }
    }
    write(home, &known);
    diag::info(
        "effects",
        &format!(
            "{project}: {} old render(s) deleted from the cloud",
            ours.len()
        ),
    );
}

/// A deleted project's renders: every one it used and every one this computer knows of, gone from the cloud.
pub async fn forget_project(app: &Arc<App>, project: &str, used: &[String]) {
    let _turn = chain().lock().await;
    let known = read(app.store.home());
    let mut keys: BTreeSet<String> = known
        .get(project)
        .map(|effects| effects.values().flatten().cloned().collect())
        .unwrap_or_default();
    keys.extend(used.iter().filter(|key| is_render(project, key)).cloned());
    if keys.is_empty() {
        return;
    }
    let keys: Vec<String> = keys.into_iter().collect();
    retire(app, project, &keys).await;
}

/// Puts the render at `path` where this computer's copy of `key` is read from, as the same file (a hard link).
pub fn link_into(path: &Path, cache: &Path, key: &str) -> bool {
    let target = cache_path(cache, key);
    if target.is_file() {
        return true;
    }
    if let Some(dir) = target.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::hard_link(path, &target).is_ok()
}

/// The render `file` of `project` already in this computer's cache, linked back to `out`.
pub fn bring_back(cache: &Path, project: &str, file: &str, out: &Path) -> bool {
    let here = cache_path(cache, &key_of(project, file));
    if !here.is_file() {
        return false;
    }
    if let Some(dir) = out.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::hard_link(&here, out).is_ok()
}

/// A render of `name`'s code `key` another computer made, brought down to `out` rather than drawn again; looked for
/// as the project's own, then as an alike effect's (copied in the cloud). False when there's none or it can't tell.
pub async fn fetch_render(
    app: &Arc<App>,
    project: &str,
    name: &str,
    key: &str,
    alike: &[String],
    out: &Path,
) -> bool {
    if !app.cloud.enabled() {
        return false;
    }
    let own = key_of(project, &format!("{name}-{key}.mp4"));
    let there = |cloud_key: String| {
        let app = Arc::clone(app);
        async move {
            matches!(
                tokio::time::timeout(LOOK, app.cloud.head(&cloud_key)).await,
                Ok(Ok(Some(_)))
            )
        }
    };
    let mut found = there(own.clone()).await;
    for other in alike {
        if found {
            break;
        }
        let theirs = key_of(project, &format!("{other}-{key}.mp4"));
        if there(theirs.clone()).await {
            found = matches!(app.cloud.copy(&theirs, &own).await, Ok(Some(_)));
        }
    }
    if !found {
        return false;
    }
    let here = cache_path(&app.store.cache_dir(), &own);
    if !here.is_file() {
        if let Err(error) = app.cloud.download(&own, &here, None).await {
            diag::warn(
                "effects",
                &format!("{project}: {name}'s render looked for in the cloud: {error}; drawn here"),
            );
            return false;
        }
    }
    if let Some(dir) = out.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if !out.is_file() && std::fs::hard_link(&here, out).is_err() {
        return false;
    }
    let home = app.store.home();
    let mut known = read(home);
    remember(&mut known, project, name, &own);
    write(home, &known);
    true
}

/// This computer's render files no edit plays from, removed (`dry_run`: only counted): (files, bytes). Blocking.
pub fn sweep_renders(home: &Path, now: u64, dry_run: bool) -> (u64, u64) {
    let mut out = (0, 0);
    let Ok(projects) = std::fs::read_dir(home.join("media")) else {
        return out;
    };
    let age = |meta: &std::fs::Metadata| {
        meta.modified()
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |at| {
                now.saturating_sub(u64::try_from(at.as_millis()).unwrap_or(0))
            })
    };
    for project in projects.flatten() {
        let id = project.file_name().to_string_lossy().into_owned();
        let dir = project.path().join("effect-renders");
        let Ok(names) = std::fs::read_dir(&dir) else {
            continue;
        };
        let saved: Option<Value> =
            match std::fs::read_to_string(home.join("projects").join(format!("{id}.json"))) {
                Ok(text) => match serde_json::from_str(&text) {
                    Ok(value) => Some(value),
                    Err(_) => continue,
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(_) => continue,
            };
        let items: Vec<Value> = saved
            .as_ref()
            .and_then(|saved| saved.get("media"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let playing: BTreeSet<String> = items
            .iter()
            .filter_map(|one| one.get("path").and_then(Value::as_str).map(str::to_owned))
            .collect();
        for entry in names.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if crate::file_pins::pinned(&path) {
                continue;
            }
            if render_work(&name) {
                if age(&meta) < WORK_LEFT_MS {
                    continue;
                }
                let bytes = if meta.is_dir() {
                    std::fs::read_dir(&path)
                        .map(|inside| {
                            inside
                                .flatten()
                                .filter_map(|one| one.metadata().ok())
                                .map(|one| one.len())
                                .sum()
                        })
                        .unwrap_or(0)
                } else {
                    meta.len()
                };
                if !dry_run {
                    let _ = if meta.is_dir() {
                        std::fs::remove_dir_all(&path)
                    } else {
                        std::fs::remove_file(&path)
                    };
                }
                out.0 += 1;
                out.1 += bytes;
                continue;
            }
            let Some(effect) = render_effect(&name) else {
                continue;
            };
            if playing.contains(&path.to_string_lossy().into_owned()) || age(&meta) < SETTLED_MS {
                continue;
            }
            let own = items
                .iter()
                .find(|one| one.get("effect").and_then(Value::as_str) == Some(effect.as_str()));
            if own.is_some_and(|own| own.get("cloud").is_none_or(Value::is_null)) {
                continue;
            }
            if !dry_run {
                let _ = std::fs::remove_file(&path);
            }
            out.0 += 1;
            out.1 += meta.len();
        }
    }
    out
}

/// Sweeps the render files a few minutes after the start, then hourly.
pub fn start(app: &Arc<App>) {
    let home = app.store.home().to_path_buf();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(4 * 60)).await;
        loop {
            let home = home.clone();
            let swept = tokio::task::spawn_blocking(move || sweep_renders(&home, now_ms(), false))
                .await
                .unwrap_or((0, 0));
            if swept.0 > 0 {
                diag::info(
                    "effects",
                    &format!(
                        "{} render file(s) no edit plays from removed ({} MB)",
                        swept.0,
                        swept.1 / 1_000_000
                    ),
                );
            }
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cleanup_skips_held_work_and_never_removes_a_playing_file() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("media/p1/effect-renders");
        let projects = home.path().join("projects");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&projects).unwrap();
        let playing = dir.join("title-0123456789ab.mp4");
        let chunks = dir.join("title-0123456789ab.chunks");
        std::fs::write(&playing, b"video").unwrap();
        std::fs::write(
            projects.join("p1.json"),
            serde_json::json!({"media":[{"effect":"title","path":playing,"cloud":{}}]}).to_string(),
        )
        .unwrap();
        std::fs::create_dir(&chunks).unwrap();
        let part = chunks.join("chunk.mp4");
        std::fs::write(&part, b"data").unwrap();
        let later = now_ms() + WORK_LEFT_MS * 2;
        let held = crate::file_pins::pin([part]);
        assert_eq!(sweep_renders(home.path(), later, false), (0, 0));
        drop(held);
        assert_eq!(sweep_renders(home.path(), later, true), (1, 4));
        assert!(chunks.is_dir());
        assert_eq!(sweep_renders(home.path(), later, false), (1, 4));
        assert!(!chunks.exists());
        assert!(playing.is_file());
    }

    #[test]
    fn a_repair_is_a_separate_playable_render_of_the_same_effect() {
        let file = "title-card-0123456789ab.mp4";
        let key = repair_key("p1", file).unwrap();
        assert_ne!(key, key_of("p1", file));
        assert!(is_render("p1", &key));
        assert!(crate::cloud_media::previewable(&key));
        assert_eq!(effect_of(&key).as_deref(), Some("title-card"));
        assert!(repair_key("p1", "../title-card-0123456789ab.mp4").is_err());
    }

    #[test]
    fn render_keys_are_read_as_the_bun_server_reads_them() {
        assert!(is_render(
            "p1",
            "edit/exports/p1/effect-title-0123456789ab.mp4"
        ));
        assert!(!is_render("p1", "edit/exports/p1/sub/effect-x.mp4"));
        assert!(!is_render("p1", "edit/exports/p2/effect-x.mp4"));
        assert_eq!(
            effect_of("edit/exports/p1/effect-title-card-0123456789ab.mp4"),
            Some("title-card".to_owned())
        );
        assert!(render_work("title-0123456789ab.frames"));
        assert!(render_work("title-0123456789ab.partial.mp4"));
        assert!(!render_work("title.frames"));
    }
}
