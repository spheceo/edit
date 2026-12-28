//! Rendering effects (effects.ts `renderSoon`, `startRenders`, `renderNow`, `place`): once an effect's code has
//! stayed the same for six seconds, each effect on the timeline whose render isn't of its code now is drawn frame by
//! frame at the project's size and made into a video, which takes its still's place under the same media id
//! (`Media::effect_key` its code's version), so the engine plays and exports it as footage.
//!
//! A render has a GPU turn or a software-only turn. Browser renders yield
//! between complete chunks, keeping each one across interruptions. Each is
//! drawn the first way that applies:
//! - **Edit's compositor** (`edit_engine::fast_effect`): a folder of `scene.json` (text and solids) and no page, drawn
//!   on the GPU and streamed straight into FFmpeg;
//! - **WebKit** (`browser::webkit`), for the pages `webkit_draws` selects. On Linux, a page with no WebGL
//!   (`chunks::software`) draws on the GPU in the card's turn and on the CPU in a software turn. GStreamer decodes
//!   footage on the CPU (gst-libav). On a Mac the helper makes the video itself on
//!   VideoToolbox (`encode`, plain first, stacked again only when a frame came out see-through), elsewhere it writes
//!   straight RGBA frames into FFmpeg's input pipe;
//! - **Chrome**, for pages `webkit_draws` leaves there, or when WebKit is unavailable or fails.
//!
//! What it makes is what effects.ts made: H.264 at the project's size and rate, BT.709 TV range, a keyframe every half
//! second, no B-frames, at most twice the best export's bitrate; with see-through parts stacked (the picture with its
//! colour premultiplied above its alpha as grey, `Media::stacked_alpha`). A stacked render whose alpha is clear on
//! every frame is never placed: it's drawn again in Chrome, or its code is told.
//!
//! Explicit renders and exports confirm the cloud lease before preparing graphics. Preparation and queued
//! renders keep that lease until placement. Watchers can use an existing lease but never claim one.
//!
//! What's beneath an effect is made from the timeline first (effect_beneath.rs).
//!
//! A frame that's the one before it, and a stretch the effect's last render has, aren't drawn again (`prints`).

mod chunks;
mod hands;
pub mod pixels;
pub mod prints;
mod replace;
mod turns;

use crate::fields::{ObjectField as _, OptionalFields as _};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{json, Value};

use super::{folder, look, Frame, ENTRY, FAST_ENTRY};
use crate::browser::{self, Opening, Page, Stuck};
use crate::cloud_media::RenderUpload;
use crate::effect_cloud::{self, names_render};
use crate::events::Severity;
use crate::App;

/// How long an effect's code stays unchanged before it's rendered: the agent saves a page several times a minute.
pub const SETTLE: Duration = Duration::from_secs(6);
/// A failed render stands this long before it's tried again by itself.
const FAILED_FOR: Duration = Duration::from_secs(5 * 60);
/// A render tried again by itself is told of once it has failed this often.
const TELL_AFTER: u32 = 4;
/// Alpha at most this bright (of 255) on every frame: nothing drawn.
pub const CLEAR_ALPHA_LUMA: u32 = 18;
/// In a render page's address: its pictures are named as they're drawn (`prints`), and may be read from it (`pixels`).
pub const NAMED: &str = "named";
/// The profile prefix of the Chromes renders are drawn in.
const PROFILE: &str = "edit-effect-render-";

/// How long a render draws before it gives up its page and its turn, and carries on from its kept chunks in a fresh one.
const STRETCH: Duration = Duration::from_secs(25 * 60);
/// Stretches in a row that got no further than the one before: then it's stuck, not long.
const NO_FURTHER: usize = 3;

/// Count only the time spent drawing and encoding, never queue or play waits. A long render goes on for as many
/// stretches as it needs, by itself: a 112-minute effect was failed after four with a third of it drawn (#222).
#[derive(Default)]
struct DrawingLimit {
    active: Duration,
    spent: Duration,
    made: u64,
    stuck: usize,
    last: u64,
}

impl DrawingLimit {
    fn checkpoint(&mut self, took: Duration, done: u64, total: u64) -> Result<bool, String> {
        self.active += took;
        if self.active < STRETCH {
            return Ok(false);
        }
        // It starts over when a frame turns out see-through or the encoder changes, so once further back isn't stuck.
        self.stuck = if done > self.last { 0 } else { self.stuck + 1 };
        if self.stuck >= NO_FURTHER {
            return Err(format!("reached Edit's drawing limit: {} stretches of {} minutes got no further than {done} of {total} frames. The completed chunks are kept. Render again to continue.", NO_FURTHER, STRETCH.as_secs() / 60));
        }
        self.last = done;
        self.active = Duration::ZERO;
        Ok(true)
    }
}

/// One render under way.
pub struct Running {
    pub project: String,
    pub name: String,
    pub key: String,
    run_id: String,
    reason: &'static str,
    upload: RenderUpload,
    cancelled: AtomicBool,
    pub drawn: AtomicU64,
    /// When its page says its lines type on.
    typing: Mutex<Vec<[f64; 2]>>,
    pub frames: AtomicU64,
    pub engine: Mutex<&'static str>,
    placing: AtomicBool,
    started: AtomicBool,
    /// What it's holding for right now, in words ("" while it draws).
    holding: Mutex<&'static str>,
    limit: Mutex<DrawingLimit>,
    /// Frames its spare pages drew (`hands`).
    shared: AtomicU64,
    /// The finished pieces read and found whole while this Edit ran.
    pieces: Mutex<HashMap<PathBuf, u64>>,
    /// Times it started over from its first frame, and why the last time.
    starts_over: Mutex<(u32, String)>,
    /// The card's encoder refused it once with pieces made.
    card_refused: AtomicBool,
    /// How far it was when WebKit last broke on it.
    webkit_broke: AtomicU64,
    /// WebKit broke twice with nothing drawn between: Chrome draws it from here on.
    in_chrome: AtomicBool,
    /// What the disk is short of while it waits for room.
    short: Mutex<String>,
}

/// How a render gets on, for a status with numbers in it.
pub struct Pace {
    pub drawn: u64,
    pub frames: u64,
    /// Frames a second while it draws, once a piece is made.
    pub fps: Option<f64>,
    /// Seconds left at that pace.
    pub left_s: Option<u64>,
}

impl Running {
    fn new(
        project: &str,
        name: &str,
        key: &str,
        upload: RenderUpload,
        reason: &'static str,
    ) -> Self {
        Self {
            project: project.to_owned(),
            name: name.to_owned(),
            key: key.to_owned(),
            run_id: crate::ids::uuid(),
            reason,
            upload,
            cancelled: AtomicBool::new(false),
            drawn: AtomicU64::new(0),
            typing: Mutex::new(Vec::new()),
            frames: AtomicU64::new(0),
            engine: Mutex::new(""),
            placing: AtomicBool::new(false),
            started: AtomicBool::new(false),
            holding: Mutex::new(""),
            shared: AtomicU64::new(0),
            limit: Mutex::default(),
            pieces: Mutex::default(),
            starts_over: Mutex::default(),
            card_refused: AtomicBool::new(false),
            webkit_broke: AtomicU64::new(0),
            in_chrome: AtomicBool::new(false),
            short: Mutex::default(),
        }
    }

    /// A page can give back an unfinished piece when another render needs
    /// its slot. Count only verified, published frames as done. Keep the live
    /// frame count separately so a slow first piece still shows activity.
    fn saved(&self, pace: &Pace) -> u64 {
        if *self.engine.lock() == "Edit's compositor" {
            return pace.drawn;
        }
        self.pieces.lock().values().sum::<u64>().min(pace.frames)
    }

    pub(crate) fn progress(&self, now: u64, paused: bool) -> Value {
        let pace = self.pace();
        let done = self.saved(&pace);
        let state = if paused && !self.at_work() {
            "paused"
        } else if self.placing.load(Ordering::Acquire) {
            "placing"
        } else if !self.at_work() {
            "waiting its turn"
        } else {
            match self.held() {
                "" => "drawing",
                other => other,
            }
        };
        let round = |v: f64| (v * 10.).round() / 10.;
        let mut row = json!({
            "what":"render", "name":self.name, "state":state, "run_id":self.run_id,
            "version":self.key, "reason": self.reason,
            "done":done,"total":pace.frames,"unit":"frames",
            "percent": if pace.frames>0 {round(done as f64 * 100. / pace.frames as f64)} else {0.},
            "at":now,
        });
        let Value::Object(fields) = &mut row else {
            return row;
        };
        if state != "paused" {
            if pace.drawn > done {
                fields.insert("in_progress".to_owned(), json!(pace.drawn - done));
            }
            if let Some(fps) = pace.fps {
                fields.insert("per_second".to_owned(), json!(round(fps)));
            }
            fields.put_some("eta_seconds", pace.left_s);
        }
        let (times, why) = self.started_over();
        if times > 0 {
            fields.insert("started_over".to_owned(), json!({"times":times,"why":why}));
        }
        row
    }

    /// Its frames up to `lost` are drawn again from the first: said in the log, and counted (stalls.rs tells of one
    /// that keeps doing it).
    fn start_over(&self, lost: u64, why: &str) {
        let times = {
            let mut over = self.starts_over.lock();
            over.0 += 1;
            why.clone_into(&mut over.1);
            over.0
        };
        self.pieces.lock().clear();
        self.drawn.store(0, Ordering::Release);
        crate::diag::warn!(
            "effects",
            "{}: {} starts over from its first frame ({lost} of {} were drawn{}): {why}",
            self.project,
            self.name,
            self.frames.load(Ordering::Acquire),
            if times > 1 {
                format!("; time {times}")
            } else {
                String::new()
            },
        );
    }

    /// How often it started over, and why the last time.
    pub fn started_over(&self) -> (u32, String) {
        self.starts_over.lock().clone()
    }

