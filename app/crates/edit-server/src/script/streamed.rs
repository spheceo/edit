//! Footage that goes to the cloud as it's imported (script/streamed.ts): each recording's original goes to Edit's
//! originals (R2 at `edit/originals/<source>/<name>`, and the media registry, `edit:getMedia`/`edit:putMedia`), as the
//! handoff would have put it. A YouTube video is downloaded by yt-dlp into the script's `.originals/` (a dot folder the
//! script's sync, recordings and room rounds leave alone), uploaded, and kept while there's room. One the cloud has
//! already is read from there and never downloaded again. `edit-shared.json` says what's in the cloud
//! (`[{source, key, file}]`), so the handoff shares the words and never uploads the footage again.
//!
//! A Drive recording goes up beside its import (cloud_media's drive_copy.rs), so it's noted there once the cloud has it
//! whole (`note_drive`, asked by storage.rs's rounds). Until Dec 25 it never was: a script made from Drive videos kept
//! every one on the computer that imported it for good, as the only copy (31 GB for one script).

use crate::fields::Fields as _;
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value};

use super::{sources, store};
use crate::cloud::Verb;
use crate::files::write_atomic;
use crate::{diag, App};

/// How long a cloud original's address works for the FFmpeg that reads it.
const READ_SECONDS: u64 = 6 * 3600;

/// A file name as Edit keeps it in a key: no slashes or control characters, at most 120 characters (a long one
/// keeps its extension).
pub fn segment(name: &str) -> String {
    let replaced: String = name
        .chars()
        .map(|char| {
            if matches!(char, '/' | '\\' | ':' | '\0') {
                '_'
            } else {
                char
            }
        })
        .collect();
    let cleaned: String = replaced
        .trim_start_matches('.')
        .chars()
        .filter(|char| !char.is_control())
        .collect::<String>()
        .trim()
        .to_owned();
    let cleaned = if cleaned.is_empty() {
        "footage.mp4".to_owned()
    } else {
        cleaned
    };
    if cleaned.chars().count() <= 120 {
        return cleaned;
    }
    let extension = cleaned
        .rsplit_once('.')
        .map(|(_, extension)| extension)
        .filter(|extension| extension.len() < 10)
        .map(|extension| format!(".{extension}"))
        .unwrap_or_default();
    format!(
        "{}{extension}",
        cleaned.chars().take(110).collect::<String>().trim()
    )
}

/// Where a recording's original is in Edit's originals.
pub fn original_key(source: &str, name: &str) -> String {
    format!(
        "edit/originals/{}/{}",
        source.replacen(':', "/", 1),
        segment(name)
    )
}

// One recording per source, and one current source per local file. A pending
// upload must never be treated as a second copy by storage cleanup.
static SHARED: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
fn entries(dir: &Path) -> Vec<Value> {
    crate::files::optional_json(dir.join("edit-shared.json")).unwrap_or_default()
}

pub fn keep_shared(dir: &Path, file: Option<&Path>, source: &str, key: &str) {
    remember(dir, file, source, key, false);
}

pub(crate) fn remember(dir: &Path, file: Option<&Path>, source: &str, key: &str, pending: bool) {
    let _lock = SHARED.lock();
    let path = dir.join("edit-shared.json");
    let relative = file
        .and_then(|file| file.strip_prefix(dir).ok())
        .map(|p| p.to_string_lossy().replace('\\', "/"));
    let mut kept = entries(dir);
    kept.retain(|one| {
        one.text("source") != source
            && relative
                .as_ref()
                .is_none_or(|file| one.text("file") != file)
    });
    let mut entry = json!({"source":source,"key":key,"file":relative});
    if pending {
        store::object(&mut entry).insert("pending".into(), Value::Bool(true));
    }
    kept.push(entry);
    let _ = write_atomic(&path, store::pretty(&json!(kept)).as_bytes());
}

fn master(entry: &Value) -> Option<(&str, &str)> {
    let source = entry.text("source");
    let key = entry.text("key");
    let sha = source.strip_prefix("sha256:")?;
    (sha.len() == 64
        && sha.bytes().all(|c| c.is_ascii_hexdigit())
        && key.starts_with(&format!("edit/originals/sha256/{sha}/"))
        && !key.contains("..")
        && !key.ends_with('/'))
    .then_some((source, key))
}

