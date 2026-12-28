//! Serialize work on the same project or file. A caller holds a strong
//! reference while queued or working. The table owns no lock, so cancellation
//! and early returns need no special release path. Separate tables stay independent.
use parking_lot::Mutex;
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Weak,
};

type Async = tokio::sync::Mutex<()>;

#[derive(Debug, Default)]
pub(crate) struct KeyedLocks<K, L = Async>(Mutex<HashMap<K, Weak<L>>>);

impl<K: Eq + Hash, L: Default> KeyedLocks<K, L> {
    pub(crate) fn get(&self, key: impl Into<K>) -> Arc<L> {
        let key = key.into();
        let mut locks = self.0.lock();
        if let Some(live) = locks.get(&key).and_then(Weak::upgrade) {
            return live;
        }
        locks.retain(|_, lock| lock.strong_count() > 0);
        let live = Arc::new(L::default());
        locks.insert(key, Arc::downgrade(&live));
        live
    }
}

impl<K: Eq + Hash> KeyedLocks<K> {
    pub(crate) async fn lock(&self, key: impl Into<K>) -> tokio::sync::OwnedMutexGuard<()> {
        self.get(key).lock_owned().await
    }

    /// A conflicting action should be refused now, not queued for later.
    pub(crate) fn try_lock(&self, key: impl Into<K>) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        self.get(key).try_lock_owned().ok()
    }

    pub(crate) fn current(&self, key: &K) -> Option<Arc<Async>> {
        self.0.lock().get(key).and_then(Weak::upgrade)
    }
}

/// A blocking media worker waits for the current writer to leave or its own job to stop.
/// Recheck after waking so a cancellation during the wait cannot start another decode.
pub(crate) fn file_turn<'a>(
    gate: &'a Mutex<()>,
    cancel: Option<&AtomicBool>,
) -> Option<parking_lot::MutexGuard<'a, ()>> {
    let Some(cancel) = cancel else {
        return Some(gate.lock());
    };
    while !cancel.load(Ordering::Acquire) {
        if let Some(guard) = gate.try_lock_for(std::time::Duration::from_millis(200)) {
            return (!cancel.load(Ordering::Acquire)).then_some(guard);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancelled_file_workers_do_not_hold_up_the_next_attempt() {
        let gate = Mutex::new(());
        let stop = AtomicBool::new(false);
        let active = file_turn(&gate, None).unwrap();
        std::thread::scope(|s| {
            let worker = s.spawn(|| file_turn(&gate, Some(&stop)).is_none());
            stop.store(true, Ordering::Release);
            drop(active);
            assert!(worker.join().unwrap());
        });
        assert!(file_turn(&gate, Some(&stop)).is_none());
        stop.store(false, Ordering::Release);
        assert!(file_turn(&gate, Some(&stop)).is_some());
    }

    #[tokio::test]
    async fn waiting_and_cancellation_keep_the_same_lock_until_everyone_leaves() {
        let locks = KeyedLocks::<String>::default();
        let key = String::from("one");
        let first = locks.lock(&key).await;
        let waiter = locks.get(&key);
        let old = Arc::downgrade(&waiter);
        assert!(locks
            .current(&key)
            .is_some_and(|lock| lock.try_lock().is_err()));
        assert!(locks.get("other").try_lock().is_ok());
        assert!(locks.get(&key).try_lock().is_err());
        let mut cancelled = Box::pin(locks.lock(&key));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(std::future::Future::poll(cancelled.as_mut(), &mut context).is_pending());
        drop(cancelled);
        drop(first);
        assert!(Arc::ptr_eq(&waiter, &locks.get(&key)));
        let second = waiter.lock_owned().await;
        assert!(locks
            .current(&key)
            .is_some_and(|lock| lock.try_lock().is_err()));
        drop(second);
        assert!(locks.current(&key).is_none());
        assert!(old.upgrade().is_none());
        for i in 0..100 {
            drop(locks.get(i.to_string()));
        }
        assert_eq!(locks.0.lock().len(), 1);
    }
}