    /// What it's holding for, in words ("" while it draws).
    pub fn held(&self) -> &'static str {
        *self.holding.lock()
    }

    /// Whether it has had a turn and isn't waiting for its next.
    pub fn at_work(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }

    pub fn pace(&self) -> Pace {
        let (drawn, frames) = (
            self.drawn.load(Ordering::Acquire),
            self.frames.load(Ordering::Acquire),
        );
        let fps = {
            let limit = self.limit.lock();
            (limit.made > 0 && limit.spent > Duration::ZERO)
                .then(|| limit.made as f64 / limit.spent.as_secs_f64())
        };
        Pace {
            drawn,
            frames,
            fps,
            left_s: fps
                .filter(|_| frames > 0)
                .map(|fps| (frames.saturating_sub(drawn) as f64 / fps).ceil() as u64),
        }
    }

    fn hold(&self, why: &'static str) {
        *self.holding.lock() = why;
    }

    fn replacing(&self) -> bool {
        !matches!(self.upload, RenderUpload::New)
    }

    fn holds_project(&self, app: &App) -> bool {
        match &self.upload {
            RenderUpload::Restore(_) => effect_cloud::may_repair(app, &self.project),
            _ => app.cloud_projects.holds_here(&self.project),
        }
    }

    /// An in-flight page should close for either. Only Stop abandons its ticket and pins.
    fn interrupted(&self, app: &App) -> bool {
        self.cancelled() || app.agent.paused(&self.project)
    }

    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

/// The renders here.
pub struct Renders {
    running: Mutex<HashMap<String, Arc<Running>>>,
    pub(crate) repairs: effect_cloud::Repairs,
    /// Failed renders by `project/name/key`: what was said and when.
    failed: Mutex<HashMap<String, (String, Instant)>>,
    /// How often each has failed since it last rendered.
    failures: Mutex<HashMap<String, u32>>,
    /// Code failures awaiting the next message, independent of retries and the render cooldown.
    untold: Mutex<HashMap<String, HashMap<String, String>>>,
    preparing: Mutex<Vec<(String, Arc<AtomicBool>)>>,
    settling: Mutex<HashMap<String, tokio::task::AbortHandle>>,
    pub(super) turns: Arc<turns::Turns>,
    stopped: AtomicBool,
}

impl Default for Renders {
    fn default() -> Self {
        Self {
            running: Mutex::new(HashMap::new()),
            repairs: effect_cloud::Repairs::default(),
            failed: Mutex::new(HashMap::new()),
            failures: Mutex::default(),
            untold: Mutex::default(),
            preparing: Mutex::default(),
            settling: Mutex::new(HashMap::new()),
            turns: Arc::default(),
            stopped: AtomicBool::new(false),
        }
    }
}

fn id(project: &str, name: &str, key: &str) -> String {
    format!("{project}/{name}/{key}")
}

/// Only errors drawing the effect itself can be its code's. A failed lease, placement, encoder,
/// connection or browser startup must never send the agent off to rewrite a working effect.
fn code_failure(said: &str) -> bool {
    !crate::export_bar::out_of_space(said)
        && !look::retry_tiles(said)
        && ![
            "could not reach Edit's relay",
            "Edit's server didn't answer",
            "this computer's browser has no WebGL",
            // Cesium's words when a map can't have the graphics card.
            "supports WebGL, but initialization failed",
            "the map library didn't load",
            // The map's key, quota and session: Edit's and Google's (effect_map.html `refusalOf`).
            "map's tiles were refused",
            "Google refused the map's key",
            "Google's map quota",
            "Google answered",
            "Too many open files",
            "WebKit didn't start",
            "Chrome didn't start",
            "Chrome has no page",
            "Chrome's connection",
            "Chrome closed",
            "timed out",
            "lost its drawing",
            "didn't load in Chrome",
            "Chrome drew nothing",
            "needs Google Chrome",
            "frames didn't join into a video",
            "ffmpeg:",
            "the project is gone",
            "Permission denied",
            "GB free",
            "drawing limit",
            "the disk is too full",
        ]
        .iter()
        .any(|part| said.contains(*part))
}

/// Whether a render that failed so is drawn again by itself after `FAILED_FOR`.
fn tried_again(said: &str) -> bool {
    !code_failure(said) && !said.contains("drawing limit")
}

/// Drain once per project, including obsolete failures. Only current timeline code still needing a render matters.
pub fn untold_failures(app: &App, project: &str) -> Vec<String> {
    let Some(failures) = app.effects.renders.untold.lock().remove(project) else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    for effect in app.effects.needed(&app.store, project) {
        let Some(current) = effect.current.filter(|_| !effect.fresh) else {
            continue;
        };
        let name = effect.name;
        if let Some(said) = failures.get(&id(project, &name, &current.key)) {
            let said = said.trim_end_matches(|c: char| c == '.' || c.is_whitespace());
            lines.push(format!("The {name} effect's render failed: {said}. Fix its code, then check it with look_at_effect."));
        }
    }
    lines
}

/// Preparing a batch or the timeline video beneath it. Drop also unregisters failed requests.
pub struct Preparation<'a> {
    renders: &'a Renders,
    pub cancel: Arc<AtomicBool>,
}

impl Drop for Preparation<'_> {
    fn drop(&mut self) {
        self.renders
            .preparing
            .lock()
            .retain(|(_, flag)| !Arc::ptr_eq(flag, &self.cancel));
    }
}

impl Renders {
    pub fn begin_preparation(&self, project: &str) -> Result<Preparation<'_>, String> {
        let mut work = self.preparing.lock();
        crate::reject_if(self.stopped(), "Edit is stopping")?;
        let cancel = Arc::new(AtomicBool::new(false));
        work.push((project.to_owned(), Arc::clone(&cancel)));
        Ok(Preparation {
            renders: self,
            cancel,
        })
    }

    pub fn busy(&self, project: &str) -> bool {
        self.preparing.lock().iter().any(|(id, _)| id == project)
            || self
                .running
                .lock()
                .values()
                .any(|one| one.project == project && !one.cancelled())
    }

    /// Every render under way or waiting its turn.
    pub fn all(&self) -> Vec<Arc<Running>> {
        self.running.lock().values().cloned().collect()
    }

    /// Pausing waits for a frame boundary and for the pages, encoders and turn to be released.
    /// The render stays registered so resume reuses the same verified pieces and queue position.
    pub(crate) async fn until_parked(&self, project: &str) -> Result<(), String> {
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let changed = self.turns.updated.notified();
                if !self
                    .running
                    .lock()
                    .values()
                    .any(|r| r.project == project && r.at_work())
                {
                    break;
                }
                changed.await;
            }
        })
        .await
        .map_err(|_| "the agent is paused but an effect render is still stopping".to_owned())
    }

    /// Updates needn't wait for a parked render or one waiting for disk space.
    pub fn drawing_projects(&self, app: &App) -> Vec<String> {
        let waiting: Vec<Arc<Running>> = self.all();
        self.busy_projects()
            .into_iter()
            .filter(|id| {
                let mut own = waiting.iter().filter(|one| one.project == *id).peekable();
                own.peek().is_none()
                    || own.any(|one| {
                        one.at_work() || (!app.agent.paused(id) && one.short.lock().is_empty())
                    })
            })
            .collect()
    }

    pub fn busy_projects(&self) -> Vec<String> {
        let mut ids: Vec<_> = self
            .running
            .lock()
            .values()
            .map(|one| one.project.clone())
            .collect();
        ids.extend(self.preparing.lock().iter().map(|(id, _)| id.clone()));
        ids.sort();
        ids.dedup();
        ids
    }

    /// A cleanup takes the current projects or skips project files for this
    /// pass. The render registry has no wait budget.
    pub(crate) fn projects_for_cleanup(&self) -> Option<Vec<String>> {
        let mut ids: Vec<_> = self
            .running
            .try_lock()?
            .values()
            .map(|one| one.project.clone())
            .collect();
        ids.extend(self.preparing.try_lock()?.iter().map(|(id, _)| id.clone()));
        Some(ids)
    }

    pub fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// Every render cancelled and every settle dropped (the server is stopping).
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        for (_, flag) in self.preparing.lock().iter() {
            flag.store(true, Ordering::Release);
        }
        for running in self.running.lock().values() {
            running.cancelled.store(true, Ordering::Release);
        }
        for (_, waiting) in self.settling.lock().drain() {
            waiting.abort();
        }
        self.turns.wake();
    }

    /// `project`'s renders (only `name`'s when given) cancelled; how many. All of a project's also drops its settle.
    pub fn cancel(&self, project: &str, name: Option<&str>) -> usize {
        let mut count = 0;
        for running in self.running.lock().values() {
            if running.project != project
                || name.is_some_and(|name| running.name != name)
                || running.cancelled()
            {
                continue;
            }
            running.cancelled.store(true, Ordering::Release);
            count += 1;
        }
        self.turns.wake();
        if name.is_none() {
            if let Some(waiting) = self.settling.lock().remove(project) {
                waiting.abort();
            }
        }
        count
    }

    /// The render of `project/name/key` under way, if any.
    pub fn running(&self, project: &str, name: &str, key: &str) -> Option<Arc<Running>> {
        self.running.lock().get(&id(project, name, key)).cloned()
    }
}

impl App {
    /// What an effect's render is doing, for the agent and the person: None when there's nothing to say.
    pub fn render_state(&self, project: &str, name: &str, key: &str) -> Option<String> {
        let renders = &self.effects.renders;
        if let Some(running) = renders.running(project, name, key) {
            if self.agent.paused(project) && !running.at_work() {
                return Some("paused".to_owned());
            }
            if running.placing.load(Ordering::Acquire) {
                return Some("placing its rendered video in the edit".to_owned());
            }
            {
                let short = running.short.lock();
                if !short.is_empty() {
                    return Some(format!("{NO_ROOM}: {short}"));
                }
            }
            let pace = running.pace();
            let (drawn, frames) = (running.saved(&pace), pace.frames);
            if !running.at_work() {
                return Some(if frames > 0 && drawn > 0 {
                    format!(
                        "waiting behind another effect's render, {drawn} of {frames} frames drawn"
                    )
                } else {
                    "waiting behind another effect's render".to_owned()
                });
            }
            let holding = running.held();
            if frames == 0 {
                return Some(if holding.is_empty() {
                    "preparing (opening its pages and reading what it needs)".to_owned()
                } else {
                    format!("preparing ({holding})")
                });
            }
            let holding = if holding.is_empty() {
                String::new()
            } else {
                format!(" ({holding})")
            };
            return Some(format!("rendering, {drawn} of {frames} frames{holding}"));
        }
        let failed = renders.failed.lock();
        let (said, at) = failed.get(&id(project, name, key))?;
        let again = if tried_again(said) {
            ". Nothing in its code to fix: Edit tries again by itself within 5 minutes"
        } else {
            ""
        };
        (at.elapsed() < FAILED_FOR).then(|| format!("its render failed: {said}{again}"))
    }
}

