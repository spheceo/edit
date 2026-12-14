//! The machine-wide budget for browser trees Edit starts (browser_slots.ts, #94): effect looks and renders, maps and
//! evidence pages each take one lease here first. A lease ends only as its browser's own process ends (the page that
//! holds it gives it back as its process goes), so a crashed or orphaned child can never keep the budget.
//!
//! The budget follows the machine: two on an 8 GB laptop, four on 16 GB, six on 32 GB, eight at most; cores bound it
//! the same way. Extras wait, first come first served, and the wait says which browsers it ends behind. A render's
//! pages past its first are spares (`try_take`), opened only on a free lease, so a render never waits on its own
//! pages; and a wait asks whoever keeps idle browsers warm (`when_waited`: effects' looks) to close them now.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Condvar, Mutex};

/// The most browser trees this machine runs at once, by its memory and cores.
pub fn budget_for(cores: usize, memory_bytes: u64) -> usize {
    const GB: u64 = 1 << 30;
    let by_memory = match memory_bytes {
        bytes if bytes < 12 * GB => 2,
        bytes if bytes < 24 * GB => 4,
        bytes if bytes < 48 * GB => 6,
        _ => 8,
    };
    let by_cores = match cores {
        0..=8 => 2,
        9..=16 => 4,
        17..=32 => 6,
        _ => 8,
    };
    by_memory.min(by_cores).clamp(2, 8)
}

/// This machine's memory, in bytes (0 when it can't be told).
pub fn total_memory() -> u64 {
    #[cfg(target_os = "linux")]
    {
        let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
        meminfo
            .lines()
            .find_map(|line| line.strip_prefix("MemTotal:"))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|kb| kb.parse::<u64>().ok())
            .map_or(0, |kb| kb * 1024)
    }
    #[cfg(target_os = "macos")]
    {
        crate::process::output_of(
            &["/usr/sbin/sysctl", "-n", "hw.memsize"],
            Duration::from_secs(5),
        )
        .and_then(|text| text.trim().parse::<u64>().ok())
        .unwrap_or(0)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        0
    }
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(2, std::num::NonZero::get)
}

type Reclaimer = Box<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct State {
    next: u64,
    active: HashMap<u64, (String, u64)>,
    /// Tickets waiting, first first; a granted one is moved to `active` under its own number.
    waiting: VecDeque<(u64, String, u64)>,
    stopped: bool,
}

/// The budget, shared by every browser Edit starts.
pub struct Slots {
    state: Mutex<State>,
    turned: Condvar,
    capacity: Mutex<Option<usize>>,
    reclaimers: Mutex<Vec<Reclaimer>>,
}

impl Default for Slots {
    fn default() -> Self {
        Self {
            state: Mutex::new(State::default()),
            turned: Condvar::new(),
            capacity: Mutex::new(None),
            reclaimers: Mutex::new(Vec::new()),
        }
    }
}

/// One browser tree's lease: given back when dropped.
pub struct Lease {
    id: u64,
    pub what: String,
    slots: Arc<Slots>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut state = self.slots.state.lock();
        state.active.remove(&self.id);
        self.slots.pump(&mut state);
        drop(state);
        self.slots.turned.notify_all();
    }
}

impl Slots {
    /// The budget here (`set_capacity` in tests).
    pub fn capacity(&self) -> usize {
        let mut known = self.capacity.lock();
        *known.get_or_insert_with(|| budget_for(cores(), total_memory()))
    }

    pub fn set_capacity(&self, capacity: usize) {
        *self.capacity.lock() = Some(capacity.max(1));
        let mut state = self.state.lock();
        self.pump(&mut state);
        drop(state);
        self.turned.notify_all();
    }

    /// `close` closes idle browsers its owner keeps warm; called whenever something has to wait for a lease.
    pub fn when_waited(&self, close: impl Fn() + Send + Sync + 'static) {
        self.reclaimers.lock().push(Box::new(close));
    }

    fn pump(&self, state: &mut State) {
        let capacity = self.capacity();
        while state.active.len() < capacity {
            let Some((ticket, what, _)) = state.waiting.pop_front() else {
                break;
            };
            state.active.insert(ticket, (what, crate::files::now_ms()));
        }
    }

