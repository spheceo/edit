//! OpenCode as another agent runtime for Edit's built-in agent: the person's own `opencode` CLI (signed in by
//! them, billed to them), started as `opencode run --format json --standalone --auto --thinking --agent edit
//! --model <provider/model#variant>` with one generated config per project under `<home>/agent/opencode/<project>/`.
//! The config defines Edit's `edit` agent (the same instructions and MCP server Claude Code gets, with shell, web,
//! subagents and external files denied) and exposes only Edit's remote MCP server with Code Mode off.
//!
//! The CLI's JSONL events are translated into the Claude Code stream-json messages the chat already knows
//! (`follow::on_message`): `step_start` → message start, `reasoning` → a thinking block, `text` → a text block,
//! `tool_use` → tool use + result, `error` → an error result, and process exit → a success result with summed cost
//! and tokens. A stored chat's thread is OpenCode's session id, resumed with `--session`. Stopping interrupts the
//! whole process group, as Claude Code's turns do.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::mpsc;

use crate::claude;
use crate::diag;
use crate::files::now_ms;

/// The two OpenCode models Edit offers in an edit chat.
pub const DEEPSEEK: &str = "opencode-go/deepseek-v4.1-flash";
pub const GLM: &str = "opencode-go/glm-5.3-flash";
pub const MUSE: &str = "opencode-go/muse-ember-1.1";
pub const MODELS: [&str; 3] = [DEEPSEEK, GLM, MUSE];

/// Said when there's no `opencode` to start.
pub const NOT_INSTALLED: &str =
    "OpenCode isn't installed or isn't on PATH. Install it from https://opencode.ai, sign in, then send your message again.";

/// How long a CLI's `--version` check may take before it's taken as not working.
pub const CHECK: Duration = Duration::from_secs(20);

/// The most of a run's stderr kept for its error.
const STDERR_KEPT: usize = 8 * 1024;

/// How long a finished run may take to exit once its output has ended, before it's ended.
const EXIT_GRACE: Duration = Duration::from_secs(5);

/// Whether `id` is one of the OpenCode models Edit offers.
pub fn is_model(id: &str) -> bool {
    MODELS.contains(&id)
}

/// The model's name as the menu shows it, or `None` for a Claude model.
pub fn name_of(id: &str) -> Option<&'static str> {
    match id {
        DEEPSEEK => Some("DeepSeek V4.1 Flash"),
        GLM => Some("GLM-5.3-Flash"),
        MUSE => Some("Muse Ember 1.1"),
        _ => None,
    }
}

/// The OpenCode reasoning variant Edit's effort level asks for. DeepSeek and GLM offer low, high and max, so medium
/// and xhigh land on the nearest level they do offer; Muse Ember offers low, medium, high and xhigh directly.
pub fn variant_for_effort(model: &str, effort: &str) -> &'static str {
    if model == MUSE {
        return match effort {
            "low" => "low",
            "medium" => "medium",
            "high" => "high",
            "xhigh" => "xhigh",
            "max" => "max",
            _ => "low",
        };
    }
    match effort {
        "max" => "max",
        "high" | "xhigh" => "high",
        _ => "low",
    }
}

/// `provider/model#variant` as `--model` takes it.
pub fn selector(model: &str, effort: &str) -> String {
    format!("{model}#{}", variant_for_effort(model, effort))
}

// ---------------------------------------------------------------------------------------------------- finding it

