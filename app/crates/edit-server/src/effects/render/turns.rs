//! One GPU turn and, on larger machines, extra turns restricted to software
//! drawing. A project keeps its place in line across chunks. Another project's
//! export can interrupt it at the next chunk boundary, never halfway through
//! committing a chunk.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::Notify;

const SLICE: Duration = Duration::from_secs(5 * 60);

/// Let foreground playback finish before drawing a chunk or changing the
/// timeline. When an export starts waiting, ignore buffering and give play
/// only five more seconds at this boundary. Nobody waiting, play gets
/// `PLAY_MOST` and footage still loading `LOAD_MOST`: a render stood at the
/// same frame for 20 minutes behind an open edit, looking hung (#219).
#[derive(Default)]
pub(super) struct PlayFirst {
    since: Option<Instant>,
    urgent: Option<Instant>,
}

const PLAY_MOST: Duration = Duration::from_secs(3 * 60);
const LOAD_MOST: Duration = Duration::from_secs(30);

impl PlayFirst {
    pub(super) fn waiting(&mut self, app: &crate::App, render: &super::Running) -> bool {
        let playing = app.blocks.playing();
        let busy = app.blocks.viewer_busy() || app.blocks.link_held();
        if !playing && !busy {
            return false;
        }
        let urgent = app
            .effects
            .renders
            .turns
            .line
            .lock()
            .waited
            .get(&render.project)
            .is_some_and(|names| names.contains_key(&render.name));
        let waits = self.defer(playing, busy, urgent, Instant::now());
        render.hold(match (waits, playing) {
            (false, _) => "",
            (true, true) => "letting an edit play here first",
            (true, false) => "letting footage load here first",
        });
        waits
    }

    fn defer(&mut self, playing: bool, busy: bool, urgent: bool, now: Instant) -> bool {
        let waited = |from: Instant| now.saturating_duration_since(from);
        if urgent {
            return playing && waited(*self.urgent.get_or_insert(now)) < Duration::from_secs(5);
        }
        self.urgent = None;
        let most = if playing { PLAY_MOST } else { LOAD_MOST };
        (playing || busy) && waited(*self.since.get_or_insert(now)) < most
    }
}

/// `ram` as the system counts it: Linux keeps a little back, so a 32 GB machine says 31.2.
fn software_slots(cores: usize, ram: u64) -> usize {
    if cores >= 24 && ram >= 30 << 30 {
        2
    } else if cores >= 12 && ram >= 15 << 30 {
        1
    } else {
        0
    }
}

#[derive(Clone, Copy)]
struct Held {
    at: Instant,
    base: u8,
    software: bool,
}

struct Request {
    project: String,
    effect: String,
    software: bool,
    since: Instant,
    held: Option<Held>,
}

#[derive(Default)]
struct Line {
    requests: HashMap<u64, Request>,
    waited: HashMap<String, HashMap<String, usize>>,
    served: HashMap<String, (u64, Instant)>,
    count: u64,
    next: u64,
    extra: usize,
}

impl Line {
    fn add(&mut self, project: &str, effect: &str, software: bool, now: Instant) -> u64 {
        self.next += 1;
        self.requests.insert(
            self.next,
            Request {
                project: project.to_owned(),
                effect: effect.to_owned(),
                software,
                since: now,
                held: None,
            },
        );
        self.next
    }

    fn urgent(&self, request: &Request) -> bool {
        self.waited
            .get(&request.project)
            .is_some_and(|items| items.contains_key(&request.effect))
    }

    fn standing(&self, request: &Request, now: Instant, active: &[String]) -> u8 {
        let since = self
            .served
            .get(&request.project)
            .map_or(request.since, |(_, at)| request.since.max(*at));
        let waited = now.saturating_duration_since(since);
        if waited >= SLICE * 6 {
            0
        } else if active.contains(&request.project) {
            1
        } else if waited >= SLICE {
            2
        } else {
            3
        }
    }

    fn priority(&self, request: &Request, now: Instant, active: &[String]) -> u8 {
        if self.urgent(request) {
            0
        } else {
            self.standing(request, now, active)
        }
    }

