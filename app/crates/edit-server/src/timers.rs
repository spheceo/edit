//! A newer render request or retry replaces only the timer for the same file or project.
//! Aborting a task can race its final wake, so it must still own its entry to start work.
use parking_lot::Mutex;
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::{AbortHandle, Id};

impl crate::App {
    /// Wait for the requested time without keeping an old server alive.
    pub(crate) fn after<F>(
        self: &Arc<Self>,
        delay: Duration,
        work: impl FnOnce(Arc<Self>) -> F + Send + 'static,
    ) where
        F: Future<Output = ()> + Send + 'static,
    {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            if let Some(app) = weak.upgrade() {
                work(app).await;
            }
        });
    }

    /// Complete one check before scheduling the next. None ends the loop.
    /// Only the check owns the app, so a sleeping task cannot prevent shutdown.
    pub(crate) fn repeat<F>(
        self: &Arc<Self>,
        first: Duration,
        check: impl Fn(Arc<Self>) -> F + Send + 'static,
    ) where
        F: Future<Output = Option<Duration>> + Send + 'static,
    {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            if !first.is_zero() {
                tokio::time::sleep(first).await;
            }
            while let Some(app) = weak.upgrade() {
                let Some(delay) = check(app).await else {
                    return;
                };
                tokio::time::sleep(delay).await;
            }
        });
    }
}

#[derive(Default)]
struct Pending {
    tasks: HashMap<String, AbortHandle>,
    stopped: bool,
}

#[derive(Default)]
pub(crate) struct Timers(Mutex<Pending>);

impl Timers {
    pub(crate) fn replace(
        self: &Arc<Self>,
        runtime: &tokio::runtime::Handle,
        key: &str,
        delay: Duration,
        work: impl Future<Output = ()> + Send + 'static,
    ) {
        let mut pending = self.0.lock();
        if pending.stopped {
            return;
        }
        let timers = Arc::downgrade(self);
        let name = key.to_owned();
        // Register before the task can take the entry, even when the delay is zero.
        let task = runtime.spawn(async move {
            tokio::time::sleep(delay).await;
            if timers
                .upgrade()
                .is_some_and(|timers| timers.take(&name, tokio::task::id()))
            {
                work.await;
            }
        });
        if let Some(previous) = pending.tasks.insert(key.to_owned(), task.abort_handle()) {
            previous.abort();
        }
    }

    fn take(&self, key: &str, id: Id) -> bool {
        let mut pending = self.0.lock();
        if pending.tasks.get(key).is_none_or(|task| task.id() != id) {
            return false;
        }
        pending.tasks.remove(key);
        true
    }

    pub(crate) fn pending(&self, key: &str) -> bool {
        self.0.lock().tasks.contains_key(key)
    }

    pub(crate) fn stopped(&self) -> bool {
        self.0.lock().stopped
    }

    pub(crate) fn cancel(&self, key: &str) {
        if let Some(task) = self.0.lock().tasks.remove(key) {
            task.abort();
        }
    }

    pub(crate) fn stop(&self) {
        let mut pending = self.0.lock();
        pending.stopped = true;
        for (_, task) in pending.tasks.drain() {
            task.abort();
        }
    }
}
impl Drop for Timers {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_late_task_cannot_take_the_replacement_and_shutdown_rejects_new_work() {
        let timers = Arc::new(Timers::default());
        let rt = tokio::runtime::Handle::current();
        let delay = Duration::from_secs(60);
        let (send, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let record = |value| {
            let send = send.clone();
            async move {
                let _ = send.send(value);
            }
        };
        timers.replace(&rt, "A", delay, record(1));
        let stale = timers.0.lock().tasks["A"].id();
        timers.replace(&rt, "A", Duration::ZERO, record(2));
        assert!(!timers.take("A", stale));
        assert!(timers.pending("A"));
        timers.replace(&rt, "B", delay, record(3));
        timers.cancel("B");
        let next = tokio::time::timeout(Duration::from_secs(2), seen.recv())
            .await
            .unwrap();
        assert_eq!(next, Some(2));
        assert!(timers.0.lock().tasks.is_empty());
        timers.replace(&rt, "C", delay, record(4));
        timers.stop();
        timers.replace(&rt, "A", Duration::ZERO, record(5));
        drop(send);
        assert!(timers.0.lock().tasks.is_empty());
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), seen.recv())
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn delayed_and_repeating_work_release_the_app_between_checks() {
        let home = tempfile::tempdir().unwrap();
        let app = crate::App::open(&crate::Config::new(home.path())).unwrap();
        let weak = Arc::downgrade(&app);
        let delay = Duration::from_secs(3600);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        app.after(delay, async |_| panic!("the old server restarted"));
        app.repeat(Duration::ZERO, move |app| {
            let _ = tx.send(app.store.home().to_owned());
            std::future::ready(Some(delay))
        });
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap(),
            // As the store names it: a Mac's temporary folder is behind a link (/var is /private/var).
            home.path().canonicalize().unwrap()
        );
        drop(app);
        assert!(weak.upgrade().is_none());
    }

    #[tokio::test]
    async fn a_check_can_change_the_delay_and_then_finish() {
        let home = tempfile::tempdir().unwrap();
        let app = crate::App::open(&crate::Config::new(home.path())).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let count = std::sync::atomic::AtomicUsize::new(0);
        app.repeat(Duration::ZERO, move |_| {
            let n = count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let _ = tx.send(n);
            std::future::ready((n == 0).then_some(Duration::from_millis(1)))
        });
        let received = async { [rx.recv().await, rx.recv().await, rx.recv().await] };
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), received)
                .await
                .unwrap(),
            [Some(0), Some(1), None]
        );
    }
}
