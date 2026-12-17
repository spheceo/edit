//! The folders the picker browses on the machine running Edit (folders.ts), a new folder made where someone is, and
//! macOS's Files and Folders settings:
//!
//!   GET  /api/fs?path=&ext=     {entries: [{name, path, dir, size}], parent, path, places}: folders first, then media
//!                               (or, with `ext=txt,md`, files with those extensions: Script mode's text sources)
//!   POST /api/fs/folder         {path, name} → {path}: a new folder inside this person's home; 409 when it's there
//!   POST /api/fs/privacy        {ok}: macOS's Files and Folders settings opened (400 anywhere else)
//!
//! The places are Finder's folders in this person's home, then Home, then each drive plugged in (`drive: true`):
//! `/Volumes/*` on a Mac but the startup disk, `/media/<user>/*` and `/run/media/<user>/*` on Linux. So an export can go
//! straight to an external drive, and a new folder can be made on one.
//!
//! A folder Edit may not open is its own answer, a 403 with `refused` ("privacy" | "permission") and where the picker
//! is (`path`, `parent`, `places`), never an empty or missing folder: on a Mac, Desktop, Documents and Downloads are
//! kept from an app until the person allows it (TCC answers EPERM), and the picker stays on the folder and says so.

use std::path::{Path as FilePath, PathBuf};
use std::sync::Arc;

use axum::extract::{RawQuery, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::files::expand_home;
use crate::http::body::Body;
use crate::http::error::{bad, not_found, ApiError};
use crate::http::host::query_param;
use crate::media::is_media_path;
use crate::routes::blocking;
use crate::App;

/// The places down the picker's side, in Finder's order, then Home.
const PLACES: [&str; 7] = [
    "Desktop",
    "Documents",
    "Downloads",
    "Movies",
    "Videos",
    "Music",
    "Pictures",
];

/// macOS's Files and Folders settings.
const PRIVACY_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_FilesAndFolders";

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/fs", get(browse))
        .route("/api/fs/folder", post(new_folder))
        .route("/api/fs/privacy", post(privacy_settings))
}

/// Why a folder can't be opened: macOS's privacy settings keep it from Edit, or its permissions do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Privacy,
    Permission,
}

impl Refusal {
    fn word(self) -> &'static str {
        match self {
            Self::Privacy => "privacy",
            Self::Permission => "permission",
        }
    }
}

/// The refusal an error is, or `None` when it's something else. EPERM on a Mac is TCC's answer.
pub fn refusal(error: &std::io::Error, mac: bool) -> Option<Refusal> {
    match error.raw_os_error() {
        Some(libc::EPERM) => Some(if mac {
            Refusal::Privacy
        } else {
            Refusal::Permission
        }),
        Some(libc::EACCES) => Some(Refusal::Permission),
        _ => None,
    }
}

fn refusal_here(error: &std::io::Error) -> Option<Refusal> {
    refusal(error, cfg!(target_os = "macos"))
}

/// This person's home (`$HOME`, else `/`).
fn home() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(home) if !home.is_empty() => PathBuf::from(home),
        _ => PathBuf::from("/"),
    }
}

fn shown(path: &FilePath) -> String {
    path.to_string_lossy().into_owned()
}

/// Where drives are mounted here: `/Volumes` on a Mac, the desktop's own mount folders on Linux.
fn drive_roots() -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        return vec![PathBuf::from("/Volumes")];
    }
    let user = std::env::var("USER")
        .ok()
        .filter(|user| !user.is_empty())
        .or_else(|| {
            home()
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    if user.is_empty() {
        return Vec::new();
    }
    vec![
        PathBuf::from("/media").join(&user),
        PathBuf::from("/run/media").join(&user),
    ]
}

/// The drives mounted in `roots`, by name: each folder there but hidden ones, macOS's own (`com.apple.…`), and the
/// startup disk (`/Volumes/Macintosh HD` is a link to `/`).
fn drives_in(roots: &[PathBuf]) -> Vec<Value> {
    let mut found: Vec<(String, String)> = Vec::new();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name.starts_with("com.apple.") {
                continue;
            }
            let path = root.join(&name);
            if !std::fs::metadata(&path).is_ok_and(|meta| meta.is_dir()) {
                continue;
            }
            if std::fs::canonicalize(&path).is_ok_and(|real| real == FilePath::new("/")) {
                continue;
            }
            found.push((name, shown(&path)));
        }
    }
    found.sort_by_key(|(name, _)| name.to_lowercase());
    found
        .into_iter()
        .map(|(name, path)| json!({ "name": name, "path": path, "drive": true }))
        .collect()
}

