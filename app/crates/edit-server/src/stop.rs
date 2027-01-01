//! A worker can read its flag from blocking code and async callers can wait
//! without polling. The flag only changes in one direction.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use tokio::sync::Notify;

use crate::App;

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

/// Who ended a turn: said in its chat, and in the log. A turn that only said "Stopped." left no telling a click on Stop
/// from a connected assistant's (Jan 1: two turns in a row, each ended two seconds in).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum By {
    /// The person, on Edit's own page on this computer.
    Here,
    /// The person, from elsewhere.
    Website,
    /// Someone else let in to this computer.
    Guest(String),
    /// A connected assistant of the person's, by its name.
    Bot(String),
    /// `edit stop` or `edit jobs cancel`.
    Command,
    /// Edit itself.
    Edit,
}

impl By {
    fn of(app: &App, parts: &Parts) -> Self {
        let Some(caller) = parts.extensions.get::<crate::tunnel::Caller>() else {
            let command = parts
                .uri
                .query()
                .is_some_and(|query| query.split('&').any(|one| one == "from=command"));
            return if command { Self::Command } else { Self::Here };
        };
        if let Some(bot) = &caller.bot {
            return Self::Bot(bot.name.trim().to_owned());
        }
        match app.accounts.person() {
            Some(person) if person.sub == caller.sub => Self::Website,
            _ => Self::Guest(caller.name.clone().unwrap_or_else(|| "an admin".to_owned())),
        }
    }

    /// As the chat says it.
    pub fn words(&self) -> String {
        match self {
            Self::Here | Self::Website => "Stopped by you.".to_owned(),
            Self::Guest(name) => format!("Stopped by {name}."),
            Self::Bot(name) if name.is_empty() => "Stopped by your connected assistant.".to_owned(),
            Self::Bot(name) => format!("Stopped by {name}, your connected assistant."),
            Self::Command => "Stopped by the edit command.".to_owned(),
            Self::Edit => "Stopped.".to_owned(),
        }
    }

    /// As the log says it: where it came from, nobody named.
    pub(crate) fn from(&self) -> &'static str {
        match self {
            Self::Here => "Stop on this computer",
            Self::Website => "Stop on the website",
            Self::Guest(_) => "Stop by an admin",
            Self::Bot(_) => "a connected assistant",
            Self::Command => "the edit command",
            Self::Edit => "Edit itself",
        }
    }
}

impl FromRequestParts<Arc<App>> for By {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        app: &Arc<App>,
    ) -> Result<Self, Self::Rejection> {
        Ok(Self::of(app, parts))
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
