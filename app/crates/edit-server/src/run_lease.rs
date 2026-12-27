//! Claude's runs on ideas and thumbnails (run_lease.ts): who holds one, and how its ending reaches the cloud.
//!
//! A run is held by a lease the Mac running it renews every minute while the turn goes (as cloud_projects renews a
//! project's lock); another Mac may take the run only once the lease has lapsed. A run from a build before leases (no
//! `renewedAt`) is another Mac's for 20 minutes from its start.
//!
//! A run's ending is written to jobs.json (kind `idea` or `thumbnail`, waiting) before the cloud is told, then saved
//! until it lands: now, then a minute or more apart, and after a restart by its resumer. A failed save is never
//! forgotten, so the page never shows the run "running" for good.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures_util::future::BoxFuture;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};

use crate::jobs::{self, Job, Resume, Resumer, Resumers, Settled, State};
use crate::team_docs::now;
use crate::team_turn::{Live, Stop};
use crate::{diag, App};

/// A run on this Mac: its live turn (what Claude has said, its tools) and how to stop it.
pub struct Running {
    pub live: Arc<Mutex<Live>>,
    pub stop: Stop,
    pub step: Mutex<String>,
    pub started_at: i64,
    /// Its ending is being saved.
    ending: AtomicBool,
    /// Stopped by the person (its ending is theirs), not by a restart.
    stopped: AtomicBool,
}

impl Running {
    pub fn new(started_at: i64) -> Self {
        Self {
            live: Arc::new(Mutex::new(Live::new())),
            stop: Stop::default(),
            step: Mutex::new("Waiting for a turn".to_owned()),
            started_at,
            ending: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
        }
    }
}

/// How a run ended, said in one line for the page.
pub(crate) struct Ending {
    pub changed: bool,
    pub state: &'static str,
    pub error: Option<String>,
    pub text: String,
}

impl Ending {
    pub fn done(text: impl Into<String>) -> Self {
        Self {
            changed: false,
            state: "done",
            error: None,
            text: text.into(),
        }
    }

    pub fn failed(error: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            changed: false,
            state: "failed",
            error: Some(error.into()),
            text: text.into(),
        }
    }

    pub fn stopped() -> Self {
        Self {
            changed: false,
            state: "stopped",
            error: None,
            text: "Stopped.".to_owned(),
        }
    }
}

impl Running {
    pub(crate) fn cancel(&self) {
        self.stopped.store(true, Ordering::Release);
        self.stop.stop();
    }

    pub(crate) fn failure(&self, area: &str, id: &str, error: String) -> Ending {
        if self.stop.stopped() {
            Ending {
                error: Some("Stopped.".to_owned()),
                ..Ending::stopped()
            }
        } else {
            diag::warn(area, &format!("{id}: turn failed: {error}"));
            Ending::failed(&error, &error)
        }
    }
}

/// The local owner of each conversation stays registered until the first save
/// finishes. A restart leaves its job resumable. A person pressing Stop ends it.
pub struct Runs {
    pub(crate) kind: &'static str,
    pub(crate) area: &'static str,
    active: Mutex<HashMap<String, Arc<Running>>>,
    restarting: AtomicBool,
    finished: tokio::sync::watch::Sender<()>,
}

impl Runs {
    pub(crate) fn new(kind: &'static str, area: &'static str) -> Self {
        Self {
            kind,
            area,
            active: Mutex::default(),
            restarting: AtomicBool::new(false),
            finished: tokio::sync::watch::Sender::new(()),
        }
    }

    pub fn get(&self, id: &str) -> Option<Arc<Running>> {
        self.active.lock().get(id).cloned()
    }

    pub fn is_running(&self, id: &str) -> bool {
        self.active.lock().contains_key(id)
    }

    pub fn live_of(&self, id: &str) -> Option<Value> {
        let running = self.get(id)?;
        let live = running.live.lock();
        let step = if running.ending.load(Ordering::Acquire) {
            "Saving how it ended".to_owned()
        } else {
            running.step.lock().clone()
        };
        Some(json!({ "said": live.text, "tools": live.tools(), "step": step }))
    }

