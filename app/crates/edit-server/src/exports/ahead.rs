//! The finished edit made before anyone asks for it. Once an agent's turn on an edit is over and nothing follows it for
//! a minute, the edit is exported as its next share would ask (the settings and watermark it was last shared with), into
//! `<cache>/ahead/<project>.mp4`, and its review copy made beside it. The export and the share that follow find both:
//! an export of an edit that hasn't changed is a twin of that file, there in a moment, and one changed since renders
//! only what changed. Then both go up, to where that share will look for them (a review's folder is named by its edit),
//! so pressing Share only publishes the link. Before, all of it began when someone pressed Share: 13 minutes at the
//! median, 20 at p90, and 9 to 19 more for the copy and its upload (32 exports and 16 shares, December). What's sent and
//! never shared goes with the relay's sweep of review files no review names (r2_sweep.ts).
//!
//! It takes nothing from anyone: on mains power, with memory to spare, no one waiting on the player and no agent at
//! work on that edit, at background priority, in a place among the exports that it gives back to any export someone
//! asks for (the chunks it made stay, so that export carries on from them, as a share carries on an upload it cut
//! short). An edit made ahead that a person then changes is made again once they've left it alone for ten minutes. Two
//! edits' files are kept.
//!
//! None of it decides anything: the export and the share run as they always do, on what's there.

use super::{
    already_made, begin_place, chunk_folder, export_bar, free_on, made_of, render_all, undrawn,
    with_mark, Arc, AtomicBool, Duration, ExportOptions, Failure, Instant, Mark, Mutex, Ordering,
    Path, PathBuf, Project, Sizes, Value, VecDeque,
};
use crate::{cloud_media::local_first::any_coming, App};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicU64;

/// Nothing following a turn for this long, the edit is made.
const AFTER_TURN: Duration = Duration::from_secs(60);
/// An edit made ahead and changed by hand is made again after this long left alone.
const AFTER_CHANGE: Duration = Duration::from_secs(10 * 60);
/// How often a busy computer is looked at again, and for how long.
const LOOK: Duration = Duration::from_secs(20);
const ROOM_MOST: Duration = Duration::from_secs(3 * 60 * 60);
/// Memory an export takes beside everything else.
const MEMORY: u64 = 2 << 30;
/// What's sent and older than this goes up again: the relay sweeps a review file no review names after a week.
const SENT_MOST: Duration = Duration::from_secs(5 * 24 * 60 * 60);
/// Edits whose files are kept.
const KEEP: usize = 2;

pub struct Ready {
    state: Mutex<State>,
    /// `AFTER_TURN` in milliseconds; 0 makes nothing ahead (tests).
    pub after_turn_ms: AtomicU64,
}

impl Default for Ready {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            after_turn_ms: AtomicU64::new(u64::try_from(AFTER_TURN.as_millis()).unwrap_or(0)),
        }
    }
}

#[derive(Default)]
struct State {
    /// Turns and changes of each edit counted, so what was waited out is known to be the last.
    moved: HashMap<String, u64>,
    line: VecDeque<String>,
    now: Option<(String, Arc<AtomicBool>)>,
    /// Edits made ahead since Edit started, or being made when a person changed them.
    made: HashSet<String>,
}

impl Ready {
    /// Stops what's being made of `project`: someone asked for it, or an agent is on it again.
    pub fn stop(&self, project: &str) {
        let mut state = self.state.lock();
        state.line.retain(|one| one != project);
        if let Some((now, stop)) = &state.now {
            if now == project {
                stop.store(true, Ordering::Release);
            }
        }
    }

    /// The edit being made ahead now.
    pub fn making(&self) -> Option<String> {
        self.state.lock().now.as_ref().map(|(now, _)| now.clone())
    }

    fn moved(&self, project: &str) -> u64 {
        let mut state = self.state.lock();
        let moved = state.moved.entry(project.to_owned()).or_insert(0);
        *moved += 1;
        *moved
    }
}

/// What's kept of an edit made ahead (`<project>.json`).
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
struct Kept {
    /// `made_of` its export, and the engine's key of the whole file (chunks.rs `whole_key`).
    made: String,
    whole: String,
    bytes: u64,
    /// Its chunk folder, which names this file as the last export.
    chunks: PathBuf,
    #[serde(default)]
    sent: Sent,
}

/// What's ready of the share to come (reviews.rs `send_ahead`).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct Sent {
    /// The review copy plays as the export does.
    pub checked: bool,
    /// Where uploads of these very files were begun, and where they're whole.
    pub begun: Vec<String>,
    pub up: Vec<String>,
}

