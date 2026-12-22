//! Cloud media (apps/server/src/cloud_media.ts): a cloud project's footage,
//! sounds and pictures, in R2 under keys every machine reads the same, and
//! Convex's footage registry (`edit:getMedia`/`listMedia`/`putMedia`) saying
//! what each source's original and proxy are and whether they're up.
//!
//! - Keys: a source's proxy `edit/proxies/<drive|youtube|post>/<id>[/<range>].mp4`
//!   or `edit/proxies/sha256/<hex>.mp4`, and one made again once that was lost
//!   `<that key without .mp4>.again-<its hash>.mp4` (a key never takes other
//!   bytes: Macs keep its blocks, the relay's edge its ranges); an original from a disk
//!   `edit/originals/sha256/<hex>/<name>`; this machine's copy of a key under
//!   `<cache>/cloud/<key without edit/>`. A cloud medium's `path` here is this
//!   server's loopback stream of its proxy (`/api/cloud/preview?key=…`), which
//!   reads a whole copy here, else R2 in 2 MiB blocks (cloud_blocks.rs), else
//!   R2 straight.
//! - Uploads: an import's original and proxy go up as "upload" jobs, two at a
//!   time, started again after a restart (`resumers`), their registry row
//!   touched every 30 minutes while they run (`keeping_fresh`); a backfill after every
//!   push puts up whatever a cloud project uses that has no cloud copy yet (a
//!   file added while cloud was off, a smoothed shot), deduplicated by content.
//! - Opening a cloud project from another machine (`ensure_local`): each
//!   medium pointed at its proxy's stream, pictures fetched, the analysis other
//!   machines paid for (transcripts, faces, the watcher's answers) fetched, and
//!   files only their maker has named in the project's status.
//! - The loopback reader (`/api/cloud/reader/<id>/<name>`): the credential-free
//!   ranged reads an export's FFmpeg cuts a cloud original through, answered in
//!   pieces that grow from 256 KiB to 8 MiB.
//! - Archive: an archived project's footage and previews freed here, its paid
//!   analysis kept; a restore checks what's still in the cloud and fetches what
//!   it lost again from where it came from (refetch.rs, `put_back`), on the one
//!   Mac that may write the project (the others wait for it).
//!
//! Local-first video imports keep their source and a verified master or the
//! original here. The upload queue sends the original and working copy after
//! the project has accepted its new footage.

pub(crate) mod drive_copy;
pub(crate) mod local_first;
mod masters;
mod proxy_reads;
mod reader;
pub(crate) use proxy_reads::{block_cache_key, is_footage_proxy, repair_proxy};
pub(crate) mod recover;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use edit_core::{CloudMedia as CloudCopy, Media, MediaKind, Project};
use edit_engine::media::Probe;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::cloud::{valid_key, Verb};
use crate::cloud_blocks::{Sign, Source};
use crate::diag;
use crate::files::{is_file, next_file_id, now_ms, write_atomic};
use crate::http::host::{PLAYBACK_ROUTE, READER_PREFIX};
use crate::jobs::{Job, Resume, Resumers};
use crate::media::{cloud_local_path, playback_key, probe_of, stream_key};
use crate::App;

/// A video Edit made up to this size goes up as it is and is its own proxy; bigger is footage and gets a proxy.
pub const OWN_FILE_MAX: u64 = 256 << 20;
/// A file that failed to go up isn't tried again for this long (unless asked); nor is a source's analysis looked for.
pub const RETRY_AFTER_MS: u64 = 600_000;
/// Files fetched at once.
const PARALLEL: usize = 3;
/// Analysis files fetched at once per source (each a few KB).
const ANALYSIS_AT_ONCE: usize = 8;
/// How long the shared analysis's fetch waits for the viewer to rest before going anyway.
const ANALYSIS_REST_MAX: Duration = Duration::from_secs(60);
/// Hashes remembered in `<home>/hashes.json`.
const HASHES_KEPT: usize = 2000;
/// How long a signed URL is asked for (seconds), and kept here (until an hour before it lapses).
const SIGN_SECONDS: u64 = 6 * 3600;
const SIGNED_KEPT_MS: u64 = 5 * 3600 * 1000;
/// Files left in `<cache>/cloud/tmp` by a run that died go after this long.
const SCRATCH_KEPT_MS: u64 = 12 * 3600 * 1000;
/// The reader's open-ended reads: answered in pieces from this size, doubling up to the most.
const READ_PIECE_FIRST: u64 = 256 << 10;
const READ_PIECE_MOST: u64 = 8 << 20;
/// How long a picture's fetch holds a restore before it goes on.
const RESTORE_WAIT: Duration = Duration::from_secs(20);

/// A media cache folder's files another machine reuses rather than paying for again.
const ANALYSIS: [&str; 6] = [
    "transcript.json",
    "transcript-kept.json",
    "faces-v1.json",
    "faces-yunet-v1.json",
    "seats-v2.json",
    "clean-v2.json",
];
/// The transcript's names: heard whole, or only in its kept stretches (shared_words.ts).
const WHOLE: &str = "transcript.json";
const KEPT: &str = "transcript-kept.json";
/// What went up from (or came down to) a cache folder: file → `<size>-<mtime ms>`.
const SHARED: &str = "cloud-shared.json";
/// The media keys the watcher's answers in a cache folder were asked under.
pub const WATCH_KEYS: &str = "watch/keys.json";
/// What an archive keeps of a media's cache folder besides the analysis: cheap to keep, slow or paid to make again.
const KEPT_ON_ARCHIVE: [&str; 7] = [
    "watch",
    SHARED,
    "text-v1.json",
    "cuts-v1.json",
    "censor-v1.bin",
    "loudness-v1.bin",
    "gunfire-v1.json",
];

// ---------------------------------------------------------------------------
// This server's state of the cloud's media.

struct Uploading {
    key: String,
    upload: Upload,
    landed: bool,
}

/// The cloud media's work under way on this server.
pub struct CloudMedia {
    pub(crate) owner: std::sync::Weak<App>,
    making: Mutex<()>,
    working_slot: tokio::sync::Mutex<()>,
    pub(crate) importing: std::sync::atomic::AtomicUsize,
    pub(crate) sounds: Mutex<HashMap<String, u64>>,
    pub(crate) stopping: AtomicBool,
    registering: Mutex<()>,
    uploading: Mutex<HashMap<String, Uploading>>,
    upload_slots: Arc<tokio::sync::Semaphore>,
    backfill_queued: Mutex<HashSet<String>>,
    backfill_failed: Mutex<HashMap<String, u64>>,
    backfill_slot: tokio::sync::Mutex<()>,
    recover: recover::Recovery,
    analysis_checked: Mutex<HashMap<String, u64>>,
    fetching: Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>,
    ensuring: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    signed: Mutex<HashMap<String, (String, u64)>>,
    readers: Mutex<HashMap<String, Reader>>,
    read_indexes: Mutex<VecDeque<(String, u64, Arc<crate::mp4_index::Mp4Index>)>>,
    sizes: Mutex<HashMap<String, u64>>,
    proxies: proxy_reads::Proxies,
    secret: String,
    hashes: Mutex<()>,
    previews: Mutex<PreviewQueue>,
    pub(crate) readiness: crate::routes::media::readiness::Progress,
    /// Bytes the whole copies coming down leave free at least (tests set 0).
    pub keep_free: AtomicU64,
}

struct Reader {
    key: String,
    next: u64,
    layout: Arc<reader::Layout>,
    piece: u64,
}

impl Default for CloudMedia {
    fn default() -> Self {
        Self::new()
    }
}

impl CloudMedia {
    pub fn new() -> Self {
        let mut seed = [0u8; 32];
        if getrandom::fill(&mut seed).is_err() {
            seed = Sha256::digest(format!(
                "{}-{}-{}",
                std::process::id(),
                now_ms(),
                next_file_id()
            ))
            .into();
        }
        Self {
            owner: std::sync::Weak::new(),
            making: Mutex::default(),
            working_slot: Default::default(),
            importing: Default::default(),
            sounds: Mutex::default(),
            stopping: AtomicBool::new(false),
            registering: Mutex::default(),
            uploading: Mutex::default(),
            upload_slots: Arc::new(tokio::sync::Semaphore::new(2)),
            backfill_queued: Mutex::default(),
            backfill_failed: Mutex::default(),
            backfill_slot: tokio::sync::Mutex::new(()),
            recover: recover::Recovery::default(),
            analysis_checked: Mutex::default(),
            fetching: Mutex::default(),
            ensuring: Mutex::default(),
            signed: Mutex::default(),
            readers: Mutex::default(),
            read_indexes: Default::default(),
            sizes: Mutex::default(),
            proxies: Default::default(),
            secret: hex(&seed),
            hashes: Mutex::new(()),

            previews: Mutex::default(),
            readiness: Default::default(),
            keep_free: AtomicU64::new(crate::cache_cleanup::KEEP_FREE_BYTES),
        }
    }

    /// The files going up now: (file, original's key, whether the original goes, proxy's key).
    pub fn uploads_now(&self) -> Vec<(String, String, bool, Option<String>)> {
        self.uploading
            .lock()
            .values()
            .map(|one| {
                (
                    one.upload.file.clone(),
                    one.upload.original_key.clone(),
                    one.upload.upload_original,
                    one.upload.proxy.clone(),
                )
            })
            .collect()
    }

    pub fn uploading_now(&self, file: &str) -> bool {
        self.uploading.lock().contains_key(file)
    }

    /// Whether `key` is a proxy going up from here now (a stream of it may wait for it).
    pub fn going_up(&self, key: &str) -> bool {
        self.uploading
            .lock()
            .values()
            .any(|one| one.upload.proxy.as_deref() == Some(key))
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn state(app: &App) -> &CloudMedia {
    &app.cloud_media
}

// ---------------------------------------------------------------------------
// Keys.

/// A YouTube video's id in a source (`youtube:<11 chars>`).
pub fn youtube_id_ok(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// A post's link in a source, base64url (posts.ts `urlOf`).
pub fn post_id_ok(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// A Drive file's id.
pub fn drive_id_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 200
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// The proxy's key for a source.
pub fn proxy_key(source: &str) -> Option<String> {
    let kinds = ["drive:", "youtube:", "post:"];
    let key = if let Some((kind, rest)) = kinds
        .iter()
        .find_map(|kind| source.strip_prefix(kind).map(|rest| (*kind, rest)))
    {
        let (id, range) = match rest.split_once('#') {
            Some((id, range)) => (id, Some(range)),
            None => (rest, None),
        };
        if kind == "youtube:" && !youtube_id_ok(id) || kind == "post:" && !post_id_ok(id) {
            return None;
        }
        let dir = format!("edit/proxies/{}", kind.trim_end_matches(':'));
        match range {
            Some(range) => format!("{dir}/{id}/{range}.mp4"),
            None => format!("{dir}/{id}.mp4"),
        }
    } else {
        let hex = source.strip_prefix("sha256:")?;
        format!("edit/proxies/sha256/{hex}.mp4")
    };
    valid_key(&key).then_some(key)
}

/// A file name's extension (after its last dot, not a leading one), as written.
fn extension(name: &str) -> Option<&str> {
    Path::new(name).extension()?.to_str()
}

/// A file name fit for a key's last segment (and a file here): no control characters or slashes, 120 characters at
/// most (its extension kept).
pub fn segment(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '\0') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let safe = safe.trim().trim_start_matches('.');
    let safe = if safe.is_empty() { "footage.mp4" } else { safe };
    let cleaned: String = safe.chars().filter(|c| !c.is_control()).collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= 120 {
        return trimmed.to_owned();
    }
    let kept = extension(trimmed)
        .filter(|ext| ext.chars().count() < 10)
        .map(|ext| format!(".{ext}"))
        .unwrap_or_default();
    let stem: String = trimmed.chars().take(110).collect();
    format!("{}{kept}", stem.trim())
}

/// A file extension fit for a key: letters and digits, else mp4.
pub fn extension_of(name: &str) -> String {
    match extension(name).map(str::to_ascii_lowercase) {
        Some(ext)
            if !ext.is_empty()
                && ext.len() <= 8
                && ext
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit()) =>
        {
            ext
        }
        _ => "mp4".to_owned(),
    }
}

/// A disk file's original's key.
pub fn original_key(hex: &str, name: &str) -> String {
    format!("edit/originals/sha256/{hex}/{}", segment(name))
}

/// This machine's copy of `key`.
pub fn local_path(cache: &Path, key: &str) -> PathBuf {
    cloud_local_path(cache, key)
}

/// `encodeURIComponent`.
pub fn encode_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// This server's loopback address of `key` (cloud_playback.ts `playbackPath`).
pub fn playback_path(key: &str, port: u16) -> String {
    format!(
        "http://127.0.0.1:{port}{PLAYBACK_ROUTE}?key={}",
        encode_component(key)
    )
}

/// Whether `/api/cloud/preview` serves `key`: footage, sounds and an effect's render, never exports or reviews.
pub fn previewable(key: &str) -> bool {
    // Older timelines still reference the proxy alongside the source's analysis files.
    if let Some(piece) = key.strip_prefix("edit/pieces/v3/") {
        return matches!(
            piece.split('/').collect::<Vec<_>>().as_slice(),
            [scheme, source, "proxy.mp4"] if !scheme.is_empty() && !source.is_empty()
        );
    }
    if ["edit/proxies/", "edit/originals/", "edit/excerpts/"]
        .iter()
        .any(|prefix| key.starts_with(prefix))
    {
        return true;
    }
    let Some(rest) = key.strip_prefix("edit/exports/") else {
        return false;
    };
    if rest.starts_with("playback/") || rest.starts_with("results/") {
        return false;
    }
    let mut parts = rest.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(project), Some(file), None) => {
            !project.is_empty()
                && file.starts_with("effect-")
                && file.ends_with(".mp4")
                && file.len() > "effect-.mp4".len()
        }
        _ => false,
    }
}

/// `<cache>/cloud/tmp`, for files on their way up; what a run that died left there over half a day ago goes.
pub fn scratch_dir(cache: &Path) -> Result<PathBuf, String> {
    let dir = cache.join("cloud").join("tmp");
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let now = std::time::SystemTime::now();
    for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let old = entry
            .metadata()
            .ok()
            .and_then(|meta| meta.modified().ok())
            .and_then(|at| now.duration_since(at).ok())
            .is_some_and(|age| age.as_millis() > u128::from(SCRATCH_KEPT_MS));
        if old {
            let path = entry.path();
            let _ = std::fs::remove_dir_all(&path).or_else(|_| std::fs::remove_file(&path));
        }
    }
    Ok(dir)
}

/// Whether `id` is a cloud project on this machine (and cloud is on).
pub fn cloud_project(app: &App, id: &str) -> bool {
    app.cloud.enabled() && app.cloud_projects.is_cloud(id)
}

// ---------------------------------------------------------------------------
// The footage registry.

/// A registry record (`edit:getMedia`), as serde reads it: camelCase, each field defaulted.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Record {
    pub source: String,
    pub name: String,
    pub original_key: String,
    pub original_ready: bool,
    pub proxy_key: Option<String>,
    pub proxy_ready: bool,
    pub size: f64,
    pub duration: Option<f64>,
    /// When it last changed (ms): an upload still under way touches it as it lands.
    pub updated_at: f64,
}

impl Record {
    pub fn bytes(&self) -> u64 {
        if self.size.is_finite() && self.size > 0.0 {
            self.size as u64
        } else {
            0
        }
    }
}

pub fn ready_proxy(record: Option<&Record>) -> Option<String> {
    let record = record?;
    let key = record.proxy_key.as_deref()?;
    (record.proxy_ready && valid_key(key)).then(|| key.to_owned())
}

pub fn ready_original(record: Option<&Record>) -> Option<String> {
    let record = record?;
    (record.original_ready && valid_key(&record.original_key)).then(|| record.original_key.clone())
}

pub async fn get_record(app: &App, source: &str) -> Result<Option<Record>, String> {
    let value = app
        .cloud
        .query("edit:getMedia", &json!({ "source": source }))
        .await
        .map_err(|failure| failure.message())?;
    if value.is_null() {
        return Ok(None);
    }
    serde_json::from_value(value)
        .map(Some)
        .map_err(|error| format!("the footage registry answered oddly: {error}"))
}

pub async fn list_records(app: &App, sources: &[String]) -> Result<Vec<Record>, String> {
    let value = app
        .cloud
        .query("edit:listMedia", &json!({ "sources": sources }))
        .await
        .map_err(|failure| failure.message())?;
    Ok(value
        .as_array()
        .into_iter()
        .flatten()
        .filter(|one| !one.is_null())
        .filter_map(|one| serde_json::from_value(one.clone()).ok())
        .collect())
}

/// Upserts a record by `fields.source` (a new one needs name, originalKey, size).
pub(crate) async fn put_record(app: &App, fields: Value) -> Result<(), String> {
    app.cloud
        .mutation("edit:putMedia", &fields)
        .await
        .map(|_| ())
        .map_err(|failure| failure.message())
}

// ---------------------------------------------------------------------------
// Originals on this machine, and files' hashes.

/// A cloud original's very file on this machine (it was imported from here), so an export reads it from the disk.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct LocalOriginal {
    pub path: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub mtime_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_ms: Option<u64>,
}

fn local_originals_file(cache: &Path) -> PathBuf {
    cache.join("cloud").join("local-originals.json")
}

