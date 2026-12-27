//! What a failure means, and when Edit tries again (apps/server/src/failure.ts): the one place that says it.
//!
//! Eight kinds:
//! - passing: a dropped line, a timeout, a busy service, the sign-in being renewed, a step that stood still, and
//!   anything Edit doesn't recognise. Tried again after 1, 5 and 15 minutes, then every 30, for as long as it takes.
//! - quota: a paid plan out of credit, a day's allowance used. Every 30 minutes, or at the reset.
//! - limit: Google Drive's download limit for a file. At Google's time, else a day.
//! - encoder: the hardware encoder is busy. When it's free.
//! - room: not enough room on this machine. Looked at every 5 minutes.
//! - signin: no sign-in is kept at all. When someone signs in.
//! - person: only a person can put it right. Looked at again every 30 minutes.
//! - broken: Edit's own bug, or a refusal that is the same every time. It stops; a new build tries it once.
//!
//! Bun reads the kind from an error's type first and its words second; Rust's errors here are words, so a
//! `Failure` carries a kind when its maker knows it (a full disk's bytes, Google's wait) and is read by its words
//! otherwise, with the same patterns.

use std::sync::LazyLock;

use regex::{Regex, RegexBuilder};
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Passing,
    Quota,
    Limit,
    Encoder,
    Room,
    Signin,
    Person,
    Broken,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Passing => "passing",
            Self::Quota => "quota",
            Self::Limit => "limit",
            Self::Encoder => "encoder",
            Self::Room => "room",
            Self::Signin => "signin",
            Self::Person => "person",
            Self::Broken => "broken",
        }
    }
}

/// A failure: its words, and what its maker knows of it (Bun's error classes: `NoRoom`, `DriveLimit`, …).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Failure {
    pub message: String,
    /// The kind its maker knows it to be (`NeedsPerson`, `SameEveryTime`, `SignedOut`…); read by its words when none.
    pub kind: Option<Kind>,
    /// `NoRoom`'s bytes needed.
    pub room_bytes: u64,
    /// `DriveLimit`'s wait from Google, when it gave one.
    pub retry_after_ms: Option<u64>,
}

impl Failure {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            ..Self::default()
        }
    }

    /// A failure known to be of `kind`.
    pub fn of(kind: Kind, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: Some(kind),
            ..Self::default()
        }
    }

    /// `NoRoom`: not enough room for `bytes` on this machine.
    pub fn no_room(bytes: u64) -> Self {
        Self {
            message: format!("Needs {} free on this computer", gigabytes(bytes)),
            kind: Some(Kind::Room),
            room_bytes: bytes,
            retry_after_ms: None,
        }
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        Self::new(message)
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self::new(message)
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

fn gigabytes(bytes: u64) -> String {
    let gb = bytes as f64 / 1e9;
    if bytes >= 10_000_000_000 {
        format!("{gb:.0} GB")
    } else {
        format!("{gb:.1} GB")
    }
}

fn pattern(text: &str) -> Regex {
    // The patterns are this file's own and known to compile (the tests read each); one that didn't would match nothing.
    RegexBuilder::new(text)
        .case_insensitive(true)
        .build()
        .unwrap_or_else(|_| Regex::new(r"[^\s\S]").unwrap_or_else(|_| never()))
}

#[allow(clippy::panic)]
fn never() -> Regex {
    // `[^\s\S]` always compiles; this is never reached.
    panic!("the empty pattern didn't compile")
}

/// The transcription plan or the relay's allowance, in its own words.
static QUOTA: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"exceeds your quota|credits remaining|quota_exceeded|insufficient.credits|out of credit|transcription failed \(429\)|\ballowance\b|transcription budget[^.]*used up|hearing footage again[^.]*used up|rate.limit",
    )
});
/// A plan's credit spent.
pub static CREDIT: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"exceeds your quota|credits remaining|quota_exceeded|insufficient.credits|out of credit",
    )
});
/// A daily allowance's words: it comes back at midnight UTC.
pub static DAILY: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"for today|today's|resets at midnight"));
static DRIVE_LIMIT: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"download limit for this file|Too many users|downloadQuotaExceeded"));
static PERSON: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"isn't shared|can't find this file|deleted, or in the trash|Private video|This video is private|confirm your age|age.restricted|members.only|Join this channel|not available in your country|blocked it in your country|Video unavailable|has been removed|has been terminated|no longer available|isn't a Drive file|isn't a Google Drive|isn't a YouTube video|has no bytes|A shared folder master|is not uploaded yet|pictures only, with no video|only shown to someone signed in|couldn't be read as video|couldn't verify the certificate",
    )
});
static ROOM: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"no space left on device|ENOSPC|There isn't room on this|needs? (about )?[\d.]+ ?[MG]B free|out of room|disk is full|not enough disk space",
    )
});
static PASSING: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?:<url>|https?://\S+).*failed to fill whole buffer|Empty reply from server|could not reach|unreachable|socket connection was closed|connection (reset|refused|timed out)|ECONNRESET|ETIMEDOUT|ENOTFOUND|EAI_AGAIN|getaddrinfo|timed out|didn't answer|drive isn't answering|took more than|made no progress|being renewed|network|Server returned 5(\d\d|XX)|\(5\d\d\)|busy|Input/output error|No route to host|Failed to resolve hostname|Could not resolve host|Failed to connect|Stream ends prematurely|Invalid data found when processing input|Unable to connect|transfer closed with|SSL_ERROR_SYSCALL|was not closed cleanly|Broken pipe|nodename nor servname provided|\[Errno 8\]|Temporary failure in name resolution|Name or service not known|urlopen error|stood still|too slow|killed by the system|\bSIGKILL\b|Cannot allocate memory|out of memory",
    )
});
static SAME_EVERY_TIME: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"comes out the wrong length every time"));
static SIGNIN: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"Sign in to Edit to go on|needs? you signed in to Edit"));
/// Edit's own queue saying not yet: passing, tried again in a minute.
static OUR_QUEUE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"imports are already running|Wait for this project's current job"));
/// FFmpeg's word for a file it can't read: counted toward the same failure in a row.
pub static INVALID_DATA: LazyLock<Regex> = LazyLock::new(|| pattern(r"Invalid data found"));
const QUEUE_WAIT_MS: u64 = 60_000;

