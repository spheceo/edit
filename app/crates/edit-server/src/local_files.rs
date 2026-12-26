//! Files on the computer running Edit, as the person sees them there (local_files.ts; Sphe, Nov 4: a teammate
//! clicked "Download export" in the desktop app again and again and couldn't tell where it went). The window is a
//! page onto this computer's server, so a browser download there is a second copy dropped somewhere unseen. Here
//! instead what the page makes (a thumbnail, a frame) is saved into Downloads by the server, and the page says where
//! with a Show in Finder:
//!
//!   POST /api/files/save?name=     the body (up to 100 MiB) saved into ~/Downloads under a free name → {path}
//!   POST /api/files/reveal         {path} → {ok}: a file Edit made here (saved, exported, or one Settings → Storage
//!                                  lists) shown in Finder or the desktop's file manager; 404 for any other path
//!
//! Exports copied to a folder (`/api/exports/copy`, routes/exports.rs) are remembered here too, so they can be shown.

use std::collections::HashSet;
use std::path::{Path as FilePath, PathBuf};
use std::sync::{Arc, LazyLock};

use axum::extract::{RawQuery, Request, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use parking_lot::Mutex;
use serde_json::json;

use crate::export_capacity::THIS_MACHINE;
use crate::files::user_home;
use crate::http::body::Body;
use crate::http::error::{bad, not_found, ApiError, ApiResult};
use crate::http::host::query_param;
use crate::routes::blocking;
use crate::App;

/// The most a saved file may be.
pub const SAVE_LIMIT: usize = 100 * 1024 * 1024;

/// Shows a file in the file manager (tests put a stand-in here; nothing is opened on the machine running them).
pub type Revealer = Arc<dyn Fn(&FilePath) -> Result<(), String> + Send + Sync>;

/// Files this server saved for the person (Downloads, copies of exports): theirs to reveal.
static SAVED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
static REVEALER: LazyLock<Mutex<Option<Revealer>>> = LazyLock::new(|| Mutex::new(None));

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/files/save", post(save))
        .route("/api/files/reveal", post(reveal_route))
}

/// A file made for the person here, which they may now reveal.
pub fn remember(path: &FilePath) {
    SAVED.lock().insert(path.to_string_lossy().into_owned());
}

fn remembered(path: &str) -> bool {
    SAVED.lock().contains(path)
}

/// Shows files with `revealer` from now on instead of the file manager (tests).
pub fn use_revealer(revealer: Option<Revealer>) {
    *REVEALER.lock() = revealer;
}

/// A free name for `name` in `folder`: "name.png", then "name (2).png"…
pub fn free_path(folder: &FilePath, name: &str) -> PathBuf {
    let clean: String = name
        .chars()
        .map(|char| if "/\\:\0".contains(char) { ' ' } else { char })
        .collect();
    let clean = clean.trim();
    let clean = if clean.is_empty() { "file" } else { clean };
    let (stem, ext) = match clean.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, Some(ext)),
        _ => (clean, None),
    };
    (1..)
        .map(|n| {
            let numbered = if n == 1 {
                stem.to_owned()
            } else {
                format!("{stem} ({n})")
            };
            folder.join(match ext {
                Some(ext) => format!("{numbered}.{ext}"),
                None => numbered,
            })
        })
        .find(|candidate| !candidate.exists())
        .unwrap_or_else(|| folder.join(clean))
}

/// Saves bytes the page made into the person's Downloads: the path.
pub fn save_to_downloads(name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    let folder = user_home().join("Downloads");
    std::fs::create_dir_all(&folder)?;
    let path = free_path(&folder, name);
    std::fs::write(&path, bytes)?;
    remember(&path);
    Ok(path)
}

/// Moves a file made here into the person's Downloads as `name`: the path.
pub fn keep_in_downloads(name: &str, from: &FilePath) -> std::io::Result<PathBuf> {
    let folder = user_home().join("Downloads");
    std::fs::create_dir_all(&folder)?;
    let path = free_path(&folder, name);
    // Another disk's can't be renamed across.
    if std::fs::rename(from, &path).is_err() {
        std::fs::copy(from, &path)?;
    }
    remember(&path);
    Ok(path)
}

