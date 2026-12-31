//! What Edit.app's window player reads the script page's recordings from (script/window_sources.ts): the page names
//! the addresses its cut plays from (`/api/script/scripts/<id>/proxy`, `…/files/<name>`), and each is answered with
//! the file behind it and what's in it (`{path, width, height, durationMs, fps, sound}`, read by `edit_engine::probe`
//! once a change), or left out when it isn't here; a preview only in the cloud is answered with this server's stream
//! of it, so the window plays it from the first picture. Only scripts the person may see are answered.
//!
//! A cloud preview downloads behind the stream if there is space. Concurrent asks share that download.

use crate::fields::Fields as _;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{json, Map, Value};

use super::store;
use crate::{diag, App};

/// What's in each file, by its path, size and time.
static PROBED: LazyLock<Mutex<HashMap<PathBuf, (String, Value)>>> = LazyLock::new(Mutex::default);
/// What's in each cloud preview's stream, by its cloud key.
static STREAMED: LazyLock<Mutex<HashMap<String, Value>>> = LazyLock::new(Mutex::default);

/// The script and the file an address of the page's player stands for: `(id, path, preview)`.
fn file_of(data: &Path, src: &str) -> Option<(String, PathBuf, bool)> {
    let path = src.split(['?', '#']).next().unwrap_or("");
    let path = path
        .find("/api/script/scripts/")
        .and_then(|at| path.get(at..))
        .unwrap_or(path);
    let path = super::decode(path);
    let rest = path.strip_prefix("/api/script/scripts/")?;
    let (id, tail) = rest.split_once('/')?;
    if !store::id_ok(id) {
        return None;
    }
    let dir = store::script_dir(data, id).ok()?;
    if tail == "proxy" {
        return Some((id.to_owned(), store::proxy_path(&dir), true));
    }
    let name = tail.strip_prefix("files/")?;
    let fine = !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|char| char.is_alphanumeric() || " _.()-".contains(char));
    fine.then(|| (id.to_owned(), dir.join(name), false))
}

fn source_of(path: &str, info: &edit_engine::probe::Info) -> Value {
    let video = info.first(edit_engine::probe::Kind::Video);
    let sound = info.first(edit_engine::probe::Kind::Audio).is_some();
    let fps = video
        .and_then(|one| {
            one.avg_frame_rate
                .value()
                .or_else(|| one.r_frame_rate.value())
        })
        .unwrap_or(0.0);
    json!({
        "path": path,
        "width": video.and_then(|one| one.width).unwrap_or(0),
        "height": video.and_then(|one| one.height).unwrap_or(0),
        "durationMs": (info.format.duration.unwrap_or(0.0) * 1000.0).round(),
        "fps": fps,
        "sound": sound || video.is_none(),
    })
}

async fn probe(path: &str) -> Result<edit_engine::probe::Info, String> {
    let owned = PathBuf::from(path);
    crate::blocking(move || edit_engine::probe::info_within(&owned, Duration::from_secs(60)))
        .await?
}

async fn describe(path: &Path) -> Result<Value, String> {
    let meta = std::fs::metadata(path).map_err(|error| error.to_string())?;
    let stamp = format!("{}-{:?}", meta.len(), meta.modified().ok());
    if let Some((kept, source)) = PROBED.lock().get(path) {
        if *kept == stamp {
            return Ok(source.clone());
        }
    }
    let shown = path.to_string_lossy().into_owned();
    let source = source_of(&shown, &probe(&shown).await?);
    PROBED
        .lock()
        .insert(path.to_path_buf(), (stamp, source.clone()));
    Ok(source)
}

/// A script's preview in the cloud as this server's stream of it; `None` when the cloud has none.
async fn stream(app: &App, data: &Path, id: &str) -> Result<Option<Value>, String> {
    let Some(kept) = app
        .script
        .sync
        .file_key(data, id, "proxy.mp4")
        .filter(|kept| !kept.key.is_empty())
    else {
        return Ok(None);
    };
    let token = app.api_token.as_ref().map_or_else(String::new, |token| {
        format!("?token={}", super::encode(token))
    });
    let url = format!(
        "http://127.0.0.1:{}/api/script/scripts/{id}/proxy{token}",
        app.port()
    );
    if let Some(known) = STREAMED.lock().get(&kept.key) {
        if known.text("path") == url {
            return Ok(Some(known.clone()));
        }
    }
    // Probe errors can contain the URL including this server's private token.
    let source = source_of(
        &url,
        &probe(&url)
            .await
            .map_err(|_| "stream metadata unavailable")?,
    );
    STREAMED.lock().insert(kept.key, source.clone());
    Ok(Some(source))
}

