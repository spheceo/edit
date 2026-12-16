//! A script's footage is kept in the cloud, and on this Mac only as much as its room allows (script/storage.ts): the
//! same rule as Edit's own footage. Footage goes only while the disk holding Edit's cache has less free than Edit keeps
//! (cloud_media's `keep_free`, 15 GB), the scripts left alone longest first. A script that goes has every footage file
//! the cloud holds deleted here: one the script's own sync keeps on R2 at the same size and time (its ledger), or one
//! in Edit's originals (`edit-shared.json`). The preview then plays from the cloud (cloud.rs `stream`); work that
//! needs a file brings it back first (`bring_back`), from the cloud, else from where it came from: its YouTube link, or
//! for a Drive case's recording (`drive/NN.ext`) the Drive file its import listed (`drive/manifest.json`), taken only
//! when it's the file the script was made from (the size listed then or the sync kept, or the hash Edit's originals
//! name; with none of them it isn't fetched), stopped with the job. What only this Mac has stays.
//!
//! The rounds run a couple of minutes after Edit starts, then every ten. Folders in the scripts' root with no
//! script.json aren't scripts: one is cleared once nothing can need it (untouched a day, not a script the cloud has,
//! nothing at work on it, no project's media inside it), and the rest are said once.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::{archive, cloud, jobs, media, sources, store};
use crate::files::now_ms;
use crate::{diag, App};

/// A script untouched this long, and footage this old, may be left to the cloud when room is short.
pub const IDLE_MS: u64 = 30 * 60_000;
const EVERY: Duration = Duration::from_secs(10 * 60);
const FIRST: Duration = Duration::from_secs(2 * 60);
/// How long a folder with no script is left untouched before it's cleared.
const STRAY_QUIET_MS: u64 = 24 * 60 * 60_000;

/// What counts as footage in a script's folder: video and sound, the big files.
pub fn is_footage(name: &str) -> bool {
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_lowercase())
        .unwrap_or_default();
    edit_engine::media::VIDEO_EXTENSIONS.contains(&extension.as_str())
        || edit_engine::media::AUDIO_EXTENSIONS.contains(&extension.as_str())
        || extension == "ts"
        || extension == "part"
}

/// Every footage file in a script's folder, by its path inside it; `all` takes in the hidden folders and `footage/`.
pub fn footage_files(dir: &Path, all: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(at) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&at) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = at.join(&name);
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                if all || (!name.starts_with('.') && path != dir.join("footage")) {
                    stack.push(path);
                }
            } else if is_footage(&name) && !store::in_the_making(&name) {
                if let Ok(relative) = path.strip_prefix(dir) {
                    out.push(relative.to_string_lossy().replace('\\', "/"));
                }
            }
        }
    }
    out
}

/// Deletes the footage in a script's folder (an archive), keeping everything else: the bytes freed.
pub fn purge(dir: &Path) -> u64 {
    let mut freed = 0;
    for name in footage_files(dir, true) {
        let path = dir.join(&name);
        freed += std::fs::metadata(&path).map_or(0, |meta| meta.len());
        let _ = std::fs::remove_file(&path);
    }
    freed
}

