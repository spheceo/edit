//! Getting the person's Claude Code ready (claude_support.ts), kept in `<home>/agent/claude-support.json`: Diagnose
//! (it starts, its sign-in, a real one-line request), Repair (installed or updated first) and Sign in (`claude auth
//! login`, its sign-in page's address shown as soon as it prints one), each a phase the panel shows: idle, updating,
//! checking, signing_in, ready, needs_login or error. A turn waits while one runs; once it ends ready, the messages
//! waiting for a sign-in go (`agent::resume_after_login`).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
use tokio::sync::watch;

use crate::claude;
use crate::{diag, App};

// Dec 18: The Rust port stopped repairing Claude Code after a nightly and always used its native updater.
fn updater(binary: &Path, resolved: &Path) -> Vec<String> {
    let path = resolved.to_string_lossy();
    if let Some((_, rest)) = path.split_once("/Caskroom/") {
        if let Some((cask @ ("claude-code" | "claude-code@latest"), _)) = rest.split_once('/') {
            return ["brew", "upgrade", "--cask", cask]
                .map(str::to_owned)
                .to_vec();
        }
    }
    if path.contains("/node_modules/@anthropic-ai/claude-code/") {
        return ["npm", "install", "-g", "@anthropic-ai/claude-code@latest"]
            .map(str::to_owned)
            .to_vec();
    }
    vec![binary.to_string_lossy().into_owned(), "update".into()]
}

const PHASES: [&str; 7] = [
    "idle",
    "updating",
    "checking",
    "signing_in",
    "ready",
    "needs_login",
    "error",
];

#[derive(Clone, Debug, Serialize)]
struct Check {
    name: String,
    ok: bool,
    detail: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    phase: String,
    message: String,
    error: Option<String>,
    url: Option<String>,
    path: Option<String>,
    version: Option<String>,
    checked_at: Option<u64>,
    checks: Vec<Check>,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            phase: "idle".to_owned(),
            message: String::new(),
            error: None,
            url: None,
            path: None,
            version: None,
            checked_at: None,
            checks: Vec::new(),
        }
    }
}

#[derive(Default)]
struct Inner {
    status: Status,
    build: Option<String>,
    stored: bool,
    unverified: bool,
    recheck_on_launch: bool,
    recheck: Option<Arc<AtomicBool>>,
    /// The setup running now: `true` sent once it's over.
    job: Option<watch::Receiver<bool>>,
    cancel: Option<Arc<AtomicBool>>,
}

pub struct Support {
    file: PathBuf,
    workspace: PathBuf,
    inner: Mutex<Inner>,
}

