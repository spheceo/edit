//! Codex CLI as another agent runtime for Edit's built-in agent: the person's own `codex` CLI (signed in by them,
//! billed to them), driven through its app server (`codex app-server --stdio`) over JSON-RPC lines. Each turn starts
//! one app server process, initializes, starts or resumes the chat's Codex thread, and starts a turn on
//! `gpt-6.3-astra` at low reasoning. Edit's remote MCP server is configured as the `edit` MCP server in the thread's
//! config (its bearer token passed through `EDIT_CODEX_TOKEN`), with the project's effects folder as the working
//! directory. The turn's commands read only the project's files and write only its effects (codex/confine.rs).
//!
//! The app server's notifications are translated into the Claude Code stream-json messages the chat already knows
//! (`follow::on_message`): agent message deltas → text blocks, reasoning items → thinking, MCP/shell/file tool items →
//! tool use + result, token usage → summed tokens, and `turn/completed` → a result. A stored chat's thread is Codex's
//! thread id, resumed with `thread/resume`. Stopping interrupts the turn (`turn/interrupt`) and kills the process group.

pub(crate) mod confine;
pub(crate) mod media;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{mpsc, oneshot};

use crate::claude;
use crate::diag;
use crate::files::now_ms;

/// The one Codex model Edit offers in an edit chat, fixed at low reasoning.
pub const MODEL: &str = "codex/gpt-6.3-astra";
/// The model id Codex's app server takes.
pub const API_MODEL: &str = "gpt-6.3-astra";
/// The model's name as the menu shows it.
pub const NAME: &str = "GPT-6.3 Astra";
/// Default effort for the edit chat. A dedicated media turn uses persistent effort.
pub const EFFORT: &str = "low";

/// Said when there's no `codex` to start.
pub const NOT_INSTALLED: &str =
    "Codex isn't installed or isn't on PATH. Install it from https://developers.openai.com/codex, sign in, then send your message again.";
/// Said when `codex login status` says it isn't signed in.
pub const NOT_LOGGED_IN: &str =
    "Codex isn't signed in. Run `codex login` on the machine running Edit.";

/// How long a CLI's `--version` or sign-in check may take before it's taken as not working.
pub const CHECK: Duration = Duration::from_secs(20);

/// The most of a run's stderr kept for its error.
const STDERR_KEPT: usize = 8 * 1024;

/// How long a finished run may take to exit once its input has ended, before it's ended.
const EXIT_GRACE: Duration = Duration::from_secs(5);

/// Whether `id` is the Codex model Edit offers.
pub fn is_model(id: &str) -> bool {
    id == MODEL
}

/// The model's name as the menu shows it, or `None` for another provider's model.
pub fn name_of(id: &str) -> Option<&'static str> {
    (id == MODEL).then_some(NAME)
}

// ---------------------------------------------------------------------------------------------------- finding it

/// Where the user's `codex` may be: `EDIT_CODEX`, then PATH, then where its installer puts it.
pub fn candidates() -> Vec<PathBuf> {
    let home = crate::files::user_home();
    let mut out = Vec::new();
    if let Ok(given) = std::env::var("EDIT_CODEX") {
        if !given.is_empty() {
            out.push(PathBuf::from(given));
        }
    }
    out.extend(crate::process::which("codex"));
    out.extend([
        home.join(".local/bin/codex"),
        home.join(".codex/bin/codex"),
        home.join(".npm-global/bin/codex"),
        PathBuf::from("/opt/homebrew/bin/codex"),
        PathBuf::from("/usr/local/bin/codex"),
    ]);
    out
}

/// Whether `binary --version` runs and succeeds (blocking).
pub fn runs(binary: &Path) -> bool {
    binary.is_file() && run_check(binary, &["--version"], CHECK).0 == Some(0)
}