    #[cfg(test)]
    fn admit(&mut self, id: u64, now: Instant, active: &[String]) -> bool {
        self.admit_if(id, now, active, |_, _| true)
    }
    fn admit_if(
        &mut self,
        id: u64,
        now: Instant,
        active: &[String],
        eligible: impl Fn(&str, bool) -> bool,
    ) -> bool {
        let held = self.requests.values().filter_map(|r| r.held);
        let software = held.clone().any(|h| !h.software);
        if software && held.filter(|h| h.software).count() >= self.extra {
            return false;
        }
        let best = self
            .requests
            .iter()
            .filter(|(_, r)| {
                r.held.is_none()
                    && (!software || r.software)
                    && eligible(&r.project, self.urgent(r))
            })
            .min_by_key(|(key, r)| {
                (
                    self.priority(r, now, active),
                    self.served.get(&r.project).map_or(0, |s| s.0),
                    **key,
                )
            });
        let Some((&winner, request)) = best else {
            return false;
        };
        if winner != id {
            return false;
        }
        let base = self
            .standing(request, now, active)
            .min(if self.urgent(request) { 2 } else { 3 });
        self.count += 1;
        self.served
            .insert(request.project.clone(), (self.count, now));
        if let Some(request) = self.requests.get_mut(&id) {
            request.held = Some(Held {
                at: now,
                base,
                software,
            });
        }
        true
    }

    #[cfg(test)]
    fn yield_now(&self, id: u64, now: Instant, active: &[String]) -> bool {
        self.yield_if(id, now, active, |_, _| true)
    }

    fn yield_if(
        &self,
        id: u64,
        now: Instant,
        active: &[String],
        eligible: impl Fn(&str, bool) -> bool,
    ) -> bool {
        let Some(r) = self.requests.get(&id) else {
            return false;
        };
        let Some(held) = r.held else { return false };
        let mine = if self.urgent(r) {
            0
        } else if active.contains(&r.project) {
            held.base.min(1)
        } else {
            held.base
        };
        self.requests
            .values()
            .filter(|other| other.held.is_none() && eligible(&other.project, self.urgent(other)))
            .any(|other| {
                if other.project == r.project {
                    return !self.urgent(r) && self.urgent(other);
                }
                if held.software && !other.software {
                    return false;
                }
                let theirs = self.priority(other, now, active);
                theirs < mine || (theirs == mine && now.saturating_duration_since(held.at) >= SLICE)
            })
    }

    fn release(&mut self, id: u64, now: Instant) {
        if let Some(r) = self.requests.get_mut(&id) {
            if r.held.take().is_some() {
                r.since = now;
                if let Some((_, last)) = self.served.get_mut(&r.project) {
                    *last = now;
                }
            }
        }
    }
}

pub(crate) struct Turns {
    line: Mutex<Line>,
    updated: Notify,
}

impl Default for Turns {
    fn default() -> Self {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let extra = software_slots(cores, crate::browser::slots::total_memory());
        Self {
            line: Mutex::new(Line {
                extra,
                ..Line::default()
            }),
            updated: Notify::new(),
        }
    }
}

impl Turns {
    pub(super) fn wake(&self) {
        self.updated.notify_waiters();
    }

    pub(super) fn register(
        self: &Arc<Self>,
        project: &str,
        effect: &str,
        software: bool,
    ) -> Ticket {
        let id = self
            .line
            .lock()
            .add(project, effect, software, Instant::now());
        self.wake();
        Ticket {
            turns: Arc::clone(self),
            id,
            heavy: Mutex::default(),
        }
    }

    pub(crate) fn waiting(self: &Arc<Self>, project: &str, names: HashSet<String>) -> Interest {
        let mut line = self.line.lock();
        let items = line.waited.entry(project.to_owned()).or_default();
        for name in &names {
            *items.entry(name.clone()).or_default() += 1;
        }
        drop(line);
        self.wake();
        Interest {
            turns: Arc::clone(self),
            project: project.to_owned(),
            names,
        }
    }
}

