//! Prepare footage locally, with no registry or relay requests on the import
//! path. Only enqueue uploads after the project's write succeeded.
use super::{local_path, masters, remember_local_original, Upload};
use crate::{import::Made, App};
use edit_core::{CloudMedia, MediaKind, Project};
use std::os::unix::fs::MetadataExt;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) const WORKING: &str = "edit/proxies/v720/";

pub(crate) fn chosen(project: &Project) -> bool {
    project.local_media
        || project
            .media
            .iter()
            .filter_map(|m| m.cloud.as_ref()?.proxy.as_deref())
            .any(|key| key.starts_with(WORKING))
}
pub(crate) fn eligible(project: &Project) -> bool {
    chosen(project)
        || !project
            .media
            .iter()
            .any(|media| media.kind == MediaKind::Video && media.cloud.is_some())
}
fn working_key(source: &str) -> Option<String> {
    let (kind, id) = source.split_once(':')?;
    (matches!(kind, "drive" | "youtube" | "sha256") && super::drive_id_ok(id))
        .then(|| format!("{WORKING}{kind}/{id}.mp4"))
}

pub(crate) struct Prepared {
    pub cloud: CloudMedia,
    uploads: Vec<Upload>,
}
impl Prepared {
    pub fn queue(self, app: &App) {
        let Some(app) = app.cloud_media.owner.upgrade() else {
            return;
        };
        let runtime = tokio::runtime::Handle::try_current()
            .ok()
            .or_else(|| app.effects.runtime());
        let _entered = runtime.as_ref().map(|handle| handle.enter());
        for upload in self.uploads {
            if runtime.is_some() {
                super::upload_later(&app, upload);
            } else {
                // A cold, synchronous import has no executor. Preserve the work
                // in the same form that jobs::resume accepts at startup.
                app.jobs.begin(
                    "upload",
                    "-",
                    super::args_of(&upload),
                    &super::upload_part(&upload),
                    None,
                );
            }
        }
    }
}

fn file_size(path: &Path) -> Result<u64, String> {
    let meta = path.symlink_metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(format!("{} is not a complete local file", path.display()));
    }
    Ok(meta.len())
}
fn parent(path: &Path) -> Result<&Path, String> {
    let dir = path.parent().ok_or("no cache folder")?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    Ok(dir)
}
pub(super) fn room(app: &App, needed: u64) -> Result<(), String> {
    use std::sync::atomic::Ordering;
    if app.cloud_media.stopping.load(Ordering::Acquire) {
        return Err("Edit is stopping the import".to_owned());
    }
    let floor = app.cloud_media.keep_free.load(Ordering::Relaxed);
    if crate::cache_cleanup::free_bytes(&app.store.cache_dir()) < needed.saturating_add(floor) {
        return Err("not enough disk space to keep the source and its working copy".to_owned());
    }
    Ok(())
}
/// Never upload a user's path after they may have replaced it. Cache a
/// snapshot and compare the bytes to the content-addressed key before use.
fn snapshot(app: &App, source: &Path, at: &Path, hex: &str) -> Result<(), String> {
    if at.exists() {
        file_size(at)?;
        if super::sha256_file(app, at)? != hex {
            return Err("the cached source has changed".to_owned());
        }
        return Ok(());
    }
    let dir = parent(at)?;
    let staging = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    let mut input = std::fs::File::open(source).map_err(|e| e.to_string())?;
    let mut output = staging.as_file();
    use sha2::{Digest, Sha256};
    use std::io::{Read, Write};
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 8 << 20];
    loop {
        let count = input.read(&mut buffer).map_err(|e| e.to_string())?;
        if count == 0 {
            break;
        }
        room(app, count as u64)?;
        let block = buffer.get(..count).ok_or("source read failed")?;
        hash.update(block);
        output.write_all(block).map_err(|e| e.to_string())?;
    }
    if format!("{:x}", hash.finalize()) != hex {
        return Err("the source changed during import".to_owned());
    }
    staging.persist_noclobber(at).map_err(|e| e.to_string())?;
    Ok(())
}
fn original(path: &Path, key: &str, source: &str, item: &Made) -> Result<Upload, String> {
    Ok(Upload {
        file: path.to_string_lossy().into_owned(),
        source: source.to_owned(),
        size: file_size(path)?,
        duration: item.probe.duration,
        original_key: key.to_owned(),
        upload_original: true,
        proxy: None,
        local: None,
        remove_after: None,
        name: Some(item.name.clone()),
    })
}
fn stand_in(path: &Path, original: &Path) -> bool {
    let Ok(meta) = path.symlink_metadata() else {
        return false;
    };
    meta.is_symlink()
        || original
            .metadata()
            .is_ok_and(|m| m.dev() == meta.dev() && m.ino() == meta.ino())
}
fn publish(temp: &Path, dest: &Path) -> Result<(), String> {
    parent(dest)?;
    fs::rename(temp, dest).map_err(|e| e.to_string())
}

