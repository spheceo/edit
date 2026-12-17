//! A project's research in the cloud, so an edit opened on another Mac has it (research_cloud.ts). Its lists
//! (`index.json`, `articles.json`, `names.json`) go to `edit/research/projects/<project>/`; its found images, each
//! named by its hash, to `edit/research/images/<name>` once for every project. What went is kept in
//! `<home>/research/<project>/cloud.json` (`{lists: {name: mtimeMs}, images: [...]}`). Another Mac takes the lists
//! when the project is brought down and an image when it's first shown (`image`). Every project's new research is
//! sent 3 minutes after the start and every 10 minutes after; a project left 14 days has its images (in the cloud)
//! removed here.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::files::write_atomic;
use crate::{diag, App};

const LISTS: [&str; 3] = ["index.json", "articles.json", "names.json"];
const FIRST: Duration = Duration::from_secs(3 * 60);
const EVERY: Duration = Duration::from_secs(10 * 60);
const KEEP_DAYS: u64 = 14;

fn list_key(project: &str, name: &str) -> String {
    format!("edit/research/projects/{project}/{name}")
}

fn image_key(name: &str) -> String {
    format!("edit/research/images/{name}")
}

/// A found image's name: 16 hex digits and its kind.
pub fn is_image(name: &str) -> bool {
    let Some((stem, kind)) = name.split_once('.') else {
        return false;
    };
    stem.len() == 16
        && stem
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && matches!(kind, "jpg" | "png" | "webp")
}

pub fn dir(home: &Path, project: &str) -> PathBuf {
    home.join("research").join(project)
}

fn sent_file(home: &Path, project: &str) -> PathBuf {
    dir(home, project).join("cloud.json")
}

