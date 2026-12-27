//! The one table of durable work, `<home>/jobs.json` (apps/server/src/jobs.ts), and its one runner.
//!
//! A job is written down when it starts and as each step finishes, before the next begins; a job still running when
//! the server starts was cut short and is started again from its last finished step (`resume`, serve.ts
//! `resumeJobs`). Each kind's resumer checks a step's output is there before doing it again, so nothing's done
//! twice. A job that ends well is crossed off (`end`), or kept `done` when what it did is shown; one that fails is
//! kept `failed`, with its error and the build it failed on, so a new build tries it once more. One cut short twice
//! in a row without getting further may be what brings the server down: it waits and is tried again by itself on
//! failure.rs's passing schedule, one such at a time (`postpone`), never given up (an agent's turn is the one
//! exception). Work that fails as it starts waits the same way (`wait`), by what its failure is.
//!
//! The runner (`resume`): every 30 s (`WAKE_MS`) rows that say running and that nothing in this run holds are put
//! to wait (`cut_short_unowned`), rows nothing has noted for 15 minutes are said in the log (`still`), and waiting
//! rows that are due are started again (`wake`); a wait due sooner than that gets a timer of its own (`wake_at`).
//! Work an admin held back (`held-work.json`) isn't started again until it's let go; a restart Edit made on
//! purpose (`restart.json`) doesn't count against the work it cut. What ends a row is told to those listening
//! (`on_ended`: script mode's, Slice 7) and, for the kinds people wait on, to the feed (`on_notice`, events.rs).
//!
//! The file stays an array of plain objects, readable by hand, and is the same file the Bun server keeps: fields
//! this server doesn't know are kept as they were read, and a row it can't read at all is written back untouched.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Map, Value};

use crate::accounts::who::Who;
use crate::diag;
use crate::failure::{self, Failure, Kind as FailureKind};
use crate::files::{now_ms, read_state, write_atomic};

/// Cut short this many times in a row without ending or getting further: it waits and is tried again by itself.
const IN_A_ROW: u64 = 2;
pub(crate) const WAKE_GAP_MS: u64 = 10_000;
/// A job put off and started again by itself counts as the one under way for this long after its last note.
const PUT_OFF_RUN_MS: u64 = 3 * 3_600_000;
/// Done jobs and failed ones nothing retries are kept this long, then dropped.
const KEEP_ENDED_MS: u64 = 30 * 24 * 3_600_000;
/// A turn cut short is carried on when Edit is back this soon after it was last noted.
pub const TURN_RESUME_MS: u64 = 10 * 60_000;
/// How long a crossed-off key is remembered (so a cancel or a wait can say how it ended).
const CROSSED_OFF_MS: u64 = 3_600_000;
/// How many of a row's steps are kept to tell getting further from reaching a step again.
const STEPS_KEPT: usize = 30;
/// The same failure, word for word, this many times in a row: a refusal that's the same every time.
const SAME_TIMES: u64 = 4;
/// Work nobody is shown: never failed by the count, it goes on waiting its half hour.
const UNSEEN: [&str; 3] = ["archive", "full", "upload"];
/// How long a planned restart's note counts.
const PLANNED_MS: u64 = 5 * 60_000;
/// Work chunked jobs have done before their time left is measured.
const MEASURED_SHARE: f64 = 0.03;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Queued,
    Running,
    Waiting,
    Done,
    Failed,
    GivenUp,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::GivenUp => "given_up",
        }
    }
}

/// Who signed out with a job still to do.
const LEFT_BY: &str = "leftBy";

/// What a waiting job waits on instead of a time.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Until {
    Encoder,
    Person,
}

/// A job's args: always an object (one written as anything else is read as `{}`, jobs.ts `normal`).
fn object_or_empty<'de, D: Deserializer<'de>>(from: D) -> Result<Map<String, Value>, D::Error> {
    Ok(match Value::deserialize(from)? {
        Value::Object(map) => map,
        _ => Map::new(),
    })
}

/// A count or time written by JavaScript: a whole number, or one with a fraction (rounded down), never negative.
fn whole<'de, D: Deserializer<'de>>(from: D) -> Result<u64, D::Error> {
    Ok(match Value::deserialize(from)? {
        Value::Number(number) => number
            .as_u64()
            .or_else(|| number.as_f64().map(|value| value.max(0.0) as u64))
            .unwrap_or(0),
        _ => 0,
    })
}

fn whole_opt<'de, D: Deserializer<'de>>(from: D) -> Result<Option<u64>, D::Error> {
    Ok(match Value::deserialize(from)? {
        Value::Number(number) => number
            .as_u64()
            .or_else(|| number.as_f64().map(|value| value.max(0.0) as u64)),
        _ => None,
    })
}

/// One row (jobs.ts `Job`). Fields this server doesn't know are kept as they were read.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Job {
    /// One job per key: kind, project and what in it.
    pub key: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub project: String,
    #[serde(default, deserialize_with = "object_or_empty")]
    pub args: Map<String, Value>,
    pub state: State,
    /// Where it is, in a word or two, for the UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    /// How many times it was started again after a restart.
    #[serde(default, deserialize_with = "whole")]
    pub attempts: u64,
    /// How many times it's waited to be tried again by itself.
    #[serde(
        default,
        deserialize_with = "whole_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub put_off: Option<u64>,
    /// Put off for being cut short by restarts in a row: such work goes one at a time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crashy: Option<bool>,
    #[serde(default, deserialize_with = "whole")]
    pub started_ms: u64,
    #[serde(default, deserialize_with = "whole")]
    pub updated_ms: u64,
    /// Why it failed (state failed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The build it failed on (state failed): a new build tries it again once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    /// The build it's queued to be tried again on (retry_after_update.ts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<String>,
    /// Why it isn't started again any more (state given_up).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub given_up: Option<String>,
    /// State waiting: when the runner wakes it (ms since the epoch).
    #[serde(
        default,
        deserialize_with = "whole_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub retry_at: Option<u64>,
    /// State waiting: what it waits on instead of a time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Until>,
    /// Why it was last put off, for the diagnostics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

impl Job {
    /// Jobs that need an edit can only resume while that edit still exists.
    pub(crate) fn project_in(&self, app: &crate::App) -> Result<crate::store::Live, Resume> {
        app.store
            .get(&self.project)
            .ok_or_else(|| Resume::Gone("the project is gone".to_owned()))
    }

    /// Still to do (not done, failed or given up).
    pub fn live(&self) -> bool {
        matches!(self.state, State::Queued | State::Running | State::Waiting)
    }

    /// Waiting with something to wait for (a time, the encoder, the person): `wake` starts it, never a restart.
    pub fn asleep(&self) -> bool {
        self.state == State::Waiting && (self.retry_at.is_some() || self.until.is_some())
    }

    fn steps_seen(&self) -> Vec<String> {
        match self.args.get("steps_seen") {
            Some(Value::Array(seen)) => seen
                .iter()
                .filter_map(|one| one.as_str().map(str::to_owned))
                .collect(),
            _ => Vec::new(),
        }
    }
}

pub fn key_of(kind: &str, project: &str, part: &str) -> String {
    if part.is_empty() {
        format!("{kind}:{project}")
    } else {
        format!("{kind}:{project}:{part}")
    }
}

/// What a job is settled with (jobs.ts `Settled`). `retry_at` and `until` only for `waiting`.
#[derive(Clone, Debug, Default)]
pub struct Settled {
    pub error: Option<String>,
    pub build: Option<String>,
    pub step: Option<String>,
    pub args: Map<String, Value>,
    pub retry_at: Option<u64>,
    pub until: Option<Until>,
}

/// A row stopped where people wait on it (events.ts `job`): failed, or waiting to be tried again.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub key: String,
    pub state: State,
    pub why: Option<String>,
    pub retry_at: Option<u64>,
}

/// How a row ended (`on_ended`).
#[derive(Clone, Debug, PartialEq)]
pub struct Ended {
    pub key: String,
    /// crossed off (`end`), or the state it was settled in (done, failed).
    pub how: &'static str,
    pub cancelled: bool,
}

/// Work kept outside the table, shown beside it in `edit jobs` (jobs.ts `Shown`).
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Shown {
    pub key: String,
    pub kind: String,
    pub project: String,
    pub state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eta_s: Option<u64>,
    pub updated_ms: u64,
}

/// What a cancel of shown work kept and dropped.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Cancelled {
    pub cancelled: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dropped: Option<String>,
}

/// Why a resumer didn't start its job again.
#[derive(Clone, Debug, PartialEq)]
pub enum Resume {
    /// There's nothing left to start again (the project, clip or file is gone): crossed off.
    Gone(String),
    /// It failed as it started: it waits by what the failure is (a turn is kept for the next start).
    Failed(Failure),
}

impl From<String> for Resume {
    fn from(why: String) -> Self {
        Self::Failed(Failure::new(why))
    }
}

pub type ResumeFuture = Pin<Box<dyn Future<Output = Result<(), Resume>> + Send>>;
pub type Resumer = Arc<dyn Fn(Job) -> ResumeFuture + Send + Sync>;
/// What starts each kind again, by kind.
pub type Resumers = HashMap<String, Resumer>;

/// The runner belongs to the application. Only hold the application alive while
/// actually starting a job, and never restart work after it has shut down.
pub(crate) fn handler<F>(
    app: &Arc<crate::App>,
    kind: &str,
    run: impl Fn(Arc<crate::App>, Job) -> F + Send + Sync + 'static,
) -> (String, Resumer)
where
    F: Future<Output = Result<(), Resume>> + Send + 'static,
{
    let weak = Arc::downgrade(app);
    let resume: Resumer = Arc::new(move |job| match weak.upgrade() {
        Some(app) => Box::pin(run(app, job)),
        None => Box::pin(async { Err(Resume::Gone("Edit is stopping".to_owned())) }),
    });
    (kind.to_owned(), resume)
}