/// `binary args…`'s exit code and stdout (blocking), stopped after `time`.
pub fn run_check(binary: &Path, args: &[&str], time: Duration) -> (Option<i32>, String) {
    let mut command = std::process::Command::new(binary);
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

/// The user's `codex` (blocking), or `given` when it's named outright (a test's stand-in, `EDIT_CODEX`).
pub fn find(given: Option<&Path>) -> Option<PathBuf> {
    if let Some(given) = given {
        return runs(given).then(|| given.to_path_buf());
    }
    candidates().into_iter().find(|path| runs(path))
}

/// The CLI's status as the agent panel reads it: `{provider, ready, state, path?, version?, error?}`.
pub fn check(binary: Option<PathBuf>) -> Value {
    let Some(binary) = binary else {
        return json!({ "provider": "codex", "ready": false, "state": "missing", "error": NOT_INSTALLED });
    };
    let (login, printed) = std::thread::scope(|scope| {
        let login = scope.spawn(|| run_check(&binary, &["login", "status"], CHECK));
        let printed = run_check(&binary, &["--version"], CHECK);
        (login.join().unwrap_or((None, String::new())), printed)
    });
    if printed.0 != Some(0) {
        return json!({
            "provider": "codex",
            "ready": false,
            "state": "error",
            "error": "Codex didn't start. Open a terminal and run `codex --version`.",
            "path": binary.to_string_lossy(),
        });
    }
    let version = printed.1.trim().to_owned();
    if login.0 != Some(0) {
        return json!({
            "provider": "codex",
            "ready": false,
            "state": "logged_out",
            "error": NOT_LOGGED_IN,
            "path": binary.to_string_lossy(),
            "version": version,
        });
    }
    json!({
        "provider": "codex",
        "ready": true,
        "state": "ready",
        "path": binary.to_string_lossy(),
        "version": version,
    })
}

// ------------------------------------------------------------------------------------------------------ a session

/// One run's options: the binary, working directory, thread to resume, instructions, Edit's MCP server and pictures.
#[derive(Clone, Debug)]
pub struct Options {
    pub binary: PathBuf,
    pub cwd: PathBuf,
    /// The Codex model id (`gpt-6.3-astra`).
    pub model: String,
    /// Codex's thread id to carry on, if any.
    pub resume: Option<String>,
    pub instructions: String,
    pub mcp_url: String,
    /// Edit's API token, passed to the app server as `EDIT_CODEX_TOKEN`.
    pub token: Option<String>,
    /// Attached pictures, sent as `localImage` inputs.
    pub images: Vec<PathBuf>,
    /// The reasoning effort (`low`).
    pub effort: String,
    /// What the turn's commands may read. `None`: it has no shell.
    pub files: Option<confine::Files>,
}

impl Options {
    pub fn base(
        binary: &Path,
        cwd: &Path,
        model: &str,
        instructions: &str,
        mcp_url: &str,
        token: Option<&str>,
    ) -> Self {
        Self {
            binary: binary.to_path_buf(),
            cwd: cwd.to_path_buf(),
            model: model.to_owned(),
            resume: None,
            instructions: instructions.to_owned(),
            mcp_url: mcp_url.to_owned(),
            token: token.map(str::to_owned),
            images: Vec::new(),
            effort: EFFORT.to_owned(),
            files: None,
        }
    }
}

type PendingRequests = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

/// One running Codex app server: JSON-RPC requests over stdin, notifications translated as Claude Code messages, and
/// its process group for stopping.
pub struct Session {
    options: Options,
    media: Option<Arc<dyn media::Tools>>,
    stdin: Arc<tokio::sync::Mutex<Option<ChildStdin>>>,
    events: tokio::sync::Mutex<mpsc::UnboundedReceiver<Value>>,
    sender: mpsc::UnboundedSender<Value>,
    pending: Mutex<std::collections::VecDeque<Value>>,
    waiting: PendingRequests,
    next_id: AtomicU64,
    translator: Mutex<Translator>,
    thread_id: Arc<Mutex<Option<String>>>,
    turn_id: Arc<Mutex<Option<String>>>,
    finished: AtomicBool,
    child: Mutex<Option<Child>>,
    pid: Option<u32>,
    stderr: Arc<Mutex<String>>,
    closed: AtomicBool,
    interrupted: AtomicBool,
    started: Instant,
}

impl Session {
    /// Starts `codex app-server --stdio` with `options`; `send` performs the handshake and starts the turn.
    pub fn start(options: &Options) -> std::io::Result<Arc<Self>> {
        Self::launch(options, None)
    }

    /// A new read-only turn. Its tools take a selected excerpt, never arbitrary paths.
    pub(crate) fn start_media(
        binary: &Path,
        cwd: &Path,
        instructions: &str,
        tools: Arc<dyn media::Tools>,
    ) -> std::io::Result<Arc<Self>> {
        let mut options = Options::base(binary, cwd, API_MODEL, instructions, "", None);
        options.effort = media::EFFORT.to_owned();
        Self::launch(&options, Some(tools))
    }

    fn launch(
        options: &Options,
        media: Option<Arc<dyn media::Tools>>,
    ) -> std::io::Result<Arc<Self>> {
        let _ = std::fs::create_dir_all(&options.cwd);
        let mut command = tokio::process::Command::new(&options.binary);
        if media.is_some() {
            media::restrict(&mut command);
        }
        command
            .args(["app-server", "--stdio"])
            .current_dir(&options.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        if let Some(token) = &options.token {
            command.env("EDIT_CODEX_TOKEN", token);
        } else {
            command.env_remove("EDIT_CODEX_TOKEN");
        }
        let mut child = command.spawn()?;
        let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take()));
        let stdout = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let (sender, receiver) = mpsc::unbounded_channel();
        let waiting = PendingRequests::default();
        let thread_id = Arc::new(Mutex::new(None));
        let turn_id = Arc::new(Mutex::new(None));
        let stderr = Arc::new(Mutex::new(String::new()));
        let pid = child.id();
        if let Some(stdout) = stdout {
            tokio::spawn(read_events(
                stdout,
                sender.clone(),
                Arc::clone(&stdin),
                Arc::clone(&waiting),
                Arc::clone(&thread_id),
                Arc::clone(&turn_id),
                media.clone(),
            ));
        } else {
            let _ = sender.send(json!({ "method": "edit/eof" }));
        }
        if let Some(mut pipe) = stderr_pipe {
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
        let translator = Translator::new(options.model.clone(), Arc::clone(&thread_id));
        Ok(Arc::new(Self {
            options: options.clone(),
            media,
            stdin,
            events: tokio::sync::Mutex::new(receiver),
            sender,
            pending: Mutex::default(),
            waiting,
            next_id: AtomicU64::new(1),
            translator: Mutex::new(translator),
            thread_id,
            turn_id,
            finished: AtomicBool::new(false),
            child: Mutex::new(Some(child)),
            pid,
            stderr,
            closed: AtomicBool::new(false),
            interrupted: AtomicBool::new(false),
            started: Instant::now(),
        }))
    }

    /// Sends one JSON-RPC request and waits for its response.
    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        self.waiting.lock().insert(id, sender);
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        if let Err(error) = write_json_line(&self.stdin, &message).await {
            self.waiting.lock().remove(&id);
            return Err(error);
        }
        match receiver.await {
            Ok(result) => result,
            Err(_) => Err("Codex closed".to_owned()),
        }
    }

    /// Sends one JSON-RPC notification (no response expected).
    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        write_json_line(
            &self.stdin,
            &json!({ "jsonrpc": "2.0", "method": method, "params": params }),
        )
        .await
    }

    /// Initializes the app server, starts or resumes the thread, and starts the turn with `text`.
    pub async fn send(&self, text: &str) -> Result<(), String> {
        let result = self.handshake_and_turn(text).await;
        if let Err(error) = &result {
            self.fail(error);
        }
        result
    }

    /// Queues an error result for the turn (the handshake failed, or it timed out).
    pub fn fail(&self, message: &str) {
        let _ = self
            .sender
            .send(json!({ "method": "edit/error", "params": { "message": message } }));
    }

    async fn handshake_and_turn(&self, text: &str) -> Result<(), String> {
        self.request(
            "initialize",
            json!({
                "clientInfo": { "name": "edit", "title": "Edit", "version": "0.0.0" },
                "capabilities": self.media.as_ref().map(|_| json!({"experimentalApi":true})),
            }),
        )
        .await?;
        self.notify("initialized", json!({})).await?;
        let mut edit = json!({ "url": self.options.mcp_url });
        if self.options.token.is_some() {
            if let Some(fields) = edit.as_object_mut() {
                fields.insert("bearer_token_env_var".into(), json!("EDIT_CODEX_TOKEN"));
            }
        }
        let config = if self.media.is_none() {
            // Only Edit's own server runs in Edit's sessions: switch off every
            // other MCP server and app the person configured for coding.
            let inherited = self
                .request("config/read", json!({"cwd": self.options.cwd}))
                .await
                .ok()
                .and_then(|settings| settings.get("config").cloned())
                .unwrap_or(Value::Null);
            edit_only(&inherited, edit)
        } else {
            json!({ "mcp_servers": { "edit": edit } })
        };
        let thread = if let Some(tools) = &self.media {
            let settings = self
                .request("config/read", json!({"cwd": self.options.cwd}))
                .await?;
            let config = settings
                .get("config")
                .ok_or("Codex didn't return its configuration")?;
            let params = media::start(&self.options, tools.as_ref(), config);
            let thread = self.request("thread/start", params).await?;
            media::validate(&thread)?;
            thread
        } else {
            self.open_confined(&config).await?
        };
        let thread_id = thread
            .get("thread")
            .and_then(|thread| thread.get("id"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| "Codex didn't start a thread".to_owned())?;
        *self.thread_id.lock() = Some(thread_id.clone());
        let mut input = Vec::new();
        for image in &self.options.images {
            input.push(json!({
                "type": "localImage",
                "path": image.to_string_lossy(),
            }));
        }
        input.push(json!({
            "type": "text",
            "text": text,
            "text_elements": [],
        }));
        let started = self
            .request(
                "turn/start",
                json!({
                    "threadId": thread_id,
                    "input": input,
                    "effort": self.options.effort,
                }),
            )
            .await?;
        if let Some(turn) = started
            .get("turn")
            .and_then(|turn| turn.get("id"))
            .and_then(Value::as_str)
        {
            *self.turn_id.lock() = Some(turn.to_owned());
        }
        Ok(())
    }

    /// The chat's thread, started or resumed so its commands reach only the turn's files (confine.rs): else with no
    /// shell, and not at all when Codex can have neither.
    async fn open_confined(&self, config: &Value) -> Result<Value, String> {
        let resuming = self.options.resume.is_some();
        let profiles = self
            .request("permissionProfile/list", json!({"cwd": self.options.cwd}))
            .await;
        if let (Some(files), Ok(_)) = (&self.options.files, &profiles) {
            let (pid, binary) = (self.pid, self.options.binary.clone());
            let programs = tokio::task::spawn_blocking(move || confine::programs(pid, &binary))
                .await
                .unwrap_or_default();
            let profile = confine::Profile::new(config, files, &programs);
            match self
                .open(profile.config(), None, &self.options.instructions)
                .await
            {
                Ok(thread) if profile.holds(&thread) => return Ok(thread),
                // A thread that's open keeps what it was opened with.
                Ok(_) if resuming => return Err(confine::UPDATE.to_owned()),
                Ok(_) => diag::warn("agent", "Codex didn't take the turn's permissions"),
                Err(why) => diag::warn(
                    "agent",
                    &format!(
                        "Codex refused the turn's permissions: {}",
                        diag::gist(&why, 300)
                    ),
                ),
            }
        }
        let features = self
            .request("experimentalFeature/list", json!({"limit": 1000}))
            .await
            .unwrap_or_default();
        if !confine::can_go_without(&features) {
            return Err(confine::UPDATE.to_owned());
        }
        let instructions = format!("{}{}", self.options.instructions, confine::NO_SHELL);
        self.open(
            &confine::without_shell(config),
            Some("workspace-write"),
            &instructions,
        )
        .await
    }

    /// Starts the turn's thread, or resumes the chat's.
    async fn open(
        &self,
        config: &Value,
        sandbox: Option<&str>,
        instructions: &str,
    ) -> Result<Value, String> {
        let mut params = json!({
            "model": self.options.model,
            "cwd": self.options.cwd,
            "approvalPolicy": "on-request",
            "config": config,
            "baseInstructions": instructions,
        });
        let method = if let Some(fields) = params.as_object_mut() {
            if let Some(sandbox) = sandbox {
                fields.insert("sandbox".into(), json!(sandbox));
            }
            if let Some(resume) = &self.options.resume {
                fields.insert("threadId".into(), json!(resume));
                fields.insert("excludeTurns".into(), json!(true));
                "thread/resume"
            } else {
                fields.insert("ephemeral".into(), json!(false));
                "thread/start"
            }
        } else {
            "thread/start"
        };
        self.request(method, params).await
    }

    /// The next Claude-like stream message, or `None` once the run ended and its result was delivered.
    pub async fn next(&self) -> Option<Value> {
        if let Some(next) = self.pending.lock().pop_front() {
            return Some(next);
        }
        let mut events = self.events.lock().await;
        loop {
            let Some(event) = events.recv().await else {
                return self.finish_result();
            };
            if event.get("method").and_then(Value::as_str) == Some("edit/eof") {
                return self.finish_result();
            }
            let messages = self.translator.lock().on_event(event, now_ms());
            if !messages.is_empty() {
                let mut queue = self.pending.lock();
                let mut messages = messages.into_iter();
                let first = messages.next()?;
                queue.extend(messages);
                return Some(first);
            }
        }
    }

    /// The run's final `result` message, once, and `None` afterwards.
    fn finish_result(&self) -> Option<Value> {
        if self.finished.swap(true, Ordering::AcqRel) {
            return None;
        }
        let stderr = self.stderr();
        let interrupted = self.interrupted.load(Ordering::Acquire);
        let elapsed = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let messages = self.translator.lock().finish(interrupted, &stderr, elapsed);
        let mut messages = messages.into_iter();
        let first = messages.next();
        self.pending.lock().extend(messages);
        first
    }

    /// Stops the turn: asks Codex to interrupt it, then kills its process group and waits up to `time` for exit.
    pub async fn interrupt(&self, time: Duration) -> Result<(), String> {
        self.interrupted.store(true, Ordering::Release);
        let thread = self.thread_id.lock().clone();
        let turn = self.turn_id.lock().clone();
        if let (Some(thread), Some(turn)) = (thread, turn) {
            let request = self.request(
                "turn/interrupt",
                json!({ "threadId": thread, "turnId": turn }),
            );
            let _ = tokio::time::timeout(Duration::from_secs(2).min(time), request).await;
        }
        self.kill_group();
        let child = self.child.lock().take();
        if let Some(mut child) = child {
            let ended = tokio::time::timeout(time, child.wait()).await;
            if ended.is_err() {
                self.kill_group();
                let _ = child.start_kill();
                let _ = child.wait().await;
            }
        }
        Ok(())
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
        let child = self.child.lock().take();
        if let Some(mut child) = child {
            if tokio::time::timeout(EXIT_GRACE, child.wait())
                .await
                .is_err()
            {
                self.kill_group();
                let _ = child.start_kill();
                let _ = child.wait().await;
            }
        }
        self.closed.store(true, Ordering::Release);
        self.kill_group();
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

impl Drop for Session {
    fn drop(&mut self) {
        if !self.closed.load(Ordering::Acquire) {
            self.kill_group();
        }
    }
}

/// Writes one JSON-RPC line to the app server's stdin.
async fn write_json_line(
    stdin: &Arc<tokio::sync::Mutex<Option<ChildStdin>>>,
    value: &Value,
) -> Result<(), String> {
    let mut guard = stdin.lock().await;
    let Some(pipe) = guard.as_mut() else {
        return Err("Codex's input is closed".to_owned());
    };
    let mut line =
        serde_json::to_string(value).map_err(|error| format!("writing to Codex: {error}"))?;
    line.push('\n');
    pipe.write_all(line.as_bytes())
        .await
        .map_err(|error| format!("writing to Codex: {error}"))?;
    pipe.flush()
        .await
        .map_err(|error| format!("writing to Codex: {error}"))?;
    Ok(())
}

/// Reads the app server's JSON-RPC lines: responses go to their waiters, server requests are answered, and
/// notifications go to the turn's translator.
async fn read_events(
    stdout: tokio::process::ChildStdout,
    sender: mpsc::UnboundedSender<Value>,
    stdin: Arc<tokio::sync::Mutex<Option<ChildStdin>>>,
    waiting: PendingRequests,
    thread_id: Arc<Mutex<Option<String>>>,
    turn_id: Arc<Mutex<Option<String>>>,
    media: Option<Arc<dyn media::Tools>>,
) {
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let Ok(value) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if let Some(method) = value.get("method").and_then(Value::as_str) {
            if let Some(id) = value.get("id").cloned() {
                let params = value.get("params").unwrap_or(&Value::Null);
                let response = match &media {
                    Some(tools) => media::respond(tools.as_ref(), method, params).await,
                    None => server_response(method, params),
                };
                let answer = match response {
                    Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                    Err(message) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32000, "message": message },
                    }),
                };
                if write_json_line(&stdin, &answer).await.is_err() {
                    break;
                }
            } else {
                if let Some(tools) = &media {
                    tools.observe(method, value.get("params").unwrap_or(&Value::Null));
                }
                if method == "thread/started" {
                    if let Some(id) = value
                        .get("params")
                        .and_then(|params| params.get("thread"))
                        .and_then(|thread| thread.get("id"))
                        .and_then(Value::as_str)
                    {
                        let mut slot = thread_id.lock();
                        if slot.is_none() {
                            *slot = Some(id.to_owned());
                        }
                    }
                }
                if method == "turn/started" {
                    if let Some(id) = value
                        .get("params")
                        .and_then(|params| params.get("turn"))
                        .and_then(|turn| turn.get("id"))
                        .and_then(Value::as_str)
                    {
                        let mut slot = turn_id.lock();
                        if slot.is_none() {
                            *slot = Some(id.to_owned());
                        }
                    }
                }
                if let Some(id) = value
                    .get("params")
                    .and_then(|params| params.get("turnId"))
                    .and_then(Value::as_str)
                {
                    let mut slot = turn_id.lock();
                    if slot.is_none() {
                        *slot = Some(id.to_owned());
                    }
                }
                if sender.send(value).is_err() {
                    break;
                }
            }
        } else if let Some(id) = value.get("id").and_then(Value::as_u64) {
            if let Some(waiter) = waiting.lock().remove(&id) {
                if let Some(error) = value.get("error") {
                    let message = error
                        .get("message")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .unwrap_or_else(|| error.to_string());
                    let _ = waiter.send(Err(message));
                } else {
                    let _ = waiter.send(Ok(value.get("result").cloned().unwrap_or(Value::Null)));
                }
            }
        }
    }
    let mut pending = waiting.lock();
    for (_, waiter) in pending.drain() {
        let _ = waiter.send(Err("Codex closed".to_owned()));
    }
    drop(pending);
    let _ = sender.send(json!({ "method": "edit/eof" }));
}

