//! Background media work (apps/server/src/media.ts): each file's scrub
//! preview, light preview, thumbnail strip and waveform, made by the engine
//! in-process (edit-engine's `media`), one file at a time, and its status
//! kept and told to the page (`{type: "media", path, status}` events).
//!
//! Previews are small enough to stream over Wi-Fi: H.264 with a keyframe every
//! half second and no B-frames, the sound a separate AAC file. Footage runs in
//! one background lane (previews, thumbnails and waveforms share it: separate
//! lanes added up to more memory than an 8 GB Mac has), pictures in a lane of
//! their own so a still's thumbnail never waits behind minutes of footage. Each
//! lane is one thread of its own: a request only queues work and returns.
//!
//! Streamed previews are checked once per key. An upload wins over a missing
//! answer that started before it landed. Ancillary work yields to playback.

use crate::fields::{Fields as _, WriteFields as _};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;

use edit_core::{Media, MediaKind, Project};
use edit_engine::media::{self as engine, CachePaths, Probe};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{json, Value};

use crate::events::Events;
use crate::files::is_file;
use crate::http::host::{query_param, PLAYBACK_ROUTE};
use crate::{diag, ResultMessage};

/// Waveform resolution (media.ts `PEAKS_PER_SECOND`).
pub const PEAKS_PER_SECOND: u32 = engine::PEAKS_PER_SECOND;
pub const THUMB_HEIGHT: u32 = engine::THUMB_HEIGHT;
/// Thumbnails this far apart (seconds) or more are each read where they are (media.ts `LONG_THUMB_INTERVAL`).
const LONG_THUMB_INTERVAL: f64 = 20.0;
/// A preview's progress is told to the page when it has moved this much.
const PROGRESS_STEP: f32 = 0.01;

mod sources;
pub(crate) use sources::{by_id, Sources};
pub use sources::{is_voiceover, sound_source};

/// Footage or sound Edit reads as it is (media.ts `isMediaPath`).
pub fn is_media_path(path: &Path) -> bool {
    let ext = extension(path);
    engine::VIDEO_EXTENSIONS.contains(&ext.as_str())
        || engine::AUDIO_EXTENSIONS.contains(&ext.as_str())
}

/// A still image (png, jpg…), which imports as a clip of footage.
pub fn is_image_path(path: &Path) -> bool {
    engine::is_image_path(path)
}

/// A path's extension, lowercased ("" when it has none).
pub fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

/// A media's probe, as it was taken when it came in.
pub fn probe_of(media: &Media) -> Probe {
    Probe {
        kind: media.kind,
        duration: media.duration,
        width: media.width,
        height: media.height,
        fps: media.fps,
        has_audio: media.has_audio,
    }
}

/// The cloud key a streamed preview's loopback address reads (cloud_playback.ts `playbackKey`), or `None` for a file.
pub fn playback_key(source: &str) -> Option<String> {
    let rest = source.strip_prefix("http://127.0.0.1:")?;
    let path = rest.get(rest.find('/')?..)?;
    let (route, query) = path.split_once('?').unwrap_or((path, ""));
    if route != PLAYBACK_ROUTE {
        return None;
    }
    query_param(query, "key").filter(|key| !key.is_empty())
}

/// The cloud key a media's `kind` of file streams from (cloud_media.ts `streamKey`): its proxy (a retired pieced
/// proxy's original), for the preview kinds only.
pub fn stream_key(cloud: Option<&edit_core::CloudMedia>, kind: &str) -> Option<String> {
    let cloud = cloud?;
    if !matches!(kind, "proxy" | "audio" | "light") {
        return None;
    }
    let raw = cloud.proxy.as_deref()?;
    let key = if raw.starts_with("edit/pieces/") {
        cloud.original.as_str()
    } else {
        raw
    };
    crate::cloud::valid_key(key).then(|| key.to_owned())
}

/// Where this machine keeps its copy of cloud `key` (cloud_media.ts `localPath`).
pub fn cloud_local_path(cache: &Path, key: &str) -> PathBuf {
    cache
        .join("cloud")
        .join(key.strip_prefix("edit/").unwrap_or(key))
}

/// Whether `path` is this machine's copy of a cloud file (media.ts `isLocalCopy`).
pub fn is_local_copy(cache: &Path, path: &str) -> bool {
    let under = |root: &Path| Path::new(path).starts_with(root.join("cloud"));
    under(cache) || std::fs::canonicalize(cache).is_ok_and(|real| under(&real))
}

/// The cache identity, with a bounded stat for sources on other volumes.
pub(crate) fn source_key(path: &Path) -> String {
    drive_source_key(path).unwrap_or_else(|_| engine::key_with_metadata(path, None))
}