fn sent_of(home: &Path, project: &str) -> (Map<String, Value>, Vec<String>) {
    let value: Value = std::fs::read_to_string(sent_file(home, project))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null);
    let lists = value
        .get("lists")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let images = value
        .get("images")
        .and_then(Value::as_array)
        .map(|images| {
            images
                .iter()
                .filter_map(|one| one.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    (lists, images)
}

fn mtime_ms(path: &Path) -> Option<f64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let since = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(since.as_secs_f64() * 1000.0)
}

/// Sends what's new in `project`'s research: lists changed since they went, images not there yet. How many went.
pub async fn push(app: &Arc<App>, project: &str) -> Result<usize, String> {
    let home = app.store.home().to_path_buf();
    let folder = dir(&home, project);
    if !app.cloud.enabled() || !folder.is_dir() {
        return Ok(0);
    }
    let (mut lists, sent_images) = sent_of(&home, project);
    let mut images: Vec<String> = sent_images;
    let mut count = 0;
    let mut names: Vec<String> = std::fs::read_dir(&folder)
        .map_err(|error| error.to_string())?
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .collect();
    names.sort();
    for name in names {
        if !is_image(&name) || images.contains(&name) {
            continue;
        }
        let key = image_key(&name);
        if !app
            .cloud
            .has(&key)
            .await
            .map_err(|error| error.to_string())?
        {
            app.cloud
                .upload_file(&folder.join(&name), &key, None, None)
                .await
                .map_err(|error| error.to_string())?;
        }
        images.push(name);
        count += 1;
    }
    for name in LISTS {
        let path = folder.join(name);
        let Some(mtime) = mtime_ms(&path) else {
            continue;
        };
        if lists.get(name).and_then(Value::as_f64) == Some(mtime) {
            continue;
        }
        app.cloud
            .upload_file(&path, &list_key(project, name), None, None)
            .await
            .map_err(|error| error.to_string())?;
        lists.insert(name.to_owned(), json!(mtime));
        count += 1;
    }
    if count > 0 {
        let text = json!({ "lists": lists, "images": images }).to_string();
        write_atomic(&sent_file(&home, project), text.as_bytes())
            .map_err(|error| error.to_string())?;
    }
    Ok(count)
}

/// Takes `project`'s research lists from the cloud when this Mac has none (another Mac did the research).
pub async fn pull(app: &Arc<App>, project: &str) -> Result<(), String> {
    let home = app.store.home().to_path_buf();
    let folder = dir(&home, project);
    if !app.cloud.enabled()
        || folder.join("index.json").is_file()
        || folder.join("articles.json").is_file()
    {
        return Ok(());
    }
    let mut took = false;
    for name in LISTS {
        let key = list_key(project, name);
        if !app
            .cloud
            .has(&key)
            .await
            .map_err(|error| error.to_string())?
        {
            continue;
        }
        std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
        app.cloud
            .download(&key, &folder.join(name), None)
            .await
            .map_err(|error| error.to_string())?;
        took = true;
    }
    if !took {
        return Ok(());
    }
    let index = folder.join("index.json");
    if let Ok(text) = std::fs::read_to_string(&index) {
        if let Ok(Value::Array(mut items)) = serde_json::from_str::<Value>(&text) {
            for item in &mut items {
                let base = item
                    .get("file")
                    .and_then(Value::as_str)
                    .and_then(|file| Path::new(file).file_name())
                    .and_then(|name| name.to_str())
                    .map(str::to_owned);
                if let (Some(base), Some(map)) = (base, item.as_object_mut()) {
                    map.insert(
                        "file".to_owned(),
                        json!(folder.join(base).to_string_lossy()),
                    );
                }
            }
            let text = serde_json::to_string_pretty(&items).unwrap_or_default();
            write_atomic(&index, text.as_bytes()).map_err(|error| error.to_string())?;
        }
    }
    let lists: Map<String, Value> = LISTS
        .iter()
        .filter_map(|name| Some(((*name).to_owned(), json!(mtime_ms(&folder.join(name))?))))
        .collect();
    let text = json!({ "lists": lists, "images": [] }).to_string();
    write_atomic(&sent_file(&home, project), text.as_bytes()).map_err(|error| error.to_string())?;
    diag::info(
        "research",
        &format!("{project}: its research came from the cloud"),
    );
    Ok(())
}

/// A found image's file on this Mac, taken from the cloud when it isn't here.
pub async fn image(app: &Arc<App>, file: &Path) -> Result<PathBuf, String> {
    let name = file
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if file.is_file() || !app.cloud.enabled() || !is_image(name) {
        return Ok(file.to_path_buf());
    }
    app.cloud
        .download(&image_key(name), file, None)
        .await
        .map_err(|error| error.to_string())?;
    Ok(file.to_path_buf())
}

/// Removes the found images of a project left `KEEP_DAYS` that are in the cloud. Bytes freed. Blocking.
pub fn free(home: &Path, project: &str, modified_ms: u64, now: u64) -> u64 {
    if now.saturating_sub(modified_ms) < KEEP_DAYS * 86_400_000 {
        return 0;
    }
    let folder = dir(home, project);
    let mut freed = 0;
    for name in sent_of(home, project).1 {
        let path = folder.join(&name);
        if let Ok(meta) = std::fs::metadata(&path) {
            if std::fs::remove_file(&path).is_ok() {
                freed += meta.len();
            }
        }
    }
    freed
}

/// Sends every project's new research now and then.
pub fn start(app: &Arc<App>) {
    let app = Arc::clone(app);
    tokio::spawn(async move {
        tokio::time::sleep(FIRST).await;
        loop {
            if let Some(round) = app
                .cloud
                .enabled()
                .then(|| app.relay.outages.transfer_poll())
                .flatten()
            {
                let worker = Arc::clone(&app);
                let projects = tokio::task::spawn_blocking(move || worker.store.visible())
                    .await
                    .unwrap_or_default();
                for summary in projects {
                    if let Err(why) = push(&app, &summary.id).await {
                        if round.quiet(&why) {
                            break;
                        }
                        diag::warn(
                            "research",
                            &format!("{}: sending its research to the cloud: {why}", summary.name),
                        );
                        continue;
                    }
                    let (home, id) = (app.store.home().to_path_buf(), summary.id.clone());
                    let modified = summary.modified_ms;
                    let _ = tokio::task::spawn_blocking(move || {
                        free(&home, &id, modified, crate::files::now_ms())
                    })
                    .await;
                }
            }
            tokio::time::sleep(EVERY).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn found_images_are_named_by_their_hash() {
        assert!(is_image("0123456789abcdef.jpg"));
        assert!(!is_image("0123456789abcdef.gif"));
        assert!(!is_image("photo.jpg"));
    }
}
