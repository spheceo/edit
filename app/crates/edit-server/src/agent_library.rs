//! Edit's library (agent_library.ts): what the agent makes and is taught, kept by the team rather than one computer,
//! every save a numbered version beside the others with one in use.
//!
//! ```text
//! effect:<project>/<name>   a project's coded effect: its folder's files at each settled version
//! template:<name>           an effect every project can start from (a teacher's to change)
//! sound:<name>              a sound effect every project can start from (a teacher's): code, or an audio file
//! skill:<name>              something the agent was told to remember (a teacher's)
//! font:<name>               a font fetched for one project, kept for every one
//! <kind>:@<place>/<name>    a channel lane's own item (`own_key`)
//! ```
//!
//! The versions and pointers are mamagi's (`edit:listLibrary`, `edit:libraryVersions`, `edit:libraryVersion`,
//! `edit:saveLibraryVersion`, `edit:setLibraryCurrent`, `edit:archiveLibrary`), the files R2's, each once by its
//! content (`edit/library/sha256/<hex>`), all through the relay. Nothing here happens signed out.
//!
//! Turn scopes carry the source project through an async tool call. The
//! lessons and add-ons read for a turn are held in skills.rs.

use std::path::{Component, Path};
use std::sync::Arc;

use futures_util::{stream, StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::App;

/// An item's kind.
pub const KINDS: [&str; 5] = ["effect", "template", "sound", "skill", "font"];

/// One of a version's files: its path inside the folder and its content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    pub path: String,
    pub sha256: String,
    pub size: u64,
}

/// Who kept a version, as mamagi says.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct By {
    pub name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KeptFrom {
    pub id: String,
    pub name: String,
}
impl KeptFrom {
    pub fn new(id: &str, name: &str) -> Self {
        Self {
            id: id.chars().take(80).collect(),
            name: name.chars().take(200).collect(),
        }
    }
}

tokio::task_local! {
    pub(crate) static KEPT_FROM: Option<KeptFrom>;
}

pub(crate) fn note_project(args: &mut Value) {
    if let (Some(fields), Ok(Some(project))) =
        (args.as_object_mut(), KEPT_FROM.try_with(Clone::clone))
    {
        fields.insert("project".into(), json!(project));
    }
}

/// An item in the library.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub key: String,
    pub kind: String,
    #[serde(default)]
    pub project_id: Option<String>,
    pub name: String,
    pub current: u64,
    pub latest: u64,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub brief: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub at: f64,
    #[serde(default)]
    pub by: Option<By>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<KeptFrom>,
}

/// Where a version came from (another item's version).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct From {
    pub key: String,
    pub n: u64,
}

/// One of an item's versions.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Version {
    pub key: String,
    pub n: u64,
    #[serde(default)]
    pub files: Option<Vec<File>>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub from: Option<From>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub at: f64,
    #[serde(default)]
    pub by: Option<By>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<KeptFrom>,
}

/// A version and its item (`edit:libraryVersion`).
#[derive(Clone, Debug, Deserialize)]
pub struct Found {
    pub item: Item,
    pub version: Version,
}

pub fn effect_key(project: &str, name: &str) -> String {
    format!("effect:{project}/{name}")
}

/// A place's own item of a kind (a channel lane's): `<kind>:@<place>/<name>`.
pub fn own_key(kind: &str, place: &str, name: &str) -> String {
    format!("{kind}:@{place}/{name}")
}

/// The place an item's key makes it its own, or None (Edit's shared library).
pub fn own_place_of(key: &str) -> Option<&str> {
    let (kind, rest) = key.split_once(":@")?;
    if kind.is_empty() || !kind.bytes().all(|byte| byte.is_ascii_lowercase()) {
        return None;
    }
    let (place, _) = rest.split_once('/')?;
    crate::effects::valid_name(place).then_some(place)
}

pub fn template_key(name: &str) -> String {
    format!("template:{name}")
}

pub fn sound_key(name: &str) -> String {
    format!("sound:{name}")
}

pub fn skill_key(name: &str) -> String {
    format!("skill:{name}")
}

pub fn font_key(name: &str) -> String {
    format!("font:{name}")
}

/// The one skill every agent has: Edit's own, never put away.
pub const GLOBAL: &str = "global";