type Listener<T> = Arc<dyn Fn(&T) + Send + Sync>;
type RoomCheck = Arc<dyn Fn(u64) -> bool + Send + Sync>;
type ShownBy = Arc<dyn Fn() -> Vec<Shown> + Send + Sync>;
type CancelBy = Arc<dyn Fn(&str) -> Option<Cancelled> + Send + Sync>;

/// What tests change (jobs.ts `WAKE_MS`, `UNOWNED_MS`, `STILL_MS`, `RESUME_MS`, `BEAT_MS`, `ROOM_TRY_ANYWAY_MS`).
pub struct Timing {
    /// How often the waiting jobs are looked at.
    pub wake_ms: AtomicU64,
    /// A row said running that nothing holds is put to wait after this long since it was last noted.
    pub unowned_ms: AtomicU64,
    /// A running row with nothing noted for this long is said in the log, and a wait on it ends as stalled.
    pub still_ms: AtomicU64,
    /// A resumer that hasn't come back in this long is left to it, and the next is started.
    pub resume_ms: AtomicU64,
    /// A beat is written at most this often per row.
    pub beat_ms: AtomicU64,
    /// How long past its time work waiting for room is held by the number it asked for.
    pub room_try_anyway_ms: AtomicU64,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            wake_ms: AtomicU64::new(30_000),
            unowned_ms: AtomicU64::new(5 * 60_000),
            still_ms: AtomicU64::new(15 * 60_000),
            resume_ms: AtomicU64::new(60_000),
            beat_ms: AtomicU64::new(30_000),
            room_try_anyway_ms: AtomicU64::new(30 * 60_000),
        }
    }
}

fn get(value: &AtomicU64) -> u64 {
    value.load(Ordering::Relaxed)
}

/// The table as last read, by the file's stamp: a repeated read doesn't parse the same JSON again.
#[derive(Default)]
struct Cache {
    stamp: Option<(bool, u128, u64)>,
    jobs: Vec<Job>,
    /// Rows with a key that this server can't read: written back as they were.
    unread: Vec<Value>,
    /// The file is there but couldn't be read just now: never written over until it is.
    blocked: bool,
}

/// A hold on a row while it's live (`while_live`).
struct Hold {
    started: u64,
    release: Box<dyn FnOnce() + Send>,
    id: u64,
}

/// The runner's state: its resumers and the timers it set.
#[derive(Default)]
struct Runner {
    resumers: Option<Arc<Resumers>>,
    handle: Option<tokio::runtime::Handle>,
    waking: Option<tokio::task::JoinHandle<()>>,
    soonest: Option<(u64, tokio::task::JoinHandle<()>)>,
}

pub struct Inner {
    /// This table, weakly: its timers and holds reach it through this.
    me: Weak<Inner>,
    home: PathBuf,
    file: PathBuf,
    /// Held for every read-change-write of the table (and the cache it keeps).
    table: Mutex<Cache>,
    frozen: AtomicBool,
    awake_at: AtomicU64,
    /// Rows code in this run is holding.
    owners: Mutex<HashSet<String>>,
    /// When each row's beat was last written.
    beats: Mutex<HashMap<String, u64>>,
    crossed_off: Mutex<HashMap<String, (u64, bool)>>,
    cancelling: Mutex<HashSet<String>>,
    person_cancels: Mutex<HashMap<String, u64>>,
    holds: Mutex<HashMap<(String, String), Hold>>,
    hold_ids: AtomicU64,
    said_still: Mutex<HashMap<String, u64>>,
    last_woken: Mutex<HashMap<String, (String, u64)>>,
    shown_by: RwLock<Vec<(u64, ShownBy)>>,
    cancel_by: RwLock<Vec<(u64, CancelBy)>>,
    giving_up: RwLock<HashMap<String, Listener<Job>>>,
    ended: RwLock<Vec<Listener<Ended>>>,
    notices: RwLock<Vec<Listener<Notice>>>,
    room_check: RwLock<Option<RoomCheck>>,
    /// Whose work may go on now (accounts/who.rs), and what a start left alone for being someone else's.
    who: RwLock<Option<Arc<dyn Fn() -> Who + Send + Sync>>>,
    waiting_for_them: Mutex<HashSet<String>>,
    encoder_busy: RwLock<Option<Arc<dyn Fn() -> bool + Send + Sync>>>,
    runner: Mutex<Runner>,
    pub timing: Timing,
}

/// The table and its runner. Cheap to share: the runner's timers hold a weak reference to it.
pub struct Jobs {
    inner: Arc<Inner>,
}

impl Deref for Jobs {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.inner
    }
}

impl Jobs {
    pub fn new(home: &Path) -> Self {
        Self {
            inner: Arc::new_cyclic(|me| Inner {
                me: me.clone(),
                home: home.to_path_buf(),
                file: home.join("jobs.json"),
                table: Mutex::new(Cache::default()),
                frozen: AtomicBool::new(false),
                awake_at: AtomicU64::new(0),
                owners: Mutex::new(HashSet::new()),
                beats: Mutex::new(HashMap::new()),
                crossed_off: Mutex::new(HashMap::new()),
                cancelling: Mutex::new(HashSet::new()),
                person_cancels: Mutex::new(HashMap::new()),
                holds: Mutex::new(HashMap::new()),
                hold_ids: AtomicU64::new(1),
                said_still: Mutex::new(HashMap::new()),
                last_woken: Mutex::new(HashMap::new()),
                shown_by: RwLock::new(Vec::new()),
                cancel_by: RwLock::new(Vec::new()),
                giving_up: RwLock::new(HashMap::new()),
                ended: RwLock::new(Vec::new()),
                notices: RwLock::new(Vec::new()),
                room_check: RwLock::new(None),
                who: RwLock::new(None),
                waiting_for_them: Mutex::new(HashSet::new()),
                encoder_busy: RwLock::new(None),
                runner: Mutex::new(Runner::default()),
                timing: Timing::default(),
            }),
        }
    }

    /// The runner's shared state, for work that outlives a call (its timers).
    pub fn shared(&self) -> Arc<Inner> {
        Arc::clone(&self.inner)
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        self.inner.stop();
    }
}

// ---------------------------------------------------------------- the file

impl Inner {
    pub fn home(&self) -> &Path {
        &self.home
    }

    fn stamp(&self) -> (bool, u128, u64) {
        match std::fs::metadata(&self.file) {
            Ok(meta) => (
                false,
                meta.modified()
                    .ok()
                    .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |at| at.as_nanos()),
                meta.len(),
            ),
            Err(_) => (true, 0, 0),
        }
    }

    /// The table as the file has it (from the cache when the file hasn't changed). Called with the table held.
    fn read_into(&self, cache: &mut Cache) {
        let stamp = self.stamp();
        if cache.stamp == Some(stamp) {
            return;
        }
        let (jobs, unread) = match read_state(&self.file) {
            Ok(Some(Value::Array(rows))) => {
                let mut jobs = Vec::new();
                let mut unread = Vec::new();
                for row in rows {
                    if !row.get("key").is_some_and(Value::is_string) {
                        continue;
                    }
                    match serde_json::from_value::<Job>(row.clone()) {
                        Ok(job) => jobs.push(job),
                        Err(_) => unread.push(row),
                    }
                }
                (jobs, unread)
            }
            Ok(_) => (Vec::new(), Vec::new()),
            Err(error) => {
                // Read again next time; until then nothing writes over the jobs it holds.
                diag::warn("jobs", &error);
                cache.stamp = None;
                cache.blocked = true;
                return;
            }
        };
        cache.blocked = false;
        // Stamped after the read: a write between the stat and the read is read again next time.
        cache.stamp = Some(stamp);
        cache.jobs = jobs;
        cache.unread = unread;
    }

    fn write(&self, cache: &mut Cache, jobs: Vec<Job>) {
        // Before the freeze's early out: what a row held is this run's memory, let go of however the table is kept.
        self.end_holds(&jobs);
        if self.frozen.load(Ordering::Acquire) || cache.blocked {
            return;
        }
        let now = now_ms();
        let kept: Vec<Job> = jobs
            .into_iter()
            .filter(|job| {
                job.live()
                    || job.state == State::GivenUp
                    || (job.state == State::Failed && (job.kind == "export" || job.kind == "share"))
                    || now.saturating_sub(job.updated_ms) < KEEP_ENDED_MS
            })
            .collect();
        let mut rows: Vec<Value> = kept
            .iter()
            .filter_map(|job| serde_json::to_value(job).ok())
            .collect();
        rows.extend(cache.unread.iter().cloned());
        let mut text = Vec::new();
        let mut writer = serde_json::Serializer::with_formatter(
            &mut text,
            serde_json::ser::PrettyFormatter::with_indent(b" "),
        );
        let written = rows
            .serialize(&mut writer)
            .map_err(|error| error.to_string())
            .and_then(|()| {
                if let Some(dir) = self.file.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                write_atomic(&self.file, &text).map_err(|error| error.to_string())
            });
        match written {
            Ok(()) => {
                cache.stamp = Some(self.stamp());
                cache.jobs = kept;
            }
            Err(error) => {
                cache.stamp = None;
                diag::warn("jobs", &format!("couldn't note the running jobs: {error}"));
            }
        }
    }

    /// Reads the table, changes it, and writes it back when `edit` says it changed.
    fn change<T>(&self, edit: impl FnOnce(&mut Vec<Job>) -> (bool, T)) -> T {
        let mut cache = self.table.lock();
        self.read_into(&mut cache);
        let mut jobs = cache.jobs.clone();
        let (changed, value) = edit(&mut jobs);
        if changed {
            self.write(&mut cache, jobs);
        }
        value
    }

    /// Every row, as the table has it now.
    pub fn list(&self) -> Vec<Job> {
        let mut cache = self.table.lock();
        self.read_into(&mut cache);
        cache.jobs.clone()
    }

    /// The rows of one kind.
    pub fn list_kind(&self, kind: &str) -> Vec<Job> {
        self.list()
            .into_iter()
            .filter(|job| job.kind == kind)
            .collect()
    }

    pub fn get(&self, key: &str) -> Option<Job> {
        let mut cache = self.table.lock();
        self.read_into(&mut cache);
        cache.jobs.iter().find(|job| job.key == key).cloned()
    }

    /// Set once Edit is about to restart itself, before it stops the programs its work runs: what that stop makes
    /// the work say isn't written, so the next start carries every job on.
    pub fn freeze(&self, on: bool) {
        self.frozen.store(on, Ordering::Release);
    }
}