/// The drives plugged in here.
fn drives() -> Vec<Value> {
    drives_in(&drive_roots())
}

/// The places on this machine, then Home, then the drives plugged in.
fn places() -> Vec<Value> {
    let at = home();
    let mut found: Vec<Value> = PLACES
        .iter()
        .filter_map(|name| {
            let path = at.join(name);
            // The folder itself, not what's in it: macOS lets anyone see Documents is there.
            std::fs::metadata(&path)
                .is_ok_and(|meta| meta.is_dir())
                .then(|| json!({ "name": name, "path": shown(&path) }))
        })
        .collect();
    found.push(json!({ "name": "Home", "path": shown(&at) }));
    found.extend(drives());
    found
}

/// The folder above `dir` (`None` at the top).
fn above(dir: &FilePath) -> Option<String> {
    dir.parent().map(shown).filter(|parent| !parent.is_empty())
}

/// Why a look or a new folder failed: a folder Edit may not open (where the picker is), or a refusal of its own.
enum Failure {
    Refused(Refusal, PathBuf),
    Api(ApiError),
}

impl From<ApiError> for Failure {
    fn from(error: ApiError) -> Self {
        Self::Api(error)
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        match self {
            Self::Refused(how, dir) => refused(how, &dir),
            Self::Api(error) => error.into_response(),
        }
    }
}

/// A 403 that also carries where the picker is, so it can stay there.
fn refused(how: Refusal, dir: &FilePath) -> Response {
    let name = if dir == home() {
        "your home folder".to_owned()
    } else {
        dir.file_name()
            .map_or_else(|| shown(dir), |name| name.to_string_lossy().into_owned())
    };
    let message = match how {
        Refusal::Privacy => format!("macOS hasn't let Edit open {name}"),
        Refusal::Permission => format!("Edit isn't allowed to open {name}"),
    };
    (
        StatusCode::FORBIDDEN,
        Json(json!({
            "error": message,
            "refused": how.word(),
            "path": shown(dir),
            "parent": above(dir),
            "places": places(),
        })),
    )
        .into_response()
}

/// The real path of a folder that's there; refused or missing are their own answers.
fn real_folder(given: &FilePath) -> Result<PathBuf, Failure> {
    std::fs::canonicalize(given).map_err(|error| match refusal_here(&error) {
        Some(how) => Failure::Refused(how, given.to_path_buf()),
        None => Failure::Api(not_found("folder not found")),
    })
}

/// What `/api/fs` lists in `dir`: folders first, then the files wanted, each by name without case.
fn listing(dir: &FilePath, wanted: Option<&[String]>) -> Result<Vec<Value>, Failure> {
    let names = std::fs::read_dir(dir).map_err(|error| match refusal_here(&error) {
        Some(how) => Failure::Refused(how, dir.to_path_buf()),
        None => Failure::Api(bad(error.to_string())),
    })?;
    let mut entries: Vec<(bool, String, Value)> = Vec::new();
    for entry in names.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = dir.join(&name);
        // Followed through links, as stat does.
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let is_dir = meta.is_dir();
        let keep = is_dir
            || match wanted {
                None => is_media_path(&path),
                Some(wanted) => {
                    let ext = path
                        .extension()
                        .map(|ext| ext.to_string_lossy().to_lowercase())
                        .unwrap_or_default();
                    wanted.contains(&ext)
                }
            };
        if !keep {
            continue;
        }
        entries.push((
            is_dir,
            name.to_lowercase(),
            json!({ "name": name, "path": shown(&path), "dir": is_dir, "size": meta.len() }),
        ));
    }
    entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Ok(entries.into_iter().map(|(_, _, value)| value).collect())
}

