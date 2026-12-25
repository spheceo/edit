//! The person's own Claude Code, driven over its wire protocol (claude.ts, without the Node-only Agent SDK): Edit
//! starts their installed `claude`, signed in by them with `claude auth login` (their plan or API key, billed to
//! them), and never sees or keeps their sign-in.
//!
//! A run is one process: `claude -p --input-format stream-json --output-format stream-json --verbose` with its
//! options as flags (`Options::argv`), user messages written to its stdin as JSON lines, and its messages read from
//! its stdout as JSON lines (`Session`). Control requests go the same way: `initialize` answers the models the plan
//! offers (`list_models`), `interrupt` stops a turn mid-way (the chat's stop and steer). Nothing of the person's setup
//! is loaded: no settings, CLAUDE.md, hooks, MCP servers or claude.ai connectors (`base`), only the MCP servers a
//! caller names (Edit's own `/mcp?project=…&by=edit` for the agent; the scoped `/mcp/{kind}/{token}` servers for the
//! script mode, Ideas and Thumbnails, which drive it with `run_turn`).
//!
//! `EDIT_CLAUDE` names the binary outright (a dev setup, the trials); tests give each server its own
//! (`agent::Agents::use_claude`), so the whole stdin/stdout loop runs against a stand-in script.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{mpsc, oneshot};

use crate::diag;

/// Claude Code's own Opus, whichever it is there: the model list's default and the sign-in check, which must work on any
/// version. Edit's turns name their model by id (`agent/models.rs`).
pub const DEFAULT_MODEL: &str = "opus";

/// The thinking levels Claude Code takes.
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Edit's own default thinking level, for the panel's catalog (`@edit/types/models` DEFAULT_EFFORT).
pub const DEFAULT_EFFORT: &str = "medium";

/// How long a CLI's `--version` or sign-in check may take before it's taken as not working.
pub const CHECK: Duration = Duration::from_secs(20);

/// How long Claude Code may take to list its models.
pub const MODELS_TIME: Duration = Duration::from_secs(60);

/// Where Edit's in-app edit agent compacts: Claude Code's 400k window for 1M models (parallel agents re-read
/// 500k–965k sessions while iterating at 1M).
pub const EDIT_COMPACT_WINDOW: u64 = 400_000;
/// Where a single-shot prompt longer than 180k compacts at most (script/claude.ts `compactAbove`).
pub const FULL_COMPACT_WINDOW: u64 = 1_000_000;

/// What to say when Claude Code's sign-in ran out mid-turn (`auth status` can still say signed in).
pub const SIGN_IN_AGAIN: &str = "Claude Code's sign-in on this computer has expired or was signed out. Open a terminal, run `claude`, type /login and sign in, then send your message again.";

/// Said when there's no `claude` to start.
pub const NOT_INSTALLED: &str = "Claude Code isn't installed. Install it with `curl -fsSL https://claude.ai/install.sh | bash`, then `claude auth login`.";

/// Credentials that may come inherited from the person's shell.
const CREDENTIALS: [&str; 3] = [
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY",
];

/// The most of a run's stderr kept for its error.
const STDERR_KEPT: usize = 8 * 1024;

/// How long a finished run may take to exit once its stdin closes, before it's ended.
const EXIT_GRACE: Duration = Duration::from_secs(5);

static STORED_LOGIN: AtomicBool = AtomicBool::new(false);

/// A verified browser login replaces an inherited token for Edit's children only (claude_support.ts).
pub fn use_stored_login(value: bool) {
    STORED_LOGIN.store(value, Ordering::Relaxed);
}

/// The environment changes every child gets: the auto-updater off, and inherited credentials either dropped (a
/// working stored login) or with their whitespace taken out (a pasted `setup-token` carries line breaks).
pub fn environment() -> Vec<(String, Option<String>)> {
    environment_for(STORED_LOGIN.load(Ordering::Relaxed))
}

pub(crate) fn environment_for(stored: bool) -> Vec<(String, Option<String>)> {
    let mut out = vec![("DISABLE_AUTOUPDATER".to_owned(), Some("1".to_owned()))];
    for key in CREDENTIALS {
        if stored {
            out.push((key.to_owned(), None));
        } else if let Ok(value) = std::env::var(key) {
            let clean: String = value.chars().filter(|c| !c.is_whitespace()).collect();
            if clean != value {
                out.push((key.to_owned(), Some(clean)));
            }
        }
    }
    out
}

/// The names of the credentials that would override a saved browser login (never their values).
pub fn overrides() -> Vec<&'static str> {
    if STORED_LOGIN.load(Ordering::Relaxed) {
        return Vec::new();
    }
    CREDENTIALS
        .into_iter()
        .filter(|key| std::env::var(key).is_ok_and(|value| !value.is_empty()))
        .collect()
}