/// Watchers also see sync writes. Only start automatic work where the result can be saved.
pub fn can_auto_render(app: &App, project: &str) -> bool {
    !app.effects.renders.stopped() && app.cloud_projects.holds_here(project)
}

/// Renders `project`'s effects once its code has settled (`SETTLE` after the last call).
pub fn render_soon(app: &Arc<App>, project: &str) {
    let renders = &app.effects.renders;
    if !can_auto_render(app, project) {
        return;
    }
    let Some(runtime) = app.effects.runtime() else {
        return;
    };
    let weak = Arc::downgrade(app);
    let id = project.to_owned();
    let task = runtime.spawn(async move {
        tokio::time::sleep(SETTLE).await;
        let Some(app) = weak.upgrade() else {
            return;
        };
        app.effects.renders.settling.lock().remove(&id);
        if !can_auto_render(&app, &id) {
            return;
        }
        if let Err(error) = start_renders(&app, &id, None, Trigger::Automatic).await {
            crate::diag::warn!("effects", "{id}: starting its renders: {error}");
        }
    });
    if let Some(before) = renders
        .settling
        .lock()
        .insert(project.to_owned(), task.abort_handle())
    {
        before.abort();
    }
}

/// Hold the lease across the gap between asking for renders and registering them in the queue.
pub async fn request<'a>(
    app: &'a Arc<App>,
    project: &str,
) -> Result<Option<Preparation<'a>>, String> {
    if !app.cloud_projects.is_cloud(project) {
        return Ok(None);
    }
    let work = app.effects.renders.begin_preparation(project)?;
    let projects = Arc::clone(&app.cloud_projects);
    let id = project.to_owned();
    crate::blocking(move || {
        projects.may_write_blocking(&id, false, true)?;
        if let Some(why) = projects.background_refusal(&id, true) {
            return Err(why);
        }
        projects.asked(&id);
        Ok::<_, String>(())
    })
    .await??;
    Ok(Some(work))
}

/// What `start_renders` answers.
pub type Started = Value;

/// The watcher can only use an existing lease. An export holds its request across all passes,
/// including gaps between dependent graphics. A manual render holds it until the batch is queued.
pub enum Trigger {
    Automatic,
    Manual { force: bool },
    Export { first: bool },
}

/// Starts the stale effects on the timeline (only `only` when given).
pub async fn start_renders(
    app: &Arc<App>,
    project: &str,
    only: Option<&str>,
    trigger: Trigger,
) -> Result<Started, StartError> {
    super::versions::bring(app, project).await;
    let (retry_failed, force) = match trigger {
        Trigger::Automatic => (false, false),
        Trigger::Manual { force } => (true, force),
        Trigger::Export { first } => (first, false),
    };
    let in_scope = || {
        let app = Arc::clone(app);
        let project = project.to_owned();
        let only = only.map(str::to_owned);
        async move {
            crate::spawn_blocking(move || {
                app.effects.needed_for(&app.store, &project, |name| {
                    only.as_deref().is_none_or(|only| name == only)
                })
            })
            .await
            .map_err(|error| StartError::Failed(error.to_string()))
        }
    };
    let scoped = in_scope().await?;
    if let Some(only) = only {
        if scoped.is_empty() {
            return Err(StartError::NotOnTimeline(format!(
                "the {only} effect isn't on the timeline"
            )));
        }
    }
    let _request = if matches!(trigger, Trigger::Manual { .. }) && !scoped.is_empty() {
        let requested = request(app, project).await.map_err(StartError::Failed)?;
        if requested.is_some() {
            super::versions::bring(app, project).await;
        }
        requested
    } else {
        None
    };
    if !scoped.is_empty() {
        if let Some(why) = app.cloud_projects.background_refusal(project, false) {
            return Err(StartError::Failed(why));
        }
    }
    let mut forced: Vec<String> = Vec::new();
    if force {
        for one in &scoped {
            let Some(current) = &one.current else {
                continue;
            };
            if app
                .effects
                .renders
                .running(project, &one.name, &current.key)
                .is_some()
            {
                continue;
            }
            app.effects
                .renders
                .failed
                .lock()
                .remove(&id(project, &one.name, &current.key));
            // Keep the current file playable until a replacement passes the
            // same checks as any other render.
            forced.push(one.name.clone());
        }
    }
    // The fonts they name and haven't fetched first, which makes one to draw again when one comes (#107).
    let names: Vec<String> = scoped.iter().map(|one| one.name.clone()).collect();
    app.effects
        .fetch_named_fonts(&app.store, project, &names)
        .await;
    // What's beneath each that draws it, made again first when it changed (effect_inputs.ts `keepBeneath`).
    crate::effect_beneath::keep(app, project, only, force).await;
    let scoped = in_scope().await?;
    let fresh: Vec<String> = scoped
        .iter()
        .filter(|one| one.fresh && !forced.contains(&one.name))
        .map(|one| one.name.clone())
        .collect();
    let mut started = Vec::new();
    let mut rendering = Vec::new();
    let mut failed = Vec::new();
    for one in scoped
        .iter()
        .filter(|one| !one.fresh || forced.contains(&one.name))
    {
        if app.effects.versions.pending(project, &one.name)
            && crate::cloud_media::cloud_project(app, project)
        {
            failed.push(
                json!({ "name": one.name, "state": "waiting for its latest code from the cloud" }),
            );
            continue;
        }
        let Some(current) = &one.current else {
            failed.push(json!({ "name": one.name, "state": "made on another computer and never rendered there" }));
            continue;
        };
        if app
            .effects
            .renders
            .running(project, &one.name, &current.key)
            .is_some()
        {
            rendering.push(one.name.clone());
            continue;
        }
        let key = id(project, &one.name, &current.key);
        if retry_failed {
            app.effects.renders.failed.lock().remove(&key);
        } else if let Some(state) = app.render_state(project, &one.name, &current.key) {
            if state.starts_with("its render failed") {
                failed.push(json!({ "name": one.name, "state": state }));
                continue;
            }
        }
        super::versions::keep(app, project, &one.name, &current.key, "settled");
        let upload = if force {
            RenderUpload::Replace
        } else {
            RenderUpload::New
        };
        let reason = if force {
            "redraw requested"
        } else if one.media.effect_key.is_some() {
            "effect inputs or project settings changed"
        } else {
            "no current render on the timeline"
        };
        queue_render(app, project, &one.name, &current.key, upload, reason);
        started.push(one.name.clone());
    }
    let mut answer =
        json!({ "started": started, "rendering": rendering, "fresh": fresh, "failed": failed });
    let missing: Vec<Value> = scoped
        .iter()
        .map(|one| {
            (
                one.name.clone(),
                app.effects.fonts_missing(&app.store, project, &one.name),
            )
        })
        .filter(|(_, fonts)| !fonts.is_empty())
        .map(|(name, fonts)| json!({ "name": name, "fonts": fonts }))
        .collect();
    if !missing.is_empty() {
        answer.put_if_object("fonts_missing", Value::Array(missing));
    }
    Ok(answer)
}

/// Why renders couldn't start.
#[derive(Debug)]
pub enum StartError {
    NotOnTimeline(String),
    Failed(String),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotOnTimeline(why) | Self::Failed(why) => formatter.write_str(why),
        }
    }
}

/// Where a project's renders are kept.
pub fn renders_dir(app: &App, project: &str) -> PathBuf {
    app.store.uploads_dir(project).join("effect-renders")
}

/// Starts effect `name`'s render of code `key` (one at a time: it waits its turn), unless one is under way.
pub fn render_now(app: &Arc<App>, project: &str, name: &str, key: &str) -> Option<Arc<Running>> {
    queue_render(
        app,
        project,
        name,
        key,
        RenderUpload::New,
        "render requested for a copy",
    )
}

/// Keep the existing lease while finding and queuing the code for the lost render.
pub(crate) async fn repair_missing(app: &Arc<App>, project: &str, name: &str, key: &str) {
    let Ok(_work) = app.effects.renders.begin_preparation(project) else {
        return;
    };
    if !effect_cloud::may_repair(app, project) {
        return;
    }
    super::versions::bring(app, project).await;
    let (app, project, name, key) = (
        Arc::clone(app),
        project.to_owned(),
        name.to_owned(),
        key.to_owned(),
    );
    let _ = crate::spawn_blocking(move || {
        if !effect_cloud::may_repair(&app, &project) {
            return;
        }
        let Some(live) = app.store.get(&project) else {
            return;
        };
        let Some(media) = live
            .project
            .media
            .iter()
            .find(|media| names_render(media, &name, &key))
        else {
            return;
        };
        let Some(source) = media.effect_key.as_deref() else {
            return;
        };
        let effect = app
            .effects
            .read_effect(&app.store, &project, &name, super::Frame::of(&live.project))
            .filter(|effect| app.effects.matches_render(&project, effect, source));
        let Some(effect) = effect else {
            crate::diag::warn!(
                "effects",
                "{project}: cannot redraw {key} until the code for {name} version {source} is here"
            );
            return;
        };
        queue_render(
            &app,
            &project,
            &name,
            &effect.key,
            RenderUpload::Restore(key),
            "restoring a missing render",
        );
    })
    .await;
}

