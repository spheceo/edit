//! scripts' cloud locks (script/locks.ts): the same lock as an edit's (cloud_projects.rs), so two Macs never
//! both change one script. A script's lock is Convex's project lease under `LOCK_PREFIX` and its id (`edit:acquireLock` /
//! `renewLock` / `releaseLock`), held by presence like an edit's: while the script page has it open here (its
//! heartbeat), or an import or Claude works on it here, or for LINGER after a push with nobody looking. A save to a
//! script another computer holds is refused (423, saying who), and the page offers Take over. Where the cloud refuses
//! the lock call or can't be reached, scripts sync as they did: pushed, the overtaken one kept in its versions.
//! The tokens held are kept in `<home>/script/cloud/locks.json` (`{id: token}`), so a restart takes them back.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};

use crate::cloud::{ConvexFailure, ConvexKind};
use crate::cloud_projects::{display_name, SyncTiming};
use crate::files::write_atomic;
use crate::http::error::{ApiError, ApiResult};
use crate::{diag, App};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// Not asked yet.
    Unknown,
    /// Ours (`token`).
    Held,
    /// `holder`'s.
    Elsewhere,
    /// The cloud keeps no lock for scripts, or isn't there.
    None,
}

#[derive(Clone, Debug)]
struct Lock {
    state: State,
    token: Option<String>,
    holder: Option<String>,
    renewed_at: Option<u64>,
    checked_at: Option<u64>,
    pushed_at: Option<u64>,
    renew_failures: u32,
    renew_retry_at: Option<u64>,
    /// Script pages here with it open, and when they last said so.
    viewers: HashMap<String, u64>,
    closing: bool,
}

impl Default for Lock {
    fn default() -> Self {
        Self {
            state: State::Unknown,
            token: None,
            holder: None,
            renewed_at: None,
            checked_at: None,
            pushed_at: None,
            renew_failures: 0,
            renew_retry_at: None,
            viewers: HashMap::new(),
            closing: false,
        }
    }
}

/// Every script's lock as this Mac knows it.
pub struct Locks {
    locks: Mutex<HashMap<String, Lock>>,
    data: Mutex<Option<PathBuf>>,
    clock: Instant,
}

impl Default for Locks {
    fn default() -> Self {
        Self {
            locks: Mutex::new(HashMap::new()),
            data: Mutex::new(None),
            clock: Instant::now(),
        }
    }
}

/// The name a script's lock is taken under. Macs on builds from before script mode's rename take the same lock by
/// this name, so it keeps it until every Mac is past them (TODO.md).
pub const LOCK_PREFIX: &str = "writer-";

fn key_of(id: &str) -> String {
    format!("{LOCK_PREFIX}{id}")
}

fn tokens_path(data: &Path) -> PathBuf {
    data.join("cloud").join("locks.json")
}

fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

fn watched(lock: &Lock, now: u64, t: &SyncTiming) -> bool {
    lock.viewers
        .values()
        .any(|seen| now.saturating_sub(*seen) < t.viewer_ttl)
}

/// Why this Mac's held lease may no longer be safe, or `None` while its renewal is clearly in time.
fn lease_risk(lock: &Lock, now: u64, t: &SyncTiming) -> Option<String> {
    if lock.state != State::Held || lock.renew_failures == 0 {
        return None;
    }
    let unrenewed = now.saturating_sub(lock.renewed_at?);
    if unrenewed < t.lease.saturating_sub(t.quick) {
        return None;
    }
    Some(format!(
        "this script's cloud lock hasn't been renewed for {} s, so its lease may have lapsed and another computer could be editing it; try again in a moment (writing resumes by itself when a renewal gets through)",
        (unrenewed as f64 / 1000.0).round()
    ))
}

/// A renewal failure said as project locks say it: how long unrenewed, and how much lease is left.
fn renewal_trouble(lock: &Lock, now: u64, t: &SyncTiming, why: &str) -> String {
    let unrenewed = lock.renewed_at.map_or(0, |at| now.saturating_sub(at));
    let left = t.lease.saturating_sub(unrenewed);
    format!(
        "this script's lock hasn't been renewed for {} s ({why}): {} unless a renewal gets through, and then another computer could take it",
        (unrenewed as f64 / 1000.0).round(),
        if left > 0 {
            format!("its lease runs out in {} s", (left as f64 / 1000.0).round())
        } else {
            "its lease has run out".to_owned()
        }
    )
}

