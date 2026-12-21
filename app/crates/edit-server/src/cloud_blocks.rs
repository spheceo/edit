//! Cloud previews read in big blocks and kept a while (cloud_blocks.ts). Every read of R2 waits ~0.25 s for its first
//! byte whatever its size, and a page reads 256 KiB at a time with its picture and sound workers each reading the
//! same file: the bytes weren't slow, the round trips were.
//!
//! So a range asked of a cloud object is served from 2 MiB blocks of it: each block read from R2 once (asks for it
//! share the read), kept on disk under `<cache>/cloud/blocks/<sha1(key)>/` (`meta.json` `{size,type,key}` and one
//! file a block), and the next ones read ahead as the reads move on. The cleaner drops them past the cache's budget
//! (cache_cleanup.rs).
//!
//! Reads take one of six slots in three lanes: one someone waits on (`Asked`: a page's range, a player's FFmpeg),
//! then read-ahead and warming (`Ahead`), then whole copies' fills (`Fill`, at most four at once). A block that can't
//! be kept (the disk at its floor) is held in memory instead, the least lately used let go past 64 MiB. A read
//! someone waits on also goes to R2's own URL when the relay's edge hasn't answered in 150 ms, and the first answer
//! wins; a passing failure (the network, R2's 5xx or 429) is tried twice more. A read that misses marks the viewer
//! busy: background reads (`wait_for_viewer_rest`) wait until it has rested 5 s.
//!
//! A project's playback heartbeat expires after 12 s. A buffering play keeps the CPU idle but lets fills run.
//! The next minute's proxies get first choice of fill slots.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::Response;
use futures_util::future::{BoxFuture, Either, FutureExt, Shared};
use futures_util::StreamExt;
use parking_lot::Mutex;
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use tokio::sync::oneshot;

use crate::diag;
use crate::files::{next_file_id, now_ms};
use crate::mp4_index::{self, Mp4Index, Parsed};

pub const BLOCK: u64 = 2 * 1024 * 1024;
/// Blocks read ahead past the last one asked for: a bounded read's (the page's), and a read to the end's (FFmpeg).
const AHEAD: u64 = 2;
const STREAM_AHEAD: u64 = 4;
/// R2 reads at once across every object.
const AT_ONCE: usize = 6;
/// Of those, whole copies' fills take at most this many.
const FILLS_AT_ONCE: usize = 4;
/// Blocks held in memory where none could be kept on disk.
pub const HELD_BYTES: usize = 64 * 1024 * 1024;
/// How much of a cold read is sent straight from R2's own URL while its block lands.
const PEEK: u64 = 512 * 1024;
/// Whole copies' fills each keep this many of their blocks in flight.
const FILL_EACH: usize = 3;
/// Indexes read lately, the least lately used let go first past these.
const INDEX_BYTES: usize = 96 * 1024 * 1024;
const INDEX_COUNT: usize = 1024;
/// How much over the floor the disk must have for the page to be told blocks are kept.
const KEEPING_MARGIN: u64 = 256 * 1024 * 1024;

/// How soon a block read gets a slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Priority {
    Asked,
    Ahead,
    Fill,
}

impl Priority {
    fn lane(self) -> usize {
        match self {
            Self::Asked => 0,
            Self::Ahead => 1,
            Self::Fill => 2,
        }
    }
}

/// Signs a URL to read an object from.
pub type Sign = Arc<dyn Fn() -> BoxFuture<'static, Result<String, String>> + Send + Sync>;

/// Where a block is read from: the relay's edge, and optionally R2's own URL, which a read someone waits on also
/// tries when the edge is slow to answer.
#[derive(Clone)]
pub struct Source {
    pub edge: Sign,
    pub direct: Option<Sign>,
    pub missing: Option<Arc<dyn Fn(u16) + Send + Sync>>,
    pub etag: Option<String>,
    pub current: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl Source {
    fn current(&self) -> bool {
        self.current.as_ref().is_none_or(|current| current())
    }
}

/// How long things wait (tests make them short).
#[derive(Clone, Debug)]
pub struct BlockTiming {
    /// Waits before a block read is tried again.
    pub retry_waits: Vec<Duration>,
    /// When a read someone waits on goes to R2's own URL too.
    pub hedge: Duration,
    /// How long a read someone waits on lets its URL be signed.
    pub sign_asked: Duration,
    /// How long the viewer rests with no miss before background reads go on.
    pub viewer_rest: Duration,
    /// One read's whole wait.
    pub read: Duration,
}

impl Default for BlockTiming {
    fn default() -> Self {
        Self {
            retry_waits: vec![Duration::from_millis(500), Duration::from_secs(2)],
            hedge: Duration::from_millis(150),
            sign_asked: Duration::from_secs(10),
            viewer_rest: Duration::from_secs(5),
            read: Duration::from_secs(30),
        }
    }
}

/// Why a whole copy didn't come down.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchError {
    /// Its blocks would take the disk under its floor.
    NoRoom,
    Failed(String),
}

impl FetchError {
    pub fn message(&self) -> String {
        match self {
            Self::NoRoom => "the disk too full to keep it whole".to_owned(),
            Self::Failed(why) => why.clone(),
        }
    }
}

impl From<String> for FetchError {
    fn from(why: String) -> Self {
        Self::Failed(why)
    }
}

type Read = Shared<BoxFuture<'static, Result<Bytes, String>>>;

struct Waiter {
    id: String,
    key: String,
    priority: Priority,
    go: oneshot::Sender<bool>,
}

#[derive(Default)]
struct Lanes {
    in_flight: usize,
    fills: usize,
    waiting: [VecDeque<Waiter>; 3],
}

#[derive(Default)]
struct Held {
    blocks: HashMap<String, Bytes>,
    order: VecDeque<String>,
    bytes: usize,
}

#[derive(Default)]
struct Indexes {
    known: HashMap<String, (u64, Option<Arc<Mp4Index>>)>,
    order: VecDeque<String>,
    bytes: usize,
}

struct Got {
    bytes: Bytes,
    total: Option<u64>,
    kind: Option<String>,
}

struct ReadError {
    status: Option<u16>,
    message: String,
}

/// The block cache (one a server).
pub struct Blocks {
    root: PathBuf,
    http: reqwest::Client,
    timing: Mutex<BlockTiming>,
    reading: Mutex<HashMap<String, Read>>,
    signing: Mutex<HashMap<String, Priority>>,
    lanes: Mutex<Lanes>,
    held: Mutex<Held>,
    indexes: Mutex<Indexes>,
    /// Whole copies being joined (their file so far and how many blocks are in it), and joined.
    joining: Mutex<HashMap<String, (PathBuf, u64)>>,
    joined: Mutex<HashMap<String, PathBuf>>,
    plays: Mutex<HashMap<String, Play>>,
    links: Mutex<HashMap<String, Instant>>,
    soon: Mutex<HashSet<String>>,
    hurried: Mutex<HashMap<String, Instant>>,
    showing: AtomicBool,
    last_viewer_miss: AtomicU64,
    received: AtomicU64,
    floor: AtomicU64,
    meter: Mutex<Option<(Instant, u64)>>,
    measured_bps: AtomicU64,
}

