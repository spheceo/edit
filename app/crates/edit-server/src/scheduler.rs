//! CPU and memory shared by cleans, effects and exports.
//! Only active workers count. An agent's turn doesn't: it's a process
//! waiting on the model, in memory whether or not it holds a place, and
//! how many run is capped on its own (agent/slots.rs). Counted, one turn
//! was all an 8-core Mac could do: no effect was drawn and no footage
//! cleaned until the turn ended, which the agent itself waited for (#240).
//! Exports and explicitly requested effects can always proceed.
//! Background renders recheck at chunk boundaries, cleans run one at a time.
use crate::{files::now_ms, App};
use edit_formats::JoinText as _;
use parking_lot::{Condvar, Mutex};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Notify;

const MEMORY_WAIT: Duration = Duration::from_secs(35);

/// How many heavy jobs this machine runs at once. Linux reports a 32 GB machine as 31.2, so a size is read a little
/// generously.
pub fn heavy_budget(cores: usize, bytes: u64) -> usize {
    let by_cpu = match cores {
        0..=8 => 1,
        9..=16 => 2,
        17..=24 => 3,
        25..=48 => 5,
        _ => 6,
    };
    by_cpu.min(((bytes >> 30) + 1).div_euclid(6).clamp(1, 6) as usize)
}

#[derive(Clone, Serialize)]
struct Work {
    id: String,
    kind: &'static str,
    project: String,
    label: String,
    since_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    progress: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    eta_s: Option<u64>,
}

impl Work {
    fn new(kind: &'static str, project: &str, label: String) -> Self {
        Self {
            id: format!("{kind}:{project}"),
            kind,
            project: project.to_owned(),
            label,
            since_ms: now_ms(),
            progress: None,
            eta_s: None,
        }
    }
}

#[derive(Default)]
struct Line {
    next: u64,
    active: BTreeMap<u64, Work>,
    pending: BTreeMap<u64, String>,
    memory: BTreeMap<String, Instant>,
}

impl Line {
    fn snapshot(&mut self, agents: &[String], budget: usize) -> Snapshot {
        self.memory.retain(|_, at| at.elapsed() < MEMORY_WAIT);
        let mut entries = self.active.values().cloned().collect::<Vec<_>>();
        entries.extend(
            agents
                .iter()
                .map(|id| Work::new("agent", id, format!("agent turn on {id}"))),
        );
        Snapshot {
            budget,
            entries,
            memory: self.memory.keys().cloned().collect(),
        }
    }
    fn next_clean(&self, view: &Snapshot, paused: &BTreeSet<String>) -> Option<u64> {
        if view.jobs().count() >= view.budget || self.active.values().any(|w| w.kind == "clean") {
            return None;
        }
        self.pending
            .iter()
            .filter(|(_, project)| !paused.contains(*project))
            .min_by_key(|(ticket, project)| {
                (
                    !view.entries.iter().any(|job| &job.project == *project),
                    **ticket,
                )
            })
            .map(|(id, _)| *id)
    }
}

pub(crate) struct Snapshot {
    budget: usize,
    entries: Vec<Work>,
    pub(crate) memory: Vec<String>,
}

impl Snapshot {
    /// What holds a place: every entry but the agents' turns.
    fn jobs(&self) -> impl Iterator<Item = &Work> {
        self.entries.iter().filter(|work| work.kind != "agent")
    }
    pub fn holds_render(&self, urgent: bool, running: bool) -> bool {
        !urgent
            && (!self.memory.is_empty()
                || self.jobs().count() >= self.budget + usize::from(running))
    }
    fn words(&self) -> String {
        let mut names = self
            .jobs()
            .take(3)
            .map(|w| w.label.as_str())
            .join_text(", ");
        let more = self.jobs().count().saturating_sub(3);
        if more > 0 {
            names.push_str(&format!(", and {more} more"));
        }
        if let Some(eta) = self.jobs().filter_map(|w| w.eta_s).max().filter(|n| *n > 0) {
            names.push_str(&format!(
                ", the longest has about {} left",
                crate::waits::about(eta.saturating_mul(1000))
            ));
        }
        names
    }

    pub fn for_status(mut self, app: &App, load: f64, cores: usize) -> Value {
        let mut counts = HashMap::from([
            ("clean", 0usize),
            ("render", 0),
            ("agent", 0),
            ("export", 0),
        ]);
        let name = |project: &str| {
            app.store
                .get(project)
                .map_or_else(|| project.to_owned(), |live| live.project.name.clone())
        };
        for item in &mut self.entries {
            *counts.entry(item.kind).or_default() += 1;
            if item.kind == "agent" {
                item.label = format!("agent turn on {}", name(&item.project));
            }
        }
        let waits: Vec<_> = self.memory.iter().map(|id| name(id)).collect();
        let used = self.jobs().count();
        json!({"entries":self.entries,"memoryWaits":waits,"budget":self.budget,"used":used,"full":used>=self.budget,"counts":counts,"load":load,"cores":cores})
    }
}