    pub fn stop(&self, id: &str) -> bool {
        let Some(running) = self.get(id) else {
            return false;
        };
        running.cancel();
        true
    }

    pub(crate) fn shutdown(&self) {
        self.restarting.store(true, Ordering::Release);
        for running in self.active.lock().values() {
            if !running.ending.load(Ordering::Acquire) {
                running.stop.stop();
            }
        }
    }

    pub(crate) fn reserve(&self, id: &str, started_at: i64) -> Option<Reservation<'_>> {
        let mut active = self.active.lock();
        if active.contains_key(id) {
            return None;
        }
        let owner = Arc::new(Running::new(started_at));
        active.insert(id.to_owned(), Arc::clone(&owner));
        Some(Reservation {
            runs: self,
            id: id.to_owned(),
            owner: Some(owner),
        })
    }

    fn forget(&self, id: &str, owner: &Arc<Running>) {
        let mut active = self.active.lock();
        if active
            .get(id)
            .is_some_and(|current| Arc::ptr_eq(current, owner))
        {
            active.remove(id);
            self.finished.send_replace(());
        }
    }

    /// Wait for a local turn, including its first attempt to save, without polling.
    pub(crate) async fn finished(&self, id: &str) {
        let mut changed = self.finished.subscribe();
        while self.is_running(id) && changed.changed().await.is_ok() {}
    }

    pub(crate) fn key(&self, id: &str) -> String {
        jobs::key_of(self.kind, id, "")
    }

    /// Keep the original holder, author and operation, even if someone else
    /// has signed in by the time Edit resumes the job.
    fn record(job: &Job, ending: &Ending) -> Map<String, Value> {
        let mut note = Map::from_iter([
            ("state".into(), json!(ending.state)),
            ("text".into(), json!(ending.text)),
            ("endedAt".into(), json!(now())),
        ]);
        for key in ["holder", "by", "startedAt", "what"] {
            if let Some(value) = job.args.get(key) {
                note.insert(key.into(), value.clone());
            }
        }
        if let Some(error) = &ending.error {
            note.insert("error".into(), json!(error));
        }
        note
    }

    /// Record the result before contacting the cloud, with the same job used for retries.
    pub(crate) async fn finish(
        &self,
        app: &Arc<App>,
        id: &str,
        running: &Arc<Running>,
        ending: &Ending,
        save: Save,
    ) -> bool {
        if self.restarting.load(Ordering::Acquire)
            && running.stop.stopped()
            && !running.stopped.load(Ordering::Acquire)
            && ending.state == "stopped"
        {
            self.forget(id, running);
            diag::info(
                self.area,
                &format!("{id}: Edit is stopping. The turn will resume."),
            );
            return false;
        }
        let key = self.key(id);
        let Some(job) = app.jobs.get(&key).filter(|job| {
            job.args.get("startedAt").and_then(Value::as_i64) == Some(running.started_at)
                && job.args.get("ending").is_none()
        }) else {
            self.forget(id, running);
            return false;
        };
        let mut note = Self::record(&job, ending);
        {
            let live = running.live.lock();
            note.insert("workedMs".into(), json!(now() - live.started_at));
            let tools = live.tools();
            if !tools.is_empty() {
                note.insert("tools".into(), json!(tools));
            }
        }
        ended(app, &key, Value::Object(note));
        running.ending.store(true, Ordering::Release);
        land(app, &key, save, self.area, 1).await;
        self.forget(id, running);
        true
    }

    pub(crate) fn resumers<F: Future<Output = ()> + Send + 'static>(
        &self,
        app: &Arc<App>,
        resume: fn(Arc<App>, Job) -> F,
    ) -> Resumers {
        let weak = Arc::downgrade(app);
        let resumer: Resumer = Arc::new(move |job| {
            let weak = weak.clone();
            Box::pin(async move {
                let app = weak
                    .upgrade()
                    .ok_or_else(|| Resume::Gone("Edit is stopping".to_owned()))?;
                resume(app, job).await;
                Ok(())
            })
        });
        HashMap::from([(self.kind.to_owned(), resumer)])
    }

    /// Replay a recorded ending without rerunning the agent. Otherwise the
    /// workspace checks the original request, permissions and lease before resuming.
    pub(crate) async fn resume(
        &self,
        app: &Arc<App>,
        job: &Job,
        save: Save,
        carry_on: impl Future<Output = Result<bool, String>>,
    ) {
        let id = &job.project;
        let current = || !self.is_running(id) && same_job(app, job);
        if !current() {
            return;
        }
        if job.args.get("ending").is_none() {
            let carried = carry_on.await.unwrap_or_else(|error| {
                diag::warn(self.area, &format!("{id}: resuming after restart: {error}"));
                false
            });
            if carried || !current() {
                return;
            }
            let text = "Edit restarted before Claude finished. Ask again.";
            let mut note = Self::record(
                job,
                &Ending {
                    text: text.into(),
                    error: Some(text.into()),
                    ..Ending::stopped()
                },
            );
            note.insert("interrupted".into(), json!(true));
            ended(app, &job.key, Value::Object(note));
        }
        tokio::spawn(land(app, &job.key, save, self.area, 1));
    }
}

