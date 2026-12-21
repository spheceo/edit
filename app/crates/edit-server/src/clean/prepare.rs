//! Scan local originals ahead of scheduled edits only. No downloads, no
//! masks and no coordinates derived from a Writer proxy. A foreground
//! request shares the cached opening window and extends it on demand. Avoid
//! blocking a foreground job on a scan of an entire unused recording.
use super::{scan_file, state_path_of, target_project_media};
use crate::{
    script::{imports, sources, store, streamed},
    App,
};
use edit_core::Project;
use serde_json::Value;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

fn voicing_now(app: &App, project: &str) -> bool {
    app.project_scripts
        .get(project)
        .is_some_and(|job| store::text(&job, "state") == "voicing")
}

pub(crate) fn voicing(app: &Arc<App>, project: &Arc<Project>) {
    if !voicing_now(app, &project.id) {
        app.cleans.preparing.lock().remove(&project.id);
        return;
    }
    if !app.cleans.preparing.lock().insert(project.id.clone()) {
        return;
    }
    let app = Arc::clone(app);
    let project = Arc::clone(project);
    tokio::spawn(async move {
        let id = project.id.clone();
        if !app
            .blocks
            .when_idle(|| {
                !voicing_now(&app, &id) || app.cloud_media.stopping.load(Ordering::Acquire)
            })
            .await
        {
            return;
        }
        let worker = Arc::clone(&app);
        let paths = tokio::task::spawn_blocking(move || {
            let view = crate::checks::view::View::new(&project);
            crate::checks::framing::pending(&view, |path| worker.media.media_dir(path));
            target_project_media(&project, None)
                .unwrap_or_default()
                .into_iter()
                .filter(|media| crate::drives::answering(&media.path))
                .map(|media| {
                    let path = PathBuf::from(state_path_of(&worker, &media));
                    if path.is_file() && worker.blocks.idle() {
                        let source = PathBuf::from(&media.path);
                        let read = (source != path).then(|| path.clone());
                        edit_engine::censor::analyse_in_background(
                            worker.store.cache_dir(),
                            source,
                            read,
                        );
                    }
                    path
                })
                .collect()
        })
        .await
        .unwrap_or_default();
        originals(&app, &id, paths, || !voicing_now(&app, &id)).await;
    });
}

pub(crate) fn script(app: &Arc<App>, dir: &Path, script: &Value, stop: Arc<AtomicBool>) {
    let id = store::text(script, "id").to_owned();
    let app = Arc::clone(app);
    let dir = dir.to_owned();
    // Avoid copying the full word and edit lists into the worker.
    let parts = store::parts(script);
    let parts = if parts.is_empty() {
        vec![serde_json::json!({"url":script.get("sourceUrl"),"title":script.get("title")})]
    } else {
        parts.to_vec()
    };
    tokio::spawn(async move {
        let done = || {
            stop.load(Ordering::Acquire)
                || !crate::script_auto_edit::waiting(app.store.home(), &id)
                    .is_some_and(|entry| entry.get("start") == Some(&Value::Bool(true)))
        };
        if done() {
            return;
        }
        let cache = app.store.cache_dir();
        let paths = tokio::task::spawn_blocking(move || script_paths(&dir, &cache, &parts))
            .await
            .unwrap_or_default();
        originals(&app, &id, paths, done).await;
    });
}

