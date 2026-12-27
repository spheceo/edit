//! Child processes used by the agent providers. Each provider owns its protocol,
//! credentials and permissions. This module owns pipes, time limits and cleanup.
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

pub const CHECK: Duration = Duration::from_secs(20);
const STDERR_KEPT: usize = 8 * 1024;
const EXIT_GRACE: Duration = Duration::from_secs(5);

/// An explicit binary is exclusive. Never fall back to a real account when
/// the named program (including a test stand-in) is missing.
pub(crate) fn find(
    given: Option<&Path>,
    candidates: fn() -> Vec<PathBuf>,
    runs: fn(&Path) -> bool,
) -> Option<PathBuf> {
    match given {
        Some(path) => runs(path).then(|| path.to_owned()),
        None => candidates().into_iter().find(|path| runs(path)),
    }
}

pub fn runs(binary: &Path) -> bool {
    binary.is_file() && run_check(binary, &["--version"], CHECK).0 == Some(0)
}

/// Simultaneous turns share one successful lookup per provider. Replacement
/// also replaces its lock, so a late check cannot populate the new cache.
#[derive(Default)]
pub(crate) struct Binary(Mutex<Arc<Installation>>);

#[derive(Default)]
struct Installation {
    given: Option<PathBuf>,
    found: tokio::sync::Mutex<Option<(Instant, PathBuf)>>,
}

impl Binary {
    pub fn set(&self, given: Option<PathBuf>) {
        *self.0.lock() = Arc::new(Installation {
            given,
            ..Installation::default()
        });
    }

    pub fn invalidate(&self) {
        let mut old = self.0.lock();
        *old = Arc::new(Installation {
            given: old.given.clone(),
            ..Installation::default()
        });
    }

    pub async fn get(&self, lookup: fn(Option<&Path>) -> Option<PathBuf>) -> Option<PathBuf> {
        let selected = self.0.lock().clone();
        let mut cache = selected.found.lock().await;
        if let Some((_, path)) = cache
            .as_ref()
            .filter(|(at, _)| at.elapsed() < Duration::from_secs(300))
        {
            return Some(path.clone());
        }
        let given = selected.given.clone();
        let path = tokio::task::spawn_blocking(move || lookup(given.as_deref()))
            .await
            .ok()
            .flatten()?;
        *cache = Some((Instant::now(), path.clone()));
        Some(path)
    }
}

pub fn run_check(binary: &Path, args: &[&str], time: Duration) -> (Option<i32>, String) {
    check(std::process::Command::new(binary), args, time)
}

/// A blocking version or sign-in check, with the provider's environment already applied.
pub(crate) fn check(
    mut command: std::process::Command,
    args: &[&str],
    time: Duration,
) -> (Option<i32>, String) {
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let Ok(mut group) = crate::process::Group::spawn(command) else {
        return (None, String::new());
    };
    let stdout = group.child().stdout.take();
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        if let Some(mut pipe) = stdout {
            let _ = std::io::Read::read_to_end(&mut pipe, &mut out);
        }
        out
    });
    let status = group.wait_until(Instant::now() + time).ok().flatten();
    if status.is_none() {
        group.kill();
    }
    let out = String::from_utf8_lossy(&reader.join().unwrap_or_default()).into_owned();
    (status.and_then(|status| status.code()), out)
}

