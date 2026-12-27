//! Where each project's footage is (apps/server/src/footage_map.ts): what
//! this machine holds of each project (`GET /api/footage/held`, read at most
//! once a minute: the ledger's originals, proxies and excerpts by owner, each
//! project's saved media and the copies fetched for it), where the team's
//! machines hold it (`…/footage/where`), bringing a project's originals here
//! (`…/footage/pull`), letting them go (`…/footage/evict`) and the cloud's
//! report of footage nobody uses (`/api/footage/idle`).
//!
//! Not here yet: the team's machines (machines_line, S5b), so `where` is empty.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::cloud::valid_key;
use crate::cloud_media::{local_path, original_here, remember_local_original};
use crate::diag;
use crate::files::{now_ms, write_atomic};
use crate::ledger::Kind;
use crate::App;

/// How long a reading of what's held here is kept.
pub const HELD_MS: u64 = 60_000;
/// How long the copies fetched for a project are remembered.
const FETCHED_KEPT_MS: u64 = 7 * 24 * 3_600_000;

/// A pull under way or ended.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Pulling {
    pub total: u64,
    pub done: u64,
    pub files: usize,
    pub error: Option<String>,
    pub finished: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// This server's footage map.
#[derive(Default)]
pub struct Footage {
    held: Mutex<Option<(u64, Value)>>,
    pulling: Mutex<HashMap<String, Arc<Mutex<Pulling>>>>,
}

impl Footage {
    /// Forgets the reading of what's held (a pull or an eviction changed it).
    pub fn forget(&self) {
        *self.held.lock() = None;
    }