/// A thread's config with Edit's server on and every other MCP server and app off (`inherited` is `config/read`'s).
fn edit_only(inherited: &Value, edit: Value) -> Value {
    let mut servers = serde_json::Map::new();
    if let Some(entries) = inherited.get("mcp_servers").and_then(Value::as_object) {
        for name in entries.keys().filter(|name| *name != "edit") {
            servers.insert(name.clone(), json!({ "enabled": false }));
        }
    }
    servers.insert("edit".into(), edit);
    let mut apps = serde_json::Map::new();
    if let Some(entries) = inherited.get("apps").and_then(Value::as_object) {
        for name in entries.keys() {
            apps.insert(name.clone(), json!({ "enabled": false }));
        }
    }
    apps.insert("_default".into(), json!({ "enabled": false }));
    json!({ "mcp_servers": servers, "apps": apps })
}

/// The answer to a server request: only a tool-call approval from Edit's own MCP server is accepted (it also runs
/// unattended), everything else that asks is declined.
fn server_response(method: &str, params: &Value) -> Result<Value, String> {
    match method {
        "mcpServer/elicitation/request" => {
            let approval = params
                .get("_meta")
                .and_then(|meta| meta.get("codex_approval_kind"))
                .and_then(Value::as_str);
            let edit = params
                .get("serverName")
                .and_then(Value::as_str)
                .is_some_and(|server| server == "edit");
            if approval == Some("mcp_tool_call") && edit {
                Ok(json!({ "action": "accept", "content": null, "_meta": null }))
            } else {
                Ok(json!({ "action": "decline", "content": null, "_meta": null }))
            }
        }
        "item/tool/requestUserInput" => Ok(json!({ "answers": {} })),
        "item/tool/call" => Ok(json!({ "contentItems": [], "success": false })),
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            Ok(json!({ "decision": "decline" }))
        }
        "applyPatchApproval" | "execCommandApproval" => Ok(json!({
            "decision": {
                "denied": { "rejection": "Edit's agent only changes the project through its own tools." }
            }
        })),
        _ => Err(format!("Edit's agent doesn't support `{method}`")),
    }
}

