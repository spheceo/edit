//! Reviews of an edit (reviews.ts): an export shared to a review link, where anyone with it comments at a moment of
//! the video; the notes followed here while Edit runs; approvals and deleted links taken in.
//!
//! The database has the reviews (`reviews:*`, through the relay, which makes every call Edit's). This machine keeps
//! `<home>/reviews.json` (the Bun server's own file, read and written as JSON so every field it has stays):
//! each shared project's review and versions (with the clips each export had where, so a note's moment on an old
//! export still finds its clip after later edits), every note heard, each project's last Share settings and
//! watermark. The review copy (720p, ~3 Mbit/s), its poster and its waveform go to R2 under
//! `edit/reviews/<project>/<export>/`, and the export itself after the version is up (`full`, its own job).
//!
//! A share is one job (`share`, one per project): the export (when asked for), the review copy and its check, the
//! copy and poster up on R2, the version published; then its full-quality file goes up behind as a job of its own,
//! handed over in the same write that marks the share done. Each step is written before the next starts, so a
//! restart carries the share on from its last finished step.
//!
//! The agent's work on notes (pull_feedback, fixes and their bands, done/unfixed, the fix's turn) is `feedback`'s: a
//! version marks the fixes it carries as it goes up (`feedback::mark_carried`), and each look tries again those the
//! review didn't take.
//!
//! In several languages: a share names its languages, the version's own first (`Asked::languages`). Each is brought up
//! to date first (languages.rs `translate`), the edit taken, and exported once per language; the first is the
//! version's video as any share's, each other one's review copy, poster and waveform go up under `<export>/<code>/`
//! and are listed in the version's meta as `languages: [{code, original: true}, {code, key, posterKey, waveformKey,
//! …}]` (no clip map: one timeline, the version's own holds), its full-quality file named there once it's up
//! (`language_full`). `Asked::into`: the version goes up on another project's review instead, as its next.
//! Languages that couldn't be prepared are recorded on the share job, and only the remaining languages go up.
//!
//! The edit is taken once its graphics and slowed shots are ready (effects/ready.rs); graphics still rendering after
//! 20 minutes put the share off, and it goes on as the last one lands.
//!
//! Review copies reuse matching export chunks and carry chapters and timed speaker transcripts, and the edit's timeline
//! for the page to draw (`timeline.rs`).
mod ahead;
mod copy;
pub mod timeline;

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use edit_core::{ClipContent, Project};
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use tokio::sync::Notify;

use crate::checks;
use crate::effects::ready;
use crate::events::Severity;
use crate::exports::{self, ExportRecord, Extra};
use crate::files::{now_ms, write_atomic};
use crate::in_language::{in_language, language_name, path_in};
use crate::jobs::{self, Job, Resume, Resumers, Settled, State};
use crate::review_notes::{self, all as notes_of, is_root};
use crate::store::Live;
use crate::App;

const FILE: &str = "reviews.json";
/// How often the reviews are read while Edit runs, and this computer checks in.
pub const POLL_MS: u64 = 120_000;
/// How often every shared review is read whole and checked against what Edit heard (`reconcile`).
pub const RECONCILE_MS: u64 = 10 * 60_000;
/// Changed stretches closer than this (a second) are one band.
const JOIN_SECONDS: f64 = 1.0;
/// What a review-link export is encoded as: the house codec at Balanced, loudness-matched for review.
const REVIEW_EXPORT: [(&str, &str); 2] = [("preset", "house"), ("quality", "balanced")];
const REVIEW_LOUDNESS: f64 = -14.0;
/// A channel's project shared with its channel's own logo (channels.ts `OWN_MARK`).
pub const OWN_MARK: &str = "@channel";
pub use crate::in_language::ORIGINAL;
/// How long a share waits on its export (and on another export of the project) before it gives up.
const BUSY_EXPORT_MS: u64 = 3 * 60 * 60_000;
/// How long one FFmpeg of a share may run.
const TOOL_MOST: Duration = Duration::from_secs(4 * 60 * 60);
/// A decode check's points: seconds at each, a copy this short decoded whole, one point's most.
const SPAN: f64 = 2.0;
const WHOLE: f64 = 12.0;
const DECODE_MOST: Duration = Duration::from_secs(60);
pub const CANCELLED: &str = "the share was cancelled";
pub const EXPORT_CANCELLED: &str = "the export was cancelled";
/// Before an export's own words, when a share's fails.
const EXPORT_FAILED: &str = "the export failed: ";

/// What tests make quick: the full-quality upload's tries and its wait between them.
#[derive(Clone, Debug)]
pub struct Timing {
    pub full_tries: u32,
    pub full_wait_ms: u64,
    /// How often a share looks that its export is still running.
    pub export_look_ms: u64,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            full_tries: 20,
            full_wait_ms: 60_000,
            export_look_ms: 30_000,
        }
    }
}

/// A share's Cancel: checked between its stages, and its tools and upload are ended by it.
#[derive(Default)]
struct Stop {
    flag: Arc<AtomicBool>,
    notify: Notify,
}

/// The reviews' state in this process: the file as last read, what each share running here says now, its Cancel.
#[derive(Default)]
pub struct Reviews {
    kept: Mutex<Option<(PathBuf, String, Arc<Value>)>>,
    writing: Mutex<()>,
    sharing: Mutex<HashMap<String, String>>,
    stops: Mutex<HashMap<String, Arc<Stop>>>,
    dropped: Mutex<HashSet<String>>,
    removing: Mutex<HashSet<String>>,
    /// What a share makes and sends while its exports render (ahead.rs), by project and language.
    ahead: Mutex<HashMap<(String, String), ahead::Ahead>>,
    /// The full-quality files partly up already, by key, for the upload behind the link to end.
    fulls: Mutex<HashMap<String, crate::cloud::growing::Growing>>,
    started: AtomicBool,
    last_poll: AtomicU64,
    timing: parking_lot::RwLock<Timing>,
}

impl Reviews {
    pub fn set_timing(&self, change: impl FnOnce(&mut Timing)) {
        change(&mut self.timing.write());
    }

    /// The projects being shared in this run now.
    pub fn going(&self) -> Vec<String> {
        self.sharing.lock().keys().cloned().collect()
    }

    /// What `id`'s share says it's doing, while one goes here.
    pub fn sharing_line(&self, id: &str) -> Option<String> {
        self.sharing.lock().get(id).cloned()
    }

    /// Whether project `id` is being shared in this run now.
    pub fn sharing_now(&self, id: &str) -> bool {
        self.sharing.lock().contains_key(id)
    }

    /// Lets go of what `project`'s share got ready and didn't use; one that's published (`up`) keeps the parts of its
    /// full-quality files, which go up behind the link.
    fn let_go(&self, app: &Arc<App>, project: &str, up: bool) {
        let left: Vec<ahead::Ahead> = {
            let mut ahead = self.ahead.lock();
            let named: Vec<_> = ahead
                .keys()
                .filter(|(one, _)| one == project)
                .cloned()
                .collect();
            named.iter().filter_map(|one| ahead.remove(one)).collect()
        };
        for one in left {
            one.drop_it(app);
        }
        if up {
            return;
        }
        let folder = format!("edit/reviews/{project}/");
        self.fulls.lock().retain(|key, sent| {
            let ours = key.starts_with(&folder);
            if ours {
                app.cloud.let_go(sent);
            }
            !ours
        });
    }

    fn say(&self, id: &str, line: &str) {
        self.sharing.lock().insert(id.to_owned(), line.to_owned());
    }

    fn export_status(&self, id: &str, event: &Value) {
        let mut shares = self.sharing.lock();
        let Some(current) = shares.get_mut(id) else {
            return;
        };
        if current == "cancelling" {
            return;
        }
        match text_of(event, "state") {
            Some("queued") => {
                *current = text_of(event, "waiting")
                    .filter(|s| !s.is_empty())
                    .unwrap_or("queued for export")
                    .to_owned()
            }
            Some("running") => {
                *current = text_of(event, "phase")
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        let percent =
                            event.get("progress").and_then(Value::as_f64).unwrap_or(0.) * 100.;
                        format!("exporting {}%", percent.round())
                    })
            }
            _ => {}
        }
    }

    fn stop_of(&self, id: &str) -> Arc<Stop> {
        Arc::clone(self.stops.lock().entry(id.to_owned()).or_default())
    }

    fn halted(&self, id: &str) -> Result<(), String> {
        if self.dropped.lock().contains(id) {
            Err(CANCELLED.to_owned())
        } else {
            Ok(())
        }
    }
}

// ── The file ──

/// Sets `name` on a JSON object (nothing on anything else).
fn put(value: &mut Value, name: &str, to: Value) {
    if let Some(object) = value.as_object_mut() {
        object.insert(name.to_owned(), to);
    }
}

fn empty() -> Value {
    json!({ "cursor": 0, "shared": {}, "notes": {} })
}

pub fn stamp_of(path: &Path) -> String {
    match std::fs::metadata(path) {
        Ok(meta) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                format!(
                    "{}:{}:{}:{}",
                    meta.ino(),
                    meta.size(),
                    meta.mtime(),
                    meta.mtime_nsec()
                )
            }
            #[cfg(not(unix))]
            {
                format!("{}:{:?}", meta.len(), meta.modified().ok())
            }
        }
        Err(_) => "none".to_owned(),
    }
}

const RECORDS: &[&str] = &["notes", "shared"];

/// The saved state, to read: parsed again only when the file has changed.
pub fn read(app: &App) -> Arc<Value> {
    let home = app.store.home();
    let path = home.join(FILE);
    let stamp = stamp_of(&path);
    {
        let kept = app.reviews.kept.lock();
        if let Some((at, was, state)) = kept.as_ref() {
            if *at == path && *was == stamp {
                return Arc::clone(state);
            }
        }
    }
    let state = match review_notes::read(&path, RECORDS) {
        Ok(state) => Arc::new(Value::Object(state)),
        Err(error) => {
            crate::diag::error("review", &error);
            return Arc::new(empty());
        }
    };
    if stamp != "none" {
        *app.reviews.kept.lock() = Some((path, stamp, Arc::clone(&state)));
    }
    state
}

/// Changes the saved state (read, change, write: one at a time in this process).
pub fn update<T: Default>(app: &App, change: impl FnOnce(&mut Map<String, Value>) -> T) -> T {
    try_update(app, change).unwrap_or_else(review_notes::unavailable)
}

fn try_update<T>(
    app: &App,
    change: impl FnOnce(&mut Map<String, Value>) -> T,
) -> Result<T, String> {
    let _held = app.reviews.writing.lock();
    let path = app.store.home().join(FILE);
    let (out, state) = review_notes::edit(&path, RECORDS, change)?;
    *app.reviews.kept.lock() = Some((path.clone(), stamp_of(&path), Arc::new(state)));
    Ok(out)
}

fn shared_of<'a>(state: &'a Value, project: &str) -> Option<&'a Value> {
    state
        .get("shared")?
        .get(project)
        .filter(|one| one.is_object())
}

/// The title of the notice that an edit is shared.
pub const SHARED: &str = "Shared for review";

/// `project`'s review link, once it's been shared.
pub fn link_of(app: &App, project: &str) -> Option<String> {
    let state = read(app);
    let link = text_of(shared_of(&state, project)?, "url")?;
    (!link.is_empty()).then(|| link.to_owned())
}

fn versions_of(shared: Option<&Value>) -> Vec<Value> {
    shared
        .and_then(|one| one.get("versions"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn n_of(version: &Value) -> i64 {
    version.get("n").and_then(Value::as_i64).unwrap_or(0)
}

fn text_of<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value.get(name).and_then(Value::as_str)
}

/// The newest version shared of the project.
pub fn newest_version(app: &App, project: &str) -> Option<Value> {
    versions_of(shared_of(&read(app), project))
        .into_iter()
        .max_by_key(n_of)
}

/// The edit a version's video is of.
fn edit_of(version: &Value) -> String {
    text_of(version, "made")
        .or_else(|| text_of(version, "timeline"))
        .unwrap_or_default()
        .to_owned()
}

/// Whether the project's edit (`edit_now`, its `timeline_hash`) is its latest version's: that version's number.
pub fn unchanged_since(app: &App, project: &str, edit_now: &str) -> Option<i64> {
    newest_version(app, project)
        .filter(|newest| edit_of(newest) == edit_now)
        .map(|newest| n_of(&newest))
}

/// The reviewers' notes (not replies, not the app's) on a project's latest shared version.
pub fn on_latest(state: &Value, project: &str) -> usize {
    let latest = versions_of(shared_of(state, project))
        .iter()
        .map(n_of)
        .max()
        .unwrap_or(0);
    notes_of(state)
        .filter(|note| {
            text_of(note, "project") == Some(project)
                && note.get("version").and_then(Value::as_i64) == Some(latest)
                && is_root(note)
                && note.get("fromApp") != Some(&Value::Bool(true))
        })
        .count()
}

/// What the project's next share makes: the version, and whether it replaces the latest (no comment on it).
pub fn next_share(app: &App, project: &str) -> (i64, bool) {
    let state = read(app);
    let versions = versions_of(shared_of(&state, project));
    let latest = versions.iter().map(n_of).max().unwrap_or(0);
    // An approved cut stays approved. Another project's upload also lives
    // under that project's storage prefix, so never overwrite it in place.
    let replace = versions.iter().any(|one| {
        n_of(one) == latest && text_of(one, "exportProject").is_none_or(|owner| owner == project)
    }) && shared_of(&state, project)
        .and_then(|v| v.get("approved"))
        .is_none_or(Value::is_null)
        && on_latest(&state, project) == 0;
    (if replace { latest } else { latest + 1 }, replace)
}

/// Per project: its open notes not yet fixed (Home's badge).
pub fn open_counts(app: &App) -> HashMap<String, u64> {
    let mut out: HashMap<String, u64> = HashMap::new();
    for note in notes_of(&read(app)) {
        if text_of(note, "status") == Some("open") && is_root(note) && note.get("fix").is_none() {
            if let Some(project) = text_of(note, "project") {
                *out.entry(project.to_owned()).or_default() += 1;
            }
        }
    }
    out
}

/// The version a project's review has approved.
pub fn approved_version(app: &App, project: &str) -> Option<i64> {
    shared_of(&read(app), project)?
        .get("approved")?
        .get("version")?
        .as_i64()
}

// ── Sharing: where it is ──

pub fn share_key(project: &str) -> String {
    jobs::key_of("share", project, "")
}

fn share_job(app: &App, project: &str) -> Option<Job> {
    app.jobs.get(&share_key(project))
}

/// Whether a share of the project is under way: running here, or cut short by a restart and about to carry on.
fn share_going(app: &App, project: &str) -> bool {
    app.reviews.sharing_now(project) || share_job(app, project).is_some_and(|job| job.live())
}

/// Where a project's share is: the line while it runs (`None` otherwise) and how the last one stands.
pub fn share_now(
    app: &App,
    project: &str,
    edit_now: Option<&str>,
) -> (Option<String>, Option<Value>) {
    let job = share_job(app, project);
    let going = job.as_ref().is_some_and(Job::live);
    let line = app
        .reviews
        .sharing
        .lock()
        .get(project)
        .cloned()
        .or_else(|| {
            going.then(|| {
                job.as_ref()
                    .and_then(|job| job.step.clone())
                    .unwrap_or_else(|| "sharing".to_owned())
            })
        });
    let Some(job) = job else {
        return (line, None);
    };
    let published = job.args.get("published").filter(|one| one.is_object());
    let error = job.error.clone().or_else(|| job.given_up.clone());
    let replace = job.args.get("replace") == Some(&Value::Bool(true));
    let newest_one = newest_version(app, project);
    let newest = newest_one.as_ref().map_or(0, n_of);
    let same = !replace
        && published.is_none()
        && going
        && newest_one
            .as_ref()
            .zip(edit_now)
            .is_some_and(|(one, now)| edit_of(one) == now);
    let target = match published {
        Some(published) => {
            let mut target = json!({
                "version": published.get("version").cloned().unwrap_or(Value::Null),
                "replace": replace,
            });
            if published.get("unchanged") == Some(&Value::Bool(true)) {
                put(&mut target, "unchanged", json!(true));
            }
            target
        }
        None if same => json!({ "version": newest, "replace": false, "unchanged": true }),
        None if replace && newest > 0 => json!({ "version": newest, "replace": true }),
        None => json!({ "version": newest + 1, "replace": false }),
    };
    let state = if going {
        "running"
    } else if job.state == State::Done {
        "done"
    } else {
        "failed"
    };
    let mut share = json!({
        "state": state,
        "step": job.step,
        "at": job.updated_ms,
        "started": job.started_ms,
        "target": target,
    });
    if let Some(published) = published {
        put(
            &mut share,
            "version",
            published.get("version").cloned().unwrap_or(Value::Null),
        );
        put(
            &mut share,
            "url",
            published.get("url").cloned().unwrap_or(Value::Null),
        );
    }
    if let Some(failed) = job.args.get("languageFailures") {
        put(&mut share, "languageFailures", failed.clone());
    }
    if !going && job.state != State::Done {
        if let Some(error) = error {
            put(&mut share, "error", json!(error));
        }
    }
    (line, Some(share))
}

// ── What the UI shows ──

/// A note's frame on the timeline now: its moment's clip on that export, wherever the clip is now.
pub fn frame_now(project: &Project, version: Option<&Value>, ms: f64) -> i64 {
    let fps = project.fps();
    let version_fps = version
        .and_then(|one| one.get("fps"))
        .and_then(Value::as_f64)
        .unwrap_or(fps);
    let at = (ms / 1000.0 * version_fps).round() as i64;
    let Some(version) = version else {
        return at;
    };
    let clips = version
        .get("clips")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // The topmost picture there on the export (the last listed of those under it).
    for entry in clips.iter().rev() {
        let (Some(id), Some(start), Some(duration)) = (
            entry.get(0).and_then(Value::as_str),
            entry.get(1).and_then(Value::as_i64),
            entry.get(2).and_then(Value::as_i64),
        ) else {
            continue;
        };
        if !(start <= at && at < start + duration) {
            continue;
        }
        if let Some(clip) = project.clips.iter().find(|clip| clip.id == id) {
            return clip.start + (at - start);
        }
    }
    at
}

/// A fix's stretches on the timeline now: its clips where they are, else where they were.
fn bands_now(project: &Project, fix: &Value) -> Value {
    let ranges = fix.get("ranges").cloned().unwrap_or_else(|| json!([]));
    let mut spans: Vec<(i64, i64)> = fix
        .get("clips")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|id| project.clips.iter().find(|clip| clip.id == id))
        .map(|clip| (clip.start, clip.end()))
        .collect();
    if spans.is_empty() {
        return ranges;
    }
    spans.sort_unstable();
    let join = (JOIN_SECONDS * project.fps()).round() as i64;
    let mut out: Vec<(i64, i64)> = Vec::new();
    for span in spans {
        match out.last_mut() {
            Some(last) if span.0 <= last.1 + join => last.1 = last.1.max(span.1),
            _ => out.push(span),
        }
    }
    json!(out
        .into_iter()
        .map(|(from, to)| json!([from, to]))
        .collect::<Vec<_>>())
}

/// The watermark `project`'s next share carries unless another is picked (reviews.ts `nextWatermark`).
pub async fn next_watermark(app: &App, project: &Project, state: &Value) -> Option<String> {
    let of_channel = project
        .channel
        .as_deref()
        .is_some_and(|key| !key.is_empty());
    let kept = state
        .get("shareWatermark")
        .and_then(|marks| marks.get(&project.id))
        .and_then(Value::as_str);
    match kept {
        Some("") => None,
        Some(OWN_MARK) if !of_channel => None,
        Some(OWN_MARK) => own_mark(app, project).await,
        Some(kept) => exports::watermark_for(app, project, Some(kept)).await,
        None if of_channel => own_mark(app, project).await,
        None => state
            .get("styleWatermark")
            .and_then(|marks| marks.get(crate::kinds::style_name(project.style)))
            .and_then(Value::as_str)
            .filter(|mark| !mark.is_empty())
            .map(str::to_owned),
    }
}

async fn own_mark(app: &App, project: &Project) -> Option<String> {
    crate::channels::refresh(app).await;
    let channel = app.channels.channel_of(project.channel.as_deref())?;
    crate::channel_marks::mark_for(&channel)
}

/// A project's review for the UI: its link, versions, and every note with its frame.
pub async fn view(app: &Arc<App>, id: &str) -> Value {
    let live = app.store.get(id);
    let state = read(app);
    let shared = shared_of(&state, id);
    let mut notes: Vec<&Value> = notes_of(&state)
        .filter(|note| text_of(note, "project") == Some(id))
        .collect();
    notes.sort_by(|a, b| {
        let at = |note: &Value| note.get("ms").and_then(Value::as_f64).unwrap_or(0.0);
        at(a).total_cmp(&at(b))
    });
    let edit_now = live
        .as_ref()
        .map(|live| exports::timeline_hash(&live.project));
    let (line, share) = share_now(app, id, edit_now.as_deref());
    let same = match (shared, edit_now.as_deref()) {
        (Some(_), Some(now)) => unchanged_since(app, id, now),
        _ => None,
    };
    let watermark = match &live {
        Some(live) => next_watermark(app, &live.project, &state).await,
        None => state
            .get("shareWatermark")
            .and_then(|marks| marks.get(id))
            .and_then(Value::as_str)
            .filter(|mark| !mark.is_empty() && *mark != OWN_MARK)
            .map(str::to_owned),
    };
    let versions = versions_of(shared);
    let review = shared.map(|shared| {
        json!({
            "url": if versions.is_empty() { Value::Null } else { shared.get("url").cloned().unwrap_or(Value::Null) },
            "versions": versions.iter().map(|one| json!({ "n": n_of(one), "path": one.get("path").cloned().unwrap_or(Value::Null) })).collect::<Vec<_>>(),
            "approved": shared.get("approved").cloned().unwrap_or(Value::Null),
        })
    });
    let next = shared.map(|_| {
        let (version, replace) = next_share(app, id);
        match same {
            Some(same) => json!({ "version": same, "replace": replace, "unchanged": true }),
            None => json!({ "version": version, "replace": replace }),
        }
    });
    let notes: Vec<Value> = notes
        .into_iter()
        .map(|note| {
            let number = note.get("version").and_then(Value::as_i64);
            let version = versions.iter().find(|one| Some(n_of(one)) == number);
            let frame = match (&live, note.get("ms").and_then(Value::as_f64)) {
                (Some(live), Some(ms)) => json!(frame_now(&live.project, version, ms)),
                _ => Value::Null,
            };
            let fix = note.get("fix").filter(|fix| fix.is_object()).map(|fix| {
                json!({
                    "summary": fix.get("summary").cloned().unwrap_or(Value::Null),
                    "ranges": match &live {
                        Some(live) => bands_now(&live.project, fix),
                        None => fix.get("ranges").cloned().unwrap_or(Value::Null),
                    },
                })
            });
            json!({
                "id": note.get("id").cloned().unwrap_or(Value::Null),
                "version": note.get("version").cloned().unwrap_or(Value::Null),
                "author": note.get("author").cloned().unwrap_or(Value::Null),
                "text": note.get("text").cloned().unwrap_or(Value::Null),
                "status": note.get("status").cloned().unwrap_or(Value::Null),
                "resolved": text_of(note, "status") == Some("done"),
                "reply_to": note.get("parentId").cloned().unwrap_or(Value::Null),
                "from_app": note.get("fromApp") == Some(&Value::Bool(true)),
                "frame": frame,
                "fix": fix,
                "unfixed": note.get("unfixed").cloned().unwrap_or(Value::Null),
                "fixing": note.get("claimed").is_some() && note.get("fix").is_none() && note.get("unfixed").is_none(),
            })
        })
        .collect();
    json!({
        "sharing": line,
        "share": share,
        "watermark": watermark,
        "review": review,
        "next": next,
        "notes": notes,
    })
}

// ── Sharing: starting one ──

/// The export a review shares: the newest whole one in language `own`, or the one named (whole, or the edit's opening).
pub fn shareable(
    exported: &[(ExportRecord, bool)],
    path: Option<&str>,
    own: &str,
) -> Option<ExportRecord> {
    exported
        .iter()
        .filter(|(record, missing)| {
            !missing && record.language.as_deref().unwrap_or(ORIGINAL) == own
        })
        .map(|(record, _)| record)
        .find(|record| match path {
            None => record.whole,
            Some(path) => record.path == path && (record.whole || record.start == Some(0)),
        })
        .cloned()
}

/// Refused before a share is listed: no cloud, one under way, its link being deleted.
fn can_share(app: &App, project: &str) -> Result<(), String> {
    if !app.cloud.enabled() {
        return Err("sharing needs Edit's cloud (sign in)".to_owned());
    }
    if share_going(app, project) {
        return Err("this project is already being shared".to_owned());
    }
    if app.reviews.removing.lock().contains(project) {
        return Err(
            "this project's review link is being deleted: share it again once that's done"
                .to_owned(),
        );
    }
    Ok(())
}

fn new_id() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::fill(&mut bytes);
    if let Some(version) = bytes.get_mut(6) {
        *version = (*version & 0x0f) | 0x40;
    }
    if let Some(variant) = bytes.get_mut(8) {
        *variant = (*variant & 0x3f) | 0x80;
    }
    let hex = crate::tunnel::hex(&bytes);
    let part = |from: usize, to: usize| hex.get(from..to).unwrap_or_default().to_owned();
    format!(
        "{}-{}-{}-{}-{}",
        part(0, 8),
        part(8, 12),
        part(12, 16),
        part(16, 20),
        part(20, 32)
    )
}