const RETRY_MS: u64 = 10 * 60_000;
static FETCHES: LazyLock<Mutex<Fetches>> = LazyLock::new(Mutex::default);
#[derive(Default)]
struct Fetches {
    active: HashMap<PathBuf, u64>,
    wait: HashMap<PathBuf, u64>,
}
#[derive(Debug, PartialEq)]
enum Action {
    Start,
    Coming,
    Wait,
}
impl Fetches {
    fn reserve(&mut self, path: &Path, size: u64, now: u64, room: impl FnOnce() -> u64) -> Action {
        if self.active.contains_key(path) {
            return Action::Coming;
        }
        self.wait.retain(|_, until| *until > now);
        if self.wait.contains_key(path) {
            return Action::Wait;
        }
        let reserved = self
            .active
            .values()
            .copied()
            .fold(0u64, u64::saturating_add);
        if size > room().saturating_sub(reserved) {
            self.wait
                .insert(path.to_owned(), now.saturating_add(RETRY_MS));
            return Action::Wait;
        }
        self.active.insert(path.to_owned(), size);
        Action::Start
    }
}
struct Fetch(PathBuf);
impl Drop for Fetch {
    fn drop(&mut self) {
        FETCHES.lock().active.remove(&self.0);
    }
}

fn bring(app: &Arc<App>, data: &Path, id: &str, path: &Path) -> bool {
    let Some(kept) = app
        .script
        .sync
        .file_key(data, id, "proxy.mp4")
        .filter(|f| !f.key.is_empty())
    else {
        return false;
    };
    let action = FETCHES
        .lock()
        .reserve(path, kept.size, crate::files::now_ms(), || {
            let free = crate::cache_cleanup::free_bytes(&app.store.cache_dir());
            super::storage::over_budget(app, free)
                .saturating_neg()
                .max(0) as u64
        });
    if action != Action::Start {
        return action == Action::Coming;
    }
    let guard = Fetch(path.to_owned());
    let (app, data, id) = (app.clone(), data.to_owned(), id.to_owned());
    tokio::spawn(async move {
        if super::cloud::fetch_file(&app, &data, &id, "proxy.mp4")
            .await
            .is_err()
        {
            FETCHES.lock().wait.insert(
                guard.0.clone(),
                crate::files::now_ms().saturating_add(RETRY_MS),
            );
            diag::warn!(
                "script",
                "{}: the preview download failed. The player will keep streaming.",
                id.chars().take(8).collect::<String>()
            );
        }
        drop(guard);
    });
    true
}

/// A script's preview as a file or address to read, with what's in it: this computer's, else the stream of the cloud's
/// (the whole of one can be gigabytes, for a stretch of a minute). `None` when there's neither.
pub async fn preview(app: &App, data: &Path, id: &str) -> Result<Option<Value>, String> {
    let path = store::proxy_path(&store::script_dir(data, id).map_err(|error| error.message)?);
    if path.is_file() {
        return describe(&path).await.map(Some);
    }
    stream(app, data, id).await
}

/// Each of `srcs` as the file the window's player reads instead, for the scripts `readable` lets this person see.
pub async fn sources(app: &Arc<App>, srcs: &[String], readable: impl Fn(&str) -> bool) -> Value {
    let data = super::data_of(app);
    let mut out = Map::new();
    let mut coming = vec![];
    let mut seen: Vec<&String> = Vec::new();
    for src in srcs {
        if seen.contains(&src) {
            continue;
        }
        seen.push(src);
        let Some((id, path, preview)) = file_of(&data, src) else {
            continue;
        };
        if !readable(&id) {
            continue;
        }
        if path.is_file() {
            match describe(&path).await {
                Ok(source) => {
                    out.insert(src.clone(), source);
                }
                Err(error) => diag::warn!(
                    "script",
                    "{}: {} can't be read for the window's player: {error}",
                    id.chars().take(8).collect::<String>(),
                    path.display()
                ),
            }
        } else if preview {
            match stream(app, &data, &id).await {
                Ok(Some(source)) => {
                    out.insert(src.clone(), source);
                }
                Ok(None) => {}
                Err(error) => diag::warn!("script", "{}: its preview in the cloud can't be read through this server for the window's player: {error}", id.chars().take(8).collect::<String>()),
            }
            if bring(app, &data, &id, &path) {
                coming.push(src)
            }
        }
    }
    json!({"cache": app.store.cache_dir(), "sources": out, "coming": coming})
}

#[test]
fn previews_share_one_fetch_and_reserve_space_until_done() {
    let mut fetches = Fetches::default();
    let a = Path::new("a");
    let b = Path::new("b");
    assert_eq!(fetches.reserve(a, 5000, 1, || 8000), Action::Start);
    assert_eq!(fetches.reserve(a, 5000, 2, || 0), Action::Coming);
    assert_eq!(fetches.reserve(b, 5000, 3, || 8000), Action::Wait);
    fetches.active.remove(a);
    assert_eq!(fetches.reserve(b, 5000, 4, || 8000), Action::Wait);
    assert_eq!(
        fetches.reserve(b, 5000, 3 + RETRY_MS, || 8000),
        Action::Start
    );
}