// ---------------------------------------------------------------- held while live

/// A hold `while_live` gave: let go of it now with `let_go`.
pub struct LiveHold {
    jobs: Weak<Inner>,
    at: (String, String),
    id: u64,
}

impl LiveHold {
    pub fn let_go(self) {
        let Some(jobs) = self.jobs.upgrade() else {
            return;
        };
        let hold = {
            let mut holds = jobs.holds.lock();
            match holds.get(&self.at) {
                Some(hold) if hold.id == self.id => holds.remove(&self.at),
                _ => None,
            }
        };
        if let Some(hold) = hold {
            (hold.release)();
        }
    }
}

impl Inner {
    /// Holds `release` for row `key` while that row is live: called once it ends or is replaced, or at once when
    /// it's already neither listed nor live. `what` names the hold: holding it again lets go of the one before.
    pub fn while_live(&self, key: &str, what: &str, release: Box<dyn FnOnce() + Send>) -> LiveHold {
        let at = (key.to_owned(), what.to_owned());
        let id = self.hold_ids.fetch_add(1, Ordering::Relaxed);
        let handle = LiveHold {
            jobs: self.me.clone(),
            at: at.clone(),
            id,
        };
        let Some(job) = self.get(key).filter(Job::live) else {
            release();
            return handle;
        };
        let before = self.holds.lock().insert(
            at,
            Hold {
                started: job.started_ms,
                release,
                id,
            },
        );
        if let Some(before) = before {
            (before.release)();
        }
        handle
    }

    /// The holds on rows `jobs` (the table as written) shows ended, or replaced by another run: let go of.
    fn end_holds(&self, jobs: &[Job]) {
        let ended: Vec<Hold> = {
            let mut holds = self.holds.lock();
            if holds.is_empty() {
                return;
            }
            let gone: Vec<(String, String)> = holds
                .iter()
                .filter(|((key, _), hold)| {
                    !jobs
                        .iter()
                        .any(|job| &job.key == key && job.live() && job.started_ms == hold.started)
                })
                .map(|(at, _)| at.clone())
                .collect();
            gone.iter().filter_map(|at| holds.remove(at)).collect()
        };
        // Let go of outside the lock: a release may hold something again.
        for hold in ended {
            (hold.release)();
        }
    }
}

// ---------------------------------------------------------------- owned, cancelled, crossed off

impl Inner {
    fn own(&self, key: &str) {
        self.owners.lock().insert(key.to_owned());
    }

    fn disown(&self, key: &str) {
        self.owners.lock().remove(key);
        self.beats.lock().remove(key);
    }

    /// Whether code in this run holds `key` (its work began or was started again here, and hasn't ended, settled or waited).
    pub fn owned(&self, key: &str) -> bool {
        self.owners.lock().contains(key)
    }

    /// A person cancelled `key`: during the turn under way the agent may not silently start it again.
    pub fn note_person_cancel(&self, key: &str) {
        self.person_cancels.lock().insert(key.to_owned(), now_ms());
    }

    pub fn person_cancelled(&self, key: &str) -> bool {
        self.person_cancels.lock().contains_key(key)
    }

    pub fn clear_person_cancels(&self, project: &str) {
        let part = format!(":{project}");
        self.person_cancels
            .lock()
            .retain(|key, _| !key.contains(&part));
    }

    /// `key` is being cancelled: its crossing off is said as a cancel.
    pub fn cancelled(&self, key: &str) {
        self.cancelling.lock().insert(key.to_owned());
    }

    /// Whether `key` was crossed off within the hour.
    pub fn crossed_off_recently(&self, key: &str) -> bool {
        self.crossed_off_lately(key).is_some()
    }

    /// How `key` was crossed off within the last hour: when, and whether a cancel was why.
    pub fn crossed_off_lately(&self, key: &str) -> Option<(u64, bool)> {
        let now = now_ms();
        self.crossed_off
            .lock()
            .get(key)
            .copied()
            .filter(|(at, _)| now.saturating_sub(*at) < CROSSED_OFF_MS)
    }

    fn tell_ended(&self, ended: &Ended) {
        let listeners: Vec<Listener<Ended>> = self.ended.read().clone();
        for listener in listeners {
            listener(ended);
        }
    }

    fn tell_notice(&self, notice: &Notice) {
        let listeners: Vec<Listener<Notice>> = self.notices.read().clone();
        for listener in listeners {
            listener(notice);
        }
    }

    /// Hears every row that ends from now on (crossed off, settled done or failed): jobs.ts's `endedListeners`.
    pub fn on_ended(&self, listener: impl Fn(&Ended) + Send + Sync + 'static) {
        self.ended.write().push(Arc::new(listener));
    }

    /// Hears every row that stops where people wait on it (failed, or waiting): the feed's `job` lines (events.rs).
    pub fn on_notice(&self, listener: impl Fn(&Notice) + Send + Sync + 'static) {
        self.notices.write().push(Arc::new(listener));
    }

    /// Whether there's room now for `bytes` (storage, Slice 2b/3; without it, there always is).
    pub fn use_room_check(&self, check: impl Fn(u64) -> bool + Send + Sync + 'static) {
        *self.room_check.write() = Some(Arc::new(check));
    }

    /// Whether the hardware encoder is busy (the encoder queue, Slice 3; without it, it never is).
    pub fn use_encoder_busy(&self, busy: impl Fn() -> bool + Send + Sync + 'static) {
        *self.encoder_busy.write() = Some(Arc::new(busy));
    }

    pub(crate) fn encoder_is_busy(&self) -> bool {
        let busy = self.encoder_busy.read().clone();
        busy.is_some_and(|busy| busy())
    }

    fn has_room(&self, bytes: u64) -> bool {
        let check = self.room_check.read().clone();
        check.is_none_or(|check| check(bytes))
    }
}

// ---------------------------------------------------------------- notes

/// A fresh row for `kind:project:part`, keeping a live listed one's counts (jobs.ts `fresh`).
fn fresh(
    kind: &str,
    project: &str,
    mut args: Map<String, Value>,
    part: &str,
    listed: Option<&Job>,
    step: Option<&str>,
) -> Job {
    let now = now_ms();
    let going = listed.filter(|job| job.live());
    if let Some(listed) = going {
        if !args.contains_key("same_count") {
            if let Some(count) = listed.args.get("same_count").filter(|one| one.is_number()) {
                args.insert("same_count".to_owned(), count.clone());
                args.insert(
                    "same_why".to_owned(),
                    listed.args.get("same_why").cloned().unwrap_or(Value::Null),
                );
            }
        }
        if !args.contains_key("steps_seen") {
            if let Some(seen) = listed.args.get("steps_seen").filter(|one| one.is_array()) {
                args.insert("steps_seen".to_owned(), seen.clone());
            }
        }
    }
    let put_off = going.and_then(|job| job.put_off);
    Job {
        key: key_of(kind, project, part),
        kind: kind.to_owned(),
        project: project.to_owned(),
        args,
        state: State::Running,
        step: step.map(str::to_owned),
        attempts: going.map_or(0, |job| job.attempts),
        put_off,
        crashy: going
            .filter(|job| put_off.is_some() && job.crashy == Some(true))
            .map(|_| true),
        started_ms: going.map_or(now, |job| job.started_ms),
        updated_ms: now,
        error: None,
        build: None,
        retry: None,
        given_up: None,
        retry_at: None,
        until: None,
        why: None,
        rest: Map::new(),
    }
}

fn settled(job: &mut Job, state: State, fields: Settled) {
    job.state = state;
    job.retry_at = None;
    job.until = None;
    if state == State::Waiting {
        job.retry_at = fields.retry_at;
        job.until = fields.until;
    }
    if let Some(step) = fields.step {
        job.step = Some(step);
    }
    job.args.extend(fields.args);
    if state == State::Failed {
        job.error = Some(
            fields
                .error
                .or_else(|| job.error.take())
                .unwrap_or_else(|| "failed".to_owned()),
        );
        if fields.build.is_some() {
            job.build = fields.build;
        }
    } else {
        job.error = None;
        job.build = None;
    }
    job.retry = None;
    job.why = None;
    job.updated_ms = now_ms();
}

impl Inner {
    /// Notes a job as running; returns its key. One already listed is replaced in place: a live one keeps its count,
    /// one that ended or was given up starts its count over.
    pub fn begin(
        &self,
        kind: &str,
        project: &str,
        args: Map<String, Value>,
        part: &str,
        step: Option<&str>,
    ) -> String {
        let key = key_of(kind, project, part);
        self.own(&key);
        self.change(|jobs| {
            let at = jobs.iter().position(|job| job.key == key);
            let job = fresh(
                kind,
                project,
                args,
                part,
                at.and_then(|at| jobs.get(at)),
                step,
            );
            match at.and_then(|at| jobs.get_mut(at)) {
                Some(slot) => *slot = job,
                None => jobs.push(job),
            }
            (true, ())
        });
        key
    }

    /// Crosses a job off: it ended (done with nothing to show, or cancelled).
    pub fn end(&self, key: &str) {
        let now = now_ms();
        let cancelled = self.cancelling.lock().remove(key);
        {
            let mut crossed = self.crossed_off.lock();
            crossed.retain(|_, (at, _)| now.saturating_sub(*at) < CROSSED_OFF_MS);
            crossed.insert(key.to_owned(), (now, cancelled));
        }
        self.disown(key);
        let removed = self.change(|jobs| {
            let before = jobs.len();
            jobs.retain(|job| job.key != key);
            (jobs.len() != before, jobs.len() != before)
        });
        if removed {
            self.tell_ended(&Ended {
                key: key.to_owned(),
                how: "crossed off",
                cancelled,
            });
        }
    }