/// What a share ended as.
#[derive(Clone, Debug, PartialEq)]
pub struct Published {
    pub url: String,
    pub version: i64,
    /// The version was there already and has this video now: nobody had a note on it.
    pub replaced: bool,
    /// The edit was that version's already: the same video.
    pub unchanged: bool,
}

impl Published {
    pub fn json(&self) -> Value {
        json!({ "url": self.url, "version": self.version })
    }

    /// Its version in a line, never "v1" alone for a new video under an old number: two in a row read as nothing new
    /// (#229).
    fn line(&self) -> String {
        let more = if self.replaced {
            ", now with the new video in place of the one before"
        } else if self.unchanged {
            " again: the edit hasn't changed since"
        } else {
            ""
        };
        format!("v{}{more}", self.version)
    }
}

/// Lists a share and runs it in the background; its outcome.
fn start_share(
    app: &Arc<App>,
    project: &str,
    mut given: Map<String, Value>,
) -> tokio::task::JoinHandle<Result<Published, String>> {
    given.insert("id".to_owned(), json!(new_id()));
    let step = if given.contains_key("export") {
        "waiting"
    } else {
        "review copy"
    };
    app.jobs.begin("share", project, given, "", Some(step));
    app.reviews.say(project, step);
    let (app, project) = (Arc::clone(app), project.to_owned());
    tokio::spawn(async move {
        let done = run_share(&app, &project).await;
        if let Err(error) = &done {
            if error != CANCELLED && error != EXPORT_CANCELLED {
                crate::diag::warn("review", &format!("sharing {project}: {error}"));
            }
        }
        done
    })
}

/// A request from Home, Export or either agent. All share one decision before any export or upload.
pub enum Share {
    Existing(Option<String>),
    Fresh(Asked),
}
pub enum Sharing {
    Check { message: String, key: String },
    Started(tokio::task::JoinHandle<Result<Published, String>>),
}

#[derive(Default)]
pub struct Asked {
    pub options: Option<Map<String, Value>>,
    /// A channel's watermark, `Some(None)` for none; `None` keeps the last one.
    pub watermark: Option<Option<String>>,
    /// The languages it goes up in, the version's own first; empty, the edit's own alone.
    pub languages: Vec<String>,
    /// The project whose review it goes on, as its next version.
    pub into: Option<String>,
}

/// `codes` as languages to share in: each once, each one Edit makes edits in. `None` when they aren't.
pub fn languages_of(asked: &Value) -> Option<Vec<String>> {
    let list = asked.as_array()?;
    let mut codes: Vec<String> = Vec::new();
    for one in list {
        let code = one.as_str()?;
        let known = code == ORIGINAL || crate::in_language::known(code);
        if !known || codes.iter().any(|had| had == code) {
            return None;
        }
        codes.push(code.to_owned());
    }
    (!codes.is_empty()).then_some(codes)
}

/// Before making a review link, check the *whole* timeline, including sections untouched this turn.
/// A warning is advisory: a deliberate exception is valid for this edit, export and set of findings only.
async fn inspection(
    app: &Arc<App>,
    live: &Live,
    export: Option<&ExportRecord>,
    reviewed: Option<&str>,
) -> Result<Option<Sharing>, String> {
    let mut lines = Vec::new();
    let file = export.map(|e| (&e.path, e.finished_ms, e.bytes));
    if export.is_some_and(|e| {
        e.timeline.as_deref() != Some(exports::timeline_hash(&live.project).as_str())
    }) {
        lines.push("This export cannot be matched to the current edit. Check the file itself before sharing it.".to_owned());
    } else {
        let audit = checks::wait_for_readings(app, live, Duration::from_secs(15), |audit| {
            audit.get("source_text_unchecked").is_some()
                && audit.get("picture_check_pending").is_some()
        })
        .await?;
        if let Some(files) = audit.get("source_text_unchecked").and_then(Value::as_array) {
            lines.push(format!("Source text still unchecked in {} file(s). Let the picture check finish or inspect the footage.",files.len()));
        }
        for issue in audit
            .get("issues")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let label = match checks::kind_of(issue) {
                "transition_without_cut" => "Transition without a cut",
                "transition_glitch" => "Stray frame or gap in a transition",
                "transition_sound_glitch" => "Clipped, doubled or mistimed transition sound",
                "silent_transition" => "Transition without an audible effect",
                "sound_silent" => "Silent sound effect",
                "sfx_late_hit" | "sfx_several_hits" => {
                    "Check the timing and number of sound effects"
                }
                "source_subtitles" | "burned_subtitles" => "Source subtitles still visible",
                "source_watermark" => "Possible source watermark",
                "source_mark_blurred" => "Blur over source text or logo. Try removal first",
                _ => continue,
            };
            if let Some(frame) = checks::place_of(issue) {
                let time =
                    crate::watch::clock((checks::view::float(frame) / live.project.fps()).floor());
                lines.push(format!("{time} · {label}"));
            } else if let Some(more) = issue.get("more") {
                lines.push(format!("{more} more · {label}"));
            }
        }
    }
    if lines.is_empty() {
        return Ok(None);
    }
    let key = format!(
        "{:016x}-{:016x}",
        crate::wyhash::hash(live.json.as_bytes()),
        crate::wyhash::hash(json!([live.rev, file, lines]).to_string().as_bytes())
    );
    if reviewed == Some(key.as_str()) {
        return Ok(None);
    }
    if lines.len() > 12 {
        let rest = lines.len() - 12;
        lines.truncate(12);
        lines.push(format!(
            "And {rest} more. Review the full edit before sharing."
        ));
    }
    Ok(Some(Sharing::Check {
        message: lines.join("\n"),
        key,
    }))
}

pub async fn share(
    app: &Arc<App>,
    project: &str,
    source: Share,
    reviewed: Option<&str>,
) -> Result<Sharing, String> {
    if matches!(source, Share::Existing(_)) && !app.cloud.enabled() {
        return Err("sharing needs Edit's cloud (the relay token)".into());
    }
    can_share(app, project)?;
    let live = app.store.get(project).ok_or("no such project")?;
    let chosen = if let Share::Existing(path) = &source {
        let listed = app.exports.list(app.store.home(), project);
        Some(
            shareable(&listed, path.as_deref(), ORIGINAL).ok_or_else(|| {
                if path.is_none() {
                    "export the whole edit first: a review shares an export"
                } else {
                    "that isn't one of this project's whole exports or an export of its opening"
                }
            })?,
        )
    } else {
        None
    };
    if let Some(check) = inspection(app, &live, chosen.as_ref(), reviewed).await? {
        return Ok(check);
    }
    let mut args = match source {
        Share::Fresh(asked) => fresh_share(app, project, &live.project, asked).await,
        Share::Existing(_) => {
            let chosen = chosen.ok_or("export is gone")?;
            let mut args = Map::new();
            args.insert("path".into(), json!(chosen.path));
            if chosen.timeline.as_deref() == Some(exports::timeline_hash(&live.project).as_str()) {
                args.insert("takenAt".into(), json!(now_ms()));
            }
            args
        }
    };
    // Never apply approval to a newer cut, even if the person was still watching the first one.
    can_share(app, project)?;
    if !app
        .store
        .get(project)
        .is_some_and(|now| Arc::ptr_eq(&live.project, &now.project))
    {
        return Err(
            "The edit changed during the check. Share again to check the latest version.".into(),
        );
    }
    if !args.contains_key("into") && next_share(app, project).1 {
        args.insert("replace".into(), json!(true));
    }
    args.insert(
        "inspected".into(),
        json!(crate::wyhash::hash(live.json.as_bytes())),
    );
    Ok(Sharing::Started(start_share(app, project, args)))
}

async fn fresh_share(
    app: &Arc<App>,
    project: &str,
    edit: &Project,
    asked: Asked,
) -> Map<String, Value> {
    let Asked {
        options,
        watermark,
        languages,
        into,
    } = asked;
    let options = options.unwrap_or_else(|| next_share_options(app, project));
    let into = into.filter(|into| into != project);
    // Remembered for the shares after it: these settings, not this span or its chapters.
    let mut settings = options.clone();
    settings.remove("range");
    settings.remove("chapters");
    for (name, value) in REVIEW_EXPORT {
        settings.insert(name.to_owned(), json!(value));
    }
    settings.insert("loudness".to_owned(), json!(REVIEW_LOUDNESS));
    update(app, |state| {
        let options = state.entry("shareOptions").or_insert_with(|| json!({}));
        if let Some(options) = options.as_object_mut() {
            options.insert(project.to_owned(), Value::Object(settings));
        }
        let Some(picked) = &watermark else {
            return;
        };
        let picked = picked.clone().unwrap_or_default();
        let own = !picked.is_empty()
            && edit.channel.as_deref().is_some_and(|key| !key.is_empty())
            && app
                .channels
                .channel_of(edit.channel.as_deref())
                .and_then(|channel| crate::channel_marks::mark_for(&channel))
                .is_some_and(|mark| mark == picked);
        let marks = state.entry("shareWatermark").or_insert_with(|| json!({}));
        if let Some(marks) = marks.as_object_mut() {
            marks.insert(
                project.to_owned(),
                json!(if own {
                    OWN_MARK.to_owned()
                } else {
                    picked.clone()
                }),
            );
        }
        if edit.channel.as_deref().is_none_or(str::is_empty) {
            let styles = state.entry("styleWatermark").or_insert_with(|| json!({}));
            if let Some(styles) = styles.as_object_mut() {
                styles.insert(crate::kinds::style_name(edit.style), json!(picked));
            }
        }
    });
    let mark = next_watermark(app, edit, &read(app)).await;
    let mut export = Map::new();
    export.insert("options".to_owned(), Value::Object(options));
    if let Some(mark) = mark {
        export.insert("watermark".to_owned(), json!(mark));
    }
    let mut args = Map::new();
    args.insert("export".to_owned(), Value::Object(export));
    if let Some(into) = into {
        args.insert("into".to_owned(), json!(into));
    }
    if !languages.is_empty() && languages != [ORIGINAL] {
        args.insert("languages".to_owned(), json!(languages));
    }
    args
}

/// The export settings a share sent with none goes with: the last Share's.
pub fn next_share_options(app: &App, project: &str) -> Map<String, Value> {
    read(app)
        .get("shareOptions")
        .and_then(|options| options.get(project))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// Stops a share, and this project's export when one is running.
pub fn cancel_share(app: &App, project: &str) -> bool {
    let here = app.reviews.sharing_now(project);
    let listed = share_going(app, project);
    let exporting = app.exports.running_for(project).is_some();
    if !listed && !exporting {
        return false;
    }
    if here {
        app.reviews.dropped.lock().insert(project.to_owned());
        let stop = app.reviews.stop_of(project);
        stop.flag.store(true, Ordering::Release);
        stop.notify.notify_waiters();
        app.reviews.say(project, "cancelling");
    } else if listed {
        // Cut short by a restart and not carried on yet: nothing runs to stop, so its listing goes.
        app.jobs.end(&share_key(project));
        let _ = std::fs::remove_file(snapshot_path(app, project));
    }
    if exporting {
        app.exports.cancel(project);
    }
    true
}

/// A share's args as listed now (re-read: each step adds to them).
fn args_of(app: &App, project: &str) -> Result<Map<String, Value>, String> {
    match share_job(app, project) {
        Some(job) if job.live() => Ok(job.args),
        _ => Err(CANCELLED.to_owned()),
    }
}

fn step(app: &App, project: &str, step: &str, args: Map<String, Value>) {
    app.jobs.step(&share_key(project), step, args);
}

fn one(name: &str, value: Value) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert(name.to_owned(), value);
    map
}

/// The languages a share goes up in, the version's own first.
fn languages_in(args: &Map<String, Value>) -> Vec<String> {
    let mut asked: Vec<String> = args
        .get("languages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|code| code.as_str().map(str::to_owned))
        .collect();
    if asked.is_empty() {
        asked.push(ORIGINAL.to_owned());
    }
    if let Some(failed) = args.get("languageFailures") {
        asked.retain(|code| failed.get(code).is_none());
    }
    asked
}

const NO_SHARE_LANGUAGES: &str = "None of the requested languages could be shared.";

/// What a share keeps by language under `name` (`inLanguages`: each one's export; `translated`: its entry), with
/// `code`'s added.
fn with_language(
    app: &App,
    project: &str,
    name: &str,
    code: &str,
    value: Value,
) -> Result<Map<String, Value>, String> {
    let mut kept = args_of(app, project)?
        .get(name)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    kept.insert(code.to_owned(), value);
    Ok(one(name, Value::Object(kept)))
}

/// `work`, ended by the share's Cancel.
async fn until_cancelled<T>(
    app: &App,
    project: &str,
    work: impl std::future::Future<Output = T>,
) -> Result<T, String> {
    let stop = app.reviews.stop_of(project);
    tokio::pin!(work);
    loop {
        if stop.flag.load(Ordering::Acquire) {
            return Err(CANCELLED.to_owned());
        }
        tokio::select! {
            done = &mut work => return Ok(done),
            () = stop.notify.notified() => {}
            () = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
    }
}

/// What a share waiting between its tries for its graphics says.
const GRAPHICS_WAIT: &str = "Waiting for its graphics to render. The link comes by itself.";

/// What a share put off says it waits for: a full disk by how much is missing, never as the connection (#270).
fn waits_for(kind: Option<crate::failure::Kind>, message: &str) -> String {
    use crate::failure::{wait_line, Kind};
    match kind {
        None => "Sharing ran into a problem Edit didn't recognise: it tries again by itself. The link comes once it's through.".to_owned(),
        Some(Kind::Room) => {
            let short = message.strip_prefix(EXPORT_FAILED).unwrap_or(message);
            wait_line(Kind::Room, short, None)
        }
        Some(kind @ (Kind::Signin | Kind::Encoder)) => wait_line(kind, message, None),
        Some(_) => "Waiting for the connection. The link comes by itself.".to_owned(),
    }
}

/// The share waiting on its graphics goes on as the last one lands, not at its next try.
fn wake_when_drawn(app: &Arc<App>, project: &str) {
    let (weak, project) = (Arc::downgrade(app), project.to_owned());
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let Some(app) = weak.upgrade() else { return };
            // Ended by its row moving on any way: crossed off, failed, or its next try begun.
            if share_job(&app, &project).is_none_or(|job| job.state != State::Waiting) {
                return;
            }
            if matches!(ready::unready(&app, &project, None).await, Ok(left) if left.is_empty()) {
                app.jobs
                    .wake_now(&share_key(&project), "its graphics are rendered");
                return;
            }
        }
    });
}

/// Runs a listed share from its last finished step to its end: published (done), failed (kept, said), waiting
/// (trouble that passes: it goes on by itself) or cancelled (crossed off).
async fn run_share(app: &Arc<App>, project: &str) -> Result<Published, String> {
    let key = share_key(project);
    let span = crate::trace::job(
        "share",
        "share",
        crate::trace::Options {
            key: Some(key.clone()),
            subject: Some(project.to_owned()),
            title: app.store.get(project).map(|live| live.project.name.clone()),
            ..crate::trace::Options::default()
        },
    );
    let ran = run_share_steps(app, project).await;
    let tell = |title: &str, detail: String| {
        let name = app.store.get(project).map_or_else(
            || "Untitled project".to_owned(),
            |live| live.project.name.clone(),
        );
        app.platform.window.notify(crate::window::Notice {
            key: format!("share:{project}:{}", now_ms()),
            title: title.into(),
            body: format!("{name}{detail}"),
            path: format!("/p/{project}"),
        });
    };
    match &ran {
        Ok(published) => {
            let failed = share_job(app, project).and_then(|job| {
                let failed = job.args.get("languageFailures")?.as_object()?;
                Some(
                    failed
                        .values()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("; "),
                )
            });
            let detail = match failed {
                Some(failed) => format!(" {}. {failed}", published.line()),
                None => format!(" {}", published.line()),
            };
            tell(SHARED, detail);
            span.end("ok", None)
        }
        Err(message) => {
            let cancelled = message == CANCELLED
                || message == EXPORT_CANCELLED
                || app.reviews.dropped.lock().contains(project);
            if cancelled {
                app.jobs.end(&key);
                span.end("cancelled", Some(message));
            } else {
                let failure = crate::failure::Failure::new(message.clone());
                let kind = crate::failure::surely(&failure);
                let person = message.starts_with("export the whole edit first")
                    || message.starts_with("that isn't one of this project's")
                    || message.starts_with("nothing shared yet")
                    || message.starts_with("the edit this share took is gone")
                    || message.starts_with(NO_SHARE_LANGUAGES)
                    || message.starts_with("no such project")
                    || message.starts_with("the review copy came out wrong");
                if !person && kind.is_none_or(crate::failure::waits_by_itself) {
                    let drawing = ready::still_rendering(message);
                    let line = if drawing {
                        GRAPHICS_WAIT.to_owned()
                    } else {
                        waits_for(kind, message)
                    };
                    app.jobs.wait(&key, &failure, Some(&line));
                    if drawing {
                        wake_when_drawn(app, project);
                    }
                    crate::diag::warn(
                        "review",
                        &format!("{project}: sharing waits: {message}; it goes on by itself"),
                    );
                } else {
                    app.jobs.settle(
                        &key,
                        State::Failed,
                        Some(message),
                        Some(crate::config::current_build()),
                    );
                }
                if share_job(app, project).is_some_and(|job| job.state == State::Failed) {
                    tell(
                        "Sharing stopped",
                        format!(": {}", crate::window::notices::line(message)),
                    );
                }
                span.fail(message);
            }
        }
    }
    app.reviews.sharing.lock().remove(project);
    app.reviews.dropped.lock().remove(project);
    app.reviews.stops.lock().remove(project);
    app.reviews.let_go(app, project, ran.is_ok());
    // A failed upload may be resumed after an update. Keep its exact edit
    // until publication, cancellation or the next request for this project.
    if !share_job(app, project).is_some_and(|job| job.live() || job.state == State::Failed) {
        let _ = std::fs::remove_file(snapshot_path(app, project));
    }
    let cancelled = matches!(&ran, Err(message) if message == EXPORT_CANCELLED);
    ran.map_err(|message| {
        if cancelled {
            EXPORT_CANCELLED.to_owned()
        } else {
            message
        }
    })
}