/// Where the user's `opencode` may be: `EDIT_OPENCODE`, then PATH, then where its installer puts it.
pub fn candidates() -> Vec<PathBuf> {
    let home = crate::files::user_home();
    let mut out = Vec::new();
    if let Ok(given) = std::env::var("EDIT_OPENCODE") {
        if !given.is_empty() {
            out.push(PathBuf::from(given));
        }
    }
    out.extend(crate::process::which("opencode"));
    out.extend([
        home.join(".opencode/bin/opencode"),
        home.join(".local/bin/opencode"),
        PathBuf::from("/opt/homebrew/bin/opencode"),
        PathBuf::from("/usr/local/bin/opencode"),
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

/// The user's `opencode` (blocking), or `given` when it's named outright (a test's stand-in, `EDIT_OPENCODE`).
pub fn find(given: Option<&Path>) -> Option<PathBuf> {
    if let Some(given) = given {
        return runs(given).then(|| given.to_path_buf());
    }
    candidates().into_iter().find(|path| runs(path))
}

/// The CLI's status as the agent panel reads it: `{provider, ready, state, path?, version?, error?}`.
pub fn check(binary: Option<PathBuf>) -> Value {
    let Some(binary) = binary else {
        return json!({ "provider": "opencode", "ready": false, "state": "missing", "error": NOT_INSTALLED });
    };
    let (status, version) = run_check(&binary, &["--version"], CHECK);
    if status != Some(0) {
        return json!({ "provider": "opencode", "ready": false, "state": "error", "error": "OpenCode didn't start. Open a terminal and run `opencode --version`.", "path": binary.to_string_lossy() });
    }
    let version = version.trim().to_owned();
    json!({
        "provider": "opencode",
        "ready": true,
        "state": "ready",
        "path": binary.to_string_lossy(),
        "version": version,
    })
}

// --------------------------------------------------------------------------------------------- configuration

/// The generated config for one project's OpenCode runs. Only Edit's MCP server is configured (Code Mode off, so
/// its tools are listed directly), shell/web/subagents/skills and access outside the effects folder are denied,
/// and the `edit` agent replaces OpenCode's own system prompt with Edit's.
pub fn config(system: &str, mcp_url: &str, token: Option<&str>) -> Value {
    let mut mcp = json!({
        "type": "remote",
        "url": mcp_url,
        "oauth": false,
        "codemode": false,
    });
    if let Some(token) = token {
        if let Some(fields) = mcp.as_object_mut() {
            fields.insert("headers".into(), json!({ "X-Edit-Token": token }));
        }
    }
    let permissions = json!([
        { "action": "execute", "resource": "*", "effect": "deny" },
        { "action": "shell", "resource": "*", "effect": "deny" },
        { "action": "webfetch", "resource": "*", "effect": "deny" },
        { "action": "websearch", "resource": "*", "effect": "deny" },
        { "action": "subagent", "resource": "*", "effect": "deny" },
        { "action": "skill", "resource": "*", "effect": "deny" },
        { "action": "question", "resource": "*", "effect": "deny" },
        { "action": "browser", "resource": "*", "effect": "deny" },
        { "action": "generate_*", "resource": "*", "effect": "deny" },
        { "action": "video_*", "resource": "*", "effect": "deny" },
        { "action": "automation*", "resource": "*", "effect": "deny" },
        { "action": "worktree_*", "resource": "*", "effect": "deny" },
        { "action": "opencode_*", "resource": "*", "effect": "deny" },
        { "action": "external_directory", "resource": "*", "effect": "deny" },
    ]);
    json!({
        "$schema": "https://opencode.ai/config.json",
        "update": "disable",
        "default_agent": "edit",
        "agents": {
            "edit": {
                "description": "Edit's built-in video editing agent",
                "mode": "primary",
                "system": system,
                "permissions": permissions,
            }
        },
        "mcp": { "servers": { "edit": mcp } },
    })
}

/// Environment every OpenCode run gets: auto-update off, the user's global and project OpenCode configs ignored
/// (ours is named by `OPENCODE_CONFIG_DIR`/`OPENCODE_CONFIG`), and Claude Code's prompts and skills not loaded.
pub fn environment() -> Vec<(String, Option<String>)> {
    [
        ("OPENCODE_DISABLE_AUTOUPDATE", "1"),
        ("OPENCODE_DISABLE_PROJECT_CONFIG", "1"),
        ("OPENCODE_DISABLE_CLAUDE_CODE_PROMPT", "1"),
        ("OPENCODE_DISABLE_CLAUDE_CODE_SKILLS", "1"),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), Some(value.to_owned())))
    .collect()
}

// ------------------------------------------------------------------------------------------------------ a session

/// One run's options, as `opencode run`'s flags and environment.
#[derive(Clone, Debug)]
pub struct Options {
    pub binary: PathBuf,
    pub cwd: PathBuf,
    pub config: PathBuf,
    pub config_dir: PathBuf,
    /// `provider/model#variant`.
    pub model: String,
    /// OpenCode's session id to carry on, if any.
    pub resume: Option<String>,
    /// Pictures attached to the message (`--file`).
    pub files: Vec<PathBuf>,
}

impl Options {
    pub fn base(binary: &Path, cwd: &Path, config: &Path, config_dir: &Path, model: &str) -> Self {
        Self {
            binary: binary.to_path_buf(),
            cwd: cwd.to_path_buf(),
            config: config.to_path_buf(),
            config_dir: config_dir.to_path_buf(),
            model: model.to_owned(),
            resume: None,
            files: Vec::new(),
        }
    }

    fn argv(&self) -> Vec<String> {
        let mut out: Vec<String> = [
            "run",
            "--format",
            "json",
            "--standalone",
            "--auto",
            "--thinking",
            "--agent",
            "edit",
            "--model",
            &self.model,
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        if let Some(thread) = &self.resume {
            out.push("--session".to_owned());
            out.push(thread.clone());
        }
        for file in &self.files {
            out.push("--file".to_owned());
            out.push(file.to_string_lossy().into_owned());
        }
        out
    }
}

/// One running OpenCode process: its stdin (the prompt), stdout events translated as Claude Code messages, and its
/// process group for stopping.
pub struct Session {
    stdin: Arc<tokio::sync::Mutex<Option<ChildStdin>>>,
    lines: tokio::sync::Mutex<mpsc::UnboundedReceiver<Value>>,
    pending: Mutex<VecDeque<Value>>,
    translator: Mutex<Translator>,
    finished: AtomicBool,
    child: Mutex<Option<Child>>,
    pid: Option<u32>,
    stderr: Arc<Mutex<String>>,
    closed: AtomicBool,
    interrupted: AtomicBool,
    started: Instant,
}

impl Session {
    /// Starts OpenCode with `options`; its prompt is sent once through `send`.
    pub fn start(options: &Options) -> std::io::Result<Arc<Self>> {
        let _ = std::fs::create_dir_all(&options.cwd);
        let _ = std::fs::create_dir_all(&options.config_dir);
        let mut command = tokio::process::Command::new(&options.binary);
        command
            .args(options.argv())
            .current_dir(&options.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        for (key, value) in environment() {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
        command.env("OPENCODE_CONFIG_DIR", &options.config_dir);
        command.env("OPENCODE_CONFIG", &options.config);
        let mut child = command.spawn()?;
        let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take()));
        let stdout = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let (sender, receiver) = mpsc::unbounded_channel();
        let stderr = Arc::new(Mutex::new(String::new()));
        let pid = child.id();
        if let Some(stdout) = stdout {
            tokio::spawn(read_events(stdout, sender));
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
        Ok(Arc::new(Self {
            stdin,
            lines: tokio::sync::Mutex::new(receiver),
            pending: Mutex::default(),
            translator: Mutex::new(Translator::new(options.model.clone())),
            finished: AtomicBool::new(false),
            child: Mutex::new(Some(child)),
            pid,
            stderr,
            closed: AtomicBool::new(false),
            interrupted: AtomicBool::new(false),
            started: Instant::now(),
        }))
    }

    /// Sends the prompt and closes stdin, which is how `opencode run` starts reading it.
    pub async fn send(&self, text: &str) -> Result<(), String> {
        let mut stdin = self.stdin.lock().await;
        let Some(mut pipe) = stdin.take() else {
            return Err("OpenCode's input is closed".to_owned());
        };
        let mut owned = text.to_owned();
        owned.push('\n');
        pipe.write_all(owned.as_bytes())
            .await
            .map_err(|error| format!("writing to OpenCode: {error}"))?;
        pipe.flush()
            .await
            .map_err(|error| format!("writing to OpenCode: {error}"))?;
        Ok(())
    }

    /// The next Claude-like stream message, or `None` once the run ended and its result was delivered.
    pub async fn next(&self) -> Option<Value> {
        if let Some(next) = self.pending.lock().pop_front() {
            return Some(next);
        }
        let mut lines = self.lines.lock().await;
        loop {
            match lines.recv().await {
                Some(event) => {
                    let messages = self.translator.lock().on_event(event, now_ms());
                    if !messages.is_empty() {
                        let mut queue = self.pending.lock();
                        let mut messages = messages.into_iter();
                        let first = messages.next()?;
                        queue.extend(messages);
                        return Some(first);
                    }
                }
                None => return self.finish_result().await,
            }
        }
    }

    /// The run's final `result` message, once, and `None` afterwards.
    async fn finish_result(&self) -> Option<Value> {
        if self.finished.swap(true, Ordering::AcqRel) {
            return None;
        }
        let failed = self.exit_failure().await;
        let stderr = self.stderr();
        let interrupted = self.interrupted.load(Ordering::Acquire);
        let elapsed = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let messages =
            self.translator
                .lock()
                .finish(interrupted, failed.as_deref(), &stderr, elapsed);
        let mut messages = messages.into_iter();
        let first = messages.next();
        self.pending.lock().extend(messages);
        first
    }

    /// How the process exited once its output ended, when that wasn't normally; one still there after `EXIT_GRACE`
    /// is left for `finish` to end.
    async fn exit_failure(&self) -> Option<String> {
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

    /// Stops the turn: kills its process group and waits up to `time` for it to exit.
    pub async fn interrupt(&self, time: Duration) -> Result<(), String> {
        self.interrupted.store(true, Ordering::Release);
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

/// Reads `opencode run --format json`'s lines; non-JSON lines (warnings) are left out.
async fn read_events(stdout: tokio::process::ChildStdout, sender: mpsc::UnboundedSender<Value>) {
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let Ok(event) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if sender.send(event).is_err() {
            break;
        }
    }
}

// ------------------------------------------------------------------------------------------- translating events

/// An Edit tool as OpenCode names it (`edit_get_edit_context`) mapped to Claude Code's (`mcp__edit__get_edit_context`)
/// so the chat's existing tool rows know it; OpenCode's built-in file tools get Claude's names too.
pub fn mapped_tool(name: &str) -> String {
    if let Some(rest) = name.strip_prefix("edit_") {
        return format!("mcp__edit__{rest}");
    }
    match name {
        "read" => "Read".to_owned(),
        "write" => "Write".to_owned(),
        "edit" | "patch" => "Edit".to_owned(),
        "glob" => "Glob".to_owned(),
        "grep" => "Grep".to_owned(),
        "shell" => "Bash".to_owned(),
        "webfetch" => "WebFetch".to_owned(),
        "websearch" => "WebSearch".to_owned(),
        "subagent" | "task" => "Agent".to_owned(),
        other => other.to_owned(),
    }
}

/// `opencode run --format json`'s events as the Claude Code stream-json messages follow::on_message understands.
struct Translator {
    model: String,
    started_ms: u64,
    session: Option<String>,
    init_sent: bool,
    message: Option<String>,
    block: i64,
    calls: u32,
    steps: u32,
    last_text: String,
    cost: f64,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    saw_step_finish: bool,
    /// A step began and hasn't finished: the run isn't done, whatever the steps before it said.
    in_step: bool,
    last_reason: Option<String>,
    error: Option<String>,
    tools_seen: HashSet<String>,
    finished: bool,
}

impl Translator {
    fn new(model: String) -> Self {
        Self {
            model,
            started_ms: now_ms(),
            session: None,
            init_sent: false,
            message: None,
            block: 0,
            calls: 0,
            steps: 0,
            last_text: String::new(),
            cost: 0.0,
            input: 0,
            output: 0,
            cache_read: 0,
            cache_write: 0,
            saw_step_finish: false,
            in_step: false,
            last_reason: None,
            error: None,
            tools_seen: HashSet::new(),
            finished: false,
        }
    }

    fn stream(&self, _index: i64, event: Value) -> Value {
        json!({ "type": "stream_event", "event": event })
    }

    fn on_event(&mut self, event: Value, _now: u64) -> Vec<Value> {
        if self.finished {
            return Vec::new();
        }
        let mut out = Vec::new();
        let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
        let part = event.get("part").cloned().unwrap_or_else(|| json!({}));
        let session = event
            .get("sessionID")
            .and_then(Value::as_str)
            .or_else(|| part.get("sessionID").and_then(Value::as_str));
        if let Some(session) = session.filter(|one| self.session.as_deref() != Some(*one)) {
            self.session = Some(session.to_owned());
            if !self.init_sent {
                self.init_sent = true;
                out.push(json!({
                    "type": "system",
                    "subtype": "init",
                    "session_id": session,
                }));
            }
        }
        match kind {
            "step_start" => {
                let id = part
                    .get("messageID")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                self.message = Some(id);
                self.in_step = true;
                self.block = 0;
                self.calls += 1;
                out.push(self.stream(0, json!({ "type": "message_start", "message": {} })));
            }
            "reasoning" => {
                let index = self.block;
                self.block += 1;
                out.push(self.stream(
                    index,
                    json!({ "type": "content_block_start", "index": index, "content_block": { "type": "thinking" } }),
                ));
                out.push(self.stream(
                    index,
                    json!({ "type": "content_block_stop", "index": index }),
                ));
            }
            "text" => {
                let text = part.get("text").and_then(Value::as_str).unwrap_or("");
                if !text.is_empty() {
                    let index = self.block;
                    self.block += 1;
                    out.push(self.stream(
                        index,
                        json!({ "type": "content_block_start", "index": index, "content_block": { "type": "text", "text": "" } }),
                    ));
                    out.push(self.stream(
                        index,
                        json!({ "type": "content_block_delta", "index": index, "delta": { "type": "text_delta", "text": text } }),
                    ));
                    out.push(self.stream(
                        index,
                        json!({ "type": "content_block_stop", "index": index }),
                    ));
                    self.last_text = text.to_owned();
                }
            }
            "tool_use" => {
                let use_id = part
                    .get("id")
                    .or_else(|| part.get("partID"))
                    .and_then(Value::as_str)
                    .unwrap_or("open-code-tool")
                    .to_owned();
                let raw = part.get("tool").and_then(Value::as_str).unwrap_or("tool");
                let tool = mapped_tool(raw);
                let state = part.get("state").cloned().unwrap_or_else(|| json!({}));
                let status = state.get("status").and_then(Value::as_str).unwrap_or("");
                let failed = status == "error" || status == "failed";
                let final_ = failed || status == "completed" || status == "success";
                let args = state.get("input").cloned().unwrap_or_else(|| json!({}));
                if !self.tools_seen.contains(&use_id) {
                    self.tools_seen.insert(use_id.clone());
                    let index = self.block;
                    self.block += 1;
                    out.push(self.stream(
                        index,
                        json!({
                            "type": "content_block_start",
                            "index": index,
                            "content_block": { "type": "tool_use", "id": use_id, "name": tool },
                        }),
                    ));
                }
                out.push(json!({
                    "type": "assistant",
                    "message": { "content": [{ "type": "tool_use", "id": use_id, "name": tool, "input": args }] },
                }));
                if final_ {
                    let said = tool_output(&state, failed);
                    out.push(json!({
                        "type": "user",
                        "message": { "content": [{
                            "type": "tool_result",
                            "tool_use_id": use_id,
                            "content": [{ "type": "text", "text": said }],
                            "is_error": failed,
                        }] },
                    }));
                }
            }
            "step_finish" => {
                self.steps += 1;
                self.saw_step_finish = true;
                self.in_step = false;
                if let Some(cost) = part.get("cost").and_then(Value::as_f64) {
                    self.cost += cost;
                }
                if let Some(tokens) = part.get("tokens") {
                    self.input += tokens.get("input").and_then(Value::as_u64).unwrap_or(0);
                    self.output += tokens.get("output").and_then(Value::as_u64).unwrap_or(0);
                    if let Some(cache) = tokens.get("cache") {
                        self.cache_read += cache.get("read").and_then(Value::as_u64).unwrap_or(0);
                        self.cache_write += cache.get("write").and_then(Value::as_u64).unwrap_or(0);
                    }
                }
                self.last_reason = part
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            "error" => {
                let why = event
                    .get("error")
                    .and_then(|error| {
                        error
                            .get("message")
                            .and_then(Value::as_str)
                            .or_else(|| error.as_str())
                    })
                    .or_else(|| event.get("message").and_then(Value::as_str))
                    .unwrap_or("OpenCode reported an error");
                self.error = Some(why.to_owned());
                self.finished = true;
                out.push(self.result(Some(why.to_owned()), 0));
            }
            _ => {}
        }
        out
    }

    /// A run whose events ended: its error if any, or success if its last step finished and it exited normally.
    /// `interrupted` marks a turn Edit stopped itself; `failed` is how it exited, when that wasn't normally.
    fn finish(
        &mut self,
        interrupted: bool,
        failed: Option<&str>,
        stderr: &str,
        elapsed_ms: u64,
    ) -> Vec<Value> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        let error = if interrupted {
            Some("OpenCode stopped.".to_owned())
        } else if let Some(error) = self.error.clone() {
            Some(error)
        } else if let Some(ended) = failed
            .map(|status| format!("OpenCode ended with an error ({status})"))
            .or_else(|| {
                (!self.saw_step_finish).then(|| "OpenCode ended without an answer".to_owned())
            })
            .or_else(|| {
                // A step that asked for tools is always followed by one that answers.
                (self.in_step || self.last_reason.as_deref() == Some("tool-calls"))
                    .then(|| "OpenCode ended before its last step finished".to_owned())
            })
        {
            Some(if stderr.trim().is_empty() {
                ended
            } else {
                format!("{ended}: {}", diag::gist(stderr, 300))
            })
        } else {
            match self.last_reason.as_deref() {
                Some("length") | Some("max-tokens") => {
                    Some("OpenCode's reply was cut off at its output limit before the turn was complete.".to_owned())
                }
                Some("content-filter") | Some("refusal") => {
                    Some("OpenCode declined to continue this turn.".to_owned())
                }
                _ => None,
            }
        };
        vec![self.result(error, elapsed_ms)]
    }

    fn result(&self, error: Option<String>, elapsed_ms: u64) -> Value {
        let session = self.session.clone();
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
            "num_turns": self.steps.max(self.calls),
            "result": self.last_text,
            "session_id": session,
            "total_cost_usd": self.cost,
            "model": self.model,
            "stop_reason": self.last_reason.clone().unwrap_or_else(|| "stop".to_owned()),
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

/// A tool call's words: OpenCode keeps its result under `output` (or `error` when it failed).
fn tool_output(state: &Value, failed: bool) -> String {
    let field = if failed { "error" } else { "output" };
    if let Some(text) = state.get(field).and_then(Value::as_str) {
        return text.to_owned();
    }
    if let Some(text) = state.get("output").and_then(Value::as_str) {
        return text.to_owned();
    }
    if let Some(text) = state.get("error").and_then(Value::as_str) {
        return text.to_owned();
    }
    String::new()
}

/// The result's own error, as the chat says it, and the error a failed OpenCode run leaves: none on success.
pub fn result_error(result: &Value) -> Option<String> {
    claude::result_error(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: &str, part: Value) -> Value {
        json!({ "type": kind, "sessionID": "ses_1", "part": part })
    }

    #[test]
    fn opencode_events_read_as_claude_messages() {
        let mut translator = Translator::new("opencode-go/deepseek-v4.1-flash".into());
        let mut out = Vec::new();
        out.extend(translator.on_event(
            event(
                "step_start",
                json!({ "type": "step-start", "messageID": "msg_1" }),
            ),
            1,
        ));
        out.extend(translator.on_event(
            event(
                "reasoning",
                json!({ "type": "reasoning", "text": "thinking", "messageID": "msg_1" }),
            ),
            2,
        ));
        out.extend(translator.on_event(
            event(
                "text",
                json!({ "type": "text", "text": "Hello", "messageID": "msg_1" }),
            ),
            3,
        ));
        out.extend(translator.on_event(
            event(
                "tool_use",
                json!({
                    "type": "tool",
                    "id": "call_1",
                    "tool": "edit_get_edit_context",
                    "state": { "status": "completed", "input": { "detail": "full" }, "output": "ok" },
                    "messageID": "msg_1",
                }),
            ),
            4,
        ));
        out.extend(translator.on_event(
            event(
                "step_finish",
                json!({
                    "type": "step-finish",
                    "reason": "stop",
                    "cost": 0.01,
                    "tokens": { "input": 10, "output": 4, "cache": { "read": 2, "write": 1 } },
                    "messageID": "msg_1",
                }),
            ),
            5,
        ));
        out.extend(translator.finish(false, None, "", 1234));
        assert_eq!(out[0]["type"], "system");
        assert_eq!(out[0]["session_id"], "ses_1");
        assert!(out
            .iter()
            .any(|message| message.to_string().contains("content_block_start")));
        assert!(out
            .iter()
            .any(|message| message.to_string().contains("mcp__edit__get_edit_context")));
        assert!(out
            .iter()
            .any(|message| message.to_string().contains("tool_result")));
        let result = out.last().unwrap();
        assert_eq!(result["subtype"], "success");
        assert_eq!(result["usage"]["input_tokens"], 10);
        assert_eq!(result["usage"]["cache_read_input_tokens"], 2);
        assert_eq!(result["total_cost_usd"], 0.01);
        assert_eq!(result["session_id"], "ses_1");
    }

    #[test]
    fn opencode_error_and_interrupt_are_errors() {
        let mut translator = Translator::new("opencode-go/glm-5.3-flash".into());
        let out = translator.on_event(
            json!({
                "type": "error",
                "sessionID": "ses_2",
                "error": { "type": "provider.no-route", "message": "Model unavailable: opencode-go/nope" },
            }),
            1,
        );
        let result = out.last().unwrap();
        assert_eq!(result["subtype"], "error_during_execution");
        assert_eq!(result["is_error"], true);
        assert_eq!(result["errors"][0], "Model unavailable: opencode-go/nope");

        let mut stopped = Translator::new("opencode-go/glm-5.3-flash".into());
        let done = stopped.finish(true, Some("signal: 9"), "", 10);
        assert_eq!(done[0]["errors"][0], "OpenCode stopped.");
    }

    #[tokio::test]
    async fn a_run_that_dies_in_a_later_step_is_an_error() {
        let start =
            json!({ "type": "step_start", "sessionID": "ses_1", "part": { "messageID": "m" } });
        let done = |reason: &str| json!({ "type": "step_finish", "sessionID": "ses_1", "part": { "reason": reason } });
        let cases = [
            // One step done, the next begun: what the review found reported as success.
            (
                vec![start.clone(), done("tool-calls"), start.clone()],
                1,
                Some("exit status: 1"),
            ),
            (
                vec![start.clone(), done("tool-calls"), start.clone()],
                0,
                Some("before its last step"),
            ),
            (
                vec![start.clone(), done("tool-calls")],
                0,
                Some("before its last step"),
            ),
            (vec![start.clone(), done("stop")], 3, Some("exit status: 3")),
            (
                vec![
                    start.clone(),
                    done("tool-calls"),
                    start.clone(),
                    done("stop"),
                ],
                0,
                None,
            ),
        ];
        for (events, code, error) in cases {
            let mut translator = Translator::new(GLM.into());
            for event in &events {
                translator.on_event(event.clone(), 1);
            }
            let child = tokio::process::Command::new("sh")
                .args(["-c", &format!("exit {code}")])
                .spawn()
                .unwrap();
            let (sender, receiver) = mpsc::unbounded_channel();
            drop(sender);
            let session = Session {
                stdin: Arc::default(),
                lines: tokio::sync::Mutex::new(receiver),
                pending: Mutex::default(),
                translator: Mutex::new(translator),
                finished: AtomicBool::new(false),
                child: Mutex::new(Some(child)),
                pid: None,
                stderr: Arc::default(),
                closed: AtomicBool::new(false),
                interrupted: AtomicBool::new(false),
                started: Instant::now(),
            };
            let result = session.next().await.unwrap();
            assert_eq!(
                result["is_error"],
                error.is_some(),
                "{events:?} {code}: {result}"
            );
            if let Some(error) = error {
                assert!(
                    result["errors"][0].as_str().unwrap().contains(error),
                    "{result}"
                );
            }
            assert!(session.next().await.is_none());
        }
    }

    #[test]
    fn config_keeps_only_edit_tools_and_the_effects_folder() {
        let config = config(
            "SYSTEM",
            "http://127.0.0.1:7700/mcp?project=p&by=edit",
            Some("secret"),
        );
        assert_eq!(config["agents"]["edit"]["system"], "SYSTEM");
        assert_eq!(config["default_agent"], "edit");
        assert_eq!(config["mcp"]["servers"]["edit"]["codemode"], false);
        assert_eq!(config["mcp"]["servers"]["edit"]["oauth"], false);
        assert_eq!(
            config["mcp"]["servers"]["edit"]["headers"]["X-Edit-Token"],
            "secret"
        );
        let permissions = config["agents"]["edit"]["permissions"].to_string();
        assert!(permissions.contains("execute"));
        assert!(permissions.contains("external_directory"));
    }

    #[test]
    fn effort_maps_to_the_models_variants() {
        assert_eq!(
            selector(DEEPSEEK, "low"),
            "opencode-go/deepseek-v4.1-flash#low"
        );
        assert_eq!(
            selector(DEEPSEEK, "medium"),
            "opencode-go/deepseek-v4.1-flash#low"
        );
        assert_eq!(
            selector(DEEPSEEK, "high"),
            "opencode-go/deepseek-v4.1-flash#high"
        );
        assert_eq!(
            selector(DEEPSEEK, "xhigh"),
            "opencode-go/deepseek-v4.1-flash#high"
        );
        assert_eq!(selector(GLM, "max"), "opencode-go/glm-5.3-flash#max");
        assert_eq!(selector(MUSE, "low"), "opencode-go/muse-ember-1.1#low");
        assert_eq!(
            selector(MUSE, "medium"),
            "opencode-go/muse-ember-1.1#medium"
        );
        assert_eq!(selector(MUSE, "high"), "opencode-go/muse-ember-1.1#high");
        assert_eq!(selector(MUSE, "xhigh"), "opencode-go/muse-ember-1.1#xhigh");
        assert!(is_model(DEEPSEEK));
        assert!(is_model(GLM));
        assert!(is_model(MUSE));
        assert!(!is_model(OPUS_FOR_TEST));
        assert_eq!(name_of(GLM), Some("GLM-5.3-Flash"));
        assert_eq!(name_of(MUSE), Some("Muse Ember 1.1"));
    }

    const OPUS_FOR_TEST: &str = "claude-opus-5-6";
}
