//! Child processes used by the agent providers. Each provider owns its protocol,
//! credentials and permissions. This module owns pipes, time limits and cleanup.
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

pub const CHECK: Duration = Duration::from_secs(20);
const STDERR_KEPT: usize = 8 * 1024;
const EXIT_GRACE: Duration = Duration::from_secs(5);

type Printed = (Option<i32>, String);

pub(crate) struct Cli {
    pub name: &'static str,
    pub dirs: &'static [&'static str],
    pub missing: &'static str,
    pub run: fn(&Path, &[&str], Duration) -> Printed,
    pub status: fn(&Path, Option<String>) -> Value,
    pub retry: Duration,
}

impl Cli {
    fn candidates(&self) -> Vec<PathBuf> {
        let home = crate::files::user_home();
        let key = format!("EDIT_{}", self.name.to_ascii_uppercase());
        let mut out = Vec::new();
        if let Ok(value) = std::env::var(key) {
            if !value.is_empty() {
                out.push(PathBuf::from(value));
            }
        }
        let installed = self.dirs.iter().map(|dir| home.join(dir).join(self.name));
        for path in crate::process::which(self.name)
            .into_iter()
            .chain(installed)
        {
            crate::push_unique(&mut out, path);
        }
        out
    }

    pub fn version(&self, path: &Path) -> Option<String> {
        let (status, out) = (self.run)(path, &["--version"], CHECK);
        (status == Some(0)).then(|| out.trim().to_owned())
    }

    /// A named binary (including a test stand-in) is exclusive.
    /// A fresh lookup already ran --version. Use that result on the same request.
    fn locate(&self, given: Option<&Path>) -> Option<(PathBuf, String)> {
        let probe = |path: &Path| {
            if !path.is_file() {
                return None;
            }
            self.version(path).map(|version| (path.to_owned(), version))
        };
        match given {
            Some(path) => probe(path),
            None => self.candidates().iter().find_map(|p| probe(p)),
        }
    }

    pub fn find(&self, given: Option<&Path>) -> Option<PathBuf> {
        self.locate(given).map(|(path, _)| path)
    }

    pub fn login(
        &self,
        path: &Path,
        fresh: Option<String>,
        args: &[&str],
    ) -> (Option<String>, Printed) {
        let login = || (self.run)(path, args, CHECK);
        if fresh.is_some() {
            return (fresh, login());
        }
        std::thread::scope(|scope| {
            let status = scope.spawn(login);
            (self.version(path), status.join().unwrap_or_default())
        })
    }

    pub fn optional_status(
        &self,
        label: &str,
        path: &Path,
        version: Option<String>,
        error: Option<&str>,
    ) -> Value {
        let provider = self.name;
        let path = path.to_string_lossy();
        let Some(version) = version else {
            let error =
                format!("{label} didn't start. Open a terminal and run `{provider} --version`.");
            return json!({ "provider": provider, "ready": false, "state": "error", "error": error, "path": path });
        };
        match error {
            Some(error) => {
                json!({ "provider": provider, "ready": false, "state": "logged_out", "error": error, "path": path, "version": version })
            }
            None => {
                json!({ "provider": provider, "ready": true, "state": "ready", "path": path, "version": version })
            }
        }
    }
}

/// A provider's path and readiness belong to the same installation. Replacing it
/// immediately detaches pending checks as well as cached results.
pub(crate) struct Binary {
    cli: &'static Cli,
    selected: Mutex<Arc<Installation>>,
}

#[derive(Default)]
struct Installation {
    given: Option<PathBuf>,
    found: tokio::sync::Mutex<Option<(Instant, PathBuf)>>,
    status: tokio::sync::Mutex<Option<(Instant, Value)>>,
}

impl Installation {
    async fn locate(&self, cli: &'static Cli) -> Option<(PathBuf, Option<String>)> {
        let mut cache = self.found.lock().await;
        if let Some((_, path)) = cache
            .as_ref()
            .filter(|(at, _)| at.elapsed() < Duration::from_secs(300))
        {
            return Some((path.clone(), None));
        }
        let given = self.given.clone();
        let (path, version) = crate::blocking_default(move || cli.locate(given.as_deref())).await?;
        *cache = Some((Instant::now(), path.clone()));
        Some((path, Some(version)))
    }