fn queue_render(
    app: &Arc<App>,
    project: &str,
    name: &str,
    key: &str,
    upload: RenderUpload,
    reason: &'static str,
) -> Option<Arc<Running>> {
    let renders = &app.effects.renders;
    if renders.stopped() {
        return None;
    }
    let running = {
        let mut all = renders.running.lock();
        if renders.stopped() {
            return None;
        }
        if let Some(running) = all.get(&id(project, name, key)) {
            return Some(Arc::clone(running));
        }
        let running = Arc::new(Running::new(project, name, key, upload, reason));
        all.insert(id(project, name, key), Arc::clone(&running));
        running
    };
    let missing = app.effects.fonts_missing(&app.store, project, name);
    if !missing.is_empty() {
        crate::diag::warn!(
            "effects",
            "{project}: {name} is rendered with fonts it names and hasn't, in a stand-in: {}",
            missing.join(", ")
        );
    }
    let app = Arc::clone(app);
    let render = Arc::clone(&running);
    tokio::spawn(async move {
        let result = run(&app, &render).await;
        let slot = id(&render.project, &render.name, &render.key);
        match result {
            Ok(()) => {
                app.effects.renders.failed.lock().remove(&slot);
                app.effects.renders.failures.lock().remove(&slot);
            }
            Err(Ended::Cancelled) => crate::diag::info!(
                "effects",
                "{}: {}'s render was cancelled",
                render.project,
                render.name
            ),
            Err(Ended::Outdated) => {
                // Its code changed under it: drawn again once the code has settled.
                render_soon(&app, &render.project);
            }
            Err(Ended::Failed(said)) => {
                crate::diag::warn!(
                    "effects",
                    "{}: {} didn't render: {said}",
                    render.project,
                    render.name
                );
                let at = Instant::now();
                let again = tried_again(&said) && !render.replacing();
                let times = {
                    let mut all = app.effects.renders.failures.lock();
                    let times = all.entry(slot.clone()).or_insert(0);
                    *times += 1;
                    *times
                };
                app.effects
                    .renders
                    .failed
                    .lock()
                    .insert(slot.clone(), (said.clone(), at));
                if again {
                    let (weak, project, slot) =
                        (Arc::downgrade(&app), render.project.clone(), slot.clone());
                    tokio::spawn(async move {
                        tokio::time::sleep(FAILED_FOR).await;
                        if let Some(app) = weak.upgrade() {
                            let same = app
                                .effects
                                .renders
                                .failed
                                .lock()
                                .get(&slot)
                                .is_some_and(|(_, when)| *when == at);
                            if same {
                                render_soon(&app, &project);
                            }
                        }
                    });
                }
                app.feed.publish_about(
                    "render",
                    &format!("{} didn't render: {said}", render.name),
                    Some(&render.project),
                    if again {
                        Severity::Warn
                    } else {
                        Severity::Error
                    },
                    Some(if again {
                        json!({ "effect": render.name, "state": "waiting", "times": times,
                            "retry_at": crate::files::now_ms() + FAILED_FOR.as_millis() as u64 })
                    } else {
                        json!({ "effect": render.name, "state": "failed" })
                    }),
                );
                // Edit goes on trying, but somebody should know by now (#238: not of every try).
                if again && times == TELL_AFTER {
                    crate::stalls::tell(
                        &app,
                        &render.project,
                        "render",
                        &format!("the {} graphic failed {times} times and is still tried again by itself every {} minutes: {said}", render.name, FAILED_FOR.as_secs() / 60),
                        times.saturating_sub(1) * (FAILED_FOR.as_secs() / 60) as u32,
                        Some((&render.name, times)),
                    );
                }
            }
        }
        // Publish the terminal state before making the slot available to
        // another request. Otherwise a fast retry can inherit the old error.
        app.effects.renders.running.lock().remove(&slot);
        app.effects.renders.turns.wake();
    });
    Some(running)
}

enum Ended {
    Cancelled,
    Outdated,
    Failed(String),
}

async fn run(app: &Arc<App>, render: &Arc<Running>) -> Result<(), Ended> {
    let dir = renders_dir(app, &render.project);
    let stem = format!("{}-{}", render.name, render.key);
    let _pins = if render.replacing() {
        crate::file_pins::pin([dir.join(format!(".{stem}.replacing"))])
    } else {
        crate::file_pins::pin([
            dir.join(format!("{stem}.chunks")),
            dir.join(format!("{stem}.mp4")),
        ])
    };
    // Another machine may already have rendered this exact code and
    // project size. Fetching it needs no turn on the graphics card.
    if !render.replacing() && crate::cloud_media::cloud_project(app, &render.project) {
        let file = format!("{}-{}.mp4", render.name, render.key);
        let out = renders_dir(app, &render.project).join(&file);
        if !out.exists()
            && !crate::effect_cloud::bring_back(
                &app.store.cache_dir(),
                &render.project,
                &file,
                &out,
            )
        {
            crate::effect_cloud::fetch_render(
                app,
                &render.project,
                &render.name,
                &render.key,
                &[],
                &out,
            )
            .await;
        }
    }
    let software = {
        let app = Arc::clone(app);
        let render = Arc::clone(render);
        crate::spawn_blocking(move || {
            folder(&app.store, &render.project, &render.name)
                .is_ok_and(|dir| chunks::software(&dir))
        })
        .await
        .unwrap_or(false)
    };
    let register = || {
        Arc::new(
            app.effects
                .renders
                .turns
                .register(&render.project, &render.name, software),
        )
    };
    let mut ticket = register();
    let mut retried = false;
    loop {
        if !ticket.take(app, render).await {
            return Err(Ended::Cancelled);
        }
        let outcome = draw_turn(app, render, &ticket, software).await;
        if let Ok(Some(ref out)) = outcome {
            drop(ticket);
            render.placing.store(true, Ordering::Release);
            let mut play = turns::PlayFirst::default();
            while play.waiting(app, render) && !render.interrupted(app) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            render.hold("");
            if !render.interrupted(app) {
                return place(app, render, out.clone()).await;
            }
            // Pick up the finished file as soon as the project resumes.
            render.placing.store(false, Ordering::Release);
            ticket = register();
        } else {
            ticket.release();
        }
        render.started.store(false, Ordering::Release);
        app.effects.renders.turns.wake();
        match outcome {
            Ok(_) => {}
            Err(Ended::Failed(why)) if why.contains(NO_SPACE) => {
                wait_for_room(app, render, why).await?;
            }
            Err(Ended::Failed(why)) if !retried && retry_draw(&why) => {
                retried = true;
                crate::diag::warn!("effects", "{}: {why}; reopening the renderer", render.name);
            }
            Err(why) => return Err(why),
        }
    }
}

/// A render waiting for the disk, as `state` says it.
pub(super) const NO_ROOM: &str = "waiting for disk space";
/// `room_line`'s words.
const NO_SPACE: &str = "GB free";
/// How often the disk is looked at again.
const ROOM_EVERY: Duration = Duration::from_secs(30);
/// After this it ends as failed: tried again every few minutes still, but the edit isn't held here for it.
const ROOM_MOST: Duration = Duration::from_secs(2 * 60 * 60);