/// Whether a lock is wanted (sync_core.ts `keepsLock`).
fn keeps_lock(watched: bool, working: bool, lingering: bool, closing: bool) -> bool {
    if working {
        return true;
    }
    if closing {
        return false;
    }
    watched || lingering
}

/// A lock call answered within `within` ms, or an unreachable failure.
async fn convex_call(
    app: &App,
    path: &str,
    args: Value,
    within: u64,
) -> Result<Value, ConvexFailure> {
    match tokio::time::timeout(
        Duration::from_millis(within),
        app.cloud.convex("mutation", path, &args),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err(ConvexFailure::unreachable(
            &format!(
                "{}: no answer to {path} in {} s",
                crate::relay::UNREACHABLE,
                within / 1000
            ),
            false,
        )),
    }
}

impl Locks {
    /// Milliseconds on this Mac's monotonic clock.
    pub fn now(&self) -> u64 {
        u64::try_from(self.clock.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn with<T>(&self, id: &str, work: impl FnOnce(&mut Lock) -> T) -> T {
        let mut locks = self.locks.lock();
        work(locks.entry(id.to_owned()).or_default())
    }

    /// Starts the locks for `data`: the tokens held before a restart are taken back (renewed first).
    pub fn start(&self, data: &Path) {
        *self.data.lock() = Some(data.to_path_buf());
        let kept = std::fs::read_to_string(tokens_path(data))
            .ok()
            .and_then(|text| serde_json::from_str::<Map<String, Value>>(&text).ok())
            .unwrap_or_default();
        for (id, token) in kept {
            if let Some(token) = token.as_str() {
                self.with(&id, |lock| {
                    lock.state = State::Held;
                    lock.token = Some(token.to_owned());
                });
            }
        }
    }

    fn persist(&self) {
        let Some(data) = self.data.lock().clone() else {
            return;
        };
        let tokens: Map<String, Value> = self
            .locks
            .lock()
            .iter()
            .filter(|(_, lock)| lock.state == State::Held)
            .filter_map(|(id, lock)| lock.token.as_ref().map(|token| (id.clone(), json!(token))))
            .collect();
        let path = tokens_path(&data);
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| {
                write_atomic(
                    &path,
                    super::store::pretty(&Value::Object(tokens)).as_bytes(),
                )
            });
        if let Err(error) = written {
            diag::warn("script", &format!("keeping the scripts' locks: {error}"));
        }
    }

    /// A script page here has `id` open (it says so every HEARTBEAT).
    pub fn viewing(&self, id: &str, client: &str) {
        let now = self.now();
        self.with(id, |lock| {
            lock.viewers.insert(client.to_owned(), now);
            lock.closing = false;
        });
    }

    /// A script page here closed `id`.
    pub fn closed(&self, id: &str, client: &str) {
        self.with(id, |lock| {
            lock.viewers.remove(client);
            if lock.viewers.is_empty() {
                lock.closing = true;
            }
        });
    }

    /// Whether a script page on this Mac has `id` open now.
    pub fn open_here(&self, id: &str, t: &SyncTiming) -> bool {
        let now = self.now();
        self.locks
            .lock()
            .get(id)
            .is_some_and(|lock| watched(lock, now, t))
    }

    /// The state of `id`'s lock here (tests, the S7b jobs).
    pub fn state(&self, id: &str) -> Option<State> {
        self.locks.lock().get(id).map(|lock| lock.state)
    }

    /// What the script page shows: who holds it when it's someone else, and whether this Mac may change it.
    pub fn status(&self, id: &str, t: &SyncTiming) -> Value {
        let now = self.now();
        let locks = self.locks.lock();
        let lock = locks.get(id);
        let holder = lock
            .filter(|lock| lock.state == State::Elsewhere)
            .map(|lock| display_name(lock.holder.as_deref().unwrap_or("Someone")));
        let paused = lock.and_then(|lock| lease_risk(lock, now, t));
        let unrenewed = lock
            .filter(|lock| lock.state == State::Held && lock.renew_failures > 0)
            .and_then(|lock| lock.renewed_at)
            .map(|at| now.saturating_sub(at));
        let mut out = Map::new();
        out.insert("holder".to_owned(), json!(holder));
        out.insert(
            "writable".to_owned(),
            json!(holder.is_none() && paused.is_none()),
        );
        if let Some(message) = paused {
            out.insert("message".to_owned(), json!(message));
        }
        if let Some(unrenewed) = unrenewed {
            out.insert(
                "unrenewed_s".to_owned(),
                json!((unrenewed as f64 / 1000.0).round() as u64),
            );
        }
        Value::Object(out)
    }

    /// Refuses a save to a script another computer holds: 423, saying who.
    pub fn may_write(&self, id: &str, t: &SyncTiming) -> ApiResult<()> {
        let now = self.now();
        let locks = self.locks.lock();
        let Some(lock) = locks.get(id) else {
            return Ok(());
        };
        if let Some(paused) = lease_risk(lock, now, t) {
            return Err(ApiError::new(StatusCode::LOCKED, paused));
        }
        if lock.state != State::Elsewhere {
            return Ok(());
        }
        Err(ApiError::new(
            StatusCode::LOCKED,
            format!(
                "{} is editing this script, so it's read-only here until they close it (or you take over).",
                display_name(lock.holder.as_deref().unwrap_or("Someone"))
            ),
        ))
    }

    /// Work runs on `id` here (an import, Claude): its lock is taken and kept while it does (`round`).
    pub fn touch(&self, id: &str) {
        self.with(id, |_| ());
    }

    /// A push of `id` landed.
    pub fn pushed(&self, id: &str) {
        let now = self.now();
        self.with(id, |lock| lock.pushed_at = Some(now));
    }

    /// Tests: `id` held by another computer (`holder`), or by nobody again (`None`), without a second Mac.
    pub fn elsewhere_for_tests(&self, id: &str, holder: Option<&str>) {
        self.with(id, |lock| {
            lock.state = if holder.is_some() {
                State::Elsewhere
            } else {
                State::None
            };
            lock.holder = holder.map(str::to_owned);
        });
    }

    /// Tests: make a held lock look unrenewed by `ms` (its lease-risk path without waiting two minutes).
    pub fn unrenewed_for_tests(&self, id: &str, ms: u64) {
        let now = self.now();
        self.with(id, |lock| {
            lock.renewed_at = Some(now.saturating_sub(ms));
            lock.renew_failures = lock.renew_failures.max(1);
        });
    }
}

fn timing(app: &App) -> SyncTiming {
    app.cloud_projects.timing()
}

/// Whether a failed lock call means the cloud keeps no lock for scripts (it refused the call) rather than a passing
/// failure (unreachable).
fn no_locks(error: &ConvexFailure) -> bool {
    error.kind != ConvexKind::Unreachable
}

async fn acquire(app: &Arc<App>, id: &str, holder: &str, force: bool) {
    let locks = &app.script.locks;
    let now = locks.now();
    locks.with(id, |lock| lock.checked_at = Some(now));
    let t = timing(app);
    let answer = convex_call(
        app,
        "edit:acquireLock",
        json!({"projectId": key_of(id), "holder": holder, "force": force}),
        t.quick,
    )
    .await;
    let answer = match answer {
        Ok(answer) => answer,
        Err(error) => {
            // Offline or no locks for scripts: scripts sync as they did (pushed; the overtaken one kept in versions).
            locks.with(id, |lock| {
                if no_locks(&error) && lock.state != State::None {
                    diag::info(
                        "script",
                        &format!(
                            "the cloud keeps no lock for scripts ({}); they sync without one",
                            error.message()
                        ),
                    );
                }
                if lock.state != State::Elsewhere {
                    lock.state = State::None;
                }
            });
            return;
        }
    };
    if answer.get("acquired").and_then(Value::as_bool) == Some(true) {
        if let Some(token) = answer.get("token").and_then(Value::as_str) {
            locks.with(id, |lock| {
                lock.state = State::Held;
                lock.token = Some(token.to_owned());
                lock.renewed_at = Some(now);
                lock.holder = None;
            });
            locks.persist();
            return;
        }
    }
    let by = answer
        .get("heldBy")
        .and_then(Value::as_str)
        .unwrap_or("Someone")
        .to_owned();
    if by == holder {
        locks.with(id, |lock| lock.state = State::None);
        return;
    }
    let had = locks.with(id, |lock| {
        let had = lock.state == State::Held;
        lock.state = State::Elsewhere;
        lock.holder = Some(by.clone());
        lock.token = None;
        had
    });
    locks.persist();
    if had {
        diag::info(
            "script",
            &format!("{}: {} took over", short(id), display_name(&by)),
        );
    }
}

async fn renew(app: &Arc<App>, id: &str, holder: &str) -> Result<(), String> {
    let locks = &app.script.locks;
    let Some(token) = locks.with(id, |lock| lock.token.clone()) else {
        acquire(app, id, holder, false).await;
        return Ok(());
    };
    let t = timing(app);
    // As an edit lock's renewal: its own longer deadline and short retry, never the ordinary quick cloud call.
    let answer = convex_call(
        app,
        "edit:renewLock",
        json!({"projectId": key_of(id), "lockToken": token}),
        t.renew_call,
    )
    .await;
    let answer = match answer {
        Ok(answer) => answer,
        Err(error) => {
            let passing = error.kind == ConvexKind::Unreachable
                || (error.kind == ConvexKind::Relay
                    && error
                        .status
                        .is_some_and(|status| status == 408 || status == 429 || status >= 500));
            if !passing {
                return Err(error.message());
            }
            let now = locks.now();
            let trouble = locks.with(id, |lock| {
                lock.renew_failures += 1;
                lock.renew_retry_at = Some(now + t.renew_retry);
                (lock.renew_failures == 2).then(|| renewal_trouble(lock, now, &t, &error.message()))
            });
            if let Some(trouble) = trouble {
                diag::warn("script", &format!("{}: {trouble}", short(id)));
            }
            return Ok(());
        }
    };
    if answer.get("renewed").and_then(Value::as_bool) == Some(true) {
        let now = locks.now();
        locks.with(id, |lock| {
            lock.renewed_at = Some(now);
            lock.renew_failures = 0;
            lock.renew_retry_at = None;
        });
        return Ok(());
    }
    let until = answer.get("until").and_then(Value::as_f64).unwrap_or(0.0);
    let by = answer
        .get("heldBy")
        .and_then(Value::as_str)
        .filter(|_| until > crate::files::now_ms() as f64)
        .map(str::to_owned);
    if let Some(by) = by.filter(|by| by != holder) {
        let now = locks.now();
        locks.with(id, |lock| {
            lock.state = State::Elsewhere;
            lock.holder = Some(by.clone());
            lock.token = None;
            lock.checked_at = Some(now);
        });
        locks.persist();
        diag::info(
            "script",
            &format!("{}: {} took over", short(id), display_name(&by)),
        );
        return Ok(());
    }
    // Ran out with nobody else on it: taken again.
    locks.with(id, |lock| {
        lock.state = State::Unknown;
        lock.token = None;
    });
    acquire(app, id, holder, false).await;
    Ok(())
}

async fn release(app: &Arc<App>, id: &str) {
    let locks = &app.script.locks;
    let token = locks.with(id, |lock| {
        lock.state = State::Unknown;
        lock.closing = false;
        lock.token.take()
    });
    locks.persist();
    let Some(token) = token else {
        return;
    };
    let t = timing(app);
    // The lease runs out by itself when this doesn't get through.
    let _ = convex_call(
        app,
        "edit:releaseLock",
        json!({"projectId": key_of(id), "lockToken": token}),
        t.quick,
    )
    .await;
}

/// Whether this Mac may push `id` now: its lock is ours, or the cloud keeps none (or can't be reached); asked for
/// first when it isn't known yet.
pub async fn may_push(app: &Arc<App>, id: &str, holder: &str) -> bool {
    let state = app.script.locks.with(id, |lock| lock.state);
    if state == State::Unknown {
        acquire(app, id, holder, false).await;
    }
    matches!(
        app.script.locks.with(id, |lock| lock.state),
        State::Held | State::None
    )
}

/// A channel assignment needs a confirmed lease because it changes who may open the script.
pub async fn reserve_channel_move(app: &Arc<App>, id: &str, holder: &str) -> ApiResult<()> {
    let t = timing(app);
    let now = app.script.locks.now();
    let (state, renewed) = app
        .script
        .locks
        .with(id, |lock| (lock.state, lock.renewed_at));
    if state != State::Held {
        acquire(app, id, holder, false).await;
    } else if renewed.is_none_or(|at| now.saturating_sub(at) >= t.renew_every) {
        renew(app, id, holder)
            .await
            .map_err(|error| ApiError::new(StatusCode::BAD_REQUEST, error))?;
    }
    require_channel_lease(app, id)
}

pub fn require_channel_lease(app: &App, id: &str) -> ApiResult<()> {
    let t = timing(app);
    app.script.locks.may_write(id, &t)?;
    let now = app.script.locks.now();
    let ok = app.script.locks.locks.lock().get(id).is_some_and(|lock| {
        lock.state == State::Held
            && lock
                .renewed_at
                .is_some_and(|at| now.saturating_sub(at) < t.lease)
    });
    if ok {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::CONFLICT,
            "Couldn't reserve this script for the change. Try again in a moment.",
        ))
    }
}

