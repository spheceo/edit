//! Prepare footage locally. A bounded lookup can reuse a landed master on
//! an online import. An unavailable relay leaves local preparation available.
//!
//! A recording that can be read in its master's place (masters.rs `stands_in`)
//! is in the project as soon as it's hashed. `cloud.original` names the master
//! from the start, with no size yet (0). Here that key reads the recording
//! (`remember_local_original`) until `make_master` has the master at its own
//! path, says its size and sends it up; elsewhere it's an original still going
//! up. Nothing is ever sent to a master's key while `master_coming`. A master
//! that can't be made leaves the recording as the original, under its own key.
use super::{local_path, masters, remember_local_original, Upload};
use crate::fields::Fields as _;
use crate::ResultMessage;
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

fn preview_key(source: &str, local: bool) -> Option<String> {
    if local {
        working_key(source)
    } else {
        super::proxy_key(source)
    }
}

/// If the batch would be refused or evict cached footage, check which previews
/// are already here. Never hash a whole recording just for a space estimate.
pub(crate) fn admit_videos<'a>(
    app: &App,
    local: bool,
    files: impl Iterator<Item = &'a Made> + Clone,
) -> Result<(), String> {
    use crate::cache_cleanup::{admit_video_batch, free_bytes, usable};
    let bytes = |file: &Made| masters::working_bytes(file.probe.duration);
    let all = files.clone().map(bytes).fold(0_u64, u64::saturating_add);
    let cache = app.store.cache_dir();
    if all == 0 || usable(app, free_bytes(&cache)) >= all {
        return Ok(());
    }
    let known = super::hashes(app);
    let missing = files
        .filter(|item| {
            let path = Path::new(&item.path);
            !crate::drives::metadata_blocking(path)
                .ok()
                .and_then(|meta| super::known_hash(&known, path, &meta))
                .and_then(|hex| preview_key(&format!("sha256:{hex}"), local))
                .is_some_and(|key| {
                    let at = local_path(&cache, &key);
                    file_size(&at).is_ok() && !stand_in(&at, path)
                })
        })
        .map(bytes)
        .fold(0_u64, u64::saturating_add);
    admit_video_batch(app, missing)
}

#[derive(Clone)]
pub(crate) struct Prepared {
    pub local_video: bool,
    pub cloud: CloudMedia,
    uploads: Vec<Upload>,
    /// The working copy still to make, and the master.
    deferred: Option<Args>,
    master: Option<Args>,
}

type Args = serde_json::Map<String, serde_json::Value>;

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
        let later = |args: Args, part: &str, step: &str, start: Start| {
            let _guard = app.cloud_media.registering.lock();
            let key = crate::jobs::key_of("upload", "-", part);
            if app.jobs.owned(&key) {
                return;
            }
            app.jobs.begin("upload", "-", args, part, Some(step));
            if let Some(job) = app.jobs.get(&key).filter(|_| runtime.is_some()) {
                if start(&app, &job).is_err() {
                    app.jobs.put_off(&key, "its source is unavailable");
                }
            }
        };
        // First, so it's what the player reads while the master is made.
        if let Some(args) = self.deferred {
            let part = format!("{}#working", self.cloud.source);
            later(args, &part, "making it quick to scrub", resume);
        }
        if let Some(args) = self.master {
            let part = master_part(&self.cloud.original);
            later(args, &part, "making it smaller to keep", make_master);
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
    let meta = crate::drives::file_blocking(path, |path| path.symlink_metadata()).or_message()?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(format!("{} is not a complete local file", path.display()));
    }
    Ok(meta.len())
}
fn parent(path: &Path) -> Result<&Path, String> {
    let dir = path.parent().ok_or("no cache folder")?;
    fs::create_dir_all(dir).or_message()?;
    Ok(dir)
}
/// What an import cut off by Edit's own stopping is told: never how the import ended (script_import.rs).
pub(crate) const STOPPING: &str = "Edit is stopping the import";

pub(super) fn room(app: &App, needed: u64) -> Result<(), String> {
    use std::sync::atomic::Ordering;
    if app.cloud_media.stopping.load(Ordering::Acquire) {
        return Err(STOPPING.to_owned());
    }
    crate::cache_cleanup::import_room(app, needed)
}