/// One waiter's boost only lasts until it finishes, times out or is dropped.
pub(crate) struct Interest {
    turns: Arc<Turns>,
    project: String,
    names: HashSet<String>,
}
impl Drop for Interest {
    fn drop(&mut self) {
        let mut line = self.turns.line.lock();
        if let Some(items) = line.waited.get_mut(&self.project) {
            for name in &self.names {
                if let Some(count) = items.get_mut(name) {
                    *count -= 1;
                    if *count == 0 {
                        items.remove(name);
                    }
                }
            }
            if items.is_empty() {
                line.waited.remove(&self.project);
            }
        }
        drop(line);
        self.turns.wake();
    }
}

pub(super) struct Ticket {
    turns: Arc<Turns>,
    id: u64,
    heavy: Mutex<Option<crate::scheduler::Lease>>,
}

impl Ticket {
    pub(super) async fn take(&self, app: &crate::App, render: &super::Running) -> bool {
        while !render.cancelled() {
            let changed = self.turns.updated.notified();
            let machine = app.scheduler.changed.notified();
            if self.try_take(app, &render.project, &render.name) {
                return true;
            }
            tokio::select! {
                _=changed=>{},
                _=machine=>{},
                _=tokio::time::sleep(Duration::from_secs(1))=>{},
            }
        }
        false
    }

    fn try_take(&self, app: &crate::App, project: &str, name: &str) -> bool {
        let (agents, paused) = app.agent.heavy_projects();
        // Viewing a project boosts its place in the queue. Only running agents use a worker
        // slot, or a single-slot Mac can never render while the editor sends heartbeats.
        let mut priority = app.platform.cleaner.recent(crate::files::now_ms());
        priority.extend(agents.iter().cloned());
        let view = app.scheduler.snapshot(app);
        let mut line = self.turns.line.lock();
        if !line.admit_if(self.id, Instant::now(), &priority, |project, urgent| {
            !paused.contains(project) && !view.holds_render(urgent, false)
        }) {
            return false;
        }
        let urgent = line.requests.get(&self.id).is_some_and(|r| line.urgent(r));
        // Check the shared budget atomically too. A clean may have taken the last free place.
        if let Some(lease) = app.scheduler.render(&agents, project, name, urgent) {
            *self.heavy.lock() = Some(lease);
            self.turns.wake();
            return true;
        }
        line.release(self.id, Instant::now());
        false
    }

    /// Extra browser slots cannot also claim the primary hardware encoder.
    pub(super) fn software_only(&self) -> bool {
        self.turns
            .line
            .lock()
            .requests
            .get(&self.id)
            .and_then(|request| request.held)
            .is_some_and(|held| held.software)
    }

    pub(super) fn should_yield(&self, app: &crate::App) -> bool {
        let (mut active, paused) = app.agent.heavy_projects();
        active.extend(app.platform.cleaner.recent(crate::files::now_ms()));
        active.sort();
        active.dedup();
        let view = app.scheduler.snapshot(app);
        let line = self.turns.line.lock();
        line.requests
            .get(&self.id)
            .is_some_and(|r| paused.contains(&r.project) || view.holds_render(line.urgent(r), true))
            || line.yield_if(self.id, Instant::now(), &active, |project, urgent| {
                !paused.contains(project) && !view.holds_render(urgent, true)
            })
    }

