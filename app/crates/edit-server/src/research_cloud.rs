//! A project's research in the cloud, so an edit opened on another Mac has it (research_cloud.ts). Its lists
//! (`index.json`, `articles.json`, `names.json`) go to `edit/research/projects/<project>/`; its found images, each
//! named by its hash, to `edit/research/images/<name>` once for every project. What went is kept in
//! `<home>/research/<project>/cloud.json` (`{lists: {name: mtimeMs}, images: [...]}`). Another Mac takes the lists
//! when the project is brought down and an image when it's first shown (`image`). Every project's new research is
//! sent 3 minutes after the start and every 10 minutes after; a project left 14 days has its images (in the cloud)
//! removed here.

use crate::fields::{Fields as _, ObjectField as _};
use crate::keyed_locks::KeyedLocks;
pub use crate::research::dir;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::LazyLock;
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::files;
use crate::{diag, App, ResultMessage};

pub(crate) const LISTS: [&str; 3] = ["index.json", "articles.json", "names.json"];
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

// One owner updates the cloud receipt at a time. Edits to the lists themselves
// stay available during the network round trip.
static SYNC: LazyLock<KeyedLocks<PathBuf>> = LazyLock::new(Default::default);

#[derive(serde::Serialize, serde::Deserialize, Default)]
#[serde(default)]
struct Sent {
    lists: Map<String, Value>,
    images: BTreeSet<String>,
}
impl Sent {
    fn read(folder: &Path) -> Self {
        files::optional_json(folder.join("cloud.json")).unwrap_or_default()
    }
    fn save(&self, folder: &Path) -> Result<(), String> {
        files::write_compact_json(&folder.join("cloud.json"), self).or_message()
    }
}

fn stamp(path: &Path) -> std::io::Result<f64> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err(std::io::Error::other("expected a research file"));
    }
    Ok(meta
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(std::io::Error::other)?
        .as_secs_f64()
        * 1000.0)
}

/// Offboarding may remove this research only while all local lists still
/// match the exact timestamps that sync recorded.
pub(crate) fn synced_images(folder: &Path) -> Option<BTreeSet<String>> {
    let sent = Sent::read(folder);
    LISTS
        .iter()
        .all(|name| match stamp(&folder.join(name)) {
            Ok(at) => sent.lists.number(name) == Some(at),
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        })
        .then_some(sent.images)
}

/// Send the pictures before publishing the lists that refer to them.
pub async fn push(app: &Arc<App>, project: &str) -> Result<usize, String> {
    let folder = dir(app.store.home(), project);
    if !app.cloud.enabled() || !folder.is_dir() {
        return Ok(0);
    }
    let _guard = SYNC.lock(&folder).await;
    let root = folder.clone();
    let (mut sent, names) = crate::tool_work(move || {
        let sent = Sent::read(&root);
        let names = std::fs::read_dir(root)
            .or_message()?
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| is_image(name) && !sent.images.contains(name))
            .collect::<BTreeSet<_>>();
        Ok((sent, names))
    })
    .await?;
    let mut count = names.len();
    for name in names {
        let key = image_key(&name);
        if !app.cloud.has(&key).await.or_message()? {
            app.cloud
                .upload_file(&folder.join(&name), &key, None, None)
                .await
                .or_message()?;
        }
        sent.images.insert(name);
    }
    for name in LISTS {
        let path = folder.join(name);
        let Ok(at) = stamp(&path) else {
            continue;
        };
        if sent.lists.number(name) == Some(at) {
            continue;
        }
        app.cloud
            .upload_file(&path, &list_key(project, name), None, None)
            .await
            .or_message()?;
        sent.lists.insert(name.to_owned(), json!(at));
        count += 1;
    }
    if count > 0 {
        crate::tool_work(move || sent.save(&folder)).await?;
    }
    Ok(count)
}

