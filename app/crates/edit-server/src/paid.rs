//! Paid requests in flight, from the moment one is sent until its answer is kept on disk (paid.ts): what Edit waits
//! for before it restarts itself (an update, remote support's restart), so a restart never pays for the same request
//! twice. Once a restart is under way (`settle`), new requests wait for it; it happens within seconds.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
static HOLDING: AtomicBool = AtomicBool::new(false);

/// One paid request, counted until it's dropped (its answer kept, or it failed).
pub struct Paid(());

impl Drop for Paid {
    fn drop(&mut self) {
        let mut now = IN_FLIGHT.load(Ordering::Acquire);
        while let Err(seen) = IN_FLIGHT.compare_exchange_weak(
            now,
            now.saturating_sub(1),
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            now = seen;
        }
    }
}

/// A paid request about to go: held while a restart is under way (that wait ends when the process does).
pub async fn enter() -> Paid {
    loop {
        // A restart may begin between the first check and reservation. In
        // that case undo it before any request can leave the process.
        if !HOLDING.load(Ordering::SeqCst) {
            IN_FLIGHT.fetch_add(1, Ordering::SeqCst);
            let reservation = Paid(());
            if !HOLDING.load(Ordering::SeqCst) {
                return reservation;
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Requests sent and not yet saved.
pub fn count() -> usize {
    IN_FLIGHT.load(Ordering::SeqCst)
}

/// Before a restart: no new paid request goes out, and the ones in flight get up to `within` to answer and be saved.
/// Whether they all did. This wait ends when none is in flight or `within` has passed.
pub async fn settle(within: Duration) -> bool {
    HOLDING.store(true, Ordering::SeqCst);
    let until = Instant::now() + within;
    while count() > 0 {
        if Instant::now() >= until {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    true
}

/// Tests: back to no restart under way.
pub fn reset() {
    HOLDING.store(false, Ordering::Release);
}