async fn run_share_steps(app: &Arc<App>, project: &str) -> Result<Published, String> {
    let first = args_of(app, project)?;
    let at = share_job(app, project)
        .and_then(|job| job.step)
        .unwrap_or_else(|| "sharing".to_owned());
    app.reviews.say(project, &at);
    if first.contains_key("export") && !first.contains_key("path") {
        let languages = languages_in(&first);
        let mut failed = first
            .get("languageFailures")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let already_failed = failed.len();
        // Each language brought up to date before the edit is taken: the edit taken is then every language's.
        for code in &languages {
            if first.contains_key("snapshot") || code == ORIGINAL {
                continue;
            }
            let name = crate::in_language::english_name(code);
            app.reviews
                .say(project, &format!("making the {name} version"));
            let made = until_cancelled(
                app,
                project,
                crate::languages::translate(app, project, code),
            )
            .await;
            if made.is_err() {
                crate::languages::told(app, project);
            }
            if let Err(why) = made? {
                failed.insert(code.clone(), json!(format!("{name}: {why}")));
            }
        }
        app.reviews.halted(project)?;
        if languages.iter().all(|code| failed.contains_key(code)) {
            let why = failed
                .values()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("; ");
            return Err(format!("{NO_SHARE_LANGUAGES} {why}"));
        }
        let first = if failed.len() > already_failed {
            let failed = Value::Object(failed);
            app.jobs
                .patch(&share_key(project), one("languageFailures", failed.clone()));
            let saved = args_of(app, project)?;
            if saved.get("languageFailures") != Some(&failed) {
                return Err("couldn't save which languages failed".to_owned());
            }
            saved
        } else {
            first
        };
        let path = export_step(app, project, &first).await?;
        app.reviews.halted(project)?;
        step(app, project, "review copy", one("path", json!(path)));
    }
    // Each other language exported from the same edit.
    let asked = args_of(app, project)?;
    for code in languages_in(&asked).into_iter().skip(1) {
        let args = args_of(app, project)?;
        let done = |name: &str| args.get(name).is_some_and(|kept| kept.get(&code).is_some());
        if done("inLanguages") || done("translated") || !args.contains_key("export") {
            continue;
        }
        let edit = kept_edit(app, project, &args)
            .ok_or_else(|| "the edit this share took is gone: share again".to_owned())?;
        app.reviews
            .say(project, &format!("exporting in {}", language_name(&code)));
        let (options, watermark) = export_asked(&args, &edit)?;
        let made = export_once(
            app,
            project,
            edit,
            options,
            Extra {
                share: true,
                watermark,
                language: Some(code.clone()),
                ..Extra::default()
            },
        )
        .await?;
        app.reviews.halted(project)?;
        let at = share_job(app, project)
            .and_then(|job| job.step)
            .unwrap_or_else(|| "review copy".to_owned());
        let kept = with_language(app, project, "inLanguages", &code, json!(made))?;
        step(app, project, &at, kept);
    }
    publish_steps(app, project).await
}

fn snapshot_path(app: &App, project: &str) -> PathBuf {
    let jobs = app.store.home().join("jobs");
    jobs.join(format!("share-{project}.json"))
}

/// The edit a share took, as it kept it.
fn kept_edit(app: &App, project: &str, args: &Map<String, Value>) -> Option<Project> {
    let own = snapshot_path(app, project);
    args.get("snapshot")
        .and_then(Value::as_str)
        .filter(|path| Path::new(path) == own)
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<Project>(&bytes).ok())
}

/// The settings and watermark a share's exports of `edit` are made with: what was asked, the review preset decisive.
/// A span it doesn't name is the whole edit: its in and out points are an export's to follow, never a review's, whose
/// file was made without its opening and then refused for not being whole (#268).
fn export_asked(
    args: &Map<String, Value>,
    edit: &Project,
) -> Result<(edit_engine::export::ExportOptions, Option<String>), String> {
    let export = args.get("export").cloned().unwrap_or_else(|| json!({}));
    let mut asked = export
        .get("options")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (name, value) in REVIEW_EXPORT {
        asked.insert(name.to_owned(), json!(value));
    }
    asked.insert("loudness".to_owned(), json!(REVIEW_LOUDNESS));
    let mut options = exports::options_of(Some(&Value::Object(asked)))?;
    options.range.get_or_insert([0, edit.duration()]);
    Ok((options, text_of(&export, "watermark").map(str::to_owned)))
}

/// How the project's next share exports it, as the Share button asks (ShareDialog.tsx): the settings it was last shared
/// with, its whole length, its script's chapters and its watermark.
pub(crate) async fn next_export(
    app: &App,
    project: &Project,
) -> Result<(edit_engine::export::ExportOptions, Option<String>), String> {
    let state = read(app);
    let mut asked = state
        .get("shareOptions")
        .and_then(|all| all.get(&project.id))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    asked.insert("chapters".to_owned(), json!(crate::chapters::of(project)));
    let mut export = Map::new();
    export.insert("options".to_owned(), Value::Object(asked));
    if let Some(mark) = next_watermark(app, project, &state).await {
        export.insert("watermark".to_owned(), json!(mark));
    }
    let args = one("export", Value::Object(export));
    export_asked(&args, project)
}

/// The review copy of an export made ahead (exports/ahead.rs), at `copy`: false when it isn't one made of pieces.
pub(crate) fn copy_ahead(
    folder: &Path,
    exported: &Path,
    copy: &Path,
    stop: &Arc<AtomicBool>,
) -> Result<bool, String> {
    let stop = Arc::new(Stop {
        flag: Arc::clone(stop),
        notify: Notify::default(),
    });
    let runtime = tokio::runtime::Handle::try_current().map_err(|error| error.to_string())?;
    runtime.block_on(copy::pieces(folder, exported, copy, &stop, None))
}

/// An edit made ahead (exports/ahead.rs) readied as its next share would, up to the link: its copy checked against its
/// export, its waveform read, and both files up where that share looks for them, the copy first. `files` are the
/// export, the copy, and where the waveform goes; `keep` hears each step done, so what's cut short is carried on.
pub(crate) async fn send_ahead(
    app: &Arc<App>,
    edit: &Project,
    files: [&Path; 3],
    stop: &Arc<AtomicBool>,
    sent: &mut exports::ahead::Sent,
    keep: &mut (dyn FnMut(&exports::ahead::Sent) -> Result<(), String> + Send),
) -> Result<(), String> {
    let [exported, copy, waveform] = files;
    if !sent.checked {
        let stop = Arc::new(Stop {
            flag: Arc::clone(stop),
            notify: Notify::default(),
        });
        let lengths = lengths_of(exported).await;
        let wrong = review_copy_problem(copy, &lengths, edit.fps(), &stop).await;
        if stop.flag.load(Ordering::Acquire) {
            return Err(CANCELLED.to_owned());
        }
        if let Some(why) = wrong {
            let _ = std::fs::remove_file(copy);
            return Err(format!("its review copy: {why}"));
        }
        if let Ok(peaks) = peaks_of(copy, &stop).await {
            crate::files::write_atomic(waveform, &peaks).map_err(|error| error.to_string())?;
        }
        sent.checked = true;
        keep(sent)?;
    }
    if !app.cloud.enabled() {
        return Ok(());
    }
    let primary = in_language(edit, ORIGINAL);
    let made = made_of(&exports::timeline_hash(&primary), true, primary.duration());
    let (_, prefix, assets) = folders_of(&edit.id, &made, None, false, "");
    let full = full_key_of(&assets, &exported.to_string_lossy());
    for (file, key) in [(copy, format!("{prefix}/video.mp4")), (exported, full)] {
        if sent.up.contains(&key) {
            continue;
        }
        if !sent.begun.contains(&key) {
            sent.begun.push(key.clone());
            keep(sent)?;
        }
        app.cloud
            .upload_behind(file, &key, None, Some(stop.as_ref()))
            .await
            .map_err(|error| error.to_string())?;
        sent.up.push(key);
        keep(sent)?;
    }
    Ok(())
}

// A whole render of this timeline must never stand in for an opening after a restart.
fn same_span(record: &ExportRecord, plan: &edit_engine::export::Plan) -> bool {
    record.start.unwrap_or(0) == plan.start && record.frames == plan.end - plan.start
}

/// The share's export: one already made of the same edit since the share began, else exported now (followed when
/// one of the same picture is already running).
async fn export_step(
    app: &Arc<App>,
    project: &str,
    args: &Map<String, Value>,
) -> Result<String, String> {
    let home = app.store.home().to_path_buf();
    let snapshot_path = snapshot_path(app, project);
    let own = languages_in(args)
        .into_iter()
        .next()
        .unwrap_or_else(|| ORIGINAL.to_owned());
    let edit = match kept_edit(app, project, args) {
        Some(edit) => {
            // Carried on: an export of this edit that finished after the share began is it.
            let began = share_job(app, project).map_or_else(now_ms, |job| job.started_ms);
            let primary = in_language(&edit, &own);
            let timeline = exports::timeline_hash(&primary);
            let (options, _) = export_asked(args, &edit)?;
            let plan = edit_engine::export::plan(&options, &primary, true)?;
            let made = app
                .exports
                .list(&home, project)
                .into_iter()
                .find(|(record, missing)| {
                    same_span(record, &plan)
                        && !missing
                        && record.timeline.as_deref() == Some(timeline.as_str())
                        && record.language.as_deref().unwrap_or(ORIGINAL) == own
                        && record.finished_ms >= began
                });
            if let Some((made, _)) = made {
                crate::diag::info(
                    "review",
                    &format!(
                        "{}: its share's export finished before the restart ({}); sharing it",
                        edit.name, made.name
                    ),
                );
                return Ok(made.path);
            }
            edit
        }
        None if args.contains_key("snapshot") => {
            return Err("the edit this share took is gone: share again".into());
        }
        None => {
            // Never a clear picture where a graphic is, or a slowed shot half smoothed.
            let stop = app.reviews.stop_of(project);
            if !ready::unready(app, project, None).await?.is_empty() {
                app.reviews.say(project, "waiting for its graphics");
                let drawn =
                    ready::renders(app, project, None, ready::MOST, Some(stop.flag.as_ref())).await;
                app.reviews.halted(project)?;
                drawn?;
            }
            app.reviews.say(project, "waiting for slowed shots");
            let swapped =
                ready::smoothing(app, project, ready::MOST, Some(stop.flag.as_ref())).await;
            app.reviews.halted(project)?;
            swapped?;
            let Some(live) = app.store.get(project) else {
                return Err("no such project".to_owned());
            };
            if args
                .get("inspected")
                .and_then(Value::as_u64)
                .is_some_and(|hash| hash != crate::wyhash::hash(live.json.as_bytes()))
            {
                if let Some(Sharing::Check { message, .. }) =
                    inspection(app, &live, None, None).await?
                {
                    return Err(format!(
                        "The edit changed before export. Check the new cut and share again.\
{message}"
                    ));
                }
                app.reviews.halted(project)?;
            }
            let edit = (*live.project).clone();
            let _ = std::fs::create_dir_all(home.join("jobs"));
            let text = serde_json::to_vec(&edit).map_err(|error| error.to_string())?;
            write_atomic(&snapshot_path, &text).map_err(|error| error.to_string())?;
            let mut taken = Map::new();
            taken.insert(
                "snapshot".to_owned(),
                json!(snapshot_path.to_string_lossy()),
            );
            taken.insert("takenAt".to_owned(), json!(now_ms()));
            step(app, project, "exporting", taken);
            edit
        }
    };
    app.reviews.say(project, "exporting");
    let (options, watermark) = export_asked(args, &edit)?;
    let mark = match &watermark {
        Some(mark) => Some(exports::resolve_mark(app, mark).await?),
        None => None,
    };
    let language = Some(own.clone()).filter(|own| own != ORIGINAL);
    let (looking, edit_now, options_now) = (Arc::clone(app), edit.clone(), options.clone());
    let made = tokio::task::spawn_blocking(move || {
        exports::already_made(
            &looking,
            &edit_now,
            &options_now,
            language.as_deref(),
            mark.as_ref(),
        )
    })
    .await
    .map_err(|error| error.to_string())?;
    if let Some(made) = made {
        crate::diag::info(
            "review",
            &format!(
                "{}: {} is this very edit exported the same way: sharing it",
                edit.name, made.name
            ),
        );
        return Ok(made.path);
    }
    let extra = Extra {
        share: true,
        replace: args.get("replace") == Some(&Value::Bool(true)),
        watermark,
        language: Some(own).filter(|own| own != ORIGINAL),
        ..Extra::default()
    };
    export_once(app, project, edit, options, extra).await
}

/// Exports `edit` for a share; the file it made. An export of the project already running is waited out first.
async fn export_once(
    app: &Arc<App>,
    project: &str,
    mut edit: Project,
    options: edit_engine::export::ExportOptions,
    extra: Extra,
) -> Result<String, String> {
    let copies = |edit: &Project| {
        edit.media
            .iter()
            .filter(|media| media.cloud.is_some())
            .count()
    };
    let before = copies(&edit);
    let ready = until_cancelled(
        app,
        project,
        crate::cloud_media::recover::wait(
            app,
            &mut edit,
            false,
            || false,
            |line| {
                app.reviews.say(project, line);
                app.jobs.queued(&share_key(project), line, Map::new());
            },
        ),
    )
    .await?;
    if !ready {
        return Err("Edit is stopping before the footage arrived".to_owned());
    }
    app.reviews.halted(project)?;
    if copies(&edit) != before {
        let path = snapshot_path(app, project);
        edit = tokio::task::spawn_blocking(move || {
            let text = serde_json::to_vec(&edit).map_err(|error| error.to_string())?;
            write_atomic(&path, &text).map_err(|error| error.to_string())?;
            Ok::<_, String>(edit)
        })
        .await
        .map_err(|error| error.to_string())??;
        step(app, project, "exporting", Map::new());
    }
    let began = Instant::now();
    let mut silent = 0;
    loop {
        app.reviews.halted(project)?;
        let mut events = app.store.events.subscribe();
        if app.exports.running_for(project).is_some() {
            if began.elapsed() > Duration::from_millis(BUSY_EXPORT_MS) {
                return Err(
                    "this project's other export ran for three hours without ending".to_owned(),
                );
            }
            app.reviews
                .say(project, "waiting for this project's other export");
            let _ = export_end(app, project, &mut events).await;
            continue;
        }
        let mark = match &extra.watermark {
            Some(mark) => Some(exports::resolve_mark(app, mark).await?),
            None => None,
        };
        let output = crate::export_folder::default_export_path(app.store.home(), &edit);
        let output = path_in(&output.to_string_lossy(), extra.language.as_deref());
        let code = extra
            .language
            .clone()
            .unwrap_or_else(|| ORIGINAL.to_owned());
        let ahead = begin_ahead(app, project, &edit, &code, &options, &output).ok();
        let ended = |file: Option<&Path>| match ahead {
            None => {}
            Some(ahead) if file.is_none() => ahead.drop_it(app),
            Some(ahead) => {
                ahead.exported(file);
                let named = (project.to_owned(), code);
                if let Some(old) = app.reviews.ahead.lock().insert(named, ahead) {
                    old.drop_it(app);
                }
            }
        };
        let extra = extra.clone();
        let (starting, edit_now, options_now) = (Arc::clone(app), edit.clone(), options.clone());
        let started = tokio::task::spawn_blocking(move || {
            exports::start(
                &starting,
                edit_now,
                options_now,
                Path::new(&output),
                extra,
                mark,
            )
        })
        .await
        .map_err(|error| error.to_string())?;
        if let Err(error) = started {
            ended(None);
            if app.exports.running_for(project).is_some() {
                continue;
            }
            return Err(error);
        }
        let end = export_end(app, project, &mut events).await;
        ended(match &end {
            Ended::File(path) => Some(Path::new(path)),
            _ => None,
        });
        match end {
            Ended::File(path) => return Ok(path),
            Ended::Failed(why) => {
                if why == EXPORT_CANCELLED || app.reviews.dropped.lock().contains(project) {
                    return Err(if why == EXPORT_CANCELLED {
                        why
                    } else {
                        CANCELLED.to_owned()
                    });
                }
                return Err(why);
            }
            Ended::Silent => {
                silent += 1;
                if silent >= 2 {
                    return Err(
                        "the export stopped without saying how, twice; share again".to_owned()
                    );
                }
                crate::diag::warn(
                    "review",
                    &format!("{project}: the export ended without saying how; exporting again"),
                );
            }
        }
    }
}

enum Ended {
    File(String),
    Failed(String),
    Silent,
}

/// How the project's running export ends: its `export` events, and a look now and then that it still runs.
async fn export_end(
    app: &App,
    project: &str,
    events: &mut tokio::sync::broadcast::Receiver<Arc<crate::events::Event>>,
) -> Ended {
    let every = Duration::from_millis(app.reviews.timing.read().export_look_ms.max(50));
    let stop = app.reviews.stop_of(project);
    loop {
        let look = tokio::time::sleep(every);
        tokio::pin!(look);
        let stopped = stop.notify.notified();
        tokio::pin!(stopped);
        tokio::select! {
            got = events.recv() => {
                let event = match got {
                    Ok(event) => event,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return Ended::Silent,
                };
                let Ok(value) = serde_json::from_str::<Value>(&event.text) else { continue };
                if text_of(&value, "type") != Some("export") || text_of(&value, "id") != Some(project) {
                    continue;
                }
                app.reviews.export_status(project,&value);
                match text_of(&value, "state") {
                    Some("running") => app.jobs.beat(&share_key(project)),
                    Some("done") => {
                        if let Some(path) = text_of(&value, "path") {
                            return Ended::File(path.to_owned());
                        }
                    }
                    Some("cancelled") => return Ended::Failed(EXPORT_CANCELLED.to_owned()),
                    Some("failed") => {
                        return Ended::Failed(format!(
                            "{EXPORT_FAILED}{}",
                            text_of(&value, "error").unwrap_or("see the log")
                        ))
                    }
                    _ => {}
                }
            }
            () = &mut look => {
                if app.exports.running_for(project).is_none() {
                    // Its end came between the look and the event: the registry says how.
                    if let Some(now) = app.exports.now(project) {
                        match now.state {
                            "done" if !now.path.is_empty() => return Ended::File(now.path),
                            "cancelled" => return Ended::Failed(EXPORT_CANCELLED.to_owned()),
                            "failed" => return Ended::Failed(format!("{EXPORT_FAILED}{}", now.error.unwrap_or_else(|| "see the log".to_owned()))),
                            _ => {}
                        }
                    }
                    return Ended::Silent;
                }
            }
            () = &mut stopped => {
                if stop.flag.load(Ordering::Acquire) {
                    return Ended::Failed(CANCELLED.to_owned());
                }
            }
        }
    }
}

/// Where a version's files go: its own folder by the edit it's made of, or the version's that it goes over (`latest`),
/// where what isn't the link's video and poster goes in the share's own (`share`), to change over at once.
fn folders_of(
    project: &str,
    made_of: &str,
    latest: Option<&Value>,
    replace: bool,
    share: &str,
) -> (String, String, String) {
    let timeline = latest
        .and_then(|latest| text_of(latest, "timeline"))
        .unwrap_or(made_of)
        .to_owned();
    let prefix = format!("edit/reviews/{project}/{timeline}");
    let assets = if replace && !share.is_empty() {
        format!("{prefix}/{share}")
    } else {
        prefix.clone()
    };
    (timeline, prefix, assets)
}

/// The edit an export is of, as its review's files are named.
fn made_of(timeline: &str, whole: bool, frames: i64) -> String {
    if whole {
        timeline.to_owned()
    } else {
        format!("{timeline}-opening-{frames}")
    }
}

/// The review copy of `edit` in another language, by the edit in the language: one made again under an unchanged edit
/// never goes up as its old copy.
fn language_base(edit: &Project, code: &str) -> String {
    format!("{}-{code}", exports::timeline_hash(edit))
}