    /// What the budget holds now, in a line: "2 of 4 in use: an effect's look, a render".
    pub fn words(&self) -> String {
        let state = self.state.lock();
        let labels: Vec<&str> = state
            .active
            .values()
            .take(3)
            .map(|one| one.0.as_str())
            .collect();
        let more = state.active.len().saturating_sub(labels.len());
        let mut line = format!("{} of {} in use", state.active.len(), self.capacity());
        if !labels.is_empty() {
            line.push_str(&format!(": {}", labels.join(", ")));
        }
        if more > 0 {
            line.push_str(&format!(", and {more} more"));
        }
        line
    }

    /// A lease for one browser tree (blocking). When the budget is full this answers as one of the browsers in use
    /// ends, in the order asked; `Err` only when the server is stopping.
    pub fn take(self: &Arc<Self>, what: &str) -> Result<Lease, String> {
        let capacity = self.capacity();
        let mut state = self.state.lock();
        if state.stopped {
            return Err(format!("{what}: Edit is stopping"));
        }
        state.next += 1;
        let ticket = state.next;
        if state.active.len() < capacity && state.waiting.is_empty() {
            state
                .active
                .insert(ticket, (what.to_owned(), crate::files::now_ms()));
            return Ok(self.lease(ticket, what));
        }
        state
            .waiting
            .push_back((ticket, what.to_owned(), crate::files::now_ms()));
        drop(state);
        crate::diag::info(
            "browsers",
            &format!("{what} waits on the machine's browser budget ({}); it starts as one of those browsers ends", self.words()),
        );
        self.reclaim();
        let mut state = self.state.lock();
        loop {
            if state.active.contains_key(&ticket) {
                return Ok(self.lease(ticket, what));
            }
            if state.stopped {
                state.waiting.retain(|one| one.0 != ticket);
                return Err(format!("{what}: Edit is stopping"));
            }
            // Woken by a lease given back (or the stop); the timeout only looks again.
            self.turned.wait_for(&mut state, Duration::from_secs(1));
        }
    }

    /// A lease only when one is free now (a render's extra page).
    pub fn try_take(self: &Arc<Self>, what: &str) -> Option<Lease> {
        let capacity = self.capacity();
        let mut state = self.state.lock();
        if state.stopped || state.active.len() >= capacity || !state.waiting.is_empty() {
            return None;
        }
        state.next += 1;
        let ticket = state.next;
        state
            .active
            .insert(ticket, (what.to_owned(), crate::files::now_ms()));
        Some(self.lease(ticket, what))
    }

    fn lease(self: &Arc<Self>, id: u64, what: &str) -> Lease {
        Lease {
            id,
            what: what.to_owned(),
            slots: Arc::clone(self),
        }
    }

    fn reclaim(&self) {
        for close in self.reclaimers.lock().iter() {
            close();
        }
    }

    /// Leases held and waits now: (in use, waiting).
    pub fn usage(&self) -> (usize, usize) {
        let state = self.state.lock();
        (state.active.len(), state.waiting.len())
    }

    /// The server is stopping: every wait ends, and none starts.
    pub fn stop(&self) {
        self.state.lock().stopped = true;
        self.turned.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_budget_follows_the_machine() {
        const GB: u64 = 1 << 30;
        assert_eq!(budget_for(8, 8 * GB), 2);
        assert_eq!(budget_for(12, 16 * GB), 4);
        assert_eq!(budget_for(32, 32 * GB), 6);
        assert_eq!(budget_for(64, 128 * GB), 8);
        assert_eq!(budget_for(4, 128 * GB), 2);
    }

    #[test]
    fn leases_wait_in_order_and_come_back_on_drop() {
        let slots = Arc::new(Slots::default());
        slots.set_capacity(1);
        let first = slots.take("first").map_err(|error| error.to_string());
        assert!(first.is_ok());
        assert!(slots.try_take("spare").is_none());
        let waiting = Arc::clone(&slots);
        let second = std::thread::spawn(move || waiting.take("second").is_ok());
        while slots.usage().1 == 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(first);
        assert!(second.join().unwrap_or(false));
        assert_eq!(slots.usage(), (0, 0));
    }
}
