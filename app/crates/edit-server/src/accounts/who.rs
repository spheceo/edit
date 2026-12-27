//! Whose this Edit is, kept across restarts (`<home>/signed-in.json`: {sub, last, others, shown}): work a restart
//! finds is the person's who left it, and never goes on for anyone else.
//!
//! - Someone signing out, or their sign-in ending, starts Edit over (`Accounts::when_ended`): every agent, export,
//!   upload, stream and connection of theirs ends with the process, and nothing of theirs is left in memory.
//! - The start after it marks what they left (`offboard::mark_left`): jobs still to do, and projects with changes that
//!   never reached the cloud. Those wait for them: the same person signing in again carries on, another person's Edit
//!   neither runs nor sends them.
//! - `others` are the people who were ever signed in here: a removed person's files are cleared more carefully when
//!   someone else has used the same Edit (offboard/clear.rs).
//! - `shown` is the person signed in and what they may do, so the next start shows their work before the accounts site
//!   has renewed their sign-in (`Accounts::seen`). It goes with the sign-in.
//!
//! No file, or nobody in it: an Edit from before this, or one nobody has signed in to. Nothing is refused there.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Whose this Edit is now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Who {
    Person(String),
    /// Signed out.
    Nobody,
    /// Not known yet, nobody ever was, or no sign-in is needed (a local relay's token: tests, trials).
    Unknown,
}

impl Who {
    /// Whether work `left_by` someone may go on now.
    pub fn may_run(&self, left_by: Option<&str>) -> bool {
        match self {
            Self::Person(sub) => left_by.is_none_or(|left| left == sub),
            Self::Nobody => false,
            Self::Unknown => left_by.is_none(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    pub sub: Option<String>,
    /// Who was here last, once nobody is.
    #[serde(default)]
    pub last: Option<String>,
    #[serde(default)]
    pub others: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown: Option<Shown>,
}

/// The person signed in, as the page and the lists know them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shown {
    pub person: super::Person,
    pub perms: Vec<String>,
    pub admin: bool,
}

fn file(home: &Path) -> PathBuf {
    home.join("signed-in.json")
}

pub fn read(home: &Path) -> Option<Kept> {
    serde_json::from_str(&std::fs::read_to_string(file(home)).ok()?).ok()
}

/// Keeps who's signed in now (`None`: nobody).
pub fn write(home: &Path, sub: Option<&str>) -> std::io::Result<Kept> {
    keep(home, sub, None)
}

/// The same, with what the next start shows of them.
pub fn keep(home: &Path, sub: Option<&str>, shown: Option<Shown>) -> std::io::Result<Kept> {
    let before = read(home).unwrap_or_default();
    let last = before.sub.clone().or(before.last.clone());
    let mut others = before.others.clone();
    if let Some(sub) = sub {
        if let Some(last) = last.as_ref().filter(|last| *last != sub) {
            if !others.contains(last) {
                others.push(last.clone());
            }
        }
        others.retain(|one| one != sub);
    }
    let next = Kept {
        sub: sub.map(str::to_owned),
        last: sub.is_none().then_some(last).flatten(),
        others,
        shown: shown.filter(|_| sub.is_some()),
    };
    if next != before || !file(home).exists() {
        crate::files::write_atomic(&file(home), &serde_json::to_vec(&next)?)?;
    }
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_knows_who_is_here_who_was_last_and_who_else_ever_was() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        assert_eq!(read(home), None);
        write(home, Some("a")).unwrap();
        write(home, Some("a")).unwrap();
        let out = write(home, None).unwrap();
        assert_eq!((out.sub, out.last.as_deref()), (None, Some("a")));
        assert!(out.others.is_empty(), "nobody else has been here");
        write(home, None).unwrap();
        assert_eq!(read(home).unwrap().last.as_deref(), Some("a"));
        let b = write(home, Some("b")).unwrap();
        assert_eq!(b.others, ["a"]);
        write(home, None).unwrap();
        let again = write(home, Some("a")).unwrap();
        assert_eq!(again.others, ["b"]);
    }

    #[test]
    fn work_someone_left_waits_for_them() {
        let a = Who::Person("a".to_owned());
        assert!(a.may_run(None) && a.may_run(Some("a")) && !a.may_run(Some("b")));
        assert!(!Who::Nobody.may_run(None));
        assert!(Who::Unknown.may_run(None) && !Who::Unknown.may_run(Some("a")));
    }
}
