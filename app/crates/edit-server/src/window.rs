//! Bringing Edit's window to the front from the server (window_focus.ts). The
//! window (crates/edit-window) asks `GET /api/window/next`, a long poll
//! answered `{focus: true}` the moment something here wants it in front, or
//! `{focus: false}` after 25 s to ask again. A headless server has no window
//! asking, so `attached()` says to offer an "Open Edit" button instead.
//!
//! The same poll carries the notifications the window posts (`notices`, each
//! with the page a click opens), the Dock's badge (a window says the count
//! it shows, `?badge=`, and is answered at once when that's not it), the icon
//! picked in Settings for the Dock (`?icon=` the one it shows, app_icon.rs;
//! answered at once with `icon` when that's not it), where Edit shows (`?show=`,
//! show_in.rs, the same way), and the
//! `edit` command's asks: `open` a page (`edit open`) and `quit` (`edit stop`).
//! A window of another build than the server (`?build=`) is told `relaunch`
//! unless an export runs.

pub(crate) mod notices;

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Serialize;
use tokio::sync::{oneshot, watch};

/// How long one poll is held before it's answered "nothing yet".
pub const HOLD: Duration = Duration::from_secs(25);
/// A window that asked within this long is there.
const FRESH: Duration = Duration::from_secs(35);
/// A notice no poll took within this long is dropped.
const NOTICE_KEPT: Duration = Duration::from_secs(60);
/// What's asked while no window waits is given to a poll that comes within this long.
const OWED: Duration = Duration::from_secs(10);

/// A notification for the window to post: a click opens `path`.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Notice {
    pub key: String,
    pub title: String,
    pub body: String,
    pub path: String,
}

/// One poll's answer.
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct Answer {
    pub focus: bool,
    pub notices: Vec<Notice>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub relaunch: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub badge: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub quit: bool,
}

/// An open or a quit asked.
#[derive(Clone, Debug)]
struct Ask {
    open: Option<String>,
    quit: bool,
}

struct Waiting {
    id: u64,
    answer: oneshot::Sender<Answer>,
    shown: Shown,
}

/// What a waiting window shows (`None`: an older window, which shows none of it).
#[derive(Clone, Debug, Default)]
struct Shown {
    badge: Option<u64>,
    icon: Option<String>,
    show: Option<String>,
}

#[derive(Default)]
struct State {
    // The Linux app window uses its page socket, not the native Dock poll.
    desktop: Option<watch::Sender<String>>,
    waiting: Vec<Waiting>,
    next_id: u64,
    last_asked: Option<Instant>,
    owed: Option<Instant>,
    owed_ask: Option<(Ask, Instant)>,
    queued: Vec<(Notice, Instant)>,
    badge: u64,
    /// The icon style picked (app_icon.rs; empty: Default).
    icon: String,
    /// Where Edit shows (show_in.rs; none: the Dock).
    show: Option<&'static str>,
}

impl State {
    /// The queued notices still fresh, taken.
    fn take(&mut self) -> Vec<Notice> {
        self.queued
            .drain(..)
            .filter(|(_, at)| at.elapsed() < NOTICE_KEPT)
            .map(|(notice, _)| notice)
            .collect()
    }

    fn icon(&self) -> &str {
        if self.icon.is_empty() {
            crate::app_icon::DEFAULT
        } else {
            &self.icon
        }
    }

    /// Whether a window showing `shown` should be told what's so.
    fn behind(&self, shown: &Shown) -> bool {
        shown.badge.is_some_and(|badge| badge != self.badge)
            || shown
                .icon
                .as_deref()
                .is_some_and(|icon| icon != self.icon())
            || shown
                .show
                .as_deref()
                .is_some_and(|show| show != self.show())
    }

