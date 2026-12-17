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
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures_util::future::BoxFuture;
use parking_lot::Mutex;
use serde_json::{Map, Value};

use crate::jobs::{Settled, State};
use crate::{diag, App};

// Reserve the local turn before the first cloud await. A competing start or
// restart must not overwrite its stop handle, even on the same computer.
pub(crate) struct Reservation<'a, T> {
    runs: &'a Mutex<HashMap<String, Arc<T>>>,
    id: String,
    owner: Option<Arc<T>>,
}
impl<'a, T> Reservation<'a, T> {
    pub(crate) fn take(
        runs: &'a Mutex<HashMap<String, Arc<T>>>,
        id: &str,
        owner: &Arc<T>,
    ) -> Option<Self> {
        let mut active = runs.lock();
        if active.contains_key(id) {
            return None;
        }
        active.insert(id.to_owned(), Arc::clone(owner));
        Some(Self {
            runs,
            id: id.to_owned(),
            owner: Some(Arc::clone(owner)),
        })
    }
    pub(crate) fn hand_off(mut self) {
        self.owner = None;
    }
}
impl<T> Drop for Reservation<'_, T> {
    fn drop(&mut self) {
        if let Some(owner) = self.owner.take() {
            let mut active = self.runs.lock();
            if active
                .get(&self.id)
                .is_some_and(|current| Arc::ptr_eq(current, &owner))
            {
                active.remove(&self.id);
            }
        }
    }
}

pub(crate) fn can_resume(app: &App, job: &crate::jobs::Job, holder: &str, started_at: i64) -> bool {
    holder == app.machine
        && !holder.is_empty()
        && started_at > 0
        && !app.jobs.person_cancelled(&job.key)
        && app
            .jobs
            .get(&job.key)
            .is_some_and(|current| current.started_ms == job.started_ms && current.args == job.args)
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
        if app
            .jobs
            .get(&key)
            .is_none_or(|now| now.started_ms != job.started_ms || now.args != job.args)
        {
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
        let runs = Mutex::new(HashMap::new());
        let owner = Arc::new(1);
        let first = Reservation::take(&runs, "a", &owner).unwrap();
        assert!(Reservation::take(&runs, "a", &Arc::new(2)).is_none());
        drop(first);
        let second = Reservation::take(&runs, "a", &owner).unwrap();
        second.hand_off();
        assert!(Arc::ptr_eq(runs.lock().get("a").unwrap(), &owner));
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
