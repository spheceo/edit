//! A shared pause for low-priority polls while the relay or R2 is unreachable.
//! Only poll loops ask for a round. All requests, including foreground work,
//! tell us the outcome. An HTTP error still means the destination answers.
use crate::{diag, events::Severity, App};
use parking_lot::Mutex;
use std::{
    sync::{Arc, OnceLock, Weak},
    time::{Duration, Instant},
};

const FIRST: Duration = Duration::from_secs(15);
const MAX: Duration = Duration::from_secs(5 * 60);
const FAILURES: u64 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Destination {
    Relay,
    R2,
}
impl Destination {
    fn name(self) -> &'static str {
        match self {
            Self::Relay => "Edit's relay",
            Self::R2 => "R2",
        }
    }
}

fn jitter(wait: Duration) -> Duration {
    let mut byte = [0u8; 1];
    if getrandom::fill(&mut byte).is_err() {
        return wait;
    }
    let [n] = byte;
    wait.mul_f64(0.8 + 0.4 * f64::from(n) / 255.)
}

struct Pause {
    since: Instant,
    wait: Duration,
    due: Instant,
    probing: bool,
    skipped: u64,
}
#[derive(Default)]
struct Health {
    failures: u64,
    generation: u64,
    pause: Option<Pause>,
}
impl Health {
    fn failed(&mut self, now: Instant) -> bool {
        self.failures = self.failures.saturating_add(1);
        if self.failures < FAILURES || self.pause.is_some() {
            return false;
        }
        self.generation = self.generation.wrapping_add(1);
        self.pause = Some(Pause {
            since: now,
            wait: FIRST,
            due: now + jitter(FIRST),
            probing: false,
            skipped: 0,
        });
        true
    }
    fn answered(&mut self) -> Option<Pause> {
        self.failures = 0;
        self.pause.take()
    }
    fn blocked(&self, now: Instant) -> bool {
        self.pause
            .as_ref()
            .is_some_and(|p| p.probing || p.due > now)
    }
}

#[derive(Default)]
struct Healths {
    relay: Health,
    r2: Health,
}
impl Healths {
    fn of(&mut self, to: Destination) -> &mut Health {
        match to {
            Destination::Relay => &mut self.relay,
            Destination::R2 => &mut self.r2,
        }
    }
}

#[derive(Default)]
pub(crate) struct Outages {
    state: Mutex<Healths>,
    server: OnceLock<(Weak<App>, tokio::runtime::Handle)>,
}

pub(crate) fn attach(app: &Arc<App>) {
    let _ = app
        .relay
        .outages
        .server
        .set((Arc::downgrade(app), tokio::runtime::Handle::current()));
}

impl Outages {
    pub(crate) fn down(&self, to: Destination) -> bool {
        self.state.lock().of(to).pause.is_some()
    }

    pub(crate) fn failed(&self, to: Destination, why: &str) {
        let generation = {
            let mut state = self.state.lock();
            let health = state.of(to);
            if !health.failed(Instant::now()) {
                return;
            }
            health.generation
        };
        let reason: String = diag::scrub(why).chars().take(300).collect();
        let text = format!(
            "{} unreachable: background checks paused ({reason})",
            to.name()
        );
        diag::warn("cloud", &text);
        let Some((weak, handle)) = self.server.get() else {
            return;
        };
        let Some(app) = weak.upgrade() else { return };
        publish(&app, to, &text, Severity::Warn);
        // One small relay health check between the more expensive probes.
        // Failure is already counted by Relay::health. Don't log it again.
        if to == Destination::Relay {
            let weak = weak.clone();
            handle.spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    let Some(app) = weak.upgrade() else { return };
                    {
                        let state = app.relay.outages.state.lock();
                        if state.relay.generation != generation || state.relay.pause.is_none() {
                            return;
                        }
                    }
                    let _ = app.relay.health(Duration::from_millis(2500)).await;
                }
            });
        }
    }

    pub(crate) fn answered(&self, to: Destination) {
        let Some(previous) = self.state.lock().of(to).answered() else {
            return;
        };
        let elapsed = diag::human(previous.since.elapsed().as_secs_f64() * 1000.);
        let text = format!(
            "{} reachable again after {elapsed}: background checks resumed ({} skipped meanwhile)",
            to.name(),
            previous.skipped
        );
        diag::info("cloud", &text);
        let Some((weak, handle)) = self.server.get() else {
            return;
        };
        let Some(app) = weak.upgrade() else { return };
        publish(&app, to, &text, Severity::Info);
        let jobs = app.jobs.shared();
        handle.spawn(async move {
            // What resumes asks over new connections, not ones that died in the outage.
            crate::network::renew(&app).await;
            crate::cloud_media::previews_reconnected(&app);
            let _ = tokio::task::spawn_blocking(move || {
                jobs.wake_passing(&format!("{} answers again", to.name()));
            })
            .await;
        });
    }

    pub(crate) fn relay_poll(&self) -> Option<Round<'_>> {
        self.begin(&[Destination::Relay], Instant::now())
    }
    pub(crate) fn transfer_poll(&self) -> Option<Round<'_>> {
        self.begin(&[Destination::Relay, Destination::R2], Instant::now())
    }
    fn begin<'a>(&'a self, to: &'static [Destination], now: Instant) -> Option<Round<'a>> {
        let mut state = self.state.lock();
        if to.iter().any(|&dest| state.of(dest).blocked(now)) {
            for &dest in to {
                if let Some(p) = &mut state.of(dest).pause {
                    p.skipped = p.skipped.saturating_add(1);
                }
            }
            return None;
        }
        let mut probes = Vec::new();
        for &dest in to {
            let health = state.of(dest);
            if let Some(p) = &mut health.pause {
                p.probing = true;
                probes.push((dest, health.generation, health.failures));
            }
        }
        Some(Round {
            outages: self,
            to,
            probes,
        })
    }
}