    async fn status(&self, cli: &'static Cli, ready_for: Duration) -> Value {
        let mut cache = self.status.lock().await;
        if let Some((at, value)) = &*cache {
            let ttl = if value.get("ready").and_then(Value::as_bool) == Some(true) {
                ready_for
            } else {
                cli.retry
            };
            if at.elapsed() < ttl {
                return value.clone();
            }
        }
        let status=match self.locate(cli).await {
            Some((path, version))=>crate::spawn_blocking(move||(cli.status)(&path,version)).await.ok(),
            None=>None,
        }.unwrap_or_else(||json!({ "provider": cli.name, "ready": false, "state": "missing", "error": cli.missing }));
        *cache = Some((Instant::now(), status.clone()));
        status
    }
}

impl Binary {
    pub fn new(cli: &'static Cli) -> Self {
        Self {
            cli,
            selected: Default::default(),
        }
    }
    pub fn set(&self, given: Option<PathBuf>) {
        *self.selected.lock() = Arc::new(Installation {
            given,
            ..Installation::default()
        });
    }

    pub fn invalidate(&self) {
        let mut old = self.selected.lock();
        *old = Arc::new(Installation {
            given: old.given.clone(),
            ..Installation::default()
        });
    }

    pub async fn get(&self) -> Option<PathBuf> {
        let selected = self.selected.lock().clone();
        let (path, _) = selected.locate(self.cli).await?;
        Arc::ptr_eq(&selected, &self.selected.lock()).then_some(path)
    }

    pub async fn status(&self, ready_for: Duration) -> Value {
        loop {
            let selected = self.selected.lock().clone();
            let status = selected.status(self.cli, ready_for).await;
            if Arc::ptr_eq(&selected, &self.selected.lock()) {
                return status;
            }
        }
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
    let reader = edit_engine::util::drain_bytes(group.child().stdout.take());
    let status = group.wait_until(Instant::now() + time).ok().flatten();
    if status.is_none() {
        group.kill();
    }
    let out = String::from_utf8_lossy(&edit_engine::util::drained(reader)).into_owned();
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

/// Match a control reply to its request. Dropping the request (a timeout
/// or cancellation) unregisters it. Once stdout ends no new wait can start.
type AnswerMap<K> = std::collections::HashMap<K, tokio::sync::oneshot::Sender<Value>>;
pub(crate) struct Replies<K> {
    pending: Mutex<Option<AnswerMap<K>>>,
}

struct Pending<'a, K: Eq + std::hash::Hash>(&'a Replies<K>, K);
impl<K: Eq + std::hash::Hash> Drop for Pending<'_, K> {
    fn drop(&mut self) {
        if let Some(map) = self.0.pending.lock().as_mut() {
            map.remove(&self.1);
        }
    }
}
impl<K: Eq + std::hash::Hash + Clone> Replies<K> {
    pub fn open() -> Arc<Self> {
        Arc::new(Self {
            pending: Mutex::new(Some(AnswerMap::new())),
        })
    }
    pub async fn ask(
        &self,
        id: K,
        send: impl std::future::Future<Output = Result<(), String>>,
        closed: &str,
    ) -> Result<Value, String> {
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        self.pending
            .lock()
            .as_mut()
            .ok_or(closed)?
            .insert(id.clone(), tx);
        let _pending = Pending(self, id);
        tokio::select! {
            biased;
            result=send=>{result?;rx.await},
            reply=&mut rx=>reply,
        }
        .map_err(|_| closed.to_owned())
    }
    pub fn answer(&self, id: &K, reply: Value) {
        if let Some(tx) = self.pending.lock().as_mut().and_then(|map| map.remove(id)) {
            let _ = tx.send(reply);
        }
    }
    pub fn close(&self) {
        self.pending.lock().take();
    }
}

