//! Share the outbound line across uploads. The first three seconds of
//! buffering are not a speed sample. Background copies yield part slots
//! and bandwidth to a person watching or waiting for their footage.
use super::{CloudError, FILE_PARALLEL};
use crate::App;
use parking_lot::Mutex;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock, Weak,
    },
    time::{Duration, Instant},
};
use tokio::sync::Notify;

const WARM: Duration = Duration::from_secs(3);
const SPAN: Duration = Duration::from_secs(10);
const FORGET: Duration = Duration::from_secs(1800);

fn slots(bps: Option<u64>, behind: bool, waiting: bool) -> usize {
    if behind && waiting {
        return 1;
    }
    let count = bps.filter(|v| *v > 0).map_or(FILE_PARALLEL, |v| {
        usize::try_from(v / 4_000_000)
            .unwrap_or(FILE_PARALLEL)
            .clamp(1, FILE_PARALLEL)
    });
    if behind {
        (count / 2).max(1)
    } else {
        count
    }
}

#[derive(Default)]
struct State {
    active: usize,
    foreground: usize,
    measured: Option<(Instant, u64)>,
    started: Option<Instant>,
    sent: u64,
    next: Option<Instant>,
    busy: Option<(Instant, bool)>,
}

impl State {
    fn bps(&self, now: Instant) -> Option<u64> {
        self.measured
            .filter(|(at, _)| now.saturating_duration_since(*at) < FORGET)
            .map(|(_, speed)| speed)
    }
    fn observe(&mut self, now: Instant, bytes: u64, throttled: bool) {
        if throttled {
            self.started = None;
            self.sent = 0;
            return;
        }
        let since = now.saturating_duration_since(*self.started.get_or_insert(now));
        if since < WARM {
            return;
        }
        self.sent = self.sent.saturating_add(bytes);
        if since >= WARM + SPAN && self.sent >= 4 << 20 {
            let millis = u64::try_from((since - WARM).as_millis()).unwrap_or(u64::MAX);
            self.measured = Some((now, self.sent.saturating_mul(8000) / millis.max(1)));
            self.sent = 0;
            self.started = None;
        }
    }
}

#[derive(Default)]
pub(super) struct Pace {
    pub(super) app: OnceLock<Weak<App>>,
    state: Mutex<State>,
    released: Notify,
}
pub(super) struct Slot<'a>(&'a Pace, bool);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock();
        state.active = state.active.saturating_sub(1);
        if !self.1 {
            state.foreground = state.foreground.saturating_sub(1);
        }
        if state.active == 0 {
            state.started = None;
            state.sent = 0;
        }
        self.0.released.notify_waiters();
    }
}

impl Pace {
    fn waiting(&self) -> bool {
        let now = Instant::now();
        if let Some((_, busy)) = self
            .state
            .lock()
            .busy
            .filter(|(at, _)| at.elapsed() < Duration::from_secs(1))
        {
            return busy;
        }
        let busy = self.app.get().and_then(Weak::upgrade).is_some_and(|app| {
            !app.blocks.idle()
                || app.blocks.viewer_busy()
                || app.jobs.snapshot().iter().any(|j| {
                    j.state == crate::jobs::State::Running
                        && matches!(j.kind.as_str(), "footage" | "case" | "media" | "script")
                })
        });
        self.state.lock().busy = Some((now, busy));
        busy
    }
    pub(super) async fn slot(
        &self,
        behind: bool,
        stop: Option<&AtomicBool>,
        failed: &AtomicBool,
    ) -> Result<Slot<'_>, CloudError> {
        loop {
            if failed.load(Ordering::Acquire) || stop.is_some_and(|s| s.load(Ordering::Acquire)) {
                return Err(CloudError::Local("the upload was cancelled".into()));
            }
            let released = self.released.notified();
            let waiting = behind && self.waiting();
            {
                let mut state = self.state.lock();
                // Reserve a foreground opportunity on a slow link even while
                // the one allotted background part is still in flight.
                let wanted = slots(state.bps(Instant::now()), behind, waiting);
                if state.active < wanted
                    || (!behind && state.foreground == 0 && state.active < FILE_PARALLEL)
                {
                    state.active += 1;
                    if !behind {
                        state.foreground += 1;
                    }
                    return Ok(Slot(self, behind));
                }
            }
            tokio::select! {()=released=>{},()=tokio::time::sleep(Duration::from_millis(500))=>{}}
        }
    }
    pub(super) async fn before_chunk(&self, bytes: u64, behind: bool) {
        let wait = behind && self.waiting();
        let until = {
            let now = Instant::now();
            let mut state = self.state.lock();
            let wait = wait || (behind && state.foreground != 0);
            state.observe(now, bytes, wait);
            if !wait {
                return;
            }
            let limit = (state.bps(now).unwrap_or(8_000_000) / 2).max(256_000);
            let begin = state.next.unwrap_or(now).max(now);
            state.next =
                Some(begin + Duration::from_micros(bytes.saturating_mul(8_000_000) / limit));
            begin
        };
        tokio::time::sleep_until(until.into()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn a_slow_background_upload_cannot_block_the_first_foreground_request() {
        let pace = Pace::default();
        pace.state.lock().measured = Some((Instant::now(), 1_000_000));
        let failed = AtomicBool::new(false);
        let background = pace.slot(true, None, &failed).await.unwrap();
        let first =
            tokio::time::timeout(Duration::from_millis(100), pace.slot(false, None, &failed))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(pace.state.lock().active, 2);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), pace.slot(false, None, &failed))
                .await
                .is_err()
        );
        drop((first, background));
        assert_eq!(pace.state.lock().foreground, 0);
    }
    #[test]
    fn only_sustained_unthrottled_bytes_determine_the_next_part_count() {
        let mut line = State::default();
        let now = Instant::now();
        assert_eq!(slots(None, true, false), 4);
        line.observe(now, 100_000_000, false);
        line.observe(now + WARM + SPAN, 10_000_000, false);
        assert_eq!(slots(line.bps(now + WARM + SPAN), false, false), 2);
        assert_eq!(slots(line.bps(now + WARM + SPAN), true, false), 1);
        assert_eq!(slots(Some(100_000_000), true, true), 1);
        assert_eq!(slots(Some(100_000_000), false, true), 8);
        assert_eq!(line.bps(now + WARM + SPAN + FORGET), None);
    }
}