const STALE_PLAY: Duration = Duration::from_secs(12);

struct Play {
    at: Instant,
    holding: bool,
    soon: HashSet<String>,
}

/// The work floor on this machine: one gigabyte, and the swap's room (two on a Mac of 8 GB or less, one above).
fn work_floor() -> u64 {
    crate::cache_cleanup::work_floor(crate::memory::total_memory())
}

/// How many whole copies' fills may read at once while a play is shown, by the line's speed down (bits a second).
pub fn fills_while_playing(bps: Option<f64>) -> usize {
    match bps {
        Some(bps) if bps >= 20_000_000.0 => 2,
        Some(bps) if bps >= 8_000_000.0 => 1,
        _ => 0,
    }
}

fn folder_of(root: &Path, key: &str) -> PathBuf {
    let digest = Sha1::digest(key.as_bytes());
    root.join(
        digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>(),
    )
}

#[derive(Clone, Debug)]
struct Meta {
    size: u64,
    kind: String,
}

fn meta_of(folder: &Path) -> Option<Meta> {
    let text = std::fs::read_to_string(folder.join("meta.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    Some(Meta {
        size: value.get("size")?.as_u64()?,
        kind: value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("video/mp4")
            .to_owned(),
    })
}

fn out_of_space(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(libc::ENOSPC)
        || crate::export_bar::out_of_space(&error.to_string())
}

/// Writes a small file whole; false when the disk refused it.
fn keep_small(path: &Path, text: &str) -> bool {
    let tmp = PathBuf::from(format!(
        "{}.{}-{}.tmp",
        path.display(),
        std::process::id(),
        next_file_id()
    ));
    match std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path)) {
        Ok(()) => true,
        Err(_) => {
            let _ = std::fs::remove_file(&tmp);
            false
        }
    }
}

/// Writes a block's file whole (to the side, synced, then renamed); false when the disk refused it.
fn keep_file(path: &Path, bytes: &[u8]) -> Result<bool, String> {
    use std::io::Write;
    let tmp = PathBuf::from(format!(
        "{}.{}-{}.tmp",
        path.display(),
        std::process::id(),
        next_file_id()
    ));
    let written = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    match written {
        Ok(()) => Ok(true),
        Err(error) => {
            let _ = std::fs::remove_file(&tmp);
            if out_of_space(&error) || error.kind() == std::io::ErrorKind::NotFound {
                Ok(false)
            } else {
                Err(format!("keeping a block: {error}"))
            }
        }
    }
}

/// A block kept on disk, touched so the cleaner keeps what's being played longest.
fn read_kept(path: &Path) -> Option<Bytes> {
    let bytes = std::fs::read(path).ok()?;
    if let Ok(file) = std::fs::File::options().write(true).open(path) {
        let _ = file.set_modified(std::time::SystemTime::now());
    }
    Some(Bytes::from(bytes))
}

async fn off<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    crate::spawn_blocking(work)
        .await
        .map_err(|error| format!("a block's disk work crashed: {error}"))
}

/// A taken slot, given back when it's dropped.
struct Slot<'a> {
    blocks: &'a Blocks,
    filling: bool,
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        {
            let mut lanes = self.blocks.lanes.lock();
            lanes.in_flight = lanes.in_flight.saturating_sub(1);
            if self.filling {
                lanes.fills = lanes.fills.saturating_sub(1);
            }
            if lanes.in_flight == 0 {
                *self.blocks.meter.lock() = None;
            }
        }
        self.blocks.pump();
    }
}

fn content_range_total(value: Option<&HeaderValue>) -> Option<u64> {
    let text = value?.to_str().ok()?;
    text.rsplit_once('/')?.1.parse().ok()
}