/// Where a library file of `sha256` is kept in R2.
pub fn file_key(sha256: &str) -> String {
    format!("edit/library/sha256/{sha256}")
}

/// An effect's files Edit makes again from the timeline, never kept in the cloud.
const REMADE: [&str; 1] = ["beneath.mp4"];

/// Whether the library is there: signed in, so the cloud is.
pub fn enabled(app: &App) -> bool {
    app.cloud.enabled()
}

fn failed(error: impl std::fmt::Display) -> String {
    error.to_string()
}

async fn query<T: serde::de::DeserializeOwned>(
    app: &App,
    path: &str,
    args: Value,
) -> Result<T, String> {
    let answer = app
        .cloud
        .query(path, &args)
        .await
        .map_err(|error| error.message())?;
    serde_json::from_value(answer)
        .map_err(|error| format!("{path} answered what Edit can't read: {error}"))
}

async fn mutation(app: &App, path: &str, args: Value) -> Result<Value, String> {
    app.cloud
        .mutation(path, &args)
        .await
        .map_err(|error| error.message())
}

/// One kind's items (`template`, `sound`, `skill`, `font`); those put away only with `archived`.
pub async fn list(app: &App, kind: &str, archived: bool) -> Result<Vec<Item>, String> {
    let mut args = json!({ "kind": kind, "owned": true });
    if archived {
        if let Some(object) = args.as_object_mut() {
            object.insert("archived".into(), Value::Bool(true));
        }
    }
    query(app, "edit:listLibrary", args).await
}

/// Puts an item away (out of every list unless asked for, its versions kept), or back.
pub async fn archive(app: &App, key: &str, archived: bool) -> Result<(), String> {
    mutation(
        app,
        "edit:archiveLibrary",
        json!({ "key": key, "archived": archived }),
    )
    .await
    .map(|_| ())
}

/// An item's versions, newest first (with a skill's words when `text`).
pub async fn versions(app: &App, key: &str, text: bool) -> Result<Vec<Version>, String> {
    let args = if text {
        json!({ "key": key, "text": true })
    } else {
        json!({ "key": key })
    };
    query(app, "edit:libraryVersions", args).await
}

/// Version `n` (else the one in use) and its item; None when the item has none.
pub async fn version(app: &App, key: &str, n: Option<u64>) -> Result<Option<Found>, String> {
    let args = match n {
        Some(n) => json!({ "key": key, "n": n }),
        None => json!({ "key": key }),
    };
    query(app, "edit:libraryVersion", args).await
}

pub async fn set_current(app: &App, key: &str, n: u64) -> Result<(), String> {
    mutation(app, "edit:setLibraryCurrent", json!({ "key": key, "n": n })).await?;
    if !key.starts_with("effect:") {
        crate::skills::forget(app);
    }
    Ok(())
}

/// Every file in a folder, however deep, by its path inside it (what's made again from the timeline left out).
pub fn walk(dir: &Path) -> Vec<String> {
    checked_walk(dir).unwrap_or_default()
}

// Never turn a failed directory read into a new, empty library version.
fn checked_walk(dir: &Path) -> std::io::Result<Vec<String>> {
    Ok(crate::effects::files_in(dir)?
        .into_iter()
        .map(|file| file.0)
        .filter(|path| !path.ends_with(".partial.mp4") && !REMADE.contains(&path.as_str()))
        .collect())
}

const FILES_AT_ONCE: usize = 8;

pub(crate) fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(crate::effects::hex(&hasher.finalize()))
}