/// Not enough room on the disk: the frames it has drawn are kept (it stays pinned), and it goes on by itself once there
/// is, or ends when it's cancelled. It failed before, and was drawn on only when somebody asked (#245).
async fn wait_for_room(app: &Arc<App>, render: &Arc<Running>, why: String) -> Result<(), Ended> {
    let pace = render.pace();
    let (drawn, frames) = (render.saved(&pace), pace.frames);
    let kept = if drawn > 0 {
        format!(" The {drawn} of {frames} frames it has drawn are kept.")
    } else {
        String::new()
    };
    crate::diag::warn!("effects", "{}: {why}{kept}", render.project);
    let first = render.short.lock().is_empty();
    render.short.lock().clone_from(&why);
    if first {
        app.feed.publish_about(
            "render",
            &format!("{why}{kept}"),
            Some(&render.project),
            Severity::Warn,
            Some(json!({ "effect": render.name, "state": "waiting" })),
        );
    }
    let began = Instant::now();
    loop {
        if began.elapsed() > ROOM_MOST {
            render.short.lock().clear();
            return Err(Ended::Failed(why));
        }
        for _ in 0..ROOM_EVERY.as_secs() {
            if render.cancelled() {
                return Err(Ended::Cancelled);
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let (app, render) = (Arc::clone(app), Arc::clone(render));
        let short = crate::spawn_blocking(move || {
            let live = app.store.get(&render.project)?;
            let left = render
                .frames
                .load(Ordering::Acquire)
                .saturating_sub(render.drawn.load(Ordering::Acquire))
                .max(1);
            let dir = renders_dir(&app, &render.project);
            let short =
                chunks::room(&app, &dir, &render.name, Frame::of(&live.project), left).err();
            render
                .short
                .lock()
                .clone_from(short.as_ref().unwrap_or(&String::new()));
            short
        })
        .await
        .map_err(|error| Ended::Failed(error.to_string()))?;
        if short.is_none() {
            return Ok(());
        }
    }
}

fn retry_draw(error: &str) -> bool {
    !code_failure(error)
        && !error.contains("Google refused the map's key")
        && !error.contains("Google's map quota")
        && !error.contains("map's tiles were refused")
        && !crate::export_bar::out_of_space(error)
        && !error.contains(NO_SPACE)
        && !error.contains("drawing limit")
        && !error.contains("needs Google Chrome")
        && !error.contains("Permission denied")
}

/// A turn ends with a completed render or a checkpoint when a rival needs the slot.
async fn draw_turn(
    app: &Arc<App>,
    render: &Arc<Running>,
    ticket: &Arc<turns::Ticket>,
    software: bool,
) -> Result<Option<PathBuf>, Ended> {
    if render.cancelled() {
        return Err(Ended::Cancelled);
    }
    // Ownership can change while another project is using the browser.
    if !render.holds_project(app) {
        // Ownership changed after admission. A completed file is reusable
        // when the project comes back and this isn't a failed render.
        return Err(Ended::Cancelled);
    }
    render.hold("");
    render.started.store(true, Ordering::Release);
    // Pause might have arrived between scheduler admission and starting this turn.
    if render.interrupted(app) {
        return Ok(None);
    }
    let since = crate::files::now_ms();
    let drawn = {
        let app = Arc::clone(app);
        let render = Arc::clone(render);
        let ticket = Arc::clone(ticket);
        crate::spawn_blocking(move || {
            current(&app, &render)?;
            Ok(draw(&app, &render, &ticket, software))
        })
        .await
        .map_err(|error| Ended::Failed(format!("its render crashed ({error})")))??
    };
    // Closing a WebKit helper or Chrome page midway through a piece can return an error.
    // A completed file is picked up by draw on resume, before opening any browser.
    if render.cancelled() {
        return Err(Ended::Cancelled);
    }
    if app.agent.paused(&render.project) {
        return Ok(None);
    }
    let out = match drawn {
        Ok(out) => out,
        Err(said) => {
            let reach = app.relay.reach();
            if code_failure(&said)
                && app
                    .effects
                    .served
                    .network_trouble(
                        &render.project,
                        &render.name,
                        since,
                        Some((reach.failed_at, reach.failed)),
                    )
                    .is_none()
            {
                app.effects
                    .renders
                    .untold
                    .lock()
                    .entry(render.project.clone())
                    .or_default()
                    .insert(id(&render.project, &render.name, &render.key), said.clone());
            }
            return Err(Ended::Failed(said));
        }
    };
    Ok(out)
}

/// Whether effect folder `dir`'s page draws with WebGL, or can't be told not to.
pub fn needs_card(dir: &Path) -> bool {
    !chunks::needs_no_card(dir)
}

/// Whether WebKit draws effect folder `dir` here. WebGL with footage needs Chrome, where the preview's stills are
/// drawn: WebKit's came out without its grade on a Mac (#205), and with other colours. Maps with native Canvas2D
/// shadows need it too; Edit's shared roof glow draws the same in both engines.
/// Mac maps wait for a comparison through the Rust server.
/// A canvas filtered through an SVG one (`ctx.filter = "url(#glow)"`) needs it too: WebKit draws nothing at all there.
pub fn webkit_draws(dir: &Path, map: bool) -> bool {
    if canvas_svg_filter(dir) {
        return false;
    }
    if map && !cfg!(target_os = "linux") {
        return false;
    }
    if !map && chunks::needs_no_card(dir) {
        return true;
    }
    let Ok(files) = super::files_in(dir) else {
        return false;
    };
    !files.iter().any(|(name, size, _)| {
        let lower = name.to_ascii_lowercase();
        [".mp4", ".m4v", ".mov", ".webm", ".mkv"]
            .iter()
            .any(|kind| lower.ends_with(kind))
            || (map
                && [".html", ".htm", ".js", ".mjs"]
                    .iter()
                    .any(|kind| lower.ends_with(kind))
                && (*size > 2 << 20
                    || std::fs::read_to_string(dir.join(name)).map_or(true, |code| {
                        if name == ENTRY {
                            super::map::with_roof_glow(dir, &code).contains("shadowBlur")
                        } else {
                            code.contains("shadowBlur")
                        }
                    })))
    })
}

/// Whether a page's own code draws a canvas through an SVG filter. An element's (`el.style.filter`) is fine in WebKit.
fn canvas_svg_filter(dir: &Path) -> bool {
    super::files_in(dir).is_ok_and(|files| {
        files.iter().any(|(name, size, _)| {
            let lower = name.to_ascii_lowercase();
            [".html", ".htm", ".js", ".mjs"]
                .iter()
                .any(|kind| lower.ends_with(kind))
                && *size <= 2 << 20
                && std::fs::read_to_string(dir.join(name)).is_ok_and(|code| {
                    let mut parts = code.split(".filter");
                    let mut before = parts.next().unwrap_or_default();
                    parts.any(|after| {
                        let of_element = std::mem::replace(&mut before, after).ends_with("style");
                        !of_element
                            && after
                                .trim_start()
                                .strip_prefix('=')
                                .and_then(|value| value.trim_start().strip_prefix(['"', '\'', '`']))
                                .is_some_and(|value| value.trim_start().starts_with("url("))
                    })
                })
        })
    })
}

/// The video hardware's H.264 encoder and its speed setting here, with the card's slot it holds (Linux): VideoToolbox
/// on a Mac, NVENC with a slot of the card's, else None (libx264).
/// `over`: counted beyond the card's places when they're all taken, for a render the card has begun.
fn hardware(label: &str, over: bool) -> (Option<Vec<String>>, Option<edit_engine::gpu::Slot>) {
    if cfg!(target_os = "macos") {
        return (
            Some(
                ["-c:v", "h264_videotoolbox", "-prio_speed", "1"]
                    .map(str::to_owned)
                    .to_vec(),
            ),
            None,
        );
    }
    if !edit_engine::export::encoders().nvenc {
        return (None, None);
    }
    let slot = if over {
        edit_engine::gpu::hold(label)
    } else {
        edit_engine::gpu::take(label)
    };
    match slot {
        Some(slot) => (
            Some(
                ["-c:v", "h264_nvenc", "-preset", "p3"]
                    .map(str::to_owned)
                    .to_vec(),
            ),
            Some(slot),
        ),
        None => (None, None),
    }
}

/// A render's bitrate and keyframe interval (effects.ts `videoRate`).
pub fn video_rate(frame: Frame, stacked: bool) -> (u64, u64) {
    let cap = (f64::from(frame.width) * f64::from(frame.height) * frame.fps * 0.14 * 2.0).round();
    let bitrate = if stacked { (cap * 1.5).round() } else { cap };
    (bitrate as u64, (frame.fps / 2.0).round().max(1.0) as u64)
}

fn even(value: f64) -> u32 {
    ((value / 2.0).round() * 2.0).max(2.0) as u32
}

const TO_VIDEO: &str = "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p";
const TAGGED: &str = "setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=bt709";

/// FFmpeg's arguments after its input (effects.ts `encodeArgs`, straight-alpha frames).
pub fn encode_args(frame: Frame, stacked: bool, hardware: Option<&[String]>) -> Vec<String> {
    let (rate, gop) = video_rate(frame, stacked);
    let shrink = (4096.0 / (f64::from(frame.height) * 2.0)).min(1.0);
    let mut args: Vec<String> = Vec::new();
    if stacked {
        let shrunk = if shrink < 1.0 {
            format!(
                ",scale={}:{}",
                even(f64::from(frame.width) * shrink),
                even(f64::from(frame.height) * 2.0 * shrink)
            )
        } else {
            String::new()
        };
        args.push("-filter_complex".into());
        args.push(format!(
            "[0:v]format=rgba,split[c][m];[c]premultiply=inplace=1,{TO_VIDEO}[p];[m]alphaextract,scale=out_range=tv,format=yuv420p[a];[p][a]vstack=inputs=2{shrunk},{TAGGED}"
        ));
    } else {
        args.push("-vf".into());
        args.push(format!("{TO_VIDEO},{TAGGED}"));
    }
    match hardware {
        Some(hardware) => {
            args.extend(hardware.iter().cloned());
            args.extend([
                "-b:v".into(),
                rate.to_string(),
                "-maxrate".into(),
                rate.to_string(),
                "-bufsize".into(),
                (rate * 2).to_string(),
            ]);
        }
        None => args.extend(
            [
                "-c:v", "libx264", "-preset", "medium", "-crf", "17", "-maxrate",
            ]
            .map(str::to_owned)
            .into_iter()
            .chain([rate.to_string(), "-bufsize".into(), (rate * 2).to_string()]),
        ),
    }
    args.extend(["-g".into(), gop.to_string(), "-bf".into(), "0".into()]);
    args.extend(
        [
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
        ]
        .map(str::to_owned),
    );
    args
}

/// A fast effect's scene, at the project's size and rate.
fn fast_effect(scene: &str, frame: Frame) -> Result<edit_engine::fast_effect::FastEffect, String> {
    let mut value: Value =
        serde_json::from_str(scene).map_err(|error| format!("its {FAST_ENTRY}: {error}"))?;
    if let Some(object) = value.as_object_mut() {
        // Drawn at the project's size and rate, whatever it says: what its render's key is of.
        object.insert("width".into(), json!(frame.width));
        object.insert("height".into(), json!(frame.height));
        object.insert("fps".into(), json!(frame.fps));
    }
    edit_engine::fast_effect::FastEffect::parse(&value.to_string())
        .map_err(|error| format!("its {FAST_ENTRY}: {error}"))
}

/// Frames `indexes` of a fast effect drawn by Edit's compositor into `out` as PNGs (straight alpha), for frames drawn
/// live.
pub fn fast_frames(
    scene: &str,
    frame: Frame,
    indexes: &[u64],
    out: &Path,
) -> Result<Vec<(u64, PathBuf)>, String> {
    let effect = fast_effect(scene, frame)?;
    let mut renderer = edit_engine::render::new_renderer(effect.width, effect.height)?;
    renderer.set_see_through(effect.stacked());
    let last = effect.frames().saturating_sub(1);
    let mut files = Vec::new();
    for &index in indexes {
        renderer.render(&effect.scene_at(index.min(last)));
        let mut pixels = renderer.read_output()?;
        // Premultiplied as drawn: straight for the PNG, as a page's screenshot is.
        for pixel in pixels.as_chunks_mut::<4>().0 {
            let alpha = pixel[3];
            if alpha > 0 && alpha < 255 {
                for channel in pixel.iter_mut().take(3) {
                    *channel = ((u32::from(*channel) * 255 + u32::from(alpha) / 2)
                        / u32::from(alpha))
                    .min(255) as u8;
                }
            }
        }
        let (width, height) = renderer.picture_size();
        let png = edit_engine::render::encode_png(&edit_engine::render::RgbaImage {
            width,
            height,
            pixels,
        })?;
        let path = out.join(crate::browser::capture::frame_name(index));
        crate::files::write_atomic(&path, &png).map_err(|error| error.to_string())?;
        files.push((index, path));
    }
    Ok(files)
}

/// Draws `render` into its video (blocking): its path.
fn draw(
    app: &Arc<App>,
    render: &Running,
    ticket: &turns::Ticket,
    software: bool,
) -> Result<Option<PathBuf>, String> {
    let dir = folder(&app.store, &render.project, &render.name)?;
    let live = app
        .store
        .get(&render.project)
        .ok_or("the project is gone")?;
    let frame = Frame::of(&live.project);
    let mut renders = renders_dir(app, &render.project);
    if render.replacing() {
        renders = renders.join(format!(".{}-{}.replacing", render.name, render.key));
    }
    std::fs::create_dir_all(&renders).map_err(|error| error.to_string())?;
    let out = renders.join(format!("{}-{}.mp4", render.name, render.key));
    // Made already (drawn here before, the same code at the same size).
    if out.exists() {
        return Ok(Some(out));
    }
    let started = Instant::now();
    if let (Ok(scene), false) = (super::fast_scene(&dir), dir.join(ENTRY).exists()) {
        *render.engine.lock() = "Edit's compositor";
        let effect = fast_effect(&scene, frame)?;
        render.frames.store(effect.frames(), Ordering::Release);
        if !chunks::compositor(app, render, &effect, &out)? {
            return Ok(None);
        }
        crate::diag::info!(
            "effects",
            "{}: {} rendered by Edit's compositor ({} frames in {:.1} s)",
            render.project,
            render.name,
            effect.frames(),
            started.elapsed().as_secs_f64()
        );
        return Ok(Some(out));
    }
    let map = look::is_map(&dir);
    let webkit = webkit_draws(&dir, map)
        && !render.in_chrome.load(Ordering::Acquire)
        && app.effects.browsers.webkit_helper().is_some();
    let drawn = if webkit {
        match in_browser(app, render, frame, &out, true, ticket, software, CARD_WAIT) {
            Ok(outcome) => Ok(outcome),
            Err(_) if render.interrupted(app) => return Err("cancelled".to_owned()),
            Err(error) if error.contains(NO_SPACE) || error.contains("drawing limit") => {
                return Err(error)
            }
            // It broke further on than the last time: WebKit goes on from the pieces it has. Chrome can't join its own
            // to them, and would draw them all again.
            Err(error)
                if render.pieces.lock().len() as u64
                    > render.webkit_broke.load(Ordering::Acquire) =>
            {
                let made = render.pieces.lock().len() as u64;
                render.webkit_broke.store(made, Ordering::Release);
                crate::diag::warn!(
                    "effects",
                    "{}: {}'s page broke in WebKit ({error}); opening it again and going on from what it has drawn",
                    render.project, render.name
                );
                return Ok(None);
            }
            Err(error) => {
                render.in_chrome.store(true, Ordering::Release);
                if !render.pieces.lock().is_empty() {
                    render.start_over(
                        render.drawn.load(Ordering::Acquire),
                        "WebKit can't draw it any further, so Chrome draws it all",
                    );
                }
                crate::diag::warn!(
                    "effects",
                    "{}: {}'s render failed in WebKit ({error}); drawing it in Chrome",
                    render.project,
                    render.name
                );
                // The card was waited for already.
                let wait = if error == NO_WEBKIT {
                    Duration::ZERO
                } else {
                    CARD_WAIT
                };
                in_browser(app, render, frame, &out, false, ticket, software, wait)
            }
        }
    } else {
        in_browser(app, render, frame, &out, false, ticket, software, CARD_WAIT)
    };
    if matches!(drawn?, chunks::Outcome::Yield) {
        return Ok(None);
    }
    let (made, spent) = {
        let drawing = render.limit.lock();
        (drawing.made, drawing.spent)
    };
    if made > 0 {
        crate::export_speeds::note_graphic(app.store.home(), map, made, spent.as_secs_f64());
    }
    crate::diag::info!(
        "effects",
        "{}: {} rendered in {} ({} frames in {:.1} s, {} of them by spare pages)",
        render.project,
        render.name,
        render.engine.lock(),
        render.frames.load(Ordering::Acquire),
        started.elapsed().as_secs_f64(),
        render.shared.load(Ordering::Acquire)
    );
    Ok(Some(out))
}

/// The longest a render that needs the graphics card waits for a place on it before it's drawn without (#223: every
/// place was taken by other work, and three maps were given up on at once).
const CARD_WAIT: Duration = Duration::from_secs(10 * 60);
const NO_WEBKIT: &str = "WebKit didn't start";
/// There's no browser, or no place on the card, for a spare page now.
const NO_PLACE: &str = "no place for another page now";
/// Draws the render's page in WebKit (`webkit`) or Chrome and makes its video at `out`.
#[allow(
    clippy::too_many_arguments,
    reason = "one render's whole spec, each said once"
)]
fn in_browser(
    app: &Arc<App>,
    render: &Running,
    frame: Frame,
    out: &Path,
    webkit: bool,
    turn: &turns::Ticket,
    software: bool,
    card_wait: Duration,
) -> Result<chunks::Outcome, String> {
    let opening = Opening {
        profile: PROFILE,
        width: frame.width,
        height: frame.height,
        // A page that needs no card is drawn on it in WebKit while this render holds the card's turn (4.5 frames a
        // second to the CPU's 2.5 for a date over footage, Dec 18), and off it in a software turn: WebKit on the
        // CPU, Chrome's software as ever. Either way WebKit, so a render resumed in the other turn keeps its chunks.
        gpu: !software || (webkit && !turn.software_only()),
        off_card: software,
        what: format!("Rendering the {} effect", render.name),
        webkit,
        spare: false,
    };
    let card = if software {
        None
    } else {
        render.hold("waiting for a place on the graphics card");
        let card = browser::card(&app.effects.browsers, &opening.what, card_wait, &|| {
            render.interrupted(app)
        });
        render.hold("");
        card
    };
    if render.interrupted(app) {
        return Err("cancelled".to_owned());
    }
    let page = browser::open_on(&app.effects.browsers, &opening, card)
        .map_err(|error| error.to_string())?;
    if webkit && page.webkit().is_none() {
        return Err(NO_WEBKIT.to_owned());
    }
    *render.engine.lock() = page.engine();
    let dir = folder(&app.store, &render.project, &render.name)?;
    let map = look::is_map(&dir);
    let (waits, patience) = look::page_waits(map);
    // WebGL's pictures have no names, and one asked for again was wrong: all of it is drawn.
    let base = (!map && !render.replacing() && chunks::needs_no_card(&dir))
        .then(|| prints::base(&app.effects, &app.store, &render.project, &dir, frame));
    let named = if map {
        String::new()
    } else {
        format!("&{NAMED}")
    };
    let load = |page: &Page| {
        static PAGE: AtomicU64 = AtomicU64::new(0);
        let nth = PAGE.fetch_add(1, Ordering::Relaxed);
        let token = format!("{}-{nth}-{}", crate::files::now_ms(), render.key);
        let url = format!(
            "http://{}{}{ENTRY}?render={token}{patience}{named}",
            look::page_host(app),
            app.effects.address_of(&render.project, &render.name)
        );
        let since = crate::files::now_ms();
        let missed = || {
            app.effects
                .served
                .misses_since(&render.project, &render.name, since)
        };
        let stuck = Stuck {
            name: &render.name,
            missed: &missed,
        };
        let loaded = browser::load(page, &url, &token, &stuck, waits)?;
        browser::see_through(page)?;
        Ok::<_, String>(loaded)
    };
    let loaded = load(&page)?;
    let said = browser::said(&page)?;
    if let Some(rejected) = said
        .errors
        .iter()
        .find(|error| error.starts_with("window.ready was rejected"))
    {
        return Err(format!("its {rejected}"));
    }
    crate::reject_if(!loaded.seek, "its page has no window.seek(t)")?;
    crate::reject_if(loaded.duration <= 0.0, "its page has no window.duration")?;
    render.typing.lock().clone_from(&loaded.typing);
    let count = (loaded.duration * frame.fps - 1e-6).ceil().max(1.0) as u64;
    render.frames.store(count, Ordering::Release);
    let on_card = page.holds_gpu_slot();
    let another = || {
        // On the same hardware as the first, or its pictures aren't quite the same.
        let card = if on_card {
            Some(edit_engine::gpu::take(&opening.what).ok_or(NO_PLACE)?)
        } else {
            None
        };
        let opening = Opening {
            spare: true,
            what: opening.what.clone(),
            ..opening
        };
        let spare =
            browser::open_on(&app.effects.browsers, &opening, card).map_err(
                |error| match error {
                    browser::OpenError::NoSpare => NO_PLACE.to_owned(),
                    error => error.to_string(),
                },
            )?;
        if spare.engine() != page.engine() || spare.holds_gpu_slot() != on_card {
            return Err("it opened as another kind of page".to_owned());
        }
        if load(&spare)?.duration.to_bits() != loaded.duration.to_bits() {
            return Err("its page says another length".to_owned());
        }
        let effects = &app.effects;
        if effects
            .code_now(&app.store, &render.project, &render.name, true)
            .as_deref()
            != Some(render.key.as_str())
        {
            return Err("its code has changed".to_owned());
        }
        Ok(spare)
    };
    chunks::Capture {
        app,
        render,
        turn,
        frame,
        page: &page,
        out,
        count,
        waits,
        rate: rate_arg(app, &render.project),
        base,
        another: (!map).then_some(&another),
    }
    .run()
}