pub fn read_local_originals(cache: &Path) -> BTreeMap<String, LocalOriginal> {
    let Ok(text) = std::fs::read_to_string(local_originals_file(cache)) else {
        return BTreeMap::new();
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else {
        return BTreeMap::new();
    };
    map.into_iter()
        .filter_map(|(key, value)| Some((key, serde_json::from_value(value).ok()?)))
        .collect()
}

/// Written as JSON.stringify(known, null, 1) wrote it.
pub fn write_local_originals(
    cache: &Path,
    known: &BTreeMap<String, LocalOriginal>,
) -> Result<(), String> {
    std::fs::create_dir_all(cache.join("cloud")).map_err(|error| error.to_string())?;
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut writer = serde_json::Serializer::with_formatter(&mut out, formatter);
    known
        .serialize(&mut writer)
        .map_err(|error| error.to_string())?;
    write_atomic(&local_originals_file(cache), &out).map_err(|error| error.to_string())
}

/// A file's modification time in ms, as Node's `mtimeMs` has it.
fn mtime_ms(meta: &std::fs::Metadata) -> f64 {
    use std::os::unix::fs::MetadataExt;
    meta.mtime() as f64 * 1000.0 + meta.mtime_nsec() as f64 / 1e6
}

fn ctime_ms(meta: &std::fs::Metadata) -> f64 {
    use std::os::unix::fs::MetadataExt;
    meta.ctime() as f64 * 1000.0 + meta.ctime_nsec() as f64 / 1e6
}

fn same_ms(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.001
}

/// Notes `path` as the original of `key` here (blocking).
pub fn remember_local_original(cache: &Path, key: &str, path: &Path) {
    let noted = crate::drives::metadata_blocking(path)
        .map_err(|error| error.to_string())
        .and_then(|meta| {
            let mut known = read_local_originals(cache);
            known.insert(
                key.to_owned(),
                LocalOriginal {
                    path: path.to_string_lossy().into_owned(),
                    size: meta.len(),
                    mtime_ms: mtime_ms(&meta),
                    used_ms: Some(now_ms()),
                },
            );
            write_local_originals(cache, &known)
        });
    if let Err(why) = noted {
        diag::warn(
            "cloud",
            &format!(
                "couldn't note {} as the original of {key}: {why}",
                path.display()
            ),
        );
    }
}

/// This machine's own file of original `key`, while it's unchanged (blocking); `used` notes an export read it.
pub fn local_original(cache: &Path, key: &str, used: bool) -> Option<PathBuf> {
    local_original_checked(cache, key, used).ok().flatten()
}

pub(crate) fn local_original_checked(
    cache: &Path,
    key: &str,
    used: bool,
) -> Result<Option<PathBuf>, String> {
    let mut known = read_local_originals(cache);
    let Some(entry) = known.get_mut(key) else {
        return Ok(None);
    };
    let path = PathBuf::from(&entry.path);
    let meta = match crate::drives::metadata_blocking(&path) {
        Ok(meta) => meta,
        Err(why)
            if why.kind() != std::io::ErrorKind::NotFound
                && crate::drives::drive_of(&path).is_some() =>
        {
            return Err(crate::drives::silent(&path).to_string())
        }
        Err(_) => return Ok(None),
    };
    if !(meta.is_file()
        && meta.len() > 0
        && meta.len() == entry.size
        && same_ms(mtime_ms(&meta), entry.mtime_ms))
    {
        return Ok(None);
    }
    if used {
        entry.used_ms = Some(now_ms());
        let _ = write_local_originals(cache, &known);
    }
    Ok(Some(path))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Hashed {
    size: u64,
    mtime_ms: f64,
    ctime_ms: f64,
    ino: u64,
    hex: String,
    at: u64,
}

/// A file's SHA-256 (blocking), remembered by its size, times and inode in `<home>/hashes.json`.
pub fn sha256_file(app: &App, path: &Path) -> Result<String, String> {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    let meta = crate::drives::metadata_blocking(path).map_err(|error| error.to_string())?;
    let file = app.store.home().join("hashes.json");
    let key = path.to_string_lossy().into_owned();
    let read_all = || -> BTreeMap<String, Hashed> {
        std::fs::read_to_string(&file)
            .ok()
            .and_then(|text| serde_json::from_str::<Map<String, Value>>(&text).ok())
            .map(|map| {
                map.into_iter()
                    .filter_map(|(path, one)| Some((path, serde_json::from_value(one).ok()?)))
                    .collect()
            })
            .unwrap_or_default()
    };
    {
        let _held = state(app).hashes.lock();
        if let Some(one) = read_all().get(&key) {
            if one.size == meta.len()
                && same_ms(one.mtime_ms, mtime_ms(&meta))
                && same_ms(one.ctime_ms, ctime_ms(&meta))
                && one.ino == meta.ino()
            {
                return Ok(one.hex.clone());
            }
        }
    }
    let mut hasher = Sha256::new();
    let mut handle = crate::drives::file_blocking(path, |file| std::fs::File::open(file))
        .map_err(|error| error.to_string())?;
    let mut buffer = vec![0u8; 8 << 20];
    loop {
        let got = handle
            .read(&mut buffer)
            .map_err(|error| error.to_string())?;
        if got == 0 {
            break;
        }
        hasher.update(buffer.get(..got).unwrap_or_default());
    }
    let hex = hex(&hasher.finalize());
    let _held = state(app).hashes.lock();
    let mut all = read_all();
    all.insert(
        key,
        Hashed {
            size: meta.len(),
            mtime_ms: mtime_ms(&meta),
            ctime_ms: ctime_ms(&meta),
            ino: meta.ino(),
            hex: hex.clone(),
            at: now_ms(),
        },
    );
    let mut newest: Vec<(String, Hashed)> = all.into_iter().collect();
    newest.sort_by_key(|one| std::cmp::Reverse(one.1.at));
    newest.truncate(HASHES_KEPT);
    let kept: BTreeMap<String, Hashed> = newest.into_iter().collect();
    if let Ok(text) = serde_json::to_vec(&kept) {
        if let Err(error) = write_atomic(&file, &text) {
            diag::warn(
                "cloud",
                &format!("keeping the hash of {}: {error}", path.display()),
            );
        }
    }
    Ok(hex)
}

fn size_of(path: &Path) -> u64 {
    crate::drives::metadata_blocking(path)
        .map(|meta| meta.len())
        .unwrap_or(0)
}

/// A file here with something in it: an empty one is a copy that went wrong, never footage.
fn has_bytes(path: &Path) -> bool {
    complete_copy(path, 0)
}

/// Older projects may have no size. When known, reject truncated cache files.
pub(crate) fn complete_copy(path: &Path, size: u64) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|m| m.is_file() && m.len() > 0 && (size == 0 || m.len() == size))
}

/// Downloads `key` to `local` unless it's there already, one download per file at a time; an empty object refused.
pub async fn fetch_key(app: &App, key: &str, local: &Path) -> Result<(), String> {
    fetch_once(app, local, async {
        if has_bytes(local) {
            return Ok(());
        }
        let _ = std::fs::remove_file(local);
        if let Some(dir) = local.parent() {
            std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
        }
        app.cloud
            .download(key, local, None)
            .await
            .map_err(|error| error.message().to_owned())?;
        if !has_bytes(local) {
            let _ = std::fs::remove_file(local);
            return Err(format!(
                "{key} is empty in the cloud, so it has to be brought in again"
            ));
        }
        Ok(())
    })
    .await
}

/// All writers to a whole cloud copy share its resumable download, including
/// an export racing a manual pull. Recheck the local file inside the gate.
pub(crate) async fn fetch_once<T>(
    app: &App,
    local: &Path,
    fetch: impl std::future::Future<Output = T>,
) -> T {
    // Stop can drop either the waiter or the writer at an await point.
    struct Fetch<'a> {
        cloud: &'a CloudMedia,
        local: &'a Path,
        gate: Arc<tokio::sync::Mutex<()>>,
    }
    impl Drop for Fetch<'_> {
        fn drop(&mut self) {
            let mut fetching = self.cloud.fetching.lock();
            if Arc::strong_count(&self.gate) == 2 {
                fetching.remove(self.local);
            }
        }
    }
    let cloud = state(app);
    let gate = Arc::clone(
        cloud
            .fetching
            .lock()
            .entry(local.to_path_buf())
            .or_default(),
    );
    let pending = Fetch { cloud, local, gate };
    let _held = pending.gate.lock().await;
    fetch.await
}

// ---------------------------------------------------------------------------
// Uploads: an "upload" job each, two at a time.

/// What an upload job carries (cloud_media.ts `Upload`).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Upload {
    pub file: String,
    pub source: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub duration: f64,
    pub original_key: String,
    #[serde(default)]
    pub upload_original: bool,
    #[serde(default)]
    pub proxy: Option<String>,
    #[serde(default)]
    pub local: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remove_after: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

fn args_of(upload: &Upload) -> Map<String, Value> {
    match serde_json::to_value(upload) {
        Ok(Value::Object(mut map)) => {
            if let Ok(Some(stamp)) = drive_copy::identity(upload) {
                map.insert("driveFile".into(), stamp);
            }
            map
        }
        _ => Map::new(),
    }
}

fn upload_part(upload: &Upload) -> String {
    if upload
        .proxy
        .as_ref()
        .is_some_and(|key| key.starts_with(local_first::WORKING))
    {
        format!("{}#working-up", upload.source)
    } else {
        upload.source.clone()
    }
}

/// Proxy keys still being prepared or uploaded by this machine. The job is journaled before a local edit names it.
pub(crate) async fn pending_proxies(
    app: &Arc<App>,
    project: &Project,
) -> Result<Vec<String>, String> {
    let keys: HashSet<String> = project
        .media
        .iter()
        .filter_map(|media| {
            let cloud = media.cloud.as_ref()?;
            cloud.proxy.clone().filter(|proxy| *proxy != cloud.original)
        })
        .collect();
    let worker = Arc::clone(app);
    tokio::task::spawn_blocking(move || {
        worker
            .jobs
            .list_kind("upload")
            .into_iter()
            .filter(Job::live)
            .filter_map(|row| {
                row.args
                    .get("proxy")?
                    .as_str()
                    .filter(|key| keys.contains(*key))
                    .map(str::to_owned)
            })
            .collect()
    })
    .await
    .map_err(|err| err.to_string())
}

/// Sends `upload` up in the background, as a job started again after a restart.
pub fn upload_later(app: &Arc<App>, upload: Upload) {
    launch_upload(app, upload, None);
}

fn launch_upload(app: &Arc<App>, upload: Upload, resumed: Option<&Map<String, Value>>) {
    let mut args = args_of(&upload);
    let _begin = state(app).registering.lock();
    {
        let uploading = state(app).uploading.lock();
        if upload.upload_original
            && upload.source.starts_with("drive:")
            && uploading
                .values()
                .any(|one| one.upload.upload_original && one.upload.source == upload.source)
        {
            return;
        }
        if let Some(running) = uploading.get(&upload.file) {
            let same = running.upload.original_key == upload.original_key
                && running.upload.upload_original == upload.upload_original
                && (upload.proxy.is_none() || running.upload.proxy == upload.proxy);
            if same {
                return;
            }
        }
    }
    if let Some(resumed) = resumed {
        for field in ["driveJob", "driveFile"] {
            if let Some(value) = resumed.get(field) {
                args.insert(field.into(), value.clone());
            }
        }
    }
    let key = app
        .jobs
        .begin("upload", "-", args, &upload_part(&upload), None);
    if upload.upload_original {
        app.cloud.going_up(&upload.original_key);
    }
    state(app).uploading.lock().insert(
        upload.file.clone(),
        Uploading {
            key: key.clone(),
            upload: upload.clone(),
            landed: false,
        },
    );
    let app = Arc::clone(app);
    tokio::spawn(async move {
        let slots = Arc::clone(&state(&app).upload_slots);
        let result = match slots.acquire_owned().await {
            Ok(_slot) => run_upload(&app, &upload, &key).await,
            Err(_) => Err("Edit is stopping".to_owned()),
        };
        let landed = state(&app)
            .uploading
            .lock()
            .get(&upload.file)
            .is_some_and(|one| one.landed);
        let mut gone = false;
        let other = result.as_ref().is_err_and(|why| why == drive_copy::OTHER);
        if result.is_err() {
            if upload.upload_original && !landed {
                gone = crate::drives::present(Path::new(&upload.file))
                    .await
                    .is_ok_and(|here| !here);
            }
            if let Some(local) = upload.local.as_deref().filter(|_| !gone) {
                gone = crate::drives::present(Path::new(local))
                    .await
                    .is_ok_and(|here| !here);
            }
        }
        // Only the current owner of this journal slot may settle it.
        let _finish = state(&app).registering.lock();
        if !state(&app)
            .uploading
            .lock()
            .get(&upload.file)
            .is_some_and(|one| one.key == key && one.upload == upload)
        {
            return;
        }
        // Historical Bun jobs requested deletion after upload. Never remove
        // a user path (even a same-size replacement) on that flag alone.
        let remove_after = upload.remove_after == Some(true)
            && upload.upload_original
            && Path::new(&upload.file) == local_path(&app.store.cache_dir(), &upload.original_key)
            && upload.original_key.starts_with("edit/originals/")
            && valid_key(&upload.original_key)
            && upload.size > 0
            && std::fs::symlink_metadata(&upload.file)
                .is_ok_and(|m| m.is_file() && m.len() == upload.size);
        match result {
            Ok(()) => {
                app.jobs.end(&key);
                if remove_after {
                    let _ = std::fs::remove_file(&upload.file);
                }
            }
            Err(why) => {
                let why = diag::scrub(&why);
                diag::error(
                    "cloud",
                    &format!(
                        "uploading {}: {why}{}",
                        upload.file,
                        if gone {
                            " (its file is gone: not tried again)"
                        } else if other {
                            " (not tried again)"
                        } else {
                            ""
                        }
                    ),
                );
                if gone || other {
                    app.jobs.end(&key);
                    if upload.upload_original && !landed {
                        app.cloud.up_ended(&upload.original_key, false);
                    }
                } else {
                    app.jobs.put_off(&key, &format!("its upload failed: {why}"));
                }
            }
        }
        let mut uploading = state(&app).uploading.lock();
        if uploading
            .get(&upload.file)
            .is_some_and(|one| one.key == key)
        {
            uploading.remove(&upload.file);
        }
    });
}

/// How often a registry row is touched while its file goes up: a row not ready that hasn't changed for longer than
/// refetch.rs's `STALE_MS` is then no upload under way, only one that stopped (a Mac asleep, Edit closed).
pub const FRESH_EVERY: Duration = Duration::from_secs(30 * 60);

/// `work` (a file going up for `source`), its registry row touched every `every` while it runs. The touches end when
/// `work` does; each is sent on its own, so the work never waits on one.
pub async fn keeping_fresh<T>(
    app: &Arc<App>,
    source: &str,
    every: Duration,
    work: impl std::future::Future<Output = T>,
) -> T {
    let app = Arc::clone(app);
    let source = source.to_owned();
    touching(every, work, move || {
        let (app, source) = (Arc::clone(&app), source.clone());
        tokio::spawn(async move {
            if let Err(why) = put_record(&app, json!({ "source": source })).await {
                diag::warn(
                    "cloud",
                    &format!("{source}: noting its upload is under way: {why}"),
                );
            }
        });
    })
    .await
}

/// `work`, `touch` called every `every` until it ends (the first `every` after it starts).
pub async fn touching<T>(
    every: Duration,
    work: impl std::future::Future<Output = T>,
    touch: impl Fn(),
) -> T {
    tokio::pin!(work);
    let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    loop {
        tokio::select! {
            done = &mut work => return done,
            _ = ticks.tick() => touch(),
        }
    }
}

async fn run_upload(app: &Arc<App>, upload: &Upload, job: &str) -> Result<(), String> {
    if upload.upload_original {
        if let Some(key) = drive_copy::registered(app, upload).await? {
            let there = Upload {
                original_key: key,
                ..upload.clone()
            };
            Box::pin(run_upload(app, &there, job)).await?;
            // Nothing is at its own key, and nothing will be.
            app.cloud.up_ended(&upload.original_key, false);
            return Ok(());
        }
        let master = crate::cloud::import_master_key(&upload.original_key)
            && upload.name.as_ref().is_none_or(|name| {
                upload
                    .source
                    .strip_prefix("sha256:")
                    .is_some_and(|hash| original_key(hash, name) != upload.original_key)
            });
        let mut size = upload.size;
        // A failed HEAD is not proof of absence. Never replace a different
        // cloud original because a check timed out during an outage.
        let there = app
            .cloud
            .head(&upload.original_key)
            .await
            .map_err(|e| e.to_string())?;
        if upload.size == 0 {
            return Err("the original is empty".into());
        }
        if let Some(head) = there {
            if master {
                size = adopt_landed_master(app, upload, head.size).await?;
            } else if head.size != size {
                return Err("another original already occupies that cloud key".into());
            }
            app.cloud.forget_upload(&upload.original_key).await;
        } else {
            let file = PathBuf::from(&upload.file);
            if crate::drives::metadata(&file)
                .await
                .map_err(|e| e.to_string())?
                .len()
                != upload.size
            {
                return Err("the original changed before upload".into());
            }
            if let Some(hash) = upload
                .source
                .strip_prefix("sha256:")
                .and_then(|s| s.split('#').next())
                .filter(|h| h.len() == 64 && !upload.original_key.ends_with(".master.mp4"))
            {
                let app = Arc::clone(app);
                let actual = tokio::task::spawn_blocking(move || sha256_file(&app, &file))
                    .await
                    .map_err(|e| e.to_string())??;
                if actual != hash {
                    return Err("the original changed before upload".into());
                }
            }
            let mut lost = false;
            if !drive_copy::attempt(app, upload, job).await? {
                if upload.source.starts_with("drive:") {
                    let row = app.jobs.get(job).ok_or("the Drive upload job ended")?;
                    let check = upload.clone();
                    let changed =
                        tokio::task::spawn_blocking(move || drive_copy::changed(&check, &row.args))
                            .await
                            .map_err(|why| why.to_string())?
                            .map_err(|why| why.to_string())?;
                    if changed {
                        return Err("the Drive recording changed before upload".into());
                    }
                }
                let (jobs, key) = (app.jobs.shared(), job.to_owned());
                let report: crate::cloud::Report = Arc::new(move |_, _| jobs.progressed(&key));
                let sent = app.cloud.upload_behind(
                    Path::new(&upload.file),
                    &upload.original_key,
                    Some(report),
                    Some(&app.cloud_media.stopping),
                );
                match keeping_fresh(app, &upload.source, FRESH_EVERY, sent).await {
                    Ok(()) => (),
                    Err(crate::cloud::CloudError::Service(
                        crate::service::ServiceError::Refused { status: 412, .. },
                    )) if master => lost = true,
                    Err(error) => return Err(error.message().to_owned()),
                }
            }
            let confirmed = app
                .cloud
                .head(&upload.original_key)
                .await
                .map_err(|e| e.to_string())?;
            if lost {
                let head = confirmed.ok_or("the competing master is missing")?;
                size = adopt_landed_master(app, upload, head.size).await?;
            } else if !confirmed.is_some_and(|head| head.size == size) {
                return Err("the cloud did not confirm the original's size".to_owned());
            }
        }
        let ready = json!({
            "source": upload.source,
            "originalReady": true,
            "size": size,
            "duration": upload.duration,
        });
        match &upload.name {
            None => put_record(app, ready).await?,
            Some(name) => match get_record(app, &upload.source).await? {
                None => {
                    put_record(
                        app,
                        json!({
                            "source": upload.source,
                            "name": name,
                            "originalKey": upload.original_key,
                            "originalReady": true,
                            "size": size,
                            "duration": upload.duration,
                        }),
                    )
                    .await?;
                }
                Some(record) if record.original_key == upload.original_key => {
                    put_record(app, ready).await?;
                }
                Some(_) => {}
            },
        }
        if let Some(one) = state(app).uploading.lock().get_mut(&upload.file) {
            one.landed = true;
        }
        let mut patch = Map::new();
        patch.insert("uploadOriginal".to_owned(), Value::Bool(false));
        app.jobs.patch(job, patch);
        app.media.uploaded(&upload.original_key);
        app.cloud.up_ended(&upload.original_key, true);
    }
    if let (Some(proxy), Some(local)) = (&upload.proxy, &upload.local) {
        if proxy.starts_with(local_first::WORKING) {
            let original = local_path(&app.store.cache_dir(), &upload.original_key);
            if local_first::stand_in(Path::new(local), &original) {
                return Err("the working copy is still being made".into());
            }
        }
        let size = crate::drives::metadata(Path::new(local))
            .await
            .map_err(|e| e.to_string())?
            .len();
        if size == 0 {
            return Err("the working copy is empty".to_owned());
        }
        let present = app.cloud.head(proxy).await.map_err(|e| e.to_string())?;
        // Another device may have encoded these frames at a different
        // bitrate. Replacing an existing key would corrupt cached ranges.
        if !present.is_some_and(|head| head.size > 0) {
            let (jobs, key) = (app.jobs.shared(), job.to_owned());
            let report: crate::cloud::Report = Arc::new(move |_, _| jobs.progressed(&key));
            let sent = app.cloud.upload_behind(
                Path::new(local),
                proxy,
                Some(report),
                Some(&app.cloud_media.stopping),
            );
            keeping_fresh(app, &upload.source, FRESH_EVERY, sent)
                .await
                .map_err(|error| error.message().to_owned())?;
            if !app
                .cloud
                .head(proxy)
                .await
                .map_err(|e| e.to_string())?
                .is_some_and(|head| head.size == size)
            {
                return Err("the cloud did not confirm the working copy's size".to_owned());
            }
        }
        proxy_available(app, proxy);
        app.media.uploaded(proxy);
        // The shared proxy belongs to legacy projects. A local-first
        // working copy is named only by the project which chose it.
        if !proxy.starts_with(local_first::WORKING) {
            put_record(
                app,
                json!({ "source": upload.source, "proxyKey": proxy, "proxyReady": true }),
            )
            .await?;
        }
    }
    Ok(())
}