fn dir(app: &App) -> PathBuf {
    app.store.cache_dir().join("ahead")
}

fn file(app: &App, project: &str) -> PathBuf {
    dir(app).join(format!("{project}.mp4"))
}

fn copy_file(app: &App, project: &str) -> PathBuf {
    dir(app).join(format!("{project}.copy.mp4"))
}

fn record(app: &App, project: &str) -> PathBuf {
    dir(app).join(format!("{project}.json"))
}

fn waveform_file(app: &App, project: &str) -> PathBuf {
    dir(app).join(format!("{project}.waveform"))
}

/// What the chunk folder said of the last real export, put back when a file made ahead goes unused: the next export
/// copies its unchanged chunks out of that one again.
fn before_file(app: &App, project: &str) -> PathBuf {
    dir(app).join(format!("{project}.before.json"))
}

fn kept(app: &App, project: &str) -> Option<Kept> {
    serde_json::from_slice(&std::fs::read(record(app, project)).ok()?).ok()
}

/// Hears turns end and edits change.
pub fn watch(app: &Arc<App>) {
    let weak = Arc::downgrade(app);
    let mut events = app.store.events.subscribe();
    tokio::spawn(async move {
        loop {
            let event = match events.recv().await {
                Ok(event) => event,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            };
            let Some(app) = weak.upgrade() else { return };
            let after_turn = app.exports.ahead.after_turn_ms.load(Ordering::Relaxed);
            if after_turn == 0 {
                continue;
            }
            if let Some(change) = &event.change {
                let making = app.exports.ahead.making().as_deref() == Some(change.id.as_str());
                if making {
                    app.exports.ahead.stop(&change.id);
                    app.exports
                        .ahead
                        .state
                        .lock()
                        .made
                        .insert(change.id.clone());
                }
                if making || app.exports.ahead.state.lock().made.contains(&change.id) {
                    ask_after(&app, &change.id, AFTER_CHANGE);
                }
                continue;
            }
            if !event.text.contains("\"type\":\"agent\"") {
                continue;
            }
            let Ok(said) = serde_json::from_str::<Value>(&event.text) else {
                continue;
            };
            if said.get("event").and_then(Value::as_str) != Some("status") {
                continue;
            }
            let Some(project) = said.get("project").and_then(Value::as_str) else {
                continue;
            };
            // A sub-agent's turns (`<project>~review`) are the project's.
            let project = project.split('~').next().unwrap_or(project);
            if said.get("running") == Some(&Value::Bool(false)) {
                ask_after(&app, project, Duration::from_millis(after_turn));
            } else {
                app.exports.ahead.moved(project);
                app.exports.ahead.stop(project);
            }
        }
    });
}

/// Asks for `project` once nothing has moved on it for `after`.
fn ask_after(app: &Arc<App>, project: &str, after: Duration) {
    let moved = app.exports.ahead.moved(project);
    let (weak, project) = (Arc::downgrade(app), project.to_owned());
    tokio::spawn(async move {
        tokio::time::sleep(after).await;
        let Some(app) = weak.upgrade() else { return };
        if app.exports.ahead.state.lock().moved.get(&project) == Some(&moved) {
            ask(&app, &project);
        }
    });
}

/// Puts `project` in line to be made.
pub fn ask(app: &Arc<App>, project: &str) {
    {
        let mut state = app.exports.ahead.state.lock();
        if !state.line.iter().any(|one| one == project) {
            state.line.push_back(project.to_owned());
        }
    }
    next(app);
}

fn next(app: &Arc<App>) {
    let (project, stop) = {
        let mut state = app.exports.ahead.state.lock();
        if state.now.is_some() {
            return;
        }
        let Some(project) = state.line.pop_front() else {
            return;
        };
        let stop = Arc::new(AtomicBool::new(false));
        state.now = Some((project.clone(), Arc::clone(&stop)));
        (project, stop)
    };
    let app = Arc::clone(app);
    tokio::spawn(async move {
        match make(&app, &project, &stop).await {
            Ok(true) => {
                app.exports.ahead.state.lock().made.insert(project.clone());
            }
            Ok(false) => {}
            Err(_) if stop.load(Ordering::Acquire) => {}
            Err(why) => crate::diag::info(
                "export",
                &format!("{project}: not made ahead ({why}); it's made when it's asked for"),
            ),
        }
        app.exports.ahead.state.lock().now = None;
        next(&app);
    });
}