/// Whether `words` are Edit's own queue saying not yet.
pub fn our_queue(words: &str) -> bool {
    OUR_QUEUE.is_match(words)
}

/// The kind a failure is known to be, or `None` when nothing recognises it (`kind_of` then takes it as passing).
pub fn surely(failure: &Failure) -> Option<Kind> {
    if let Some(kind) = failure.kind {
        return Some(kind);
    }
    surely_words(&failure.message)
}

/// The kind words are known to say (a job keeps only the words).
pub fn surely_words(words: &str) -> Option<Kind> {
    if OUR_QUEUE.is_match(words) {
        Some(Kind::Passing)
    } else if SAME_EVERY_TIME.is_match(words) {
        Some(Kind::Broken)
    } else if ROOM.is_match(words) {
        Some(Kind::Room)
    } else if DRIVE_LIMIT.is_match(words) {
        Some(Kind::Limit)
    } else if QUOTA.is_match(words) {
        Some(Kind::Quota)
    } else if PERSON.is_match(words) {
        Some(Kind::Person)
    } else if SIGNIN.is_match(words) {
        Some(Kind::Signin)
    } else if PASSING.is_match(words) {
        Some(Kind::Passing)
    } else {
        None
    }
}

/// The kind of any failure; one nothing recognises is passing.
pub fn kind_of(failure: &Failure) -> Kind {
    surely(failure).unwrap_or(Kind::Passing)
}

/// Whether Edit waits it out by itself: anything but the person's and Edit's own bug.
pub fn waits_by_itself(kind: Kind) -> bool {
    kind != Kind::Person && kind != Kind::Broken
}

/// How much faster every wait runs, for the bad-day tests (`EDIT_BAD_DAY_SPEED=60`); never in a release build.
pub fn speed() -> f64 {
    if option_env!("EDIT_BUILD").is_some() {
        return 1.0;
    }
    std::env::var("EDIT_BAD_DAY_SPEED")
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 1.0)
        .unwrap_or(1.0)
}

/// A wait of `ms`, at the tests' speed.
pub fn scaled(ms: u64) -> u64 {
    (ms as f64 / speed()).round().max(0.0) as u64
}

/// Passing failures are tried again after these, then every `PASSING_EVERY_MS` for as long as it takes.
pub const PASSING_WAITS: [u64; 3] = [60_000, 5 * 60_000, 15 * 60_000];
pub const PASSING_EVERY_MS: u64 = 30 * 60_000;
pub const QUOTA_EVERY_MS: u64 = 30 * 60_000;
pub const ROOM_EVERY_MS: u64 = 5 * 60_000;
pub const PERSON_EVERY_MS: u64 = 30 * 60_000;
pub const LIMIT_WAIT_MS: u64 = 24 * 60 * 60_000;
/// After a daily allowance's reset, a moment for the relay's day to turn.
const AFTER_RESET_MS: u64 = 60_000;