// Reserve before the first cloud await. Dropping a cancelled start releases only its own slot.
pub(crate) struct Reservation<'a> {
    runs: &'a Runs,
    id: String,
    owner: Option<Arc<Running>>,
}
impl Reservation<'_> {
    pub(crate) fn hand_off(mut self) {
        if let Some(owner) = self.owner.take() {
            if self.runs.restarting.load(Ordering::Acquire) {
                owner.stop.stop();
            }
        }
    }
}
impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if let Some(owner) = self.owner.take() {
            self.runs.forget(&self.id, &owner);
        }
    }
}

fn same_job(app: &App, job: &Job) -> bool {
    app.jobs
        .get(&job.key)
        .is_some_and(|current| current.started_ms == job.started_ms && current.args == job.args)
}

pub(crate) fn can_resume(app: &App, job: &crate::jobs::Job, holder: &str, started_at: i64) -> bool {
    holder == app.machine
        && !holder.is_empty()
        && started_at > 0
        && !app.jobs.person_cancelled(&job.key)
        && same_job(app, job)
}

/// Renewed this often; lapsed after `ms` without; an ending tried `tries` times, `retry_ms` apart (tests shorten).
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub renew_ms: u64,
    pub ms: i64,
    pub tries: u32,
    /// A minute times the attempt, at most ten.
    pub retry_unit_ms: u64,
}

pub static TIMING: LazyLock<Mutex<Timing>> = LazyLock::new(|| {
    Mutex::new(Timing {
        renew_ms: 60_000,
        ms: 3 * 60_000,
        tries: 60,
        retry_unit_ms: 60_000,
    })
});

/// A run from a build before leases (no `renewedAt`): another Mac's for this long from its start.
const UNLEASED_MS: i64 = 20 * 60_000;

fn timing() -> Timing {
    *TIMING.lock()
}

/// Whether a run is going: queued or running.
pub fn going(state: &str) -> bool {
    state == "running" || state == "queued"
}

/// Whether a run's lease has lapsed (its Mac stopped renewing it).
pub fn lapsed(started_at: i64, renewed_at: Option<i64>, now: i64) -> bool {
    let limit = if renewed_at.is_none() {
        UNLEASED_MS
    } else {
        timing().ms
    };
    now.saturating_sub(renewed_at.unwrap_or(started_at)) >= limit
}

/// Whether another Mac holds a run now: it's going there and its lease hasn't lapsed.
pub fn held_elsewhere(
    state: &str,
    run_holder: &str,
    started_at: i64,
    renewed_at: Option<i64>,
    holder: &str,
    now: i64,
) -> bool {
    going(state) && run_holder != holder && !lapsed(started_at, renewed_at, now)
}