/// A folder's files in R2, each once by its content (each hashed and sent from a copy of its own, so an edit landing
/// between the hash and the upload can't send bytes its key doesn't name): the list of them.
pub async fn put_files(
    app: &Arc<App>,
    dir: &Path,
    only: Option<&[String]>,
) -> Result<Vec<File>, String> {
    let folder = dir.to_owned();
    let files: Vec<String> = tokio::task::spawn_blocking(move || checked_walk(&folder))
        .await
        .map_err(failed)?
        .map_err(failed)?
        .into_iter()
        .filter(|path| only.is_none_or(|only| only.contains(path)))
        .collect();
    let copies =
        crate::effects::Scratch::new(&app.store.cache_dir(), "edit-put-").map_err(failed)?;
    let manifest: Vec<(File, std::path::PathBuf)> = stream::iter(files.into_iter().enumerate())
        .map(|(at, path)| {
            let copy = copies.path().join(at.to_string());
            let from = dir.join(&path);
            async move {
                tokio::task::spawn_blocking(move || -> std::io::Result<_> {
                    let size = std::fs::copy(from, &copy)?;
                    let sha256 = sha256_file(&copy)?;
                    Ok((File { path, sha256, size }, copy))
                })
                .await
                .map_err(failed)?
                .map_err(failed)
            }
        })
        .buffered(FILES_AT_ONCE)
        .try_collect()
        .await?;
    let mut seen = std::collections::HashSet::new();
    let transfers = manifest
        .iter()
        .filter(|(file, _)| seen.insert(&file.sha256))
        .map(|(file, path)| (file_key(&file.sha256), path.clone()))
        .collect::<Vec<_>>();
    stream::iter(transfers)
        .map(|(key, copy)| {
            let app = Arc::clone(app);
            async move {
                if !app
                    .cloud
                    .has(&key)
                    .await
                    .map_err(|error| error.message().to_owned())?
                {
                    app.cloud
                        .upload_file(&copy, &key, None, None)
                        .await
                        .map_err(|error| error.message().to_owned())?;
                }
                Ok::<_, String>(())
            }
        })
        .buffer_unordered(FILES_AT_ONCE)
        .try_collect::<Vec<()>>()
        .await?;
    Ok(manifest.into_iter().map(|(file, _)| file).collect())
}

type SaveGate = tokio::sync::Mutex<()>;
pub(crate) fn save_gate(home: &Path, key: &str) -> Arc<SaveGate> {
    use std::{
        collections::HashMap,
        sync::{LazyLock, Weak},
    };
    type Locks = HashMap<(std::path::PathBuf, String), Weak<SaveGate>>;
    static SAVES: LazyLock<parking_lot::Mutex<Locks>> = LazyLock::new(Default::default);
    let mut saves = SAVES.lock();
    saves.retain(|_, lock| lock.strong_count() > 0);
    let item = (home.to_owned(), key.to_owned());
    let gate = saves.get(&item).and_then(Weak::upgrade).unwrap_or_default();
    saves.insert(item, Arc::downgrade(&gate));
    gate
}

/// Saving a version: why, where from, and what it's of.
#[derive(Clone, Debug, Default)]
pub struct Saving {
    /// Conditional publication. Zero means a new name, otherwise the exact
    /// latest version the teacher chose to replace.
    pub latest: Option<u64>,
    pub reason: Option<String>,
    pub from: Option<From>,
    pub source: Option<String>,
    pub note: Option<String>,
    pub brief: Option<String>,
    pub category: Option<String>,
}

/// A folder kept as the item's next version (in use at once): its files sent up first, those already there not
/// again. The same files as the version in use make no new one. `(n, made)`.
pub async fn save(
    app: &Arc<App>,
    key: &str,
    name: &str,
    dir: &Path,
    saving: Saving,
    only: Option<&[String]>,
) -> Result<(u64, bool), String> {
    save_if(app, key, name, dir, saving, only, |_| true)
        .await?
        .ok_or_else(|| "The library item changed while saving.".into())
}

/// Recheck the exact manifest uploaded after reading the current version,
/// immediately before publishing a new version. A moved source publishes nothing.
pub async fn save_if(
    app: &Arc<App>,
    key: &str,
    name: &str,
    dir: &Path,
    saving: Saving,
    only: Option<&[String]>,
    still: impl FnOnce(&[File]) -> bool,
) -> Result<Option<(u64, bool)>, String> {
    let gate = save_gate(app.store.home(), key);
    let _saving = gate.lock().await;
    let files = put_files(app, dir, only).await?;
    let current = version(app, key, None).await?;
    if !still(&files) {
        return Ok(None);
    }
    if let Some(now) = current {
        if now.version.files.as_deref() == Some(files.as_slice()) {
            return Ok(Some((now.version.n, false)));
        }
    }
    let mut args = json!({ "key": key, "name": name, "files": files });
    if let Some(object) = args.as_object_mut() {
        let mut put = |field: &str, value: Option<Value>| {
            if let Some(value) = value {
                object.insert(field.to_owned(), value);
            }
        };
        put("reason", saving.reason.map(Value::String));
        put(
            "from",
            saving
                .from
                .map(|from| json!({ "key": from.key, "n": from.n })),
        );
        put("source", saving.source.map(Value::String));
        put("note", saving.note.map(Value::String));
        put("brief", saving.brief.map(Value::String));
        put("category", saving.category.map(Value::String));
        put("latest", saving.latest.map(Value::from));
    }
    note_project(&mut args);
    let saved = mutation(app, "edit:saveLibraryVersion", args).await?;
    if !key.starts_with("effect:") {
        crate::skills::forget(app);
    }
    let n = saved
        .get("n")
        .and_then(Value::as_u64)
        .ok_or("edit:saveLibraryVersion said no version")?;
    Ok(Some((
        n,
        saved.get("made").and_then(Value::as_bool).unwrap_or(true),
    )))
}