    /// One step finished and the next begins: its `step` and what it made (`args`, merged) written first. Nothing
    /// when the job isn't listed (it was cancelled).
    pub fn step(&self, key: &str, step: &str, args: Map<String, Value>) {
        self.change(|jobs| {
            let Some(job) = jobs.iter_mut().find(|job| job.key == key) else {
                return (false, ());
            };
            self.own(key);
            // Getting further forgives its waits and restarts so far: a step this row has never reached before.
            let seen = job.steps_seen();
            if !seen.iter().any(|one| one == step) {
                if job.step.as_deref() != Some(step) {
                    job.attempts = 0;
                    job.put_off = None;
                    job.crashy = None;
                    job.args.remove("same_why");
                    job.args.remove("same_count");
                }
                let mut seen = seen;
                seen.push(step.to_owned());
                let skip = seen.len().saturating_sub(STEPS_KEPT);
                job.args.insert(
                    "steps_seen".to_owned(),
                    Value::from(seen.into_iter().skip(skip).collect::<Vec<_>>()),
                );
            }
            job.step = Some(step.to_owned());
            job.state = State::Running;
            job.retry_at = None;
            job.until = None;
            job.why = None;
            // Rows an older build of this server wrote kept these among the unknown fields.
            for waited in ["retry_at", "until", "why"] {
                job.rest.remove(waited);
            }
            job.args.extend(args);
            job.updated_ms = now_ms();
            (true, ())
        });
    }

    /// Notes a job as queued in this run, with what place it holds (`step`), without making that a restart's progress.
    pub fn queued(&self, key: &str, step: &str, args: Map<String, Value>) {
        self.change(|jobs| {
            let Some(job) = jobs.iter_mut().find(|job| job.key == key && job.live()) else {
                return (false, ());
            };
            self.own(key);
            job.step = Some(step.to_owned());
            job.state = State::Queued;
            job.retry_at = None;
            job.until = None;
            job.why = None;
            job.args.extend(args);
            job.updated_ms = now_ms();
            (true, ())
        });
    }

    /// A job ends and is kept: done (what it did is shown) or failed (its error and build kept).
    pub fn settle(&self, key: &str, state: State, error: Option<&str>, build: Option<&str>) {
        self.settle_with(
            key,
            state,
            Settled {
                error: error.map(str::to_owned),
                build: build.map(str::to_owned),
                ..Settled::default()
            },
        );
    }

    /// `settle` with every field (jobs.ts `settle`): done, failed, or waiting (at `retry_at`, or `until`).
    pub fn settle_with(&self, key: &str, state: State, fields: Settled) {
        self.disown(key);
        let retry_at = fields.retry_at;
        let error = fields.error.clone();
        let found = self.change(|jobs| {
            let Some(job) = jobs.iter_mut().find(|job| job.key == key) else {
                return (false, false);
            };
            settled(job, state, fields);
            (true, true)
        });
        if state == State::Waiting {
            if let Some(at) = retry_at {
                self.wake_at(at);
            }
        }
        if state == State::Failed {
            self.tell_notice(&Notice {
                key: key.to_owned(),
                state,
                why: error,
                retry_at: None,
            });
        }
        if found && matches!(state, State::Done | State::Failed) {
            self.tell_ended(&Ended {
                key: key.to_owned(),
                how: state.name(),
                cancelled: false,
            });
        }
    }

    /// Stopped by `failure`: waits and is tried again by itself as failure.rs says for what it is; Edit's own bug is
    /// failed (a new build tries it once). Nothing when it isn't listed (cancelled). When it'll be tried, or `None`.
    pub fn wait(&self, key: &str, failure: &Failure, step: Option<&str>) -> Option<u64> {
        self.disown(key);
        let encoder_busy = self.encoder_is_busy();
        let outcome = self.change(|jobs| {
            let Some(job) = jobs.iter_mut().find(|job| job.key == key) else {
                return (false, None);
            };
            let at = postpone(job, failure, encoder_busy);
            if let (Some(step), State::Waiting) = (step, job.state) {
                job.step = Some(step.to_owned());
            }
            (true, Some((at, job.state, job.why.clone())))
        });
        let (at, state, why) = outcome?;
        if let Some(at) = at {
            self.wake_at(at);
        }
        // Said on the stream: a wait on it ends at once, not at its timeout.
        self.tell_notice(&Notice {
            key: key.to_owned(),
            state: if state == State::Failed {
                State::Failed
            } else {
                State::Waiting
            },
            why,
            retry_at: at,
        });
        if state == State::Failed {
            self.tell_ended(&Ended {
                key: key.to_owned(),
                how: "failed",
                cancelled: false,
            });
        }
        at
    }

    /// `wait`, by the name its callers had: a passing failure's words.
    pub fn put_off(&self, key: &str, why: &str) -> Option<u64> {
        self.wait(key, &Failure::new(why), None)
    }

    /// Persist every successor in the same write as the completed job. A crash
    /// before any worker starts must leave all language uploads resumable.
    pub fn hand_off<'a>(
        &self,
        from: &str,
        kind: &str,
        project: &str,
        parts: impl IntoIterator<Item = (&'a str, Map<String, Value>)>,
        step: Option<&str>,
        keep: Option<Settled>,
    ) {
        self.disown(from);
        let parts = parts
            .into_iter()
            .map(|(part, args)| {
                let key = key_of(kind, project, part);
                self.own(&key);
                (key, part, args)
            })
            .collect::<Vec<_>>();
        self.change(|jobs| {
            if let Some(at) = jobs.iter().position(|job| job.key == from) {
                match keep {
                    None => {
                        jobs.remove(at);
                    }
                    Some(keep) => {
                        if let Some(job) = jobs.get_mut(at) {
                            settled(job, State::Done, keep);
                        }
                    }
                }
            }
            for (key, part, args) in parts {
                let listed = jobs.iter().position(|job| job.key == key);
                let job = fresh(
                    kind,
                    project,
                    args,
                    part,
                    listed.and_then(|at| jobs.get(at)),
                    step,
                );
                match listed.and_then(|at| jobs.get_mut(at)) {
                    Some(slot) => *slot = job,
                    None => jobs.push(job),
                }
            }
            (true, ())
        });
    }

    /// A job that got further this run than the last: its restarts so far don't count against it.
    pub fn progressed(&self, key: &str) {
        self.beat(key);
        self.change(|jobs| {
            let Some(job) = jobs.iter_mut().find(|job| job.key == key) else {
                return (false, ());
            };
            if job.attempts == 0 && job.put_off.is_none() && !job.args.contains_key("same_count") {
                return (false, ());
            }
            job.attempts = 0;
            job.put_off = None;
            job.crashy = None;
            job.args.remove("same_why");
            job.args.remove("same_count");
            (true, ())
        });
    }

    /// Still going (a turn's minute, an idea's lease): its time noted, its restarts so far forgiven.
    pub fn touch(&self, key: &str) {
        self.change(|jobs| {
            let Some(job) = jobs.iter_mut().find(|job| job.key == key) else {
                return (false, ());
            };
            self.own(key);
            job.updated_ms = now_ms();
            job.attempts = 0;
            job.put_off = None;
            job.crashy = None;
            (true, ())
        });
    }

    /// Still moving (bytes coming down, a percent): its time noted, at most every `beat_ms` per row, so a row that
    /// works for an hour never reads as still. Nothing else changes.
    pub fn beat(&self, key: &str) {
        let now = now_ms();
        {
            let mut beats = self.beats.lock();
            if now.saturating_sub(beats.get(key).copied().unwrap_or(0)) < get(&self.timing.beat_ms)
            {
                return;
            }
            beats.insert(key.to_owned(), now);
        }
        self.change(|jobs| {
            let Some(job) = jobs
                .iter_mut()
                .find(|job| job.key == key && job.state == State::Running)
            else {
                return (false, ());
            };
            self.own(key);
            job.updated_ms = now;
            (true, ())
        });
    }

    /// Adds what a job made to its args (a durable remote receipt), without touching its count.
    pub fn patch(&self, key: &str, args: Map<String, Value>) {
        self.change(|jobs| {
            let Some(job) = jobs.iter_mut().find(|job| job.key == key) else {
                return (false, ());
            };
            job.args.extend(args);
            (true, ())
        });
    }

    /// Consume only the failure we examined. A manual retry or a replacement while
    /// checking the cloud must never be overwritten. Resume the saved step only after checking the project.
    pub(crate) fn take_retry(&self, expected: &Job, resume_saved: bool) -> bool {
        self.change(|jobs| {
            let Some(row) = jobs
                .iter_mut()
                .find(|j| *j == expected && j.state == State::Failed && j.retry.is_some())
            else {
                return (false, false);
            };
            row.retry = None;
            if resume_saved {
                row.state = State::Running;
                row.error = None;
                row.build = None;
                row.attempts = row.attempts.saturating_add(1);
                row.updated_ms = now_ms();
                self.own(&row.key);
            }
            (true, true)
        })
    }

    /// Marks or clears a failed job's retry on `build` (retry_after_update.ts).
    pub fn queue_retry(&self, key: &str, build: Option<&str>) {
        self.change(|jobs| {
            let Some(job) = jobs
                .iter_mut()
                .find(|job| job.key == key && job.state == State::Failed)
            else {
                return (false, ());
            };
            job.retry = build.map(str::to_owned);
            (true, ())
        });
    }
}

/// Whether a failure counts toward `SAME_TIMES`: only words nothing recognises (and FFmpeg's "Invalid data found").
fn counts(failure: &Failure, why: &str) -> bool {
    if why.starts_with("cut short") {
        return false;
    }
    failure::INVALID_DATA.is_match(why) || failure::surely(failure).is_none()
}

/// The first 300 characters.
fn clip300(text: &str) -> String {
    text.chars().take(300).collect()
}