async fn browse(RawQuery(query): RawQuery) -> Response {
    let query = query.unwrap_or_default();
    let asked = query_param(&query, "path").filter(|path| !path.is_empty());
    // `ext=txt,md`: files with these extensions instead of media.
    let wanted: Option<Vec<String>> = query_param(&query, "ext").map(|ext| {
        ext.split(',')
            .map(|one| one.trim().to_lowercase())
            .filter(|one| !one.is_empty())
            .collect()
    });
    // A first look into Documents waits on macOS asking the person: off the async workers.
    let answer = blocking(move || {
        let given = asked.map_or_else(home, |path| expand_home(&path));
        let dir = real_folder(&given)?;
        let entries = listing(&dir, wanted.as_deref())?;
        Ok::<Value, Failure>(json!({
            "entries": entries,
            "parent": above(&dir),
            "path": shown(&dir),
            "places": places(),
        }))
    })
    .await;
    match answer {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(failure)) => failure.into_response(),
        Err(error) => error.into_response(),
    }
}

/// Why `name` can't be a folder's name, or `None` when it can.
pub fn bad_folder_name(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return Some("Name the folder first");
    }
    if name.starts_with('.') {
        return Some("A folder's name can't start with a dot");
    }
    if name.contains('/') || name.contains(':') {
        return Some("A folder's name can't have / or : in it");
    }
    if name
        .chars()
        .any(|char| char <= '\u{1f}' || char == '\u{7f}')
    {
        return Some("That name has characters a folder can't have");
    }
    if name.len() > 255 {
        return Some("That name is too long");
    }
    None
}

/// A new folder `name` in `path`, inside this person's home or on a drive plugged in: its real path.
async fn new_folder(State(_app): State<Arc<App>>, request: Request) -> Response {
    let body = match Body::read(request).await {
        Ok(body) => body,
        Err(error) => return error.into_response(),
    };
    let (Some(Value::String(path)), Some(Value::String(name))) = (
        body.value("path").ok().flatten(),
        body.value("name").ok().flatten(),
    ) else {
        return bad("path and name are required").into_response();
    };
    let answer = blocking(move || {
        let name = nfc(name.trim());
        if let Some(why) = bad_folder_name(&name) {
            return Err(Failure::Api(bad(why)));
        }
        let place = real_folder(&expand_home(&path))?;
        let mine = real_folder(&home())?;
        let on_drive = drives()
            .iter()
            .filter_map(|drive| drive["path"].as_str())
            .any(|drive| std::fs::canonicalize(drive).is_ok_and(|drive| place.starts_with(drive)));
        let inside =
            place == mine || mine == FilePath::new("/") || place.starts_with(&mine) || on_drive;
        if !inside {
            return Err(Failure::Api(bad(
                "New folders go inside your home folder or on a drive",
            )));
        }
        let made = place.join(&name);
        if let Err(error) = std::fs::create_dir(&made) {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                let folder = std::fs::metadata(&made).is_ok_and(|meta| meta.is_dir());
                return Err(Failure::Api(ApiError::new(
                    StatusCode::CONFLICT,
                    format!(
                        "There's already {} called “{name}” here",
                        if folder { "a folder" } else { "a file" }
                    ),
                )));
            }
            return Err(match refusal_here(&error) {
                Some(how) => Failure::Refused(how, place),
                None => Failure::Api(bad(error.to_string())),
            });
        }
        let real = std::fs::canonicalize(&made).unwrap_or(made);
        Ok(json!({ "path": shown(&real) }))
    })
    .await;
    match answer {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(failure)) => failure.into_response(),
        Err(error) => error.into_response(),
    }
}

