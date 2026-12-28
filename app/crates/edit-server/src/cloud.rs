//! Edit's cloud: R2 (storage) and Convex (records), both through the relay,
//! which holds the keys (cloud.ts). R2 calls get presigned URLs from the
//! relay (`/v1/cloud/r2/*`) and move the bytes straight to R2; Convex calls
//! go through `/v1/cloud/convex`.
//!
//! - Keys are Edit's (`edit/…`; script mode's under `SCRIPT_KEYS` for uploads), no
//!   empty, `.` or `..` segments, no control characters or backslashes.
//! - Uploads: one PUT when it fits in a part, else a multipart upload of
//!   16 MiB parts, eight at once, each part tried four times (2, 4, 8 s
//!   apart) after a temporary failure. A file of 32 MiB or more is
//!   resumable: its finished parts are kept in a journal in
//!   `<home>/uploads/<sha256(key)[..32]>.json` (the same file Bun's server
//!   keeps), so after a restart only the rest go up. Journals older than R2
//!   keeps an upload (7 days) are let go at start.
//! - Downloads go through `dest.partial` (`dest.partial.etag` says which
//!   version it holds): 4 MiB pieces, eight at once over all of them (two
//!   while somebody watches a play), as one connection gets a fraction of a
//!   far line. They're written in order, so what's there is always the
//!   file's start and a later call carries on from its end; each piece is
//!   tried four times, from where it got to.
//! - A transfer that moves under 1 KB/s for a minute is given up on.
//! - A Convex query is tried three times (30 s each); a mutation or an action
//!   once (120 s), as its answer may have been lost after it landed.
//!
//! Every file is read and written off the async workers. A presigned URL is
//! a secret: no error or log line ever carries one.

use crate::fields::{Fields as _, WriteFields as _};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use futures_util::StreamExt;
use parking_lot::{Mutex, RwLock};
use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::files::now_ms;
use crate::relay::Relay;
use crate::service::{self, Kind, ServiceError};
use crate::{diag, ResultMessage};

/// Where script mode's files sit in the team's R2 bucket. The prefix is the one they were first stored under; the
/// review site and Repack read the same keys, so it stays until they move with it (TODO.md).
pub const SCRIPT_KEYS: &str = "writer/";

const MIB: u64 = 1024 * 1024;
/// A file's parts, and how many go at once.
pub const FILE_PART: u64 = 16 * MIB;
pub const FILE_PARALLEL: usize = 8;
/// S3's most parts in one upload.
pub const MAX_PARTS: u64 = 10_000;
/// Tries of one request (a part, a download) after temporary failures.
const RETRY: &[u32] = &[2, 4, 8];
/// Keys the relay deletes at once.
const DELETE_BATCH: usize = 40;
const STALL_BYTES_PER_SECOND: u64 = 1024;
/// A file this big or more uploads resumably.
pub const RESUMABLE_FROM: u64 = 2 * FILE_PART;
/// R2 keeps an upload's parts until it's completed, or for this long.
const JOURNAL_KEPT_MS: u64 = 7 * 86_400_000;
/// How much of a request's body is handed over at a time.
const PUT_CHUNK: usize = 256 * 1024;
/// A download's piece, held in memory until those before it are written.
const PIECE: u64 = 4 * MIB;
const PIECES_AT_ONCE: usize = 8;
/// How many pieces' worth one takes while somebody watches a play, which reads the same line.
const PIECE_BESIDE_PLAY: u32 = 4;
/// A signed link is used this long, of the hour it lasts.
const SIGNED_MS: u64 = 50 * 60 * 1000;
const NOT_THERE: &str = " isn't in the cloud";
const RELAY: &str = "Edit's relay";

pub(crate) fn import_master_key(key: &str) -> bool {
    key.strip_prefix("edit/originals/sha256/")
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(hash, name)| {
            hash.len() == 64
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && !name.contains('/')
                && name.ends_with(".master.mp4")
        })
}

/// `progress(sent, total)` as bytes go.
pub type Report = Arc<dyn Fn(u64, u64) + Send + Sync>;

/// How long things take (tests make them short or small).
#[derive(Clone, Debug)]
pub struct Timing {
    pub file_part: u64,
    pub resumable_from: u64,
    /// The unit of the waits between tries (2, 4, 8 of them).
    pub retry_unit: Duration,
    /// A transfer is given up on after this long below 1 KB/s.
    pub stall: Duration,
    /// How long one Convex query waits, and the first wait before it's asked again.
    pub query: Duration,
    pub query_retry: Duration,
    /// How long a mutation or an action waits.
    pub other: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            file_part: FILE_PART,
            resumable_from: RESUMABLE_FROM,
            retry_unit: Duration::from_secs(1),
            stall: Duration::from_secs(60),
            query: Duration::from_secs(30),
            query_retry: Duration::from_millis(500),
            other: Duration::from_secs(120),
        }
    }
}

/// Why a cloud call failed: the service's failure, or this side's (a key Edit may not use, a file that couldn't be
/// read or written, a cancel, an object that isn't there).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloudError {
    Service(ServiceError),
    Local(String),
}

impl CloudError {
    pub fn message(&self) -> &str {
        match self {
            Self::Service(error) => error.message(),
            Self::Local(message) => message,
        }
    }

    pub fn kind(&self) -> Kind {
        match self {
            Self::Service(error) => error.kind(),
            Self::Local(_) => Kind::Permanent,
        }
    }

    pub fn temporary(&self) -> bool {
        self.kind() == Kind::Temporary
    }

    /// The object was looked for and isn't there: the same on every try.
    pub fn not_there(&self) -> bool {
        matches!(self, Self::Local(message) if message.ends_with(NOT_THERE))
    }

    fn cancelled(&self) -> bool {
        self.message().contains("was cancelled")
    }

    fn mismatch(message: impl Into<String>) -> Self {
        Self::Service(ServiceError::Mismatch {
            message: message.into(),
        })
    }

    fn lacking(message: &str) -> Self {
        Self::Service(ServiceError::invalid(RELAY, message))
    }
}

impl From<ServiceError> for CloudError {
    fn from(error: ServiceError) -> Self {
        Self::Service(error)
    }
}

impl From<CloudError> for String {
    fn from(error: CloudError) -> Self {
        match error {
            CloudError::Local(message) => message,
            CloudError::Service(error) => error.into(),
        }
    }
}

impl std::fmt::Display for CloudError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for CloudError {}

/// A key shown in an error: quoted, its odd characters escaped.
fn debug_str(key: &str) -> String {
    format!("{key:?}")
}

fn bad_char(char: char) -> bool {
    char.is_control() || ('\u{7f}'..='\u{9f}').contains(&char) || char == '\\'
}

/// A key Edit may use: under `edit/`, no empty, `.` or `..` segments, no control characters or backslashes.
pub fn valid_key(key: &str) -> bool {
    key.len() <= 1024
        && key.starts_with("edit/")
        && !key.chars().any(bad_char)
        && key
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

fn check_key(key: &str) -> Result<(), CloudError> {
    if valid_key(key) {
        Ok(())
    } else {
        Err(CloudError::Local(format!(
            "not a cloud key Edit may use: {}",
            debug_str(key)
        )))
    }
}

/// A key an upload may go to: Edit's, or script mode's (`SCRIPT_KEYS`), by the same rule.
fn check_upload_key(key: &str) -> Result<(), CloudError> {
    let script = key
        .strip_prefix(SCRIPT_KEYS)
        .is_some_and(|rest| valid_key(&format!("edit/{rest}")));
    if valid_key(key) || script {
        Ok(())
    } else {
        check_key(key)
    }
}

/// The relay's R2 route for `key`: script mode's keys go through its own routes.
fn r2(key: &str, route: &str) -> String {
    if key.starts_with(SCRIPT_KEYS) {
        format!("scripts/r2/{route}")
    } else {
        format!("r2/{route}")
    }
}

/// What a presigned URL lets its holder do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Get,
    Put,
    Head,
}

impl Verb {
    fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Put => "PUT",
            Self::Head => "HEAD",
        }
    }
}

/// An object's size and identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Head {
    pub size: u64,
    pub etag: Option<String>,
    #[serde(rename = "contentType")]
    pub content_type: Option<String>,
}

/// One listed object.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CloudObject {
    pub key: String,
    pub size: u64,
}

fn as_u64(value: Option<&Value>) -> Option<u64> {
    value.and_then(Value::as_u64)
}

pub fn parse_head(answer: &Map<String, Value>) -> Option<Head> {
    if !answer.is_true("exists") {
        return None;
    }
    Some(Head {
        size: as_u64(answer.get("size")).unwrap_or(0),
        etag: answer.owned_string("etag"),
        content_type: answer.owned_string("contentType"),
    })
}

