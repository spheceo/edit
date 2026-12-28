//! Running other programs (tools.ts, isolate.ts): each child in a process
//! group of its own, or the media guardian's group for FFmpeg on a Mac.
//! Dropping the work that owns a child ends it (a request gone, a stop,
//! a timeout). Always on the blocking pool (`run_async`), never an async
//! worker: a child's wait and its pipes block.
//!
//! - Low priority (`low_priority`): background work's tools run at
//!   `nice -n 10`, as the engine's own (`util::BACKGROUND_NICE`): never an
//!   export, a preview or anything a person waits on.
//! - Heavy children on Linux (`heavy_command`; isolate.ts, Nov 30: systemd-oomd
//!   killed Edit's whole cgroup with every Chrome it had started): each in a
//!   transient scope of its own (`systemd-run --user --scope`) when the user's
//!   systemd makes them (`prepare` asks once), and with a high
//!   `oom_score_adj` the child sets itself, so the kernel and oomd take it
//!   before the server. The server asks for a low score for itself; without
//!   privilege Linux keeps the one it started with.
//! - A child killed outright (SIGKILL: the OOM killer's, oomd's) fails with
//!   words that say it's tried again by itself (`killed_words`).

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Serialize;

/// How far below everything else background work's tools run (nice).
pub const BACKGROUND_NICE: i32 = 10;
/// How long a tool may run before it's taken as stuck and ended.
pub const TOOL_TIME: Duration = Duration::from_secs(4 * 3600);
/// A heavy child's `oom_score_adj` (-1000..1000): the kernel's OOM killer takes it well before the server.
pub const CHILD_OOM_SCORE: i32 = 800;
/// What the server asks for itself; unprivileged, Linux keeps it where it started (usually 0).
pub const SERVER_OOM_SCORE: i32 = -500;
/// How often a child's end is looked for while it runs.
const POLL: Duration = Duration::from_millis(20);

/// `program` on PATH (or as given, when it's a path), if it's there.
pub fn which(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        let path = PathBuf::from(program);
        return path.is_file().then_some(path);
    }
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(program))
        .find(|candidate| is_program(candidate))
}

fn is_program(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// `command` started at background priority (`nice -n 10 …`); as it is where
/// there's no `nice` or the tool itself isn't there (so a missing tool still says so).
pub fn low_priority(command: &[String]) -> Vec<String> {
    static NICE: OnceLock<Option<String>> = OnceLock::new();
    let nice = NICE.get_or_init(|| {
        ["/usr/bin/nice", "/bin/nice"]
            .into_iter()
            .find(|path| Path::new(path).is_file())
            .map(str::to_owned)
    });
    let there = command
        .first()
        .is_some_and(|program| which(program).is_some());
    match nice {
        Some(nice) if there => [nice.clone(), "-n".to_owned(), BACKGROUND_NICE.to_string()]
            .into_iter()
            .chain(command.iter().cloned())
            .collect(),
        _ => command.to_vec(),
    }
}

/// What a heavy child is: its scope's name says it (`edit-chrome-<server pid>-<n>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeavyKind {
    Chrome,
    Render,
}

impl HeavyKind {
    fn name(self) -> &'static str {
        match self {
            Self::Chrome => "chrome",
            Self::Render => "render",
        }
    }
}

/// How heavy work is kept apart here, for `edit status` and the memory record.
#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Isolation {
    pub scopes: bool,
    pub child_score: Option<i32>,
    pub server_score: Option<i32>,
}

/// Whether heavy children get scopes of their own (unset: not asked yet, so none), and the server's score.
static ASKED: OnceLock<(bool, Option<i32>)> = OnceLock::new();
static MADE: AtomicU64 = AtomicU64::new(0);