/// Whether a version's file path stays inside its folder.
fn inside(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\\')
        && !path.split('/').any(|p| p.is_empty() || p == ".")
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

/// A version's files into `dir`, which then holds them and nothing else: built beside it and swapped in, so a page
/// is never half the old and half the new. What Edit makes again from the timeline stays as it was.
pub async fn get_files(app: &Arc<App>, files: &[File], dir: &Path) -> Result<(), String> {
    get_files_if(app, files, dir, || true).await.map(|_| ())
}

/// Download into a private sibling directory and recheck the caller's
/// condition at publication. Cancellation leaves the previous version alone.
pub async fn get_files_if(
    app: &Arc<App>,
    files: &[File],
    dir: &Path,
    still: impl FnOnce() -> bool,
) -> Result<bool, String> {
    get_files_from(app, files, dir, dir, still).await
}

/// The same verified, atomic install, with a separate source for any original files already here.
pub(crate) async fn get_files_from(
    app: &Arc<App>,
    files: &[File],
    dir: &Path,
    source: &Path,
    still: impl FnOnce() -> bool,
) -> Result<bool, String> {
    let mut seen = std::collections::HashSet::new();
    for file in files {
        if !inside(&file.path) {
            return Err(format!("a file outside the folder: {}", file.path));
        }
        if !seen.insert(&file.path)
            || file.sha256.len() != 64
            || !file.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(format!("invalid or duplicate library file: {}", file.path));
        }
    }
    let parent = dir.parent().ok_or("the library folder needs a parent")?;
    std::fs::create_dir_all(parent).map_err(failed)?;
    let stage = tempfile::Builder::new()
        .prefix(".library-")
        .tempdir_in(parent)
        .map_err(failed)?;
    let fresh = stage.path().join("next");
    std::fs::create_dir(&fresh).map_err(failed)?;
    let downloads = files
        .iter()
        .map(|file| {
            (
                file.clone(),
                fresh.join(&file.path),
                source.join(&file.path),
            )
        })
        .collect::<Vec<_>>();
    stream::iter(downloads)
        .map(|(file, target, here)| {
            let app = Arc::clone(app);
            async move {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent).map_err(failed)?;
                }
                let expected = file.clone();
                let copy = target.clone();
                // Verify the bytes copied, not a path that can change between hash and copy.
                let same = tokio::task::spawn_blocking(move || {
                    std::fs::symlink_metadata(&here)
                        .is_ok_and(|m| m.is_file() && m.len() == expected.size)
                        && std::fs::copy(&here, &copy).is_ok()
                        && matches_file(&copy, &expected)
                })
                .await
                .map_err(failed)?;
                if !same {
                    if target.exists() {
                        std::fs::remove_file(&target).map_err(failed)?;
                    }
                    app.cloud
                        .download(&file_key(&file.sha256), &target, None)
                        .await
                        .map_err(|e| e.message().to_owned())?;
                    let expected = file.clone();
                    if !tokio::task::spawn_blocking(move || matches_file(&target, &expected))
                        .await
                        .map_err(failed)?
                    {
                        return Err(format!(
                            "the library copy of {} doesn't match the version",
                            file.path
                        ));
                    }
                }

                Ok::<_, String>(())
            }
        })
        .buffer_unordered(FILES_AT_ONCE)
        .try_collect::<Vec<()>>()
        .await?;
    // Only the final local exchange is serialized. Parallel downloads remain independent.
    static EXCHANGE: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _guard = EXCHANGE.lock();
    if !still() {
        return Ok(false);
    }
    for path in REMADE {
        let source = dir.join(path);
        if files.iter().any(|file| file.path == path)
            || !std::fs::symlink_metadata(&source).is_ok_and(|m| m.is_file())
        {
            continue;
        }
        let _ = std::fs::hard_link(&source, fresh.join(path));
    }
    let old = stage.path().join("previous");
    let had = dir.exists();
    if had {
        std::fs::rename(dir, &old).map_err(failed)?;
    }
    if let Err(error) = std::fs::rename(&fresh, dir) {
        if had && std::fs::rename(&old, dir).is_err() {
            let _ = stage.keep();
            return Err(format!(
                "{error}; the previous version is safe at {}",
                old.display()
            ));
        }
        return Err(failed(error));
    }
    drop(_guard);
    Ok(true)
}