// ------------------------------------------------------------------------------------------- translating events

/// `item`'s kind in the chat's blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ItemKind {
    Text,
    Thinking,
    Tool,
}

/// One item the app server has started, and its content block in the chat.
struct ItemState {
    kind: ItemKind,
    index: i64,
    started: bool,
    completed: bool,
    /// Text already sent for an agent message (to avoid repeating it when the completed item arrives).
    sent: String,
}

/// Codex app server notifications as the Claude Code stream-json messages follow::on_message understands.
struct Translator {
    model: String,
    started_ms: u64,
    thread_id: Arc<Mutex<Option<String>>>,
    init_sent: bool,
    response_open: bool,
    block: i64,
    calls: u32,
    items: HashMap<String, ItemState>,
    last_text: String,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    last_error: Option<String>,
    finished: bool,
}

impl Translator {
    fn new(model: String, thread_id: Arc<Mutex<Option<String>>>) -> Self {
        Self {
            model,
            started_ms: now_ms(),
            thread_id,
            init_sent: false,
            response_open: false,
            block: 0,
            calls: 0,
            items: HashMap::new(),
            last_text: String::new(),
            input: 0,
            output: 0,
            cache_read: 0,
            cache_write: 0,
            last_error: None,
            finished: false,
        }
    }