/// Starts what a share makes and sends while its export of `edit` in `code` renders.
fn begin_ahead(
    app: &Arc<App>,
    project: &str,
    edit: &Project,
    code: &str,
    options: &edit_engine::export::ExportOptions,
    output: &str,
) -> Result<ahead::Ahead, String> {
    let args = args_of(app, project)?;
    let own = languages_in(&args)
        .into_iter()
        .next()
        .unwrap_or_else(|| ORIGINAL.to_owned());
    let primary = in_language(edit, &own);
    let plan = edit_engine::export::plan(options, &primary, true)?;
    let whole = plan.start == 0 && plan.end == primary.duration();
    let made = made_of(
        &exports::timeline_hash(&primary),
        whole,
        plan.end - plan.start,
    );
    let replace = args.get("replace") == Some(&Value::Bool(true));
    let latest = replace.then(|| newest_version(app, project)).flatten();
    let share = args.get("id").and_then(Value::as_str).unwrap_or_default();
    let (_, prefix, assets) = folders_of(project, &made, latest.as_ref(), replace, share);
    let work = app.store.home().join("cache").join("reviews").join(project);
    std::fs::create_dir_all(&work).map_err(|error| error.to_string())?;
    let (copy, video, beside) = if code == own {
        (made, format!("{prefix}/video.mp4"), assets)
    } else {
        let beside = format!("{assets}/{code}");
        (
            language_base(&in_language(edit, code), code),
            format!("{beside}/video.mp4"),
            beside,
        )
    };
    let copy = work.join(format!("{copy}.mp4"));
    // One made for an earlier try of this share is checked and sent as it is.
    if copy.exists() {
        return Err("the review copy is there already".to_owned());
    }
    Ok(ahead::Ahead::begin(
        app,
        project,
        exports::chunk_folder(&app.store.cache_dir(), project),
        copy,
        ahead::Keys {
            video,
            full: full_key_of(&beside, output),
        },
        app.reviews.stop_of(project),
    ))
}

/// What a share's export in `code` got ready beside it: waits for the copy, and keeps the full-quality file's parts for
/// the upload behind the link. The parts of the copy that are up.
async fn ready_ahead(
    app: &Arc<App>,
    project: &str,
    code: &str,
) -> Result<Option<crate::cloud::growing::Growing>, String> {
    let named = (project.to_owned(), code.to_owned());
    // Ends with the copy, whose tool has its own limit, or the share's Cancel.
    loop {
        match app.reviews.ahead.lock().get(&named) {
            None => return Ok(None),
            Some(ahead) if ahead.made() => break,
            Some(_) => {}
        }
        app.reviews.halted(project)?;
        app.jobs.beat(&share_key(project));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let ahead = app.reviews.ahead.lock().remove(&named);
    let Some(ahead) = ahead else { return Ok(None) };
    let sent = ahead.finish().await;
    if let Some(full) = sent.full {
        app.reviews.fulls.lock().insert(full.key.clone(), full);
    }
    Ok(sent.video)
}

/// Ends the head start of the copy's upload on the finished copy: what's left goes up as any file does.
async fn settle_copy(
    app: &Arc<App>,
    sent: Option<crate::cloud::growing::Growing>,
    copy: &Path,
    key: &str,
) {
    let Some(sent) = sent else { return };
    if sent.key != key {
        app.cloud.let_go(&sent);
        return;
    }
    let parts = sent.parts();
    match app.cloud.settle(sent, copy).await {
        Ok(up) => crate::diag::info(
            "review",
            &format!(
                "{key}: {:.0} MB of it went up while it was made ({parts} parts)",
                up as f64 / 1e6
            ),
        ),
        Err(error) => crate::diag::warn("review", &format!("{key}: sending it whole: {error}")),
    }
}

/// Where a version's full-quality file goes: beside its review copy, the export's own extension.
pub fn full_key_of(prefix: &str, export_path: &str) -> String {
    let ext = Path::new(export_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|ext| matches!(ext.as_str(), "mp4" | "mov" | "m4v"))
        .unwrap_or_else(|| "mp4".to_owned());
    format!("{prefix}/full.{ext}")
}

/// The second a poster is taken at: the first of the opening minute and a half showing footage (no graphic over it).
pub fn poster_second(project: &Project, seconds: f64) -> f64 {
    let fps = project.fps();
    let graphic = regex::Regex::new(
        r"(?i)cut-in|desktop|board|map|card|title|file viewer|charges|disclaimer",
    )
    .ok();
    let mut at = 2.0;
    while at < seconds.min(90.0) {
        let frame = (at * fps).round() as i64;
        let on: Vec<_> = project
            .clips
            .iter()
            .filter(|clip| clip.contains(frame))
            .collect();
        let blurred = on.iter().any(|clip| {
            matches!(&clip.content, ClipContent::Adjustment { blur, .. } if blur.radius > 0.0)
        });
        let covered = on.iter().any(|clip| {
            matches!(clip.content, ClipContent::Solid { .. })
                || graphic
                    .as_ref()
                    .zip(clip.name.as_deref())
                    .is_some_and(|(graphic, name)| graphic.is_match(name))
        });
        let footage = on.iter().any(|clip| match &clip.content {
            ClipContent::Video { media, .. } => project
                .media(media)
                .is_some_and(|one| one.kind == edit_core::MediaKind::Video),
            _ => false,
        });
        if !blurred && !covered && footage {
            return at;
        }
        at += 1.0;
    }
    5f64.min(seconds / 2.0)
}

/// The share's steps after its export: the review copy and its check, the upload, the publish.
async fn publish_steps(app: &Arc<App>, project: &str) -> Result<Published, String> {
    let home = app.store.home().to_path_buf();
    let args = args_of(app, project)?;
    if let Some(published) = args.get("published") {
        return Ok(Published {
            url: text_of(published, "url").unwrap_or_default().to_owned(),
            version: published
                .get("version")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            replaced: published.get("replaced") == Some(&Value::Bool(true)),
            unchanged: published.get("unchanged") == Some(&Value::Bool(true)),
        });
    }
    let resumed = share_job(app, project).is_some_and(|job| job.attempts > 0);
    let Some(live) = app.store.get(project) else {
        return Err("no such project".to_owned());
    };
    let path = text_of(&Value::Object(args.clone()), "path").map(str::to_owned);
    let listed = app.exports.list(&home, project);
    let languages = languages_in(&args);
    let own = languages.first().cloned().unwrap_or_default();
    let others: Vec<String> = languages.into_iter().skip(1).collect();
    // The review the version goes on: another project's when it's shared into one, else its own.
    let source = args
        .get("into")
        .and_then(Value::as_str)
        .unwrap_or(project)
        .to_owned();
    let Some(chosen) = shareable(&listed, path.as_deref(), &own).or_else(|| {
        // An archived export (its file in the cloud only) is fetched back below.
        listed
            .iter()
            .map(|(record, _)| record)
            .find(|record| {
                record.cloud_key.is_some()
                    && record.language.as_deref().unwrap_or(ORIGINAL) == own
                    && path.as_deref().is_none_or(|path| record.path == path)
                    && (record.whole || record.start == Some(0))
            })
            .cloned()
    }) else {
        return Err(if path.is_none() {
            "export the whole edit first: a review shares an export".to_owned()
        } else {
            "that isn't one of this project's whole exports or an export of its opening".to_owned()
        });
    };
    let mut replace = args.get("replace") == Some(&Value::Bool(true));
    let uploaded = args.get("uploaded") == Some(&Value::Bool(true));
    // A version is gone over only while no one has a note on it: asked again with the notes heard now.
    if replace && !uploaded {
        let unheard = poll(app).await.err();
        if unheard.is_some() || !next_share(app, project).1 {
            replace = false;
            let at = share_job(app, project)
                .and_then(|job| job.step)
                .unwrap_or_else(|| "review copy".to_owned());
            step(app, project, &at, one("replace", json!(false)));
            crate::diag::info(
                "review",
                &match unheard {
                    Some(why) => format!(
                        "{}: the notes couldn't be heard before replacing a version ({why}), so this goes up as the next one",
                        live.project.name
                    ),
                    None => format!(
                        "{}: a note came in on the latest version, so this goes up as the next one instead of replacing it",
                        live.project.name
                    ),
                },
            );
        }
    }
    let latest = if replace {
        newest_version(app, project)
    } else {
        None
    };
    if replace && latest.is_none() {
        return Err("nothing shared yet to replace".to_owned());
    }
    // The project can change while it renders. Every review asset describes the same snapshot.
    let edit = match kept_edit(app, project, &args) {
        Some(edit) => edit,
        // Older builds discarded the snapshot on upload failure. A retry
        // may still use the live edit if its hash matches the recorded file.
        None if args.contains_key("snapshot")
            && chosen.timeline.as_deref()
                != Some(exports::timeline_hash(&in_language(&live.project, &own)).as_str()) =>
        {
            return Err("the edit this share took is gone: share again".into());
        }
        None => (*live.project).clone(),
    };
    let mut primary = in_language(&edit, &own);
    let exported_timeline = chosen
        .timeline
        .clone()
        .unwrap_or_else(|| exports::timeline_hash(&primary));
    // A pre-rendered file can predate the live project. Never describe an
    // old export with today's dialogue, blur names or newly added scenes.
    if !args.contains_key("snapshot")
        && chosen.timeline.as_deref() != Some(exports::timeline_hash(&primary).as_str())
    {
        primary.clips.clear();
        primary.script = None;
    }
    let made_of = made_of(&exported_timeline, chosen.whole, chosen.frames);
    let mut clips: Value = std::fs::read(exports::map_file(&home, &exported_timeline))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter(Value::is_array)
        .unwrap_or_else(|| {
            json!(exports::clip_map(&primary)
                .into_iter()
                .map(|(id, start, duration)| json!([id, start, duration]))
                .collect::<Vec<_>>())
        });
    limit_review(&mut primary, &mut clips, chosen.frames);
    let fps = primary.fps();
    let work = home.join("cache").join("reviews").join(project);
    std::fs::create_dir_all(&work).map_err(|error| error.to_string())?;
    let copy = work.join(format!("{made_of}.mp4"));
    let poster = work.join(format!("{made_of}.jpg"));
    let stop = app.reviews.stop_of(project);
    // The review link keeps its video and poster keys. Everything referenced
    // through metadata can change atomically, including same-size downloads.
    let share_id = args.get("id").and_then(Value::as_str).unwrap_or_default();
    let (timeline, prefix, assets) =
        folders_of(project, &made_of, latest.as_ref(), replace, share_id);
    let full_key = full_key_of(&assets, &chosen.path);
    let seconds = chosen.frames as f64 / fps;
    let exported = PathBuf::from(&chosen.path);
    crate::drives::require(&exported).await?;
    let sent = ready_ahead(app, project, &own).await?;
    let made = copy.exists() && poster.exists();
    if !(args.get("checked") == Some(&Value::Bool(true)) && made) {
        app.reviews.say(project, "making the review copy");
        let mut reset = Map::new();
        reset.insert("checked".to_owned(), json!(false));
        reset.insert("uploaded".to_owned(), json!(false));
        step(app, project, "review copy", reset);
        if !exported.exists() {
            app.reviews
                .say(project, "fetching the export back from the cloud");
            fetch_back(app, project, &chosen).await?;
            app.reviews.say(project, "making the review copy");
        }
        let copying = std::time::Instant::now();
        good_copy(app, project, None, &exported, &copy, fps, &stop).await?;
        poster_of(&primary, seconds, &exported, &poster, &stop).await?;
        app.reviews.halted(project)?;
        crate::export_speeds::note_copy(&home, seconds, copying.elapsed().as_secs_f64());
        step(app, project, "uploading", one("checked", json!(true)));
    }
    // Prepare the description and other languages before touching the live
    // video and poster. A transcript or translation failure leaves them intact.
    app.reviews.say(project, "describing it");
    let describing = std::time::Instant::now();
    let mut extra = describe(app, &primary, &exported, &copy, &assets, &clips, &stop).await?;
    // One for every language: they share the version's timeline.
    if let Some(body) = timeline::file(&primary) {
        let key = format!("{assets}/timeline.json");
        match app.cloud.upload_bytes(body, &key).await {
            Ok(()) => {
                extra.insert("timelineKey".to_owned(), json!(key));
            }
            // The page draws the footage's cuts without it.
            Err(error) => crate::diag::warn("review", &format!("the timeline: {error}")),
        }
    }
    app.reviews.halted(project)?;
    let described = describing.elapsed();
    // Each other language's files, beside the version's own.
    let mut entries = vec![json!({ "code": own, "original": true })];
    let mut fulls = Vec::new();
    for code in &others {
        let (path, entry) = language_up(app, project, &edit, code, &assets, &work, &stop).await?;
        fulls.push(Full {
            language: Some(code.clone()),
            name: format!("{} ({})", live.project.name, language_name(code)),
            key: full_key_of(&format!("{assets}/{code}"), &path),
            path,
        });
        entries.push(entry);
    }
    if others.is_empty() && !args.contains_key("languageFailures") {
        entries.clear();
    }
    if args_of(app, project)?.get("uploaded") != Some(&Value::Bool(true)) {
        app.reviews.say(project, "uploading");
        step(app, project, "uploading", Map::new());
        app.reviews.halted(project)?;
        let video_key = format!("{prefix}/video.mp4");
        settle_copy(app, sent, &copy, &video_key).await;
        let ahead = exports::ahead::is_up(app, project, &exported, &copy, &video_key).await;
        // Its full quality too, part sent when Share was pressed, goes on from there once the version is up.
        exports::ahead::is_up(app, project, &exported, &exported, &full_key).await;
        if !((ahead || resumed && !replace) && already_up(app, &video_key, &copy).await) {
            let sample = Arc::new(parking_lot::Mutex::new(
                crate::export_speeds::Upload::default(),
            ));
            let measuring = sample.clone();
            let (reviews_app, id, key) =
                (Arc::downgrade(app), project.to_owned(), share_key(project));
            let report: crate::cloud::Report = Arc::new(move |done, total| {
                if let Some(app) = reviews_app.upgrade() {
                    measuring.lock().tick(done, total);
                    app.waits.note_upload(&key, done, total);
                    if total > 0 && !app.reviews.dropped.lock().contains(&id) {
                        app.reviews.say(
                            &id,
                            &format!(
                                "uploading {}%",
                                (done as f64 / total as f64 * 100.0).round()
                            ),
                        );
                    }
                    app.jobs.beat(&key);
                }
            });
            let sent = app
                .cloud
                .upload_file(&copy, &video_key, Some(report), Some(stop.flag.as_ref()))
                .await;
            app.waits.clear_upload(&share_key(project));
            sent.map_err(|error| stopped_or(&stop, error.to_string()))?;
            sample.lock().finished(&home);
        }
        app.reviews.halted(project)?;
        let poster_key = format!("{prefix}/poster.jpg");
        if !(resumed && !replace && already_up(app, &poster_key, &poster).await) {
            app.cloud
                .upload_file(&poster, &poster_key, None, Some(stop.flag.as_ref()))
                .await
                .map_err(|error| stopped_or(&stop, error.to_string()))?;
        }
        app.reviews.halted(project)?;
        step(app, project, "publishing", one("uploaded", json!(true)));
    }
    let publishing = std::time::Instant::now();
    let duration_ms = (chosen.frames as f64 / fps * 1000.0).round() as i64;
    // When the video's edit was taken: as the share noted it, else now when the export is the edit as it is now, else
    // unknown, and no note is marked by it.
    let carries = args
        .get("takenAt")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| {
            if chosen.timeline.as_deref() == Some(exports::timeline_hash(&live.project).as_str()) {
                now_ms()
            } else {
                0
            }
        });
    let hand = Hand {
        project: project.to_owned(),
        source: source.clone(),
        full: Full {
            language: None,
            name: live.project.name.clone(),
            path: chosen.path.clone(),
            key: full_key.clone(),
        },
        others: fulls,
        copy: copy.clone(),
        carries,
    };
    if let Some(latest) = latest {
        let n = n_of(&latest);
        let replaced_at = now_ms();
        app.reviews.say(project, "publishing");
        let mut meta = extra.clone();
        // setMeta merges. A silent or fully censored replacement must lose the old words.
        for field in [
            "transcriptKey",
            "waveformKey",
            "timelineKey",
            "fullKey",
            "fullUpload",
        ] {
            meta.entry(field).or_insert(Value::Null);
        }
        meta.insert("downloadFolder".into(), json!(assets));
        meta.insert("fps".to_owned(), json!(fps));
        meta.insert("durationMs".to_owned(), json!(duration_ms));
        meta.insert("timeline".to_owned(), json!(timeline));
        meta.insert("share".to_owned(), json!(share_id));
        meta.insert("replacedAt".to_owned(), json!(replaced_at));
        meta.insert("languages".to_owned(), json!(entries));
        app.cloud
            .mutation(
                "reviews:setMeta",
                &json!({ "sourceId": project, "version": n, "meta": meta }),
            )
            .await
            .map_err(|error| error.message())?;
        crate::export_speeds::note_publish(
            &home,
            seconds,
            (described + publishing.elapsed()).as_secs_f64(),
        );
        let url = try_update(app, |state| {
            let shared = state
                .get_mut("shared")
                .and_then(|shared| shared.get_mut(project));
            let url = shared
                .as_ref()
                .and_then(|shared| text_of(shared, "url"))
                .unwrap_or_default()
                .to_owned();
            if let Some(version) = shared
                .and_then(|shared| shared.get_mut("versions"))
                .and_then(Value::as_array_mut)
                .and_then(|versions| versions.iter_mut().find(|one| n_of(one) == n))
                .and_then(Value::as_object_mut)
            {
                version.insert("path".to_owned(), json!(chosen.path));
                version.insert("clips".to_owned(), clips.clone());
                version.insert("fps".to_owned(), json!(fps));
                version.insert("durationMs".to_owned(), json!(duration_ms));
                version.insert("made".to_owned(), json!(made_of));
                version.insert("replacedAt".to_owned(), json!(replaced_at));
            }
            url
        })
        .map_err(|error| {
            format!("The review was updated, but Edit couldn't save its link here. {error}")
        })?;
        app.reviews.halted(project)?;
        crate::diag::info(
            "review",
            &format!(
                "{}: v{n} replaced in place with {} at {url} (no notes on it: same number, a new video)",
                live.project.name, chosen.name
            ),
        );
        return Ok(published(app, &hand, n, &url, false, true));
    }
    let before = if resumed {
        published_before(app, &source, share_id).await
    } else {
        None
    };
    app.reviews.say(project, "publishing");
    let (review_id, url, version) = match before {
        Some(before) => {
            crate::diag::info(
                "review",
                &format!(
                    "{}: v{} was published before the restart; not again",
                    live.project.name, before.2
                ),
            );
            before
        }
        None => {
            let mut meta = extra;
            meta.insert("downloadFolder".to_owned(), json!(assets));
            meta.insert("fps".to_owned(), json!(fps));
            meta.insert("durationMs".to_owned(), json!(duration_ms));
            meta.insert("timeline".to_owned(), json!(timeline));
            meta.insert("share".to_owned(), json!(share_id));
            if !entries.is_empty() {
                meta.insert("languages".to_owned(), json!(entries));
            }
            let answer = app
                .cloud
                .mutation(
                    "reviews:publish",
                    &json!({
                        "sourceId": source,
                        "title": live.project.name,
                        "kind": "video",
                        "key": format!("{prefix}/video.mp4"),
                        "meta": meta,
                        "posterKey": format!("{prefix}/poster.jpg"),
                        "by": app.machine,
                    }),
                )
                .await
                .map_err(|error| error.message())?;
            crate::export_speeds::note_publish(
                &home,
                seconds,
                (described + publishing.elapsed()).as_secs_f64(),
            );
            let (Some(review_id), Some(url), Some(version)) = (
                text_of(&answer, "reviewId"),
                text_of(&answer, "url"),
                answer.get("version").and_then(Value::as_i64),
            ) else {
                return Err("the cloud didn't say which review it published to".to_owned());
            };
            (review_id.to_owned(), url.to_owned(), version)
        }
    };
    let unchanged = versions_of(shared_of(&read(app), &source))
        .iter()
        .any(|one| n_of(one) == version);
    update(app, |state| {
        let shared = state.entry("shared").or_insert_with(|| json!({}));
        let Some(shared) = shared.as_object_mut() else {
            return;
        };
        let was = shared.get(&source);
        let mut versions: Vec<Value> = match was {
            Some(was) if text_of(was, "reviewId") == Some(review_id.as_str()) => {
                versions_of(Some(was))
            }
            _ => Vec::new(),
        };
        versions.retain(|one| n_of(one) != version);
        versions.push(json!({
            "n": version,
            "exportProject":project,
            "timeline": timeline,
            "made": made_of,
            "path": chosen.path,
            "fps": fps,
            "durationMs": duration_ms,
            "clips": clips,
        }));
        let mut entry = json!({ "reviewId": review_id, "url": url, "versions": versions });
        if let Some(approved) = was.and_then(|was| was.get("approved")).filter(|_| {
            unchanged && was.and_then(|was| text_of(was, "reviewId")) == Some(review_id.as_str())
        }) {
            put(&mut entry, "approved", approved.clone());
        }
        shared.insert(source.clone(), entry);
    });
    crate::diag::info(
        "review",
        &if unchanged {
            format!(
                "{}: the edit hasn't changed since v{version}, so it's still v{version} at {url}",
                live.project.name
            )
        } else {
            format!("{}: shared v{version} at {url}", live.project.name)
        },
    );
    if !unchanged {
        let (app, project) = (Arc::clone(app), project.to_owned());
        tokio::spawn(async move {
            crate::script::trello::follow(&app, &project, false).await;
        });
    }
    Ok(published(app, &hand, version, &url, unchanged, false))
}