// ---------------------------------------------------------------------------------------------------- finding it

/// Where the user's `claude` may be: `EDIT_CLAUDE`, then PATH, then where its installers put it.
pub fn candidates() -> Vec<PathBuf> {
    let home = crate::files::user_home();
    let mut out = Vec::new();
    if let Ok(given) = std::env::var("EDIT_CLAUDE") {
        if !given.is_empty() {
            out.push(PathBuf::from(given));
        }
    }
    out.extend(crate::process::which("claude"));
    out.extend([
        home.join(".local/bin/claude"),
        home.join(".claude/local/claude"),
        PathBuf::from("/opt/homebrew/bin/claude"),
        PathBuf::from("/usr/local/bin/claude"),
        home.join(".npm-global/bin/claude"),
    ]);
    out
}

/// A CLI's quick check (`--version`, `auth status`), blocking: its exit code (`None` when it couldn't start or was
/// stopped after `time`) and what it printed.
pub fn run_check(binary: &Path, args: &[&str], time: Duration) -> (Option<i32>, String) {
    let mut command = std::process::Command::new(binary);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (key, value) in environment() {
        match value {
            Some(value) => command.env(key, value),
            None => command.env_remove(key),
        };
    }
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

/// Whether `binary --version` runs and succeeds (blocking).
pub fn runs(binary: &Path) -> bool {
    binary.is_file() && run_check(binary, &["--version"], CHECK).0 == Some(0)
}

/// The user's `claude` (blocking), or `given` when it's named outright (a test's stand-in, `EDIT_CLAUDE`).
pub fn find(given: Option<&Path>) -> Option<PathBuf> {
    if let Some(given) = given {
        return runs(given).then(|| given.to_path_buf());
    }
    candidates().into_iter().find(|path| runs(path))
}

/// "max" → "Claude Max".
pub fn plan_name(subscription: &str) -> String {
    let lower = subscription.to_lowercase();
    let mut word = subscription;
    if lower.starts_with("claude") {
        word = subscription.get(6..).unwrap_or("").trim_start();
    }
    let lower = word.to_lowercase();
    if let Some(at) = lower.rfind("subscription") {
        if at + "subscription".len() == lower.len() {
            word = word.get(..at).unwrap_or(word).trim_end();
        }
    }
    let mut chars = word.chars();
    let first = chars
        .next()
        .map(|c| c.to_uppercase().collect::<String>())
        .unwrap_or_default();
    format!("Claude {first}{}", chars.as_str())
}

/// Whether Claude Code is installed and signed in, from `claude auth status` (blocking): `{provider, ready, state,
/// error?, path?, version?, email?, plan?}`, its keys sorted as the Bun server sends them.
pub fn check(binary: Option<PathBuf>) -> Value {
    let Some(binary) = binary else {
        return json!({ "provider": "claude", "ready": false, "state": "missing", "error": NOT_INSTALLED });
    };
    let (status, printed) = std::thread::scope(|scope| {
        let status = scope.spawn(|| run_check(&binary, &["auth", "status"], CHECK));
        let printed = run_check(&binary, &["--version"], CHECK);
        (status.join().unwrap_or((None, String::new())), printed)
    });
    let said: Map<String, Value> = serde_json::from_str::<Value>(status.1.trim())
        .ok()
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    let version = (printed.0 == Some(0))
        .then(|| printed.1.trim().to_owned())
        .filter(|version| !version.is_empty());
    let mut out = Map::new();
    out.insert("provider".into(), json!("claude"));
    out.insert("path".into(), json!(binary.to_string_lossy()));
    out.insert("version".into(), json!(version));
    if let Some(email) = said.get("email").and_then(Value::as_str) {
        out.insert("email".into(), json!(email));
    }
    if let Some(subscription) = said.get("subscriptionType").and_then(Value::as_str) {
        out.insert("plan".into(), json!(plan_name(subscription)));
    } else if matches!(
        said.get("authMethod").and_then(Value::as_str),
        Some("api_key" | "apiKey")
    ) {
        out.insert("plan".into(), json!("API key"));
    }
    if said.get("loggedIn").and_then(Value::as_bool) != Some(true) {
        out.insert("ready".into(), json!(false));
        out.insert("state".into(), json!("logged_out"));
        out.insert(
            "error".into(),
            json!(
                "Claude Code isn't signed in. Run `claude auth login` on the machine running Edit."
            ),
        );
        return Value::Object(out);
    }
    out.insert("ready".into(), json!(true));
    out.insert("state".into(), json!("ready"));
    Value::Object(out)
}

// ------------------------------------------------------------------------------------------------- what it says

/// Whether Claude said its sign-in is the problem.
pub fn sign_in_problem(message: &str) -> bool {
    static PATTERN: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)failed to authenticate|oauth (access )?token|invalid (api|x-api) key|authentication_error|please run /login|not logged in|\b401\b").ok()
    });
    PATTERN
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(message))
}