impl Blocks {
    pub fn new(cache: &Path) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_default();
        Self {
            root: cache.join("cloud").join("blocks"),
            http,
            timing: Mutex::new(BlockTiming::default()),
            reading: Mutex::new(HashMap::new()),
            signing: Mutex::new(HashMap::new()),
            lanes: Mutex::new(Lanes::default()),
            held: Mutex::new(Held::default()),
            indexes: Mutex::new(Indexes::default()),
            joining: Mutex::new(HashMap::new()),
            joined: Mutex::new(HashMap::new()),
            plays: Mutex::default(),
            links: Mutex::default(),
            soon: Mutex::new(HashSet::new()),
            hurried: Mutex::default(),
            showing: AtomicBool::new(false),
            last_viewer_miss: AtomicU64::new(0),
            received: AtomicU64::new(0),
            floor: AtomicU64::new(work_floor()),
            meter: Mutex::new(None),
            measured_bps: AtomicU64::new(0),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn timing(&self) -> BlockTiming {
        self.timing.lock().clone()
    }

    /// Changes how long things wait (tests).
    pub fn set_timing(&self, change: impl FnOnce(&mut BlockTiming)) {
        change(&mut self.timing.lock());
    }

    /// The free space blocks leave on the disk (tests set it).
    pub fn set_floor(&self, bytes: u64) {
        self.floor.store(bytes, Ordering::Relaxed);
    }

    pub fn playing(&self) -> bool {
        self.plays
            .lock()
            .values()
            .any(|play| play.at.elapsed() < STALE_PLAY)
    }

    /// The editor refreshes this while somebody is waiting for media to
    /// open. A closed page must relinquish the connection by itself.
    pub fn wait_for_footage(&self, project: &str, waiting: bool) {
        let mut links = self.links.lock();
        if waiting {
            links.insert(project.to_owned(), Instant::now() + Duration::from_secs(8));
        } else {
            links.remove(project);
        }
    }

    pub fn link_held(&self) -> bool {
        let mut links = self.links.lock();
        let now = Instant::now();
        links.retain(|_, until| *until > now);
        !links.is_empty()
    }

    pub fn idle(&self) -> bool {
        !self.playing() && !self.link_held()
    }

    /// CPU work and background transfers yield between files. The actual
    /// footage downloads use showing, so a buffering play can make progress.
    pub async fn when_idle(&self, stop: impl Fn() -> bool) -> bool {
        while !self.idle() && !stop() {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        !stop()
    }

    pub fn note_play(
        self: &Arc<Self>,
        id: String,
        playing: bool,
        holding: bool,
        soon: HashSet<String>,
    ) {
        let mut plays = self.plays.lock();
        if playing {
            plays.insert(
                id,
                Play {
                    at: Instant::now(),
                    holding,
                    soon,
                },
            );
            // A page closed during a play never sends a pause. Wake queued fills even if no more reads arrive.
            let weak = Arc::downgrade(self);
            tokio::spawn(async move {
                tokio::time::sleep(STALE_PLAY).await;
                if let Some(blocks) = weak.upgrade() {
                    blocks.refresh_plays(&mut blocks.plays.lock());
                }
            });
        } else {
            plays.remove(&id);
        }
        self.refresh_plays(&mut plays);
    }

    fn refresh_plays(&self, plays: &mut HashMap<String, Play>) {
        plays.retain(|_, play| play.at.elapsed() < STALE_PLAY);
        *self.soon.lock() = plays
            .values()
            .flat_map(|play| play.soon.iter().cloned())
            .collect();
        self.set_showing(plays.values().any(|play| !play.holding));
    }

    /// Whether a play is shown (its fills thinned).
    pub fn set_showing(&self, showing: bool) {
        self.showing.store(showing, Ordering::Relaxed);
        self.pump();
    }

    /// Keys whose whole copies the play needs next.
    pub fn set_soon(&self, keys: HashSet<String>) {
        *self.soon.lock() = keys;
        self.pump();
    }

    pub(crate) fn hurry_copy(&self, key: &str) {
        self.hurried.lock().insert(key.to_owned(), Instant::now());
        self.pump();
    }

    pub fn is_soon(&self, key: &str) -> bool {
        let raw = key.rsplit_once("#\"").map_or(key, |(raw, _)| raw);
        self.soon.lock().contains(raw)
            || self
                .hurried
                .lock()
                .get(key)
                .is_some_and(|at| at.elapsed() < Duration::from_secs(60))
    }

    /// Bytes of blocks read from the cloud since the server started.
    pub fn received_bytes(&self) -> u64 {
        self.received.load(Ordering::Relaxed)
    }

    /// The line's speed down as the blocks measured it (bytes a second), if they have.
    pub fn measured_bytes_per_second(&self) -> Option<u64> {
        Some(self.measured_bps.load(Ordering::Relaxed)).filter(|bps| *bps > 0)
    }

    // ── The viewer comes first ──

    pub fn note_viewer_miss(&self) {
        self.last_viewer_miss.store(now_ms(), Ordering::Relaxed);
    }

    pub fn viewer_busy(&self) -> bool {
        let last = self.last_viewer_miss.load(Ordering::Relaxed);
        let rest = u64::try_from(self.timing().viewer_rest.as_millis()).unwrap_or(u64::MAX);
        last > 0 && now_ms().saturating_sub(last) < rest
    }

    /// Waits until no viewer read has missed for the rest window; false when `stop` said stop first. With `most`,
    /// gives up waiting then and goes on (true).
    pub async fn wait_for_viewer_rest(&self, stop: &AtomicBool, most: Option<Duration>) -> bool {
        let began = Instant::now();
        while self.viewer_busy()
            && !stop.load(Ordering::Relaxed)
            && most.is_none_or(|most| began.elapsed() < most)
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        !stop.load(Ordering::Relaxed)
    }

    // ── Slots ──

    fn fill_limit(&self, key: Option<&str>) -> usize {
        if !self.showing.load(Ordering::Relaxed) {
            return FILLS_AT_ONCE;
        }
        #[allow(clippy::cast_precision_loss)]
        let bps = self.measured_bytes_per_second().map(|bps| bps as f64 * 8.0);
        let most = fills_while_playing(bps);
        if key.is_some_and(|key| self.is_soon(key)) {
            most.max(1)
        } else {
            most
        }
    }

    fn full(&self, lanes: &Lanes, priority: Priority, key: Option<&str>) -> bool {
        lanes.in_flight >= AT_ONCE
            || (priority == Priority::Fill && lanes.fills >= self.fill_limit(key))
    }

    /// Waiting reads let go into the slots free, the most wanted lane first.
    fn pump(&self) {
        let mut soon = self.soon.lock().clone();
        {
            let mut hurried = self.hurried.lock();
            hurried.retain(|_, at| at.elapsed() < Duration::from_secs(60));
            soon.extend(hurried.keys().cloned());
        }
        let mut lanes = self.lanes.lock();
        loop {
            if lanes.in_flight >= AT_ONCE {
                return;
            }
            let mut next: Option<Waiter> = None;
            for priority in [Priority::Asked, Priority::Ahead, Priority::Fill] {
                let lane = priority.lane();
                let Some(waiting) = lanes.waiting.get(lane) else {
                    continue;
                };
                let first_soon = if priority == Priority::Fill {
                    waiting.iter().position(|one| soon.contains(&one.key))
                } else {
                    None
                };
                let at = first_soon.or_else(|| (!waiting.is_empty()).then_some(0));
                let Some(at) = at else {
                    continue;
                };
                let key = waiting.get(at).map(|one| one.key.clone());
                if self.full(&lanes, priority, key.as_deref()) {
                    continue;
                }
                next = lanes.waiting.get_mut(lane).and_then(|lane| lane.remove(at));
                break;
            }
            let Some(waiter) = next else {
                return;
            };
            let filling = waiter.priority == Priority::Fill;
            lanes.in_flight += 1;
            if filling {
                lanes.fills += 1;
            }
            if waiter.go.send(filling).is_err() {
                // Its asker went away while it waited.
                lanes.in_flight -= 1;
                if filling {
                    lanes.fills -= 1;
                }
            }
        }
    }

    async fn slot(&self, id: &str, priority: Priority, key: &str) -> Result<Slot<'_>, String> {
        let waiting = {
            let mut lanes = self.lanes.lock();
            if self.full(&lanes, priority, Some(key)) {
                let (go, gone) = oneshot::channel();
                if let Some(lane) = lanes.waiting.get_mut(priority.lane()) {
                    lane.push_back(Waiter {
                        id: id.to_owned(),
                        key: key.to_owned(),
                        priority,
                        go,
                    });
                }
                Some(gone)
            } else {
                lanes.in_flight += 1;
                let filling = priority == Priority::Fill;
                if filling {
                    lanes.fills += 1;
                }
                return Ok(Slot {
                    blocks: self,
                    filling,
                });
            }
        };
        match waiting {
            Some(gone) => {
                let filling = gone
                    .await
                    .map_err(|_| "the block cache stopped".to_owned())?;
                Ok(Slot {
                    blocks: self,
                    filling,
                })
            }
            None => Err("the block cache stopped".to_owned()),
        }
    }

    /// A block read waiting in a lane below `priority` that's now wanted sooner: up to it.
    fn hurry(&self, id: &str, priority: Priority) {
        if let Some(want) = self.signing.lock().get_mut(id) {
            if *want > priority {
                *want = priority;
            }
        }
        {
            let mut lanes = self.lanes.lock();
            let mut found: Option<Waiter> = None;
            for lane in &mut lanes.waiting {
                if let Some(at) = lane
                    .iter()
                    .position(|one| one.id == id && one.priority > priority)
                {
                    found = lane.remove(at);
                    break;
                }
            }
            let Some(mut waiter) = found else {
                return;
            };
            waiter.priority = priority;
            if let Some(lane) = lanes.waiting.get_mut(priority.lane()) {
                lane.push_back(waiter);
            }
        }
        self.pump();
    }

    // ── Memory ──

    fn hold(&self, id: &str, bytes: Bytes) {
        let mut held = self.held.lock();
        if let Some(known) = held.blocks.remove(id) {
            held.bytes -= known.len();
            held.order.retain(|one| one != id);
        }
        if bytes.len() > HELD_BYTES {
            return;
        }
        held.bytes += bytes.len();
        held.blocks.insert(id.to_owned(), bytes);
        held.order.push_back(id.to_owned());
        while held.bytes > HELD_BYTES {
            let Some(oldest) = held.order.pop_front() else {
                break;
            };
            if let Some(one) = held.blocks.remove(&oldest) {
                held.bytes -= one.len();
            }
        }
    }

    fn unhold(&self, id: &str) {
        let mut held = self.held.lock();
        if let Some(known) = held.blocks.remove(id) {
            held.bytes -= known.len();
            held.order.retain(|one| one != id);
        }
    }

    fn held_block(&self, id: &str) -> Option<Bytes> {
        let mut held = self.held.lock();
        let bytes = held.blocks.get(id).cloned()?;
        held.order.retain(|one| one != id);
        held.order.push_back(id.to_owned());
        Some(bytes)
    }

    /// Lets go of the blocks held in memory (memory short); whether there were any.
    pub fn let_go_of_held(&self) -> bool {
        let mut held = self.held.lock();
        let had = !held.blocks.is_empty();
        *held = Held::default();
        had
    }

    /// How much the blocks held in memory take: (blocks, bytes).
    pub fn held_in_memory(&self) -> (usize, usize) {
        let held = self.held.lock();
        (held.blocks.len(), held.bytes)
    }

    // ── Disk ──

    fn keepable(&self) -> bool {
        crate::cache_cleanup::free_bytes(self.root.parent().unwrap_or(&self.root))
            .saturating_sub(BLOCK)
            >= self.floor.load(Ordering::Relaxed)
    }

    /// Bytes a read-ahead can keep without crossing the cache floor.
    pub(crate) fn available_room(&self) -> u64 {
        crate::cache_cleanup::free_bytes(self.root.parent().unwrap_or(&self.root))
            .saturating_sub(self.floor.load(Ordering::Relaxed))
    }

    /// Whether blocks are being kept on this disk (false at its floor, where a play waits for nothing).
    pub fn keeping(&self) -> bool {
        crate::cache_cleanup::free_bytes(self.root.parent().unwrap_or(&self.root))
            >= self.floor.load(Ordering::Relaxed) + KEEPING_MARGIN
    }

    /// Block `index` of `key` from its whole copy here (being joined, or joined).
    async fn in_copy(&self, key: &str, index: u64) -> Option<Bytes> {
        let path = {
            let joining = self.joining.lock();
            match joining.get(key) {
                Some((path, blocks)) if index < *blocks => Some(path.clone()),
                _ => None,
            }
        }
        .or_else(|| self.joined.lock().get(key).cloned())?;
        let reading = path.clone();
        let read = off(move || -> std::io::Result<Vec<u8>> {
            use std::io::{Read, Seek, SeekFrom};
            let mut file = std::fs::File::open(&reading)?;
            file.seek(SeekFrom::Start(index * BLOCK))?;
            let mut out = Vec::with_capacity(usize::try_from(BLOCK).unwrap_or(0));
            file.take(BLOCK).read_to_end(&mut out)?;
            Ok(out)
        })
        .await;
        match read {
            Ok(Ok(bytes)) if !bytes.is_empty() => Some(Bytes::from(bytes)),
            Ok(Ok(_)) => None,
            _ => {
                let mut joined = self.joined.lock();
                if joined.get(key) == Some(&path) {
                    joined.remove(key);
                }
                None
            }
        }
    }

    /// Whether block `index` of `key` is here to read without R2 (on disk, in memory, or in its whole copy).
    fn is_here(&self, key: &str, index: u64) -> bool {
        if self
            .held
            .lock()
            .blocks
            .contains_key(&format!("{key}#{index}"))
        {
            return true;
        }
        if let Some((_, blocks)) = self.joining.lock().get(key) {
            if index < *blocks {
                return true;
            }
        }
        if self.joined.lock().contains_key(key) {
            return true;
        }
        folder_of(&self.root, key).join(index.to_string()).is_file()
    }

    /// Block `index` of `key` if it's here, without reading R2.
    async fn block_here(&self, key: &str, index: u64) -> Option<Bytes> {
        let path = folder_of(&self.root, key).join(index.to_string());
        if let Ok(Some(bytes)) = off(move || read_kept(&path)).await {
            return Some(bytes);
        }
        if let Some(bytes) = self.held_block(&format!("{key}#{index}")) {
            return Some(bytes);
        }
        self.in_copy(key, index).await
    }

    /// One block of the object, from here or R2 (once, however many ask), read as soon as `priority` says.
    pub async fn block(
        self: &Arc<Self>,
        key: &str,
        index: u64,
        source: &Source,
        priority: Priority,
        hedge: bool,
    ) -> Result<Bytes, String> {
        let id = format!("{key}#{index}");
        let known = self.reading.lock().get(&id).cloned();
        if let Some(read) = known {
            self.hurry(&id, priority);
            return read.await;
        }
        let folder = folder_of(&self.root, key);
        let path = folder.join(index.to_string());
        let looking = path.clone();
        if let Ok(Some(bytes)) = off(move || read_kept(&looking)).await {
            return Ok(bytes);
        }
        if let Some(bytes) = self.held_block(&id) {
            if self.keepable() && folder.is_dir() {
                let me = Arc::clone(self);
                let (keeping, id) = (bytes.clone(), id.clone());
                tokio::spawn(async move {
                    if let Ok(Ok(true)) = off(move || keep_file(&path, &keeping)).await {
                        me.unhold(&id);
                    }
                });
            }
            return Ok(bytes);
        }
        if let Some(bytes) = self.in_copy(key, index).await {
            return Ok(bytes);
        }
        let (read, started) = {
            let mut reading = self.reading.lock();
            if let Some(read) = reading.get(&id).cloned() {
                (read, false)
            } else {
                (
                    self.start_read(&mut reading, key, index, &id, source, priority, hedge),
                    true,
                )
            }
        };
        if !started {
            self.hurry(&id, priority);
        }
        read.await
    }

    #[allow(clippy::too_many_arguments)]
    fn start_read(
        self: &Arc<Self>,
        reading: &mut HashMap<String, Read>,
        key: &str,
        index: u64,
        id: &str,
        source: &Source,
        priority: Priority,
        hedge: bool,
    ) -> Read {
        {
            if priority == Priority::Asked {
                self.note_viewer_miss();
            }
            let me = Arc::clone(self);
            let (key, id_for, source) = (key.to_owned(), id.to_owned(), source.clone());
            let task = tokio::spawn(async move {
                let result = me
                    .read_block(&key, index, &id_for, &source, priority, hedge)
                    .await;
                me.reading.lock().remove(&id_for);
                result
            });
            let read: Read = async move {
                task.await
                    .unwrap_or_else(|error| Err(format!("a block read crashed: {error}")))
            }
            .boxed()
            .shared();
            reading.insert(id.to_owned(), read.clone());
            read
        }
    }

    async fn read_block(
        self: &Arc<Self>,
        key: &str,
        index: u64,
        id: &str,
        source: &Source,
        priority: Priority,
        hedge: bool,
    ) -> Result<Bytes, String> {
        // Signed before it takes a slot: the slot is for R2's read.
        self.signing.lock().insert(id.to_owned(), priority);
        let edge = self.signed(&source.edge, priority == Priority::Asked).await;
        let priority = self.signing.lock().remove(id).unwrap_or(priority);
        let edge = edge?;
        let _slot = self.slot(id, priority, key).await?;
        if !source.current() {
            return Err("R2 answered 404 to a block read".to_owned());
        }
        let got = match self.fetch_block(&edge, source, index * BLOCK, hedge).await {
            Ok(got) => got,
            Err(error) => {
                if let (Some(status @ (404 | 412)), Some(missing)) = (error.status, &source.missing)
                {
                    if source.etag.is_none() && status == 404 {
                        self.discard_blocks(key).await;
                    }
                    missing(status);
                }
                return Err(error.message);
            }
        };
        let folder = folder_of(&self.root, key);
        let keepable = self.keepable();
        let (bytes, key_owned) = (got.bytes.clone(), key.to_owned());
        let kept = off(move || -> Result<bool, String> {
            std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
            if let Some(total) = got.total {
                if meta_of(&folder).is_none() {
                    let meta = json!({
                        "size": total,
                        "type": got.kind.as_deref().unwrap_or("video/mp4"),
                        "key": key_owned,
                    });
                    keep_small(&folder.join("meta.json"), &meta.to_string());
                }
            }
            if !keepable {
                return Ok(false);
            }
            keep_file(&folder.join(index.to_string()), &bytes)
        })
        .await??;
        if !kept {
            self.hold(id, got.bytes.clone());
        }
        Ok(got.bytes)
    }

    /// `sign` signed; bounded when someone waits on it.
    async fn signed(&self, sign: &Sign, asked: bool) -> Result<String, String> {
        if !asked {
            return sign().await;
        }
        let most = self.timing().sign_asked;
        match tokio::time::timeout(most, sign()).await {
            Ok(result) => result,
            Err(_) => Err(format!(
                "the relay took more than {} to sign a read",
                diag::human(most.as_secs_f64() * 1000.0)
            )),
        }
    }

    async fn read_range(
        &self,
        url: &str,
        from: u64,
        to: u64,
        etag: Option<&str>,
    ) -> Result<Got, ReadError> {
        let mut request = self
            .http
            .get(url)
            .header(header::RANGE, format!("bytes={from}-{to}"))
            .timeout(self.timing().read);
        if let Some(etag) = etag {
            request = request.header(header::IF_MATCH, etag);
        }
        let asked = request.send().await.map_err(|error| ReadError {
            status: None,
            message: format!("reading a block from R2: {error}"),
        })?;
        let status = asked.status().as_u16();
        if status != 206 {
            return Err(ReadError {
                status: Some(status),
                message: format!("R2 answered {status} to a block read"),
            });
        }
        if etag.is_some_and(|etag| {
            asked
                .headers()
                .get(header::ETAG)
                .and_then(|got| got.to_str().ok())
                != Some(etag)
        }) {
            return Err(ReadError {
                status: Some(412),
                message: "the proxy changed during a block read".into(),
            });
        }
        let total = content_range_total(asked.headers().get(header::CONTENT_RANGE));
        let kind = asked
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let bytes = asked.bytes().await.map_err(|error| ReadError {
            status: None,
            message: format!("reading a block from R2: {error}"),
        })?;
        Ok(Got { bytes, total, kind })
    }

    /// From the edge, and for someone waiting, from R2's own URL too once the edge is slow: the first answer wins.
    async fn read_hedged(
        &self,
        edge_url: &str,
        source: &Source,
        start: u64,
        hedge: bool,
    ) -> Result<Got, ReadError> {
        let (end, etag) = (start + BLOCK - 1, source.etag.as_deref());
        let mut edge = Box::pin(self.read_range(edge_url, start, end, etag));
        let Some(direct) = source.direct.as_ref().filter(|_| hedge || etag.is_some()) else {
            return edge.await;
        };
        let late = tokio::time::sleep(self.timing().hedge);
        tokio::pin!(late);
        let early = tokio::select! {
            result = &mut edge => Some(result),
            () = &mut late, if hedge => None,
        };
        let other = async {
            let url = self
                .signed(direct, true)
                .await
                .map_err(|message| ReadError {
                    status: None,
                    message,
                })?;
            self.read_range(&url, start, end, etag).await
        };
        match early {
            Some(Ok(got)) => Ok(got),
            // The edge failing outright: R2's alone.
            Some(Err(_)) => other.await,
            None => match futures_util::future::select(edge, Box::pin(other)).await {
                Either::Left((Ok(got), _)) | Either::Right((Ok(got), _)) => Ok(got),
                Either::Left((Err(first), rest)) => rest.await.map_err(|_| first),
                Either::Right((Err(_), rest)) => rest.await,
            },
        }
    }

    fn measure(&self, bytes: u64) {
        let mut meter = self.meter.lock();
        let Some((from, counted)) = meter.as_mut() else {
            *meter = Some((Instant::now(), 0));
            return;
        };
        *counted += bytes;
        let seconds = from.elapsed().as_secs_f64();
        if seconds < 5.0 || *counted < 8_000_000 {
            return;
        }
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        let bps = (*counted as f64 / seconds) as u64;
        self.measured_bps.store(bps, Ordering::Relaxed);
        *meter = Some((Instant::now(), 0));
    }

    /// A block's bytes, tried again on a passing failure.
    async fn fetch_block(
        &self,
        edge: &str,
        source: &Source,
        start: u64,
        hedge: bool,
    ) -> Result<Got, ReadError> {
        let waits = self.timing().retry_waits;
        let mut attempt = 0;
        loop {
            match self.read_hedged(edge, source, start, hedge).await {
                Ok(got) => {
                    let size = u64::try_from(got.bytes.len()).unwrap_or(0);
                    self.received.fetch_add(size, Ordering::Relaxed);
                    self.measure(size);
                    return Ok(got);
                }
                Err(error) => {
                    // Not there, or past its end: asking again won't change it.
                    if error
                        .status
                        .is_some_and(|status| status < 500 && status != 429)
                    {
                        return Err(error);
                    }
                    let Some(wait) = waits.get(attempt) else {
                        return Err(error);
                    };
                    attempt += 1;
                    tokio::time::sleep(*wait).await;
                }
            }
        }
    }

    // ── What's here ──

    /// The object's size and which of its blocks are here (`None`: none read yet). Blocking.
    pub fn blocks_here(&self, key: &str) -> Option<(u64, HashSet<u64>)> {
        let folder = folder_of(&self.root, key);
        let meta = meta_of(&folder)?;
        let mut here: HashSet<u64> = std::fs::read_dir(&folder)
            .ok()?
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse::<u64>().ok())
            .collect();
        let last = meta.size.saturating_sub(1) / BLOCK;
        {
            let held = self.held.lock();
            if !held.blocks.is_empty() {
                for index in 0..=last {
                    if held.blocks.contains_key(&format!("{key}#{index}")) {
                        here.insert(index);
                    }
                }
            }
        }
        if let Some((_, blocks)) = self.joining.lock().get(key) {
            here.extend(0..*blocks);
        }
        Some((meta.size, here))
    }