/// What a run going on a Mac that stopped renewing it says on the page: stopped, with why.
pub fn stale_error(run_holder: &str) -> String {
    format!("{run_holder} stopped answering before Claude finished. Ask again.")
}

/// Renews a run's lease while it runs: its job touched and `renew` (the cloud write) every `renew_ms`. Dropped, it stops.
pub struct Renewing(tokio::task::JoinHandle<()>);

impl Drop for Renewing {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub fn renewing(
    app: &Arc<App>,
    key: &str,
    renew: Arc<dyn Fn() -> BoxFuture<'static, Result<(), String>> + Send + Sync>,
    area: &'static str,
) -> Renewing {
    let weak = Arc::downgrade(app);
    let key = key.to_owned();
    Renewing(tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(timing().renew_ms)).await;
            let Some(app) = weak.upgrade() else { return };
            app.jobs.touch(&key);
            drop(app);
            if let Err(error) = renew().await {
                diag::warn(area, &format!("{key}: renewing its lease: {error}"));
            }
        }
    }))
}

/// A run's ending, noted in its job before the cloud is told.
pub fn ended(app: &App, key: &str, ending: Value) {
    let mut args = Map::new();
    args.insert("ending".to_owned(), ending);
    app.jobs.settle_with(
        key,
        State::Waiting,
        Settled {
            step: Some("saving how it ended".to_owned()),
            args,
            ..Settled::default()
        },
    );
}

/// How a noted ending is saved: false when there's nowhere for it any more (deleted, a newer run).
pub type Save = Arc<dyn Fn(Value) -> BoxFuture<'static, Result<bool, String>> + Send + Sync>;

