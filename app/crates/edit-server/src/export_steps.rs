//! The Exports queue and an export's steps (apps/server/src/export_steps.ts): what `GET /api/exports/activity` and
//! `GET /api/projects/{id}/export` say.
//!
//! The queue is the registry's exports (exports.rs) with the job table's (`export:<project>`) that nothing here runs:
//! one a restart carried on that couldn't start waits there to go again, and one that failed is kept until the
//! project's next export (`table_rows`). A share's export is its share's row.
//!
//! Each export going carries its steps, as the Export dialog draws them: here, the video and its save. The video's
//! time left is its own pace once that's heard (the engine's frames over some seconds), else this computer's measured
//! pace (export_speeds.rs), smoothed so it neither jumps about nor creeps back up. Nothing real new for a minute
//! (`STILL_MS`): the bar stops where it is and its step says so. Never back within a run; an ended run's steps are kept
//! done, with their times, for ten minutes (the dialog's Done).
//!
//! A pending request says when it's making a language version and lists graphics in timeline order when it waits
//! for their renders. Frame counters give each render its own pace.

mod share;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{json, Value};

use crate::export_bar::{JOINING, MIXING};
use crate::exports::Activity;
use crate::jobs::{State, Until};
use crate::App;

/// Nothing real new for this long: the bar stops where it is and its step says so.
pub const STILL_MS: u64 = 60_000;
/// A stage's start or end is taken as seen when the look before was this recent.
const LOOK_MS: u64 = 5_000;
/// How long a run's steps are kept once it's over, for the Export dialog's Done.
const FINISHED_MS: u64 = 10 * 60_000;
/// Looked at within this long: the same run.
const SAME_RUN_MS: u64 = 15_000;

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Step {
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub what: Option<&'static str>,
    pub state: &'static str,
    pub label: String,
    pub progress: Option<f64>,
    pub left_s: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub took_s: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_s: Option<u64>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Steps {
    #[serde(rename = "where")]
    pub place: &'static str,
    pub steps: Vec<Step>,
    pub queued: bool,
    pub elapsed_s: u64,
    pub left_s: Option<u64>,
    pub progress: f64,
}

#[derive(Default)]
struct Run {
    graphics: Vec<Graphic>,
    since: u64,
    seen: u64,
    prev: Option<u64>,
    video: Option<(u64, f64)>,
    phase: String,
    phase_video: Option<(u64, f64)>,
    shown: HashMap<&'static str, (f64, u64)>,
    own: HashSet<&'static str>,
    stage: &'static str,
    stage_at: u64,
    starts: HashMap<&'static str, u64>,
    took: HashMap<&'static str, u64>,
    up_at: Option<u64>,
    credit: f64,
    real: String,
    real_at: Option<u64>,
    held: Option<f64>,
    last: Option<f64>,
    top: f64,
    said: Option<Steps>,
}

#[derive(Default)]
struct Runs {
    going: HashMap<String, Run>,
    finished: HashMap<String, (Steps, u64)>,
}

fn runs() -> &'static Mutex<Runs> {
    static RUNS: OnceLock<Mutex<Runs>> = OnceLock::new();
    RUNS.get_or_init(|| Mutex::new(Runs::default()))
}