const CONTENT_TYPES: [(&str, &str); 37] = [
    ("3gp", "video/3gpp"),
    ("aac", "audio/aac"),
    ("aif", "audio/aiff"),
    ("aiff", "audio/aiff"),
    ("avi", "video/x-msvideo"),
    ("bin", "application/octet-stream"),
    ("bmp", "image/bmp"),
    ("caf", "audio/x-caf"),
    ("flac", "audio/flac"),
    ("gif", "image/gif"),
    ("heic", "image/heic"),
    ("html", "text/html"),
    ("jpeg", "image/jpeg"),
    ("jpg", "image/jpeg"),
    ("json", "application/json"),
    ("m2ts", "video/vnd.dlna.mpeg-tts"),
    ("m4a", "audio/m4a"),
    ("m4v", "video/x-m4v"),
    ("mkv", "video/x-matroska"),
    ("mov", "video/quicktime"),
    ("mp3", "audio/mpeg"),
    ("mp4", "video/mp4"),
    ("mpeg", "video/mpeg"),
    ("mpg", "video/mpeg"),
    ("mts", "video/vnd.dlna.mpeg-tts"),
    ("mxf", "application/mxf"),
    ("ogg", "audio/ogg"),
    ("opus", "audio/ogg"),
    ("png", "image/png"),
    ("tif", "image/tiff"),
    ("tiff", "image/tiff"),
    ("ts", "video/vnd.dlna.mpeg-tts"),
    ("txt", "text/plain"),
    ("wav", "audio/wav"),
    ("webm", "video/webm"),
    ("webp", "image/webp"),
    ("wma", "audio/x-ms-wma"),
];

/// The content type R2 keeps for `key`, by its extension.
pub fn content_type(key: &str) -> &'static str {
    let Some(ext) = Path::new(key).extension().and_then(|ext| ext.to_str()) else {
        return "application/octet-stream";
    };
    let ext = ext.to_ascii_lowercase();
    CONTENT_TYPES
        .iter()
        .find(|(known, _)| *known == ext)
        .map_or("application/octet-stream", |(_, kind)| kind)
}

/// The part size for a file of `size`: `base`, or more where it would need more than `MAX_PARTS`.
pub fn part_size(base: u64, size: u64) -> u64 {
    let needed = size.div_ceil(MAX_PARTS).div_ceil(MIB) * MIB;
    base.max(needed)
}

/// The `<Code>: <Message>` of an S3 error body, else its start.
pub fn r2_message(body: &str) -> String {
    let between = |tag: &str| -> Option<&str> {
        let open = format!("<{tag}>");
        let start = body.find(&open)? + open.len();
        let rest = body.get(start..)?;
        let end = rest.find(&format!("</{tag}>"))?;
        rest.get(..end)
    };
    match (between("Code"), between("Message")) {
        (Some(code), Some(message)) => format!("{code}: {message}"),
        _ => body.trim().chars().take(300).collect(),
    }
}

/// An ETag without its weak mark (R2 gzips a small JSON on the way and answers `W/"…"` for the same object).
pub fn strong_etag(etag: &str) -> &str {
    let trimmed = etag.trim();
    trimmed.strip_prefix("W/").unwrap_or(trimmed)
}

/// Where a download is gathered before it's whole.
pub fn partial_path(dest: &Path) -> PathBuf {
    let mut name = dest.as_os_str().to_owned();
    name.push(".partial");
    PathBuf::from(name)
}

fn etag_path(partial: &Path) -> PathBuf {
    let mut name = partial.as_os_str().to_owned();
    name.push(".etag");
    PathBuf::from(name)
}

/// On the export worker, count only bytes the resumable download will keep.
pub(crate) fn remaining_bytes(dest: &Path, object: &Head) -> u64 {
    let part = partial_path(dest);
    let version = std::fs::read_to_string(etag_path(&part)).ok();
    if version.as_deref() != Some(object.etag.as_deref().unwrap_or_default()) {
        return object.size;
    }
    std::fs::metadata(part)
        .ok()
        .filter(|meta| meta.is_file() && meta.len() <= object.size)
        .map_or(object.size, |meta| object.size - meta.len())
}

fn io_message(error: &std::io::Error, path: &Path) -> String {
    format!("{}: {error}", path.display())
}

fn mtime_ms(meta: &std::fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |at| {
            // Bun's `mtimeMs`: ms with the nanoseconds as its fraction.
            #[allow(clippy::cast_precision_loss)]
            let ms = at.as_nanos() as f64 / 1e6;
            ms
        })
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, CloudError> {
    crate::checked_work(work).await.map_err(CloudError::Local)
}

/// An upload under way: which file it is, R2's upload id, and the parts R2 holds (their ETags), as Bun keeps it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Journal {
    pub key: String,
    pub size: u64,
    #[serde(rename = "mtimeMs")]
    pub mtime_ms: f64,
    pub part: u64,
    #[serde(rename = "uploadId")]
    pub upload_id: String,
    pub parts: std::collections::BTreeMap<String, String>,
}

/// A resumable upload under way or stopped on this computer.
#[derive(Clone, Debug, Serialize)]
pub struct JournalShown {
    pub key: String,
    pub size: u64,
    pub up: u64,
    pub parts: usize,
}

fn read_journal(file: &Path) -> Option<Journal> {
    let text = std::fs::read_to_string(file).ok()?;
    serde_json::from_str::<Journal>(&text).ok()
}

fn write_journal(file: &Path, journal: &Journal) -> Result<(), CloudError> {
    let text = serde_json::to_vec(journal).map_err(|error| CloudError::Local(error.to_string()))?;
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|error| CloudError::Local(io_message(&error, dir)))?;
    }
    crate::files::write_atomic(file, &text)
        .map_err(|error| CloudError::Local(io_message(&error, file)))
}

/// Progress over parts in flight: never goes backwards (a retried part's bytes count again only once they pass
/// what was already reported).
struct Progress {
    behind: bool,
    total: u64,
    sent: AtomicU64,
    reported: AtomicU64,
    report: Option<Report>,
}

impl Progress {
    fn new(total: u64, report: Option<Report>) -> Self {
        Self {
            total,
            behind: false,
            sent: AtomicU64::new(0),
            reported: AtomicU64::new(0),
            report,
        }
    }

    fn add(&self, bytes: u64) {
        let sent = self.sent.fetch_add(bytes, Ordering::AcqRel) + bytes;
        let before = self.reported.fetch_max(sent, Ordering::AcqRel);
        if sent > before {
            if let Some(report) = &self.report {
                report(sent.min(self.total), self.total);
            }
        }
    }

    fn take_back(&self, bytes: u64) {
        let _ = self
            .sent
            .try_update(Ordering::AcqRel, Ordering::Acquire, |sent| {
                Some(sent.saturating_sub(bytes))
            });
    }
}

/// Where an upload's bytes come from.
#[derive(Clone)]
enum Source {
    File(Arc<std::fs::File>, PathBuf),
    Bytes(Arc<Vec<u8>>),
}

impl Source {
    /// `length` bytes from `offset` (blocking for a file): short only where the file ended.
    fn read(&self, offset: u64, length: u64) -> Result<Vec<u8>, CloudError> {
        let length =
            usize::try_from(length).map_err(|_| CloudError::Local("a part too big".to_owned()))?;
        match self {
            Self::Bytes(bytes) => {
                let start = usize::try_from(offset)
                    .unwrap_or(usize::MAX)
                    .min(bytes.len());
                let end = start.saturating_add(length).min(bytes.len());
                Ok(bytes
                    .get(start..end)
                    .map(<[u8]>::to_vec)
                    .unwrap_or_default())
            }
            Self::File(file, path) => {
                let mut data = vec![0_u8; length];
                let mut got = 0;
                while got < length {
                    let at = offset + u64::try_from(got).unwrap_or(0);
                    let read = read_at(file, data.get_mut(got..).unwrap_or_default(), at)
                        .map_err(|error| CloudError::Local(io_message(&error, path)))?;
                    if read == 0 {
                        break;
                    }
                    got += read;
                }
                data.truncate(got);
                Ok(data)
            }
        }
    }
}

#[cfg(unix)]
fn read_at(file: &std::fs::File, buffer: &mut [u8], offset: u64) -> std::io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buffer, offset)
}

#[cfg(windows)]
fn read_at(file: &std::fs::File, buffer: &mut [u8], offset: u64) -> std::io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buffer, offset)
}

/// Runs `work` while bytes move: given up on when under 1 KB/s moved for `window` (`TimedOut`, "too slow").
/// Once everything is handed over (`handed`), the answer gets a window more plus the time its bytes would take.
async fn watched<T>(
    work: impl std::future::Future<Output = T>,
    moved: &AtomicU64,
    handed: &AtomicBool,
    total: u64,
    window: Duration,
    service_name: &str,
) -> Result<T, ServiceError> {
    tokio::pin!(work);
    let window_ms = u64::try_from(window.as_millis()).unwrap_or(60_000).max(1);
    let least = (STALL_BYTES_PER_SECOND * window_ms / 1000).max(1);
    let mut last = moved.load(Ordering::Acquire);
    let mut waited_handed = 0_u64;
    let too_slow = |seconds: u64| {
        ServiceError::TimedOut {
        service: service_name.to_owned(),
        after_ms: window_ms,
        message: format!(
            "could not reach {service_name}: Operation too slow. Less than {STALL_BYTES_PER_SECOND} bytes/sec transferred the last {seconds} seconds"
        ),
    }
    };
    loop {
        tokio::select! {
            done = &mut work => return Ok(done),
            () = tokio::time::sleep(window) => {
                let now = moved.load(Ordering::Acquire);
                if handed.load(Ordering::Acquire) {
                    waited_handed += window_ms;
                    let allowed = window_ms + total.min(4 * MIB) * 1000 / STALL_BYTES_PER_SECOND;
                    if waited_handed > allowed {
                        return Err(too_slow(allowed / 1000));
                    }
                } else if now.saturating_sub(last) < least {
                    return Err(too_slow(window_ms / 1000));
                }
                last = now;
            }
        }
    }
}

