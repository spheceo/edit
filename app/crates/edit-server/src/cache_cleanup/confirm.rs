//! Original eviction reuses exact-size confirmations for six hours. Only
//! this pass's bounded batch goes to R2, with unseen keys ahead of retries.
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::time::{Duration, Instant};

use futures_util::{stream, StreamExt};
use parking_lot::Mutex;

use crate::ledger::Entry;

pub(super) const MOST: usize = 32;
pub(super) const WAIT: Duration = Duration::from_secs(2);
/// Someone asked, and waits: a whole library's originals, within reason.
pub(super) const BY_HAND_MOST: usize = 1024;
pub(super) const BY_HAND_WAIT: Duration = Duration::from_secs(20);
const IN_FLIGHT: usize = 16;
const HEAD_WAIT: Duration = Duration::from_secs(1);
const HELD_FOR: Duration = Duration::from_secs(6 * 3600);
const RETRY_AFTER_MS: u64 = 3_600_000;

#[derive(Default)]
pub(crate) struct Originals {
    // Positive answers are keyed by the immutable object key and its size.
    held: Mutex<HashMap<String, (u64, Instant)>>,
    asked: Mutex<HashMap<String, u64>>,
}

impl Originals {
    pub(crate) fn note(&self, key: &str, size: Option<u64>) {
        let mut held = self.held.lock();
        if let Some(size) = size.filter(|size| *size > 0) {
            held.insert(key.to_owned(), (size, Instant::now()));
        } else {
            held.remove(key);
        }
    }

    pub(super) fn knows(&self, key: &str, bytes: u64) -> bool {
        self.held.lock().get(key).is_some_and(|&(size, at)| {
            super::whole_copy(bytes, Some(size)) && at.elapsed() < HELD_FOR
        })
    }

    pub(super) fn prune(&self, now: u64) {
        self.held
            .lock()
            .retain(|_, (_, at)| at.elapsed() < HELD_FOR);
        self.asked
            .lock()
            .retain(|_, at| now.saturating_sub(*at) < super::LET_GO_MS);
    }

    pub(super) fn select<'a>(
        &self,
        candidates: &'a [(&Entry, String)],
        evict: &HashSet<String>,
        manual: bool,
        now: u64,
        most: usize,
    ) -> Vec<&'a str> {
        let asked = self.asked.lock();
        let mut ranked: Vec<_> = candidates
            .iter()
            .filter(|(entry, key)| {
                entry.bytes > 0
                    && !self.knows(key, entry.bytes)
                    && (manual
                        || asked
                            .get(key)
                            .is_none_or(|at| now.saturating_sub(*at) >= RETRY_AFTER_MS))
            })
            .collect();
        ranked.sort_by_key(|(entry, key)| {
            (
                !entry.owners.iter().any(|owner| evict.contains(owner)),
                asked.get(key).copied(),
                entry.at,
            )
        });
        let mut distinct = HashSet::new();
        ranked
            .into_iter()
            .map(|(_, key)| key.as_str())
            .filter(|key| distinct.insert(*key))
            .take(most)
            .collect()
    }

    pub(super) async fn check<'a, F, Fut>(
        &self,
        keys: &[&'a str],
        now: u64,
        wait: Duration,
        head: F,
    ) where
        F: Fn(&'a str) -> Fut,
        Fut: Future<Output = ()>,
    {
        let answers = stream::iter(keys.iter().copied().map(|key| {
            let head = &head;
            async move {
                self.asked.lock().insert(key.to_owned(), now);
                // Whichever comes first: the object size or this HEAD's deadline.
                let _ = tokio::time::timeout(HEAD_WAIT, head(key)).await;
            }
        }))
        .buffer_unordered(IN_FLIGHT)
        .collect::<()>();
        // Finish when the batch answers or the pass's remaining HEAD time runs out.
        let _ = tokio::time::timeout(wait, answers).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn five_hundred_slow_keys_share_the_cap_and_timeout_and_take_turns() {
        let originals = Originals::default();
        let candidates: Vec<_> = (0..500)
            .map(|n| {
                (
                    Entry {
                        bytes: 1,
                        at: n,
                        file: (0, n),
                        room: (0, n),
                        disk: 0,
                        kind: crate::ledger::Kind::Original,
                        owners: Vec::new(),
                        project: None,
                        evictable: true,
                        path: format!("originals/{n}"),
                    },
                    format!("edit/originals/{n}"),
                )
            })
            .collect();
        let candidates: Vec<_> = candidates
            .iter()
            .map(|(entry, key)| (entry, key.clone()))
            .collect();
        let evict = HashSet::new();
        let batch = originals.select(&candidates, &evict, false, 10, MOST);
        assert_eq!(batch.len(), MOST);
        let calls = Mutex::new(Vec::new());
        let began = Instant::now();
        originals
            .check(&batch, 10, WAIT, |key| {
                calls.lock().push(key);
                std::future::pending()
            })
            .await;
        assert!((1..=MOST).contains(&calls.lock().len()));
        assert!(began.elapsed() < WAIT + Duration::from_secs(1));
        let next = originals.select(&candidates, &evict, true, 11, MOST);
        assert!(next.iter().all(|key| !calls.lock().contains(key)));
    }

    #[test]
    fn matching_sizes_are_reused_until_expiry() {
        let originals = Originals::default();
        let key = "edit/originals/x";
        originals.note(key, Some(12));
        assert!(originals.knows(key, 12));
        assert!(!originals.knows(key, 13));
        originals.held.lock().get_mut(key).unwrap().1 = Instant::now() - HELD_FOR;
        assert!(!originals.knows(key, 12));
        originals.prune(1);
        assert!(originals.held.lock().is_empty());
    }
}