/// When a failure of this kind is tried again by itself, its `tries` so far counted (0: it just failed the first
/// time), or `None`: the encoder's while it's busy (when it's free), Edit's own bug (a new build).
pub fn next_try(
    kind: Kind,
    tries: u64,
    now: u64,
    failure: Option<&Failure>,
    encoder_busy: bool,
) -> Option<u64> {
    let words = failure.map_or("", |failure| failure.message.as_str());
    match kind {
        Kind::Passing => {
            if failure.is_some() && our_queue(words) {
                return Some(now + scaled(QUEUE_WAIT_MS));
            }
            let wait = usize::try_from(tries)
                .ok()
                .and_then(|tries| PASSING_WAITS.get(tries).copied())
                .unwrap_or(PASSING_EVERY_MS);
            Some(now + scaled(wait))
        }
        Kind::Quota => {
            if !CREDIT.is_match(words) && DAILY.is_match(words) {
                return Some(next_midnight_utc(now) + AFTER_RESET_MS);
            }
            Some(now + scaled(QUOTA_EVERY_MS))
        }
        Kind::Limit => {
            let hint = failure
                .and_then(|failure| failure.retry_after_ms)
                .filter(|ms| *ms > 0);
            Some(now + hint.unwrap_or_else(|| scaled(LIMIT_WAIT_MS)))
        }
        Kind::Room => Some(now + scaled(ROOM_EVERY_MS)),
        Kind::Person | Kind::Signin => Some(now + scaled(PERSON_EVERY_MS)),
        Kind::Encoder => (!encoder_busy).then(|| now + scaled(60_000)),
        Kind::Broken => None,
    }
}

/// The next midnight UTC after `now` (ms).
pub fn next_midnight_utc(now: u64) -> u64 {
    (now / 86_400_000 + 1) * 86_400_000
}

/// The one line work waiting by itself shows: what it waits on, and when Edit tries again (`at`), in plain words.
pub fn wait_line(kind: Kind, words: &str, at: Option<u64>) -> String {
    let when = at.map_or_else(String::new, |at| {
        format!(" at {}", crate::events::clock(at).get(..5).unwrap_or(""))
    });
    match kind {
        Kind::Quota => format!("The plan is out of credit or today's allowance is used up: Edit tries again by itself{when}."),
        Kind::Limit => format!("Google Drive's download limit is used up for today: Edit tries again by itself{when}."),
        Kind::Room => {
            static RETRY: LazyLock<Regex> = LazyLock::new(|| {
                pattern(r"[,;]?\s*(Retry|then press Retry|Free some space)[^.]*\.?\s*$")
            });
            static END: LazyLock<Regex> = LazyLock::new(|| pattern(r"\.?\s*$"));
            let said = RETRY.replace(words, "");
            let said = END.replace(&said, ".");
            let looks = if when.is_empty() {
                String::new()
            } else {
                format!(" (it looks again{when})")
            };
            format!("{said} Edit goes on by itself once there's room{looks}.")
        }
        Kind::Encoder => {
            "The hardware encoder is busy with an export: it goes on once it's free.".to_owned()
        }
        Kind::Signin => "Sign in to Edit, and it goes on by itself.".to_owned(),
        _ => format!("Waiting for the connection: Edit tries again by itself{when}."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_read_as_bun_reads_them() {
        assert_eq!(kind_of(&"ECONNRESET".into()), Kind::Passing);
        assert_eq!(surely(&"something odd".into()), None);
        assert_eq!(kind_of(&"something odd".into()), Kind::Passing);
        assert_eq!(kind_of(&"No space left on device".into()), Kind::Room);
        assert_eq!(
            surely_words("clip.mp4 couldn't be imported: not enough disk space to keep the source and its working copy"),
            Some(Kind::Room)
        );
        assert_eq!(kind_of(&"This video is private".into()), Kind::Person);
        assert_eq!(kind_of(&"insufficient credits".into()), Kind::Quota);
        assert_eq!(kind_of(&"Sign in to Edit to go on.".into()), Kind::Signin);
        assert_eq!(
            kind_of(&"the excerpt comes out the wrong length every time".into()),
            Kind::Broken
        );
        assert_eq!(kind_of(&Failure::no_room(5_000_000_000)), Kind::Room);
        assert_eq!(
            Failure::no_room(5_000_000_000).message,
            "Needs 5.0 GB free on this computer"
        );
        // Edit's own queue is passing, tried again in a minute.
        let queue = Failure::new("three imports are already running");
        assert_eq!(
            next_try(Kind::Passing, 3, 1000, Some(&queue), false),
            Some(1000 + scaled(60_000))
        );
    }

    #[test]
    fn the_passing_schedule_is_one_five_fifteen_then_thirty() {
        let at = |tries| next_try(Kind::Passing, tries, 0, None, false);
        assert_eq!(at(0), Some(scaled(60_000)));
        assert_eq!(at(1), Some(scaled(300_000)));
        assert_eq!(at(2), Some(scaled(900_000)));
        assert_eq!(at(3), Some(scaled(1_800_000)));
        assert_eq!(at(40), Some(scaled(1_800_000)));
        assert_eq!(next_try(Kind::Broken, 0, 0, None, false), None);
        assert_eq!(next_try(Kind::Encoder, 0, 0, None, true), None);
        // A daily allowance waits for midnight UTC and a minute.
        let daily = Failure::new("the allowance for today is used up");
        assert_eq!(
            next_try(Kind::Quota, 0, 86_400_000 + 5, Some(&daily), false),
            Some(2 * 86_400_000 + 60_000)
        );
    }
}