/// Why a Convex call failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ConvexKind {
    /// The relay couldn't be reached (offline).
    Unreachable,
    /// The relay refused it (a bad token, a bad request).
    Relay,
    /// The function threw.
    Function,
}

/// A Convex call's failure: its kind, the words said, the function's `errorData.code` and the whole `errorData`.
#[derive(Clone, Debug, PartialEq)]
pub struct ConvexFailure {
    pub kind: ConvexKind,
    pub said: String,
    pub code: Option<String>,
    pub data: Value,
    pub status: Option<u16>,
    /// The relay is pausing the database while it moves: offline for minutes.
    pub paused: bool,
}

/// A failure's words as a person reads them: without the relay's "Convex: ", Convex's request id, "Server Error",
/// "Uncaught Error:" and the stack under it.
pub fn readable(said: &str) -> String {
    static PREFIXES: std::sync::OnceLock<Vec<regex::Regex>> = std::sync::OnceLock::new();
    let prefixes = PREFIXES.get_or_init(|| {
        [
            r"^Convex:\s*",
            r"^\[Request ID: [^\]]*\]\s*",
            r"^Server Error\s*",
            r"^Uncaught (?:Convex)?Error:\s*",
        ]
        .iter()
        .filter_map(|pattern| regex::Regex::new(pattern).ok())
        .collect()
    });
    let mut words = said.to_owned();
    for prefix in prefixes {
        words = prefix.replace(&words, "").into_owned();
    }
    static STACK: std::sync::OnceLock<Option<regex::Regex>> = std::sync::OnceLock::new();
    let stack = STACK.get_or_init(|| regex::Regex::new(r"\n\s+at ").ok());
    if let Some(found) = stack.as_ref().and_then(|stack| stack.find(&words)) {
        words.truncate(found.start());
    }
    let words = words.trim();
    if words.is_empty() {
        "Edit's cloud had a problem. Try again in a moment.".to_owned()
    } else {
        words.to_owned()
    }
}

/// Whether Convex said nothing but its own "Server Error".
pub fn opaque(said: &str) -> bool {
    readable(said) == readable("")
}

impl ConvexFailure {
    pub fn unreachable(message: &str, paused: bool) -> Self {
        Self {
            kind: ConvexKind::Unreachable,
            said: message.to_owned(),
            code: None,
            data: Value::Null,
            status: None,
            paused,
        }
    }

    pub fn relay(message: &str, status: Option<u16>) -> Self {
        Self {
            kind: ConvexKind::Relay,
            said: message.to_owned(),
            code: None,
            data: Value::Null,
            status,
            paused: false,
        }
    }

    pub fn function(message: &str, code: Option<String>, data: Value) -> Self {
        Self {
            kind: ConvexKind::Function,
            said: message.to_owned(),
            code,
            data,
            status: None,
            paused: false,
        }
    }

    /// What it says: the function's words, readable.
    pub fn message(&self) -> String {
        readable(&self.said)
    }

    /// Temporary (asked again), later (the sync's to settle, a paused database) or permanent.
    pub fn service_kind(&self) -> Kind {
        match self.kind {
            ConvexKind::Unreachable if self.paused => Kind::Later,
            ConvexKind::Unreachable => Kind::Temporary,
            ConvexKind::Relay => self.status.map_or(Kind::Permanent, service::kind_of_status),
            ConvexKind::Function => match self.code.as_deref() {
                Some("conflict" | "locked") => Kind::Later,
                None if opaque(&self.said) => Kind::Temporary,
                _ => Kind::Permanent,
            },
        }
    }

    pub fn temporary(&self) -> bool {
        self.service_kind() == Kind::Temporary
    }

    fn of(error: ServiceError) -> Self {
        match error {
            ServiceError::Unreachable { message, .. } | ServiceError::TimedOut { message, .. } => {
                Self::unreachable(&message, false)
            }
            ServiceError::Refused {
                message, status, ..
            } => {
                if message.contains("cloud is moving to its new home") {
                    Self::unreachable(&message, true)
                } else {
                    Self::relay(&message, Some(status))
                }
            }
            ServiceError::Invalid { message, .. } | ServiceError::Mismatch { message } => {
                Self::relay(&message, None)
            }
        }
    }
}

impl From<ConvexFailure> for String {
    fn from(error: ConvexFailure) -> Self {
        error.message()
    }
}

impl std::fmt::Display for ConvexFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for ConvexFailure {}

/// Convex's `{status: "success", value}` / `{status: "error", errorMessage, errorData}`. A ConvexError's own
/// message (`errorData.message`) is preferred.
pub fn convex_value(answer: Value) -> Result<Value, ConvexFailure> {
    let status = answer.string("status");
    match status {
        Some("success") => Ok(answer.value_or_null("value")),
        Some("error") => {
            let data = answer.value_or_null("errorData");
            let message = data
                .string("message")
                .or_else(|| answer.string("errorMessage"))
                .unwrap_or("unknown error")
                .to_owned();
            let code = data.owned_string("code");
            Err(ConvexFailure::function(&message, code, data))
        }
        _ => {
            let start: String = answer.to_string().chars().take(300).collect();
            Err(ConvexFailure::relay(
                &format!("unexpected answer from Convex: {start}"),
                None,
            ))
        }
    }
}

pub mod growing;
mod known;
mod pace;

/// Edit's cloud, for one server.
pub struct Cloud {
    pace: Arc<pace::Pace>,
    pub relay: Arc<Relay>,
    /// R2's presigned requests (straight to R2, never through the relay).
    pub(crate) line: crate::network::Line,
    journals: RwLock<Option<PathBuf>>,
    timing: RwLock<Timing>,
    /// R2 sizes used by cache eviction. Backfill and cleanup share answers.
    pub(crate) original_checks: crate::cache_cleanup::Originals,
    /// What's in the exports and review files sent before.
    known: Arc<known::Store>,
    /// Every download's pieces take their turns from this.
    pieces: tokio::sync::Semaphore,
}

impl Cloud {
    pub fn new(relay: Arc<Relay>, home: &Path) -> Self {
        Self {
            relay,
            pace: Arc::default(),
            line: crate::network::Line::new(),
            journals: RwLock::new(Some(home.join("uploads"))),
            timing: RwLock::new(Timing::default()),
            original_checks: Default::default(),
            known: Arc::default(),
            pieces: tokio::sync::Semaphore::new(PIECES_AT_ONCE),
        }
    }

    pub(crate) fn attach(&self, app: &Arc<crate::App>) {
        let _ = self.pace.app.set(Arc::downgrade(app));
    }

    pub fn timing(&self) -> Timing {
        self.timing.read().clone()
    }

    /// Changes how long things take (tests).
    pub fn set_timing(&self, change: impl FnOnce(&mut Timing)) {
        change(&mut self.timing.write());
    }

    /// Whether cloud calls can work (someone signed in, or `EDIT_RELAY_TOKEN`).
    pub fn enabled(&self) -> bool {
        self.relay.cloud_enabled()
    }

    /// Where resumable uploads keep their journals; `None`: a big upload that stops begins again.
    pub fn journals_dir(&self) -> Option<PathBuf> {
        self.journals.read().clone()
    }

