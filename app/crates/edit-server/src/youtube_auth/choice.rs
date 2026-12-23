//! Whether the person lets Edit use Chrome's YouTube sign-in, and which profile's: `<home>/youtube-sign-in.json`. No
//! file, or one that can't be read, is off. It's the choice of who made it (`by`, their account id): off for anyone
//! else who signs in to this Edit and while nobody is, and theirs again when they come back.
//!
//! Before Dec 23 it was simply used. A Mac that was signed in when it updated, and where a video came in with it in
//! that same sign-in, keeps it on for its person (`carry_over`): they had answered the Keychain's dialog for it. Anyone
//! signing in afterwards starts with it off, and so does a Mac whose log leaves any doubt. A PC's keyring never asked,
//! so there it's off.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::Profile;
use crate::accounts::who;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Choice {
    pub on: bool,
    /// Whose it is (None: made where no sign-in is needed).
    #[serde(default)]
    pub by: Option<String>,
    #[serde(default)]
    pub profile: Option<Profile>,
    /// The last check: whether yt-dlp could read it, and what it found wrong.
    #[serde(default)]
    pub allowed: Option<bool>,
    #[serde(default)]
    pub problem: Option<String>,
}

/// One change of the file at a time.
static WRITING: Mutex<()> = Mutex::new(());

fn file(home: &Path) -> PathBuf {
    home.join("youtube-sign-in.json")
}

/// Who's signed in to this Edit.
pub(super) fn person(home: &Path) -> Option<String> {
    who::read(home).and_then(|kept| kept.sub)
}

fn kept(home: &Path) -> Option<Choice> {
    let choice: Choice = serde_json::from_slice(&std::fs::read(file(home)).ok()?).ok()?;
    (choice.by == person(home)).then_some(choice)
}

impl Choice {
    pub fn read(home: &Path) -> Self {
        kept(home).unwrap_or_default()
    }

    fn write(&self, home: &Path) -> std::io::Result<()> {
        let text = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        crate::files::write_atomic(&file(home), &text)
    }

    pub fn save(&self, home: &Path) -> std::io::Result<()> {
        let _turn = WRITING.lock();
        self.write(home)
    }

    /// Changes what's kept while it's on; turned off meanwhile, it stays off.
    pub fn update(home: &Path, change: impl FnOnce(&mut Self)) {
        let _turn = WRITING.lock();
        if let Some(mut choice) = kept(home).filter(|choice| choice.on) {
            change(&mut choice);
            let _ = choice.write(home);
        }
    }
}

/// Turns the sign-in off and forgets the profile: nothing of Chrome's is read again.
pub fn turn_off(home: &Path) -> Result<(), String> {
    Choice::default().save(home).map_err(|e| e.to_string())
}

/// A Mac from before it was a choice, whose kept sign-in `sub` just carried on in this build (accounts.rs, never a new
/// sign-in: the log knows people only by `name`, their email before the @, which two people can share): on when a video
/// came in with it during that sign-in. Reads the logs once, so on a thread of its own.
pub fn carry_over(home: &Path, sub: &str, name: &str) {
    if !cfg!(target_os = "macos") || file(home).exists() {
        return;
    }
    carry(home, sub, name);
}

fn carry(home: &Path, sub: &str, name: &str) {
    let alone = || {
        who::read(home)
            .is_some_and(|kept| kept.sub.as_deref() == Some(sub) && kept.others.is_empty())
    };
    if !alone() {
        return;
    }
    let used = used_by(&home.join("logs"), name);
    let _turn = WRITING.lock();
    // Turned on or off, or signed out, meanwhile: that stands.
    if file(home).exists() || !alone() {
        return;
    }
    let choice = Choice {
        on: used,
        by: Some(sub.to_owned()),
        allowed: used.then_some(true),
        ..Choice::default()
    };
    let _ = choice.write(home);
}