    /// The object's size, once its first block has said it. Blocking.
    pub fn size_of(&self, key: &str) -> Option<u64> {
        meta_of(&folder_of(&self.root, key)).map(|meta| meta.size)
    }

    /// A lost effect render may return with different bytes at the same key.
    async fn discard_blocks(&self, key: &str) {
        let _ = tokio::fs::remove_dir_all(folder_of(&self.root, key)).await;
        let prefix = format!("{key}#");
        let mut held = self.held.lock();
        held.blocks.retain(|id, _| !id.starts_with(&prefix));
        held.order.retain(|id| !id.starts_with(&prefix));
        held.bytes = held.blocks.values().map(Bytes::len).sum();
        let mut indexes = self.indexes.lock();
        if let Some((_, index)) = indexes.known.remove(key) {
            indexes.bytes -= index.map_or(0, |one| one.bytes);
            indexes.order.retain(|one| one != key);
        }
    }

    /// About how many of the object's bytes are kept here in blocks. Blocking.
    pub fn bytes_here(&self, key: &str) -> u64 {
        self.blocks_here(key).map_or(0, |(size, here)| {
            size.min(u64::try_from(here.len()).unwrap_or(0) * BLOCK)
        })
    }

    fn remember(&self, key: &str, size: u64, index: Option<Arc<Mp4Index>>) {
        let mut indexes = self.indexes.lock();
        if let Some((_, known)) = indexes.known.remove(key) {
            indexes.bytes -= known.map_or(0, |one| one.bytes);
            indexes.order.retain(|one| one != key);
        }
        indexes.bytes += index.as_ref().map_or(0, |one| one.bytes);
        indexes.known.insert(key.to_owned(), (size, index));
        indexes.order.push_back(key.to_owned());
        while (indexes.bytes > INDEX_BYTES || indexes.known.len() > INDEX_COUNT)
            && indexes.order.front().is_some_and(|oldest| oldest != key)
        {
            let Some(oldest) = indexes.order.pop_front() else {
                break;
            };
            if let Some((_, one)) = indexes.known.remove(&oldest) {
                indexes.bytes -= one.map_or(0, |one| one.bytes);
            }
        }
    }