/// One full-quality file to go up behind a version: the version's own, or one of its other languages'.
#[derive(Clone)]
pub struct Full {
    pub language: Option<String>,
    pub name: String,
    pub path: String,
    pub key: String,
}

/// What a published share hands to its full-quality uploads.
struct Hand {
    project: String,
    /// The project whose review it went up on.
    source: String,
    full: Full,
    others: Vec<Full>,
    copy: PathBuf,
    /// When the video's edit was taken (ms): the notes fixed before then are in it (`feedback::mark_carried`).
    carries: u64,
}

fn full_identity(path: &Path) -> Option<(u64, u64)> {
    let file = path.symlink_metadata().ok()?;
    if !file.is_file() {
        return None;
    }
    let time = file
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some((file.len(), u64::try_from(time.as_nanos()).ok()?))
}

fn own_copy(key: &str, project: &str, path: &str) -> bool {
    crate::cloud::valid_key(key)
        && (key.starts_with(&format!("edit/exports/{project}/"))
            || (key.starts_with(&format!("edit/reviews/{project}/"))
                && key
                    .rsplit_once('/')
                    .is_some_and(|(folder, _)| full_key_of(folder, path) == key)))
}

/// A full-quality file's row in the job table.
fn full_args(file: &Full, version: Option<i64>, source: &str, project: &str) -> Map<String, Value> {
    let mut args = Map::new();
    args.insert("name".to_owned(), json!(file.name));
    args.insert("path".to_owned(), json!(file.path));
    args.insert("key".to_owned(), json!(file.key));
    // Bind the asynchronous upload to this export, even across restarts.
    if crate::drives::answering(&file.path) {
        if let Some((bytes, stamp)) = full_identity(Path::new(&file.path)) {
            args.insert("bytes".into(), json!(bytes));
            args.insert("modifiedNs".into(), json!(stamp.to_string()));
        }
    }
    if let Some(version) = version {
        args.insert("version".to_owned(), json!(version));
    }
    if source != project {
        args.insert("sourceId".to_owned(), json!(source));
    }
    if let Some(language) = &file.language {
        args.insert("language".to_owned(), json!(language));
    }
    args
}

/// Published: noted done in the same write that lists its full-quality upload, said, and that upload started.
fn published(
    app: &Arc<App>,
    hand: &Hand,
    version: i64,
    url: &str,
    unchanged: bool,
    replaced: bool,
) -> Published {
    let _ = std::fs::remove_file(&hand.copy);
    let files = std::iter::once(&hand.full).chain(&hand.others);
    let mut said = json!({ "version": version, "url": url });
    if unchanged {
        put(&mut said, "unchanged", json!(true));
    }
    if replaced {
        put(&mut said, "replaced", json!(true));
    }
    app.jobs.hand_off(
        &share_key(&hand.project),
        "full",
        &hand.project,
        files.clone().map(|file| {
            (
                file.key.as_str(),
                full_args(file, Some(version), &hand.source, &hand.project),
            )
        }),
        Some("uploading"),
        Some(Settled {
            step: Some("published".to_owned()),
            args: one("published", said),
            ..Settled::default()
        }),
    );
    let mut data = json!({ "url": url, "version": version });
    if replaced {
        put(&mut data, "replaced", json!(true));
    }
    app.feed.publish_about(
        "review",
        &if replaced {
            format!("v{version} is replaced on the link: {url}")
        } else {
            format!("v{version} is on the link: {url}")
        },
        Some(&hand.project),
        Severity::Info,
        Some(data),
    );
    // The notes whose fixes this version carries read as fixed on the review now, whoever asked for the share.
    if hand.project == hand.source {
        crate::feedback::mark_carried(app, &hand.project, version, hand.carries);
    }
    for file in files {
        let (app, file) = (Arc::clone(app), file.clone());
        let (project, source) = (hand.project.clone(), hand.source.clone());
        tokio::spawn(async move {
            let sent = app.reviews.fulls.lock().remove(&file.key);
            if let Some(sent) = sent {
                if let Err(error) = app.cloud.settle(sent, Path::new(&file.path)).await {
                    crate::diag::warn(
                        "review",
                        &format!("{}: sending it whole: {error}", file.key),
                    );
                }
            }
            full_behind(&app, &project, &file, Some(version), &source).await;
        });
    }
    Published {
        url: url.to_owned(),
        version,
        replaced,
        unchanged,
    }
}

fn stopped_or(stop: &Stop, message: String) -> String {
    if stop.flag.load(Ordering::Acquire) {
        CANCELLED.to_owned()
    } else {
        message
    }
}

/// Whether `key` on R2 already holds `file` (same size): a step a restart cut short after its upload landed.
async fn already_up(app: &App, key: &str, file: &Path) -> bool {
    let Ok(Some(head)) = app.cloud.head(key).await else {
        return false;
    };
    crate::drives::settled(file).await
        && tokio::fs::metadata(file)
            .await
            .is_ok_and(|meta| meta.len() == head.size)
}

/// The version this share (`id`) already published, when the restart came between the cloud taking it and this
/// computer noting it.
async fn published_before(app: &App, project: &str, id: &str) -> Option<(String, String, i64)> {
    let review = app
        .cloud
        .query("reviews:get", &json!({ "sourceId": project }))
        .await
        .ok()?;
    let found = review.get("versions")?.as_array()?.iter().find(|one| {
        one.get("n").is_some_and(Value::is_i64)
            && one.get("deleted") != Some(&Value::Bool(true))
            && one
                .get("meta")
                .and_then(|meta| meta.get("share"))
                .and_then(Value::as_str)
                == Some(id)
    })?;
    Some((
        text_of(&review, "reviewId")?.to_owned(),
        text_of(&review, "url")?.to_owned(),
        n_of(found),
    ))
}

// ── The review copy and its check ──

/// Restore into an isolated staging folder. The download verifies its own
/// object size, but the export record must agree too. A render finishing
/// at this address during the download must not be overwritten or removed.
async fn restore_export(app: &App, record: &ExportRecord, path: &Path) -> Result<u64, String> {
    crate::drives::require(path).await?;
    let key = record
        .cloud_key
        .as_deref()
        .ok_or("export the whole edit first: a review shares an export")?;
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .ok_or("the export has no destination folder")?;
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|e| e.to_string())?;
    let dir = tempfile::tempdir_in(parent).map_err(|e| e.to_string())?;
    let temp = tempfile::NamedTempFile::new_in(dir.path())
        .map_err(|e| e.to_string())?
        .into_temp_path();
    app.cloud
        .download(key, &temp, None)
        .await
        .map_err(|e| e.to_string())?;
    let size = tokio::fs::metadata(&temp)
        .await
        .map_err(|e| e.to_string())?
        .len();
    if size == 0 {
        return Err("the archived export was empty".to_owned());
    }
    if let Some(bytes) = record.bytes.filter(|bytes| *bytes != size) {
        return Err(format!(
            "the archived export came back {size} bytes, not {bytes}"
        ));
    }
    temp.persist_noclobber(path)
        .map_err(|e| format!("could not restore {}: {e}", path.display()))?;
    Ok(size)
}
async fn fetch_back(app: &App, project: &str, record: &ExportRecord) -> Result<(), String> {
    until_cancelled(
        app,
        project,
        restore_export(app, record, Path::new(&record.path)),
    )
    .await??;
    Ok(())
}

/// The review copy of `exported` at `copy`, made unless one is kept, and never shared unless it plays as the export
/// and decodes: one that doesn't is made whole again, and if that's wrong too the share stops and says why.
async fn good_copy(
    app: &Arc<App>,
    project: &str,
    language: Option<&str>,
    exported: &Path,
    copy: &Path,
    fps: f64,
    stop: &Arc<Stop>,
) -> Result<(), String> {
    let _encoder = crate::encoder::review();
    let _pins = crate::file_pins::pin([exported, copy]);
    let exported_lengths = until_cancelled(app, project, lengths_of(exported)).await?;
    let progress = language.is_none().then(|| copy::Progress {
        app: Arc::downgrade(app),
        project: project.to_owned(),
        duration: exported_lengths.video.unwrap_or(0.),
    });
    if !copy.exists() {
        let folder = exports::chunk_folder(&app.store.cache_dir(), project);
        let (looking, id) = (Arc::clone(app), project.to_owned());
        let (from, to) = (exported.to_path_buf(), copy.to_path_buf());
        let ready = tokio::task::spawn_blocking(move || {
            exports::ahead::copy_into(&looking, &id, &from, &to)
        });
        let ready = match language {
            None => ready.await.ok().flatten(),
            Some(_) => None,
        };
        // The very copy that was checked as it was made.
        if ready == Some(true) {
            return Ok(());
        }
        let reused = if ready.is_some() {
            true
        } else if language.is_none() {
            copy::pieces(&folder, exported, copy, stop, progress.as_ref())
                .await
                .unwrap_or_else(|error| {
                    crate::diag::warn("review", &format!("making a whole review copy: {error}"));
                    false
                })
        } else {
            false
        };
        app.reviews.halted(project)?;
        if !reused {
            copy::whole(exported, copy, stop, true, progress.as_ref()).await?;
        }
    }
    app.reviews.halted(project)?;
    if language.is_none() {
        app.reviews.say(project, "checking the review copy");
        step(app, project, "copy check", Map::new());
    }
    if let Some(why) = until_cancelled(
        app,
        project,
        review_copy_problem(copy, &exported_lengths, fps, stop),
    )
    .await?
    {
        crate::diag::warn(
            "review",
            &format!(
                "{project}: the review copy doesn't match its export ({why}); making it whole"
            ),
        );
        let _ = std::fs::remove_file(copy);
        copy::whole(exported, copy, stop, false, progress.as_ref()).await?;
        if let Some(why) = until_cancelled(
            app,
            project,
            review_copy_problem(copy, &exported_lengths, fps, stop),
        )
        .await?
        {
            let _ = std::fs::remove_file(copy);
            let which = language.map_or_else(String::new, |code| language_name(code) + " ");
            return Err(format!(
                "the {which}review copy came out wrong ({why}), so nothing was shared"
            ));
        }
    }
    app.reviews.halted(project)
}

async fn poster_of(
    edit: &Project,
    seconds: f64,
    exported: &Path,
    poster: &Path,
    stop: &Arc<Stop>,
) -> Result<(), String> {
    let at = format!("{:.2}", poster_second(edit, seconds));
    let (from, to) = (exported.to_string_lossy(), poster.to_string_lossy());
    let mut argv = vec![ffmpeg()];
    argv.extend(["-v", "error", "-nostdin", "-y", "-ss", &at, "-i", &from].map(str::to_owned));
    argv.extend(["-frames:v", "1", "-vf", "scale=1280:-2", &to].map(str::to_owned));
    run_tool(argv, stop, TOOL_MOST).await.map(|_| ())
}

/// One other language of a share up beside the version's own files (`<export>/<code>/`): its export's path, and its
/// entry in the version's `languages`. One a restart finds up already is as it was kept.
async fn language_up(
    app: &Arc<App>,
    project: &str,
    edit: &Project,
    code: &str,
    prefix: &str,
    work: &Path,
    stop: &Arc<Stop>,
) -> Result<(String, Value), String> {
    let args = args_of(app, project)?;
    let kept = |name: &str| args.get(name).and_then(|kept| kept.get(code)).cloned();
    let name = language_name(code);
    let path = kept("inLanguages")
        .and_then(|path| path.as_str().map(str::to_owned))
        .ok_or_else(|| format!("its {name} export is missing: share again"))?;
    // A note can turn a replacement into a new version during a retry.
    // Its files must be uploaded under that version's own prefix.
    let video_key = format!("{prefix}/{code}/video.mp4");
    if let Some(entry) =
        kept("translated").filter(|v| text_of(v, "key") == Some(video_key.as_str()))
    {
        return Ok((path, entry));
    }
    let exported = PathBuf::from(&path);
    crate::drives::require(&exported).await?;
    if !exported.exists() {
        let listed = app.exports.list(app.store.home(), project);
        let record = listed.into_iter().find(|(record, _)| record.path == path);
        let Some((record, _)) = record.filter(|(record, _)| record.cloud_key.is_some()) else {
            return Err(format!("its {name} export is gone: share again"));
        };
        app.reviews.say(
            project,
            &format!("fetching the {name} export back from the cloud"),
        );
        fetch_back(app, project, &record).await?;
    }
    let mut edit = in_language(edit, code);
    let fps = edit.fps();
    let base = language_base(&edit, code);
    let copy = work.join(format!("{base}.mp4"));
    let poster = work.join(format!("{base}.jpg"));
    app.reviews
        .say(project, &format!("making the {name} review copy"));
    let sent = ready_ahead(app, project, code).await?;
    good_copy(app, project, Some(code), &exported, &copy, fps, stop).await?;
    let seconds = until_cancelled(app, project, lengths_of(&exported))
        .await?
        .video
        .unwrap_or(0.0);
    poster_of(&edit, seconds, &exported, &poster, stop).await?;
    app.reviews.say(project, &format!("uploading {name}"));
    settle_copy(app, sent, &copy, &video_key).await;
    let poster_key = format!("{prefix}/{code}/poster.jpg");
    for (file, key) in [(&copy, &video_key), (&poster, &poster_key)] {
        let (weak, row) = (Arc::downgrade(app), share_key(project));
        let report: crate::cloud::Report = Arc::new(move |_, _| {
            if let Some(app) = weak.upgrade() {
                app.jobs.beat(&row);
            }
        });
        app.cloud
            .upload_file(file, key, Some(report), Some(stop.flag.as_ref()))
            .await
            .map_err(|error| stopped_or(stop, error.to_string()))?;
        app.reviews.halted(project)?;
    }
    let beside = format!("{prefix}/{code}");
    let frames = (seconds * fps).round() as i64;
    limit_review(&mut edit, &mut Value::Null, frames);
    let mut entry = describe(app, &edit, &exported, &copy, &beside, &Value::Null, stop).await?;
    entry.remove("clipMap");
    entry.insert("code".to_owned(), json!(code));
    entry.insert("key".to_owned(), json!(video_key));
    entry.insert("posterKey".to_owned(), json!(poster_key));
    let duration_ms = (seconds * 1000.0).round() as i64;
    entry.insert("durationMs".to_owned(), json!(duration_ms));
    app.reviews.halted(project)?;
    let _ = std::fs::remove_file(&copy);
    let _ = std::fs::remove_file(&poster);
    let entry = Value::Object(entry);
    let kept = with_language(app, project, "translated", code, entry.clone())?;
    step(app, project, "publishing", kept);
    Ok((path, entry))
}

fn ffmpeg() -> String {
    crate::config::tool("ffmpeg").to_string_lossy().into_owned()
}

/// Runs a share's tool to its end (its stdout), ended by the share's Cancel or past `most`.
async fn run_tool(argv: Vec<String>, stop: &Arc<Stop>, most: Duration) -> Result<Vec<u8>, String> {
    run_tool_reporting(argv, stop, most, None).await
}

async fn run_tool_reporting(
    argv: Vec<String>,
    stop: &Arc<Stop>,
    most: Duration,
    progress: Option<copy::Progress>,
) -> Result<Vec<u8>, String> {
    let stop = Arc::clone(stop);
    tokio::task::spawn_blocking(move || {
        let (program, rest) = argv.split_first().ok_or("nothing to run")?;
        let mut child = std::process::Command::new(program)
            .args(rest)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|error| format!("{program}: {error}"))?;
        let drain = |pipe: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut out = Vec::new();
                if let Some(mut pipe) = pipe {
                    let _ = pipe.read_to_end(&mut out);
                }
                out
            })
        };
        let stdout = match (progress, child.stdout.take()) {
            (Some(progress), Some(pipe)) => std::thread::spawn(move || {
                use std::io::{BufRead, BufReader};
                for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                    if let Some(us) = line
                        .strip_prefix("out_time_us=")
                        .and_then(|s| s.parse::<u64>().ok())
                    {
                        progress.update(us as f64 / 1_000_000.);
                    }
                }
                Vec::new()
            }),
            (_, pipe) => drain(pipe.map(|pipe| Box::new(pipe) as Box<dyn Read + Send>)),
        };
        let stderr = drain(
            child
                .stderr
                .take()
                .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
        );
        let began = Instant::now();
        let status = loop {
            if stop.flag.load(Ordering::Acquire) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CANCELLED.to_owned());
            }
            if began.elapsed() > most {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "FFmpeg ran past {} s and was ended",
                    most.as_secs()
                ));
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(error) => return Err(error.to_string()),
            }
        };
        let out = stdout.join().unwrap_or_default();
        let said = String::from_utf8_lossy(&stderr.join().unwrap_or_default()).into_owned();
        if status.success() {
            Ok(out)
        } else {
            Err(ffmpeg_said(&said, &format!("{program} failed ({status})")))
        }
    })
    .await
    .map_err(|error| error.to_string())?
}

/// What FFmpeg said went wrong: the first line of its stderr, without its "[aac @ 0x…]" tags.
fn ffmpeg_said(stderr: &str, fallback: &str) -> String {
    let tags = regex::Regex::new(r"^(\s*\[[^\]]*\]\s*)+").ok();
    stderr
        .lines()
        .map(|line| match &tags {
            Some(tags) => tags.replace(line, "").trim().to_owned(),
            None => line.trim().to_owned(),
        })
        .find(|line| !line.is_empty())
        .unwrap_or_else(|| fallback.to_owned())
}

/// A file's picture (seconds and frames) and sound (seconds), as its streams declare them (review_check.ts).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Lengths {
    pub video: Option<f64>,
    pub frames: Option<f64>,
    pub audio: Option<f64>,
}

fn number_of(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.parse::<f64>().ok().filter(|n| n.is_finite()),
        _ => None,
    }
}

async fn probe_json(path: &Path) -> Option<Value> {
    let owned = path.to_path_buf();
    let info = tokio::task::spawn_blocking(move || {
        edit_engine::probe::info_within(&owned, Duration::from_secs(60))
    })
    .await
    .ok()?
    .ok()?;
    Some(info.to_json(&path.to_string_lossy()))
}

fn stream_of<'a>(probe: &'a Value, kind: &str) -> Option<&'a Value> {
    probe
        .get("streams")?
        .as_array()?
        .iter()
        .find(|one| text_of(one, "codec_type") == Some(kind))
}

/// `path`'s lengths (none when it can't be read).
pub async fn lengths_of(path: &Path) -> Lengths {
    let Some(probe) = probe_json(path).await else {
        return Lengths::default();
    };
    let video = stream_of(&probe, "video");
    let audio = stream_of(&probe, "audio");
    Lengths {
        video: number_of(video.and_then(|one| one.get("duration"))),
        frames: number_of(video.and_then(|one| one.get("nb_frames"))),
        audio: number_of(audio.and_then(|one| one.get("duration"))),
    }
}

// JS toFixed(1) breaks exact ties away from zero. At one decimal,
// only the quarter and three-quarter ties are exactly representable.
// Preserve the original float for all other values (10.35, for instance,
// lies just below its decimal midpoint before any multiplication).
fn review_seconds(value: f64) -> String {
    let tail = value.fract().abs();
    if tail == 0.25 || tail == 0.75 {
        crate::stills::to_fixed(value, 1)
    } else {
        format!("{value:.1}")
    }
}

/// Why `copy` can't stand for the export (`exported`), or `None` (review_check.ts `copyProblem`).
pub fn copy_problem(copy: &Lengths, exported: &Lengths, fps: f64) -> Option<String> {
    let slack = (2.0 / fps).max(0.1);
    let Some(video) = copy.video else {
        return Some("it has no picture".to_owned());
    };
    if let Some(theirs) = exported.video {
        if (video - theirs).abs() > slack {
            return Some(format!(
                "its picture runs {} s, the export's {} s",
                review_seconds(video),
                review_seconds(theirs)
            ));
        }
    }
    if let (Some(frames), Some(theirs)) = (copy.frames, exported.frames) {
        if (frames - theirs).abs() > 1.0 {
            return Some(format!("it has {frames} frames, the export {theirs}"));
        }
    }
    match (copy.audio, exported.audio) {
        (None, Some(_)) => return Some("it has no sound, the export has".to_owned()),
        (Some(audio), Some(theirs)) if (audio - theirs).abs() > slack => {
            return Some(format!(
                "its sound runs {} s, the export's {} s",
                review_seconds(audio),
                review_seconds(theirs)
            ));
        }
        _ => {}
    }
    if let Some(audio) = copy.audio {
        if (audio - video).abs() > 0.5 {
            return Some(format!(
                "its sound runs {} s and its picture {} s",
                review_seconds(audio),
                review_seconds(video)
            ));
        }
    }
    None
}