/// Shows `path` in Finder (or the file manager) on this machine. On Linux the desktop's file manager is asked over
/// D-Bus to show it selected (GNOME's Files, Dolphin and the rest answer `org.freedesktop.FileManager1`), else its
/// folder is opened.
pub async fn reveal(path: &FilePath) -> Result<(), String> {
    let stand_in = REVEALER.lock().clone();
    if let Some(revealer) = stand_in {
        return revealer(path);
    }
    async fn ran(program: &str, args: &[String]) -> bool {
        tokio::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await
            .is_ok_and(|status| status.success())
    }
    let shown = path.to_string_lossy().into_owned();
    if cfg!(target_os = "macos") {
        if ran("open", &["-R".to_owned(), shown]).await {
            return Ok(());
        }
    } else {
        let uri = format!(
            "file://{}",
            shown.split('/').map(uri_part).collect::<Vec<_>>().join("/")
        );
        let item = format!("['{}']", uri.replace('\'', "%27"));
        let args: Vec<String> = [
            "call",
            "--session",
            "--dest",
            "org.freedesktop.FileManager1",
            "--object-path",
            "/org/freedesktop/FileManager1",
            "--method",
            "org.freedesktop.FileManager1.ShowItems",
            &item,
            "",
        ]
        .iter()
        .map(|one| (*one).to_owned())
        .collect();
        if ran("gdbus", &args).await {
            return Ok(());
        }
        let folder = path.parent().map_or_else(
            || shown.clone(),
            |parent| parent.to_string_lossy().into_owned(),
        );
        if ran("xdg-open", &[folder]).await {
            return Ok(());
        }
    }
    Err("couldn't open a file browser on this machine".to_owned())
}

/// `encodeURIComponent` for one part of a path.
fn uri_part(part: &str) -> String {
    let mut out = String::new();
    for byte in part.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

async fn save(RawQuery(query): RawQuery, request: Request) -> ApiResult<Response> {
    let name = query_param(query.as_deref().unwrap_or(""), "name").unwrap_or_default();
    if name.trim().is_empty() {
        return Err(bad("name is required"));
    }
    let too_big = || {
        ApiError::plain(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Failed to buffer the request body: length limit exceeded",
        )
    };
    let declared = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if declared.is_some_and(|length| length > SAVE_LIMIT) {
        return Err(too_big());
    }
    let bytes = axum::body::to_bytes(request.into_body(), SAVE_LIMIT)
        .await
        .map_err(|_| too_big())?;
    let path = blocking(move || save_to_downloads(&name, &bytes))
        .await?
        .map_err(|error| bad(error.to_string()))?;
    Ok(Json(json!({ "path": path.to_string_lossy() })).into_response())
}

/// Whether `path` is a file Edit made here: saved for the person, one of its exports, or one Settings → Storage lists.
pub fn known(app: &App, path: &str) -> bool {
    remembered(path)
        || app.exports.exported(app.store.home(), path)
        || crate::routes::exports::stored_paths(app)
            .iter()
            .any(|one| one == path)
}

async fn reveal_route(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let Some(serde_json::Value::String(path)) = body.value("path")? else {
        return Err(bad("path is required"));
    };
    if path.is_empty() {
        return Err(bad("path is required"));
    }
    let checked = path.clone();
    let found = blocking(move || known(&app, &checked) && FilePath::new(&checked).exists()).await?;
    if !found {
        return Err(not_found(format!("not a file Edit made on {THIS_MACHINE}")));
    }
    reveal(FilePath::new(&path)).await.map_err(bad)?;
    Ok(Json(json!({ "ok": true })).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_names_count_up() {
        let dir = tempfile::tempdir().unwrap();
        let first = free_path(dir.path(), "frame.png");
        assert_eq!(first, dir.path().join("frame.png"));
        std::fs::write(&first, b"x").unwrap();
        assert_eq!(
            free_path(dir.path(), "frame.png"),
            dir.path().join("frame (2).png")
        );
        assert_eq!(free_path(dir.path(), "a/b:c"), dir.path().join("a b c"));
        assert_eq!(free_path(dir.path(), "  "), dir.path().join("file"));
    }

    #[test]
    fn uri_parts_are_encoded_as_the_page_encodes_them() {
        assert_eq!(uri_part("Case 1 (final).mp4"), "Case%201%20(final).mp4");
        assert_eq!(uri_part("é"), "%C3%A9");
    }
}