    /// The object's index from its first blocks: those here only (`source` absent: `None` while they aren't), or
    /// read as `priority` says. `Some(None)`: it has none (not a faststart MP4).
    pub async fn index_from(
        self: &Arc<Self>,
        key: &str,
        source: Option<&Source>,
        priority: Priority,
    ) -> Option<Option<Arc<Mp4Index>>> {
        let folder = folder_of(&self.root, key);
        let size = off(move || meta_of(&folder)).await.ok()??.size;
        let known = self.indexes.lock().known.get(key).cloned();
        if let Some((known_size, index)) = known {
            if known_size == size {
                self.remember(key, size, index.clone());
                return Some(index);
            }
        }
        let read = |index: u64| async move {
            match source {
                None => self.block_here(key, index).await,
                Some(source) => self
                    .block(key, index, source, priority, priority == Priority::Asked)
                    .await
                    .ok(),
            }
        };
        let first = read(0).await?;
        let mut parsed = mp4_index::parse(&first, size);
        if let Parsed::Need(need) = parsed {
            let need = need.min(size);
            let mut all = first.to_vec();
            let mut index = 1;
            while index * BLOCK < need {
                let bytes = read(index).await?;
                all.extend_from_slice(&bytes);
                index += 1;
            }
            all.truncate(usize::try_from(need).unwrap_or(usize::MAX));
            parsed = mp4_index::parse(&all, size);
        }
        let index = match parsed {
            Parsed::Index(index) => Some(Arc::new(index)),
            Parsed::None(why) => {
                diag::info(
                    "cloud",
                    &format!("{key}: no index to read ({why}): its seconds laid out evenly"),
                );
                None
            }
            Parsed::Need(_) => {
                diag::info(
                    "cloud",
                    &format!("{key}: no index to read (it runs past its end): its seconds laid out evenly"),
                );
                None
            }
        };
        self.remember(key, size, index.clone());
        Some(index)
    }