    /// Lets go of journals older than R2 keeps an upload. Blocking: run it off the async workers.
    pub fn prune_journals(&self) {
        let Some(dir) = self.journals_dir() else {
            return;
        };
        known::prune(&dir, Duration::from_secs(30 * 24 * 60 * 60));
        let Ok(names) = std::fs::read_dir(&dir) else {
            return;
        };
        let now = UNIX_EPOCH + Duration::from_millis(now_ms());
        for entry in names.flatten() {
            let old = entry
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .and_then(|at| now.duration_since(at).ok())
                .is_some_and(|age| age.as_millis() > u128::from(JOURNAL_KEPT_MS));
            if old {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    fn journal_path(&self, key: &str) -> Option<PathBuf> {
        let dir = self.journals_dir()?;
        let digest = Sha256::digest(key.as_bytes());
        let hex: String = crate::ids::hex(&digest);
        Some(dir.join(format!("{}.json", hex.get(..32).unwrap_or(&hex))))
    }

    /// The resumable uploads under way or stopped on this computer. Blocking.
    pub fn upload_journals(&self) -> Vec<JournalShown> {
        let Some(dir) = self.journals_dir() else {
            return Vec::new();
        };
        let Ok(names) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        names
            .flatten()
            .filter_map(|entry| read_journal(&entry.path()))
            .map(|saved| {
                let done = saved.parts.len();
                JournalShown {
                    up: saved
                        .size
                        .min(u64::try_from(done).unwrap_or(0) * saved.part),
                    key: saved.key,
                    size: saved.size,
                    parts: done,
                }
            })
            .collect()
    }

    // ── Landings ──

    pub fn note_landed(&self, key: &str) {
        if key.starts_with("edit/originals/") {
            self.original_checks.note(key, None);
        }
    }

    // ── R2 ──

    /// POSTs `body` to the relay's `/v1/cloud/<path>`; its JSON answer.
    pub async fn relay_json(
        &self,
        path: &str,
        body: &Value,
    ) -> Result<Map<String, Value>, CloudError> {
        self.relay_json_within(path, body, Duration::from_secs(120))
            .await
    }

    async fn relay_json_within(
        &self,
        path: &str,
        body: &Value,
        timeout: Duration,
    ) -> Result<Map<String, Value>, CloudError> {
        let value = self
            .relay
            .json(
                Method::POST,
                &format!("/v1/cloud/{path}"),
                Some(body),
                "cloud storage",
                timeout,
            )
            .await?;
        match value {
            Value::Object(map) => Ok(map),
            _ => Err(CloudError::lacking("the relay's answer wasn't an object")),
        }
    }

    /// A presigned URL for `key`. `expires` (seconds) defaults to an hour; the relay caps it.
    pub async fn presign(
        &self,
        key: &str,
        verb: Verb,
        expires: Option<u64>,
        edge: bool,
    ) -> Result<String, CloudError> {
        let script = verb != Verb::Put
            && key
                .strip_prefix(SCRIPT_KEYS)
                .and_then(|rest| rest.strip_prefix("scripts/"))
                .is_some_and(|rest| valid_key(&format!("edit/scripts/{rest}")));
        if !script {
            check_key(key)?;
        }
        let mut body = Map::new();
        body.put("key", json!(key));
        body.put("method", verb.as_str());
        if verb == Verb::Put && import_master_key(key) {
            body.put("createOnly", true);
        }
        if edge {
            body.put("edge", true);
        }
        if let Some(expires) = expires {
            body.put("expires", json!(expires.max(1)));
        }
        let body = Value::Object(body);
        let answer = self.relay_json("r2/url", &body).await?;
        answer
            .owned_string("url")
            .ok_or_else(|| CloudError::lacking("the relay gave no URL"))
    }

    /// The object at `key`, or `None` when there isn't one.
    pub async fn head(&self, key: &str) -> Result<Option<Head>, CloudError> {
        check_key(key)?;
        let answer = self.relay_json("r2/head", &json!({ "key": key })).await?;
        let found = parse_head(&answer);
        if key.starts_with("edit/originals/") {
            self.original_checks
                .note(key, found.as_ref().map(|head| head.size));
        }
        Ok(found)
    }

    /// Whether `key` is in the cloud.
    pub async fn has(&self, key: &str) -> Result<bool, CloudError> {
        Ok(self.head(key).await?.is_some())
    }

    /// Every object whose key starts with `prefix` (which must start with `edit/`).
    pub async fn list(&self, prefix: &str) -> Result<Vec<CloudObject>, CloudError> {
        if !prefix.starts_with("edit/") {
            return Err(CloudError::Local(format!(
                "not a cloud prefix Edit may use: {}",
                debug_str(prefix)
            )));
        }
        self.list_under(prefix).await
    }

    async fn list_under(&self, prefix: &str) -> Result<Vec<CloudObject>, CloudError> {
        let mut objects = Vec::new();
        let mut cursors = HashSet::new();
        let mut body = json!({"prefix":prefix});
        let route = r2(prefix, "list");
        loop {
            let answer = self.relay_json(&route, &body).await?;
            for object in answer.items("objects") {
                if let Some(key) = object.string("key").filter(|key| key.starts_with(prefix)) {
                    objects.push(CloudObject {
                        key: key.to_owned(),
                        size: as_u64(object.get("size")).unwrap_or(0),
                    });
                }
            }
            let Some(next) = answer.nonempty("cursor") else {
                return Ok(objects);
            };
            if !cursors.insert(next.to_owned()) {
                return Err(CloudError::lacking(
                    "the cloud repeated a storage listing cursor",
                ));
            }
            body = json!({"prefix":prefix, "cursor":next});
        }
    }

    /// The link is already gone and cleanup is queued on the relay. Only
    /// remove files under this review, once each, after a complete listing.
    pub(crate) async fn remove_review_files(&self, prefix: &str, answer: &Value) -> usize {
        // Require a single review directory even if another caller is added.
        let Some(dir) = prefix.strip_suffix('/') else {
            return 0;
        };
        let root = dir
            .strip_prefix("edit/")
            .or_else(|| dir.strip_prefix(SCRIPT_KEYS));
        if !root
            .and_then(|path| path.strip_prefix("reviews/"))
            .is_some_and(|id| !id.contains('/'))
            || check_upload_key(dir).is_err()
        {
            return 0;
        }
        let listed = match self.list_under(prefix).await {
            Ok(listed) => listed,
            Err(error) => {
                diag::info!(
                    "review",
                    "listing {prefix}: {error}; leaving it to cloud cleanup"
                );
                return 0;
            }
        };
        let mut seen = HashSet::new();
        let keys: Vec<_> = answer
            .string_items("keys")
            .chain(listed.iter().map(|item| item.key.as_str()))
            .filter(|key| {
                key.starts_with(prefix) && seen.insert(*key) && check_upload_key(key).is_ok()
            })
            .collect();
        let route = r2(prefix, "delete");
        let mut deleted = 0;
        for batch in keys.chunks(DELETE_BATCH) {
            match self.relay_json(&route, &json!({"keys":batch})).await {
                Ok(_) => deleted += batch.len(),
                Err(error) => diag::info!(
                    "review",
                    "deleting {} files under {prefix}: {error}; leaving them to cloud cleanup",
                    batch.len()
                ),
            }
        }
        deleted
    }

    /// Deletes `keys` (missing ones are fine), forty at a time.
    pub async fn remove(&self, keys: &[String]) -> Result<(), CloudError> {
        for key in keys {
            check_key(key)?;
        }
        for batch in keys.chunks(DELETE_BATCH) {
            self.relay_json("r2/delete", &json!({ "keys": batch }))
                .await?;
            for key in batch
                .iter()
                .filter(|key| key.starts_with("edit/originals/"))
            {
                self.original_checks.note(key, None);
            }
        }
        Ok(())
    }

    /// `from` copied to `to` inside the cloud: its size. `None` when the relay can't (an older one, or a refusal),
    /// so the caller sends the file itself; a failure on the way (offline) is an error.
    pub async fn copy(&self, from: &str, to: &str) -> Result<Option<u64>, CloudError> {
        check_key(from)?;
        check_key(to)?;
        let answer = self
            .relay_json_within(
                "r2/copy",
                &json!({ "from": from, "to": to }),
                Duration::from_secs(600),
            )
            .await;
        let answer = match answer {
            Ok(answer) => answer,
            Err(CloudError::Service(ServiceError::Refused { status, .. }))
                if (400..500).contains(&status) && status != 408 && status != 429 =>
            {
                return Ok(None)
            }
            Err(error) => return Err(error),
        };
        let size = as_u64(answer.get("size"));
        match (answer.get("ok"), size) {
            (Some(Value::Bool(true)), Some(size)) => {
                self.note_landed(to);
                Ok(Some(size))
            }
            _ => Err(CloudError::lacking("the relay's copy said no size")),
        }
    }

    /// Send the signed request directly to R2. Report the same outage for a
    /// read or a write, without exposing the signed address in an error.
    pub(crate) async fn send_r2(
        &self,
        request: reqwest::RequestBuilder,
        action: &str,
    ) -> Result<reqwest::Response, ServiceError> {
        use crate::outages::Destination::R2;
        match request.send().await {
            Ok(response) => {
                self.relay.outages.answered(R2);
                Ok(response)
            }
            Err(e) => {
                let why = service::words(&e);
                self.relay.outages.failed(R2, &why);
                Err(ServiceError::Unreachable {
                    service: "R2".into(),
                    message: format!("{action}: {why}"),
                })
            }
        }
    }

    /// The script route issues URLs only for the writer namespace. Other
    /// keys must go through Edit's checks, including create-only originals.
    async fn upload_url(&self, key: &str) -> Result<String, CloudError> {
        if !key.starts_with(SCRIPT_KEYS) {
            return self.presign(key, Verb::Put, None, false).await;
        }
        check_upload_key(key)?;
        self.relay_json("scripts/r2/url", &json!({"key":key,"method":"PUT"}))
            .await?
            .owned_string("url")
            .ok_or_else(|| CloudError::lacking("the relay gave no URL"))
    }

    /// Small, already-encoded documents, never arbitrary media. Only a
    /// content-addressed picture can be safely repeated here. Script
    /// revisions belong to the sync loop, which checks their revision.
    pub(crate) async fn put_document(
        &self,
        key: &str,
        data: impl Into<axum::body::Bytes>,
        kind: &str,
    ) -> Result<(), CloudError> {
        self.send_document(key, data.into(), kind, None).await
    }

    pub(crate) async fn send_document(
        &self,
        key: &str,
        data: axum::body::Bytes,
        kind: &str,
        condition: Option<(&'static str, &str)>,
    ) -> Result<(), CloudError> {
        let (waits, timeout, what): (&[u32], _, _) =
            if key.starts_with(SCRIPT_KEYS) || condition.is_some() {
                (
                    &[],
                    Duration::from_millis((data.len() as u64 / 50).max(60_000)),
                    key.rsplit('/').next().unwrap_or("file"),
                )
            } else {
                (&[2, 8, 30], Duration::from_secs(120), "the picture")
            };
        let owner = self.relay.accounts.who();
        let check = || {
            crate::reject_if(
                owner != self.relay.accounts.who(),
                "Reopen the project to upload this file.",
            )
            .map_err(CloudError::Local)
        };
        self.retry(waits, &format!("upload of {key}"), || async {
            check()?;
            let url = self.upload_url(key).await?;
            check()?;
            let request = self
                .relay
                .http()
                .put(url)
                .header("content-type", kind)
                .timeout(timeout)
                .body(data.clone());
            let request = match condition {
                Some((header, value)) => request.header(header, value),
                None => request,
            };
            let answer = self.send_r2(request, "could not reach R2").await?;
            if answer.status().is_success() {
                return Ok(());
            }
            let status = answer.status().as_u16();
            Err(ServiceError::Refused {
                service: "R2".into(),
                status,
                retry_after_ms: service::retry_after_of(answer.headers()),
                message: format!("The cloud refused {what} ({status})."),
            }
            .into())
        })
        .await
    }

    /// Only temporary failures use a retry from this operation’s schedule.
    async fn retry<T, F, Fut>(
        &self,
        waits: &[u32],
        what: &str,
        mut attempt: F,
    ) -> Result<T, CloudError>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<T, CloudError>>,
    {
        let unit = self.timing().retry_unit;
        for (i, delay) in waits.iter().enumerate() {
            match attempt().await {
                Err(e) if e.temporary() && !e.cancelled() => {
                    diag::warn!("cloud", "{what} failed (try {}): {}", i + 1, e.message());
                    tokio::time::sleep(unit * *delay).await;
                }
                other => return other,
            }
        }
        attempt().await
    }

    async fn put(
        &self,
        url: &str,
        data: Arc<Vec<u8>>,
        kind: Option<&str>,
        progress: &Progress,
        create_only: bool,
    ) -> Result<Option<String>, CloudError> {
        let total = u64::try_from(data.len()).unwrap_or(0);
        let moved = Arc::new(AtomicU64::new(0));
        let handed = Arc::new(AtomicBool::new(false));
        let chunks = data.len().div_ceil(PUT_CHUNK).max(1);
        let body = {
            let (data, moved, handed) =
                (Arc::clone(&data), Arc::clone(&moved), Arc::clone(&handed));
            let pace = self.pace.clone();
            let behind = progress.behind;
            futures_util::stream::iter(0..chunks).then(move |index| {
                let (pace, data, moved, handed) =
                    (pace.clone(), data.clone(), moved.clone(), handed.clone());
                async move {
                    let start = index * PUT_CHUNK;
                    let end = (start + PUT_CHUNK).min(data.len());
                    let chunk = data.get(start..end).map(<[u8]>::to_vec).unwrap_or_default();
                    pace.before_chunk(chunk.len() as u64, behind).await;
                    moved.fetch_add(u64::try_from(chunk.len()).unwrap_or(0), Ordering::AcqRel);
                    if index + 1 == chunks {
                        handed.store(true, Ordering::Release);
                    }
                    Ok::<Vec<u8>, std::io::Error>(chunk)
                }
            })
        };
        let mut headers = HeaderMap::new();
        headers.insert("content-length", HeaderValue::from(total));
        if create_only {
            headers.insert("if-none-match", HeaderValue::from_static("*"));
        }
        if let Some(kind) = kind.and_then(|kind| HeaderValue::from_str(kind).ok()) {
            headers.insert("content-type", kind);
        }
        let asked = self
            .line
            .client()
            .put(url)
            .headers(headers)
            .body(reqwest::Body::wrap_stream(body));
        let window = self.timing().stall;
        let (status, headers, text) = watched(
            async {
                let response = self.send_r2(asked, "could not reach R2").await?;
                let status = response.status().as_u16();
                let headers = response.headers().clone();
                let text = response.text().await.unwrap_or_default();
                Ok::<_, ServiceError>((status, headers, text))
            },
            &moved,
            &handed,
            total,
            window,
            "R2",
        )
        .await??;
        if status != 200 {
            return Err(ServiceError::Refused {
                service: "R2".to_owned(),
                status,
                retry_after_ms: service::retry_after_of(&headers),
                message: format!("R2 refused the upload ({status}): {}", r2_message(&text)),
            }
            .into());
        }
        progress.add(total);
        let etag = headers
            .get("etag")
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|etag| !etag.is_empty())
            .map(str::to_owned);
        Ok(etag)
    }

    /// One part, retried with a fresh URL, or copied from a file that has it already (known.rs); its ETag.
    async fn put_part(
        &self,
        key: &str,
        upload_id: &str,
        number: u64,
        data: Arc<Vec<u8>>,
        progress: &Progress,
    ) -> Result<String, CloudError> {
        let length = u64::try_from(data.len()).unwrap_or(0);
        if let Some(etag) = self.part_there(key, upload_id, number, &data).await {
            progress.add(length);
            return Ok(etag);
        }
        self.retry(RETRY, &format!("part {number} of {key}"), || {
            let data = Arc::clone(&data);
            async move {
                let answer = self
                    .relay_json(
                        &r2(key, "multipart/urls"),
                        &json!({ "key": key, "uploadId": upload_id, "parts": [number] }),
                    )
                    .await?;
                let url = answer
                    .get("urls")
                    .and_then(|urls| urls.get(number.to_string()))
                    .and_then(Value::as_str)
                    .ok_or_else(|| CloudError::lacking("the relay gave no part URL"))?
                    .to_owned();
                match self.put(&url, data, None, progress, false).await {
                    Ok(Some(etag)) => Ok(etag),
                    Ok(None) => {
                        progress.take_back(length);
                        Err(ServiceError::invalid("R2", "R2 gave no ETag for the part").into())
                    }
                    Err(error) => Err(error),
                }
            }
        })
        .await
    }

    fn abort_upload(self: &Arc<Self>, key: &str, upload_id: &str) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        self.never_whole(upload_id);
        let me = Arc::clone(self);
        let (key, upload_id) = (key.to_owned(), upload_id.to_owned());
        runtime.spawn(async move {
            let route = r2(&key, "multipart/abort");
            if let Err(error) = me
                .relay_json(&route, &json!({ "key": key, "uploadId": upload_id }))
                .await
            {
                diag::warn!(
                    "cloud",
                    "couldn't abort the upload of {key}: {}",
                    error.message()
                );
            }
        });
    }

    /// Sends the parts R2 doesn't hold yet, eight at once, each noted in the journal (when there is one) as it's
    /// up; then completes the upload.
    async fn send_parts(
        &self,
        source: &Source,
        journal: Option<&Path>,
        state: Journal,
        progress: &Progress,
        stop: Option<&AtomicBool>,
    ) -> Result<(), CloudError> {
        let count = state.size.div_ceil(state.part).max(1);
        if count > MAX_PARTS {
            return Err(CloudError::Local(format!(
                "{} needs more than {MAX_PARTS} parts",
                state.key
            )));
        }
        let length_of = |n: u64| {
            state
                .part
                .min(state.size.saturating_sub((n - 1) * state.part))
        };
        let mut up = 0;
        let mut missing = Vec::new();
        for n in 1..=count {
            if state.parts.contains_key(&n.to_string()) {
                up += length_of(n);
            } else {
                missing.push(n);
            }
        }
        if up > 0 {
            progress.add(up);
        }
        let shared = Arc::new(Mutex::new(state.clone()));
        // The journal is written one part at a time, each write taking the newest state when its turn comes: parts
        // finish side by side, and a snapshot taken earlier but written later would drop a part already up (it was
        // then sent again on the next try).
        let journaling = tokio::sync::Mutex::new(());
        let failed = AtomicBool::new(false);
        let results: Vec<Result<(), CloudError>> = futures_util::stream::iter(missing)
            .map(|n| {
                let shared = Arc::clone(&shared);
                let source = source.clone();
                let (key, upload_id, part) =
                    (state.key.clone(), state.upload_id.clone(), state.part);
                let journal = journal.map(Path::to_path_buf);
                let failed = &failed;
                let journaling = &journaling;
                async move {
                    if failed.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    if stop.is_some_and(|stop| stop.load(Ordering::Acquire)) {
                        failed.store(true, Ordering::Release);
                        return Err(CloudError::Local("the upload was cancelled".to_owned()));
                    }
                    let _slot = match self.pace.slot(progress.behind, stop, failed).await {
                        Ok(slot) => slot,
                        Err(_) if failed.load(Ordering::Acquire) => return Ok(()),
                        Err(e) => return Err(e),
                    };
                    let length = length_of(n);
                    let reading = source.clone();
                    let data = blocking(move || reading.read((n - 1) * part, length))
                        .await
                        .and_then(|result| result)
                        .inspect_err(|_| failed.store(true, Ordering::Release))?;
                    if u64::try_from(data.len()).unwrap_or(0) < length {
                        failed.store(true, Ordering::Release);
                        return Err(CloudError::mismatch(format!(
                            "{key}'s file ended before {} bytes",
                            state.size
                        )));
                    }
                    let etag = self
                        .put_part(&key, &upload_id, n, Arc::new(data), progress)
                        .await
                        .inspect_err(|_| failed.store(true, Ordering::Release))?;
                    shared.lock().parts.insert(n.to_string(), etag);
                    if let Some(journal) = journal {
                        // Ends when the write before it is on disk (each is one small file).
                        let _turn = journaling.lock().await;
                        let saved = shared.lock().clone();
                        blocking(move || write_journal(&journal, &saved)).await??;
                    }
                    let _ = source;
                    Ok(())
                }
            })
            .buffer_unordered(FILE_PARALLEL)
            .collect()
            .await;
        if let Some(error) = results.into_iter().find_map(Result::err) {
            return Err(error);
        }
        let done = shared.lock().clone();
        let mut parts: Vec<(u64, String)> = done
            .parts
            .iter()
            .filter_map(|(n, etag)| n.parse::<u64>().ok().map(|n| (n, etag.clone())))
            .collect();
        parts.sort_by_key(|(n, _)| *n);
        let parts: Vec<Value> = parts
            .into_iter()
            .map(|(n, etag)| json!({ "partNumber": n, "etag": etag }))
            .collect();
        let completed = self
            .relay_json(
                &r2(&done.key, "multipart/complete"),
                &json!({ "key": done.key, "uploadId": done.upload_id, "parts": parts }),
            )
            .await?;
        if completed.is_true("exists") {
            return Err(ServiceError::Refused {
                service: "R2".to_owned(),
                status: 412,
                retry_after_ms: None,
                message: "another machine uploaded this master".to_owned(),
            }
            .into());
        }
        if let Some(stored) = as_u64(completed.get("size")) {
            if stored != done.size {
                return Err(CloudError::mismatch(format!(
                    "{} came out {stored} bytes in the cloud, not {}",
                    done.key, done.size
                )));
            }
        }
        self.landed_whole(&done.key, &done.upload_id, done.part, count)
            .await;
        Ok(())
    }

    /// Creates a multipart upload for `key`: its id.
    async fn create_upload(&self, key: &str) -> Result<String, CloudError> {
        let created = self
            .relay_json(
                &r2(key, "multipart/create"),
                &json!({ "key": key, "contentType": content_type(key) }),
            )
            .await?;
        created
            .owned_string("uploadId")
            .ok_or_else(|| CloudError::lacking("the relay gave no upload id"))
    }

    /// Uploads `source` (of `size`) to `key`: one PUT when it fits in a part, else a multipart upload aborted when
    /// it fails.
    async fn upload_source(
        self: &Arc<Self>,
        source: Source,
        key: &str,
        size: u64,
        progress: &Progress,
        stop: Option<&AtomicBool>,
    ) -> Result<(), CloudError> {
        let part = part_size(self.timing().file_part, size);
        if size < part {
            let failed = AtomicBool::new(false);
            let _slot = self.pace.slot(progress.behind, stop, &failed).await?;
            let reading = source.clone();
            let data = Arc::new(blocking(move || reading.read(0, size)).await??);
            if u64::try_from(data.len()).unwrap_or(0) != size {
                return Err(CloudError::mismatch(format!(
                    "{key} changed while uploading ({size} bytes, sent {})",
                    data.len()
                )));
            }
            let kind = content_type(key);
            return self
                .retry(RETRY, &format!("upload of {key}"), || {
                    let data = Arc::clone(&data);
                    async move {
                        let url = self.upload_url(key).await?;
                        self.put(&url, data, Some(kind), progress, import_master_key(key))
                            .await
                            .map(|_| ())
                    }
                })
                .await;
        }
        let upload_id = self.create_upload(key).await?;
        let state = Journal {
            key: key.to_owned(),
            size,
            mtime_ms: 0.0,
            part,
            upload_id: upload_id.clone(),
            parts: std::collections::BTreeMap::new(),
        };
        let sent = self.send_parts(&source, None, state, progress, stop).await;
        if sent.is_err() {
            self.abort_upload(key, &upload_id);
        }
        sent
    }

    /// Uploads `data` to `key`.
    pub async fn upload_bytes(
        self: &Arc<Self>,
        data: Vec<u8>,
        key: &str,
    ) -> Result<(), CloudError> {
        check_upload_key(key)?;
        let size = u64::try_from(data.len()).unwrap_or(0);
        let progress = Progress::new(size, None);
        self.upload_source(Source::Bytes(Arc::new(data)), key, size, &progress, None)
            .await?;
        self.note_landed(key);
        Ok(())
    }

    /// Uploads the file at `path` to `key`: resumable from 32 MiB (its journal kept for the next try when it fails),
    /// a mismatch when the file changed while it went up.
    pub async fn upload_file(
        self: &Arc<Self>,
        path: &Path,
        key: &str,
        report: Option<Report>,
        stop: Option<&AtomicBool>,
    ) -> Result<(), CloudError> {
        self.upload_file_as(path, key, report, stop, false).await
    }
    pub(crate) async fn upload_behind(
        self: &Arc<Self>,
        path: &Path,
        key: &str,
        report: Option<Report>,
        stop: Option<&AtomicBool>,
    ) -> Result<(), CloudError> {
        self.upload_file_as(path, key, report, stop, true).await
    }
    async fn upload_file_as(
        self: &Arc<Self>,
        path: &Path,
        key: &str,
        report: Option<Report>,
        stop: Option<&AtomicBool>,
        behind: bool,
    ) -> Result<(), CloudError> {
        check_upload_key(key)?;
        let _pin = crate::file_pins::pin([path]);
        if stop.is_some_and(|stop| stop.load(Ordering::Acquire)) {
            return Err(CloudError::Local("the upload was cancelled".to_owned()));
        }
        let (file, meta) = crate::drives::file(path, |path| {
            let file = std::fs::File::open(path)?;
            let meta = file.metadata()?;
            Ok((file, meta))
        })
        .await
        .map_err(|error| CloudError::Local(io_message(&error, path)))?;
        let size = meta.len();
        let mtime = mtime_ms(&meta);
        let source = Source::File(Arc::new(file), path.to_path_buf());
        let mut progress = Progress::new(size, report.clone());
        progress.behind = behind;
        let timing = self.timing();
        let journal = (size >= timing.resumable_from)
            .then(|| self.journal_path(key))
            .flatten();
        match journal {
            Some(journal) => {
                let file = Journal {
                    key: key.to_owned(),
                    size,
                    mtime_ms: mtime,
                    part: part_size(timing.file_part, size),
                    upload_id: String::new(),
                    parts: std::collections::BTreeMap::new(),
                };
                self.resumable(&source, &journal, file, &progress, stop)
                    .await?;
            }
            None => {
                self.upload_source(source, key, size, &progress, stop)
                    .await?;
            }
        }
        let now = crate::drives::metadata(path).await;
        if let Err(why) = &now {
            if why.kind() == std::io::ErrorKind::TimedOut {
                return Err(CloudError::Local(why.to_string()));
            }
        }
        let changed = now.map_or(true, |now| {
            now.len() != size || now.modified().ok() != meta.modified().ok()
        });
        if changed {
            return Err(CloudError::mismatch(format!(
                "{} changed while uploading",
                path.display()
            )));
        }
        if let Some(report) = report {
            report(size, size);
        }
        self.note_landed(key);
        Ok(())
    }

    /// Uploads `source` to its key, picking up the upload `journal` holds when it's this file's. One that fails is
    /// kept to resume on the next try, unless it was cancelled; one R2 no longer has is begun again, once.
    async fn resumable(
        self: &Arc<Self>,
        source: &Source,
        journal: &Path,
        file: Journal,
        progress: &Progress,
        stop: Option<&AtomicBool>,
    ) -> Result<(), CloudError> {
        let reading = journal.to_path_buf();
        let mut saved = blocking(move || read_journal(&reading)).await?;
        if let Some(held) = &saved {
            let same = held.key == file.key
                && held.size == file.size
                && (held.mtime_ms - file.mtime_ms).abs() <= 0.01
                && held.part == file.part;
            if !same {
                self.abort_upload(&held.key, &held.upload_id);
                saved = None;
            }
        }
        loop {
            let resumed = saved.is_some();
            let state = match saved.take() {
                Some(state) => {
                    diag::info!(
                        "cloud",
                        "resuming the upload of {}: {} of {} parts are up",
                        file.key,
                        state.parts.len(),
                        file.size.div_ceil(file.part)
                    );
                    state
                }
                None => {
                    let upload_id = self.create_upload(&file.key).await?;
                    let state = Journal {
                        upload_id,
                        ..file.clone()
                    };
                    let (writing, kept) = (journal.to_path_buf(), state.clone());
                    blocking(move || write_journal(&writing, &kept)).await??;
                    state
                }
            };
            let (upload_id, key) = (state.upload_id.clone(), state.key.clone());
            let removing = journal.to_path_buf();
            let forget = || async move {
                let _ = blocking(move || std::fs::remove_file(&removing)).await;
            };
            match self
                .send_parts(source, Some(journal), state, progress, stop)
                .await
            {
                Ok(()) => {
                    forget().await;
                    return Ok(());
                }
                Err(error @ CloudError::Service(ServiceError::Mismatch { .. })) => {
                    self.abort_upload(&key, &upload_id);
                    forget().await;
                    return Err(error);
                }
                Err(error) if error.cancelled() => return Err(error),
                Err(error @ CloudError::Service(ServiceError::Refused { status: 412, .. })) => {
                    forget().await;
                    return Err(error);
                }
                Err(error) if resumed && !error.temporary() => {
                    diag::warn!(
                        "cloud",
                        "the upload of {key} couldn't be picked up ({}); beginning it again",
                        error.message()
                    );
                    forget().await;
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// The upload of `key` begun here goes on from `path`: another file of the very same bytes.
    pub(crate) async fn hand_upload(&self, key: &str, path: &Path) {
        let (Some(file), Ok(meta)) = (self.journal_path(key), tokio::fs::metadata(path).await)
        else {
            return;
        };
        let _ = blocking(move || {
            if let Some(held) = read_journal(&file).filter(|held| held.size == meta.len()) {
                let _ = write_journal(
                    &file,
                    &Journal {
                        mtime_ms: mtime_ms(&meta),
                        ..held
                    },
                );
            }
        })
        .await;
    }

    /// Lets go of a resumable upload of `key` begun here (the object got there another way).
    pub async fn forget_upload(self: &Arc<Self>, key: &str) {
        let Some(file) = self.journal_path(key) else {
            return;
        };
        let reading = file.clone();
        if let Ok(Some(saved)) = blocking(move || read_journal(&reading)).await {
            self.abort_upload(&saved.key, &saved.upload_id);
        }
        let _ = blocking(move || std::fs::remove_file(&file)).await;
    }

    // ── Downloads ──

    /// Small documents use an exclusive scratch folder. Concurrent reads of
    /// the same key never share a partial file, and cancellation cleans up
    /// both its bytes and its version marker.
    pub(crate) async fn download_text(
        &self,
        key: &str,
        dir: &Path,
    ) -> Result<Option<String>, String> {
        let Some(object) = self.head(key).await? else {
            return Ok(None);
        };
        self.download_text_object(key, dir, object).await
    }

    pub(crate) async fn download_text_object(
        &self,
        key: &str,
        dir: &Path,
        object: Head,
    ) -> Result<Option<String>, String> {
        let parent = dir.to_owned();
        let scratch = crate::blocking(move || crate::files::Scratch::new(&parent, ".read-"))
            .await?
            .or_message()?;
        let path = scratch.path().join("document");
        let result = self.download_object(key, &path, object, None).await;
        crate::blocking(move || {
            let _scratch = scratch;
            match result {
                Ok(()) => std::fs::read_to_string(path).map(Some).or_message(),
                Err(error) if error.not_there() => Ok(None),
                Err(error) => Err(error.into()),
            }
        })
        .await?
    }

    /// Downloads `key` to `dest`, through `dest.partial` (a later call carries on from it while the object is
    /// unchanged). `report(received, total)`.
    pub async fn download(
        &self,
        key: &str,
        dest: &Path,
        report: Option<Report>,
    ) -> Result<(), CloudError> {
        let Some(object) = self.head(key).await? else {
            return Err(CloudError::Local(format!("{key}{NOT_THERE}")));
        };
        self.download_object(key, dest, object, report).await
    }

    /// Use the exact size and version the caller checked for disk space.
    pub(crate) async fn download_object(
        &self,
        key: &str,
        dest: &Path,
        object: Head,
        report: Option<Report>,
    ) -> Result<(), CloudError> {
        check_key(key)?;
        let partial = partial_path(dest);
        let version = etag_path(&partial);
        let _pins = crate::file_pins::pin([dest, &partial, &version]);
        let etag = object.etag.clone().unwrap_or_default();
        {
            let (dest, partial, version, size) = (
                dest.to_path_buf(),
                partial.clone(),
                version.clone(),
                object.size,
            );
            blocking(move || -> Result<(), CloudError> {
                if let Some(dir) = dest.parent().filter(|dir| !dir.as_os_str().is_empty()) {
                    std::fs::create_dir_all(dir)
                        .map_err(|error| CloudError::Local(io_message(&error, dir)))?;
                }
                let held = std::fs::read_to_string(&version).ok();
                if held.as_deref() != Some(etag.as_str()) {
                    // Bytes of another version (or of unknown origin): start over.
                    let _ = std::fs::remove_file(&partial);
                    std::fs::write(&version, &etag)
                        .map_err(|error| CloudError::Local(io_message(&error, &version)))?;
                }
                if size == 0 {
                    std::fs::write(&partial, b"")
                        .map_err(|error| CloudError::Local(io_message(&error, &partial)))?;
                }
                Ok(())
            })
            .await??;
        }
        self.fetch_rest(key, &object, &partial, report.as_ref())
            .await?;
        let (partial_now, dest_now, version_now, size) = (
            partial.clone(),
            dest.to_path_buf(),
            version.clone(),
            object.size,
        );
        let key_now = key.to_owned();
        blocking(move || -> Result<(), CloudError> {
            let got = std::fs::metadata(&partial_now).map_or(0, |meta| meta.len());
            if got != size {
                let _ = std::fs::remove_file(&partial_now);
                return Err(CloudError::mismatch(format!(
                    "{key_now}: got {got} bytes of {size}"
                )));
            }
            std::fs::rename(&partial_now, &dest_now)
                .map_err(|error| CloudError::Local(io_message(&error, &dest_now)))?;
            let _ = std::fs::remove_file(&version_now);
            Ok(())
        })
        .await??;
        if let Some(report) = report {
            report(object.size, object.size);
        }
        Ok(())
    }

    /// Gets the rest of `object` into `partial`, several pieces at once and written in order.
    async fn fetch_rest(
        &self,
        key: &str,
        object: &Head,
        partial: &Path,
        report: Option<&Report>,
    ) -> Result<(), CloudError> {
        let (opening, size) = (partial.to_path_buf(), object.size);
        let (file, have) = blocking(move || {
            let have = std::fs::metadata(&opening).map_or(0, |meta| meta.len());
            // More than there is isn't its start.
            let have = if have > size { 0 } else { have };
            std::fs::OpenOptions::new()
                .create(true)
                .append(have > 0)
                .write(true)
                .truncate(have == 0)
                .open(&opening)
                .map(|file| (Arc::new(Mutex::new(file)), have))
                .map_err(|error| CloudError::Local(io_message(&error, &opening)))
        })
        .await??;
        let signed = tokio::sync::Mutex::new((String::new(), 0));
        let starts = std::iter::successors((have < size).then_some(have), |from| {
            Some(from + PIECE).filter(|next| *next < size)
        });
        let mut pieces = futures_util::stream::iter(
            starts.map(|from| self.piece(key, object, &signed, from, PIECE.min(size - from))),
        )
        .buffered(PIECES_AT_ONCE);
        let mut received = have;
        while let Some(piece) = pieces.next().await {
            let bytes = match piece {
                Ok(bytes) => bytes,
                Err(error) => {
                    // It isn't the object that was begun: nothing here is any use.
                    if matches!(error, CloudError::Service(ServiceError::Mismatch { .. })) {
                        let removing = partial.to_path_buf();
                        let _ = blocking(move || std::fs::remove_file(&removing)).await;
                    }
                    return Err(error);
                }
            };
            received += bytes.len() as u64;
            let (writing, path) = (Arc::clone(&file), partial.to_path_buf());
            blocking(move || {
                use std::io::Write;
                writing
                    .lock()
                    .write_all(&bytes)
                    .map_err(|error| CloudError::Local(io_message(&error, &path)))
            })
            .await??;
            if let Some(report) = report {
                report(received, size);
            }
        }
        Ok(())
    }

    /// `length` bytes of `object` from `from`. What a failed try got is kept for the next.
    async fn piece(
        &self,
        key: &str,
        object: &Head,
        signed: &tokio::sync::Mutex<(String, u64)>,
        from: u64,
        length: u64,
    ) -> Result<Vec<u8>, CloudError> {
        let turns = if edit_engine::util::playing() {
            PIECE_BESIDE_PLAY
        } else {
            1
        };
        // A file of one piece never waits behind a video's hundreds.
        let _turn = if object.size > PIECE {
            Some(self.pieces.acquire_many(turns).await)
        } else {
            None
        };
        let got = Mutex::new(Vec::new());
        self.retry(RETRY, &format!("download of {key}"), || {
            self.piece_once(key, object, signed, from, length, &got)
        })
        .await?;
        Ok(got.into_inner())
    }

    async fn piece_once(
        &self,
        key: &str,
        object: &Head,
        signed: &tokio::sync::Mutex<(String, u64)>,
        from: u64,
        length: u64,
        got: &Mutex<Vec<u8>>,
    ) -> Result<(), CloudError> {
        let url = {
            let mut signed = signed.lock().await;
            if now_ms().saturating_sub(signed.1) > SIGNED_MS {
                let url = self.presign(key, Verb::Get, Some(3600), false).await?;
                *signed = (url, now_ms());
            }
            signed.0.clone()
        };
        let begins = from + got.lock().len() as u64;
        let last = from + length - 1;
        let window = self.timing().stall;
        let unreached = |said: String, stalled: bool| -> CloudError {
            if stalled {
                ServiceError::TimedOut {
                    service: "R2".to_owned(),
                    after_ms: u64::try_from(window.as_millis()).unwrap_or(u64::MAX),
                    message: said,
                }
                .into()
            } else {
                ServiceError::Unreachable {
                    service: "R2".to_owned(),
                    message: said,
                }
                .into()
            }
        };
        // A peer can accept the connection but never send the headers.
        let request = self
            .line
            .client()
            .get(&url)
            .header("range", format!("bytes={begins}-{last}"));
        let action = format!("downloading {key} (000)");
        let response = tokio::time::timeout(window, self.send_r2(request, &action))
            .await
            .map_err(|_| {
                unreached(
                    format!("downloading {key}: timed out waiting for headers"),
                    true,
                )
            })??;
        let status = response.status().as_u16();
        let header = |name: &str| {
            let value = response.headers().get(name)?;
            value.to_str().ok().map(str::trim).map(str::to_owned)
        };
        let answered = header("etag").unwrap_or_default();
        if let Some(etag) = object.etag.as_deref() {
            if !answered.is_empty() && strong_etag(&answered) != strong_etag(etag) {
                return Err(CloudError::mismatch(format!(
                    "{key} changed while downloading; download it again"
                )));
            }
        }
        if status == 416 {
            return Err(CloudError::mismatch(format!(
                "downloading {key} (416): The requested range was past the object; starting again"
            )));
        }
        if status >= 400 {
            // A link that ran out, on a computer that slept: the next try has a new one.
            let mut signed = signed.lock().await;
            if status == 403 && now_ms().saturating_sub(signed.1) > 60_000 {
                signed.1 = 0;
                return Err(unreached(
                    format!("downloading {key} (403): its link ran out"),
                    false,
                ));
            }
            return Err(ServiceError::Refused {
                service: "R2".to_owned(),
                status,
                retry_after_ms: service::retry_after_of(response.headers()),
                message: format!(
                    "downloading {key} ({status}): The requested URL returned error: {status}"
                ),
            }
            .into());
        }
        let whole = begins == 0 && last + 1 == object.size;
        let ranged = status == 206
            && header("content-range").is_some_and(|range| {
                let size = Some(object.size);
                crate::drive_import::ranged::valid_range(&range, begins, Some(last), size)
            });
        if !ranged && !(status == 200 && whole) {
            return Err(CloudError::mismatch(format!(
                "downloading {key} ({status}): the server sent a different byte range"
            )));
        }
        let moved = AtomicU64::new(0);
        let mut stream = response.bytes_stream();
        let streamed = watched(
            async {
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.map_err(|error| {
                        unreached(
                            format!("downloading {key} ({status}): {}", service::words(&error)),
                            false,
                        )
                    })?;
                    moved.fetch_add(chunk.len() as u64, Ordering::AcqRel);
                    got.lock().extend_from_slice(&chunk);
                }
                Ok::<(), CloudError>(())
            },
            &moved,
            &AtomicBool::new(false),
            length,
            window,
            "R2",
        )
        .await;
        streamed.map_err(|stalled| {
            unreached(
                format!(
                    "downloading {key} ({status}): {}",
                    stalled.message().trim_start_matches("could not reach R2: ")
                ),
                true,
            )
        })??;
        let mut got = got.lock();
        let bytes = got.len() as u64;
        if bytes == length {
            return Ok(());
        }
        if bytes > length {
            got.clear();
        }
        Err(unreached(
            format!("downloading {key} ({status}): it sent {bytes} bytes of {length}"),
            false,
        ))
    }

    // ── Convex ──

    /// Calls a Convex function in Edit's modules through the relay: `kind` is "query", "mutation" or "action",
    /// `path` like "edit:getProject". A query is asked again after a temporary failure (twice, 500 ms then 1 s on).
    pub async fn convex(
        &self,
        kind: &str,
        path: &str,
        args: &Value,
    ) -> Result<Value, ConvexFailure> {
        if !matches!(kind, "query" | "mutation" | "action") {
            return Err(ConvexFailure::relay(
                &format!("not a Convex function kind: {kind}"),
                None,
            ));
        }
        if !args.is_object() {
            return Err(ConvexFailure::relay("Convex args must be an object", None));
        }
        let timing = self.timing();
        let (timeout, tries) = if kind == "query" {
            (timing.query, 3)
        } else {
            (timing.other, 1)
        };
        let body = json!({ "kind": kind, "path": path, "args": args });
        let began = std::time::Instant::now();
        let mut attempt = 0;
        let answer = loop {
            attempt += 1;
            let asked = self
                .relay
                .json(
                    Method::POST,
                    "/v1/cloud/convex",
                    Some(&body),
                    "cloud storage",
                    timeout,
                )
                .await
                .map_err(ConvexFailure::of);
            match asked {
                Ok(answer) => break answer,
                Err(failure) if attempt < tries && failure.temporary() => {
                    tokio::time::sleep(timing.query_retry * (1_u32 << (attempt - 1))).await;
                }
                Err(failure) => {
                    #[allow(clippy::cast_precision_loss)]
                    let ms = began.elapsed().as_millis() as f64;
                    diag::keep(&format!("convex {kind} {path}"), ms, true);
                    return Err(failure);
                }
            }
        };
        #[allow(clippy::cast_precision_loss)]
        let ms = began.elapsed().as_millis() as f64;
        diag::keep(&format!("convex {kind} {path}"), ms, false);
        convex_value(answer)
    }

    pub async fn query(&self, path: &str, args: &Value) -> Result<Value, ConvexFailure> {
        self.convex("query", path, args).await
    }

    pub async fn mutation(&self, path: &str, args: &Value) -> Result<Value, ConvexFailure> {
        self.convex("mutation", path, args).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_matching_resumable_bytes_reduce_the_room_needed() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("film.ts");
        let part = partial_path(&dest);
        let head = Head {
            size: 10,
            etag: Some("new".into()),
            content_type: None,
        };
        std::fs::write(&part, b"abc").unwrap();
        assert_eq!(remaining_bytes(&dest, &head), 10);
        std::fs::write(etag_path(&part), "old").unwrap();
        assert_eq!(remaining_bytes(&dest, &head), 10);
        std::fs::write(etag_path(&part), "new").unwrap();
        assert_eq!(remaining_bytes(&dest, &head), 7);
        std::fs::write(&part, b"01234567890").unwrap();
        assert_eq!(remaining_bytes(&dest, &head), 10);
    }

    #[test]
    fn keys_follow_the_relays_rule() {
        assert!(valid_key("edit/projects/a/b.mp4"));
        assert!(!valid_key("other/a"));
        assert!(!valid_key("edit//a"));
        assert!(!valid_key("edit/../a"));
        assert!(!valid_key("edit/a\\b"));
        assert!(!valid_key("edit/a\u{1}"));
        assert!(check_upload_key(&format!("{SCRIPT_KEYS}scripts/a.json")).is_ok());
        assert!(check_upload_key(&format!("{SCRIPT_KEYS}../a")).is_err());
    }

    #[test]
    fn parts_grow_past_ten_thousand() {
        assert_eq!(part_size(FILE_PART, 1000), FILE_PART);
        let huge = 200 * 1024 * MIB;
        assert!(part_size(FILE_PART, huge) * MAX_PARTS >= huge);
    }

    #[test]
    fn r2_messages_and_etags() {
        assert_eq!(
            r2_message("<Error><Code>AccessDenied</Code><Message>nope</Message></Error>"),
            "AccessDenied: nope"
        );
        assert_eq!(r2_message("  plain  "), "plain");
        assert_eq!(strong_etag(" W/\"abc\" "), "\"abc\"");
    }

    #[test]
    fn convex_words_are_readable() {
        assert_eq!(
            readable("Convex: [Request ID: 12] Server Error Uncaught Error: no channel\n    at x"),
            "no channel"
        );
        assert!(opaque("[Request ID: 1] Server Error"));
        let failed = convex_value(json!({
            "status": "error",
            "errorMessage": "Uncaught ConvexError: x",
            "errorData": { "code": "locked", "message": "held" },
        }))
        .unwrap_err();
        assert_eq!(failed.message(), "held");
        assert_eq!(failed.service_kind(), Kind::Later);
        assert_eq!(String::from(failed), "held");
        assert_eq!(
            convex_value(json!({ "status": "success" })).unwrap(),
            Value::Null
        );
    }

    #[test]
    fn content_types_by_extension() {
        assert_eq!(content_type("edit/a/b.MP4"), "video/mp4");
        assert_eq!(content_type("edit/a/b"), "application/octet-stream");
        assert_eq!(content_type("edit/a/.mov"), "application/octet-stream");
        assert_eq!(content_type("edit/a/b.svg"), "application/octet-stream");
    }

    #[test]
    fn journals_read_as_bun_writes_them() {
        let saved: Journal = serde_json::from_str(
            r#"{"key":"edit/a","size":40,"mtimeMs":1734.5,"part":16,"uploadId":"u","parts":{"1":"e1"}}"#,
        )
        .unwrap();
        assert_eq!(saved.parts["1"], "e1");
        assert!((saved.mtime_ms - 1734.5).abs() < f64::EPSILON);
    }
}