fn matches_file(path: &Path, expected: &File) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() == expected.size)
        && sha256_file(path).is_ok_and(|hash| hash.eq_ignore_ascii_case(&expected.sha256))
}

/// An item's version `n` (else the one in use) put in `dir`; None when the item has none.
pub async fn fetch_into(
    app: &Arc<App>,
    key: &str,
    n: Option<u64>,
    dir: &Path,
) -> Result<Option<Version>, String> {
    let Some(found) = version(app, key, n).await? else {
        return Ok(None);
    };
    let Some(files) = &found.version.files else {
        return Ok(None);
    };
    get_files(app, files, dir).await?;
    Ok(Some(found.version))
}

/// Who kept something, in words.
pub fn who_is(by: Option<&By>) -> String {
    by.map_or_else(|| "someone".to_owned(), |by| by.name.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unpublished_files_never_replace_later_work() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        assert!(put_files(&app, &home.path().join("missing-library"), None)
            .await
            .is_err());
        let folder = home.path().join("library");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("index.html"), b"v1").unwrap();
        std::fs::write(folder.join("edits"), b"later").unwrap();
        let file = File {
            path: "index.html".into(),
            sha256: sha256_file(&folder.join("index.html")).unwrap(),
            size: 2,
        };
        assert!(
            !get_files_if(&app, std::slice::from_ref(&file), &folder, || false)
                .await
                .unwrap()
        );
        assert!(folder.join("edits").exists());
        assert!(get_files(&app, &[file.clone(), file.clone()], &folder)
            .await
            .is_err());
        get_files(&app, std::slice::from_ref(&file), &folder)
            .await
            .unwrap();
        assert!(!folder.join("edits").exists());
        assert!(matches_file(&folder.join("index.html"), &file));
        std::fs::write(folder.join("index.html"), b"v2").unwrap();
        assert!(!matches_file(&folder.join("index.html"), &file));
    }

    #[tokio::test]
    async fn saves_share_a_gate_per_item_and_provenance_is_scoped_to_the_tool() {
        let home = Path::new("fixture");
        let first = save_gate(home, "a");
        let held = first.lock().await;
        assert!(save_gate(home, "a").try_lock().is_err());
        assert!(save_gate(home, "b").try_lock().is_ok());
        drop(held);
        let mut args = json!({});
        KEPT_FROM
            .scope(Some(KeptFrom::new("p", &"X".repeat(250))), async {
                note_project(&mut args);
            })
            .await;
        assert_eq!(args.pointer("/project/id"), Some(&json!("p")));
        assert_eq!(
            args.pointer("/project/name")
                .unwrap()
                .as_str()
                .unwrap()
                .len(),
            200
        );
        let mut other = json!({});
        note_project(&mut other);
        assert_eq!(other, json!({}));
    }

    #[test]
    fn keys_are_agent_librarys() {
        assert_eq!(effect_key("p1", "title"), "effect:p1/title");
        assert_eq!(
            own_key("template", "bodycam--edit", "x"),
            "template:@bodycam--edit/x"
        );
        assert_eq!(
            own_place_of("template:@bodycam--edit/x"),
            Some("bodycam--edit")
        );
        assert_eq!(own_place_of("template:x"), None);
        assert_eq!(file_key("ab"), "edit/library/sha256/ab");
        assert!(inside("img/a.png"));
        assert!(!inside("../a"));
        assert!(!inside("/etc/passwd"));
    }
}