/// What of the script is in Edit's originals: its file (by its path in the folder) and key.
pub fn shared(dir: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(dir.join("edit-shared.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_array().cloned())
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    Some((
                        entry.get("file")?.as_str()?.to_owned(),
                        entry.get("key")?.as_str()?.to_owned(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Work running on it here, or its page open here: the file must not go from under it.
fn busy(app: &App, id: &str) -> bool {
    app.writer.working(id) || app.writer.locks.open_here(id, &app.cloud_projects.timing())
}

/// Leaves an idle script's footage to the cloud: the bytes freed.
pub fn free(app: &App, data: &Path, id: &str, now: u64, idle: u64) -> Result<u64, String> {
    if busy(app, id) || archive::archived(data, id) {
        return Ok(0);
    }
    let dir = store::script_dir(data, id).map_err(|error| error.message)?;
    if let Some(row) = app.writer.lists.row_of(&dir) {
        let updated = row.get("updatedAt").and_then(Value::as_f64).unwrap_or(0.0) as u64;
        if store::text(&row, "status") != "ready" || now.saturating_sub(updated) < idle {
            return Ok(0);
        }
    }
    if footage_files(&dir, false).is_empty() {
        return Ok(0);
    }
    let script = store::read(&dir).map_err(|error| error.message)?;
    let updated = script
        .get("updatedAt")
        .and_then(Value::as_f64)
        .unwrap_or(0.0) as u64;
    if store::text(&script, "status") != "ready"
        || now.saturating_sub(updated) < idle
        || app.writer.sync.rev_of(data, id).is_none()
        || app.writer.sync.refused(id).is_some()
    {
        return Ok(0);
    }
    let in_edit = shared(&dir);
    let mut leaving = Vec::new();
    let mut bytes = 0;
    for name in footage_files(&dir, false) {
        let path = dir.join(&name);
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if now.saturating_sub(cloud::mtime(&path)) < idle {
            continue;
        }
        let kept = app.writer.sync.file_key(data, id, &name);
        let held = kept.is_some_and(|kept| {
            !kept.key.is_empty() && kept.size == meta.len() && kept.mtime == cloud::mtime(&path)
        });
        if !in_edit.contains_key(&name) && !held {
            continue;
        }
        bytes += meta.len();
        leaving.push(name);
    }
    if leaving.is_empty() || busy(app, id) {
        return Ok(0);
    }
    // Noted before they go, so a push in between keeps them in the cloud's list rather than dropping them.
    let own: Vec<String> = leaving
        .iter()
        .filter(|name| !in_edit.contains_key(*name))
        .cloned()
        .collect();
    cloud::left_in_cloud(data, id, &own);
    for name in &leaving {
        let _ = std::fs::remove_file(dir.join(name));
    }
    diag::info(
        "writer",
        &format!(
            "{}: {} MB of footage left to the cloud ({})",
            cloud::named(id, store::text(&script, "title")),
            bytes / 1_000_000,
            leaving.join(", ")
        ),
    );
    Ok(bytes)
}

/// A footage file back from the cloud: the script's own copy, or Edit's original. False when the cloud has neither.
async fn from_cloud(app: &Arc<App>, data: &Path, id: &str, dir: &Path, name: &str) -> bool {
    let fetched = match shared(dir).get(name) {
        Some(key) => app
            .cloud
            .download(key, &dir.join(name), None)
            .await
            .map_err(|error| error.message().to_owned()),
        None if app
            .writer
            .sync
            .file_key(data, id, name)
            .is_some_and(|kept| !kept.key.is_empty()) =>
        {
            cloud::fetch_file(app, data, id, name).await.map(|_| ())
        }
        None => return false,
    };
    match fetched {
        Ok(()) => true,
        Err(error) => {
            diag::warn(
                "writer",
                &format!(
                    "{}: {name} didn't come back from the cloud: {error}",
                    cloud::named(id, "")
                ),
            );
            false
        }
    }
}

/// What a Drive case's recording must be to be the one the script was made from: its size as Drive listed it at import,
/// else as the script's sync last kept it, or its hash as Edit's originals name it.
enum Known {
    Size(u64),
    Hash(String),
}

/// A Drive case's recording `name` (`drive/NN.ext`, NN its place in the import's `drive/manifest.json`) downloaded
/// again from Drive. `None`: it isn't one. It's downloaded beside (`drive/.again/`) and put in place only when it's
/// the file the script was made from (`Known`); with nothing to tell it by, it isn't downloaded at all: a file changed
/// since isn't the one the script's words were timed on. `stop` (the job's) ends the download at its next piece.
async fn from_drive(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    dir: &Path,
    name: &str,
    stop: Option<Arc<AtomicBool>>,
) -> Option<Result<(), String>> {
    let file = name.strip_prefix("drive/")?;
    let (stem, _) = file.rsplit_once('.')?;
    let index: usize = stem.parse().ok()?;
    let listed = tokio::fs::read_to_string(dir.join("drive").join("manifest.json"))
        .await
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())?;
    let one = listed.get("recordings")?.as_array()?.get(index)?;
    let drive_id = store::text(one, "id").to_owned();
    if drive_id.is_empty() {
        return None;
    }
    let hashed = {
        let dir = dir.to_path_buf();
        tokio::task::spawn_blocking(move || shared(&dir))
            .await
            .unwrap_or_default()
            .get(name)
            .and_then(|key| crate::cloud_media::hash_folder_of_key(key))
    };
    let known = one
        .get("size")
        .and_then(Value::as_u64)
        .filter(|size| *size > 0)
        .or_else(|| {
            app.writer
                .sync
                .file_key(data, id, name)
                .map(|kept| kept.size)
                .filter(|size| *size > 0)
        })
        .map(Known::Size)
        .or(hashed.map(Known::Hash));
    let Some(known) = known else {
        return Some(Err(
            "Edit kept neither its size nor its hash, so Drive's file can't be told from another and isn't fetched"
                .to_owned(),
        ));
    };
    let beside = dir.join("drive").join(".again");
    let fetched = async {
        let got = crate::drive_import::download(app, &beside, &drive_id, file, "", stop.as_deref())
            .await?;
        let differs = match &known {
            Known::Size(size) => {
                let got_size = tokio::fs::metadata(&got)
                    .await
                    .map_err(|error| error.to_string())?
                    .len();
                (got_size != *size).then(|| {
                    format!("Drive's file is {got_size} bytes now, not the {size} it was when the script was made")
                })
            }
            Known::Hash(hex) => {
                let (worker, path) = (Arc::clone(app), got.clone());
                let got_hex = tokio::task::spawn_blocking(move || {
                    crate::cloud_media::sha256_file(&worker, &path)
                })
                .await
                .map_err(|error| error.to_string())??;
                (got_hex != *hex)
                    .then(|| "Drive's file isn't the one the script was made from now".to_owned())
            }
        };
        if let Some(why) = differs {
            let _ = tokio::fs::remove_file(&got).await;
            return Err(why);
        }
        let place = dir.join(name);
        if tokio::fs::try_exists(&place).await.unwrap_or(false) {
            let _ = tokio::fs::remove_file(&got).await;
            return Ok(());
        }
        tokio::fs::rename(&got, &place)
            .await
            .map_err(|error| error.to_string())
    };
    Some(fetched.await)
}

/// Where a preview is made before it's moved into place: hidden, so the sync leaves it, and an .mp4 for FFmpeg.
fn making_beside(proxy: &Path) -> PathBuf {
    let short: String = crate::transcribe::uuid().chars().take(8).collect();
    proxy.with_file_name(format!(".proxy-making-{short}.mp4"))
}

/// The script's recordings back on this Mac (from the cloud, else from its YouTube link), then the preview: from the
/// cloud when `preview` is asked for, made again when the cloud has none. Answers what couldn't come back.
pub async fn bring_back(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    job: Option<&jobs::Job>,
    preview: bool,
) -> Result<Vec<String>, String> {
    let dir = store::script_dir(data, id).map_err(|error| error.message)?;
    let script = store::read(&dir).map_err(|error| error.message)?;
    let title = store::text(&script, "title").to_owned();
    let mut missing = Vec::new();
    // A joined case's recordings, and any other footage the cloud names for it.
    let mut wanted: Vec<String> = app
        .writer
        .sync
        .file_names(data, id)
        .into_iter()
        .chain(shared(&dir).into_keys())
        .filter(|name| is_footage(name) && name != "proxy.mp4")
        .collect();
    wanted.sort();
    wanted.dedup();
    for name in wanted {
        if dir.join(&name).is_file() {
            continue;
        }
        if let Some(job) = job {
            job.check()?;
            job.stage(&format!("Bringing back {name}"));
        }
        if !from_cloud(app, data, id, &dir, &name).await
            && !again_from_drive(app, data, id, &dir, &name, job).await
        {
            missing.push(name);
        }
    }
    // The recording itself, as the import kept it.
    let original = PathBuf::from(store::text(&script, "originalPath"));
    let proxy = store::proxy_path(&dir);
    let mut recording: Option<PathBuf> = None;
    if !original.as_os_str().is_empty() && original != proxy {
        if original.is_file() {
            recording = Some(original.clone());
        } else if let Ok(name) = original.strip_prefix(&dir) {
            let name = name.to_string_lossy().replace('\\', "/");
            if let Some(job) = job {
                job.check()?;
                job.stage(&format!("Bringing back {title}"));
            }
            if from_cloud(app, data, id, &dir, &name).await
                || again_from_drive(app, data, id, &dir, &name, job).await
            {
                recording = Some(original.clone());
            } else if let Some(link) = youtube_link(&script) {
                let stop = job.map(jobs::Job::flag);
                match sources::fetch_video(app, &link, &original, None, stop).await {
                    Ok(()) => recording = Some(original.clone()),
                    Err(error) => {
                        diag::warn(
                            "writer",
                            &format!(
                                "{}: {title} can't come back: {error}",
                                cloud::named(id, &title)
                            ),
                        );
                        missing.push(title.clone());
                    }
                }
            } else {
                missing.push(title.clone());
            }
        }
    }
    let in_cloud =
        app.writer.sync.file_key(data, id, "proxy.mp4").is_some() && !archive::archived(data, id);
    if !proxy.is_file() && in_cloud && preview {
        cloud::fetch_file(app, data, id, "proxy.mp4").await?;
    } else if !proxy.is_file() && !in_cloud {
        if let Some(recording) = recording {
            if let Some(job) = job {
                job.stage("Rebuilding the preview");
            }
            let partial = making_beside(&proxy);
            let duration = script
                .get("durationMs")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let made =
                media::encode_proxy(&recording, &partial, duration, job.map(jobs::Job::flag)).await;
            if made.is_ok() && partial.is_file() {
                let _ = std::fs::rename(&partial, &proxy);
            }
            let _ = std::fs::remove_file(&partial);
            made?;
            cloud::forget_purged(data, id, "proxy.mp4");
        }
    }
    Ok(missing)
}

/// `from_drive`, said when it fails: whether `name` came back.
async fn again_from_drive(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    dir: &Path,
    name: &str,
    job: Option<&jobs::Job>,
) -> bool {
    match from_drive(app, data, id, dir, name, job.map(jobs::Job::flag)).await {
        Some(Ok(())) => true,
        Some(Err(error)) => {
            diag::warn(
                "writer",
                &format!(
                    "{}: {name} didn't come back from Drive: {error}",
                    cloud::named(id, "")
                ),
            );
            false
        }
        None => false,
    }
}

/// The YouTube link a script's recording came from.
fn youtube_link(script: &Value) -> Option<String> {
    let url = store::text(script, "sourceUrl");
    (store::text(script, "sourceKind") == "youtube" && sources::video_id(url).is_some())
        .then(|| url.to_owned())
}

/// How many bytes of footage must go for the disk holding Edit's cache to keep what Edit keeps free on it; 0 or less
/// when it does.
pub fn over_budget(app: &App, free_bytes: u64) -> i64 {
    let keep = app
        .cloud_media
        .keep_free
        .load(std::sync::atomic::Ordering::Relaxed);
    i64::try_from(keep).unwrap_or(i64::MAX) - i64::try_from(free_bytes).unwrap_or(i64::MAX)
}

/// One round over every script: while `over` bytes must still go, the idle footage of the scripts left alone
/// longest; the bytes freed and the folders with no script.
pub fn round(
    app: &App,
    data: &Path,
    said: &mut HashMap<String, String>,
    over: i64,
) -> (u64, Vec<String>) {
    let mut strays = Vec::new();
    let mut scripts = Vec::new();
    for id in store::ids(data) {
        let has = store::script_dir(data, &id).is_ok_and(|dir| dir.join("script.json").is_file());
        if has {
            scripts.push(id);
        } else {
            strays.push(id);
        }
    }
    if over <= 0 {
        return (0, strays);
    }
    let mut order: Vec<(f64, String)> = scripts
        .into_iter()
        .map(|id| {
            let at = store::script_dir(data, &id)
                .ok()
                .and_then(|dir| {
                    app.writer
                        .lists
                        .row_of(&dir)
                        .or_else(|| store::read(&dir).ok())
                })
                .and_then(|row| row.get("updatedAt").and_then(Value::as_f64))
                .unwrap_or(0.0);
            (at, id)
        })
        .collect();
    order.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut freed = 0_u64;
    let now = now_ms();
    for (_, id) in order {
        if i64::try_from(freed).unwrap_or(i64::MAX) >= over {
            break;
        }
        match free(app, data, &id, now, IDLE_MS) {
            Ok(bytes) => {
                said.remove(&id);
                freed += bytes;
            }
            Err(message) => {
                if said.get(&id) != Some(&message) {
                    diag::warn(
                        "writer",
                        &format!(
                            "{}: its footage stays here: {message}",
                            cloud::named(&id, "")
                        ),
                    );
                    said.insert(id, message);
                }
            }
        }
    }
    (freed, strays)
}

/// The latest change anywhere in a folder (ms).
fn newest(dir: &Path) -> u64 {
    let mut latest = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(at) = stack.pop() {
        latest = latest.max(cloud::mtime(&at));
        let Ok(entries) = std::fs::read_dir(&at) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                stack.push(entry.path());
            } else {
                latest = latest.max(
                    std::fs::symlink_metadata(entry.path())
                        .ok()
                        .and_then(|meta| meta.modified().ok())
                        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
                        .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(0)),
                );
            }
        }
    }
    latest
}

/// The script folders Edit's projects play media from, or `None` when a project won't read.
fn used_by_projects(data: &Path, projects: &Path) -> Option<HashSet<String>> {
    let root = format!("{}/", store::scripts_root(data).display());
    let mut used = HashSet::new();
    let Ok(entries) = std::fs::read_dir(projects) else {
        return (!projects.exists()).then_some(used);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|one| one.to_str()) != Some("json") {
            continue;
        }
        let project: Value = serde_json::from_str(&std::fs::read_to_string(&path).ok()?).ok()?;
        for item in project
            .get("media")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
        {
            if let Some(rest) = item
                .get("path")
                .and_then(Value::as_str)
                .and_then(|path| path.strip_prefix(&root))
            {
                if let Some(id) = rest.split('/').next() {
                    used.insert(id.to_owned());
                }
            }
        }
    }
    Some(used)
}

/// Of `strays`, the folders nothing needs, removed: their ids.
pub fn clear_strays(
    app: &App,
    data: &Path,
    projects: &Path,
    strays: &[String],
    now: u64,
) -> Vec<String> {
    let mut cleared = Vec::new();
    if strays.is_empty() {
        return cleared;
    }
    let (Some(live), Some(used)) = (
        app.writer.sync.live_in_cloud(),
        used_by_projects(data, projects),
    ) else {
        return cleared;
    };
    for id in strays {
        let Ok(dir) = store::script_dir(data, id) else {
            continue;
        };
        if live.contains(id)
            || used.contains(id)
            || app.writer.working(id)
            || dir.join("script.json").is_file()
            || now.saturating_sub(newest(&dir)) < STRAY_QUIET_MS
        {
            continue;
        }
        let _ = std::fs::remove_dir_all(&dir);
        cleared.push(id.clone());
    }
    cleared
}

/// Up to ten folders' short ids, for the log.
fn short_ids(ids: &[String]) -> String {
    let mut out = ids
        .iter()
        .take(10)
        .map(|id| id.chars().take(8).collect::<String>())
        .collect::<Vec<_>>()
        .join(", ");
    if ids.len() > 10 {
        out.push_str(&format!(", and {} more", ids.len() - 10));
    }
    out
}

/// Leaves the idle scripts' footage to the cloud as room runs short, a couple of minutes after Edit starts and then
/// every ten, for as long as Edit runs.
pub fn start(app: &Arc<App>) {
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        let mut said: HashMap<String, String> = HashMap::new();
        let mut told = 0;
        tokio::time::sleep(FIRST).await;
        loop {
            let Some(app) = weak.upgrade() else {
                return;
            };
            let data = store::data_dir(app.store.home());
            let projects = app.store.home().join("projects");
            let cache = app.store.cache_dir();
            let work = {
                let app = Arc::clone(&app);
                let mut kept = std::mem::take(&mut said);
                tokio::task::spawn_blocking(move || {
                    let over = over_budget(&app, crate::cache_cleanup::free_bytes(&cache));
                    let (freed, strays) = round(&app, &data, &mut kept, over);
                    let cleared = clear_strays(&app, &data, &projects, &strays, now_ms());
                    (freed, strays, cleared, kept)
                })
            };
            let Ok((freed, strays, cleared, kept)) = work.await else {
                return;
            };
            said = kept;
            if freed > 0 {
                diag::info(
                    "writer",
                    &format!(
                        "{:.2} GB of scripts' footage left to the cloud",
                        freed as f64 / 1e9
                    ),
                );
            }
            if !cleared.is_empty() {
                diag::info("writer", &format!("cleared {} folder{} among the scripts with no script.json, which nothing needed ({})", cleared.len(), if cleared.len() == 1 { "" } else { "s" }, short_ids(&cleared)));
            }
            let kept: Vec<String> = strays
                .into_iter()
                .filter(|id| !cleared.contains(id))
                .collect();
            if kept.len() > told {
                diag::warn("writer", &format!("{} folder{} among the scripts {} no script.json, kept as something may still need them ({})", kept.len(), if kept.len() == 1 { "" } else { "s" }, if kept.len() == 1 { "has" } else { "have" }, short_ids(&kept)));
            }
            told = kept.len();
            drop(app);
            tokio::time::sleep(EVERY).await;
        }
    });
}