/// The cloud key names the first complete master. Replace even a same-size
/// local encode so cached files, project sizes and cloud ranges agree.
async fn adopt_landed_master(app: &Arc<App>, upload: &Upload, size: u64) -> Result<u64, String> {
    if size == 0 {
        return Err("the cloud master is empty".to_owned());
    }
    let cache = app.store.cache_dir();
    let dest = local_path(&cache, &upload.original_key);
    // Use the retained source when present. Two valid masters may round
    // their audio or video endpoints differently relative to the source.
    let source = upload
        .name
        .as_ref()
        .zip(upload.source.strip_prefix("sha256:"))
        .map(|(name, hash)| local_path(&cache, &masters::source_key(&original_key(hash, name))))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(&upload.file));
    let _pinned = crate::file_pins::pin([&dest, &source]);
    let folder = tempfile::tempdir_in(scratch_dir(&cache)?).map_err(|e| e.to_string())?;
    let staged = folder.path().join("winner.mp4");
    local_first::room(app, size)?;
    fetch_key(app, &upload.original_key, &staged).await?;
    let worker = Arc::clone(app);
    let key = upload.original_key.clone();
    tokio::task::spawn_blocking(move || {
        {
            let _making = worker.cloud_media.making.lock();
            if size_of(&staged) != size || !masters::reusable(&source, &staged, true) {
                return Err("the cloud master doesn't match the imported video".to_owned());
            }
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::rename(&staged, &dest).map_err(|e| e.to_string())?;
            remember_local_original(&cache, &key, &dest);
        }
        worker.media.evicted(&dest.to_string_lossy());
        for project in worker.store.list() {
            let differs =
                |cloud: &edit_core::CloudMedia| cloud.original == key && cloud.size != size;
            if !worker.store.get(&project.id).is_some_and(|live| {
                live.project
                    .media
                    .iter()
                    .filter_map(|m| m.cloud.as_ref())
                    .any(differs)
            }) {
                continue;
            }
            worker.store.update(&project.id, "cloud", |live| {
                for cloud in live
                    .media
                    .iter_mut()
                    .filter_map(|m| m.cloud.as_mut())
                    .filter(|c| differs(c))
                {
                    cloud.size = size;
                }
                Ok(())
            })?;
            worker.cloud_projects.wrote(&project.id, false);
        }
        Ok(size)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Starts an upload job again after a restart.
fn resume_upload(app: &Arc<App>, job: &Job) -> Result<(), Resume> {
    let args = &job.args;
    if args.get("pieces").is_some_and(Value::is_string) {
        return Err(Resume::Gone("pieced proxies retired".to_owned()));
    }
    if args.get("working").is_some_and(Value::is_string) {
        return local_first::resume(app, job);
    }
    let upload: Upload = serde_json::from_value(Value::Object(args.clone()))
        .map_err(|_| Resume::Gone("not an upload".to_owned()))?;
    let originals = upload.upload_original.then_some(upload.file.as_str());
    for path in originals.into_iter().chain(upload.local.as_deref()) {
        if !crate::drives::present_blocking(Path::new(path))
            .map_err(|why| Resume::from(why.to_string()))?
        {
            if upload.upload_original {
                app.cloud.up_ended(&upload.original_key, false);
            }
            return Err(Resume::Gone(format!("{path} is gone")));
        }
    }
    if drive_copy::changed(&upload, args).map_err(|why| Resume::from(why.to_string()))? {
        app.cloud.up_ended(&upload.original_key, false);
        return Err(Resume::Gone("the Drive recording was replaced".into()));
    }
    launch_upload(app, upload, Some(args));
    Ok(())
}

/// What starts the uploads again after a restart.
pub fn resumers(app: &Arc<App>) -> Resumers {
    let weak = Arc::downgrade(app);
    let mut out: Resumers = HashMap::new();
    out.insert(
        "upload".to_owned(),
        Arc::new(move |job: Job| {
            let weak = weak.clone();
            Box::pin(async move {
                let Some(app) = weak.upgrade() else {
                    return Err(Resume::Gone("Edit is stopping".to_owned()));
                };
                resume_upload(&app, &job)
            })
        }),
    );
    out
}

/// Every upload job still to do whose original goes up: said to the cloud as going up (cloud.ts `goingUp`).
pub fn note_originals_going_up(app: &App) {
    for job in app.jobs.list_kind("upload") {
        if !job.live() {
            continue;
        }
        let original = job.args.get("originalKey").and_then(Value::as_str);
        let goes = job.args.get("uploadOriginal") == Some(&Value::Bool(true));
        if let (true, Some(key)) = (goes, original) {
            app.cloud.going_up(key);
        }
    }
}

// ---------------------------------------------------------------------------
// Putting a file here in the cloud.

/// A file as the project names it once it's in the cloud.
#[derive(Clone, Debug)]
pub struct Made {
    pub path: String,
    pub name: String,
    pub probe: Probe,
    pub cloud: Option<CloudCopy>,
}

/// Uploads `path` to `key` and waits for it.
async fn upload_now(app: &App, path: &Path, key: &str) -> Result<(), String> {
    app.cloud
        .upload_file(path, key, None, None)
        .await
        .map_err(|error| error.message().to_owned())
}

/// Puts a file Edit made itself (or one that never went up) in the cloud, deduplicated by content: a sound, a
/// picture or a short render as the file itself, footage-sized video with a proxy.
pub async fn upload_made(
    app: &Arc<App>,
    path: &Path,
    probe: &Probe,
    name: &str,
) -> Result<Made, String> {
    let own = probe.kind != MediaKind::Video || (is_file(path) && size_of(path) <= OWN_FILE_MAX);
    put_hashed(app, path, probe, name, own).await
}

pub(crate) async fn put_hashed(
    app: &Arc<App>,
    path: &Path,
    probe: &Probe,
    name: &str,
    own: bool,
) -> Result<Made, String> {
    let hex = {
        let (app, path) = (Arc::clone(app), path.to_path_buf());
        tokio::task::spawn_blocking(move || sha256_file(&app, &path))
            .await
            .map_err(|error| error.to_string())??
    };
    let source = format!("sha256:{hex}");
    let size = size_of(path);
    let record = get_record(app, &source).await?;
    let known = record
        .as_ref()
        .map(|record| record.original_key.clone())
        .filter(|key| valid_key(key));
    let original = known.unwrap_or_else(|| original_key(&hex, name));
    if record.is_none() {
        put_record(
            app,
            json!({ "source": source, "name": name, "originalKey": original, "size": size }),
        )
        .await?;
    }
    let need_original = ready_original(record.as_ref()).is_none();
    let cache = app.store.cache_dir();
    if own {
        if need_original {
            upload_now(app, path, &original).await?;
        }
        if need_original || ready_proxy(record.as_ref()).is_none() {
            put_record(
                app,
                json!({
                    "source": source,
                    "originalReady": true,
                    "proxyKey": original,
                    "proxyReady": true,
                    "duration": probe.duration,
                }),
            )
            .await?;
        }
        let made = if probe.kind == MediaKind::Image {
            path.to_string_lossy().into_owned()
        } else {
            playback_path(&original, app.port())
        };
        carry_analysis(&cache, &path.to_string_lossy(), &made);
        return Ok(Made {
            path: made,
            name: name.to_owned(),
            probe: probe.clone(),
            cloud: Some(CloudCopy {
                source,
                original: original.clone(),
                proxy: Some(original),
                size,
            }),
        });
    }
    {
        let (cache, original, path) = (cache.clone(), original.clone(), path.to_path_buf());
        let _ = tokio::task::spawn_blocking(move || {
            remember_local_original(&cache, &original, &path);
        })
        .await;
    }
    let ready = ready_proxy(record.as_ref());
    let proxy = ready
        .clone()
        .or_else(|| proxy_key(&source))
        .ok_or_else(|| "no proxy key".to_owned())?;
    if ready.is_some() {
        if need_original {
            upload_now(app, path, &original).await?;
            put_record(
                app,
                json!({ "source": source, "originalReady": true, "size": size }),
            )
            .await?;
        }
    } else {
        let local = local_path(&cache, &proxy);
        let made_here = !is_file(&local);
        if made_here {
            let (from, to, probe) = (path.to_path_buf(), local.clone(), probe.clone());
            tokio::task::spawn_blocking(move || {
                if let Some(dir) = to.parent() {
                    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
                }
                edit_engine::media::make_cloud_proxy(&from, &probe, &to).inspect_err(|_| {
                    let _ = std::fs::remove_file(&to);
                })
            })
            .await
            .map_err(|error| error.to_string())??;
        }
        let sent = async {
            if need_original {
                upload_now(app, path, &original).await?;
                put_record(
                    app,
                    json!({ "source": source, "originalReady": true, "size": size, "duration": probe.duration }),
                )
                .await?;
            }
            // Another Mac's proxy there already (its row not marked yet) is used, never sent over: blocks of it are
            // kept on Macs and at the relay's edge by its key alone.
            let there = app
                .cloud
                .head(&proxy)
                .await
                .map_err(|error| error.message().to_owned())?;
            if there.is_none() {
                upload_now(app, &local, &proxy).await?;
            } else if made_here {
                let _ = tokio::fs::remove_file(&local).await;
            }
            put_record(
                app,
                json!({ "source": source, "proxyKey": proxy, "proxyReady": true }),
            )
            .await
        };
        let sent = keeping_fresh(app, &source, FRESH_EVERY, sent).await;
        if let Err(why) = sent {
            if made_here {
                let _ = tokio::fs::remove_file(&local).await;
            }
            return Err(why);
        }
    }
    let made = playback_path(&proxy, app.port());
    carry_analysis(&cache, &path.to_string_lossy(), &made);
    Ok(Made {
        path: made,
        name: name.to_owned(),
        probe: probe.clone(),
        cloud: Some(CloudCopy {
            source,
            original,
            proxy: Some(proxy),
            size,
        }),
    })
}

/// The hash an original's key names (`edit/originals/sha256/<hex>/<name>`), when it names one.
pub fn hash_folder_of_key(key: &str) -> Option<String> {
    let hex = key
        .strip_prefix("edit/originals/sha256/")?
        .split('/')
        .next()?;
    (hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| hex.to_lowercase())
}

/// The key a proxy made again goes to, beside `old`'s: `<old>.again-<tag>.mp4` (`tag`: the start of its hash). Its
/// owner reads as the old one's (the relay's sweep and the cache's cleaner stop a source's id at the dot).
pub fn proxy_again(old: &str, tag: &str) -> String {
    format!("{}.again-{tag}.mp4", proxy_stem(old))
}

/// `old` without `.mp4` and any `.again-…` it had: what every proxy made again of a source starts with.
fn proxy_stem(old: &str) -> &str {
    let stem = old.strip_suffix(".mp4").unwrap_or(old);
    match stem.rfind(".again-") {
        Some(at) => stem.get(..at).unwrap_or(stem),
        None => stem,
    }
}

/// Whether `key` is a proxy made again for the source whose proxy was `old`.
pub fn is_proxy_again(old: &str, key: &str) -> bool {
    key != old
        && key
            .strip_prefix(proxy_stem(old))
            .and_then(|rest| rest.strip_prefix(".again-"))
            .is_some_and(|rest| rest.ends_with(".mp4"))
}

/// Puts `path` (checked to be the source's own file) back at its own original key, with its proxy: R2's still there,
/// else one sent to a key of its own beside the old (`proxy_again`: this Mac's copy of the old one, or one made now).
/// The old key is never written again: Macs keep its blocks, and the relay's edge its ranges, by the key alone, and a
/// proxy made again is other bytes. Marks the registry ready, asked again after (a sweep's deletion that ran before
/// the mark is sent again). The copy as the cloud now has it (its proxy may be the new key). Its row is kept fresh
/// while it goes up.
pub(crate) async fn put_back(
    app: &Arc<App>,
    path: &Path,
    probe: &Probe,
    cloud: &CloudCopy,
    name: &str,
) -> Result<CloudCopy, String> {
    let cache = app.store.cache_dir();
    let size = size_of(path);
    if get_record(app, &cloud.source).await?.is_none() {
        put_record(
            app,
            json!({ "source": cloud.source, "name": name, "originalKey": cloud.original, "size": size }),
        )
        .await?;
    }
    let old = cloud
        .proxy
        .clone()
        .filter(|proxy| *proxy != cloud.original && valid_key(proxy));
    // The proxy: (its key, the file here sent to it, whether that file was made now).
    let mut proxy: Option<(String, Option<PathBuf>, bool)> = None;
    if let Some(old) = old {
        let there = app
            .cloud
            .head(&old)
            .await
            .map_err(|error| error.message().to_owned())?;
        proxy = Some(if there.is_some() {
            (old, None, false)
        } else {
            let (worker, from, kept, probe) = (
                Arc::clone(app),
                path.to_path_buf(),
                local_path(&cache, &old),
                probe.clone(),
            );
            let making = cache
                .join("cloud")
                .join("making")
                .join(format!("{}.mp4", crate::transcribe::uuid()));
            tokio::task::spawn_blocking(move || -> Result<(String, PathBuf, bool), String> {
                let made = !has_bytes(&kept);
                let file = if made {
                    if probe.kind != MediaKind::Video {
                        return Err(format!(
                            "{name} is no footage to make a proxy of",
                            name = from.display()
                        ));
                    }
                    if let Some(dir) = making.parent() {
                        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
                    }
                    edit_engine::media::make_cloud_proxy(&from, &probe, &making).inspect_err(
                        |_| {
                            let _ = std::fs::remove_file(&making);
                        },
                    )?;
                    making.clone()
                } else {
                    kept
                };
                let hex = sha256_file(&worker, &file)?;
                let key = proxy_again(&old, hex.get(..12).unwrap_or(&hex));
                if !made {
                    return Ok((key, file, false));
                }
                let local = local_path(&worker.store.cache_dir(), &key);
                if let Some(dir) = local.parent() {
                    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
                }
                std::fs::rename(&making, &local).map_err(|error| {
                    let _ = std::fs::remove_file(&making);
                    error.to_string()
                })?;
                Ok((key, local, true))
            })
            .await
            .map_err(|error| error.to_string())?
            .map(|(key, file, made)| (key, Some(file), made))?
        });
    }
    let sent = async {
        for round in 0..2 {
            let original_there = send_unless_there(app, path, &cloud.original, size).await?;
            put_record(
                app,
                json!({ "source": cloud.source, "originalReady": true, "size": size, "duration": probe.duration }),
            )
            .await?;
            let mut proxy_there = true;
            if let Some((key, file, _)) = &proxy {
                if let Some(file) = file {
                    proxy_there = send_unless_there(app, file, key, size_of(file)).await?;
                }
                put_record(
                    app,
                    json!({ "source": cloud.source, "proxyKey": key, "proxyReady": true }),
                )
                .await?;
            }
            // Asked again once marked: a sweep's deletion that ran before the mark dropped it is sent over again.
            let landed = landed(app, &cloud.original, size).await?
                && match &proxy {
                    Some((key, Some(file), _)) => landed(app, key, size_of(file)).await?,
                    Some((key, None, _)) => app
                        .cloud
                        .head(key)
                        .await
                        .map_err(|error| error.message().to_owned())?
                        .is_some(),
                    None => true,
                };
            if landed {
                return Ok(());
            }
            diag::warn(
                "cloud",
                &format!(
                    "{name}: gone from R2 again as it was put back (sent {}{}), sent again",
                    if original_there { "before" } else { "now" },
                    if proxy_there { "" } else { ", its proxy now" }
                ),
            );
            if round == 1 {
                break;
            }
        }
        Err(format!(
            "{name} didn't stay in the cloud as it was put back"
        ))
    };
    let sent = keeping_fresh(app, &cloud.source, FRESH_EVERY, sent).await;
    if sent.is_err() {
        if let Some((_, Some(file), true)) = &proxy {
            let _ = tokio::fs::remove_file(file).await;
        }
    }
    sent?;
    {
        let (cache, original, path) = (cache.clone(), cloud.original.clone(), path.to_path_buf());
        let _ = tokio::task::spawn_blocking(move || {
            remember_local_original(&cache, &original, &path);
        })
        .await;
    }
    forget_key(app, &cloud.original);
    if let Some((key, ..)) = &proxy {
        forget_key(app, key);
    }
    Ok(CloudCopy {
        proxy: proxy.map(|(key, ..)| key).or_else(|| cloud.proxy.clone()),
        ..cloud.clone()
    })
}

/// Sends `path` to `key` unless R2 holds it at `size` (whether it did); another file there is refused, never replaced.
async fn send_unless_there(app: &App, path: &Path, key: &str, size: u64) -> Result<bool, String> {
    let there = app
        .cloud
        .head(key)
        .await
        .map_err(|error| error.message().to_owned())?;
    match there {
        Some(there) if there.size == size => Ok(true),
        Some(there) => Err(format!(
            "{key} holds another file ({} bytes, not {size}): it's left as it is",
            there.size
        )),
        None => upload_now(app, path, key).await.map(|()| false),
    }
}

/// Whether R2 holds `key` at `size`.
async fn landed(app: &App, key: &str, size: u64) -> Result<bool, String> {
    app.cloud
        .head(key)
        .await
        .map(|there| there.is_some_and(|there| there.size == size))
        .map_err(|error| error.message().to_owned())
}

/// Puts project `project`'s effect render at `path` in the cloud as the project's own file: its own preview
/// whatever its size, this computer's copy of it the render itself, linked into the cache.
pub async fn upload_render(
    app: &Arc<App>,
    project: &str,
    path: &Path,
    probe: &Probe,
    name: &str,
) -> Result<Made, String> {
    upload_render_version(app, project, path, probe, name, &RenderUpload::New).await
}

pub(crate) enum RenderUpload {
    New,
    Replace,
    Restore(String),
}

/// A manual replacement gets an independent object. A lost render returns to its original key.
pub(crate) async fn upload_render_version(
    app: &Arc<App>,
    project: &str,
    path: &Path,
    probe: &Probe,
    name: &str,
    upload: &RenderUpload,
) -> Result<Made, String> {
    let file = path
        .file_name()
        .map(|file| file.to_string_lossy().into_owned())
        .unwrap_or_default();
    let key = match upload {
        RenderUpload::New => crate::effect_cloud::key_of(project, &file),
        RenderUpload::Replace => crate::effect_cloud::repair_key(project, &file)?,
        RenderUpload::Restore(key) => key.clone(),
    };
    let size = size_of(path);
    let hex = {
        let (app, path) = (Arc::clone(app), path.to_path_buf());
        tokio::task::spawn_blocking(move || sha256_file(&app, &path))
            .await
            .map_err(|error| error.to_string())??
    };
    let exists = crate::effect_cloud::head(app, &key)
        .await
        .map_err(|e| e.message().to_owned())?
        .is_some();
    if exists && !matches!(upload, RenderUpload::New) {
        return Err(format!("the render's object key {key} is already taken"));
    }
    if !exists {
        if matches!(upload, RenderUpload::Restore(_))
            && !crate::effect_cloud::may_repair(app, project)
        {
            return Err("the project lock was lost before the render could be restored".into());
        }
        upload_now(app, path, &key).await?;
        forget_key(app, &key);
    }
    let cache = app.store.cache_dir();
    if matches!(upload, RenderUpload::Restore(_)) {
        // The old whole copy can still be here when a HEAD discovered the loss.
        let _ = tokio::fs::remove_file(crate::effect_cloud::cache_path(&cache, &key)).await;
    }
    crate::effect_cloud::link_into(path, &cache, &key);
    let made = playback_path(&key, app.port());
    carry_analysis(&cache, &path.to_string_lossy(), &made);
    Ok(Made {
        path: made,
        name: name.to_owned(),
        probe: probe.clone(),
        cloud: Some(CloudCopy {
            source: format!("sha256:{hex}"),
            original: key.clone(),
            proxy: Some(key),
            size,
        }),
    })
}

// ---------------------------------------------------------------------------
// Streaming a cloud medium to the page, the players and FFmpeg.

/// A signed URL for `key`, kept until an hour before it lapses: through the relay's edge for a proxy's blocks (bounded
/// ranges of up to 8 MiB), R2's own for any other read.
pub async fn streaming_url(app: &App, key: &str, edge: bool) -> Result<String, String> {
    let kept = format!("{} {key}", if edge { "edge" } else { "r2" });
    let now = now_ms();
    if let Some((url, until)) = state(app).signed.lock().get(&kept) {
        if now < *until {
            return Ok(url.clone());
        }
    }
    let url = app
        .cloud
        .presign(key, Verb::Get, Some(SIGN_SECONDS), edge)
        .await
        .map_err(|error| error.message().to_owned())?;
    state(app)
        .signed
        .lock()
        .insert(kept, (url.clone(), now + SIGNED_KEPT_MS));
    Ok(url)
}

/// Forgets `key`'s signed URLs (a lapsed or refused one is signed again).
fn forget_streams(app: &App, key: &str) {
    let mut signed = state(app).signed.lock();
    signed.remove(&format!("edge {key}"));
    signed.remove(&format!("r2 {key}"));
}

/// Forgets what this server noted of `key` in the cloud (its signed URLs, its size): it was put back.
pub(crate) fn forget_key(app: &App, key: &str) {
    forget_streams(app, key);
    state(app).sizes.lock().remove(key);
    proxy_reads::forget(app, key);
}

/// What `key`'s blocks are read from: the relay's edge, else R2.
fn block_source(app: &Arc<App>, key: &str, etag: Option<String>) -> Source {
    use futures_util::FutureExt;
    let sign = |edge: bool| -> Sign {
        let (app, key, etag) = (Arc::downgrade(app), key.to_owned(), etag.clone());
        Arc::new(move || {
            let (app, key, etag) = (app.clone(), key.clone(), etag.clone());
            async move {
                let app = app.upgrade().ok_or_else(|| "Edit is stopping".to_owned())?;
                let signed = streaming_url(&app, &key, edge).await?;
                if let Some(etag) = etag.filter(|_| edge) {
                    let mut url = reqwest::Url::parse(&signed).map_err(|err| err.to_string())?;
                    if url.path().starts_with("/v1/media/") {
                        url.query_pairs_mut().append_pair("etag", &etag);
                        return Ok(url.into());
                    }
                }
                Ok(signed)
            }
            .boxed()
        })
    };
    let lost = is_footage_proxy(key) || crate::effect_cloud::render_project(key).is_some();
    let current = etag.as_ref().map(|etag| {
        let (app, key, etag) = (Arc::downgrade(app), key.to_owned(), etag.clone());
        let current: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
            app.upgrade()
                .is_some_and(|app| proxy_reads::current(&app, &key, &etag))
        });
        current
    });
    Source {
        edge: sign(true),
        direct: Some(sign(false)),
        missing: lost.then(|| {
            let (app, key, etag) = (Arc::downgrade(app), key.to_owned(), etag.clone());
            let missing: Arc<dyn Fn(u16) + Send + Sync> = Arc::new(move |status| {
                if let Some(app) = app.upgrade() {
                    if is_footage_proxy(&key) {
                        if status == 404 {
                            proxy_reads::missing(&app, &key, etag.as_deref());
                        } else {
                            proxy_reads::changed(&app, &key, etag.as_deref());
                        }
                    } else if status == 404 {
                        crate::effect_cloud::lost(&app, &key);
                    }
                }
            });
            missing
        }),
        etag,
        current,
    }
}