    fn show(&self) -> &'static str {
        self.show.unwrap_or(crate::show_in::DEFAULT)
    }

    /// `answer`, with the badge, icon and place where its window shows others.
    fn with_shown(&self, mut answer: Answer, shown: &Shown) -> Answer {
        if shown.badge.is_some_and(|shown| shown != self.badge) {
            answer.badge = Some(self.badge);
        }
        if shown
            .icon
            .as_deref()
            .is_some_and(|icon| icon != self.icon())
        {
            answer.icon = Some(self.icon().to_owned());
        }
        if shown
            .show
            .as_deref()
            .is_some_and(|show| show != self.show())
        {
            answer.show = Some(self.show());
        }
        answer
    }

    fn attached(&self) -> bool {
        !self.waiting.is_empty() || self.last_asked.is_some_and(|at| at.elapsed() < FRESH)
    }
}

/// What is told of each notice.
type Heard = Box<dyn Fn(&Notice) + Send + Sync>;

/// The window's side of the server.
pub struct Window {
    viewers: Mutex<notices::Viewers>,
    state: Mutex<State>,
    hold: Mutex<Duration>,
    /// Hears every notice, shown or not (bots.rs).
    heard: OnceLock<Heard>,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            state: Mutex::new(State::default()),
            viewers: Mutex::default(),
            hold: Mutex::new(HOLD),
            heard: OnceLock::new(),
        }
    }
}

/// What a poll says of its window.
#[derive(Clone, Debug, Default)]
pub struct Asking {
    pub build: Option<String>,
    pub badge: Option<u64>,
    pub icon: Option<String>,
    pub show: Option<String>,
    pub busy: bool,
}

impl Window {
    /// How long a poll is held (tests make it short).
    pub fn set_hold(&self, hold: Duration) {
        *self.hold.lock() = hold;
    }

    /// Whether Edit's own window is open and listening; false when headless.
    pub fn attached(&self) -> bool {
        self.state.lock().attached()
    }

    /// An unattended script can leave previews for the next open. A Linux
    /// desktop can already be connected before its first viewer arrives.
    pub(crate) fn can_defer_previews(&self) -> bool {
        if self.has_viewers() {
            return false;
        }
        let state = self.state.lock();
        !state.attached() && state.desktop.as_ref().is_none_or(|send| send.is_closed())
    }

    /// Brings Edit's window to the front, if there is one.
    pub fn focus(&self) {
        let mut state = self.state.lock();
        let now: Vec<Waiting> = std::mem::take(&mut state.waiting);
        if now.is_empty() {
            state.owed = Some(Instant::now());
        }
        let mut notices = state.take();
        for one in now {
            let answer = Answer {
                focus: true,
                notices: std::mem::take(&mut notices),
                ..Answer::default()
            };
            let answer = state.with_shown(answer, &one.shown);
            let _ = one.answer.send(answer);
        }
    }

    /// Sets the Dock's badge to `count` (0 clears it): a window waiting that shows another is told at once.
    pub fn set_badge(&self, count: u64) {
        let mut state = self.state.lock();
        state.badge = count;
        Self::tell_behind(&mut state);
    }

    /// Sets the icon style the Dock shows (app_icon.rs): a window waiting that shows another is told at once.
    pub fn set_icon(&self, style: &str) {
        let mut state = self.state.lock();
        style.clone_into(&mut state.icon);
        Self::tell_behind(&mut state);
    }

    /// Sets where Edit shows (show_in.rs): a window waiting that shows elsewhere is told at once.
    pub fn set_show(&self, place: &'static str) {
        let mut state = self.state.lock();
        state.show = Some(place);
        Self::tell_behind(&mut state);
    }

    /// Answers the waiting windows that show another badge, icon or place than what's so.
    fn tell_behind(state: &mut State) {
        let waiting = std::mem::take(&mut state.waiting);
        let (told, kept): (Vec<Waiting>, Vec<Waiting>) = waiting
            .into_iter()
            .partition(|one| state.behind(&one.shown));
        state.waiting = kept;
        if told.is_empty() {
            return;
        }
        let mut notices = state.take();
        for one in told {
            let answer = Answer {
                notices: std::mem::take(&mut notices),
                ..Answer::default()
            };
            let answer = state.with_shown(answer, &one.shown);
            let _ = one.answer.send(answer);
        }
    }