/// The project's rate as FFmpeg reads it.
fn rate_arg(app: &App, project: &str) -> String {
    app.store
        .get(project)
        .map_or_else(|| "30".to_owned(), |live| Frame::rate_arg(&live.project))
}

/// The frames in `dir` made into the render's H.264 at `out`.
fn encode_pngs(
    dir: &Path,
    frame: Frame,
    rate: &str,
    stacked: bool,
    out: &Path,
    indexes: &[u64],
    hardware: Option<&[String]>,
) -> Result<(), String> {
    let first = indexes.first().ok_or("no frames in a chunk")?;
    let input = [
        "-framerate".to_owned(),
        rate.to_owned(),
        "-start_number".to_owned(),
        first.to_string(),
        "-i".to_owned(),
        dir.join("frame-%05d.png").to_string_lossy().into_owned(),
    ];
    let argv = encoder_command(input, frame, stacked, out, indexes.len(), hardware);
    let done = crate::process::run(&argv, Duration::from_secs(3600))
        .map_err(|error| format!("ffmpeg: {error}"))?;
    if !done.status.success() {
        let _ = std::fs::remove_file(out);
        return Err(format!(
            "ffmpeg: {}",
            crate::process::last_line(&done.stderr_text(), "it stopped")
        ));
    }
    Ok(())
}