pub async fn blocks_for(app: &Arc<App>, key: &str) -> Result<(String, Source), String> {
    if !is_footage_proxy(key) {
        return Ok((key.to_owned(), block_source(app, key, None)));
    }
    let Some(etag) = proxy_reads::generation(app, key).await? else {
        repair_proxy(app, key);
        return Err("R2 answered 404 to a proxy read".to_owned());
    };
    Ok((
        proxy_reads::versioned(key, &etag),
        block_source(app, key, Some(etag)),
    ))
}

fn plain(status: StatusCode, message: &str) -> Response {
    crate::http::error::text(status, message.to_owned())
}

/// A cloud medium's `kind` of file, from its whole copy here, else R2 (in blocks, else straight); `None` when it has
/// none in the cloud or the cloud is off.
pub async fn stream_from_cloud(
    app: &Arc<App>,
    method: &Method,
    headers: &HeaderMap,
    cloud: Option<&CloudCopy>,
    kind: &str,
) -> Option<Response> {
    let key = stream_key(cloud, kind)?;
    let answer = stream_object(app, method, headers, &key).await?;
    if answer.status() == StatusCode::NOT_FOUND && is_footage_proxy(&key) {
        return Some(
            proxy_reads::fallback(app, method, headers, &key, cloud)
                .await
                .unwrap_or(answer),
        );
    }
    Some(answer)
}

/// `key`'s bytes, the range asked passed through: never a redirect (the bucket has no CORS policy for the page).
pub async fn stream_key_from_cloud(
    app: &Arc<App>,
    method: &Method,
    headers: &HeaderMap,
    key: &str,
) -> Option<Response> {
    let answer = stream_object(app, method, headers, key).await?;
    if answer.status() == StatusCode::NOT_FOUND && is_footage_proxy(key) {
        return Some(
            proxy_reads::fallback(app, method, headers, key, None)
                .await
                .unwrap_or(answer),
        );
    }
    Some(answer)
}

async fn stream_object(
    app: &Arc<App>,
    method: &Method,
    headers: &HeaderMap,
    key: &str,
) -> Option<Response> {
    let local = local_path(&app.store.cache_dir(), key);
    if is_file(&local) {
        let mut response = crate::http::files::serve_file(method, headers, local).await;
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        return Some(response);
    }
    if !app.cloud.enabled() {
        return None;
    }
    let range = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let (block_key, source) = match blocks_for(app, key).await {
        Ok(blocks) => blocks,
        Err(_) if proxy_reads::missing_recently(app, key) => {
            return Some(plain(StatusCode::NOT_FOUND, "the proxy isn't in the cloud"));
        }
        Err(why) => return Some(plain(StatusCode::BAD_GATEWAY, &diag::scrub(&why))),
    };
    hurry(app, key);
    if let Some(served) = app
        .blocks
        .serve(&block_key, range.as_deref(), &source)
        .await
    {
        return Some(served);
    }
    if proxy_reads::missing_recently(app, key) {
        return Some(plain(StatusCode::NOT_FOUND, "the proxy isn't in the cloud"));
    }
    app.blocks.note_viewer_miss();
    let answer = straight(app, key, range.as_deref(), true, source.etag.as_deref()).await;
    // R2 hasn't it: the footage of open projects that uses it, fetched back (refetch.rs).
    if answer.status() == StatusCode::NOT_FOUND {
        crate::effect_cloud::lost(app, key);
        if is_footage_proxy(key) {
            proxy_reads::missing(app, key, source.etag.as_deref());
        } else {
            crate::refetch::lost(app, key);
        }
    }
    Some(answer)
}

/// `key` read from R2 itself (signed again once when R2 refuses a lapsed URL), its answer passed through.
async fn straight(
    app: &App,
    key: &str,
    range: Option<&str>,
    uncached: bool,
    etag: Option<&str>,
) -> Response {
    for attempt in 0..2 {
        let url = match streaming_url(app, key, false).await {
            Ok(url) => url,
            Err(why) => return plain(StatusCode::BAD_GATEWAY, &diag::scrub(&why)),
        };
        let mut ask = app.relay.http().get(&url);
        if let Some(etag) = etag {
            ask = ask.header(header::IF_MATCH, etag);
        }
        if let Some(range) = range {
            ask = ask.header(header::RANGE, range);
        }
        let answer = match ask.send().await {
            Ok(answer) => answer,
            Err(error) => {
                return plain(
                    StatusCode::BAD_GATEWAY,
                    &format!(
                        "couldn't reach the cloud: {}",
                        diag::scrub(&error.to_string())
                    ),
                );
            }
        };
        if answer.status() == StatusCode::FORBIDDEN && attempt == 0 {
            forget_streams(app, key);
            continue;
        }
        let mut response = Response::builder().status(answer.status());
        for name in [
            header::CONTENT_TYPE,
            header::CONTENT_LENGTH,
            header::CONTENT_RANGE,
            header::ACCEPT_RANGES,
            header::ETAG,
            header::LAST_MODIFIED,
        ] {
            if let Some(value) = answer.headers().get(&name) {
                response = response.header(name, value.clone());
            }
        }
        if uncached {
            response = response.header(header::CACHE_CONTROL, "no-cache");
        }
        return response
            .body(Body::from_stream(answer.bytes_stream()))
            .unwrap_or_else(|_| {
                plain(
                    StatusCode::BAD_GATEWAY,
                    "the cloud's answer couldn't be passed on",
                )
            });
    }
    plain(StatusCode::BAD_GATEWAY, "the cloud refused the read")
}

// ---------------------------------------------------------------------------
// The loopback reader an export's FFmpeg cuts cloud originals through.

fn reader_id(secret: &str, key: &str) -> String {
    let digest = Sha256::digest(format!("{secret}\0{key}"));
    hex(digest.get(..16).unwrap_or_default())
}

/// A credential-free address of `key` on this server, named `name` (FFmpeg reads the extension).
pub fn reader_url(app: &App, key: &str, name: &str) -> String {
    let id = reader_id(&state(app).secret, key);
    state(app)
        .readers
        .lock()
        .entry(id.clone())
        .or_insert_with(|| Reader {
            key: key.to_owned(),
            piece: READ_PIECE_FIRST / 2,
            next: 0,
            layout: Default::default(),
        });
    format!(
        "http://127.0.0.1:{}{READER_PREFIX}{id}/{}",
        app.port(),
        encode_component(name)
    )
}

async fn size_in_cloud(app: &App, key: &str) -> Result<Option<u64>, String> {
    if let Some(size) = state(app).sizes.lock().get(key) {
        return Ok(Some(*size));
    }
    let head = crate::effect_cloud::head(app, key)
        .await
        .map_err(|error| error.message().to_owned())?;
    if let Some(head) = &head {
        state(app).sizes.lock().insert(key.to_owned(), head.size);
    }
    Ok(head.map(|head| head.size))
}

fn unsatisfiable(size: Option<u64>) -> Response {
    let mut response = plain(StatusCode::RANGE_NOT_SATISFIABLE, "range not satisfiable");
    if let Some(size) = size {
        if let Ok(value) = HeaderValue::from_str(&format!("bytes */{size}")) {
            response.headers_mut().insert(header::CONTENT_RANGE, value);
        }
    }
    response
}

/// `bytes=<from>-[<to>]`.
fn read_range(asked: &str) -> Option<(u64, Option<u64>)> {
    let (from, to) = asked.strip_prefix("bytes=")?.split_once('-')?;
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(from) || !(to.is_empty() || digits(to)) {
        return None;
    }
    let from = from.parse().ok()?;
    let to = if to.is_empty() {
        None
    } else {
        Some(to.parse().ok()?)
    };
    Some((from, to))
}

/// `GET /api/cloud/reader/<id>/<name>`: a range of the reader's key, from R2; an open-ended read answered in a piece.
pub async fn answer_read(app: &Arc<App>, id: &str, headers: &HeaderMap) -> Response {
    answer_window(app, id, headers, None).await
}
pub(crate) async fn answer_window(
    app: &Arc<App>,
    id: &str,
    headers: &HeaderMap,
    window: Option<(f64, f64)>,
) -> Response {
    let key = state(app)
        .readers
        .lock()
        .get(id)
        .map(|reader| reader.key.clone());
    let Some(key) = key else {
        return plain(StatusCode::NOT_FOUND, "no such read");
    };
    if !app.cloud.enabled() {
        return plain(
            StatusCode::SERVICE_UNAVAILABLE,
            "cloud footage needs Edit's cloud connection",
        );
    }
    // Export audio sometimes reads a proxy. Give it the same generation checks and fallback as playback.
    if is_footage_proxy(&key) {
        return stream_key_from_cloud(app, &Method::GET, headers, &key)
            .await
            .unwrap_or_else(|| plain(StatusCode::NOT_FOUND, "the proxy isn't in the cloud"));
    }
    let size = match size_in_cloud(app, &key).await {
        Ok(Some(size)) => size,
        Ok(None) => {
            crate::effect_cloud::lost(app, &key);
            crate::refetch::lost(app, &key);
            return plain(StatusCode::NOT_FOUND, "it isn't in the cloud");
        }
        Err(why) => return plain(StatusCode::BAD_GATEWAY, &diag::scrub(&why)),
    };
    let asked = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("bytes=0-");
    let Some((from, to)) = read_range(asked) else {
        return unsatisfiable(Some(size));
    };
    if from >= size {
        return unsatisfiable(Some(size));
    }
    let last = size - 1;
    let end = match to {
        Some(to) => to.min(last),
        None => {
            let layout = state(app)
                .readers
                .lock()
                .get(id)
                .map(|r| Arc::clone(&r.layout));
            let Some(layout) = layout else {
                return plain(StatusCode::NOT_FOUND, "no such read");
            };
            let ranges = reader::ranges(app, &key, size, &layout, window).await;
            let mut readers = state(app).readers.lock();
            let Some(file) = readers.get_mut(id) else {
                return plain(StatusCode::NOT_FOUND, "no such read");
            };
            reader::reach(file, from, size, &ranges)
        }
    };
    if end < from {
        return unsatisfiable(Some(size));
    }
    let answer = straight(app, &key, Some(&format!("bytes={from}-{end}")), false, None).await;
    if answer.status() == StatusCode::NOT_FOUND {
        state(app).sizes.lock().remove(&key);
        crate::effect_cloud::lost(app, &key);
    }
    if !answer.status().is_success() {
        return answer;
    }
    if !reader::exact(&answer, from, end, size) {
        state(app).sizes.lock().remove(&key);
        return plain(
            StatusCode::BAD_GATEWAY,
            "the cloud answered with a different byte range",
        );
    }
    let (_, body) = answer.into_parts();
    Response::builder()
        .status(StatusCode::PARTIAL_CONTENT)
        .header(header::CONTENT_TYPE, crate::cloud::content_type(&key))
        .header(header::CONTENT_LENGTH, end - from + 1)
        .header(header::CONTENT_RANGE, format!("bytes {from}-{end}/{size}"))
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONNECTION, "close")
        .body(body)
        .unwrap_or_else(|_| plain(StatusCode::BAD_GATEWAY, "the read couldn't be answered"))
}

/// The edit an export reads: each cloud medium's full-quality original, from this machine's own file, its whole copy
/// here, else through the loopback reader (blocking: it reads `local-originals.json`).
pub fn for_export(app: &Arc<App>, project: &Project) -> Project {
    for_export_checked(app, project).unwrap_or_else(|_| project.clone())
}