    /// Only the latest Linux app window takes commands. Closing its socket drops
    /// the receiver immediately, so the next open can launch Chrome again.
    pub fn desktop(&self) -> watch::Receiver<String> {
        let (send, receive) = watch::channel(String::new());
        self.state.lock().desktop = Some(send);
        receive
    }

    pub fn show_desktop(&self, path: &str) -> bool {
        self.state
            .lock()
            .desktop
            .as_ref()
            .is_some_and(|send| send.send(path.to_owned()).is_ok())
    }

    /// Shows `path` in Edit's window, in front; false when no window is listening.
    pub fn open(&self, path: &str) -> bool {
        if self.show_desktop(path) {
            return true;
        }
        if !self.attached() {
            return false;
        }
        self.ask(Ask {
            open: Some(path.to_owned()),
            quit: false,
        });
        true
    }

    /// Tells Edit's window the server is stopping, so it closes and leaves the server be.
    pub fn quit(&self) {
        if self.attached() {
            self.ask(Ask {
                open: None,
                quit: true,
            });
        }
    }

    fn ask(&self, what: Ask) {
        let mut state = self.state.lock();
        let now: Vec<Waiting> = std::mem::take(&mut state.waiting);
        if now.is_empty() {
            state.owed_ask = Some((what, Instant::now()));
            return;
        }
        let mut notices = state.take();
        for one in now {
            let answer = Answer {
                focus: what.open.is_some(),
                notices: std::mem::take(&mut notices),
                open: what.open.clone(),
                quit: what.quit,
                ..Answer::default()
            };
            let answer = state.with_shown(answer, &one.shown);
            let _ = one.answer.send(answer);
        }
    }

    /// Hands the window a notification to post; false when no window is listening.
    fn post_native(&self, notice: Notice) -> bool {
        let mut state = self.state.lock();
        if !state.attached() {
            return false;
        }
        state.queued.push((notice, Instant::now()));
        if !state.waiting.is_empty() {
            let first = state.waiting.remove(0);
            let answer = Answer {
                notices: state.take(),
                ..Answer::default()
            };
            let answer = state.with_shown(answer, &first.shown);
            let _ = first.answer.send(answer);
        }
        true
    }