fn drive_source_key(path: &Path) -> std::io::Result<String> {
    if crate::drives::drive_of(path).is_none() {
        return Ok(engine::media_key(path));
    }
    match crate::drives::metadata_blocking(path) {
        Ok(meta) => Ok(engine::key_with_metadata(path, Some(&meta))),
        Err(why) if why.kind() == std::io::ErrorKind::NotFound => {
            Ok(engine::key_with_metadata(path, None))
        }
        Err(_) => Err(crate::drives::silent(path)),
    }
}

/// A file's version: its length and modification time in hex (routes.ts `fileStamp`).
pub fn file_stamp(path: &Path) -> Option<String> {
    let meta = crate::drives::metadata_blocking(path).ok()?;
    let ms = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis();
    Some(format!("{:x}-{ms:x}", meta.len()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    Pending,
    Working,
    Ready,
    Failed,
    Skipped,
    Waiting,
}

/// A number as JavaScript writes it: whole numbers without a fraction.
fn js_number<S: serde::Serializer>(value: &f32, to: S) -> Result<S::Ok, S::Error> {
    let value = f64::from(*value);
    if value.fract() == 0.0 && value.abs() < 9e15 {
        to.serialize_i64(value as i64)
    } else {
        to.serialize_f64((value * 1e6).round() / 1e6)
    }
}

/// A file's status (media.ts `MediaStatus`), in the field order it's always been written in.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Status {
    pub proxy: Stage,
    #[serde(serialize_with = "js_number")]
    pub proxy_progress: f32,
    /// The light preview (720p, ~1.5 Mbit/s) for watching from another machine.
    pub light: Stage,
    pub thumbs: Stage,
    pub thumb_count: u32,
    pub peaks: Stage,
    /// `pending` = not requested (it costs money, so it never starts on its own).
    pub transcript: Stage,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript_retry_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One piece of background work in a lane.
type Task = Box<dyn FnOnce() + Send>;

/// One thread that does its queue's work in turn (media.ts's `Semaphore(1)`s), started with its first task.
struct Lane {
    name: &'static str,
    sender: Mutex<Option<mpsc::Sender<Task>>>,
}

impl Lane {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            sender: Mutex::new(None),
        }
    }

    fn push(&self, mut task: Task, stopped: &AtomicBool) -> bool {
        let mut sender = self.sender.lock();
        if stopped.load(Ordering::Acquire) {
            return false;
        }
        if let Some(send) = sender.as_ref() {
            // A disconnected channel returns the exact task it didn't deliver.
            // Only that task can be retried, never one a worker already started.
            let Err(undelivered) = send.send(task) else {
                return true;
            };
            task = undelivered.0;
        }
        let (send, receive) = mpsc::channel::<Task>();
        let spawned = edit_engine::util::spawn_named(self.name, move || {
            edit_engine::util::background_thread();
            task();
            for task in receive {
                task();
            }
        });
        *sender = spawned.ok().map(|_| send);
        sender.is_some()
    }

    fn stop(&self) {
        self.sender.lock().take();
    }
}

const MISSING_IN_CLOUD: &str =
    "Its proxy isn't in the cloud: the footage can't play until it's imported again.";

#[derive(Default)]
struct Verdicts {
    known: HashMap<String, (u64, bool)>,
    checking: HashSet<String>,
}

impl Verdicts {
    fn get(&self, key: &str, now: u64) -> Option<bool> {
        let &(checked, there) = self.known.get(key)?;
        (now.saturating_sub(checked) <= if there { 600_000 } else { 60_000 }).then_some(there)
    }

    fn answer(&mut self, key: &str, there: bool, asked: u64, now: u64) -> bool {
        if !there
            && self
                .known
                .get(key)
                .is_some_and(|&(at, yes)| yes && at >= asked)
        {
            return true;
        }
        self.known.insert(key.to_owned(), (now, there));
        there
    }
}

struct Shared {
    owner: std::sync::Weak<crate::App>,
    verdicts: Mutex<Verdicts>,
    cache: PathBuf,
    events: Events,
    statuses: Mutex<HashMap<String, Status>>,
    processing: Mutex<HashSet<String>>,
    stopped: AtomicBool,
    background: Lane,
    images: Lane,
    /// Sources whose loudness analysis is made already (or being made).
    warmed: Mutex<HashSet<String>>,
    /// The local files each project's native window was last told to read (native_sources.rs).
    handed: Mutex<HashMap<String, HashSet<String>>>,
    // A key remains after the last stream lands. The window draws that project for this session.
    native: Mutex<HashMap<String, HashSet<String>>>,
}