fn encoder_command(
    input: impl IntoIterator<Item = String>,
    frame: Frame,
    stacked: bool,
    out: &Path,
    frames: usize,
    hardware: Option<&[String]>,
) -> Vec<String> {
    let mut argv = vec![crate::config::tool("ffmpeg").to_string_lossy().into_owned()];
    argv.extend(["-hide_banner", "-loglevel", "error", "-y"].map(str::to_owned));
    argv.extend(input);
    argv.extend(["-frames:v".to_owned(), frames.to_string()]);
    argv.extend(encode_args(frame, stacked, hardware));
    argv.extend(["-an", "-movflags", "+faststart", "-f", "mp4"].map(str::to_owned));
    argv.push(out.to_string_lossy().into_owned());
    crate::process::heavy_command(&argv, crate::process::HeavyKind::Render)
}

/// Whether a stacked render shows nothing at all: its alpha (the lower half) no brighter than `CLEAR_ALPHA_LUMA` on
/// its keyframes, then on every frame.
pub fn sees_nothing(path: &Path) -> bool {
    let brightest = |keyframes: bool| -> Option<u32> {
        let mut argv: Vec<String> =
            vec![crate::config::tool("ffmpeg").to_string_lossy().into_owned()];
        argv.extend(["-hide_banner", "-loglevel", "error"].map(str::to_owned));
        if keyframes {
            argv.extend(["-skip_frame".to_owned(), "nokey".to_owned()]);
        }
        argv.extend(["-i".to_owned(), path.to_string_lossy().into_owned()]);
        argv.extend(
            [
                "-vf",
                "crop=iw:ih/2:0:ih/2,signalstats,metadata=print:key=lavfi.signalstats.YMAX:file=-",
                "-f",
                "null",
                "-",
            ]
            .map(str::to_owned),
        );
        let said = crate::process::run(&argv, Duration::from_secs(600))
            .ok()?
            .stdout_text();
        said.split("YMAX=")
            .skip(1)
            .filter_map(|rest| {
                rest.split(|char: char| !char.is_ascii_digit())
                    .next()?
                    .parse::<u32>()
                    .ok()
            })
            .max()
    };
    match brightest(true) {
        Some(keys) if keys <= CLEAR_ALPHA_LUMA => {
            brightest(false).is_some_and(|all| all <= CLEAR_ALPHA_LUMA)
        }
        _ => false,
    }
}

fn current(app: &App, render: &Running) -> Result<(), Ended> {
    if render.cancelled() {
        return Err(Ended::Cancelled);
    }
    if !render.holds_project(app) {
        // Ownership changed after admission. A completed file is reusable
        // when the project comes back and this isn't a failed render.
        return Err(Ended::Cancelled);
    }
    if app
        .effects
        .code_now(&app.store, &render.project, &render.name, true)
        .as_deref()
        != Some(render.key.as_str())
    {
        return Err(Ended::Outdated);
    }
    Ok(())
}

struct Checked {
    frame: Frame,
    probe: edit_engine::media::Probe,
    stacked: bool,
}

/// Validate before any upload. Check ownership and the code again after the upload.
fn check(app: &App, render: &Running, out: &Path) -> Result<Checked, Ended> {
    let live = app
        .store
        .get(&render.project)
        .ok_or_else(|| Ended::Failed("the project is gone".to_owned()))?;
    let frame = Frame::of(&live.project);
    let probe = edit_engine::media::probe(out).map_err(|error| {
        // A retry can resume a valid staged file. A broken one would
        // otherwise be picked up repeatedly without drawing again.
        if render.replacing() {
            let _ = std::fs::remove_file(out);
        }
        Ended::Failed(format!("its render isn't a video Edit can read ({error})"))
    })?;
    if probe.kind != edit_core::MediaKind::Video || probe.duration <= 0.0 {
        let _ = std::fs::remove_file(out);
        return Err(Ended::Failed(
            "its render isn't a video Edit can read".to_owned(),
        ));
    }
    // A stacked render is twice as tall as the frame is for its width.
    let stacked = probe.width > 0
        && (f64::from(probe.height) / f64::from(probe.width)
            - 2.0 * f64::from(frame.height) / f64::from(frame.width))
        .abs()
            < 0.01;
    if stacked && sees_nothing(out) {
        let _ = std::fs::remove_file(out);
        return Err(Ended::Failed(format!(
            "its render came out fully transparent, nothing drawn on any of its {} frames, though its page loaded and seeked: check that seek(t) draws every moment once what it shows (pictures, fonts, video) has loaded, with look_at_effect",
            render.frames.load(Ordering::Acquire)
        )));
    }
    if !live.project.media.iter().any(|media| match &render.upload {
        RenderUpload::Restore(key) => names_render(media, &render.name, key),
        _ => media.effect.as_deref() == Some(render.name.as_str()),
    }) {
        return Err(Ended::Cancelled);
    }
    current(app, render)?;
    Ok(Checked {
        frame,
        probe,
        stacked,
    })
}

async fn place(app: &Arc<App>, render: &Arc<Running>, out: PathBuf) -> Result<(), Ended> {
    let checked = {
        let (app, render, out) = (Arc::clone(app), Arc::clone(render), out.clone());
        crate::spawn_blocking(move || check(&app, &render, &out))
            .await
            .map_err(|error| Ended::Failed(format!("checking the render: {error}")))??
    };
    let made = if crate::cloud_media::cloud_project(app, &render.project) {
        Some(
            crate::cloud_media::upload_render_version(
                app,
                &render.project,
                &out,
                &checked.probe,
                &render.name,
                &render.upload,
            )
            .await
            .map_err(Ended::Failed)?,
        )
    } else {
        None
    };
    let cloud_key = made
        .as_ref()
        .and_then(|made| made.cloud.as_ref())
        .map(|cloud| cloud.original.clone());
    if let RenderUpload::Restore(key) = &render.upload {
        crate::diag::info!(
            "effects",
            "{}: redrew {} and restored {key}",
            render.project,
            render.name
        );
        app.media.preview_landed(key);
    }
    let placed = {
        let (app, render) = (Arc::clone(app), Arc::clone(render));
        crate::spawn_blocking(move || place_checked(&app, &render, &out, checked, made))
            .await
            .map_err(|error| Ended::Failed(format!("putting its render in crashed ({error})")))?
    };
    if let Some(key) = cloud_key {
        if matches!(placed, Ok(true)) {
            crate::effect_cloud::in_use(app, &render.project, &render.name, &key).await;
        } else if !matches!(render.upload, RenderUpload::Restore(_)) {
            crate::effect_cloud::replaced(app.store.home(), &render.project, &render.name, &key);
        }
    }
    if matches!(placed, Ok(true)) {
        super::versions::keep(app, &render.project, &render.name, &render.key, "rendered");
    }
    placed.map(|_| ())
}

fn place_checked(
    app: &Arc<App>,
    render: &Running,
    out: &Path,
    checked: Checked,
    made: Option<crate::cloud_media::Made>,
) -> Result<bool, Ended> {
    current(app, render)?;
    let Checked {
        frame,
        probe,
        stacked,
    } = checked;
    let target =
        renders_dir(app, &render.project).join(format!("{}-{}.mp4", render.name, render.key));
    let (path, cloud) = made.map_or_else(
        || (target.to_string_lossy().into_owned(), None),
        |made| (made.path, made.cloud),
    );
    let mut swap = None;
    let mut previous = None;
    let name = render.name.clone();
    let key = render.key.clone();
    let restoring = matches!(render.upload, RenderUpload::Restore(_));
    let waves = if restoring {
        crate::checks::sounds::Waves::new()
    } else {
        app.store
            .get(&render.project)
            .map(|live| crate::checks::sounds::typing_waves(app, &live.project))
            .unwrap_or_default()
    };
    // A restore already checked the lease and can write while its holder only has the edit open.
    let origin = if restoring { "cloud" } else { "effects" };
    let placed = app
        .store
        .update(&render.project, origin, |edited| {
            if Frame::of(edited) != frame || render.cancelled() {
                return Err("the edit changed while rendering".to_owned());
            }
            if restoring && !effect_cloud::may_repair(app, &render.project) {
                return Err("the project lock was lost while restoring the render".to_owned());
            }
            let mut placed = false;
            for media in edited
                .media
                .iter_mut()
                .filter(|media| match &render.upload {
                    RenderUpload::Restore(key) => names_render(media, &name, key),
                    _ => media.effect.as_deref() == Some(name.as_str()),
                })
            {
                media.path.clone_from(&path);
                media.kind = probe.kind;
                media.duration = probe.duration;
                media.width = if stacked { frame.width } else { probe.width };
                media.height = if stacked { frame.height } else { probe.height };
                media.fps = probe.fps;
                media.has_audio = probe.has_audio;
                if !restoring {
                    media.effect_key = Some(key.clone());
                    media.typing = render.typing.lock().clone();
                }
                media.stacked_alpha = stacked;
                if let Some(copy) = &media.cloud {
                    previous = Some(copy.original.clone());
                }
                media.cloud.clone_from(&cloud);
                placed = true;
            }
            if placed && !restoring {
                crate::checks::sounds::fit_typing(edited, &waves);
            }
            if placed && render.replacing() {
                swap = Some(replace::Swap::begin(out, &target)?);
            }
            Ok(placed)
        })
        .map_err(Ended::Failed)?
        .1;
    if !placed {
        return Ok(false);
    }
    if restoring {
        app.cloud_projects.wrote(&render.project, false);
    }
    if let Some(swap) = swap {
        swap.finish();
    }
    if let Some(previous) = previous {
        crate::effect_cloud::replaced(app.store.home(), &render.project, &render.name, &previous);
    }
    prune(app, &render.project, &render.name, &target);
    app.media.ensure(&path, &probe, true);
    app.feed.publish_about(
        "render",
        &format!(
            "{} rendered ({} frames)",
            render.name,
            render.frames.load(Ordering::Acquire)
        ),
        Some(&render.project),
        Severity::Info,
        Some(json!({ "effect": render.name, "done": true })),
    );
    Ok(true)
}