/// Text in Unicode's composed form for the few letters a Mac's keyboard sends decomposed (é as e + ́): a folder named
/// on one Mac is found by the same name on another. Only the common Latin accents; anything else is kept as given.
fn nfc(text: &str) -> String {
    const MARKS: [(char, &str, &str); 5] = [
        ('\u{301}', "aeiouyAEIOUY", "áéíóúýÁÉÍÓÚÝ"),
        ('\u{300}', "aeiouAEIOU", "àèìòùÀÈÌÒÙ"),
        ('\u{308}', "aeiouyAEIOUY", "äëïöüÿÄËÏÖÜŸ"),
        ('\u{302}', "aeiouAEIOU", "âêîôûÂÊÎÔÛ"),
        ('\u{303}', "anoANO", "ãñõÃÑÕ"),
    ];
    let mut out: Vec<char> = Vec::with_capacity(text.len());
    for char in text.chars() {
        let composed = MARKS.iter().find_map(|(mark, bases, made)| {
            if char != *mark {
                return None;
            }
            let base = *out.last()?;
            let at = bases.chars().position(|one| one == base)?;
            made.chars().nth(at)
        });
        match composed {
            Some(made) => {
                out.pop();
                out.push(made);
            }
            None => out.push(char),
        }
    }
    out.into_iter().collect()
}

async fn privacy_settings() -> Response {
    if !cfg!(target_os = "macos") {
        return bad("Only a Mac has these settings").into_response();
    }
    let opened = tokio::process::Command::new("open")
        .arg(PRIVACY_SETTINGS)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
        .is_ok_and(|status| status.success());
    if !opened {
        return bad("macOS didn't open its settings. Open System Settings → Privacy & Security → Files and Folders").into_response();
    }
    Json(json!({ "ok": true })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_read_as_macos_and_linux_say_them() {
        let eperm = std::io::Error::from_raw_os_error(libc::EPERM);
        let eacces = std::io::Error::from_raw_os_error(libc::EACCES);
        let enoent = std::io::Error::from_raw_os_error(libc::ENOENT);
        assert_eq!(refusal(&eperm, true), Some(Refusal::Privacy));
        assert_eq!(refusal(&eperm, false), Some(Refusal::Permission));
        assert_eq!(refusal(&eacces, true), Some(Refusal::Permission));
        assert_eq!(refusal(&enoent, true), None);
    }

    #[test]
    fn folder_names_are_checked_as_finder_would() {
        assert_eq!(bad_folder_name(""), Some("Name the folder first"));
        assert_eq!(
            bad_folder_name(".hidden"),
            Some("A folder's name can't start with a dot")
        );
        assert_eq!(
            bad_folder_name("a/b"),
            Some("A folder's name can't have / or : in it")
        );
        assert_eq!(
            bad_folder_name("a\u{7}b"),
            Some("That name has characters a folder can't have")
        );
        assert_eq!(
            bad_folder_name(&"x".repeat(256)),
            Some("That name is too long")
        );
        assert_eq!(bad_folder_name("Case files"), None);
        assert_eq!(nfc("Cafe\u{301}"), "Café");
    }

    #[test]
    fn drives_are_each_folder_where_they_mount_but_hidden_ones_and_the_startup_disk() {
        let volumes = tempfile::tempdir().unwrap();
        for name in [
            "Samsung T7",
            "archive",
            ".Trashes",
            "com.apple.TimeMachine.localsnapshots",
        ] {
            std::fs::create_dir(volumes.path().join(name)).unwrap();
        }
        std::fs::write(volumes.path().join("notes.txt"), b"").unwrap();
        std::os::unix::fs::symlink("/", volumes.path().join("Macintosh HD")).unwrap();
        let missing = volumes.path().join("nothing here");
        let found = drives_in(&[volumes.path().to_path_buf(), missing]);
        let names: Vec<&str> = found
            .iter()
            .map(|one| one["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["archive", "Samsung T7"]);
        assert_eq!(found[1]["path"], shown(&volumes.path().join("Samsung T7")));
        assert_eq!(found[1]["drive"], true);
    }

    #[test]
    fn the_top_has_nothing_above() {
        assert_eq!(above(FilePath::new("/")), None);
        assert_eq!(above(FilePath::new("/home")), Some("/".to_owned()));
    }
}