/// Why `path` doesn't decode, or `None`: its picture and sound decoded for 2 s at its start, its end and three points
/// between (whole when it's short), FFmpeg stopping at the first error.
async fn decode_problem(path: &Path, seconds: f64, stop: &Arc<Stop>) -> Option<String> {
    let points: Vec<Option<f64>> = if seconds <= WHOLE {
        vec![None]
    } else {
        vec![
            Some(0.0),
            Some(seconds / 4.0),
            Some(seconds / 2.0),
            Some(3.0 * seconds / 4.0),
            Some((seconds - SPAN).max(0.0)),
        ]
    };
    for at in points {
        let mut argv = vec![
            ffmpeg(),
            "-v".into(),
            "error".into(),
            "-nostdin".into(),
            "-xerror".into(),
        ];
        match at {
            None => argv.extend(["-i".to_owned(), path.to_string_lossy().into_owned()]),
            Some(at) => argv.extend([
                "-ss".to_owned(),
                format!("{at:.3}"),
                "-i".to_owned(),
                path.to_string_lossy().into_owned(),
                "-t".to_owned(),
                SPAN.to_string(),
            ]),
        }
        argv.extend(["-map", "0:v:0?", "-map", "0:a:0?", "-f", "null", "-"].map(str::to_owned));
        if let Err(said) = run_tool(argv, stop, DECODE_MOST).await {
            if said == CANCELLED {
                return None;
            }
            return Some(match at {
                None => format!("it doesn't decode ({said})"),
                Some(at) => format!("it doesn't decode at {at:.1} s ({said})"),
            });
        }
    }
    None
}

/// Why the review copy at `path` can't stand for the export: its lengths, then whether it decodes.
async fn review_copy_problem(
    path: &Path,
    exported: &Lengths,
    fps: f64,
    stop: &Arc<Stop>,
) -> Option<String> {
    let copy = lengths_of(path).await;
    if let Some(problem) = copy_problem(&copy, exported, fps) {
        return Some(problem);
    }
    decode_problem(path, copy.video.unwrap_or(0.0), stop).await
}

/// A file's video and sound as they're read, for the page's Fields.
async fn probe_fields(path: &Path) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(probe) = probe_json(path).await else {
        return out;
    };
    let positive = |value: Option<&Value>| {
        number_of(value)
            .filter(|n| *n > 0.0)
            .map(|n| json!(n as u64))
    };
    if let Some(video) = stream_of(&probe, "video") {
        out.insert(
            "video".to_owned(),
            json!({
                "width": video.get("width").cloned().unwrap_or(Value::Null),
                "height": video.get("height").cloned().unwrap_or(Value::Null),
                "codec": video.get("codec_name").cloned().unwrap_or(Value::Null),
                "bitRate": positive(video.get("bit_rate")),
            }),
        );
    }
    if let Some(audio) = stream_of(&probe, "audio") {
        out.insert(
            "audio".to_owned(),
            json!({
                "codec": audio.get("codec_name").cloned().unwrap_or(Value::Null),
                "sampleRate": positive(audio.get("sample_rate")),
                "channels": audio.get("channels").cloned().unwrap_or(Value::Null),
            }),
        );
    }
    let format = probe.get("format");
    out.insert(
        "sizeBytes".to_owned(),
        positive(format.and_then(|one| one.get("size"))).unwrap_or(Value::Null),
    );
    out.insert(
        "bitRate".to_owned(),
        positive(format.and_then(|one| one.get("bit_rate"))).unwrap_or(Value::Null),
    );
    out
}

/// Only whole edits and openings are shareable. Bound the description and its
/// saved picture map to the rendered frames before collecting any text.
fn limit_review(project: &mut Project, clips: &mut Value, end: i64) {
    project.clips.retain_mut(|clip| {
        clip.duration = clip.duration.min(end.saturating_sub(clip.start));
        clip.duration > 0
    });
    if let Some(rows) = clips.as_array_mut() {
        rows.retain_mut(|row| {
            let Some([_, start, duration]) = row.as_array_mut().map(Vec::as_mut_slice) else {
                return false;
            };
            let (Some(start), Some(len)) = (start.as_i64(), duration.as_i64()) else {
                return false;
            };
            let kept = len.min(end.saturating_sub(start));
            *duration = json!(kept);
            kept > 0
        });
    }
}

fn transcript(
    project: &Project,
    heard: &HashMap<String, crate::transcribe::Transcript>,
) -> Option<Vec<u8>> {
    let fps = project.fps();
    let mut words = Vec::new();
    for clip in &project.clips {
        let ClipContent::Audio {
            media,
            source_in,
            speed,
            volume_db,
            mutes,
            ..
        } = &clip.content
        else {
            continue;
        };
        if *volume_db <= -40. || *speed <= 0. || project.track(&clip.track).is_some_and(|t| t.muted)
        {
            continue;
        }
        let Some(t) = heard.get(media) else { continue };
        let narrator = project.media(media).is_some_and(|m| {
            m.kind == edit_core::MediaKind::Audio && crate::house_rules::cleaned_info(m).is_none()
        });
        let to = source_in + clip.duration as f64 / fps * speed;
        let at = |sec: f64| {
            ((clip.start as f64 / fps + (sec - source_in) / speed) * 1000.).round() as i64
        };
        let first = t.words.partition_point(|w| w.start < *source_in);
        for word in t
            .words
            .iter()
            .skip(first)
            .take_while(|w| w.start < to)
            .filter(|w| w.end <= to && !mutes.iter().any(|m| m.from < w.end && m.to > w.start))
        {
            let voice = word.speaker.as_deref().unwrap_or_default();
            let who = if narrator {
                "Narrator"
            } else {
                t.speakers.get(voice).map_or(voice, String::as_str)
            };
            let start = at(word.start);
            words.push((
                start,
                json!({"t":word.text,"s":start,"e":at(word.end),"who":who}),
            ));
        }
    }
    if words.is_empty() {
        return None;
    }
    words.sort_by_key(|w| w.0);
    serde_json::to_vec(&json!({"words":words.into_iter().map(|w|w.1).collect::<Vec<_>>() })).ok()
}

async fn describe(
    app: &Arc<App>,
    project: &Project,
    exported: &Path,
    copy: &Path,
    prefix: &str,
    clips: &Value,
    stop: &Arc<Stop>,
) -> Result<Map<String, Value>, String> {
    let fps = project.fps();
    let ms = |frame: f64| (frame / fps * 1000.0).round() as i64;
    let mut out = Map::new();
    let mut export = until_cancelled(app, &project.id, probe_fields(exported)).await?;
    export.insert("renderedAt".to_owned(), json!(now_ms()));
    out.insert("export".to_owned(), Value::Object(export));
    out.insert(
        "review".to_owned(),
        Value::Object(until_cancelled(app, &project.id, probe_fields(copy)).await?),
    );
    out.insert("clipMap".to_owned(), clips.clone());
    let sections = edit_core::sections(project)
        .parts
        .into_iter()
        .map(|part| {
            json!({
                "label":part.label, "fromMs":ms(part.start as f64),"toMs":ms(part.end as f64)
            })
        })
        .collect::<Vec<_>>();
    out.insert("sections".into(), Value::Array(sections));
    if out.get("review").and_then(|v| v.get("audio")).is_some() {
        let (reader, edit) = (Arc::clone(app), project.clone());
        let words = tokio::task::spawn_blocking(move || {
            let heard = crate::word_cuts::cached_transcripts(&reader, &edit, false);
            transcript(&edit, &heard)
        })
        .await
        .map_err(|error| format!("reading the transcript: {error}"))?;
        if let Some(body) = words {
            let key = format!("{prefix}/transcript.json");
            app.cloud
                .upload_bytes(body, &key)
                .await
                .map_err(|error| format!("uploading the transcript: {error}"))?;
            out.insert("transcriptKey".into(), json!(key));
        }
    }
    // The censoring: muted words and blurs.
    let mut marks: Vec<(i64, Value)> = Vec::new();
    for clip in &project.clips {
        match &clip.content {
            ClipContent::Audio {
                mutes,
                source_in,
                speed,
                ..
            } => {
                for mute in mutes {
                    let from = clip.start as f64 + (mute.from - source_in) / speed * fps;
                    let to = clip.start as f64 + (mute.to - source_in) / speed * fps;
                    if to > clip.start as f64 && from < clip.end() as f64 {
                        let from = ms(from.max(clip.start as f64));
                        marks.push((from, json!({ "kind": "mute", "fromMs": from, "toMs": ms(to.min(clip.end() as f64)) })));
                    }
                }
            }
            ClipContent::Adjustment { blur, .. } if blur.radius > 0.0 && blur.width > 0.0 => {
                let from = ms(clip.start as f64);
                let mut mark =
                    json!({ "kind": "blur", "fromMs": from, "toMs": ms(clip.end() as f64) });
                if let Some(name) = clip.name.as_deref().filter(|name| !name.is_empty()) {
                    put(&mut mark, "text", json!(name));
                }
                marks.push((from, mark));
            }
            _ => {}
        }
    }
    marks.sort_by_key(|(from, _)| *from);
    marks.truncate(2000);
    out.insert(
        "marks".to_owned(),
        json!(marks.into_iter().map(|(_, mark)| mark).collect::<Vec<_>>()),
    );
    let ahead = exports::ahead::waveform_of(app, &project.id, exported);
    let peaks = match ahead {
        Some(peaks) => Ok(peaks),
        None => peaks_of(copy, stop).await,
    };
    match peaks {
        Ok(body) => {
            let key = format!("{prefix}/waveform.json");
            match app.cloud.upload_bytes(body, &key).await {
                Ok(()) => {
                    out.insert("waveformKey".to_owned(), json!(key));
                }
                Err(error) => crate::diag::warn("review", &format!("the waveform: {error}")),
            }
        }
        Err(error) => crate::diag::warn("review", &format!("the waveform: {error}")),
    }
    Ok(out)
}

/// The waveform of a review copy's sound, as the page reads it: its loudest sample every 100 ms, 0–100.
async fn peaks_of(copy: &Path, stop: &Arc<Stop>) -> Result<Vec<u8>, String> {
    let pcm = run_tool(
        vec![
            ffmpeg(),
            "-v".into(),
            "error".into(),
            "-nostdin".into(),
            "-i".into(),
            copy.to_string_lossy().into_owned(),
            "-ac".into(),
            "1".into(),
            "-ar".into(),
            "8000".into(),
            "-f".into(),
            "s16le".into(),
            "-".into(),
        ],
        stop,
        TOOL_MOST,
    )
    .await?;
    let samples: Vec<i16> = pcm
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| i16::from_le_bytes(*pair))
        .collect();
    let peaks: Vec<u32> = samples
        .chunks(800)
        .map(|block| {
            let most = block
                .iter()
                .map(|sample| i32::from(*sample).unsigned_abs())
                .max()
                .unwrap_or(0);
            (f64::from(most) / 32768.0 * 100.0).round() as u32
        })
        .collect();
    Ok(json!({ "everyMs": 100, "peaks": peaks })
        .to_string()
        .into_bytes())
}

// ── The full-quality file ──

/// The export itself, for the review page's Download button, sent once the version is up (its own job, `full`, so
/// a restart carries it on). Tried again a minute or more apart; out of tries with its file still here, put off.
pub async fn full_behind(
    app: &Arc<App>,
    project: &str,
    full: &Full,
    version: Option<i64>,
    source: &str,
) {
    let Full {
        language,
        name,
        path,
        key,
    } = full;
    let file = PathBuf::from(path);
    let _pin = crate::file_pins::pin([&file]);
    let mut args = full_args(full, version, source, project);
    if let Some(prior) = app
        .jobs
        .get(&jobs::key_of("full", project, key))
        .filter(|job| {
            job.live() && job.args.get("path").and_then(Value::as_str) == Some(path.as_str())
        })
    {
        for field in ["bytes", "modifiedNs", "up"] {
            if let Some(value) = prior.args.get(field) {
                args.insert(field.into(), value.clone());
            }
        }
    }
    let expected = args.get("bytes").and_then(Value::as_u64);
    let stamp = args
        .get("modifiedNs")
        .and_then(Value::as_str)
        .and_then(|v| v.parse::<u64>().ok());
    let job = app
        .jobs
        .begin("full", project, args, key, Some("uploading"));
    let tell = |meta: Value| {
        let source = source.to_owned();
        async move {
            // Another language's file: only its key, in that language's entry; the page's progress is the version's own.
            if let (Some(version), Some(code)) = (version, language) {
                return match meta.get("fullKey") {
                    Some(_) => language_full(app, &source, version, code, key).await,
                    None => Ok(()),
                };
            }
            match version {
                Some(version) => app
                    .cloud
                    .mutation(
                        "reviews:setMeta",
                        &json!({ "sourceId": source, "version": version, "meta": meta }),
                    )
                    .await
                    .map(|_| ())
                    .map_err(|error| error.message()),
                None => Ok(()),
            }
        }
    };
    if !key.starts_with(&format!("edit/reviews/{project}/")) || !own_copy(key, project, path) {
        app.jobs.end(&job);
        crate::diag::warn(
            "review",
            "discarded a download destination outside this project's review",
        );
        return;
    }
    let archived = app
        .exports
        .list(app.store.home(), project)
        .into_iter()
        .map(|(record, _)| record)
        .find(|record| {
            record.path == *path
                && expected.is_none_or(|size| record.bytes == Some(size))
                && stamp.is_none_or(|stamp| {
                    record
                        .rest
                        .get("archiveModifiedNs")
                        .and_then(Value::as_str)
                        .is_none_or(|saved| saved.parse::<u64>().ok() == Some(stamp))
                })
        });
    // A cloud copy can serve the review while the original drive is away.
    let local = if crate::drives::settled(&file).await {
        tokio::fs::metadata(&file).await.ok().map(|meta| meta.len())
    } else {
        None
    };
    let total = expected
        .or(local)
        .or_else(|| archived.as_ref().and_then(|record| record.bytes))
        .unwrap_or(0);
    let _ = tell(json!({ "fullUpload": { "folder": key.rsplit_once('/').map(|(folder, _)| folder), "sent": 0, "total": total, "at": now_ms(), "since": now_ms(), "from": 0 } })).await;
    let (tries, wait_ms) = {
        let timing = app.reviews.timing.read();
        (timing.full_tries.max(1), timing.full_wait_ms)
    };
    for attempt in 1..=tries {
        app.waits.clear_upload(&job);
        let sent: Result<(), String> = async {
            if total > 0
                && app
                    .cloud
                    .head(key)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|head| head.size == total)
            {
                return Ok(());
            }
            let available = crate::drives::require(&file).await;
            let here = available.is_ok()
                && tokio::fs::try_exists(&file)
                    .await
                    .map_err(|e| e.to_string())?;
            // An archive already holds the export. A refused copy (Ok(None))
            // does not make a download available. Fall back to the file here.
            if let Some(record) = &archived {
                if let Some(from) = record.cloud_key.as_deref().filter(|from| {
                    *from != key
                        && own_copy(from, project, path)
                        && record.bytes == Some(total)
                        && total > 0
                }) {
                    match app.cloud.copy(from, key).await {
                        Ok(Some(size)) if size > 0 && (total == 0 || size == total) => {
                            return Ok(());
                        }
                        Ok(None) if !here => {
                            return Err("the cloud could not copy the archived export".to_owned());
                        }
                        Ok(Some(_)) if !here => {
                            return Err(
                                "the cloud copy did not match the archived export".to_owned()
                            );
                        }
                        Err(error) if !here => return Err(error.to_string()),
                        _ => {}
                    }
                }
            }
            if !here {
                available?;
                return Err("nowhere".to_owned());
            }
            if total == 0 {
                return Err("the full-quality file is empty".to_owned());
            }
            if stamp.is_some_and(|ns| full_identity(&file) != Some((total, ns))) {
                return Err("nowhere".to_owned());
            }
            {
                let (weak, job) = (Arc::downgrade(app), job.clone());
                let report: crate::cloud::Report = Arc::new(move |done, total| {
                    if let Some(app) = weak.upgrade() {
                        app.waits.note_upload(&job, done, total);
                        app.jobs.beat(&job);
                    }
                });
                app.cloud
                    .upload_behind(&file, key, Some(report), Some(&app.cloud_media.stopping))
                    .await
                    .map_err(|error| error.to_string())?;
            }
            if !app
                .cloud
                .head(key)
                .await
                .map_err(|error| error.to_string())?
                .is_some_and(|head| head.size == total)
            {
                return Err("the cloud did not confirm the full-quality export's size".to_owned());
            }
            Ok(())
        }
        .await;
        app.waits.clear_upload(&job);
        match sent {
            Ok(()) => {
                if let (Some(version), Err(error)) = (
                    version,
                    tell(json!({ "fullKey": key, "fullUpload": null })).await,
                ) {
                    crate::diag::warn(
                        "review",
                        &format!(
                            "{name}: the full-quality file is up, but v{version} couldn't be told: {error}; trying again"
                        ),
                    );
                    app.jobs.patch(&job, one("up", json!(true)));
                    app.jobs.put_off(
                        &job,
                        &format!(
                            "the full-quality file is up, but v{version} couldn't be told: {error}"
                        ),
                    );
                    return;
                }
                // A share's export already lives in the cloud as the
                // Download object. Remember it without replacing a separate
                // archive, or following a share onto a different project.
                if project == source && key.starts_with(&format!("edit/reviews/{project}/")) {
                    if let Some(record) = archived
                        .as_ref()
                        .filter(|r| r.cloud_key.is_none() && r.bytes == Some(total))
                    {
                        if let Err(error) =
                            app.exports
                                .repoint(app.store.home(), project, record, key.clone())
                        {
                            crate::diag::warn(
                                "review",
                                &format!("keeping the full-quality copy: {error}"),
                            );
                        }
                    }
                }
                crate::diag::info(
                    "review",
                    &format!(
                        "{name}: the full-quality file is up for the review's Download button"
                    ),
                );
                app.feed.publish_about(
                    "full",
                    &match version {
                        Some(version) => format!("the full-quality file is up for the review's Download button (v{version})"),
                        None => "the full-quality file is up for the review's Download button".to_owned(),
                    },
                    Some(project),
                    Severity::Info,
                    Some(json!({ "version": version, "language": language, "done": true })),
                );
                app.jobs.end(&job);
                return;
            }
            Err(why) if why == "nowhere" => {
                crate::diag::warn(
                    "review",
                    &format!(
                        "{name}: the full-quality file isn't on this computer or in the cloud any more, so the review has no Download; export and share again for one"
                    ),
                );
                let _ = tell(json!({ "fullUpload": { "folder": key.rsplit_once('/').map(|(folder, _)| folder), "sent": 0, "total": total, "at": now_ms(), "failed": "The export isn't on this computer any more. Share again for a download." } })).await;
                app.jobs.end(&job);
                return;
            }
            Err(why) if attempt >= tries => {
                crate::diag::warn(
                    "review",
                    &format!(
                        "{name}: the full-quality file didn't go up after {attempt} tries: {why}"
                    ),
                );
                app.feed.publish_about(
                    "full",
                    &format!("the full-quality file didn't go up after {attempt} tries: {why}"),
                    Some(project),
                    Severity::Error,
                    None,
                );
                let failed: String = why.chars().take(300).collect();
                let _ = tell(json!({ "fullUpload": { "folder": key.rsplit_once('/').map(|(folder, _)| folder), "sent": 0, "total": total, "at": now_ms(), "failed": failed } })).await;
                app.jobs.put_off(
                    &job,
                    &format!("the full-quality file didn't go up after {attempt} tries: {why}"),
                );
                return;
            }
            Err(why) => {
                crate::diag::warn(
                    "review",
                    &format!("{name}: the full-quality file (try {attempt}): {why}; trying again"),
                );
                tokio::time::sleep(Duration::from_millis(wait_ms * u64::from(attempt.min(5))))
                    .await;
            }
        }
    }
}

/// A version's languages with `code`'s full-quality file named (`fullKey`), for that language's Download on the page:
/// the entry whose review copy sits beside `key` (`<export>/<code>/`), so a version put up again since, its files
/// elsewhere, is left alone. `Ok(None)` when it's named already, `Err` when the version has no such entry any more.
fn with_language_full(
    languages: Option<&Value>,
    code: &str,
    key: &str,
) -> Result<Option<Value>, ()> {
    let (folder, _) = key.rsplit_once('/').ok_or(())?;
    let mut list = languages.and_then(Value::as_array).cloned().ok_or(())?;
    let entry = list
        .iter_mut()
        .find(|one| {
            text_of(one, "code").is_some_and(|own| own.eq_ignore_ascii_case(code))
                && one.get("original") != Some(&Value::Bool(true))
                && text_of(one, "key")
                    .and_then(|own| own.rsplit_once('/'))
                    .is_some_and(|(dir, _)| dir == folder)
        })
        .ok_or(())?;
    if text_of(entry, "fullKey") == Some(key) {
        return Ok(None);
    }
    put(entry, "fullKey", json!(key));
    Ok(Some(Value::Array(list)))
}