/// Never upload a user's path after they may have replaced it. Cache a
/// snapshot and compare the bytes to the content-addressed key before use.
/// Where the disk can, the snapshot shares the source's blocks (twin.rs): it's
/// there at once, takes no room, and the source, unchanged since it was
/// hashed, needs no second reading.
fn snapshot(app: &App, source: &Path, at: &Path, hex: &str, working: u64) -> Result<(), String> {
    let admit = |extra: u64| {
        let needed = working.saturating_add(extra);
        if app
            .cloud_media
            .keep_free
            .load(std::sync::atomic::Ordering::Relaxed)
            == crate::cache_cleanup::KEEP_FREE_BYTES
        {
            crate::cache_cleanup::prepare_import(app, needed);
        }
        room(app, needed)
    };
    if at.exists() {
        admit(0)?;
        file_size(at)?;
        if super::sha256_file(app, at)? != hex {
            return Err("the cached source has changed".to_owned());
        }
        return Ok(());
    }
    let dir = parent(at)?;
    let shares = tempfile::NamedTempFile::new_in(dir).or_message()?;
    if edit_engine::twin::share(source, shares.path()) {
        // The clone already exists and shares its blocks. Charging for the
        // entire source again here used to strand completed cleans on APFS.
        admit(0)?;
        if super::sha256_file(app, source)? != hex {
            return Err("the source changed during import".to_owned());
        }
        shares.persist_noclobber(at).or_message()?;
        return Ok(());
    }
    admit(file_size(source)?)?;
    let staging = tempfile::NamedTempFile::new_in(dir).or_message()?;
    let mut input =
        crate::drives::file_blocking(source, |path| std::fs::File::open(path)).or_message()?;
    let mut output = staging.as_file();
    use sha2::{Digest, Sha256};
    use std::io::{Read, Write};
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 8 << 20];
    loop {
        let count = input.read(&mut buffer).or_message()?;
        if count == 0 {
            break;
        }
        room(app, working.saturating_add(count as u64))?;
        let block = buffer.get(..count).ok_or("source read failed")?;
        hash.update(block);
        output.write_all(block).or_message()?;
    }
    if format!("{:x}", hash.finalize()) != hex {
        return Err("the source changed during import".to_owned());
    }
    staging.persist_noclobber(at).or_message()?;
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
    fs::rename(temp, dest).or_message()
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
    let working = preview_key(&source, local).ok_or("bad working copy key")?;
    let at = local_path(&cache, &working);
    let mut master = local_path(&cache, &master_key);
    let outside =
        !matches!(origin, "agent" | "voice" | "clean") && !original_key.ends_with(".master.mp4");

    let cached_source = local_path(&cache, &masters::source_key(&original_key));
    let raw = local_path(&cache, &original_key);
    let _cache_files = crate::file_pins::pin([&input, &cached_source, &raw, &master, &at]);
    let working_bytes = if file_size(&at).is_ok()
        && !stand_in(&at, &input)
        && !stand_in(&at, &cached_source)
        && !stand_in(&at, &raw)
    {
        0
    } else {
        masters::working_bytes(item.probe.duration)
    };
    // Decode a stable, hash-checked source. A recording replaced while the
    // encoder runs must never populate another recording's cache keys.
    let folder = tempfile::tempdir_in(super::scratch_dir(&cache)?).or_message()?;
    let stable = if cached_source.is_file() {
        cached_source.clone()
    } else if raw.is_file() {
        raw.clone()
    } else {
        folder
            .path()
            .join(format!("source.{}", super::extension_of(&item.name)))
    };
    snapshot(app, &input, &stable, &hex, working_bytes)?;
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
    // A nonempty preview can still be corrupt. Recheck the budget before
    // replacing one that didn't pass the stream checks.
    if !has_working && working_bytes == 0 {
        room(app, masters::working_bytes(item.probe.duration))?;
    }
    let input = stable;
    let keep = |dest: &Path| -> Result<(), String> {
        if dest != input {
            parent(dest)?;
            if !dest.exists() {
                fs::hard_link(&input, dest).or_message()?;
            } else if super::sha256_file(app, dest)? != hex {
                return Err("the cached source changed while importing".to_owned());
            }
        }
        Ok(())
    };
    let need_master = outside && !made && (!local || !masters::already_master(&input));
    let stands_in = if need_master && local {
        masters::stands_in(&input)
    } else {
        None
    };
    if stands_in.is_none() && (need_master || (!local && !has_working)) {
        let video = folder.path().join("master.mp4");
        let proxy = folder.path().join("working.mp4");
        let goal = need_master.then_some(video.as_path());
        match masters::converted(app, &input, goal, Some(&proxy), progress) {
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
                crate::diag::warn!("masters", "{}: keeping the original: {error}", item.name);
                if !local && !has_working {
                    if goal.is_none() {
                        return Err(format!("the working copy could not be made: {error}"));
                    }
                    masters::converted(app, &input, None, Some(&proxy), progress)
                        .map_err(|why| format!("the working copy could not be made: {why}"))?;
                    publish(&proxy, &at)?;
                    has_working = true;
                }
            }
        }
    }
    room(app, 0)?;
    let mut uploads = Vec::new();
    let mut coming = None;
    let (key, path) = if let Some(probe) = stands_in {
        let kept = masters::source_key(&original_key);
        let here = local_path(&cache, &kept);
        keep(&here)?;
        uploads.push(original_upload(
            &here,
            &kept,
            &format!("{source}#source"),
            item,
        )?);
        item.probe = probe;
        coming = serde_json::json!({
            "master": master_key, "originalKey": master_key, "uploadOriginal": true, "file": here,
            "raw": original_key, "source": source, "name": item.name,
            "duration": item.probe.duration,
        })
        .as_object()
        .cloned();
        (master_key, here)
    } else if made {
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
    upload.upload_original = !registered_master && coming.is_none();
    remember_local_original(&cache, &key, &path);
    let size = if coming.is_some() { 0 } else { upload.size };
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
    } else if made || coming.is_some() || !ownable {
        // A link plays immediately. A quit leaves both the original and the
        // durable job intact. Never encode or download through the link.
        let link = folder.path().join("stand-in.mp4");
        fs::hard_link(&path, &link).or_message()?;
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
    crate::diag::info!(
        "import",
        "{}: {:.0} min of footage ready in {:.1} s ({})",
        item.name,
        item.probe.duration / 60.0,
        began.elapsed().as_secs_f64(),
        if made {
            "as a master"
        } else if coming.is_some() {
            "as it came, its master to come"
        } else {
            "as it came"
        }
    );
    Ok(Prepared {
        local_video: local,
        deferred,
        master: coming,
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
            .owned_string(field)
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
        let result = crate::blocking(move || {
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
                let folder = tempfile::tempdir_in(super::scratch_dir(&cache)?).or_message()?;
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

type Start = fn(&Arc<App>, &crate::jobs::Job) -> Result<(), crate::jobs::Resume>;

fn master_part(key: &str) -> String {
    format!("{key}#master")
}

/// Whether the master at `key` is still to be made here, so what this computer has there isn't it.
pub(crate) fn master_coming(app: &App, key: &str) -> bool {
    app.jobs
        .get(&crate::jobs::key_of("upload", "-", &master_part(key)))
        .is_some_and(|job| job.live() && job.args.get("made") != Some(&true.into()))
}

/// Whether the master of any of `media` is still to be made here.
pub(crate) fn any_coming(app: &App, media: &[edit_core::Media]) -> bool {
    media.iter().any(|one| {
        one.cloud
            .as_ref()
            .is_some_and(|cloud| master_coming(app, &cloud.original))
    })
}

/// Holds work that has to start from the master (a clean, whose copy is made of what it reads) until there is one, and
/// gives `media` back as the project has it then. `said` is told when there's something to wait for. It ends with the
/// master's job, or as Edit or the work stops. Blocking, and never while holding a place among the heavy work: the
/// master may need that place.
pub(crate) fn wait_for_masters(
    app: &App,
    project: &str,
    media: &mut [edit_core::Media],
    stopped: &dyn Fn() -> bool,
    said: &dyn Fn(&str),
) {
    if !any_coming(app, media) {
        return;
    }
    said("waiting for its footage's originals");
    let stopping = &app.cloud_media.stopping;
    while any_coming(app, media)
        && !stopped()
        && !stopping.load(std::sync::atomic::Ordering::Acquire)
    {
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    if let Some(live) = app.store.get(project) {
        for one in media {
            if let Some(now) = live.project.media(&one.id) {
                one.clone_from(now);
            }
        }
    }
}

/// Makes the master a project was given before there was one, then sends it up: the job `video` left, begun or gone on
/// with after a restart.
pub(super) fn make_master(
    app: &Arc<App>,
    job: &crate::jobs::Job,
) -> Result<(), crate::jobs::Resume> {
    use crate::jobs::Resume;
    let coming: Coming = serde_json::from_value(serde_json::Value::Object(job.args.clone()))
        .map_err(|_| Resume::Gone("not a master".to_owned()))?;
    if !crate::cloud::import_master_key(&coming.master) || !super::valid_key(&coming.raw) {
        return Err(Resume::Gone("not a master's key".to_owned()));
    }
    if !crate::drives::present_blocking(Path::new(&coming.file))
        .map_err(|why| Resume::from(why.to_string()))?
    {
        return Err(Resume::Gone("the recording is gone".to_owned()));
    }
    let (app, key) = (Arc::clone(app), job.key.clone());
    tokio::spawn(async move {
        let _slot = app.cloud_media.working_slot.lock().await;
        let (worker, job) = (Arc::clone(&app), key.clone());
        let done = crate::blocking(move || coming.make(&worker, &job))
            .await
            .and_then(|made| made);
        match done {
            Ok(()) => app.jobs.end(&key),
            Err(error) => {
                app.jobs.put_off(&key, &error);
            }
        }
    });
    Ok(())
}

/// A master on its way: the recording in its place, the key it goes to, and the recording's own should none come.
#[derive(serde::Deserialize)]
struct Coming {
    master: String,
    raw: String,
    file: String,
    source: String,
    name: String,
    duration: f64,
}

impl Coming {
    fn make(&self, app: &Arc<App>, job: &str) -> Result<(), String> {
        let cache = app.store.cache_dir();
        let (from, dest) = (PathBuf::from(&self.file), local_path(&cache, &self.master));
        let _pinned = crate::file_pins::pin([&from, &dest]);
        if !(file_size(&dest).is_ok() && masters::reusable(&from, &dest, true)) {
            room(app, file_size(&from)?)?;
            let folder = tempfile::tempdir_in(super::scratch_dir(&cache)?).or_message()?;
            let video = folder.path().join("master.mp4");
            let kept = masters::converted(app, &from, Some(&video), None, None);
            // Out of room or stopping isn't the recording's doing: made another time.
            room(app, 0)?;
            match kept {
                Ok(true) => {
                    let _publish = app.cloud_media.making.lock();
                    publish(&video, &dest)?;
                }
                Ok(false) => return self.keep_recording(app, job, &from),
                Err(error) => {
                    crate::diag::warn!("masters", "{}: keeping the original: {error}", self.name);
                    return self.keep_recording(app, job, &from);
                }
            }
        }
        self.settle(app, job, &self.master, &dest)
    }

    /// No master to keep: the recording is the original, at the key it has as it came.
    fn keep_recording(&self, app: &Arc<App>, job: &str, from: &Path) -> Result<(), String> {
        let here = local_path(&app.store.cache_dir(), &self.raw);
        if !here.exists() {
            parent(&here)?;
            fs::hard_link(from, &here).or_message()?;
        }
        self.settle(app, job, &self.raw, &here)?;
        Ok(())
    }

    /// `path` is the original now, at `key`: the projects that wait for it say so, and it goes up.
    fn settle(&self, app: &Arc<App>, job: &str, key: &str, path: &Path) -> Result<(), String> {
        let size = file_size(path)?;
        remember_local_original(&app.store.cache_dir(), key, path);
        name_original(app, &self.master, key, size)?;
        app.media.evicted(&path.to_string_lossy());
        app.jobs.patch(
            job,
            [("made".to_owned(), true.into())].into_iter().collect(),
        );
        super::upload_later(
            app,
            Upload {
                file: path.to_string_lossy().into_owned(),
                source: self.source.clone(),
                size,
                duration: self.duration,
                original_key: key.to_owned(),
                upload_original: true,
                proxy: None,
                local: None,
                remove_after: None,
                name: Some(self.name.clone()),
            },
        );
        Ok(())
    }
}

/// Every project here whose original is `was` has it at `key`, `size` bytes (blocking).
pub(super) fn name_original(app: &App, was: &str, key: &str, size: u64) -> Result<(), String> {
    let differs =
        |cloud: &CloudMedia| cloud.original == was && (cloud.original != key || cloud.size != size);
    for project in app.store.list() {
        if !app.store.get(&project.id).is_some_and(|live| {
            live.project
                .media
                .iter()
                .filter_map(|m| m.cloud.as_ref())
                .any(differs)
        }) {
            continue;
        }
        app.store.update(&project.id, "cloud", |live| {
            for cloud in live
                .media
                .iter_mut()
                .filter_map(|m| m.cloud.as_mut())
                .filter(|c| differs(c))
            {
                key.clone_into(&mut cloud.original);
                cloud.size = size;
            }
            Ok(())
        })?;
        app.cloud_projects.wrote(&project.id, false);
    }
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
    let ready =
        registered_ready && (!recovering || runtime.block_on(app.cloud.has(key)).or_message()?);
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
        snapshot(app, input, &original, hex, 0)?;
    }
    let size = file_size(&original)?;
    if ready && record.bytes() != 0 && record.bytes() != size {
        return Err("the registered original size changed".into());
    }
    let mut upload = original_upload(&original, key, &source, item)?;
    upload.upload_original = !ready;
    let proxy = if let Some(proxy) = super::ready_proxy(Some(&record)) {
        crate::reject_if(!super::previewable(&proxy), "invalid cloud preview key")?;
        proxy
    } else {
        let proxy = super::proxy_key(&source).ok_or("no proxy key")?;
        let local = local_path(&cache, &proxy);
        let _held = making(app, progress);
        if file_size(&local).is_err()
            || stand_in(&local, &original)
            || !masters::reusable(&original, &local, false)
        {
            let dir = tempfile::tempdir_in(super::scratch_dir(&cache)?).or_message()?;
            let pending = dir.path().join("preview.mp4");
            masters::converted(app, &original, None, Some(&pending), progress)?;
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
        master: None,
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
                master: None,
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]
    use super::*;
    use serde_json::json;

    #[test]
    fn import_preflight_counts_only_distinct_previews_of_unchanged_files_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(dir.path())).unwrap();
        let source = dir.path().join("cleaned.mp4");
        fs::write(&source, b"source").unwrap();
        let item = Made {
            path: source.to_string_lossy().into_owned(),
            name: "cleaned.mp4".into(),
            probe: edit_engine::media::Probe {
                kind: MediaKind::Video,
                duration: 1e12,
                width: 1920,
                height: 1080,
                fps: 30.,
                has_audio: true,
            },
        };
        let admit = || admit_videos(&app, true, std::iter::once(&item));
        assert!(admit().is_err());
        let hex = super::super::sha256_file(&app, &source).unwrap();
        let key = working_key(&format!("sha256:{hex}")).unwrap();
        let preview = local_path(&app.store.cache_dir(), &key);
        parent(&preview).unwrap();
        fs::hard_link(&source, &preview).unwrap();
        super::super::sha256_file(&app, &source).unwrap();
        assert!(admit().is_err());
        fs::remove_file(&preview).unwrap();
        fs::write(&preview, b"preview").unwrap();
        super::super::sha256_file(&app, &source).unwrap();
        admit().unwrap();
        fs::write(&source, b"replacement").unwrap();
        assert!(admit().is_err());
    }

    #[test]
    fn a_snapshot_charges_for_copied_blocks_and_always_reserves_the_working_copy() {
        use std::sync::atomic::Ordering;
        let dir = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(dir.path())).unwrap();
        let source = dir.path().join("cleaned.mp4");
        let dest = dir.path().join("kept.mp4");
        let probe = dir.path().join("trial.mp4");
        fs::File::create(&source)
            .unwrap()
            .set_len(64 << 20)
            .unwrap();
        let hex = super::super::sha256_file(&app, &source).unwrap();
        let shares = edit_engine::twin::share(&source, &probe);
        let keep = &app.cloud_media.keep_free;
        keep.store(u64::MAX, Ordering::Relaxed);
        assert!(snapshot(&app, &source, &dest, &hex, 1).is_err());
        assert!(!dest.exists());
        let free = crate::cache_cleanup::free_bytes(&app.store.cache_dir());
        keep.store(free.saturating_sub(32 << 20), Ordering::Relaxed);
        let result = snapshot(&app, &source, &dest, &hex, 1 << 20);
        assert_eq!(result.is_ok(), shares, "{result:?}");
        keep.store(0, Ordering::Relaxed);
        if !shares {
            snapshot(&app, &source, &dest, &hex, 1 << 20).unwrap();
        }
        fs::write(&source, b"replaced").unwrap();
        assert_eq!(file_size(&dest).unwrap(), 64 << 20);
        assert!(snapshot(&app, &source, &dest, "changed", 0).is_err());
    }

    /// A project whose recording stands in for a master nobody has made yet, and the job that makes it.
    fn waiting(home: &Path) -> (Arc<App>, String, Coming, String) {
        let mut config = crate::Config::new(home);
        config.port = 0;
        let app = App::open(&config).unwrap();
        let raw = format!("edit/originals/sha256/{}/camera.mp4", "a".repeat(64));
        let master = masters::master_key(&raw);
        let from = local_path(&app.store.cache_dir(), &masters::source_key(&raw));
        fs::create_dir_all(from.parent().unwrap()).unwrap();
        fs::write(&from, b"the recording").unwrap();
        remember_local_original(&app.store.cache_dir(), &master, &from);
        let mut project = Project::new("one".to_owned(), "One".to_owned(), Default::default());
        project.media.push(
            serde_json::from_value(json!({
                "id": "m1", "name": "camera.mp4", "kind": "video", "duration": 1,
                "path": super::super::playback_path("edit/proxies/camera.mp4", 0),
                "cloud": {"source": "sha256:a", "original": master, "size": 0}
            }))
            .unwrap(),
        );
        let id = project.id.clone();
        app.store.put(project, "test").unwrap();
        let args = json!({
            "master": master, "originalKey": master, "uploadOriginal": true, "file": from,
            "raw": raw, "source": "sha256:a", "name": "camera.mp4", "duration": 1.0,
        });
        let job = app.jobs.begin(
            "upload",
            "-",
            args.as_object().unwrap().clone(),
            &master_part(&master),
            None,
        );
        (app, id, serde_json::from_value(args).unwrap(), job)
    }

    #[tokio::test]
    async fn a_recording_no_master_comes_of_is_the_original_as_it_came() {
        let home = tempfile::tempdir().unwrap();
        let (app, id, coming, job) = waiting(home.path());
        let original = || {
            let cloud = app.store.get(&id).unwrap().project.media[0].cloud.clone();
            cloud.map(|cloud| (cloud.original, cloud.size)).unwrap()
        };
        assert!(master_coming(&app, &coming.master));
        assert_eq!(original(), (coming.master.clone(), 0));

        coming
            .keep_recording(&app, &job, Path::new(&coming.file))
            .unwrap();

        assert!(!master_coming(&app, &coming.master));
        assert_eq!(original(), (coming.raw.clone(), 13));
        let here = super::super::local_original(&app.store.cache_dir(), &coming.raw, false);
        assert_eq!(fs::read(here.unwrap()).unwrap(), b"the recording");
        // The recording goes up at its own key, never at the master's.
        let sent: Vec<_> = app
            .jobs
            .list_kind("upload")
            .into_iter()
            .filter(|one| one.key != job)
            .map(|one| one.args["originalKey"].clone())
            .collect();
        assert_eq!(sent, [json!(coming.raw)]);
    }

    #[test]
    fn work_that_starts_from_the_master_waits_for_it_or_until_its_stopped() {
        let home = tempfile::tempdir().unwrap();
        let (app, id, coming, job) = waiting(home.path());
        let mut media = app.store.get(&id).unwrap().project.media.clone();
        let said = std::cell::Cell::new(0);
        wait_for_masters(&app, &id, &mut media, &|| true, &|_| {
            said.set(said.get() + 1);
        });
        assert_eq!((said.get(), media[0].cloud.as_ref().unwrap().size), (1, 0));

        let (worker, key) = (Arc::clone(&app), coming.master.clone());
        let ends = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            name_original(&worker, &key, &key, 9).unwrap();
            worker.jobs.end(&job);
        });
        wait_for_masters(&app, &id, &mut media, &|| false, &|_| {});
        ends.join().unwrap();
        assert_eq!(media[0].cloud.as_ref().unwrap().size, 9);
        wait_for_masters(&app, &id, &mut media, &|| false, &|_| {
            said.set(said.get() + 1);
        });
        assert_eq!(said.get(), 1);
    }
}