    /// Seconds `from..to` of the object (`duration` long) read into blocks: the blocks a reader needs for them from
    /// its index, or (none) as if laid out evenly and a block either side. How many were read.
    pub async fn warm(
        self: &Arc<Self>,
        key: &str,
        from: f64,
        to: f64,
        duration: f64,
        source: &Source,
        priority: Priority,
    ) -> Result<usize, String> {
        self.block(key, 0, source, priority, priority == Priority::Asked)
            .await?;
        let Some(size) = self.size_of(key) else {
            return Ok(0);
        };
        let last = size.saturating_sub(1) / BLOCK;
        let index = self.index_from(key, Some(source), priority).await;
        let wanted: Vec<u64> = match index.flatten() {
            Some(index) => mp4_index::blocks_for(&index, from, to, BLOCK)
                .into_iter()
                .filter(|one| *one <= last)
                .collect(),
            None => {
                let fraction = |seconds: f64| {
                    if duration > 0.0 {
                        (seconds / duration).clamp(0.0, 1.0)
                    } else {
                        0.0
                    }
                };
                #[allow(
                    clippy::cast_precision_loss,
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss
                )]
                let at =
                    |seconds: f64| (fraction(seconds) * size as f64 / BLOCK as f64).floor() as u64;
                let first = at(from).saturating_sub(1).min(last);
                let end = (at(to) + 1).min(last).max(first);
                (first..=end).collect()
            }
        };
        let reads: Vec<_> = wanted
            .into_iter()
            .filter(|one| !self.is_here(key, *one))
            .map(|one| self.block(key, one, source, priority, priority == Priority::Asked))
            .collect();
        let count = reads.len();
        for result in futures_util::future::join_all(reads).await {
            result?;
        }
        Ok(count)
    }

    fn read_ahead(
        self: &Arc<Self>,
        key: &str,
        after: u64,
        reach: u64,
        total: u64,
        source: &Source,
        hedge: bool,
    ) {
        if !source.current() {
            return;
        }
        for n in 1..=reach {
            let next = after + n;
            if next * BLOCK >= total || self.is_here(key, next) {
                continue;
            }
            let me = Arc::clone(self);
            let (key, source) = (key.to_owned(), source.clone());
            tokio::spawn(async move {
                if let Err(why) = me.block(&key, next, &source, Priority::Ahead, hedge).await {
                    if source.current() {
                        diag::warn("cloud", &format!("reading ahead in {key}: {why}"));
                    }
                }
            });
        }
    }

    /// Bytes `from..=to` of the object from R2's own URL, and its size and type; fails unless R2 answers 206.
    async fn peek_at(
        &self,
        direct: &Sign,
        from: u64,
        to: u64,
        etag: Option<&str>,
    ) -> Result<(Bytes, u64, String), String> {
        let url = self.signed(direct, true).await?;
        let got = self
            .read_range(&url, from, to, etag)
            .await
            .map_err(|error| error.message)?;
        let size = got
            .total
            .ok_or_else(|| "R2 gave no size to a first read".to_owned())?;
        Ok((
            got.bytes,
            size,
            got.kind.unwrap_or_else(|| "video/mp4".to_owned()),
        ))
    }

    /// A range of a cloud object from its blocks: bounded (`bytes=a-b`), to the end (`bytes=a-`) or whole (no
    /// range). `None` for any other kind of ask, which goes straight to R2.
    pub async fn serve(
        self: &Arc<Self>,
        key: &str,
        range: Option<&str>,
        source: &Source,
    ) -> Option<Response> {
        let asked = match range {
            None => None,
            Some(range) => Some(parse_range(range)?),
        };
        let from = asked.map_or(0, |(from, _)| from);
        let open = asked.is_none_or(|(_, to)| to.is_none());
        let mut to = asked.and_then(|(_, to)| to).unwrap_or(u64::MAX);
        if to < from {
            return None;
        }
        let folder = folder_of(&self.root, key);
        let first = from / BLOCK;
        let known = {
            let folder = folder.clone();
            off(move || meta_of(&folder)).await.ok().flatten()
        };
        if let (true, Some(known)) = (open, known.as_ref()) {
            self.read_ahead(key, first, STREAM_AHEAD, known.size, source, true);
        }
        // Not here: its first bytes straight from R2's own URL while its block lands.
        let cold = !self.is_here(key, first);
        let opening = {
            let me = Arc::clone(self);
            let (key, source) = (key.to_owned(), source.clone());
            tokio::spawn(async move { me.block(&key, first, &source, Priority::Asked, true).await })
        };
        let peek = match (cold, source.direct.as_ref()) {
            (true, Some(direct)) => {
                let end = if open {
                    from + PEEK - 1
                } else {
                    to.min(from + PEEK - 1)
                };
                self.peek_at(direct, from, end, source.etag.as_deref())
                    .await
                    .ok()
            }
            _ => None,
        };
        let (size, kind) = match &peek {
            Some((_, size, kind)) => (*size, kind.clone()),
            None => {
                let opened = opening.await.unwrap_or_else(|error| Err(error.to_string()));
                if opened.is_err() {
                    // A start past the end of an object we haven't the size of yet: the first block says it.
                    if first == 0 {
                        return None;
                    }
                    self.block(key, 0, source, Priority::Asked, true)
                        .await
                        .ok()?;
                }
                let folder = folder.clone();
                let meta = off(move || meta_of(&folder)).await.ok()??;
                (meta.size, meta.kind)
            }
        };
        if from >= size {
            return Some(
                Response::builder()
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{size}"))
                    .body(Body::empty())
                    .unwrap_or_default(),
            );
        }
        to = to.min(size - 1);
        let last = to / BLOCK;
        let reach = if open { STREAM_AHEAD } else { AHEAD };
        let mut at = from;
        let mut pending: Option<Bytes> = peek.map(|(bytes, _, _)| bytes);
        let me = Arc::clone(self);
        let (key_owned, source_for_stream) = (key.to_owned(), source.clone());
        let stream = async_stream(move |sender| async move {
            if let Some(bytes) = pending.take() {
                let room = usize::try_from(to - at + 1).unwrap_or(usize::MAX);
                let piece = bytes.slice(..bytes.len().min(room));
                at += u64::try_from(piece.len()).unwrap_or(0);
                if sender.send(Ok(piece)).await.is_err() {
                    return;
                }
            }
            while at <= to {
                let index = at / BLOCK;
                if index > last {
                    break;
                }
                me.read_ahead(&key_owned, index, reach, size, &source_for_stream, open);
                let bytes = match me
                    .block(&key_owned, index, &source_for_stream, Priority::Asked, true)
                    .await
                {
                    Ok(bytes) => bytes,
                    Err(why) => {
                        let _ = sender.send(Err(std::io::Error::other(why))).await;
                        return;
                    }
                };
                let base = index * BLOCK;
                let start = usize::try_from(at - base).unwrap_or(usize::MAX);
                let end = usize::try_from(to - base + 1)
                    .unwrap_or(usize::MAX)
                    .min(bytes.len());
                if start >= end {
                    break;
                }
                let piece = bytes.slice(start..end);
                at += u64::try_from(piece.len()).unwrap_or(0);
                if sender.send(Ok(piece)).await.is_err() {
                    return;
                }
            }
        });
        let status = if asked.is_none() {
            StatusCode::OK
        } else {
            StatusCode::PARTIAL_CONTENT
        };
        let mut response = Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, kind)
            .header(header::CONTENT_RANGE, format!("bytes {from}-{to}/{size}"))
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CACHE_CONTROL, "no-cache");
        if let Some(etag) = &source.etag {
            response = response.header(header::ETAG, etag);
        }
        Some(response.body(Body::from_stream(stream)).unwrap_or_default())
    }

    /// Whether block `index` is on disk now, written there if it was held in memory and the disk has room again.
    async fn kept_on_disk(&self, key: &str, index: u64, bytes: Bytes) -> Result<bool, String> {
        let folder = folder_of(&self.root, key);
        let path = folder.join(index.to_string());
        if path.is_file() {
            return Ok(true);
        }
        if !self.keepable() {
            return Ok(false);
        }
        let kept = off(move || {
            std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
            keep_file(&path, &bytes)
        })
        .await??;
        if kept {
            self.unhold(&format!("{key}#{index}"));
        }
        Ok(kept)
    }

    /// `key` whole into `local`, through its blocks read in the fill's lane, then joined into `local` (whole or not
    /// at all), each block let go as it goes in. `room(left, size)` false stops it with `NoRoom`.
    pub async fn fetch_whole(
        self: &Arc<Self>,
        key: &str,
        local: &Path,
        source: &Source,
        room: &(dyn Fn(u64, u64) -> bool + Send + Sync),
    ) -> Result<(), FetchError> {
        let folder = folder_of(&self.root, key);
        // Some blocks were fetched hours ago. Keep them through the join,
        // including the interval in which we have already budgeted for them.
        let _blocks = crate::file_pins::pin([&folder]);
        if !self.keepable() && !folder.join("0").is_file() {
            return Err(FetchError::NoRoom);
        }
        self.block(key, 0, source, Priority::Fill, false).await?;
        let size = self
            .size_of(key)
            .ok_or_else(|| format!("{key}: no size known after its first block"))?;
        let last = size.saturating_sub(1) / BLOCK;
        let missing: Arc<Mutex<HashSet<u64>>> = Arc::new(Mutex::new(
            (0..=last)
                .filter(|index| !folder.join(index.to_string()).is_file())
                .collect(),
        ));
        let left = |missing: &Mutex<HashSet<u64>>| {
            size.min(u64::try_from(missing.lock().len()).unwrap_or(0) * BLOCK)
        };
        if !room(left(&missing), size) {
            return Err(FetchError::NoRoom);
        }
        let next = Arc::new(AtomicU64::new(1));
        let worker = || {
            let (next, missing) = (Arc::clone(&next), Arc::clone(&missing));
            async move {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index > last {
                        return Ok::<(), FetchError>(());
                    }
                    if !missing.lock().contains(&index) {
                        continue;
                    }
                    if !self.keepable() {
                        return Err(FetchError::NoRoom);
                    }
                    let bytes = self
                        .block(key, index, source, Priority::Fill, false)
                        .await?;
                    if !self.kept_on_disk(key, index, bytes).await? {
                        return Err(FetchError::NoRoom);
                    }
                    missing.lock().remove(&index);
                    if !room(left(&missing), size) {
                        return Err(FetchError::NoRoom);
                    }
                }
            }
        };
        let workers: Vec<_> = (0..FILL_EACH).map(|_| worker()).collect();
        for result in futures_util::future::join_all(workers).await {
            result?;
        }
        let part = PathBuf::from(format!("{}.{}.part", local.display(), std::process::id()));
        if let Some(dir) = local.parent() {
            let dir = dir.to_path_buf();
            off(move || std::fs::create_dir_all(dir))
                .await?
                .map_err(|error| FetchError::Failed(error.to_string()))?;
        }
        let file = {
            let part = part.clone();
            off(move || std::fs::File::create(part))
                .await?
                .map_err(|error| FetchError::Failed(error.to_string()))?
        };
        let file = Arc::new(file);
        self.joining
            .lock()
            .insert(key.to_owned(), (part.clone(), 0));
        let mut written = 0_u64;
        let joined: Result<(), FetchError> = async {
            for index in 0..=last {
                let bytes = self
                    .block(key, index, source, Priority::Fill, false)
                    .await?;
                let (file, length) = (Arc::clone(&file), u64::try_from(bytes.len()).unwrap_or(0));
                let block_path = folder.join(index.to_string());
                off(move || -> Result<(), FetchError> {
                    use std::os::unix::fs::FileExt;
                    file.write_all_at(&bytes, index * BLOCK).map_err(|error| {
                        if out_of_space(&error) {
                            FetchError::NoRoom
                        } else {
                            FetchError::Failed(error.to_string())
                        }
                    })
                })
                .await??;
                written += length;
                if let Some((_, blocks)) = self.joining.lock().get_mut(key) {
                    *blocks = index + 1;
                }
                let _ = off(move || std::fs::remove_file(block_path)).await;
            }
            Ok(())
        }
        .await;
        drop(file);
        let fail = |error: FetchError| {
            self.joining.lock().remove(key);
            let _ = std::fs::remove_file(&part);
            Err(error)
        };
        if let Err(error) = joined {
            return fail(error);
        }
        if written != size {
            return fail(FetchError::Failed(format!(
                "{key}: {written} bytes joined of {size}"
            )));
        }
        let (from, into) = (part.clone(), local.to_path_buf());
        if let Err(error) = off(move || std::fs::rename(from, into)).await? {
            return fail(FetchError::Failed(error.to_string()));
        }
        self.joined
            .lock()
            .insert(key.to_owned(), local.to_path_buf());
        self.joining.lock().remove(key);
        let _ = off(move || std::fs::remove_dir_all(folder)).await;
        Ok(())
    }
}