/// Publish only missing files. A local search or review may have finished
/// while the cloud was answering. Never mark that local work as uploaded.
fn install(folder: &Path, documents: Vec<(&str, String)>) -> Result<bool, String> {
    let mut sent = Sent::read(folder);
    let mut added = false;
    for (name, text) in documents {
        let path = folder.join(name);
        let lock = files::state_lock(&path);
        let _guard = lock.lock();
        if path.try_exists().or_message()? {
            continue;
        }
        if name == "index.json" {
            let mut rows: Vec<Value> = serde_json::from_str(&text).or_message()?;
            for row in &mut rows {
                if let Some(file) = row
                    .string("file")
                    .and_then(|file| Path::new(file).file_name())
                {
                    row.put_if_object("file", json!(folder.join(file).to_string_lossy()));
                }
            }
            files::write_json(&path, &rows).or_message()?;
        } else {
            files::ensure_parent(&path).or_message()?;
            files::write_atomic(&path, text.as_bytes()).or_message()?;
        }
        sent.lists
            .insert(name.to_owned(), json!(stamp(&path).or_message()?));
        added = true;
    }
    if added {
        sent.save(folder)?;
    }
    Ok(added)
}

pub async fn pull(app: &Arc<App>, project: &str) -> Result<(), String> {
    if !app.cloud.enabled() {
        return Ok(());
    }
    let folder = dir(app.store.home(), project);
    let _guard = SYNC.lock(&folder).await;
    if folder.join("index.json").is_file() || folder.join("articles.json").is_file() {
        return Ok(());
    }
    let cache = app.store.cache_dir().join("research");
    let mut documents = Vec::new();
    for name in LISTS {
        if let Some(text) = app
            .cloud
            .download_text(&list_key(project, name), &cache)
            .await?
        {
            documents.push((name, text));
        }
    }
    if !documents.is_empty() && crate::tool_work(move || install(&folder, documents)).await? {
        diag::info!("research", "{project}: its research came from the cloud");
    }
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
        .or_message()?;
    Ok(file.to_path_buf())
}

/// Removes the found images of a project left `KEEP_DAYS` that are in the cloud. Bytes freed. Blocking.
pub fn free(home: &Path, project: &str, modified_ms: u64, now: u64) -> u64 {
    if now.saturating_sub(modified_ms) < KEEP_DAYS * 86_400_000 {
        return 0;
    }
    let folder = dir(home, project);
    let mut freed = 0;
    for name in Sent::read(&folder)
        .images
        .into_iter()
        .filter(|name| is_image(name))
    {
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
                let projects = app.store.visible_async().await;
                for summary in projects {
                    if let Err(why) = push(&app, &summary.id).await {
                        if round.quiet(&why) {
                            break;
                        }
                        diag::warn!(
                            "research",
                            "{}: sending its research to the cloud: {why}",
                            summary.name
                        );
                        continue;
                    }
                    let (home, id) = (app.store.home().to_path_buf(), summary.id.clone());
                    let modified = summary.modified_ms;
                    let _ = crate::spawn_blocking(move || {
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
    fn a_cloud_image_is_localized_before_publication_and_only_tracked_pictures_expire() {
        let home = tempfile::tempdir().unwrap();
        let folder = dir(home.path(), "p");
        let id = "0123456789abcdef.jpg";
        let old = json!([{"file":format!("/previous-machine/{id}"),"unknown":5}]);
        assert!(install(&folder, vec![("index.json", old.to_string())]).unwrap());
        let saved = files::read_json(&folder.join("index.json")).unwrap();
        assert_eq!(saved[0]["file"], folder.join(id).to_string_lossy().as_ref());
        assert_eq!(saved[0]["unknown"], 5);
        assert!(synced_images(&folder).is_some());
        assert!(!install(&folder, vec![("index.json", "[]".into())]).unwrap());
        std::fs::write(folder.join(id), "photo").unwrap();
        std::fs::write(folder.join("articles.json"), "[]").unwrap();
        let mut sent = Sent::read(&folder);
        sent.images
            .extend([id.to_owned(), "articles.json".to_owned()]);
        sent.save(&folder).unwrap();
        assert!(synced_images(&folder).is_none());
        assert_eq!(free(home.path(), "p", 0, u64::MAX), 5);
        assert!(folder.join("articles.json").exists());
    }

    #[test]
    fn found_images_are_named_by_their_hash() {
        assert!(is_image("0123456789abcdef.jpg"));
        assert!(!is_image("0123456789abcdef.gif"));
        assert!(!is_image("photo.jpg"));
    }
}