/// Puts `job` to wait (or fails it, for Edit's own bug): when it's tried again, or `None`.
fn postpone(job: &mut Job, failure: &Failure, encoder_busy: bool) -> Option<u64> {
    let why = clip300(&failure.message);
    let mut kind = failure::kind_of(failure);
    if counts(failure, &failure.message) {
        let same = match (job.args.get("same_why"), job.args.get("same_count")) {
            (Some(Value::String(was)), Some(Value::Number(count))) if *was == why => {
                count.as_u64().unwrap_or(0) + 1
            }
            _ => 1,
        };
        job.args
            .insert("same_why".to_owned(), Value::String(why.clone()));
        job.args.insert("same_count".to_owned(), Value::from(same));
        if kind == FailureKind::Passing
            && same >= SAME_TIMES
            && !UNSEEN.contains(&job.kind.as_str())
        {
            kind = FailureKind::Broken;
        }
    } else {
        job.args.remove("same_why");
        job.args.remove("same_count");
    }
    let times = job.put_off.unwrap_or(0);
    let now = now_ms();
    job.given_up = None;
    job.until = None;
    job.retry_at = None;
    job.updated_ms = now;
    job.why = Some(why.clone());
    if kind == FailureKind::Broken {
        job.state = State::Failed;
        job.error = Some(why);
        diag::warn(
            "jobs",
            &format!(
                "{}: {}; it needs a fix in Edit (a new build tries it again)",
                job.key, failure.message
            ),
        );
        return None;
    }
    job.error = None;
    job.build = None;
    job.state = State::Waiting;
    job.put_off = Some(times + 1);
    if kind == FailureKind::Person && job.kind == "case" {
        job.until = Some(Until::Person);
        diag::warn(
            "jobs",
            &format!("{}: {}; waiting for the person", job.key, failure.message),
        );
        return None;
    }
    if kind == FailureKind::Room && failure.room_bytes > 0 {
        job.args
            .insert("room_bytes".to_owned(), Value::from(failure.room_bytes));
    } else {
        job.args.remove("room_bytes");
    }
    let Some(at) = failure::next_try(kind, times, now, Some(failure), encoder_busy) else {
        job.until = Some(Until::Encoder);
        diag::warn(
            "jobs",
            &format!("{}: {}; waiting for the encoder", job.key, failure.message),
        );
        return None;
    };
    job.retry_at = Some(at);
    diag::warn(
        "jobs",
        &format!(
            "{}: {} ({}); trying it again by itself at {}",
            job.key,
            failure.message,
            kind.name(),
            iso(at)
        ),
    );
    Some(at)
}

/// A moment as an ISO 8601 UTC time, to the millisecond (`Date.toISOString`).
pub fn iso(ms: u64) -> String {
    let days = ms / 86_400_000;
    let rest = ms % 86_400_000;
    let (year, month, day) = civil(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rest / 3_600_000,
        rest / 60_000 % 60,
        rest / 1000 % 60,
        rest % 1000
    )
}

/// Days since 1970-01-01 as a calendar date (Howard Hinnant's `civil_from_days`).
pub fn civil(days: u64) -> (i64, u64, u64) {
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        if m <= 2 { y + 1 } else { y },
        u64::try_from(m).unwrap_or(1),
        u64::try_from(d).unwrap_or(1),
    )
}

// ---------------------------------------------------------------- shown beside the table

impl Inner {
    /// Adds a module's work to what `edit jobs` lists, and its cancel when it has one. The number undoes it (`unshow`).
    pub fn show(
        &self,
        list: impl Fn() -> Vec<Shown> + Send + Sync + 'static,
        cancel: Option<CancelBy>,
    ) -> u64 {
        let id = self.hold_ids.fetch_add(1, Ordering::Relaxed);
        self.shown_by.write().push((id, Arc::new(list)));
        if let Some(cancel) = cancel {
            self.cancel_by.write().push((id, cancel));
        }
        id
    }

    pub fn unshow(&self, id: u64) {
        self.shown_by.write().retain(|(one, _)| *one != id);
        self.cancel_by.write().retain(|(one, _)| *one != id);
    }

    /// Adds a cancel for keys listed by another.
    pub fn cancels(
        &self,
        cancel: impl Fn(&str) -> Option<Cancelled> + Send + Sync + 'static,
    ) -> u64 {
        let id = self.hold_ids.fetch_add(1, Ordering::Relaxed);
        self.cancel_by.write().push((id, Arc::new(cancel)));
        id
    }

    /// Cancels work shown beside the table by its key: what was kept and dropped; `None` when no module owns the key.
    pub fn cancel_shown(&self, key: &str) -> Option<Cancelled> {
        let cancels: Vec<CancelBy> = self
            .cancel_by
            .read()
            .iter()
            .map(|(_, one)| Arc::clone(one))
            .collect();
        cancels.into_iter().find_map(|cancel| {
            cancel(key).map(|done| Cancelled {
                cancelled: key.to_owned(),
                ..done
            })
        })
    }

    /// Every module's work shown beside the table, each key once, as the state furthest along.
    pub fn shown_now(&self) -> Vec<Shown> {
        let lists: Vec<ShownBy> = self
            .shown_by
            .read()
            .iter()
            .map(|(_, one)| Arc::clone(one))
            .collect();
        let rank = |state: State| match state {
            State::Running => 3,
            State::Waiting => 2,
            _ => 1,
        };
        let mut by_key: Vec<Shown> = Vec::new();
        for list in lists {
            for one in list() {
                match by_key.iter_mut().find(|before| before.key == one.key) {
                    Some(before) => {
                        if rank(one.state) > rank(before.state)
                            || (rank(one.state) == rank(before.state)
                                && one.updated_ms >= before.updated_ms)
                        {
                            *before = one;
                        }
                    }
                    None => by_key.push(one),
                }
            }
        }
        by_key
    }
}

// ---------------------------------------------------------------- restarts

impl Inner {
    /// The jobs the last run left unfinished, to start again: each stays listed, its count raised and saved before
    /// it's handed back. One cut short twice in a row waits (an agent's turn is given up). Only `kinds`, when given.
    pub fn take_over(&self, kinds: Option<&[String]>) -> Vec<Job> {
        self.take_over_of(kinds, None)
    }

    /// Whose work may go on from now on.
    pub fn use_who(&self, who: impl Fn() -> Who + Send + Sync + 'static) {
        *self.who.write() = Some(Arc::new(who));
    }

    fn may_run(&self) -> impl Fn(&Job) -> bool {
        let who = self.who.read().as_ref().map(|who| who());
        move |job| {
            who.as_ref()
                .is_none_or(|who| who.may_run(job.rest.get(LEFT_BY).and_then(Value::as_str)))
        }
    }

    /// Marks the work still to do as `person`'s, who has signed out.
    pub fn left_by(&self, person: &str) {
        self.change(|jobs| {
            let mut changed = false;
            for job in jobs.iter_mut().filter(|job| job.live()) {
                if !job.rest.contains_key(LEFT_BY) {
                    job.rest.insert(LEFT_BY.to_owned(), json!(person));
                    changed = true;
                }
            }
            (changed, ())
        });
    }

    /// Someone signed in: what a start left alone and is theirs goes on.
    pub async fn signed_in(&self) {
        let Some(me) = self.me.upgrade() else {
            return;
        };
        let Some(resumers) = self.runner.lock().resumers.clone() else {
            return;
        };
        let left = std::mem::take(&mut *self.waiting_for_them.lock());
        if left.is_empty() {
            return;
        }
        let looked = Arc::clone(&me);
        let taken = tokio::task::spawn_blocking(move || looked.take_over_of(None, Some(&left)))
            .await
            .unwrap_or_default();
        start_all(&me, taken, &resumers, "restart").await;
    }

    fn take_over_of(&self, kinds: Option<&[String]>, only: Option<&HashSet<String>>) -> Vec<Job> {
        let may_run = self.may_run();
        let planned = self.was_planned();
        let kept = if kinds.is_none() {
            self.held()
        } else {
            Vec::new()
        };
        let wanted = |kind: &str| kinds.is_none_or(|kinds| kinds.iter().any(|one| one == kind));
        let encoder_busy = self.encoder_is_busy();
        let (out, gave_up) = self.change(|jobs| {
            let mut changed = false;
            let mut out = Vec::new();
            let mut gave_up = Vec::new();
            for job in jobs.iter_mut() {
                // Given up for restarts by an older build: waits now, tried again in a minute by itself.
                if job.state == State::GivenUp
                    && job.kind != "turn"
                    && job
                        .given_up
                        .as_deref()
                        .unwrap_or("")
                        .starts_with("cut short by")
                    && wanted(&job.kind)
                {
                    let why = job.given_up.clone().unwrap_or_else(|| "given up".to_owned());
                    postpone(job, &Failure::new(why), encoder_busy);
                    job.retry_at = Some(now_ms() + failure::scaled(60_000));
                    job.crashy = Some(true);
                    changed = true;
                    continue;
                }
                if !job.live()
                    || !wanted(&job.kind)
                    || kept.contains(&job.kind)
                    || only.is_some_and(|only| !only.contains(&job.key))
                {
                    continue;
                }
                if !may_run(job) {
                    self.waiting_for_them.lock().insert(job.key.clone());
                    continue;
                }
                changed |= job.rest.remove(LEFT_BY).is_some();
                // Waiting on a time, the encoder or the person: not cut short by the restart.
                if job.asleep() {
                    continue;
                }
                changed = true;
                if planned {
                    out.push(job.clone());
                } else if job.attempts >= IN_A_ROW && job.kind != "turn" {
                    let why = format!("cut short by {} restarts in a row", job.attempts + 1);
                    postpone(job, &Failure::new(why), encoder_busy);
                    job.crashy = Some(true);
                } else if job.attempts >= IN_A_ROW {
                    job.state = State::GivenUp;
                    job.given_up =
                        Some(format!("cut short by {} restarts in a row", job.attempts + 1));
                    gave_up.push(job.clone());
                    diag::warn(
                        "jobs",
                        &format!(
                            "{} was cut short {} times; not starting it again (kept; unstick starts it again)",
                            job.key,
                            job.attempts + 1
                        ),
                    );
                } else {
                    job.attempts += 1;
                    out.push(job.clone());
                }
            }
            (changed, (out, gave_up))
        });
        for job in gave_up {
            let tell = self.giving_up.read().get(&job.kind).cloned();
            if let Some(tell) = tell {
                tell(&job);
            }
        }
        out
    }