/// `bytes=a-b` or `bytes=a-`: (a, b).
fn parse_range(range: &str) -> Option<(u64, Option<u64>)> {
    let rest = range.strip_prefix("bytes=")?;
    let (from, to) = rest.split_once('-')?;
    if from.is_empty() || !from.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if !to.bytes().all(|byte| byte.is_ascii_digit()) {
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

/// A body stream fed by `produce` through a channel of one: it reads on only as the reader takes what it has, and
/// stops once the reader goes.
fn async_stream<F, Fut>(
    produce: F,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static
where
    F: FnOnce(tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    tokio::spawn(produce(sender));
    // The body may be polled again after EOF, when an unfused unfold would panic.
    futures_util::stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|item| (item, receiver))
    })
    .fuse()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_footage_hold_expires_or_releases_without_stopping_footage_itself() {
        let cache = tempfile::tempdir().unwrap();
        let blocks = Blocks::new(cache.path());
        blocks.wait_for_footage("a", true);
        blocks.wait_for_footage("b", true);
        assert!(!blocks.idle());
        assert!(!blocks.playing());
        assert!(!blocks.when_idle(|| true).await);
        blocks.wait_for_footage("a", false);
        assert!(blocks.link_held());
        blocks.links.lock().insert("b".into(), Instant::now());
        assert!(blocks.idle());
        assert!(blocks.when_idle(|| false).await);
    }

    #[tokio::test]
    async fn plays_thin_fills_until_held_paused_or_stale() {
        let blocks = Arc::new(Blocks::new(Path::new(".")));
        blocks.note_play("a".into(), true, false, HashSet::from(["next".into()]));
        assert_eq!(blocks.fill_limit(Some("next")), 1);
        assert_eq!(blocks.fill_limit(None), 0);
        blocks.note_play("b".into(), true, true, HashSet::new());
        assert_eq!(blocks.fill_limit(None), 0);
        blocks.note_play("a".into(), false, false, HashSet::new());
        assert!(blocks.playing());
        assert_eq!(blocks.fill_limit(None), FILLS_AT_ONCE);
        blocks.note_play("b".into(), true, false, HashSet::new());
        let mut plays = blocks.plays.lock();
        for play in plays.values_mut() {
            play.at -= STALE_PLAY;
        }
        blocks.refresh_plays(&mut plays);
        assert!(plays.is_empty());
        assert_eq!(blocks.fill_limit(None), FILLS_AT_ONCE);
    }

    #[test]
    fn ranges_are_read_as_the_bun_server_reads_them() {
        assert_eq!(parse_range("bytes=0-"), Some((0, None)));
        assert_eq!(parse_range("bytes=10-20"), Some((10, Some(20))));
        assert_eq!(parse_range("bytes=-20"), None);
        assert_eq!(parse_range("bytes=1-2,4-5"), None);
        assert_eq!(fills_while_playing(None), 0);
        assert_eq!(fills_while_playing(Some(10_000_000.0)), 1);
        assert_eq!(fills_while_playing(Some(50_000_000.0)), 2);
    }

    #[test]
    fn folders_are_named_as_the_bun_server_names_them() {
        let folder = folder_of(Path::new("/x"), "edit/proxies/a.mp4");
        let name = folder
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        assert_eq!(name.len(), 40);
    }
}