/// Source selection for jobs that can wait for a drive to answer again.
pub(crate) fn for_export_checked(app: &Arc<App>, project: &Project) -> Result<Project, String> {
    let mut out = project.clone();
    let cache = app.store.cache_dir();
    let mut stills = Vec::new();
    // Media left in the list but on no track isn't read, so a drive it's on can be away.
    let used = crate::missing_media::used_ids(project);
    for media in &mut out.media {
        if !used.contains(media.id.as_str()) {
            continue;
        }
        let image = media.kind == MediaKind::Image;
        if !image && playback_key(&media.path).is_none() {
            continue;
        }
        let Some(cloud) = &media.cloud else {
            continue;
        };
        let original = cloud.original.clone();
        if !valid_key(&original) {
            continue;
        }
        if image
            && cloud.proxy.as_deref().unwrap_or(&original) == original
            && crate::drives::present_blocking(Path::new(&media.path))
                .map_err(|why| why.to_string())?
        {
            continue;
        }
        let here = local_original_checked(&cache, &original, true)?.or_else(|| {
            Some(local_path(&cache, &original)).filter(|path| complete_copy(path, cloud.size))
        });
        if let Some(here) = here {
            media.path = here.to_string_lossy().into_owned();
        } else if app.cloud.enabled() && image {
            // Dec 18: exports skipped cloud stills, which image decoders need on disk.
            stills.push((media, original));
        } else if app.cloud.enabled() {
            let name = format!("original.{}", extension_of(&original));
            media.path = reader_url(app, &original, &name);
        }
    }
    if !stills.is_empty() {
        if let Some(runtime) = stills_runtime(app) {
            runtime.block_on(async {
                use futures_util::StreamExt;
                let fetched = futures_util::stream::iter(stills.into_iter().map(|(media, key)| {
                    let path = local_path(&cache, &key);
                    async move {
                        match fetch_key(app, &key, &path).await {
                            Ok(()) => media.path = path.to_string_lossy().into_owned(),
                            Err(error) => diag::warn("cloud", &format!("{}: {error}", media.name)),
                        }
                    }
                }))
                .buffer_unordered(4)
                .collect::<Vec<()>>();
                let _ = tokio::time::timeout(RESTORE_WAIT, fetched).await;
            });
        }
    }
    Ok(out)
}

/// Whether an export of frames `start` to `end` reads footage that is only in the cloud: not here as a file, nor
/// whole in the block cache. Blocking.
pub(crate) fn export_reads_cloud(app: &App, project: &Project, start: i64, end: i64) -> bool {
    let cache = app.store.cache_dir();
    let shown: HashSet<&str> = project
        .clips
        .iter()
        .filter(|clip| clip.start < end && clip.start + clip.duration > start)
        .filter_map(|clip| clip.media_id())
        .collect();
    project.media.iter().any(|media| {
        let Some(cloud) = &media.cloud else {
            return false;
        };
        let key = &cloud.original;
        let from_cloud = if media.kind == MediaKind::Image {
            !has_bytes(Path::new(&media.path))
        } else {
            playback_key(&media.path).is_some()
        };
        shown.contains(media.id.as_str())
            && from_cloud
            && valid_key(key)
            && !matches!(local_original_checked(&cache, key, false), Ok(Some(_)))
            && !complete_copy(&local_path(&cache, key), cloud.size)
            && app
                .blocks
                .size_of(key)
                .is_none_or(|size| app.blocks.bytes_here(key) < size)
    })
}

// ---------------------------------------------------------------------------
// Whole copies ahead of the viewer.

/// Files a play needs next, then the start, section jumps, later and earlier footage.
/// While opening, keep the first minutes in order and move later graphics to the back.
fn play_rank(
    start: f64,
    end: f64,
    at: f64,
    sections: &[f64],
    head: Option<f64>,
    graphic: bool,
) -> u8 {
    let overlaps = |frame: f64, seconds: f64| start < frame + seconds && end > frame;
    if let Some(head) = head {
        if start < head {
            0
        } else if graphic {
            2
        } else {
            1
        }
    } else if overlaps(at, 30.) {
        0
    } else if overlaps(0., 30.) {
        1
    } else if sections.iter().any(|&part| overlaps(part, 15.)) {
        2
    } else if end > at {
        3
    } else {
        4
    }
}

fn footage_in_order(project: &Project, frame: f64, head: Option<f64>) -> Vec<String> {
    let fps = project.fps();
    let sections: Vec<_> = edit_core::sections(project)
        .parts
        .into_iter()
        .map(|part| part.start as f64 / fps)
        .collect();
    let media: HashMap<_, _> = project.media.iter().map(|m| (m.id.as_str(), m)).collect();
    let mut clips: Vec<_> = project
        .clips
        .iter()
        .filter_map(|clip| {
            let m = media.get(clip.media_id()?)?;
            let rank = play_rank(
                clip.start as f64 / fps,
                clip.start.saturating_add(clip.duration) as f64 / fps,
                frame / fps,
                &sections,
                head,
                m.effect.as_ref().is_some_and(|x| !x.is_empty()),
            );
            Some((rank, clip.start, *m))
        })
        .collect();
    clips.sort_by_key(|(rank, start, _)| (*rank, *start));
    let mut seen = HashSet::new();
    clips
        .into_iter()
        .filter_map(|(_, _, m)| {
            if !matches!(m.kind, MediaKind::Audio | MediaKind::Video)
                || !crate::drives::present_blocking(Path::new(&m.path)).is_ok_and(|here| !here)
            {
                return None;
            }
            stream_key(m.cloud.as_ref(), "proxy").filter(|key| seen.insert(key.clone()))
        })
        .collect()
}

#[derive(Clone, Copy)]
enum PreviewState {
    Fetching { reserved: u64 },
    Retry { at: u64, tries: usize },
    Short(u64),
    Stopped(u64),
}

#[derive(Default)]
struct PreviewQueue {
    opened: HashMap<String, (u64, HashSet<String>)>,
    waiting: VecDeque<String>,
    states: HashMap<String, PreviewState>,
    frames: HashMap<String, f64>,
}

impl PreviewQueue {
    fn open(&mut self, key: &str, now: u64) -> bool {
        self.opened
            .retain(|_, (at, _)| now.saturating_sub(*at) < 86_400_000);
        self.opened
            .values()
            .any(|(at, keys)| now.saturating_sub(*at) < 600_000 && keys.contains(key))
    }

    fn heartbeat(&mut self, id: &str, now: u64) {
        if let Some((at, _)) = self.opened.get_mut(id) {
            *at = now;
        }
    }

    fn claims(&self, except: Option<&str>) -> u64 {
        self.states
            .iter()
            .filter_map(|(id, status)| match status {
                PreviewState::Fetching { reserved } if Some(id.as_str()) != except => {
                    Some(*reserved)
                }
                _ => None,
            })
            .fold(0u64, u64::saturating_add)
    }

    fn prioritize(&mut self, keys: Vec<String>, now: u64) {
        self.states.retain(|_, status| !matches!(status,PreviewState::Stopped(until)|PreviewState::Short(until) if *until <= now));
        let wanted: HashSet<_> = keys.iter().collect();
        self.waiting
            .retain(|key| !wanted.contains(key) || self.states.contains_key(key));
        for key in keys.into_iter().rev() {
            if !self.states.contains_key(&key) {
                self.waiting.push_front(key);
            }
        }
    }

    fn claim(
        &mut self,
        urgent: Option<&str>,
        soon: impl Fn(&str) -> bool,
    ) -> Option<(String, usize)> {
        let active = self
            .states
            .values()
            .filter(|status| matches!(status, PreviewState::Fetching { .. }))
            .count();
        if active >= 6 {
            return None;
        }
        let at = match urgent {
            Some(key) => self.waiting.iter().position(|k| k == key)?,
            None if active >= 4 => self.waiting.iter().position(|k| soon(k))?,
            None => 0,
        };
        let key = self.waiting.remove(at)?;
        let tries = match self
            .states
            .insert(key.clone(), PreviewState::Fetching { reserved: 0 })
        {
            Some(PreviewState::Retry { tries, .. }) => tries,
            _ => 0,
        };
        Some((key, tries))
    }

    /// Reserve only unwritten blocks. Other fills cannot claim the same free bytes.
    fn reserve(&mut self, key: &str, left: u64, room: u64) -> bool {
        let other = self.claims(Some(key));
        if left > room.saturating_sub(other) {
            return false;
        }
        if let Some(PreviewState::Fetching { reserved }) = self.states.get_mut(key) {
            *reserved = left;
        }
        true
    }
}

pub(crate) fn claimed_bytes(app: &App) -> u64 {
    state(app).previews.lock().claims(None)
}

pub(crate) fn note_open_footage(app: &App, project: &Project) {
    let keys = project
        .media
        .iter()
        .filter_map(|m| stream_key(m.cloud.as_ref(), "proxy"))
        .collect();
    state(app)
        .previews
        .lock()
        .opened
        .insert(project.id.clone(), (now_ms(), keys));
}

pub(crate) fn open_heartbeat(app: &App, id: &str, now: u64) {
    state(app).previews.lock().heartbeat(id, now);
}

fn preview_floor(app: &App, key: &str) -> u64 {
    let floor = state(app).keep_free.load(Ordering::Relaxed);
    if floor == crate::cache_cleanup::KEEP_FREE_BYTES
        && state(app).previews.lock().open(key, now_ms())
    {
        crate::cache_cleanup::cache_floor()
    } else {
        floor
    }
}

fn preview_retry(error: &str, tries: usize) -> Option<u64> {
    // A missing or forbidden object must not be requested on every frame.
    // Timeouts, rate limits and connection drops recover much sooner.
    let status = error
        .split_ascii_whitespace()
        .find_map(|s| s.parse::<u16>().ok());
    match status {
        Some(400..=499) if !matches!(status, Some(408 | 429)) => None,
        _ => Some([2, 5, 15, 30].get(tries).copied().unwrap_or(60)),
    }
}

pub(crate) fn proxy_available(app: &App, key: &str) {
    forget_key(app, key);
    let mut previews = state(app).previews.lock();
    if matches!(previews.states.get(key), Some(PreviewState::Stopped(_))) {
        previews.states.remove(key);
    }
    drop(previews);
    // The window may have switched to the original and stopped watching the proxy's download.
    for (id, _) in app.store.proxy_users(key) {
        app.store
            .events
            .emit_value(&json!({"type":"native-sources","id":id}));
    }
}

pub(crate) fn encode_restored_proxy(
    app: &App,
    key: &str,
    from: &Path,
    out: &Path,
) -> Result<(), String> {
    if key.starts_with(local_first::WORKING) {
        return masters::converted(app, from, None, out, None).map(|_| ());
    }
    let probe = edit_engine::media::probe(from)?;
    if probe.kind == MediaKind::Audio {
        let encoded = edit_engine::util::ffmpeg_command()
            .args(["-nostdin", "-v", "error", "-y", "-i"])
            .arg(from)
            .args([
                "-vn",
                "-c:a",
                "aac",
                "-b:a",
                "160k",
                "-ac",
                "2",
                "-movflags",
                "+faststart",
            ])
            .arg(out)
            .output()
            .map_err(|err| err.to_string())?;
        return if encoded.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&encoded.stderr).trim().to_owned())
        };
    }
    edit_engine::media::make_cloud_proxy(from, &probe, out)
}

pub(crate) fn playable_key(app: &App, media: &Media) -> Option<String> {
    let cloud = media.cloud.as_ref()?;
    let key = stream_key(Some(cloud), "proxy")?;
    if proxy_reads::missing_recently(app, &key)
        && valid_key(&cloud.original)
        && previewable(&cloud.original)
        && !is_file(&local_path(&app.store.cache_dir(), &key))
    {
        return Some(cloud.original.clone());
    }
    Some(key)
}

pub(crate) fn preview_failed(app: &App, key: &str) -> bool {
    if proxy_reads::missing_recently(app, key) {
        return true;
    }
    matches!(state(app).previews.lock().states.get(key),Some(PreviewState::Stopped(until)) if *until > now_ms())
}

pub(crate) fn preview_stopped(app: &App, key: &str) -> bool {
    matches!(state(app).previews.lock().states.get(key),Some(PreviewState::Stopped(until)|PreviewState::Short(until)) if *until > now_ms())
}

pub(crate) fn previews_coming(app: &App) -> HashSet<String> {
    let queue = state(app).previews.lock();
    let mut keys: HashSet<String> = queue.waiting.iter().cloned().collect();
    for (key, status) in &queue.states {
        if matches!(
            status,
            PreviewState::Fetching { .. } | PreviewState::Retry { .. }
        ) {
            keys.insert(key.clone());
        }
    }
    keys
}

impl PreviewQueue {
    fn retry_on_reconnect(&mut self) {
        for (key, status) in &self.states {
            if matches!(status, PreviewState::Retry { .. }) && !self.waiting.contains(key) {
                self.waiting.push_back(key.clone());
            }
        }
    }
}

/// Bypass an in-flight delay once per outage. Timers check ownership, so
/// an old wake cannot overwrite a new retry, a download or an eviction.
pub(crate) fn previews_reconnected(app: &Arc<App>) {
    if state(app).stopping.load(Ordering::Acquire) || !app.cloud.enabled() {
        return;
    }
    state(app).previews.lock().retry_on_reconnect();
    run_queue(app, None);
}

fn retry_preview(app: &Arc<App>, key: String, tries: usize, after: u64) {
    let at = now_ms().saturating_add(after * 1000);
    state(app)
        .previews
        .lock()
        .states
        .insert(key.clone(), PreviewState::Retry { at, tries });
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(after)).await;
        let Some(app) = weak.upgrade() else { return };
        {
            let mut queue = state(&app).previews.lock();
            if !matches!(queue.states.get(&key),Some(PreviewState::Retry{at:when,..}) if *when==at)
            {
                return;
            }
            if !app.cloud.enabled() {
                queue.states.remove(&key);
                return;
            }
            if !queue.waiting.contains(&key) {
                queue.waiting.push_back(key);
            }
        }
        run_queue(&app, None);
    });
}

pub async fn prefetch_project(app: &Arc<App>, id: &str) -> Result<(), String> {
    prefetch(app, id, None, None).await
}

pub(crate) async fn prefetch_native(app: &Arc<App>, id: &str) -> Result<(), String> {
    prefetch_project(app, id).await
}

pub(crate) async fn prefetch(
    app: &Arc<App>,
    id: &str,
    frame: Option<f64>,
    head: Option<f64>,
) -> Result<(), String> {
    if !app.cloud.enabled() {
        return Ok(());
    }
    let (worker, project) = (Arc::clone(app), id.to_owned());
    let keys = tokio::task::spawn_blocking(move || {
        let Some(live) = worker.store.get(&project) else {
            return vec![];
        };
        let at = {
            let mut queue = state(&worker).previews.lock();
            let at = queue.frames.entry(project).or_default();
            if let Some(frame) = frame {
                *at = frame;
            }
            *at
        };
        note_open_footage(&worker, &live.project);
        let cache = worker.store.cache_dir();
        footage_in_order(&live.project, at, head)
            .into_iter()
            .filter(|key| !is_file(&local_path(&cache, key)))
            .collect()
    })
    .await
    .map_err(|e| e.to_string())?;
    state(app).previews.lock().prioritize(keys, now_ms());
    run_queue(app, None);
    Ok(())
}

/// A confirmed sound or smooth playback copy uses the same slots and reservations.
pub(crate) fn queue_sound(app: &Arc<App>, key: String) {
    if !app.cloud.enabled() || is_file(&local_path(&app.store.cache_dir(), &key)) {
        return;
    }
    state(app).previews.lock().prioritize(vec![key], now_ms());
    run_queue(app, None);
}

/// A jump into a waiting file gets one of two additional slots beside the four ordinary fills.
fn hurry(app: &Arc<App>, key: &str) {
    {
        let mut queue = state(app).previews.lock();
        if let Some(index) = queue.waiting.iter().position(|item| item == key) {
            if let Some(item) = queue.waiting.remove(index) {
                queue.waiting.push_front(item);
            }
        } else if !matches!(queue.states.get(key), Some(PreviewState::Fetching { .. })) {
            return;
        }
    }
    app.blocks.hurry_copy(&block_cache_key(app, key));
    run_queue(app, Some(key));
}

fn wait_for_room(app: &Arc<App>, key: String) {
    let at = now_ms().saturating_add(30_000);
    state(app)
        .previews
        .lock()
        .states
        .insert(key.clone(), PreviewState::Short(at));
    let need = app
        .blocks
        .size_of(&key)
        .unwrap_or(crate::cloud_blocks::BLOCK)
        .saturating_sub(app.blocks.bytes_here(&block_cache_key(app, &key)));
    let wanted = preview_floor(app, &key)
        .saturating_add(need)
        .saturating_add(claimed_bytes(app));
    crate::cache_cleanup::ask_for_room(app, wanted);
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        let mut at = at;
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            let Some(app) = weak.upgrade() else {
                return;
            };
            if !app.cloud.enabled() || state(&app).stopping.load(Ordering::Acquire) {
                return;
            }
            let now = now_ms();
            let missing = app
                .blocks
                .size_of(&key)
                .unwrap_or(crate::cloud_blocks::BLOCK)
                .saturating_sub(app.blocks.bytes_here(&block_cache_key(&app, &key)));
            let target = preview_floor(&app, &key)
                .saturating_add(missing)
                .saturating_add(claimed_bytes(&app));
            let cache = app.store.cache_dir();
            let Ok(free) =
                tokio::task::spawn_blocking(move || crate::cache_cleanup::free_bytes(&cache)).await
            else {
                return;
            };
            {
                let mut queue = state(&app).previews.lock();
                if !matches!(queue.states.get(&key),Some(PreviewState::Short(until)) if *until==at)
                {
                    return;
                }
                if free < target {
                    if !queue.open(&key, now) {
                        return;
                    }
                    at = now.saturating_add(30_000);
                    queue.states.insert(key.clone(), PreviewState::Short(at));
                    continue;
                }
                queue.states.remove(&key);
                if !queue.waiting.contains(&key) {
                    queue.waiting.push_back(key);
                }
            }
            run_queue(&app, None);
            return;
        }
    });
}