pub(crate) fn prepare(app: &App, item: &mut Made, origin: &str) -> Result<Prepared, String> {
    let _making = app.cloud_media.making.lock();
    let cache = app.store.cache_dir();
    let input = PathBuf::from(&item.path);
    room(app, 0)?;
    let hex = super::sha256_file(app, &input)?;
    let source = format!("sha256:{hex}");
    let original_key = super::original_key(&hex, &item.name);
    let master_key = masters::master_key(&original_key);
    let working = working_key(&source).ok_or("bad working copy key")?;
    let at = local_path(&cache, &working);
    let master = local_path(&cache, &master_key);
    let outside =
        !matches!(origin, "agent" | "voice" | "clean") && !original_key.ends_with(".master.mp4");

    let cached_source = local_path(&cache, &masters::source_key(&original_key));
    if !cached_source.exists() && !local_path(&cache, &original_key).exists() {
        let working_estimate =
            (item.probe.duration.max(0.) * (1_800_000. + 128_000.) * 1.25 / 8.).ceil() as u64;
        room(app, file_size(&input)?.saturating_add(working_estimate))?;
    }
    // Decode a stable, hash-checked source. A recording replaced while the
    // encoder runs must never populate another recording's cache keys.
    let folder = tempfile::tempdir_in(super::scratch_dir(&cache)?).map_err(|e| e.to_string())?;
    let raw = local_path(&cache, &original_key);
    let stable = if cached_source.is_file() {
        cached_source.clone()
    } else if raw.is_file() {
        raw.clone()
    } else {
        folder
            .path()
            .join(format!("source.{}", super::extension_of(&item.name)))
    };
    snapshot(app, &input, &stable, &hex)?;
    let ownable = masters::ownable(&stable, &item.probe);
    let mut made =
        outside && file_size(&master).is_ok() && masters::reusable(&stable, &master, true);
    let mut has_working = file_size(&at).is_ok()
        && !stand_in(&at, &input)
        && !stand_in(&at, &stable)
        && masters::reusable(&stable, &at, false);
    let input = stable;
    let keep = |dest: &Path| -> Result<(), String> {
        if dest != input {
            parent(dest)?;
            if !dest.exists() {
                fs::hard_link(&input, dest).map_err(|e| e.to_string())?;
            } else if super::sha256_file(app, dest)? != hex {
                return Err("the cached source changed while importing".to_owned());
            }
        }
        Ok(())
    };
    if (outside && !made) || (!has_working && (made || !ownable)) {
        let video = folder.path().join("master.mp4");
        let proxy = folder.path().join("working.mp4");
        let goal = (outside && !made).then_some(video.as_path());
        match masters::converted(app, &input, goal, &proxy) {
            Ok(keep) => {
                if keep {
                    publish(&video, &master)?;
                    made = true;
                }
                if !has_working && (made || !ownable) {
                    publish(&proxy, &at)?;
                    has_working = true;
                }
            }
            Err(error) => {
                room(app, 0)?;
                crate::diag::warn(
                    "masters",
                    &format!("{}: keeping the original: {error}", item.name),
                );
                if !has_working && (made || !ownable) {
                    if goal.is_none() {
                        return Err(format!("the working copy could not be made: {error}"));
                    }
                    masters::converted(app, &input, None, &proxy)
                        .map_err(|why| format!("the working copy could not be made: {why}"))?;
                    publish(&proxy, &at)?;
                    has_working = true;
                }
            }
        }
    }
    room(app, 0)?;
    let mut uploads = Vec::new();
    let (key, path) = if made {
        let key = masters::source_key(&original_key);
        let here = local_path(&cache, &key);
        keep(&here)?;
        uploads.push(original(&here, &key, &format!("{source}#source"), item)?);
        item.probe = edit_engine::media::probe(&master)?;
        (master_key, master)
    } else {
        let here = local_path(&cache, &original_key);
        keep(&here)?;
        (original_key, here)
    };
    let upload = original(&path, &key, &source, item)?;
    remember_local_original(&cache, &key, &path);
    let size = upload.size;
    uploads.push(upload);
    // A restart must be able to finish either upload independently.
    let proxy = if has_working {
        let mut preview = original(&at, &key, &source, item)?;
        preview.upload_original = false;
        preview.name = None;
        preview.proxy = Some(working.clone());
        preview.local = Some(preview.file.clone());
        uploads.push(preview);
        working
    } else {
        key.clone()
    };
    item.path = super::playback_path(&proxy, app.port());
    Ok(Prepared {
        cloud: CloudMedia {
            source,
            original: key,
            proxy: Some(proxy),
            size,
        },
        uploads,
    })
}