/// A repeated URL or local path cannot tell us which original to use.
fn unique_positions<'a>(rows: &'a [Value], field: &str) -> HashMap<&'a str, Option<usize>> {
    let mut positions = HashMap::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        positions
            .entry(row.text(field))
            .and_modify(|slot| *slot = None)
            .or_insert(Some(index));
    }
    positions
}

/// Most saves change no keys. Copy the transcript only if a part gained an original.
pub(super) fn with_shared_keys<'a>(dir: &Path, script: &'a Value) -> Cow<'a, Value> {
    let mut keyed = Cow::Borrowed(script);
    if script.text("sourceKind") != "compilation" {
        return keyed;
    }
    let mut candidates = store::parts(script)
        .iter()
        .enumerate()
        .filter(|(_, part)| {
            part.get("mediaSource").is_none()
                && matches!(super::imports::drive_of(part.text("url")), Ok((true, _)))
        })
        .peekable();
    if candidates.peek().is_none() {
        return keyed;
    }
    let kept = entries(dir);
    let manifest: Value =
        crate::files::optional_json(dir.join("compilation/videos.json")).unwrap_or_default();
    let videos = unique_positions(manifest.items("videos"), "url");
    let files = unique_positions(&kept, "file");
    for (position, part) in candidates {
        let Some(Some(index)) = videos.get(part.text("url")) else {
            continue;
        };
        let file = format!("compilation/{index:02}.mp4");
        let Some(Some(row)) = files.get(file.as_str()) else {
            continue;
        };
        let Some(row) = kept.get(*row).filter(|r| !store::truthy(r.get("pending"))) else {
            continue;
        };
        let Some((source, key)) = master(row) else {
            continue;
        };
        if let Some(part) = keyed
            .to_mut()
            .get_mut("parts")
            .and_then(|parts| parts.get_mut(position))
        {
            let fields = store::object(part);
            fields.insert("mediaSource".into(), json!(source));
            fields.insert("originalKey".into(), json!(key));
        }
    }
    keyed
}

// The file may have been replaced while its old upload was finishing.
pub(crate) fn landed(app: &App, dir: &Path, source: &str, key: &str) {
    {
        let _lock = SHARED.lock();
        let mut kept = entries(dir);
        let Some(row) = kept
            .iter_mut()
            .find(|row| row.text("source") == source && row.text("key") == key)
        else {
            return;
        };
        if store::object(row).remove("pending").is_some() {
            let _ = write_atomic(
                &dir.join("edit-shared.json"),
                store::pretty(&json!(kept)).as_bytes(),
            );
        }
    }
    stamp(app, dir);
}

fn stamp(app: &App, dir: &Path) {
    let gate = app.script.save_lock(dir);
    let _held = gate.lock();
    let Ok(script) = store::read(dir) else { return };
    if let Cow::Owned(keyed) = with_shared_keys(dir, &script) {
        let _ = app.script.write(dir, &keyed);
    }
}

pub(super) fn settle_pending(app: &Arc<App>) {
    let app = Arc::downgrade(app);
    tokio::spawn(async move {
        let Some(data) = app.upgrade().map(|app| super::data_of(&app)) else {
            return;
        };
        for id in store::ids(&data) {
            let Some(app) = app.upgrade() else { return };
            let Ok(dir) = store::script_dir(&data, &id) else {
                continue;
            };
            if !dir.join("edit-shared.json").is_file() || !app.script.sees(&app, &data, &id) {
                continue;
            }
            if app.cloud.enabled() {
                for entry in entries(&dir)
                    .iter()
                    .filter(|row| store::truthy(row.get("pending")))
                {
                    let Some((source, key)) = master(entry) else {
                        continue;
                    };
                    let file = entry.text("file");
                    if !file.starts_with("compilation/") || file.contains("..") {
                        continue;
                    }
                    let path = dir.join(file);
                    let weak = Arc::downgrade(&app);
                    let (dir, source, key) = (dir.clone(), source.to_owned(), key.to_owned());
                    tokio::spawn(async move {
                        while let Some(app) = weak.upgrade() {
                            let job = crate::jobs::key_of("upload", "-", &source);
                            let busy = app.cloud_media.uploading_now(&path.to_string_lossy())
                                || app
                                    .jobs
                                    .get(&job)
                                    .is_some_and(|j| j.state == crate::jobs::State::Running);
                            if !busy {
                                if crate::cloud_media::get_record(&app, &source)
                                    .await
                                    .is_ok_and(|r| {
                                        crate::cloud_media::ready_original(r.as_ref()).as_deref()
                                            == Some(key.as_str())
                                    })
                                {
                                    landed(&app, &dir, &source, &key);
                                }
                                break;
                            }
                            drop(app);
                            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                        }
                    });
                }
            }
            stamp(&app, &dir);
            tokio::task::yield_now().await;
        }
    });
}