fn run_queue(app: &Arc<App>, urgent: Option<&str>) {
    while app.cloud.enabled() {
        let Some((key, tries)) = state(app)
            .previews
            .lock()
            .claim(urgent, |key| app.blocks.is_soon(key))
        else {
            break;
        };
        let app = Arc::clone(app);
        tokio::spawn(async move {
            match fetch_whole_copy(&app, &key).await {
                Ok(()) => {
                    state(&app).previews.lock().states.remove(&key);
                    app.media.preview_landed(&key);
                }
                Err(crate::cloud_blocks::FetchError::NoRoom) => {
                    wait_for_room(&app, key);
                }
                Err(error) => {
                    let message = error.message();
                    let wait = preview_retry(
                        if key.starts_with(local_first::WORKING)
                            && !proxy_reads::missing_recently(&app, &key)
                        {
                            ""
                        } else {
                            &message
                        },
                        tries,
                    );
                    if tries == 0 || (tries + 1).is_multiple_of(10) {
                        diag::warn(
                            "cloud",
                            &format!("bringing {key} here whole: {}", diag::scrub(&message)),
                        );
                    }
                    if let Some(wait) = wait {
                        retry_preview(&app, key, tries.saturating_add(1), wait);
                    } else {
                        state(&app)
                            .previews
                            .lock()
                            .states
                            .insert(key, PreviewState::Stopped(now_ms() + 600_000));
                    }
                }
            }
            run_queue(&app, None);
        });
        if urgent.is_some() {
            break;
        }
    }
}

/// A cloud preview's whole copy here, through its 2 MiB blocks in the fill's lane.
pub async fn fetch_whole_copy(
    app: &Arc<App>,
    key: &str,
) -> Result<(), crate::cloud_blocks::FetchError> {
    let cache = app.store.cache_dir();
    let local = local_path(&cache, key);
    if is_file(&local) {
        return Ok(());
    }
    let floor = preview_floor(app, key);
    let room = move |left: u64, _size: u64| {
        let available = crate::cache_cleanup::free_bytes(&cache).saturating_sub(floor);
        state(app).previews.lock().reserve(key, left, available)
    };
    let (block_key, source) = blocks_for(app, key).await?;
    app.blocks
        .fetch_whole(&block_key, &local, &source, &room)
        .await
}

// ---------------------------------------------------------------------------
// A cloud project's media made ready on this machine.

/// Media of `project` that aren't on this machine and have no cloud copy: only the machine that made them has them.
pub fn stranded(project: &Project) -> Vec<String> {
    project
        .media
        .iter()
        .filter(|media| {
            media.cloud.is_none()
                && crate::drives::present_blocking(Path::new(&media.path)).is_ok_and(|here| !here)
        })
        .map(|media| media.name.clone())
        .collect()
}

fn stranded_line(names: &[&str]) -> Option<String> {
    match names {
        [] => None,
        [one] => Some(format!(
            "1 file isn't on this machine and not in the cloud ({one}): open the project on the machine that made it so it uploads"
        )),
        _ => Some(format!(
            "{} files aren't on this machine and not in the cloud ({}): open the project on the machine that made them so they upload",
            names.len(),
            names.join(", ")
        )),
    }
}

/// Makes cloud project `id` playable here (one at a time a project): each medium pointed at its proxy's stream,
/// pictures fetched, the shared analysis fetched, and what only another machine has said on the project's status.
pub async fn ensure_local(app: &Arc<App>, id: &str) -> Result<(), String> {
    let gate = Arc::clone(state(app).ensuring.lock().entry(id.to_owned()).or_default());
    let _held = gate.lock().await;
    let fetched = prepare_playback(app, id).await.err();
    fetch_analysis(app, id).await;
    // Footage whose upload never landed, or that the cloud lost, fetched back in the background (refetch.rs).
    {
        let (app, id) = (Arc::clone(app), id.to_owned());
        tokio::spawn(async move { crate::refetch::look(&app, &id).await });
    }
    let left = {
        let (app, id) = (Arc::clone(app), id.to_owned());
        tokio::task::spawn_blocking(move || {
            app.store
                .get(&id)
                .map(|live| stranded(&live.project))
                .unwrap_or_default()
        })
        .await
        .unwrap_or_default()
    };
    let missing = stranded_line(&left.iter().map(String::as_str).collect::<Vec<_>>());
    app.cloud_projects.set_missing(id, missing.clone());
    if let Some(missing) = &missing {
        diag::warn("cloud", &format!("{id}: {missing}"));
        crate::missing_media::keep_trying(app, id);
    }
    match (fetched, missing) {
        (None, None) => Ok(()),
        (None, Some(missing)) => Err(missing),
        (Some(fetched), None) => Err(fetched),
        (Some(fetched), Some(missing)) => Err(format!("{fetched}; {missing}")),
    }
}

async fn prepare_playback(app: &Arc<App>, id: &str) -> Result<(), String> {
    let mut problem = None;
    for round in 0..4 {
        let (replaced, errors) = prepare_round(app, id).await?;
        if !errors.is_empty() {
            let said = errors.join("; ");
            diag::warn("cloud", &format!("{id}: {said}"));
            problem = Some(format!(
                "some of the project's files couldn't be fetched: {said}"
            ));
        }
        if replaced == 0 || round == 3 {
            break;
        }
    }
    problem.map_or(Ok(()), Err)
}

struct Wanted {
    media: String,
    name: String,
    source: String,
    proxy: Option<String>,
    image: bool,
}

/// One round: how many media were replaced meanwhile (looked at again), and what couldn't be fetched.
async fn prepare_round(app: &Arc<App>, id: &str) -> Result<(usize, Vec<String>), String> {
    let port = app.port();
    let cache = app.store.cache_dir();
    let live = {
        let (app, id) = (Arc::clone(app), id.to_owned());
        tokio::task::spawn_blocking(move || app.store.get(&id))
            .await
            .map_err(|error| error.to_string())?
    }
    .ok_or_else(|| "no such project".to_owned())?;
    let mut wanted = Vec::new();
    let mut errors = Vec::new();
    for media in &live.project.media {
        let Some(cloud) = &media.cloud else {
            continue;
        };
        let image = media.kind == MediaKind::Image;
        let path = Path::new(&media.path);
        if image || crate::drives::drive_of(path).is_some() {
            match crate::drives::present(path).await {
                Ok(true) if image => continue,
                Err(why) => {
                    errors.push(why.to_string());
                    continue;
                }
                _ => {}
            }
        }
        if !image
            && cloud
                .proxy
                .as_deref()
                .is_some_and(|proxy| media.path == playback_path(proxy, port))
        {
            continue;
        }
        wanted.push(Wanted {
            media: media.id.clone(),
            name: media.name.clone(),
            source: cloud.source.clone(),
            proxy: cloud.proxy.clone(),
            image,
        });
    }
    if wanted.is_empty() {
        return Ok((0, errors));
    }
    let enabled = app.cloud.enabled();
    let unknown: Vec<String> = wanted
        .iter()
        .filter(|one| one.proxy.is_none())
        .map(|one| one.source.clone())
        .collect();
    let records = if enabled && !unknown.is_empty() {
        list_records(app, &unknown).await.unwrap_or_else(|why| {
            diag::warn("cloud", &format!("listing proxies: {why}"));
            Vec::new()
        })
    } else {
        Vec::new()
    };
    let mut unready = Vec::new();
    let mut found: Vec<(String, String, String, String)> = Vec::new();
    let mut fetches = Vec::new();
    for one in wanted {
        let key = one
            .proxy
            .clone()
            .or_else(|| ready_proxy(records.iter().find(|record| record.source == one.source)))
            .filter(|key| valid_key(key));
        let Some(key) = key else {
            unready.push(one.name);
            continue;
        };
        if one.image {
            fetches.push((one, key));
        } else if !enabled {
            errors.push(format!(
                "{key} isn't on this machine and Edit isn't signed in (the cloud needs it)"
            ));
        } else {
            found.push((
                one.media,
                key.clone(),
                playback_path(&key, port),
                one.source,
            ));
        }
    }
    let cache_here = cache.as_path();
    for batch in fetches.chunks(PARALLEL) {
        let results = futures_util::future::join_all(batch.iter().map(|(one, key)| async move {
            let local = local_path(cache_here, key);
            if !enabled && !is_file(&local) {
                return Err(format!(
                    "{key} isn't on this machine and Edit isn't signed in (the cloud needs it)"
                ));
            }
            fetch_key(app, key, &local).await?;
            Ok((
                one.media.clone(),
                key.clone(),
                local.to_string_lossy().into_owned(),
                one.source.clone(),
            ))
        }))
        .await;
        for result in results {
            match result {
                Ok(done) => found.push(done),
                Err(why) => errors.push(why),
            }
        }
    }
    if !unready.is_empty() {
        errors.insert(
            0,
            format!(
                "still uploading from another machine: {}",
                unready.join(", ")
            ),
        );
    }
    let mut replaced = 0;
    if !found.is_empty() {
        let changes = found.iter().any(|(media, key, local, source)| {
            live.project.media.iter().any(|one| {
                one.id == *media
                    && one
                        .cloud
                        .as_ref()
                        .is_some_and(|cloud| cloud.source == *source)
                    && (one.path != *local
                        || one.cloud.as_ref().and_then(|cloud| cloud.proxy.as_deref())
                            != Some(key.as_str()))
            })
        });
        let saved = if changes {
            let (worker, id, found_now) = (Arc::clone(app), id.to_owned(), found.clone());
            let cache = cache.clone();
            tokio::task::spawn_blocking(move || {
                worker.store.update(&id, "cloud", move |project| {
                    let mut replaced = 0;
                    for (media_id, key, local, source) in &found_now {
                        let Some(media) = project.media.iter_mut().find(|one| one.id == *media_id)
                        else {
                            continue;
                        };
                        let Some(cloud) = media.cloud.as_mut() else {
                            continue;
                        };
                        if cloud.source != *source {
                            replaced += 1;
                            continue;
                        }
                        cloud.proxy = Some(key.clone());
                        carry_analysis(&cache, &media.path, local);
                        media.path.clone_from(local);
                    }
                    Ok(replaced)
                })
            })
            .await
            .map_err(|error| error.to_string())??
        } else {
            (live.clone(), 0)
        };
        replaced = saved.1;
        for (media_id, ..) in &found {
            if let Some(media) = saved.0.project.media(media_id) {
                app.media.ensure(&media.path, &probe_of(media), false);
            }
        }
    }
    Ok((replaced, errors))
}

// Dec 18: frame renders and media requests skipped missing cloud pictures.
fn missing_still(cache: &Path, media: &Media) -> Option<(String, PathBuf)> {
    let path = Path::new(&media.path);
    if media.kind != MediaKind::Image || !path.starts_with(cache.join("cloud")) || is_file(path) {
        return None;
    }
    let cloud = media.cloud.as_ref()?;
    let key = cloud.proxy.as_ref().unwrap_or(&cloud.original);
    valid_key(key).then(|| (key.clone(), path.to_owned()))
}

async fn fetch_still(app: &Arc<App>, media: &Media) {
    if let Some((key, path)) = missing_still(&app.store.cache_dir(), media) {
        if let Err(why) = fetch_key(app, &key, &path).await {
            diag::warn("cloud", &format!("{}: {why}", media.name));
        }
    }
}

pub async fn restore_still(app: &Arc<App>, media: &Media) {
    let _ = tokio::time::timeout(RESTORE_WAIT, fetch_still(app, media)).await;
}

fn stills_runtime(app: &App) -> Option<tokio::runtime::Handle> {
    tokio::runtime::Handle::try_current()
        .ok()
        .or_else(|| app.effects.runtime())
}

// Dec 18: playback workers encoded evicted stills as missing.
pub(crate) fn restore_stills_blocking(app: &Arc<App>, project: &Project) {
    if let Some(runtime) = stills_runtime(app) {
        runtime.block_on(restore_stills(app, project));
    }
}

/// Puts back the pictures a project shows whose copies here are gone (held at most 20 s).
pub async fn restore_stills(app: &Arc<App>, project: &Project) {
    let fetched =
        futures_util::future::join_all(project.media.iter().map(|media| fetch_still(app, media)));
    let _ = tokio::time::timeout(RESTORE_WAIT, fetched).await;
}

// ---------------------------------------------------------------------------
// The backfill: everything else a cloud project uses, put in the cloud.

