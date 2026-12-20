//! Priority across FFmpeg and the engine. Foreground exports own their
//! capacity queue. Review copies can return a borrowed playback place.
//! Preview writers wait between pieces so a file is never abandoned midway.
use parking_lot::{Condvar, Mutex};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use tokio::sync::Notify;

const LIMIT: Duration = Duration::from_secs(3600);
const POLL: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Tier {
    Export,
    Review,
    Playback,
    Background,
}

#[derive(Default)]
struct Line {
    next: u64,
    work: HashMap<u64, (Tier, Option<crate::exports::GiveWay>)>,
}

#[derive(Default)]
struct Gate {
    line: Mutex<Line>,
    changed: Notify,
    freed: Condvar,
}
static MACHINE: LazyLock<Arc<Gate>> = LazyLock::new(Arc::default);

pub struct Lease {
    gate: Arc<Gate>,
    ticket: u64,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.gate.line.lock().work.remove(&self.ticket);
        self.gate.changed.notify_waiters();
        self.gate.freed.notify_all();
    }
}

impl Lease {
    pub fn shared(&self) -> bool {
        self.gate.line.lock().work.len() > 1
    }
}

impl Gate {
    fn claim(
        self: &Arc<Self>,
        tier: Tier,
        mut give_way: Option<crate::exports::GiveWay>,
        force: bool,
    ) -> Option<Lease> {
        let mut line = self.line.lock();
        if !force && line.work.values().any(|(held, _)| *held < tier) {
            return None;
        }
        // Export capacity already knows when a playback place is needed.
        // Only a review needs a second way to return a borrowed place.
        let mut yielders = Vec::new();
        // The export queue can grant a playback place just as a review
        // starts. Return it once, whichever side arrived first.
        if tier == Tier::Playback && line.work.values().any(|(tier, _)| *tier == Tier::Review) {
            if let Some(action) = give_way.take() {
                yielders.push(action);
            }
        }
        if tier == Tier::Review {
            for (other, give_way) in line.work.values_mut() {
                if *other > tier {
                    if let Some(action) = give_way.take() {
                        yielders.push(action);
                    }
                }
            }
        }
        line.next += 1;
        let ticket = line.next;
        line.work.insert(ticket, (tier, give_way));
        drop(line);
        let held = Lease {
            gate: Arc::clone(self),
            ticket,
        };
        for action in yielders {
            action();
        }
        Some(held)
    }

    async fn preview(self: &Arc<Self>, stop: impl Fn() -> bool) -> Result<Lease, String> {
        let since = Instant::now();
        while !stop() {
            let changed = self.changed.notified();
            if let Some(lease) = self.claim(Tier::Background, None, since.elapsed() >= LIMIT) {
                return Ok(lease);
            }
            let _ = tokio::time::timeout(POLL, changed).await;
        }
        Err("cancelled".to_owned())
    }
}

/// A durable encoder wait is due once the last lease of any tier ends.
pub fn busy() -> bool {
    !MACHINE.line.lock().work.is_empty()
}

pub fn export() -> Option<Lease> {
    MACHINE.claim(Tier::Export, None, true)
}
pub fn review() -> Option<Lease> {
    MACHINE.claim(Tier::Review, None, true)
}

/// Recheck after the export queue has granted a place, in case a review
/// started while we were waiting for it.
pub fn playback(give_way: crate::exports::GiveWay) -> Option<Lease> {
    MACHINE.claim(Tier::Playback, Some(give_way), true)
}
pub fn reviewing() -> bool {
    MACHINE
        .line
        .lock()
        .work
        .values()
        .any(|(tier, _)| *tier == Tier::Review)
}

pub async fn background(stop: impl Fn() -> bool) -> Result<Lease, String> {
    MACHINE.preview(stop).await
}
pub fn background_blocking(stop: impl Fn() -> bool) -> Result<Lease, String> {
    background_with_wait(stop, || {})
}

/// Tell a caller it is queued only if a higher-priority lease actually blocked it.
pub(crate) fn background_with_wait(
    stop: impl Fn() -> bool,
    queued: impl FnOnce(),
) -> Result<Lease, String> {
    let since = Instant::now();
    let mut queued = Some(queued);
    while !stop() {
        if let Some(lease) = MACHINE.claim(Tier::Background, None, since.elapsed() >= LIMIT) {
            return Ok(lease);
        }
        if let Some(queued) = queued.take() {
            queued();
        }
        MACHINE.freed.wait_for(&mut MACHINE.line.lock(), POLL);
    }
    Err("cancelled".to_owned())
}

pub fn exports_at_once(most: usize, playing: bool) -> usize {
    most.saturating_sub(usize::from(playing)).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn pieces_queue_behind_foreground_work_and_cancellation_releases_the_wait() {
        let gate = Arc::new(Gate::default());
        let first = gate.claim(Tier::Export, None, true).unwrap();
        assert!(gate.preview(|| true).await.is_err());
        let wait = gate.preview(|| false);
        tokio::pin!(wait);
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut wait)
            .await
            .is_err());
        drop(first);
        let lease = tokio::time::timeout(Duration::from_secs(1), wait)
            .await
            .unwrap()
            .unwrap();
        assert!(!lease.shared());
        let second = gate.preview(|| false).await.unwrap();
        assert!(lease.shared());
        drop(second);
        assert!(!lease.shared());
    }

    #[test]
    fn durable_jobs_consult_the_active_encoder() {
        let home = tempfile::tempdir().unwrap();
        let app = crate::App::open(&crate::Config::new(home.path())).unwrap();
        let _active = export();
        assert!(app.jobs.encoder_is_busy());
    }

    #[test]
    fn a_review_reclaims_playback_once_and_a_watch_always_leaves_one_export() {
        let gate = Arc::new(Gate::default());
        let count = Arc::new(AtomicUsize::default());
        let other = Arc::clone(&count);
        let _play = gate.claim(
            Tier::Playback,
            Some(Arc::new(move || {
                other.fetch_add(1, Ordering::Relaxed);
            })),
            true,
        );
        let _share = gate.claim(Tier::Review, None, true);
        let _second = gate.claim(Tier::Review, None, true);
        assert_eq!(count.load(Ordering::Relaxed), 1);
        let later = Arc::clone(&count);
        let _late = gate.claim(
            Tier::Playback,
            Some(Arc::new(move || {
                later.fetch_add(1, Ordering::Relaxed);
            })),
            true,
        );
        let _third = gate.claim(Tier::Review, None, true);
        assert_eq!(count.load(Ordering::Relaxed), 2);
        assert_eq!(exports_at_once(1, true), 1);
        assert_eq!(exports_at_once(3, true), 2);
        assert_eq!(exports_at_once(3, false), 3);
    }
}