/// How long a Drive recording the cloud didn't have yet waits to be asked about again.
const ASK_AGAIN_MS: u64 = 60 * 60_000;

/// A Drive file the script in `dir` was imported from whole: its copy here, and its source in Edit's originals.
#[derive(Debug, PartialEq)]
struct FromDrive {
    file: String,
    source: String,
    size: u64,
}

/// The Drive recordings `dir` keeps that `edit-shared.json` doesn't name (blocking): a compilation's by its link
/// (`compilation/NN.mp4`), a case's by the list its import kept (`drive/NN.ext`).
fn unnoted(dir: &Path) -> Vec<FromDrive> {
    let read =
        |name: &str| -> Value { crate::files::optional_json(dir.join(name)).unwrap_or_default() };
    let list = |value: &Value, field: &str| -> Vec<Value> { value.items(field).to_vec() };
    let videos = list(&read("compilation/videos.json"), "videos");
    let recordings = list(&read("drive/manifest.json"), "recordings");
    let compiled =
        videos.iter().enumerate().filter_map(|(at, video)| {
            match super::imports::drive_of(video.text("url")) {
                Ok((false, id)) => Some((format!("compilation/{at:02}.mp4"), id)),
                _ => None,
            }
        });
    let case = recordings.iter().enumerate().map(|(at, one)| {
        let extension = super::imports::extension(one.text("name"));
        (
            format!("drive/{at:02}.{extension}"),
            one.text("id").to_owned(),
        )
    });
    let mut kept = entries(dir);
    let mut out = Vec::new();
    for (file, id) in compiled.chain(case).filter(|(_, id)| !id.is_empty()) {
        let source = format!("drive:{id}");
        // One copy of a source is noted: a second of the same video stays.
        if kept.iter().any(|row| {
            row.text("file") == file
                || (row.text("source") == source && !row.text("file").is_empty())
        }) {
            continue;
        }
        let Some(size) = whole_size(&dir.join(&file)) else {
            continue;
        };
        kept.push(json!({"source": source, "file": file}));
        out.push(FromDrive { file, source, size });
    }
    out
}

/// A plain file's size, when it has any.
fn whole_size(path: &Path) -> Option<u64> {
    std::fs::symlink_metadata(path)
        .ok()
        .filter(|meta| meta.is_file() && meta.len() > 0)
        .map(|meta| meta.len())
}