/// Cloud projects whose footage isn't to go up (`<home>/cloud/no-footage.json`): old projects moved to the cloud only
/// to be listed and archived, and archived ones.
pub fn no_footage(home: &Path) -> HashSet<String> {
    std::fs::read_to_string(home.join("cloud").join("no-footage.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Vec<String>>(&text).ok())
        .unwrap_or_default()
        .into_iter()
        .collect()
}

pub fn set_no_footage(home: &Path, id: &str, on: bool) {
    let mut ids = no_footage(home);
    if on {
        ids.insert(id.to_owned());
    } else {
        ids.remove(id);
    }
    let mut sorted: Vec<String> = ids.into_iter().collect();
    sorted.sort();
    let written = std::fs::create_dir_all(home.join("cloud")).and_then(|()| {
        write_atomic(
            &home.join("cloud").join("no-footage.json"),
            serde_json::to_string(&sorted)
                .unwrap_or_default()
                .as_bytes(),
        )
    });
    if let Err(error) = written {
        diag::warn("cloud", &format!("noting {id}'s footage: {error}"));
    }
}

/// Starts a backfill of cloud project `id` in the background (one waiting per project is enough): called after every
/// push and wherever Edit makes media itself. Nothing happens for a project only on this machine.
pub fn backfill_soon(app: &Arc<App>, id: &str) {
    if !cloud_project(app, id) || no_footage(app.store.home()).contains(id) {
        return;
    }
    if !state(app).backfill_queued.lock().insert(id.to_owned()) {
        return;
    }
    let (app, id) = (Arc::clone(app), id.to_owned());
    tokio::spawn(async move {
        let _slot = state(&app).backfill_slot.lock().await;
        state(&app).backfill_queued.lock().remove(&id);
        match backfill_now(&app, &id, BackfillMode::Background).await {
            Ok(_) => {}
            Err(Backfill::NotHeld(why)) => {
                diag::info("cloud", &format!("backfill {id} waits: {why}"))
            }
            Err(Backfill::Failed(why)) => diag::warn("cloud", &format!("backfill {id}: {why}")),
        }
    });
}

enum Backfill {
    /// Not this machine's to change now: it goes up when this machine edits it again.
    NotHeld(String),
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BackfillMode {
    Background,
    Manual,
    Peer,
}

impl From<String> for Backfill {
    fn from(why: String) -> Self {
        Self::Failed(why)
    }
}

/// `POST /api/projects/{id}/cloud/backfill`: a backfill now, failed files tried again; answers what it did.
pub async fn backfill(app: &Arc<App>, id: &str) -> Result<Value, String> {
    let here = {
        let (app, id) = (Arc::clone(app), id.to_owned());
        tokio::task::spawn_blocking(move || app.store.get(&id).is_some())
            .await
            .unwrap_or(false)
    };
    if !here {
        return Err("no such project".to_owned());
    }
    if !app.cloud.enabled() {
        return Err("cloud is off here (this build has no cloud token)".to_owned());
    }
    if !cloud_project(app, id) {
        return Err("this project is only on this machine, not in the cloud: POST /api/projects/{id}/cloud/upload puts it there first".to_owned());
    }
    let _slot = state(app).backfill_slot.lock().await;
    backfill_now(app, id, BackfillMode::Manual)
        .await
        .map_err(|error| match error {
            Backfill::NotHeld(why) | Backfill::Failed(why) => why,
        })
}

struct Todo {
    media: String,
    path: String,
    probe: Probe,
    name: String,
    render: Option<String>,
}

/// A teammate who asked through the relay may already hold the edit lock. In that case the same backfill
/// leaves its files in R2 for that teammate, without trying to save the timeline from this computer.
async fn backfill_for_peer(app: &Arc<App>, id: &str) -> Result<(), Backfill> {
    let (home, project) = (app.store.home().to_path_buf(), id.to_owned());
    if tokio::task::spawn_blocking(move || no_footage(&home).contains(&project))
        .await
        .map_err(|error| error.to_string())?
    {
        return Ok(());
    }
    // The active backfill releases its slot when its file uploads finish or it stops.
    let _slot = state(app).backfill_slot.lock().await;
    backfill_now(app, id, BackfillMode::Peer).await.map(|_| ())
}

async fn backfill_now(app: &Arc<App>, id: &str, mode: BackfillMode) -> Result<Value, Backfill> {
    let live = {
        let (app, id) = (Arc::clone(app), id.to_owned());
        tokio::task::spawn_blocking(move || app.store.get(&id))
            .await
            .map_err(|error| error.to_string())?
    }
    .ok_or_else(|| "no such project".to_owned())?;
    let peer_body = if mode == BackfillMode::Peer {
        Some(
            crate::cloud_projects::cloud_body(app, id)
                .await?
                .ok_or_else(|| "no cloud project".to_owned())?,
        )
    } else {
        None
    };
    let retry_failed = mode != BackfillMode::Background;
    let at = now_ms();
    state(app)
        .backfill_failed
        .lock()
        .retain(|_, when| at.saturating_sub(*when) < RETRY_AFTER_MS);
    let mut skipped: Vec<String> = Vec::new();
    let mut todo = Vec::new();
    for media in &live.project.media {
        if media.cloud.is_some() {
            continue;
        }
        match crate::drives::present(Path::new(&media.path)).await {
            Ok(true) => {}
            Ok(false) => continue,
            Err(why) => {
                skipped.push(why.to_string());
                continue;
            }
        }
        if let Some(body) = &peer_body {
            if !body
                .project
                .media(&media.id)
                .is_some_and(|peer| peer.cloud.is_none() && peer.path == media.path)
            {
                continue;
            }
        }
        if !retry_failed && state(app).backfill_failed.lock().contains_key(&media.path) {
            continue;
        }
        todo.push(Todo {
            media: media.id.clone(),
            path: media.path.clone(),
            probe: probe_of(media),
            name: media.name.clone(),
            render: media
                .effect
                .clone()
                .filter(|_| media.kind == MediaKind::Video),
        });
    }
    let missing = stranded(&live.project);
    if !todo.is_empty() && mode != BackfillMode::Peer {
        if retry_failed {
            let (projects, id) = (Arc::clone(&app.cloud_projects), id.to_owned());
            tokio::task::spawn_blocking(move || projects.may_write_blocking(&id, false, false))
                .await
                .map_err(|error| error.to_string())??;
        } else if let Some(why) = app.cloud_projects.background_refusal(id, true) {
            return Err(Backfill::NotHeld(why));
        }
    }
    let mut uploaded = Vec::new();
    let mut failed = Vec::new();
    for one in todo {
        if !app
            .blocks
            .when_idle(|| {
                app.cloud_media
                    .stopping
                    .load(std::sync::atomic::Ordering::Acquire)
            })
            .await
        {
            return Err(Backfill::Failed("the server is stopping".to_owned()));
        }
        let path = PathBuf::from(&one.path);
        let made = match &one.render {
            Some(_) => upload_render(app, id, &path, &one.probe, &one.name).await,
            None => upload_made(app, &path, &one.probe, &one.name).await,
        };
        let made = match made {
            Ok(made) => made,
            Err(why) => {
                state(app)
                    .backfill_failed
                    .lock()
                    .insert(one.path.clone(), at);
                failed.push(
                    json!({ "error": diag::scrub(&why), "media": one.media, "name": one.name }),
                );
                continue;
            }
        };
        // Another computer may already have taken a share snapshot with this exact local path.
        if let (Some(media), Some(copy)) = (live.project.media(&one.media), &made.cloud) {
            match recover::leave_copy(app, id, media, copy).await {
                Ok(()) if mode == BackfillMode::Peer => {
                    uploaded.push(json!({ "media": one.media, "name": one.name }));
                }
                Ok(()) => {}
                Err(why) => {
                    diag::warn(
                        "cloud",
                        &format!("{id}: noting the backfill of {}: {why}", one.name),
                    );
                }
            }
        }
        if mode == BackfillMode::Peer {
            continue;
        }
        let mut saved = None;
        let mut problem = None;
        for tries in 1.. {
            let (worker, id, media_id, path, made_now) = (
                Arc::clone(app),
                id.to_owned(),
                one.media.clone(),
                one.path.clone(),
                made.clone(),
            );
            // As Edit's own work (store.ts `update` with `background`): a person's backfill may take the lock, the one
            // after a push only goes while it's held here; either way the change is marked to go up with the next push.
            let result = tokio::task::spawn_blocking(move || {
                if retry_failed {
                    worker.cloud_projects.may_write_blocking(&id, false, false)?;
                } else if let Some(why) = worker.cloud_projects.background_refusal(&id, true) {
                    return Err(format!("Edit's own work on {id} waits until someone works on it on this computer ({why})"));
                }
                let saved = worker.store.update(&id, "cloud", move |project| {
                    let Some(media) = project
                        .media
                        .iter_mut()
                        .find(|item| item.id == media_id && item.path == path && item.cloud.is_none())
                    else {
                        return Ok(false);
                    };
                    media.path = made_now.path;
                    media.cloud = made_now.cloud;
                    Ok(true)
                })?;
                if saved.1 {
                    worker.cloud_projects.wrote(&id, retry_failed);
                }
                Ok(saved)
            })
            .await
            .map_err(|error| error.to_string())
            .and_then(|result| result);
            match result {
                Ok((_, changed)) => saved = Some(changed),
                Err(why) if tries < 3 && why.contains("retry") => continue,
                Err(why) => problem = Some(why),
            }
            break;
        }
        if let Some(problem) = problem {
            failed.push(json!({ "error": problem, "media": one.media, "name": one.name }));
            break;
        }
        if saved == Some(true) {
            if made.path != one.path {
                app.media
                    .ensure(&made.path, &one.probe, one.render.is_some());
            }
            if let (Some(render), Some(cloud)) = (&one.render, &made.cloud) {
                let cached =
                    crate::effect_cloud::cache_path(&app.store.cache_dir(), &cloud.original);
                // An export may have already read the old path but not linked it yet.
                // The render sweep collects it later once the project uses the cloud copy.
                if is_file(&cached) && made.path != one.path && !app.exports.busy(id) {
                    let _ = std::fs::remove_file(&one.path);
                }
                crate::effect_cloud::in_use(app, id, render, &cloud.original).await;
            }
            uploaded.push(json!({ "media": one.media, "name": one.name }));
        } else {
            skipped.push(format!("{} (changed meanwhile)", one.name));
        }
    }
    if !failed.is_empty() {
        diag::info(
            "cloud",
            &format!(
                "{id}: backfill put {} media in the cloud, {} failed",
                uploaded.len(),
                failed.len()
            ),
        );
    }
    let shared = if mode == BackfillMode::Peer {
        0
    } else {
        share_analysis(app, id).await
    };
    let mut answer = json!({
        "analysis_shared": shared,
        "failed": failed,
        "missing": missing,
        "skipped": skipped,
        "uploaded": uploaded,
    });
    if mode == BackfillMode::Manual && !no_footage(app.store.home()).contains(id) {
        if let Some(map) = answer.as_object_mut() {
            map.insert("originals".to_owned(), check_originals(app, id).await);
        }
    }
    Ok(answer)
}

/// Each original of project `id` with a copy here, asked of R2: `held` (R2 has it at its size), `going_up` (put up
/// from here now), `differs` (another size at its key: kept here, never sent over it) or `unknown` (R2 didn't answer).
async fn check_originals(app: &Arc<App>, id: &str) -> Value {
    let mut held = Vec::new();
    let mut going_up = Vec::new();
    let mut differs = Vec::new();
    let mut unknown = Vec::new();
    let Some(live) = app.store.cached(id).or_else(|| app.store.get(id)) else {
        return json!({ "held": held, "going_up": going_up, "differs": differs, "unknown": unknown });
    };
    let cache = app.store.cache_dir();
    let now_up: HashSet<String> = state(app)
        .uploads_now()
        .into_iter()
        .filter(|one| one.2)
        .map(|one| one.1)
        .collect();
    let mut seen = HashSet::new();
    for media in &live.project.media {
        let Some(cloud) = &media.cloud else {
            continue;
        };
        let key = &cloud.original;
        if !valid_key(key) || now_up.contains(key) || !seen.insert(key.clone()) {
            continue;
        }
        let at_key = local_path(&cache, key);
        let (originals, original) = (cache.clone(), key.clone());
        let path = tokio::task::spawn_blocking(move || {
            if is_file(&at_key) {
                Ok(Some(at_key))
            } else {
                local_original_checked(&originals, &original, false)
            }
        })
        .await;
        let path = match path {
            Ok(Ok(Some(path))) => path,
            Ok(Ok(None)) => continue,
            _ => {
                unknown.push(media.name.clone());
                continue;
            }
        };
        if state(app).uploading_now(&path.to_string_lossy()) {
            continue;
        }
        let size = match crate::drives::metadata(&path).await {
            Ok(meta) if meta.len() > 0 => meta.len(),
            Err(_) => {
                unknown.push(media.name.clone());
                continue;
            }
            Ok(_) => continue,
        };
        match crate::effect_cloud::head(app, key).await {
            Err(error) => {
                unknown.push(media.name.clone());
                diag::warn(
                    "cloud",
                    &format!("{id}: couldn't ask R2 about {key}: {}", error.message()),
                );
            }
            Ok(Some(there)) if there.size == size => held.push(media.name.clone()),
            Ok(Some(_)) => differs.push(media.name.clone()),
            Ok(None) if crate::effect_cloud::is_render(id, key) => {
                crate::effect_cloud::lost(app, key);
                if crate::effect_cloud::may_repair(app, id) {
                    going_up.push(media.name.clone());
                }
            }
            Ok(None) => {
                going_up.push(media.name.clone());
                upload_later(
                    app,
                    Upload {
                        file: path.to_string_lossy().into_owned(),
                        source: cloud.source.clone(),
                        size,
                        duration: media.duration,
                        original_key: key.clone(),
                        upload_original: true,
                        proxy: None,
                        local: None,
                        remove_after: None,
                        name: Some(media.name.clone()),
                    },
                );
            }
        }
    }
    json!({ "held": held, "going_up": going_up, "differs": differs, "unknown": unknown })
}

// ---------------------------------------------------------------------------
// Analysis that costs money to redo, shared beside the media.

/// `edit/analysis/drive/<id>[/<s>-<e>]/` or `edit/analysis/sha256/<hex>/`.
pub fn analysis_prefix(source: &str) -> Option<String> {
    let proxy = proxy_key(source)?;
    let inner = proxy.strip_prefix("edit/proxies/")?.strip_suffix(".mp4")?;
    Some(format!("edit/analysis/{inner}/"))
}

/// Whether `name` (relative to a media's cache folder) is shared analysis.
pub fn is_analysis(name: &str) -> bool {
    if ANALYSIS.contains(&name) {
        return true;
    }
    let Some(file) = name.strip_prefix("watch/") else {
        return false;
    };
    file.ends_with(".json")
        && !file.starts_with('.')
        && file
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// The name a transcript is shared under: kept-only when it heard only its kept stretches.
fn kept_or_whole(path: &Path) -> &'static str {
    let heard = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .is_some_and(|value| value.get("heard").is_some_and(Value::is_array));
    if heard {
        KEPT
    } else {
        WHOLE
    }
}

/// The shared analysis in a media's cache folder: (name, file).
fn analysis_files(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut files: Vec<(String, PathBuf)> = ANALYSIS
        .iter()
        .map(|name| (*name, dir.join(name)))
        .filter(|(_, path)| is_file(path))
        .map(|(name, path)| {
            let shared = if name == WHOLE {
                kept_or_whole(&path)
            } else {
                name
            };
            (shared.to_owned(), path)
        })
        .collect();
    let mut watched: Vec<String> = std::fs::read_dir(dir.join("watch"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| format!("watch/{}", entry.file_name().to_string_lossy()))
        .collect();
    watched.sort();
    for name in watched {
        let path = dir.join(&name);
        if is_analysis(&name) && is_file(&path) {
            files.push((name, path));
        }
    }
    files
}

fn stamp(path: &Path) -> String {
    std::fs::metadata(path).map_or_else(
        |_| "0-0".to_owned(),
        |meta| format!("{}-{}", meta.len(), mtime_ms(&meta).floor() as u64),
    )
}

/// The paid analysis in a media's cache folder and whether R2 holds each as it is here.
pub fn analysis_held(dir: &Path) -> (usize, bool) {
    let files = analysis_files(dir);
    let shared = read_shared(dir);
    let held = files
        .iter()
        .all(|(name, path)| shared.get(name).and_then(Value::as_str) == Some(stamp(path).as_str()));
    (files.len(), held)
}

fn read_shared(dir: &Path) -> Map<String, Value> {
    std::fs::read_to_string(dir.join(SHARED))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_shared(dir: &Path, shared: &Map<String, Value>) {
    if let Ok(text) = serde_json::to_vec(shared) {
        let _ = std::fs::write(dir.join(SHARED), text);
    }
}

/// The media keys named in a keys file (`{"keys": [...]}`).
fn keys_in(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.get("keys").and_then(Value::as_array).cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|key| key.as_str().map(str::to_owned))
        .collect()
}

pub fn watch_keys(dir: &Path) -> Vec<String> {
    keys_in(&dir.join(WATCH_KEYS))
}

/// Adds `keys` to a cache folder's `watch/keys.json` (written only when it changes).
fn add_watch_keys(dir: &Path, keys: &[String]) {
    let had = watch_keys(dir);
    let mut all = had.clone();
    for key in keys {
        if !all.contains(key) {
            all.push(key.clone());
        }
    }
    if all.len() == had.len() {
        return;
    }
    let written = std::fs::create_dir_all(dir.join("watch")).and_then(|()| {
        std::fs::write(
            dir.join(WATCH_KEYS),
            serde_json::to_vec(&json!({ "keys": all })).unwrap_or_default(),
        )
    });
    if let Err(error) = written {
        diag::warn(
            "cloud",
            &format!("noting the watcher's keys in {}: {error}", dir.display()),
        );
    }
}

fn media_key(path: &str) -> String {
    edit_engine::media::media_key(Path::new(path))
}

/// Carries the analysis made for the file at `from` to the cache folder of `to` (the proxy it's now edited from),
/// unless `to` has its own already; `from`'s media key noted beside the watcher's answers. Nothing is removed.
pub fn carry_analysis(cache: &Path, from: &str, to: &str) -> usize {
    if from == to {
        return 0;
    }
    let from_key = media_key(from);
    let from_dir = cache.join(&from_key);
    let to_dir = cache.join(media_key(to));
    if from_dir == to_dir {
        return 0;
    }
    let mut carried = 0;
    let mut watched = false;
    for (name, path) in analysis_files(&from_dir) {
        if name == WATCH_KEYS {
            continue;
        }
        let dest = to_dir.join(&name);
        if name.starts_with("watch/") {
            watched = true;
        }
        if dest.exists() {
            continue;
        }
        let copied = dest
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::copy(&path, &dest).map(|_| ()));
        match copied {
            Ok(()) => carried += 1,
            Err(error) => diag::warn(
                "cloud",
                &format!("carrying {name} to {to}'s cache: {error}"),
            ),
        }
    }
    if watched {
        let mut keys = vec![from_key];
        keys.extend(watch_keys(&from_dir));
        add_watch_keys(&to_dir, &keys);
    }
    if carried > 0 {
        diag::info(
            "cloud",
            &format!("{to}: carried {carried} analysis files over from {from}"),
        );
    }
    carried
}

/// `id`'s cloud footage and sounds: (source, cache folder, media key).
fn analysis_dirs(app: &App, project: &Project) -> Vec<(String, PathBuf, String)> {
    let cache = app.store.cache_dir();
    project
        .media
        .iter()
        .filter(|media| matches!(media.kind, MediaKind::Video | MediaKind::Audio))
        .filter_map(|media| {
            let cloud = media.cloud.as_ref()?;
            let key = media_key(&media.path);
            Some((cloud.source.clone(), cache.join(&key), key))
        })
        .collect()
}

/// Uploads the analysis of `id`'s cloud media made here since it last went up; how many files went.
pub async fn share_analysis(app: &Arc<App>, id: &str) -> usize {
    let Some(live) = app.store.cached(id) else {
        return 0;
    };
    let mut sent = 0;
    for (source, dir, key) in analysis_dirs(app, &live.project) {
        let Some(prefix) = analysis_prefix(&source) else {
            continue;
        };
        let mut shared = read_shared(&dir);
        let mut changed = false;
        let mut files = analysis_files(&dir);
        let asked_here = files
            .iter()
            .any(|(name, _)| name.starts_with("watch/") && name != WATCH_KEYS);
        if asked_here && !watch_keys(&dir).contains(&key) {
            add_watch_keys(&dir, std::slice::from_ref(&key));
            if !files.iter().any(|(name, _)| name == WATCH_KEYS) {
                files.push((WATCH_KEYS.to_owned(), dir.join(WATCH_KEYS)));
            }
        }
        for (name, path) in files {
            let now = stamp(&path);
            if shared.get(&name).and_then(Value::as_str) == Some(now.as_str()) {
                continue;
            }
            match app
                .cloud
                .upload_file(&path, &format!("{prefix}{name}"), None, None)
                .await
            {
                Ok(()) => {
                    shared.insert(name, Value::String(now));
                    changed = true;
                    sent += 1;
                }
                Err(error) => diag::warn(
                    "cloud",
                    &format!(
                        "sharing {name} of {source}: {}",
                        diag::scrub(error.message())
                    ),
                ),
            }
        }
        if changed {
            write_shared(&dir, &shared);
        }
    }
    sent
}

/// Fetches the analysis other machines shared for `id`'s cloud media (what's here is kept), each source looked up at
/// most every ten minutes.
async fn fetch_analysis(app: &Arc<App>, id: &str) {
    if !app.cloud.enabled() {
        return;
    }
    let Some(live) = app.store.cached(id) else {
        return;
    };
    let at = now_ms();
    let dirs: Vec<(String, PathBuf, String)> = {
        let mut checked = state(app).analysis_checked.lock();
        analysis_dirs(app, &live.project)
            .into_iter()
            .filter(|(source, ..)| {
                let due = checked
                    .get(source)
                    .is_none_or(|last| at.saturating_sub(*last) >= RETRY_AFTER_MS);
                if due {
                    checked.insert(source.clone(), at);
                }
                due
            })
            .collect()
    };
    if dirs.is_empty() {
        return;
    }
    let never = AtomicBool::new(false);
    app.blocks
        .wait_for_viewer_rest(&never, Some(ANALYSIS_REST_MAX))
        .await;
    let mut fetched = 0;
    for batch in dirs.chunks(PARALLEL) {
        let counts = futures_util::future::join_all(
            batch
                .iter()
                .map(|(source, dir, _)| fetch_analysis_of(app, source, dir)),
        )
        .await;
        fetched += counts.into_iter().sum::<usize>();
    }
    if fetched > 0 {
        diag::info(
            "cloud",
            &format!("{id}: {fetched} analysis files from the cloud"),
        );
    }
}

async fn fetch_analysis_of(app: &App, source: &str, dir: &Path) -> usize {
    let Some(prefix) = analysis_prefix(source) else {
        return 0;
    };
    let objects = match app.cloud.list(&prefix).await {
        Ok(objects) => objects,
        Err(error) => {
            diag::warn(
                "cloud",
                &format!("listing {source}'s analysis: {}", error.message()),
            );
            return 0;
        }
    };
    let shared = Mutex::new(read_shared(dir));
    let one = |key: String| {
        let shared = &shared;
        let prefix = &prefix;
        async move {
            let name = key.strip_prefix(prefix.as_str())?.to_owned();
            if name == WHOLE || name == KEPT || !is_analysis(&name) {
                return None;
            }
            let local = dir.join(&name);
            let merge = name == WATCH_KEYS && local.exists();
            if local.exists() && !merge {
                return None;
            }
            if let Some(parent) = local.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let target = if merge {
                dir.join(format!(
                    "watch/.keys-{}-{}.json",
                    std::process::id(),
                    next_file_id()
                ))
            } else {
                local.clone()
            };
            let result = app.cloud.download(&key, &target, None).await;
            let done = match result {
                Ok(()) => {
                    if merge {
                        add_watch_keys(dir, &keys_in(&target));
                    } else {
                        shared.lock().insert(name, Value::String(stamp(&local)));
                    }
                    Some(())
                }
                Err(error) => {
                    diag::warn(
                        "cloud",
                        &format!("fetching {key}: {}", diag::scrub(error.message())),
                    );
                    None
                }
            };
            if merge {
                let _ = std::fs::remove_file(&target);
            }
            done
        }
    };
    let keys: Vec<String> = objects.iter().map(|object| object.key.clone()).collect();
    let mut fetched = 0;
    for batch in keys.chunks(ANALYSIS_AT_ONCE) {
        fetched += futures_util::future::join_all(batch.iter().cloned().map(one))
            .await
            .into_iter()
            .flatten()
            .count();
    }
    let words = dir.join(WHOLE);
    let offered = |name: &str| keys.iter().any(|key| *key == format!("{prefix}{name}"));
    if !words.exists() && (offered(WHOLE) || offered(KEPT)) {
        if let Some((best, name)) = shared_words(app, &prefix, dir).await {
            let written =
                std::fs::create_dir_all(dir).and_then(|()| write_atomic(&words, best.as_bytes()));
            if written.is_ok() {
                shared
                    .lock()
                    .insert(name.to_owned(), Value::String(stamp(&words)));
                fetched += 1;
            }
        }
    }
    if fetched > 0 {
        write_shared(dir, &shared.lock());
    }
    fetched
}

/// The best shared transcript under `prefix` (shared_words.ts `read`): the whole one when Scribe heard it all, else
/// whichever heard more; its text and the name it's shared under.
pub(crate) async fn shared_words(
    app: &App,
    prefix: &str,
    scratch: &Path,
) -> Option<(String, &'static str)> {
    async fn one(app: &App, key: String, scratch: &Path) -> Option<(String, Value)> {
        if !app.cloud.has(&key).await.ok()? {
            return None;
        }
        std::fs::create_dir_all(scratch).ok()?;
        let copy = scratch.join(format!(
            ".shared-{}-{}.json",
            std::process::id(),
            next_file_id()
        ));
        let fetched = app.cloud.download(&key, &copy, None).await;
        let text = fetched
            .ok()
            .and_then(|()| std::fs::read_to_string(&copy).ok());
        let _ = std::fs::remove_file(&copy);
        let _ = std::fs::remove_file(crate::cloud::partial_path(&copy));
        let text = text?;
        let value: Value = serde_json::from_str(&text).ok()?;
        (value.get("model").is_some_and(Value::is_string)
            && value.get("words").is_some_and(Value::is_array))
        .then_some((text, value))
    }
    let heard = |value: &Value| -> f64 {
        value
            .get("heard")
            .and_then(Value::as_array)
            .map_or(f64::INFINITY, |stretches| {
                stretches
                    .iter()
                    .filter_map(|pair| Some(pair.get(1)?.as_f64()? - pair.get(0)?.as_f64()?))
                    .sum()
            })
    };
    let whole = one(app, format!("{prefix}{WHOLE}"), scratch).await;
    if let Some((text, value)) = &whole {
        let scribe = value
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|model| model.starts_with("scribe"));
        if value.get("heard").is_none() && scribe {
            return Some((text.clone(), WHOLE));
        }
    }
    let kept = one(app, format!("{prefix}{KEPT}"), scratch).await;
    let name_of = |value: &Value| {
        if value.get("heard").is_some_and(Value::is_array) {
            KEPT
        } else {
            WHOLE
        }
    };
    match (whole, kept) {
        (None, None) => None,
        (Some((text, value)), None) | (None, Some((text, value))) => {
            let name = name_of(&value);
            Some((text, name))
        }
        (Some(whole), Some(kept)) => {
            let best = if heard(&kept.1) >= heard(&whole.1) {
                kept
            } else {
                whole
            };
            let name = name_of(&best.1);
            Some((best.0, name))
        }
    }
}

// ---------------------------------------------------------------------------
// Archived projects, and footage fetched again.

fn kept_on_archive(name: &str) -> bool {
    ANALYSIS.contains(&name) || name == WATCH_KEYS || KEPT_ON_ARCHIVE.contains(&name)
}

/// Frees an archived project's footage and previews here (blocking): what no project still in use has, under Edit's
/// own folders; its paid analysis kept. Bytes freed.
pub fn archive_here(app: &App, id: &str, archived: &HashSet<String>) -> u64 {
    let Some(live) = app.store.get(id) else {
        return 0;
    };
    let home = app.store.home().to_path_buf();
    let ours: Vec<String> = [
        app.store.cache_dir(),
        home.join("media"),
        home.join("uploads"),
    ]
    .iter()
    .map(|dir| format!("{}/", dir.display()))
    .collect();
    let mut elsewhere = HashSet::new();
    for summary in app.store.list() {
        if summary.id == id || archived.contains(&summary.id) {
            continue;
        }
        if let Some(other) = app.store.get(&summary.id) {
            elsewhere.extend(other.project.media.iter().map(|media| media.path.clone()));
        }
    }
    let mut freed = 0;
    let mut remove = |path: &Path| {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return;
        };
        let removed = if meta.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        };
        if removed.is_ok() && !meta.is_dir() {
            freed += meta.len();
        }
    };
    for media in &live.project.media {
        if media.kind == MediaKind::Image
            || elsewhere.contains(&media.path)
            || !ours.iter().any(|dir| media.path.starts_with(dir.as_str()))
        {
            continue;
        }
        let dir = app.media.media_dir(&media.path);
        remove(Path::new(&media.path));
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for name in names {
            if !kept_on_archive(&name) {
                remove(&dir.join(name));
            }
        }
    }
    set_no_footage(&home, id, true);
    diag::info(
        "cloud",
        &format!("{id}: archived here, {} MB freed", freed / 1_000_000),
    );
    freed
}

