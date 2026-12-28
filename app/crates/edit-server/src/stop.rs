//! A worker can read its flag from blocking code and async callers can wait
//! without polling. The flag only changes in one direction.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

#[derive(Clone, Debug, Default)]
pub struct Stop {
    flag: Arc<AtomicBool>,
    wake: Arc<Notify>,
}

impl Stop {
    pub fn stop(&self) {
        self.flag.store(true, Ordering::Release);
        self.wake.notify_waiters();
    }

    pub(crate) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.flag, &other.flag)
    }

    pub fn stopped(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }

    /// Read-only cancellation for blocking workers. Signal with stop(), never through this flag.
    pub(crate) fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.flag)
    }

    pub(crate) fn check(&self) -> Result<(), String> {
        crate::reject_if(self.stopped(), "Stopped.")
    }

    pub async fn wait(&self) {
        // notify_waiters reaches a Notified created before the signal even
        // if it has not been polled yet. The flag covers all earlier stops.
        let stopped = self.wake.notified();
        if !self.stopped() {
            stopped.await;
        }
    }

    pub async fn rest(&self, ms: u64) -> Result<(), String> {
        tokio::select! {
            biased;
            () = self.wait() => Err("Stopped.".to_owned()),
            () = tokio::time::sleep(Duration::from_millis(ms)) => Ok(()),
        }
    }
}

/// End a blocking operation when its caller goes away, including on task abort.
pub(crate) struct CancelOnDrop(Option<Arc<AtomicBool>>);

impl CancelOnDrop {
    pub fn new(flag: Arc<AtomicBool>) -> Self {
        Self(Some(flag))
    }

    pub fn pair() -> (Self, Arc<AtomicBool>) {
        let flag = Arc::default();
        (Self::new(Arc::clone(&flag)), flag)
    }

    pub fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(flag) = self.0.take() {
            flag.store(true, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_stop_reaches_the_worker_and_all_waiters_including_late_ones() {
        let stop = Stop::default();
        let worker = stop.flag();
        let other = stop.clone();
        let first = stop.wait();
        let second = other.wait();
        tokio::pin!(first, second);
        tokio::select! {
            biased;
            () = &mut first => panic!("not stopped"),
            () = &mut second => panic!("not stopped"),
            () = std::future::ready(()) => {}
        }
        assert!(!worker.load(Ordering::Acquire));
        other.stop();
        assert!(worker.load(Ordering::Acquire));
        tokio::time::timeout(Duration::from_secs(1), async {
            tokio::join!(first, second, stop.wait());
            assert_eq!(stop.rest(0).await, Err("Stopped.".to_owned()));
        })
        .await
        .expect("early and late waiters should all finish");
    }

    #[tokio::test]
    async fn abort_stops_the_worker_but_a_completed_request_can_release_it() {
        let (guard, flag) = CancelOnDrop::pair();
        let task = tokio::spawn(async move {
            let _guard = guard;
            std::future::pending::<()>().await;
        });
        task.abort();
        assert!(matches!(task.await, Err(error) if error.is_cancelled()));
        assert!(flag.load(Ordering::Acquire));
        let (guard, flag) = CancelOnDrop::pair();
        guard.disarm();
        assert!(!flag.load(Ordering::Acquire));
    }
}
