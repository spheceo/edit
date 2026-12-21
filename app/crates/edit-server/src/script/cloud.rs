//! Every script in the cloud (script/cloud.ts): each script's body (script.json) and files (the preview, transcript
//! pieces, sources, research) on R2 under `SCRIPT_KEYS` + `scripts/<id>/`, and an index in Convex (the `scripts` module) naming
//! each script's current rev and files, reached through Edit's relay (`/v1/cloud/scripts/*`).
//!
//! Saves land on disk as always. A round every 3 s pushes what changed (the changed files, then a new body, then a
//! commit naming the rev it began from) and pulls what other Macs pushed every 2 minutes or when asked. Footage goes
//! up beside the rounds, one file at a time, to a key kept in `cloud/footage.json`, and is named once it's there. A
//! file the cloud holds and this Mac doesn't (a preview left to the cloud) is named again: leaving it out of the commit
//! deletes it for every Mac. A commit another Mac overtook is refused; the cloud's is taken and this Mac's version kept
//! in the script's versions. A script has the same cloud lock as an edit (locks.rs): a push goes only with it (or where
//! the cloud keeps none). A commit is written down before it goes (the ledger's `attempts`), so one whose answer was
//! lost is known as this Mac's own. Deleting a script deletes it everywhere. Footage isn't downloaded: a script another
//! Mac made plays its preview from the cloud through the 2 MiB block cache.
//!
//! The ledger (`<home>/script/cloud/ledger.json`): `{scripts: {id: {rev, body (sha256), files: {name: {key, size,
//! mtime}}, summary}}, copied?, attempts?: {id: {base, bodyKey, known}}}`, as the Bun server keeps it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::Response;
use futures_util::StreamExt;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use super::store::{self, text};
use super::{archive, locks, storage, versions};
use crate::cloud::SCRIPT_KEYS;
use crate::cloud_blocks::{Sign, Source};
use crate::cloud_projects::display_name;
use crate::files::{now_ms, write_atomic};
use crate::service::ServiceError;
use crate::{diag, App};

/// The least a slow line moves (bytes a millisecond, 400 kbit/s): what a script.json is given to go up or down.
const SLOW_BYTES_PER_MS: u64 = 50;
const BACKOFF_FIRST: u64 = 30_000;
const BACKOFF_MAX: u64 = 3_600_000;
/// The library row's shape: 1 added `kind`, 2 `runFailed`. A script whose cloud row is older is pushed again.
const SUMMARY_VERSION: u64 = 2;
/// How long the rows built from changes are trusted before the whole list is asked for again.
const FULL_EVERY_MS: u64 = 30 * 60_000;
/// How long after the cloud didn't know `scriptChanges` it's asked again.
const CHANGES_AGAIN_MS: u64 = 30 * 60_000;
/// How many times one round follows a script to a newer revision saved while it was coming down.
const CHASES: u32 = 2;

/// How often things happen (tests make them short).
#[derive(Clone, Debug)]
pub struct Timing {
    pub tick_ms: u64,
    pub pull_every_ms: u64,
    /// A save is pushed once the script has been still this long.
    pub settle_ms: u64,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            tick_ms: 3_000,
            pull_every_ms: 120_000,
            settle_ms: 2_000,
        }
    }
}

/// A failure of the cloud: `offline` (the connection: waits quietly), `temporary` (a 5xx, 429: goes again soon),
/// `gone` (a file a revision names isn't in the cloud).
#[derive(Clone, Debug)]
pub struct Problem {
    pub message: String,
    pub offline: bool,
    pub temporary: bool,
    pub gone: bool,
}

impl Problem {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            offline: false,
            temporary: false,
            gone: false,
        }
    }

    fn offline(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            offline: true,
            temporary: true,
            gone: false,
        }
    }

    fn gone(message: impl Into<String>) -> Self {
        Self {
            gone: true,
            ..Self::new(message)
        }
    }

    fn of_service(error: &ServiceError) -> Self {
        let message = error.message().to_owned();
        let offline = matches!(
            error,
            ServiceError::Unreachable { .. } | ServiceError::TimedOut { .. }
        ) || message.starts_with(crate::relay::UNREACHABLE);
        Self {
            message: crate::cloud::readable(&message),
            offline,
            temporary: offline || error.temporary(),
            gone: false,
        }
    }
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// A file as the ledger keeps it: its key in the cloud ("" when not up), its size and this Mac's mtime (ms).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Kept {
    pub key: String,
    pub size: u64,
    pub mtime: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Known {
    pub rev: i64,
    pub body: String,
    pub files: BTreeMap<String, Kept>,
    pub summary: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
struct Attempt {
    base: i64,
    body_key: String,
    known: Known,
}

#[derive(Clone, Debug, Default)]
struct Ledger {
    scripts: BTreeMap<String, Known>,
    copied: Option<BTreeMap<String, Value>>,
    attempts: Option<BTreeMap<String, Attempt>>,
}

fn num(value: &Value, field: &str) -> f64 {
    value.get(field).and_then(Value::as_f64).unwrap_or(0.0)
}

fn kept_of(value: &Value) -> Kept {
    Kept {
        key: text(value, "key").to_owned(),
        size: num(value, "size").max(0.0) as u64,
        mtime: num(value, "mtime").max(0.0) as u64,
    }
}

fn kept_json(kept: &Kept) -> Value {
    json!({"key": kept.key, "size": kept.size, "mtime": kept.mtime})
}

fn known_of(value: &Value) -> Known {
    Known {
        rev: num(value, "rev") as i64,
        body: text(value, "body").to_owned(),
        files: value
            .get("files")
            .and_then(Value::as_object)
            .map(|files| {
                files
                    .iter()
                    .map(|(name, file)| (name.clone(), kept_of(file)))
                    .collect()
            })
            .unwrap_or_default(),
        summary: value.get("summary").and_then(Value::as_u64),
    }
}

fn known_json(known: &Known) -> Value {
    let files: Map<String, Value> = known
        .files
        .iter()
        .map(|(name, kept)| (name.clone(), kept_json(kept)))
        .collect();
    let mut out = Map::new();
    out.insert("rev".to_owned(), json!(known.rev));
    out.insert("body".to_owned(), json!(known.body));
    out.insert("files".to_owned(), Value::Object(files));
    if let Some(summary) = known.summary {
        out.insert("summary".to_owned(), json!(summary));
    }
    Value::Object(out)
}

impl Ledger {
    fn from_value(value: &Value) -> Self {
        let scripts = value
            .get("scripts")
            .and_then(Value::as_object)
            .map(|all| {
                all.iter()
                    .map(|(id, known)| (id.clone(), known_of(known)))
                    .collect()
            })
            .unwrap_or_default();
        let copied = value.get("copied").and_then(Value::as_object).map(|all| {
            all.iter()
                .map(|(id, rev)| (id.clone(), rev.clone()))
                .collect()
        });
        let attempts = value.get("attempts").and_then(Value::as_object).map(|all| {
            all.iter()
                .map(|(id, attempt)| {
                    (
                        id.clone(),
                        Attempt {
                            base: num(attempt, "base") as i64,
                            body_key: text(attempt, "bodyKey").to_owned(),
                            known: known_of(attempt.get("known").unwrap_or(&Value::Null)),
                        },
                    )
                })
                .collect()
        });
        Self {
            scripts,
            copied,
            attempts,
        }
    }

    fn to_value(&self) -> Value {
        let mut out = Map::new();
        out.insert(
            "scripts".to_owned(),
            Value::Object(
                self.scripts
                    .iter()
                    .map(|(id, known)| (id.clone(), known_json(known)))
                    .collect(),
            ),
        );
        if let Some(copied) = &self.copied {
            out.insert(
                "copied".to_owned(),
                Value::Object(copied.clone().into_iter().collect()),
            );
        }
        if let Some(attempts) = &self.attempts {
            out.insert(
                "attempts".to_owned(),
                Value::Object(
                    attempts
                        .iter()
                        .map(|(id, attempt)| {
                            (
                                id.clone(),
                                json!({"base": attempt.base, "bodyKey": attempt.body_key, "known": known_json(&attempt.known)}),
                            )
                        })
                        .collect(),
                ),
            );
        }
        Value::Object(out)
    }

    /// What the ledger holds of one script: whether a step changed it.
    fn entry_of(&self, id: &str) -> (Option<Known>, Option<Value>, Option<Attempt>) {
        (
            self.scripts.get(id).cloned(),
            self.copied.as_ref().and_then(|all| all.get(id).cloned()),
            self.attempts.as_ref().and_then(|all| all.get(id).cloned()),
        )
    }
}

fn ledger_path(data: &Path) -> PathBuf {
    data.join("cloud").join("ledger.json")
}

fn deleting_path(data: &Path) -> PathBuf {
    data.join("cloud").join("deleted.json")
}

fn storage_path(data: &Path) -> PathBuf {
    data.join("cloud").join("storage.json")
}

fn footage_path(data: &Path) -> PathBuf {
    data.join("cloud").join("footage.json")
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn write_json(path: &Path, value: &Value) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = write_atomic(path, store::pretty(value).as_bytes());
}

/// A file's stamp (inode, size, mtime in ns), or "none".
fn file_stamp(path: &Path) -> String {
    let Ok(meta) = std::fs::metadata(path) else {
        return "none".to_owned();
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        format!(
            "{}:{}:{}",
            meta.ino(),
            meta.size(),
            i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec())
        )
    }
    #[cfg(not(unix))]
    {
        format!("0:{}:{}", meta.len(), mtime_of(&meta))
    }
}

fn mtime_of(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(0))
}

/// A file's mtime in whole ms, as `Math.floor(mtimeMs)`.
pub fn mtime(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |meta| mtime_of(&meta))
}

