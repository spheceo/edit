//! Exports (apps/server/src/exports.ts): a durable queue on this computer, its `export` events, the files it may hand
//! out, with the engine in-process (`edit_engine::render`'s own calls on threads of their own, never a job handed
//! across a bridge).
//!
//! An export asked for is checked first (its footage here, `missing_media`; the room on the disks, `export_bar`;
//! the file it writes isn't the footage it reads; no other export of the project or into the same file), its
//! timeline kept (`<home>/jobs/export-<id>.json`) and its row written in the job table (`export:<project>`) before
//! it waits its turn. As many render at once as this computer has encoders and room for (export_capacity.rs); the
//! line is shortest first after what's already running, said with each export's place, what's ahead of it and its
//! time left from this computer's measured pace (export_speeds.rs). Smooth playback's render takes a place here as an
//! export does (`take_turn`), ahead of the line, and gives way to an export someone asks for.
//!
//! Each engine attempt holds private hard links to the graphics it reads. Cloud sync can move the original
//! to the cache and a later render can replace it while the encoder is still opening clips. Links live on
//! the engine thread through its last read, even if the watcher has already given up on a stalled attempt.
//!
//! The engine's render is watched (`watch_engine`): nothing new (its progress, or its join's file growing) for 8
//! minutes stops it and starts it again from the chunks it made, three times at most; told to stop, it has a minute
//! to end before it's left to itself (a stuck encoder session), and the export waits and goes again by itself on a
//! fresh job. On a Mac the rest of the run uses software video encoding after an abandonment. Its bar is
//! `export_bar::ExportBar`'s, never going back. A
//! failure that passes (the disk's room, the cloud's allowance, Drive's limit, a sign-in, the encoder, a dropped connection) waits in the job table and goes
//! again by itself (`resumers`: the same resumer a restart uses, from the timeline kept); anything else fails with
//! Retry (`replay`); retry_after_update tries eligible failures once on a new build.
//!
//! A finished file is listed in `<home>/exports.json` (the Bun server's file too: 30 whole exports a project and 200
//! parts), with its timeline's fingerprint, revision and language, its clip map in `<home>/export-maps/`, and this
//! computer's pace noted. Whether archiving or an approval may delete it is on its record (managed.rs). A channel's
//! watermark goes over it (channel_marks.rs) over the story's stretches, an edit in another language is that edit
//! (in_language.rs).
//!
//! Archive uploads are durable jobs. Previous archived exports and cloud footage excerpts
//! are optional accelerators. Transport streams and failed cloud reads use
//! whole original files (`originals`) before the next render, keeping completed chunks.
//!
//! An export asked for (`start_ready`: the Export button, Retry, the agent's `export`) waits for what it shows to be
//! made first: the edit in a language not made yet (languages.rs), its graphics' renders and its slowed shots
//! (effects/ready.rs). It's in the queue from the start, saying what it waits for; Cancel, a graphic that can't be
//! made or 20 minutes ends the wait, said in words with Retry, and the edit as it is by then is what's exported. The
//! wait keeps the request in jobs.json until the rendered timeline replaces it. `begin` itself refuses an edit with a graphic
//! never rendered (`undrawn`), so none goes out with a clear picture in its place whoever starts it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use edit_core::{Media, Project, ScriptBlock};
use edit_engine::export::{ExportOptions, Format, Plan};
use edit_engine::render::ExportError;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::channel_marks::{Logo, Look};
use crate::effects::ready;
use crate::export_bar::{self, ExportBar, Sizes, JOIN_SHARE, SOUND_SHARE};
use crate::export_capacity::{self, Machine, THIS_MACHINE};
use crate::failure::{self, Failure, Kind};
use crate::files::{is_file, now_ms, write_atomic};
use crate::jobs::{key_of, Job, Resume, Resumers, Settled, State};
use crate::trace::Span;
use crate::App;

pub mod ahead;
mod excerpts;
pub(crate) mod managed;
mod originals;
pub(crate) mod previous;
pub(crate) mod retention;
pub(crate) mod sound;

pub use crate::export_folder::{default_export_path, default_exports_dir, exports_dir};

/// Whole exports a project keeps listed, and parts of it (spans, stretches), apart.
const KEEP_LISTED: usize = 30;
const KEEP_PARTS: usize = 200;
/// Ended exports remembered for the dialog and `GET …/export`.
const KEEP_RECENT: usize = 20;
/// Files exported since the server started, handed out or revealed.
const KEEP_FINISHED: usize = 50;
/// The fewest frames a speed sample (`fresh_fps`) has.
const SPEED_FRAMES: i64 = 1800;
/// A running export's progress is said at most this often (a phase's change at once).
const PROGRESS_EVERY: Duration = Duration::from_millis(250);
/// What an export of footage only the cloud has says while this Edit is signed out.
pub const SIGN_IN_TO_EXPORT: &str = "Sign in to Edit to go on: the export reads its footage from the cloud, and goes by itself once you're signed in.";

/// The watch's clocks (exports.ts `stall`, `abandon`); tests shorten them.
pub struct Tunables {
    /// No progress for this long has stalled a render: it's started again, `tries` times at most.
    pub stall_ms: AtomicU64,
    pub tries: AtomicU64,
    /// Told to stop, the engine has this long to end its job before it's left to itself.
    pub abandon_ms: AtomicU64,
    /// An export waiting on room (memory, the CPU) rather than on one to end is looked at again this often.
    pub recheck_ms: AtomicU64,
}

impl Default for Tunables {
    fn default() -> Self {
        Self {
            stall_ms: AtomicU64::new(8 * 60_000),
            tries: AtomicU64::new(3),
            abandon_ms: AtomicU64::new(60_000),
            recheck_ms: AtomicU64::new(20_000),
        }
    }
}

/// A finished export, kept per project in `<home>/exports.json` (exports.ts `ExportRecord`).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct ExportRecord {
    pub path: String,
    pub name: String,
    pub finished_ms: u64,
    pub seconds: f64,
    pub bytes: Option<u64>,
    pub frames: i64,
    #[serde(default = "yes")]
    pub whole: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<i64>,
    pub format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fresh_fps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitles: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeline: Option<String>,
    #[serde(rename = "cloudKey", default, skip_serializing_if = "Option::is_none")]
    pub cloud_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Fields this server doesn't know yet, kept as they were read.
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

/// A record from before `whole` was kept counts as whole.
fn yes() -> bool {
    true
}

/// An export's state as the dialog and the Exports queue show it (exports.ts `ExportActivity`).
#[derive(Clone, Debug, Default, Serialize)]
pub struct Activity {
    pub id: String,
    pub name: String,
    pub path: String,
    pub state: &'static str,
    pub progress: f64,
    pub updated_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(rename = "onDisk", skip_serializing_if = "Option::is_none")]
    pub on_disk: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share: Option<bool>,
    #[serde(skip)]
    pub by_agent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub made: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eta_s: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_position: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_behind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_length: Option<usize>,
}

/// How an export is started beyond its options (exports.ts `StartExtra`); a restart passes back what it was.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Extra {
    /// The project revision this export was asked from.
    pub rev: Option<u64>,
    /// Upload the finished file to Drive (Slice 5): kept so a restart asks the same.
    pub drive: Option<bool>,
    /// The file stays on this computer and no copy goes to the cloud.
    pub keep_local: bool,
    /// Someone said where the file goes, so it's theirs (managed.rs).
    pub saved: bool,
    /// A share's export: a failure is the share's to try again.
    pub share: bool,
    /// Said beside it in the Exports panel.
    pub note: Option<String>,
    /// A channel's watermark over it (channel_marks.rs `mark_of`).
    pub watermark: Option<String>,
    /// A share's export goes over the review's latest version.
    pub replace: bool,
    /// One of a batch of marked stretches (ranges.rs): kept out of the job table, never resumed alone.
    pub stretch: bool,
    /// A stretch's batch's row, noted as moving as the stretch's render moves.
    pub beats: Option<String>,
    /// The agent's only to check its work: never sent to the cloud, and deleted as its turn ends.
    pub check: bool,
    /// An update retry of a broken render starts without its old chunks.
    pub fresh_chunks: bool,
    /// The edit in this language (in_language.rs); its own when absent.
    pub language: Option<String>,
    /// The edit's own agent asked for it, often only to check its work: its person's bots aren't told of it while that
    /// turn goes on (bots.rs).
    pub by_agent: bool,
}

/// A channel's watermark ready to lay over an edit: its picture here and its look (`resolve_mark`).
#[derive(Clone, Debug)]
pub struct Mark {
    pub logo: Logo,
    pub look: Look,
    /// Its picture's bytes' sha256, for the chunks' keys (the same chunk on any machine).
    pub sha256: String,
}

#[derive(Clone)]
struct Held {
    options: ExportOptions,
    output: PathBuf,
    extra: Extra,
}

struct Running {
    name: String,
    output: String,
    key: String,
    chunks: Option<String>,
    stop: Arc<AtomicBool>,
    cancelled: bool,
    queued: bool,
    timeline: String,
    rev: Option<u64>,
    language: Option<String>,
    options_key: String,
    clips: Vec<(String, i64, i64)>,
    share: bool,
    by_agent: bool,
    note: Option<String>,
    waiting: Option<String>,
    stretch: bool,
    check: bool,
    beats: Option<String>,
    sizes: Sizes,
    seconds: f64,
    frames: i64,
    cost: f64,
    started_ms: u64,
    run_started_ms: Option<u64>,
    current: f64,
    eta: Option<(f64, u64)>,
    queue_line: Option<String>,
    made: Option<f64>,
    snapshot: Option<PathBuf>,
    span: Span,
}

/// What smooth playback's render does when an export someone asked for wants its place.
pub type GiveWay = Arc<dyn Fn() + Send + Sync>;

struct Turn {
    id: u64,
    sender: mpsc::Sender<Place>,
    give_way: Option<GiveWay>,
}

struct Lent {
    id: u64,
    give_way: Option<GiveWay>,
    asked: bool,
}

#[derive(Default)]
struct Registry {
    jobs: HashMap<String, Running>,
    /// Exports rendering here now, smooth playback's places among them (`lent`).
    local_active: usize,
    lent: usize,
    lent_to: Vec<Lent>,
    /// Smooth playback's renders waiting for a place: served before the exports in line.
    ahead: VecDeque<Turn>,
    /// The line, by project.
    queue: Vec<String>,
    starts: HashMap<String, Box<dyn FnOnce() + Send>>,
    recent: HashMap<String, Activity>,
    held: HashMap<String, Held>,
    finished: Vec<String>,
    tight_since: Option<u64>,
    recheck: bool,
    next_id: u64,
    /// This computer's measured pace (export_speeds.rs), as last read, for the line's times.
    spf: Option<f64>,
}

#[derive(Default)]
pub struct Exports {
    reg: Mutex<Registry>,
    /// exports.json is read, changed and written under this.
    records: Mutex<()>,
    pub tune: Tunables,
    /// Engine jobs given up on in this run. A Mac uses software video after the first.
    abandoned: AtomicU64,
    /// Exports at once when set (tests; the Bun server's EDIT_LOCAL_EXPORTS).
    most: Mutex<Option<usize>>,
    app: OnceLock<Weak<App>>,
    /// Batches of marked stretches (ranges.rs).
    pub ranges: crate::ranges::Batches,
    /// Exports waiting for what they show to be made (`start_ready`), by project: what their Cancel sets.
    preparing: Mutex<HashMap<String, Arc<AtomicBool>>>,
    /// Finished edits made before anyone asks (ahead.rs).
    pub ahead: ahead::Ready,
    /// Each project's `timeline_hash`, and the project it was made of.
    timelines: Mutex<HashMap<String, (Weak<Project>, String)>>,
}

/// A place among the exports, held by smooth playback's render: given back when dropped.
pub struct Place {
    app: Weak<App>,
    id: u64,
}

impl Drop for Place {
    fn drop(&mut self) {
        if let Some(app) = self.app.upgrade() {
            app.exports.give_back(&app, self.id);
        }
    }
}

/// `take_turn`'s answer: a place now, or one to wait for (dropped with `cancel_turn`).
pub enum TurnAsk {
    Now(Place),
    Later(u64, mpsc::Receiver<Place>),
}

/// What the page and `GET …/export` say of an export.
pub fn shown(activity: &Activity) -> Value {
    let mut out =
        json!({ "state": activity.state, "progress": activity.progress, "path": activity.path });
    if let Some(map) = out.as_object_mut() {
        for (name, value) in [
            ("error", &activity.error),
            ("waiting", &activity.waiting),
            ("phase", &activity.phase),
        ] {
            if let Some(value) = value {
                map.insert(name.to_owned(), Value::String(value.clone()));
            }
        }
    }
    out
}

fn machine(app: &App) -> Machine {
    Machine {
        chip: export_capacity::chip().to_owned(),
        headroom: app.platform.headroom.headroom(),
    }
}

/// What a queued export's line waits on, as its wait is named in the timings.
fn wait_name(why: &str) -> String {
    let named = why
        .strip_prefix("waiting for ")
        .or_else(|| why.strip_prefix("waiting on "))
        .unwrap_or(why);
    named.chars().take(80).collect()
}

/// `running` waits for `what` now (a wait in its timings; `None`: it waits no more).
fn waits_for(running: &Running, what: Option<&str>) {
    match what {
        Some(what) => running.span.waiting(&wait_name(what)),
        None => running.span.working(),
    }
}

enum Action {
    Start(Box<dyn FnOnce() + Send>),
    Notify(String),
    Step(String),
    GiveWay(GiveWay),
    Give(mpsc::Sender<Place>, u64),
    Recheck,
    Log(String),
}

impl Exports {
    fn app_of(&self, app: &Arc<App>) {
        let _ = self.app.get_or_init(|| Arc::downgrade(app));
    }

    /// Sets how many exports render at once (`None`: one per encoder).
    pub fn use_most(&self, most: Option<usize>) {
        *self.most.lock() = most;
    }

    fn most_at_once(&self, machine: &Machine) -> usize {
        export_capacity::most_at_once(machine, *self.most.lock())
    }

    /// `timeline_hash` of project `id` as it is now, made once for each save: Home asks for every exported project's
    /// every 3 s, and writing them out to hash them was 55 MB of JSON each time (Dec 25).
    pub fn timeline_now(&self, id: &str, project: &Arc<Project>) -> String {
        if let Some((made_of, hash)) = self.timelines.lock().get(id) {
            // The Weak keeps its address from being given to another project.
            if std::ptr::eq(made_of.as_ptr(), Arc::as_ptr(project)) {
                return hash.clone();
            }
        }
        let hash = timeline_hash(project);
        self.timelines
            .lock()
            .insert(id.to_owned(), (Arc::downgrade(project), hash.clone()));
        hash
    }

    /// Whether project `id`, one of `listed` (`all_listed`), was exported whole as it is now, its file still there.
    pub fn exported_now(&self, listed: &[ExportRecord], id: &str, project: &Arc<Project>) -> bool {
        if !listed.iter().any(|record| record.whole) {
            return false;
        }
        let now = self.timeline_now(id, project);
        listed.iter().any(|record| {
            record.whole && record.timeline.as_deref() == Some(now.as_str()) && !missing(record)
        })
    }

    /// Whether project `id` has an export queued or rendering.
    pub fn busy(&self, id: &str) -> bool {
        self.reg.lock().jobs.contains_key(id)
    }

    /// The projects with an export queued or rendering.
    pub fn running(&self) -> Vec<String> {
        self.reg.lock().jobs.keys().cloned().collect()
    }

    /// Whether an export is rendering here (smooth playback's render isn't one).
    pub fn local_running(&self) -> bool {
        let reg = self.reg.lock();
        reg.local_active > reg.lent
    }

    /// Project `id`'s export now, or its last one's outcome.
    pub fn now(&self, id: &str) -> Option<Activity> {
        self.reg.lock().recent.get(id).map(with_place)
    }

    /// Every export the registry remembers, newest first (exports.ts `activity`).
    pub fn activity(&self) -> Vec<Activity> {
        let mut all: Vec<Activity> = self.reg.lock().recent.values().map(with_place).collect();
        all.sort_by_key(|one| std::cmp::Reverse(one.updated_ms));
        all
    }

    /// Project `id`'s export under way: what it writes, its timeline and options.
    pub fn running_for(&self, id: &str) -> Option<(String, String, String)> {
        let reg = self.reg.lock();
        let running = reg.jobs.get(id).filter(|running| !running.cancelled)?;
        Some((
            running.output.clone(),
            running.timeline.clone(),
            running.options_key.clone(),
        ))
    }

    /// Whether `path` is a file this server exported, now or before a restart (and so may be handed out).
    pub fn exported(&self, home: &Path, path: &str) -> bool {
        self.reg.lock().finished.iter().any(|done| done == path) || self.listed(home, path)
    }

    /// Stops project `id`'s export, or takes it out of the line; false when there's none.
    pub fn cancel(&self, id: &str) -> bool {
        let preparing = self.preparing.lock();
        if let Some(stop) = preparing.get(id) {
            stop.store(true, Ordering::Release);
            drop(preparing);
            if let Some(app) = self.app.get().and_then(Weak::upgrade) {
                let key = key_of("export", id, "");
                if app
                    .jobs
                    .get(&key)
                    .is_some_and(|j| j.live() && graphics_wait(&j))
                {
                    app.jobs.end(&key);
                }
            }
            return true;
        }
        drop(preparing);
        let queued = {
            let mut reg = self.reg.lock();
            let Some(running) = reg.jobs.get_mut(id) else {
                return false;
            };
            running.cancelled = true;
            running.stop.store(true, Ordering::Release);
            running.queued
        };
        if queued {
            if let Some(app) = self.app.get().and_then(Weak::upgrade) {
                cancel_queued(&app, id);
            }
        }
        true
    }