/// Whether the kept logs say a video was had with the sign-in during the sign-in that's still going, `name`'s. A sign-in
/// goes on when Edit starts and finds the same person; someone signing out, or signing in at any other time, begins
/// another, whatever they're called.
fn used_by(logs: &Path, name: &str) -> bool {
    let (mut who, mut used, mut starting) = (None::<String>, false, false);
    // Oldest first: `edit.log.9` … `edit.log.1`, `edit.log`.
    let set_aside = (1..=9).rev().map(|n| format!("edit.log.{n}"));
    for log in set_aside.chain(["edit.log".to_owned()]) {
        let Ok(log) = std::fs::File::open(logs.join(log)) else {
            continue;
        };
        for line in BufReader::new(log).split(b'\n').map_while(Result::ok) {
            let line = String::from_utf8_lossy(&line);
            if line.contains(" [edit] started ") {
                starting = true;
            } else if let Some((_, said)) = line.split_once(" [accounts] ") {
                if let Some(one) = said.strip_prefix("signed in as ") {
                    let one = one.trim_end();
                    used &= starting && who.as_deref() == Some(one);
                    who = Some(one.trim_end_matches(" (with a code)").to_owned());
                    starting = false;
                } else if said.starts_with("signed out") || said.starts_with("sign-in ended") {
                    (who, used) = (None, false);
                }
            } else if line.contains("it came in with Chrome's sign-in")
                || line.contains("it was answered with Chrome's sign-in")
            {
                used |= who.as_deref() == Some(name);
            }
        }
    }
    used && who.as_deref() == Some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_off_until_turned_on_and_a_broken_file_is_off() {
        let home = tempfile::tempdir().unwrap();
        assert!(!Choice::read(home.path()).on);
        std::fs::write(file(home.path()), "{\"on\":").unwrap();
        assert!(!Choice::read(home.path()).on);
        Choice {
            on: true,
            ..Choice::default()
        }
        .save(home.path())
        .unwrap();
        assert!(Choice::read(home.path()).on);
        turn_off(home.path()).unwrap();
        Choice::update(home.path(), |choice| choice.allowed = Some(true));
        assert_eq!(Choice::read(home.path()).allowed, None);
        assert!(!Choice::read(home.path()).on);
    }

    const CAME: &str =
        "10:00 INFO [youtube] abc: every route met YouTube's bot check; it came in with Chrome's sign-in\n";

    fn on_for(home: &Path) -> bool {
        Choice {
            on: true,
            by: person(home),
            profile: Some(Profile {
                dir: "Default".to_owned(),
                name: "Mine".to_owned(),
                signed_in: true,
            }),
            ..Choice::default()
        }
        .save(home)
        .is_ok()
    }

    #[test]
    fn it_is_the_choice_of_who_made_it_and_nobody_elses() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        who::write(home, Some("a")).unwrap();
        assert!(on_for(home));
        assert!(Choice::read(home).on);
        // Signed out, or removed: off, whoever comes next.
        who::write(home, None).unwrap();
        assert!(!Choice::read(home).on);
        who::write(home, Some("b")).unwrap();
        assert!(!Choice::read(home).on);
        assert_eq!(Choice::read(home).profile, None);
        Choice::update(home, |choice| choice.allowed = Some(true));
        assert!(!Choice::read(home).on);
        carry(home, "b", "ben");
        assert!(!Choice::read(home).on);
        // Theirs again when they're back.
        who::write(home, None).unwrap();
        who::write(home, Some("a")).unwrap();
        assert!(Choice::read(home).on);
    }

    #[test]
    fn an_older_edits_use_of_it_carries_over_only_within_the_sign_in_it_was_used_in() {
        const START: &str = "10:00 INFO [edit] started nightly-155 (macos aarch64)\n";
        const ANN: &str = "10:00 INFO [accounts] signed in as ann\n";
        const ANN_BY_CODE: &str = "10:00 INFO [accounts] signed in as ann (with a code)\n";
        const BEN: &str = "10:00 INFO [accounts] signed in as ben\n";
        const OUT: &str = "10:00 INFO [accounts] signed out\n";
        const NO: &str = "10:00 WARN [youtube] abc: Chrome's sign-in didn't get it either: no\n";
        let cases: [(&[&str], &str, bool); 13] = [
            // Signed in, used, and updated in place, however often Edit started since.
            (&[START, ANN, CAME, START], "ann", true),
            (&[START, ANN, CAME, START, ANN, START, ANN], "ann", true),
            (&[START, OUT, ANN_BY_CODE, CAME, START], "ann", true),
            // Never used.
            (&[START, ANN, NO, START], "ann", false),
            // Someone else's.
            (&[START, ANN, CAME, START, BEN], "ben", false),
            (&[START, ANN, CAME, OUT, BEN, START, BEN], "ben", false),
            (&[START, ANN, CAME, OUT, START], "ann", false),
            // Another sign-in under the same name may be another person's.
            (&[START, ANN, CAME, OUT, ANN, START, ANN], "ann", false),
            (&[START, ANN, CAME, ANN, START, ANN], "ann", false),
            (&[START, ANN, CAME, START, ANN_BY_CODE], "ann", false),
            // Nobody's named where it was used.
            (&[CAME], "ann", false),
            (&[CAME, START, ANN], "ann", false),
            (&[START, CAME, ANN], "ann", false),
        ];
        for (log, name, on) in cases {
            let home = tempfile::tempdir().unwrap();
            let home = home.path();
            std::fs::create_dir_all(home.join("logs")).unwrap();
            // Set-aside logs count, oldest first.
            let (old, new) = log.split_at(log.len() / 2);
            std::fs::write(home.join("logs/edit.log.1"), old.concat()).unwrap();
            std::fs::write(home.join("logs/edit.log"), new.concat()).unwrap();
            who::write(home, Some("id")).unwrap();
            assert!(!Choice::read(home).on, "reading it turns nothing on");
            carry(home, "id", name);
            assert_eq!(Choice::read(home).on, on, "{name}: {log:?}");
        }
    }
}