/// Notes the Drive recordings of script `id` that Edit's originals have whole, so its copies here may be left to the
/// cloud as any other footage: how many. Only one at its own Drive key, registered as ready, and as large there as here;
/// `asked` is when each was last asked about.
pub async fn note_drive(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    asked: &mut std::collections::HashMap<PathBuf, u64>,
) -> usize {
    if !app.cloud.enabled() {
        return 0;
    }
    let now = crate::files::now_ms();
    let found = {
        let (app, data, id) = (Arc::clone(app), data.to_path_buf(), id.to_owned());
        crate::spawn_blocking(move || {
            let dir = store::script_dir(&data, &id).ok()?;
            if !settled(&app, &data, &id, &dir) {
                return None;
            }
            let found: Vec<FromDrive> = unnoted(&dir)
                .into_iter()
                // The script's own recording, which its sync keeps at the script's own keys.
                .filter(|one| app.script.sync.file_key(&data, &id, &one.file).is_none())
                .collect();
            (!found.is_empty()).then_some((dir, found))
        })
        .await
    };
    let Ok(Some((dir, mut found))) = found else {
        return 0;
    };
    found.retain(|one| {
        asked
            .get(&dir.join(&one.file))
            .is_none_or(|at| now.saturating_sub(*at) >= ASK_AGAIN_MS)
    });
    if found.is_empty() {
        return 0;
    }
    let sources: Vec<String> = found.iter().map(|one| one.source.clone()).collect();
    // Unreachable is no answer: asked again next round.
    let Ok(records) = crate::cloud_media::list_records(app, &sources).await else {
        return 0;
    };
    let mut noted = 0;
    for one in found {
        let path = dir.join(&one.file);
        let key = records
            .iter()
            .find(|record| record.source == one.source && [0, one.size].contains(&record.bytes()))
            .and_then(|record| crate::cloud_media::ready_original(Some(record)))
            .filter(|key| {
                one.source
                    .strip_prefix("drive:")
                    .is_some_and(|file| crate::cloud_media::drive_copy::matching(file, key))
            });
        if let Some(key) = key {
            let Ok(head) = app.cloud.head(&key).await else {
                continue;
            };
            if head.is_some_and(|head| head.size == one.size) {
                let (worker, data, id, dir) = (
                    Arc::clone(app),
                    data.to_path_buf(),
                    id.to_owned(),
                    dir.clone(),
                );
                let kept = crate::spawn_blocking(move || {
                    // Still the script as it was read, and the same file.
                    let same = settled(&worker, &data, &id, &dir) && unnoted(&dir).contains(&one);
                    if same {
                        keep_shared(&dir, Some(&dir.join(&one.file)), &one.source, &key);
                    }
                    same
                })
                .await;
                noted += usize::from(kept.unwrap_or(false));
                continue;
            }
        }
        asked.insert(path, now);
    }
    if noted > 0 {
        diag::info!(
            "script",
            "{}: {noted} Drive recording{} noted as in the cloud",
            super::cloud::named(id, ""),
            if noted == 1 { " is" } else { "s are" }
        );
    }
    noted
}

/// A finished script nothing works on, that this computer may change and an archive didn't take.
fn settled(app: &App, data: &Path, id: &str, dir: &Path) -> bool {
    let ready = app
        .script
        .lists
        .row_of(dir)
        .or_else(|| store::read(dir).ok())
        .is_some_and(|row| row.text("status") == "ready");
    ready
        && !app.script.working(id)
        && !super::archive::archived(data, id)
        && app
            .script
            .locks
            .may_write(id, &app.cloud_projects.timing())
            .is_ok()
}

/// Where a recording's original is in the cloud, and an address FFmpeg reads it from.
#[derive(Clone, Debug)]
pub struct InCloud {
    pub source: String,
    pub key: String,
    pub name: String,
    pub size: u64,
    pub url: String,
    /// This Mac's whole copy, read in place of `url`.
    pub here: Option<PathBuf>,
}

/// Edit's own copy of YouTube video `id`, read in place of asking YouTube: a whole one a script on this Mac imported
/// (`from_youtube` keeps it in the script's `.originals/youtube-<id>/` while there's room), else an address of the
/// cloud's original; None when neither is there. Dec 19: JJ's style references were the videos he'd just imported,
/// and every one was asked of YouTube again, which met its bot check.
pub async fn own_copy(app: &App, id: &str) -> Option<String> {
    let scripts = store::scripts_root(&super::data_of(app));
    let folder = format!("youtube-{id}");
    let here = crate::blocking_default(move || {
        std::fs::read_dir(&scripts)
            .ok()?
            .flatten()
            .filter_map(|script| {
                std::fs::read_dir(script.path().join(".originals").join(&folder)).ok()
            })
            .flat_map(|files| files.flatten())
            .map(|file| file.path())
            .find(|path| {
                // A download underway is `<name>.downloading-<digest>.mp4` (sources.rs `fetch_through`).
                path.file_name().is_some_and(|name| {
                    let name = name.to_string_lossy();
                    name.ends_with(".mp4") && !name.contains(".downloading-")
                }) && std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
            })
    })
    .await;
    if let Some(here) = here {
        return Some(here.to_string_lossy().into_owned());
    }
    let record = app
        .cloud
        .query("edit:getMedia", &json!({"source": format!("youtube:{id}")}))
        .await
        .ok()?;
    if record.get("originalReady") != Some(&json!(true)) {
        return None;
    }
    let key = record.string("originalKey")?;
    app.cloud
        .presign(key, Verb::Get, Some(READ_SECONDS), false)
        .await
        .ok()
}