pub(crate) struct Input {
    pipe: tokio::sync::Mutex<Option<ChildStdin>>,
    provider: &'static str,
}

impl Input {
    pub async fn json(&self, message: &Value) -> Result<(), String> {
        self.line(message.to_string(), false).await
    }

    pub async fn line(&self, mut line: String, last: bool) -> Result<(), String> {
        line.push('\n');
        let mut held = self.pipe.lock().await;
        // A cancelled write can leave a partial line. Return the pipe only
        // after the entire message is flushed, never on error or cancellation.
        let mut pipe = held
            .take()
            .ok_or_else(|| format!("{}'s input is closed", self.provider))?;
        let failed = |error| format!("writing to {}: {error}", self.provider);
        pipe.write_all(line.as_bytes()).await.map_err(failed)?;
        pipe.flush().await.map_err(failed)?;
        if !last {
            *held = Some(pipe);
        }
        Ok(())
    }
}

/// Read complete JSON events, ignoring warnings without losing the next
/// message. Leave protocol dispatch and permission checks to each provider.
pub(crate) struct Messages {
    reader: BufReader<ChildStdout>,
    line: Vec<u8>,
}

impl Messages {
    pub async fn next(&mut self) -> Option<Value> {
        loop {
            self.line.clear();
            if self.reader.read_until(b'\n', &mut self.line).await.ok()? == 0 {
                return None;
            }
            if let Ok(message) = serde_json::from_slice(&self.line) {
                return Some(message);
            }
        }
    }
}

/// One provider event can expand to multiple chat messages. Serialize the
/// receive and the entire queue together so a second reader can't skip a
/// message or wait on a provider that has already sent its result.
pub(crate) struct Output<T> {
    events: tokio::sync::mpsc::UnboundedReceiver<Value>,
    translator: T,
    pending: std::collections::VecDeque<Value>,
    started: Instant,
    done: bool,
}

impl<T> Output<T> {
    pub fn new(events: tokio::sync::mpsc::UnboundedReceiver<Value>, translator: T) -> Self {
        Self {
            events,
            translator,
            pending: Default::default(),
            started: Instant::now(),
            done: false,
        }
    }
    pub async fn next(
        &mut self,
        translate: fn(&mut T, Value) -> Vec<Value>,
        finish: impl AsyncFnOnce(&mut T, u64) -> Vec<Value>,
    ) -> Option<Value> {
        while self.pending.is_empty() && !self.done {
            let Some(event) = self.events.recv().await else {
                let elapsed = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
                self.pending = finish(&mut self.translator, elapsed).await.into();
                self.done = true;
                break;
            };
            self.pending = translate(&mut self.translator, event).into();
            self.done = self.pending.back().is_some_and(|v| v["type"] == "result");
        }
        self.pending.pop_front()
    }
}

pub(crate) struct Process {
    pub stdin: Arc<Input>,
    child: tokio::sync::Mutex<Option<Child>>,
    pub pid: Option<u32>,
    stderr: Arc<Mutex<String>>,
    closed: AtomicBool,
}