/// The effect's older renders here go once a new one is placed.
fn prune(app: &App, project: &str, name: &str, kept: &Path) {
    let Ok(entries) = std::fs::read_dir(renders_dir(app, project)) else {
        return;
    };
    let prefix = format!("{name}-");
    let kept_key = kept
        .file_stem()
        .and_then(|stem| stem.to_str())
        .and_then(|stem| stem.strip_prefix(&prefix))
        .unwrap_or_default()
        .to_owned();
    let mut old = Vec::new();
    for entry in entries.flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        if let Some(key) = file
            .strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix(".chunks"))
        {
            if key.len() == 12
                && !crate::file_pins::pinned(entry.path())
                && key.bytes().all(|byte| byte.is_ascii_hexdigit())
                && app.effects.renders.running(project, name, key).is_none()
            {
                let _ = std::fs::remove_dir_all(entry.path());
            }
            continue;
        }
        let Some(key) = file
            .strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix(".mp4"))
        else {
            continue;
        };
        if key.len() != 12
            || !key.bytes().all(|byte| byte.is_ascii_hexdigit())
            || app.effects.renders.running(project, name, key).is_some()
            || entry.path() == kept
        {
            continue;
        }
        if let Ok(at) = entry.metadata().and_then(|m| m.modified()) {
            old.push((at, entry.path()));
        }
    }
    // Undo may still show the previous render. Exports can hold an older
    // version for the entire time their queued snapshot is in use.
    old.sort_unstable();
    old.pop();
    for (_, path) in old {
        if !crate::file_pins::pinned(&path) {
            let _ = std::fs::remove_file(path);
        }
    }
    prints::prune(&renders_dir(app, project), &prefix, &kept_key);
}

/// What the agent is told of an effect's render (effects.ts `renderLine`): None while it isn't on the timeline.
pub fn render_line(app: &App, project: &str, name: &str) -> Option<String> {
    let effect = app
        .effects
        .needed_for(&app.store, project, |candidate| candidate == name)
        .pop()?;
    let fonts = super::fonts_missing_line(&app.effects.fonts_missing(&app.store, project, name));
    let with_fonts = |line: String| {
        if fonts.is_empty() {
            line
        } else {
            format!("{line} {fonts}")
        }
    };
    if effect.fresh {
        return Some(with_fonts(
            "Its render is of this code: that's what plays and exports.".to_owned(),
        ));
    }
    let state = effect
        .current
        .as_ref()
        .and_then(|current| app.render_state(project, name, &current.key));
    if state
        .as_deref()
        .is_some_and(|line| line.starts_with("its render failed"))
    {
        if let Some(current) = &effect.current {
            if let Some(pending) = app.effects.renders.untold.lock().get_mut(project) {
                pending.remove(&id(project, name, &current.key));
            }
        }
    }
    Some(with_fonts(match state {
        None => "Its render follows a few seconds after the code stops changing; until then the viewer plays the code live, and Edit's frames (render_frame, contact_sheet) draw it live from its code.".to_owned(),
        Some(state) => format!("Its render: {state}."),
    }))
}

/// Every render under way, for status: `{effect, project, state, drawn, frames}`.
pub fn under_way(app: &App) -> Vec<Value> {
    app.effects
        .renders
        .all()
        .into_iter()
        .filter(|r| !r.interrupted(app))
        .map(|r| {
            let pace = r.pace();
            let saved = r.saved(&pace);
            json!({
                "project": r.project, "effect": r.name, "engine": *r.engine.lock(),
                "drawn": saved, "frames": pace.frames, "holding": r.held(), "eta_s": pace.left_s,
                "run_id": r.run_id, "version": r.key, "reason": r.reason,
            })
        })
        .collect()
}

/// `page` (tests): its engine's name.
pub fn engine_of(page: &Page) -> &'static str {
    page.engine()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_map_with_canvas_shadows_draws_in_chrome() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(ENTRY),
            r#"<script src="edit-map/map.js"></script><script src="roof.js"></script>"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("roof.js"), "map.glow(place);").unwrap();
        assert_eq!(webkit_draws(dir.path(), true), cfg!(target_os = "linux"));
        std::fs::write(dir.path().join("roof.js"), "ctx.shadowBlur = 90;").unwrap();
        assert!(!webkit_draws(dir.path(), true));
        std::fs::write(dir.path().join(ENTRY), r#"<script src="roof.js"></script>"#).unwrap();
        assert!(webkit_draws(dir.path(), false));
    }

    #[test]
    fn a_canvas_filtered_through_an_svg_draws_in_chrome() {
        let dir = tempfile::tempdir().unwrap();
        let page = |code: &str| std::fs::write(dir.path().join(ENTRY), code).unwrap();
        page("<script>wx.filter = \"url(#shadowf)\"; wx.drawImage(text, 0, 0);</script>");
        assert!(!webkit_draws(dir.path(), false));
        page("<script>wx.filter = `blur(${GLOW}px)`; rows.filter((row) => row);</script>");
        assert!(webkit_draws(dir.path(), false));
        page("<script>title.style.filter = 'url(#shadowf)';</script>");
        assert!(webkit_draws(dir.path(), false));
    }

    #[test]
    fn webgl_over_footage_draws_in_chrome() {
        let dir = tempfile::tempdir().unwrap();
        let page = |code: &str| std::fs::write(dir.path().join(ENTRY), code).unwrap();
        page("<video src=\"beneath.mp4\"></video><script>canvas.getContext('2d')</script>");
        std::fs::write(dir.path().join("beneath.mp4"), b"footage").unwrap();
        assert!(webkit_draws(dir.path(), false));
        page("<video src=\"beneath.mp4\"></video><script>canvas.getContext('webgl')</script>");
        assert!(!webkit_draws(dir.path(), false));
        std::fs::remove_file(dir.path().join("beneath.mp4")).unwrap();
        assert!(webkit_draws(dir.path(), false));
    }

    #[test]
    fn cache_cleanup_does_not_wait_for_a_render_registry_update() {
        let renders = Renders::default();
        let _work = renders.begin_preparation("p1").unwrap();
        assert_eq!(renders.projects_for_cleanup(), Some(vec!["p1".into()]));
        let _update = renders.running.lock();
        assert!(renders.projects_for_cleanup().is_none());
    }

    #[test]
    fn status_counts_verified_frames_once_and_separates_runs_and_restarts() {
        let make = || Running::new("p", "cutin", "v1", RenderUpload::New, "first render");
        let running = make();
        running.frames.store(14049, Ordering::Release);
        running.pieces.lock().insert("chunk".into(), 3000);
        running.drawn.store(3300, Ordering::Release);
        let first = running.progress(1, false);
        assert_eq!(first["done"], 3000);
        assert_eq!(first["in_progress"], 300);
        running.drawn.store(3000, Ordering::Release);
        let yielded = running.progress(2, false);
        assert_eq!(yielded["done"], first["done"]);
        assert_eq!(yielded["run_id"], first["run_id"]);
        assert_ne!(make().progress(2, false)["run_id"], first["run_id"]);
        running.start_over(3000, "encoder changed");
        let after = running.progress(3, false);
        assert_eq!(after["done"], 0);
        assert!(after.get("in_progress").is_none());
        assert_eq!(after["started_over"]["why"], "encoder changed");
        assert_eq!(after["version"], "v1");
    }

    #[test]
    fn transient_draws_retry_and_only_advancing_checkpoints_extend_the_limit() {
        for error in [
            "Chrome didn't start",
            "Chrome closed",
            "Chrome Page.captureScreenshot timed out",
            "map lost its drawing",
            "ffmpeg: nvenc failed",
        ] {
            assert!(retry_draw(error), "{error}");
        }
        for error in [
            "No space left on device",
            "needs about 1 GB free",
            "its page threw at 1.20 s: TypeError",
            "its page has no window.duration",
        ] {
            assert!(!retry_draw(error), "{error}");
        }
        let mut limit = DrawingLimit::default();
        let long = Duration::from_secs(1500);
        assert!(!limit.checkpoint(Duration::from_secs(1), 10, 100).unwrap());
        // As many stretches as it takes, starting over once on the way.
        for done in [20, 30, 40, 5, 50, 60, 70, 80, 90] {
            assert!(limit.checkpoint(long, done, 100).unwrap());
        }
        let mut stuck = DrawingLimit::default();
        for _ in 0..3 {
            assert!(stuck.checkpoint(long, 10, 100).unwrap());
        }
        assert!(stuck.checkpoint(long, 10, 100).is_err());
    }

    #[test]
    fn only_code_failures_ask_for_an_effect_fix() {
        assert!(code_failure("its page has no window.seek(t)"));
        for error in [
            "ffmpeg: encoder refused the session",
            "Chrome closed",
            "the map's tiles failed",
            "No space left on device (os error 28)",
            "its window.ready was rejected (this computer's browser has no WebGL)",
            "could not reach Edit's relay",
            "its window.ready was rejected: The browser supports WebGL, but initialization failed.",
            "its page threw at 2.10 s: Error: Google's map quota is used up for now (Google: Quota exceeded)",
            "its page threw at 0.00 s: the map's tiles didn't finish loading in 170 s; the frame wasn't drawn",
        ] {
            assert!(!code_failure(error), "{error}");
            assert!(tried_again(error), "{error}");
        }
        assert!(!tried_again("its page has no window.seek(t)"));
    }

    #[test]
    fn encode_args_are_effects_ts() {
        let frame = Frame {
            width: 1920,
            height: 1080,
            fps: 30.0,
        };
        assert_eq!(video_rate(frame, false), (17_418_240, 15));
        let plain = encode_args(frame, false, None).join(" ");
        assert_eq!(
            plain,
            "-vf scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=bt709 -c:v libx264 -preset medium -crf 17 -maxrate 17418240 -bufsize 34836480 -g 15 -bf 0 -colorspace bt709 -color_primaries bt709 -color_trc bt709 -color_range tv"
        );
        let stacked = encode_args(
            Frame {
                width: 3840,
                height: 2160,
                fps: 30.0,
            },
            true,
            Some(&["-c:v".to_owned(), "h264_nvenc".to_owned()]),
        )
        .join(" ");
        assert!(stacked.contains("vstack=inputs=2,scale=3640:4096,setparams"));
        assert!(stacked.contains("-c:v h264_nvenc -b:v "));
    }
}