/// Takes `id` from whoever has it (the page's Take over).
pub async fn take_over(app: &Arc<App>, id: &str, holder: &str) -> Value {
    acquire(app, id, holder, true).await;
    app.script.locks.status(id, &timing(app))
}

/// Renews every held lock due, before a sync round's pulls and pushes: a lease never waits behind other cloud work.
pub async fn renewals(app: &Arc<App>, holder: &str) {
    let t = timing(app);
    let now = app.script.locks.now();
    let due: Vec<String> = app
        .script
        .locks
        .locks
        .lock()
        .iter()
        .filter(|(_, lock)| lock.state == State::Held)
        .filter(|(_, lock)| {
            lock.renew_retry_at.is_some_and(|at| now >= at)
                || lock
                    .renewed_at
                    .is_none_or(|at| now.saturating_sub(at) >= t.renew_every)
        })
        .map(|(id, _)| id.clone())
        .collect();
    for id in due {
        if let Err(error) = renew(app, &id, holder).await {
            diag::warn("script", &format!("{}'s lock renewal: {error}", short(&id)));
        }
    }
}

/// One round of the scripts' locks (the sync's round, after its pushes): taken for what's open or worked on here,
/// renewed, let go once nobody here needs them, and someone else's looked at while it's open here. `changed(id)`:
/// it has changes not pushed yet (kept until they go).
pub async fn round(app: &Arc<App>, holder: &str, changed: &(dyn Fn(&str) -> bool + Send + Sync)) {
    let t = timing(app);
    let now = app.script.locks.now();
    let all: Vec<(String, Lock)> = app
        .script
        .locks
        .locks
        .lock()
        .iter()
        .map(|(id, lock)| (id.clone(), lock.clone()))
        .collect();
    for (id, lock) in all {
        let is_watched = watched(&lock, now, &t);
        let working = app.script.working(&id);
        let lingering = lock
            .pushed_at
            .is_some_and(|at| now.saturating_sub(at) < t.linger);
        let wanted = keeps_lock(is_watched, working, lingering, lock.closing);
        let outcome: Result<(), String> = match lock.state {
            State::Held => {
                if !wanted && !changed(&id) {
                    release(app, &id).await;
                    Ok(())
                } else if lock.renew_retry_at.is_some_and(|at| now >= at)
                    || lock
                        .renewed_at
                        .is_none_or(|at| now.saturating_sub(at) >= t.renew_every)
                {
                    renew(app, &id, holder).await
                } else {
                    Ok(())
                }
            }
            State::Unknown | State::None => {
                // "none" is asked again now and then: a Convex deployed since may keep them.
                let due = lock.state == State::Unknown
                    || lock
                        .checked_at
                        .is_none_or(|at| now.saturating_sub(at) >= 10 * t.check_every);
                if wanted && due {
                    acquire(app, &id, holder, false).await;
                }
                Ok(())
            }
            State::Elsewhere => {
                // Someone else's, open here: taken once they let go.
                if is_watched
                    && lock
                        .checked_at
                        .is_none_or(|at| now.saturating_sub(at) >= t.check_every)
                {
                    acquire(app, &id, holder, false).await;
                }
                Ok(())
            }
        };
        if let Err(error) = outcome {
            diag::warn("script", &format!("{}'s lock: {error}", short(&id)));
        }
        let mut locks = app.script.locks.locks.lock();
        let forget = locks.get(&id).is_some_and(|lock| {
            lock.state != State::Held
                && lock.viewers.is_empty()
                && !working
                && lock.state != State::Elsewhere
        });
        if forget {
            locks.remove(&id);
        }
    }
}

/// Lets every lock go (Edit quitting), each call within QUIT_CALL.
pub async fn release_all(app: &Arc<App>) {
    let t = timing(app);
    let held: Vec<(String, String)> = {
        let mut locks = app.script.locks.locks.lock();
        locks
            .iter_mut()
            .filter(|(_, lock)| lock.state == State::Held)
            .filter_map(|(id, lock)| {
                let token = lock.token.take()?;
                lock.state = State::Unknown;
                Some((id.clone(), token))
            })
            .collect()
    };
    let calls = held.into_iter().map(|(id, token)| {
        let app = Arc::clone(app);
        async move {
            let _ = convex_call(
                &app,
                "edit:releaseLock",
                json!({"projectId": key_of(&id), "lockToken": token}),
                t.quit_call,
            )
            .await;
        }
    });
    futures_util::future::join_all(calls).await;
    app.script.locks.persist();
}
