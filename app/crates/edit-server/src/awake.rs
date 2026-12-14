//! Keeps the machine awake while Edit works (awake.ts): an import, an export
//! or an agent's turn left running while the editor walks away used to stop
//! when the Mac slept. macOS's `caffeinate -i -s -w <pid>` holds off idle
//! sleep (and sleep on power) while it runs, and ends by itself if Edit does;
//! on Linux systemd's inhibitor lock does the same, held by a `tail --pid`
//! that ends with Edit. Looked at every 15 s; the holder is ended (its group
//! killed) once nothing runs, and when the server stops.
//!
//! In host mode with nothing running, the machine is still meant to be
//! reachable from the phone: a Mac on power doesn't sleep (`caffeinate -s`
//! alone), Linux doesn't idle-suspend.

use std::time::Duration;

use parking_lot::Mutex;

use crate::process::Group;

/// How often what's running is looked at.
pub const EVERY: Duration = Duration::from_secs(15);

/// "work": something runs; "reachable": host mode, nothing running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    Work,
    Reachable,
}

/// What holds the machine awake until it's killed or Edit ends; `None` where there's nothing to.
pub fn holder(why: &str, kind: Hold, has_inhibit: bool) -> Option<Vec<String>> {
    let pid = std::process::id().to_string();
    if cfg!(target_os = "macos") {
        let mut argv = vec!["/usr/bin/caffeinate".to_owned()];
        match kind {
            Hold::Work => argv.extend(["-i".to_owned(), "-s".to_owned()]),
            Hold::Reachable => argv.push("-s".to_owned()),
        }
        argv.extend(["-w".to_owned(), pid]);
        return Some(argv);
    }
    if cfg!(target_os = "linux") && has_inhibit {
        return Some(vec![
            "systemd-inhibit".to_owned(),
            format!(
                "--what={}",
                match kind {
                    Hold::Work => "idle:sleep",
                    Hold::Reachable => "idle",
                }
            ),
            "--who=Edit".to_owned(),
            format!("--why={why}"),
            "--mode=block".to_owned(),
            "tail".to_owned(),
            format!("--pid={pid}"),
            "-f".to_owned(),
            "/dev/null".to_owned(),
        ]);
    }
    None
}

/// The holder running now, if any.
#[derive(Default)]
pub struct Awake {
    held: Mutex<Option<(Group, Hold)>>,
}

impl Awake {
    /// Holds the machine awake for `why` (a blocking spawn: the caller is on the blocking pool).
    fn hold(&self, why: &str, kind: Hold) {
        let mut held = self.held.lock();
        if held.as_ref().is_some_and(|(_, was)| *was == kind) {
            return;
        }
        // Another kind: the old one ends first (dropping it kills its group).
        *held = None;
        let has_inhibit = crate::process::which("systemd-inhibit").is_some();
        let Some(argv) = holder(why, kind, has_inhibit) else {
            return;
        };
        let machine = crate::config::machine_name().unwrap_or_else(|| "this computer".to_owned());
        let started = Group::command(&argv).and_then(|mut command| {
            command
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            Group::spawn(command)
        });
        match started {
            Ok(group) => {
                *held = Some((group, kind));
                crate::diag::info(
                    "awake",
                    &match kind {
                        Hold::Work => format!("keeping {machine} awake: {why}"),
                        Hold::Reachable => format!("keeping {machine} reachable: {why}"),
                    },
                );
            }
            Err(error) => {
                crate::diag::warn("awake", &format!("couldn't keep {machine} awake: {error}"));
            }
        }
    }

    /// Lets the machine sleep again.
    pub fn release(&self, say: bool) {
        let was = self.held.lock().take();
        if was.is_some() && say {
            let machine =
                crate::config::machine_name().unwrap_or_else(|| "this computer".to_owned());
            crate::diag::info(
                "awake",
                &format!("nothing running: {machine} may sleep again"),
            );
        }
    }

    /// One look (blocking): `working` is what runs (none: nothing), `reachable` whether host mode is on.
    pub fn look(&self, working: Option<&str>, reachable: bool) {
        match working {
            Some(why) => self.hold(why, Hold::Work),
            None if reachable => self.hold("host mode: reachable from the phone", Hold::Reachable),
            None => self.release(true),
        }
    }

    /// Whether something holds the machine awake now.
    pub fn holding(&self) -> Option<Hold> {
        self.held.lock().as_ref().map(|(_, kind)| *kind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holders_are_the_systems_own() {
        let work = holder("exporting", Hold::Work, true);
        if cfg!(target_os = "linux") {
            let work = work.unwrap();
            assert_eq!(work.first().map(String::as_str), Some("systemd-inhibit"));
            assert!(work.contains(&"--what=idle:sleep".to_owned()));
            assert!(work.contains(&"--why=exporting".to_owned()));
            assert_eq!(holder("x", Hold::Work, false), None);
            let reachable = holder("x", Hold::Reachable, true).unwrap();
            assert!(reachable.contains(&"--what=idle".to_owned()));
        } else if cfg!(target_os = "macos") {
            assert_eq!(work.unwrap().get(1).map(String::as_str), Some("-i"));
        }
    }
}
