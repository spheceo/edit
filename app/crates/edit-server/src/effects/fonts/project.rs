//! Project families travel with the project independently of the shared
//! library. Only the manifest and files it names belong in the cloud.

use super::{project_dir, read, Font, MANIFEST};
use crate::App;
use futures_util::{stream, StreamExt, TryStreamExt};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

fn slug(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 60
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(super) fn filename(name: &str) -> bool {
    name.len() <= 100
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn face(name: &str) -> bool {
    filename(name)
        && name.rsplit_once('.').is_some_and(|(_, ext)| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "ttf" | "otf" | "woff" | "woff2"
            )
        })
}

fn regular(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

fn prefix(id: &str) -> String {
    format!("edit/exports/{id}/fonts/")
}

fn manifest(dir: &Path) -> Result<Vec<u8>, String> {
    let path = dir.join(MANIFEST);
    if !regular(&path) {
        return Err("missing font manifest".into());
    }
    std::fs::read(path).map_err(|e| e.to_string())
}

fn names(bytes: &[u8]) -> Result<BTreeSet<String>, String> {
    let body: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let list = body
        .get("faces")
        .and_then(serde_json::Value::as_array)
        .filter(|v| !v.is_empty())
        .ok_or("missing font faces")?;
    list.iter()
        .map(|entry| {
            entry
                .get("file")
                .and_then(serde_json::Value::as_str)
                .filter(|f| face(f))
                .map(str::to_owned)
                .ok_or_else(|| "invalid font face".to_owned())
        })
        .collect()
}

/// A manifest goes last. A failed transfer can be retried on the next
/// sweep and can never introduce a family with missing faces.
pub(crate) async fn send(app: &App, project: &str, font: &Font) -> Result<(), String> {
    if !crate::cloud_media::cloud_project(app, project)
        || !app.cloud_projects.holds_here(project)
        || !slug(&font.slug)
    {
        return Ok(());
    }
    let dir = project_dir(&app.store, project).join(&font.slug);
    if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
        return Err("missing project font directory".into());
    }
    let bytes = manifest(&dir)?;
    let key = format!("{}{}/", prefix(project), font.slug);
    for file in names(&bytes)? {
        let path = dir.join(&file);
        if !regular(&path) {
            return Err("missing font face".into());
        }
        if !app.cloud_projects.holds_here(project) {
            return Ok(());
        }
        app.cloud
            .upload_file(&path, &format!("{key}{file}"), None, None)
            .await
            .map_err(|e| e.to_string())?;
    }
    if app.cloud_projects.holds_here(project) && manifest(&dir)? == bytes {
        app.cloud
            .upload_bytes(bytes, &format!("{key}{MANIFEST}"))
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

async fn bring(app: &App, id: &str, slug: &str, files: &BTreeSet<String>) -> Result<(), String> {
    let root = project_dir(&app.store, id);
    let dest = root.join(slug);
    if dest.exists() || !files.contains(MANIFEST) {
        return Ok(());
    }
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let stage = tempfile::Builder::new()
        .prefix(".transfer-")
        .tempdir_in(&root)
        .map_err(|e| e.to_string())?;
    let base = format!("{}{slug}/", prefix(id));
    app.cloud
        .download(
            &format!("{base}{MANIFEST}"),
            &stage.path().join(MANIFEST),
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
    let wanted = names(&manifest(stage.path())?)?;
    if !wanted.is_subset(files) {
        return Err("incomplete font in the cloud".into());
    }
    stream::iter(wanted)
        .map(|name| {
            let file = stage.path().join(&name);
            let key = format!("{base}{name}");
            async move {
                app.cloud
                    .download(&key, &file, None)
                    .await
                    .map_err(|e| e.to_string())
            }
        })
        .buffer_unordered(4)
        .try_collect::<Vec<_>>()
        .await?;
    if read(stage.path(), slug).is_none() {
        return Err("invalid font manifest".into());
    }
    if !dest.exists() && crate::cloud_media::cloud_project(app, id) {
        std::fs::rename(stage.path(), dest).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Upload only absent families. A local font always wins over a
/// namesake, including one fetched while this transfer was running.
pub async fn sync_project(app: &App, id: &str) -> Result<(), String> {
    if !crate::cloud_media::cloud_project(app, id) {
        return Ok(());
    }
    let prefix = prefix(id);
    let mut folders = BTreeMap::<String, BTreeSet<String>>::new();
    for item in app.cloud.list(&prefix).await.map_err(|e| e.to_string())? {
        if let Some((name, file)) = item
            .key
            .strip_prefix(&prefix)
            .and_then(|path| path.split_once('/'))
        {
            if slug(name) && (file == MANIFEST || face(file)) {
                folders
                    .entry(name.to_owned())
                    .or_default()
                    .insert(file.to_owned());
            }
        }
    }
    let mut failed = None;
    for (slug, files) in &folders {
        if let Err(why) = bring(app, id, slug, files).await {
            failed = Some(why);
        }
    }
    if app.cloud_projects.holds_here(id) {
        for font in super::project_fonts(&app.store, id) {
            if !folders
                .get(&font.slug)
                .is_some_and(|files| files.contains(MANIFEST))
            {
                if let Err(why) = send(app, id, &font).await {
                    failed = Some(why);
                }
            }
        }
    }
    failed.map_or(Ok(()), Err)
}

#[cfg(test)]
#[test]
fn only_font_files_directly_below_a_valid_family_can_be_synchronized() {
    assert!(slug("reenie-beanie"));
    assert!(!slug("../escaped"));
    assert!(face("ReenieBeanie-400.woff2"));
    for file in [
        "../font.ttf",
        "bad/x.ttf",
        "bad\\x.ttf",
        "note.txt",
        "secret.json",
        "x.ttf.partial",
    ] {
        assert!(!face(file));
    }
    assert!(names(br#"{"faces":[{"file":"../bad.ttf"}]}"#).is_err());
}