/// Common fields of the result consumed by the chat. Each translator counts
/// the events in its own protocol, including which tokens were cached.
#[derive(Default)]
pub(crate) struct Totals {
    model: String,
    started_ms: u64,
    pub calls: u32,
    pub last_text: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Totals {
    pub fn new(model: String) -> Self {
        Self {
            model,
            started_ms: crate::files::now_ms(),
            ..Self::default()
        }
    }

    pub fn result(
        &self,
        session: Option<String>,
        elapsed_ms: u64,
        turns: u32,
        cost: f64,
        reason: &str,
        error: Option<String>,
    ) -> Value {
        let duration = if elapsed_ms > 0 {
            elapsed_ms
        } else {
            crate::files::now_ms().saturating_sub(self.started_ms)
        };
        let mut out = json!({
            "type": "result",
            "subtype": if error.is_some() { "error_during_execution" } else { "success" },
            "is_error": error.is_some(),
            "duration_ms": duration,
            "duration_api_ms": duration,
            "num_turns": turns.max(self.calls),
            "result": self.last_text,
            "session_id": session,
            "total_cost_usd": cost,
            "model": self.model,
            "stop_reason": reason,
            "usage": {
                "input_tokens": self.input,
                "output_tokens": self.output,
                "cache_read_input_tokens": self.cache_read,
                "cache_creation_input_tokens": self.cache_write,
            },
        });
        if let (Some(error), Some(fields)) = (error, out.as_object_mut()) {
            fields.insert("errors".into(), json!([error]));
        }
        out
    }
}

pub(crate) struct Process {
    pub stdin: Arc<tokio::sync::Mutex<Option<ChildStdin>>>,
    child: Mutex<Option<Child>>,
    pub pid: Option<u32>,
    stderr: Arc<Mutex<String>>,
    closed: AtomicBool,
}

impl Process {
    pub fn spawn(mut command: Command) -> std::io::Result<(Self, Option<ChildStdout>)> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn()?;
        let stdout = child.stdout.take();
        let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take()));
        let stderr = Arc::new(Mutex::new(String::new()));
        if let Some(mut pipe) = child.stderr.take() {
            let kept = Arc::clone(&stderr);
            tokio::spawn(async move {
                let mut buffer = [0_u8; 4096];
                while let Ok(read) = pipe.read(&mut buffer).await {
                    if read == 0 {
                        break;
                    }
                    let mut text = kept.lock();
                    text.push_str(&String::from_utf8_lossy(buffer.get(..read).unwrap_or(&[])));
                    if text.len() > STDERR_KEPT {
                        let cut = text.len() - STDERR_KEPT;
                        let at = (cut..text.len())
                            .find(|at| text.is_char_boundary(*at))
                            .unwrap_or(text.len());
                        text.drain(..at);
                    }
                }
            });
        }
        Ok((
            Self {
                stdin,
                stderr,
                pid: child.id(),
                child: Mutex::new(Some(child)),
                closed: AtomicBool::new(false),
            },
            stdout,
        ))
    }

    /// How the process exited once its output ended, when that wasn't normally; one still there after `EXIT_GRACE`
    /// is left for `finish` to end.
    pub async fn exit_failure(&self) -> Option<String> {
        let mut child = self.child.lock().take()?;
        match tokio::time::timeout(EXIT_GRACE, child.wait()).await {
            Ok(Ok(status)) => (!status.success()).then(|| status.to_string()),
            Ok(Err(_)) => None,
            Err(_) => {
                *self.child.lock() = Some(child);
                None
            }
        }
    }

    /// Used after the provider's interrupt request or when it has no such request.
    pub async fn interrupt(&self, time: Duration) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.kill_group();
        self.wait(time).await;
    }

    async fn wait(&self, time: Duration) {
        let child = self.child.lock().take();
        if let Some(mut child) = child {
            if tokio::time::timeout(time, child.wait()).await.is_err() {
                self.kill_group();
                let _ = child.start_kill();
                let _ = child.wait().await;
            }
        }
    }

    /// No more input: its stdin closed, so it ends once it's done.
    pub async fn end_input(&self) {
        self.stdin.lock().await.take();
    }

    /// Ends it now, and everything it started (its process group).
    pub fn close(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.kill_group();
        if let Some(mut child) = self.child.lock().take() {
            let _ = child.start_kill();
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
        }
    }

    /// Waits for its exit (a few seconds), then makes sure nothing it started stays behind.
    pub async fn finish(&self) {
        self.end_input().await;
        self.wait(EXIT_GRACE).await;
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.kill_group();
        }
    }

    fn kill_group(&self) {
        #[cfg(unix)]
        if let Some(pid) = self.pid.and_then(|pid| libc::pid_t::try_from(pid).ok()) {
            // SAFETY: kill only sends a signal; a negative pid names the group the child leads.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }

    /// The last of what it wrote to stderr.
    pub fn stderr(&self) -> String {
        self.stderr.lock().trim().to_owned()
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if !self.closed.load(Ordering::Acquire) {
            self.kill_group();
        }
    }
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn simultaneous_turns_share_a_lookup_but_never_another_installations_result() {
        use std::sync::atomic::AtomicUsize;
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        fn lookup(given: Option<&Path>) -> Option<PathBuf> {
            CALLS.fetch_add(1, Ordering::Relaxed);
            given.map(Path::to_owned)
        }
        let binary = Binary::default();
        binary.set(Some("first".into()));
        let (first, other) = tokio::join!(binary.get(lookup), binary.get(lookup));
        assert_eq!(first, Some("first".into()));
        assert_eq!(other, first);
        assert_eq!(CALLS.load(Ordering::Relaxed), 1);
        binary.invalidate();
        assert_eq!(binary.get(lookup).await, first);
        binary.set(Some("second".into()));
        assert_eq!(binary.get(lookup).await, Some("second".into()));
        assert_eq!(CALLS.load(Ordering::Relaxed), 3);
        assert_eq!(
            find(
                Some(Path::new("missing")),
                || vec!["real".into()],
                |p| p == Path::new("real")
            ),
            None
        );
    }

    fn shell(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    #[tokio::test]
    async fn closing_input_delivers_eof_and_keeps_the_tail_of_errors() {
        let (process, _) =
            Process::spawn(shell("read line || printf '%09000d-done' 0 >&2")).unwrap();
        process.end_input().await;
        tokio::time::timeout(EXIT_GRACE, async {
            while !process.stderr().ends_with("-done") {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(process.stderr().len(), STDERR_KEPT);
        process.finish().await;
        process.close();
    }

    #[tokio::test]
    async fn interruption_reaps_the_process_and_can_be_repeated() {
        let (process, _) = Process::spawn(shell("read line")).unwrap();
        tokio::time::timeout(EXIT_GRACE, process.interrupt(Duration::from_secs(1)))
            .await
            .unwrap();
        assert!(process.child.lock().is_none());
        process.interrupt(Duration::from_secs(1)).await;
        process.finish().await;
    }
}