impl Process {
    pub fn spawn(
        mut command: Command,
        provider: &'static str,
    ) -> std::io::Result<(Self, Messages)> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn()?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("Missing provider output pipe"))?;
        let stdin = Arc::new(Input {
            pipe: tokio::sync::Mutex::new(child.stdin.take()),
            provider,
        });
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
                        let at = text.ceil_char_boundary(cut);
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
                child: tokio::sync::Mutex::new(Some(child)),
                closed: AtomicBool::new(false),
            },
            Messages {
                reader: BufReader::new(stdout),
                line: Vec::new(),
            },
        ))
    }

    /// How the process exited once its output ended, when that wasn't normally; one still there after `EXIT_GRACE`
    /// is left for `finish` to end.
    pub async fn exit_failure(&self) -> Option<String> {
        // A cancelled read (e.g. another chat message was selected first)
        // must not drop a kill-on-drop child or lose its exit status.
        let status = tokio::time::timeout(EXIT_GRACE, async {
            self.child.lock().await.as_mut()?.wait().await.ok()
        })
        .await
        .ok()??;
        (!status.success()).then(|| status.to_string())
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
        let wait = async {
            let mut slot = self.child.lock().await;
            if let Some(child) = slot.as_mut() {
                let _ = child.wait().await;
            }
            slot.take();
        };
        if tokio::time::timeout(time, wait).await.is_err() {
            self.kill_group();
            if let Some(mut child) = self.child.lock().await.take() {
                let _ = child.kill().await;
            }
        }
    }

    /// No more input: its stdin closed, so it ends once it's done.
    pub async fn end_input(&self) {
        self.stdin.pipe.lock().await.take();
    }

    /// Ends it now, and everything it started (its process group).
    pub fn close(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.kill_group();
        if let Some(mut child) = self.child.try_lock().ok().and_then(|mut slot| slot.take()) {
            let _ = child.start_kill();
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
        }
    }

    /// Waits for its exit (a few seconds), then makes sure nothing it started stays behind.
    pub async fn finish(&self) {
        self.finish_within(EXIT_GRACE).await;
    }

    async fn finish_within(&self, time: Duration) {
        // A provider that no longer reads stdin can block the writer and the
        // close behind it. Share one deadline with process exit.
        let start = Instant::now();
        let _ = tokio::time::timeout(time, self.end_input()).await;
        self.wait(time.saturating_sub(start.elapsed())).await;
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

        static CLI: Cli = Cli {
            name: "sh",
            dirs: &["/bin"],
            run: |_, _, _| {
                CALLS.fetch_add(1, Ordering::Relaxed);
                (Some(0), String::new())
            },
            ..crate::codex::CLI
        };
        let home = tempfile::tempdir().unwrap();
        let path = |name: &str| home.path().join(name);
        for name in ["first", "second"] {
            std::fs::write(path(name), "").unwrap();
        }
        let binary = Binary::new(&CLI);
        binary.set(Some(path("first")));
        let (first, other) = tokio::join!(binary.get(), binary.get());
        assert_eq!(first, Some(path("first")));
        assert_eq!(other, first);
        assert_eq!(CALLS.load(Ordering::Relaxed), 1);
        binary.invalidate();
        assert_eq!(binary.get().await, first);
        binary.set(Some(path("second")));
        assert_eq!(binary.get().await, Some(path("second")));
        assert_eq!(CALLS.load(Ordering::Relaxed), 3);
        assert!(CLI.find(None).is_some());
        assert_eq!(CLI.find(Some(&path("missing"))), None);
    }

    #[tokio::test]
    async fn translated_messages_drain_in_order_and_never_wait_past_a_result() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let output = tokio::sync::Mutex::new(Output::new(rx, ()));
        let next = || async {
            output
                .lock()
                .await
                .next(
                    |_, event| vec![event, json!({"type":"result"})],
                    async |_, _| panic!("result already delivered"),
                )
                .await
        };
        tokio::time::timeout(EXIT_GRACE, async {
            let (first, second, ()) =
                tokio::join!(biased;next(),next(),async{tx.send(json!("text")).unwrap();});
            assert_eq!(first, Some(json!("text")));
            assert_eq!(second, Some(json!({"type":"result"})));
            assert_eq!(next().await, None);
        })
        .await
        .unwrap();
        drop(tx);
    }

    #[tokio::test]
    async fn cancelling_an_eof_read_keeps_the_final_messages_available() {
        let (_, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut output = Output::new(rx, ());
        tokio::select! {
            biased;
            _=output.next(|_,_|vec![],async |_,_|std::future::pending().await)=>panic!("finished early"),
            _=std::future::ready(())=>{}
        }
        for expected in [Some(json!("last")), Some(json!("done")), None] {
            assert_eq!(
                output
                    .next(
                        |_, _| vec![],
                        async |_, _| vec![json!("last"), json!("done")]
                    )
                    .await,
                expected
            );
        }
    }

    #[tokio::test]
    async fn cancelling_an_exit_check_keeps_the_real_status() {
        let (process, _out) = Process::spawn(shell("read line; exit 19"), "Test").unwrap();
        tokio::select! {
            biased;
            _=process.exit_failure()=>panic!("exited before input"),
            _=std::future::ready(())=>{}
        }
        process.end_input().await;
        assert!(process.exit_failure().await.unwrap().contains("19"));
        process.finish().await;
        assert!(process.child.lock().await.is_none());
    }

    #[tokio::test]
    async fn cancel_and_eof_remove_requests_and_cannot_swallow_another_reply() {
        let replies = Replies::open();
        let ask = |id| replies.ask(id, std::future::ready(Ok(())), "closed");
        tokio::select! {
            biased;
            _=ask(1)=>panic!("no reply yet"),
            _=std::future::ready(())=>{}
        }
        assert!(replies.pending.lock().as_ref().unwrap().is_empty());
        tokio::time::timeout(EXIT_GRACE, async {
            let blocked = replies.ask(4, std::future::pending(), "closed");
            let (a, b, c, ()) = tokio::join!(biased;ask(2),ask(3),blocked,async{
                replies.answer(&1,json!("late"));
                replies.answer(&3,json!("third"));
                replies.answer(&2,json!("second"));
                replies.close();
            });
            assert_eq!(a, Ok(json!("second")));
            assert_eq!(b, Ok(json!("third")));
            assert_eq!(c, Err("closed".to_owned()));
            assert_eq!(ask(5).await, Err("closed".to_owned()));
        })
        .await
        .unwrap();
    }

    fn shell(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    #[tokio::test]
    async fn protocol_lines_skip_warnings_keep_long_unicode_and_deliver_a_final_line() {
        let script = r#"printf 'warning\n\377\n'; cat; printf '{"last":true}'"#;
        let (process, mut events) = Process::spawn(shell(script), "Test").unwrap();
        let value = json!({"text":"🎬\n".repeat(40_000)});
        tokio::time::timeout(EXIT_GRACE, async {
            let send = async {
                process.stdin.json(&value).await.unwrap();
                process.stdin.line("123".to_owned(), true).await.unwrap();
                assert_eq!(
                    process.stdin.json(&value).await.unwrap_err(),
                    "Test's input is closed"
                );
            };
            let read = async {
                assert_eq!(events.next().await, Some(value.clone()));
                assert_eq!(events.next().await, Some(json!(123)));
                assert_eq!(events.next().await, Some(json!({"last":true})));
                assert_eq!(events.next().await, None);
            };
            tokio::join!(send, read);
        })
        .await
        .unwrap();
        process.finish().await;
    }

    #[tokio::test]
    async fn shutdown_includes_time_waiting_for_a_blocked_writer() {
        let (process, _out) = Process::spawn(shell("sleep 30"), "Test").unwrap();
        let input = Arc::clone(&process.stdin);
        let writing = tokio::spawn(async move { input.json(&json!("X".repeat(4_000_000))).await });
        tokio::time::timeout(EXIT_GRACE, async {
            while process.stdin.pipe.try_lock().is_ok() {
                tokio::task::yield_now().await;
            }
            process.finish_within(Duration::from_millis(30)).await;
            assert!(process.child.lock().await.is_none());
            assert!(writing.await.unwrap().is_err());
            assert!(process.stdin.pipe.lock().await.is_none());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn closing_input_delivers_eof_and_keeps_the_tail_of_errors() {
        let (process, _) =
            Process::spawn(shell("read line || printf '%09000d-done' 0 >&2"), "Test").unwrap();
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
        let (process, _) = Process::spawn(shell("read line"), "Test").unwrap();
        tokio::time::timeout(EXIT_GRACE, process.interrupt(Duration::from_secs(1)))
            .await
            .unwrap();
        assert!(process.child.lock().await.is_none());
        process.interrupt(Duration::from_secs(1)).await;
        process.finish().await;
    }
}
