//! Whether the person lets Edit use Chrome's YouTube sign-in, and which profile's: `<home>/youtube-sign-in.json`. No
//! file, or one that can't be read, is off.
//!
//! Before Dec 23 it was simply used. A Mac where a video already came in with it keeps it on: the person had answered
//! the Keychain's dialog for it, and its log says so. Looked for once; a PC's keyring never asked, so there it's off.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::Profile;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Choice {
    pub on: bool,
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

impl Choice {
    pub fn read(home: &Path) -> Self {
        match std::fs::read(file(home)) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let used = cfg!(target_os = "macos") && used_before(&home.join("logs"));
                let choice = Self {
                    on: used,
                    allowed: used.then_some(true),
                    ..Self::default()
                };
                let _turn = WRITING.lock();
                // Turned on or off meanwhile: that stands.
                if !file(home).exists() {
                    let _ = choice.write(home);
                }
                choice
            }
            Err(_) => Self::default(),
        }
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
        let kept = std::fs::read(file(home))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok());
        if let Some(mut choice) = kept.filter(|choice| choice.on) {
            change(&mut choice);
            let _ = choice.write(home);
        }
    }
}

/// Turns the sign-in off and forgets the profile: nothing of Chrome's is read again.
pub fn turn_off(home: &Path) -> Result<(), String> {
    Choice::default().save(home).map_err(|e| e.to_string())
}

/// Whether a kept log says a video was had with the sign-in.
fn used_before(logs: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(logs) else {
        return false;
    };
    entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("edit.log"))
        .filter_map(|entry| std::fs::File::open(entry.path()).ok())
        .any(|file| {
            BufReader::new(file)
                .split(b'\n')
                .map_while(Result::ok)
                .any(|line| {
                    let line = String::from_utf8_lossy(&line);
                    line.contains("it came in with Chrome's sign-in")
                        || line.contains("it was answered with Chrome's sign-in")
                })
        })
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

    #[test]
    fn a_log_that_says_a_video_came_in_with_it_is_the_evidence() {
        let logs = tempfile::tempdir().unwrap();
        let say = |name: &str, line: &str| std::fs::write(logs.path().join(name), line).unwrap();
        say(
            "edit.log",
            "10:00 WARN [youtube] abc: Chrome's sign-in didn't get it either: no\n",
        );
        say("other.txt", "it came in with Chrome's sign-in\n");
        assert!(!used_before(logs.path()));
        say(
            "edit.log.1",
            "x\n10:00 INFO [youtube] abc: every route met YouTube's bot check; it came in with Chrome's sign-in\n",
        );
        assert!(used_before(logs.path()));
        say("edit.log.1", "10:00 INFO [youtube] abc: every way met YouTube's bot check; it was answered with Chrome's sign-in\n");
        assert!(used_before(logs.path()));
        assert!(!used_before(&logs.path().join("none")));
    }
}
