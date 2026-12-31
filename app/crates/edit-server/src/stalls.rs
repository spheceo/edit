//! Work that goes on without getting anywhere, told once (#248). A graphic began again from its first frame for an hour
//! while the share behind it said "waiting for its graphics": nothing had failed, so nobody was told.
//!
//! Each graphic being drawn is looked at every minute by the most frames it has had. The minutes with no more of them
//! are counted only while it holds its turn, so one waiting in line never counts, and one that starts over keeps
//! counting until it's further than it ever was. A share is looked at by everything that shows it moving: its own line,
//! its project's frames, its export. At `RENDER` or `SHARE` it's said in the log and on the feed (`stalled`), which
//! tells the person's bots (bots.rs), and again every `AGAIN` while it lasts. It stops nothing: slow isn't stuck, and
//! the renderer, the exports and the uploads each have their own ends. A paused project's work is never a stall.
//!
//! Work that failed and is tried again by itself is nothing to tell at first: most of it gets through. A disk that
//! stays full or a sign-in nobody renews is tried again for as long as it takes, though, and was never told. A job
//! that has waited `RETRIES` minutes in all between its tries is said the same way. One that waits its turn, or a
//! share that waits for graphics (looked at above), isn't one of those.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use crate::events::{job_words, Severity};
use crate::jobs::{Job, State};
use crate::App;

const LOOK: Duration = Duration::from_secs(60);
/// Looks in a row with no new frame, a minute apart.
const RENDER: u32 = 12;
const SHARE: u32 = 15;
/// Into the third wait (`failure::PASSING_WAITS`).
const RETRIES: u32 = 20;
/// A try that has gone on this long is getting somewhere.
const UNDER_WAY: u32 = 10;
const AGAIN: u32 = 60;

/// One piece of work as last looked at.
#[derive(Default)]
struct Seen {
    most: u64,
    line: String,
    still: u32,
}

impl Seen {
    /// One more look: whether to tell of it now.
    fn look(&mut self, done: u64, line: &str, working: bool, most: u32) -> bool {
        if done > self.most || line != self.line {
            self.most = self.most.max(done);
            line.clone_into(&mut self.line);
            self.still = 0;
            return false;
        }
        if !working {
            return false;
        }
        self.still += 1;
        self.still == most || (self.still > most && (self.still - most).is_multiple_of(AGAIN))
    }
}

#[derive(Default)]
struct Watch(HashMap<String, Seen>);

impl Watch {
    fn look(&mut self, app: &App) {
        let mut live = Vec::new();
        let mut stuck = Vec::new();
        let renders = app.effects.renders.all();
        for render in &renders {
            let key = format!("render:{}:{}:{}", render.project, render.name, render.key);
            let pace = render.pace();
            let working = render.at_work() && !app.agent.paused(&render.project);
            let seen = self.0.entry(key.clone()).or_default();
            live.push(key);
            if seen.look(pace.drawn, "", working, RENDER) {
                let (times, why) = render.started_over();
                let over = match times {
                    0 => String::new(),
                    1 => format!(" It started over once ({why})."),
                    _ => format!(" It started over {times} times (last: {why})."),
                };
                let held = match render.held() {
                    "" => String::new(),
                    held => format!(" It's {held}."),
                };
                let frames = if pace.frames > 0 {
                    format!("{} of {} frames", seen.most, pace.frames)
                } else {
                    "still opening its page".to_owned()
                };
                let share = if app.reviews.sharing_now(&render.project) {
                    " Its review link waits for it."
                } else {
                    ""
                };
                let minutes = seen.still;
                tell(
                    app,
                    &render.project,
                    "render",
                    &format!("the {} graphic hasn't got any further for {minutes} minutes: {frames}.{over}{held}{share}", render.name),
                    minutes,
                    Some((&render.name, times)),
                );
                stuck.push(render.project.clone());
            } else if seen.still >= RENDER {
                stuck.push(render.project.clone());
            }
        }
        for project in app.reviews.going() {
            let key = format!("share:{project}");
            let frames: u64 = renders
                .iter()
                .filter(|render| render.project == project)
                .map(|render| render.pace().drawn)
                .sum();
            let export = app
                .exports
                .now(&project)
                .map(|export| format!("{}{:.3}", export.state, export.progress));
            let said = app.reviews.sharing_line(&project).unwrap_or_default();
            let line = format!("{said}|{frames}|{}", export.unwrap_or_default());
            let working = !app.agent.paused(&project) && !stuck.contains(&project);
            let seen = self.0.entry(key.clone()).or_default();
            live.push(key);
            if seen.look(0, &line, working, SHARE) {
                let minutes = seen.still;
                tell(
                    app,
                    &project,
                    "share",
                    &format!(
                        "its review link hasn't got any further for {minutes} minutes: {said}"
                    ),
                    minutes,
                    None,
                );
            }
        }
        for job in app.jobs.matching(Job::live) {
            let Some((text, minutes)) = self.retried(&job, app.agent.paused(&job.project)) else {
                continue;
            };
            tell(app, &job.project, &job.kind, &text, minutes, None);
        }
        let jobs = app.jobs.snapshot();
        live.extend(jobs.iter().filter(|job| job.live()).flat_map(retry_keys));
        self.0.retain(|key, _| live.contains(key));
    }