fn publish(app: &App, to: Destination, text: &str, severity: Severity) {
    let destination = if to == Destination::Relay {
        "relay"
    } else {
        "r2"
    };
    app.feed.publish(
        "cloud",
        text,
        None,
        severity,
        Some(serde_json::json!({"destination":destination})),
    );
}

/// A probe permit lives across the entire round. Drop also runs when a task
/// is cancelled. The generation distinguishes an older probe from a new outage.
#[must_use]
pub(crate) struct Round<'a> {
    outages: &'a Outages,
    to: &'static [Destination],
    probes: Vec<(Destination, u64, u64)>,
}
impl Round<'_> {
    pub(crate) fn quiet(&self, why: &str) -> bool {
        self.to.iter().any(|&dest| {
            self.outages.down(dest)
                && match dest {
                    Destination::Relay => {
                        why.contains(crate::relay::UNREACHABLE)
                            || why.contains("Edit's cloud can't be reached")
                    }
                    Destination::R2 => why.contains("could not reach R2") || why.contains("(000):"),
                }
        })
    }
}
impl Drop for Round<'_> {
    fn drop(&mut self) {
        if self.probes.is_empty() {
            return;
        }
        let mut state = self.outages.state.lock();
        for &(dest, generation, before) in &self.probes {
            let health = state.of(dest);
            if health.generation != generation {
                continue;
            }
            let Some(p) = &mut health.pause else { continue };
            p.probing = false;
            // Nothing in the round reached this destination. Leave it due.
            if health.failures > before {
                p.wait = (p.wait * 2).min(MAX);
                p.due = Instant::now() + jitter(p.wait);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Destination::*, *};

    fn pause(outages: &Outages, dest: Destination) {
        for _ in 0..FAILURES {
            outages.failed(dest, "offline fixture");
        }
    }

    #[test]
    fn one_probe_across_pollers_then_back_off_until_any_answer() {
        let outages = Outages::default();
        outages.failed(Relay, "offline");
        outages.failed(Relay, "offline");
        assert!(outages.relay_poll().is_some());
        outages.answered(Relay);
        outages.failed(Relay, "offline");
        assert!(outages.relay_poll().is_some());
        pause(&outages, Relay);
        assert!(outages.relay_poll().is_none());
        assert!(outages.transfer_poll().is_none());
        for expected in [30, 60, 120, 240, 300, 300] {
            let later = Instant::now() + MAX * 2;
            let round = outages.begin(&[Relay, R2], later).unwrap();
            assert!(outages.begin(&[Relay], later).is_none());
            assert!(round.quiet(crate::relay::UNREACHABLE));
            assert!(!round.quiet("over the daily limit (429)"));
            outages.failed(Relay, "offline");
            drop(round);
            let state = outages.state.lock();
            let p = state.relay.pause.as_ref().unwrap();
            assert_eq!(p.wait, Duration::from_secs(expected));
            assert!(!p.probing);
        }
        // A foreground request that receives any HTTP response clears the pause.
        outages.answered(Relay);
        assert!(outages.transfer_poll().is_some());
    }

    #[test]
    fn a_cancelled_or_empty_probe_remains_due_and_cannot_release_a_newer_probe() {
        let outages = Outages::default();
        pause(&outages, Relay);
        let later = Instant::now() + MAX;
        drop(outages.begin(&[Relay], later).unwrap());
        let old = outages.begin(&[Relay], later).unwrap();
        outages.answered(Relay);
        pause(&outages, Relay);
        let next = outages.begin(&[Relay], later).unwrap();
        drop(old);
        assert!(outages.begin(&[Relay], later).is_none());
        drop(next);
        assert!(outages.begin(&[Relay], later).is_some());
    }

    #[test]
    fn r2_does_not_pause_relay_only_rounds_or_a_second_server() {
        let outages = Outages::default();
        pause(&outages, R2);
        assert!(outages.relay_poll().is_some());
        assert!(outages.transfer_poll().is_none());
        assert!(Outages::default().transfer_poll().is_some());
        let round = outages.begin(&[Relay, R2], Instant::now() + MAX).unwrap();
        assert!(!round.quiet("disk full"));
        assert!(round.quiet("could not reach R2: connection refused"));
        outages.answered(Relay);
        assert!(outages.transfer_poll().is_none());
        outages.answered(R2);
        assert!(outages.transfer_poll().is_some());
    }

    #[tokio::test]
    async fn the_relay_can_still_be_reached_and_a_refusal_ends_the_pause() {
        recover(false).await;
    }

    #[tokio::test]
    async fn a_small_health_check_detects_recovery_before_the_next_poll() {
        recover(true).await;
    }

    async fn recover(automatic: bool) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        app.relay
            .set_url(&format!("http://{}", listener.local_addr().unwrap()));
        attach(&app);
        for _ in 0..FAILURES {
            app.relay.note_unreachable("offline");
        }
        assert!(app.relay.outages.relay_poll().is_none());
        let reply = async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 1024];
            let _ = stream.read(&mut request).await.unwrap();
            stream
                .write_all(
                    b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
        };
        let check = async {
            if automatic {
                while app.relay.outages.down(Relay) {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            } else {
                let answer = app.relay.health(Duration::from_secs(2)).await;
                assert!(!answer.unwrap().ok);
            }
        };
        tokio::time::timeout(Duration::from_secs(8), async { tokio::join!(reply, check) })
            .await
            .unwrap();
        assert!(app.relay.outages.relay_poll().is_some());
    }
}