fn script_paths(dir: &Path, cache: &Path, parts: &[Value]) -> Vec<PathBuf> {
    let shared = std::fs::read(dir.join("edit-shared.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<Value>>(&b).ok())
        .unwrap_or_default();
    let manifest = std::fs::read(dir.join("drive/manifest.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let mut paths = Vec::new();
    for part in parts {
        if store::truthy(part.get("reuse")) {
            continue;
        }
        let url = store::text(part, "url");
        let title = store::text(part, "title");
        let source = if let Some(source) = part.get("mediaSource").and_then(Value::as_str) {
            source.to_owned()
        } else if let Some(id) = sources::video_id(url) {
            format!("youtube:{id}")
        } else if let Ok((false, id)) = imports::drive_of(url) {
            format!("drive:{id}")
        } else {
            continue;
        };
        let Some((kind, id)) = source.split_once(':') else {
            continue;
        };
        if !matches!(kind, "drive" | "youtube" | "sha256")
            || id.is_empty()
            || !id
                .bytes()
                .all(|x| x.is_ascii_alphanumeric() || matches!(x, b'-' | b'_'))
        {
            continue;
        }
        let prefix = format!("edit/originals/{kind}/{id}/");
        let row = shared.iter().find(|row| {
            store::text(row, "source") == source && store::text(row, "key").starts_with(&prefix)
        });
        if let Some(file) = row.map(|item| store::text(item, "file")) {
            let relative = Path::new(file);
            let original = dir.join(relative);
            if !file.is_empty()
                && relative
                    .components()
                    .all(|component| matches!(component, std::path::Component::Normal(_)))
                && original != store::proxy_path(dir)
                && original.is_file()
                && original.canonicalize().is_ok_and(|path| {
                    dir.canonicalize().is_ok_and(|root| {
                        path.starts_with(&root) && path != store::proxy_path(&root)
                    })
                })
            {
                paths.push(original);
                continue;
            }
        }
        let key = row
            .map(|item| store::text(item, "key"))
            .or_else(|| part.get("originalKey").and_then(Value::as_str))
            .filter(|key| {
                key.strip_prefix(&prefix).is_some_and(|file| {
                    !file.is_empty() && !file.contains(['/', '\\']) && file != ".." && file != "."
                })
            });
        let key = key.map(str::to_owned).unwrap_or_else(|| {
            let name = if kind == "youtube" {
                let plain = title
                    .rsplit_once(" (")
                    .filter(|(_, tail)| tail.contains("http"))
                    .map_or(title, |(head, _)| head);
                format!(
                    "{} [{id}].mp4",
                    plain.chars().take(120).collect::<String>().trim()
                )
            } else {
                manifest
                    .as_ref()
                    .and_then(|m| m.get("recordings"))
                    .and_then(Value::as_array)
                    .and_then(|rows| rows.iter().find(|row| store::text(row, "id") == id))
                    .map_or_else(
                        || format!("{title}.mp4"),
                        |row| store::text(row, "name").to_owned(),
                    )
            };
            streamed::original_key(&source, &name)
        });
        paths.push(crate::cloud_media::local_path(cache, &key));
    }
    paths
}

async fn originals(app: &Arc<App>, project: &str, paths: Vec<PathBuf>, stop: impl Fn() -> bool) {
    let done = || app.cloud_media.stopping.load(Ordering::Acquire) || stop();
    let mut seen = HashSet::new();
    for path in paths {
        if done() {
            return;
        }
        if !seen.insert(path.clone()) || !crate::drives::settled(&path).await || !path.is_file() {
            continue;
        }
        let path = path.to_string_lossy().into_owned();
        if super::read_state(app, &path).is_some_and(|s| s.version == super::SCAN_VERSION) {
            continue;
        }
        let turn = loop {
            if !app.blocks.when_idle(done).await {
                return;
            }
            if let Some(turn) = app.scheduler.prepare(app, project) {
                break turn;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        };
        let worker = Arc::clone(app);
        let scanning = tokio::task::spawn_blocking(move || {
            scan_file(
                &worker,
                &path,
                false,
                Some(&worker.cloud_media.stopping),
                Some(&[[0., 1.]]),
                |progress| turn.progress(progress),
            )
            .map(|_| ())
        });
        // Finishing an in-flight scan is useful even when the queued edit
        // starts during it: a foreground request may already be waiting.
        match scanning.await {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                crate::diag::warn("clean", &format!("Preparing an original: {error}"))
            }
            Err(error) => crate::diag::warn("clean", &format!("Preparing an original: {error}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_originals_are_scanned_and_never_a_proxy_or_escaped_recording() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let part = serde_json::json!({"mediaSource":"drive:abc","originalKey":"edit/originals/drive/abc/original.mp4"});
        let expected =
            crate::cloud_media::local_path(&cache, "edit/originals/drive/abc/original.mp4");
        for file in ["proxy.mp4", "../secret", "original.mp4"] {
            if !file.starts_with("..") {
                std::fs::write(dir.path().join(file), b"media").unwrap();
            }
            let row = serde_json::json!([{"source":"drive:abc","key":"edit/originals/drive/abc/original.mp4","file":file}]);
            std::fs::write(dir.path().join("edit-shared.json"), row.to_string()).unwrap();
            let paths = script_paths(dir.path(), &cache, std::slice::from_ref(&part));
            assert_eq!(
                paths,
                vec![if file == "original.mp4" {
                    dir.path().join(file)
                } else {
                    expected.clone()
                }]
            );
        }
        let active = super::super::Cleans::default();
        let scan = active.scan(expected.clone());
        assert!(Arc::ptr_eq(&scan, &active.scan(expected)));
    }
}