/// Old Bun rows may still hold a temporary hardlink or symlink. The verified
/// replacement is renamed over the link, never written through it.
pub(super) fn resume(app: &Arc<App>, job: &crate::jobs::Job) -> Result<(), crate::jobs::Resume> {
    use crate::jobs::Resume;
    let text = |field: &str| {
        job.args
            .get(field)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| Resume::Gone("not a working copy".to_owned()))
    };
    let working = text("working")?;
    let source = text("source")?;
    let original_key = text("originalKey")?;
    let input = PathBuf::from(text("file")?);
    if working_key(&source).as_ref() != Some(&working)
        || !super::valid_key(&original_key)
        || !input.is_file()
    {
        return Err(Resume::Gone(
            "the working copy has no valid source".to_owned(),
        ));
    }
    let key = job.key.clone();
    let app = Arc::clone(app);
    tokio::spawn(async move {
        let worker = Arc::clone(&app);
        let out = tokio::task::spawn_blocking(move || {
            let _making = worker.cloud_media.making.lock();
            let cache = worker.store.cache_dir();
            let at = local_path(&cache, &working);
            if file_size(&at).is_err()
                || stand_in(&at, &input)
                || !masters::reusable(&input, &at, false)
            {
                let folder =
                    tempfile::tempdir_in(super::scratch_dir(&cache)?).map_err(|e| e.to_string())?;
                let proxy = folder.path().join("working.mp4");
                room(&worker, 0)?;
                masters::converted(&worker, &input, None, &proxy)?;
                publish(&proxy, &at)?;
            }
            let path = at.to_string_lossy().into_owned();
            Ok::<_, String>(Upload {
                file: path.clone(),
                source,
                size: file_size(&at)?,
                duration: edit_engine::media::probe(&at)?.duration,
                original_key,
                upload_original: false,
                proxy: Some(working),
                local: Some(path),
                remove_after: None,
                name: None,
            })
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);
        let result = match out {
            Ok(upload) => super::run_upload(&app, &upload, &key).await,
            Err(error) => Err(error),
        };
        match result {
            Ok(()) => app.jobs.end(&key),
            Err(error) => {
                app.jobs.put_off(&key, &error);
            }
        }
    });
    Ok(())
}
