//! Smooth playback (apps/server/src/playback_render.ts): the edit rendered small in the background, so the viewer plays
//! a video instead of decoding every source live (the team, Oct 31: "currently super laggy… the biggest issue we've
//! faced").
//!
//! It's an export of the open project at its own size and the smallest quality, with its sound, through the export's
//! own chunks (edit-engine's chunks.rs) in a folder of its own (`<project>.playback`), so a real export's chunks are
//! never touched, and a re-render after an edit copies the chunks that didn't change and renders only the rest. One
//! render at a time, in a place among the exports (exports.rs `take_turn`): it waits only for an export rendering,
//! never for the ones in line behind it, and gives its place to an export someone asks for (it's asked again, and
//! carries on from its chunks after). It runs as background work (a low-priority thread, the engine's quiet decoders).
//! The viewer's playhead's chunk is made first (`Plan.focus`), and the viewer plays each chunk as it lands
//! (playback_stream.rs), a phone through HLS once the chunk holding its frame can be played (`hls`).
//! A Mac render that stops advancing on VideoToolbox retries once as a whole file with libx264.
//!
//! The file is `<cache>/playback/<project>.mp4`, what it shows kept beside it (`<project>.json`: its revision, its
//! picture's hash and its stamp), so a restart still knows; the status says which revision it shows, and the viewer
//! plays it only when that's the revision on screen. A save that changes nothing seen (a note, the chat) keeps the
//! render (`picture_hash` leaves the script out). The render it replaces stays playable for a viewer still on it
//! (`.previous.mp4`), unless the one kept from before is the one still watched. Three projects' renders are kept.
//!
//! Every save says its revision in a few bytes (a `playback` event with `project_rev`), so a phone hears an edit made
//! while it plays. An agent's turn over (and no follow-up started in 45 s), a short edit is rendered by itself.
//!
//! Cloud edits first check R2 for the exact picture. Stream a hit through the shared block cache and fill its
//! local copy after the preview rests. A miss waits for playback to stop before taking an export slot.

pub(crate) mod cut;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use edit_core::Project;
use edit_engine::export::{ExportOptions, Fill, Format, Quality, Shape};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::exports::TurnAsk;
use crate::files::{is_file, now_ms, write_atomic};
use crate::playback_stream::{self, Found};
use crate::App;

/// Renders kept on disk: the projects rendered last.
const KEEP: usize = 3;
/// An edit longer than this (seconds) is not rendered by itself after an agent's turn; the viewer's own ask still does.
pub const AUTO_RENDER_MAX_SECONDS: f64 = 600.0;
/// The share of a render's progress its preparation takes.
const PREPARING_SHARE: f64 = 0.1;
/// A render looked at this recently is still on someone's screen.
const WATCHED_MS: u64 = 3 * 60_000;
/// A render read this recently by a viewer is being watched by them.
pub const WATCHING_MS: u64 = 60_000;
/// How a render's file is laid out, bumped when that changes so one made before is made again.
const LAYOUT: u32 = 2;

/// Who reads a render: this computer's own pages and window, or a phone through the tunnel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Viewer {
    Here,
    Remote,
}

/// What a project's render shows (`<project>.json`).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Made {
    pub rev: u64,
    pub hash: String,
    pub stamp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heard: Option<bool>,
    /// Served as one whole file (a software retry after VideoToolbox stalled), never as a stream.
    #[serde(default)]
    pub whole: bool,
    /// The picture-specific R2 object, when made elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

struct Running {
    project: String,
    rev: u64,
    hash: String,
    progress: f64,
    cancel: Arc<AtomicBool>,
    started: u64,
    heard: Option<bool>,
    stream: bool,
    /// Waiting for its place among the exports.
    waiting: Option<&'static str>,
    preparing: bool,
    hls_start: Option<i64>,
    hls_looked: u64,
}

#[derive(Default)]
struct State {
    fetching: HashMap<String, cut::Fetch>,
    made: HashMap<String, Made>,
    failed: HashMap<String, (u64, String)>,
    running: Option<Running>,
    /// The newest ask per project while another render runs, in order.
    asked: VecDeque<(String, u64)>,
    askers: HashMap<String, Viewer>,
    focus: HashMap<String, i64>,
    watched: HashMap<String, HashMap<u64, u64>>,
    readers: HashMap<String, HashMap<Viewer, u64>>,
    said_at: HashMap<String, u64>,
    turns: HashMap<String, u64>,
}

/// Smooth playback's renders.
pub struct Playback {
    cuts: Mutex<HashMap<String, cut::Prepared>>,
    state: Mutex<State>,
    runtime: std::sync::OnceLock<tokio::runtime::Handle>,
    /// How long an agent's turn has been over before its edit is made smooth (tests shorten it).
    pub after_turn_ms: AtomicU64,
}

impl Default for Playback {
    fn default() -> Self {
        Self {
            state: Mutex::new(State::default()),
            cuts: Mutex::default(),
            runtime: Default::default(),
            after_turn_ms: AtomicU64::new(45_000),
        }
    }
}

/// The status of a project's render (playback_render.ts `Status`).
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Status {
    pub state: &'static str,
    pub rev: Option<u64>,
    pub progress: f64,
    pub url: Option<String>,
    pub error: Option<String>,
    pub stream: bool,
    pub note: Option<&'static str>,
    pub hls: Option<String>,
    pub hls_start_frame: Option<i64>,
    pub project_rev: Option<u64>,
}

/// What's seen and heard: the project but its script, and the file's layout.
pub fn picture_hash(project: &Project) -> String {
    let mut value = serde_json::to_value(project).unwrap_or(Value::Null);
    if let Some(map) = value.as_object_mut() {
        map.insert("script".to_owned(), Value::Null);
    }
    hash_json(&value.to_string())
}

fn hash_json(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("layout {LAYOUT}\n").as_bytes());
    hasher.update(text.as_bytes());
    hasher
        .finalize()
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

// Nightly-137 hashed JSON.stringify of the project in saved field order. Going through Value
// sorts the fields and keeps ".0" on whole floats. Keep that Rust hash for existing local records.
struct NightlyJson;

impl serde_json::ser::Formatter for NightlyJson {
    fn write_f32<W: ?Sized + std::io::Write>(
        &mut self,
        out: &mut W,
        value: f32,
    ) -> std::io::Result<()> {
        self.write_f64(out, value.to_string().parse().unwrap_or(f64::from(value)))
    }