/// Names `code`'s full-quality file in version `version`'s entry for it, read fresh from the review: one at a time, as
/// each write replaces the version's `languages` whole.
async fn language_full(
    app: &App,
    source: &str,
    version: i64,
    code: &str,
    key: &str,
) -> Result<(), String> {
    static WRITING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _turn = WRITING.lock().await;
    let review = app
        .cloud
        .query("reviews:get", &json!({ "sourceId": source }))
        .await
        .map_err(|error| error.message())?;
    let versions = review.get("versions").and_then(Value::as_array);
    let languages = versions
        .into_iter()
        .flatten()
        .find(|one| n_of(one) == version && one.get("deleted") != Some(&Value::Bool(true)))
        .and_then(|one| one.get("meta")?.get("languages"));
    match with_language_full(languages, code, key) {
        Ok(None) => Ok(()),
        Ok(Some(languages)) => {
            let meta = json!({ "languages": languages });
            let asked = json!({ "sourceId": source, "version": version, "meta": meta });
            let told = app.cloud.mutation("reviews:setMeta", &asked).await;
            told.map(|_| ()).map_err(|error| error.message())
        }
        Err(()) => {
            crate::diag::warn(
                "review",
                &format!(
                    "{source}: v{version} has no {} beside {key} any more, so its full-quality file isn't named",
                    language_name(code)
                ),
            );
            Ok(())
        }
    }
}

/// The share and full-quality rows a restart cut short, carried on.
pub fn resumers(app: &Arc<App>) -> Resumers {
    crate::jobs::Resumers::from([
        crate::jobs::handler(app, "share", |app, job| async move {
            job.project_in(&app)?;
            if app.reviews.sharing_now(&job.project) {
                return Ok(());
            }
            if !app.cloud.enabled() {
                app.jobs.settle(
                    &job.key,
                    State::Failed,
                    Some("sharing needs Edit's cloud (sign in)"),
                    Some(crate::config::current_build()),
                );
                return Ok(());
            }
            let at = job.step.clone().unwrap_or_else(|| "sharing".to_owned());
            app.reviews.say(&job.project, &at);
            let (app, project) = (Arc::clone(&app), job.project.clone());
            tokio::spawn(async move {
                if let Err(error) = run_share(&app, &project).await {
                    crate::diag::warn(
                        "review",
                        &format!("sharing {project} after the restart: {error}"),
                    );
                }
            });
            Ok(())
        }),
        crate::jobs::handler(app, "full", |app, job| async move {
            let text = |name: &str| {
                job.args
                    .get(name)
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            };
            let (Some(name), Some(path), Some(key)) = (text("name"), text("path"), text("key"))
            else {
                return Err(Resume::Gone("no file kept".to_owned()));
            };
            let version = job.args.get("version").and_then(Value::as_i64);
            let source = text("sourceId").unwrap_or_else(|| job.project.clone());
            let full = Full {
                language: text("language"),
                name,
                path,
                key,
            };
            let (app, project) = (Arc::clone(&app), job.project.clone());
            tokio::spawn(async move {
                full_behind(&app, &project, &full, version, &source).await;
            });
            Ok(())
        }),
    ])
}

// ── Following the reviews while Edit runs ──

/// Notes heard (`reviews:changes`): kept, and the projects with new open ones (one not heard before, or one a
/// reviewer opened again).
pub fn heard(
    state: &mut Map<String, Value>,
    given: &[Value],
    projects: &HashSet<String>,
) -> Vec<String> {
    let mut fresh: Vec<String> = Vec::new();
    let notes = state.entry("notes").or_insert_with(|| json!({}));
    let Some(notes) = notes.as_object_mut() else {
        return fresh;
    };
    for one in given {
        if !one.is_object() || one.get("fromApp") == Some(&Value::Bool(true)) {
            continue;
        }
        let id = text_of(one, "noteId").or_else(|| text_of(one, "id"));
        let (Some(id), Some(project)) = (id, text_of(one, "sourceId")) else {
            continue;
        };
        if one.get("deleted") == Some(&Value::Bool(true)) {
            notes.remove(id);
            continue;
        }
        let anchor = one.get("anchor").cloned().unwrap_or_else(|| json!({}));
        let timed = text_of(&anchor, "kind") == Some("time");
        let was = notes.get(id).cloned();
        let status = if text_of(one, "status") == Some("done") {
            "done"
        } else {
            "open"
        };
        let reopened = was
            .as_ref()
            .is_some_and(|was| text_of(was, "status") == Some("done"))
            && status == "open";
        let mut note = match (&was, reopened) {
            (Some(Value::Object(was)), false) => was.clone(),
            (Some(Value::Object(was)), true) => {
                let mut was = was.clone();
                for gone in ["fix", "unfixed", "claimed", "attempts", "pending"] {
                    was.remove(gone);
                }
                was
            }
            _ => Map::new(),
        };
        note.insert("id".to_owned(), json!(id));
        let review = one
            .get("reviewId")
            .filter(|value| !value.is_null())
            .map(|value| match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            })
            .or_else(|| {
                was.as_ref()
                    .and_then(|was| text_of(was, "reviewId"))
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        note.insert("reviewId".to_owned(), json!(review));
        note.insert("project".to_owned(), json!(project));
        let version = one
            .get("version")
            .and_then(Value::as_i64)
            .or_else(|| {
                was.as_ref()
                    .and_then(|was| was.get("version"))
                    .and_then(Value::as_i64)
            })
            .unwrap_or(1);
        note.insert("version".to_owned(), json!(version));
        let at = |name: &str| {
            if timed {
                anchor
                    .get(name)
                    .filter(|value| value.is_number())
                    .cloned()
                    .unwrap_or(Value::Null)
            } else {
                Value::Null
            }
        };
        note.insert("ms".to_owned(), at("ms"));
        note.insert("endMs".to_owned(), at("endMs"));
        let words = |name: &str, otherwise: &str| match one.get(name) {
            Some(Value::String(text)) => text.clone(),
            None | Some(Value::Null) => otherwise.to_owned(),
            Some(other) => other.to_string(),
        };
        note.insert("text".to_owned(), json!(words("text", "")));
        note.insert("author".to_owned(), json!(words("author", "someone")));
        note.insert("status".to_owned(), json!(status));
        note.insert(
            "parentId".to_owned(),
            one.get("parentId")
                .filter(|value| value.is_string())
                .cloned()
                .unwrap_or(Value::Null),
        );
        note.insert("fromApp".to_owned(), json!(false));
        let mut asks = Map::new();
        for name in ["intent", "scope"] {
            if let Some(text) = one.get(name).filter(|value| value.is_string()) {
                asks.insert(name.to_owned(), text.clone());
            }
        }
        for name in ["box", "pin"] {
            if let Some(object) = one.get(name).filter(|value| value.is_object()) {
                asks.insert(name.to_owned(), object.clone());
            }
        }
        // What it draws on the picture, and the blocks of the version's timeline it's about.
        for name in ["marks", "layers"] {
            if let Some(list) = one.get(name).filter(|value| value.is_array()) {
                asks.insert(name.to_owned(), list.clone());
            }
        }
        if one.get("general") == Some(&Value::Bool(true)) {
            asks.insert("general".to_owned(), json!(true));
        }
        if let Some(language) = text_of(one, "language").filter(|code| !code.is_empty()) {
            asks.insert("language".to_owned(), json!(language));
        }
        note.insert("asks".to_owned(), Value::Object(asks));
        let time = |name: &str| {
            one.get(name)
                .filter(|value| value.is_number())
                .cloned()
                .unwrap_or_else(|| json!(now_ms()))
        };
        note.insert("createdAt".to_owned(), time("createdAt"));
        note.insert("updatedAt".to_owned(), time("updatedAt"));
        let note = Value::Object(note);
        let top = is_root(&note);
        notes.insert(id.to_owned(), note);
        if top
            && status == "open"
            && (was.is_none() || reopened)
            && projects.contains(project)
            && !fresh.iter().any(|one| one == project)
        {
            fresh.push(project.to_owned());
        }
    }
    fresh
}

/// What forgetting a project's review takes: its link, its versions, its notes.
fn forget(app: &App, project: &str) {
    update(app, |state| {
        if let Some(shared) = state.get_mut("shared").and_then(Value::as_object_mut) {
            shared.remove(project);
        }
        if let Some(notes) = state.get_mut("notes").and_then(Value::as_object_mut) {
            notes.retain(|_, note| text_of(note, "project") != Some(project));
        }
    });
    if !share_going(app, project) {
        app.jobs.end(&share_key(project));
    }
}

/// Deletes the exports shared as versions other than `kept` (never the one it is, nor one someone saved), and the
/// review copies here.
pub fn clear_others(app: &App, project: &str, kept: i64) -> Vec<String> {
    let versions = versions_of(shared_of(&read(app), project));
    let keep = versions
        .iter()
        .find(|one| n_of(one) == kept)
        .and_then(|one| text_of(one, "path"))
        .map(str::to_owned);
    let mut deleted = Vec::new();
    for one in &versions {
        let path = text_of(one, "path").unwrap_or_default();
        if n_of(one) == kept || Some(path) == keep.as_deref() || path.is_empty() {
            continue;
        }
        match app.exports.delete_managed(app.store.home(), project, path) {
            Ok(Some(_)) => deleted.push(path.to_owned()),
            Ok(None) => {}
            Err(error) => crate::diag::info(
                "review",
                &format!("v{}'s export {path}: {error}", n_of(one)),
            ),
        }
    }
    let _ = std::fs::remove_dir_all(app.store.home().join("cache").join("reviews").join(project));
    if !deleted.is_empty() {
        crate::diag::info(
            "review",
            &format!(
                "{project}: v{kept} approved; deleted {} older export(s)",
                deleted.len()
            ),
        );
    }
    deleted
}

/// One look at the reviews: new notes kept, approvals and deleted links taken in.
pub async fn poll(app: &Arc<App>) -> Result<(), String> {
    let projects: HashSet<String> = app
        .store
        .visible()
        .into_iter()
        .map(|summary| summary.id)
        .collect();
    for _page in 0..20 {
        let cursor = read(app).get("cursor").cloned().unwrap_or_else(|| json!(0));
        let answer = app
            .cloud
            .query("reviews:changes", &json!({ "cursor": cursor }))
            .await
            .map_err(|error| error.message())?;
        let given = answer
            .get("notes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if given.is_empty()
            && answer.get("more") != Some(&Value::Bool(true))
            && answer
                .get("cursor")
                .is_none_or(|next| !next.is_number() || next == &cursor)
        {
            break;
        }
        let fresh = try_update(app, |state| {
            let fresh = heard(state, &given, &projects);
            if let Some(cursor) = answer.get("cursor").filter(|cursor| cursor.is_number()) {
                state.insert("cursor".to_owned(), cursor.clone());
            }
            fresh
                .into_iter()
                .map(|project| {
                    let url = state
                        .get("shared")
                        .and_then(|shared| shared.get(&project))
                        .and_then(|shared| shared.get("url"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    (project, url)
                })
                .collect::<Vec<_>>()
        })?;
        for (project, url) in fresh {
            app.feed.publish_about(
                "notes",
                "new review notes",
                Some(&project),
                Severity::Info,
                Some(json!({ "url": url })),
            );
        }
        if answer.get("more") != Some(&Value::Bool(true)) {
            break;
        }
    }
    let before = read(app);
    let rows = app
        .cloud
        .query("reviews:open", &json!({}))
        .await
        .map_err(|error| error.message())?;
    let Some(rows) = rows.as_array() else {
        return Err("the open reviews list was invalid".to_owned());
    };
    // A link deleted on another computer or the review page: forgotten here too (only from a whole list).
    if rows.len() < 1000 {
        let alive: HashSet<&str> = rows
            .iter()
            .filter_map(|row| text_of(row, "reviewId"))
            .collect();
        for (project, was) in before
            .get("shared")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            let review = text_of(was, "reviewId").unwrap_or_default();
            let still = shared_of(&read(app), project)
                .and_then(|now| text_of(now, "reviewId"))
                .map(str::to_owned);
            if alive.contains(review)
                || share_going(app, project)
                || still.as_deref() != Some(review)
            {
                continue;
            }
            // Dec 18: links deleted elsewhere left local exports pointing to review downloads.
            if app.reviews.removing.lock().contains(project) {
                continue;
            }
            forget(app, project);
            crate::diag::info(
                "review",
                &format!(
                    "{project}: its review link was deleted elsewhere ({}); forgotten here",
                    text_of(was, "url").unwrap_or_default()
                ),
            );
            let app = Arc::clone(app);
            let project = project.clone();
            tokio::spawn(async move {
                let prefix = format!("edit/reviews/{project}/");
                if let Err(error) = rescue_exports(&app, &project, &prefix, None).await {
                    crate::diag::warn(
                        "review",
                        &format!("{project}: rescuing review exports: {error}"),
                    );
                }
            });
        }
    }
    for row in rows {
        let Some(project) = text_of(row, "sourceId") else {
            continue;
        };
        let Some(was) = shared_of(&read(app), project).cloned() else {
            continue;
        };
        let approved = row.get("approved").cloned().unwrap_or(Value::Null);
        let version = |value: &Value| value.get("version").and_then(Value::as_i64);
        if was.get("approved").and_then(version) == version(&approved) {
            continue;
        }
        update(app, |state| {
            if let Some(shared) = state
                .get_mut("shared")
                .and_then(|shared| shared.get_mut(project))
                .and_then(Value::as_object_mut)
            {
                shared.insert("approved".to_owned(), approved.clone());
            }
        });
        if let Some(version) = version(&approved) {
            clear_others(app, project, version);
        }
    }
    // Fixes a version carries that the review didn't take when it went up: tried again.
    if let Err(error) = crate::feedback::resolve_carried(app, None).await {
        crate::diag::warn(
            "review",
            &format!("marking the notes a shared version carries as fixed: {error}"),
        );
    }
    Ok(())
}

/// The safety net under `poll`: every shared review read whole and compared with the notes Edit has. An open note
/// from a reviewer Edit never heard is taken in now and said loudly. The projects it found notes for.
pub async fn reconcile(app: &Arc<App>) -> Vec<String> {
    reconcile_round(app, None).await
}

async fn reconcile_round(app: &Arc<App>, round: Option<&crate::outages::Round<'_>>) -> Vec<String> {
    let projects: HashSet<String> = app
        .store
        .visible()
        .into_iter()
        .map(|summary| summary.id)
        .collect();
    let mut found = Vec::new();
    let state = read(app);
    for (project, shared) in state
        .get("shared")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        if shared
            .get("approved")
            .is_some_and(|approved| !approved.is_null())
            || !projects.contains(project)
        {
            continue;
        }
        let review = match app
            .cloud
            .query("reviews:get", &json!({ "sourceId": project }))
            .await
        {
            Ok(review) => review,
            Err(error) => {
                if round.is_some_and(|probe| probe.quiet(&error.message())) {
                    break;
                }
                crate::diag::warn(
                    "review",
                    &format!("checking {project}'s review: {}", error.message()),
                );
                continue;
            }
        };
        let known = read(app);
        let missed: Vec<Value> = review
            .get("notes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|one| {
                let id = text_of(one, "noteId");
                id.is_some_and(|id| known.get("notes").and_then(|notes| notes.get(id)).is_none())
                    && one.get("fromApp") != Some(&Value::Bool(true))
                    && one.get("deleted") != Some(&Value::Bool(true))
                    && is_root(one)
                    && text_of(one, "status") == Some("open")
            })
            .cloned()
            .collect();
        if missed.is_empty() {
            continue;
        }
        update(app, |state| heard(state, &missed, &projects));
        let mut who: Vec<String> = Vec::new();
        for one in &missed {
            let author = text_of(one, "author").unwrap_or("someone").to_owned();
            if !who.contains(&author) {
                who.push(author);
            }
        }
        let title = app
            .store
            .get(project)
            .map(|live| live.project.name.clone())
            .or_else(|| text_of(&review, "title").map(str::to_owned))
            .unwrap_or_else(|| project.clone());
        let message = format!(
            "{} open note{} from {} on “{title}” weren't heard until now: they're in, and the agent picks them up ({})",
            missed.len(),
            if missed.len() == 1 { "" } else { "s" },
            who.join(", "),
            text_of(shared, "url").unwrap_or_default()
        );
        crate::diag::error("review", &message);
        app.store.events.emit_value(&json!({ "type": "review-missed", "project": project, "notes": missed.len(), "message": message }));
        found.push(project.clone());
    }
    found
}

/// The project this computer works on now and at what, for accounts' Computers page: the first that runs.
fn working_on(app: &App) -> Option<Value> {
    let first =
        |ids: Vec<String>, stage: &'static str| ids.into_iter().next().map(|id| (id, stage));
    let named = first(app.exports.running(), "Exporting")
        .or_else(|| first(app.reviews.going(), "Sharing for review"))
        .or_else(|| first(app.agent.running_projects(), "Agent working"))
        .and_then(|(id, stage)| Some((app.store.get(&id)?.project.name.clone(), stage)));
    let (title, stage) = named.or_else(|| {
        let (_, title, _) = app.script.jobs.running_list().into_iter().next()?;
        Some((title, "Writing the script"))
    })?;
    Some(json!({ "title": title, "stage": stage }))
}

/// Says this computer is open, who is signed in, whether it's busy and with what, for accounts' Computers page.
pub async fn check_in(app: &Arc<App>) -> Result<(), String> {
    let email = app.accounts.person().map(|person| person.email);
    // Dec 18: agent turns and imports were reported as idle.
    let busy = !crate::remote_actions::busy_with(app).is_empty() || !app.reviews.going().is_empty();
    app.cloud
        .mutation(
            "reviews:checkIn",
            &json!({
                "machine": crate::accounts::machine_id(), "name": app.machine, "email": email, "busy": busy,
                "working": working_on(app),
            }),
        )
        .await
        .map(|_| ())
        .map_err(|error| error.message())
}

/// Starts following the reviews: every `POLL_MS` whenever the cloud is on (at the team feed's pace when it's live,
/// and at once on its notice), and checks in as this computer as often.
pub fn start(app: &Arc<App>) {
    if app.reviews.started.swap(true, Ordering::AcqRel) {
        return;
    }
    let wake = Arc::new(Notify::new());
    let heard = Arc::clone(&wake);
    let feed = crate::team_feed::on(app, "reviews", Arc::new(move || heard.notify_one()));
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        let _feed = feed;
        let mut last_reconcile = 0u64;
        let mut first = true;
        loop {
            let woken = {
                let pause =
                    tokio::time::sleep(Duration::from_millis(if first { 5_000 } else { POLL_MS }));
                tokio::pin!(pause);
                tokio::select! {
                    () = &mut pause => false,
                    () = wake.notified() => true,
                }
            };
            first = false;
            let Some(app) = weak.upgrade() else { return };
            if !app.cloud.enabled() {
                continue;
            }
            let last = app.reviews.last_poll.load(Ordering::Acquire);
            if !woken && !crate::team_feed::due(&app, POLL_MS, last, now_ms()) {
                continue;
            }
            let Some(round) = app.relay.outages.relay_poll() else {
                continue;
            };
            app.reviews.last_poll.store(now_ms(), Ordering::Release);
            if let Err(error) = poll(&app).await {
                if !round.quiet(&error) {
                    crate::diag::warn("review", &format!("following the reviews: {error}"));
                }
                continue;
            }
            if now_ms().saturating_sub(last_reconcile) >= RECONCILE_MS {
                last_reconcile = now_ms();
                reconcile_round(&app, Some(&round)).await;
                if app.relay.outages.down(crate::outages::Destination::Relay) {
                    last_reconcile = 0;
                }
            }
        }
    });
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(6_000)).await;
        loop {
            let Some(app) = weak.upgrade() else { return };
            if let Some(round) = app
                .cloud
                .enabled()
                .then(|| app.relay.outages.relay_poll())
                .flatten()
            {
                if let Err(error) = check_in(&app).await {
                    if !round.quiet(&error) {
                        crate::diag::warn(
                            "review",
                            &format!("checking in as this computer: {error}"),
                        );
                    }
                }
            }
            drop(app);
            tokio::time::sleep(Duration::from_millis(POLL_MS)).await;
        }
    });
}

// ── Approving, deleting, fetching ──

/// Approves the latest version: the cloud notes it, and the other versions' exports here go.
pub async fn approve(app: &Arc<App>, project: &str) -> Result<Value, String> {
    let versions = versions_of(shared_of(&read(app), project));
    let Some(version) = versions.iter().map(n_of).max() else {
        return Err("this project hasn't been shared for review".to_owned());
    };
    let answer = app
        .cloud
        .mutation(
            "reviews:approve",
            &json!({ "sourceId": project, "version": version, "by": app.machine }),
        )
        .await
        .map_err(|error| error.message())?;
    let approved = answer.get("approved").cloned().unwrap_or(Value::Null);
    update(app, |state| {
        if let Some(shared) = state
            .get_mut("shared")
            .and_then(|shared| shared.get_mut(project))
            .and_then(Value::as_object_mut)
        {
            shared.insert("approved".to_owned(), approved);
        }
    });
    let deleted = clear_others(app, project, version);
    Ok(json!({ "version": version, "deleted": deleted }))
}