/// Linux, once at the start (blocking): asks whether the user's systemd makes
/// scopes here, and asks for the server's low score.
pub fn prepare() {
    if !cfg!(target_os = "linux") || ASKED.get().is_some() {
        return;
    }
    let scopes = run(
        &[
            "systemd-run",
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            "--",
            "true",
        ]
        .map(str::to_owned),
        Duration::from_secs(5),
    )
    .is_ok_and(|done| done.status.success());
    let _ = std::fs::write("/proc/self/oom_score_adj", SERVER_OOM_SCORE.to_string());
    let score = std::fs::read_to_string("/proc/self/oom_score_adj")
        .ok()
        .and_then(|text| text.trim().parse::<i32>().ok());
    if ASKED.set((scopes, score)).is_ok() {
        crate::diag::info!(
            "isolate",
            "heavy work runs {}, out-of-memory score {CHILD_OOM_SCORE}; the server's is {}",
            if scopes {
                "in scopes of its own"
            } else {
                "in Edit's own cgroup (the user's systemd makes no scopes here)"
            },
            score.map_or_else(|| "unknown".to_owned(), |score| score.to_string())
        );
    }
}

/// How heavy work is kept apart here.
pub fn isolation() -> Isolation {
    let (scopes, server_score) = ASKED.get().copied().unwrap_or((false, None));
    Isolation {
        scopes,
        child_score: cfg!(target_os = "linux").then_some(CHILD_OOM_SCORE),
        server_score,
    }
}

/// `command` started as a heavy child of `kind` (Linux: its own scope when
/// there are scopes, and a high out-of-memory score); as it is elsewhere, or
/// when its program isn't there (so its absence still says so).
pub fn heavy_command(command: &[String], kind: HeavyKind) -> Vec<String> {
    let Some(program) = command.first() else {
        return Vec::new();
    };
    if !cfg!(target_os = "linux") || which(program).is_none() {
        return command.to_vec();
    }
    let mut scored = vec![
        "/bin/sh".to_owned(),
        "-c".to_owned(),
        format!("echo {CHILD_OOM_SCORE} > /proc/self/oom_score_adj 2>/dev/null; exec \"$@\""),
        format!("edit-{}", kind.name()),
    ];
    scored.extend(command.iter().cloned());
    if !isolation().scopes {
        return scored;
    }
    let made = MADE.fetch_add(1, Ordering::Relaxed) + 1;
    let mut scoped: Vec<String> = ["systemd-run", "--user", "--scope", "--quiet", "--collect"]
        .map(str::to_owned)
        .to_vec();
    scoped.push(format!(
        "--unit=edit-{}-{}-{made}",
        kind.name(),
        std::process::id()
    ));
    scoped.push("--".to_owned());
    scoped.extend(scored);
    scoped
}

/// A killed child's failure: taken as passing (tried again by itself).
pub fn killed_words(what: &str) -> String {
    format!("{what} was killed by the system (SIGKILL), most likely short of memory; Edit tries it again by itself")
}

/// What a tool that couldn't trust an address says, for FFmpeg's own last line ("Input/output error") reads as a dropped
/// connection and was tried again for hours without a word (failure.rs takes this one to the person).
const UNTRUSTED: &str = "This computer couldn't verify the certificate of the address the footage is read from. Check its date and time and its network, then try again.";

/// The last non-empty line a tool wrote: what it says went wrong.
pub fn last_line(stderr: &str, fallback: &str) -> String {
    if stderr.contains("not correctly signed by the trusted CA")
        || stderr.contains("certificate verify failed")
    {
        return UNTRUSTED.to_owned();
    }
    edit_engine::util::last_line(stderr, fallback).to_owned()
}

/// A child ended when dropped before it exits, with its descendants if it has a private group.
pub struct Group {
    child: Child,
    done: bool,
    guarded: bool,
}