/// Its output with escapes and anything like a key taken out, its last 6000 characters.
fn safe_detail(text: &str) -> String {
    static ESCAPES: std::sync::LazyLock<Option<regex::Regex>> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\x1b\[[0-9;]*[a-zA-Z]").ok());
    static KEYS: std::sync::LazyLock<Option<regex::Regex>> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\bsk-[a-zA-Z0-9_-]+").ok());
    static BEARER: std::sync::LazyLock<Option<regex::Regex>> =
        std::sync::LazyLock::new(|| regex::Regex::new(r#"(?i)(Bearer\s+)[^\s"']+"#).ok());
    let mut out = text.to_owned();
    if let Some(escapes) = ESCAPES.as_ref() {
        out = escapes.replace_all(&out, "").into_owned();
    }
    if let Some(keys) = KEYS.as_ref() {
        out = keys.replace_all(&out, "<redacted>").into_owned();
    }
    if let Some(bearer) = BEARER.as_ref() {
        out = bearer.replace_all(&out, "${1}<redacted>").into_owned();
    }
    let count = out.chars().count();
    if count > 6000 {
        out = out.chars().skip(count - 6000).collect();
    }
    out
}

/// Claude's sign-in page in what `claude auth login` printed.
pub fn login_url(text: &str) -> Option<String> {
    static URL: std::sync::LazyLock<Option<regex::Regex>> =
        std::sync::LazyLock::new(|| regex::Regex::new(r#"https://[^\s<>"'\x1b]+"#).ok());
    URL.as_ref()?
        .find_iter(text)
        .map(|one| one.as_str())
        .find_map(|url| {
            let rest = url.strip_prefix("https://")?;
            let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
            let known =
                ["claude.ai", "platform.claude.com", "console.anthropic.com"].contains(&host);
            let lower = path.to_lowercase();
            (known && (lower.contains("oauth") || lower.contains("authorize")))
                .then(|| url.to_owned())
        })
}

impl Support {
    pub fn open(home: &Path) -> Self {
        let file = home.join("agent").join("claude-support.json");
        let mut inner = Inner::default();
        if let Some(saved) = std::fs::read_to_string(&file)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        {
            inner.build = saved
                .get("build")
                .and_then(Value::as_str)
                .map(str::to_owned);
            inner.stored = saved.get("stored").and_then(Value::as_bool) == Some(true);
            inner.unverified = saved.get("unverified").and_then(Value::as_bool) == Some(true);
            if let Some(state) = saved.get("state") {
                let phase = state.get("phase").and_then(Value::as_str).unwrap_or("idle");
                if PHASES.contains(&phase) {
                    let text =
                        |key: &str| state.get(key).and_then(Value::as_str).map(str::to_owned);
                    inner.status = Status {
                        phase: phase.to_owned(),
                        message: text("message").unwrap_or_default(),
                        error: text("error"),
                        url: None,
                        path: text("path"),
                        version: text("version"),
                        checked_at: state.get("checkedAt").and_then(Value::as_u64),
                        checks: Vec::new(),
                    };
                }
                // One cut short by a quit isn't under way any more.
                if ["updating", "checking", "signing_in", "error"]
                    .contains(&inner.status.phase.as_str())
                {
                    inner.recheck_on_launch = true;
                    inner.status.phase = "idle".to_owned();
                    inner.status.message.clear();
                    inner.status.error = None;
                }
            }
        }
        claude::use_stored_login(inner.stored);
        Self {
            file,
            workspace: home.join("agent").join("workspace"),
            inner: Mutex::new(inner),
        }
    }

    /// Its status as the panel reads it (keys sorted).
    pub fn status(&self) -> Value {
        serde_json::to_value(&self.inner.lock().status).unwrap_or(Value::Null)
    }

    pub fn phase(&self) -> String {
        self.inner.lock().status.phase.clone()
    }

    /// Whether a setup is running now.
    pub fn busy(&self) -> bool {
        self.inner.lock().job.is_some()
    }

    /// Once the setup running now is over.
    pub async fn settled(&self) {
        let job = self.inner.lock().job.clone();
        if let Some(mut job) = job {
            let _ = job.wait_for(|done| *done).await;
        }
    }

    pub fn attach(&self, app: &Arc<App>) {
        let build = crate::config::current_build();
        if std::env::var("EDIT_CLAUDE_MAINTENANCE").as_deref() == Ok("0") {
            return;
        }
        if crate::update::release_build()
            && build
                .strip_prefix("nightly-")
                .is_some_and(|n| n.parse::<u64>().is_ok())
            && std::env::var_os("CI").is_none()
            && self.mark_build(build)
        {
            self.start(app, "repair");
        } else {
            let inner = self.inner.lock();
            let recheck = inner.recheck_on_launch || inner.unverified;
            drop(inner);
            if recheck {
                self.recheck_in(app, Duration::from_secs(5));
            }
        }
    }

    fn mark_build(&self, build: &str) -> bool {
        let mut inner = self.inner.lock();
        if inner.build.as_deref() == Some(build) {
            return false;
        }
        inner.build = Some(build.to_owned());
        self.persist(&inner);
        true
    }

    fn persist(&self, inner: &Inner) {
        let mut state = serde_json::to_value(&inner.status).unwrap_or(Value::Null);
        if let Some(fields) = state.as_object_mut() {
            fields.insert("url".into(), Value::Null);
        }
        let mut saved = json!({ "build": inner.build, "stored": inner.stored, "state": state });
        if inner.unverified {
            if let Some(fields) = saved.as_object_mut() {
                fields.insert("unverified".into(), json!(true));
            }
        }
        if let Some(parent) = self.file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(error) = crate::files::write_atomic(&self.file, saved.to_string().as_bytes()) {
            diag::warn("claude", &format!("saving the diagnosis: {error}"));
        }
    }

    fn set(&self, app: &Arc<App>, phase: &str, message: &str, error: Option<String>) {
        {
            let mut inner = self.inner.lock();
            inner.status.phase = phase.to_owned();
            inner.status.message = message.to_owned();
            inner.status.error = error;
            if phase != "signing_in" {
                inner.status.url = None;
            }
            self.persist(&inner);
        }
        changed(app);
    }

    fn check(&self, name: &str, ok: bool, detail: &str) {
        let detail = safe_detail(detail);
        diag::info(
            "claude",
            &format!(
                "{name}: {} {}",
                if ok { "ok" } else { "failed" },
                diag::gist(&detail, 600)
            ),
        );
        let mut inner = self.inner.lock();
        inner.status.checks.push(Check {
            name: name.to_owned(),
            ok,
            detail,
        });
        self.persist(&inner);
    }

    /// Starts `action` (diagnose, repair, login); its status now.
    pub fn start(&self, app: &Arc<App>, action: &str) -> Value {
        let (done, cancel) = {
            let mut inner = self.inner.lock();
            if inner.job.is_some() {
                return serde_json::to_value(&inner.status).unwrap_or(Value::Null);
            }
            Self::stop_recheck(&mut inner);
            let (done, job) = watch::channel(false);
            let cancel = Arc::new(AtomicBool::new(false));
            inner.job = Some(job);
            inner.cancel = Some(Arc::clone(&cancel));
            inner.status.checks.clear();
            (done, cancel)
        };
        if action == "repair" {
            self.set(app, "updating", "Updating Claude Code…", None);
        } else {
            self.set(app, "checking", "Checking Claude Code…", None);
        }
        let (app2, action) = (Arc::clone(app), action.to_owned());
        tokio::spawn(async move {
            let support = &app2.agent.support;
            let worked = support.work(&app2, &action, &cancel).await;
            if let Err(error) = worked {
                if !cancel.load(Ordering::Acquire) {
                    support.set(
                        &app2,
                        "error",
                        "Claude Code needs attention.",
                        Some(safe_detail(&error)),
                    );
                }
            }
            {
                let mut inner = support.inner.lock();
                inner.job = None;
                inner.cancel = None;
            }
            let _ = done.send(true);
            if !cancel.load(Ordering::Acquire) && support.phase() == "ready" {
                super::resume_after_login(&app2).await;
            }
        });
        self.status()
    }

    /// The setup under way stopped.
    pub fn cancel(&self, app: &Arc<App>) -> Value {
        self.close();
        self.set(app, "idle", "Claude setup cancelled.", None);
        self.status()
    }

    pub fn close(&self) {
        let mut inner = self.inner.lock();
        Self::stop_recheck(&mut inner);
        if let Some(cancel) = &inner.cancel {
            cancel.store(true, Ordering::Release);
        }
    }

    /// Claude answered a turn: whatever the last check said, it works.
    pub fn turn_worked(&self, app: &Arc<App>) {
        let fix = {
            let inner = self.inner.lock();
            inner.job.is_none() && (inner.status.phase == "error" || inner.unverified)
        };
        if fix {
            self.success(app);
        }
    }

    /// Claude refused its sign-in.
    pub fn authentication_failed(&self, app: &Arc<App>) {
        if self.busy() {
            return;
        }
        self.set(
            app,
            "needs_login",
            "Claude rejected its sign-in. Your message is saved.",
            None,
        );
    }

    fn success(&self, app: &Arc<App>) {
        {
            let mut inner = self.inner.lock();
            Self::stop_recheck(&mut inner);
            inner.unverified = false;
            inner.status.checked_at = Some(crate::files::now_ms());
        }
        self.set(app, "ready", "Claude is ready.", None);
    }

    // Dec 18: Busy, offline and plan-limit responses left setup in error and held messages waiting.
    async fn passed(&self, app: &Arc<App>, error: Option<&str>, cancel: &AtomicBool) -> bool {
        let said = error.unwrap_or_default();
        let plan = super::plan::is_limit(said);
        if !plan && !claude::busy_model(said) && !offline(said) {
            return false;
        }
        let offset = if plan {
            super::plan::offset_for(said).await
        } else {
            0
        };
        if cancel.load(Ordering::Acquire) {
            return false;
        }
        let now = crate::files::now_ms();
        let until = if plan {
            app.agent.limit.note(said, now, offset);
            app.agent.limit.until(now)
        } else {
            None
        };
        {
            let mut inner = self.inner.lock();
            inner.unverified = true;
            inner.status.checked_at = Some(now);
        }
        let message = until.map_or_else(
            || "Claude is ready.".to_owned(),
            |at| {
                format!(
                    "Claude is ready. Your Claude plan is used up until {}.",
                    super::plan::when(at, now)
                )
            },
        );
        self.set(app, "ready", &message, None);
        self.recheck_in(app, retry_delay(now, until));
        true
    }

    fn stop_recheck(inner: &mut Inner) {
        if let Some(cancel) = inner.recheck.take() {
            cancel.store(true, Ordering::Release);
        }
    }

    fn recheck_in(&self, app: &Arc<App>, delay: Duration) {
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut inner = self.inner.lock();
            Self::stop_recheck(&mut inner);
            inner.recheck = Some(Arc::clone(&cancel));
        }
        let app = Arc::downgrade(app);
        tokio::spawn(async move {
            // The delay ends at the launch retry, five minutes, or the plan reset.
            tokio::time::sleep(delay).await;
            if let Some(app) = app.upgrade() {
                app.agent.support.recheck(&app, &cancel).await;
            }
        });
    }

    async fn recheck(&self, app: &Arc<App>, cancel: &AtomicBool) {
        if cancel.load(Ordering::Acquire) || self.busy() {
            return;
        }
        let binary = super::binary(app).await;
        if cancel.load(Ordering::Acquire) {
            return;
        }
        let Some(binary) = binary else {
            self.set(
                app,
                "error",
                "Claude Code is not installed. Choose Set up Claude to install it.",
                None,
            );
            return;
        };
        {
            let mut inner = self.inner.lock();
            inner.status.path = Some(binary.to_string_lossy().into_owned());
            inner.status.checks.clear();
        }
        let (ok, auth_failed, error) = self.probe(&binary, cancel, claude::environment()).await;
        if cancel.load(Ordering::Acquire) {
            return;
        }
        if ok {
            self.success(app);
            super::resume_after_login(app).await;
        } else if auth_failed {
            self.set(
                app,
                "needs_login",
                "Sign in to Claude to continue. Your message is saved.",
                error,
            );
        } else if !self.passed(app, error.as_deref(), cancel).await {
            if !cancel.load(Ordering::Acquire) {
                self.set(app, "error", "Claude's test request failed.", error);
            }
        } else {
            super::resume_after_login(app).await;
        }
    }

    /// A command, its output (stdout and stderr) as it comes to `output`, stopped by `cancel` or after `time`.
    async fn run(
        &self,
        argv: &[String],
        cancel: &AtomicBool,
        time: Duration,
        output: impl FnMut(&str),
    ) -> Result<(Option<i32>, String), String> {
        self.run_with_env(argv, cancel, time, output, claude::environment())
            .await
    }

    async fn run_with_env(
        &self,
        argv: &[String],
        cancel: &AtomicBool,
        time: Duration,
        mut output: impl FnMut(&str),
        env: Vec<(String, Option<String>)>,
    ) -> Result<(Option<i32>, String), String> {
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| "nothing to run".to_owned())?;
        let mut command = tokio::process::Command::new(program);
        command
            .args(args)
            .current_dir(&self.workspace)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (key, value) in env {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
        let _ = std::fs::create_dir_all(&self.workspace);
        let mut child = command
            .spawn()
            .map_err(|error| format!("{program}: {error}"))?;
        let mut stdout = child.stdout.take();
        let mut stderr = child.stderr.take();
        let mut text = String::new();
        let deadline = tokio::time::Instant::now() + time;
        let mut out_buffer = [0_u8; 4096];
        let mut err_buffer = [0_u8; 4096];
        loop {
            if cancel.load(Ordering::Acquire) {
                let _ = child.kill().await;
                return Err("cancelled".to_owned());
            }
            if stdout.is_none() && stderr.is_none() {
                break;
            }
            tokio::select! {
                read = async { match stdout.as_mut() { Some(pipe) => pipe.read(&mut out_buffer).await, None => std::future::pending().await } } => {
                    match read {
                        Ok(0) | Err(_) => stdout = None,
                        Ok(count) => {
                            text.push_str(&String::from_utf8_lossy(out_buffer.get(..count).unwrap_or(&[])));
                            output(&text);
                        }
                    }
                }
                read = async { match stderr.as_mut() { Some(pipe) => pipe.read(&mut err_buffer).await, None => std::future::pending().await } } => {
                    match read {
                        Ok(0) | Err(_) => stderr = None,
                        Ok(count) => {
                            text.push_str(&String::from_utf8_lossy(err_buffer.get(..count).unwrap_or(&[])));
                            output(&text);
                        }
                    }
                }
                () = tokio::time::sleep_until(deadline) => {
                    let _ = child.kill().await;
                    return Err(format!("{} did not finish in {} seconds", args.first().map_or("Claude Code", String::as_str), time.as_secs()));
                }
                () = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
        }
        let status = tokio::time::timeout_at(deadline, child.wait())
            .await
            .map_err(|_| "it didn't exit".to_owned())?
            .map_err(|error| error.to_string())?;
        Ok((status.code(), text))
    }

    /// A real one-line request: ok, or whether the sign-in is what failed.
    async fn probe(
        &self,
        binary: &Path,
        cancel: &AtomicBool,
        env: Vec<(String, Option<String>)>,
    ) -> (bool, bool, Option<String>) {
        let argv: Vec<String> = [
            binary.to_string_lossy().as_ref(),
            "-p",
            "Reply with exactly OK.",
            "--output-format",
            "json",
            "--model",
            claude::DEFAULT_MODEL,
            "--effort",
            "low",
            "--max-turns",
            "1",
            "--no-session-persistence",
            "--tools",
            "",
            "--permission-mode",
            "dontAsk",
            "--setting-sources",
            "",
            "--settings",
            r#"{"disableAllHooks":true}"#,
            "--strict-mcp-config",
            "--mcp-config",
            r#"{"mcpServers":{}}"#,
        ]
        .iter()
        .map(|one| (*one).to_owned())
        .collect();
        let (code, out) = self
            .run_with_env(&argv, cancel, Duration::from_secs(90), |_| {}, env)
            .await
            .unwrap_or_else(|error| (Some(1), error));
        let trimmed = out.trim();
        let result = std::iter::once(trimmed)
            .chain(trimmed.lines().rev())
            .find_map(|line| {
                serde_json::from_str::<Value>(line).ok().filter(|value| {
                    value.get("type").and_then(Value::as_str) == Some("result")
                        || value.get("subtype").is_some()
                })
            });
        let error = match &result {
            Some(result) => claude::result_error(result),
            None if code == Some(0) => None,
            None => Some(out.clone()),
        };
        let said = result
            .as_ref()
            .and_then(|result| result.get("result"))
            .and_then(Value::as_str)
            .map(|text| text.trim().trim_end_matches(['.', '!']).to_uppercase());
        let ok = code == Some(0) && error.is_none() && said.as_deref() == Some("OK");
        let detail = if ok {
            "A real request to Edit's Claude model succeeded.".to_owned()
        } else {
            safe_detail(&error.unwrap_or_else(|| {
                if out.is_empty() {
                    "Claude returned no answer.".to_owned()
                } else {
                    out
                }
            }))
        };
        self.check("Claude request", ok, &detail);
        (
            ok,
            !ok && claude::sign_in_problem(&detail),
            (!ok).then_some(detail),
        )
    }

    async fn work(&self, app: &Arc<App>, action: &str, cancel: &AtomicBool) -> Result<(), String> {
        let mut found = super::binary(app).await;
        if action == "repair" {
            let argv: Vec<String> = match &found {
                None => vec![
                    "/bin/bash".into(),
                    "-c".into(),
                    "set -o pipefail; curl -fsSL https://claude.ai/install.sh | bash".into(),
                ],
                Some(binary) => {
                    let resolved = tokio::fs::canonicalize(binary)
                        .await
                        .unwrap_or_else(|_| binary.clone());
                    updater(binary, &resolved)
                }
            };
            let name = if found.is_none() {
                "Installation"
            } else {
                "Update"
            };
            let mut env = claude::environment();
            if found.is_some() {
                env.push(("DISABLE_AUTOUPDATER".into(), None));
            }
            match self
                .run_with_env(&argv, cancel, Duration::from_secs(180), |_| {}, env)
                .await
            {
                Ok((code, out)) => self.check(name, code == Some(0), &out),
                Err(error) => self.check(name, false, &error),
            }
            *app.agent.found.lock() = None;
            found = super::binary(app).await;
        }
        let Some(binary) = found else {
            self.set(
                app,
                "error",
                "Claude Code is not installed. Choose Set up Claude to install it.",
                None,
            );
            return Ok(());
        };
        self.inner.lock().status.path = Some(binary.to_string_lossy().into_owned());
        self.set(
            app,
            "checking",
            &format!("Testing Claude Code on {}…", app.machine),
            None,
        );
        let path = binary.to_string_lossy().into_owned();
        let (code, version) = self
            .run(
                &[path.clone(), "--version".into()],
                cancel,
                Duration::from_secs(30),
                |_| {},
            )
            .await?;
        self.inner.lock().status.version = Some(safe_detail(version.trim()));
        self.check("Executable", code == Some(0), &format!("{path}: {version}"));
        if code != Some(0) {
            return Err("Claude Code could not start.".to_owned());
        }
        let (_, auth) = self
            .run(
                &[path.clone(), "auth".into(), "status".into()],
                cancel,
                Duration::from_secs(30),
                |_| {},
            )
            .await?;
        let status: Value = serde_json::from_str(auth.trim()).unwrap_or(Value::Null);
        self.check(
            "Saved sign-in",
            status.get("loggedIn").and_then(Value::as_bool) == Some(true),
            status
                .get("authMethod")
                .and_then(Value::as_str)
                .unwrap_or("unknown"),
        );
        let (ok, auth_failed, error) = self.probe(&binary, cancel, claude::environment()).await;
        if ok {
            self.success(app);
            return Ok(());
        }
        if cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        // Dec 18: An inherited token that Claude rejected sent users straight to browser login.
        if auth_failed && !claude::overrides().is_empty() {
            let (recovered, _, _) = self
                .probe(&binary, cancel, claude::environment_for(true))
                .await;
            if cancel.load(Ordering::Acquire) {
                return Ok(());
            }
            if recovered {
                self.inner.lock().stored = true;
                claude::use_stored_login(true);
                self.check(
                    "Credential recovery",
                    true,
                    "Edit now uses the working browser sign-in.",
                );
                self.success(app);
                return Ok(());
            }
        }
        if !auth_failed {
            if !self.passed(app, error.as_deref(), cancel).await && !cancel.load(Ordering::Acquire)
            {
                self.set(app, "error", "Claude's test request failed.", error);
            }
            return Ok(());
        }
        if action == "diagnose" {
            self.set(
                app,
                "needs_login",
                "Sign in to Claude to continue. Your message is saved.",
                error,
            );
            return Ok(());
        }
        self.set(
            app,
            "signing_in",
            "Finish signing in on Claude's website. Edit will continue when you're ready.",
            None,
        );
        let (code, out) = self
            .run_with_env(
                &[path, "auth".into(), "login".into()],
                cancel,
                Duration::from_secs(600),
                |output| {
                    if let Some(url) = login_url(output) {
                        let mut inner = self.inner.lock();
                        if inner.status.url.as_deref() != Some(url.as_str()) {
                            inner.status.url = Some(url);
                            drop(inner);
                            changed(app);
                        }
                    }
                },
                claude::environment_for(true),
            )
            .await?;
        if cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        if code != Some(0) {
            self.set(
                app,
                "needs_login",
                "Claude sign-in did not finish. Choose Sign in to try again.",
                Some(safe_detail(&out)),
            );
            return Ok(());
        }
        self.set(
            app,
            "checking",
            "Sign-in complete. Checking a real Claude request…",
            None,
        );
        let (ok, auth_failed, error) = self
            .probe(&binary, cancel, claude::environment_for(true))
            .await;
        if cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        if ok {
            self.inner.lock().stored = true;
            claude::use_stored_login(true);
            self.success(app);
        } else {
            if cancel.load(Ordering::Acquire)
                || (!auth_failed && self.passed(app, error.as_deref(), cancel).await)
            {
                return Ok(());
            }
            self.set(
                app,
                if auth_failed { "needs_login" } else { "error" },
                "Claude still could not complete its test request.",
                error,
            );
        }
        Ok(())
    }
}

fn offline(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    [
        "fetch failed",
        "enotfound",
        "getaddrinfo",
        "econnrefused",
        "etimedout",
        "enetunreach",
        "network",
        "did not finish in",
        "timed out",
        "it didn't exit",
    ]
    .iter()
    .any(|sign| lower.contains(sign))
}

fn retry_delay(now: u64, until: Option<u64>) -> Duration {
    Duration::from_millis(until.unwrap_or(now).saturating_sub(now).max(300_000))
}

/// Every open panel hears the setup's status.
fn changed(app: &Arc<App>) {
    app.agent.state.lock().ready = None;
    let support = app.agent.support.status();
    app.store.events.emit_value(
        &json!({ "type": "agent", "project": "", "event": "claude", "support": support }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_clean_probe_removes_all_inherited_credentials() {
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir().unwrap();
        let support = Support::open(home.path());
        let fake = home.path().join("claude");
        std::fs::write(
            &fake,
            r#"#!/bin/sh
if [ "${CLAUDE_CODE_OAUTH_TOKEN+x}${ANTHROPIC_AUTH_TOKEN+x}${ANTHROPIC_API_KEY+x}" ]; then
    echo "401 Invalid API key"
    exit 1
fi
echo '{"type":"result","subtype":"success","result":"OK"}'
"#,
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
        let inherited = vec![("ANTHROPIC_API_KEY".into(), Some("stale-test-value".into()))];
        let cancel = AtomicBool::new(false);
        let (_, auth, _) = support.probe(&fake, &cancel, inherited).await;
        assert!(auth);
        let (ok, _, _) = support
            .probe(&fake, &cancel, claude::environment_for(true))
            .await;
        assert!(ok);
    }

    #[test]
    fn claude_transient_failures_wait_for_network_or_plan_reset() {
        assert!(offline("getaddrinfo ENOTFOUND"));
        assert!(offline("-p did not finish in 90 seconds"));
        assert!(claude::busy_model("529 overloaded"));
        assert!(super::super::plan::is_limit("You've hit your limit"));
        assert!(!offline("Invalid API key"));
        assert_eq!(retry_delay(0, None), Duration::from_secs(300));
        assert_eq!(retry_delay(0, Some(600_000)), Duration::from_secs(600));
        assert_eq!(retry_delay(100, Some(50)), Duration::from_secs(300));
    }

    #[test]
    fn claude_nightly_attempt_is_saved_once_per_build() {
        let home = tempfile::tempdir().unwrap();
        let support = Support::open(home.path());
        assert!(support.mark_build("nightly-12"));
        assert!(!support.mark_build("nightly-12"));
        let saved: Value = serde_json::from_slice(&std::fs::read(&support.file).unwrap()).unwrap();
        assert_eq!(saved["build"], "nightly-12");
        assert!(support.mark_build("nightly-13"));
    }

    #[test]
    fn claude_update_respects_the_installation_source() {
        let binary = Path::new("/bin/claude");
        assert_eq!(
            updater(
                binary,
                Path::new("/opt/homebrew/Caskroom/claude-code@latest/1/claude")
            ),
            ["brew", "upgrade", "--cask", "claude-code@latest"]
        );
        assert_eq!(
            updater(
                binary,
                Path::new("/lib/node_modules/@anthropic-ai/claude-code/cli.js")
            ),
            ["npm", "install", "-g", "@anthropic-ai/claude-code@latest"]
        );
        assert_eq!(
            updater(binary, Path::new("/lib/claude/1")),
            ["/bin/claude", "update"]
        );
    }

    #[test]
    fn the_sign_in_page_is_found_in_what_login_printed() {
        let printed = "Opening browser…\nIf it didn't open, visit: https://claude.ai/oauth/authorize?code=true&client_id=x\x1b[0m\n";
        assert_eq!(
            login_url(printed).as_deref(),
            Some("https://claude.ai/oauth/authorize?code=true&client_id=x")
        );
        assert_eq!(login_url("see https://example.com/oauth"), None);
        assert_eq!(
            safe_detail("key sk-ant-123 Bearer abc"),
            "key <redacted> Bearer <redacted>"
        );
    }
}
