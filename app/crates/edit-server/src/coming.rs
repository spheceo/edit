//! What's coming into a project while the agent waits for it (progress.ts's "link" and "import" kinds): a pasted link
//! downloading and being heard (`import_link`, kind `Link`), and a batch of B-roll downloading (`import_broll`, kind
//! `Import`). Each says its stage in words ("downloading “Bodycam 4”: 1.2 GB, 35%") for `wait {for: ["link"]}` and
//! `wait {for: ["import"]}`, which wait on it a minute at a time so the person hears how far it is between waits (Nov
//! 11: "wait once" had the agent sit out a long link in one call, and the person heard nothing until it was in).
//!
//! A link has no usual length (19 s or three hours), so no time is guessed for it: only its stage and its share done.
//! Kept in memory, per Edit home and project: a restart drops it, as it drops the download it said.

pub(crate) mod pace;

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Instant;

use parking_lot::Mutex;

use crate::App;

/// What is coming in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A pasted link (import_link).
    Link,
    /// A batch of B-roll ranges (import_broll).
    Import,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Self::Link => "link",
            Self::Import => "import",
        }
    }

    pub fn of(word: &str) -> Option<Self> {
        match word {
            "link" => Some(Self::Link),
            "import" => Some(Self::Import),
            _ => None,
        }
    }
}

struct Entry {
    kind: Kind,
    started: Instant,
    first: Option<(Instant, u32)>,
    done: u32,
    /// The stage in words; `None` before it says one.
    say: Option<String>,
}

/// By `<home>|<project>`, then by part.
static COMING: LazyLock<Mutex<HashMap<String, HashMap<String, Entry>>>> =
    LazyLock::new(Mutex::default);

fn key(app: &App, project: &str) -> String {
    format!("{}|{project}", app.store.home().display())
}

/// Notes `part` of `project` as coming in (again: a restart of the same part keeps its first start). Ended when the
/// returned guard drops, however the work ends.
pub fn begin(app: &App, kind: Kind, project: &str, part: &str) -> Coming {
    let mut coming = COMING.lock();
    coming
        .entry(key(app, project))
        .or_default()
        .entry(part.to_owned())
        .or_insert_with(|| Entry {
            kind,
            started: Instant::now(),
            first: None,
            done: 0,
            say: None,
        });
    Coming {
        key: key(app, project),
        part: part.to_owned(),
    }
}

/// A part coming in: says its stage, and ends as it drops.
pub struct Coming {
    key: String,
    part: String,
}

impl Coming {
    /// What it's doing now, in words.
    pub fn say(&self, words: impl Into<String>) {
        if let Some(entry) = COMING
            .lock()
            .get_mut(&self.key)
            .and_then(|parts| parts.get_mut(&self.part))
        {
            entry.say = Some(words.into());
            entry.first = None;
            entry.done = 0;
        }
    }

    pub(crate) fn downloading(&self, said: String, share: u32) {
        if let Some(entry) = COMING
            .lock()
            .get_mut(&self.key)
            .and_then(|parts| parts.get_mut(&self.part))
        {
            entry.say = Some(said);
            if (1..=100).contains(&share) {
                entry.first.get_or_insert_with(|| (Instant::now(), share));
                entry.done = entry.done.max(share);
            }
        }
    }
}

impl Drop for Coming {
    fn drop(&mut self) {
        let mut coming = COMING.lock();
        if let Some(parts) = coming.get_mut(&self.key) {
            parts.remove(&self.part);
            if parts.is_empty() {
                coming.remove(&self.key);
            }
        }
    }
}

/// What's coming into `project` of `kinds`, a line each, oldest first: "a link downloading “Bodycam 4”: 1.2 GB, 35%",
/// "a B-roll import downloading".
pub fn lines(app: &App, project: &str, kinds: &[Kind]) -> Vec<String> {
    let coming = COMING.lock();
    let Some(parts) = coming.get(&key(app, project)) else {
        return Vec::new();
    };
    let mut mine: Vec<&Entry> = parts
        .values()
        .filter(|entry| kinds.contains(&entry.kind))
        .collect();
    mine.sort_by_key(|entry| entry.started);
    mine.iter()
        .map(|entry| match (entry.kind, &entry.say) {
            (Kind::Link, Some(say)) => format!("a link {say}"),
            (Kind::Link, None) => "a link downloading".to_owned(),
            (Kind::Import, Some(say)) => say.clone(),
            (Kind::Import, None) => "a B-roll import downloading".to_owned(),
        })
        .collect()
}

/// Never guess a link duration. A download needs two distinct progress measurements.
pub(crate) fn remaining_ms(app: &App, project: &str, kinds: &[&str]) -> Option<u64> {
    let now = Instant::now();
    let coming = COMING.lock();
    coming
        .get(&key(app, project))?
        .values()
        .filter(|e| kinds.contains(&e.kind.word()))
        .filter_map(|entry| {
            if let Some((at, first)) = entry.first.filter(|(_, first)| *first < entry.done) {
                return Some(pace::remaining(
                    at,
                    now,
                    u64::from(entry.done - first),
                    u64::from(100 - entry.done),
                ));
            }
            if entry.kind == Kind::Import {
                let elapsed =
                    u64::try_from(entry.started.elapsed().as_millis()).unwrap_or(u64::MAX);
                return Some(240_000u64.saturating_sub(elapsed).max(15_000));
            }
            None
        })
        .max()
}

/// Whether a link is coming into `project`.
pub fn linking(app: &App, project: &str) -> bool {
    COMING
        .lock()
        .get(&key(app, project))
        .is_some_and(|parts| parts.values().any(|entry| entry.kind == Kind::Link))
}

/// The longest one wait for a link lasts, so the person hears how far it is about once a minute.
pub const LINK_WAIT_S: u64 = 60;

/// What the agent does while a link comes in: a line to the person after each minute's wait.
pub const LINK_WAIT: &str = "Tell the person in one short line what it's doing now, as this says (its stage; downloading, the size and the share done), then wait {for: [\"link\"]} again (it waits at most 60 s at a time); go on with anything else they asked meanwhile.";

/// "1.2 GB of 3.4 GB, 35%"; "1.2 GB" with no total known (links.ts `bytesSaid`).
pub fn bytes_said(bytes: u64, total: Option<u64>) -> String {
    #[allow(clippy::cast_precision_loss)]
    let size = |n: u64| {
        let n = n as f64;
        if n >= 1e9 {
            format!("{:.1} GB", n / 1e9)
        } else {
            format!("{} MB", (n / 1e6).round())
        }
    };
    match total.filter(|total| *total > 0) {
        None => size(bytes),
        Some(total) => {
            #[allow(clippy::cast_precision_loss)]
            let share = ((bytes as f64 / total as f64) * 100.0).floor().min(99.0);
            format!("{} of {}, {share}%", size(bytes), size(total))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_said_as_people_read_them() {
        assert_eq!(bytes_said(1_200_000_000, None), "1.2 GB");
        assert_eq!(bytes_said(35_000_000, None), "35 MB");
        assert_eq!(
            bytes_said(1_200_000_000, Some(3_400_000_000)),
            "1.2 GB of 3.4 GB, 35%"
        );
        assert_eq!(bytes_said(10, Some(10)), "0 MB of 0 MB, 99%");
    }
}