impl Group {
    /// Starts `command` (stdin closed unless `command` says otherwise).
    pub fn spawn(mut command: Command) -> std::io::Result<Self> {
        let guarded = edit_engine::util::guard_media_child(&mut command);
        #[cfg(unix)]
        if !guarded {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        Ok(Self {
            child: command.spawn()?,
            done: false,
            guarded,
        })
    }

    /// A command for `argv` (program first), stdin closed.
    pub fn command(argv: &[String]) -> std::io::Result<Command> {
        let (program, args) = argv.split_first().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "no program to run")
        })?;
        let mut command = Command::new(program);
        edit_engine::util::configure_tool(&mut command);
        command.args(args).stdin(Stdio::null());
        Ok(command)
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn child(&mut self) -> &mut Child {
        &mut self.child
    }

    /// Ends and reaps the child, also ending its group when it has a private one.
    pub fn kill(&mut self) {
        if self.done {
            return;
        }
        #[cfg(unix)]
        {
            if !self.guarded {
                let pid = self.child.id() as libc::pid_t;
                // SAFETY: kill only sends a signal; a negative pid names the group the child leads.
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                }
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.done = true;
    }

    /// Its exit, once it has ended; `None` while it runs.
    pub fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        let status = self.child.try_wait()?;
        if status.is_some() {
            self.done = true;
        }
        Ok(status)
    }

    /// Waits for it to end until `deadline`; `None` (still running) after.
    pub fn wait_until(&mut self, deadline: Instant) -> std::io::Result<Option<ExitStatus>> {
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(Some(status));
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            std::thread::sleep(POLL.min(deadline - now));
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if !self.done && !matches!(self.child.try_wait(), Ok(Some(_))) {
            self.kill();
        }
    }
}

/// What a finished run wrote and how it ended.
#[derive(Debug)]
pub struct Output {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Output {
    pub fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// Arguments for Edit's engine-selected FFmpeg, including the executable.
pub(crate) fn ffmpeg_argv(rest: &[&str]) -> Vec<String> {
    let mut argv = Vec::with_capacity(1 + rest.len());
    argv.push(edit_engine::util::ffmpeg().to_string_lossy().into_owned());
    argv.extend(rest.iter().copied().map(str::to_owned));
    argv
}

/// Keep the host's bundled-or-PATH selection for commands assembled here
/// before the engine has been initialised.
pub(crate) fn quiet_argv(rest: &[&str]) -> Vec<String> {
    let mut argv = vec![crate::config::tool("ffmpeg").to_string_lossy().into_owned()];
    argv.extend(
        edit_engine::util::QUIET
            .into_iter()
            .chain(rest.iter().copied())
            .map(str::to_owned),
    );
    argv
}

/// Input options belong to one source. In particular a local file never
/// inherits permission to use network protocols from the preceding URL.
pub(crate) fn input_options(path: &Path) -> Vec<String> {
    edit_engine::util::input_args(path)
        .map(str::to_owned)
        .collect()
}

/// For reads that leave local inputs on the demuxer's default protocols.
pub(crate) fn remote_options(path: &Path) -> Vec<String> {
    if edit_engine::util::is_url(path) {
        input_options(path)
    } else {
        Vec::new()
    }
}

/// Runs `argv` to its end within `time` (blocking: the blocking pool's), stdin
/// closed; its group ended when the time runs out (a `TimedOut` error).
pub fn run(argv: &[String], time: Duration) -> std::io::Result<Output> {
    let mut command = Group::command(argv)?;
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut group = Group::spawn(command)?;
    let stdout = edit_engine::util::drain_bytes(group.child().stdout.take());
    let stderr = edit_engine::util::drain_bytes(group.child().stderr.take());
    let status = group.wait_until(Instant::now() + time)?;
    let Some(status) = status else {
        group.kill();
        return Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!(
                "{} took longer than {} s and was ended",
                argv.first().map_or("a tool", String::as_str),
                time.as_secs()
            ),
        ));
    };
    Ok(Output {
        status,
        stdout: edit_engine::util::drained(stdout),
        stderr: edit_engine::util::drained(stderr),
    })
}

/// `run` on the blocking pool.
pub async fn run_async(argv: Vec<String>, time: Duration) -> std::io::Result<Output> {
    crate::spawn_blocking(move || run(&argv, time))
        .await
        .map_err(std::io::Error::other)?
}

/// A child's stdout as text when it ended well within `time`; `None` otherwise (blocking).
pub fn output_of(argv: &[&str], time: Duration) -> Option<String> {
    let argv: Vec<String> = argv.iter().map(|arg| (*arg).to_owned()).collect();
    run(&argv, time)
        .ok()
        .filter(|done| done.status.success())
        .map(|done| done.stdout_text())
}

