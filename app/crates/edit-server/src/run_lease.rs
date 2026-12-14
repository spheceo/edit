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
    now - renewed_at.unwrap_or(started_at) >= limit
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

static LANDING: LazyLock<Mutex<HashMap<String, u64>>> = LazyLock::new(Default::default);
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
        LANDING.lock().remove(&key);
        let Some(job) = app.jobs.get(&key) else {
            return true;
        };
        let Some(ending) = job.args.get("ending").cloned() else {
            return true;
        };
        match save(ending).await {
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
                LANDING.lock().insert(key.clone(), token);
                let wait = timing.retry_unit_ms * u64::from(attempt.min(10));
                let weak = Arc::downgrade(&app);
                drop(app);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(wait)).await;
                    if LANDING.lock().get(&key) != Some(&token) {
                        return;
                    }
                    if let Some(app) = weak.upgrade() {
                        land(&app, &key, save, area, attempt + 1).await;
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