/// A YouTube video's original in Edit's originals: the cloud's when it's there, else downloaded here and put there.
pub async fn from_youtube(
    app: &Arc<App>,
    dir: &Path,
    url: &str,
    on_percent: Option<Arc<dyn Fn(u32) + Send + Sync>>,
) -> Result<InCloud, String> {
    let id = sources::video_id(url).ok_or_else(|| format!("{url} isn't a YouTube video link."))?;
    let source = format!("youtube:{id}");
    let record = app
        .cloud
        .query("edit:getMedia", &json!({"source": source}))
        .await?;
    let known_key = record.owned_string("originalKey");
    if record.get("originalReady") == Some(&json!(true)) {
        if let Some(key) = &known_key {
            let url = app
                .cloud
                .presign(key, Verb::Get, Some(READ_SECONDS), false)
                .await?;
            keep_shared(dir, None, &source, key);
            return Ok(InCloud {
                source,
                key: key.clone(),
                name: record
                    .string("name")
                    .map_or_else(|| format!("{id}.mp4"), str::to_owned),
                size: record.unsigned("size").unwrap_or(0),
                url,
                here: None,
            });
        }
    }
    let title = sources::title(app, url)
        .await
        .unwrap_or_else(|_| id.clone());
    let name = segment(&format!("{title} [{id}].mp4"));
    let key = known_key.unwrap_or_else(|| original_key(&source, &name));
    if record.is_null() {
        app.cloud
            .mutation(
                "edit:putMedia",
                &json!({"source": source, "name": name, "originalKey": key, "size": 0}),
            )
            .await?;
    }
    let path = dir
        .join(".originals")
        .join(format!("youtube-{id}"))
        .join(&name);
    let fail = |error: String| {
        let (app, source) = (Arc::clone(app), source.clone());
        async move {
            // Half a video is never left as the original: none is ready until this one is.
            let _ = app
                .cloud
                .mutation(
                    "edit:putMedia",
                    &json!({"source": source, "originalReady": false}),
                )
                .await;
            error
        }
    };
    if let Err(error) = sources::fetch_video(app, url, &path, on_percent, None).await {
        let _ = std::fs::remove_dir_all(path.parent().unwrap_or(&path));
        return Err(fail(error).await);
    }
    let size = std::fs::metadata(&path).map_or(0, |meta| meta.len());
    if let Err(error) = app.cloud.upload_file(&path, &key, None, None).await {
        return Err(fail(error.message().to_owned()).await);
    }
    app.cloud
        .mutation(
            "edit:putMedia",
            &json!({"source": source, "originalReady": true, "size": size}),
        )
        .await?;
    keep_shared(dir, Some(&path), &source, &key);
    let url = app
        .cloud
        .presign(&key, Verb::Get, Some(READ_SECONDS), false)
        .await?;
    diag::info!(
        "script",
        "YouTube {id} downloaded and put in Edit's originals ({} MB); its copy on {} stays while there's room",
        size / 1_000_000,
        app.machine
    );
    Ok(InCloud {
        source,
        key,
        name,
        size,
        url,
        here: Some(path),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_kept_as_edit_keys_it() {
        assert_eq!(segment("a/b:c.mp4"), "a_b_c.mp4");
        assert_eq!(segment("..hidden.mp4"), "hidden.mp4");
        assert_eq!(segment(""), "footage.mp4");
        let long = format!("{}.mp4", "x".repeat(200));
        assert_eq!(segment(&long), format!("{}.mp4", "x".repeat(110)));
        assert_eq!(
            original_key("youtube:abc", "T [abc].mp4"),
            "edit/originals/youtube/abc/T [abc].mp4"
        );
    }
}

#[test]
#[allow(clippy::unwrap_used)]
fn drive_recordings_not_noted_yet_are_found_once_each() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path();
    let link = |id: &str| json!({"url": format!("https://drive.google.com/file/d/{id}/view")});
    let write = |name: &str, bytes: &str| {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    };
    let (one, two, three) = (
        "1aaaaaaaaaaaaaaaa",
        "1bbbbbbbbbbbbbbbb",
        "1cccccccccccccccc",
    );
    write(
        "compilation/videos.json",
        &json!({"videos": [
            link(one),
            {"url": "https://youtu.be/dQw4w9WgXcQ"},
            {"url": format!("https://drive.google.com/drive/folders/{two}")},
            link(one),
            link(two),
            link(three),
        ]})
        .to_string(),
    );
    for at in [0, 1, 2, 3, 5] {
        write(&format!("compilation/{at:02}.mp4"), "video");
    }
    write(
        "drive/manifest.json",
        &json!({"recordings": [{"id": two, "name": "A.MOV"}]}).to_string(),
    );
    write("drive/00.mov", "case");
    keep_shared(
        dir,
        Some(&dir.join("compilation/05.mp4")),
        &format!("drive:{three}"),
        "edit/originals/drive/x/x.mp4",
    );
    // Not a YouTube video, a folder, the same video twice, one that isn't here, or one that's noted.
    let found = |file: &str, id: &str, size| FromDrive {
        file: file.to_owned(),
        source: format!("drive:{id}"),
        size,
    };
    assert_eq!(
        unnoted(dir),
        [
            found("compilation/00.mp4", one, 5),
            found("drive/00.mov", two, 4)
        ]
    );
}

#[test]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
fn pending_folder_copy_cannot_be_evicted_or_advertised_as_uploaded() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path();
    let url = "https://drive.google.com/drive/folders/1abcdefghijklmnopqrstuvwxyz";
    let script = json!({"sourceKind":"compilation","parts":[{"url":url}]});
    std::fs::create_dir(dir.join("compilation")).unwrap();
    std::fs::write(
        dir.join("compilation/videos.json"),
        json!({"videos":[{"url":url}]}).to_string(),
    )
    .unwrap();
    let file = dir.join("compilation/00.mp4");
    let source = format!("sha256:{}", "f".repeat(64));
    let key = original_key(&source, "joined.mp4");
    remember(dir, Some(&file), &source, &key, true);
    assert!(super::storage::shared(dir).is_empty());
    assert!(matches!(with_shared_keys(dir, &script), Cow::Borrowed(_)));
    keep_shared(dir, Some(&file), &source, &key);
    assert_eq!(super::storage::shared(dir)["compilation/00.mp4"], key);
    let stamped = with_shared_keys(dir, &script);
    assert_eq!(stamped["parts"][0]["mediaSource"], source);
    assert_eq!(stamped["parts"][0]["originalKey"], key);
    assert!(matches!(with_shared_keys(dir, &stamped), Cow::Borrowed(_)));
    assert!(script["parts"][0].get("mediaSource").is_none());

    let row = entries(dir).pop().unwrap();
    let shared = dir.join("edit-shared.json");
    crate::files::write_json(&shared, &[&row, &row]).unwrap();
    assert!(matches!(with_shared_keys(dir, &script), Cow::Borrowed(_)));
    crate::files::write_json(&shared, &[row]).unwrap();
    let manifest = dir.join("compilation/videos.json");
    crate::files::write_json(&manifest, &json!({"videos":[{"url":url},{"url":url}]})).unwrap();
    assert!(matches!(with_shared_keys(dir, &script), Cow::Borrowed(_)));
    crate::files::write_json(&manifest, &json!({"videos":[{"url":url}]})).unwrap();
    keep_shared(dir, Some(&file), &source, &format!("{key}/../stale"));
    assert!(matches!(with_shared_keys(dir, &script), Cow::Borrowed(_)));
}
