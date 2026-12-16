//! What Edit.app's window player reads the script page's recordings from (script/window_sources.ts): the page names
//! the addresses its cut plays from (`/api/script/scripts/<id>/proxy`, `…/files/<name>`), and each is answered with
//! the file behind it and what's in it (`{path, width, height, durationMs, fps, sound}`, read by `edit_engine::probe`
//! once a change), or left out when it isn't here; a preview only in the cloud is answered with this server's stream
//! of it, so the window plays it from the first picture. Only scripts the person may see are answered.
//!
//! Not here (yet): a cloud preview brought down whole behind the ask (`coming` stays empty: the stream is read).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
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
    tokio::task::spawn_blocking(move || {
        edit_engine::probe::info_within(&owned, Duration::from_secs(60))
    })
    .await
    .map_err(|error| error.to_string())?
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
    if let Some(known) = STREAMED.lock().get(&kept.key) {
        return Ok(Some(known.clone()));
    }
    let token = app.api_token.as_ref().map_or_else(String::new, |token| {
        format!("?token={}", super::encode(token))
    });
    let url = format!(
        "http://127.0.0.1:{}/api/script/scripts/{id}/proxy{token}",
        app.port()
    );
    let source = source_of(&url, &probe(&url).await?);
    STREAMED.lock().insert(kept.key, source.clone());
    Ok(Some(source))
}

/// Each of `srcs` as the file the window's player reads instead, for the scripts `readable` lets this person see.
pub async fn sources(app: &App, srcs: &[String], readable: impl Fn(&str) -> bool) -> Value {
    let data = super::data_of(app);
    let mut out = Map::new();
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
                Err(error) => diag::warn(
                    "script",
                    &format!(
                        "{}: {} can't be read for the window's player: {error}",
                        id.chars().take(8).collect::<String>(),
                        path.display()
                    ),
                ),
            }
        } else if preview {
            match stream(app, &data, &id).await {
                Ok(Some(source)) => {
                    out.insert(src.clone(), source);
                }
                Ok(None) => {}
                Err(error) => diag::warn(
                    "script",
                    &format!("{}: its preview in the cloud can't be read through this server for the window's player: {error}", id.chars().take(8).collect::<String>()),
                ),
            }
        }
    }
    json!({"cache": app.store.cache_dir(), "sources": out, "coming": []})
}