pub struct Scheduler {
    budget: usize,
    line: Mutex<Line>,
    pub(crate) agent_claim: Mutex<()>,
    free: Condvar,
    pub(crate) changed: Notify,
}

impl Default for Scheduler {
    fn default() -> Self {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        Self {
            budget: heavy_budget(cores, crate::memory::total_memory()),
            line: Mutex::default(),
            agent_claim: Mutex::default(),
            free: Condvar::new(),
            changed: Notify::new(),
        }
    }
}

pub struct Lease {
    scheduler: Arc<Scheduler>,
    ticket: u64,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.scheduler.line.lock().active.remove(&self.ticket);
        self.scheduler.wake();
    }
}

impl Lease {
    pub fn progress(&self, progress: f64) {
        if let Some(work) = self.scheduler.line.lock().active.get_mut(&self.ticket) {
            let at = progress.clamp(0., 1.);
            work.progress = Some(at);
            let seconds = now_ms().saturating_sub(work.since_ms) as f64 / 1000.;
            work.eta_s = (seconds >= 1. && at > 0. && at < 1.)
                .then(|| (seconds * (1. - at) / at).round() as u64);
        }
    }
}

impl Scheduler {
    pub(crate) fn wake(&self) {
        self.free.notify_all();
        self.changed.notify_waiters();
    }
    pub(crate) fn snapshot(&self, app: &App) -> Snapshot {
        let (active, _) = app.agent.heavy_projects();
        self.line.lock().snapshot(&active, self.budget)
    }
    /// `project`'s clean at work: what it says, how far it is (0..1) and the seconds it has left at its pace.
    pub fn clean_of(&self, project: &str) -> Option<(String, Option<f64>, Option<u64>)> {
        self.line
            .lock()
            .active
            .values()
            .find(|work| work.kind == "clean" && work.project == project)
            .map(|work| (work.label.clone(), work.progress, work.eta_s))
    }

    pub fn memory_wait(&self, project: &str, waiting: bool) -> String {
        let mut line = self.line.lock();
        if !waiting {
            if line.memory.remove(project).is_some() {
                self.wake();
            }
            return String::new();
        }
        line.memory.insert(project.to_owned(), Instant::now());
        self.wake();
        let names = line.snapshot(&[], self.budget).words();
        if names.is_empty() {
            String::new()
        } else {
            format!(", waiting behind {names}")
        }
    }

    fn start(self: &Arc<Self>, line: &mut Line, work: Work) -> Lease {
        line.next += 1;
        let ticket = line.next;
        line.active.insert(ticket, work);
        self.wake();
        Lease {
            scheduler: Arc::clone(self),
            ticket,
        }
    }

    pub fn export(self: &Arc<Self>, project: &str, name: &str) -> Lease {
        self.start(
            &mut self.line.lock(),
            Work::new("export", project, format!("export of {name}")),
        )
    }

    pub fn render(
        self: &Arc<Self>,
        agents: &[String],
        project: &str,
        name: &str,
        urgent: bool,
    ) -> Option<Lease> {
        let mut line = self.line.lock();
        if line
            .snapshot(agents, self.budget)
            .holds_render(urgent, false)
        {
            return None;
        }
        let mut work = Work::new(
            "render",
            project,
            format!("rendering {project}'s {name} effect"),
        );
        work.id.push_str(&format!(":{name}"));
        Some(self.start(&mut line, work))
    }

    /// Only speculative scans use this. A queued foreground clean has
    /// first claim and a memory wait suspends all new pre-scans.
    pub(crate) fn prepare(self: &Arc<Self>, app: &App, project: &str) -> Option<Lease> {
        let (agents, paused) = app.agent.heavy_projects();
        let mut line = self.line.lock();
        if paused.contains(project)
            || !line.pending.is_empty()
            || line.active.values().any(|job| job.kind == "clean")
            || line
                .snapshot(&agents, self.budget)
                .holds_render(false, false)
        {
            return None;
        }
        Some(self.start(
            &mut line,
            Work::new("clean", project, format!("scanning footage for {project}")),
        ))
    }