fn hash(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A file's place inside a script's folder, refusing anything that would leave it.
pub fn inside(dir: &Path, name: &str) -> Option<PathBuf> {
    let parts: Vec<&str> = name.split('/').collect();
    if parts
        .iter()
        .any(|part| part.is_empty() || *part == "." || *part == ".." || part.contains('\\'))
    {
        return None;
    }
    Some(
        parts
            .iter()
            .fold(dir.to_path_buf(), |path, part| path.join(part)),
    )
}

fn new_id() -> String {
    crate::transcribe::uuid()
        .replace('-', "")
        .chars()
        .take(10)
        .collect()
}

/// What a round needs to know of a script's body here, kept while the file is the one it was.
#[derive(Clone)]
struct BodyFacts {
    stamp: String,
    hash: String,
    readable: bool,
    status: String,
    updated_at: f64,
    original_path: String,
    built: bool,
    unfinished: bool,
}

/// Whether a script body has its cut written: any cut-in.
fn built_in(body: &Value) -> bool {
    store::clips(body).iter().any(store::is_cut_in)
}

/// Whether a script body is an import that never finished here.
fn unfinished(body: &Value) -> bool {
    let status = text(body, "status");
    status == "processing" || (status == "error" && store::clips(body).is_empty())
}

fn parsed(bytes: &[u8]) -> Option<Value> {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .filter(Value::is_object)
}

/// A footage file on its way up: the key it goes to, the file it is, and whether it's all there.
#[derive(Clone, Debug, PartialEq)]
struct Sending {
    key: String,
    size: u64,
    mtime: u64,
    done: bool,
}

#[derive(Clone, Debug)]
struct Wait {
    until: u64,
    wait: u64,
    why: Option<String>,
}

/// One list of the cloud's scripts kept from `scriptChanges`.
#[derive(Default)]
struct Listing {
    kept: Option<(String, BTreeMap<String, Value>, f64, u64)>,
    changes_unknown_until: u64,
    pulls: Vec<String>,
}

/// The footage going up: the ledger's folder, and each slot with what's sending.
type FootageSlots = (PathBuf, Vec<(String, Sending)>);

/// The sync's state on this server.
pub struct Sync {
    timing: Mutex<Timing>,
    status: Mutex<Value>,
    sending: Mutex<Option<Value>>,
    live: Mutex<Option<HashSet<String>>>,
    pull_now: AtomicBool,
    wanted: Mutex<HashSet<String>>,
    backoff: Mutex<HashMap<String, (u64, u64)>>,
    missing_bodies: Mutex<HashMap<String, (i64, String, u64)>>,
    refusals: Mutex<HashMap<String, String>>,
    ledger: Mutex<Option<(PathBuf, String, Ledger)>>,
    bodies: Mutex<HashMap<PathBuf, BodyFacts>>,
    footage: Mutex<Option<FootageSlots>>,
    footage_wait: Mutex<HashMap<String, Wait>>,
    footage_now: Mutex<Option<String>>,
    footage_sent: Mutex<Option<(u64, u64)>>,
    lane: AtomicBool,
    unkept_deletes: Mutex<HashSet<String>>,
    listing: Mutex<Listing>,
    rounds: tokio::sync::Mutex<()>,
    signed_reads: Mutex<HashMap<String, (String, u64)>>,
    started: AtomicBool,
    stopped: AtomicBool,
    /// How many times the ledger was written (tests: a round that changes nothing writes nothing).
    pub ledger_writes: AtomicU64,
}

impl Default for Sync {
    fn default() -> Self {
        Self {
            timing: Mutex::new(Timing::default()),
            status: Mutex::new(
                json!({"enabled": false, "state": "off", "pending": 0, "transfer": null, "lastSync": null, "error": null, "scripts": 0}),
            ),
            sending: Mutex::new(None),
            live: Mutex::new(None),
            pull_now: AtomicBool::new(true),
            wanted: Mutex::new(HashSet::new()),
            backoff: Mutex::new(HashMap::new()),
            missing_bodies: Mutex::new(HashMap::new()),
            refusals: Mutex::new(HashMap::new()),
            ledger: Mutex::new(None),
            bodies: Mutex::new(HashMap::new()),
            footage: Mutex::new(None),
            footage_wait: Mutex::new(HashMap::new()),
            footage_now: Mutex::new(None),
            footage_sent: Mutex::new(None),
            lane: AtomicBool::new(false),
            unkept_deletes: Mutex::new(HashSet::new()),
            listing: Mutex::new(Listing::default()),
            rounds: tokio::sync::Mutex::new(()),
            signed_reads: Mutex::new(HashMap::new()),
            started: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            ledger_writes: AtomicU64::new(0),
        }
    }
}

fn set(status: &mut Value, field: &str, value: Value) {
    if let Some(fields) = status.as_object_mut() {
        fields.insert(field.to_owned(), value);
    }
}

impl Sync {
    pub fn timing(&self) -> Timing {
        self.timing.lock().clone()
    }

    /// Changes how often things happen (tests).
    pub fn set_timing(&self, change: impl FnOnce(&mut Timing)) {
        change(&mut self.timing.lock());
    }

    /// What the page shows: off, syncing, synced, offline or a problem.
    pub fn status_now(&self) -> Value {
        let mut status = self.status.lock().clone();
        if status.get("transfer").is_none_or(Value::is_null) {
            if let Some(sending) = self.sending.lock().clone() {
                set(&mut status, "transfer", sending);
            }
        }
        status
    }

    /// The scripts the cloud last listed as not deleted (`None` until it has listed them since Edit started).
    pub fn live_in_cloud(&self) -> Option<HashSet<String>> {
        self.live.lock().clone()
    }

    /// Why the cloud refused this script's last save, while it still does.
    pub fn refused(&self, id: &str) -> Option<String> {
        self.refusals.lock().get(id).cloned()
    }

    /// Syncs on the next tick rather than waiting for the next pull.
    pub fn sync_soon(&self) {
        self.pull_now.store(true, Ordering::Relaxed);
    }

    /// Every script waiting after a refusal is tried again on the next tick: how many were.
    pub fn try_all_again(&self) -> usize {
        let mut backoff = self.backoff.lock();
        let waiting = backoff.len();
        backoff.clear();
        self.sync_soon();
        waiting
    }

    pub fn try_again(&self, id: &str) {
        self.backoff.lock().remove(id);
        self.sync_soon();
    }

    /// How each pull was answered (tests): "changes", "full" or "list".
    pub fn pulls(&self) -> Vec<String> {
        self.listing.lock().pulls.clone()
    }

    /// Lets go of the round's loop (Edit quitting).
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }

    fn with_ledger<T>(&self, data: &Path, work: impl FnOnce(&mut Ledger) -> T) -> T {
        let path = ledger_path(data);
        let stamp = file_stamp(&path);
        let mut held = self.ledger.lock();
        let fresh = !matches!(&*held, Some((was, at, _)) if *was == path && *at == stamp);
        if fresh {
            let ledger = if stamp == "none" {
                Ledger::default()
            } else {
                read_json(&path)
                    .map(|value| Ledger::from_value(&value))
                    .unwrap_or_default()
            };
            *held = Some((path, stamp, ledger));
        }
        match held.as_mut() {
            Some((_, _, ledger)) => work(ledger),
            None => work(&mut Ledger::default()),
        }
    }

    /// Changes the ledger and writes it when `work` says it changed.
    fn change_ledger<T>(&self, data: &Path, work: impl FnOnce(&mut Ledger) -> (T, bool)) -> T {
        let path = ledger_path(data);
        let (out, changed, value) = self.with_ledger(data, |ledger| {
            let (out, changed) = work(ledger);
            (out, changed, changed.then(|| ledger.to_value()))
        });
        if changed {
            if let Some(value) = value {
                write_json(&path, &value);
                self.ledger_writes.fetch_add(1, Ordering::Relaxed);
                let stamp = file_stamp(&path);
                if let Some((_, at, _)) = self.ledger.lock().as_mut() {
                    *at = stamp;
                }
            }
        }
        out
    }

    fn known(&self, data: &Path, id: &str) -> Option<Known> {
        self.with_ledger(data, |ledger| ledger.scripts.get(id).cloned())
    }

    /// The cloud's rev of this script, as this Mac last saw it; `None` if it never reached the cloud.
    pub fn rev_of(&self, data: &Path, id: &str) -> Option<i64> {
        self.known(data, id).map(|known| known.rev)
    }

    /// A script file's key and size in the cloud, as this Mac last synced it.
    pub fn file_key(&self, data: &Path, id: &str, name: &str) -> Option<Kept> {
        self.with_ledger(data, |ledger| {
            ledger
                .scripts
                .get(id)
                .and_then(|known| known.files.get(name).cloned())
        })
    }

    /// The names of a script's files in the cloud, as this Mac last synced them.
    pub fn file_names(&self, data: &Path, id: &str) -> Vec<String> {
        self.with_ledger(data, |ledger| {
            ledger
                .scripts
                .get(id)
                .map(|known| known.files.keys().cloned().collect())
                .unwrap_or_default()
        })
    }

    /// Whether the cloud's copy of a script's file is this Mac's: no file here, or one whose size and time are as
    /// last synced.
    pub fn same_as_here(&self, data: &Path, id: &str, name: &str) -> bool {
        let kept = self.file_key(data, id, name);
        let path = store::script_dir(data, id)
            .ok()
            .and_then(|dir| inside(&dir, name));
        match path.filter(|path| path.is_file()) {
            None => kept.is_some(),
            Some(path) => kept.is_some_and(|kept| {
                !kept.key.is_empty()
                    && std::fs::metadata(&path).is_ok_and(|meta| meta.len() == kept.size)
                    && kept.mtime == mtime(&path)
            }),
        }
    }

    fn body_facts(&self, path: &Path) -> Option<BodyFacts> {
        let stamp = file_stamp(path);
        if stamp == "none" {
            self.bodies.lock().remove(path);
            return None;
        }
        if let Some(known) = self.bodies.lock().get(path) {
            if known.stamp == stamp {
                return Some(known.clone());
            }
        }
        let Ok(bytes) = std::fs::read(path) else {
            self.bodies.lock().remove(path);
            return None;
        };
        let script = parsed(&bytes);
        let facts = BodyFacts {
            stamp: stamp.clone(),
            hash: hash(&bytes),
            readable: script.is_some(),
            status: script
                .as_ref()
                .map(|one| text(one, "status").to_owned())
                .unwrap_or_default(),
            updated_at: script.as_ref().map_or(0.0, |one| num(one, "updatedAt")),
            original_path: script
                .as_ref()
                .map(|one| text(one, "originalPath").to_owned())
                .unwrap_or_default(),
            built: script.as_ref().is_some_and(built_in),
            unfinished: script.as_ref().is_some_and(unfinished),
        };
        if file_stamp(path) == stamp {
            self.bodies.lock().insert(path.to_path_buf(), facts.clone());
        }
        Some(facts)
    }

    fn footage_of<T>(&self, data: &Path, work: impl FnOnce(&mut Vec<(String, Sending)>) -> T) -> T {
        let mut held = self.footage.lock();
        if held.as_ref().is_none_or(|(at, _)| at != data) {
            let slots = read_json(&footage_path(data))
                .and_then(|value| value.as_object().cloned())
                .map(|all| {
                    all.into_iter()
                        .map(|(slot, entry)| {
                            (
                                slot,
                                Sending {
                                    key: text(&entry, "key").to_owned(),
                                    size: num(&entry, "size") as u64,
                                    mtime: num(&entry, "mtime") as u64,
                                    done: entry.get("done").and_then(Value::as_bool) == Some(true),
                                },
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            *held = Some((data.to_path_buf(), slots));
        }
        match held.as_mut() {
            Some((_, slots)) => work(slots),
            None => work(&mut Vec::new()),
        }
    }

    fn save_footage(&self, data: &Path) {
        let value = self.footage_of(data, |slots| {
            Value::Object(
                slots
                    .iter()
                    .map(|(slot, entry)| {
                        (
                            slot.clone(),
                            json!({"key": entry.key, "size": entry.size, "mtime": entry.mtime, "done": entry.done}),
                        )
                    })
                    .collect(),
            )
        });
        write_json(&footage_path(data), &value);
    }

    fn slot_entry(&self, data: &Path, slot: &str) -> Option<Sending> {
        self.footage_of(data, |slots| {
            slots
                .iter()
                .find(|(one, _)| one == slot)
                .map(|(_, entry)| entry.clone())
        })
    }

    /// Whether a script's file (its preview) is on its way up from here.
    pub fn footage_going(&self, data: &Path, id: &str, name: &str) -> bool {
        self.slot_entry(data, &slot_of(id, name)).is_some()
    }

    /// Where a script's footage file is on its way up from here, for a share's wait and the page.
    pub fn footage_state(&self, data: &Path, id: &str, name: &str) -> Value {
        let slot = slot_of(id, name);
        let Some(entry) = self.slot_entry(data, &slot) else {
            return json!({"state": "none"});
        };
        if entry.done {
            return json!({"state": "up", "total": entry.size});
        }
        let now_slot = self.footage_now.lock().clone();
        if now_slot.as_deref() == Some(slot.as_str()) {
            let (done, total) = self.footage_sent.lock().unwrap_or((0, entry.size));
            return json!({"state": "sending", "done": done, "total": total});
        }
        let now = now_ms();
        if let Some(waiting) = self
            .footage_wait
            .lock()
            .get(&slot)
            .filter(|wait| wait.until > now)
        {
            return json!({"state": "retrying", "total": entry.size, "at": waiting.until, "why": waiting.why.clone().unwrap_or_else(|| "it didn't get through".to_owned())});
        }
        let keys: Vec<String> = self.footage_of(data, |slots| {
            slots
                .iter()
                .filter(|(_, entry)| !entry.done)
                .map(|(slot, _)| slot.clone())
                .collect()
        });
        let at = keys.iter().position(|one| *one == slot).unwrap_or(0);
        let waits = self.footage_wait.lock();
        let before = keys
            .iter()
            .take(at)
            .filter(|one| Some(one.as_str()) != now_slot.as_deref())
            .filter(|one| waits.get(*one).is_none_or(|wait| wait.until <= now))
            .count();
        json!({"state": "queued", "total": entry.size, "ahead": before + usize::from(now_slot.is_some())})
    }
}

fn slot_of(id: &str, name: &str) -> String {
    format!("{id}/{name}")
}

fn name_of(slot: &str) -> (String, String) {
    match slot.split_once('/') {
        Some((id, name)) => (id.to_owned(), name.to_owned()),
        None => (slot.to_owned(), String::new()),
    }
}

/// Footage cleared from this Mac once the cloud held it, or left there by a pull: still the script's files in the
/// cloud.
pub fn purged_names(data: &Path, id: &str) -> Vec<String> {
    read_json(&storage_path(data))
        .and_then(|all| all.get(id).cloned())
        .and_then(|names| serde_json::from_value(names).ok())
        .unwrap_or_default()
}

pub fn left_in_cloud(data: &Path, id: &str, names: &[String]) {
    if names.is_empty() {
        return;
    }
    let mut all = read_json(&storage_path(data))
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    let mut had: Vec<String> = all
        .get(id)
        .and_then(|names| serde_json::from_value(names.clone()).ok())
        .unwrap_or_default();
    for name in names {
        if !had.contains(name) {
            had.push(name.clone());
        }
    }
    all.insert(id.to_owned(), json!(had));
    write_json(&storage_path(data), &Value::Object(all));
}

/// A file back on this Mac (a restore): no longer only in the cloud.
pub fn forget_purged(data: &Path, id: &str, name: &str) {
    let mut all = read_json(&storage_path(data))
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    let had: Vec<String> = all
        .get(id)
        .and_then(|names| serde_json::from_value(names.clone()).ok())
        .unwrap_or_default();
    if !had.iter().any(|one| one == name) {
        return;
    }
    let left: Vec<String> = had.into_iter().filter(|one| one != name).collect();
    all.insert(id.to_owned(), json!(left));
    write_json(&storage_path(data), &Value::Object(all));
}

fn deleting(data: &Path) -> Vec<String> {
    read_json(&deleting_path(data))
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

/// Scripts deleted on this Mac whose delete hasn't reached the cloud yet.
pub fn being_deleted(data: &Path) -> HashSet<String> {
    deleting(data).into_iter().collect()
}

/// A script deleted on this Mac: deleted from the cloud, and so from every other Mac, by the next round.
pub fn deleted(app: &App, data: &Path, id: &str) {
    let mut list = deleting(data);
    if !list.iter().any(|one| one == id) {
        list.push(id.to_owned());
        write_json(&deleting_path(data), &json!(list));
    }
    app.script.sync.sync_soon();
}

// ---- The relay ----

/// A call to Script mode's cloud routes (`/v1/cloud/scripts/<route>`).
pub async fn call(app: &App, route: &str, body: &Value) -> Result<Value, Problem> {
    app.relay
        .json(
            Method::POST,
            &format!("/v1/cloud/scripts/{route}"),
            Some(body),
            "Script mode's cloud",
            Duration::from_secs(120),
        )
        .await
        .map_err(|error| Problem::of_service(&error))
}

/// A Convex answer: its value, or its refusal's code and data.
pub enum Answer {
    Ok(Value),
    Refused { code: String, data: Value },
}

/// A `scripts:`, `reviews:` or `edit:` function's value; its refusal's code and data.
pub async fn convex(app: &App, kind: &str, path: &str, args: Value) -> Result<Answer, Problem> {
    let answer = call(
        app,
        "convex",
        &json!({"kind": kind, "path": path, "args": args}),
    )
    .await?;
    match answer.get("status").and_then(Value::as_str) {
        Some("success") => Ok(Answer::Ok(
            answer.get("value").cloned().unwrap_or(Value::Null),
        )),
        Some("error") => {
            let data = answer
                .get("errorData")
                .filter(|one| one.is_object())
                .cloned()
                .unwrap_or_else(|| json!({}));
            let code = text(&data, "code").to_owned();
            if code.is_empty() {
                let said = data
                    .get("message")
                    .and_then(Value::as_str)
                    .or_else(|| answer.get("errorMessage").and_then(Value::as_str))
                    .unwrap_or("unknown error");
                let said = said.rsplit("Uncaught ConvexError: ").next().unwrap_or(said);
                return Err(Problem::new(crate::cloud::readable(said)));
            }
            Ok(Answer::Refused { code, data })
        }
        _ => Err(Problem::new(format!(
            "The cloud's answer to {path} wasn't Convex's."
        ))),
    }
}

/// A presigned address for `key` (good for an hour).
pub async fn presign(app: &App, key: &str, method: &str) -> Result<String, Problem> {
    let answer = call(app, "r2/url", &json!({"key": key, "method": method})).await?;
    answer
        .get("url")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| Problem::new("The cloud gave no address for a file."))
}

async fn remove(app: &App, keys: &[String]) {
    for batch in keys.chunks(40) {
        let _ = call(app, "r2/delete", &json!({"keys": batch})).await;
    }
}

/// Deletes `keys` (script mode's own, under `SCRIPT_KEYS`) and everything under `prefix`: how many it deleted.
pub async fn remove_under(app: &App, prefix: &str, keys: &[String]) -> Result<usize, String> {
    if !prefix.starts_with(SCRIPT_KEYS) || !prefix.ends_with('/') {
        return Err(format!("not a prefix Script mode deletes under: {prefix}"));
    }
    let mut found: Vec<String> = keys
        .iter()
        .filter(|key| key.starts_with(SCRIPT_KEYS))
        .cloned()
        .collect();
    let mut cursor: Option<String> = None;
    for _ in 0..50 {
        let body = match &cursor {
            None => json!({"prefix": prefix}),
            Some(cursor) => json!({"prefix": prefix, "cursor": cursor}),
        };
        let answer = call(app, "r2/list", &body)
            .await
            .map_err(|problem| problem.message)?;
        for object in answer
            .get("objects")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
        {
            let key = text(object, "key");
            if key.starts_with(prefix) && !found.iter().any(|one| one == key) {
                found.push(key.to_owned());
            }
        }
        cursor = answer
            .get("cursor")
            .and_then(Value::as_str)
            .filter(|cursor| !cursor.is_empty())
            .map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    let mut count = 0;
    for batch in found.chunks(40) {
        match call(app, "r2/delete", &json!({"keys": batch})).await {
            Ok(_) => count += batch.len(),
            Err(problem) => diag::info(
                "script",
                &format!(
                    "deleting {} review files under {prefix}: {}; Repack's cleanup deletes them",
                    batch.len(),
                    problem.message
                ),
            ),
        }
    }
    Ok(count)
}

fn transfer_problem(error: &dyn std::fmt::Display, name: &str) -> Problem {
    Problem::offline(format!("{name} didn't get through ({error})."))
}

/// Uploads a file, its progress shown as it goes: one past the resumable size goes up as Edit's own footage does
/// (in parts, kept in a journal so a dropped line carries on).
async fn upload(
    app: &Arc<App>,
    script: &str,
    name: &str,
    path: &Path,
    key: &str,
    on_progress: Option<crate::cloud::Report>,
) -> Result<u64, Problem> {
    let size = std::fs::metadata(path)
        .map(|meta| meta.len())
        .map_err(|error| Problem::new(format!("{name}: {error}")))?;
    let sync = &app.script.sync;
    let shown: crate::cloud::Report = {
        let app = Arc::clone(app);
        let (script, name) = (script.to_owned(), name.to_owned());
        Arc::new(move |done: u64, total: u64| {
            *app.script.sync.sending.lock() = Some(
                json!({"script": script, "name": name, "up": true, "done": done.min(total), "total": total}),
            );
            if let Some(report) = &on_progress {
                report(done.min(total), total);
            }
        })
    };
    let result = if size < app.cloud.timing().resumable_from {
        async {
            let url = presign(app, key, "PUT").await?;
            let bytes = tokio::fs::read(path)
                .await
                .map_err(|error| Problem::new(format!("{name}: {error}")))?;
            let answer = app
                .relay
                .http()
                .put(&url)
                .header(header::CONTENT_LENGTH, size)
                .timeout(Duration::from_secs(600))
                .body(bytes)
                .send()
                .await
                .map_err(|error| transfer_problem(&error, name))?;
            if !answer.status().is_success() {
                return Err(Problem::new(format!(
                    "The cloud refused {name} ({}).",
                    answer.status().as_u16()
                )));
            }
            shown(size, size);
            Ok(size)
        }
        .await
    } else {
        app.cloud
            .upload_file(path, key, Some(Arc::clone(&shown)), None)
            .await
            .map(|()| size)
            .map_err(|error| {
                let temporary = error.temporary();
                Problem {
                    message: format!("{name} didn't get through ({}).", error.message()),
                    offline: temporary,
                    temporary,
                    gone: false,
                }
            })
    };
    *sync.sending.lock() = None;
    result
}

async fn upload_bytes(
    app: &App,
    key: &str,
    bytes: Vec<u8>,
    content_type: &str,
) -> Result<(), Problem> {
    let size = bytes.len() as u64;
    let name = key.rsplit('/').next().unwrap_or("file").to_owned();
    let url = presign(app, key, "PUT").await?;
    let answer = app
        .relay
        .http()
        .put(&url)
        .header(header::CONTENT_TYPE, content_type)
        .timeout(Duration::from_millis(
            (size / SLOW_BYTES_PER_MS).max(60_000),
        ))
        .body(bytes)
        .send()
        .await
        .map_err(|error| transfer_problem(&error, &name))?;
    if !answer.status().is_success() {
        return Err(Problem::new(format!(
            "The cloud refused {name} ({}).",
            answer.status().as_u16()
        )));
    }
    Ok(())
}

/// Puts a script's file at a key Script mode may write (a review's preview), its progress said as it goes.
pub async fn put_file(
    app: &Arc<App>,
    script: &str,
    key: &str,
    path: &Path,
    on_progress: Option<crate::cloud::Report>,
) -> Result<u64, Problem> {
    let name = path.file_name().map_or_else(
        || "file".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    upload(app, script, &name, path, key, on_progress).await
}

/// Puts bytes at a key Script mode may write.
pub async fn put_bytes(
    app: &App,
    key: &str,
    bytes: Vec<u8>,
    content_type: &str,
) -> Result<(), Problem> {
    upload_bytes(app, key, bytes, content_type).await
}

/// What's at a key, or `None` when nothing is: a minute to answer, then a minute for each chunk.
pub async fn get_bytes(app: &App, key: &str) -> Result<Option<Vec<u8>>, Problem> {
    let name = key.rsplit('/').next().unwrap_or("file").to_owned();
    let url = presign(app, key, "GET").await?;
    let answer = tokio::time::timeout(Duration::from_secs(60), app.relay.http().get(&url).send())
        .await
        .map_err(|_| transfer_problem(&"no data for a minute", &name))?
        .map_err(|error| transfer_problem(&error, &name))?;
    if answer.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !answer.status().is_success() {
        return Err(Problem::new(format!(
            "The cloud refused {name} ({}).",
            answer.status().as_u16()
        )));
    }
    let mut stream = answer.bytes_stream();
    let mut out = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_secs(60), stream.next()).await {
            Err(_) => return Err(transfer_problem(&"no data for a minute", &name)),
            Ok(None) => break,
            Ok(Some(Err(error))) => return Err(transfer_problem(&error, &name)),
            Ok(Some(Ok(chunk))) => out.extend_from_slice(&chunk),
        }
    }
    Ok(Some(out))
}

/// The size of what's at a key, or `None` when nothing is there.
pub async fn head(app: &App, key: &str) -> Result<Option<u64>, Problem> {
    let answer = call(app, "r2/head", &json!({"key": key})).await?;
    Ok(
        (answer.get("exists").and_then(Value::as_bool) == Some(true))
            .then(|| answer.get("size").and_then(Value::as_u64).unwrap_or(0)),
    )
}

/// Downloads a file beside its place, then moves it in whole: 60 s without a chunk aborts it.
async fn download(
    app: &App,
    script: &str,
    name: &str,
    key: &str,
    size: u64,
    path: &Path,
) -> Result<(), Problem> {
    let url = presign(app, key, "GET").await?;
    let answer = tokio::time::timeout(Duration::from_secs(60), app.relay.http().get(&url).send())
        .await
        .map_err(|_| transfer_problem(&"no data for a minute", name))?
        .map_err(|error| transfer_problem(&error, name))?;
    if answer.status() == StatusCode::NOT_FOUND {
        return Err(Problem::gone(format!("{name} isn't in the cloud.")));
    }
    if !answer.status().is_success() {
        return Err(Problem::new(format!(
            "The cloud refused {name} ({}).",
            answer.status().as_u16()
        )));
    }
    if let Some(parent) = path.parent() {
        let _ = tokio::fs::create_dir_all(parent).await;
    }
    // Different callers (opening, playback, and sync) can fetch one file
    // together. Never share a writer or expose a short body as a finished file.
    let _hold = crate::file_pins::pin([path]);
    let folder = path
        .parent()
        .ok_or_else(|| Problem::new("missing script folder"))?;
    let partial = tempfile::Builder::new()
        .prefix(".download-")
        .suffix(".partial")
        .tempfile_in(folder)
        .map_err(|e| Problem::new(e.to_string()))?;
    let (file, partial) = partial.into_parts();
    let mut out = tokio::fs::File::from_std(file);
    let mut stream = answer.bytes_stream();
    let mut done = 0_u64;
    let stopped = loop {
        match tokio::time::timeout(Duration::from_secs(60), stream.next()).await {
            Err(_) => break Some("no data for a minute".to_owned()),
            Ok(None) => break None,
            Ok(Some(Err(error))) => break Some(error.to_string()),
            Ok(Some(Ok(chunk))) => {
                if size > 0 && done.saturating_add(chunk.len() as u64) > size {
                    break Some("more bytes than the saved file".into());
                }
                if let Err(error) = out.write_all(&chunk).await {
                    break Some(error.to_string());
                }
                done += chunk.len() as u64;
                if name == "proxy.mp4" {
                    crate::playback::cut::progress(app, script, done, size);
                }

                set(
                    &mut app.script.sync.status.lock(),
                    "transfer",
                    json!({"script": script, "name": name, "up": false, "done": done, "total": size}),
                );
            }
        }
    };
    out.flush().await.map_err(|e| Problem::new(e.to_string()))?;
    drop(out);
    if let Some(why) = stopped {
        return Err(Problem::offline(format!(
            "{name} stopped coming down ({why})."
        )));
    }
    if (size > 0 && done != size) || (name == "proxy.mp4" && done == 0) {
        return Err(Problem::offline(format!(
            "{name} stopped at {done} of {size} bytes."
        )));
    }
    partial
        .persist(path)
        .map_err(|e| Problem::new(format!("{name}: {e}")))
}

/// A script's file (by its path in the folder) on this Mac, brought down from the cloud first when it was cleared
/// from here or made on another Mac.
pub async fn fetch_file(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    name: &str,
) -> Result<PathBuf, String> {
    fetch_checked(app, data, id, name)
        .await
        .map_err(|problem| problem.message)
}

pub(crate) async fn fetch_checked(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    name: &str,
) -> Result<PathBuf, Problem> {
    let dir = store::script_dir(data, id).map_err(|error| Problem::new(error.message))?;
    let path =
        inside(&dir, name).ok_or_else(|| Problem::new(format!("{name} isn't a script's file.")))?;
    if path.is_file() {
        return Ok(path);
    }
    let sync = &app.script.sync;
    let kept = sync
        .file_key(data, id, name)
        .filter(|kept| !kept.key.is_empty())
        .ok_or_else(|| {
            Problem::gone(format!(
                "This script's {name} isn't on this computer or in the cloud."
            ))
        })?;
    download(app, id, name, &kept.key, kept.size, &path).await?;
    // Its time as kept here now, so the next push sees it unchanged.
    let now = mtime(&path);
    sync.change_ledger(data, |ledger| {
        let file = ledger
            .scripts
            .get_mut(id)
            .and_then(|known| known.files.get_mut(name));
        match file {
            Some(file) if file.mtime != now => {
                file.mtime = now;
                ((), true)
            }
            _ => ((), false),
        }
    });
    forget_purged(data, id, name);
    Ok(path)
}

/// The address `key`'s bytes are read from, presigned once an hour.
async fn stream_url(app: &App, key: &str) -> Result<String, Problem> {
    let now = now_ms();
    if let Some((url, until)) = app.script.sync.signed_reads.lock().get(key) {
        if now < *until {
            return Ok(url.clone());
        }
    }
    let url = presign(app, key, "GET").await?;
    app.script
        .sync
        .signed_reads
        .lock()
        .insert(key.to_owned(), (url.clone(), now + 50 * 60_000));
    Ok(url)
}

/// The address a script's preview in the cloud is read from, or `None` when the cloud has none.
pub async fn preview_url(app: &App, data: &Path, id: &str) -> Option<String> {
    let kept = app.script.sync.file_key(data, id, "proxy.mp4")?;
    if kept.key.is_empty() {
        return None;
    }
    stream_url(app, &kept.key).await.ok()
}

/// A script's preview that's only in the cloud (another Mac made it), played from there a range at a time through
/// the shared block cache; `None` when the cloud has none.
pub async fn stream(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    range: Option<&str>,
) -> Option<Response> {
    let kept = app.script.sync.file_key(data, id, "proxy.mp4")?;
    let key = kept.key.clone();
    let sign: Sign = {
        let app = Arc::clone(app);
        let key = key.clone();
        Arc::new(move || {
            let app = Arc::clone(&app);
            let key = key.clone();
            Box::pin(async move {
                stream_url(&app, &key)
                    .await
                    .map_err(|problem| problem.message)
            })
        })
    };
    let source = Source {
        edge: sign,
        direct: None,
        missing: None,
        etag: None,
        current: None,
    };
    if let Some(served) = app.blocks.serve(&key, range, &source).await {
        return Some(served);
    }
    let url = stream_url(app, &key).await.ok()?;
    let mut ask = app.relay.http().get(&url);
    if let Some(range) = range {
        ask = ask.header(header::RANGE, range);
    }
    let answer = ask.send().await.ok()?;
    let mut response = Response::builder()
        .status(answer.status().as_u16())
        .header(header::CONTENT_TYPE, "video/mp4")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "no-store");
    for name in [header::CONTENT_LENGTH, header::CONTENT_RANGE, header::ETAG] {
        if let Some(value) = answer.headers().get(name.as_str()) {
            if let Ok(value) = HeaderValue::from_bytes(value.as_bytes()) {
                response = response.header(name, value);
            }
        }
    }
    response
        .body(axum::body::Body::from_stream(answer.bytes_stream()))
        .ok()
}

/// Who holds a script's lock from here: cloud_projects' holder.
pub fn lock_holder(app: &App) -> String {
    app.cloud_projects.holder().to_owned()
}

/// Who this Mac is, as commits name it.
fn holder(app: &App) -> String {
    display_name(&lock_holder(app)).chars().take(120).collect()
}

/// Brings script `id` down ahead of the rest of the pull, and says once it's here; `false` after `wait`.
pub async fn bring_first(app: &App, data: &Path, id: &str, wait: Duration) -> bool {
    let here = || store::script_dir(data, id).is_ok_and(|dir| dir.join("script.json").is_file());
    if here() {
        return true;
    }
    let sync = &app.script.sync;
    sync.wanted.lock().insert(id.to_owned());
    sync.sync_soon();
    let until = std::time::Instant::now() + wait;
    while !here() && std::time::Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    sync.wanted.lock().remove(id);
    here()
}

// ---- The loop ----

/// Starts syncing in the background, for as long as Edit runs: a round every tick, pulling every two minutes or
/// when asked; a round never overlaps the last, and one that fails is said and the next goes on.
pub fn start(app: &Arc<App>) {
    let sync = &app.script.sync;
    if sync.started.swap(true, Ordering::Relaxed) {
        return;
    }
    let weak = Arc::downgrade(app);
    // Dec 18: the Rust port left teammates' script changes waiting for the two-minute pull.
    let listener = weak.clone();
    let feed = crate::team_feed::on(
        app,
        "scripts",
        Arc::new(move || {
            if let Some(app) = listener.upgrade() {
                app.script.sync.sync_soon();
            }
        }),
    );
    tokio::spawn(async move {
        let _feed = feed;
        let mut last_pull = 0_u64;
        loop {
            let tick = match weak.upgrade() {
                Some(app) => app.script.sync.timing().tick_ms,
                None => return,
            };
            tokio::time::sleep(Duration::from_millis(tick)).await;
            let Some(app) = weak.upgrade() else {
                return;
            };
            if app.script.sync.stopped.load(Ordering::Relaxed) {
                return;
            }
            let timing = app.script.sync.timing();
            let asked = app.script.sync.pull_now.swap(false, Ordering::Relaxed);
            let pull = asked || now_ms().saturating_sub(last_pull) >= timing.pull_every_ms;
            if sync_round(&app, pull).await && pull {
                last_pull = now_ms();
            } else if asked {
                app.script.sync.sync_soon();
            }
        }
    });
}

/// One round as the loop runs it, its outcome kept in the status: whether it ran (the cloud on).
pub async fn sync_round(app: &Arc<App>, pull: bool) -> bool {
    let sync = &app.script.sync;
    if !app.relay.cloud_enabled() {
        let mut status = sync.status.lock();
        for (field, value) in [
            ("enabled", json!(false)),
            ("state", json!("off")),
            ("error", Value::Null),
            ("transfer", Value::Null),
        ] {
            set(&mut status, field, value);
        }
        return false;
    }
    set(&mut sync.status.lock(), "enabled", json!(true));
    let was = text(&sync.status.lock(), "state").to_owned();
    let data = store::data_dir(app.store.home());
    let ran = tick(app, &data, pull).await;
    let mut status = sync.status.lock();
    match ran {
        // A round that asked the cloud nothing can't say the cloud is back.
        Ok(_) if was == "offline" && !pull => {}
        Ok(waiting) => {
            if was == "offline" || was == "error" {
                diag::info("script", "the cloud: back in sync");
            }
            set(&mut status, "pending", json!(waiting));
            set(
                &mut status,
                "state",
                json!(if waiting > 0 { "syncing" } else { "synced" }),
            );
            set(&mut status, "error", Value::Null);
            set(&mut status, "transfer", Value::Null);
            set(&mut status, "lastSync", json!(now_ms()));
        }
        Err(problem) => {
            if status.get("error").and_then(Value::as_str) != Some(problem.message.as_str()) {
                let said = format!(
                    "the cloud: {}: {}",
                    if problem.offline {
                        "offline"
                    } else {
                        "sync stopped"
                    },
                    problem.message
                );
                if problem.offline {
                    diag::warn("script", &said);
                } else {
                    diag::error("script", &said);
                }
            }
            set(
                &mut status,
                "state",
                json!(if problem.offline { "offline" } else { "error" }),
            );
            set(&mut status, "error", json!(problem.message));
            set(&mut status, "transfer", Value::Null);
        }
    }
    true
}

/// One round, never two at once: deletions, then what came from other Macs, then what changed here. Answers how
/// many scripts still wait. A round that fails lets go of the ledger in hand.
pub async fn tick(app: &Arc<App>, data: &Path, pull: bool) -> Result<usize, Problem> {
    let _one = app.script.sync.rounds.lock().await;
    let ran = round(app, data, pull).await;
    if ran.is_err() {
        *app.script.sync.ledger.lock() = None;
    }
    ran
}

/// One script found changed here: what a push sends.
struct Changed {
    id: String,
    dir: PathBuf,
    script: Value,
    body: Vec<u8>,
    known: Option<Known>,
    files: BTreeMap<String, Kept>,
}

async fn round(app: &Arc<App>, data: &Path, pull: bool) -> Result<usize, Problem> {
    let sync = &app.script.sync;
    let mut waiting = 0_usize;
    for id in deleting(data) {
        let answer = match convex(
            app,
            "mutation",
            "scripts:deleteScript",
            json!({"scriptId": id, "holder": holder(app)}),
        )
        .await
        {
            Ok(answer) => answer,
            Err(problem) if problem.offline => return Err(problem),
            Err(_) => {
                waiting += 1;
                continue;
            }
        };
        let Answer::Ok(value) = answer else {
            continue;
        };
        let keys: Vec<String> = value
            .get("keys")
            .and_then(Value::as_array)
            .map(|keys| {
                keys.iter()
                    .filter_map(|key| key.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        remove(app, &keys).await;
        sync.change_ledger(data, |ledger| ((), ledger.scripts.remove(&id).is_some()));
        let left: Vec<String> = deleting(data)
            .into_iter()
            .filter(|one| *one != id)
            .collect();
        write_json(&deleting_path(data), &json!(left));
    }
    let gone = deleting(data);
    let holder_label = lock_holder(app);
    // Renewals first: a lease never waits behind pulls, pushes or footage.
    locks::renewals(app, &holder_label).await;
    if pull {
        let rows = cloud_scripts(app, data).await?;
        let listed_live: Vec<&Value> = rows
            .iter()
            .filter(|row| row.get("deletedAt").is_none_or(Value::is_null))
            .collect();
        {
            let mut status = sync.status.lock();
            set(&mut status, "scripts", json!(listed_live.len()));
        }
        *sync.live.lock() = Some(
            listed_live
                .iter()
                .map(|row| scalar(row.get("scriptId")))
                .collect(),
        );
        archive::keep_states(data, &rows);
        let by_id: HashMap<String, Value> = rows
            .iter()
            .map(|row| (scalar(row.get("scriptId")), row.clone()))
            .collect();
        let mut pulled: HashSet<String> = HashSet::new();
        let mut queue: std::collections::VecDeque<Value> = rows.into_iter().collect();
        loop {
            // One asked for meanwhile (`bring_first`) goes before the next in the list.
            let asked = sync
                .wanted
                .lock()
                .iter()
                .find(|one| !pulled.contains(*one) && by_id.contains_key(*one))
                .cloned();
            let row = match asked {
                Some(asked) => by_id.get(&asked).cloned(),
                None => queue.pop_front(),
            };
            let Some(row) = row else {
                break;
            };
            let id = scalar(row.get("scriptId"));
            if !pulled.insert(id.clone()) || gone.contains(&id) {
                continue;
            }
            // A confirmed missing object must not stall every subsequent sync.
            // A new revision, replacement key, explicit open or local recovery
            // bypasses the cooldown. Keep unresolved scripts in the pending count.
            if sync
                .missing_bodies
                .lock()
                .get(&id)
                .is_some_and(|(rev, key, until)| {
                    *until > now_ms()
                        && *rev == num(&row, "rev") as i64
                        && *key == scalar(row.get("bodyKey"))
                        && row.get("deletedAt").is_none_or(Value::is_null)
                })
                && !sync.wanted.lock().contains(&id)
                && !store::script_dir(data, &id).is_ok_and(|dir| dir.join("script.json").is_file())
            {
                waiting += 1;
                continue;
            }
            sync.missing_bodies.lock().remove(&id);
            let before = sync.with_ledger(data, |ledger| ledger.entry_of(&id));
            let outcome = pull_one(app, data, row.clone(), 0).await;
            if let Err(problem) = outcome {
                if problem.offline {
                    return Err(problem);
                }
                diag::warn(
                    "script",
                    &format!(
                        "the cloud: {} didn't come down: {}",
                        row.get("title").and_then(Value::as_str).unwrap_or(&id),
                        problem.message
                    ),
                );
                waiting += 1;
            }
            // Saved only when this row changed what the ledger holds.
            sync.change_ledger(data, |ledger| ((), ledger.entry_of(&id) != before));
        }
    }
    // What changed here, found first so the count of what's left can be shown.
    let found = {
        let app = Arc::clone(app);
        let data = data.to_path_buf();
        tokio::task::spawn_blocking(move || changed_here(&app, &data))
            .await
            .map_err(|error| Problem::new(format!("a sync round crashed ({error})")))?
    };
    let (changed, still) = found;
    waiting += still;
    let mut left = changed.len();
    let mut refusal: Option<Problem> = None;
    let unpushed: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(
        changed.iter().map(|one| one.id.clone()).collect(),
    ));
    for one in changed {
        {
            let mut status = sync.status.lock();
            set(&mut status, "state", json!("syncing"));
            set(&mut status, "pending", json!(left + waiting));
        }
        // Someone else's (another computer holds the lock): left, and their version comes down.
        if !locks::may_push(app, &one.id, &holder_label).await {
            waiting += 1;
            left = left.saturating_sub(1);
            continue;
        }
        let title = text(&one.script, "title").to_owned();
        match push(app, data, &one).await {
            Ok(Pushed::Overtaken) => {
                // Another Mac saved it first: theirs comes down, then this waits a little longer each time.
                let mut backoff = sync.backoff.lock();
                let wait = (backoff.get(&one.id).map_or(BACKOFF_FIRST / 4, |was| was.1) * 2)
                    .min(BACKOFF_MAX);
                backoff.insert(one.id.clone(), (now_ms() + wait, wait));
                waiting += 1;
                sync.sync_soon();
            }
            Ok(Pushed::Landed(known)) => {
                sync.backoff.lock().remove(&one.id);
                sync.refusals.lock().remove(&one.id);
                let files = known.files.clone();
                sync.change_ledger(data, |ledger| {
                    ledger.scripts.insert(one.id.clone(), known);
                    ((), true)
                });
                footage_committed(sync, data, &one.id, &files);
                unpushed.lock().remove(&one.id);
                app.script.locks.pushed(&one.id);
            }
            Err(problem) => {
                if problem.offline {
                    return Err(problem);
                }
                if problem.temporary {
                    sync.backoff.lock().insert(
                        one.id.clone(),
                        (now_ms() + BACKOFF_FIRST / 2, BACKOFF_FIRST / 2),
                    );
                    diag::warn(
                        "script",
                        &format!(
                            "{}: the cloud failed for a moment ({}); trying again soon",
                            named(&one.id, &title),
                            problem.message
                        ),
                    );
                    waiting += 1;
                    left = left.saturating_sub(1);
                    continue;
                }
                let wait = {
                    let mut backoff = sync.backoff.lock();
                    let wait = (backoff.get(&one.id).map_or(BACKOFF_FIRST / 2, |was| was.1) * 2)
                        .min(BACKOFF_MAX);
                    backoff.insert(one.id.clone(), (now_ms() + wait, wait));
                    wait
                };
                sync.refusals
                    .lock()
                    .insert(one.id.clone(), problem.message.clone());
                diag::warn(
                    "script",
                    &format!(
                        "{}: couldn't save to the cloud ({}); trying again in {} s",
                        named(&one.id, &title),
                        problem.message,
                        wait / 1000
                    ),
                );
                waiting += 1;
                if refusal.is_none() {
                    refusal = Some(Problem::new(format!(
                        "{title} couldn't be saved to the cloud: {}",
                        problem.message
                    )));
                }
            }
        }
        left = left.saturating_sub(1);
    }
    // Footage still going up keeps the sync "syncing"; its lane runs beside the rounds, never inside one.
    waiting += sync.footage_of(data, |slots| {
        slots.iter().filter(|(_, entry)| !entry.done).count()
    });
    send_footage(app, data);
    // The locks: taken for what's open or worked on here, renewed, let go once nobody here needs them. Footage on
    // its way up is a change not pushed yet.
    let coming: HashSet<String> = sync.footage_of(data, |slots| {
        slots.iter().map(|(slot, _)| name_of(slot).0).collect()
    });
    let changed = move |id: &str| unpushed.lock().contains(id) || coming.contains(id);
    locks::round(app, &holder_label, &changed).await;
    match refusal {
        Some(problem) => Err(problem),
        None => Ok(waiting),
    }
}

/// A script as the log names it: its title and the start of its id.
pub fn named(id: &str, title: &str) -> String {
    let short: String = id.chars().take(8).collect();
    if title.is_empty() {
        short
    } else {
        format!("\"{title}\" ({short})")
    }
}

fn scalar(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

/// Every script here that changed since the cloud last had it, and how many wait (importing, settling).
fn changed_here(app: &Arc<App>, data: &Path) -> (Vec<Changed>, usize) {
    let sync = &app.script.sync;
    let timing = sync.timing();
    let mut waiting = 0;
    let mut changed = Vec::new();
    let mut ids = store::ids(data);
    ids.sort();
    // Footage of a script no longer here has nothing to go up.
    let present: HashSet<&String> = ids.iter().collect();
    let now_slot = sync.footage_now.lock().clone();
    let stale: Vec<String> = sync.footage_of(data, |slots| {
        slots
            .iter()
            .map(|(slot, _)| slot.clone())
            .filter(|slot| !present.contains(&name_of(slot).0) && Some(slot) != now_slot.as_ref())
            .collect()
    });
    for slot in stale {
        retire(app, data, &slot);
    }
    let cleared = read_json(&storage_path(data))
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    for id in ids {
        let until = sync.backoff.lock().get(&id).map_or(0, |was| was.0);
        let busy = app.script.working(&id);
        // Worked on here: its lock is taken and kept meanwhile; pushed once done.
        if busy {
            app.script.locks.touch(&id);
        }
        if busy
            || until > now_ms()
            || archive::archived(data, &id)
            || sync.unkept_deletes.lock().contains(&id)
        {
            continue;
        }
        let Ok(dir) = store::script_dir(data, &id) else {
            continue;
        };
        let Some(facts) = sync.body_facts(&dir.join("script.json")) else {
            continue;
        };
        if !facts.readable {
            continue;
        }
        if facts.status == "processing"
            || (now_ms() as f64) - facts.updated_at < timing.settle_ms as f64
        {
            waiting += 1;
            continue;
        }
        let known = sync.known(data, &id);
        let mut files = local_files(&dir, &facts.original_path);
        let purged: HashSet<String> = cleared
            .get(&id)
            .and_then(|names| serde_json::from_value::<Vec<String>>(names.clone()).ok())
            .unwrap_or_default()
            .into_iter()
            .collect();
        carry_cloud_files(
            &dir,
            &mut files,
            &known
                .as_ref()
                .map(|known| known.files.clone())
                .unwrap_or_default(),
            &purged,
            &super::archive::gone(data, &id),
        );
        // Its words go now; footage that changed goes up beside the rounds and is named once it's there.
        footage_first(app, data, &id, &mut files, known.as_ref());
        if let Some(known) = &known {
            if known.body == facts.hash
                && same_files(&known.files, &files)
                && known.summary.unwrap_or(0) >= SUMMARY_VERSION
            {
                continue;
            }
        }
        let Ok(body) = std::fs::read(dir.join("script.json")) else {
            continue;
        };
        let Some(script) = parsed(&body) else {
            continue;
        };
        if text(&script, "status") == "processing" {
            waiting += 1;
            continue;
        }
        changed.push(Changed {
            id,
            dir,
            script,
            body,
            known,
            files,
        });
    }
    (changed, waiting)
}

fn same_files(known: &BTreeMap<String, Kept>, here: &BTreeMap<String, Kept>) -> bool {
    known.len() == here.len()
        && here.iter().all(|(name, file)| {
            known
                .get(name)
                .is_some_and(|had| had.size == file.size && had.mtime == file.mtime)
        })
}

fn shared_files(dir: &Path) -> HashSet<String> {
    read_json(&dir.join("edit-shared.json"))
        .and_then(|value| value.as_array().cloned())
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.get("file").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Every file of a script but its body, by its path inside the folder. A joined case's recordings, and any original
/// in Edit's originals (`edit-shared.json`), are left out, as is a build's state and the clips older scripts
/// downloaded (`footage/`).
pub fn local_files(dir: &Path, original_path: &str) -> BTreeMap<String, Kept> {
    let shared = shared_files(dir);
    let mut found = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(at) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&at) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if store::in_the_making(&name) {
                continue;
            }
            let path = at.join(&name);
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                // A recording's preview pieces, joined into the preview and deleted.
                if at == dir && name == "pieces" {
                    continue;
                }
                stack.push(path);
                continue;
            }
            let Ok(relative) = path.strip_prefix(dir) else {
                continue;
            };
            let relative = relative
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            if relative == "script.json"
                || relative == "build.json"
                || relative.starts_with("footage/")
            {
                continue;
            }
            let recording = (relative.starts_with("drive/")
                || relative.starts_with("compilation/"))
                && !relative.ends_with(".json");
            if recording && path.to_string_lossy() != original_path {
                continue;
            }
            if shared.contains(&relative) {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            found.insert(
                relative,
                Kept {
                    key: String::new(),
                    size: meta.len(),
                    mtime: mtime_of(&meta),
                },
            );
        }
    }
    found
}

fn pieces(name: &str) -> bool {
    name.starts_with("pieces/") || name.contains("/pieces/")
}

/// A cloud file a push must still name when this Mac doesn't have it: leaving it out deletes it from R2.
fn held_in_cloud(name: &str, purged: &HashSet<String>, shared: &HashSet<String>) -> bool {
    if purged.contains(name) {
        return true;
    }
    (storage::is_footage(name) || pieces(name)) && !shared.contains(name)
}

/// Copies cloud files this Mac doesn't have into `files`, so the commit still names them: but for one an archive
/// deleted from the cloud that never came back (`gone`, by its dead key), which the commit drops.
fn carry_cloud_files(
    dir: &Path,
    files: &mut BTreeMap<String, Kept>,
    cloud: &BTreeMap<String, Kept>,
    purged: &HashSet<String>,
    gone: &HashMap<String, String>,
) {
    let shared = shared_files(dir);
    for (name, kept) in cloud {
        if files.contains_key(name) || kept.key.is_empty() || gone.get(name) == Some(&kept.key) {
            continue;
        }
        if inside(dir, name).is_some_and(|path| path.is_file()) {
            continue;
        }
        if !held_in_cloud(name, purged, &shared) {
            continue;
        }
        files.insert(name.clone(), kept.clone());
    }
}

/// What goes up beside the rounds rather than in one: footage, and any file big enough to hold a round up.
fn goes_beside(app: &App, name: &str, size: u64) -> bool {
    storage::is_footage(name) || size >= app.cloud.timing().resumable_from
}

/// Whether `key` is named by a revision this Mac committed, or one it sent whose answer hasn't come.
fn committed(sync: &Sync, data: &Path, id: &str, key: &str) -> bool {
    sync.with_ledger(data, |ledger| {
        let named = |files: Option<&BTreeMap<String, Kept>>| {
            files.is_some_and(|files| files.values().any(|file| file.key == key))
        };
        named(ledger.scripts.get(id).map(|known| &known.files))
            || named(
                ledger
                    .attempts
                    .as_ref()
                    .and_then(|all| all.get(id))
                    .map(|attempt| &attempt.known.files),
            )
    })
}

/// Lets go of a slot: its parts or its object in the cloud too, unless a commit names it.
fn retire(app: &Arc<App>, data: &Path, slot: &str) {
    let sync = &app.script.sync;
    let entry = sync.footage_of(data, |slots| {
        let at = slots.iter().position(|(one, _)| one == slot)?;
        Some(slots.remove(at).1)
    });
    let Some(entry) = entry else {
        return;
    };
    sync.save_footage(data);
    sync.footage_wait.lock().remove(slot);
    let (id, _) = name_of(slot);
    if committed(sync, data, &id, &entry.key) {
        return;
    }
    if entry.done {
        let app = Arc::clone(app);
        tokio::runtime::Handle::try_current()
            .map(|handle| {
                handle.spawn(async move { remove(&app, &[entry.key]).await });
            })
            .ok();
    }
}

/// A script's files as a round commits them now: its footage that changed here and isn't all up yet is queued to go
/// up beside the rounds, and named as the cloud has it meanwhile; footage that's up is named at its key.
fn footage_first(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    files: &mut BTreeMap<String, Kept>,
    known: Option<&Known>,
) {
    let sync = &app.script.sync;
    let now_slot = sync.footage_now.lock().clone();
    let mut changed = false;
    let mut here: HashSet<String> = HashSet::new();
    let names: Vec<(String, Kept)> = files
        .iter()
        .map(|(name, kept)| (name.clone(), kept.clone()))
        .collect();
    for (name, local) in names {
        if !local.key.is_empty() || !goes_beside(app, &name, local.size) {
            continue;
        }
        let slot = slot_of(id, &name);
        here.insert(slot.clone());
        let previous = known.and_then(|known| known.files.get(&name)).cloned();
        let mut entry = sync.slot_entry(data, &slot);
        let is_now = now_slot.as_deref() == Some(slot.as_str());
        // Unchanged since the cloud's revision: nothing to send.
        if let Some(previous) = previous.as_ref().filter(|previous| {
            !previous.key.is_empty() && previous.size == local.size && previous.mtime == local.mtime
        }) {
            let _ = previous;
            if entry.is_some() && !is_now {
                retire(app, data, &slot);
            }
            continue;
        }
        let same = entry
            .as_ref()
            .is_some_and(|entry| entry.size == local.size && entry.mtime == local.mtime);
        if entry.is_some() && !same && !is_now {
            retire(app, data, &slot);
            entry = None;
        }
        if let Some(entry) = entry.as_ref().filter(|entry| same && entry.done) {
            files.insert(
                name.clone(),
                Kept {
                    key: entry.key.clone(),
                    size: local.size,
                    mtime: local.mtime,
                },
            );
            continue;
        }
        if entry.is_none() {
            let key = format!("{SCRIPT_KEYS}scripts/{id}/files/u-{}/{name}", new_id());
            sync.footage_of(data, |slots| {
                slots.push((
                    slot.clone(),
                    Sending {
                        key,
                        size: local.size,
                        mtime: local.mtime,
                        done: false,
                    },
                ));
            });
            changed = true;
        }
        match previous.filter(|previous| !previous.key.is_empty()) {
            Some(previous) => {
                files.insert(name, previous);
            }
            None => {
                files.remove(&name);
            }
        }
    }
    // A file no longer here (deleted, or replaced by a pull) has nothing to go up.
    let gone: Vec<String> = sync.footage_of(data, |slots| {
        slots
            .iter()
            .map(|(slot, _)| slot.clone())
            .filter(|slot| {
                slot.starts_with(&format!("{id}/"))
                    && !here.contains(slot)
                    && Some(slot) != now_slot.as_ref()
            })
            .collect()
    });
    for slot in gone {
        retire(app, data, &slot);
    }
    if changed {
        sync.save_footage(data);
    }
}

/// A slot's file as it is now, or `None` when it's gone.
fn file_now(data: &Path, slot: &str) -> Option<(PathBuf, u64, u64)> {
    let (id, name) = name_of(slot);
    let dir = store::script_dir(data, &id).ok()?;
    let path = inside(&dir, &name)?;
    let meta = std::fs::metadata(&path)
        .ok()
        .filter(std::fs::Metadata::is_file)?;
    Some((path, meta.len(), mtime_of(&meta)))
}

/// Starts the footage lane when it isn't running and something is ready to go.
pub fn send_footage(app: &Arc<App>, data: &Path) {
    let sync = &app.script.sync;
    if sync.lane.swap(true, Ordering::AcqRel) {
        return;
    }
    let app = Arc::clone(app);
    let data = data.to_path_buf();
    tokio::spawn(async move {
        footage_run(&app, &data).await;
        app.script.sync.lane.store(false, Ordering::Release);
    });
}

/// The footage lane's run to its end (tests: a round queues it, this sends it).
pub async fn footage_for_tests(app: &Arc<App>, data: &Path) {
    while app.script.sync.lane.load(Ordering::Acquire) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    if !app.script.sync.lane.swap(true, Ordering::AcqRel) {
        footage_run(app, data).await;
        app.script.sync.lane.store(false, Ordering::Release);
    }
}

async fn footage_run(app: &Arc<App>, data: &Path) {
    loop {
        if !app.relay.cloud_enabled() {
            return;
        }
        let sync = &app.script.sync;
        let now = now_ms();
        let next = {
            let waits = sync.footage_wait.lock().clone();
            sync.footage_of(data, |slots| {
                slots
                    .iter()
                    .find(|(slot, entry)| {
                        !entry.done && waits.get(slot).is_none_or(|wait| wait.until <= now)
                    })
                    .cloned()
            })
        };
        let Some((slot, entry)) = next else {
            return;
        };
        footage_one(app, data, &slot, &entry).await;
    }
}

/// Sends one slot's file: done, waiting after a failure, or let go when the file changed or went.
async fn footage_one(app: &Arc<App>, data: &Path, slot: &str, entry: &Sending) {
    let sync = &app.script.sync;
    let (id, name) = name_of(slot);
    let file = file_now(data, slot);
    let Some((path, _, _)) = file
        .clone()
        .filter(|(_, size, mtime)| *size == entry.size && *mtime == entry.mtime)
        .filter(|_| store::id_ok(&id) && !archive::archived(data, &id))
    else {
        retire(app, data, slot);
        return;
    };
    // Someone else's (another computer holds its lock): its footage waits with its words.
    if !locks::may_push(app, &id, &lock_holder(app)).await {
        sync.footage_wait.lock().insert(
            slot.to_owned(),
            Wait {
                until: now_ms() + BACKOFF_FIRST,
                wait: BACKOFF_FIRST,
                why: Some("another computer is working on this script".to_owned()),
            },
        );
        return;
    }
    *sync.footage_now.lock() = Some(slot.to_owned());
    *sync.footage_sent.lock() = Some((0, entry.size));
    let began = now_ms();
    let report: crate::cloud::Report = {
        let app = Arc::clone(app);
        Arc::new(move |done, total| {
            *app.script.sync.footage_sent.lock() = Some((done, total));
        })
    };
    let sent = upload(app, &id, &name, &path, &entry.key, Some(report)).await;
    *sync.footage_now.lock() = None;
    *sync.footage_sent.lock() = None;
    if let Err(problem) = sent {
        if sync.slot_entry(data, slot).as_ref() == Some(entry) {
            let first = if problem.temporary {
                BACKOFF_FIRST
            } else {
                BACKOFF_FIRST * 4
            };
            let mut waits = sync.footage_wait.lock();
            let wait =
                waits
                    .get(slot)
                    .map_or(first, |was| was.wait * 2)
                    .min(if problem.temporary {
                        600_000
                    } else {
                        BACKOFF_MAX
                    });
            waits.insert(
                slot.to_owned(),
                Wait {
                    until: now_ms() + wait,
                    wait,
                    why: Some(problem.message.clone()),
                },
            );
            diag::warn(
                "script",
                &format!(
                    "{}: {name} didn't get to the cloud ({}); trying again in {} s, from the parts already up",
                    named(&id, ""),
                    problem.message,
                    wait / 1000
                ),
            );
        }
        return;
    }
    let after = file_now(data, slot);
    let still = sync.slot_entry(data, slot).as_ref() == Some(entry);
    if !still || after.is_none_or(|(_, size, mtime)| size != entry.size || mtime != entry.mtime) {
        if still {
            retire(app, data, slot);
        } else if !committed(sync, data, &id, &entry.key) {
            remove(app, std::slice::from_ref(&entry.key)).await;
        }
        return;
    }
    sync.footage_of(data, |slots| {
        if let Some((_, one)) = slots.iter_mut().find(|(one, _)| one == slot) {
            one.done = true;
        }
    });
    sync.footage_wait.lock().remove(slot);
    sync.save_footage(data);
    diag::info(
        "script",
        &format!(
            "{}: {name} ({} MB) is in the cloud in {} s; its next save names it",
            named(&id, ""),
            entry.size / 1_000_000,
            now_ms().saturating_sub(began) / 1000
        ),
    );
    sync.sync_soon();
}

/// A commit landed: the footage it names is the script's now, no longer on its way.
fn footage_committed(sync: &Sync, data: &Path, id: &str, files: &BTreeMap<String, Kept>) {
    let changed = sync.footage_of(data, |slots| {
        let before = slots.len();
        slots.retain(|(slot, entry)| {
            let (of, name) = name_of(slot);
            !(of == id && entry.done && files.get(&name).is_some_and(|file| file.key == entry.key))
        });
        slots.len() != before
    });
    if changed {
        sync.save_footage(data);
    }
}

/// Queues one of a script's footage files (its preview) to go up now, without waiting for a round to reach it.
/// False when nothing will send it: no cloud, no such file, or the cloud has this one already.
pub fn send_now(app: &Arc<App>, data: &Path, id: &str, name: &str) -> bool {
    if !app.relay.cloud_enabled() || !store::id_ok(id) || archive::archived(data, id) {
        return false;
    }
    let sync = &app.script.sync;
    let slot = slot_of(id, name);
    let Some((_, size, mtime)) = file_now(data, &slot) else {
        return false;
    };
    if sync.file_key(data, id, name).is_some_and(|previous| {
        !previous.key.is_empty() && previous.size == size && previous.mtime == mtime
    }) {
        return false;
    }
    let is_now = sync.footage_now.lock().as_deref() == Some(slot.as_str());
    if let Some(entry) = sync.slot_entry(data, &slot) {
        if (entry.size != size || entry.mtime != mtime) && !is_now {
            retire(app, data, &slot);
        }
    }
    if sync.slot_entry(data, &slot).is_none() {
        let key = format!("{SCRIPT_KEYS}scripts/{id}/files/u-{}/{name}", new_id());
        sync.footage_of(data, |slots| {
            slots.push((
                slot.clone(),
                Sending {
                    key,
                    size,
                    mtime,
                    done: false,
                },
            ));
        });
        sync.save_footage(data);
    }
    send_footage(app, data);
    true
}

// ---- What's in the cloud: what changed since the last round ----

async fn script_changes(app: &App, since: Option<f64>) -> Result<Option<Value>, Problem> {
    let args = since.map_or_else(|| json!({}), |since| json!({"since": since}));
    match convex(app, "query", "scripts:scriptChanges", args).await {
        Ok(Answer::Ok(value)) => Ok(Some(value).filter(|value| {
            value.get("full").and_then(Value::as_bool).is_some()
                && value.get("cursor").and_then(Value::as_f64).is_some()
                && value.get("scripts").and_then(Value::as_array).is_some()
        })),
        Ok(Answer::Refused { .. }) => Ok(None),
        Err(problem) if problem.offline || problem.temporary => Err(problem),
        Err(_) => Ok(None),
    }
}

/// Every script in the cloud, newest first, as `listScripts` gives them: put together from what changed since the
/// last pull.
pub(crate) async fn cloud_scripts(app: &App, data: &Path) -> Result<Vec<Value>, Problem> {
    let sync = &app.script.sync;
    // Changing visibility also invalidates unchanged scripts in the incremental list.
    let who = app.store.signed.snapshot();
    let mut perms = who
        .granted
        .as_ref()
        .map(|given| given.iter().collect::<Vec<_>>());
    if let Some(perms) = &mut perms {
        perms.sort_unstable();
    }
    let whose = format!(
        "{}\n{}\n{}\n{perms:?}",
        data.display(),
        app.relay.url(),
        who.creator.map(|creator| creator.sub).unwrap_or_default()
    );
    let now = now_ms();
    let unknown_until = sync.listing.lock().changes_unknown_until;
    if now >= unknown_until {
        let since = sync
            .listing
            .lock()
            .kept
            .as_ref()
            .and_then(|(who, _, cursor, full_at)| {
                (*who == whose && now.saturating_sub(*full_at) < FULL_EVERY_MS).then_some(*cursor)
            });
        if let Some(answer) = script_changes(app, since).await? {
            let full = answer.get("full").and_then(Value::as_bool) == Some(true);
            let cursor = num(&answer, "cursor");
            let mut listing = sync.listing.lock();
            if since.is_none() || full || listing.kept.is_none() {
                listing.kept = Some((whose.clone(), BTreeMap::new(), cursor, now));
            }
            if let Some((_, rows, kept_cursor, _)) = listing.kept.as_mut() {
                // Two lists asked at once: an answer older than one already kept changes nothing.
                if cursor >= *kept_cursor {
                    for row in answer
                        .get("scripts")
                        .and_then(Value::as_array)
                        .map_or(&[][..], Vec::as_slice)
                    {
                        if let Some(id) = row.get("scriptId").and_then(Value::as_str) {
                            rows.insert(id.to_owned(), row.clone());
                        }
                    }
                    for id in answer
                        .get("gone")
                        .and_then(Value::as_array)
                        .map_or(&[][..], Vec::as_slice)
                    {
                        if let Some(id) = id.as_str() {
                            rows.remove(id);
                        }
                    }
                    *kept_cursor = cursor;
                }
            }
            let how = if since.is_none() || full {
                "full"
            } else {
                "changes"
            };
            listing.pulls.push(how.to_owned());
            if listing.pulls.len() > 20 {
                listing.pulls.remove(0);
            }
            let mut rows: Vec<Value> = listing
                .kept
                .as_ref()
                .map(|(_, rows, _, _)| rows.values().cloned().collect())
                .unwrap_or_default();
            rows.sort_by(|a, b| num(b, "updatedAt").total_cmp(&num(a, "updatedAt")));
            return Ok(rows);
        }
        sync.listing.lock().changes_unknown_until = now + CHANGES_AGAIN_MS;
    }
    {
        let mut listing = sync.listing.lock();
        listing.kept = None;
        listing.pulls.push("list".to_owned());
        if listing.pulls.len() > 20 {
            listing.pulls.remove(0);
        }
    }
    match convex(app, "query", "scripts:listScripts", json!({})).await? {
        Answer::Ok(Value::Array(rows)) => Ok(rows),
        Answer::Ok(_) => Ok(Vec::new()),
        Answer::Refused { code, .. } => Err(Problem::new(format!(
            "The cloud refused to list scripts ({code})."
        ))),
    }
}

// ---- Which copy wins ----

/// What a pull knows before it acts.
#[derive(Clone, Debug)]
pub struct PullSeen {
    pub deleted: bool,
    pub known_rev: Option<i64>,
    pub rev: i64,
    /// This Mac's body: `same` (the cloud's), `changed` (since the last sync), `built`, `unfinished`.
    pub here: Option<(bool, bool, bool, bool)>,
    /// The cloud's body: not fetched yet (`None`), missing (`Some(None)`), or whether it's built.
    pub theirs: Option<Option<bool>>,
    pub copied_rev: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PullDecision {
    Delete { keep_ours: bool },
    Skip,
    Fetch,
    KeepOurs { theirs_missing: bool },
    Fail,
    Take { keep_ours: bool, why: &'static str },
}

/// What a pull does with what it knows (cloud.ts `decidePull`): work changed here is never lost, a built script is
/// never replaced by an unbuilt one, an older or equal revision is never taken.
pub fn decide_pull(seen: &PullSeen) -> PullDecision {
    if seen.deleted {
        return PullDecision::Delete {
            keep_ours: seen.here.is_some_and(|(_, changed, _, _)| changed),
        };
    }
    if seen.known_rev.is_some_and(|known| known >= seen.rev) {
        return PullDecision::Skip;
    }
    let Some(theirs) = seen.theirs else {
        return PullDecision::Fetch;
    };
    let Some(theirs_built) = theirs else {
        return if seen.here.is_some() {
            PullDecision::KeepOurs {
                theirs_missing: true,
            }
        } else {
            PullDecision::Fail
        };
    };
    let Some((same, changed, built, unfinished)) = seen.here else {
        return PullDecision::Take {
            keep_ours: false,
            why: "plain",
        };
    };
    if same || !changed {
        return PullDecision::Take {
            keep_ours: false,
            why: "plain",
        };
    }
    if built && !theirs_built {
        return PullDecision::KeepOurs {
            theirs_missing: false,
        };
    }
    if unfinished {
        return PullDecision::Take {
            keep_ours: false,
            why: "ours-unfinished",
        };
    }
    if seen.copied_rev == Some(seen.rev) {
        return PullDecision::Take {
            keep_ours: false,
            why: "copy-kept-already",
        };
    }
    PullDecision::Take {
        keep_ours: true,
        why: "conflict",
    }
}

/// The cloud's row of `id` as it is now, when the script was saved again since `row` was listed (or deleted).
async fn saved_since(app: &App, id: &str, row: &Value) -> Result<Option<Value>, Problem> {
    let listed = match convex(app, "query", "scripts:getScript", json!({"scriptId": id})).await {
        Ok(Answer::Ok(value)) => value,
        Ok(Answer::Refused { .. }) => return Ok(None),
        Err(problem) if problem.offline => return Err(problem),
        Err(_) => return Ok(None),
    };
    if !listed.is_object() {
        return Ok(None);
    }
    if num(&listed, "rev") <= num(row, "rev") && listed.get("deletedAt").is_none_or(Value::is_null)
    {
        return Ok(None);
    }
    let mut merged = row.clone();
    if let (Some(fields), Some(now)) = (merged.as_object_mut(), listed.as_object()) {
        for (name, value) in now {
            fields.insert(name.clone(), value.clone());
        }
        fields.insert("scriptId".to_owned(), json!(id));
    }
    Ok(Some(merged))
}

/// The cloud row's files, as this Mac would keep them.
fn row_files(row: &Value) -> BTreeMap<String, Kept> {
    row.get("files")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter_map(|file| {
            let (name, key) = (scalar(file.get("name")), scalar(file.get("key")));
            (!name.is_empty() && !key.is_empty()).then(|| {
                (
                    name,
                    Kept {
                        key,
                        size: num(file, "size") as u64,
                        mtime: 0,
                    },
                )
            })
        })
        .collect()
}

/// Whether the cloud's row of `id` is this Mac's own commit whose answer was lost: then the ledger takes it.
fn own_commit(app: &App, data: &Path, id: &str, row: &Value) -> bool {
    app.script.sync.change_ledger(data, |ledger| {
        let Some(attempt) = ledger.attempts.as_ref().and_then(|all| all.get(id)).cloned() else {
            return (false, false);
        };
        if num(row, "rev") as i64 != attempt.base + 1 || scalar(row.get("bodyKey")) != attempt.body_key {
            return (false, false);
        }
        let mut known = attempt.known.clone();
        known.rev = attempt.base + 1;
        ledger.scripts.insert(id.to_owned(), known);
        if let Some(all) = ledger.attempts.as_mut() {
            all.remove(id);
        }
        diag::info(
            "script",
            &format!(
                "{}: the cloud's rev {} is this Mac's own save (its answer was lost): taken as saved, no copy",
                named(id, &scalar(row.get("title"))),
                attempt.base + 1
            ),
        );
        (true, true)
    })
}

/// A pulled body with the cloud's `createdBy` in it, when the cloud has one and the body says otherwise.
pub fn with_creator(body: Vec<u8>, created_by: Option<&Value>) -> Vec<u8> {
    let Some(created_by) =
        created_by.filter(|one| one.get("sub").and_then(Value::as_str).is_some())
    else {
        return body;
    };
    let Some(mut value) = parsed(&body) else {
        return body;
    };
    if value.get("createdBy") == Some(created_by) {
        return body;
    }
    store::object(&mut value).insert("createdBy".to_owned(), created_by.clone());
    store::pretty(&value).into_bytes()
}

/// A script deleted on another Mac after it changed here: this Mac's script and versions are kept in the data
/// folder's `kept/`, out of every list. Fails when it can't be: then the script isn't deleted here.
fn keep_deleted(data: &Path, id: &str, dir: &Path) -> Result<(), String> {
    let kept = data.join("kept").join(format!("{id}-{}", now_ms()));
    let copied = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(&kept)?;
        if dir.join("script.json").exists() {
            std::fs::copy(dir.join("script.json"), kept.join("script.json"))?;
        }
        if dir.join("versions").is_dir() {
            copy_dir(&dir.join("versions"), &kept.join("versions"))?;
        }
        Ok(())
    })();
    copied.map_err(|error| {
        let _ = std::fs::remove_dir_all(&kept);
        format!("deleted on another computer, but this computer's changes couldn't be kept first, so it isn't deleted here yet: {error}")
    })
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)?.flatten() {
        let path = entry.path();
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&path, &target)?;
        } else {
            std::fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

/// Brings one script from the cloud when it's newer than this Mac's, as `decide_pull` says.
fn pull_one<'a>(
    app: &'a Arc<App>,
    data: &'a Path,
    row: Value,
    chased: u32,
) -> futures_util::future::BoxFuture<'a, Result<(), Problem>> {
    Box::pin(async move {
        let sync = &app.script.sync;
        let id = scalar(row.get("scriptId"));
        if !store::id_ok(&id) || app.script.working(&id) || deleting(data).contains(&id) {
            return Ok(());
        }
        let rev = num(&row, "rev") as i64;
        let Ok(dir) = store::script_dir(data, &id) else {
            return Ok(());
        };
        let known = sync.known(data, &id);
        let title = scalar(row.get("title"));
        let body_path = dir.join("script.json");
        let ours = sync.body_facts(&body_path);
        let copied_rev = sync.with_ledger(data, |ledger| {
            ledger
                .copied
                .as_ref()
                .and_then(|all| all.get(&id))
                .and_then(Value::as_i64)
        });
        let seen = |theirs: Option<Option<&[u8]>>| PullSeen {
            deleted: row.get("deletedAt").is_some_and(|one| !one.is_null()),
            known_rev: known.as_ref().map(|known| known.rev),
            rev,
            here: ours.as_ref().map(|ours| {
                (
                    theirs
                        .flatten()
                        .is_some_and(|theirs| ours.hash == hash(theirs)),
                    known.as_ref().is_none_or(|known| known.body != ours.hash),
                    ours.built,
                    ours.unfinished,
                )
            }),
            theirs: theirs
                .map(|theirs| theirs.map(|bytes| parsed(bytes).is_some_and(|one| built_in(&one)))),
            copied_rev,
        };
        let decision = decide_pull(&seen(None));
        if let PullDecision::Delete { keep_ours } = decision {
            // Deleted on another Mac: gone here too. Changed here since, this Mac's version is kept first.
            if dir.exists() {
                if keep_ours {
                    if let Err(why) = keep_deleted(data, &id, &dir) {
                        sync.unkept_deletes.lock().insert(id.clone());
                        return Err(Problem::new(why));
                    }
                    diag::info("script", &format!("{}: deleted on another computer after it changed here, so here too; this computer's version is kept in kept/", named(&id, &title)));
                } else {
                    diag::info(
                        "script",
                        &format!(
                            "{}: deleted on another computer, so here too",
                            named(&id, &title)
                        ),
                    );
                }
                let _ = std::fs::remove_dir_all(&dir);
                app.script.lists.forget(&dir);
            }
            sync.unkept_deletes.lock().remove(&id);
            sync.change_ledger(data, |ledger| ((), ledger.scripts.remove(&id).is_some()));
            return Ok(());
        }
        if decision == PullDecision::Skip {
            return Ok(());
        }
        // This Mac's own commit, whose answer was lost: taken as pushed, never counted as overtaken.
        if own_commit(app, data, &id, &row) {
            return Ok(());
        }
        let body = get_bytes(app, &scalar(row.get("bodyKey"))).await?;
        // Saved again while this was at it: that revision is the one to take.
        if body.is_none() {
            if let Some(newer) = saved_since(app, &id, &row).await? {
                if chased < CHASES {
                    pull_one(app, data, newer, chased + 1).await?;
                }
                return Ok(());
            }
        }
        let decision = decide_pull(&seen(Some(body.as_deref())));
        match decision {
            PullDecision::Fail => {
                sync.missing_bodies.lock().insert(
                    id.clone(),
                    (rev, scalar(row.get("bodyKey")), now_ms() + BACKOFF_MAX),
                );
                return Err(Problem::new("Its body isn't in the cloud."));
            }
            PullDecision::KeepOurs { theirs_missing } => {
                diag::warn(
                    "script",
                    &if theirs_missing {
                        format!("{}: rev {rev}'s body isn't in the cloud, so this computer's copy is saved as the next revision", named(&id, &title))
                    } else {
                        format!("{}: rev {rev} from another computer isn't built and this computer's is, so this computer's is saved as the next revision", named(&id, &title))
                    },
                );
                let mut files = known
                    .as_ref()
                    .map(|known| known.files.clone())
                    .unwrap_or_default();
                for (name, file) in row_files(&row) {
                    if files.get(&name).is_none_or(|had| had.key.is_empty()) {
                        files.insert(name, file);
                    }
                }
                sync.change_ledger(data, |ledger| {
                    ledger.scripts.insert(
                        id.clone(),
                        Known {
                            rev,
                            body: String::new(),
                            files,
                            summary: Some(0),
                        },
                    );
                    ((), true)
                });
                sync.sync_soon();
                return Ok(());
            }
            _ => {}
        }
        let (Some(body), PullDecision::Take { keep_ours, why }) = (body, decision) else {
            return Ok(());
        };
        let ours_now = std::fs::read(&body_path).ok();
        let at_start = ours_now.as_deref().map(hash);
        if why == "ours-unfinished" {
            diag::warn("script", &format!("{}: this computer's copy is an import that never finished, so rev {rev} replaces it", named(&id, &title)));
        }
        let mut overtaken = if keep_ours {
            ours_now.as_deref().and_then(parsed)
        } else {
            None
        };
        // This Mac's "Not synced" versions not pushed yet: the cloud's index coming down doesn't drop them.
        let kept_here: Vec<Value> = versions::list(&dir)
            .into_iter()
            .filter(|version| text(version, "author") == "kept")
            .collect();
        let _ = std::fs::create_dir_all(&dir);
        let mut files: BTreeMap<String, Kept> = BTreeMap::new();
        let mut left: Vec<String> = Vec::new();
        for file in row
            .get("files")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let (name, key, size) = (
                scalar(file.get("name")),
                scalar(file.get("key")),
                num(&file, "size") as u64,
            );
            let Some(path) = inside(&dir, &name).filter(|_| !name.is_empty() && !key.is_empty())
            else {
                continue;
            };
            // A small JSON file (the chat, versions, research) can change and keep its size: always fetched again.
            let small_json = name.ends_with(".json") && size < 2_000_000;
            let present = !small_json
                && std::fs::metadata(&path).is_ok_and(|meta| meta.is_file() && meta.len() == size);
            // Footage isn't downloaded: the page plays it from the cloud. Nor are a transcription's pieces.
            if (storage::is_footage(&name) || pieces(&name)) && !present {
                if path.is_file() {
                    let _ = std::fs::remove_file(&path);
                }
                let mtime = known
                    .as_ref()
                    .and_then(|known| known.files.get(&name))
                    .map_or(0, |had| had.mtime);
                files.insert(name.clone(), Kept { key, size, mtime });
                left.push(name);
                continue;
            }
            if row.get("archived").is_some_and(|one| !one.is_null()) && storage::is_footage(&name) {
                continue;
            }
            if !present {
                if let Err(problem) = download(app, &id, &name, &key, size, &path).await {
                    if !problem.gone {
                        return Err(problem);
                    }
                    if let Some(newer) = saved_since(app, &id, &row).await? {
                        if chased < CHASES {
                            pull_one(app, data, newer, chased + 1).await?;
                        }
                        return Ok(());
                    }
                    diag::warn(
                        "script",
                        &format!(
                            "{}: rev {rev}'s {name} isn't in the cloud, so it's left out{}",
                            named(&id, &title),
                            if path.is_file() {
                                " and this computer's goes up again"
                            } else {
                                ""
                            }
                        ),
                    );
                    continue;
                }
            }
            files.insert(
                name,
                Kept {
                    key,
                    size,
                    mtime: mtime(&path),
                },
            );
        }
        left_in_cloud(data, &id, &left);
        versions::carry_kept(&dir, &kept_here);
        // Saved here while the files came down: that version is the one kept, not lost.
        let now = std::fs::read(&body_path).ok();
        if now.as_deref().map(hash) != at_start {
            diag::warn("script", &format!("{}: changed here while rev {rev} came down; this computer's version is kept in its versions", named(&id, &title)));
            overtaken = now.as_deref().and_then(parsed).or(overtaken);
        }
        if let Some(ours) = overtaken {
            if !versions::keep_overtaken(
                &dir,
                &ours,
                &format!(
                    "{}'s changes, which didn't reach the cloud in time",
                    app.machine
                ),
            ) {
                return Err(Problem::new(format!("rev {rev} from another computer would overtake this computer's changes, which couldn't be kept in its versions, so it isn't taken yet")));
            }
            diag::warn("script", &format!("{}: rev {rev} from another computer overtook this computer's changes; they're kept in its versions", named(&id, &title)));
        }
        // Who started it, as the cloud recorded it from their verified sign-in, wins over the body's.
        let given = with_creator(body, row.get("createdBy"));
        write_atomic(&body_path, &given).map_err(|error| Problem::new(error.to_string()))?;
        diag::info(
            "script",
            &format!(
                "{}: rev {rev} came from {}",
                named(&id, &title),
                row.get("updatedBy")
                    .and_then(Value::as_str)
                    .unwrap_or("another computer")
            ),
        );
        let summary = if row
            .get("summary")
            .and_then(|summary| summary.get("kind"))
            .is_some_and(Value::is_string)
        {
            SUMMARY_VERSION
        } else {
            0
        };
        let digest = hash(&given);
        sync.change_ledger(data, |ledger| {
            ledger.scripts.insert(
                id.clone(),
                Known {
                    rev,
                    body: digest,
                    files,
                    summary: Some(summary),
                },
            );
            if let Some(copied) = ledger.copied.as_mut() {
                copied.remove(&id);
            }
            ((), true)
        });
        app.script.saved_elsewhere(&id);
        Ok(())
    })
}

/// The cloud's current files, folded into a push that would otherwise replace them.
async fn keep_cloud_files(
    app: &App,
    data: &Path,
    id: &str,
    dir: &Path,
    base: i64,
    files: &mut BTreeMap<String, Kept>,
) -> Result<(), Problem> {
    let row = match convex(app, "query", "scripts:getScript", json!({"scriptId": id})).await {
        Ok(Answer::Ok(row)) if row.is_object() => row,
        Ok(_) => return Ok(()),
        Err(problem) if problem.offline => return Err(problem),
        Err(_) => return Ok(()),
    };
    if num(&row, "rev") as i64 != base {
        return Ok(());
    }
    let purged: HashSet<String> = purged_names(data, id).into_iter().collect();
    carry_cloud_files(
        dir,
        files,
        &row_files(&row),
        &purged,
        &super::archive::gone(data, id),
    );
    Ok(())
}

enum Pushed {
    Landed(Known),
    Overtaken,
}

/// Sends a script's changed files and its body, then commits them.
async fn push(app: &Arc<App>, data: &Path, one: &Changed) -> Result<Pushed, Problem> {
    let sync = &app.script.sync;
    let id = one.id.as_str();
    let title = text(&one.script, "title").to_owned();
    // A commit sent before whose answer never came: landed, it's this Mac's, and nothing more is sent for it.
    let attempted = sync.with_ledger(data, |ledger| {
        ledger
            .attempts
            .as_ref()
            .is_some_and(|all| all.contains_key(id))
    });
    if attempted {
        let listed = match convex(app, "query", "scripts:getScript", json!({"scriptId": id})).await
        {
            Ok(Answer::Ok(value)) => Some(value),
            Ok(_) => None,
            Err(problem) if problem.offline => return Err(problem),
            Err(_) => None,
        };
        if let Some(listed) = listed.filter(Value::is_object) {
            if own_commit(app, data, id, &listed) {
                if let Some(known) = sync.known(data, id) {
                    return Ok(Pushed::Landed(known));
                }
            }
        }
        sync.change_ledger(data, |ledger| {
            let removed = ledger
                .attempts
                .as_mut()
                .is_some_and(|all| all.remove(id).is_some());
            ((), removed)
        });
    }
    let base = one.known.as_ref().map_or(0, |known| known.rev);
    let mut files = one.files.clone();
    keep_cloud_files(app, data, id, &one.dir, base, &mut files).await?;
    let mut kept: BTreeMap<String, Kept> = BTreeMap::new();
    let began = now_ms();
    let (mut sent, mut sent_bytes) = (0_u32, 0_u64);
    // Each push's files go under keys no committed revision uses.
    let push_id = new_id();
    let mut uploaded: Vec<String> = Vec::new();
    for (name, local) in &files {
        let previous = one
            .known
            .as_ref()
            .and_then(|known| known.files.get(name))
            .cloned();
        if let Some(previous) = previous
            .clone()
            .filter(|previous| previous.size == local.size && previous.mtime == local.mtime)
        {
            kept.insert(name.clone(), previous);
            continue;
        }
        if !local.key.is_empty() {
            kept.insert(name.clone(), local.clone());
            continue;
        }
        let Some(path) = inside(&one.dir, name) else {
            continue;
        };
        let key = format!(
            "{SCRIPT_KEYS}scripts/{id}/files/r{}-{push_id}/{name}",
            base + 1
        );
        match upload(app, id, name, &path, &key, None).await {
            Ok(size) => {
                sent += 1;
                sent_bytes += size;
                uploaded.push(key.clone());
                kept.insert(
                    name.clone(),
                    Kept {
                        key,
                        size,
                        mtime: local.mtime,
                    },
                );
            }
            Err(problem) => {
                if problem.offline {
                    return Err(problem);
                }
                // Gone before it went up: a file the cloud already holds stays.
                if !path.exists() {
                    if let Some(previous) = previous.filter(|previous| !previous.key.is_empty()) {
                        kept.insert(name.clone(), previous);
                    }
                    continue;
                }
                remove(app, &uploaded).await;
                return Err(problem);
            }
        }
    }
    let digest = hash(&one.body);
    let body_key = format!(
        "{SCRIPT_KEYS}scripts/{id}/body/{}-{}-{push_id}.json",
        base + 1,
        digest.chars().take(12).collect::<String>()
    );
    upload_bytes(app, &body_key, one.body.clone(), "application/json").await?;
    // Written down before it goes: an answer lost on the way back is known as this Mac's.
    let known_after = Known {
        rev: base + 1,
        body: digest.clone(),
        files: kept.clone(),
        summary: Some(SUMMARY_VERSION),
    };
    sync.change_ledger(data, |ledger| {
        ledger.attempts.get_or_insert_with(BTreeMap::new).insert(
            id.to_owned(),
            Attempt {
                base,
                body_key: body_key.clone(),
                known: known_after.clone(),
            },
        );
        ((), true)
    });
    let file_list: Vec<Value> = kept
        .iter()
        .map(|(name, file)| json!({"name": name, "key": file.key, "size": file.size}))
        .collect();
    let committed = convex(
        app,
        "mutation",
        "scripts:commitScript",
        json!({
            "scriptId": id,
            "baseRev": base,
            "title": title,
            "bodyKey": body_key,
            "bodySize": one.body.len(),
            "files": file_list,
            "summary": store::summary(&one.script, Some(&one.dir)),
            "holder": holder(app),
        }),
    )
    .await;
    let clear_attempt = |sync: &Sync| {
        sync.change_ledger(data, |ledger| {
            let removed = ledger
                .attempts
                .as_mut()
                .is_some_and(|all| all.remove(id).is_some());
            ((), removed)
        });
    };
    match committed {
        Ok(Answer::Ok(value)) => {
            clear_attempt(sync);
            let stale: Vec<String> = value
                .get("stale")
                .and_then(Value::as_array)
                .map(|keys| {
                    keys.iter()
                        .filter_map(|key| key.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            remove(app, &stale).await;
            let rev = value.get("rev").and_then(Value::as_i64).unwrap_or(base + 1);
            diag::info(
                "script",
                &format!(
                    "{}: saved to the cloud as rev {rev}{} in {} s",
                    named(id, &title),
                    if sent > 0 {
                        format!(
                            " with {sent} {} ({} MB)",
                            if sent == 1 { "file" } else { "files" },
                            sent_bytes / 1_000_000
                        )
                    } else {
                        String::new()
                    },
                    now_ms().saturating_sub(began) / 1000
                ),
            );
            Ok(Pushed::Landed(Known {
                rev,
                body: digest,
                files: kept,
                summary: Some(SUMMARY_VERSION),
            }))
        }
        Ok(Answer::Refused { code, data: said }) => {
            clear_attempt(sync);
            uploaded.push(body_key);
            remove(app, &uploaded).await;
            if code == "conflict" {
                diag::warn("script", &format!("{}: another computer saved it first (rev {base} is behind); taking theirs and keeping this computer's in its versions", named(id, &title)));
                return Ok(Pushed::Overtaken);
            }
            Err(Problem::new(format!(
                "The cloud refused {title}: {}",
                said.get("message").and_then(Value::as_str).unwrap_or(&code)
            )))
        }
        Err(problem) => Err(problem),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[allow(clippy::unwrap_used)]
    async fn script_notice_requests_a_pull() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        app.script.sync.set_timing(|timing| timing.tick_ms = 60_000);
        app.script.sync.pull_now.store(false, Ordering::Relaxed);
        start(&app);
        crate::team_feed::heard(&app, Some(&["scripts".into()]));
        // End when the debounced notice asks for a pull, or after two seconds.
        tokio::time::timeout(Duration::from_secs(2), async {
            while !app.script.sync.pull_now.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    #[test]
    fn a_push_drops_what_an_archive_deleted_but_keeps_a_newer_copy() {
        let dir = std::env::temp_dir().join(format!("edit-carry-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let kept = |key: &str| Kept {
            key: key.to_owned(),
            size: 5,
            mtime: 1,
        };
        let cloud: BTreeMap<String, Kept> = [
            (
                "proxy.mp4".to_owned(),
                kept(&format!("{SCRIPT_KEYS}scripts/a/files/u-1/proxy.mp4")),
            ),
            (
                "pieces/00.mp4".to_owned(),
                kept(&format!("{SCRIPT_KEYS}scripts/a/files/u-1/pieces/00.mp4")),
            ),
        ]
        .into();
        // The proxy's dead key is gone; the pieces were uploaded again since, at a key of their own.
        let gone: HashMap<String, String> = [
            (
                "proxy.mp4".to_owned(),
                format!("{SCRIPT_KEYS}scripts/a/files/u-1/proxy.mp4"),
            ),
            (
                "pieces/00.mp4".to_owned(),
                format!("{SCRIPT_KEYS}scripts/a/files/u-0/pieces/00.mp4"),
            ),
        ]
        .into();
        let mut files = BTreeMap::new();
        carry_cloud_files(&dir, &mut files, &cloud, &HashSet::new(), &gone);
        assert_eq!(files.keys().collect::<Vec<_>>(), vec!["pieces/00.mp4"]);
        let mut all = BTreeMap::new();
        carry_cloud_files(&dir, &mut all, &cloud, &HashSet::new(), &HashMap::new());
        assert_eq!(all.len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn seen() -> PullSeen {
        PullSeen {
            deleted: false,
            known_rev: Some(1),
            rev: 2,
            here: Some((false, true, true, false)),
            theirs: Some(Some(true)),
            copied_rev: None,
        }
    }

    #[test]
    fn a_pull_never_loses_work_changed_here() {
        assert_eq!(
            decide_pull(&seen()),
            PullDecision::Take {
                keep_ours: true,
                why: "conflict"
            }
        );
        let older = PullSeen {
            known_rev: Some(2),
            ..seen()
        };
        assert_eq!(decide_pull(&older), PullDecision::Skip);
        let unbuilt = PullSeen {
            theirs: Some(Some(false)),
            ..seen()
        };
        assert_eq!(
            decide_pull(&unbuilt),
            PullDecision::KeepOurs {
                theirs_missing: false
            }
        );
        let gone = PullSeen {
            deleted: true,
            ..seen()
        };
        assert_eq!(decide_pull(&gone), PullDecision::Delete { keep_ours: true });
        let missing = PullSeen {
            here: None,
            theirs: Some(None),
            ..seen()
        };
        assert_eq!(decide_pull(&missing), PullDecision::Fail);
        assert_eq!(
            decide_pull(&PullSeen {
                theirs: None,
                ..seen()
            }),
            PullDecision::Fetch
        );
    }

    #[test]
    fn a_files_place_never_leaves_its_folder() {
        let dir = Path::new("/x");
        assert!(inside(dir, "../a").is_none());
        assert!(inside(dir, "a//b").is_none());
        assert_eq!(inside(dir, "a/b.json"), Some(PathBuf::from("/x/a/b.json")));
    }
}