/// A failure because the model was busy (worth trying again), not because of anything in the request
/// (claude_support.ts `busyModel`).
pub fn busy_model(error: &str) -> bool {
    let lower = error.to_lowercase();
    const SIGNS: [&str; 13] = [
        "at capacity",
        "overloaded",
        "temporarily unavailable",
        "try again later",
        "server_error",
        "high demand",
        "internal server error",
        "api_error",
        "connection error",
        "request timed out",
        "stream disconnected",
        "econnreset",
        "socket hang up",
    ];
    static CODES: std::sync::LazyLock<Option<regex::Regex>> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\b(500|502|503|504|529)\b").ok());
    SIGNS.iter().any(|sign| lower.contains(sign))
        || CODES.as_ref().is_some_and(|codes| codes.is_match(&lower))
}

/// A finished run's error, or `None` when it succeeded.
pub fn result_error(result: &Value) -> Option<String> {
    let subtype = result.get("subtype").and_then(Value::as_str);
    if subtype == Some("success") && result.get("is_error").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let errors: Vec<&str> = result
        .get("errors")
        .and_then(Value::as_array)
        .map(|errors| errors.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if !errors.is_empty() {
        return Some(errors.join("; "));
    }
    if let Some(said) = result
        .get("result")
        .and_then(Value::as_str)
        .filter(|said| !said.is_empty())
    {
        return Some(said.to_owned());
    }
    if subtype == Some("error_max_turns") {
        return Some("Claude Code stopped: it reached its limit of turns.".to_owned());
    }
    Some(format!(
        "Claude Code stopped: {}",
        subtype.unwrap_or("an error")
    ))
}

/// An Edit tool as the chat names it: `mcp__edit__get_edit_context` → `get_edit_context`.
pub fn tool_name(name: &str) -> String {
    name.strip_prefix("mcp__edit__").unwrap_or(name).to_owned()
}

/// A tool result's words (its text blocks), for a failed call's row.
pub fn result_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .map(|block| match block.get("text") {
                Some(Value::String(text)) => text.clone(),
                Some(Value::Null) | None => String::new(),
                Some(other) => other.to_string(),
            })
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Claude Code's models as the agent panel lists them (its own "default" row left out); `opus` is the default.
pub fn catalog(models: &[Value]) -> Vec<Value> {
    models
        .iter()
        .filter(|model| model.get("value").and_then(Value::as_str) != Some("default"))
        .map(|model| {
            let value = model.get("value").and_then(Value::as_str).unwrap_or("");
            let efforts = efforts_of(model);
            let default_effort = if efforts.iter().any(|one| one == DEFAULT_EFFORT) {
                DEFAULT_EFFORT.to_owned()
            } else {
                efforts.first().cloned().unwrap_or_default()
            };
            json!({
                "id": value,
                "name": display_name(model),
                "description": model.get("description").and_then(Value::as_str).unwrap_or(""),
                "default_effort": default_effort,
                "efforts": efforts,
                "is_default": value == DEFAULT_MODEL,
            })
        })
        .collect()
}

/// A model's name as Claude Code says it, or its alias.
pub fn display_name(model: &Value) -> String {
    model
        .get("displayName")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .or_else(|| model.get("value").and_then(Value::as_str))
        .unwrap_or("")
        .to_owned()
}

/// The thinking levels a model of Claude Code's takes ([] when it takes none).
pub fn efforts_of(model: &Value) -> Vec<String> {
    if model.get("supportsEffort").and_then(Value::as_bool) != Some(true) {
        return Vec::new();
    }
    model
        .get("supportedEffortLevels")
        .and_then(Value::as_array)
        .map(|levels| {
            levels
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

// --------------------------------------------------------------------------------------------- how it's started

/// One run's options, as Claude Code's flags.
#[derive(Clone, Debug, Default)]
pub struct Options {
    pub binary: PathBuf,
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub system_prompt: Option<String>,
    pub resume: Option<String>,
    /// `{name: {type, url, headers?, …}}`, as `--mcp-config` takes them.
    pub mcp_servers: Map<String, Value>,
    /// The built-in tools offered (`--tools`); `Some([])` offers none.
    pub tools: Option<Vec<String>>,
    pub allowed_tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
    /// The sub-agents its `Agent` tool can start (`--agents`), by name.
    pub agents: Option<Value>,
    pub permission_mode: Option<String>,
    pub max_turns: Option<u32>,
    pub max_budget_usd: Option<f64>,
    pub include_partial_messages: bool,
    pub persist_session: bool,
    /// The answer held to this JSON Schema (`--json-schema`).
    pub json_schema: Option<Value>,
    /// Set on top of the parent's environment (after `environment`).
    pub env: Vec<(String, String)>,
}

/// What every run shares: the user's own `claude`, none of their setup (settings, CLAUDE.md, hooks, MCP servers,
/// claude.ai connectors), the auto-updater off, tool calls given 15 minutes (watching footage takes minutes), a tool's
/// answer of up to 40 pictures (it cuts off all after the 16th by itself, #235; mcp/mod.rs `fitted`), and a compaction
/// near 180k tokens unless a caller sets its own window.
pub fn base(binary: &Path, cwd: &Path) -> Options {
    Options {
        binary: binary.to_path_buf(),
        cwd: cwd.to_path_buf(),
        persist_session: true,
        env: vec![
            ("ENABLE_CLAUDEAI_MCP_SERVERS".into(), "false".into()),
            ("CLAUDE_CODE_AUTO_CONNECT_IDE".into(), "0".into()),
            ("CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL".into(), "1".into()),
            (
                "CLAUDE_AGENT_SDK_CLIENT_APP".into(),
                format!("edit/{}", crate::config::current_build()),
            ),
            ("MCP_TOOL_TIMEOUT".into(), "900000".into()),
            ("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT".into(), "900000".into()),
            (
                "MAX_MCP_OUTPUT_TOKENS".into(),
                crate::mcp::ANSWER_TOKENS.to_string(),
            ),
            ("CLAUDE_CODE_AUTO_COMPACT_WINDOW".into(), "180000".into()),
        ],
        ..Options::default()
    }
}

impl Options {
    /// Sets (or replaces) one environment variable.
    pub fn set_env(&mut self, key: &str, value: impl Into<String>) {
        self.env.retain(|(name, _)| name != key);
        self.env.push((key.to_owned(), value.into()));
    }

    /// A script's evidence can exceed the OS argument limit before Claude even starts.
    /// Let the CLI load large prompts itself, without giving the model file access.
    fn argv(&self) -> std::io::Result<(Vec<String>, Vec<tempfile::TempPath>)> {
        let mut files = Vec::new();
        let mut out: Vec<String> = [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let mut flag = |name: &str, value: String| {
            out.push(name.to_owned());
            out.push(value);
        };
        if let Some(prompt) = &self.system_prompt {
            if prompt.len() >= 64 * 1024 || prompt.contains('\0') {
                let mut file = tempfile::NamedTempFile::new()?;
                std::io::Write::write_all(&mut file, prompt.as_bytes())?;
                flag("--system-prompt-file", file.path().display().to_string());
                files.push(file.into_temp_path());
            } else {
                flag("--system-prompt", prompt.clone());
            }
        }
        if let Some(turns) = self.max_turns {
            flag("--max-turns", turns.to_string());
        }
        if let Some(budget) = self.max_budget_usd {
            flag("--max-budget-usd", number_text(budget));
        }
        if let Some(model) = &self.model {
            flag("--model", model.clone());
        }
        if let Some(effort) = &self.effort {
            flag("--effort", effort.clone());
        }
        if let Some(thread) = &self.resume {
            flag("--resume", thread.clone());
        }
        if let Some(tools) = &self.tools {
            flag("--tools", tools.join(","));
        }
        if !self.allowed_tools.is_empty() {
            flag("--allowedTools", self.allowed_tools.join(","));
        }
        if !self.disallowed_tools.is_empty() {
            flag("--disallowedTools", self.disallowed_tools.join(","));
        }
        if let Some(agents) = &self.agents {
            let agents = agents.to_string();
            // Linux takes 128 KiB in one argument.
            if agents.len() >= 120 * 1024 {
                let mut file = tempfile::Builder::new().suffix(".json").tempfile()?;
                std::io::Write::write_all(&mut file, agents.as_bytes())?;
                flag("--agents", file.path().display().to_string());
                files.push(file.into_temp_path());
            } else {
                flag("--agents", agents);
            }
        }
        flag(
            "--mcp-config",
            json!({ "mcpServers": Value::Object(self.mcp_servers.clone()) }).to_string(),
        );
        out.push("--strict-mcp-config".to_owned());
        out.push("--setting-sources".to_owned());
        out.push(String::new());
        out.push("--settings".to_owned());
        out.push(json!({ "disableAllHooks": true }).to_string());
        if let Some(mode) = &self.permission_mode {
            out.push("--permission-mode".to_owned());
            out.push(mode.clone());
        }
        if self.include_partial_messages {
            out.push("--include-partial-messages".to_owned());
        }
        if !self.persist_session {
            out.push("--no-session-persistence".to_owned());
        }
        if let Some(schema) = &self.json_schema {
            out.push("--json-schema".to_owned());
            out.push(schema.to_string());
        }
        Ok((out, files))
    }
}

/// A number as JavaScript writes it (`12`, `12.5`).
pub fn number_text(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{value:.0}")
    } else {
        value.to_string()
    }
}

/// One user message: the pictures (base64, their type), then the words.
pub fn user_message(text: &str, pictures: &[(String, String)]) -> Value {
    let content = if pictures.is_empty() {
        json!(text)
    } else {
        let mut blocks: Vec<Value> = pictures
            .iter()
            .map(|(data, mime)| {
                json!({ "type": "image", "source": { "type": "base64", "media_type": mime, "data": data } })
            })
            .collect();
        blocks.push(json!({ "type": "text", "text": text }));
        Value::Array(blocks)
    };
    json!({
        "type": "user",
        "parent_tool_use_id": null,
        "session_id": "",
        "message": { "role": "user", "content": content },
    })
}

// ------------------------------------------------------------------------------------------------------ a session

/// Requests waiting for their control response, by id.
type Waiting = Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>>;

/// One running Claude Code process: messages in on its stdin, out on its stdout.
pub struct Session {
    // Keep the private files until the child has finished reading them, including on slow starts.
    _files: Vec<tempfile::TempPath>,
    stdin: Arc<tokio::sync::Mutex<Option<ChildStdin>>>,
    messages: tokio::sync::Mutex<mpsc::UnboundedReceiver<Value>>,
    waiting: Waiting,
    child: Mutex<Option<Child>>,
    pid: Option<u32>,
    stderr: Arc<Mutex<String>>,
    next: AtomicU64,
    closed: AtomicBool,
}

impl Session {
    /// Starts Claude Code with `options`: it waits for its first message on stdin.
    pub fn start(options: &Options) -> std::io::Result<Arc<Self>> {
        let _ = std::fs::create_dir_all(&options.cwd);
        let mut command = tokio::process::Command::new(&options.binary);
        let (argv, files) = options.argv()?;
        command
            .args(argv)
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
        for (key, value) in &options.env {
            command.env(key, value);
        }
        let mut child = command.spawn()?;
        let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take()));
        let stdout = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let (sender, receiver) = mpsc::unbounded_channel();
        let waiting: Waiting = Arc::default();
        let stderr = Arc::new(Mutex::new(String::new()));
        let pid = child.id();
        if let Some(stdout) = stdout {
            tokio::spawn(read_messages(
                stdout,
                sender,
                Arc::clone(&waiting),
                Arc::clone(&stdin),
            ));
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
            _files: files,
            stdin,
            messages: tokio::sync::Mutex::new(receiver),
            waiting,
            child: Mutex::new(Some(child)),
            pid,
            stderr,
            next: AtomicU64::new(1),
            closed: AtomicBool::new(false),
        }))
    }

    /// Writes one JSON line to its stdin.
    pub async fn write(&self, message: &Value) -> Result<(), String> {
        let mut line = message.to_string();
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        let pipe = stdin
            .as_mut()
            .ok_or_else(|| "Claude Code's input is closed".to_owned())?;
        pipe.write_all(line.as_bytes())
            .await
            .map_err(|error| format!("writing to Claude Code: {error}"))?;
        pipe.flush()
            .await
            .map_err(|error| format!("writing to Claude Code: {error}"))
    }

    /// Sends a user message.
    pub async fn send(&self, message: &Value) -> Result<(), String> {
        self.write(message).await
    }

    /// A control request (`initialize`, `interrupt`): its response, or why there's none within `time`.
    pub async fn control(&self, request: Value, time: Duration) -> Result<Value, String> {
        let id = format!(
            "req_{}_{}",
            self.next.fetch_add(1, Ordering::Relaxed),
            crate::files::now_ms()
        );
        let (answer, answered) = oneshot::channel();
        self.waiting.lock().insert(id.clone(), answer);
        let deadline = tokio::time::Instant::now() + time;
        let sent = tokio::time::timeout_at(
            deadline,
            self.write(&json!({ "type": "control_request", "request_id": id, "request": request })),
        )
        .await
        .unwrap_or_else(|_| {
            // A partial JSON line makes a continuing session unsafe.
            self.close();
            Err(format!("Claude Code didn't answer in {} s", time.as_secs()))
        });
        if let Err(error) = sent {
            self.waiting.lock().remove(&id);
            return Err(error);
        }
        let response = match tokio::time::timeout_at(deadline, answered).await {
            Ok(Ok(response)) => response,
            Ok(Err(_)) => return Err("Claude Code ended before it answered".to_owned()),
            Err(_) => {
                self.waiting.lock().remove(&id);
                return Err(format!("Claude Code didn't answer in {} s", time.as_secs()));
            }
        };
        if response.get("subtype").and_then(Value::as_str) == Some("error") {
            return Err(response
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Claude Code refused the request")
                .to_owned());
        }
        Ok(response.get("response").cloned().unwrap_or(Value::Null))
    }

    /// Asks it to stop the turn under way (it ends with a result).
    pub async fn interrupt(&self, time: Duration) -> Result<(), String> {
        self.control(json!({ "subtype": "interrupt" }), time)
            .await
            .map(|_| ())
    }

    /// The next message it says, or `None` once its output has ended.
    pub async fn next(&self) -> Option<Value> {
        self.messages.lock().await.recv().await
    }

    /// No more messages from Edit: its stdin closed, so it ends once it's done.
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

    /// Its input closed and its own exit waited for (a few seconds), then ended.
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
        // Whatever it started and left behind goes with it.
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

    /// The last of what it wrote to stderr, without its note that a model is newer than it is (it runs it all the same),
    /// which would otherwise stand in for the real reason a run ended.
    pub fn stderr(&self) -> String {
        self.stderr
            .lock()
            .lines()
            .filter(|line| !line.starts_with("[claude-code:unrecognized_model]"))
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.closed.load(Ordering::Acquire) {
            self.kill_group();
        }
    }
}

