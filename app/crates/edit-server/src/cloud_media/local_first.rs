//! Prepare footage locally. A bounded lookup can reuse a landed master on
//! an online import. An unavailable relay leaves local preparation available.
use super::{local_path, masters, remember_local_original, Upload};
use crate::{
    import::{Made, Preparation, Progress},
    App,
};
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

#[derive(Clone)]
pub(crate) struct Prepared {
    pub local_video: bool,
    pub cloud: CloudMedia,
    uploads: Vec<Upload>,
    deferred: Option<serde_json::Map<String, serde_json::Value>>,
}
impl Prepared {
    pub(crate) fn pin_uploads(&self) -> crate::file_pins::Pins {
        crate::file_pins::pin(
            self.uploads
                .iter()
                .flat_map(|upload| std::iter::once(&upload.file).chain(upload.local.iter())),
        )
    }

    pub fn queue(self, app: &App) {
        let Some(app) = app.cloud_media.owner.upgrade() else {
            return;
        };
        let runtime = tokio::runtime::Handle::try_current()
            .ok()
            .or_else(|| app.effects.runtime());
        let _entered = runtime.as_ref().map(|handle| handle.enter());
        if let Some(args) = self.deferred {
            let _guard = app.cloud_media.registering.lock();
            let part = format!("{}#working", self.cloud.source);
            let key = crate::jobs::key_of("upload", "-", &part);
            if !app.jobs.owned(&key) {
                app.jobs
                    .begin("upload", "-", args, &part, Some("making it quick to scrub"));
                if let Some(job) = app.jobs.get(&key).filter(|_| runtime.is_some()) {
                    if resume(&app, &job).is_err() {
                        app.jobs
                            .put_off(&key, "the working copy's source is unavailable");
                    }
                }
            }
        }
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
    let meta = crate::drives::file_blocking(path, |path| path.symlink_metadata())
        .map_err(|e| e.to_string())?;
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
    let wanted = needed
        .saturating_add(floor)
        .saturating_add(super::claimed_bytes(app));
    let free = crate::cache_cleanup::free_bytes(&app.store.cache_dir());
    if free < wanted {
        if floor == crate::cache_cleanup::KEEP_FREE_BYTES {
            crate::cache_cleanup::ask_for_room(app, wanted);
        }
        let short = (wanted - free).div_ceil(1_000_000);
        return Err(format!(
            "not enough disk space to keep the source and its working copy (at least {short} MB more needed for this file)"
        ));
    }
    Ok(())
}
/// Never upload a user's path after they may have replaced it. Cache a
/// snapshot and compare the bytes to the content-addressed key before use.
/// Where the disk can, the snapshot shares the source's blocks (twin.rs): it's
/// there at once, takes no room, and the source, unchanged since it was
/// hashed, needs no second reading.
fn snapshot(app: &App, source: &Path, at: &Path, hex: &str) -> Result<(), String> {
    if at.exists() {
        file_size(at)?;
        if super::sha256_file(app, at)? != hex {
            return Err("the cached source has changed".to_owned());
        }
        return Ok(());
    }
    let dir = parent(at)?;
    let shares = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    if edit_engine::twin::share(source, shares.path()) {
        if super::sha256_file(app, source)? != hex {
            return Err("the source changed during import".to_owned());
        }
        shares.persist_noclobber(at).map_err(|e| e.to_string())?;
        return Ok(());
    }
    let staging = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    let mut input = crate::drives::file_blocking(source, |path| std::fs::File::open(path))
        .map_err(|e| e.to_string())?;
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
fn original_upload(path: &Path, key: &str, source: &str, item: &Made) -> Result<Upload, String> {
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
pub(super) fn stand_in(path: &Path, original: &Path) -> bool {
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

pub(crate) fn prepare(
    app: &App,
    item: &mut Made,
    origin: &str,
    progress: Progress<'_>,
) -> Result<Prepared, String> {
    video(app, item, origin, true, progress)
}

/// The same cache lock protects the source, master and preview until they are published.
fn making<'a>(app: &'a App, progress: Progress<'_>) -> parking_lot::MutexGuard<'a, ()> {
    let gate = &app.cloud_media.making;
    let guard = gate.try_lock().unwrap_or_else(|| {
        if let Some(report) = progress {
            report(Preparation::Queued);
        }
        gate.lock()
    });
    if let Some(report) = progress {
        report(Preparation::Preparing);
    }
    guard
}

fn video(
    app: &App,
    item: &mut Made,
    origin: &str,
    local: bool,
    progress: Progress<'_>,
) -> Result<Prepared, String> {
    let _making = making(app, progress);
    let began = std::time::Instant::now();
    let cache = app.store.cache_dir();
    let input = PathBuf::from(&item.path);
    let make_room = app
        .cloud_media
        .keep_free
        .load(std::sync::atomic::Ordering::Relaxed)
        == crate::cache_cleanup::KEEP_FREE_BYTES;
    if !make_room
        || app
            .cloud_media
            .stopping
            .load(std::sync::atomic::Ordering::Acquire)
    {
        room(app, 0)?;
    }
    let hex = super::sha256_file(app, &input)?;
    let source = format!("sha256:{hex}");
    let original_key = super::original_key(&hex, &item.name);
    let mut master_key = masters::master_key(&original_key);
    let working = if local {
        working_key(&source)
    } else {
        super::proxy_key(&source)
    }
    .ok_or("bad working copy key")?;
    let at = local_path(&cache, &working);
    let mut master = local_path(&cache, &master_key);
    let outside =
        !matches!(origin, "agent" | "voice" | "clean") && !original_key.ends_with(".master.mp4");

    let cached_source = local_path(&cache, &masters::source_key(&original_key));
    let raw = local_path(&cache, &original_key);
    let _cache_files = crate::file_pins::pin([&input, &cached_source, &raw, &master, &at]);
    let needed = if !cached_source.exists() && !raw.exists() {
        let working_estimate =
            (item.probe.duration.max(0.) * (1_800_000. + 128_000.) * 1.25 / 8.).ceil() as u64;
        file_size(&input)?.saturating_add(working_estimate)
    } else {
        0
    };
    if make_room {
        crate::cache_cleanup::prepare_import(app, needed);
    }
    room(app, needed)?;
    // Decode a stable, hash-checked source. A recording replaced while the
    // encoder runs must never populate another recording's cache keys.
    let folder = tempfile::tempdir_in(super::scratch_dir(&cache)?).map_err(|e| e.to_string())?;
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
    let ownable = local && masters::ownable(&stable, &item.probe);
    let mut made =
        outside && file_size(&master).is_ok() && masters::reusable(&stable, &master, true);
    let mut registered_master = false;
    if outside && !made {
        if let Some((key, destination, registered)) =
            landed_master(app, &source, &master_key, &stable, folder.path())
        {
            master_key = key;
            master = destination;
            made = true;
            registered_master = registered;
        }
    }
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
    let need_master = outside && !made && (!local || !masters::already_master(&input));
    if need_master || (!local && !has_working) {
        let video = folder.path().join("master.mp4");
        let proxy = folder.path().join("working.mp4");
        let goal = need_master.then_some(video.as_path());
        match masters::converted(app, &input, goal, &proxy, progress) {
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
                if !local && !has_working {
                    if goal.is_none() {
                        return Err(format!("the working copy could not be made: {error}"));
                    }
                    masters::converted(app, &input, None, &proxy, progress)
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
        uploads.push(original_upload(
            &here,
            &key,
            &format!("{source}#source"),
            item,
        )?);
        item.probe = edit_engine::media::probe(&master)?;
        (master_key, master)
    } else {
        let here = local_path(&cache, &original_key);
        keep(&here)?;
        (original_key, here)
    };
    let mut upload = original_upload(&path, &key, &source, item)?;
    upload.upload_original = !registered_master;
    remember_local_original(&cache, &key, &path);
    let size = upload.size;
    uploads.push(upload);
    // A restart must be able to finish either upload independently.
    let mut deferred = None;
    let proxy = if !local {
        // A legacy project publishes the shared proxy only after registering
        // the original. Both stages share a resumable row for this source.
        let main = uploads.last_mut().ok_or("missing original")?;
        main.proxy = Some(working.clone());
        main.local = Some(at.to_string_lossy().into_owned());
        working
    } else if has_working {
        let mut preview = original_upload(&at, &key, &source, item)?;
        preview.upload_original = false;
        preview.name = None;
        preview.proxy = Some(working.clone());
        preview.local = Some(preview.file.clone());
        uploads.push(preview);
        working
    } else if made || !ownable {
        // A link plays immediately. A quit leaves both the original and the
        // durable job intact. Never encode or download through the link.
        let link = folder.path().join("stand-in.mp4");
        fs::hard_link(&path, &link).map_err(|e| e.to_string())?;
        publish(&link, &at)?;
        deferred = serde_json::json!({
            "cache":cache, "working": working, "proxy":working, "source":source,
            "file":path, "originalKey":key,"probe":item.probe
        })
        .as_object()
        .cloned();
        working
    } else {
        key.clone()
    };
    uploads.retain(|upload| upload.upload_original || upload.proxy.is_some());
    item.path = super::playback_path(&proxy, app.port());
    crate::diag::info(
        "import",
        &format!(
            "{}: {:.0} min of footage ready in {:.1} s ({})",
            item.name,
            item.probe.duration / 60.0,
            began.elapsed().as_secs_f64(),
            if made { "as a master" } else { "as it came" }
        ),
    );
    Ok(Prepared {
        local_video: local,
        deferred,
        cloud: CloudMedia {
            source,
            original: key,
            proxy: Some(proxy),
            size,
        },
        uploads,
    })
}

fn landed_master(
    app: &App,
    source: &str,
    default_key: &str,
    input: &Path,
    scratch: &Path,
) -> Option<(String, PathBuf, bool)> {
    if !app.cloud.enabled() {
        return None;
    }
    let runtime = tokio::runtime::Handle::try_current()
        .ok()
        .or_else(|| app.effects.runtime())?;
    let cache = app.store.cache_dir();
    let prefix = format!("edit/originals/sha256/{}/", source.strip_prefix("sha256:")?);
    let (key, size, registered) = runtime.block_on(async {
        // The lookup ends when the relay answers or its deadline passes.
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            let row = super::get_record(app, source).await.ok().flatten();
            let key = super::ready_original(row.as_ref())
                .filter(|key| key.starts_with(&prefix) && crate::cloud::import_master_key(key))
                .unwrap_or_else(|| default_key.to_owned());
            let size = app.cloud.head(&key).await.ok().flatten()?.size;
            let registered = row.is_some_and(|row| {
                row.original_ready && row.original_key == key && row.bytes() == size
            });
            (size > 0).then_some((key, size, registered))
        })
        .await
        .ok()
        .flatten()
    })?;
    let dest = local_path(&cache, &key);
    let staged = scratch.join("cloud-master.mp4");
    room(app, size).ok()?;
    runtime
        .block_on(super::fetch_key(app, &key, &staged))
        .ok()?;
    if file_size(&staged).ok()? != size || !masters::reusable(input, &staged, true) {
        return None;
    }
    publish(&staged, &dest).ok()?;
    Some((key, dest, registered))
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
    let here =
        crate::drives::present_blocking(&input).map_err(|why| Resume::from(why.to_string()))?;
    if working_key(&source).as_ref() != Some(&working) || !super::valid_key(&original_key) || !here
    {
        return Err(Resume::Gone(
            "the working copy has no valid source".to_owned(),
        ));
    }
    let key = job.key.clone();
    let app = Arc::clone(app);
    tokio::spawn(async move {
        let cache = app.store.cache_dir();
        let at = local_path(&cache, &working);
        let _pinned = crate::file_pins::pin([&at, &input]);
        let _slot = app.cloud_media.working_slot.lock().await;
        let worker = Arc::clone(&app);
        let job = key.clone();
        let result = tokio::task::spawn_blocking(move || {
            room(&worker, 0)?;
            let hash = super::sha256_file(&worker, &input)?;
            if source
                .strip_prefix("sha256:")
                .is_some_and(|expected| expected != hash)
                && !original_key.ends_with(".master.mp4")
            {
                return Err("the working copy's source changed".to_owned());
            }
            if file_size(&at).is_err()
                || stand_in(&at, &input)
                || !masters::reusable(&input, &at, false)
            {
                let folder =
                    tempfile::tempdir_in(super::scratch_dir(&cache)?).map_err(|e| e.to_string())?;
                let proxy = folder.path().join("working.mp4");
                // A verified copy on another computer avoids a second encode.
                // Waiting for the relay must never delay the actual import.
                let remote = worker.cloud.enabled()
                    && tokio::runtime::Handle::current().block_on(async {
                        let head = tokio::time::timeout(
                            std::time::Duration::from_secs(15),
                            worker.cloud.head(&working),
                        )
                        .await;
                        let Ok(Ok(Some(head))) = head else {
                            return false;
                        };
                        head.size > 0
                            && room(&worker, head.size).is_ok()
                            && super::fetch_key(&worker, &working, &proxy).await.is_ok()
                    })
                    && masters::reusable(&input, &proxy, false);
                let stretches = if remote {
                    None
                } else {
                    Some(masters::checkpoints::make(
                        &worker, &input, &working, &hash, &job, &proxy,
                    )?)
                };
                room(&worker, 0)?;
                let _publish = worker.cloud_media.making.lock();
                publish(&proxy, &at)?;
                if let Some(dir) = stretches {
                    let _ = fs::remove_dir_all(dir);
                }
                // The window may have a decoder open on a stand-in link's
                // old inode. Refresh both aliases when the copy lands.
                worker.media.evicted(&at.to_string_lossy());
                worker.media.evicted(&input.to_string_lossy());
                worker.media.preview_landed(&working);
                if remote {
                    worker.media.uploaded(&working);
                    return Ok(());
                }
            }
            let path = at.to_string_lossy().into_owned();
            let upload = Upload {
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
            };
            // Journal the upload before crossing off the encode, including
            // if this worker is itself resuming an interrupted Bun row.
            super::upload_later(&worker, upload);
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);
        match result {
            Ok(()) => app.jobs.end(&key),
            Err(error) => {
                app.jobs.put_off(&key, &error);
            }
        }
    });
    Ok(())
}

/// Existing projects keep the original registered on the other machines.
/// A registry row can point at a master, including one made from the same
/// bytes under a different file name. Never upload raw bytes over that key.
fn registered(
    app: &App,
    item: &mut Made,
    hex: &str,
    record: super::Record,
    runtime: &tokio::runtime::Handle,
    recovering: bool,
    progress: Progress<'_>,
) -> Result<Prepared, String> {
    let source = format!("sha256:{hex}");
    let key = &record.original_key;
    if !super::valid_key(key) || !key.starts_with(&format!("edit/originals/sha256/{hex}/")) {
        return Err("the footage registry returned an unrelated original key".into());
    }
    let cache = app.store.cache_dir();
    let original = local_path(&cache, key);
    let input = Path::new(&item.path);
    // Earlier-video recovery can regenerate identical bytes before the
    // sweep's registry update is visible. Recheck the original in that case.
    let registered_ready = super::ready_original(Some(&record)).is_some();
    let ready = registered_ready
        && (!recovering
            || runtime
                .block_on(app.cloud.has(key))
                .map_err(|e| e.to_string())?);
    if key.ends_with(".master.mp4") {
        if !ready {
            return Err("the registered master is still uploading, try the import again".into());
        }
        if !original.is_file() {
            room(app, record.bytes())?;
            runtime.block_on(super::fetch_key(app, key, &original))?;
        }
        if !masters::reusable(input, &original, true) {
            return Err("the registered master doesn't match the imported video".into());
        }
        item.probe = edit_engine::media::probe(&original)?;
    } else {
        if !original.exists() {
            room(app, file_size(input)?)?;
        }
        snapshot(app, input, &original, hex)?;
    }
    let size = file_size(&original)?;
    if ready && record.bytes() != 0 && record.bytes() != size {
        return Err("the registered original size changed".into());
    }
    let mut upload = original_upload(&original, key, &source, item)?;
    upload.upload_original = !ready;
    let proxy = if let Some(proxy) = super::ready_proxy(Some(&record)) {
        if !super::previewable(&proxy) {
            return Err("invalid cloud preview key".into());
        }
        proxy
    } else {
        let proxy = super::proxy_key(&source).ok_or("no proxy key")?;
        let local = local_path(&cache, &proxy);
        let _held = making(app, progress);
        if file_size(&local).is_err()
            || stand_in(&local, &original)
            || !masters::reusable(&original, &local, false)
        {
            let dir =
                tempfile::tempdir_in(super::scratch_dir(&cache)?).map_err(|e| e.to_string())?;
            let pending = dir.path().join("preview.mp4");
            masters::converted(app, &original, None, &pending, progress)?;
            publish(&pending, &local)?;
        }
        upload.local = Some(local.to_string_lossy().into_owned());
        upload.proxy = Some(proxy.clone());
        proxy
    };
    remember_local_original(&cache, key, &original);
    item.path = super::playback_path(&proxy, app.port());
    let uploads = if upload.upload_original || upload.proxy.is_some() {
        vec![upload]
    } else {
        vec![]
    };
    Ok(Prepared {
        local_video: false,
        deferred: None,
        cloud: CloudMedia {
            source,
            original: key.clone(),
            proxy: Some(proxy),
            size,
        },
        uploads,
    })
}

/// A blocking import worker may wait once for a failed cloud connection per
/// batch. Local-first videos never enter this path, even during an outage.
pub(crate) fn shared(
    app: &App,
    item: &mut Made,
    origin: &str,
    waited: &mut bool,
    recovering: bool,
    progress: Progress<'_>,
) -> Result<Prepared, String> {
    use crate::outages::Destination;
    let owner = app.cloud_media.owner.upgrade().ok_or("Edit is stopping")?;
    let runtime = tokio::runtime::Handle::try_current()
        .ok()
        .or_else(|| app.effects.runtime())
        .ok_or("the cloud worker isn't running")?;
    let attempt = |made: &mut Made| -> Result<Prepared, String> {
        if let Some(report) = progress {
            report(Preparation::Preparing);
        }
        let path = PathBuf::from(&made.path);
        if made.probe.kind != MediaKind::Video {
            let uploaded =
                runtime.block_on(super::upload_made(&owner, &path, &made.probe, &made.name))?;
            made.path = uploaded.path;
            return Ok(Prepared {
                local_video: false,
                deferred: None,
                cloud: uploaded.cloud.ok_or("no media in the cloud")?,
                uploads: vec![],
            });
        }
        let hex = super::sha256_file(app, &path)?;
        let source = format!("sha256:{hex}");
        let result = if let Some(record) = runtime.block_on(super::get_record(app, &source))? {
            registered(app, made, &hex, record, &runtime, recovering, progress)?
        } else {
            video(app, made, origin, false, progress)?
        };
        super::carry_analysis(&app.store.cache_dir(), &path.to_string_lossy(), &made.path);
        Ok(result)
    };
    let down = || {
        [Destination::Relay, Destination::R2]
            .into_iter()
            .any(|dest| app.relay.outages.down(dest))
    };
    let mut made = item.clone();
    let result = match attempt(&mut made) {
        Err(why)
            if !*waited
                && down()
                && crate::failure::surely_words(&why) == Some(crate::failure::Kind::Passing) =>
        {
            *waited = true;
            let start = std::time::Instant::now();
            while down() {
                if app
                    .cloud_media
                    .stopping
                    .load(std::sync::atomic::Ordering::Relaxed)
                    || start.elapsed() >= std::time::Duration::from_secs(240)
                {
                    return Err(why);
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            made = item.clone();
            attempt(&mut made)?
        }
        result => result?,
    };
    *item = made;
    Ok(result)
}
