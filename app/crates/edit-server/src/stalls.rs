//! Work that goes on without getting anywhere, told once (#248). A graphic began again from its first frame for an hour
//! while the share behind it said "waiting for its graphics": nothing had failed, so nobody was told.
//!
//! Each graphic being drawn is looked at every minute by the most frames it has had. The minutes with no more of them
//! are counted only while it holds its turn, so one waiting in line never counts, and one that starts over keeps
//! counting until it's further than it ever was. A share is looked at by everything that shows it moving: its own line,
//! its project's frames, its export. At `RENDER` or `SHARE` it's said in the log and on the feed (`stalled`), which
//! tells the person's bots (bots.rs), and again every `AGAIN` while it lasts. It stops nothing: slow isn't stuck, and
//! the renderer, the exports and the uploads each have their own ends. A paused project's work is never a stall.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use crate::events::Severity;
use crate::App;

const LOOK: Duration = Duration::from_secs(60);
/// Looks in a row with no new frame, a minute apart.
const RENDER: u32 = 12;
const SHARE: u32 = 15;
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
        self.0.retain(|key, _| live.contains(key));
    }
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
    crate::diag::warn("stalls", &format!("{project}: {text}"));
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
            let looked = tokio::task::spawn_blocking(move || {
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