/// Reads its stdout: control responses to their waiters, its own control requests refused (Edit grants nothing on
/// the fly: every permission is in the flags), everything else to `sender`.
async fn read_messages(
    stdout: tokio::process::ChildStdout,
    sender: mpsc::UnboundedSender<Value>,
    waiting: Waiting,
    stdin: Arc<tokio::sync::Mutex<Option<ChildStdin>>>,
) {
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let Ok(message) = serde_json::from_slice::<Value>(&line) else {
            // Not a message (a warning printed to stdout).
            continue;
        };
        match message.get("type").and_then(Value::as_str) {
            Some("control_response") => {
                let response = message.get("response").cloned().unwrap_or(Value::Null);
                let id = response
                    .get("request_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if let Some(answer) = waiting.lock().remove(&id) {
                    let _ = answer.send(response);
                }
            }
            Some("control_request") => {
                let id = message.get("request_id").cloned().unwrap_or(Value::Null);
                let refusal = json!({
                    "type": "control_response",
                    "response": { "subtype": "error", "request_id": id, "error": "Edit grants nothing during a turn" },
                });
                let mut text = refusal.to_string();
                text.push('\n');
                if let Some(pipe) = stdin.lock().await.as_mut() {
                    let _ = pipe.write_all(text.as_bytes()).await;
                    let _ = pipe.flush().await;
                }
            }
            Some("keep_alive") => {}
            _ => {
                if sender.send(message).is_err() {
                    break;
                }
            }
        }
    }
    // Every request still waiting hears that it won't be answered.
    waiting.lock().clear();
}