    pub fn pull_state(&self, id: &str) -> Option<Pulling> {
        self.pulling.lock().get(id).map(|one| one.lock().clone())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct FetchedFor {
    keys: Vec<String>,
    at: u64,
}

fn fetched_file(cache: &Path) -> PathBuf {
    cache.join("cloud").join("fetched-for.json")
}

fn read_fetched_for(cache: &Path) -> BTreeMap<String, FetchedFor> {
    std::fs::read_to_string(fetched_file(cache))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Notes `keys` as fetched here for project `id` (kept a week).
pub fn note_fetched_for(app: &App, id: &str, keys: &[String]) {
    let cache = app.store.cache_dir();
    let now = now_ms();
    let mut known = read_fetched_for(&cache);
    known.retain(|_, one| now.saturating_sub(one.at) <= FETCHED_KEPT_MS);
    let mut all: Vec<String> = known
        .get(id)
        .map(|one| one.keys.clone())
        .unwrap_or_default();
    for key in keys.iter().filter(|key| valid_key(key)) {
        if !all.contains(key) {
            all.push(key.clone());
        }
    }
    known.insert(id.to_owned(), FetchedFor { keys: all, at: now });
    let written = std::fs::create_dir_all(cache.join("cloud")).and_then(|()| {
        write_atomic(
            &fetched_file(&cache),
            serde_json::to_string(&known).unwrap_or_default().as_bytes(),
        )
    });
    match written {
        Ok(()) => app.footage.forget(),
        Err(error) => diag::warn(
            "cloud",
            &format!("couldn't note the footage fetched for {id}: {error}"),
        ),
    }
}

/// A file's identity and size, when it's there with something in it.
fn file_of(path: &Path) -> Option<((u64, u64), u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    (meta.is_file() && meta.len() > 0).then(|| ((meta.dev(), meta.ino()), meta.len()))
}

/// What this machine holds of each project's footage (blocking).
fn held_now(app: &App) -> Value {
    let home = app.store.home().to_path_buf();
    let cache = app.store.cache_dir();
    let mut owned: HashMap<String, HashMap<(u64, u64), u64>> = HashMap::new();
    for entry in app.platform.cleaner.ledger.all() {
        if !matches!(
            entry.kind,
            Kind::Original | Kind::Proxy | Kind::Pieces | Kind::Excerpts
        ) {
            continue;
        }
        for owner in &entry.owners {
            owned
                .entry(owner.clone())
                .or_default()
                .insert(entry.file, entry.bytes);
        }
    }
    let fetched = read_fetched_for(&cache);
    let mut ids: Vec<String> = std::fs::read_dir(home.join("projects"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let id = name.strip_suffix(".json")?;
            crate::store::valid_id(id).then(|| id.to_owned())
        })
        .collect();
    ids.extend(fetched.keys().cloned());
    let ids: std::collections::BTreeSet<String> = ids.into_iter().collect();
    let mut projects = Map::new();
    let mut all: HashMap<(u64, u64), u64> = HashMap::new();
    for id in ids {
        let mut files = owned.remove(&id).unwrap_or_default();
        let mut add = |path: Option<PathBuf>| -> bool {
            match path.as_deref().and_then(file_of) {
                Some((file, bytes)) => {
                    files.insert(file, bytes);
                    true
                }
                None => false,
            }
        };
        let saved = std::fs::read_to_string(home.join("projects").join(format!("{id}.json")))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        let mut complete = saved.is_some();
        if let Some(saved) = &saved {
            let used: HashSet<&str> = saved
                .get("clips")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|clip| clip.get("media").and_then(Value::as_str))
                .collect();
            for media in saved
                .get("media")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if media.get("kind").and_then(Value::as_str) == Some("image") {
                    continue;
                }
                let cloud = media.get("cloud");
                let key_of = |name: &str| {
                    cloud
                        .and_then(|cloud| cloud.get(name))
                        .and_then(Value::as_str)
                        .filter(|key| valid_key(key))
                };
                let original = key_of("original");
                let proxy = key_of("proxy");
                let size = cloud
                    .and_then(|v| v.get("size")?.as_u64())
                    .unwrap_or_default();
                let mut here = original
                    .is_some_and(|key| add(original_here(&cache, key, size, false).ok().flatten()));
                if let Some(proxy) = proxy.filter(|proxy| Some(*proxy) != original) {
                    add(Some(local_path(&cache, proxy)));
                }
                let path = media
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !here
                    && !path.starts_with("http")
                    && !path.starts_with("/api/")
                    && !path.is_empty()
                {
                    here = add(Some(PathBuf::from(path)));
                }
                let id = media.get("id").and_then(Value::as_str).unwrap_or_default();
                if !here && used.contains(id) {
                    complete = false;
                }
            }
        }
        let keys = fetched
            .get(&id)
            .map(|one| one.keys.clone())
            .unwrap_or_default();
        for key in &keys {
            add(Some(local_path(&cache, key)));
        }
        if files.is_empty() {
            continue;
        }
        if saved.is_none() {
            complete = !keys.is_empty();
        }
        let bytes: u64 = files.values().sum();
        all.extend(files);
        projects.insert(id, json!({ "bytes": bytes, "complete": complete }));
    }
    let total: u64 = all.values().sum();
    json!({ "projects": projects, "totalBytes": total })
}

/// What this machine holds of each project's footage, read at most once a minute.
pub async fn footage_held(app: &Arc<App>) -> Value {
    let now = now_ms();
    if let Some((at, value)) = app.footage.held.lock().as_ref() {
        if now.saturating_sub(*at) < HELD_MS {
            return value.clone();
        }
    }
    let worker = Arc::clone(app);
    let value = tokio::task::spawn_blocking(move || held_now(&worker))
        .await
        .unwrap_or_else(|_| json!({ "projects": {}, "totalBytes": 0 }));
    *app.footage.held.lock() = Some((now, value.clone()));
    value
}

/// Where the team's machines hold `id`'s footage (the machines' line is S5b's: none known here yet).
pub fn footage_where(_app: &App, _id: &str) -> Result<Vec<Value>, String> {
    Ok(Vec::new())
}

fn gb(bytes: i128) -> String {
    let value = bytes.max(0) as f64 / 1e9;
    if bytes < 10_000_000_000 {
        format!("{value:.1}")
    } else {
        format!("{value:.0}")
    }
}

/// What bringing `total` bytes here would leave under the floor Edit keeps free, said.
pub fn pull_floor_warning(app: &App, cache: &Path, total: u64) -> Option<String> {
    let free = i128::from(
        crate::cache_cleanup::free_bytes(cache)
            .saturating_sub(crate::cloud_media::claimed_bytes(app)),
    );
    let floor = i128::from(
        app.cloud_media
            .keep_free
            .load(std::sync::atomic::Ordering::Relaxed),
    );
    let after = free - i128::from(total);
    if total == 0 || after >= floor {
        return None;
    }
    Some(format!(
        "Bringing this footage here (about {} GB) would leave about {} GB free, under the {} GB Edit keeps free",
        gb(i128::from(total)),
        gb(after),
        gb(floor)
    ))
}

/// Why `id`'s pull can't start, with its status.
pub struct PullRefused {
    pub status: u16,
    pub message: String,
}

/// Brings project `id`'s originals its timeline uses here (one pull at a time a project), its previews too.
pub fn pull(app: &Arc<App>, id: &str, force: bool) -> Result<Pulling, PullRefused> {
    if let Some(running) = app.footage.pulling.lock().get(id) {
        let running = running.lock();
        if !running.finished {
            return Ok(running.clone());
        }
    }
    let Some(live) = app.store.get(id) else {
        return Err(PullRefused {
            status: 404,
            message: "No such project here.".to_owned(),
        });
    };
    let cache = app.store.cache_dir();
    let used: HashSet<&str> = live
        .project
        .clips
        .iter()
        .filter_map(|clip| clip.media_id())
        .collect();
    let mut wanted: Vec<(String, u64)> = Vec::new();
    for media in &live.project.media {
        let Some(cloud) = &media.cloud else {
            continue;
        };
        if !used.contains(media.id.as_str())
            || !valid_key(&cloud.original)
            || matches!(
                original_here(&cache, &cloud.original, cloud.size, false),
                Ok(Some(_))
            )
            || wanted.iter().any(|(key, _)| *key == cloud.original)
        {
            continue;
        }
        wanted.push((cloud.original.clone(), cloud.size));
    }
    let total = wanted
        .iter()
        .map(|(_, bytes)| *bytes)
        .fold(0u64, u64::saturating_add);
    crate::cache_cleanup::admit(
        app,
        &cache,
        total,
        "Bringing this project's footage here",
        "try again",
    )
    .map_err(|message| PullRefused {
        status: 507,
        message,
    })?;
    if !wanted.is_empty() && !app.cloud.enabled() {
        return Err(PullRefused {
            status: 409,
            message: "Sign in to Edit to bring footage from the cloud.".to_owned(),
        });
    }
    let warning = pull_floor_warning(app, &cache, total);
    if let (Some(warning), false) = (&warning, force) {
        return Err(PullRefused {
            status: 507,
            message: format!("{warning}. Free some space, or use --force to pull it anyway."),
        });
    }
    let state = Arc::new(Mutex::new(Pulling {
        total,
        done: 0,
        files: wanted.len(),
        error: None,
        finished: false,
        warning: warning.map(|warning| format!("{warning}.")),
    }));
    app.footage
        .pulling
        .lock()
        .insert(id.to_owned(), Arc::clone(&state));
    let answer = state.lock().clone();
    let (app, id) = (Arc::clone(app), id.to_owned());
    tokio::spawn(async move {
        let _ = crate::cloud_media::prefetch_project(&app, &id).await;
        for (key, bytes) in wanted {
            let at = local_path(&cache, &key);
            match crate::cloud_media::fetch_key(&app, &key, &at).await {
                Ok(()) => {
                    let (cache, key, at) = (cache.clone(), key.clone(), at.clone());
                    let _ = tokio::task::spawn_blocking(move || {
                        remember_local_original(&cache, &key, &at)
                    })
                    .await;
                    state.lock().done += bytes;
                }
                Err(why) => {
                    diag::warn("cloud", &format!("{id}: bringing its footage here: {why}"));
                    state.lock().error = Some(why);
                    break;
                }
            }
        }
        state.lock().finished = true;
        app.footage.forget();
    });
    Ok(answer)
}

/// The cloud's report of footage nobody uses.
pub async fn idle_report(app: &App, fresh: bool) -> Result<Value, String> {
    app.relay
        .json(
            reqwest::Method::POST,
            "/v1/cloud/r2/idle",
            Some(&json!({ "fresh": fresh })),
            "the footage report",
            Duration::from_secs(120),
        )
        .await
        .map_err(|error| error.message().to_owned())
}

/// Lets project `id`'s footage here go now (`edit footage evict`): `{freed, files, kept, held}`.
pub fn evict(app: &App, id: &str) -> Value {
    let ctx = crate::platform::cache_context(app);
    let ask = crate::cache_cleanup::CleanAsk {
        project: Some(id.to_owned()),
        ..Default::default()
    };
    let done = app.platform.cleaner.clean_now(&ctx, &ask, now_ms());
    app.footage.forget();
    json!({
        "freed": done.get("bytes").cloned().unwrap_or(json!(0)),
        "files": done.get("files").cloned().unwrap_or(json!(0)),
        "kept": done.get("kept").cloned().unwrap_or(Value::Null),
        "held": done.get("held").cloned().unwrap_or(json!([])),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gigabytes_said_as_bun_says_them() {
        assert_eq!(gb(1_500_000_000), "1.5");
        assert_eq!(gb(12_400_000_000), "12");
        assert_eq!(gb(-5), "0.0");
    }
}