    /// `tell` hears of each `kind` job given up from now on (the last one registered for the kind).
    pub fn when_given_up(&self, kind: &str, tell: impl Fn(&Job) + Send + Sync + 'static) {
        self.giving_up
            .write()
            .insert(kind.to_owned(), Arc::new(tell));
    }

    fn restart_note(&self) -> PathBuf {
        self.home.join("restart.json")
    }

    /// Noted just before Edit restarts itself on purpose: the next start carries every job on without counting it.
    pub fn planned_restart(&self) {
        let note = json!({ "at": now_ms(), "pid": std::process::id() });
        if let Err(error) = write_atomic(&self.restart_note(), note.to_string().as_bytes()) {
            diag::warn(
                "jobs",
                &format!("couldn't note the planned restart: {error}"),
            );
        }
    }

    /// Whether this start follows a planned restart (read once, then forgotten).
    fn was_planned(&self) -> bool {
        let path = self.restart_note();
        let Ok(text) = std::fs::read_to_string(&path) else {
            return false;
        };
        let _ = std::fs::remove_file(&path);
        let at = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|note| note.get("at").and_then(Value::as_f64))
            .unwrap_or(0.0);
        (now_ms() as f64 - at) < PLANNED_MS as f64
    }

    /// Whether a sleeping job is due: its time has come, or the encoder it waits for is free, and its room is there.
    fn due(&self, job: &Job, now: u64, encoder_busy: bool) -> bool {
        if !job.asleep() || job.until == Some(Until::Person) {
            return false;
        }
        if job.until == Some(Until::Encoder) && encoder_busy {
            return false;
        }
        if job.retry_at.is_some_and(|at| at > now) {
            return false;
        }
        let bytes = job
            .args
            .get("room_bytes")
            .and_then(Value::as_f64)
            .filter(|bytes| *bytes > 0.0);
        let Some(bytes) = bytes else {
            return true;
        };
        job.retry_at
            .is_some_and(|at| now.saturating_sub(at) >= get(&self.timing.room_try_anyway_ms))
            || self.has_room(bytes as u64)
    }

    /// The waiting jobs that are due, marked running and handed back (their count untouched). Only `kinds`, when given.
    pub fn due_now(&self, kinds: Option<&[String]>) -> Vec<Job> {
        let now = now_ms();
        let kept = self.held();
        let may_run = self.may_run();
        let encoder_busy = self.encoder_is_busy();
        self.change(|jobs| {
            // Work put off for restarts in a row goes one at a time: none while another is under way, one a round.
            let mut put_off_going = jobs.iter().any(|job| {
                job.state == State::Running
                    && job.crashy == Some(true)
                    && now.saturating_sub(job.updated_ms) < PUT_OFF_RUN_MS
            });
            let mut out = Vec::new();
            for job in jobs.iter_mut() {
                if !self.due(job, now, encoder_busy)
                    || kinds.is_some_and(|kinds| !kinds.contains(&job.kind))
                    || kept.contains(&job.kind)
                    || !may_run(job)
                {
                    continue;
                }
                job.rest.remove(LEFT_BY);
                if job.crashy == Some(true) {
                    if put_off_going {
                        continue;
                    }
                    put_off_going = true;
                }
                job.state = State::Running;
                job.retry_at = None;
                job.until = None;
                job.why = None;
                job.updated_ms = now;
                out.push(job.clone());
            }
            (!out.is_empty(), out)
        })
    }

    /// The trouble is over (the relay answered again, the machine woke): every job waiting on something that passes
    /// is due now, a few seconds apart, and woken. The same kind of signal again within seconds wakes nothing it
    /// just woke. Returns the keys woken.
    pub fn wake_passing(&self, why: &str) -> Vec<String> {
        let now = now_ms();
        let signal = if why.starts_with("the machine woke") {
            "woke".to_owned()
        } else {
            why.to_owned()
        };
        let again_ms = failure::scaled(10_000).max(1_000);
        let woken: HashMap<String, (String, u64)> = {
            let mut woken = self.last_woken.lock();
            woken.retain(|_, (_, at)| now.saturating_sub(*at) < again_ms);
            woken.clone()
        };
        let (keys, later) = self.change(|jobs| {
            let mut keys: Vec<String> = Vec::new();
            let mut later: Vec<u64> = Vec::new();
            for job in jobs.iter_mut() {
                let Some(retry_at) = job.retry_at else {
                    continue;
                };
                if job.state != State::Waiting || retry_at <= now {
                    continue;
                }
                if woken.get(&job.key).is_some_and(|(one, _)| *one == signal) {
                    continue;
                }
                let on = job
                    .args
                    .get("waiting_on")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let Some(said) = job.why.clone().or_else(|| on.clone()) else {
                    continue;
                };
                let kind = if job.why.is_none() {
                    if on.as_deref() == Some("passing") {
                        FailureKind::Passing
                    } else {
                        FailureKind::Broken
                    }
                } else {
                    failure::kind_of(&Failure::new(said))
                };
                if kind != FailureKind::Passing && kind != FailureKind::Signin {
                    continue;
                }
                let at = now + keys.len() as u64 * failure::scaled(3_000);
                job.retry_at = Some(at);
                if !keys.is_empty() {
                    later.push(at);
                }
                keys.push(job.key.clone());
            }
            (!keys.is_empty(), (keys, later))
        });
        {
            let mut woken = self.last_woken.lock();
            for key in &keys {
                woken.insert(key.clone(), (signal.clone(), now));
            }
        }
        if !keys.is_empty() {
            diag::info(
                "jobs",
                &format!(
                    "{why}: {} waiting job{} woken ({})",
                    keys.len(),
                    if keys.len() == 1 { "" } else { "s" },
                    keys.join(", ")
                ),
            );
        }
        for at in later {
            self.wake_at_any(at);
        }
        self.wake_soon();
        keys
    }

    /// Job `key`, waiting for its next try, is tried now: what it waited on is there. False when it isn't waiting.
    pub fn wake_now(&self, key: &str, why: &str) -> bool {
        let now = now_ms();
        let woke = self.change(|jobs| {
            let Some(job) = jobs.iter_mut().find(|job| {
                job.key == key
                    && job.state == State::Waiting
                    && job.retry_at.is_some_and(|at| at > now)
            }) else {
                return (false, false);
            };
            job.retry_at = Some(now);
            (true, true)
        });
        if woke {
            diag::info("jobs", &format!("{key}: {why}; tried again now"));
            self.wake_soon();
        }
        woke
    }
}

// ---------------------------------------------------------------- what nothing moves

impl Inner {
    /// Rows nothing in this run holds that say running, unnoted for `unowned_ms`: put to wait, tried again by
    /// themselves. Returns their keys.
    pub fn cut_short_unowned(&self, now: u64) -> Vec<String> {
        let kept = self.held();
        let owners: HashSet<String> = self.owners.lock().clone();
        let may_run = self.may_run();
        let unowned_ms = failure::scaled(get(&self.timing.unowned_ms));
        let encoder_busy = self.encoder_is_busy();
        let keys = self.change(|jobs| {
            let mut keys = Vec::new();
            for job in jobs.iter_mut() {
                // An agent's turn is carried on only within minutes of a restart: its own minute's note holds it.
                if job.state != State::Running
                    || job.kind == "turn"
                    || kept.contains(&job.kind)
                    || owners.contains(&job.key)
                    || !may_run(job)
                {
                    continue;
                }
                if now.saturating_sub(job.updated_ms) < unowned_ms {
                    continue;
                }
                postpone(
                    job,
                    &Failure::new("cut short: nothing was running"),
                    encoder_busy,
                );
                keys.push(job.key.clone());
            }
            (!keys.is_empty(), keys)
        });
        if !keys.is_empty() {
            diag::warn(
                "jobs",
                &format!(
                    "{} row{} said running with nothing running, put to wait ({})",
                    keys.len(),
                    if keys.len() == 1 { "" } else { "s" },
                    keys.join(", ")
                ),
            );
        }
        keys
    }

    /// The running rows nothing has noted for `still_ms`, oldest first; each said in the log once as it crosses the
    /// line. It stops nothing: slow isn't stuck.
    pub fn still(&self, now: u64) -> Vec<Job> {
        let still_ms = get(&self.timing.still_ms);
        let mut rows: Vec<Job> = self
            .list()
            .into_iter()
            .filter(|job| {
                job.state == State::Running && now.saturating_sub(job.updated_ms) > still_ms
            })
            .collect();
        rows.sort_by_key(|job| job.updated_ms);
        let mut said = self.said_still.lock();
        for job in &rows {
            if said.get(&job.key) == Some(&job.updated_ms) {
                continue;
            }
            said.insert(job.key.clone(), job.updated_ms);
            let held = if self.owned(&job.key) {
                ""
            } else {
                " (nothing holds it)"
            };
            diag::warn("jobs", &format!("{}{held}", still_line(job, now)));
        }
        said.retain(|key, _| rows.iter().any(|job| job.key == *key));
        rows
    }

    /// Whether a running row has been still for `still_ms` (a wait on it ends as stalled).
    pub fn is_still(&self, job: &Job, now: u64) -> bool {
        job.state == State::Running
            && now.saturating_sub(job.updated_ms) > get(&self.timing.still_ms)
    }
}

/// A still row's line: "Job export:p1: running, nothing noted for 20 min (step uploading)".
pub fn still_line(job: &Job, now: u64) -> String {
    let minutes = (now.saturating_sub(job.updated_ms) as f64 / 60_000.0).round();
    let step = job
        .step
        .as_ref()
        .map_or_else(String::new, |step| format!(" (step {step})"));
    format!(
        "Job {}: running, nothing noted for {minutes} min{step}",
        job.key
    )
}

// ---------------------------------------------------------------- held

impl Inner {
    fn held_file(&self) -> PathBuf {
        self.home.join("held-work.json")
    }