// -------------------------------------------------------------------------------------------- what callers run

/// Claude Code's models, without starting a conversation: it's started, asked to initialize, and ended.
pub async fn list_models(
    binary: &Path,
    workspace: &Path,
    time: Duration,
) -> Result<Vec<Value>, String> {
    let mut options = base(binary, workspace);
    options.persist_session = false;
    options.tools = Some(Vec::new());
    let session =
        Session::start(&options).map_err(|error| format!("starting Claude Code: {error}"))?;
    let answer = session
        .control(json!({ "subtype": "initialize", "hooks": null }), time)
        .await
        .map_err(|error| {
            if error.contains("didn't answer") {
                "Claude Code didn't list its models in time".to_owned()
            } else {
                error
            }
        });
    session.close();
    let answer = answer?;
    Ok(answer
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

/// What a run ended with.
#[derive(Clone, Debug, Default)]
pub struct Ran {
    /// Its `result` message, when it got that far.
    pub result: Option<Value>,
    /// Why it failed (`result_error`, or how the process ended), `None` when it succeeded.
    pub error: Option<String>,
    /// The session it ran in (its `system`/`init`).
    pub session: Option<String>,
}

/// One whole run (S7's script mode and S8's Ideas and Thumbnails drive Claude Code with their own scoped MCP servers
/// through this): started with `options`, `message` sent, every message given to `on_message` as it comes, until
/// its result; ended after `time` at most.
pub async fn run_turn(
    options: &Options,
    message: &Value,
    time: Duration,
    mut on_message: impl FnMut(&Value) + Send,
) -> Ran {
    let session = match Session::start(options) {
        Ok(session) => session,
        Err(error) => {
            return Ran {
                error: Some(format!("starting Claude Code: {error}")),
                ..Ran::default()
            }
        }
    };
    // A wedged CLI may never consume even the first message. Count
    // waiting for pipe capacity against the same budget as the response.
    let deadline = tokio::time::Instant::now() + time;
    let sent = tokio::time::timeout_at(deadline, session.send(message))
        .await
        .unwrap_or_else(|_| Err(format!("Claude Code didn't finish in {} s", time.as_secs())));
    if let Err(error) = sent {
        session.close();
        return Ran {
            error: Some(error),
            ..Ran::default()
        };
    }
    let mut ran = Ran::default();
    loop {
        let next = tokio::time::timeout_at(deadline, session.next()).await;
        let Ok(next) = next else {
            session.close();
            ran.error = Some(format!("Claude Code didn't finish in {} s", time.as_secs()));
            return ran;
        };
        let Some(message) = next else { break };
        if message.get("type").and_then(Value::as_str) == Some("system")
            && message.get("subtype").and_then(Value::as_str) == Some("init")
        {
            ran.session = message
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        on_message(&message);
        if message.get("type").and_then(Value::as_str) == Some("result") {
            ran.error = result_error(&message);
            ran.result = Some(message);
            break;
        }
    }
    if ran.result.is_none() {
        let said = session.stderr();
        ran.error = Some(if said.is_empty() {
            "Claude Code ended without an answer".to_owned()
        } else {
            format!(
                "Claude Code ended without an answer: {}",
                diag::gist(&said, 300)
            )
        });
    }
    session.finish().await;
    ran
}

/// A one-off question to a Claude model, outside any chat (claude.ts `ask`): no tools, no session kept,
/// `instructions` as the system prompt, the answer held to `schema` when given (its JSON text), pictures (base64,
/// type) before the words.
#[derive(Clone, Debug)]
pub struct Ask {
    pub model: String,
    pub effort: String,
    pub instructions: String,
    pub text: String,
    pub schema: Option<Value>,
    pub time: Duration,
    pub pictures: Vec<(String, String)>,
}

/// The answer to `ask` on `binary` in `workspace` (its cost is the caller's to count: `Ran::result`).
pub async fn ask(
    binary: &Path,
    workspace: &Path,
    ask: &Ask,
) -> (Result<String, String>, Option<Value>) {
    let mut options = base(binary, workspace);
    options.model = Some(ask.model.clone());
    options.system_prompt = Some(ask.instructions.clone());
    options.persist_session = false;
    options.tools = Some(Vec::new());
    if EFFORTS.contains(&ask.effort.as_str()) {
        options.effort = Some(ask.effort.clone());
    }
    options.json_schema.clone_from(&ask.schema);
    let ran = run_turn(
        &options,
        &user_message(&ask.text, &ask.pictures),
        ask.time,
        |_| {},
    )
    .await;
    let answer = match (&ran.error, &ran.result) {
        (Some(error), _) if error.starts_with("Claude Code didn't finish") => {
            Err(format!("{} didn't answer in time", ask.model))
        }
        (Some(error), _) => Err(if sign_in_problem(error) {
            SIGN_IN_AGAIN.to_owned()
        } else {
            error.clone()
        }),
        (None, Some(result)) => Ok(match result.get("structured_output") {
            Some(shaped) if !shaped.is_null() => shaped.to_string(),
            _ => result
                .get("result")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
        }),
        (None, None) => Err("Claude Code ended without an answer".to_owned()),
    };
    (answer, ran.result)
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stalled_cli_cannot_block_the_first_request_forever() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("stalled-provider");
        std::fs::write(&bin, "#!/bin/sh\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let options = super::base(&bin, dir.path());
        let message = serde_json::json!({"text":"x".repeat(2*1024*1024)});
        let time = std::time::Duration::from_millis(200);
        let turn = super::run_turn(&options, &message, time, |_| {});
        let ran = tokio::time::timeout(std::time::Duration::from_secs(5), turn)
            .await
            .unwrap();
        assert!(ran.error.unwrap().contains("didn't finish"));
    }
    use super::*;

    #[test]
    fn plans_are_named_as_people_say_them() {
        assert_eq!(plan_name("max"), "Claude Max");
        assert_eq!(plan_name("claude pro subscription"), "Claude Pro");
        assert_eq!(plan_name("Claude Team"), "Claude Team");
    }

    #[test]
    fn a_result_says_its_error() {
        assert_eq!(result_error(&json!({ "subtype": "success" })), None);
        assert_eq!(
            result_error(&json!({ "subtype": "error_during_execution", "errors": ["a", "b"] }))
                .as_deref(),
            Some("a; b")
        );
        assert_eq!(
            result_error(
                &json!({ "subtype": "success", "is_error": true, "result": "API Error: 529" })
            )
            .as_deref(),
            Some("API Error: 529")
        );
        assert_eq!(
            result_error(&json!({ "subtype": "error_max_turns" })).as_deref(),
            Some("Claude Code stopped: it reached its limit of turns.")
        );
        assert_eq!(
            result_error(&json!({})).as_deref(),
            Some("Claude Code stopped: an error")
        );
    }

    #[test]
    fn sign_in_and_busy_are_told_apart() {
        assert!(sign_in_problem("Failed to authenticate. API Error: 401"));
        assert!(sign_in_problem("OAuth access token is invalid"));
        assert!(!sign_in_problem("Overloaded"));
        assert!(busy_model("API Error: 529 overloaded"));
        assert!(busy_model("Request timed out"));
        assert!(!busy_model("prompt is too long"));
    }

    #[test]
    fn tools_and_results_read_as_the_chat_shows_them() {
        assert_eq!(tool_name("mcp__edit__get_edit_context"), "get_edit_context");
        assert_eq!(tool_name("Read"), "Read");
        assert_eq!(
            result_text(
                &json!([{ "type": "text", "text": "a" }, { "type": "image" }, { "type": "text", "text": "b" }])
            ),
            "a\nb"
        );
        assert_eq!(result_text(&json!("plain")), "plain");
    }

    #[test]
    fn long_script_reaches_the_child_intact() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut options = base(Path::new("/bin/sh"), dir.path());
        let evidence = "w1234: transcript – ".repeat(30_000);
        options.system_prompt = Some(evidence.clone());
        // The section agents' instructions go the same way when they're long, never past what one argument takes.
        options.agents = Some(json!({ "section": { "prompt": evidence.clone() } }));
        let (argv, files) = options.argv()?;
        assert!(argv.iter().all(|one| one.len() < 128 * 1024));
        let output = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                r#"while [ "$#" -gt 0 ]; do
                if [ "$1" = --system-prompt-file ]; then exec cat "$2"; fi
                shift
            done
            exit 1"#,
                "claude",
            ])
            .args(argv)
            .output()?;
        assert!(output.status.success());
        assert_eq!(output.stdout.len(), evidence.len());
        assert!(output.stdout == evidence.as_bytes());
        let paths: Vec<PathBuf> = files.iter().map(|file| file.to_path_buf()).collect();
        assert_eq!(paths.len(), 2);
        drop(files);
        assert!(paths.iter().all(|path| !path.exists()));
        Ok(())
    }

    #[test]
    fn flags_say_every_option() -> std::io::Result<()> {
        let mut options = base(Path::new("/bin/claude"), Path::new("/tmp"));
        options.model = Some("opus".into());
        options.resume = Some("abc".into());
        options.max_budget_usd = Some(12.0);
        options.tools = Some(vec!["Read".into(), "ToolSearch".into()]);
        options.allowed_tools = vec!["mcp__edit".into(), "ToolSearch".into()];
        options.permission_mode = Some("dontAsk".into());
        options.include_partial_messages = true;
        options.system_prompt = Some("short".into());
        options.agents = Some(json!({ "section": {} }));
        let (argv, files) = options.argv()?;
        assert!(files.is_empty());
        let after = |flag: &str| {
            argv.iter()
                .position(|one| one == flag)
                .and_then(|at| argv.get(at + 1))
                .cloned()
        };
        assert_eq!(argv.first().map(String::as_str), Some("-p"));
        assert_eq!(after("--system-prompt").as_deref(), Some("short"));
        assert_eq!(after("--agents").as_deref(), Some(r#"{"section":{}}"#));
        assert_eq!(after("--input-format").as_deref(), Some("stream-json"));
        assert_eq!(after("--output-format").as_deref(), Some("stream-json"));
        assert!(argv.contains(&"--verbose".to_owned()));
        assert_eq!(after("--resume").as_deref(), Some("abc"));
        assert_eq!(after("--max-budget-usd").as_deref(), Some("12"));
        assert_eq!(after("--tools").as_deref(), Some("Read,ToolSearch"));
        assert_eq!(
            after("--allowedTools").as_deref(),
            Some("mcp__edit,ToolSearch")
        );
        assert_eq!(after("--permission-mode").as_deref(), Some("dontAsk"));
        assert_eq!(after("--setting-sources").as_deref(), Some(""));
        assert!(argv.contains(&"--strict-mcp-config".to_owned()));
        assert!(argv.contains(&"--include-partial-messages".to_owned()));
        assert!(!argv.contains(&"--no-session-persistence".to_owned()));
        Ok(())
    }

    #[test]
    fn the_catalog_leaves_the_default_row_out() {
        let rows = catalog(&[
            json!({ "value": "default", "displayName": "Default" }),
            json!({ "value": "opus", "displayName": "Opus", "supportsEffort": true, "supportedEffortLevels": ["low", "medium", "high"] }),
            json!({ "value": "haiku", "description": "fast" }),
        ]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["is_default"], true);
        assert_eq!(rows[0]["default_effort"], "medium");
        assert_eq!(rows[1]["name"], "haiku");
        assert_eq!(rows[1]["efforts"], json!([]));
    }
}
