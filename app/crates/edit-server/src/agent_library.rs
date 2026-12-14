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
//! Not here yet (S6a): what's held of versions already read (agent_library.ts "what's held"), the skills read for a
//! turn (`refreshSkills`, places and add-ons), and the project a version was kept from (`keptFrom`).

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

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
    mutation(app, "edit:setLibraryCurrent", json!({ "key": key, "n": n }))
        .await
        .map(|_| ())
}

/// Every file in a folder, however deep, by its path inside it (what's made again from the timeline left out).
pub fn walk(dir: &Path) -> Vec<String> {
    let mut found: Vec<String> = crate::effects::files_in(dir)
        .map(|files| files.into_iter().map(|file| file.0).collect())
        .unwrap_or_default();
    found.retain(|path| !path.ends_with(".partial.mp4") && !REMADE.contains(&path.as_str()));
    found.sort();
    found
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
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
    let files: Vec<String> = walk(dir)
        .into_iter()
        .filter(|path| only.is_none_or(|only| only.contains(path)))
        .collect();
    let copies =
        crate::effects::Scratch::new(&app.store.cache_dir(), "edit-put-").map_err(failed)?;
    let mut put = Vec::with_capacity(files.len());
    for (at, path) in files.into_iter().enumerate() {
        let copy = copies.path().join(at.to_string());
        let from = dir.join(&path);
        let (sha256, size) = {
            let copy = copy.clone();
            tokio::task::spawn_blocking(move || -> std::io::Result<(String, u64)> {
                std::fs::copy(&from, &copy)?;
                Ok((sha256_file(&copy)?, std::fs::metadata(&copy)?.len()))
            })
            .await
            .map_err(failed)?
            .map_err(failed)?
        };
        let key = file_key(&sha256);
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
        put.push(File { path, sha256, size });
    }
    Ok(put)
}

/// Saving a version: why, where from, and what it's of.
#[derive(Clone, Debug, Default)]
pub struct Saving {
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
    let files = put_files(app, dir, only).await?;
    if let Ok(Some(now)) = version(app, key, None).await {
        if now.version.files.as_deref() == Some(files.as_slice()) {
            return Ok((now.version.n, false));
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
    }
    let saved = mutation(app, "edit:saveLibraryVersion", args).await?;
    let n = saved
        .get("n")
        .and_then(Value::as_u64)
        .ok_or("edit:saveLibraryVersion said no version")?;
    Ok((
        n,
        saved.get("made").and_then(Value::as_bool).unwrap_or(true),
    ))
}

/// Whether a version's file path stays inside its folder.
fn inside(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

/// A version's files into `dir`, which then holds them and nothing else: built beside it and swapped in, so a page
/// is never half the old and half the new. What Edit makes again from the timeline stays as it was.
pub async fn get_files(app: &Arc<App>, files: &[File], dir: &Path) -> Result<(), String> {
    if let Some(outside) = files.iter().find(|file| !inside(&file.path)) {
        return Err(format!("a file outside the folder: {}", outside.path));
    }
    let call = format!("{}-{}", std::process::id(), crate::files::now_ms());
    let fresh = PathBuf::from(format!("{}.incoming-{call}", dir.display()));
    let _ = std::fs::remove_dir_all(&fresh);
    std::fs::create_dir_all(&fresh).map_err(failed)?;
    let fetched = async {
        for file in files {
            let target = fresh.join(&file.path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(failed)?;
            }
            // The same content already here (most of a revision is): copied, not fetched.
            let here = dir.join(&file.path);
            let same = {
                let here = here.clone();
                tokio::task::spawn_blocking(move || sha256_file(&here).ok())
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|sha256| sha256 == file.sha256)
            };
            if same {
                std::fs::copy(&here, &target).map_err(failed)?;
            } else {
                app.cloud
                    .download(&file_key(&file.sha256), &target, None)
                    .await
                    .map_err(|error| error.message().to_owned())?;
            }
        }
        Ok::<(), String>(())
    }
    .await;
    if let Err(error) = fetched {
        let _ = std::fs::remove_dir_all(&fresh);
        return Err(error);
    }
    for path in REMADE {
        if files.iter().any(|file| file.path == path) || !dir.join(path).exists() {
            continue;
        }
        let _ = std::fs::hard_link(dir.join(path), fresh.join(path));
    }
    let old = PathBuf::from(format!("{}.outgoing-{call}", dir.display()));
    let _ = std::fs::remove_dir_all(&old);
    if dir.exists() {
        std::fs::rename(dir, &old).map_err(failed)?;
    }
    std::fs::rename(&fresh, dir).map_err(failed)?;
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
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