    fn stream(&self, _index: i64, event: Value) -> Value {
        json!({ "type": "stream_event", "event": event })
    }

    fn ensure_init(&mut self, out: &mut Vec<Value>) {
        if self.init_sent {
            return;
        }
        let Some(session) = self.thread_id.lock().clone() else {
            return;
        };
        self.init_sent = true;
        out.push(json!({
            "type": "system",
            "subtype": "init",
            "session_id": session,
        }));
    }

    fn begin_response(&mut self, out: &mut Vec<Value>) {
        if self.response_open {
            return;
        }
        self.response_open = true;
        self.calls += 1;
        out.push(self.stream(0, json!({ "type": "message_start", "message": {} })));
    }

    fn next_block(&mut self) -> i64 {
        let index = self.block;
        self.block += 1;
        index
    }

    fn start_text(&mut self, id: &str, out: &mut Vec<Value>) {
        self.begin_response(out);
        let index = self.next_block();
        self.items.insert(
            id.to_owned(),
            ItemState {
                kind: ItemKind::Text,
                index,
                started: true,
                completed: false,
                sent: String::new(),
            },
        );
        out.push(self.stream(
            index,
            json!({ "type": "content_block_start", "index": index, "content_block": { "type": "text", "text": "" } }),
        ));
    }

    fn start_thinking(&mut self, id: &str, out: &mut Vec<Value>) {
        self.begin_response(out);
        let index = self.next_block();
        self.items.insert(
            id.to_owned(),
            ItemState {
                kind: ItemKind::Thinking,
                index,
                started: true,
                completed: false,
                sent: String::new(),
            },
        );
        out.push(self.stream(
            index,
            json!({ "type": "content_block_start", "index": index, "content_block": { "type": "thinking" } }),
        ));
    }

    fn start_tool(&mut self, id: &str, tool: &str, args: &Value, out: &mut Vec<Value>) {
        self.begin_response(out);
        let index = self.next_block();
        self.items.insert(
            id.to_owned(),
            ItemState {
                kind: ItemKind::Tool,
                index,
                started: true,
                completed: false,
                sent: String::new(),
            },
        );
        out.push(self.stream(
            index,
            json!({
                "type": "content_block_start",
                "index": index,
                "content_block": { "type": "tool_use", "id": id, "name": tool },
            }),
        ));
        out.push(json!({
            "type": "assistant",
            "message": { "content": [{ "type": "tool_use", "id": id, "name": tool, "input": args }] },
        }));
    }