    /// Stops every export (the server is quitting).
    pub fn stop_all(&self) {
        for running in self.reg.lock().jobs.values() {
            running.stop.store(true, Ordering::Release);
        }
    }

    /// How `id`'s export was started, when that export failed or was cancelled and can be run again.
    pub fn replay(&self, id: &str) -> Option<(ExportOptions, PathBuf, Extra)> {
        let reg = self.reg.lock();
        let outcome = reg.recent.get(id)?;
        if outcome.state != "failed" && outcome.state != "cancelled" {
            return None;
        }
        let held = reg.held.get(id)?;
        Some((
            held.options.clone(),
            held.output.clone(),
            held.extra.clone(),
        ))
    }

    /// A place for smooth playback's render, as an export has: now when there's room, else given (before the exports
    /// in line) once there is. `give_way` is called when an export someone asked for wants it back.
    pub fn take_turn(&self, app: &Arc<App>, give_way: Option<GiveWay>) -> TurnAsk {
        self.app_of(app);
        let machine = machine(app);
        let (sender, receiver) = mpsc::channel();
        let id = {
            let mut reg = self.reg.lock();
            reg.next_id += 1;
            let id = reg.next_id;
            let set = *self.most.lock();
            let active = reg.local_active;
            let room = export_capacity::no_room(
                active,
                &machine,
                set,
                &mut reg.tight_since,
                now_ms(),
                THIS_MACHINE,
            );
            if reg.ahead.is_empty() && reg.queue.is_empty() && room.is_none() {
                reg.local_active += 1;
                reg.lent += 1;
                reg.lent_to.push(Lent {
                    id,
                    give_way,
                    asked: false,
                });
                drop(reg);
                return TurnAsk::Now(Place {
                    app: Arc::downgrade(app),
                    id,
                });
            }
            reg.ahead.push_back(Turn {
                id,
                sender,
                give_way,
            });
            id
        };
        drain(app);
        TurnAsk::Later(id, receiver)
    }

    /// Drops a wait for a place (`take_turn`'s `Later`).
    pub fn cancel_turn(&self, id: u64) {
        self.reg.lock().ahead.retain(|turn| turn.id != id);
    }

    fn give_back(&self, app: &Arc<App>, id: u64) {
        {
            let mut reg = self.reg.lock();
            let before = reg.lent_to.len();
            reg.lent_to.retain(|one| one.id != id);
            if reg.lent_to.len() == before {
                return;
            }
            reg.lent = reg.lent.saturating_sub(1);
            reg.local_active = reg.local_active.saturating_sub(1);
        }
        drain(app);
    }

    /// Project `id`'s exports, newest first, each saying whether its file is gone (and not in the cloud).
    pub fn list(&self, home: &Path, id: &str) -> Vec<(ExportRecord, bool)> {
        let records = {
            let _held = self.records.lock();
            read_records(home)
        };
        let mut own = records.get(id).cloned().unwrap_or_default();
        own.reverse();
        own.into_iter()
            .map(|record| {
                let missing = missing(&record);
                (record, missing)
            })
            .collect()
    }

    /// The record of `path` among any project's exports, and whose it is.
    pub fn record_of(&self, home: &Path, path: &str) -> Option<(String, ExportRecord)> {
        let _held = self.records.lock();
        read_records(home).into_iter().find_map(|(project, own)| {
            own.into_iter()
                .find(|record| record.path == path)
                .map(|record| (project, record))
        })
    }

    /// Every project's listed exports, oldest first.
    pub fn all_listed(&self, home: &Path) -> std::collections::BTreeMap<String, Vec<ExportRecord>> {
        let _held = self.records.lock();
        read_records(home)
    }

    /// Redirect precisely one legacy record. A newer render may have
    /// claimed the same pathname while the previous one was copied.
    pub(crate) fn repoint(
        &self,
        home: &Path,
        project: &str,
        expected: &ExportRecord,
        key: String,
    ) -> Result<(), String> {
        let _held = self.records.lock();
        let mut records = read_records(home);
        let record = records
            .get_mut(project)
            .and_then(|own| own.iter_mut().find(|r| **r == *expected))
            .ok_or("the exports changed during backup, please try again")?;
        record.cloud_key = Some(key);
        write_records(home, &records)
    }

    /// Whether `path` is one of the listed exports (of any project).
    pub fn listed(&self, home: &Path, path: &str) -> bool {
        self.record_of(home, path).is_some()
    }

    /// Lists a finished file (an export, or marked stretches joined: ranges.rs).
    pub fn remember(&self, home: &Path, id: &str, record: ExportRecord) {
        let _held = self.records.lock();
        let mut records = read_records(home);
        let (before, mut own): (Vec<ExportRecord>, Vec<ExportRecord>) = records
            .remove(id)
            .unwrap_or_default()
            .into_iter()
            .partition(|one| one.path == record.path);
        let record = before
            .iter()
            .fold(record, |record, before| managed::after(before, record));
        own.push(record);
        let whole = own.iter().filter(|one| one.whole).count();
        let parts = own.len() - whole;
        let (mut whole_skip, mut part_skip) = (
            whole.saturating_sub(KEEP_LISTED),
            parts.saturating_sub(KEEP_PARTS),
        );
        own.retain(|one| {
            let skip = if one.whole {
                &mut whole_skip
            } else {
                &mut part_skip
            };
            if *skip > 0 {
                *skip -= 1;
                false
            } else {
                true
            }
        });
        records.insert(id.to_owned(), own);
        if let Err(error) = write_records(home, &records) {
            crate::diag::warn("export", &format!("couldn't list {id}: {error}"));
        }
    }

    /// Takes files off project `id`'s list (the parts of one joined), leaving the files as they are.
    pub fn unlist(&self, home: &Path, id: &str, paths: &[String]) {
        let _held = self.records.lock();
        let mut records = read_records(home);
        let Some(own) = records.get_mut(id) else {
            return;
        };
        own.retain(|one| !paths.contains(&one.path));
        if let Err(error) = write_records(home, &records) {
            crate::diag::warn("export", &format!("couldn't unlist {id}'s parts: {error}"));
        }
    }

    /// Deletes one of project `id`'s listed exports: its file and its place on the list. Only a listed export's file
    /// is ever deleted.
    pub fn delete(&self, home: &Path, id: &str, path: &str) -> Result<(), String> {
        let expected = {
            let _held = self.records.lock();
            read_records(home)
                .remove(id)
                .unwrap_or_default()
                .into_iter()
                .find(|r| r.path == path)
                .ok_or_else(|| "not one of this project's exports".to_owned())?
        };
        // A mounted drive can take seconds to answer. Other projects
        // must be able to list finished renders while this one waits.
        match crate::drives::remove_blocking(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("{path}: {error}")),
        }
        let _held = self.records.lock();
        let mut records = read_records(home);
        if let Some(own) = records.get_mut(id) {
            own.retain(|r| r != &expected);
        }
        write_records(home, &records)?;
        crate::diag::info("export", &format!("{id}: deleted the export {path}"));
        Ok(())
    }
}

/// A finished export says whether its file is still here, and where (checked on each read, not stored).
fn with_place(job: &Activity) -> Activity {
    let mut out = job.clone();
    if job.state != "done" || job.path.is_empty() {
        return out;
    }
    if !crate::drives::answering(&job.path) {
        return out;
    }
    if is_file(Path::new(&job.path)) {
        out.on_disk = Some(true);
        out.saved = Some(crate::export_folder::home_path(Path::new(&job.path)));
    } else {
        out.on_disk = Some(false);
    }
    out
}

/// Whether an export's file is gone (and not in the cloud).
fn missing(record: &ExportRecord) -> bool {
    record.cloud_key.is_none()
        && crate::drives::answering(&record.path)
        && !Path::new(&record.path).exists()
}