/// Children started and still running, by key: one per key, ended on `stop`.
#[derive(Default)]
pub struct Held {
    children: Mutex<Vec<(String, Group)>>,
}

impl Held {
    /// Whether `key`'s child is running.
    pub fn running(&self, key: &str) -> bool {
        let mut children = self.children.lock();
        children.retain_mut(|(_, group)| matches!(group.try_wait(), Ok(None)));
        children.iter().any(|(held, _)| held == key)
    }

    pub fn hold(&self, key: &str, group: Group) {
        self.children.lock().push((key.to_owned(), group));
    }

    /// Ends `key`'s child, if one runs.
    pub fn end(&self, key: &str) {
        let gone: Vec<(String, Group)> = {
            let mut children = self.children.lock();
            let (gone, kept): (Vec<_>, Vec<_>) =
                children.drain(..).partition(|(held, _)| held == key);
            *children = kept;
            gone
        };
        drop(gone);
    }

    /// Ends every child.
    pub fn stop(&self) {
        let gone: Vec<(String, Group)> = self.children.lock().drain(..).collect();
        drop(gone);
    }
}

#[cfg(all(test, unix))]
#[path = "../tests/common/program.rs"]
mod program;
#[cfg(all(test, unix))]
pub(crate) use program::test_program;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_input_options_never_carry_over_to_a_local_file() {
        for url in [
            "https://media.invalid/watch",
            "http://127.0.0.1:7700/preview",
        ] {
            let path = Path::new(url);
            let remote = input_options(path);
            assert_eq!(remote_options(path), remote);
            assert!(remote.iter().any(|arg| arg == "-rw_timeout"));
            assert!(remote.iter().any(|arg| arg.contains("https")));
            let local = Path::new("camera file.mp4");
            assert_eq!(input_options(local), ["-protocol_whitelist", "file,pipe"]);
            assert!(remote_options(local).is_empty());
        }
        let command = quiet_argv(&["-y", "-i", "camera file.mp4"]);
        assert_eq!(command[0], crate::config::tool("ffmpeg").to_string_lossy());
        assert_eq!(
            &command[1..],
            [
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-i",
                "camera file.mp4"
            ]
        );
    }

    #[test]
    fn last_lines_and_killed_words() {
        assert_eq!(last_line("one\ntwo\n\n  \n", "x"), "two");
        assert_eq!(last_line("", "ffmpeg failed"), "ffmpeg failed");
        let untrusted = last_line(
            "[tls @ 0x1] The certificate is not correctly signed by the trusted CA.\nError opening input files: Input/output error\n",
            "x",
        );
        assert_eq!(
            crate::failure::surely_words(&untrusted),
            Some(crate::failure::Kind::Person)
        );
        assert!(killed_words("Chrome").starts_with("Chrome was killed by the system (SIGKILL)"));
    }

    #[cfg(unix)]
    #[test]
    fn a_run_ends_its_group_on_time() {
        let argv: Vec<String> = ["/bin/sh", "-c", "sleep 30 & sleep 30"]
            .map(str::to_owned)
            .to_vec();
        let started = Instant::now();
        let error = run(&argv, Duration::from_millis(200)).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(5));
        let done = run(
            &["/bin/sh", "-c", "echo out; echo err >&2; exit 3"].map(str::to_owned),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(done.stdout_text(), "out\n");
        assert_eq!(done.stderr_text(), "err\n");
        assert_eq!(done.status.code(), Some(3));
    }

    #[test]
    fn heavy_and_low_commands_keep_a_missing_program_as_it_is() {
        let missing = vec!["edit-no-such-program".to_owned(), "-x".to_owned()];
        assert_eq!(low_priority(&missing), missing);
        assert_eq!(heavy_command(&missing, HeavyKind::Chrome), missing);
        if cfg!(target_os = "linux") && which("sh").is_some() {
            let shell = vec!["sh".to_owned()];
            let heavy = heavy_command(&shell, HeavyKind::Render);
            assert!(heavy.iter().any(|arg| arg == "edit-render"));
            assert_eq!(heavy.last().map(String::as_str), Some("sh"));
        }
    }
}
