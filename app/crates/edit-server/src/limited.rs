//! A bounded group of independent operations. A fast lane takes the next
//! input without waiting for a slow earlier item. Results keep input order,
//! including failures. Dropping the group also drops all unfinished work.
use futures_util::{stream, StreamExt};
use std::future::Future;

pub(crate) async fn ordered<F: Future>(work: Vec<F>, limit: usize) -> Vec<F::Output> {
    let mut results = stream::iter(work.into_iter().enumerate())
        .map(|(n, task)| async move { (n, task.await) })
        .buffer_unordered(limit.max(1))
        .collect::<Vec<_>>()
        .await;
    results.sort_unstable_by_key(|(n, _)| *n);
    results.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };
    #[tokio::test]
    async fn fast_lanes_keep_moving_and_errors_stay_in_input_order() {
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let reached = tokio::sync::Notify::new();
        let work = (0..6)
            .map(|n| {
                let (active, peak, reached) = (&active, &peak, &reached);
                async move {
                    let count = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(count, Ordering::SeqCst);
                    if n == 0 {
                        reached.notified().await;
                    }
                    if n == 5 {
                        reached.notify_one();
                    }
                    active.fetch_sub(1, Ordering::SeqCst);
                    if n == 2 {
                        Err(n)
                    } else {
                        Ok(n)
                    }
                }
            })
            .collect();
        let results = tokio::time::timeout(Duration::from_secs(2), ordered(work, 2))
            .await
            .unwrap();
        assert_eq!(results, [Ok(0), Ok(1), Err(2), Ok(3), Ok(4), Ok(5)]);
        assert_eq!(peak.load(Ordering::SeqCst), 2);
    }
}