fn stopped(stop: &AtomicBool) -> Result<(), String> {
    if stop.load(Ordering::Acquire) {
        Err("cancelled".to_owned())
    } else {
        Ok(())
    }
}

/// Waits until this computer has the room to spare, and every recording `project` uses is the copy that's kept: one
/// made from what came in would be rendered again once that lands.
async fn until_free(app: &Arc<App>, project: &str, stop: &AtomicBool) -> Result<(), String> {
    let began = Instant::now();
    loop {
        stopped(stop)?;
        let settled = !app
            .store
            .get(project)
            .is_some_and(|live| any_coming(app, &live.project.media));
        let room = if settled {
            let headroom = &app.platform.headroom;
            headroom.may_run(crate::headroom::Size::Small, Some(MEMORY))
        } else {
            Err("its footage is still being made smaller".to_owned())
        };
        let Err(why) = room else {
            app.blocks.wait_for_viewer_rest(stop, None).await;
            return stopped(stop);
        };
        if began.elapsed() > ROOM_MOST {
            return Err(why);
        }
        tokio::time::sleep(LOOK).await;
    }
}

async fn make(app: &Arc<App>, project: &str, stop: &Arc<AtomicBool>) -> Result<bool, String> {
    until_free(app, project, stop).await?;
    now(app, project, stop).await
}

/// Makes `project` as it is now, whatever else the computer does: whether there was anything to make.
pub async fn now(app: &Arc<App>, project: &str, stop: &Arc<AtomicBool>) -> Result<bool, String> {
    let idle =
        |app: &App| !app.exports.busy(project) && !crate::agent::work_continues(app, project);
    if !idle(app) || app.store.get(project).is_none() {
        return Ok(false);
    }
    use crate::effects::ready;
    if !ready::unready(app, project, None).await?.is_empty() {
        ready::renders(app, project, None, ready::MOST, Some(stop)).await?;
    }
    ready::smoothing(app, project, ready::MOST, Some(stop)).await?;
    let Some(live) = app.store.get(project).filter(|_| idle(app)) else {
        return Ok(false);
    };
    let (options, watermark) = crate::reviews::next_export(app, &live.project).await?;
    let mark = match &watermark {
        Some(mark) => Some(super::resolve_mark(app, mark).await?),
        None => None,
    };
    let last = kept(app, project);
    let (worker, stopping, edit) = (Arc::clone(app), Arc::clone(stop), Arc::clone(&live.project));
    let made = tokio::task::spawn_blocking(move || {
        export(&worker, &edit, &options, mark.as_ref(), &stopping).map_err(|failed| failed.message)
    })
    .await
    .map_err(|error| error.to_string())??;
    if made == Made::Nothing {
        return Ok(false);
    }
    if made == Made::Now {
        for key in last.iter().flat_map(|last| &last.sent.begun) {
            if !last.as_ref().is_some_and(|last| last.sent.up.contains(key)) {
                app.cloud.forget_upload(key).await;
            }
        }
    }
    if let Err(why) = send(app, &live.project, stop).await {
        if !stop.load(Ordering::Acquire) {
            crate::diag::info("review", &format!("{project}: not sent ahead ({why})"));
        }
    }
    Ok(made == Made::Now)
}

/// Readies the share of what's made ahead of `edit`, as far as it isn't yet.
async fn send(app: &Arc<App>, edit: &Project, stop: &Arc<AtomicBool>) -> Result<(), String> {
    let id = edit.id.as_str();
    let (exported, copy) = (file(app, id), copy_file(app, id));
    let Some(mut ready) = kept(app, id).filter(|_| exported.is_file() && copy.is_file()) else {
        return Ok(());
    };
    let mut sent = ready.sent.clone();
    crate::reviews::send_ahead(
        app,
        edit,
        [&exported, &copy, &waveform_file(app, id)],
        stop,
        &mut sent,
        &mut |sent| {
            ready.sent = sent.clone();
            keep(app, id, &ready)
        },
    )
    .await
}