/// "41:12", "1:48:29": a place or a length on the timeline.
pub fn clock_of(seconds: f64) -> String {
    let whole = seconds.max(0.0).floor() as u64;
    let (h, m, s) = (whole / 3600, (whole % 3600) / 60, whole % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// A time shown, smoothed: counting down between looks, moving toward a new estimate gradually, rising only when the
/// estimate is a good deal above it.
fn smooth(run: &mut Run, key: &'static str, raw: Option<f64>, now: u64) -> Option<f64> {
    let Some(raw) = raw else {
        run.shown.remove(key);
        return None;
    };
    let mut value = raw.max(0.0);
    if let Some((was, at)) = run.shown.get(key).copied() {
        let dt = now.saturating_sub(at) as f64 / 1000.0;
        let expected = (was - dt).max(0.0);
        let pull = 1.0 - (-dt / 8.0).exp();
        value = expected + (value - expected) * pull;
        if value > expected && raw < expected * 1.25 + 15.0 {
            value = expected;
        }
    }
    run.shown.insert(key, (value, now));
    Some(value)
}

/// A step's time left, from its own pace once heard, else from this computer's measured pace.
fn own_pace(
    run: &mut Run,
    key: &'static str,
    own: Option<f64>,
    guess: Option<f64>,
    now: u64,
) -> Option<f64> {
    let Some(own) = own else {
        return smooth(run, key, guess, now);
    };
    if run.own.insert(key) {
        run.shown.remove(key);
    }
    smooth(run, key, Some(own), now)
}

/// A step not yet started retains its whole estimate. Counting waiting
/// time off a copy or upload would put the share at 99% as the video ends.
fn waiting_for(run: &mut Run, key: &'static str, guess: Option<f64>, now: u64) -> Option<f64> {
    if let Some(value) = guess {
        run.shown.insert(key, (value, now));
    } else {
        run.shown.remove(key);
    }
    guess
}

fn rounded_seconds(ms: u64) -> u64 {
    ms.saturating_add(500) / 1000
}

impl Run {
    fn record_stage(&mut self, stage: &'static str, now: u64) {
        let gap = now.saturating_sub(self.prev.unwrap_or(self.since));
        self.prev = Some(now);
        if self.stage == stage {
            return;
        }
        if gap <= LOOK_MS {
            if let Some(start) = self.starts.get(self.stage) {
                self.took
                    .insert(self.stage, rounded_seconds(now.saturating_sub(*start)));
            }
            self.starts.insert(
                stage,
                if self.stage.is_empty() {
                    self.since
                } else {
                    now
                },
            );
        } else {
            self.starts.remove(stage);
        }
        self.stage_at = now;
        self.stage = stage;
    }
}

#[derive(Default)]
struct Graphic {
    name: String,
    what: Option<&'static str>,
    label: String,
    first: Option<(u64, u64)>,
    frames: u64,
    drawn: u64,
    active: bool,
    done: bool,
}

impl Graphic {
    fn observe(&mut self, now: u64, drawn: u64, frames: u64) {
        if drawn < self.drawn {
            self.first = None;
        }
        self.first.get_or_insert((now, drawn));
        self.frames = frames.max(1);
        self.drawn = drawn.min(self.frames);
    }

    fn rate(&self, now: u64) -> Option<f64> {
        let (at, was) = self.first?;
        let elapsed = now.saturating_sub(at);
        (elapsed >= 1000 && self.drawn > was)
            .then(|| (self.drawn - was) as f64 * 1000.0 / elapsed as f64)
    }
}

fn graphic_steps(run: &Run, now: u64, measured: Option<f64>, maps: Option<f64>) -> Vec<Step> {
    let rate = |map: bool| {
        let sample = if map { maps } else { measured };
        sample
            .or_else(|| {
                run.graphics
                    .iter()
                    .filter(|g| g.active && (g.what == Some("map")) == map)
                    .find_map(|g| g.rate(now))
            })
            .filter(|r| *r > 0.0)
    };
    let normal = rate(false);
    let map = rate(true);
    let mut current = run.graphics.iter().any(|g| g.active && !g.done);
    run.graphics
        .iter()
        .map(|g| {
            let state = if g.done {
                "done"
            } else if g.active || !current {
                current = true;
                "current"
            } else {
                "waiting"
            };
            Step {
                kind: "graphic",
                what: g.what,
                state,
                label: g.label.clone(),
                progress: (state == "current").then(|| g.drawn as f64 / g.frames.max(1) as f64),
                left_s: if g.done {
                    Some(0.0)
                } else {
                    g.rate(now)
                        .or(if g.what == Some("map") { map } else { normal })
                        .map(|fps| g.frames.saturating_sub(g.drawn) as f64 / fps)
                },
                note: None,
                took_s: None,
                elapsed_s: None,
            }
        })
        .collect()
}

fn waiting_for_graphics(line: &str) -> bool {
    line == "waiting for its graphics"
        || line.starts_with("waiting for a graphic to render:")
        || line.starts_with("waiting for its graphics to render:")
}

/// The steps of project `id`'s export under way here, or `None` when none is. `job`: its row in the registry.
pub fn steps_of(app: &App, id: &str, job: &Activity, now: u64) -> Option<Steps> {
    let live = app.store.get(id)?;
    // Reading effect code may touch disk. Do it on the route's blocking worker, outside the runs lock.
    let pending = (job.state == "queued")
        .then(|| app.jobs.get(&crate::jobs::key_of("export", id, "")))
        .flatten()
        .filter(|j| j.live() && crate::exports::graphics_wait(j));
    let wait = pending.as_ref().filter(|pending| {
        job.waiting
            .as_deref()
            .or(pending.step.as_deref())
            .is_some_and(waiting_for_graphics)
    });
    let review = share::Review::read(app, id, now);
    let feedback = job.share == Some(true) || review.line.is_some();
    let stage = review.stage(wait.is_some());
    let needed = if stage == "graphic" {
        let range = wait.and_then(|j| {
            crate::exports::options_of(j.args.get("options"))
                .ok()
                .and_then(|o| o.range)
        });
        let only = crate::exports::graphics_in(&live.project, range);
        app.effects
            .needed_for(&app.store, id, |name| {
                only.as_ref().is_none_or(|names| names.contains(name))
            })
            .into_iter()
            .filter(|e| !e.fresh)
            .map(|e| {
                let what = if e.media.kind == edit_core::MediaKind::Audio {
                    Some("sound")
                } else if crate::effects::folder(&app.store, id, &e.name)
                    .is_ok_and(|dir| crate::effects::look::is_map(&dir))
                {
                    Some("map")
                } else {
                    None
                };
                (e, what)
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let mut all = runs().lock();
    let exporting = job.state == "queued" || job.state == "running";
    if !exporting && review.line.is_none() {
        all.going.remove(id);
        return None;
    }
    let project = &live.project;
    let fps = project.fps().max(1.0);
    let seconds = job
        .seconds
        .unwrap_or_else(|| project.duration() as f64 / fps);
    let frames = (seconds * fps).round();
    let since = review
        .started
        .or(job.started_ms)
        .or_else(|| pending.as_ref().map(|j| j.started_ms))
        .unwrap_or(now);
    let fresh = all
        .going
        .get(id)
        .is_none_or(|was| now.saturating_sub(was.seen) >= SAME_RUN_MS);
    if fresh {
        all.going.insert(
            id.to_owned(),
            Run {
                since,
                seen: now,
                ..Run::default()
            },
        );
    }
    let run = all.going.get_mut(id)?;
    run.seen = now;
    run.since = run.since.min(since);
    run.record_stage(stage, now);
    for g in &mut run.graphics {
        g.done = true;
        g.active = false;
    }
    for (e, what) in needed {
        let idx = run
            .graphics
            .iter()
            .position(|g| g.name == e.name)
            .unwrap_or_else(|| {
                let at = project
                    .clips
                    .iter()
                    .filter_map(|clip| {
                        let edit_core::ClipContent::Video { media, .. } = &clip.content else {
                            return None;
                        };
                        (project.media(media)?.effect.as_ref() == Some(&e.name))
                            .then_some(clip.start)
                    })
                    .min()
                    .unwrap_or_default();
                run.graphics.push(Graphic {
                    name: e.name.clone(),
                    what,
                    label: clock_of(at as f64 / fps),
                    frames: (e.media.duration * fps).ceil().max(1.0) as u64,
                    ..Graphic::default()
                });
                run.graphics.len() - 1
            });
        let Some(g) = run.graphics.get_mut(idx) else {
            continue;
        };
        g.done = false;
        if let Some(render) = e
            .current
            .and_then(|c| app.effects.renders.running(id, &e.name, &c.key))
        {
            use std::sync::atomic::Ordering::Relaxed;
            let frames = render.frames.load(Relaxed);
            if frames > 0 {
                g.active = true;
                g.observe(now, render.drawn.load(Relaxed), frames);
            }
        }
    }
    let graphics = graphic_steps(
        run,
        now,
        crate::export_speeds::figure(app.store.home(), "graphic_fps"),
        crate::export_speeds::figure(app.store.home(), "map_fps"),
    );
    let drawing = graphics.iter().any(|g| g.state == "current");
    let queued = job.state == "queued" && stage == "video";
    let spf = crate::export_speeds::export_spf(app.store.home());
    let p = if job.state == "running" && stage == "video" {
        job.progress.clamp(0.0, 1.0)
    } else {
        0.0
    };
    // A file downloading quickly (or very slowly) tells us nothing about
    // the encoder's speed. Show the preparation step until frames arrive.
    let phase = job
        .phase
        .as_deref()
        .filter(|_| stage == "video")
        .unwrap_or_default();
    let preparing = !matches!(phase, "" | JOINING | MIXING);
    if preparing {
        run.video = None;
    } else if p > 0.0 && run.video.is_none() {
        run.video = Some((now, p));
    }
    if run.phase != phase {
        run.phase_video = (!phase.is_empty()).then_some((now, p));
        phase.clone_into(&mut run.phase);
    }
    let from = if preparing {
        None
    } else if phase.is_empty() {
        run.video
    } else {
        run.phase_video
    };
    let (wait_ms, moved) = if phase.is_empty() {
        (5000, 0.005)
    } else {
        (3000, 0.002)
    };
    let own = from
        .filter(|(at, was)| now.saturating_sub(*at) >= wait_ms && p - was >= moved)
        .map(|(at, was)| (p - was) / (now.saturating_sub(at) as f64 / 1000.0));
    let video_own = own.filter(|_| stage == "video").map(|own| (1.0 - p) / own);
    let video_guess = if video_own.is_none() && phase.is_empty() {
        spf.map(|spf| frames * spf * (1.0 - p))
    } else {
        None
    };
    let mut grounded = video_own.is_some();
    let mut video = Step {
        kind: "video",
        what: None,
        state: match stage {
            "copy" | "upload" => "done",
            "graphic" => "waiting",
            _ if queued => "waiting",
            _ => "current",
        },
        label: clock_of(seconds),
        progress: (stage == "video" && !queued).then_some(p),
        left_s: match stage {
            "graphic" => waiting_for(run, "video", video_guess, now),
            "video" => own_pace(run, "video", video_own, video_guess, now),
            _ => Some(0.),
        },
        note: None,
        took_s: None,
        elapsed_s: None,
    };
    if queued {
        video.note.clone_from(&job.waiting);
    } else if !phase.is_empty() {
        video.note = Some(phase.to_owned());
    }
    if stage == "graphic" && graphics.is_empty() {
        video.state = "current";
        video.progress = Some(0.);
        video.note = Some(if review.line.as_deref() == Some("waiting for map shots") {
            "waiting for the map shots".into()
        } else {
            "waiting for its graphics".into()
        });
    } else if video.state == "current" {
        match review.line.as_deref() {
            Some("waiting for slowed shots") => {
                video.note = Some("waiting for the slowed shots".into())
            }
            Some("waiting for this project's other export") => {
                video.note = Some("waiting for its other export".into())
            }
            Some(line) if line.starts_with("making the ") && line.ends_with(" version") => {
                video.note = Some(line.to_owned())
            }
            _ => {}
        }
    }
    let video_left = video.left_s;
    let mut steps = graphics;
    steps.push(video);
    if feedback {
        let (rest, measured) = review.steps(run, app.store.home(), seconds, now);
        grounded |= measured;
        steps.extend(rest);
    } else {
        let save_at = Path::new(&job.path)
            .parent()
            .map_or_else(String::new, crate::export_folder::home_path);
        steps.push(Step {
            kind: "save",
            what: None,
            state: "waiting",
            label: save_at,
            progress: None,
            left_s: Some(0.0),
            note: None,
            took_s: None,
            elapsed_s: None,
        });
    }
    let grounded = grounded
        || (drawing
            && run
                .graphics
                .iter()
                .any(|g| g.active && g.rate(now).is_some()));
    let mut left = steps
        .iter()
        .try_fold(0.0, |sum, step| step.left_s.map(|left| sum + left));
    if stage != "graphic" && !queued && !grounded {
        left = None;
    }
    let elapsed = if queued {
        0.0
    } else {
        now.saturating_sub(run.since) as f64 / 1000.0
    };
    // Carried on (a restart, a stall): the video made before is time already spent, at this run's pace.
    let made = job.made.unwrap_or(0.0).clamp(0.0, 1.0);
    if let Some(left) = video_left.filter(|_| stage == "video" && made > 0. && p < 0.999) {
        run.credit = made * (left / (1. - p));
    }
    let credit = if stage == "graphic" { 0. } else { run.credit };
    let timed = steps.iter().filter(|step| step.kind != "save");
    let by_steps = timed
        .clone()
        .map(|step| match step.state {
            "done" => 1.,
            "current" => step.progress.unwrap_or_default(),
            _ => 0.,
        })
        .sum::<f64>()
        / timed.count().max(1) as f64;
    let mut progress = if queued {
        0.0
    } else {
        match left {
            Some(left) if elapsed + credit + left > 0.0 => {
                (elapsed + credit) / (elapsed + credit + left)
            }
            _ => by_steps,
        }
    };
    if !queued && !grounded {
        progress = progress.min(by_steps);
    }
    // Standing still: held where it is, no time said, and its step says for how long and what ends it.
    let heard = steps
        .iter()
        .find(|step| step.state == "current")
        .is_some_and(|step| match step.kind {
            "graphic" | "video" => true,
            "copy" => step.progress.is_some(),
            "upload" => review
                .line
                .as_deref()
                .is_some_and(|line| line.starts_with("uploading")),
            _ => false,
        });
    let real = json!([
        stage,
        review.line,
        review.upload.as_ref().map(|upload| upload.done),
        job.progress,
        job.phase,
        run.graphics.iter().map(|g| g.drawn).collect::<Vec<_>>()
    ])
    .to_string();
    if run.real != real {
        run.real = real;
        run.real_at = Some(now);
        run.held = None;
    }
    let still = now.saturating_sub(run.real_at.unwrap_or(now));
    if !queued && heard && still > STILL_MS {
        let held = *run.held.get_or_insert(run.last.unwrap_or(progress));
        progress = held;
        left = None;
        if let Some(current) = steps
            .iter_mut()
            .find(|step| step.state == "current" && step.note.is_none())
        {
            let minutes = still / 60_000;
            let by = (app
                .exports
                .tune
                .stall_ms
                .load(std::sync::atomic::Ordering::Relaxed) as f64
                / 60_000.0)
                .round() as u64;
            let restarts = current.kind == "video"
                && job.state == "running"
                && job.phase.as_deref().unwrap_or_default().is_empty()
                && job.progress > 0.0;
            current.note = Some(if restarts && minutes < by {
                format!("nothing new for {minutes} min: Edit starts it again by itself at {by} min")
            } else {
                format!("nothing new for {minutes} min")
            });
        }
    }
    if !queued {
        progress = progress.max(run.top);
    }
    run.top = progress;
    run.last = Some(progress);
    for step in &mut steps {
        if step.kind == "graphic" {
            continue;
        }
        if step.state == "done" {
            step.took_s = run.took.get(step.kind).copied();
        } else if step.state == "current" && !queued && step.kind == stage {
            step.elapsed_s = run
                .starts
                .get(stage)
                .map(|at| rounded_seconds(now.saturating_sub(*at)));
        }
    }
    let said = Steps {
        place: if feedback { "feedback" } else { "here" },
        steps,
        queued,
        elapsed_s: elapsed.round() as u64,
        left_s: left.map(|left| left.round() as u64),
        progress: progress.clamp(0.0, 0.99),
    };
    run.said = Some(said.clone());
    Some(said)
}

/// Project `id`'s run that just ended at `end`: its steps as last said, each done, kept for the dialog's Done.
fn done_steps(id: &str, end: u64, now: u64) -> Option<Steps> {
    let mut all = runs().lock();
    if let Some(run) = all.going.remove(id) {
        if let Some(said) = run.said {
            let took = run.starts.get(run.stage).and_then(|&start| {
                (end >= start && end.saturating_sub(run.prev.unwrap_or(0)) <= LOOK_MS)
                    .then(|| rounded_seconds(end - start))
            });
            let steps = said
                .steps
                .into_iter()
                .map(|step| Step {
                    state: "done",
                    progress: None,
                    left_s: Some(0.0),
                    note: None,
                    elapsed_s: None,
                    took_s: if step.kind == run.stage {
                        took
                    } else {
                        step.took_s
                    },
                    ..step
                })
                .collect();
            let steps = Steps {
                place: said.place,
                steps,
                queued: false,
                elapsed_s: end.saturating_sub(run.since) / 1000,
                left_s: Some(0),
                progress: 1.0,
            };
            all.finished.insert(id.to_owned(), (steps, end));
        }
    }
    let (steps, at) = all.finished.get(id)?.clone();
    if now.saturating_sub(at) > FINISHED_MS {
        all.finished.remove(id);
        return None;
    }
    Some(steps)
}

/// A waiting export job's line: when it goes again, and why it waits.
fn waiting_line(job: &crate::jobs::Job) -> String {
    let when = if job.until == Some(Until::Encoder) {
        " once the encoder is free".to_owned()
    } else {
        job.retry_at.map_or_else(String::new, |at| {
            let clock = crate::events::clock(at);
            format!(" at {}", clock.get(..5).unwrap_or(&clock))
        })
    };
    let why = job
        .why
        .clone()
        .or_else(|| job.error.clone())
        .filter(|why| !why.is_empty())
        .map(|why| format!(" ({})", why.strip_suffix('.').unwrap_or(&why)))
        .unwrap_or_default();
    format!("waiting to start again{when}{why}")
}

/// Project exports the job table holds that nothing here runs: one waiting to go again, one that failed.
fn table_rows(app: &App) -> HashMap<String, Activity> {
    let mut rows = HashMap::new();
    for job in app.jobs.list_kind("export") {
        if job.args.get("share") == Some(&Value::Bool(true))
            || crate::ranges::is_batch(&job)
            || !(matches!(job.state, State::Waiting | State::Failed)
                || (job.live() && crate::exports::graphics_wait(&job)))
        {
            continue;
        }
        let Some(live) = app.store.get(&job.project) else {
            continue;
        };
        let mut row = Activity {
            id: job.project.clone(),
            name: live.project.name.clone(),
            path: job
                .args
                .get("output")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            progress: 0.0,
            updated_ms: job.updated_ms,
            note: job
                .args
                .get("note")
                .and_then(Value::as_str)
                .map(str::to_owned),
            ..Activity::default()
        };
        if job.state == State::Failed {
            row.state = "failed";
            row.error = Some(
                job.error
                    .clone()
                    .unwrap_or_else(|| "the export failed".to_owned()),
            );
        } else {
            row.state = "queued";
            row.waiting = Some(
                if job.state == State::Running || job.state == State::Queued {
                    job.step
                        .clone()
                        .unwrap_or_else(|| "preparing the export".into())
                } else {
                    waiting_line(&job)
                },
            );
        }
        rows.insert(job.project.clone(), row);
    }
    rows
}

/// The job table's row for a project, when it says more than the registry's.
fn newer_in_table(
    table: &HashMap<String, Activity>,
    id: &str,
    registry: Option<&Activity>,
) -> Option<Activity> {
    let row = table.get(id)?;
    let Some(registry) = registry else {
        return Some(row.clone());
    };
    if registry.state == "queued" || registry.state == "running" {
        return None;
    }
    (row.state == "queued" && row.updated_ms >= registry.updated_ms).then(|| row.clone())
}

/// The Exports queue: each export the registry or the job table knows of a project in `visible`, each going one with
/// its steps, running and queued ones first, then the newest.
pub fn activity(app: &App, visible: &HashSet<String>, now: u64) -> Vec<Value> {
    let registry = app.exports.activity();
    let table = table_rows(app);
    let mut rows: HashMap<String, Activity> = HashMap::new();
    for job in registry {
        if !visible.contains(&job.id) {
            continue;
        }
        let row = newer_in_table(&table, &job.id, Some(&job)).unwrap_or(job);
        rows.insert(row.id.clone(), row);
    }
    for (id, row) in table {
        if visible.contains(&id) && !rows.contains_key(&id) {
            rows.insert(id, row);
        }
    }
    share::merge(app, visible, &mut rows, now);
    let mut out: Vec<(bool, u64, Value)> = rows
        .into_values()
        .map(|row| {
            let steps = match row.state {
                "done" => done_steps(&row.id, share::end(app, &row), now),
                "queued" | "running" => steps_of(app, &row.id, &row, now),
                _ => {
                    runs().lock().going.remove(&row.id);
                    None
                }
            };
            let going = row.state == "queued" || row.state == "running";
            let mut value = serde_json::to_value(&row).unwrap_or_else(|_| json!({}));
            if let (Some(steps), Some(map)) = (steps, value.as_object_mut()) {
                map.insert(
                    "steps".to_owned(),
                    serde_json::to_value(steps).unwrap_or(Value::Null),
                );
            }
            (going, row.updated_ms, value)
        })
        .collect();
    out.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    out.into_iter().map(|(_, _, value)| value).collect()
}

/// Project `id`'s export as its `export` events said it last (`GET /api/projects/{id}/export`), for a page whose
/// socket was down when one went. `None` when there's none to say.
pub fn export_now(app: &App, id: &str) -> Option<Value> {
    let registry = app.exports.now(id);
    let row = newer_in_table(&table_rows(app), id, registry.as_ref()).or(registry);
    let now = crate::files::now_ms();
    let mut rows = HashMap::new();
    if let Some(row) = row {
        rows.insert(id.to_owned(), row);
    }
    share::merge(app, &HashSet::from([id.to_owned()]), &mut rows, now);
    let row = rows.remove(id)?;
    let steps = if row.state == "done" {
        done_steps(id, share::end(app, &row), now)
    } else {
        steps_of(app, id, &row, now)
    };
    let mut shown = crate::exports::shown(&row);
    if let (Some(steps), Some(fields)) = (steps, shown.as_object_mut()) {
        fields.insert("steps".into(), json!(steps));
    }
    Some(shown)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloading_footage_has_a_note_but_does_not_measure_render_speed() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let live = app
            .store
            .create_as(
                "Downloading",
                edit_core::Style::Bodycam,
                edit_core::Settings::default(),
                false,
            )
            .unwrap();
        let id = &live.project.id;
        let mut job = Activity {
            state: "running",
            progress: 0.01,
            seconds: Some(600.),
            phase: Some("downloading original footage, 1 of 2".into()),
            ..Default::default()
        };
        let video = |job: &Activity, now| steps_of(&app, id, job, now).unwrap().steps.remove(0);
        let first = video(&job, 1_000);
        assert_eq!(first.note, job.phase);
        job.progress = 0.08;
        assert_eq!(video(&job, 7_000).left_s, None);
        job.phase = None;
        job.progress = 0.21;
        assert_eq!(video(&job, 8_000).left_s, None);
        job.progress = 0.28;
        assert!(video(&job, 14_000).left_s.is_some());
    }

    #[test]
    fn preparing_a_language_and_waiting_for_renders_show_different_steps() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let live = app
            .store
            .create_as(
                "Film",
                edit_core::Style::Bodycam,
                edit_core::Settings::default(),
                false,
            )
            .unwrap();
        let id = &live.project.id;
        let args = json!({"graphics":true,"output":"edit.mp4","options":{}});
        let key = app.jobs.begin(
            "export",
            id,
            args.as_object().unwrap().clone(),
            "",
            Some("making the Spanish version"),
        );
        let translating = export_now(&app, id).unwrap();
        assert_eq!(translating["waiting"], "making the Spanish version");
        assert_eq!(
            translating["steps"]["steps"][0]["note"],
            "making the Spanish version"
        );
        assert_eq!(translating["steps"]["queued"], true);

        app.jobs.step(
            &key,
            "waiting for its graphics to render: card, map",
            Default::default(),
        );
        let rendering = export_now(&app, id).unwrap();
        assert_eq!(
            rendering["steps"]["steps"][0]["note"],
            "waiting for its graphics"
        );
        assert_eq!(rendering["steps"]["queued"], false);
    }

    #[test]
    fn graphics_time_left_uses_drawn_frames_and_counts_finished_steps() {
        let mut run = Run::default();
        let mut first = Graphic {
            active: true,
            ..Graphic::default()
        };
        first.observe(1000, 10, 100);
        first.observe(3000, 30, 100);
        run.graphics.push(first);
        run.graphics.push(Graphic {
            frames: 50,
            ..Graphic::default()
        });
        let steps = graphic_steps(&run, 3000, None, None);
        assert_eq!(steps[0].state, "current");
        assert_eq!(steps[0].progress, Some(0.3));
        assert_eq!(steps[0].left_s, Some(7.0));
        assert_eq!(steps[1].state, "waiting");
        assert_eq!(steps[1].left_s, Some(5.0));
        run.graphics[0].done = true;
        let steps = graphic_steps(&run, 4000, None, None);
        assert_eq!(steps[0].left_s, Some(0.0));
        assert_eq!(steps[1].state, "current");
        run.graphics[1].what = Some("map");
        let steps = graphic_steps(&run, 4000, Some(30.), Some(5.));
        assert_eq!(steps[1].left_s, Some(10.));
    }

    #[test]
    fn times_are_said_as_a_clock() {
        assert_eq!(clock_of(0.0), "0:00");
        assert_eq!(clock_of(2472.4), "41:12");
        assert_eq!(clock_of(6509.0), "1:48:29");
    }

    #[test]
    fn a_time_shown_counts_down_and_rises_only_by_a_good_deal() {
        let mut run = Run::default();
        assert_eq!(smooth(&mut run, "video", Some(100.0), 0), Some(100.0));
        let next = smooth(&mut run, "video", Some(105.0), 1000).unwrap();
        assert!((next - 99.0).abs() < 1e-9, "{next}");
        let jumped = smooth(&mut run, "video", Some(400.0), 2000).unwrap();
        assert!(jumped > 98.0, "{jumped}");
        assert_eq!(smooth(&mut run, "video", None, 3000), None);
    }
}