    /// The thread waiting here is the clean's own worker. Recheck agent
    /// completion and cancellation even if the last notification raced us.
    pub fn clean(
        self: &Arc<Self>,
        app: &App,
        project: &str,
        label: &str,
        cancel: &AtomicBool,
        waiting: impl Fn(&str),
    ) -> Result<Lease, String> {
        let ticket = {
            let mut queue = self.line.lock();
            queue.next += 1;
            let id = queue.next;
            queue.pending.insert(id, project.to_owned());
            id
        };
        let mut last = String::new();
        loop {
            let (agents, paused) = app.agent.heavy_projects();
            let mut line = self.line.lock();
            if cancel.load(Ordering::Acquire) {
                line.pending.remove(&ticket);
                self.wake();
                return Err("cancelled".into());
            }
            let view = line.snapshot(&agents, self.budget);
            if line.next_clean(&view, &paused) == Some(ticket) {
                line.pending.remove(&ticket);
                return Ok(self.start(
                    &mut line,
                    Work::new("clean", project, format!("cleaning {label}")),
                ));
            }
            let why = if paused.contains(project) {
                "waiting for the project's agent work to resume".to_owned()
            } else if view.jobs().next().is_none() {
                "waiting for the next clean turn".to_owned()
            } else {
                format!("waiting for {} to finish", view.words())
            };
            if why != last {
                drop(line);
                waiting(&why);
                last = why;
                line = self.line.lock();
            }
            self.free.wait_for(&mut line, Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn machine(budget: usize) -> Arc<Scheduler> {
        Arc::new(Scheduler {
            budget,
            ..Scheduler::default()
        })
    }
    #[test]
    fn the_smaller_cpu_or_memory_budget_wins() {
        for (cores, gib, expected) in [
            (8, 64, 1),
            (16, 16, 2),
            (8, 16, 1),
            (24, 32, 3),
            (32, 32, 5),
            (32, 31, 5),
            (32, 16, 2),
            (64, 64, 6),
            (32, 8, 1),
            (32, 0, 1),
        ] {
            assert_eq!(heavy_budget(cores, gib << 30), expected);
        }
    }

    #[test]
    fn active_projects_go_first_without_blocking_behind_a_paused_project() {
        let mut line = Line::default();
        line.pending.insert(1, "idle".to_owned());
        line.pending.insert(2, "active".to_owned());
        let agents = ["active".to_owned()];
        let view = line.snapshot(&agents, 2);
        assert_eq!(line.next_clean(&view, &BTreeSet::new()), Some(2));
        assert_eq!(
            line.next_clean(&view, &BTreeSet::from(["active".to_owned()])),
            Some(1)
        );
        // An agent's own turn never holds up the clean it asked for, on the smallest machine too (#240).
        let small = line.snapshot(&agents, 1);
        assert_eq!(line.next_clean(&small, &BTreeSet::new()), Some(2));
        line.active
            .insert(3, Work::new("export", "other", "export of Film".into()));
        let full = line.snapshot(&agents, 1);
        assert_eq!(line.next_clean(&full, &BTreeSet::new()), None);
        assert_eq!(full.words(), "export of Film");
        line.active
            .insert(3, Work::new("clean", "other", "cleaning".into()));
        let view = line.snapshot(&agents, 4);
        assert_eq!(line.next_clean(&view, &BTreeSet::new()), None);
    }

    #[test]
    fn a_memory_wait_holds_background_work_but_not_an_urgent_render() {
        let machine = machine(2);
        let export = machine.export("p", "Film");
        machine
            .line
            .lock()
            .active
            .get_mut(&export.ticket)
            .unwrap()
            .eta_s = Some(137);
        let why = machine.memory_wait("q", true);
        assert!(why.contains("export of Film") && why.contains("left"));
        assert!(machine.render(&[], "p", "title", false).is_none());
        let urgent = machine.render(&[], "p", "title", true).unwrap();
        machine.memory_wait("q", false);
        assert!(machine.render(&[], "q", "second", false).is_none());
        drop(urgent);
        let render = machine.render(&[], "q", "second", false).unwrap();
        assert!(!machine
            .line
            .lock()
            .snapshot(&[], 2)
            .holds_render(false, true));
        machine.memory_wait("q", true);
        assert!(machine
            .line
            .lock()
            .snapshot(&[], 2)
            .holds_render(false, true));
        machine
            .line
            .lock()
            .memory
            .insert("q".into(), Instant::now() - MEMORY_WAIT);
        assert!(!machine
            .line
            .lock()
            .snapshot(&[], 2)
            .holds_render(false, true));
        drop((render, export));
        assert!(machine.line.lock().active.is_empty());
    }

    #[tokio::test]
    async fn cancelling_a_wait_returns_an_agent_slot() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let waiting = crate::agent::while_waiting(&app, "p", std::future::pending::<()>());
        assert!(tokio::time::timeout(Duration::from_millis(20), waiting)
            .await
            .is_err());
        assert!(!app.agent.waits_now("p"));
        // An effect is drawn while the agent goes on working, one at a time on the smallest machine.
        let machine = machine(1);
        let agents = ["p".to_owned()];
        let first = machine.render(&agents, "p", "title", false);
        assert!(first.is_some());
        assert!(machine.render(&agents, "p", "map", false).is_none());
        drop(first);
        assert!(machine.render(&agents, "p", "map", false).is_some());
    }
}