fn keep(app: &App, project: &str, kept: &Kept) -> Result<(), String> {
    let text = serde_json::to_vec(kept).map_err(|error| error.to_string())?;
    crate::files::write_atomic(&record(app, project), &text).map_err(|error| error.to_string())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Made {
    Now,
    /// It was, the last time.
    Before,
    /// It's exported, or can't be.
    Nothing,
}

fn export(
    app: &Arc<App>,
    project: &Project,
    options: &ExportOptions,
    mark: Option<&Mark>,
    stop: &Arc<AtomicBool>,
) -> Result<Made, Failure> {
    let failed = Failure::new;
    let id = project.id.as_str();
    if crate::missing_media::held(app.store.home(), project).is_some() {
        return Ok(Made::Nothing);
    }
    let plan = edit_engine::render::export_plan(project, options).map_err(failed)?;
    if undrawn(project, plan.start, plan.end).is_some()
        || already_made(app, project, options, None, mark).is_some()
    {
        return Ok(Made::Nothing);
    }
    let marked = match mark {
        Some(mark) => with_mark(project, &plan, mark).map_err(failed)?,
        None => project.clone(),
    };
    let (made, output) = (made_of(app, &marked, options), file(app, id));
    let there = std::fs::metadata(&output).map(|meta| meta.len()).ok();
    if kept(app, id).is_some_and(|kept| kept.made == made && Some(kept.bytes) == there) {
        return Ok(Made::Before);
    }
    let (cache, folder) = (app.store.cache_dir(), dir(app));
    std::fs::create_dir_all(&folder).map_err(|error| failed(error.to_string()))?;
    let fps = options.fps.map_or_else(|| marked.fps(), f64::from);
    let sizes = Sizes {
        // The room its twin takes on a disk that can't share it, and as much again left alone.
        bytes: export_bar::expected_bytes(options, &plan, fps, None).saturating_mul(3),
        ..Sizes::default()
    };
    let device = |path: &Path| export_bar::device_of(path);
    if let Some(short) = export_bar::room_for(sizes, &cache, &folder, &free_on, &device) {
        return Err(failed(short));
    }
    let Some(_place) = begin_place(app, stop, {
        let (weak, id, stop) = (Arc::downgrade(app), id.to_owned(), Arc::clone(stop));
        Arc::new(move || {
            // Someone's export wants the place: this one goes on after it, from the chunks it made.
            stop.store(true, Ordering::Release);
            if let Some(app) = weak.upgrade() {
                app.exports.ahead.state.lock().line.push_back(id.clone());
            }
        })
    }) else {
        return Ok(Made::Nothing);
    };
    let span = crate::trace::job(
        "export",
        "export made ahead",
        crate::trace::Options {
            subject: Some(id.to_owned()),
            title: Some(marked.name.clone()),
            ..crate::trace::Options::default()
        },
    );
    let chunks = edit_engine::render::chunk_name(&marked, options, &plan);
    let chunk_dir = chunk_folder(&cache, chunks.as_deref().unwrap_or(id));
    let _inputs = crate::file_pins::pin(
        marked
            .media
            .iter()
            .filter(|media| !media.path.contains("://"))
            .map(|media| Path::new(&media.path))
            .chain([chunk_dir.as_path(), output.as_path()]),
    );
    if edit_engine::chunks::output_of(&chunk_dir).is_none_or(|last| last != output) {
        let before = before_file(app, id);
        let _ = std::fs::remove_file(&before);
        let _ = std::fs::copy(chunk_dir.join(edit_engine::chunks::MANIFEST), before);
    }
    let began = Instant::now();
    let ended = render_all(
        app,
        &marked,
        options,
        &plan,
        &output,
        id,
        stop,
        &span,
        &chunk_dir,
        &folder,
        &mut false,
        true,
        &|_, _, _| {},
    );
    if let Err(error) = ended {
        span.end("failed", Some(&error.message));
        return Err(error);
    }
    let (whole, bytes) = (
        edit_engine::chunks::whole_of(&chunk_dir).unwrap_or_default(),
        std::fs::metadata(&output).map_or(0, |meta| meta.len()),
    );
    let _ = std::fs::remove_file(copy_file(app, id));
    let _ = std::fs::remove_file(waveform_file(app, id));
    let kept = Kept {
        made,
        whole,
        bytes,
        chunks: chunk_dir.clone(),
        sent: Sent::default(),
    };
    keep(app, id, &kept).map_err(failed)?;
    keep_newest(app, id);
    let exported = began.elapsed();
    let copied = crate::reviews::copy_ahead(&chunk_dir, &output, &copy_file(app, id), stop);
    crate::diag::info(
        "export",
        &format!(
            "{}: {} frames made ahead in {:.0} s{}",
            marked.name,
            plan.end - plan.start,
            exported.as_secs_f64(),
            match copied {
                Ok(true) => format!(
                    ", its review copy in {:.0} s",
                    (began.elapsed() - exported).as_secs_f64()
                ),
                Ok(false) => String::new(),
                Err(why) => format!(" (no review copy: {why})"),
            }
        ),
    );
    span.end("ok", None);
    Ok(Made::Now)
}

/// Only the last edits' files stay.
fn keep_newest(app: &App, just: &str) {
    let mut all: Vec<(std::time::SystemTime, String)> = std::fs::read_dir(dir(app))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let project = name.strip_suffix(".json")?;
            let project = (!project.ends_with(".before")).then(|| project.to_owned())?;
            Some((entry.metadata().ok()?.modified().ok()?, project))
        })
        .filter(|(_, project)| project != just)
        .collect();
    all.sort();
    let over = (all.len() + 1).saturating_sub(KEEP);
    for (_, project) in all.into_iter().take(over) {
        drop_all(app, &project);
    }
}