    fn write_f64<W: ?Sized + std::io::Write>(
        &mut self,
        out: &mut W,
        value: f64,
    ) -> std::io::Result<()> {
        if value == 0.0 || (1e-6..1e21).contains(&value.abs()) {
            write!(out, "{value}")
        } else if value.abs() >= 1e21 {
            write!(out, "{}", format!("{value:e}").replace('e', "e+"))
        } else {
            write!(out, "{value:e}")
        }
    }
}

fn nightly_hash(project: &Project) -> Option<String> {
    let mut picture = project.clone();
    picture.script = None;
    let mut bytes = Vec::new();
    picture
        .serialize(&mut serde_json::Serializer::with_formatter(
            &mut bytes,
            NightlyJson,
        ))
        .ok()?;
    let mut text = String::from_utf8(bytes).ok()?;
    // Object spread replaces an existing script in place, or appends it when absent.
    let at = if project.script.is_some() {
        let before = format!(r#","next_id":{}"#, project.next_id);
        text.find(&before)? + before.len()
    } else {
        text.len().checked_sub(1)?
    };
    text.insert_str(at, r#","script":null"#);
    Some(hash_json(&text))
}

fn same_picture(done: &Made, project: &Project, hash: &str) -> bool {
    done.hash == hash || (done.key.is_some() && nightly_hash(project).as_ref() == Some(&done.hash))
}

fn safe(id: &str) -> String {
    id.chars()
        .map(|char| {
            if char.is_ascii_alphanumeric() || char == '_' || char == '-' {
                char
            } else {
                '_'
            }
        })
        .collect()
}

fn cloud_key(id: &str, hash: &str) -> String {
    format!("edit/exports/playback/{}/{hash}.mp4", safe(id))
}

// A cache record must never turn into an arbitrary cloud read or local path.
fn matches_picture(id: &str, made: &Made) -> bool {
    made.key.as_ref().is_none_or(|key| {
        made.hash.len() == 16
            && made.hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            && *key == cloud_key(id, &made.hash)
    })
}

/// A project's render file.
pub fn file(app: &App, id: &str) -> PathBuf {
    app.store
        .cache_dir()
        .join("playback")
        .join(format!("{}.mp4", safe(id)))
}

fn record_file(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    PathBuf::from(format!(
        "{}.json",
        text.strip_suffix(".mp4").unwrap_or(&text)
    ))
}

fn previous_file(app: &App, id: &str) -> PathBuf {
    playback_stream::previous_of(&file(app, id))
}

fn read_made(path: &Path) -> Option<Made> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn previous_record(app: &App, id: &str) -> Option<Made> {
    read_made(&record_file(&previous_file(app, id)))
}

/// What a project's file shows, kept beside it so a restart still knows.
fn record(app: &App, state: &mut State, id: &str) -> Option<Made> {
    if let Some(known) = state.made.get(id) {
        return Some(known.clone());
    }
    let found = read_made(&record_file(&file(app, id))).filter(|made| matches_picture(id, made))?;
    state.made.insert(id.to_owned(), found.clone());
    Some(found)
}

/// Whether the render `done` is there to play.
fn present(app: &App, id: &str, done: Option<&Made>) -> bool {
    done.is_some_and(|done| match &done.key {
        Some(key) => {
            (cut::script_id(id).is_none() && crate::cloud_media::cloud_project(app, id))
                || is_file(&crate::cloud_media::local_path(&app.store.cache_dir(), key))
        }
        None => is_file(&file(app, id)),
    })
}

/// The finished render's file here and its stamp (storyboard.rs).
pub fn ready_file(app: &App, id: &str) -> Option<(PathBuf, String)> {
    let done = record(app, &mut app.playback.state.lock(), id)?;
    let path = done.key.map_or_else(
        || file(app, id),
        |key| crate::cloud_media::local_path(&app.store.cache_dir(), &key),
    );
    is_file(&path).then_some((path, done.stamp))
}

/// Whether the render a new one replaces takes the kept one's place: not while a viewer is still on the kept one and
/// none has moved to the replaced one.
pub fn replaces_kept(
    replaced: u64,
    kept: Option<u64>,
    seen: Option<&HashMap<u64, u64>>,
    now: u64,
) -> bool {
    let kept_at = kept.and_then(|kept| seen.and_then(|seen| seen.get(&kept).copied()));
    let Some(kept_at) = kept_at.filter(|at| now.saturating_sub(*at) <= WATCHED_MS) else {
        return true;
    };
    seen.and_then(|seen| seen.get(&replaced).copied())
        .is_some_and(|at| at >= kept_at)
}

/// Whether a viewer other than `viewer` read `current`'s render within `WATCHING_MS`.
fn watching_other(state: &State, current: &str, viewer: Option<Viewer>, now: u64) -> bool {
    let Some(viewer) = viewer else {
        return false;
    };
    state.readers.get(current).is_some_and(|readers| {
        readers
            .iter()
            .any(|(who, at)| *who != viewer && now.saturating_sub(*at) < WATCHING_MS)
    })
}

fn status_in(app: &App, state: &mut State, id: &str) -> Status {
    if let Some(fetch) = state.fetching.get(id) {
        return fetch.status();
    }
    let live = cut::live(app, id);
    let done = record(app, state, id);
    let mut ready = done.filter(|done| present(app, id, Some(done)));
    // Replacing a script's proxy can invalidate a render without moving
    // the script's revision. Do not announce that stale file as ready.
    if cut::script_id(id).is_some()
        && ready
            .as_ref()
            .zip(live.as_ref())
            .is_some_and(|(made, live)| {
                made.rev == live.rev && made.hash != picture_hash(&live.project)
            })
    {
        ready = None;
    }
    // A save that changed nothing seen keeps the render.
    if let (Some(live), Some(made)) = (&live, ready.as_mut()) {
        if made.rev != live.rev && same_picture(made, &live.project, &picture_hash(&live.project)) {
            made.rev = live.rev;
            state.made.insert(id.to_owned(), made.clone());
        }
    }
    let url = ready.as_ref().map(|ready| {
        format!(
            "{}/playback/file?v={}",
            playback_stream::url_base(id),
            ready.stamp
        )
    });
    let url_for = |rev: u64| {
        if ready.as_ref().map(|ready| ready.rev) == Some(rev) {
            url.clone()
        } else {
            None
        }
    };
    let project_rev = live.as_ref().map(|live| live.rev);
    let base = Status {
        state: "none",
        rev: None,
        progress: 0.0,
        url: None,
        error: None,
        stream: false,
        note: None,
        hls: None,
        hls_start_frame: None,
        project_rev,
    };
    if let Some(running) = state
        .running
        .as_ref()
        .filter(|running| running.project == id)
    {
        if let Some(reason) = running.waiting {
            return Status {
                state: "waiting",
                rev: Some(running.rev),
                url: url_for(running.rev),
                note: Some(reason),
                ..base
            };
        }
        let hls = running.hls_start.map(|start| {
            format!(
                "{}/playback/live.m3u8?rev={}&from={start}",
                playback_stream::url_base(id),
                running.rev
            )
        });
        return Status {
            state: "rendering",
            rev: Some(running.rev),
            progress: running.progress,
            url: url_for(running.rev),
            stream: running.stream,
            note: running.preparing.then_some("preparing"),
            hls,
            hls_start_frame: running.hls_start,
            ..base
        };
    }
    if let Some((_, rev)) = state.asked.iter().find(|(one, _)| one == id) {
        return Status {
            state: "waiting",
            rev: Some(*rev),
            url: url_for(*rev),
            ..base
        };
    }
    if let Some(ready) = ready {
        return Status {
            state: "ready",
            rev: Some(ready.rev),
            progress: 1.0,
            url,
            stream: ready.key.is_none() && !ready.whole,
            ..base
        };
    }
    if let Some((rev, error)) = state.failed.get(id) {
        return Status {
            state: "failed",
            rev: Some(*rev),
            error: Some(error.clone()),
            ..base
        };
    }
    base
}

/// The status of project `id`'s render.
pub fn status(app: &App, id: &str) -> Status {
    status_in(app, &mut app.playback.state.lock(), id)
}

/// Says a project's render's status to the page (a `playback` event).
fn publish(app: &App, id: &str) {
    let status = status(app, id);
    app.playback
        .state
        .lock()
        .said_at
        .insert(id.to_owned(), now_ms());
    let (kind, id) = cut::script_id(id).map_or(("playback", id), |id| ("script-playback", id));
    app.store
        .events
        .emit_value(&json!({ "type": kind, "id": id, "status": status }));
}

/// Progress at most twice a second.
fn publish_soon(app: &App, id: &str) {
    let last = app
        .playback
        .state
        .lock()
        .said_at
        .get(id)
        .copied()
        .unwrap_or(0);
    if now_ms().saturating_sub(last) >= 500 {
        publish(app, id);
    }
}

/// Renders project `id` as it is now, unless the file already shows it. A render of an older revision stops (its
/// chunks are kept for this one); one of another project stops too, unless someone else is watching it.
pub fn request(
    app: &Arc<App>,
    id: &str,
    frame: Option<f64>,
    viewer: Option<Viewer>,
) -> Option<Status> {
    let live = cut::live(app, id)?;
    let hash = picture_hash(&live.project);
    let start_next;
    {
        let mut state = app.playback.state.lock();
        let done = record(app, &mut state, id);
        if let Some(mut done) = done
            .filter(|done| present(app, id, Some(done)) && same_picture(done, &live.project, &hash))
        {
            done.rev = live.rev;
            state.made.insert(id.to_owned(), done);
            return Some(status_in(app, &mut state, id));
        }
        if state
            .running
            .as_ref()
            .is_some_and(|running| running.project == id && running.hash == hash)
        {
            return Some(status_in(app, &mut state, id));
        }
        let now = now_ms();
        let behind = state.running.as_ref().is_some_and(|running| {
            running.project != id && watching_other(&state, &running.project, viewer, now)
        });
        let line: Vec<(String, u64)> = state
            .asked
            .iter()
            .filter(|(one, _)| one != id)
            .cloned()
            .collect();
        let others: Vec<(String, u64)> = line
            .iter()
            .filter(|(one, _)| {
                viewer.is_some()
                    && state
                        .askers
                        .get(one)
                        .is_some_and(|asker| Some(*asker) != viewer)
            })
            .cloned()
            .collect();
        state.asked.clear();
        if !behind {
            state.asked.extend(others);
        }
        state.asked.push_back((id.to_owned(), live.rev));
        if behind {
            state.asked.extend(line);
        }
        let asked: Vec<String> = state.asked.iter().map(|(one, _)| one.clone()).collect();
        state.askers.retain(|one, _| asked.contains(one));
        match viewer {
            Some(viewer) => {
                state.askers.insert(id.to_owned(), viewer);
            }
            None => {
                state.askers.remove(id);
            }
        }
        if let Some(frame) = frame.filter(|frame| frame.is_finite() && *frame >= 0.0) {
            state.focus.insert(id.to_owned(), frame.floor() as i64);
        }
        match &state.running {
            None => start_next = true,
            Some(running) => {
                start_next = false;
                if behind {
                    crate::diag::info(
                        "playback",
                        &format!(
                            "{id}: smooth playback waits behind {}'s, which someone else is watching",
                            running.project
                        ),
                    );
                } else {
                    running.cancel.store(true, Ordering::Release);
                }
            }
        }
    }
    if start_next {
        next(app);
    }
    publish(app, id);
    Some(status(app, id))
}

/// Asked in the background (an agent's turn over): queued behind what's asked, never stopping a render.
pub fn request_quietly(app: &Arc<App>, id: &str) {
    // Only the automatic post-turn request is suppressed. A browser or phone can still request a render.
    if app.media.is_native(id) {
        return;
    }
    let Some(live) = cut::live(app, id) else {
        return;
    };
    let seconds = live.project.duration() as f64 / live.project.fps().max(1.0);
    if seconds > AUTO_RENDER_MAX_SECONDS {
        crate::diag::info(
            "playback",
            &format!(
                "{}: not auto-rendering {} minutes of smooth playback after a turn; it renders when watched",
                live.project.name,
                (seconds / 60.0).round()
            ),
        );
        return;
    }
    let hash = picture_hash(&live.project);
    let idle = {
        let mut state = app.playback.state.lock();
        let done = record(app, &mut state, id);
        if done.is_some_and(|done| {
            present(app, id, Some(&done)) && same_picture(&done, &live.project, &hash)
        }) {
            return;
        }
        if state
            .running
            .as_ref()
            .is_some_and(|running| running.project == id && running.hash == hash)
        {
            return;
        }
        if !state.asked.iter().any(|(one, _)| one == id) {
            state.asked.push_back((id.to_owned(), live.rev));
        }
        state.running.is_none()
    };
    if idle {
        next(app);
    }
}

/// Starts the first render asked for, when none runs.
fn next(app: &Arc<App>) {
    let (id, rev, project) = {
        let mut state = app.playback.state.lock();
        if state.running.is_some() {
            return;
        }
        let picked = loop {
            let Some((id, rev)) = state.asked.pop_front() else {
                return;
            };
            state.askers.remove(&id);
            match cut::live(app, &id) {
                Some(live) => break (id, rev.max(live.rev), (*live.project).clone()),
                None => continue,
            }
        };
        let (id, rev, project) = picked;
        state.running = Some(Running {
            project: id.clone(),
            rev,
            hash: picture_hash(&project),
            progress: 0.0,
            cancel: Arc::new(AtomicBool::new(false)),
            started: now_ms(),
            heard: None,
            stream: true,
            waiting: (cut::script_id(&id).is_none() && crate::cloud_media::cloud_project(app, &id))
                .then_some("preview"),
            preparing: false,
            hls_start: None,
            hls_looked: 0,
        });
        state.failed.remove(&id);
        (id, rev, project)
    };
    publish(app, &id);
    let thread_app = Arc::clone(app);
    let spawned = std::thread::Builder::new()
        .name(format!("smooth playback {id}"))
        .spawn({
            let id = id.clone();
            move || run(&thread_app, &id, rev, project)
        });
    if let Err(error) = spawned {
        crate::diag::error(
            "playback",
            &format!("{id}: smooth playback couldn't start: {error}"),
        );
        app.playback.state.lock().running = None;
    }
}

fn cancel_of(app: &App, id: &str) -> Option<Arc<AtomicBool>> {
    app.playback
        .state
        .lock()
        .running
        .as_ref()
        .filter(|running| running.project == id)
        .map(|running| Arc::clone(&running.cancel))
}

/// A render, from its place among the exports to its record.
fn run(app: &Arc<App>, id: &str, rev: u64, project: Project) {
    let started = Instant::now();
    let Some(cancel) = cancel_of(app, id) else {
        return;
    };
    let hash = picture_hash(&project);
    let mut found = None;
    let mut whole = false;
    let outcome =
        (|| -> Result<bool, String> {
            std::fs::create_dir_all(app.store.cache_dir().join("playback"))
                .map_err(|error| error.to_string())?;
            if let Some(runtime) = app.playback.runtime.get().filter(|_| {
                cut::script_id(id).is_none() && crate::cloud_media::cloud_project(app, id)
            }) {
                let nightly = nightly_hash(&project).filter(|other| *other != hash);
                found = runtime.block_on(async {
                    let lookup = |candidate: String| async move {
                        let key = cloud_key(id, &candidate);
                        let head = app.cloud.head(&key).await.ok()??;
                        (head.size > 0).then_some((candidate, key))
                    };
                    let check = async {
                        let old = async { lookup(nightly?).await };
                        let (current, previous) = tokio::join!(lookup(hash.clone()), old);
                        current.or(previous)
                    };
                    tokio::time::timeout(Duration::from_secs(5), check)
                        .await
                        .ok()
                        .flatten()
                });
            }
            let place = if found.is_none() {
                if app.blocks.viewer_busy() || !app.blocks.idle() {
                    update(app, &cancel, |running| running.waiting = Some("preview"));
                    publish(app, id);
                    while app.blocks.viewer_busy() || !app.blocks.idle() {
                        if cancel.load(Ordering::Acquire) {
                            return Ok(false);
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
                set_waiting(app, &cancel, false);
                let Some(place) = turn(app, id, rev, &cancel) else {
                    return Ok(false);
                };
                Some(place)
            } else {
                None
            };
            if cancel.load(Ordering::Acquire) {
                return Ok(false);
            }
            // The render this one replaces stays playable for a viewer still on it.
            let before = record(app, &mut app.playback.state.lock(), id);
            let kept = if is_file(&previous_file(app, id)) {
                previous_record(app, id).map(|made| made.rev)
            } else {
                None
            };
            if let Some(before) = before {
                let watched = app.playback.state.lock().watched.get(id).cloned();
                if before.key.is_none()
                    && before.rev != rev
                    && replaces_kept(before.rev, kept, watched.as_ref(), now_ms())
                    && playback_stream::keep_previous(
                        &app.store.cache_dir(),
                        id,
                        &file(app, id),
                        &previous_file(app, id),
                        before.whole,
                    )
                {
                    let _ = write_atomic(
                        &record_file(&previous_file(app, id)),
                        &serde_json::to_vec(&before).unwrap_or_default(),
                    );
                }
            }
            if found.is_some() {
                return Ok(!cancel.load(Ordering::Acquire));
            }
            let rendered = render(app, &project, &cancel);
            drop(place);
            whole = rendered?;
            Ok(!cancel.load(Ordering::Acquire))
        })();
    match outcome {
        Ok(true) => {
            let heard = app
                .playback
                .state
                .lock()
                .running
                .as_ref()
                .and_then(|running| running.heard);
            let (hash, key) = found.map_or((hash, None), |(hash, key)| (hash, Some(key)));
            let made = Made {
                rev,
                hash: hash.clone(),
                stamp: format!("{hash}-{}", base36(now_ms())),
                heard,
                whole,
                key: key.clone(),
            };
            let mut state = app.playback.state.lock();
            let _ = write_atomic(
                &record_file(&file(app, id)),
                &serde_json::to_vec(&made).unwrap_or_default(),
            );
            state.made.insert(id.to_owned(), made);
            drop(state);
            let how = if let Some(key) = key {
                let _ = std::fs::remove_file(file(app, id));
                if let Some(runtime) = app.playback.runtime.get() {
                    let app = Arc::clone(app);
                    let id = id.to_owned();
                    let cancel = Arc::clone(&cancel);
                    runtime.spawn(async move {
                        if app.blocks.wait_for_viewer_rest(&cancel, None).await
                            && app
                                .playback
                                .state
                                .lock()
                                .made
                                .get(&id)
                                .and_then(|made| made.key.as_ref())
                                == Some(&key)
                        {
                            crate::cloud_media::queue_sound(&app, key);
                        }
                    });
                }
                "found in the cloud"
            } else {
                keep_recent(app);
                "rendered here"
            };
            crate::diag::info(
                "playback",
                &format!(
                    "{}: smooth playback of {} frames {how} in {}",
                    project.name,
                    project.duration(),
                    crate::diag::human(started.elapsed().as_secs_f64() * 1000.0)
                ),
            );
        }
        Ok(false) => {}
        Err(error) => {
            if !cancel.load(Ordering::Acquire) {
                crate::diag::warn(
                    "playback",
                    &format!("{}: smooth playback couldn't render: {error}", project.name),
                );
                app.playback
                    .state
                    .lock()
                    .failed
                    .insert(id.to_owned(), (rev, error));
            }
        }
    }
    {
        let mut state = app.playback.state.lock();
        if state
            .running
            .as_ref()
            .is_some_and(|running| Arc::ptr_eq(&running.cancel, &cancel))
        {
            state.running = None;
        }
    }
    publish(app, id);
    next(app);
}

fn base36(mut value: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    loop {
        out.push(DIGITS.get((value % 36) as usize).copied().unwrap_or(b'0'));
        value /= 36;
        if value == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// The render's place among the exports, once it has one; `None` when it was cancelled first. Meanwhile it waits.
fn turn(
    app: &Arc<App>,
    id: &str,
    rev: u64,
    cancel: &Arc<AtomicBool>,
) -> Option<(crate::exports::Place, Option<crate::encoder::Lease>)> {
    // An export someone asks for while this renders takes the place: this render stops and is asked again.
    let give_way: crate::exports::GiveWay = {
        let weak = Arc::downgrade(app);
        let id = id.to_owned();
        let cancel = Arc::clone(cancel);
        Arc::new(move || {
            let Some(app) = weak.upgrade() else {
                return;
            };
            if cancel.load(Ordering::Acquire) {
                return;
            }
            crate::diag::info(
                "playback",
                &format!("{id}: smooth playback gives its place to an export; it carries on after"),
            );
            {
                let mut state = app.playback.state.lock();
                if !state.asked.iter().any(|(one, _)| *one == id) {
                    state.asked.push_back((id.clone(), rev));
                }
            }
            cancel.store(true, Ordering::Release);
        })
    };
    if crate::encoder::reviewing() {
        set_waiting(app, cancel, true);
        publish(app, id);
        while crate::encoder::reviewing() {
            if cancel.load(Ordering::Acquire) {
                return None;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        set_waiting(app, cancel, false);
    }
    let place = match app.exports.take_turn(app, Some(Arc::clone(&give_way))) {
        TurnAsk::Now(place) => Some(place),
        TurnAsk::Later(turn, receiver) => {
            set_waiting(app, cancel, true);
            crate::diag::info(
                "playback",
                &format!("{id}: smooth playback waits for the export rendering"),
            );
            publish(app, id);
            let got = loop {
                if cancel.load(Ordering::Acquire) {
                    app.exports.cancel_turn(turn);
                    // Given just as it was cancelled: handed straight back (dropped).
                    drop(receiver.try_recv());
                    break None;
                }
                match receiver.recv_timeout(Duration::from_millis(200)) {
                    Ok(place) => break Some(place),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break None,
                }
            };
            set_waiting(app, cancel, false);
            if got.is_some() {
                publish(app, id);
            }
            got.filter(|_| !cancel.load(Ordering::Acquire))
        }
    }?;
    Some((place, crate::encoder::playback(give_way)))
}

fn set_waiting(app: &App, cancel: &Arc<AtomicBool>, waiting: bool) {
    if let Some(running) = app
        .playback
        .state
        .lock()
        .running
        .as_mut()
        .filter(|running| Arc::ptr_eq(&running.cancel, cancel))
    {
        running.waiting = waiting.then_some("export");
    }
}

/// The render's export: the project's own size, smallest quality, with sound.
fn playback_options() -> ExportOptions {
    ExportOptions {
        format: Format::H264,
        range: None,
        shape: Shape::Original,
        fill: Fill::Black,
        size: None,
        fps: None,
        quality: Quality::Small,
        target_mb: None,
        hardware: true,
        wait_for_smoothing: false,
        audio: true,
        loudness: None,
        chapters: Vec::new(),
        ..ExportOptions::default()
    }
}

enum Heard {
    Progress(f32),
    Done(Result<(), String>),
}

fn update(app: &App, cancel: &Arc<AtomicBool>, change: impl FnOnce(&mut Running)) {
    if let Some(running) = app
        .playback
        .state
        .lock()
        .running
        .as_mut()
        .filter(|running| Arc::ptr_eq(&running.cancel, cancel))
    {
        change(running);
    }
}

/// The render itself: planned, then the engine watched to its end (stopped when it stands still, never waited on
/// for ever once stopped: it holds an export's place). Returns true when playback serves the whole file.
fn render(app: &Arc<App>, project: &Project, cancel: &Arc<AtomicBool>) -> Result<bool, String> {
    if cancel.load(Ordering::Acquire) {
        return Ok(false);
    }
    crate::cloud_media::restore_stills_blocking(app, project);
    let output = file(app, &project.id);
    let options = playback_options();
    let mut own = crate::export_footage::playable(app.store.home(), project);
    own.id = format!("{}.playback", project.id);
    let mut plan = edit_engine::render::export_plan(&own, &options)?;
    if plan.end <= plan.start {
        return Err("nothing on the timeline to play".to_owned());
    }
    let focus = app.playback.state.lock().focus.remove(&project.id);
    if focus.is_some() {
        plan.focus = focus;
    }
    let heard = plan.audio;
    update(app, cancel, |running| {
        running.heard = Some(heard);
        running.progress = PREPARING_SHARE;
    });
    publish(app, &project.id);
    if cancel.load(Ordering::Acquire) {
        return Ok(false);
    }
    let sounds = crate::exports::sound::prepare(app, &own, &plan, true, cancel, |_, _| {
        publish(app, &project.id);
    });
    if cancel.load(Ordering::Acquire) {
        return Ok(false);
    }
    let sounds = Arc::new(sounds);
    let stall = Duration::from_millis(app.exports.tune.stall_ms.load(Ordering::Relaxed));
    let abandon = Duration::from_millis(app.exports.tune.abandon_ms.load(Ordering::Relaxed));
    let cache = app.store.cache_dir();
    let from = focus.unwrap_or(0);
    let mut options = options;
    let mut whole = false;
    loop {
        let hardware = cfg!(target_os = "macos") && options.hardware;
        let (sender, heard_from) = mpsc::channel::<Heard>();
        let worker_stop = Arc::new(AtomicBool::new(false));
        std::thread::Builder::new()
            .name(format!("smooth playback engine {}", project.id))
            .spawn({
                let worker_stop = Arc::clone(&worker_stop);
                let sounds = Arc::clone(&sounds);
                let (own, options, plan, output, cache) = (
                    own.clone(),
                    options.clone(),
                    plan.clone(),
                    output.clone(),
                    cache.clone(),
                );
                move || {
                    edit_engine::util::background_thread();
                    let contents = crate::exports::contents_of(&own);
                    let result = edit_engine::util::catch("smooth playback's render", || {
                        edit_engine::media::as_background(|| {
                            edit_engine::render::export_file_of(
                                &own,
                                &options,
                                &plan,
                                &output,
                                &cache,
                                &sounds.paths,
                                &contents,
                                &worker_stop,
                                |progress| {
                                    let _ = sender.send(Heard::Progress(progress));
                                },
                            )
                        })
                    })
                    .and_then(|result| result);
                    let _ = sender.send(Heard::Done(result));
                }
            })
            .map_err(|error| format!("couldn't start its render: {error}"))?;

        // A software retry uses its own partial file. A whole render also avoids
        // the chunk lock the old thread can hold while unwinding inside AVFoundation.
        let limit = if hardware {
            stall.min(Duration::from_secs(60))
        } else {
            stall
        };
        let retry = watch_render(
            heard_from,
            cancel,
            &worker_stop,
            (limit, abandon),
            hardware,
            |progress| {
                if let Some(progress) = progress {
                    let progress = PREPARING_SHARE + (1.0 - PREPARING_SHARE) * f64::from(progress);
                    update(app, cancel, |running| running.progress = progress);
                    publish_soon(app, &project.id);
                }
                if !whole {
                    find_playable(app, &project.id, cancel, from);
                }
            },
        )?;
        if !retry || cancel.load(Ordering::Acquire) {
            return Ok(whole);
        }
        crate::diag::warn(
            "playback",
            &format!(
                "{}: smooth playback stopped advancing for {}s with VideoToolbox; using libx264",
                project.name,
                limit.as_secs()
            ),
        );
        options.hardware = false;
        whole = true;
        update(app, cancel, |running| {
            running.stream = false;
            running.hls_start = None;
            running.progress = PREPARING_SHARE;
        });
        publish(app, &project.id);
    }
}

/// Waits for progress, completion, a request to stop, or the watchdog. A true
/// result asks for software once the stalled hardware attempt has been cancelled.
fn watch_render(
    heard: mpsc::Receiver<Heard>,
    stop: &AtomicBool,
    worker_stop: &AtomicBool,
    (stall, abandon): (Duration, Duration),
    retry_in_software: bool,
    mut observe: impl FnMut(Option<f32>),
) -> Result<bool, String> {
    let mut moved = Instant::now();
    let mut stopped_at = None;
    let mut stalled = false;
    let mut last = None;
    loop {
        if let Some(since) = stopped_at {
            if Instant::now().duration_since(since) >= abandon {
                break;
            }
        } else if stop.load(Ordering::Acquire) || moved.elapsed() >= stall {
            stalled = !stop.load(Ordering::Acquire);
            worker_stop.store(true, Ordering::Release);
            if stalled && retry_in_software {
                return Ok(true);
            }
            stopped_at = Some(Instant::now());
        }
        match heard.recv_timeout(Duration::from_millis(250)) {
            Ok(Heard::Progress(progress)) if stopped_at.is_none() => {
                if last != Some(progress) {
                    last = Some(progress);
                    moved = Instant::now();
                }
                observe(Some(progress));
            }
            Ok(Heard::Progress(_)) => {}
            Ok(Heard::Done(result)) if !stalled => {
                return if stop.load(Ordering::Acquire) {
                    Ok(false)
                } else {
                    result.map(|()| false)
                };
            }
            Ok(Heard::Done(_)) => break,
            Err(mpsc::RecvTimeoutError::Timeout) if stopped_at.is_none() => observe(None),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("its render ended without a word".to_owned());
            }
        }
    }
    if stop.load(Ordering::Acquire) {
        Ok(false)
    } else {
        Err("its render stopped moving; it's made again when watched".to_owned())
    }
}

/// Whether the chunk holding frame `from` can be played yet (its HLS playlist's first): looked at once a second at
/// most, until it can.
fn find_playable(app: &App, id: &str, cancel: &Arc<AtomicBool>, from: i64) {
    let (heard, since) = {
        let mut state = app.playback.state.lock();
        let Some(running) = state
            .running
            .as_mut()
            .filter(|running| Arc::ptr_eq(&running.cancel, cancel))
        else {
            return;
        };
        if running.hls_start.is_some() || now_ms().saturating_sub(running.hls_looked) < 1000 {
            return;
        }
        running.hls_looked = now_ms();
        (running.heard.unwrap_or(true), running.started)
    };
    let found = Found {
        output: file(app, id),
        heard,
        fps: cut::live(app, id).map_or(30.0, |live| live.project.fps()),
        since: Some(since),
        previous: false,
    };
    let first = playback_stream::playable(&app.store.cache_dir(), id, &found, from)
        .and_then(|(chunks, _)| chunks.first().map(|chunk| chunk.start));
    if let Some(start) = first {
        update(app, cancel, |running| running.hls_start = Some(start));
        publish(app, id);
    }
}

/// Only the `KEEP` renders made last stay; the others' files go (their next render starts over).
fn keep_recent(app: &App) {
    let dir = app.store.cache_dir().join("playback");
    let Ok(names) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut dated: Vec<(std::time::SystemTime, String)> = names
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let renders = name.ends_with(".mp4")
                && !name.contains(".partial")
                && !name.ends_with(".previous.mp4");
            renders.then(|| {
                let at = entry
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                (at, name)
            })
        })
        .collect();
    dated.sort_by_key(|one| std::cmp::Reverse(one.0));
    for (_, name) in dated.into_iter().skip(KEEP) {
        let stem = name.strip_suffix(".mp4").unwrap_or(&name).to_owned();
        for gone in [
            name.clone(),
            format!("{stem}.json"),
            format!("{stem}.previous.mp4"),
            format!("{stem}.previous.json"),
            format!("{stem}.previous.manifest.json"),
            format!("{stem}.cuts.json"),
        ] {
            let _ = std::fs::remove_file(dir.join(gone));
        }
        app.playback
            .state
            .lock()
            .made
            .retain(|id, _| safe(id) != stem);
    }
}

/// What the stream serves for revision `rev` of `id`: the render under way, or the one made, when it's that
/// revision's; noted as watched (by `viewer`).
pub fn lookup(app: &App, id: &str, rev: u64, viewer: Option<Viewer>) -> Option<Found> {
    let found = served(app, id, rev)?;
    let now = now_ms();
    let mut state = app.playback.state.lock();
    if let Some(viewer) = viewer {
        state
            .readers
            .entry(id.to_owned())
            .or_default()
            .insert(viewer, now);
    }
    let seen = state.watched.entry(id.to_owned()).or_default();
    seen.retain(|_, at| now.saturating_sub(*at) <= WATCHED_MS);
    seen.insert(rev, now);
    Some(found)
}

fn served(app: &App, id: &str, rev: u64) -> Option<Found> {
    let live = cut::live(app, id);
    let fps = live.as_ref().map_or(30.0, |live| live.project.fps());
    let mut state = app.playback.state.lock();
    if let Some(running) = state.running.as_ref().filter(|running| {
        running.project == id && running.stream && running.waiting.is_none() && running.rev == rev
    }) {
        return Some(Found {
            output: file(app, id),
            heard: running.heard.unwrap_or(true),
            fps,
            since: Some(running.started),
            previous: false,
        });
    }
    let done = record(app, &mut state, id);
    drop(state);
    if let Some(done) = done.filter(|done| present(app, id, Some(done)) && done.key.is_none()) {
        let current = done.rev == rev
            || live
                .as_ref()
                .is_some_and(|live| live.rev == rev && done.hash == picture_hash(&live.project));
        if current {
            return (!done.whole).then(|| Found {
                output: file(app, id),
                heard: done.heard.unwrap_or(true),
                fps,
                since: None,
                previous: false,
            });
        }
    }
    let previous = previous_record(app, id)?;
    (previous.rev == rev && !previous.whole && is_file(&previous_file(app, id))).then(|| Found {
        output: previous_file(app, id),
        heard: previous.heard.unwrap_or(true),
        fps,
        since: None,
        previous: true,
    })
}

/// How the finished render of `id` is served for `?v=` (`asked`): the file, the one kept before, 410 when a newer
/// one replaced it, 404 when there's none.
pub enum Serve {
    File(PathBuf),
    Cloud(String),
    Gone,
    None,
}

pub fn serve_playback(app: &App, id: &str, asked: Option<&str>) -> Serve {
    let done = record(app, &mut app.playback.state.lock(), id);
    let here = present(app, id, done.as_ref());
    if let Some(asked) = asked {
        if Some(asked) != done.as_ref().map(|done| done.stamp.as_str()) {
            let previous = previous_file(app, id);
            if previous_record(app, id).is_some_and(|made| made.stamp == asked)
                && is_file(&previous)
            {
                return Serve::File(previous);
            }
            if here {
                return Serve::Gone;
            }
        }
    }
    match done {
        Some(done) if here => done
            .key
            .map_or_else(|| Serve::File(file(app, id)), Serve::Cloud),
        _ => Serve::None,
    }
}

/// A cloud render can be removed by another machine. Let the next ask render locally on a miss.
pub fn forget_missing(app: &App, id: &str, key: &str) {
    let mut state = app.playback.state.lock();
    if state.made.get(id).and_then(|made| made.key.as_deref()) == Some(key) {
        state.made.remove(id);
        let _ = std::fs::remove_file(record_file(&file(app, id)));
    }
}

/// Stops the render under way (the server is quitting).
pub fn stop(app: &App) {
    let mut state = app.playback.state.lock();
    state.asked.clear();
    if let Some(running) = &state.running {
        running.cancel.store(true, Ordering::Release);
    }
}

/// Follows saves (each said as a `playback` event's `project_rev`), exports ending (a render waiting for one looks
/// again), and the agent's turns (a short edit made smooth by itself once one is over).
pub fn attach(app: &Arc<App>) {
    let _ = app.playback.runtime.set(tokio::runtime::Handle::current());
    cut::attach(app);
    let mut events = app.store.events.subscribe();
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        loop {
            let event = match events.recv().await {
                Ok(event) => event,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            };
            let Some(app) = weak.upgrade() else {
                return;
            };
            if let Some(change) = &event.change {
                let id = change.id.clone();
                let _ = tokio::task::spawn_blocking(move || publish(&app, &id)).await;
                continue;
            }
            let quick = event.text.contains("\"type\":\"export\"")
                || event.text.contains("\"type\":\"agent\"");
            if !quick {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Value>(&event.text) else {
                continue;
            };
            match value.get("type").and_then(Value::as_str) {
                Some("export") => {
                    let state = value.get("state").and_then(Value::as_str).unwrap_or("");
                    if state != "running" && state != "queued" {
                        let _ = tokio::task::spawn_blocking(move || next(&app)).await;
                    }
                }
                Some("agent") if value.get("event").and_then(Value::as_str) == Some("status") => {
                    let Some(project) = value.get("project").and_then(Value::as_str) else {
                        continue;
                    };
                    // A sub-agent's turns (`<project>~review`) are the project's.
                    let project = project.split('~').next().unwrap_or(project).to_owned();
                    let turn = {
                        let mut state = app.playback.state.lock();
                        let turn = state.turns.entry(project.clone()).or_insert(0);
                        *turn += 1;
                        *turn
                    };
                    if value.get("running") != Some(&Value::Bool(false)) {
                        continue;
                    }
                    let after =
                        Duration::from_millis(app.playback.after_turn_ms.load(Ordering::Relaxed));
                    let weak = Arc::downgrade(&app);
                    tokio::spawn(async move {
                        tokio::time::sleep(after).await;
                        let Some(app) = weak.upgrade() else {
                            return;
                        };
                        if app.playback.state.lock().turns.get(&project) != Some(&turn) {
                            return;
                        }
                        let _ =
                            tokio::task::spawn_blocking(move || request_quietly(&app, &project))
                                .await;
                    });
                }
                _ => {}
            }
        }
    });
}

/// The edit's sections as the desktop's timeline band shows them, for a phone's player (`GET …/sections`).
pub fn sections_of(rev: u64, project: &Project) -> Value {
    let found = edit_core::sections(project);
    let duration = project
        .clips
        .iter()
        .map(|clip| clip.start + clip.duration)
        .max()
        .unwrap_or(0);
    let first = if project.mark_in.is_none() && project.mark_out.is_none() {
        0
    } else {
        project
            .mark_in
            .unwrap_or(0)
            .max(0)
            .min((duration - 1).max(0))
    };
    let last = project
        .mark_out
        .map_or(duration, |out| (out + 1).min(duration));
    let kind = |kind: edit_core::SectionKind| serde_json::to_value(kind).unwrap_or(Value::Null);
    json!({
        "rev": rev,
        "fps": project.settings.fps,
        "render_start_frame": if last > first { first } else { 0 },
        "sections": found.parts.iter().map(|part| json!({
            "label": part.label,
            "kind": kind(part.kind),
            "start_frame": part.start,
            "end_frame": part.end,
        })).collect::<Vec<_>>(),
    })
}

/// The stretches of `project`'s timeline (frames) whose every picture and sound is here to play from: the edit's
/// length less each played clip's stretch whose footage is only in the cloud (its blocks are Slice 5's).
pub fn ready_stretches(project: &Project) -> Vec<(i64, i64)> {
    let length = project.duration();
    if length <= 0 {
        return Vec::new();
    }
    let hidden: std::collections::HashSet<&str> = project
        .tracks
        .iter()
        .filter(|track| track.hidden || track.muted)
        .map(|track| track.id.as_str())
        .collect();
    let away: std::collections::HashSet<_> = project
        .media
        .iter()
        .filter(|media| {
            media.cloud.is_some()
                && crate::drives::present_blocking(Path::new(&media.path)).is_ok_and(|here| !here)
        })
        .map(|media| media.id.as_str())
        .collect();
    let mut gaps = Vec::new();
    for clip in project
        .clips
        .iter()
        .filter(|clip| !hidden.contains(clip.track.as_str()))
    {
        let end = clip.start + clip.duration;
        let pictures = project.clip_picture_spans(clip, 0..length);
        if pictures.is_empty() && clip.media_id().is_some_and(|id| away.contains(id)) {
            gaps.push((clip.start, end));
        }
        gaps.extend(
            pictures
                .into_iter()
                .filter(|(id, _)| away.contains(id))
                .map(|(_, frames)| (frames.start, frames.end)),
        );
    }

    gaps.sort_unstable();
    let mut out = Vec::new();
    let mut at = 0;
    for (from, to) in gaps {
        if from > at {
            out.push((at, from.min(length)));
        }
        at = at.max(to);
    }
    if at < length {
        out.push((at, length));
    }
    out.retain(|(a, b)| b > a);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stalled_playback_encoder_cancels_only_the_hardware_attempt() {
        let (sender, heard) = mpsc::channel();
        sender.send(Heard::Progress(0.25)).unwrap();
        sender.send(Heard::Progress(0.25)).unwrap();
        let stop = AtomicBool::new(false);
        let worker_stop = AtomicBool::new(false);
        let retry = watch_render(
            heard,
            &stop,
            &worker_stop,
            (Duration::from_millis(10), Duration::from_secs(10)),
            true,
            |_| {},
        );
        assert_eq!(retry, Ok(true));
        assert!(worker_stop.load(Ordering::Acquire));
        assert!(!stop.load(Ordering::Acquire));

        let (sender, heard) = mpsc::channel();
        sender.send(Heard::Done(Ok(()))).unwrap();
        assert_eq!(
            watch_render(
                heard,
                &stop,
                &AtomicBool::new(false),
                (Duration::from_secs(10), Duration::from_secs(10)),
                false,
                |_| {},
            ),
            Ok(false)
        );
    }

    #[test]
    fn cloud_records_are_bound_to_one_project_and_picture() {
        let mut made = Made {
            rev: 1,
            hash: "0123456789abcdef".into(),
            stamp: "v".into(),
            heard: None,
            whole: false,
            key: Some("edit/exports/playback/a_b/0123456789abcdef.mp4".into()),
        };
        assert!(matches_picture("a b", &made));
        assert!(!matches_picture("other", &made));
        made.hash = "fedcba9876543210".into();
        assert!(!matches_picture("a b", &made));
        made.hash = "../bad".into();
        made.key = Some(cloud_key("a b", &made.hash));
        assert!(!matches_picture("a b", &made));
    }

    #[test]
    fn nightly_numbers_keep_negative_zero_and_omit_decimal_zeros() {
        let mut out = Vec::new();
        [1.0_f64, -0.0, 1e-7, 1e21]
            .serialize(&mut serde_json::Serializer::with_formatter(
                &mut out,
                NightlyJson,
            ))
            .expect("numbers");
        assert_eq!(out, b"[1,-0,1e-7,1e+21]");
    }

    #[test]
    fn the_kept_render_stays_while_a_viewer_is_on_it() {
        let now = 1_000_000;
        assert!(replaces_kept(5, None, None, now));
        let mut seen = HashMap::new();
        seen.insert(3, now - 1000);
        assert!(!replaces_kept(5, Some(3), Some(&seen), now));
        seen.insert(5, now - 500);
        assert!(replaces_kept(5, Some(3), Some(&seen), now));
        seen.insert(3, now - WATCHED_MS - 1);
        seen.remove(&5);
        assert!(replaces_kept(5, Some(3), Some(&seen), now));
        assert_eq!(base36(0), "0");
        assert_eq!(base36(71), "1z");
    }
}