type LandingKey = (std::path::PathBuf, String);
static LANDING: LazyLock<Mutex<HashMap<LandingKey, u64>>> = LazyLock::new(Default::default);
static TRIES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Saves a run's noted ending and crosses its job off; failing, tries again later, and after `tries` keeps it
/// failed (named in the diagnostics). Whether it landed now.
pub fn land(
    app: &Arc<App>,
    key: &str,
    save: Save,
    area: &'static str,
    attempt: u32,
) -> BoxFuture<'static, bool> {
    let app = Arc::clone(app);
    let key = key.to_owned();
    Box::pin(async move {
        let landing = (app.store.home().to_owned(), key.clone());
        LANDING.lock().remove(&landing);
        let Some(job) = app.jobs.get(&key) else {
            return true;
        };
        let Some(ending) = job.args.get("ending").cloned() else {
            return true;
        };
        let outcome = save(ending).await;
        // Another turn can have claimed the same document while this save
        // was awaiting the cloud. Never end or reschedule that newer job.
        if !same_job(&app, &job) {
            return true;
        }
        match outcome {
            Ok(landed) => {
                if !landed {
                    diag::info(
                        area,
                        &format!("{key}: how it ended had nowhere to go (deleted, or a newer run); dropped"),
                    );
                }
                app.jobs.end(&key);
                true
            }
            Err(message) => {
                let timing = timing();
                if attempt >= timing.tries {
                    app.jobs.settle(
                        &key,
                        State::Failed,
                        Some(&format!("how it ended never reached the cloud: {message}")),
                        None,
                    );
                    diag::warn(
                        area,
                        &format!("{key}: how it ended never reached the cloud after {attempt} tries: {message}"),
                    );
                    return false;
                }
                diag::warn(
                    area,
                    &format!("{key}: saving how it ended (try {attempt}): {message}; trying again"),
                );
                let token = TRIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                LANDING.lock().insert(landing.clone(), token);
                let wait = timing.retry_unit_ms * u64::from(attempt.min(10));
                let weak = Arc::downgrade(&app);
                drop(app);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(wait)).await;
                    if LANDING.lock().get(&landing) != Some(&token) {
                        return;
                    }
                    if let Some(app) = weak.upgrade() {
                        land(&app, &key, save, area, attempt + 1).await;
                    } else {
                        let mut waiting = LANDING.lock();
                        if waiting.get(&landing) == Some(&token) {
                            waiting.remove(&landing);
                        }
                    }
                });
                false
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pending_start_blocks_another_and_releases_on_cancellation() {
        let runs = Runs::new("doc", "docs");
        let first = runs.reserve("a", 1).unwrap();
        assert!(runs.reserve("a", 2).is_none());
        drop(first);
        runs.reserve("a", 3).unwrap().hand_off();
        assert_eq!(runs.get("a").unwrap().started_at, 3);
    }

    #[tokio::test]
    async fn following_a_turn_waits_for_its_own_slot_to_be_released() {
        let runs = Runs::new("doc", "docs");
        let first = runs.reserve("a", 1).unwrap();
        let second = runs.reserve("b", 2).unwrap();
        let wait = runs.finished("b");
        tokio::pin!(wait);
        assert!(futures_util::poll!(&mut wait).is_pending());
        drop(first);
        assert!(futures_util::poll!(&mut wait).is_pending());
        drop(second);
        assert!(futures_util::poll!(&mut wait).is_ready());
    }

    #[test]
    fn an_old_lease_reply_cannot_cancel_the_current_turn() {
        let runs = Runs::new("doc", "docs");
        let first = runs.reserve("a", 1).unwrap();
        let owner = runs.get("a").unwrap();
        drop(first);
        runs.reserve("a", 2).unwrap().hand_off();
        owner.cancel();
        runs.forget("a", &owner);
        assert!(owner.stop.stopped());
        let current = runs.get("a").unwrap();
        assert_eq!(current.started_at, 2);
        assert!(!current.stop.stopped());
    }

    #[test]
    fn a_restart_and_a_stop_have_distinct_owners() {
        let runs = Runs::new("doc", "docs");
        runs.reserve("a", 1).unwrap().hand_off();
        let second = runs.reserve("b", 2).unwrap();
        assert!(runs.stop("a"));
        assert!(!runs.stop("missing"));
        runs.shutdown();
        second.hand_off();
        for id in ["a", "b"] {
            let running = runs.get(id).unwrap();
            assert!(running.stop.stopped());
            assert_eq!(running.stopped.load(Ordering::Acquire), id == "a");
        }
    }

    #[tokio::test]
    async fn a_late_save_cannot_end_a_new_turn_on_the_same_document() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        for kind in ["idea", "thumbnail"] {
            let key = app.jobs.begin(kind, "doc", Map::new(), "", Some("queued"));
            let original = app.jobs.get(&key).unwrap();
            assert!(can_resume(&app, &original, &app.machine, 1));
            assert!(!can_resume(&app, &original, "different holder", 1));
            assert!(!can_resume(&app, &original, &app.machine, 0));
            ended(&app, &key, serde_json::json!({"startedAt":1}));
            assert!(!can_resume(&app, &original, &app.machine, 1));
            let other = app.clone();
            let save: Save = Arc::new(move |ending| {
                let app = other.clone();
                Box::pin(async move {
                    assert_eq!(ending["startedAt"], 1);
                    let mut args = Map::new();
                    args.insert("asked".into(), Value::from("new"));
                    app.jobs.begin(kind, "doc", args, "", Some("queued"));
                    Ok(true)
                })
            });
            assert!(land(&app, &key, save, kind, 1).await);
            assert_eq!(
                app.jobs
                    .get(&key)
                    .unwrap()
                    .args
                    .get("asked")
                    .and_then(Value::as_str),
                Some("new")
            );
        }
    }
    #[test]
    fn leases_lapse() {
        let now = 10_000_000;
        assert!(!lapsed(now - 60_000, Some(now - 60_000), now));
        assert!(lapsed(now - 600_000, Some(now - 180_000), now));
        assert!(!lapsed(now - 600_000, None, now));
        assert!(lapsed(now - 1_200_000, None, now));
        assert!(held_elsewhere(
            "running",
            "other",
            now,
            Some(now),
            "me",
            now
        ));
        assert!(!held_elsewhere("running", "me", now, Some(now), "me", now));
        assert!(!held_elsewhere("done", "other", now, Some(now), "me", now));
    }
}