/// `<home>/exports.json`: each project's exports, oldest first.
fn read_records(home: &Path) -> std::collections::BTreeMap<String, Vec<ExportRecord>> {
    std::fs::read_to_string(home.join("exports.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Map<String, Value>>(&text).ok())
        .map(|records| {
            records
                .into_iter()
                .map(|(id, list)| {
                    let list = match list {
                        Value::Array(rows) => rows
                            .into_iter()
                            .filter_map(|row| serde_json::from_value(row).ok())
                            .collect(),
                        _ => Vec::new(),
                    };
                    (id, list)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn write_records(
    home: &Path,
    records: &std::collections::BTreeMap<String, Vec<ExportRecord>>,
) -> Result<(), String> {
    let mut text = Vec::new();
    let mut writer = serde_json::Serializer::with_formatter(
        &mut text,
        serde_json::ser::PrettyFormatter::with_indent(b" "),
    );
    records
        .serialize(&mut writer)
        .map_err(|error| error.to_string())?;
    write_atomic(&home.join("exports.json"), &text).map_err(|error| error.to_string())
}

/// The engine's defaults with what was asked over them, field by field (routes.ts: `{...exportDefaults(), ...asked}`).
pub fn options_of(asked: Option<&Value>) -> Result<ExportOptions, String> {
    let mut options =
        serde_json::to_value(ExportOptions::default()).map_err(|error| error.to_string())?;
    if let (Some(Value::Object(asked)), Some(options)) = (asked, options.as_object_mut()) {
        for (key, value) in asked {
            options.insert(key.clone(), value.clone());
        }
    }
    serde_json::from_value(options).map_err(|error| error.to_string())
}

/// The exported timeline's fingerprint: the same whatever revision saved it, different after any edit.
pub fn timeline_hash(project: &Project) -> String {
    let text = serde_json::to_string(project).unwrap_or_default();
    Sha256::digest(text.as_bytes())
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The picture clips of an export's timeline ([id, start, duration] frames): a review note's moment finds its clip
/// by them after later edits.
pub fn clip_map(project: &Project) -> Vec<(String, i64, i64)> {
    project
        .clips
        .iter()
        .filter(|clip| matches!(clip.content, edit_core::ClipContent::Video { .. }))
        .map(|clip| (clip.id.clone(), clip.start, clip.duration))
        .collect()
}

/// Everything an export's file is made of, as a key: the edit with its watermark, what its footage and graphics hold now
/// (a graphic drawn again keeps its place in the edit), and how it's encoded. The same key is the same file.
fn made_of(app: &App, marked: &Project, options: &ExportOptions) -> String {
    // The whole edit asked for by its length, or by naming no span, is one file.
    let mut options = options.clone();
    if let Ok(plan) = edit_engine::export::plan(&options, marked, true) {
        options.range = Some([plan.start, plan.end]);
    }
    let mut digest = Sha256::new();
    digest.update(timeline_hash(marked));
    digest.update(options_key(&options, None));
    for media in &marked.media {
        let holds = content_of(media, Some(app))
            .unwrap_or_else(|| edit_engine::chunks::content_key(Path::new(&media.path)));
        digest.update(format!("|{}:{holds}", media.id));
    }
    let hash = digest.finalize();
    hash.iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// What an export was made of ([`made_of`]), kept in its record.
const MADE_OF: &str = "madeOf";

/// A whole export already here that exporting `project` again as asked would only make over, byte for byte: a review
/// link asked for right after one took its 5–18 minutes twice (#231). Reads files: off the async workers.
pub fn already_made(
    app: &App,
    project: &Project,
    options: &ExportOptions,
    language: Option<&str>,
    mark: Option<&Mark>,
) -> Option<ExportRecord> {
    let project = match language {
        Some(code) => crate::in_language::in_language(project, code),
        None => project.clone(),
    };
    let plan = edit_engine::render::export_plan(&project, options).ok()?;
    let marked = match mark {
        Some(mark) => with_mark(&project, &plan, mark).ok()?,
        None => project.clone(),
    };
    let made = made_of(app, &marked, options);
    app.exports
        .list(app.store.home(), &project.id)
        .into_iter()
        .filter(|(record, missing)| {
            !missing
                && record.rest.get(MADE_OF).and_then(Value::as_str) == Some(made.as_str())
                && record.start == Some(plan.start)
                && record.frames == plan.end - plan.start
        })
        .map(|(record, _)| record)
        .find(|record| {
            std::fs::metadata(&record.path).is_ok_and(|meta| Some(meta.len()) == record.bytes)
        })
}

/// Where an export's clip map is kept, by its timeline.
pub fn map_file(home: &Path, timeline: &str) -> PathBuf {
    home.join("export-maps").join(format!("{timeline}.json"))
}

/// Export options as JSON with sorted keys: two asks for the same export compare equal (and its watermark).
pub fn options_key(options: &ExportOptions, watermark: Option<&str>) -> String {
    // serde_json's maps are sorted by key: the value's text is the sorted text.
    let text = serde_json::to_value(options)
        .map(|value| value.to_string())
        .unwrap_or_default();
    match watermark {
        Some(mark) => format!("{text}|watermark:{mark}"),
        None => text,
    }
}

/// Pictures told by their bytes, by file: a channel's watermark keyed by what it is (the same chunk on any machine).
fn pictures() -> &'static Mutex<HashMap<String, String>> {
    static PICTURES: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    PICTURES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// What a media is, for the keys of its chunks (exports.ts `contentOf`): a noted picture by its bytes, a graphic by
/// its code, cloud footage by its source while its original is what's read.
fn content_of(media: &Media, app: Option<&App>) -> Option<String> {
    let picture = format!("{}x{}", media.width, media.height);
    if media.kind == edit_core::MediaKind::Image {
        if let Some(sha) = pictures().lock().get(&media.path) {
            return Some(format!("picture:{sha}:{picture}"));
        }
    }
    if let Some(effect) = &media.effect {
        let key = media.effect_key.as_ref()?;
        let alpha = if media.stacked_alpha {
            "stacked"
        } else {
            "whole"
        };
        return Some(format!("effect:{effect}:{key}:{alpha}:{picture}"));
    }
    let cloud = media.cloud.as_ref()?;
    if cloud.source.is_empty() || cloud.original.is_empty() || cloud.size == 0 {
        return None;
    }
    let is_it = if media.path.contains("://") {
        // The private loopback address hides its key. Keep already rendered
        // chunks when the same reader is replaced by its local original.
        media.path.contains(&cloud.original)
            || app.is_some_and(|app| originals::streamed(app, media).is_some())
    } else {
        crate::drives::answering(&media.path)
            && std::fs::metadata(&media.path).is_ok_and(|meta| meta.len() == cloud.size)
    };
    is_it.then(|| format!("cloud:{}:{}:{picture}", cloud.source, cloud.size))
}

/// Each media of `project` that can be told by its content, by id: what the engine keys its chunks by.
pub fn contents_of(project: &Project) -> HashMap<String, String> {
    project
        .media
        .iter()
        .filter_map(|media| content_of(media, None).map(|content| (media.id.clone(), content)))
        .collect()
}

fn format_name(options: &ExportOptions) -> String {
    serde_json::to_value(options.format)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "h264".to_owned())
}

/// The chunk folder of a project's exports (the engine's `chunks::folder`).
pub fn chunk_folder(cache: &Path, name: &str) -> PathBuf {
    edit_engine::chunks::folder(cache, name)
}

/// Whether nothing of `name`'s earlier exports is kept to reuse: an export now renders every frame.
fn nothing_to_reuse(cache: &Path, name: &str) -> bool {
    std::fs::read_dir(chunk_folder(cache, name)).map_or(true, |mut dir| dir.next().is_none())
}

/// Where an export's timeline is kept while it runs, removed as it ends.
pub fn snapshot_file(home: &Path, id: &str) -> PathBuf {
    home.join("jobs").join(format!("export-{id}.json"))
}

/// The project an export a restart cut short was started with, if it was kept: only the file Edit keeps for it.
fn resume_snapshot(home: &Path, id: &str, args: &Map<String, Value>) -> Option<Project> {
    let path = args.get("snapshot").and_then(Value::as_str)?;
    if Path::new(path) != snapshot_file(home, id) {
        return None;
    }
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// A kept timeline the last run left for an export its share carries on: removed. One this run wrote stays.
fn drop_left_snapshot(app: &App, id: &str, args: &Map<String, Value>) {
    let Some(path) = args.get("snapshot").and_then(Value::as_str) else {
        return;
    };
    if Path::new(path) != snapshot_file(app.store.home(), id) {
        return;
    }
    let started = std::time::SystemTime::now()
        .checked_sub(app.started.elapsed())
        .unwrap_or(std::time::UNIX_EPOCH);
    let old = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .is_ok_and(|written| written < started);
    if old {
        let _ = std::fs::remove_file(path);
    }
}

/// The edit an export was taken of, with each effect's render whose file has gone since read from where the edit has
/// that same render now (exports.ts `located`). The edit itself is unchanged: only where its renders are read from.
fn located(snapshot: &Project, live: Option<&Project>) -> Project {
    let Some(live) = live else {
        return snapshot.clone();
    };
    let mut out = snapshot.clone();
    for media in &mut out.media {
        let (Some(name), Some(key)) = (media.effect.clone(), media.effect_key.clone()) else {
            continue;
        };
        if media.cloud.is_some() || is_file(Path::new(&media.path)) {
            continue;
        }
        let now = live.media.iter().find(|one| {
            one.id == media.id
                && one.effect.as_deref() == Some(name.as_str())
                && one.effect_key.as_deref() == Some(key.as_str())
        });
        if let Some(now) = now {
            media.path.clone_from(&now.path);
            media.cloud.clone_from(&now.cloud);
        }
    }
    out
}

pub(crate) const GRAPHICS_PREFIX: &str = "export-graphics-";

/// Keep the exact render bytes without changing the saved timeline or the engine's effect content keys.
fn pin_graphics(
    cache: &Path,
    project: &mut Project,
    cancel: &AtomicBool,
) -> Result<Option<tempfile::TempDir>, String> {
    use std::io::{Read, Write};
    let shown: HashSet<_> = project
        .clips
        .iter()
        .filter_map(|clip| clip.media_id())
        .collect();
    let mut pins: Option<tempfile::TempDir> = None;
    for (index, media) in project.media.iter_mut().enumerate() {
        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".to_owned());
        }
        if media.effect_key.is_none()
            || media.effect.is_none()
            || !shown.contains(media.id.as_str())
            || media.path.contains("://")
        {
            continue;
        }
        let dir = match &pins {
            Some(dir) => dir,
            None => pins.insert(
                tempfile::Builder::new()
                    .prefix(&format!("{GRAPHICS_PREFIX}{}-", std::process::id()))
                    .tempdir_in(cache)
                    .map_err(|error| format!("couldn't keep the export's graphics: {error}"))?,
            ),
        };
        let source = Path::new(&media.path);
        let dest = dir.path().join(format!("{index}.mp4"));
        // An external media volume may not support hard links into the cache.
        if std::fs::hard_link(source, &dest).is_err() {
            let copy = || -> std::io::Result<()> {
                let mut input = std::fs::File::open(source)?;
                let mut output = std::fs::File::create(&dest)?;
                let mut buffer = vec![0; 256 * 1024];
                // Stop between reads when the render has to cross volumes.
                while !cancel.load(Ordering::Acquire) {
                    let count = input.read(&mut buffer)?;
                    if count == 0 {
                        break;
                    }
                    output.write_all(buffer.get(..count).unwrap_or_default())?;
                }
                Ok(())
            };
            copy().map_err(|error| {
                format!("couldn't keep {} for the export: {error}", source.display())
            })?;
            if cancel.load(Ordering::Acquire) {
                return Err("cancelled".to_owned());
            }
        }
        media.path = dest.to_string_lossy().into_owned();
    }
    Ok(pins)
}

/// Why an export of frames `start`–`end` can't read its footage now: signed out, with a clip there whose footage is
/// only a cloud address here.
fn signed_out_for(app: &App, project: &Project, start: i64, end: i64) -> Option<&'static str> {
    if app.cloud.enabled() {
        return None;
    }
    let shown: HashSet<&str> = project
        .clips
        .iter()
        .filter(|clip| clip.start < end && clip.start + clip.duration > start)
        .filter_map(|clip| clip.media_id())
        .collect();
    project
        .media
        .iter()
        .any(|media| {
            shown.contains(media.id.as_str()) && media.cloud.is_some() && media.path.contains("://")
        })
        .then_some(SIGN_IN_TO_EXPORT)
}

/// While nothing gets through, an export of footage that is only in the cloud isn't tried: each try took three
/// minutes to fail (network.rs). Why it waits, or `None` when it can go. Off the async workers.
fn cut_off_for(app: &App, project: &Project, start: i64, end: i64) -> Option<&'static str> {
    if !app.cloud.enabled() || !crate::cloud_media::export_reads_cloud(app, project, start, end) {
        return None;
    }
    let runtime = tokio::runtime::Handle::try_current()
        .ok()
        .or_else(|| app.effects.runtime())?;
    runtime
        .block_on(crate::network::gone(app))
        .then(|| app.network.why())
}

/// Looks for footage of `id`'s export that the cloud lost, before it starts: what it waits for, being fetched back.
async fn lost_for(app: &Arc<App>, id: &str) -> Result<Option<String>, String> {
    let Some(live) = app.store.get(id) else {
        return Ok(None);
    };
    crate::missing_media::before_export(app, &mut (*live.project).clone()).await;
    let (worker, own) = (Arc::clone(app), id.to_owned());
    let held = tokio::task::spawn_blocking(move || {
        let live = worker.store.get(&own)?;
        crate::missing_media::held_now(&worker, &live.project)
    })
    .await
    .map_err(|error| error.to_string())?;
    if held.is_some() {
        crate::missing_media::keep_trying(app, id);
    }
    Ok(held)
}

/// Whether an export that failed with `kind` waits and goes again by itself (room, the cloud's allowance, Drive's
/// limit, a sign-in, the encoder); what nothing recognises fails with Retry.
pub fn waits_on(kind: Option<Kind>) -> bool {
    matches!(
        kind,
        Some(Kind::Room | Kind::Quota | Kind::Limit | Kind::Signin | Kind::Encoder)
    )
}

/// The frames of `plan` a channel's logo shows over (channel_marks.ts `storySpans`): the story parts, less the
/// frames a reused case plays; the footage between cut-ins when no story was found; all of it without a script.
pub fn story_spans(project: &Project, start: i64, end: i64) -> Vec<(i64, i64)> {
    const SHORTEST: f64 = 0.5;
    let sections = edit_core::sections(project);
    let story: Vec<(i64, i64)> = sections
        .parts
        .iter()
        .filter(|part| part.kind == edit_core::SectionKind::Story)
        .map(|part| (part.start, part.end))
        .collect();
    let between = if story.is_empty() {
        sections
            .parts
            .iter()
            .filter(|part| part.kind == edit_core::SectionKind::Intro)
            .map(|part| (part.start, part.end))
            .collect()
    } else {
        story
    };
    let mut spans = if between.is_empty() {
        vec![(start, end)]
    } else {
        between
    };
    let blocks = project
        .script
        .as_ref()
        .map(|script| script.blocks.as_slice())
        .unwrap_or_default();
    let reused_label = |label: &str| {
        label == "Reuse (the whole video)"
            || label
                .strip_prefix("Reuse (case ")
                .and_then(|rest| rest.strip_suffix(')'))
                .is_some_and(|number| {
                    !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
                })
    };
    let mut reused_media: HashSet<&str> = HashSet::new();
    let mut reused_clips: HashSet<&str> = HashSet::new();
    for block in blocks {
        if let ScriptBlock::Footage {
            label,
            media,
            notes,
            clip,
            ..
        } = block
        {
            if reused_label(label) {
                if let Some(media) = media {
                    reused_media.insert(media);
                }
            }
            if notes
                .iter()
                .any(|note| note.starts_with("Reused script (preserve ranges and cut-in words): "))
            {
                if let Some(clip) = clip {
                    reused_clips.insert(clip);
                }
            }
        }
    }
    let reused: Vec<(i64, i64)> = project
        .clips
        .iter()
        .filter(|clip| {
            let heard_or_seen = matches!(
                clip.content,
                edit_core::ClipContent::Video { .. } | edit_core::ClipContent::Audio { .. }
            );
            (heard_or_seen && clip.media_id().is_some_and(|id| reused_media.contains(id)))
                || reused_clips.contains(clip.id.as_str())
        })
        .map(|clip| (clip.start, clip.start + clip.duration))
        .collect();
    for (from, to) in reused {
        spans = spans
            .into_iter()
            .flat_map(|(a, b)| {
                if to <= a || from >= b {
                    vec![(a, b)]
                } else {
                    [(a, b.min(from)), (a.max(to), b)]
                        .into_iter()
                        .filter(|(x, y)| y > x)
                        .collect()
                }
            })
            .collect();
    }
    let shortest = (SHORTEST * project.fps()).round() as i64;
    let mut clipped: Vec<(i64, i64)> = spans
        .into_iter()
        .map(|(a, b)| (a.max(start), b.min(end)))
        .filter(|(a, b)| b > a)
        .collect();
    clipped.sort_by_key(|span| span.0);
    let mut joined: Vec<(i64, i64)> = Vec::new();
    for (a, b) in clipped {
        match joined.last_mut() {
            Some(last) if a - last.1 < shortest => last.1 = last.1.max(b),
            _ => joined.push((a, b)),
        }
    }
    joined.retain(|(a, b)| b - a >= shortest);
    joined
}

/// The watermark an export of `project` carries (channels.ts `watermarkFor`): a channel's project carries its
/// channel's own logo (the same picture asked by another channel's mark is named as its own), or the one picked.
pub async fn watermark_for(app: &App, project: &Project, picked: Option<&str>) -> Option<String> {
    let picked = picked.filter(|picked| !picked.is_empty())?;
    let key = project.channel.as_deref().filter(|key| !key.is_empty());
    let Some(key) = key else {
        return Some(picked.to_owned());
    };
    crate::channels::refresh(app).await;
    let Some(channel) = app.channels.channel_of(Some(key)) else {
        return Some(picked.to_owned());
    };
    let Some((asked, _)) = crate::channel_marks::read_mark(picked) else {
        return crate::channel_marks::mark_for(&channel);
    };
    let others = app.channels.known();
    let mut order = vec![channel.clone()];
    order.extend(
        others
            .into_iter()
            .filter(|other| crate::channels::key_of(other) != key),
    );
    for one in order {
        let Some(mark) = crate::channel_marks::mark_for(&one) else {
            continue;
        };
        if crate::channel_marks::read_mark(&mark).is_some_and(|(theirs, _)| theirs == asked) {
            return Some(mark);
        }
    }
    Some(picked.to_owned())
}

/// A mark's picture on this computer, probed, with its look (channel_marks.ts `addWatermark`'s first half).
pub async fn resolve_mark(app: &App, mark: &str) -> Result<Mark, String> {
    let Some((picture, look)) = crate::channel_marks::read_mark(mark) else {
        return Err("that watermark isn't one Edit knows: pick it again".to_owned());
    };
    let (path, code, name) = crate::channel_marks::picture_file(app, &picture).await?;
    let probing = path.clone();
    let (probe, sha256) = tokio::task::spawn_blocking(move || {
        let bytes = std::fs::read(&probing).map_err(|error| error.to_string())?;
        let sha: String = Sha256::digest(&bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        edit_engine::media::probe(&probing).map(|probe| (probe, sha))
    })
    .await
    .map_err(|error| error.to_string())??;
    if probe.kind != edit_core::MediaKind::Image {
        return Err(format!("{name} watermark isn't a picture"));
    }
    Ok(Mark {
        logo: Logo {
            id: format!("watermark-{}", code.to_lowercase()),
            name: format!("{code} watermark"),
            path: path.to_string_lossy().into_owned(),
            width: probe.width,
            height: probe.height,
            duration: probe.duration,
        },
        look,
        sha256,
    })
}

/// `project` with `mark` over the story's stretches of `plan`.
fn with_mark(project: &Project, plan: &Plan, mark: &Mark) -> Result<Project, String> {
    pictures()
        .lock()
        .insert(mark.logo.path.clone(), mark.sha256.clone());
    let spans = story_spans(project, plan.start, plan.end);
    let shown: i64 = spans.iter().map(|(a, b)| b - a).sum();
    crate::diag::info(
        "watermark",
        &format!(
            "{}: {} at {}%, {}, over {} stretches of story ({} of {} s)",
            project.name,
            mark.logo.name,
            (mark.look.opacity * 100.0).round(),
            if mark.look.motion { "moving" } else { "still" },
            spans.len(),
            (shown as f64 / project.fps()).round(),
            ((plan.end - plan.start) as f64 / project.fps()).round()
        ),
    );
    crate::channel_marks::with_watermark(
        project, plan.start, plan.end, &mark.logo, &spans, &mark.look,
    )
}

/// Frees room on the cache's disk until `wanted` bytes are free, as far as the cache can give (cache_cleanup.rs).
fn make_room(app: &App, wanted: u64) {
    let context = crate::platform::cache_context(app);
    let limits = crate::cache_cleanup::Limits {
        free_bytes: wanted,
        ..crate::cache_cleanup::Limits::default()
    };
    let (report, _, _) = app.platform.cleaner.pass(&context, &limits, now_ms());
    if report.files > 0 {
        crate::diag::info(
            "export",
            &format!(
                "made room for an export: {:.2} GB in {} files",
                report.bytes as f64 / 1e9,
                report.files
            ),
        );
    }
}

fn free_on(path: &Path) -> u64 {
    if !crate::drives::answering(path) {
        return u64::MAX;
    }
    crate::cache_cleanup::free_bytes(path)
}

/// Says an export's state to the page (`{type: "export", id, state, progress, path, …}`) and keeps it for
/// `GET …/export` and the Exports queue; the `edit` command's feed hears it from that event (events.rs `attach`).
fn publish(app: &App, id: &str, state: &'static str, progress: f64, extra: Map<String, Value>) {
    let mut reg = app.exports.reg.lock();
    let now = now_ms();
    let Some(running) = reg.jobs.get(id) else {
        return;
    };
    let phase = extra
        .get("phase")
        .and_then(Value::as_str)
        .filter(|phase| !phase.is_empty())
        .map(str::to_owned);
    let error = extra
        .get("error")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let by_agent = running.by_agent;
    let (name, output, note, seconds, started_ms, share, made) = (
        running.name.clone(),
        running.output.clone(),
        running.note.clone(),
        running.seconds,
        running.started_ms,
        running.share,
        running.made,
    );
    let queue = (state == "queued")
        .then(|| queue_info(&mut reg, id, now))
        .flatten();
    let waiting = (state == "queued").then(|| queue_text(&mut reg, id, now));
    if state == "running" {
        if let Some(running) = reg.jobs.get_mut(id) {
            running.current = progress;
        }
    }
    let eta_ms = if state == "running" {
        remaining_ms(&mut reg, id, now)
    } else {
        queue.as_ref().and_then(|queue| queue.3)
    };
    let activity = Activity {
        id: id.to_owned(),
        name,
        path: output.clone(),
        state,
        progress,
        updated_ms: now,
        error: error.clone(),
        note,
        waiting: waiting.clone(),
        phase: phase.clone(),
        seconds: Some(seconds),
        started_ms: Some(started_ms),
        share: share.then_some(true),
        made: (state == "running").then_some(made).flatten(),
        eta_s: eta_ms.map(|ms| (ms / 1000.0).round().max(1.0) as u64),
        queue_position: queue.as_ref().map(|queue| queue.0),
        queue_behind: queue.as_ref().and_then(|queue| queue.1.clone()),
        queue_length: queue.as_ref().map(|queue| queue.2),
        ..Activity::default()
    };
    reg.recent.insert(id.to_owned(), activity.clone());
    // Every active job kept, and only the latest ended ones.
    let mut ended: Vec<(u64, String)> = reg
        .recent
        .values()
        .filter(|one| one.state != "queued" && one.state != "running")
        .map(|one| (one.updated_ms, one.id.clone()))
        .collect();
    ended.sort_by(|a, b| b.cmp(a));
    for (_, old) in ended.into_iter().skip(KEEP_RECENT) {
        reg.recent.remove(&old);
        reg.held.remove(&old);
    }
    // Whoever reads that it ended can start another at once (Retry on a
    // cancelled one). Remove the run in the same critical section as the
    // status change.
    let completed = if matches!(state, "done" | "cancelled" | "failed") {
        reg.jobs.remove(id)
    } else {
        None
    };
    drop(reg);
    if let Some(run) = completed {
        waits_for(&run, None);
    }
    let mut event =
        json!({ "type": "export", "id": id, "state": state, "progress": progress, "path": output });
    if let Some(map) = event.as_object_mut() {
        if by_agent {
            map.insert("by_agent".to_owned(), json!(true));
        }
        for (key, value) in extra {
            map.insert(key, value);
        }
        if let Some(phase) = phase {
            map.insert("phase".to_owned(), Value::String(phase));
        }
        if let Some(waiting) = waiting {
            map.insert("waiting".to_owned(), Value::String(waiting));
        }
        if let Some(eta) = activity.eta_s {
            map.insert("eta_s".to_owned(), Value::from(eta));
        }
        if let Some((position, behind, length)) = activity.queue_position.map(|position| {
            (
                position,
                activity.queue_behind.clone(),
                activity.queue_length,
            )
        }) {
            map.insert("queue_position".to_owned(), Value::from(position));
            map.insert("queue_length".to_owned(), json!(length));
            if let Some(behind) = behind {
                map.insert("queue_behind".to_owned(), Value::String(behind));
            }
        }
    }
    app.store.events.emit_value(&event);
}

/// An export that isn't in the registry said: a queued one cancelled, one still waiting for what it shows.
fn publish_ended(app: &App, activity: Activity) {
    let mut event = shown(&activity);
    if let Some(event) = event.as_object_mut() {
        event.insert("type".to_owned(), json!("export"));
        event.insert("id".to_owned(), json!(activity.id));
        if activity.by_agent {
            event.insert("by_agent".to_owned(), json!(true));
        }
    }
    app.exports
        .reg
        .lock()
        .recent
        .insert(activity.id.clone(), activity);
    app.store.events.emit_value(&event);
}

/// What an export waiting for its graphics is cancelled with.
const WAIT_CANCELLED: &str = "cancelled";

/// An export waiting for what it shows, taken out of `preparing` however its wait ends.
struct Preparing {
    app: Arc<App>,
    id: String,
    stop: Arc<AtomicBool>,
}

impl Drop for Preparing {
    fn drop(&mut self) {
        self.app.exports.preparing.lock().remove(&self.id);
    }
}

/// Says project `id`'s export, not started yet, is in `state`.
fn say_unstarted(app: &App, id: &str, path: &Path, state: &'static str, why: Option<String>) {
    let name = app
        .store
        .get(id)
        .map_or_else(String::new, |live| live.project.name.clone());
    let (error, waiting) = if state == "queued" {
        (None, why)
    } else {
        (why, None)
    };
    let by_agent = app
        .exports
        .reg
        .lock()
        .held
        .get(id)
        .is_some_and(|held| held.extra.by_agent);
    let activity = Activity {
        by_agent,
        id: id.to_owned(),
        name,
        path: path.to_string_lossy().into_owned(),
        state,
        updated_ms: now_ms(),
        error,
        waiting,
        ..Activity::default()
    };
    publish_ended(app, activity);
}

/// What an export asked for now comes to: its file, its render started, or (`waits`) started once what it shows is
/// made, which `waits` says.
pub struct Asked {
    pub path: PathBuf,
    pub waits: Option<String>,
}

/// A request saved before its timeline could be taken.
pub fn graphics_wait(job: &Job) -> bool {
    job.kind == "export"
        && job.args.get("graphics") == Some(&Value::Bool(true))
        && job.args.get("options").is_some_and(Value::is_object)
        && job.args.get("output").is_some_and(Value::is_string)
}

/// Both the pending request (extra nested, including nightly-137) and the render (flat).
pub fn request(job: &Job) -> Result<(ExportOptions, PathBuf, Extra), String> {
    let options = options_of(job.args.get("options"))?;
    let output = job
        .args
        .get("output")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("missing export path")?;
    let mut extra: Extra = serde_json::from_value(
        job.args
            .get("extra")
            .cloned()
            .unwrap_or_else(|| Value::Object(job.args.clone())),
    )
    .map_err(|e| e.to_string())?;
    extra.rev = None;
    Ok((options, PathBuf::from(output), extra))
}

pub async fn start_ready(
    app: &Arc<App>,
    id: &str,
    options: ExportOptions,
    output: PathBuf,
    extra: Extra,
    mark: Option<Mark>,
) -> Result<Asked, String> {
    let preparing =
        claim_preparation(app, id, None)?.ok_or("this project's export is already starting")?;
    prepare(preparing, options, output, extra, mark).await
}

// The saved request still owns the slot between startup and its resumer.
// A late resumer must never start an old output over a newer request.
fn claim_preparation(
    app: &Arc<App>,
    id: &str,
    resume: Option<&Job>,
) -> Result<Option<Preparing>, String> {
    let mut all = app.exports.preparing.lock();
    let key = key_of("export", id, "");
    let current = app.jobs.get(&key).filter(Job::live);
    if let Some(saved) = resume {
        if current.as_ref() != Some(saved) || all.contains_key(id) {
            return Ok(None);
        }
    } else if all.contains_key(id) || current.as_ref().is_some_and(graphics_wait) {
        return Err("this project already has an export waiting for its graphics: cancel it first to start another".to_owned());
    }
    if let Some((into, _, _)) = app.exports.running_for(id) {
        return Err(format!(
            "this project already has an export running (into {into}): wait for it (wait {{for: [\"export\"]}}) or cancel it"
        ));
    }
    if current.is_some() && resume.is_none() {
        return Err("this project already has an export in the queue".to_owned());
    }
    let stop = Arc::new(AtomicBool::new(false));
    all.insert(id.to_owned(), Arc::clone(&stop));
    Ok(Some(Preparing {
        app: Arc::clone(app),
        id: id.to_owned(),
        stop,
    }))
}

async fn prepare(
    preparing: Preparing,
    options: ExportOptions,
    output: PathBuf,
    mut extra: Extra,
    mark: Option<Mark>,
) -> Result<Asked, String> {
    let owner = Arc::clone(&preparing.app);
    let app = &owner;
    let project_id = preparing.id.clone();
    let id = project_id.as_str();
    let key = key_of("export", id, "");
    let live = app.store.get(id).ok_or("no such project")?;
    let language = extra
        .language
        .clone()
        .filter(|code| code != crate::in_language::ORIGINAL)
        .filter(|code| !crate::languages::ready_in(&live.project, code));
    let only = graphics_in(&live.project, options.range);
    let mut waits: Vec<String> = Vec::new();
    let (cut_off, named) = {
        let (worker, project) = (Arc::clone(app), Arc::clone(&live.project));
        let [start, end] = options.range.unwrap_or([0, i64::MAX]);
        let (asked, code) = (output.with_extension(""), extra.language.clone());
        tokio::task::spawn_blocking(move || {
            let own = default_export_path(worker.store.home(), &project);
            let own = crate::in_language::path_in(&own.to_string_lossy(), code.as_deref());
            (
                cut_off_for(&worker, &project, start, end),
                Path::new(&own).with_extension("") != asked,
            )
        })
        .await
        .map_err(|error| error.to_string())?
    };
    // Any name but the edit's own was given by whoever asked.
    extra.saved |= named;
    if let Some(why) = cut_off {
        waits.push(why.to_owned());
    }
    if let Some(code) = &language {
        let name = crate::in_language::english_name(code);
        waits.push(format!("making the {name} version"));
    }
    let footage = async {
        if cut_off.is_none() && crate::cloud_media::cloud_project(app, id) {
            return lost_for(app, id).await;
        }
        Ok(None)
    };
    let (lost, undrawn) = tokio::try_join!(footage, ready::unready(app, id, only.as_ref()))?;
    waits.extend(lost);
    if preparing.stop.load(Ordering::Acquire) {
        return Err(WAIT_CANCELLED.to_owned());
    }
    if !undrawn.is_empty() {
        waits.push(undrawn_line(&undrawn));
    }
    if ready::smoothing_now(app, id) {
        waits.push("waiting for slowed shots to smooth".to_owned());
    }
    let expected = edit_engine::export::with_extension(&output, options.format);
    let Some(first) = waits.first().cloned() else {
        let (worker, own) = (Arc::clone(app), id.to_owned());
        let path = tokio::task::spawn_blocking(move || {
            start_live(&worker, &own, options, &output, extra, mark)
        })
        .await
        .map_err(|error| error.to_string())??;
        let stop = Arc::clone(&preparing.stop);
        drop(preparing);
        let cancelled = stop.load(Ordering::Acquire);
        if cancelled {
            app.exports.cancel(id);
        }
        return Ok(Asked { path, waits: None });
    };
    app.exports.reg.lock().held.insert(
        id.to_owned(),
        Held {
            options: options.clone(),
            output: output.clone(),
            extra: Extra {
                rev: None,
                ..extra.clone()
            },
        },
    );
    let mut args = Map::new();
    args.insert("graphics".into(), json!(true));
    args.insert("options".into(), json!(options));
    args.insert("output".into(), json!(expected));
    args.insert("extra".into(), json!(extra));
    if let Some(note) = &extra.note {
        args.insert("note".into(), json!(note));
    }
    app.jobs.begin("export", id, args, "", Some(&first));
    say_unstarted(app, id, &expected, "queued", Some(first));
    let shown = expected.clone();
    tokio::spawn(async move {
        let (app, id) = (Arc::clone(&preparing.app), preparing.id.clone());
        let made = async {
            if cut_off.is_some() {
                // Ends when the relay answers, or the export is cancelled.
                let mut said = None;
                while crate::network::gone(&app).await {
                    if preparing.stop.load(Ordering::Acquire)
                        || app.cloud_media.stopping.load(Ordering::Acquire)
                    {
                        return Err(WAIT_CANCELLED.to_owned());
                    }
                    let why = app.network.why();
                    if said.replace(why) != Some(why) {
                        say_unstarted(&app, &id, &shown, "queued", Some(why.to_owned()));
                        app.jobs.queued(&key, why, Map::new());
                    }
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                if crate::cloud_media::cloud_project(&app, &id) {
                    lost_for(&app, &id).await?;
                }
            }
            if let Some(code) = &language {
                crate::languages::translate(&app, &id, code).await?;
            }
            let stop = Some(preparing.stop.as_ref());
            let undrawn = ready::unready(&app, &id, only.as_ref()).await?;
            if !undrawn.is_empty() {
                let line = undrawn_line(&undrawn);
                app.jobs.step(&key, &line, Map::new());
                say_unstarted(&app, &id, &shown, "queued", Some(line));
                let drawing = ready::renders(&app, &id, only.as_ref(), ready::MOST, stop);
                tokio::pin!(drawing);
                let mut previous = Vec::new();
                loop {
                    tokio::select! {
                        result = &mut drawing => { result?; break; }
                        _ = tokio::time::sleep(Duration::from_secs(5)) => {
                            let frames: Vec<_> = undrawn.iter().filter_map(|e| {
                                let current = e.current.as_ref()?;
                                let render = app.effects.renders.running(&id, &e.name, &current.key)?;
                                Some(render.drawn.load(Ordering::Relaxed))
                            }).collect();
                            if frames != previous {
                                app.jobs.beat(&key);
                                previous = frames;
                            }
                        }
                    }
                }
            }
            if ready::smoothing_now(&app, &id) {
                let line = "waiting for slowed shots to smooth".to_owned();
                app.jobs.step(&key, &line, Map::new());
                say_unstarted(&app, &id, &shown, "queued", Some(line));
                ready::smoothing(&app, &id, ready::MOST, stop).await?;
            }
            if preparing.stop.load(Ordering::Acquire) {
                return Err(WAIT_CANCELLED.to_owned());
            }
            let mut edit = (*app.store.get(&id).ok_or("the project is gone")?.project).clone();
            let ready = crate::cloud_media::recover::wait(
                &app,
                &mut edit,
                true,
                || preparing.stop.load(Ordering::Acquire),
                |line| {
                    say_unstarted(&app, &id, &shown, "queued", Some(line.to_owned()));
                    app.jobs.queued(&key, line, Map::new());
                },
            )
            .await;
            if !ready || preparing.stop.load(Ordering::Acquire) {
                return Err(WAIT_CANCELLED.to_owned());
            }
            let worker = Arc::clone(&app);
            tokio::task::spawn_blocking(move || {
                // The edit as it is now: its renders landed in it while this waited.
                let extra = Extra { rev: None, ..extra };
                start(&worker, edit, options, &output, extra, mark)
            })
            .await
            .map_err(|error| error.to_string())?
        }
        .await;
        if app.cloud_media.stopping.load(Ordering::Acquire) {
            return;
        }
        let cancelled = preparing.stop.load(Ordering::Acquire);
        if let Err(why) = &made {
            if app.jobs.get(&key).is_some_and(|j| graphics_wait(&j)) {
                if cancelled {
                    app.jobs.end(&key);
                } else {
                    app.jobs.settle(
                        &key,
                        State::Failed,
                        Some(why),
                        Some(crate::config::current_build()),
                    );
                }
            }
        }
        let stop = Arc::clone(&preparing.stop);
        drop(preparing);
        let cancelled = stop.load(Ordering::Acquire);
        match made {
            // Cancelled as it started: stopped now it's there.
            Ok(_) if cancelled => {
                app.exports.cancel(&id);
            }
            Ok(_) => {}
            Err(_) if cancelled => say_unstarted(&app, &id, &shown, "cancelled", None),
            Err(why) => {
                crate::diag::warn("export", &format!("{id}: {why}"));
                say_unstarted(&app, &id, &shown, "failed", Some(why));
            }
        }
    });
    Ok(Asked {
        path: expected,
        waits: Some(waits.join(", then ")),
    })
}

fn start_live(
    app: &Arc<App>,
    id: &str,
    options: ExportOptions,
    output: &Path,
    extra: Extra,
    mark: Option<Mark>,
) -> Result<PathBuf, String> {
    let live = app.store.get(id).ok_or("the project is gone")?;
    start(app, (*live.project).clone(), options, output, extra, mark)
}

fn undrawn_line(undrawn: &[crate::effects::Needed]) -> String {
    let names: Vec<&str> = undrawn.iter().map(|one| one.name.as_str()).collect();
    format!(
        "waiting for {} to render: {}",
        if names.len() == 1 {
            "a graphic"
        } else {
            "its graphics"
        },
        names.join(", ")
    )
}

/// The graphics an export of `range` shows, by name; `None`: every one on the timeline.
pub fn graphics_in(project: &Project, range: Option<[i64; 2]>) -> Option<HashSet<String>> {
    let [start, end] = range?;
    let shown = project.clips.iter().filter_map(|clip| {
        let edit_core::ClipContent::Video { media, .. } = &clip.content else {
            return None;
        };
        let here = clip.start < end && clip.end() > start;
        project.media(media).filter(|_| here)?.effect.clone()
    });
    Some(shown.collect())
}

/// Why `project` can't go out yet: a graphic between frames `start` and `end` whose media is still the clear picture
/// it's placed as, never rendered.
fn undrawn(project: &Project, start: i64, end: i64) -> Option<String> {
    let shown = graphics_in(project, Some([start, end]))?;
    let mut names: Vec<&str> = project
        .media
        .iter()
        .filter(|media| media.effect_key.is_none())
        .filter_map(|media| media.effect.as_deref())
        .filter(|name| shown.contains(*name))
        .collect();
    names.sort_unstable();
    (!names.is_empty()).then(|| {
        let names = names.join(", ");
        format!("The edit has graphics not rendered yet ({names}): export again once they are (edit render makes them).")
    })
}

/// This export's whole time from this computer's measured pace, or from its own once that's clear.
fn total_ms(reg: &Registry, id: &str, spf: Option<f64>, now: u64) -> Option<f64> {
    let running = reg.jobs.get(id)?;
    if let Some(spf) = spf.filter(|_| running.frames > 0) {
        return Some(running.frames as f64 * spf * 1000.0);
    }
    match running.run_started_ms {
        Some(started) if running.current >= 0.03 => {
            let elapsed = now.saturating_sub(started).max(1) as f64;
            Some(elapsed / running.current)
        }
        _ => None,
    }
}

/// A time left smoothed: counting down between looks, moving toward a new pace gradually.
fn smooth_eta(running: &mut Running, raw: Option<f64>, now: u64) -> Option<f64> {
    let Some(raw) = raw.filter(|raw| raw.is_finite()) else {
        running.eta = None;
        return None;
    };
    let mut value = raw.max(1000.0);
    if let Some((was, at)) = running.eta {
        let dt = now.saturating_sub(at) as f64;
        let expected = (was - dt).max(0.0);
        let pull = 1.0 - (-(dt / 1000.0) / 8.0).exp();
        value = expected + (value - expected) * pull;
        if value > expected && raw < expected * 1.25 + 15_000.0 {
            value = expected;
        }
    }
    running.eta = Some((value, now));
    Some(value)
}

/// A running export's time left at its own pace once real progress has moved; before that this computer's pace.
fn remaining_ms(reg: &mut Registry, id: &str, now: u64) -> Option<f64> {
    let spf = reg.spf;
    let total = total_ms(reg, id, spf, now);
    let running = reg.jobs.get_mut(id)?;
    let started = running.run_started_ms?;
    let elapsed = now.saturating_sub(started) as f64;
    let done = running.current.clamp(0.0, 0.999);
    let raw = if done >= 0.03 && elapsed >= 5_000.0 {
        Some(elapsed * (1.0 - done) / done)
    } else {
        total.map(|total| (total - elapsed).max(1000.0))
    };
    smooth_eta(running, raw, now)
}

/// The exports rendering now, oldest first.
fn active_exports(reg: &Registry) -> Vec<String> {
    let mut active: Vec<(&String, u64)> = reg
        .jobs
        .iter()
        .filter(|(_, one)| !one.queued && !one.cancelled)
        .map(|(id, one)| (id, one.run_started_ms.unwrap_or(0)))
        .collect();
    active.sort_by_key(|one| one.1);
    active.into_iter().map(|(id, _)| id.clone()).collect()
}

/// A queued export's place (the running export counted as #1), what holds it up, the line's length, and its time.
fn queue_info(
    reg: &mut Registry,
    id: &str,
    now: u64,
) -> Option<(usize, Option<String>, usize, Option<f64>)> {
    let at = reg.queue.iter().position(|one| one == id)?;
    let active = active_exports(reg);
    let ahead: Vec<String> = reg.queue.iter().take(at).cloned().collect();
    let predecessor = ahead
        .last()
        .or_else(|| active.last())
        .and_then(|one| reg.jobs.get(one))
        .map(|one| one.name.clone());
    let position = active.len() + ahead.len() + 1;
    let length = active.len() + reg.queue.len();
    if active.is_empty() {
        return Some((position, predecessor, length, None));
    }
    let mut lanes: Vec<f64> = Vec::new();
    for one in &active {
        match remaining_ms(reg, one, now) {
            Some(left) => lanes.push(left),
            None => return Some((position, predecessor, length, None)),
        }
    }
    let spf = reg.spf;
    let mut eta = None;
    for one in ahead.iter().chain(std::iter::once(&id.to_owned())) {
        let Some(whole) = total_ms(reg, one, spf, now) else {
            return Some((position, predecessor, length, None));
        };
        let (lane, _) = lanes
            .iter()
            .enumerate()
            .fold((0, f64::INFINITY), |best, (at, left)| {
                if *left < best.1 {
                    (at, *left)
                } else {
                    best
                }
            });
        if let Some(left) = lanes.get_mut(lane) {
            *left += whole;
            if one == id {
                eta = Some(*left);
            }
        }
    }
    let eta = match (eta, reg.jobs.get_mut(id)) {
        (Some(eta), Some(running)) => smooth_eta(running, Some(eta), now),
        _ => None,
    };
    Some((position, predecessor, length, eta))
}

/// What a queued export waits as: its place, what export is ahead, then the capacity reason.
fn queue_text(reg: &mut Registry, id: &str, now: u64) -> String {
    let place = match queue_info(reg, id, now) {
        Some((position, behind, _, _)) => match behind {
            Some(behind) => format!("#{position} behind {behind} export"),
            None => format!("#{position}"),
        },
        None => "in line".to_owned(),
    };
    let waiting = reg
        .jobs
        .get(id)
        .and_then(|one| one.waiting.clone())
        .filter(|waiting| !waiting.is_empty());
    match waiting {
        Some(waiting) => format!("{place} · {waiting}"),
        None => place,
    }
}

/// A queued export's row in the job table kept honest: queued, with its place, never running at 0%.
fn note_queued(app: &App, id: &str) {
    let (key, line) = {
        let mut reg = app.exports.reg.lock();
        let line = queue_text(&mut reg, id, now_ms());
        let Some(running) = reg.jobs.get_mut(id) else {
            return;
        };
        if running.queue_line.as_deref() == Some(line.as_str()) || running.stretch {
            return;
        }
        running.queue_line = Some(line.clone());
        (running.key.clone(), line)
    };
    app.jobs.queued(&key, &line, Map::new());
}

/// A queued export says where it stands.
fn notify(app: &App, id: &str) {
    let going = app
        .exports
        .reg
        .lock()
        .jobs
        .get(id)
        .is_some_and(|one| one.queued && !one.cancelled);
    if going {
        note_queued(app, id);
        publish(app, id, "queued", 0.0, Map::new());
    }
}

/// Starts what waits in line while this computer has room for another (export_capacity.rs).
pub fn drain(app: &Arc<App>) {
    let machine = machine(app);
    let most = app.exports.most_at_once(&machine);
    let playing = app.blocks.playing();
    let set = *app.exports.most.lock();
    let spf = crate::export_speeds::export_spf(app.store.home());
    let mut actions: Vec<Action> = Vec::new();
    {
        let mut guard = app.exports.reg.lock();
        let reg = &mut *guard;
        reg.spf = spf;
        let jobs = &reg.jobs;
        reg.queue
            .retain(|id| jobs.get(id).is_some_and(|one| !one.cancelled && one.queued));
        let mut order: Vec<(f64, u64, String)> = reg
            .queue
            .iter()
            .filter_map(|id| {
                jobs.get(id)
                    .map(|one| (one.cost, one.started_ms, id.clone()))
            })
            .collect();
        order.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        reg.queue = order.into_iter().map(|(_, _, id)| id).collect();
        while !reg.ahead.is_empty() || !reg.queue.is_empty() {
            let limit = if reg.queue.is_empty() {
                set
            } else {
                Some(crate::encoder::exports_at_once(most, playing))
            };
            let room = export_capacity::no_room(
                reg.local_active,
                &machine,
                limit,
                &mut reg.tight_since,
                now_ms(),
                THIS_MACHINE,
            );
            if room.is_some() && !reg.queue.is_empty() && !reg.lent_to.is_empty() {
                // Smooth playback's render holds a place an export someone asked for wants: it gives way.
                let why = "waiting for smooth playback's render to stop";
                for id in reg.queue.clone() {
                    if let Some(one) = reg.jobs.get_mut(&id) {
                        if one.waiting.as_deref() != Some(why) {
                            one.waiting = Some(why.to_owned());
                            waits_for(one, Some(why));
                            actions.push(Action::Notify(id));
                        }
                    }
                }
                for place in &mut reg.lent_to {
                    if place.asked {
                        continue;
                    }
                    if let Some(give_way) = &place.give_way {
                        place.asked = true;
                        actions.push(Action::GiveWay(Arc::clone(give_way)));
                    }
                }
                if reg.lent_to.iter().any(|place| place.give_way.is_some()) {
                    break;
                }
            }
            if let Some(room) = room {
                let why = if reg.lent > 0 && reg.local_active == reg.lent {
                    "waiting for smooth playback's render to finish".to_owned()
                } else {
                    room
                };
                for id in reg.queue.clone() {
                    if let Some(one) = reg.jobs.get_mut(&id) {
                        if one.waiting.as_deref() != Some(why.as_str()) {
                            one.waiting = Some(why.clone());
                            waits_for(one, Some(&why));
                            actions.push(Action::Notify(id));
                        }
                    }
                }
                // Waiting on room rather than on an export to end: looked at again in a while.
                if reg.local_active < most && !reg.recheck {
                    reg.recheck = true;
                    actions.push(Action::Recheck);
                }
                break;
            }
            if reg.queue.is_empty() {
                let Some(turn) = reg.ahead.pop_front() else {
                    break;
                };
                reg.local_active += 1;
                reg.lent += 1;
                reg.lent_to.push(Lent {
                    id: turn.id,
                    give_way: turn.give_way,
                    asked: false,
                });
                actions.push(Action::Give(turn.sender, turn.id));
                continue;
            }
            let id = reg.queue.remove(0);
            if reg.local_active > 0 {
                actions.push(Action::Log(format!(
                    "starting another export beside {} running ({})",
                    reg.local_active,
                    export_capacity::standing(&machine)
                )));
            }
            reg.local_active += 1;
            if let Some(one) = reg.jobs.get_mut(&id) {
                one.queued = false;
                one.waiting = None;
                one.run_started_ms = Some(now_ms());
                one.eta = None;
                waits_for(one, None);
                if !one.stretch {
                    actions.push(Action::Step(one.key.clone()));
                }
            }
            if let Some(start) = reg.starts.remove(&id) {
                actions.push(Action::Start(start));
            }
            // Every place behind it moved up one.
            for other in reg.queue.clone() {
                actions.push(Action::Notify(other));
            }
        }
    }
    for action in actions {
        match action {
            Action::Start(start) => start(),
            Action::Notify(id) => notify(app, &id),
            Action::Step(key) => app.jobs.step(&key, "exporting", Map::new()),
            Action::GiveWay(give_way) => give_way(),
            Action::Give(sender, id) => {
                let place = Place {
                    app: Arc::downgrade(app),
                    id,
                };
                // A wait dropped meanwhile: the place comes straight back (its drop).
                let _ = sender.send(place);
            }
            Action::Recheck => {
                let weak = Arc::downgrade(app);
                let after =
                    Duration::from_millis(app.exports.tune.recheck_ms.load(Ordering::Relaxed));
                let _ = std::thread::Builder::new()
                    .name("export line".to_owned())
                    .spawn(move || {
                        std::thread::sleep(after);
                        if let Some(app) = weak.upgrade() {
                            app.exports.reg.lock().recheck = false;
                            drain(&app);
                        }
                    });
            }
            Action::Log(line) => crate::diag::info("export", &line),
        }
    }
}

/// An export here let go of its place: the next in line may start.
fn release_one(app: &Arc<App>) {
    {
        let mut reg = app.exports.reg.lock();
        reg.local_active = reg.local_active.saturating_sub(1);
    }
    drain(app);
}

/// A queued export cancelled before it started: out of the line, its row crossed off.
fn cancel_queued(app: &Arc<App>, id: &str) {
    let running = {
        let mut reg = app.exports.reg.lock();
        reg.queue.retain(|one| one != id);
        reg.starts.remove(id);
        reg.jobs.remove(id)
    };
    let Some(running) = running else {
        return;
    };
    waits_for(&running, None);
    running
        .span
        .end("cancelled", Some("cancelled while it waited its turn"));
    // Its row first, as `run`'s end: the next export can be asked for as soon as this one says it's cancelled.
    if !running.stretch {
        app.jobs.cancelled(&running.key);
        app.jobs.end(&running.key);
    }
    publish_ended(
        app,
        Activity {
            id: id.to_owned(),
            name: running.name.clone(),
            path: running.output.clone(),
            state: "cancelled",
            progress: 0.0,
            updated_ms: now_ms(),
            ..Activity::default()
        },
    );
    if let Some(snapshot) = &running.snapshot {
        let _ = std::fs::remove_file(snapshot);
    }
    drain(app);
}

/// Cancels project `id`'s export while only its row is left: one that waits to go again by itself (it had to be
/// waited out, its cancel answered no), or one a restart caught waiting for its graphics. A share's and a batch's are
/// theirs to end. Blocking.
pub fn cancel_waiting(app: &App, id: &str) -> bool {
    let key = key_of("export", id, "");
    let waits = |job: &Job| {
        let alone =
            job.args.get("share") != Some(&Value::Bool(true)) && !crate::ranges::is_batch(job);
        job.live() && (graphics_wait(job) || (alone && job.state == State::Waiting))
    };
    let Some(job) = app.jobs.get(&key).filter(waits) else {
        return false;
    };
    // While its row is still there: the next export's timeline is written to the same file.
    let _ = std::fs::remove_file(snapshot_file(app.store.home(), id));
    app.jobs.end(&key);
    let output = job.args.get("output").and_then(Value::as_str);
    let output = Path::new(output.unwrap_or_default());
    say_unstarted(app, id, output, "cancelled", None);
    true
}

/// Primes what the line reads off the async workers (the chip's name: a program on a Mac).
pub fn attach(app: &Arc<App>) {
    let _ = app.exports.app.get_or_init(|| Arc::downgrade(app));
    tokio::task::spawn_blocking(|| {
        let _ = export_capacity::chip();
    });
}

/// Starts exporting `project` as `options` ask; answers the file it will write (`output` with its format's extension).
/// Reads and writes files: off the async workers. `mark`: the watermark `extra.watermark` names, resolved
/// (`resolve_mark`).
pub fn start(
    app: &Arc<App>,
    project: Project,
    options: ExportOptions,
    output: &Path,
    extra: Extra,
    mark: Option<Mark>,
) -> Result<PathBuf, String> {
    app.exports.app_of(app);
    let span = crate::trace::job(
        "export",
        if extra.share {
            "share's export"
        } else if extra.stretch {
            "stretch's export"
        } else {
            "export"
        },
        crate::trace::Options {
            key: Some(key_of("export", &project.id, "")),
            subject: Some(project.id.clone()),
            title: Some(project.name.clone()),
            attrs: Some(
                [("format".to_owned(), Value::String(format_name(&options)))]
                    .into_iter()
                    .collect(),
            ),
            ..crate::trace::Options::default()
        },
    );
    let started = begin(app, project, options, output, extra, mark, span.clone());
    if let Err(error) = &started {
        span.fail(error);
    }
    started
}

fn begin(
    app: &Arc<App>,
    project: Project,
    options: ExportOptions,
    output: &Path,
    extra: Extra,
    mark: Option<Mark>,
    span: Span,
) -> Result<PathBuf, String> {
    let home = app.store.home().to_path_buf();
    // The edit as it was asked for: what a restart starts from, its language laid on again.
    let own = project.clone();
    let project = match extra.language.as_deref() {
        Some(code) => crate::in_language::in_language(&project, code),
        None => project,
    };
    // Nothing final while footage is missing: the button's, the agent's and a retry's export wait alike.
    if let Some(held) = crate::missing_media::held(&home, &project) {
        return Err(held);
    }
    let rev = extra.rev.or_else(|| {
        app.store
            .get(&project.id)
            .filter(|live| *live.project == project)
            .map(|live| live.rev)
    });
    let plan = edit_engine::render::export_plan(&project, &options)?;
    if let Some(undrawn) = undrawn(&project, plan.start, plan.end) {
        return Err(undrawn);
    }
    let mut attrs = Map::new();
    attrs.insert("frames".to_owned(), json!((plan.end - plan.start).max(0)));
    span.set(attrs);
    // The edit as it is, before a watermark goes over it: what this export is of (its hash and clip map).
    let edit = project.clone();
    let project = match &mark {
        Some(mark) => with_mark(&project, &plan, mark)?,
        None => project,
    };
    let chunks = edit_engine::render::chunk_name(&project, &options, &plan);
    let mut path = edit_engine::export::with_extension(output, options.format);
    let folder = path
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    std::fs::create_dir_all(&folder)
        .map_err(|error| format!("couldn't make {}: {error}", folder.display()))?;
    let name = path
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .ok_or_else(|| "export needs a file name".to_owned())?;
    let real = std::fs::canonicalize(&folder).map_err(|error| error.to_string())?;
    path = real.join(name);
    if path.exists() {
        let existing = std::fs::canonicalize(&path).ok();
        let overwrites = project
            .media
            .iter()
            .any(|media| existing.is_some() && std::fs::canonicalize(&media.path).ok() == existing);
        if overwrites {
            return Err("export would overwrite source footage; choose another file".to_owned());
        }
    }
    // Refused up front when the disks can't hold it, never halfway: Edit's own cache gives room first.
    let cache = app.store.cache_dir();
    let own_chunks = chunks.clone().unwrap_or_else(|| project.id.clone());
    // Cover the queue and room-making too, before any encoder has opened its sources.
    let chunk_path = chunk_folder(&cache, &own_chunks);
    let inputs = crate::file_pins::pin(
        project
            .media
            .iter()
            .filter(|m| !m.path.contains("://"))
            .map(|m| Path::new(&m.path))
            .chain([chunk_path.as_path(), path.as_path()]),
    );
    let last = export_bar::last_chunks(&chunk_path);
    let fps = options.fps.map_or_else(|| project.fps(), f64::from);
    let sizes = Sizes {
        bytes: export_bar::expected_bytes(&options, &plan, fps, last.as_ref()),
        review: if extra.share {
            export_bar::review_bytes((plan.end - plan.start).max(0) as f64 / fps.max(1.0))
        } else {
            0
        },
        restore: 0,
        made: 0.0,
    };
    let device = |path: &Path| export_bar::device_of(path);
    let mut short = export_bar::room_for(sizes, &cache, &real, &free_on, &device);
    if short.is_some() {
        make_room(
            app,
            export_bar::room_wanted(sizes, &cache, &real, &device)
                + crate::cache_cleanup::KEEP_FREE_BYTES,
        );
        short = export_bar::room_for(sizes, &cache, &real, &free_on, &device);
    }
    if let Some(short) = short {
        return Err(short);
    }
    let whole = matches!(options.format, Format::H264 | Format::Hevc | Format::Prores)
        && plan.start == 0
        && plan.end >= project.duration()
        && plan.end > 0;
    if extra.drive == Some(true) && !whole {
        return Err("only a whole video export (MP4 or MOV) uploads to Drive".to_owned());
    }
    let shown_path = path.to_string_lossy().into_owned();
    {
        let reg = app.exports.reg.lock();
        if let Some(already) = reg.jobs.get(&project.id) {
            let file = Path::new(&already.output)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            return Err(format!(
                "this project already has an export running (into {file}): wait for it (wait {{for: [\"export\"]}}) or cancel it"
            ));
        }
        if reg.jobs.values().any(|one| one.output == shown_path) {
            return Err("another export is writing this output path".to_owned());
        }
    }
    if extra.fresh_chunks {
        if let Err(error) = std::fs::remove_dir_all(chunk_folder(&cache, &own_chunks)) {
            if error.kind() != std::io::ErrorKind::NotFound {
                return Err(format!(
                    "couldn't clear the failed render's chunks: {error}"
                ));
            }
        }
    }
    // The timeline it's started with (the edit, not its language or the watermark over it: a restart lays those on
    // again), so a restart carries it on as asked, never edits made since.
    let snapshot = (!extra.stretch).then(|| snapshot_file(&home, &own.id));
    if let Some(snapshot) = &snapshot {
        serde_json::to_vec(&own)
            .map_err(|error| error.to_string())
            .and_then(|text| {
                std::fs::create_dir_all(home.join("jobs"))
                    .and_then(|()| write_atomic(snapshot, &text))
                    .map_err(|error| error.to_string())
            })
            .map_err(|error| {
                format!("couldn't keep this export's timeline for a restart: {error}")
            })?;
    }
    let mut args = Map::new();
    args.insert(
        "options".to_owned(),
        serde_json::to_value(&options).unwrap_or(Value::Null),
    );
    args.insert("output".to_owned(), Value::String(shown_path.clone()));
    if let Some(drive) = extra.drive {
        args.insert("drive".to_owned(), Value::Bool(drive));
    }
    if let Some(snapshot) = &snapshot {
        args.insert(
            "snapshot".to_owned(),
            Value::String(snapshot.to_string_lossy().into_owned()),
        );
    }
    for (name, on) in [
        ("keepLocal", extra.keep_local),
        ("saved", extra.saved),
        ("share", extra.share),
        ("replace", extra.replace),
        ("check", extra.check),
    ] {
        if on {
            args.insert(name.to_owned(), Value::Bool(true));
        }
    }
    for (name, value) in [
        ("note", &extra.note),
        ("watermark", &extra.watermark),
        ("language", &extra.language),
    ] {
        if let Some(value) = value {
            args.insert(name.to_owned(), Value::String(value.clone()));
        }
    }
    // A stretch's key is never written, so settling or ending it changes nothing in the job table.
    let key = if extra.stretch {
        key_of("export", &project.id, "stretch")
    } else {
        app.jobs.begin("export", &project.id, args, "", None)
    };
    // It carries on from the chunks made.
    app.exports.ahead.stop(&project.id);
    let frames = (plan.end - plan.start).max(0);
    let mut bytes = Map::new();
    bytes.insert("bytes_expected".to_owned(), json!(sizes.bytes));
    span.set(bytes);
    let stop = Arc::new(AtomicBool::new(false));
    let id = project.id.clone();
    let running = Running {
        name: project.name.clone(),
        output: shown_path.clone(),
        key: key.clone(),
        chunks: chunks.clone(),
        stop: Arc::clone(&stop),
        cancelled: false,
        queued: true,
        timeline: timeline_hash(&edit),
        rev,
        language: extra
            .language
            .clone()
            .filter(|language| language != crate::in_language::ORIGINAL),
        options_key: options_key(&options, extra.watermark.as_deref()),
        clips: clip_map(&edit),
        share: extra.share,
        by_agent: extra.by_agent,
        note: extra.note.clone().filter(|note| !note.is_empty()),
        waiting: None,
        stretch: extra.stretch,
        check: extra.check,
        beats: if extra.stretch {
            extra.beats.clone()
        } else {
            Some(key.clone())
        },
        sizes,
        seconds: frames as f64 / fps.max(1.0),
        frames,
        cost: frames.max(1) as f64 * f64::from(plan.width.max(1)) * f64::from(plan.height.max(1)),
        started_ms: now_ms(),
        run_started_ms: None,
        current: 0.0,
        eta: None,
        queue_line: None,
        made: None,
        snapshot: snapshot.clone(),
        span: span.clone(),
    };
    // Slice 5b: up to Drive when asked, else a whole subtitled video by default (drive.ts `wanted`).
    let drive = extra
        .drive
        .unwrap_or_else(|| whole && !extra.share && !extra.keep_local && subtitle_video(&project));
    let job = Render {
        inputs,
        project,
        options: options.clone(),
        plan,
        output: path.clone(),
        id: id.clone(),
        stop,
        span,
        whole,
        drive,
        keep_local: extra.keep_local,
        saved: extra.saved || extra.keep_local || extra.stretch,
    };
    {
        let mut reg = app.exports.reg.lock();
        reg.jobs.insert(id.clone(), running);
        reg.held.insert(
            id.clone(),
            Held {
                options,
                output: path.clone(),
                extra: Extra {
                    rev: None,
                    ..extra.clone()
                },
            },
        );
        if let Some(running) = reg.jobs.get_mut(&id) {
            waits_for(running, Some("its turn"));
        }
        let weak = Arc::downgrade(app);
        // The queue can start this job on a different worker. Keep access to
        // the server's cloud client even with no editor or effects running.
        let runtime = tokio::runtime::Handle::try_current().ok();
        reg.starts.insert(
            id.clone(),
            Box::new(move || {
                let Some(app) = weak.upgrade() else {
                    return;
                };
                let thread_app = Arc::clone(&app);
                let spawned = std::thread::Builder::new()
                    .name(format!("export {}", job.id))
                    .spawn(move || {
                        let _entered = runtime.as_ref().map(|runtime| runtime.enter());
                        run(&thread_app, job);
                    });
                if let Err(error) = spawned {
                    crate::diag::error("export", &format!("couldn't start an export: {error}"));
                    release_one(&app);
                }
            }),
        );
        reg.queue.push(id.clone());
    }
    let queued: Vec<String> = app.exports.reg.lock().queue.clone();
    for one in queued.iter().filter(|one| **one != id) {
        notify(app, one);
    }
    drain(app);
    if app
        .exports
        .reg
        .lock()
        .jobs
        .get(&id)
        .is_some_and(|one| one.queued)
    {
        note_queued(app, &id);
        publish(app, &id, "queued", 0.0, Map::new());
    }
    Ok(path)
}

/// One export to render, as it was accepted.
struct Render {
    inputs: crate::file_pins::Pins,
    project: Project,
    options: ExportOptions,
    plan: Plan,
    output: PathBuf,
    id: String,
    stop: Arc<AtomicBool>,
    span: Span,
    whole: bool,
    drive: bool,
    keep_local: bool,
    saved: bool,
}

/// How an engine job ended (`watch_engine`).
enum Ended {
    Ok,
    Failed(ExportError),
    Stalled,
    Abandoned,
}

/// An export's run, from its place in the line to its outcome.
fn run(app: &Arc<App>, job: Render) {
    let Render {
        inputs: _inputs,
        project,
        options,
        plan,
        output,
        id,
        stop,
        span,
        whole,
        drive,
        keep_local,
        saved,
    } = job;
    let home = app.store.home().to_path_buf();
    let cache = app.store.cache_dir();
    let chunks = app
        .exports
        .reg
        .lock()
        .jobs
        .get(&id)
        .and_then(|one| one.chunks.clone())
        .unwrap_or_else(|| id.clone());
    let chunk_dir = chunk_folder(&cache, &chunks);
    let _encoder = crate::encoder::export();
    let heavy = app.scheduler.export(&id, &project.name);
    // The bar never goes back within an export.
    let best = Mutex::new(0.0_f64);
    let emit = |state: &'static str, progress: f64, extra: Map<String, Value>| {
        let progress = if state == "running" {
            let mut best = best.lock();
            *best = best.max(progress);
            *best
        } else {
            progress
        };
        if state == "running" {
            heavy.progress(progress);
        }
        publish(app, &id, state, progress, extra);
    };
    let phase = |phase: &str| {
        let mut extra = Map::new();
        extra.insert("phase".to_owned(), Value::String(phase.to_owned()));
        extra
    };
    // Chunks left by a run cut short count as done from its first line.
    if let Some((_, made)) =
        export_bar::made_share(&chunk_dir, None, None).filter(|(_, made)| *made > 0.0)
    {
        if let Some(running) = app.exports.reg.lock().jobs.get_mut(&id) {
            running.made = Some(made);
        }
        let sound = if plan.audio { 1.0 - SOUND_SHARE } else { 1.0 };
        *best.lock() = export_bar::shown_progress(None, Some((1.0 - JOIN_SHARE) * sound * made));
    }
    emit("running", 0.0, phase("preparing the footage"));
    let made_from = made_of(app, &project, &options);
    let started = Instant::now();
    let folder = output
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let mut fresh = options.format == Format::H264 && nothing_to_reuse(&cache, &chunks);
    let before = edit_engine::chunks::whole_of(&chunk_dir);
    let result = render_all(
        app, &project, &options, &plan, &output, &id, &stop, &span, &chunk_dir, &folder,
        &mut fresh, false, &emit,
    );
    if result.is_ok() {
        // The last export's file again, or one made ahead: nothing of this computer's pace.
        if before.is_some() && before == edit_engine::chunks::whole_of(&chunk_dir) {
            if let Some(running) = app.exports.reg.lock().jobs.get_mut(&id) {
                running.made = Some(1.0);
            }
            fresh = false;
        }
        ahead::used(app, &project.id, &chunk_dir);
    }
    let cancelled = stop.load(Ordering::Acquire)
        || app
            .exports
            .reg
            .lock()
            .jobs
            .get(&id)
            .is_some_and(|one| one.cancelled);
    release_one(app);
    let frames = (plan.end - plan.start).max(0);
    let took = started.elapsed().as_secs_f64();
    let (key, timeline, rev, language, clips, made, snapshot, stretch, share, check) = {
        let reg = app.exports.reg.lock();
        match reg.jobs.get(&id) {
            Some(one) => (
                one.key.clone(),
                one.timeline.clone(),
                one.rev,
                one.language.clone(),
                one.clips.clone(),
                one.made,
                one.snapshot.clone(),
                one.stretch,
                one.share,
                one.check,
            ),
            None => return,
        }
    };
    let mut archive = None;
    // How it ended, said once nothing of it is left to refuse the next one.
    let mut ended = None;
    let mut waits = false;
    match result {
        Ok(()) if !cancelled => {
            crate::diag::info(
                "export",
                &format!(
                    "{} exported {frames} frames in {took:.1}s ({:.1} frames/s) to {}",
                    project.name,
                    frames as f64 / took.max(1e-3),
                    output.display()
                ),
            );
            // This computer's pace, from the frames this run rendered alone (one that reused over half says little).
            let before = made.unwrap_or(0.0).clamp(0.0, 1.0);
            if !stretch && before <= 0.5 {
                crate::export_speeds::note_export(
                    &home,
                    (frames as f64 * (1.0 - before)).round() as i64,
                    took,
                );
            }
            let bytes = std::fs::metadata(&output).ok().map(|meta| meta.len());
            let shown_path = output.to_string_lossy().into_owned();
            {
                let mut reg = app.exports.reg.lock();
                reg.finished.retain(|done| *done != shown_path);
                reg.finished.push(shown_path.clone());
                let over = reg.finished.len().saturating_sub(KEEP_FINISHED);
                reg.finished.drain(..over);
                reg.held.remove(&id);
            }
            let mut done = Map::new();
            done.insert("seconds".to_owned(), json!(took));
            done.insert("bytes".to_owned(), json!(bytes));
            // Up to Drive behind it (drive.rs), signed in: its `drive` events say how it goes.
            let drive = drive && app.cloud.enabled();
            done.insert("drive".to_owned(), Value::Bool(drive));
            if drive {
                crate::drive::start(app, &project, &shown_path);
            }
            ended = Some(("done", 1.0, done));
            let mut attrs = Map::new();
            if let Some(bytes) = bytes {
                attrs.insert("bytes".to_owned(), json!(bytes));
            }
            attrs.insert(
                "fps".to_owned(),
                json!((frames as f64 / took.max(1e-3) * 10.0).round() / 10.0),
            );
            if let Some(made) = made {
                attrs.insert("reused".to_owned(), json!((made * 100.0).round() / 100.0));
            }
            span.set(attrs);
            let listing = span.child("list the file", crate::trace::Options::default());
            let subtitles = fresh && frames >= SPEED_FRAMES;
            let mut marks = managed::marks(&output, saved, !share && !drive);
            marks.insert(MADE_OF.to_owned(), Value::String(made_from));
            if check {
                marks.insert(managed::CHECK.to_owned(), Value::Bool(true));
            }
            let record = ExportRecord {
                path: shown_path.clone(),
                name: output.file_name().map_or_else(
                    || shown_path.clone(),
                    |name| name.to_string_lossy().into_owned(),
                ),
                finished_ms: now_ms(),
                seconds: took,
                bytes,
                frames,
                whole: plan.start == 0 && plan.end >= project.duration(),
                start: Some(plan.start),
                format: format_name(&options),
                fresh_fps: subtitles
                    .then(|| (frames as f64 / took.max(1e-3) * 10.0).round() / 10.0),
                subtitles: subtitles.then(|| subtitle_video(&project)),
                timeline: Some(timeline.clone()),
                cloud_key: None,
                rev,
                language,
                rest: marks,
            };
            app.exports.remember(&home, &id, record.clone());
            // Shares have their own durable full-quality upload. Stretches
            // belong to the batch, which must keep its export row.
            if !drive && !share && !stretch && !keep_local && !check && app.cloud.enabled() {
                archive = archive_handoff(app, &key, &id, record);
            }
            let map = serde_json::to_vec(&clips).unwrap_or_default();
            let mapped = std::fs::create_dir_all(home.join("export-maps"))
                .and_then(|()| write_atomic(&map_file(&home, &timeline), &map));
            match mapped {
                Ok(()) => listing.end("ok", None),
                Err(error) => {
                    listing.fail(&error.to_string());
                    crate::diag::warn(
                        "export",
                        &format!("couldn't keep {}'s clip map: {error}", project.name),
                    );
                }
            }
            let _ = whole;
            span.end("ok", None);
        }
        Ok(()) | Err(_) if cancelled => {
            crate::diag::info("export", &format!("{} export cancelled", project.name));
            ended = Some(("cancelled", 0.0, Map::new()));
            span.end("cancelled", Some("cancelled"));
            if !stretch {
                app.jobs.cancelled(&key);
            }
        }
        Ok(()) => span.end("ok", None),
        Err(failed) => {
            let said = failed.message.clone();
            let kind = failure::surely(&failed);
            if !stretch {
                if failed.kind == Some(Kind::Passing) {
                    // Given up on by the engine, or the line dropped under it: waits and goes again by itself.
                    app.jobs.wait(&key, &failed, None);
                } else if kind == Some(Kind::Passing) {
                    crate::diag::warn(
                        "export",
                        &format!(
                            "{}: the connection dropped under the export ({}); it waits and goes again by itself",
                            project.name,
                            said.chars().take(160).collect::<String>()
                        ),
                    );
                    app.jobs.wait(
                        &key,
                        &Failure::new(format!(
                            "could not reach the footage in the cloud: the connection dropped while {} was exporting",
                            project.name
                        )),
                        None,
                    );
                } else if waits_on(kind) {
                    crate::diag::warn(
                        "export",
                        &format!(
                            "{}: {}; it waits and goes again by itself",
                            project.name,
                            said.chars().take(160).collect::<String>()
                        ),
                    );
                    app.jobs.wait(&key, &failed, None);
                } else {
                    let mut args = Map::new();
                    args.insert("name".to_owned(), Value::String(project.name.clone()));
                    app.jobs.settle_with(
                        &key,
                        State::Failed,
                        Settled {
                            error: Some(said.clone()),
                            build: Some(crate::config::current_build().to_owned()),
                            args,
                            ..Settled::default()
                        },
                    );
                }
            }
            let listed = (!stretch).then(|| app.jobs.get(&key)).flatten();
            waits = listed
                .as_ref()
                .is_some_and(|row| row.state == State::Waiting);
            if !share && waits {
                let line = if kind == Some(Kind::Room) {
                    failure::wait_line(Kind::Room, &said, None)
                } else if crate::network::says(&said) {
                    said.clone()
                } else {
                    let why = listed
                        .as_ref()
                        .and_then(|row| row.why.clone())
                        .map(|why| format!(" ({})", why.trim_end_matches('.')))
                        .unwrap_or_default();
                    format!("waiting to start again by itself{why}")
                };
                if let Some(running) = app.exports.reg.lock().jobs.get_mut(&id) {
                    running.waiting = Some(line);
                    running.queued = true;
                }
                emit("queued", 0.0, Map::new());
                span.end(
                    "failed",
                    Some(&format!("waits and goes again by itself: {said}")),
                );
            } else {
                let mut extra = Map::new();
                extra.insert("error".to_owned(), Value::String(said.clone()));
                ended = Some(("failed", 0.0, extra));
                span.end("failed", Some(&said));
            }
        }
    }
    let failed_kept = !cancelled
        && !stretch
        && app
            .jobs
            .get(&key)
            .is_some_and(|row| matches!(row.state, State::Failed | State::Waiting));
    if !stretch && !failed_kept && archive.is_none() {
        app.jobs.end(&key);
    }
    // The timeline it was started with stays for an export that waits to go again.
    if let Some(snapshot) = snapshot.filter(|_| !waits) {
        let _ = std::fs::remove_file(snapshot);
    }
    // Never say it ended before the record, clip map and durable job have
    // settled: a Retry right after "cancelled" was refused as already in the
    // queue. No work on the old project key after this point.
    if let Some((state, progress, extra)) = ended {
        emit(state, progress, extra);
    } else {
        let running = app.exports.reg.lock().jobs.remove(&id);
        if let Some(running) = running {
            waits_for(&running, None);
        }
    }
    drain(app);
    if let Some(job) = archive {
        start_archive(Arc::clone(app), job);
    }
}

/// Whether a project is a subtitle video (drive.ts `subtitleVideo`): its edit is captioned footage, no script.
pub fn subtitle_video(project: &Project) -> bool {
    project.script.is_none()
        && project
            .clips
            .iter()
            .any(|clip| matches!(clip.content, edit_core::ClipContent::Text { .. }))
}

/// A place among the exports for work nobody waits on, given back through `give_way`: none once `stop`ped.
fn begin_place(
    app: &Arc<App>,
    stop: &AtomicBool,
    give_way: GiveWay,
) -> Option<(Place, Option<crate::encoder::Lease>)> {
    let look = Duration::from_millis(200);
    while crate::encoder::reviewing() {
        if stop.load(Ordering::Acquire) {
            return None;
        }
        std::thread::sleep(look);
    }
    let place = match app.exports.take_turn(app, Some(Arc::clone(&give_way))) {
        TurnAsk::Now(place) => place,
        TurnAsk::Later(turn, given) => loop {
            if stop.load(Ordering::Acquire) {
                app.exports.cancel_turn(turn);
                // Given just as it was stopped: handed straight back (dropped).
                drop(given.try_recv());
                return None;
            }
            match given.recv_timeout(look) {
                Ok(place) => break place,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            }
        },
    };
    Some((place, crate::encoder::playback(give_way)))
}

/// The export's render: room asked for again, the footage as it reads now, and the engine watched to its end, started
/// again when it stalls.
#[allow(clippy::too_many_arguments)]
fn render_all(
    app: &Arc<App>,
    project: &Project,
    options: &ExportOptions,
    plan: &Plan,
    output: &Path,
    id: &str,
    stop: &Arc<AtomicBool>,
    span: &Span,
    chunk_dir: &Path,
    folder: &Path,
    fresh: &mut bool,
    quiet: bool,
    emit: &(dyn Fn(&'static str, f64, Map<String, Value>) + Sync),
) -> Result<(), Failure> {
    let cache = app.store.cache_dir();
    let home = app.store.home().to_path_buf();
    let phase = |phase: &str| {
        let mut extra = Map::new();
        extra.insert("phase".to_owned(), Value::String(phase.to_owned()));
        extra
    };
    // Room for it now, as it starts (it may have waited in line a long while), only the rest of a run cut short.
    let room_now = |resumed: Option<f64>| -> Result<u64, Failure> {
        let sizes = app
            .exports
            .reg
            .lock()
            .jobs
            .get(id)
            .map(|one| Sizes {
                made: resumed.or(one.made).unwrap_or(0.0),
                ..one.sizes
            })
            .unwrap_or_default();
        let device = |path: &Path| export_bar::device_of(path);
        let mut short = export_bar::room_short(sizes, &cache, folder, &free_on, &device);
        if short > 0 {
            make_room(
                app,
                export_bar::room_wanted(sizes, &cache, folder, &device)
                    + crate::cache_cleanup::KEEP_FREE_BYTES,
            );
            short = export_bar::room_short(sizes, &cache, folder, &free_on, &device);
        }
        if short > 0 {
            let said = export_bar::room_for(sizes, &cache, folder, &free_on, &device)
                .unwrap_or_else(|| export_bar::disk_full(short));
            return Err(Failure {
                message: said,
                kind: Some(Kind::Room),
                room_bytes: short,
                retry_after_ms: None,
            });
        }
        Ok(export_bar::room_wanted(sizes, &cache, folder, &device))
    };
    let connected = || match cut_off_for(app, project, plan.start, plan.end) {
        None => Ok(()),
        Some(why) => {
            let mut attrs = Map::new();
            attrs.insert("waits_for".to_owned(), json!("the connection"));
            span.set(attrs);
            Err(Failure::of(Kind::Passing, why))
        }
    };
    connected()?;
    let mut resumed = None;
    let mut render_space = room_now(resumed)?;
    let previous = previous::restore(app, id, chunk_dir, stop, || {
        emit(
            "running",
            0.,
            phase("fetching the previous export to reuse unchanged footage"),
        );
    });
    if previous.is_some() {
        *fresh = false;
    }
    let mut attempt: u64 = 0;
    let mut stalled = HashSet::new();
    let mut engine_at = 0.0_f64;
    loop {
        if stop.load(Ordering::Acquire) {
            return Err(Failure::new("cancelled"));
        }
        connected()?;
        // Its renders read from where the edit has them now; footage once gone on without plays nothing.
        let live = app.store.get(id).map(|live| (*live.project).clone());
        let reading = crate::missing_media::playable(&home, &located(project, live.as_ref()));
        // Cloud footage read at full quality: its original here, else through the loopback reader (cloud_media.rs).
        let mut reading =
            crate::cloud_media::for_export_checked(app, &reading).map_err(Failure::new)?;
        let copies = crate::file_pins::pin(
            reading
                .media
                .iter()
                .filter(|m| !m.path.contains("://"))
                .map(|m| &m.path),
        );
        if let Some(why) = signed_out_for(app, &reading, plan.start, plan.end) {
            let mut attrs = Map::new();
            attrs.insert("waits_for".to_owned(), json!("a sign-in"));
            span.set(attrs);
            return Err(Failure::of(Kind::Signin, why));
        }
        // A render it shows that isn't here: Slice 6c makes it again before the engine starts; said plainly here.
        let shown: HashSet<&str> = reading
            .clips
            .iter()
            .filter_map(|clip| clip.media_id())
            .collect();
        if let Some(gone) = reading.media.iter().find(|media| {
            shown.contains(media.id.as_str())
                && media.effect.is_some()
                && media.effect_key.is_some()
                && !media.path.contains("://")
                && !is_file(Path::new(&media.path))
        }) {
            return Err(Failure::new(format!(
                "the {} effect's render isn't there ({}): open the project so Edit renders it again, then press Retry",
                gone.effect.as_deref().unwrap_or("?"),
                gone.path
            )));
        }
        let originals = originals::prepare(
            app,
            &mut reading,
            plan,
            options.format,
            &stalled,
            render_space,
            stop,
            |progress, name| {
                app.jobs.beat(&key_of("export", id, ""));
                emit(
                    "running",
                    export_bar::shown_progress(Some(progress / 2.), None),
                    phase(name),
                );
            },
        )?;
        let downloaded = originals.is_some();
        let counts = Mutex::new([None; 2]);
        let note = |lane: usize, done, total| {
            let mut counts = counts.lock();
            let Some(count) = counts.get_mut(lane) else {
                return;
            };
            *count = Some((done, total));
            if let [Some(video), Some(audio)] = *counts {
                if let Some((name, progress)) = export_bar::prep_line(video, audio) {
                    let progress = if downloaded {
                        (1. + progress) / 2.
                    } else {
                        progress
                    };
                    app.jobs.beat(&key_of("export", id, ""));
                    emit(
                        "running",
                        export_bar::shown_progress(Some(progress), None),
                        phase(&name),
                    );
                }
            }
        };
        let (cuts, sounds) = std::thread::scope(|scope| {
            let footage = std::thread::Builder::new()
                .name("preparing footage".into())
                .spawn_scoped(scope, || {
                    excerpts::prepare(app, &reading, plan.start, plan.end, stop, |done, total| {
                        note(0, done, total)
                    })
                });
            let sounds = sound::prepare(app, &reading, plan, false, stop, |done, total| {
                note(1, done, total)
            });
            let cuts = footage.ok().and_then(|t| t.join().ok());
            (cuts, sounds)
        });
        if stop.load(Ordering::Acquire) {
            return Err(Failure::new("cancelled"));
        }
        room_now(resumed)?;
        let prepared = (downloaded
            || counts
                .into_inner()
                .into_iter()
                .flatten()
                .any(|(_, total)| total > 0))
        .then_some(1.);
        emit(
            "running",
            export_bar::shown_progress(prepared, Some(0.0)),
            phase("starting the export"),
        );
        let partial = edit_engine::render::partial_path(output, &reading.id, options.format);
        let ended = watch_engine(
            app,
            &reading,
            options,
            plan,
            output,
            id,
            stop,
            span,
            chunk_dir,
            previous.clone(),
            [Some(copies), originals, cuts],
            sounds,
            prepared,
            &partial,
            attempt + stalled.len() as u64,
            &mut engine_at,
            quiet,
            emit,
        );
        match ended {
            Ended::Ok => return Ok(()),
            Ended::Failed(ExportError {
                message: error,
                stalled_media,
            }) => {
                if stop.load(Ordering::Acquire) {
                    return Err(Failure::new("cancelled"));
                }
                // A different encoder can't fix a reader. Retry once per distinct
                // original, with the same timeline and the chunks already made.
                if let Some(source) = stalled_media
                    .as_deref()
                    .and_then(|id| reading.media(id))
                    .and_then(|media| originals::streamed(app, media))
                    .filter(|source| stalled.insert(source.original.clone()))
                {
                    *fresh = false;
                    // Credit the pieces this attempt just finished. Keep the
                    // initial share for measuring this computer's render pace.
                    resumed = export_bar::made_share(chunk_dir, None, None).map(|(_, made)| made);
                    render_space = room_now(resumed)?;
                    span.add("stalled_sources", 1.);
                    crate::diag::warn("export", &format!(
                        "{}: {error}. Downloading the original ({:.1} MB) and resuming from completed chunks",
                        project.name, source.size as f64 / 1e6
                    ));
                    continue;
                }
                if export_bar::out_of_space(&error) {
                    let sizes = app
                        .exports
                        .reg
                        .lock()
                        .jobs
                        .get(id)
                        .map(|one| one.sizes)
                        .unwrap_or_default();
                    let device = |path: &Path| export_bar::device_of(path);
                    let short = export_bar::room_short(sizes, &cache, folder, &free_on, &device);
                    let said = export_bar::room_for(sizes, &cache, folder, &free_on, &device)
                        .unwrap_or_else(|| export_bar::disk_full(short));
                    return Err(Failure {
                        message: said,
                        kind: Some(Kind::Room),
                        room_bytes: short,
                        retry_after_ms: None,
                    });
                }
                return Err(Failure::new(error));
            }
            Ended::Abandoned => {
                let count = app.exports.abandoned.fetch_add(1, Ordering::Relaxed) + 1;
                return Err(if stop.load(Ordering::Acquire) {
                    Failure::new("cancelled")
                } else if count > 1 {
                    Failure::new(
                        "The export did not stop after its render stalled. Press Retry to run it again.",
                    )
                } else {
                    Failure::of(
                        Kind::Passing,
                        "the video's render never ended after it was told to stop: it goes again by itself on a fresh job",
                    )
                });
            }
            Ended::Stalled => {
                *fresh = false;
                attempt += 1;
                span.add("restarts", 1.0);
                let stall_ms = app.exports.tune.stall_ms.load(Ordering::Relaxed);
                let minutes = (stall_ms as f64 / 60_000.0).round();
                let tries = app.exports.tune.tries.load(Ordering::Relaxed);
                if attempt >= tries {
                    return Err(Failure::new(format!(
                        "the export stopped moving {tries} times (nothing new for {minutes} minutes each)"
                    )));
                }
                crate::diag::warn(
                    "export",
                    &format!(
                        "{}: nothing new for {minutes} minutes; starting it again (the chunks made are kept)",
                        project.name
                    ),
                );
                emit(
                    "running",
                    export_bar::shown_progress(prepared, Some(engine_at.max(0.0))),
                    phase("starting the render again"),
                );
            }
        }
    }
}

enum Heard {
    Progress(f32),
    Done(Result<(), ExportError>),
}

/// One engine job, watched to its end (exports.ts `EngineWatch`): no progress for `stall_ms` stops it (stalled), and
/// once told to stop it has `abandon_ms` to end before it's left to itself. Its bar looked at as it goes.
#[allow(clippy::too_many_arguments)]
fn watch_engine(
    app: &Arc<App>,
    reading: &Project,
    options: &ExportOptions,
    plan: &Plan,
    output: &Path,
    id: &str,
    stop: &Arc<AtomicBool>,
    span: &Span,
    chunk_dir: &Path,
    previous: Option<Arc<previous::Copy>>,
    footage: [Option<crate::file_pins::Pins>; 3],
    sounds: sound::Copies,
    prepared: Option<f64>,
    partial: &Path,
    attempt: u64,
    engine_at: &mut f64,
    quiet: bool,
    emit: &dyn Fn(&'static str, f64, Map<String, Value>),
) -> Ended {
    let mut attrs = Map::new();
    attrs.insert("attempt".to_owned(), json!(attempt + 1));
    let rendering = span.child(
        "render",
        crate::trace::Options {
            attrs: Some(attrs),
            ..crate::trace::Options::default()
        },
    );
    let cancel = Arc::new(AtomicBool::new(false));
    let (sender, heard) = mpsc::channel::<Heard>();
    let mut bar = ExportBar::new(chunk_dir.to_path_buf(), plan.audio);
    bar.engine_begins(export_bar::now_ms_f(), partial.to_path_buf());
    let mut options = options.clone();
    // A call wedged inside VideoToolbox can retain its encoder even after Stop.
    // Retrying via FFmpeg's VideoToolbox path would hit the same media engine.
    if cfg!(target_os = "macos")
        && app.exports.abandoned.load(Ordering::Relaxed) > 0
        && matches!(options.format, Format::H264 | Format::Hevc)
        && edit_engine::render::chunk_profile(&options)
            == edit_engine::export::EncoderProfile::HwVideotoolbox
    {
        options.hardware = false;
        // The abandoned job may still own the project's chunk folder.
        options.encoder = None;
        crate::diag::warn(
            "export",
            &format!(
                "{}: using software video encoding after an earlier render failed to stop",
                reading.name
            ),
        );
    }
    let spawned = std::thread::Builder::new()
        .name(format!("export engine {id}"))
        .spawn({
            let (mut project, options, plan, output, partial) = (
                reading.clone(),
                options,
                plan.clone(),
                output.to_path_buf(),
                partial.to_path_buf(),
            );
            let cache = app.store.cache_dir();
            let cancel = Arc::clone(&cancel);
            let rendering = rendering.clone();
            let owner = Arc::clone(app);
            move || {
                let claim = crate::trace::engine_into(&project.id, &rendering);
                let contents = project
                    .media
                    .iter()
                    .take_while(|_| !cancel.load(Ordering::Acquire))
                    .filter_map(|media| {
                        content_of(media, Some(&owner)).map(|content| (media.id.clone(), content))
                    })
                    .collect();
                drop(owner);
                let _inputs = (footage, sounds.pins);
                let progress_to = sender.clone();
                if quiet {
                    edit_engine::util::background_thread();
                }
                let mut render = || {
                    let _pins = pin_graphics(&cache, &mut project, &cancel)?;
                    edit_engine::render::export_with_archive(
                        &project,
                        &options,
                        &plan,
                        &output,
                        &partial,
                        &cache,
                        &sounds.paths,
                        &contents,
                        previous
                            .as_ref()
                            .map(|copy| (&copy.manifest, copy.file.as_path())),
                        &cancel,
                        |progress| {
                            let _ = progress_to.send(Heard::Progress(progress));
                        },
                    )
                };
                let result = edit_engine::util::catch("the export", || {
                    if quiet {
                        edit_engine::media::as_background(render)
                    } else {
                        render()
                    }
                })
                .map_err(ExportError::from)
                .and_then(|result| result);
                claim.release();
                let _ = sender.send(Heard::Done(result));
            }
        });
    if let Err(error) = spawned {
        rendering.fail(&error.to_string());
        return Ended::Failed(format!("couldn't start the export's render: {error}").into());
    }
    let stall = Duration::from_millis(app.exports.tune.stall_ms.load(Ordering::Relaxed));
    let abandon = Duration::from_millis(app.exports.tune.abandon_ms.load(Ordering::Relaxed));
    let look = Duration::from_millis(export_bar::LOOK_EVERY_MS);
    let mut moved = Instant::now();
    let mut sent_at: Option<Instant> = None;
    let mut stalled = false;
    let mut last: f32 = -1.0;
    let mut joined: u64 = 0;
    let mut said = (Instant::now() - PROGRESS_EVERY, None::<&'static str>);
    let beats = app
        .exports
        .reg
        .lock()
        .jobs
        .get(id)
        .and_then(|one| one.beats.clone());
    let say = |bar: &ExportBar, said: &mut (Instant, Option<&'static str>), force: bool| {
        if !bar.ready() {
            return;
        }
        let phase = bar.phase();
        if !force && said.0.elapsed() < PROGRESS_EVERY && said.1 == phase {
            return;
        }
        *said = (Instant::now(), phase);
        if let Some(made) = bar.made {
            if let Some(running) = app.exports.reg.lock().jobs.get_mut(id) {
                running.made = (made > 0.0).then_some(made);
            }
        }
        let mut extra = Map::new();
        if let Some(phase) = phase {
            extra.insert("phase".to_owned(), Value::String(phase.to_owned()));
        }
        emit(
            "running",
            export_bar::shown_progress(prepared, Some(bar.encode())),
            extra,
        );
    };
    let mut looked = Instant::now();
    let ended = loop {
        // Repeated progress messages can keep recv_timeout from ever expiring.
        if looked.elapsed() >= look {
            looked = Instant::now();
            bar.look();
            if bar.joined_bytes() > joined {
                joined = bar.joined_bytes();
                moved = looked;
            }
            say(&bar, &mut said, false);
            if sent_at.is_none() && !stop.load(Ordering::Acquire) && moved.elapsed() >= stall {
                stalled = true;
            }
        }
        if stop.load(Ordering::Acquire) || stalled {
            cancel.store(true, Ordering::Release);
            let since = *sent_at.get_or_insert_with(Instant::now);
            if since.elapsed() >= abandon {
                crate::diag::warn(
                    "export",
                    &format!(
                        "{}: the engine didn't end its job within {} s of being stopped; left to itself",
                        reading.name,
                        abandon.as_secs()
                    ),
                );
                break Ended::Abandoned;
            }
        }
        match heard.recv_timeout(look.saturating_sub(looked.elapsed())) {
            Ok(Heard::Progress(progress)) => {
                if progress != last {
                    last = progress;
                    *engine_at = f64::from(progress);
                    moved = Instant::now();
                    if let Some(beats) = &beats {
                        app.jobs.beat(beats);
                    }
                }
                bar.hear(f64::from(progress));
                if !bar.ready() {
                    bar.look();
                }
                say(&bar, &mut said, false);
            }
            Ok(Heard::Done(result)) => {
                break match result {
                    _ if stalled => Ended::Stalled,
                    Ok(()) => Ended::Ok,
                    Err(error) => Ended::Failed(error),
                };
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break Ended::Failed("the export's render ended without a word".to_owned().into());
            }
        }
    };
    match &ended {
        Ended::Ok => rendering.end("ok", None),
        Ended::Failed(error) => rendering.fail(&error.message),
        Ended::Stalled => rendering.end(
            "failed",
            Some(&format!(
                "nothing new for {} minutes",
                (stall.as_secs_f64() / 60.0).round()
            )),
        ),
        Ended::Abandoned => rendering.end(
            "failed",
            Some("the engine never ended a job it was told to stop"),
        ),
    }
    ended
}

/// Starts again an export a restart cut short, or one that waited to go again by itself (serve.ts `resumeExport`):
/// with the timeline it was started with, not edits made since (the edit as it is now when that couldn't be read,
/// and said so). A share's export is its share's to carry on. Reads and writes files: off the async workers.
pub fn resume(app: &Arc<App>, job: &Job, mark: Option<Mark>) -> Result<(), Resume> {
    let Some(live) = app.store.get(&job.project) else {
        return Err(Resume::Gone("the project is gone".to_owned()));
    };
    let home = app.store.home();
    if job.args.get("share") == Some(&Value::Bool(true)) {
        let owner = app.jobs.get(&key_of("share", &job.project, ""));
        if owner.is_some_and(|owner| owner.live()) {
            drop_left_snapshot(app, &job.project, &job.args);
            return Err(Resume::Gone("its share carries it on".to_owned()));
        }
        app.jobs.settle(
            &job.key,
            State::Failed,
            Some("the share was interrupted and its request is missing, so please share it again"),
            Some(crate::config::current_build()),
        );
        return Ok(());
    }
    let kept = resume_snapshot(home, &job.project, &job.args);
    let options = options_of(job.args.get("options")).map_err(Resume::from)?;
    let output = job
        .args
        .get("output")
        .and_then(Value::as_str)
        .map_or_else(|| default_export_path(home, &live.project), PathBuf::from);
    crate::drives::require_blocking(&output).map_err(Resume::from)?;
    let text = |name: &str| {
        job.args
            .get(name)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let flag = |name: &str| job.args.get(name) == Some(&Value::Bool(true));
    let extra = Extra {
        drive: job.args.get("drive").and_then(Value::as_bool),
        keep_local: flag("keepLocal"),
        saved: flag("saved"),
        replace: flag("replace"),
        check: flag("check"),
        note: text("note"),
        watermark: text("watermark"),
        ..Extra::default()
    };
    let project = match kept {
        Some(project) => project,
        None => {
            crate::diag::warn(
                "export",
                &format!(
                    "{} (key {}): Exported as the edit is now: the timeline it was started with couldn't be read after the restart.",
                    job.project, job.key
                ),
            );
            (*live.project).clone()
        }
    };
    // The kept timeline is the edit itself: its language is laid on again, as it was the first time.
    let extra = Extra {
        language: text("language"),
        ..extra
    };
    start(app, project, options, &output, extra, mark)
        .map(|_| ())
        .map_err(|error| Resume::Failed(Failure::new(error)))
}

/// Archive jobs retain the Bun output/key/record shape. Each new export gets
/// its own object, so two renders to the same path can finish in either order.
#[derive(Serialize, Deserialize)]
struct ArchiveFile {
    output: String,
    key: String,
    record: ExportRecord,
    #[serde(default)]
    modified_ns: Option<u64>,
}

fn file_stamp(path: &Path, bytes: u64) -> Option<u64> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() != bytes {
        return None;
    }
    let elapsed = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    u64::try_from(elapsed.as_nanos()).ok()
}

fn archive_handoff(app: &App, from: &str, id: &str, record: ExportRecord) -> Option<Job> {
    let bytes = record.bytes.filter(|size| *size > 0)?;
    let modified_ns = Some(file_stamp(Path::new(&record.path), bytes)?);
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce).ok()?;
    let part = format!("{:032x}", u128::from_le_bytes(nonce));
    let key = format!("edit/exports/{id}/{part}/{}", record.name);
    if !crate::cloud::valid_key(&key) {
        return None;
    }
    let args = ArchiveFile {
        output: record.path.clone(),
        key,
        record,
        modified_ns,
    };
    let Value::Object(args) = serde_json::to_value(args).ok()? else {
        return None;
    };
    app.jobs.hand_off(
        from,
        "archive",
        id,
        [(part.as_str(), args)],
        Some("uploading"),
        None,
    );
    app.jobs.get(&key_of("archive", id, &part))
}

impl ArchiveFile {
    fn matches(&self, listed: &ExportRecord) -> bool {
        self.output == self.record.path
            && self.output == listed.path
            && listed.cloud_key.is_none()
            && listed.bytes == self.record.bytes
            && listed.timeline == self.record.timeline
            && listed.frames == self.record.frames
            && (listed.finished_ms == self.record.finished_ms
                // Bun called nowMs twice, once for the list and once for the job.
                || (self.modified_ns.is_none() && listed.finished_ms < self.record.finished_ms
                    && listed.seconds == self.record.seconds))
    }
}

async fn send_archive(app: &Arc<App>, job: &Job) -> Result<(), Failure> {
    let Ok(file) = serde_json::from_value::<ArchiveFile>(Value::Object(job.args.clone())) else {
        return Err(Failure::of(
            Kind::Broken,
            "the export archive job is missing its record",
        ));
    };
    let Some(bytes) = file.record.bytes.filter(|size| *size > 0) else {
        return Ok(());
    };
    let home = app.store.home();
    let id = &job.project;
    if !file.key.starts_with(&format!("edit/exports/{id}/")) || !crate::cloud::valid_key(&file.key)
    {
        return Err(Failure::of(Kind::Broken, "invalid export archive key"));
    }
    if !app
        .exports
        .list(home, id)
        .iter()
        .any(|(record, _)| file.matches(record))
    {
        return Ok(()); // Replaced, already archived or forgotten while the job waited.
    }
    if !app.cloud.enabled() {
        return Err(Failure::of(Kind::Signin, "sign in to archive the export"));
    }
    let path = Path::new(&file.output);
    // A crash between upload and listing must not send the file again.
    let verified = || async {
        app.cloud
            .head(&file.key)
            .await
            .map(|head| head.is_some_and(|head| head.size == bytes))
            .map_err(|error| Failure::new(error.to_string()))
    };
    if !verified().await? {
        if !crate::drives::settled(path).await {
            return Err(Failure::of(
                Kind::Passing,
                "the export drive is unavailable",
            ));
        }
        let Some(stamp) = file_stamp(path, bytes) else {
            return Err(Failure::of(
                Kind::Person,
                "the original export is missing or has changed",
            ));
        };
        if file.modified_ns.is_some_and(|saved| saved != stamp) {
            return Ok(());
        }
        let (weak, row) = (Arc::downgrade(app), job.key.clone());
        let report: crate::cloud::Report = Arc::new(move |_, _| {
            if let Some(app) = weak.upgrade() {
                app.jobs.beat(&row);
            }
        });
        app.cloud
            .upload_behind(
                path,
                &file.key,
                Some(report),
                Some(&app.cloud_media.stopping),
            )
            .await
            .map_err(|error| Failure::new(error.to_string()))?;
        if !verified().await? {
            return Err(Failure::new(
                "the cloud did not confirm the size of the export",
            ));
        }
    }
    // Only update the matching version in place. Never let a late upload
    // resurrect a deleted record or move an older export to the front.
    let _held = app.exports.records.lock();
    let mut records = read_records(home);
    if let Some(record) = records
        .get_mut(id)
        .and_then(|own| own.iter_mut().find(|r| file.matches(r)))
    {
        if let Some(stamp) = file.modified_ns {
            record
                .rest
                .insert("archiveModifiedNs".into(), stamp.to_string().into());
        }
        record.cloud_key = Some(file.key);
        write_records(home, &records).map_err(Failure::new)?;
    }
    Ok(())
}

fn start_archive(app: Arc<App>, job: Job) {
    let Some(runtime) = tokio::runtime::Handle::try_current()
        .ok()
        .or_else(|| app.effects.runtime())
    else {
        app.jobs
            .put_off(&job.key, "waiting for the cloud upload worker");
        return;
    };
    runtime.spawn(async move {
        match send_archive(&app, &job).await {
            Ok(()) => app.jobs.end(&job.key),
            Err(error) => {
                app.jobs.wait(&job.key, &error, None);
            }
        }
    });
}

/// What starts exports (and batches of marked stretches) again after a restart or a wait (`Jobs::resume`). Holds the
/// app weakly: the table it's kept in is the app's.
pub fn resumers(app: &Arc<App>) -> Resumers {
    let weak = Arc::downgrade(app);
    let mut out: Resumers = HashMap::new();
    let archives = weak.clone();
    out.insert(
        "archive".to_owned(),
        Arc::new(move |job: Job| {
            let weak = archives.clone();
            Box::pin(async move {
                let app = weak
                    .upgrade()
                    .ok_or_else(|| Resume::Gone("Edit is stopping".to_owned()))?;
                start_archive(app, job);
                Ok(())
            })
        }),
    );
    out.insert(
        "export".to_owned(),
        Arc::new(move |job: Job| {
            let weak = weak.clone();
            Box::pin(async move {
                let Some(app) = weak.upgrade() else {
                    return Err(Resume::Gone("Edit is stopping".to_owned()));
                };
                if crate::ranges::is_batch(&job) {
                    return crate::ranges::carry_on(&app, job).await;
                }
                if graphics_wait(&job) {
                    let (options, output, extra) = request(&job).map_err(Resume::from)?;
                    let mark = match &extra.watermark {
                        Some(name) => Some(resolve_mark(&app, name).await.map_err(Resume::from)?),
                        None => None,
                    };
                    let Some(preparing) =
                        claim_preparation(&app, &job.project, Some(&job)).map_err(Resume::from)?
                    else {
                        return Ok(());
                    };
                    return prepare(preparing, options, output, extra, mark)
                        .await
                        .map(|_| ())
                        .map_err(Resume::from);
                }
                let mark = match job.args.get("watermark").and_then(Value::as_str) {
                    Some(mark) => Some(resolve_mark(&app, mark).await.map_err(Resume::from)?),
                    None => None,
                };
                tokio::task::spawn_blocking(move || resume(&app, &job, mark))
                    .await
                    .map_err(|error| Resume::from(format!("its restart crashed ({error})")))?
            })
        }),
    );
    out
}

/// Project `id`'s exports as `GET …/exports` lists them (routes.ts `exportsOf`).
pub fn exports_of(app: &App, id: &str) -> Vec<Value> {
    let now = app
        .store
        .get(id)
        .map(|live| app.exports.timeline_now(id, &live.project));
    app.exports
        .list(app.store.home(), id)
        .into_iter()
        .map(|(record, missing)| {
            let on_disk = !missing
                && crate::drives::answering(&record.path)
                && is_file(Path::new(&record.path));
            let place = if on_disk {
                "local"
            } else if record.cloud_key.is_some() {
                "cloud-only"
            } else {
                "gone"
            };
            let file_url = format!(
                "/api/projects/{}/exports/file?path={}",
                encode(id),
                encode(&record.path)
            );
            let stale = match (&record.timeline, &now) {
                (Some(timeline), Some(now)) => timeline != now,
                _ => true,
            };
            let revision = record.rev;
            let mut row = serde_json::to_value(&record).unwrap_or_else(|_| json!({}));
            if let Some(map) = row.as_object_mut() {
                map.insert("missing".to_owned(), Value::Bool(missing));
                map.insert("on_disk".to_owned(), Value::Bool(on_disk));
                map.insert("place".to_owned(), Value::String(place.to_owned()));
                map.insert("file_url".to_owned(), Value::String(file_url));
                map.insert("version".to_owned(), Value::Null);
                map.insert(
                    "upload".to_owned(),
                    Value::String("not uploaded".to_owned()),
                );
                map.insert(
                    "revision".to_owned(),
                    revision.map_or(Value::Null, Value::from),
                );
                map.insert("stale".to_owned(), Value::Bool(stale));
            }
            row
        })
        .collect()
}

/// `encodeURIComponent`.
pub fn encode(text: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graphics_request_survives_restart_until_the_timeline_is_taken() {
        let home = tempfile::tempdir().unwrap();
        let jobs = crate::jobs::Jobs::new(home.path());
        let args = json!({"graphics":true,"output":"edit.mp4","options":{"range":[10,99]},
            "extra":{"drive":false,"keepLocal":true,"watermark":"channel","language":"es","rev":7}});
        let key = jobs.begin(
            "export",
            "one",
            args.as_object().unwrap().clone(),
            "",
            Some("waiting for its graphics"),
        );
        drop(jobs);
        let jobs = crate::jobs::Jobs::new(home.path());
        let row = jobs.get(&key).unwrap();
        assert!(graphics_wait(&row));
        let (options, path, extra) = request(&row).unwrap();
        assert_eq!(options.range, Some([10, 99]));
        assert_eq!(path, PathBuf::from("edit.mp4"));
        assert_eq!(extra.drive, Some(false));
        assert!(extra.keep_local);
        assert_eq!(extra.rev, None);
        assert_eq!(extra.watermark.as_deref(), Some("channel"));
        assert_eq!(extra.language.as_deref(), Some("es"));
        jobs.begin("export", "one", Map::new(), "", None);
        assert!(!graphics_wait(&jobs.get(&key).unwrap()));
    }

    #[test]
    fn an_export_keeps_its_graphics_when_sync_removes_the_original() {
        let home = tempfile::tempdir().unwrap();
        let source = home.path().join("ck21-abc.mp4");
        std::fs::write(&source, b"original render").unwrap();
        let mut project: Project = serde_json::from_value(json!({
            "version":1,"id":"p","name":"P","settings":{"width":320,"height":180,"fps":30},
            "tracks":[{"id":"v1","kind":"video","name":"V1"}],
            "media":[{"id":"m1","name":"ck21","path":source,"kind":"video","width":320,"height":180,
                      "fps":30,"has_audio":false,"duration":1,"effect":"ck21","effect_key":"abc"}],
            "clips":[{"id":"c1","track":"v1","type":"video","media":"m1","start":0,"duration":30,"source_in":0}]
        })).unwrap();
        let keys = contents_of(&project);
        let pins = pin_graphics(home.path(), &mut project, &AtomicBool::new(false))
            .unwrap()
            .unwrap();
        let pinned = Path::new(&project.media[0].path);
        std::fs::remove_file(&source).unwrap();
        std::fs::write(&source, b"new render").unwrap();
        assert_eq!(std::fs::read(pinned).unwrap(), b"original render");
        assert_eq!(contents_of(&project), keys);
        drop(pins);
        assert!(!pinned.exists());
        assert_eq!(std::fs::read(&source).unwrap(), b"new render");
    }

    #[test]
    fn options_are_the_defaults_with_what_was_asked() {
        let options = options_of(Some(&json!({ "format": "png", "range": [0, 1] }))).unwrap();
        assert_eq!(format_name(&options), "png");
        assert_eq!(options.range, Some([0, 1]));
        assert!(options_of(Some(&json!({ "format": "nope" }))).is_err());
        assert_eq!(encode("a b/c"), "a%20b%2Fc");
        assert_eq!(
            options_key(&options, Some("mark")),
            format!("{}|watermark:mark", options_key(&options, None))
        );
    }

    #[test]
    fn exports_wait_on_what_passes_and_fail_on_the_rest() {
        assert!(waits_on(Some(Kind::Room)));
        assert!(waits_on(Some(Kind::Signin)));
        assert!(waits_on(Some(Kind::Encoder)));
        assert!(!waits_on(Some(Kind::Broken)));
        assert!(!waits_on(None));
    }

    #[test]
    fn the_list_keeps_thirty_whole_exports_and_two_hundred_parts() {
        let home = tempfile::tempdir().unwrap();
        let exports = Exports::default();
        let record = |at: usize, whole: bool| ExportRecord {
            path: format!("/x/{at}-{whole}.mp4"),
            name: format!("{at}.mp4"),
            finished_ms: at as u64,
            seconds: 1.0,
            bytes: None,
            frames: 1,
            whole,
            start: None,
            format: "h264".to_owned(),
            fresh_fps: None,
            subtitles: None,
            timeline: None,
            cloud_key: None,
            rev: None,
            language: None,
            rest: Map::new(),
        };
        for at in 0..35 {
            exports.remember(home.path(), "p", record(at, true));
        }
        exports.remember(home.path(), "p", record(99, false));
        let listed = exports.list(home.path(), "p");
        assert_eq!(listed.iter().filter(|(one, _)| one.whole).count(), 30);
        assert_eq!(listed.first().unwrap().0.name, "99.mp4");
        assert!(listed.iter().all(|(one, _)| one.finished_ms >= 5));
        assert!(exports.listed(home.path(), "/x/34-true.mp4"));
        exports.unlist(home.path(), "p", &["/x/34-true.mp4".to_owned()]);
        assert!(!exports.listed(home.path(), "/x/34-true.mp4"));
        assert_eq!(
            exports.delete(home.path(), "p", "/nope.mp4").unwrap_err(),
            "not one of this project's exports"
        );
        exports.delete(home.path(), "p", "/x/99-false.mp4").unwrap();
        assert!(!exports.listed(home.path(), "/x/99-false.mp4"));
    }

    #[test]
    fn a_logo_shows_over_the_whole_edit_without_a_script() {
        let project: Project = serde_json::from_value(json!({
            "version": 1, "id": "p", "name": "P", "settings": {"width": 320, "height": 180, "fps": 30},
            "tracks": [{"id": "v1", "kind": "video", "name": "V1"}],
            "media": [],
            "clips": []
        }))
        .unwrap();
        assert_eq!(story_spans(&project, 0, 300), vec![(0, 300)]);
        assert_eq!(story_spans(&project, 0, 10), Vec::<(i64, i64)>::new());
    }
}