/// Brings an archived project's footage back here: what the cloud still has needs nothing (it streams); what it lost
/// is fetched again from where it came from (refetch.rs, failing the restore while it can't, so its mark stays and the
/// next look tries again); a disk's file the cloud lost that isn't on this machine can't come back (named, returned).
pub async fn restore_here(app: &Arc<App>, id: &str) -> Result<Vec<String>, String> {
    let live = {
        let (app, id) = (Arc::clone(app), id.to_owned());
        tokio::task::spawn_blocking(move || app.store.get(&id))
            .await
            .map_err(|error| error.to_string())?
    }
    .ok_or_else(|| "no such project".to_owned())?;
    let mut away = Vec::new();
    for media in live
        .project
        .media
        .iter()
        .filter(|media| media.cloud.is_some())
    {
        if !crate::drives::present(Path::new(&media.path))
            .await
            .map_err(|why| why.to_string())?
        {
            away.push(media);
        }
    }
    let sources: Vec<String> = away
        .iter()
        .filter_map(|media| media.cloud.as_ref().map(|cloud| cloud.source.clone()))
        .collect();
    let records = if sources.is_empty() {
        Vec::new()
    } else {
        list_records(app, &sources).await?
    };
    let mut lost = Vec::new();
    let mut failed = Vec::new();
    let mut claimed = false;
    for media in away {
        let Some(cloud) = &media.cloud else {
            continue;
        };
        if ready_proxy(records.iter().find(|record| record.source == cloud.source)).is_some() {
            continue;
        }
        // Only the Mac that may write the project fetches its footage back (each Mac archived hears the restore):
        // the others wait for it, so nothing is fetched twice and no copy goes up that no media points at.
        if !claimed && cloud_project(app, id) {
            let (worker, owned) = (Arc::clone(app), id.to_owned());
            tokio::task::spawn_blocking(move || {
                worker
                    .cloud_projects
                    .may_write_blocking(&owned, false, false)
            })
            .await
            .map_err(|error| error.to_string())?
            .map_err(|why| format!("another Mac brings its footage back ({why})"))?;
            claimed = true;
        }
        match crate::refetch::bring(app, id, media, None, "", true).await {
            Ok(_) => {}
            Err(why) if crate::refetch::fetchable(media) => {
                failed.push(format!("{}: {why}", media.name));
            }
            Err(_) => lost.push(media.name.clone()),
        }
    }
    if !failed.is_empty() {
        return Err(format!(
            "some footage didn't come back: {}",
            failed.join("; ")
        ));
    }
    set_no_footage(app.store.home(), id, false);
    Ok(lost)
}

/// A project's footage by the source it came from (an excerpt's whole recording): what a footage sweep cleared.
pub fn footage_by_source(project: &Project) -> BTreeMap<String, Vec<Media>> {
    let mut out: BTreeMap<String, Vec<Media>> = BTreeMap::new();
    for media in &project.media {
        let Some(cloud) = &media.cloud else {
            continue;
        };
        if !crate::refetch::footage(media) {
            continue;
        }
        let base = cloud
            .source
            .split('#')
            .next()
            .unwrap_or_default()
            .to_owned();
        out.entry(base).or_default().push(media.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
    use super::*;

    #[test]
    fn a_drive_away_holds_up_an_export_only_for_footage_the_edit_uses() {
        let home = tempfile::tempdir().unwrap();
        let mut config = crate::Config::new(home.path());
        config.port = 0;
        let app = App::open(&config).unwrap();
        let away = PathBuf::from("/Volumes/edit-test-export-away/spare.mp4");
        let here = home.path().join("spare.mp4");
        std::fs::write(&here, "footage").unwrap();
        let cache = app.store.cache_dir();
        let known = BTreeMap::from([(
            "edit/originals/spare.mp4".to_owned(),
            LocalOriginal {
                path: away.to_string_lossy().into_owned(),
                size: 7,
                mtime_ms: 1.0,
                used_ms: None,
            },
        )]);
        write_local_originals(&cache, &known.into_iter().collect()).unwrap();
        let mut project = Project::new("away".into(), "Away".into(), Default::default());
        project.media.push(
            serde_json::from_value(json!({
                "id":"spare","name":"spare.mp4","kind":"video","duration":1,
                "path":playback_path("edit/proxies/spare.mp4", 0),
                "cloud":{"source":"spare","original":"edit/originals/spare.mp4",
                         "proxy":"edit/proxies/spare.mp4","size":7}
            }))
            .unwrap(),
        );
        // The drive stops answering while the file is looked at.
        let _pause = crate::drives::pause_stat(away, here);
        assert!(for_export_checked(&app, &project).is_ok());
        project.clips.push(
            serde_json::from_value(json!({
                "id":"c1","track":"v1","start":0,"duration":30,"type":"video","media":"spare"
            }))
            .unwrap(),
        );
        assert!(for_export_checked(&app, &project)
            .unwrap_err()
            .contains("drive isn't answering"));
    }

    #[test]
    fn open_footage_follows_project_heartbeats_only() {
        let mut queue = PreviewQueue::default();
        queue
            .opened
            .insert("project".into(), (0, HashSet::from(["a".into()])));
        assert!(queue.open("a", 599_999));
        assert!(!queue.open("b", 599_999));
        assert!(!queue.open("a", 600_000));
        queue.heartbeat("project", 660_000);
        assert!(queue.open("a", 660_000));
        assert!(!queue.open("a", 90_000_000));
        assert!(queue.opened.is_empty());
    }

    #[test]
    fn preview_queue_promotes_jumps_reserves_disk_and_limits_extra_slots() {
        let mut queue = PreviewQueue::default();
        queue.prioritize("abcdefgh".chars().map(|c| c.to_string()).collect(), 0);
        queue.prioritize(vec!["c".into(), "a".into()], 0);
        for expected in ["c", "a", "b", "d"] {
            assert_eq!(queue.claim(None, |_| false), Some((expected.to_owned(), 0)));
        }
        assert_eq!(queue.claim(None, |_| false), None);
        assert_eq!(queue.claim(Some("g"), |_| false), Some(("g".into(), 0)));
        assert_eq!(queue.claim(None, |k| k == "h"), Some(("h".into(), 0)));
        assert_eq!(queue.claim(Some("e"), |_| true), None);
        assert!(queue.reserve("c", 75, 100));
        assert!(!queue.reserve("a", 30, 100));
        assert!(queue.reserve("c", 65, 100));
        assert!(queue.reserve("a", 30, 100));
        assert_eq!(queue.claims(None), 95);
        assert_eq!(queue.claims(Some("a")), 65);
        assert_eq!(play_rank(90., 100., 98., &[], None, false), 0);
        assert_eq!(play_rank(0., 10., 98., &[], None, false), 1);
        assert_eq!(play_rank(55., 60., 98., &[54.], None, false), 2);
        assert_eq!(play_rank(55., 60., 0., &[], Some(30.), true), 2);
    }

    #[test]
    fn a_reconnected_preview_skips_only_transient_waits_once() {
        let mut q = PreviewQueue::default();
        q.states.insert(
            "connection".into(),
            PreviewState::Retry { at: 4000, tries: 3 },
        );
        q.states.insert("disk".into(), PreviewState::Short(5000));
        q.states.insert("gone".into(), PreviewState::Stopped(5000));
        q.retry_on_reconnect();
        q.retry_on_reconnect();
        assert_eq!(q.claim(None, |_| false), Some(("connection".into(), 3)));
        q.retry_on_reconnect();
        assert!(q.waiting.is_empty());
    }

    #[test]
    fn preview_retries_distinguish_missing_objects_and_outages() {
        assert_eq!(preview_retry("R2 answered 404 to a block read", 0), None);
        assert_eq!(preview_retry("R2 answered 429 to a block read", 0), Some(2));
        assert_eq!(preview_retry("R2 answered 503 to a block read", 1), Some(5));
        assert_eq!(preview_retry("connection reset", 5), Some(60));
    }

    #[test]
    fn a_proxy_made_again_goes_beside_the_old_and_reads_as_its_source() {
        let hex = "a".repeat(64);
        let old = format!("edit/proxies/sha256/{hex}.mp4");
        let again = proxy_again(&old, "0123456789ab");
        assert_eq!(
            again,
            format!("edit/proxies/sha256/{hex}.again-0123456789ab.mp4")
        );
        assert!(is_proxy_again(&old, &again));
        // Made again twice: beside the first old key, never growing.
        let twice = proxy_again(&again, "ba9876543210");
        assert_eq!(
            twice,
            format!("edit/proxies/sha256/{hex}.again-ba9876543210.mp4")
        );
        assert!(is_proxy_again(&again, &twice) && is_proxy_again(&old, &twice));
        assert!(!is_proxy_again(&old, &old));
        assert!(!is_proxy_again(
            &old,
            &format!("edit/proxies/sha256/{hex}.mp4.bak")
        ));
        assert!(valid_key(&again));
        // The cache's cleaner reads its owner as the old key's.
        assert_eq!(
            crate::cache_cleanup::owner_token(&again),
            crate::cache_cleanup::owner_token(&old)
        );
        let drive = proxy_again("edit/proxies/drive/1AbC_dEf/1000-2000.mp4", "ff");
        assert_eq!(drive, "edit/proxies/drive/1AbC_dEf/1000-2000.again-ff.mp4");
        assert_eq!(
            hash_folder_of_key(&format!("edit/originals/sha256/{hex}/a.mp4")),
            Some(hex)
        );
        assert_eq!(hash_folder_of_key("edit/originals/drive/x/a.mp4"), None);
    }

    #[tokio::test]
    async fn an_upload_touches_its_row_while_it_runs_and_not_after() {
        let touched = Arc::new(AtomicU64::new(0));
        let counted = Arc::clone(&touched);
        let every = Duration::from_millis(50);
        touching(
            every,
            tokio::time::sleep(every * 3 + every / 2),
            move || {
                counted.fetch_add(1, Ordering::SeqCst);
            },
        )
        .await;
        let while_running = touched.load(Ordering::SeqCst);
        assert!((2..=3).contains(&while_running), "{while_running}");
        tokio::time::sleep(every * 4).await;
        assert_eq!(touched.load(Ordering::SeqCst), while_running);
    }

    #[test]
    fn keys() {
        assert_eq!(
            proxy_key("drive:abc_D-1").as_deref(),
            Some("edit/proxies/drive/abc_D-1.mp4")
        );
        assert_eq!(
            proxy_key("drive:abc#1000-2000").as_deref(),
            Some("edit/proxies/drive/abc/1000-2000.mp4")
        );
        assert_eq!(proxy_key("youtube:short"), None);
        assert_eq!(
            proxy_key("youtube:dQw4w9WgXcQ").as_deref(),
            Some("edit/proxies/youtube/dQw4w9WgXcQ.mp4")
        );
        let hex = "a".repeat(64);
        assert_eq!(
            proxy_key(&format!("sha256:{hex}")),
            Some(format!("edit/proxies/sha256/{hex}.mp4"))
        );
        assert_eq!(
            analysis_prefix(&format!("sha256:{hex}")),
            Some(format!("edit/analysis/sha256/{hex}/"))
        );
        assert_eq!(proxy_key("file:/x"), None);
        assert_eq!(segment("a/b\\c:d.mp4"), "a_b_c_d.mp4");
        assert_eq!(segment("  .hidden.mov "), "hidden.mov");
        let long = format!("{}.mp4", "x".repeat(200));
        assert_eq!(segment(&long), format!("{}.mp4", "x".repeat(110)));
        assert_eq!(extension_of("A.MOV"), "mov");
        assert_eq!(extension_of("noext"), "mp4");
        assert_eq!(extension_of("edit/path/.mov"), "mp4");
        assert_eq!(
            playback_path("edit/proxies/sha256/x y.mp4", 7700),
            "http://127.0.0.1:7700/api/cloud/preview?key=edit%2Fproxies%2Fsha256%2Fx%20y.mp4"
        );
        assert!(previewable("edit/proxies/drive/a.mp4"));
        assert!(previewable("edit/exports/p1-1/effect-zoom.mp4"));
        assert!(!previewable("edit/exports/p1-1/final.mp4"));
        assert!(!previewable("edit/exports/playback/effect-a.mp4"));
        assert!(!previewable("edit/reviews/p1/1.mp4"));
        assert!(is_analysis("watch/abc.json"));
        assert!(!is_analysis("watch/.x.json"));
        assert!(is_analysis("faces-v1.json"));
        assert_eq!(read_range("bytes=5-"), Some((5, None)));
        assert_eq!(read_range("bytes=5-9"), Some((5, Some(9))));
        assert_eq!(read_range("bytes=-9"), None);
    }

    #[test]
    fn records_read_as_serde_reads_them() {
        let record: Record = serde_json::from_value(json!({
            "source": "sha256:x", "originalKey": "edit/originals/sha256/x/a.mp4", "originalReady": true,
            "proxyKey": null, "size": 12
        }))
        .unwrap();
        assert_eq!(record.bytes(), 12);
        assert_eq!(ready_proxy(Some(&record)), None);
        assert_eq!(
            ready_original(Some(&record)).as_deref(),
            Some("edit/originals/sha256/x/a.mp4")
        );
        let refused = serde_json::from_value::<Record>(json!({ "size": null })).unwrap_err();
        assert!(refused
            .to_string()
            .contains("invalid type: null, expected f64"));
    }

    #[test]
    fn local_originals_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let file = dir.path().join("a.mp4");
        std::fs::write(&file, b"footage").unwrap();
        remember_local_original(&cache, "edit/originals/sha256/x/a.mp4", &file);
        assert_eq!(
            local_original(&cache, "edit/originals/sha256/x/a.mp4", true).as_deref(),
            Some(file.as_path())
        );
        std::fs::write(&file, b"changed footage").unwrap();
        assert_eq!(
            local_original(&cache, "edit/originals/sha256/x/a.mp4", false),
            None
        );
        let text = std::fs::read_to_string(cache.join("cloud/local-originals.json")).unwrap();
        assert!(text.starts_with("{\n \"edit/originals"));
    }
}