    /// Work an admin held back: its kinds aren't started again after a restart, nor woken, until `release`.
    pub fn held(&self) -> Vec<String> {
        std::fs::read_to_string(self.held_file())
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| match value.get("kinds") {
                Some(Value::Array(kinds)) => Some(
                    kinds
                        .iter()
                        .filter_map(|kind| kind.as_str().map(str::to_owned))
                        .collect(),
                ),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// Holds `kinds` back from now (added to what's held).
    pub fn hold(&self, kinds: &[String]) -> Vec<String> {
        let mut next = self.held();
        for kind in kinds {
            if !next.contains(kind) {
                next.push(kind.clone());
            }
        }
        let note = json!({ "kinds": next, "at": now_ms() });
        if let Err(error) = write_atomic(&self.held_file(), note.to_string().as_bytes()) {
            diag::warn("jobs", &format!("couldn't hold the work back: {error}"));
        }
        next
    }

    /// Lets what was held go: its jobs started now (this run's resumers). The kinds that were held.
    pub async fn release(&self) -> Vec<String> {
        let Some(me) = self.me.upgrade() else {
            return Vec::new();
        };
        let kinds = self.held();
        let _ = std::fs::remove_file(self.held_file());
        let resumers = self.runner.lock().resumers.clone();
        if let (false, Some(resumers)) = (kinds.is_empty(), resumers) {
            let taken = {
                let me = Arc::clone(&me);
                let kinds = kinds.clone();
                tokio::task::spawn_blocking(move || me.take_over(Some(&kinds)))
                    .await
                    .unwrap_or_default()
            };
            start_all(&me, taken, &resumers, "restart").await;
        }
        kinds
    }

    /// The jobs not started again any more, for the diagnostics.
    pub fn given_up(&self) -> Vec<Job> {
        self.list()
            .into_iter()
            .filter(|job| job.state == State::GivenUp)
            .collect()
    }

    /// The jobs put off, waiting to be tried again by themselves, for the diagnostics.
    pub fn put_off_now(&self) -> Vec<Job> {
        self.list()
            .into_iter()
            .filter(|job| job.state == State::Waiting && job.put_off.is_some())
            .collect()
    }
}

// ---------------------------------------------------------------- the runner

impl Inner {
    /// Starts again what the last run left unfinished, and wakes the waiting jobs as they fall due from now until
    /// Edit quits (or `stop`). A resumer that fails is settled; one still starting after `resume_ms` is left to it.
    /// Runs on the caller's Tokio runtime; resolves once every resumer has started (or was left to it).
    pub async fn resume(&self, resumers: Resumers) {
        let Some(me) = self.me.upgrade() else {
            return;
        };
        let resumers = Arc::new(resumers);
        {
            let mut runner = self.runner.lock();
            runner.resumers = Some(Arc::clone(&resumers));
            runner.handle = Some(tokio::runtime::Handle::current());
        }
        self.keep_waking();
        let looked = Arc::clone(&me);
        let (taken, soon) = tokio::task::spawn_blocking(move || {
            let me = looked;
            let taken = me.take_over(None);
            // A wait already there as this run starts gets its timer too when it's due before the next look.
            let soon = me
                .list()
                .iter()
                .filter(|job| job.asleep())
                .filter_map(|job| job.retry_at)
                .min();
            (taken, soon)
        })
        .await
        .unwrap_or_default();
        if let Some(soon) = soon {
            self.wake_at(soon);
        }
        start_all(&me, taken, &resumers, "restart").await;
    }

    /// The resumers in from now on without starting anything (tests wake waiting jobs with them).
    pub fn use_resumers(&self, resumers: Resumers) {
        let mut runner = self.runner.lock();
        runner.resumers = Some(Arc::new(resumers));
        if runner.handle.is_none() {
            runner.handle = tokio::runtime::Handle::try_current().ok();
        }
    }

    /// Stops the runner's timers (the server is stopping). Jobs under way are their owners' to stop.
    pub fn stop(&self) {
        let mut runner = self.runner.lock();
        if let Some(waking) = runner.waking.take() {
            waking.abort();
        }
        if let Some((_, timer)) = runner.soonest.take() {
            timer.abort();
        }
        runner.resumers = None;
    }

    /// Only a live platform sets this heartbeat. A long gap means the
    /// machine slept and sign-in recovery has not completed yet.
    pub(crate) fn note_awake(&self, now: u64) {
        self.awake_at.store(now, Ordering::Release);
    }

    fn waiting_for_wake(&self) -> bool {
        let beat = self.awake_at.load(Ordering::Acquire);
        beat > 0 && now_ms().saturating_sub(beat) > WAKE_GAP_MS
    }

    /// Starts the waiting jobs that are due now (the 30-second look does this; tests call it).
    pub async fn wake(&self, kinds: Option<Vec<String>>) {
        if self.waiting_for_wake() {
            return;
        }
        let Some(resumers) = self.runner.lock().resumers.clone() else {
            return;
        };
        let Some(me) = self.me.upgrade() else {
            return;
        };
        let looked = Arc::clone(&me);
        let due = tokio::task::spawn_blocking(move || looked.due_now(kinds.as_deref()))
            .await
            .unwrap_or_default();
        if !due.is_empty() {
            start_all(&me, due, &resumers, "waited").await;
        }
    }

    /// The 30-second look, from now until the runner stops or the table is let go of: rows nothing holds put to
    /// wait, still rows said, and what's due woken. A look late by more than two beats (the machine slept) is
    /// skipped: the wake's own signal wakes what fell due (`wake_passing`).
    fn keep_waking(&self) {
        let mut runner = self.runner.lock();
        if runner.waking.is_some() {
            return;
        }
        let Some(handle) = runner.handle.clone() else {
            return;
        };
        let weak = self.me.clone();
        runner.waking = Some(handle.spawn(async move {
            let mut last = tokio::time::Instant::now();
            loop {
                let every = weak
                    .upgrade()
                    .map_or(30_000, |me| get(&me.timing.wake_ms))
                    .max(10);
                // Ends when the table is let go of (the server stopped) or `stop` aborts it.
                tokio::time::sleep(Duration::from_millis(every)).await;
                let Some(me) = weak.upgrade() else {
                    return;
                };
                let now = tokio::time::Instant::now();
                let gap = now.duration_since(last);
                last = now;
                if me.waiting_for_wake() || gap > Duration::from_millis(every * 2 + 10_000) {
                    continue;
                }
                let looked = Arc::clone(&me);
                let _ = tokio::task::spawn_blocking(move || {
                    let now = now_ms();
                    looked.cut_short_unowned(now);
                    looked.still(now);
                })
                .await;
                me.wake(None).await;
            }
        }));
    }

    /// A wait falls due sooner than the next look: a timer for it, so it goes when it's due. Only with the runner in.
    pub fn wake_at(&self, at: u64) {
        let wait = at.saturating_sub(now_ms());
        if wait >= get(&self.timing.wake_ms) {
            return;
        }
        self.wake_at_any(at);
    }

    fn wake_at_any(&self, at: u64) {
        let mut runner = self.runner.lock();
        if runner.resumers.is_none() {
            return;
        }
        let Some(handle) = runner.handle.clone() else {
            return;
        };
        if runner.soonest.as_ref().is_some_and(|(set, _)| *set <= at) {
            return;
        }
        if let Some((_, timer)) = runner.soonest.take() {
            timer.abort();
        }
        let me = self.me.clone();
        let wait = at.saturating_sub(now_ms()) + 50;
        let timer = handle.spawn(async move {
            // Ends at its time, or when a sooner one replaces it (aborted).
            tokio::time::sleep(Duration::from_millis(wait)).await;
            let Some(me) = me.upgrade() else {
                return;
            };
            {
                let mut runner = me.runner.lock();
                if runner.soonest.as_ref().is_some_and(|(set, _)| *set == at) {
                    runner.soonest = None;
                }
            }
            me.wake(None).await;
            // Whatever is due next before the next look gets its own timer.
            let next = me
                .list()
                .iter()
                .filter(|job| job.asleep())
                .filter_map(|job| job.retry_at)
                .filter(|later| *later > now_ms())
                .min();
            if let Some(next) = next {
                me.wake_at(next);
            }
        });
        runner.soonest = Some((at, timer));
    }

    /// Wakes what's due now, off the caller (a signal from sync code).
    fn wake_soon(&self) {
        let Some(handle) = self.runner.lock().handle.clone() else {
            return;
        };
        let me = self.me.clone();
        handle.spawn(async move {
            if let Some(me) = me.upgrade() {
                me.wake(None).await;
            }
        });
    }

    /// Unstick: the given-up jobs and those put off, their counts cleared and started again now if this run's
    /// resumers are in. Returns their keys.
    pub async fn start_given_up(&self) -> Vec<String> {
        let Some(me) = self.me.upgrade() else {
            return Vec::new();
        };
        let looked = Arc::clone(&me);
        let revived = tokio::task::spawn_blocking(move || {
            let me = looked;
            me.change(|jobs| {
                let mut revived = Vec::new();
                for job in jobs.iter_mut() {
                    if job.state != State::GivenUp
                        && !(job.state == State::Waiting && job.put_off.is_some())
                    {
                        continue;
                    }
                    job.given_up = None;
                    job.retry_at = None;
                    job.put_off = None;
                    job.crashy = None;
                    job.why = None;
                    job.state = State::Running;
                    job.attempts = 0;
                    revived.push(job.clone());
                }
                (!revived.is_empty(), revived)
            })
        })
        .await
        .unwrap_or_default();
        let keys = revived.iter().map(|job| job.key.clone()).collect();
        let resumers = self.runner.lock().resumers.clone();
        if let (false, Some(resumers)) = (revived.is_empty(), resumers) {
            start_all(&me, revived, &resumers, "restart").await;
        }
        keys
    }
}

/// Starts the rows handed over. Those that may be what brings the server down (put off for restarts in a row, or cut
/// short twice in a row) go one at a time, after the rest have started; the rest start together.
async fn start_all(me: &Arc<Inner>, list: Vec<Job>, resumers: &Arc<Resumers>, why: &'static str) {
    for job in &list {
        if resumers.contains_key(&job.kind) {
            me.own(&job.key);
        }
    }
    let alone = |job: &Job| job.crashy == Some(true) || job.attempts >= IN_A_ROW;
    let (lonely, together): (Vec<Job>, Vec<Job>) = list.into_iter().partition(alone);
    let mut going = Vec::new();
    for job in together {
        let Some(run) = resumers.get(&job.kind).cloned() else {
            continue;
        };
        going.push(tokio::spawn(started(Arc::clone(me), job, run, why)));
    }
    for one in going {
        let _ = one.await;
    }
    for job in lonely {
        let Some(run) = resumers.get(&job.kind).cloned() else {
            continue;
        };
        started(Arc::clone(me), job, run, why).await;
    }
}

/// Runs one resumer; still starting after `resume_ms`, it's left to it and the next goes on, its failure, however
/// late, settled all the same.
async fn started(me: Arc<Inner>, job: Job, run: Resumer, why: &'static str) {
    let say = |job: &Job| {
        let from = job
            .step
            .as_ref()
            .map_or_else(String::new, |step| format!(" from {step}"));
        let reason = if why == "restart" {
            "cut short by a restart"
        } else {
            "its wait is over"
        };
        diag::info(
            "jobs",
            &format!("starting {} again{from} ({reason})", job.key),
        );
    };
    let mut going = tokio::spawn(run(job.clone()));
    let patience = Duration::from_millis(get(&me.timing.resume_ms));
    match tokio::time::timeout(patience, &mut going).await {
        Ok(Ok(Ok(()))) => say(&job),
        Ok(Ok(Err(error))) => {
            if !matches!(error, Resume::Gone(_)) {
                say(&job);
            }
            failed_to_start(&me, &job, error);
        }
        Ok(Err(crashed)) => {
            say(&job);
            failed_to_start(
                &me,
                &job,
                Resume::Failed(Failure::of(
                    FailureKind::Broken,
                    format!("its resumer crashed ({crashed}); this is a bug in Edit"),
                )),
            );
        }
        Err(_) => {
            say(&job);
            diag::warn(
                "jobs",
                &format!(
                    "{} is still starting after {} s; the others go on",
                    job.key,
                    patience.as_secs()
                ),
            );
            // Left to it: its failure, however late, is settled all the same.
            tokio::spawn(async move {
                match going.await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => failed_to_start(&me, &job, error),
                    Err(crashed) => failed_to_start(
                        &me,
                        &job,
                        Resume::Failed(Failure::of(
                            FailureKind::Broken,
                            format!("its resumer crashed ({crashed}); this is a bug in Edit"),
                        )),
                    ),
                }
            });
        }
    }
}

/// A resumer failed: crossed off when what it needs is gone, else it waits by what it is (a turn is kept).
fn failed_to_start(me: &Inner, job: &Job, error: Resume) {
    match error {
        Resume::Gone(why) => {
            me.end(&job.key);
            diag::info("jobs", &format!("not starting {} again: {why}", job.key));
        }
        Resume::Failed(failure) if job.kind != "turn" => {
            me.wait(&job.key, &failure, None);
        }
        Resume::Failed(failure) => {
            me.disown(&job.key);
            diag::warn(
                "jobs",
                &format!(
                    "couldn't start {} again (kept for the next start): {failure}",
                    job.key
                ),
            );
        }
    }
}

// ---------------------------------------------------------------- progress

/// A chunked job's progress, from what it notes in its args (jobs.ts `chunkProgress`).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ChunkProgress {
    pub fraction: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chunks: Option<(u64, u64)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<(u64, u64)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eta_s: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed_x: Option<f64>,
}