    fn on_event(&mut self, event: Value, _now: u64) -> Vec<Value> {
        if self.finished {
            return Vec::new();
        }
        let mut out = Vec::new();
        self.ensure_init(&mut out);
        let method = event.get("method").and_then(Value::as_str).unwrap_or("");
        let params = event.get("params").cloned().unwrap_or_else(|| json!({}));
        match method {
            "item/started" => {
                let item = params.get("item").cloned().unwrap_or_else(|| json!({}));
                self.on_item_started(&item, &mut out);
            }
            "item/completed" => {
                let item = params.get("item").cloned().unwrap_or_else(|| json!({}));
                self.on_item_completed(&item, &mut out);
            }
            "item/agentMessage/delta" => {
                let Some(id) = params.get("itemId").and_then(Value::as_str) else {
                    return out;
                };
                let delta = params.get("delta").and_then(Value::as_str).unwrap_or("");
                if delta.is_empty() {
                    return out;
                }
                if !self.items.contains_key(id) {
                    self.start_text(id, &mut out);
                }
                let Some(state) = self.items.get_mut(id) else {
                    return out;
                };
                if state.kind != ItemKind::Text || !state.started {
                    return out;
                }
                let index = state.index;
                state.sent.push_str(delta);
                out.push(self.stream(
                    index,
                    json!({ "type": "content_block_delta", "index": index, "delta": { "type": "text_delta", "text": delta } }),
                ));
            }
            "item/reasoning/summaryTextDelta"
            | "item/reasoning/textDelta"
            | "item/reasoning/summaryPartAdded" => {
                let Some(id) = params.get("itemId").and_then(Value::as_str) else {
                    return out;
                };
                if !self.items.contains_key(id) {
                    self.start_thinking(id, &mut out);
                }
            }
            "thread/tokenUsage/updated" => {
                let usage = params
                    .get("tokenUsage")
                    .and_then(|usage| usage.get("last"))
                    .or_else(|| {
                        params
                            .get("tokenUsage")
                            .and_then(|usage| usage.get("total"))
                    });
                if let Some(usage) = usage {
                    let input = usage
                        .get("inputTokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let cached = usage
                        .get("cachedInputTokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    self.input += input.saturating_sub(cached);
                    self.output += usage
                        .get("outputTokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    self.cache_read += cached;
                    self.cache_write += usage
                        .get("cacheWriteInputTokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                }
                self.response_open = false;
            }
            "turn/completed" => {
                let turn = params.get("turn").cloned().unwrap_or_else(|| json!({}));
                let status = turn.get("status").and_then(Value::as_str).unwrap_or("");
                let said = turn
                    .get("error")
                    .and_then(|error| error.get("message"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| self.last_error.clone());
                let error = match status {
                    "completed" => None,
                    "failed" => Some(said.unwrap_or_else(|| "Codex reported an error".to_owned())),
                    "interrupted" => Some("Codex stopped.".to_owned()),
                    _ => Some(
                        said.unwrap_or_else(|| "Codex stopped before the turn finished".to_owned()),
                    ),
                };
                self.close_open_blocks(&mut out);
                let elapsed = turn.get("durationMs").and_then(Value::as_u64).unwrap_or(0);
                self.finished = true;
                out.push(self.result(error, elapsed));
            }
            "error" => {
                if let Some(message) = params
                    .get("error")
                    .and_then(|error| error.get("message"))
                    .and_then(Value::as_str)
                {
                    self.last_error = Some(message.to_owned());
                }
            }
            "edit/error" => {
                let message = params
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Codex reported an error")
                    .to_owned();
                self.last_error = Some(message.clone());
                self.finished = true;
                out.push(self.result(Some(message), 0));
            }
            _ => {}
        }
        out
    }

    fn on_item_started(&mut self, item: &Value, out: &mut Vec<Value>) {
        let Some(kind) = item.get("type").and_then(Value::as_str) else {
            return;
        };
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("codex-item")
            .to_owned();
        match kind {
            "agentMessage" => {
                if self.items.contains_key(&id) {
                    return;
                }
                self.start_text(&id, out);
                let text = item.get("text").and_then(Value::as_str).unwrap_or("");
                if !text.is_empty() {
                    if let Some(state) = self.items.get_mut(&id) {
                        let index = state.index;
                        state.sent.push_str(text);
                        out.push(self.stream(
                            index,
                            json!({ "type": "content_block_delta", "index": index, "delta": { "type": "text_delta", "text": text } }),
                        ));
                    }
                }
            }
            "reasoning" => {
                if self.items.contains_key(&id) {
                    return;
                }
                self.start_thinking(&id, out);
            }
            "mcpToolCall" | "commandExecution" | "fileChange" | "dynamicToolCall" => {
                if self.items.contains_key(&id) {
                    return;
                }
                if let Some((tool, args)) = tool_spec(item) {
                    self.start_tool(&id, &tool, &args, out);
                }
            }
            _ => {}
        }
    }

    fn on_item_completed(&mut self, item: &Value, out: &mut Vec<Value>) {
        let Some(kind) = item.get("type").and_then(Value::as_str) else {
            return;
        };
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("codex-item")
            .to_owned();
        match kind {
            "agentMessage" => {
                if !self.items.contains_key(&id) {
                    self.start_text(&id, out);
                }
                let final_text = item.get("text").and_then(Value::as_str).unwrap_or("");
                let (index, extra) = {
                    let Some(state) = self.items.get_mut(&id) else {
                        return;
                    };
                    if state.completed || state.kind != ItemKind::Text {
                        return;
                    }
                    let extra = if final_text == state.sent {
                        String::new()
                    } else if state.sent.is_empty() {
                        final_text.to_owned()
                    } else if let Some(rest) = final_text.strip_prefix(state.sent.as_str()) {
                        rest.to_owned()
                    } else {
                        String::new()
                    };
                    if !extra.is_empty() {
                        state.sent.push_str(&extra);
                    }
                    state.completed = true;
                    (state.index, extra)
                };
                if !extra.is_empty() {
                    out.push(self.stream(
                        index,
                        json!({ "type": "content_block_delta", "index": index, "delta": { "type": "text_delta", "text": extra } }),
                    ));
                }
                if !final_text.is_empty() {
                    self.last_text = final_text.to_owned();
                }
                out.push(self.stream(
                    index,
                    json!({ "type": "content_block_stop", "index": index }),
                ));
            }
            "reasoning" => {
                if !self.items.contains_key(&id) {
                    self.start_thinking(&id, out);
                }
                let Some(state) = self.items.get_mut(&id) else {
                    return;
                };
                if state.completed {
                    return;
                }
                let index = state.index;
                state.completed = true;
                out.push(self.stream(
                    index,
                    json!({ "type": "content_block_stop", "index": index }),
                ));
            }
            "mcpToolCall" | "commandExecution" | "fileChange" | "dynamicToolCall" => {
                if !self.items.contains_key(&id) {
                    if let Some((tool, args)) = tool_spec(item) {
                        self.start_tool(&id, &tool, &args, out);
                    }
                }
                let Some(state) = self.items.get_mut(&id) else {
                    return;
                };
                if state.completed {
                    return;
                }
                state.completed = true;
                // The completed item has the whole arguments (and any changes made while it ran).
                if let Some((tool, args)) = tool_spec(item) {
                    out.push(json!({
                        "type": "assistant",
                        "message": { "content": [{ "type": "tool_use", "id": id, "name": tool, "input": args }] },
                    }));
                }
                let (failed, said) = tool_result(item);
                out.push(json!({
                    "type": "user",
                    "message": { "content": [{
                        "type": "tool_result",
                        "tool_use_id": id,
                        "content": [{ "type": "text", "text": said }],
                        "is_error": failed,
                    }] },
                }));
            }
            _ => {}
        }
    }

    fn close_open_blocks(&mut self, out: &mut Vec<Value>) {
        let mut open: Vec<(i64, ItemKind)> = self
            .items
            .values()
            .filter(|state| state.started && !state.completed)
            .map(|state| (state.index, state.kind))
            .collect();
        open.sort_by_key(|(index, _)| *index);
        for (index, kind) in open {
            if matches!(kind, ItemKind::Text | ItemKind::Thinking) {
                out.push(self.stream(
                    index,
                    json!({ "type": "content_block_stop", "index": index }),
                ));
            }
        }
        for state in self.items.values_mut() {
            state.completed = true;
        }
    }

    /// A run whose events ended without `turn/completed`: its error, or stopped.
    fn finish(&mut self, interrupted: bool, stderr: &str, elapsed_ms: u64) -> Vec<Value> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        let error = if interrupted {
            Some("Codex stopped.".to_owned())
        } else if let Some(error) = self.last_error.clone() {
            Some(error)
        } else if !stderr.is_empty() {
            Some(format!(
                "Codex ended without an answer: {}",
                diag::gist(stderr, 300)
            ))
        } else {
            Some("Codex ended without an answer".to_owned())
        };
        vec![self.result(error, elapsed_ms)]
    }

    fn result(&self, error: Option<String>, elapsed_ms: u64) -> Value {
        let session = self.thread_id.lock().clone();
        let duration = if elapsed_ms > 0 {
            elapsed_ms
        } else {
            now_ms().saturating_sub(self.started_ms)
        };
        let subtype = if error.is_some() {
            "error_during_execution"
        } else {
            "success"
        };
        let mut out = json!({
            "type": "result",
            "subtype": subtype,
            "is_error": error.is_some(),
            "duration_ms": duration,
            "duration_api_ms": duration,
            "num_turns": self.calls,
            "result": self.last_text,
            "session_id": session,
            "total_cost_usd": 0.0,
            "model": self.model,
            "stop_reason": if error.is_some() { "error" } else { "stop" },
            "usage": {
                "input_tokens": self.input,
                "output_tokens": self.output,
                "cache_read_input_tokens": self.cache_read,
                "cache_creation_input_tokens": self.cache_write,
            },
        });
        if let Some(error) = error {
            if let Some(fields) = out.as_object_mut() {
                fields.insert("errors".into(), json!([error]));
            }
        }
        out
    }
}

/// The tool name and arguments an item shows in the chat.
fn tool_spec(item: &Value) -> Option<(String, Value)> {
    let kind = item.get("type").and_then(Value::as_str)?;
    match kind {
        "mcpToolCall" => {
            let server = item.get("server").and_then(Value::as_str).unwrap_or("");
            let tool = item.get("tool").and_then(Value::as_str).unwrap_or("tool");
            let name = if server == "edit" {
                format!("mcp__edit__{tool}")
            } else {
                tool.to_owned()
            };
            let given = item.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let args = if given.is_object() {
                given
            } else if given.is_null() {
                json!({})
            } else {
                json!({ "arguments": given })
            };
            Some((name, args))
        }
        "commandExecution" => {
            let command = item.get("command").and_then(Value::as_str).unwrap_or("");
            let mut args = json!({ "command": command });
            if let Some(cwd) = item.get("cwd").and_then(Value::as_str) {
                if let Some(fields) = args.as_object_mut() {
                    fields.insert("cwd".into(), json!(cwd));
                }
            }
            Some(("Bash".to_owned(), args))
        }
        "fileChange" => {
            let paths: Vec<String> = item
                .get("changes")
                .and_then(Value::as_array)
                .map(|changes| {
                    changes
                        .iter()
                        .filter_map(|change| {
                            change
                                .get("path")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                        })
                        .collect()
                })
                .unwrap_or_default();
            let args = if let [path] = paths.as_slice() {
                json!({ "file_path": path })
            } else {
                json!({ "files": paths.join(", ") })
            };
            Some(("Edit".to_owned(), args))
        }
        "dynamicToolCall" => {
            let tool = item.get("tool").and_then(Value::as_str).unwrap_or("tool");
            let name = match item.get("namespace").and_then(Value::as_str) {
                Some(namespace) if !namespace.is_empty() => format!("{namespace}__{tool}"),
                _ => tool.to_owned(),
            };
            let args = item.get("arguments").cloned().unwrap_or_else(|| json!({}));
            Some((name, args))
        }
        _ => None,
    }
}

/// Whether a tool item failed and the words its row carries.
fn tool_result(item: &Value) -> (bool, String) {
    let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
    let status = item.get("status").and_then(Value::as_str).unwrap_or("");
    match kind {
        "mcpToolCall" => {
            let failed = status == "failed" || item.get("error").is_some_and(Value::is_object);
            if failed {
                if let Some(message) = item
                    .get("error")
                    .and_then(|error| error.get("message"))
                    .and_then(Value::as_str)
                {
                    return (true, message.to_owned());
                }
            }
            let said = item
                .get("result")
                .and_then(|result| result.get("content"))
                .map(claude::result_text)
                .unwrap_or_default();
            if !said.is_empty() {
                return (failed, said);
            }
            if let Some(structured) = item
                .get("result")
                .and_then(|result| result.get("structuredContent"))
                .filter(|structured| !structured.is_null())
            {
                return (failed, structured.to_string());
            }
            if failed {
                if let Some(message) = item
                    .get("error")
                    .and_then(|error| error.get("message"))
                    .and_then(Value::as_str)
                {
                    return (true, message.to_owned());
                }
                return (true, "The tool failed".to_owned());
            }
            (false, String::new())
        }
        "commandExecution" => {
            let exit_failed = item
                .get("exitCode")
                .and_then(Value::as_i64)
                .is_some_and(|code| code != 0);
            let failed = status == "failed" || status == "declined" || exit_failed;
            let mut said = item
                .get("aggregatedOutput")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            if said.is_empty() && failed {
                said = if status == "declined" {
                    "The command wasn't allowed.".to_owned()
                } else if let Some(code) = item.get("exitCode").and_then(Value::as_i64) {
                    format!("Command failed (exit code {code}).")
                } else {
                    "The command failed.".to_owned()
                };
            }
            (failed, said)
        }
        "fileChange" => {
            let failed = status == "failed" || status == "declined";
            let count = item
                .get("changes")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let said = if failed {
                "The file change failed.".to_owned()
            } else {
                format!("Updated {count} file{}.", if count == 1 { "" } else { "s" })
            };
            (failed, said)
        }
        "dynamicToolCall" => {
            let failed =
                status == "failed" || item.get("success").and_then(Value::as_bool) == Some(false);
            let said = item
                .get("contentItems")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|one| one.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            (failed, said)
        }
        _ => (false, String::new()),
    }
}

/// The result's own error, as the chat says it.
pub fn result_error(result: &Value) -> Option<String> {
    claude::result_error(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn translator() -> Translator {
        Translator::new(
            MODEL.to_owned(),
            Arc::new(Mutex::new(Some("th_1".to_owned()))),
        )
    }

    #[test]
    fn codex_events_read_as_claude_messages() {
        let mut t = translator();
        let mut out = Vec::new();
        out.extend(t.on_event(
            json!({
                "method": "item/started",
                "params": { "item": { "type": "agentMessage", "id": "msg_1", "text": "" } },
            }),
            1,
        ));
        out.extend(t.on_event(
            json!({
                "method": "item/agentMessage/delta",
                "params": { "itemId": "msg_1", "delta": "Hello" },
            }),
            2,
        ));
        out.extend(t.on_event(
            json!({
                "method": "item/completed",
                "params": { "item": { "type": "agentMessage", "id": "msg_1", "text": "Hello" } },
            }),
            3,
        ));
        out.extend(t.on_event(
            json!({
                "method": "item/started",
                "params": { "item": {
                    "type": "mcpToolCall", "id": "call_1", "server": "edit", "tool": "get_edit_context",
                    "arguments": { "detail": "full" }, "status": "inProgress",
                } },
            }),
            4,
        ));
        out.extend(t.on_event(
            json!({
                "method": "item/completed",
                "params": { "item": {
                    "type": "mcpToolCall", "id": "call_1", "server": "edit", "tool": "get_edit_context",
                    "arguments": { "detail": "full" }, "status": "completed",
                    "result": { "content": [{ "type": "text", "text": "ok" }] },
                } },
            }),
            5,
        ));
        out.extend(t.on_event(
            json!({
                "method": "thread/tokenUsage/updated",
                "params": { "tokenUsage": {
                    "last": { "inputTokens": 10, "outputTokens": 4, "cachedInputTokens": 2, "cacheWriteInputTokens": 1 },
                    "total": { "inputTokens": 10, "outputTokens": 4, "cachedInputTokens": 2, "cacheWriteInputTokens": 1 },
                } },
            }),
            6,
        ));
        out.extend(t.on_event(
            json!({
                "method": "turn/completed",
                "params": { "turn": { "status": "completed", "durationMs": 1234 } },
            }),
            7,
        ));
        assert_eq!(out[0]["type"], "system");
        assert_eq!(out[0]["session_id"], "th_1");
        assert!(out
            .iter()
            .any(|message| message.to_string().contains("text_delta")));
        assert!(out
            .iter()
            .any(|message| message.to_string().contains("mcp__edit__get_edit_context")));
        assert!(out
            .iter()
            .any(|message| message.to_string().contains("tool_result")));
        let result = out.last().unwrap();
        assert_eq!(result["subtype"], "success");
        assert_eq!(result["usage"]["input_tokens"], 8);
        assert_eq!(result["usage"]["cache_read_input_tokens"], 2);
        assert_eq!(result["session_id"], "th_1");
    }

    #[test]
    fn codex_error_and_interrupt_are_errors() {
        let mut t = translator();
        let out = t.on_event(
            json!({
                "method": "turn/completed",
                "params": { "turn": {
                    "status": "failed",
                    "error": { "message": "Model unavailable" },
                } },
            }),
            1,
        );
        let result = out.last().unwrap();
        assert_eq!(result["subtype"], "error_during_execution");
        assert_eq!(result["is_error"], true);
        assert_eq!(result["errors"][0], "Model unavailable");

        let mut stopped = translator();
        let done = stopped.finish(true, "", 10);
        assert_eq!(done[0]["errors"][0], "Codex stopped.");
    }

    #[test]
    fn only_edits_own_tool_approvals_are_accepted() {
        let ask = |kind: Option<&str>, server: &str| {
            let mut params = json!({ "serverName": server });
            if let Some(kind) = kind {
                params["_meta"] = json!({ "codex_approval_kind": kind });
            }
            server_response("mcpServer/elicitation/request", &params).unwrap()["action"].clone()
        };
        assert_eq!(ask(Some("mcp_tool_call"), "edit"), "accept");
        assert_eq!(ask(Some("mcp_tool_call"), "github"), "decline");
        assert_eq!(ask(None, "edit"), "decline");
        assert_eq!(ask(Some("other"), "edit"), "decline");
    }

    #[test]
    fn edits_sessions_switch_off_other_servers_and_apps() {
        let inherited = json!({
            "mcp_servers": { "github": {}, "edit": {} },
            "apps": { "drive": { "enabled": true } },
        });
        let config = edit_only(&inherited, json!({ "url": "http://x" }));
        assert_eq!(config["mcp_servers"]["github"]["enabled"], false);
        assert_eq!(config["mcp_servers"]["edit"]["url"], "http://x");
        assert_eq!(config["apps"]["drive"]["enabled"], false);
        assert_eq!(config["apps"]["_default"]["enabled"], false);
    }

    #[test]
    fn mcp_tool_call_results_and_errors_are_read() {
        let (failed, said) = tool_result(&json!({
            "type": "mcpToolCall",
            "status": "completed",
            "result": { "content": [{ "type": "text", "text": "context" }] },
        }));
        assert!(!failed);
        assert_eq!(said, "context");
        let (failed, said) = tool_result(&json!({
            "type": "mcpToolCall",
            "status": "failed",
            "error": { "message": "boom" },
        }));
        assert!(failed);
        assert_eq!(said, "boom");
        let (failed, said) = tool_result(&json!({
            "type": "commandExecution",
            "status": "completed",
            "exitCode": 2,
            "aggregatedOutput": "bad",
        }));
        assert!(failed);
        assert_eq!(said, "bad");
    }

    #[test]
    fn the_model_is_codex_only() {
        assert!(is_model(MODEL));
        assert!(!is_model(API_MODEL));
        assert_eq!(name_of(MODEL), Some(NAME));
        assert_eq!(name_of("claude-opus-5-6"), None);
        assert_eq!(EFFORT, "low");
    }
}