/// Every file's background work and status (media.ts `Processor`).
#[derive(Clone)]
pub struct Processor {
    shared: Arc<Shared>,
}

impl Processor {
    pub fn new(cache: PathBuf, events: Events) -> Self {
        Self::owned(cache, events, std::sync::Weak::new())
    }

    pub(crate) fn owned(
        cache: PathBuf,
        events: Events,
        owner: std::sync::Weak<crate::App>,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                owner,
                verdicts: Mutex::default(),
                cache,
                events,
                statuses: Mutex::new(HashMap::new()),
                processing: Mutex::new(HashSet::new()),
                stopped: AtomicBool::new(false),
                background: Lane::new("media-previews"),
                images: Lane::new("media-pictures"),
                warmed: Mutex::new(HashSet::new()),
                handed: Mutex::new(HashMap::new()),
                native: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Stops the work queued and starts no more (the file under way finishes: the engine's own steps can't be cut).
    pub fn stop(&self) {
        self.shared.stopped.store(true, Ordering::Release);
        self.shared.background.stop();
        self.shared.images.stop();
        self.shared.processing.lock().clear();
    }

    fn stopped(&self) -> bool {
        self.shared.stopped.load(Ordering::Acquire)
    }

    pub fn cache(&self) -> &Path {
        &self.shared.cache
    }

    /// `source`'s folder in the cache (tools.ts `mediaCache`): its previews, analysis and clean state.
    pub fn media_dir(&self, source: &str) -> PathBuf {
        self.shared.cache.join(source_key(Path::new(source)))
    }

    /// Where `source`'s previews and analysis are kept in the cache.
    pub fn paths(&self, source: &str) -> CachePaths {
        self.paths_for_key(&source_key(Path::new(source)))
    }

    fn paths_for_key(&self, key: &str) -> CachePaths {
        CachePaths::in_dir(&self.shared.cache.join(key))
    }

    /// Notes the files project `id`'s native window was told to read.
    pub fn hand(&self, id: &str, files: HashSet<String>) {
        self.shared.handed.lock().insert(id.to_owned(), files);
    }

    pub(crate) fn mark_native(&self, id: &str, streams: HashSet<String>) {
        self.shared.native.lock().insert(id.to_owned(), streams);
    }

    pub(crate) fn is_native(&self, id: &str) -> bool {
        self.shared.native.lock().contains_key(id)
    }

    pub(crate) fn preview_landed(&self, key: &str) {
        let told: Vec<_> = self
            .shared
            .native
            .lock()
            .iter_mut()
            .filter_map(|(id, keys)| keys.remove(key).then(|| id.clone()))
            .collect();
        for id in told {
            self.shared
                .events
                .emit_value(json!({"type":"native-sources","id":id}));
        }
    }

    /// The cache's cleaner took `path` (a file or a folder): each project whose window was told to read something
    /// there hears it (`{type: "native-sources", id}`) and asks for its sources again (native_preview.ts `evicted`).
    pub fn evicted(&self, path: &str) {
        let told: Vec<String> = {
            let mut handed = self.shared.handed.lock();
            let ids: Vec<String> = handed
                .iter()
                .filter(|(_, files)| {
                    files
                        .iter()
                        .any(|file| file == path || file.starts_with(&format!("{path}/")))
                })
                .map(|(id, _)| id.clone())
                .collect();
            for id in &ids {
                handed.remove(id);
            }
            ids
        };
        for id in told {
            self.shared
                .events
                .emit_value(json!({"type": "native-sources", "id": id}));
        }
    }

    /// Forgets what's known of a media key (its files were removed).
    pub fn forget_key(&self, key: &str) {
        self.shared.statuses.lock().remove(key);
    }

    /// Background work still owns this media key's files.
    pub fn busy_key(&self, key: &str) -> bool {
        self.shared.processing.lock().contains(key)
    }

    pub(crate) fn uploaded(&self, key: &str) {
        let now = crate::files::now_ms();
        self.shared.verdicts.lock().answer(key, true, now, now);
    }

    fn proxy_status(&self, source: &str, mut status: Status) -> Status {
        let Some(key) = playback_key(source)
            .filter(|k| crate::cloud::valid_key(k) && crate::cloud_media::previewable(k))
        else {
            return status;
        };
        let Some(app) = self.shared.owner.upgrade() else {
            return status;
        };
        if self.stopped()
            || !app.cloud.enabled()
            || app.cloud_media.going_up(&key)
            || is_file(&cloud_local_path(self.cache(), &key))
        {
            return status;
        }
        let now = crate::files::now_ms();
        let mut verdicts = self.shared.verdicts.lock();
        match verdicts.get(&key, now) {
            Some(false) => {
                status.proxy = Stage::Failed;
                status.proxy_progress = 0.;
                status.error = Some(MISSING_IN_CLOUD.into());
            }
            None if !verdicts.checking.contains(&key) => {
                let Ok(runtime) = tokio::runtime::Handle::try_current() else {
                    return status;
                };
                verdicts.checking.insert(key.clone());
                let source = source.to_owned();
                runtime.spawn(async move {
                    let result = app.cloud.head(&key).await;
                    {
                        let mut verdicts = app.media.shared.verdicts.lock();
                        verdicts.checking.remove(&key);
                        let Ok(head) = result else { return };
                        if head.is_none() && app.cloud_media.going_up(&key) {
                            return;
                        }
                        verdicts.answer(&key, head.is_some(), now, crate::files::now_ms());
                    }
                    let status = app.media.status(&source);
                    app.media
                        .shared
                        .events
                        .emit_value(json!({"type":"media","path":source,"status":status}));
                });
            }
            _ => {}
        }
        status
    }

    pub fn status(&self, source: &str) -> Status {
        match drive_source_key(Path::new(source)) {
            Ok(key) => self.status_for_key(source, &key),
            Err(why) => {
                let key = engine::key_with_metadata(Path::new(source), None);
                Status {
                    proxy: Stage::Waiting,
                    error: Some(why.to_string()),
                    ..self.status_from_disk(source, &key)
                }
            }
        }
    }

    fn status_for_key(&self, source: &str, key: &str) -> Status {
        let known = self.shared.statuses.lock().get(key).cloned();
        self.proxy_status(
            source,
            known.unwrap_or_else(|| self.status_from_disk(source, key)),
        )
    }

    /// What the cache says of a source when nothing in this run has looked at it yet.
    fn status_from_disk(&self, source: &str, key: &str) -> Status {
        let paths = self.paths_for_key(key);
        let thumb_count = crate::files::optional_json::<Value>(&paths.thumbs_meta)
            .and_then(|meta| meta.unsigned("count"))
            .and_then(|count| u32::try_from(count).ok())
            .unwrap_or(0);
        let streamed = playback_key(source).is_some();
        // A streamed proxy is ready unless the cloud confirms it is absent.
        let proxied = streamed || is_file(&paths.proxy_done);
        let ready = |done: bool| if done { Stage::Ready } else { Stage::Pending };
        Status {
            proxy: ready(proxied),
            proxy_progress: if proxied { 1.0 } else { 0.0 },
            light: if streamed {
                Stage::Skipped
            } else {
                ready(is_file(&paths.light))
            },
            thumbs: ready(thumb_count > 0 && is_file(&paths.thumbs)),
            thumb_count,
            peaks: ready(is_file(&paths.peaks)),
            transcript: ready(is_file(&paths.transcript)),
            transcript_error: None,
            transcript_retry_at: None,
            error: None,
        }
    }

    /// Changes `source`'s status and tells the page.
    pub fn set(&self, source: &str, change: impl FnOnce(&mut Status)) {
        let key = source_key(Path::new(source));
        let status = {
            let mut statuses = self.shared.statuses.lock();
            let entry = match statuses.get_mut(&key) {
                Some(entry) => entry,
                None => {
                    let fresh = self.status_from_disk(source, &key);
                    statuses.entry(key).or_insert(fresh)
                }
            };
            change(entry);
            entry.clone()
        };
        self.shared.events.emit_value(json!({
            "type": "media",
            "path": source,
            "status": self.proxy_status(source,status),
        }));
    }

    /// Starts whatever work is missing for `source`; safe to call again and again. `whole`: it plays as it is, with
    /// no preview copies (a coded effect's render carrying its alpha below its picture).
    pub fn ensure(&self, source: &str, probe: &Probe, whole: bool) {
        if self.stopped() {
            return;
        }
        // A cloud proxy still being made in the cloud: nothing here to work on yet.
        if is_local_copy(&self.shared.cache, source) && !is_file(Path::new(source)) {
            return;
        }
        let image = probe.kind == MediaKind::Image;
        if image || whole {
            self.set(source, |status| {
                status.proxy = Stage::Skipped;
                status.light = Stage::Skipped;
                if image {
                    status.peaks = Stage::Skipped;
                }
            });
        }
        let key = source_key(Path::new(source));
        if !self.shared.processing.lock().insert(key.clone()) {
            return;
        }
        let paths = self.paths(source);
        if let Some(dir) = paths.proxy.parent() {
            // Each step says its own failure to write.
            let _ = std::fs::create_dir_all(dir);
        }
        let me = self.clone();
        let source_owned = source.to_owned();
        let probe = probe.clone();
        let task_key = key.clone();
        let task: Task = Box::new(move || {
            if !me.stopped() {
                let source = source_owned.as_str();
                let done = edit_engine::util::catch("processing media", || {
                    me.process(source, &probe, &paths, whole);
                });
                if let Err(said) = done {
                    if !me.stopped() {
                        diag::error!(
                            "media",
                            "processing {} crashed: {said}",
                            diag::scrub(source)
                        );
                        me.set(source, |status| {
                            for stage in [
                                &mut status.thumbs,
                                &mut status.peaks,
                                &mut status.proxy,
                                &mut status.light,
                            ] {
                                if *stage == Stage::Working {
                                    *stage = Stage::Failed;
                                }
                            }
                            status.error = Some(format!("processing crashed ({said})"));
                        });
                    }
                }
            }
            me.shared.processing.lock().remove(&task_key);
        });
        let copying = !image
            && !whole
            && playback_key(source).is_none()
            && self.status(source).proxy != Stage::Ready;
        if !copying {
            if let (Some(app), Ok(runtime)) = (
                self.shared.owner.upgrade(),
                tokio::runtime::Handle::try_current(),
            ) {
                if !app.blocks.idle() {
                    let blocks = Arc::clone(&app.blocks);
                    let me = self.clone();
                    runtime.spawn(async move {
                        if blocks.when_idle(|| me.stopped()).await {
                            me.enqueue(task, image, &key);
                        }
                    });
                    return;
                }
            }
        }
        self.enqueue(task, image, &key);
    }

    fn enqueue(&self, task: Task, image: bool, key: &str) {
        let lane = if image {
            &self.shared.images
        } else {
            &self.shared.background
        };
        if !lane.push(task, &self.shared.stopped) {
            self.shared.processing.lock().remove(key);
        }
    }

    /// Every file of `project` that's here (or streamed) made ready to play (routes.ts `getProject`).
    pub fn ensure_project(&self, project: &Project) {
        self.ensure_for_review(project, false);
    }

    pub(crate) fn ensure_for_review(&self, project: &Project, defer_local_video: bool) {
        for media in &project.media {
            if defer_local_video && media.kind == MediaKind::Video && media.cloud.is_none() {
                continue;
            }
            if media.cloud.is_none()
                && !crate::drives::present_blocking(Path::new(&media.path)).unwrap_or(false)
            {
                continue;
            }
            self.ensure(&media.path, &probe_of(media), false);
        }
    }

    /// Whether `source`'s waveform is still being made, or waits its turn; over with that work, however it ends.
    pub fn waveform_coming(&self, source: &str) -> bool {
        matches!(self.status(source).peaks, Stage::Pending | Stage::Working)
            && self
                .shared
                .processing
                .lock()
                .contains(&source_key(Path::new(source)))
    }

    /// Its loudness analysis made now, in the background, so the first measure is instant.
    pub fn warm_loudness(&self, source: &str) {
        if self.stopped() || !self.shared.warmed.lock().insert(source.to_owned()) {
            return;
        }
        edit_engine::loudness::warm(PathBuf::from(source));
    }

    fn process(&self, source: &str, probe: &Probe, paths: &CachePaths, whole: bool) {
        let status = self.status(source);
        let input = edit_engine::media::analysis_input(Path::new(source));
        let pictured = matches!(probe.kind, MediaKind::Video | MediaKind::Image);
        let said = |error: String| diag::scrub(&error);
        if pictured && status.thumbs != Stage::Ready {
            self.set(source, |s| s.thumbs = Stage::Working);
            let made = diag::time_on("media", "media: thumbnails", source, || {
                if probe.kind == MediaKind::Image {
                    engine::make_image_thumbs(Path::new(source), paths)
                } else {
                    make_thumbs(&input, probe, paths, &|| self.stopped())
                }
            });
            if self.stopped() {
                return;
            }
            match made {
                Ok(count) => self.set(source, |s| {
                    s.thumbs = Stage::Ready;
                    s.thumb_count = count;
                }),
                Err(error) => self.set(source, |s| {
                    s.thumbs = Stage::Failed;
                    s.error = Some(said(error));
                }),
            }
        } else if !pictured {
            self.set(source, |s| s.thumbs = Stage::Skipped);
        }
        if self.stopped() {
            return;
        }
        if probe.has_audio && status.peaks != Stage::Ready {
            self.set(source, |s| s.peaks = Stage::Working);
            let made = diag::time_on("media", "media: waveform", source, || {
                engine::make_peaks(&input, &paths.peaks)
            });
            if self.stopped() {
                return;
            }
            match made {
                Ok(()) => self.set(source, |s| s.peaks = Stage::Ready),
                Err(error) => self.set(source, |s| {
                    s.peaks = Stage::Failed;
                    s.error = Some(said(error));
                }),
            }
        } else if !probe.has_audio {
            self.set(source, |s| s.peaks = Stage::Skipped);
        }
        if self.stopped() {
            return;
        }
        let streamed = playback_key(source).is_some();
        if probe.kind == MediaKind::Image || whole {
            self.set(source, |s| s.proxy = Stage::Skipped);
        } else if streamed {
            // Streamed from the cloud: its preview is the cloud's, never copied here.
        } else if self.status(source).proxy != Stage::Ready {
            let Ok(_encoder) = crate::encoder::background_blocking(|| self.stopped()) else {
                return;
            };
            self.set(source, |s| {
                s.proxy = Stage::Working;
                s.error = None;
            });
            // A cloud proxy already is a preview: linked, not encoded again.
            let from_cloud_proxy =
                is_local_copy(&self.shared.cache, source) && probe.kind == MediaKind::Video;
            let mut told = 0.0_f32;
            let made = diag::time_on("media", "media: preview copy", source, || {
                if from_cloud_proxy {
                    engine::preview_from_cloud_proxy(Path::new(source), probe, paths)
                } else {
                    let together = cfg!(target_os = "linux")
                        && probe.kind == MediaKind::Video
                        && self.shared.owner.upgrade().is_some_and(|app| {
                            !app.blocks.playing()
                                && !app.blocks.viewer_busy()
                                && app.platform.headroom.headroom().memory.level
                                    == crate::memory::Level::Ok
                        });
                    engine::make_proxy(
                        Path::new(source),
                        probe,
                        paths,
                        together,
                        || self.stopped(),
                        |progress| {
                            if progress - told >= PROGRESS_STEP {
                                told = progress;
                                self.set(source, |s| s.proxy_progress = progress);
                            }
                        },
                    )
                }
            });
            if self.stopped() {
                return;
            }
            match made {
                Ok(()) => self.set(source, |s| {
                    s.proxy = Stage::Ready;
                    s.proxy_progress = 1.0;
                }),
                Err(error) => self.set(source, |s| {
                    s.proxy = Stage::Failed;
                    s.error = Some(said(error));
                }),
            }
        }
        if self.stopped() {
            return;
        }
        // An import may already have made the light picture in the same
        // decode. Tell current subscribers too, without taking a second slot.
        let current = self.status(source);
        let proxied = current.proxy == Stage::Ready;
        if probe.kind != MediaKind::Video || whole || streamed {
            self.set(source, |s| s.light = Stage::Skipped);
        } else if proxied && is_file(&paths.light) {
            if current.light != Stage::Ready {
                self.set(source, |s| s.light = Stage::Ready);
            }
        } else if proxied {
            let Ok(_encoder) = crate::encoder::background_blocking(|| self.stopped()) else {
                return;
            };
            self.set(source, |s| s.light = Stage::Working);
            let made = diag::time_on("media", "media: light preview", source, || {
                engine::make_light(Path::new(source), paths, probe)
            });
            if self.stopped() {
                return;
            }
            match made {
                Ok(()) => self.set(source, |s| s.light = Stage::Ready),
                Err(error) => self.set(source, |s| {
                    s.light = Stage::Failed;
                    s.error = Some(said(error));
                }),
            }
        }
    }
}

/// The thumbnail strip (media.ts `makeThumbs`): keyframes only, at most one per interval, tiled into one JPEG strip
/// 72 px high; long footage (a thumbnail every 20 s or more) has each read where it is, four at a time, instead of the
/// whole file read through. The count that came out.
pub fn make_thumbs(
    source: &Path,
    probe: &Probe,
    paths: &CachePaths,
    stopped: &(dyn Fn() -> bool + Sync),
) -> Result<u32, String> {
    let wanted = ((probe.duration / 2.0).ceil().max(1.0) as usize).min(120);
    let interval = (probe.duration / wanted as f64).max(0.05);
    // A replacement and a cancelled worker can briefly overlap. Own only this
    // strip's inputs and publish a complete JPEG on the same filesystem.
    let cache = paths.thumbs.parent().unwrap_or(Path::new("."));
    let scratch = crate::files::Scratch::new(cache, ".thumbs-").or_message()?;
    let frames_dir = scratch.path();
    let read = |extra: &[String], out: &Path, frames: usize| -> Result<(), String> {
        let filter = if frames == 1 {
            format!("scale=-2:{THUMB_HEIGHT}")
        } else {
            format!(
                "select='isnan(prev_selected_t)+gte(t-prev_selected_t\\,{:.4})',scale=-2:{THUMB_HEIGHT}",
                interval * 0.99
            )
        };
        let mut command = edit_engine::util::quiet_ffmpeg();
        command
            .args(["-y", "-skip_frame", "nokey"])
            .args(extra)
            .args(edit_engine::util::input_args(source))
            .arg("-i")
            .arg(source)
            .args(["-an", "-vf", &filter, "-fps_mode", "vfr", "-frames:v"])
            .arg(frames.to_string())
            .args(["-q:v", "5"])
            .arg(out);
        edit_engine::util::background_command(&mut command);
        engine::run_background(&mut command).map(|_| ())
    };
    let frame = |n: usize| frames_dir.join(format!("{:04}.jpg", n + 1));
    if interval >= LONG_THUMB_INTERVAL {
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| loop {
                    let n = next.fetch_add(1, Ordering::Relaxed);
                    if n >= wanted || stopped() {
                        return;
                    }
                    let at = format!("{:.3}", n as f64 * interval);
                    // One frame a read, four at once: a decoder's thread for every core only cost more.
                    let one = ["-threads", "1", "-ss", &at].map(str::to_owned);
                    let _ = read(&one, &frame(n), 1);
                });
            }
        });
        crate::reject_if(stopped(), "aborted")?;
        // One that couldn't be read (past a file's real end) is its neighbour's, so each stays at its time.
        let made: Vec<bool> = (0..wanted).map(|n| is_file(&frame(n))).collect();
        if let Some(first) = made.iter().position(|made| *made) {
            let mut last = first;
            for (n, here) in made.iter().enumerate() {
                if *here {
                    last = n;
                } else {
                    let _ = std::fs::copy(frame(last), frame(n));
                }
            }
        }
    } else if let Err(error) = read(&[], &frames_dir.join("%04d.jpg"), wanted) {
        // What came out before it stopped is still a strip.
        diag::warn!(
            "media",
            "thumbnails of {}: {error}",
            diag::scrub(&source.to_string_lossy())
        );
    }
    let count = std::fs::read_dir(frames_dir)
        .map(|entries| entries.flatten().count())
        .unwrap_or(0);
    crate::reject_if(count == 0, "no thumbnails could be decoded")?;
    let tmp = frames_dir.join("strip.jpg");
    let mut command = edit_engine::util::quiet_ffmpeg();
    command
        .args(["-y", "-threads", "2", "-filter_threads", "1", "-i"])
        .arg(frames_dir.join("%04d.jpg"))
        .args([
            "-vf",
            &format!("tile={count}x1"),
            "-frames:v",
            "1",
            "-q:v",
            "5",
        ])
        .arg(&tmp);
    edit_engine::util::background_command(&mut command);
    engine::run_background(&mut command)?;
    std::fs::rename(&tmp, &paths.thumbs).or_message()?;
    let meta = json!({ "count": count, "interval": interval });
    crate::files::write_compact_json(&paths.thumbs_meta, &meta).or_message()?;
    u32::try_from(count).or_message()
}