fn drop_all(app: &App, project: &str) {
    let ahead = file(app, project);
    if crate::file_pins::pinned(&ahead) {
        return;
    }
    let before = before_file(app, project);
    if let Some(kept) = kept(app, project) {
        if edit_engine::chunks::output_of(&kept.chunks).is_some_and(|last| last == ahead) {
            let _ = std::fs::copy(&before, kept.chunks.join(edit_engine::chunks::MANIFEST));
        }
    }
    let more = [copy_file(app, project), waveform_file(app, project)];
    for path in [ahead, record(app, project), before]
        .into_iter()
        .chain(more)
    {
        let _ = std::fs::remove_file(path);
    }
}

/// An export of `project` ended: its file is what the next one reuses now, so the one made ahead goes.
pub fn used(app: &App, project: &str, chunk_dir: &Path) {
    let ahead = file(app, project);
    if ahead.exists() && edit_engine::chunks::output_of(chunk_dir).is_some_and(|now| now != ahead) {
        let _ = std::fs::remove_file(ahead);
        let _ = std::fs::remove_file(before_file(app, project));
    }
}

/// What was made ahead when `exported` turned out to be that very file.
fn of(app: &App, project: &str, exported: &Path) -> Option<Kept> {
    let chunk_dir = chunk_folder(&app.store.cache_dir(), project);
    kept(app, project).filter(|kept| {
        !kept.whole.is_empty()
            && edit_engine::chunks::whole_of(&chunk_dir).as_deref() == Some(kept.whole.as_str())
            && edit_engine::chunks::output_of(&chunk_dir).as_deref() == Some(exported)
    })
}

/// The review copy made ahead of what `exported` turned out to be, put at `copy`: whether it was checked too, or `None`
/// when there's none.
pub fn copy_into(app: &App, project: &str, exported: &Path, copy: &Path) -> Option<bool> {
    let kept = of(app, project, exported)?;
    let partial = copy.with_extension("partial.mp4");
    let never = AtomicBool::new(false);
    edit_engine::twin::copy(&copy_file(app, project), &partial, &never, &mut |_| {}).ok()?;
    std::fs::rename(&partial, copy).ok()?;
    Some(kept.sent.checked)
}

/// The waveform of the review copy made ahead of `exported`.
pub fn waveform_of(app: &App, project: &str, exported: &Path) -> Option<Vec<u8>> {
    of(app, project, exported).and_then(|_| std::fs::read(waveform_file(app, project)).ok())
}

/// Whether `file`, a twin of one made ahead of `exported`, is up at `key` whole. One whose upload was cut short goes on
/// from the parts that are up.
pub async fn is_up(app: &App, project: &str, exported: &Path, file: &Path, key: &str) -> bool {
    let Some(kept) = of(app, project, exported) else {
        return false;
    };
    let recent = file_age(&copy_file(app, project)).is_some_and(|age| age < SENT_MOST);
    let has = |keys: &[String]| keys.iter().any(|one| one == key);
    if has(&kept.sent.begun) && !has(&kept.sent.up) {
        app.cloud.hand_upload(key, file).await;
    }
    recent && has(&kept.sent.up)
}

fn file_age(path: &Path) -> Option<Duration> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .elapsed()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_later_turn_or_change_is_what_is_waited_out() {
        let ready = Ready::default();
        let first = ready.moved("p1");
        assert_ne!(first, ready.moved("p1"));
        assert_eq!(ready.moved("p2"), 1);
        let stop = Arc::new(AtomicBool::new(false));
        ready.state.lock().now = Some(("p1".to_owned(), Arc::clone(&stop)));
        ready.stop("p2");
        assert!(!stop.load(Ordering::Acquire));
        assert_eq!(ready.making().as_deref(), Some("p1"));
        ready.stop("p1");
        assert!(stop.load(Ordering::Acquire));
    }
}
