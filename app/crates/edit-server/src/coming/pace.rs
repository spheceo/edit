//! Estimates for the work not already timed by the export and clean queues.
//! Watch windows run in parallel batches. Slowed clips share one slot across
//! projects, so a project's wait must include the queue ahead of it.

use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

#[derive(Default)]
pub(crate) struct Pace {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    watch: HashMap<String, Windows>,
    smoothing: HashMap<String, Instant>,
    typical_watch: Option<u64>,
    typical_smooth: Option<u64>,
}

struct Windows {
    started: Instant,
    total: u64,
    parallel: u64,
    done: u64,
    first: Option<Instant>,
}

fn ms(from: Instant, now: Instant) -> u64 {
    u64::try_from(now.saturating_duration_since(from).as_millis()).unwrap_or(u64::MAX)
}

fn measured(previous: u64, took: u64) -> u64 {
    if took <= 1000 {
        return previous;
    }
    (previous
        .saturating_mul(3)
        .saturating_add(took.saturating_mul(2))
        .saturating_add(2))
        / 5
}

pub(super) fn remaining(at: Instant, now: Instant, units: u64, left: u64) -> u64 {
    (ms(at, now).max(1).saturating_mul(left) / units.max(1)).max(1000)
}

impl Windows {
    fn left(&self, now: Instant, typical: u64) -> u64 {
        let left = self.total.saturating_sub(self.done);
        if let Some(at) = self.first.filter(|_| self.done > 1) {
            return remaining(at, now, self.done - 1, left);
        }
        let typical = left.div_ceil(self.parallel).saturating_mul(typical);
        typical
            .saturating_sub(if self.done == 0 {
                ms(self.started, now)
            } else {
                0
            })
            .max(15_000)
    }
}

pub(crate) struct Watch<'a>(&'a Pace, String);
impl Watch<'_> {
    pub(crate) fn step(&self) {
        if let Some(w) = self.0.state.lock().watch.get_mut(&self.1) {
            w.first.get_or_insert_with(Instant::now);
            w.done += 1;
        }
    }
}
impl Drop for Watch<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock();
        if let Some(w) = state.watch.remove(&self.1) {
            if w.done == w.total && w.total > 0 {
                let each = ms(w.started, Instant::now()) / w.total.div_ceil(w.parallel);
                state.typical_watch = Some(measured(state.typical_watch.unwrap_or(130_000), each));
            }
        }
    }
}

pub(crate) struct Smooth(Arc<Pace>, String, bool);
impl Smooth {
    pub(crate) fn finished(&mut self) {
        self.2 = true;
    }
}
impl Drop for Smooth {
    fn drop(&mut self) {
        let mut state = self.0.state.lock();
        if let Some(started) = state.smoothing.remove(&self.1).filter(|_| self.2) {
            let took = ms(started, Instant::now());
            state.typical_smooth = Some(measured(state.typical_smooth.unwrap_or(190_000), took));
        }
    }
}

impl Pace {
    pub(crate) fn watch(&self, project: &str, total: usize, parallel: usize) -> Watch<'_> {
        self.state.lock().watch.insert(
            project.into(),
            Windows {
                started: Instant::now(),
                total: total as u64,
                parallel: parallel.max(1) as u64,
                done: 0,
                first: None,
            },
        );
        Watch(self, project.into())
    }

    pub(crate) fn windows(&self, project: &str) -> Option<(u64, u64, u64)> {
        let state = self.state.lock();
        let w = state.watch.get(project)?;
        Some((
            w.done,
            w.total,
            w.left(Instant::now(), state.typical_watch.unwrap_or(130_000)),
        ))
    }

    pub(crate) fn smooth(self: &Arc<Self>, job: &str) -> Smooth {
        self.state
            .lock()
            .smoothing
            .insert(job.into(), Instant::now());
        Smooth(self.clone(), job.into(), false)
    }

    pub(crate) fn queue(&self, now: Instant) -> Option<u64> {
        let state = self.state.lock();
        let first = state.smoothing.values().min()?;
        let typical = state.typical_smooth.unwrap_or(190_000);
        let others = state.smoothing.len().saturating_sub(1) as u64;
        Some(
            typical
                .saturating_sub(ms(*first, now))
                .max(15_000)
                .saturating_add(others.saturating_mul(typical)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn windows_measure_rounds_then_actual_pace() {
        let at = Instant::now();
        let mut w = Windows {
            started: at,
            total: 30,
            parallel: 12,
            done: 0,
            first: None,
        };
        assert_eq!(w.left(at, 130_000), 390_000);
        w.first = Some(at + Duration::from_secs(10));
        w.done = 11;
        assert_eq!(w.left(at + Duration::from_secs(30), 130_000), 38_000);
        assert_eq!(measured(130_000, 30_000), 90_000);
        assert_eq!(remaining(at, at + Duration::from_secs(20), 20, 70), 70_000);
    }

    #[test]
    fn smoothing_counts_the_shared_queue_and_cancel_does_not_teach() {
        let pace = Arc::new(Pace::default());
        let _first = pace.smooth("one");
        let _second = pace.smooth("two");
        let other = pace.smooth("other-project");
        let start = *pace.state.lock().smoothing.values().min().unwrap();
        assert_eq!(pace.queue(start + Duration::from_secs(40)), Some(530_000));
        drop(other);
        assert_eq!(pace.queue(start + Duration::from_secs(40)), Some(340_000));
    }
}