    pub(super) fn release(&self) {
        self.turns.line.lock().release(self.id, Instant::now());
        self.heavy.lock().take();
        self.turns.wake();
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut line = self.turns.line.lock();
        line.release(self.id, Instant::now());
        line.requests.remove(&self.id);
        drop(line);
        self.turns.wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_blocks_background_work_but_only_briefly_delays_an_export() {
        let now = Instant::now();
        let mut hold = PlayFirst::default();
        assert!(hold.defer(false, true, false, now));
        assert!(!hold.defer(false, true, true, now));
        assert!(hold.defer(true, false, false, now));
        let waited = now + SLICE;
        assert!(hold.defer(true, false, true, waited));
        assert!(hold.defer(true, false, true, waited + Duration::from_secs(4)));
        assert!(!hold.defer(true, true, true, waited + Duration::from_secs(5)));
        // Nobody waits on it, and still it goes on in the end.
        let mut hold = PlayFirst::default();
        assert!(hold.defer(false, true, false, now));
        assert!(!hold.defer(false, true, false, now + LOAD_MOST));
        assert!(hold.defer(true, true, false, now + LOAD_MOST));
        assert!(!hold.defer(true, true, false, now + PLAY_MOST));
    }

    #[tokio::test]
    async fn recent_projects_get_priority_without_taking_worker_slots() {
        let home = tempfile::tempdir().unwrap();
        let app = crate::App::open(&crate::Config::new(home.path())).unwrap();
        // At least as many recent projects as worker slots, on any machine.
        for project in ["open", "b", "c", "d", "e", "f"] {
            app.platform
                .cleaner
                .worked_on(project, crate::files::now_ms());
        }
        let turns = Arc::new(Turns::default());
        let first = turns.register("idle", "map", false);
        let viewed = turns.register("open", "title", false);
        let exports: Vec<_> = (0..6)
            .map(|_| app.scheduler.export("other", "Film"))
            .collect();
        assert!(!viewed.try_take(&app, "open", "title"));
        drop(exports);
        assert!(!first.try_take(&app, "idle", "map"));
        assert!(viewed.try_take(&app, "open", "title"));
        drop(viewed);
        assert!(first.try_take(&app, "idle", "map"));
    }

    #[test]
    fn projects_rotate_at_a_chunk_boundary_and_resume_the_first_request() {
        let mut line = Line::default();
        let now = Instant::now();
        let a = line.add("a", "wide", false, now);
        let b = line.add("b", "intro", false, now);
        let c = line.add("a", "next", false, now);
        assert!(!line.admit(b, now, &[]));
        assert!(line.admit(a, now, &[]));
        assert!(!line.yield_now(a, now, &[]));
        assert!(line.yield_now(a, now + SLICE, &[]));
        assert!(!line.yield_if(a, now + SLICE, &[], |project, _| project != "b"));
        line.release(a, now + SLICE);
        assert!(line.admit(b, now + SLICE, &[]));
        line.release(b, now + SLICE);
        assert!(!line.admit(c, now + SLICE, &[]));
        assert!(line.admit(a, now + SLICE, &[]));
    }

    #[test]
    fn export_priority_is_scoped_and_does_not_starve_another_project() {
        let turns = Arc::new(Turns::default());
        let now = Instant::now();
        let mut line = turns.line.lock();
        let a = line.add("a", "wide", false, now);
        assert!(line.admit(a, now, &[]));
        let b = line.add("a", "intro", false, now);
        let c = line.add("b", "old", false, now);
        drop(line);
        let first = turns.waiting("a", HashSet::from(["intro".to_owned()]));
        let second = turns.waiting("a", HashSet::from(["intro".to_owned()]));
        drop(first);
        let mut line = turns.line.lock();
        assert!(line.yield_now(a, now, &[]));
        line.release(a, now);
        assert!(line.admit(b, now, &[]));
        assert!(!line.yield_now(b, now + SLICE * 2, &[]));
        assert!(line.yield_now(b, now + SLICE * 6, &[]));
        line.release(b, now + SLICE * 6);
        assert!(line.admit(c, now + SLICE * 6, &[]));
        drop(line);
        drop(second);
        assert!(turns.line.lock().waited.is_empty());
    }

    #[test]
    fn a_software_slot_never_admits_another_gpu_render() {
        assert_eq!(software_slots(8, 64 << 30), 0);
        assert_eq!(software_slots(12, 16 << 30), 1);
        assert_eq!(software_slots(24, 32 << 30), 2);
        assert_eq!(software_slots(32, 31 << 30), 2);
        let mut line = Line {
            extra: 1,
            ..Line::default()
        };
        let now = Instant::now();
        let a = line.add("a", "map", false, now);
        let b = line.add("b", "map", false, now);
        let c = line.add("c", "canvas", true, now);
        assert!(line.admit(a, now, &[]));
        assert!(!line.admit(b, now, &[]));
        assert!(line.admit(c, now, &[]));
        assert!(line.yield_now(a, now, &["b".to_owned()]));
        assert!(!line.yield_now(c, now, &["b".to_owned()]));
    }
}