    /// One poll: answered when something wants the window, else "nothing" after the hold.
    pub async fn next(&self, asking: Asking, build: &str) -> Answer {
        let (receiver, id, shown) = {
            let mut state = self.state.lock();
            state.last_asked = Some(Instant::now());
            let window = asking.build.as_deref().unwrap_or("");
            if !window.is_empty() && window != build && !asking.busy {
                return Answer {
                    relaunch: true,
                    ..Answer::default()
                };
            }
            let shown = Shown {
                badge: asking.badge,
                icon: asking.icon,
                show: asking.show,
            };
            let asked = state.owed_ask.take().filter(|(_, at)| at.elapsed() < OWED);
            if let Some((what, _)) = asked {
                let answer = Answer {
                    focus: what.open.is_some(),
                    notices: state.take(),
                    open: what.open,
                    quit: what.quit,
                    ..Answer::default()
                };
                return state.with_shown(answer, &shown);
            }
            let focus_owed = state.owed.is_some_and(|at| at.elapsed() < OWED);
            if focus_owed || !state.queued.is_empty() || state.behind(&shown) {
                state.owed = None;
                let answer = Answer {
                    focus: focus_owed,
                    notices: state.take(),
                    ..Answer::default()
                };
                return state.with_shown(answer, &shown);
            }
            let (sender, receiver) = oneshot::channel();
            state.next_id += 1;
            let id = state.next_id;
            state.waiting.push(Waiting {
                id,
                answer: sender,
                shown: shown.clone(),
            });
            (receiver, id, shown)
        };
        // Taken out of the waiting list however this poll ends (answered, timed out, or its request dropped).
        struct Leave<'a> {
            window: &'a Window,
            id: u64,
        }
        impl Drop for Leave<'_> {
            fn drop(&mut self) {
                let mut state = self.window.state.lock();
                state.waiting.retain(|one| one.id != self.id);
                state.last_asked = Some(Instant::now());
            }
        }
        let _leave = Leave { window: self, id };
        let hold = *self.hold.lock();
        match tokio::time::timeout(hold, receiver).await {
            Ok(Ok(answer)) => answer,
            _ => {
                let state = self.state.lock();
                state.with_shown(Answer::default(), &shown)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_opens_reuse_only_a_connected_desktop() {
        let window = Window::default();
        assert!(window.can_defer_previews());
        assert!(!window.open("/p/first"));
        let mut desktop = window.desktop();
        assert!(!window.can_defer_previews());
        for path in ["/p/first", "/p/first", "/p/next"] {
            assert!(window.open(path));
            assert!(matches!(desktop.has_changed(), Ok(true)));
            assert_eq!(*desktop.borrow_and_update(), path);
        }
        assert!(!window.attached()); // No native notification or quit handler.
        drop(desktop);
        assert!(window.can_defer_previews());
        let viewer = window.viewer();
        assert!(!window.can_defer_previews());
        drop(viewer);
        assert!(window.can_defer_previews());
        assert!(!window.open("/p/next"));
    }

    #[tokio::test]
    async fn a_focus_wakes_a_waiting_poll_and_is_owed_otherwise() {
        let window = std::sync::Arc::new(Window::default());
        assert!(!window.attached());
        let polling = {
            let window = std::sync::Arc::clone(&window);
            tokio::spawn(async move { window.next(Asking::default(), "b1").await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(window.attached());
        assert!(!window.can_defer_previews());
        window.focus();
        let answer = polling.await.unwrap();
        assert!(answer.focus);
        // Nobody waiting: owed to the next poll.
        window.focus();
        assert!(window.next(Asking::default(), "b1").await.focus);
    }

    #[tokio::test]
    async fn another_build_is_told_to_relaunch_unless_busy() {
        let window = Window::default();
        let asking = Asking {
            build: Some("old".into()),
            ..Asking::default()
        };
        assert!(window.next(asking.clone(), "new").await.relaunch);
        window.set_hold(Duration::from_millis(30));
        let busy = Asking {
            busy: true,
            ..asking
        };
        let answer = window.next(busy, "new").await;
        assert!(!answer.relaunch && !answer.focus);
    }

    #[tokio::test]
    async fn the_badge_is_said_when_the_window_shows_another() {
        let window = Window::default();
        window.set_badge(3);
        let answer = window
            .next(
                Asking {
                    badge: Some(0),
                    ..Asking::default()
                },
                "b",
            )
            .await;
        assert_eq!(answer.badge, Some(3));
        assert!(!answer.focus);
    }

    #[tokio::test]
    async fn the_icon_is_said_when_the_window_shows_another_and_a_pick_wakes_it() {
        let window = std::sync::Arc::new(Window::default());
        let asking = |icon: &str| Asking {
            icon: Some(icon.to_owned()),
            ..Asking::default()
        };
        // A window just opened shows none yet: told Default at once.
        assert_eq!(
            window.next(asking(""), "b").await.icon.as_deref(),
            Some("default")
        );
        let polling = {
            let window = std::sync::Arc::clone(&window);
            tokio::spawn(async move { window.next(asking("default"), "b").await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        window.set_icon("dark");
        assert_eq!(polling.await.unwrap().icon.as_deref(), Some("dark"));
        // An older window, which says no icon, is never told one.
        window.set_hold(Duration::from_millis(30));
        assert_eq!(window.next(Asking::default(), "b").await.icon, None);
    }
}