/// Older servers kept a local export's sole cloud copy as a review download.
/// Its record must point at an independent, verified archive before the
/// remote mutation is allowed to schedule deletion of that download.
async fn rescue_export(
    app: &Arc<App>,
    project: &str,
    record: &ExportRecord,
    from: &str,
    removed: bool,
) -> Result<(), String> {
    use sha2::{Digest, Sha256};

    let name = file_name(&record.path).unwrap_or_else(|| "export.mp4".to_owned());
    // Dec 18: a second Mac needs to find the archive the deleting Mac made.
    let key = format!("edit/exports/{project}/{:x}/{name}", Sha256::digest(from));
    let legacy = format!("edit/exports/{project}/{name}");
    for archive in std::iter::once(&key).chain(removed.then_some(&legacy)) {
        if app
            .cloud
            .head(archive)
            .await
            .map_err(|e| e.to_string())?
            .is_some_and(|head| {
                head.size > 0 && record.bytes.is_none_or(|bytes| bytes == head.size)
            })
        {
            app.exports
                .repoint(app.store.home(), project, record, archive.clone())?;
            return Ok(());
        }
    }
    let saved = app
        .cloud
        .copy(from, &key)
        .await
        .map_err(|e| e.to_string())?;
    let size = match saved {
        Some(bytes) => bytes,
        None => {
            let path = Path::new(&record.path);
            crate::drives::require(path).await?;
            let meta = tokio::fs::symlink_metadata(path)
                .await
                .ok()
                .filter(|m| m.is_file() && m.len() > 0 && record.bytes == Some(m.len()));
            let Some(meta) = meta else {
                return Err(if removed {
                    format!(
                        "{} is unavailable locally and its review download is gone.",
                        record.name
                    )
                } else {
                    format!(
                        "This link may be the only copy of {}. Its cloud backup could not be made, so the link was kept.",
                        record.name
                    )
                });
            };
            app.cloud
                .upload_file(path, &key, None, Some(&app.cloud_media.stopping))
                .await
                .map_err(|error| error.to_string())?;
            meta.len()
        }
    };
    if size == 0
        || record.bytes.is_some_and(|bytes| bytes != size)
        || !app
            .cloud
            .head(&key)
            .await
            .map_err(|e| e.to_string())?
            .is_some_and(|head| head.size == size)
    {
        let message = format!("The backup of {} was not verified", record.name);
        return Err(if removed {
            message
        } else {
            format!("{message}, so the link was kept.")
        });
    }
    app.exports.repoint(app.store.home(), project, record, key)
}

async fn rescue_exports(
    app: &Arc<App>,
    project: &str,
    prefix: &str,
    shared: Option<&Value>,
) -> Result<(), String> {
    let listed = app.exports.list(app.store.home(), project);
    for (record, _) in &listed {
        let Some(from) = record
            .cloud_key
            .as_deref()
            .filter(|key| key.starts_with(prefix))
        else {
            continue;
        };
        if let Err(error) = rescue_export(app, project, record, from, shared.is_none()).await {
            if shared.is_some() {
                return Err(error);
            }
            crate::diag::warn(
                "review",
                &format!("{project}: rescuing review exports: {error}"),
            );
        }
    }
    // A different computer's legacy records use the original basename.
    // Never overwrite an existing archive at that address.
    for version in versions_of(shared) {
        let (Some(path), Some(timeline)) =
            (text_of(&version, "path"), text_of(&version, "timeline"))
        else {
            continue;
        };
        if listed.iter().any(|(record, _)| record.path == path) {
            continue;
        }
        let Some(name) = file_name(path) else {
            continue;
        };
        let full = full_key_of(&format!("{prefix}{timeline}"), path);
        let archive = format!("edit/exports/{project}/{name}");
        if app
            .cloud
            .head(&archive)
            .await
            .map_err(|e| e.to_string())?
            .is_some()
        {
            continue;
        }
        let Some(source) = app.cloud.head(&full).await.map_err(|e| e.to_string())? else {
            continue;
        };
        if app
            .cloud
            .copy(&full, &archive)
            .await
            .map_err(|e| e.to_string())?
            != Some(source.size)
        {
            return Err(format!(
                "Could not preserve {name} for the computer that exported it. The link was kept."
            ));
        }
    }
    Ok(())
}

/// Deletes the project's review link for good: the review, every version, note and reply, its files under
/// `edit/reviews/<project>/`, and what this computer kept of it. The exports here stay.
pub async fn remove_link(app: &Arc<App>, project: &str) -> Result<Value, String> {
    if share_going(app, project) {
        return Err(
            "this project is being shared now: delete the link once that's done".to_owned(),
        );
    }
    let Some(shared) = shared_of(&read(app), project).cloned() else {
        return Err("this project has no review link to delete".to_owned());
    };
    if !app.reviews.removing.lock().insert(project.to_owned()) {
        return Err("this project's review link is already being deleted".to_owned());
    }
    struct Removing<'a>(&'a App, &'a str);
    impl Drop for Removing<'_> {
        fn drop(&mut self) {
            self.0.reviews.removing.lock().remove(self.1);
        }
    }
    let _guard = Removing(app, project);
    async {
        let prefix = format!("edit/reviews/{project}/");
        rescue_exports(app, project, &prefix, Some(&shared)).await?;
        let answer = app
            .cloud
            .mutation("reviews:remove", &json!({ "sourceId": project }))
            .await
            .map_err(|error| error.message())?;
        let mut keys: Vec<String> = answer
            .get("keys")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|key| key.starts_with(&prefix))
            .map(str::to_owned)
            .collect();
        let mut files = 0;
        match app.cloud.list(&prefix).await {
            Ok(listed) => {
                for object in listed {
                    if !keys.contains(&object.key) {
                        keys.push(object.key);
                    }
                }
                match app.cloud.remove(&keys).await {
                    Ok(()) => files = keys.len(),
                    Err(error) => crate::diag::info("review", &format!("{project}: the deleted review's {} files: {error}; the cleanup deletes them", keys.len())),
                }
            }
            Err(error) => crate::diag::info("review", &format!("{project}: the deleted review's {} files: {error}; the cleanup deletes them", keys.len())),
        }
        forget(app, project);
        let _ = std::fs::remove_dir_all(app.store.home().join("cache").join("reviews").join(project));
        let removed = answer.get("removed") == Some(&Value::Bool(true));
        let count = |name: &str| answer.get(name).and_then(Value::as_u64).unwrap_or(0);
        let name = app.store.get(project).map_or_else(|| project.to_owned(), |live| live.project.name.clone());
        crate::diag::info(
            "review",
            &format!(
                "{name}: review link deleted ({}, {}; {files} files deleted)",
                text_of(&shared, "url").unwrap_or_default(),
                if removed {
                    format!("{} versions, {} notes and replies", count("versions"), count("notes"))
                } else {
                    "already gone from the cloud".to_owned()
                }
            ),
        );
        Ok(json!({ "removed": removed, "versions": count("versions"), "notes": count("notes"), "files": files }))
    }
    .await
}

fn file_name(path: &str) -> Option<String> {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

/// The exact video a reviewer is shown for the latest version, downloaded beside the export it was made from (or the
/// home's exports folder when that folder is gone).
pub async fn pull_review_file(app: &Arc<App>, project: &str) -> Result<Value, String> {
    let Some(newest) = newest_version(app, project) else {
        return Err("nothing is up on this project's review yet".to_owned());
    };
    let n = n_of(&newest);
    let key = format!(
        "edit/reviews/{project}/{}/video.mp4",
        text_of(&newest, "timeline").unwrap_or_default()
    );
    let path = text_of(&newest, "path").unwrap_or_default();
    let exported = Path::new(path);
    crate::drives::require(exported).await?;
    let folder = exported
        .parent()
        .filter(|folder| !path.is_empty() && folder.is_dir());
    let name = if path.is_empty() {
        format!("review-v{n}.mp4")
    } else {
        let stem = exported
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        format!("{stem}-review-v{n}.mp4")
    };
    let dest = match folder {
        Some(folder) => folder.join(&name),
        None => app.store.home().join("exports").join(&name),
    };
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    app.cloud
        .download(&key, &dest, None)
        .await
        .map_err(|error| error.to_string())?;
    let bytes = std::fs::metadata(&dest).map_or(0, |meta| meta.len());
    Ok(json!({ "path": dest.to_string_lossy(), "version": n, "bytes": bytes }))
}

/// The newest whole export gone from this computer but kept in the cloud, downloaded back to where it was made.
pub async fn fetch_export(app: &Arc<App>, project: &str) -> Result<Value, String> {
    let newest = app
        .exports
        .list(app.store.home(), project)
        .into_iter()
        .map(|(record, _)| record)
        .filter(|record| {
            record.cloud_key.is_some()
                && crate::drives::answering(&record.path)
                && !Path::new(&record.path).exists()
        })
        .max_by_key(|record| record.finished_ms);
    let Some(newest) = newest else {
        return Err("every export of this project is on this computer already, or none is kept in the cloud".to_owned());
    };
    let path = Path::new(&newest.path);
    let dest = match path.parent() {
        Some(folder) if !folder.as_os_str().is_empty() && folder.is_dir() => path.to_path_buf(),
        _ => app
            .store
            .home()
            .join("exports")
            .join(file_name(&newest.path).unwrap_or_else(|| format!("{project}.mp4"))),
    };
    let bytes = restore_export(app, &newest, &dest).await?;
    Ok(json!({ "path": dest.to_string_lossy(), "bytes": bytes }))
}

/// The project whose review `input` names (a feedback link or a review id): this computer's shares first, then the
/// team's open reviews.
pub async fn review_target(app: &App, input: &str) -> Result<String, String> {
    let text = input.trim();
    if text.is_empty() {
        return Err("name the review by its link or id".to_owned());
    }
    // Never resolve a partial or empty token to the first matching project.
    let token = |url: &str| -> Option<String> {
        let parsed = reqwest::Url::parse(url).ok()?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return None;
        }
        let code = parsed.path().strip_prefix("/r/")?.trim_end_matches('/');
        (!code.is_empty()
            && code
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')))
        .then(|| code.to_owned())
    };
    let code = token(text);
    let matches = |url: &str, review: Option<&str>| match &code {
        Some(code) => token(url).as_ref() == Some(code),
        None => review == Some(text),
    };
    for (project, shared) in read(app)
        .get("shared")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        if matches(
            text_of(shared, "url").unwrap_or_default(),
            text_of(shared, "reviewId"),
        ) {
            return Ok(project.clone());
        }
    }
    if app.cloud.enabled() {
        if let Ok(rows) = app.cloud.query("reviews:open", &json!({})).await {
            for row in rows.as_array().into_iter().flatten() {
                if matches(
                    text_of(row, "url").unwrap_or_default(),
                    text_of(row, "reviewId"),
                ) {
                    if let Some(source) = text_of(row, "sourceId") {
                        return Ok(source.to_owned());
                    }
                }
            }
        }
    }
    Err(match code {
        None => format!("no open review {text} (use its feedback link)"),
        Some(_) => "that review link isn't one of the team's open reviews".to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resumed_opening_never_reuses_the_whole_video_or_a_different_span() {
        let plan = edit_engine::export::Plan {
            start: 0,
            end: 60,
            width: 1280,
            height: 720,
            audio: true,
            focus: None,
        };
        let mut record: ExportRecord = serde_json::from_value(json!({
            "path":"cut.mp4","name":"cut","finished_ms":1,"seconds":4.,"frames":120,"format":"mp4"
        }))
        .expect("record");
        assert!(!same_span(&record, &plan));
        record.frames = 60;
        record.start = Some(30);
        assert!(!same_span(&record, &plan));
        record.start = Some(0);
        assert!(same_span(&record, &plan));
    }

    #[test]
    fn restart_after_publication_keeps_every_download() {
        use crate::jobs::Jobs;
        let home = tempfile::tempdir().expect("home");
        let jobs = Jobs::new(home.path());
        let share = jobs.begin("share", "one", Map::new(), "", Some("publishing"));
        let codes = ["en", "es", "de"];
        jobs.hand_off(
            &share,
            "full",
            "one",
            codes.map(|code| (code, one("language", json!(code)))),
            Some("uploading"),
            Some(Settled::default()),
        );
        drop(jobs);
        let loaded = Jobs::new(home.path());
        assert_eq!(loaded.get(&share).expect("share").state, State::Done);
        for code in codes {
            let row = loaded
                .get(&crate::jobs::key_of("full", "one", code))
                .expect("upload");
            assert_eq!(row.args.get("language"), Some(&json!(code)));
            assert_eq!(row.state, State::Running);
        }
    }

    #[test]
    fn review_durations_round_only_exact_midpoints_up() {
        assert_eq!(review_seconds(10.25), "10.3");
        assert_eq!(review_seconds(10.35), "10.3");
        assert_eq!(review_seconds(10.75), "10.8");
    }

    #[test]
    fn a_share_follows_export_phases_until_cancelled() {
        let reviews = Reviews::default();
        reviews.say("p", "starting");
        for (event, line) in [
            (json!({"state":"queued"}), "queued for export"),
            (
                json!({"state":"queued","waiting":"making a graphic"}),
                "making a graphic",
            ),
            (
                json!({"state":"running","phase":"cutting the footage"}),
                "cutting the footage",
            ),
            (json!({"state":"running","progress":0.835}), "exporting 84%"),
        ] {
            reviews.export_status("p", &event);
            assert_eq!(reviews.sharing.lock().get("p").unwrap(), line);
        }
        reviews.say("p", "cancelling");
        reviews.export_status("p", &json!({"state":"running"}));
        assert_eq!(reviews.sharing.lock().get("p").unwrap(), "cancelling");
    }

    #[test]
    fn translated_download_only_updates_the_same_versions_language() {
        let old = json!([{"code":"en","original":true},{"code":"es","key":"v1/es/video.mp4"},{"code":"de","key":"v1/de/video.mp4"}]);
        assert!(with_language_full(Some(&old), "es", "v2/es/full.mp4").is_err());
        assert!(with_language_full(Some(&old), "es", "v1/full.mp4").is_err());
        assert!(with_language_full(Some(&old), "es", "full.mp4").is_err());
        assert!(!own_copy("edit/exports/other/old.mp4", "p", "old.mp4"));
        assert!(!own_copy("edit/reviews/p/key/poster.jpg", "p", "old.mp4"));
        assert!(with_language_full(Some(&old), "en", "v1/full.mp4").is_err());
        let added = with_language_full(Some(&old), "es", "v1/es/full.mp4")
            .expect("same version")
            .expect("new download");
        assert_eq!(added.pointer("/1/fullKey"), Some(&json!("v1/es/full.mp4")));
        assert_eq!(added.pointer("/2"), old.pointer("/2"));
        assert_eq!(
            with_language_full(Some(&added), "es", "v1/es/full.mp4"),
            Ok(None)
        );
        assert_eq!(
            languages_of(&json!(["es", "en", "de"])),
            Some(vec!["es".into(), "en".into(), "de".into()])
        );
        assert_eq!(languages_of(&json!(["es", "es"])), None);
    }

    /// In and out points left on the timeline are an export's, not a review's: its file was made from the in point and
    /// refused for not being whole, every time (#268).
    #[test]
    fn a_share_is_of_the_whole_edit_whatever_its_in_and_out_points() {
        let mut project = Project::new("one".into(), "one".into(), Default::default());
        project.clips.push(serde_json::from_value(json!({"type":"audio","media":"m","track":"a","id":"c","start":0,"duration":900,"source_in":0})).expect("clip"));
        project.mark_in = Some(300);
        project.mark_out = Some(599);
        let plan = |options: Value| {
            let args = one("export", json!({ "options": options }));
            let (options, _) = export_asked(&args, &project).expect("settings");
            let plan = edit_engine::export::plan(&options, &project, true).expect("plan");
            (plan.start, plan.end)
        };
        assert_eq!(plan(json!({})), (0, 900));
        // The opening, asked for by its span, stays the opening.
        assert_eq!(plan(json!({ "range": [0, 120] })), (0, 120));
    }

    #[test]
    fn a_share_waiting_for_room_says_so() {
        let line = |message: &str| {
            let failure = crate::failure::Failure::new(message);
            waits_for(crate::failure::surely(&failure), message)
        };
        assert_eq!(
            line("the export failed: This export needs about 11.1 GB free and this PC has 10.9 GB. Free some space, then export it again, or export a shorter span, a smaller size or a lower quality."),
            "This export needs about 11.1 GB free and this PC has 10.9 GB. Edit goes on by itself once there's room."
        );
        assert_eq!(
            line("could not reach the relay"),
            "Waiting for the connection. The link comes by itself."
        );
    }

    #[test]
    fn review_words_follow_clip_times_speed_and_speaker() {
        let mut project = Project::new("one".into(), "one".into(), Default::default());
        project.clips.push(serde_json::from_value(json!({"type":"audio","media":"m","track":"a","id":"c","start":30,"duration":30,"source_in":10,"speed":2})).expect("clip"));
        let mut heard = crate::transcribe::Transcript::default();
        heard
            .words
            .push(crate::transcribe::Word::new("before", 9., 10.));
        let mut kept = crate::transcribe::Word::new("yes", 10.5, 11.);
        kept.speaker = Some("v1".into());
        heard.speakers.insert("v1".into(), "Witness".into());
        heard.words.push(kept);
        heard
            .words
            .push(crate::transcribe::Word::new("after", 11.9, 12.1));
        let bytes = transcript(&project, &HashMap::from([("m".into(), heard)])).expect("kept");
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).expect("words"),
            json!({"words":[{"t":"yes","s":1250,"e":1500,"who":"Witness"}]})
        );
    }

    #[test]
    fn opening_keeps_only_audible_whole_words_and_picture_spans() {
        let mut project = Project::new("one".into(), "one".into(), Default::default());
        project.clips.push(serde_json::from_value(json!({"type":"audio","media":"m","track":"a","id":"c","start":30,"duration":90,"source_in":10,"speed":2,"mutes":[{"from":10.5,"to":11.0}]})).expect("clip"));
        let mut heard = crate::transcribe::Transcript::default();
        for (text, start, end) in [
            ("private", 10.4, 10.6),
            ("secret", 10.8, 11.0),
            ("public", 11., 11.5),
            ("cut", 11.9, 12.1),
            ("later", 12.5, 13.),
        ] {
            heard
                .words
                .push(crate::transcribe::Word::new(text, start, end));
        }
        let mut clips = json!([["intro", 0, 45], ["crossing", 45, 30], ["later", 60, 60]]);
        limit_review(&mut project, &mut clips, 60);
        assert_eq!(clips, json!([["intro", 0, 45], ["crossing", 45, 15]]));
        let heard = HashMap::from([("m".into(), heard)]);
        let bytes = transcript(&project, &heard).expect("kept");
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).expect("words"),
            json!({"words":[{"t":"public","s":1500,"e":1750,"who":""}]})
        );
        limit_review(&mut project, &mut clips, 45);
        assert!(transcript(&project, &heard).is_none());
    }

    #[test]
    fn copies_are_checked_against_their_export() {
        let export = Lengths {
            video: Some(60.0),
            frames: Some(1800.0),
            audio: Some(60.0),
        };
        assert_eq!(copy_problem(&export, &export, 30.0), None);
        let short = Lengths {
            video: Some(50.0),
            ..export
        };
        assert_eq!(
            copy_problem(&short, &export, 30.0).as_deref(),
            Some("its picture runs 50.0 s, the export's 60.0 s")
        );
        let silent = Lengths {
            audio: None,
            ..export
        };
        assert_eq!(
            copy_problem(&silent, &export, 30.0).as_deref(),
            Some("it has no sound, the export has")
        );
        assert_eq!(
            copy_problem(&Lengths::default(), &export, 30.0).as_deref(),
            Some("it has no picture")
        );
    }

    #[test]
    fn full_keys_keep_the_exports_extension() {
        assert_eq!(
            full_key_of("edit/reviews/p/t", "/x/a.MOV"),
            "edit/reviews/p/t/full.mov"
        );
        assert_eq!(
            full_key_of("edit/reviews/p/t", "/x/a.mkv"),
            "edit/reviews/p/t/full.mp4"
        );
    }

    #[test]
    fn notes_heard_are_kept_and_a_reopened_one_is_fresh() {
        let mut state = Map::new();
        let projects: HashSet<String> = ["p1".to_owned()].into_iter().collect();
        let given = vec![
            json!({ "noteId": "n1", "sourceId": "p1", "reviewId": "r1", "version": 1, "anchor": { "kind": "time", "ms": 1500 }, "text": "cut this", "author": "Marc", "status": "open" }),
        ];
        assert_eq!(heard(&mut state, &given, &projects), vec!["p1".to_owned()]);
        assert_eq!(heard(&mut state, &given, &projects), Vec::<String>::new());
        let note = state
            .get("notes")
            .and_then(|notes| notes.get("n1"))
            .cloned()
            .unwrap_or(Value::Null);
        assert_eq!(note["ms"], json!(1500));
        assert_eq!(note["author"], json!("Marc"));
        let done = vec![json!({ "noteId": "n1", "sourceId": "p1", "status": "done" })];
        heard(&mut state, &done, &projects);
        assert_eq!(heard(&mut state, &given, &projects), vec!["p1".to_owned()]);
        let gone = vec![json!({ "noteId": "n1", "sourceId": "p1", "deleted": true })];
        heard(&mut state, &gone, &projects);
        assert!(state
            .get("notes")
            .and_then(|notes| notes.get("n1"))
            .is_none());
    }
}