pub fn chunk_progress(job: &Job, now: u64) -> Option<ChunkProgress> {
    let number = |name: &str| job.args.get(name).and_then(Value::as_f64);
    let fraction = number("fraction")?;
    let moved = fraction - number("chunks_from").unwrap_or(0.0);
    let files = match (number("file_index"), number("file_count")) {
        (Some(index), Some(count)) if count > 0.0 => Some((index, count)),
        _ => None,
    };
    let remaining = match files {
        None => (1.0 - fraction).max(0.0),
        Some((index, count)) => (count - (index - 1.0 + fraction)).max(0.0),
    };
    let since = number("chunks_since_ms");
    let measuring = job.state == State::Running && since.is_some() && moved >= MEASURED_SHARE;
    let elapsed = since.map_or(0.0, |since| now as f64 - since);
    let eta = measuring.then(|| ((elapsed * remaining) / moved / 1000.0).round().max(0.0) as u64);
    let speed = number("media_seconds")
        .filter(|seconds| measuring && *seconds > 0.0)
        .map(|seconds| (moved * seconds) / (elapsed / 1000.0).max(1.0))
        .filter(|speed| speed.is_finite())
        .map(|speed| (speed * 100.0).round() / 100.0);
    let chunks = match (number("chunks_done"), number("chunks_total")) {
        (Some(done), Some(total)) if total > 0.0 => Some((done as u64, total as u64)),
        _ => None,
    };
    Some(ChunkProgress {
        fraction,
        chunks,
        files: files.map(|(index, count)| (index as u64, count as u64)),
        eta_s: eta,
        speed_x: speed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missed_platform_heartbeat_holds_due_work_until_sign_in_recovery() {
        let home = tempfile::tempdir().unwrap();
        let jobs = Jobs::new(home.path());
        assert!(!jobs.waiting_for_wake());
        jobs.note_awake(now_ms().saturating_sub(WAKE_GAP_MS + 1));
        assert!(jobs.waiting_for_wake());
        jobs.note_awake(now_ms());
        assert!(!jobs.waiting_for_wake());
    }

    #[test]
    fn a_job_is_written_as_it_goes_and_crossed_off_when_done() {
        let home = tempfile::tempdir().unwrap();
        let jobs = Jobs::new(home.path());
        let key = jobs.begin("export", "p1", Map::new(), "", Some("exporting"));
        assert_eq!(key, "export:p1");
        assert!(jobs.owned(&key));
        let mut made = Map::new();
        made.insert("chunks".to_owned(), Value::from(3));
        jobs.step(&key, "joining", made);
        let row = jobs.get(&key).unwrap();
        assert_eq!(row.step.as_deref(), Some("joining"));
        assert_eq!(row.args["chunks"], 3);
        assert_eq!(row.args["steps_seen"], json!(["joining"]));
        // The file is readable by hand: an array of plain objects.
        let text = std::fs::read_to_string(home.path().join("jobs.json")).unwrap();
        assert!(text.starts_with("[\n {"));
        jobs.end(&key);
        assert!(jobs.get(&key).is_none());
        assert!(jobs.crossed_off_recently(&key));
        assert!(!jobs.owned(&key));
    }

    #[test]
    fn fields_it_doesnt_know_and_rows_it_cant_read_are_kept() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("jobs.json"),
            r#"[{"key":"watch:p1","kind":"watch","project":"p1","args":null,"state":"waiting","attempts":2,"started_ms":1,"updated_ms":2,"retry_at":99,"until":"person","lease":"x"},
               {"key":"odd:p2","state":"sideways"}, {"no":"key"}]"#,
        )
        .unwrap();
        let jobs = Jobs::new(home.path());
        jobs.settle("watch:p1", State::Failed, Some("the network"), Some("dev"));
        let row = jobs.get("watch:p1").unwrap();
        assert_eq!(row.rest["lease"], "x");
        assert_eq!(row.attempts, 2);
        assert_eq!(row.error.as_deref(), Some("the network"));
        // Getting further, it's no longer waiting on anything.
        jobs.step("watch:p1", "watching", Map::new());
        let row = jobs.get("watch:p1").unwrap();
        assert!(row.retry_at.is_none() && row.until.is_none());
        assert_eq!(row.state, State::Running);
        assert_eq!(row.attempts, 0);
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(home.path().join("jobs.json")).unwrap())
                .unwrap();
        let rows = written.as_array().unwrap();
        // The row it can't read is written back as it was; the one with no key is dropped (as Bun drops it).
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .any(|row| row["key"] == "odd:p2" && row["state"] == "sideways"));
    }

    #[test]
    fn a_passing_failure_waits_and_the_same_one_four_times_is_broken() {
        let home = tempfile::tempdir().unwrap();
        let jobs = Jobs::new(home.path());
        let key = jobs.begin("share", "p1", Map::new(), "", Some("uploading"));
        let at = jobs.wait(&key, &Failure::new("connection reset by peer"), None);
        let row = jobs.get(&key).unwrap();
        assert_eq!(row.state, State::Waiting);
        assert_eq!(row.put_off, Some(1));
        assert_eq!(row.retry_at, at);
        assert!(at.unwrap() > now_ms() + failure::scaled(50_000));
        // A refusal nothing recognises, the same each time: broken on the fourth.
        for _ in 0..3 {
            jobs.begin("share", "p1", Map::new(), "", Some("uploading"));
            jobs.wait(&key, &Failure::new("the relay said no"), None);
        }
        assert_eq!(jobs.get(&key).unwrap().state, State::Waiting);
        jobs.begin("share", "p1", Map::new(), "", Some("uploading"));
        assert_eq!(
            jobs.wait(&key, &Failure::new("the relay said no"), None),
            None
        );
        let row = jobs.get(&key).unwrap();
        assert_eq!(row.state, State::Failed);
        assert_eq!(row.error.as_deref(), Some("the relay said no"));
    }

    #[test]
    fn chunk_progress_measures_its_time_left() {
        let mut job = fresh("clean", "p1", Map::new(), "", None, None);
        assert!(chunk_progress(&job, 0).is_none());
        job.args = serde_json::from_value(json!({ "fraction": 0.5, "chunks_from": 0.0, "chunks_since_ms": 0, "chunks_done": 5, "chunks_total": 10, "media_seconds": 100 })).unwrap();
        let now = chunk_progress(&job, 10_000).unwrap();
        assert_eq!(now.chunks, Some((5, 10)));
        assert_eq!(now.eta_s, Some(10));
        assert_eq!(now.speed_x, Some(5.0));
        assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso(1_765_670_400_123), "2025-12-14T00:00:00.123Z");
    }
}