/// `{media: {<id>: {...status, stamps: {light, preview}}}}`, ids in order (routes.ts `mediaStatus`).
pub fn statuses_of(processor: &Processor, project: &Project) -> Value {
    let mut media: Vec<&Media> = project.media.iter().collect();
    media.sort_by(|a, b| a.id.cmp(&b.id));
    let mut out = serde_json::Map::new();
    for one in media {
        let key = match drive_source_key(Path::new(&one.path)) {
            Ok(key) => key,
            Err(why) => {
                let key = engine::key_with_metadata(Path::new(&one.path), None);
                let status = Status {
                    proxy: Stage::Waiting,
                    error: Some(why.to_string()),
                    ..processor.status_from_disk(&one.path, &key)
                };
                out.insert(one.id.clone(), json!(status));
                continue;
            }
        };
        let status = processor.status_for_key(&one.path, &key);
        let paths = processor.paths_for_key(&key);
        let mut row = serde_json::to_value(&status).unwrap_or_else(|_| json!({}));
        if let Some(map) = row.as_object_mut() {
            map.put(
                "stamps",
                json!({
                    "light": file_stamp(&paths.light),
                    "preview": file_stamp(&paths.proxy_done),
                }),
            );
        }
        out.insert(one.id.clone(), row);
    }
    json!({ "media": out })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disconnected_lane_restarts_for_undelivered_work_but_not_after_stop() {
        let processor = Processor::new(PathBuf::new(), Events::default());
        let lane = &processor.shared.background;
        let (dead, receiver) = mpsc::channel::<Task>();
        drop(receiver);
        *lane.sender.lock() = Some(dead);
        let (done, wait) = mpsc::channel();
        let submit = |index| {
            let done = done.clone();
            lane.push(
                Box::new(move || done.send(index).unwrap()),
                &processor.shared.stopped,
            )
        };
        assert!(submit(1));
        assert!(submit(2));
        processor.stop();
        assert!(!submit(3));
        for index in 1..=2 {
            assert_eq!(
                wait.recv_timeout(std::time::Duration::from_secs(5)),
                Ok(index)
            );
        }
        assert!(wait.try_recv().is_err());
    }

    #[test]
    fn cancelling_a_strip_never_deletes_another_decoders_frames() {
        let home = tempfile::tempdir().unwrap();
        let media = Processor::new(home.path().to_owned(), Events::default());
        let paths = media.paths_for_key("same");
        let other = paths.thumbs.with_extension("frames");
        std::fs::create_dir_all(&other).unwrap();
        let frame = other.join("0001.jpg");
        std::fs::write(&frame, b"still in use").unwrap();
        let probe = Probe {
            kind: MediaKind::Video,
            duration: 3600.,
            width: 1920,
            height: 1080,
            fps: 30.,
            has_audio: false,
        };
        assert_eq!(
            make_thumbs(Path::new("cancelled.mp4"), &probe, &paths, &|| true),
            Err("aborted".to_owned())
        );
        assert_eq!(std::fs::read(frame).unwrap(), b"still in use");
        assert_eq!(
            std::fs::read_dir(other.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[test]
    fn native_playback_lasts_for_the_session_and_each_stream_lands_once() {
        let events = Events::default();
        let mut updates = events.subscribe();
        let media = Processor::new(PathBuf::new(), events);
        assert!(!media.is_native("a"));
        media.mark_native("a", HashSet::from(["first".to_owned()]));
        media.mark_native("b", HashSet::from(["second".to_owned()]));
        media.preview_landed("first");
        media.preview_landed("first");
        assert!(updates.try_recv().is_ok_and(
            |event| event.text().contains("native-sources") && event.text().contains("\"a\"")
        ));
        assert!(updates.try_recv().is_err());
        assert!(media.is_native("a"));
        media.mark_native("b", HashSet::new());
        media.preview_landed("second");
        assert!(updates.try_recv().is_err());
    }

    #[test]
    fn a_delayed_missing_response_cannot_override_an_upload() {
        let mut verdicts = Verdicts::default();
        assert!(!verdicts.answer("key", false, 0, 10));
        assert_eq!(verdicts.get("key", 10), Some(false));
        assert_eq!(verdicts.get("key", 60_011), None);
        assert!(verdicts.answer("key", true, 70_000, 70_000));
        assert!(verdicts.answer("key", false, 60_011, 80_000));
        assert_eq!(verdicts.get("key", 600_000), Some(true));
        assert_eq!(verdicts.get("key", 670_001), None);
    }

    #[test]
    fn streamed_previews_are_known_by_their_key() {
        assert_eq!(
            playback_key("http://127.0.0.1:7700/api/cloud/preview?key=edit%2Fproxies%2Fa.mp4"),
            Some("edit/proxies/a.mp4".to_owned())
        );
        assert_eq!(playback_key("http://127.0.0.1:7700/api/other?key=x"), None);
        assert_eq!(playback_key("/footage/a.mp4"), None);
    }

    #[test]
    fn statuses_are_written_as_javascript_wrote_them() {
        let status = Status {
            proxy: Stage::Working,
            proxy_progress: 0.5,
            light: Stage::Pending,
            thumbs: Stage::Ready,
            thumb_count: 3,
            peaks: Stage::Skipped,
            transcript: Stage::Pending,
            transcript_error: None,
            transcript_retry_at: None,
            error: None,
        };
        assert_eq!(
            serde_json::to_string(&status).unwrap(),
            r#"{"proxy":"working","proxy_progress":0.5,"light":"pending","thumbs":"ready","thumb_count":3,"peaks":"skipped","transcript":"pending"}"#
        );
        let done = Status {
            proxy_progress: 1.0,
            ..status
        };
        assert!(serde_json::to_string(&done)
            .unwrap()
            .contains(r#""proxy_progress":1,"#));
    }

    #[test]
    fn media_paths_are_told_from_others() {
        assert!(is_media_path(Path::new("/a/B.MP4")));
        assert!(is_media_path(Path::new("/a/b.wav")));
        assert!(!is_media_path(Path::new("/a/b.png")));
        assert!(is_image_path(Path::new("/a/b.png")));
        assert!(!is_media_path(Path::new("/a/b")));
    }
}