    /// One more look at `job`: what to tell of it now, and how many minutes it has waited between its tries. Those are
    /// counted over all of them (a try fails in seconds, and clears its row's reason and count as it starts), and from
    /// nothing again once one has gone on for `UNDER_WAY`.
    fn retried(&mut self, job: &Job, paused: bool) -> Option<(String, u32)> {
        let [key, on] = retry_keys(job);
        let running = job.state == State::Running;
        let on = self.0.entry(on).or_default();
        if on.look(0, job.state.name(), running, UNDER_WAY) {
            self.0.remove(&key);
        }
        let (_, what) = job_words(&job.kind)?;
        let (at, why) = (job.retry_at?, job.why.as_deref()?);
        let expected = crate::jobs::UNSEEN.contains(&job.kind.as_str())
            || crate::failure::our_queue(why)
            || crate::effects::ready::still_rendering(why);
        if running || job.project.is_empty() || expected {
            return None;
        }
        let seen = self.0.entry(key).or_default();
        if !seen.look(0, "", !paused, RETRIES) {
            return None;
        }
        let (minutes, why) = (seen.still, why.trim_end_matches('.'));
        let at = crate::events::clock(at);
        Some((
            format!("{what} still hasn't got through after {minutes} minutes of trying again: {why}. Edit tries again by itself at {at}."),
            minutes,
        ))
    }
}

/// What a job's waits and its runs are counted under.
fn retry_keys(job: &Job) -> [String; 2] {
    ["retry", "on"].map(|of| format!("{of}:{}", job.key))
}

/// Says that `project`'s work stands still, in the log and on the feed.
pub fn tell(
    app: &App,
    project: &str,
    stage: &str,
    text: &str,
    minutes: u32,
    graphic: Option<(&str, u32)>,
) {
    crate::diag::warn!("stalls", "{project}: {text}");
    let mut data = json!({ "stage": stage, "minutes": minutes });
    if let (Some(fields), Some((name, times))) = (data.as_object_mut(), graphic) {
        fields.insert("effect".into(), json!(name));
        fields.insert("restarts".into(), json!(times));
    }
    app.feed
        .publish_about("stalled", text, Some(project), Severity::Warn, Some(data));
}

/// Looks every minute until the app is let go of.
pub fn start(app: &Arc<App>) {
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        let mut watch = Watch::default();
        loop {
            tokio::time::sleep(LOOK).await;
            let Some(app) = weak.upgrade() else { return };
            let looked = crate::spawn_blocking(move || {
                watch.look(&app);
                watch
            })
            .await;
            watch = looked.unwrap_or_default();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_minutes_at_work_without_a_new_frame_count() {
        let mut seen = Seen::default();
        assert!(!seen.look(4_079, "", true, RENDER));
        // Starting over and drawing the same frames again is no further, and a wait in line isn't counted.
        for minute in 1..RENDER {
            assert!(!seen.look(u64::from(minute) * 300, "", true, RENDER));
            assert!(!seen.look(0, "", false, RENDER));
        }
        assert!(seen.look(4_000, "", true, RENDER));
        assert!(!seen.look(4_000, "", true, RENDER), "told once");
        for _ in 0..AGAIN - 2 {
            assert!(!seen.look(4_000, "", true, RENDER));
        }
        assert!(seen.look(4_000, "", true, RENDER), "and again an hour on");
        assert!(!seen.look(4_080, "", true, RENDER));
        assert_eq!(seen.still, 0);
    }

    /// A clean waited hours for room on a full disk, trying again by itself, and nobody was told.
    #[test]
    fn work_that_keeps_failing_is_told_and_a_wait_in_line_isnt() {
        let job = |kind: &str, state: &str, why: Option<&str>| -> Job {
            let at = why.map(|_| 5);
            serde_json::from_value(
                json!({"key": format!("{kind}:p1"), "kind": kind, "project": "p1",
                "state": state, "retry_at": at, "why": why}),
            )
            .unwrap()
        };
        let full = job("clean", "waiting", Some("not enough disk space."));
        let trying = job("clean", "running", None);
        let mut watch = Watch::default();
        let mut told = Vec::new();
        // Four minutes' wait, then a try that fails within the minute.
        for minute in 1..=30 {
            let now = if minute % 5 == 0 { &trying } else { &full };
            if let Some((text, _)) = watch.retried(now, false) {
                told.push((minute, text));
            }
        }
        let [(24, text)] = told.as_slice() else {
            panic!("{told:?}");
        };
        assert!(text.starts_with("cleaning its footage still hasn't got through after 20 minutes of trying again: not enough disk space. Edit"), "{text}");
        // One that gets going is begun again from nothing.
        for _ in 0..=UNDER_WAY {
            assert!(watch.retried(&trying, false).is_none());
        }
        assert!(!watch.0.contains_key("retry:clean:p1"));
        for quiet in [
            job("share", "waiting", Some("2 graphics are still rendering")),
            job("archive", "waiting", Some("not enough disk space")),
            job("turn", "waiting", None),
        ] {
            for _ in 0..90 {
                assert!(watch.retried(&quiet, false).is_none(), "{}", quiet.kind);
            }
        }
        for _ in 0..90 {
            assert!(watch.retried(&full, true).is_none(), "paused");
        }
    }

    #[test]
    fn a_share_moves_when_anything_of_it_does() {
        let mut seen = Seen::default();
        for minute in 0..SHARE * 3 {
            assert!(!seen.look(0, &format!("uploading {minute}%"), true, SHARE));
        }
        let told: Vec<bool> = (0..SHARE)
            .map(|_| seen.look(0, "uploading 90%", true, SHARE))
            .collect();
        assert!(told.iter().all(|one| !one));
        assert!(seen.look(0, "uploading 90%", true, SHARE));
    }
}
