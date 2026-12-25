//! This computer, reachable from anywhere by the person signed in on it (tunnel.ts). Always on, nothing to set: once
//! someone is signed in, Edit asks its relay for this computer's tunnel (`POST /v1/devices/tunnel`: a Cloudflare named
//! tunnel and a hostname, one per person and computer) and runs a pinned `cloudflared` with its token, kept in memory
//! only, as this server's child in a process group of its own (ended with the server, and by its pid file when a crash
//! left one).
//!
//! The tunnel lands on a door of its own: a second listener on loopback, never the port the window and the CLI use.
//! Every request through it carries the person's accounts access token (RS256, checked here against the accounts
//! site's JWKS: issuer, audience "edit", expiry and not-before with a minute's slack), and must be the person signed in
//! to this Edit; anyone else's, however valid, is refused, as is one with none. An admin may come in too, for every
//! request only while the person here lets admins in (support.rs). Let in, it's answered as any request of the window's
//! would be, the host and API-token checks being for the loopback port.
//!
//!   GET  /remote/hello        who and what answers here: {machine, name, build, persistent, person, kind, model}
//!   POST /remote/session      a 12 h session cookie (`edit_remote`, HttpOnly, Secure) for a phone's web view
//!   GET  /remote/diagnostics  admins: this computer's report (remote_actions.rs)
//!   GET  /remote/logs         admins: the log, picked as `edit logs` picks it
//!   POST /remote/admin        admins: unstick, resume, restart, update, update-when-idle, hold, release, say, open, sh
//!   GET  /files/{ticket}/…    a clip a bot was made, by its link (bots.rs)
//!
//! A bot the person connected knocks with a token of its own, and gets only what bots.rs lists.
//!
//! One Edit per computer holds the tunnel of a relay: a lock in `~/.edit-tunnels` names the holder, and the default
//! home's Edit (prod) comes before `~/.edit-dev`'s, which comes before any other (a trial's, a test's).

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use base64::Engine;
use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{oneshot, Notify};
use tower_http::catch_panic::CatchPanicLayer;

use crate::config::current_build;
use crate::files::now_ms;
use crate::{diag, App};

/// The release fetched, and each platform's file and SHA-256 (github.com/cloudflare/cloudflared).
pub const CLOUDFLARED_VERSION: &str = "2026.11.2";
const CLOUDFLARED_FILES: [(&str, &str, &str); 4] = [
    (
        "macos-aarch64",
        "cloudflared-darwin-arm64.tgz",
        "f6d58eeec91ad1ec5fd1f7e4a587303772929b2625be5d24068033851c36ff55",
    ),
    (
        "macos-x86_64",
        "cloudflared-darwin-amd64.tgz",
        "6153d9ec629174882a3adbff2f7dc5a24b4f3bdd7ccc38eaa84fba26eb890311",
    ),
    (
        "linux-x86_64",
        "cloudflared-linux-amd64",
        "56f13335143ec0e22772963290683a84a04114a35ec64cbc794a4d39ff9bb8cf",
    ),
    (
        "linux-aarch64",
        "cloudflared-linux-arm64",
        "04a7b7f08bce85d56b26ffe1fdbfbb21a074495a363d16f0783c40e25b5c5281",
    ),
];

/// How often the tunnel is looked at: still ours, still running, still connected.
const LOOK_MS: u64 = 30_000;
/// The longest a failed start waits before trying again.
const MOST_BACKOFF_MS: u64 = 5 * 60_000;
/// A web view's session (`/remote/session`).
pub const SESSION_MS: u64 = 12 * 60 * 60_000;
pub const SESSION_COOKIE: &str = "edit_remote";
/// A token checked is remembered this long (its own expiry still bounds it), so a page's burst checks it once.
const CHECKED_MS: u64 = 60_000;
/// Clock slack on `exp` and `nbf`.
const SLACK_MS: u64 = 60_000;
/// The accounts site's keys are kept this long, and asked again at most this often when a token names a new one.
const KEYS_KEPT_MS: u64 = 10 * 60_000;
const KEYS_COOLDOWN_MS: u64 = 30_000;
/// The longest `/remote/admin`'s body may be.
const ADMIN_BODY: usize = 1 << 20;

/// The tunnel as `/api/host/status` and the window say it.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Shown {
    pub state: &'static str,
    pub hostname: Option<String>,
    pub why: Option<String>,
}

/// The person a token or session names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    pub sub: String,
    pub admin: bool,
    pub name: Option<String>,
    pub email: Option<String>,
    /// When their token was made (seconds).
    issued: u64,
    until: u64,
    /// The credential's own expiry bounds a personal live stream even after the HTTP upgrade.
    pub(crate) expires: u64,
    /// A bot of theirs, not themselves (bots.rs).
    pub(crate) bot: Option<crate::bots::Bot>,
}

impl Caller {
    /// Them on a computer that isn't theirs.
    fn guest(&self) -> crate::support::Guest {
        crate::support::Guest {
            sub: self.sub.clone(),
            issued: self.issued,
            name: self
                .name
                .clone()
                .or_else(|| self.email.clone())
                .unwrap_or_else(|| "An admin".to_owned()),
        }
    }
}

/// On every request that came through the tunnel.
#[derive(Clone, Copy, Debug)]
pub struct ThroughDoor;

struct Running {
    child: Arc<Mutex<Child>>,
    metrics: u16,
    stopping: Arc<AtomicBool>,
}

impl Running {
    fn end(&self) {
        self.stopping.store(true, Ordering::Release);
        end_group(&mut self.child.lock());
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.end();
    }
}

/// Ends a child and its process group (cloudflared runs in one of its own).
fn end_group(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    #[cfg(unix)]
    if let Ok(pid) = i32::try_from(child.id()) {
        // SAFETY: a signal to the group we made for this child; nothing else is in it.
        unsafe {
            libc::kill(-pid, libc::SIGTERM);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[derive(Default)]
struct Look {
    failures: u32,
    next_try_at: u64,
    /// Host mode as the relay was last told it.
    told: Option<bool>,
}

#[derive(Default)]
struct Keys {
    from: String,
    at: u64,
    keys: Vec<Jwk>,
}

/// The tunnel and its door.
pub struct Tunnel {
    shown: Mutex<Shown>,
    look: Mutex<Look>,
    running: Mutex<Option<Running>>,
    door: Mutex<Option<(u16, oneshot::Sender<()>)>>,
    checked: Mutex<HashMap<String, Caller>>,
    sessions: Mutex<HashMap<String, Caller>>,
    keys: tokio::sync::Mutex<Keys>,
    /// Where the per-relay locks are kept (`~/.edit-tunnels`; tests use their own).
    lock_dir: RwLock<PathBuf>,
    wake: Notify,
    started: AtomicBool,
    stopped: AtomicBool,
}

impl Default for Tunnel {
    fn default() -> Self {
        Self {
            shown: Mutex::new(Shown {
                state: "off",
                hostname: None,
                why: None,
            }),
            look: Mutex::default(),
            running: Mutex::default(),
            door: Mutex::default(),
            checked: Mutex::default(),
            sessions: Mutex::default(),
            keys: tokio::sync::Mutex::default(),
            lock_dir: RwLock::new(crate::files::user_home().join(".edit-tunnels")),
            wake: Notify::new(),
            started: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
        }
    }
}

impl Tunnel {
    /// What `edit status` and the window say of it.
    pub fn status(&self) -> Shown {
        self.shown.lock().clone()
    }

    /// The tunnel's word for `/api/host/status` once it has started (`None`: a trial server, a test's home).
    pub fn reported(&self) -> Option<Shown> {
        self.started.load(Ordering::Acquire).then(|| self.status())
    }

    /// Tests: the locks kept somewhere of their own.
    pub fn use_lock_dir(&self, dir: &Path) {
        *self.lock_dir.write() = dir.to_path_buf();
    }

    /// Tests: a token taken as this person's without asking the accounts site.
    pub fn trust_for_tests(&self, token: &str, sub: &str, admin: bool) {
        self.checked.lock().insert(
            token.to_owned(),
            Caller {
                sub: sub.to_owned(),
                admin,
                name: None,
                email: None,
                issued: now_ms() / 1000,
                until: now_ms() + CHECKED_MS,
                expires: now_ms() + SESSION_MS,
                bot: None,
            },
        );
    }

    /// Tests: a token taken as one of this person's bots.
    pub fn trust_bot_for_tests(&self, token: &str, sub: &str, admin: bool) {
        self.trust_for_tests(token, sub, admin);
        if let Some(caller) = self.checked.lock().get_mut(token) {
            caller.bot = Some(crate::bots::Bot {
                name: "Test bot".to_owned(),
                connection: "test".to_owned(),
            });
        }
    }

    /// The door's sessions and checked tokens forgotten (a sign-in change).
    pub fn forget_callers(&self) {
        self.sessions.lock().clear();
        self.checked.lock().clear();
    }

    fn set(&self, state: &'static str, why: Option<String>) {
        let mut shown = self.shown.lock();
        if shown.state != state || shown.why != why {
            let host = match (&shown.hostname, state) {
                (Some(host), "connected") => format!(" as {host}"),
                _ => String::new(),
            };
            let said = format!(
                "{state}{host}{}",
                why.as_deref()
                    .map(|why| format!(": {why}"))
                    .unwrap_or_default()
            );
            if state == "trouble" {
                diag::warn("tunnel", &said);
            } else {
                diag::info("tunnel", &said);
            }
        }
        shown.state = state;
        shown.why = why;
    }

    fn failed(&self, why: &str) {
        let wait = {
            let mut look = self.look.lock();
            look.failures += 1;
            let wait =
                MOST_BACKOFF_MS.min(5_000 * 2u64.pow(look.failures.saturating_sub(1).min(6)));
            look.next_try_at = now_ms() + wait;
            wait
        };
        self.set(
            "trouble",
            Some(format!("{why} (again in {} s)", wait / 1000)),
        );
    }

    fn stop_running(&self, why: Option<&str>) {
        let running = self.running.lock().take();
        self.shown.lock().hostname = None;
        if let Some(running) = running {
            running.end();
            if let Some(why) = why {
                diag::info("tunnel", &format!("stopped: {why}"));
            }
        }
    }
}

// ── Starting and stopping ──

/// Starts keeping this computer reachable (lib.rs `serve`). Not on a trial server or a temporary home (a test's).
pub fn start(app: &Arc<App>) {
    if std::env::var("EDIT_TRIALS").as_deref() == Ok("1")
        || crate::keychain::temporary(app.store.home())
        || app.tunnel.started.swap(true, Ordering::AcqRel)
    {
        return;
    }
    let mut changes = app.accounts.subscribe();
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        while let Ok(change) = changes.recv().await {
            let Some(app) = weak.upgrade() else { return };
            if change == crate::accounts::SessionChange::Renewed {
                continue;
            }
            app.tunnel.forget_callers();
            app.support.forget();
            // Another person, or nobody: this tunnel was the last one's.
            app.tunnel.stop_running(Some("the sign-in changed"));
            app.tunnel.look.lock().next_try_at = 0;
            app.tunnel.wake.notify_one();
        }
    });
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        let mut next = 3_000;
        loop {
            let woken = {
                let Some(app) = weak.upgrade() else { return };
                let tunnel = &app.tunnel;
                let wake = tunnel.wake.notified();
                tokio::pin!(wake);
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_millis(next)) => false,
                    () = &mut wake => true,
                }
            };
            let Some(app) = weak.upgrade() else { return };
            if app.tunnel.stopped.load(Ordering::Acquire) {
                return;
            }
            if woken {
                // A sign-in change: a second for the session to settle.
                tokio::time::sleep(Duration::from_millis(1_000)).await;
            }
            let wanted = match look_once(&app).await {
                Ok(wanted) => wanted,
                Err(why) => {
                    app.tunnel.failed(&why);
                    LOOK_MS
                }
            };
            let backoff = app.tunnel.look.lock().next_try_at.saturating_sub(now_ms());
            next = if backoff > 0 {
                wanted.min(backoff).max(1_000)
            } else {
                wanted
            };
        }
    });
}

/// Ends cloudflared, lets go of the lock and closes the door (lib.rs `Server::stop`).
pub fn stop(app: &App) {
    let tunnel = &app.tunnel;
    tunnel.stopped.store(true, Ordering::Release);
    tunnel.wake.notify_one();
    tunnel.stop_running(None);
    if tunnel.started.load(Ordering::Acquire) {
        release_lock(&lock_file(&tunnel.lock_dir.read(), &app.relay.url()));
    }
    if let Some((_, closing)) = tunnel.door.lock().take() {
        let _ = closing.send(());
    }
}

/// One look: what's to be done now. Answers when to look again.
async fn look_once(app: &Arc<App>) -> Result<u64, String> {
    let tunnel = &app.tunnel;
    let file = lock_file(&tunnel.lock_dir.read(), &app.relay.url());
    if app.accounts.creator().is_none() {
        tunnel.stop_running(None);
        release_lock(&file);
        tunnel.set("off", None);
        return Ok(LOOK_MS);
    }
    let home = app.store.home().to_path_buf();
    if !hold_lock(&home, &file, std::process::id(), alive) {
        tunnel.stop_running(None);
        tunnel.set(
            "waiting",
            Some("another Edit on this computer holds its tunnel".to_owned()),
        );
        return Ok(LOOK_MS);
    }
    let metrics = {
        let running = tunnel.running.lock();
        running.as_ref().and_then(|running| {
            let ended = matches!(running.child.lock().try_wait(), Ok(Some(_)) | Err(_));
            (!ended).then_some(running.metrics)
        })
    };
    if let Some(metrics) = metrics {
        if ready_connections(app, metrics).await > 0 {
            tunnel.look.lock().failures = 0;
            tunnel.set("connected", None);
            // Host mode turned on or off since the relay was told: told again, so the phone says it right.
            let on = host_on(&home).await;
            if tunnel.look.lock().told != Some(on) {
                ask(app).await?;
            }
            return Ok(LOOK_MS);
        }
        tunnel.set(
            "reconnecting",
            Some("cloudflared has no connection to Cloudflare yet".to_owned()),
        );
        return Ok(5_000);
    }
    if tunnel.running.lock().take().is_some() {
        // It ended by itself.
        tunnel.failed("cloudflared ended");
        return Ok(1_000);
    }
    if now_ms() < tunnel.look.lock().next_try_at {
        return Ok(LOOK_MS);
    }
    tunnel.set("starting", None);
    launch(app).await?;
    // Its first connection takes a second or two.
    Ok(3_000)
}

async fn host_on(home: &Path) -> bool {
    let home = home.to_path_buf();
    tokio::task::spawn_blocking(move || crate::platform::host_on(&home))
        .await
        .unwrap_or(false)
}

/// The relay's tunnel for this person and computer, pointed at the door: its hostname and token.
async fn ask(app: &Arc<App>) -> Result<(String, String), String> {
    let port = open_door(app).await?;
    let persistent = host_on(app.store.home()).await;
    let (kind, model) = hardware().await;
    let mut body = json!({
        "machine": crate::accounts::machine_id(),
        "name": app.machine,
        "port": port,
        "persistent": persistent,
        "build": current_build(),
        // The door asks whether this computer's owner lets an admin in (support.rs).
        "guards": true,
    });
    if let Some(object) = body.as_object_mut() {
        if let Some(kind) = kind {
            object.insert("kind".to_owned(), json!(kind));
        }
        if let Some(model) = model {
            object.insert("model".to_owned(), json!(model));
        }
    }
    let answer = app
        .relay
        .json(
            Method::POST,
            "/v1/devices/tunnel",
            Some(&body),
            "reaching this computer from afar",
            Duration::from_secs(30),
        )
        .await
        .map_err(|error| error.message().to_owned())?;
    let hostname = answer.get("hostname").and_then(Value::as_str);
    let token = answer.get("token").and_then(Value::as_str);
    let (Some(hostname), Some(token)) = (hostname, token.filter(|token| !token.is_empty())) else {
        return Err("the relay's answer had no tunnel".to_owned());
    };
    app.tunnel.look.lock().told = Some(persistent);
    Ok((hostname.to_owned(), token.to_owned()))
}

async fn launch(app: &Arc<App>) -> Result<(), String> {
    let program = cloudflared(app).await?;
    let (hostname, token) = ask(app).await?;
    let home = app.store.home().to_path_buf();
    {
        let home = home.clone();
        let _ = tokio::task::spawn_blocking(move || end_leftover(&home)).await;
    }
    let metrics = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|probe| probe.local_addr())
        .map_err(|error| format!("a port for cloudflared's metrics: {error}"))?
        .port();
    let mut command = Command::new(&program);
    command
        .args([
            "tunnel",
            "--no-autoupdate",
            "--metrics",
            &format!("127.0.0.1:{metrics}"),
            "--loglevel",
            "warn",
            "run",
        ])
        .env("TUNNEL_TOKEN", token)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command
        .spawn()
        .map_err(|error| format!("starting cloudflared: {error}"))?;
    if let Some(stderr) = child.stderr.take() {
        std::thread::spawn(move || said(stderr));
    }
    let pid = child.id();
    let running = Running {
        child: Arc::new(Mutex::new(child)),
        metrics,
        stopping: Arc::new(AtomicBool::new(false)),
    };
    // Keep an owning Running guard throughout the blocking identity check,
    // including if shutdown cancels this launch.
    let _ = tokio::task::spawn_blocking(move || write_pid(&home, pid, &program, metrics)).await;
    if app.tunnel.stopped.load(Ordering::Acquire) {
        return Ok(());
    }
    // Its end is seen within a second, and looked at again at once.
    let (child, stopping, weak) = (
        Arc::clone(&running.child),
        Arc::clone(&running.stopping),
        Arc::downgrade(app),
    );
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(1_000)).await;
            if stopping.load(Ordering::Acquire) {
                return;
            }
            let ended = child.lock().try_wait().map(|status| status.is_some());
            if !matches!(ended, Ok(false)) {
                if let Some(app) = weak.upgrade() {
                    app.tunnel.wake.notify_one();
                }
                return;
            }
        }
    });
    app.tunnel.shown.lock().hostname = Some(hostname);
    *app.tunnel.running.lock() = Some(running);
    Ok(())
}

/// What cloudflared says (warnings and errors only), in the log, the same line at most once a minute.
fn said(stderr: std::process::ChildStderr) {
    let level = regex::Regex::new(r"^\S+\s+(?:WRN|ERR|INF|DBG)\s+").ok();
    let digits = regex::Regex::new(r"\d+").ok();
    let mut last: HashMap<String, u64> = HashMap::new();
    for line in BufReader::new(stderr).lines() {
        let Ok(line) = line else { return };
        let plain = level
            .as_ref()
            .map_or(line.clone(), |level| level.replace(&line, "").into_owned());
        let plain = plain.trim();
        if plain.is_empty() {
            continue;
        }
        let key: String = digits
            .as_ref()
            .map_or(plain.to_owned(), |digits| {
                digits.replace_all(plain, "#").into_owned()
            })
            .chars()
            .take(120)
            .collect();
        let now = now_ms();
        if now.saturating_sub(last.get(&key).copied().unwrap_or(0)) < 60_000 {
            continue;
        }
        last.insert(key, now);
        let scrubbed: String = diag::scrub(plain).chars().take(400).collect();
        diag::warn("tunnel", &format!("cloudflared: {scrubbed}"));
    }
}

/// cloudflared's own word: how many connections to Cloudflare it holds (0 when it doesn't answer).
async fn ready_connections(app: &App, port: u16) -> u64 {
    let asked = app
        .relay
        .http()
        .get(format!("http://127.0.0.1:{port}/ready"))
        .timeout(Duration::from_secs(3))
        .send()
        .await;
    let Ok(answer) = asked else { return 0 };
    answer
        .bytes()
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|body| body.get("readyConnections").and_then(Value::as_u64))
        .unwrap_or(0)
}

fn pid_file(home: &Path) -> PathBuf {
    home.join("run").join("cloudflared.pid")
}

/// A PID alone is not a claim on a process. Check the executable, our exact
/// tunnel arguments (including the per-launch metrics port) and start time.
/// Only a digest of the local process description is kept, never its output.
fn tunnel_identity(description: &str, program: &Path, metrics: u16) -> Option<String> {
    let name = program.file_name()?.to_str()?;
    if name != "cloudflared" && !name.starts_with("cloudflared-") {
        return None;
    }
    let suffix = format!(
        " {} tunnel --no-autoupdate --metrics 127.0.0.1:{metrics} --loglevel warn run",
        program.to_str()?
    );
    let started = description.trim().strip_suffix(&suffix)?;
    if started.split_whitespace().count() != 5 {
        return None;
    }
    Some(format!(
        "{:x}",
        Sha256::digest(description.trim().as_bytes())
    ))
}

fn identity(pid: u32, program: &Path, metrics: u16) -> Option<String> {
    let description = crate::process::output_of(
        &[
            "/bin/ps",
            "-ww",
            "-o",
            "lstart=",
            "-o",
            "command=",
            "-p",
            &pid.to_string(),
        ],
        Duration::from_secs(2),
    )?;
    tunnel_identity(&description, program, metrics)
}

fn write_pid(home: &Path, pid: u32, program: &Path, metrics: u16) {
    let Some(fingerprint) = identity(pid, program, metrics) else {
        return;
    };
    let data =
        json!({"pid": pid, "program": program, "metrics": metrics, "fingerprint": fingerprint});
    let written = std::fs::create_dir_all(home.join("run"))
        .and_then(|()| crate::files::write_atomic(&pid_file(home), data.to_string().as_bytes()));
    if let Err(error) = written {
        diag::warn("tunnel", &format!("keeping cloudflared's pid: {error}"));
    }
}

/// End only an exact match for the child previously launched by this home.
/// Ignore legacy PID-only files and any stale registration after PID reuse.
fn end_leftover(home: &Path) {
    let Some(saved) = std::fs::read(pid_file(home))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    else {
        return;
    };
    let Some(pid) = saved
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|pid| *pid > 1 && *pid <= i32::MAX as u32)
    else {
        return;
    };
    let Some(metrics) = saved
        .get("metrics")
        .and_then(Value::as_u64)
        .and_then(|n| u16::try_from(n).ok())
    else {
        return;
    };
    let Some(program) = saved.get("program").and_then(Value::as_str) else {
        return;
    };
    let Some(expected) = saved.get("fingerprint").and_then(Value::as_str) else {
        return;
    };
    #[cfg(target_os = "linux")]
    let descriptor = {
        use std::os::fd::{FromRawFd, OwnedFd};
        // SAFETY: a process descriptor binds the subsequent signal to this
        // instance even if the process exits while its identity is checked.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        if fd < 0 {
            return;
        }
        // SAFETY: pidfd_open just returned a new descriptor owned here.
        unsafe { OwnedFd::from_raw_fd(fd as i32) }
    };
    if identity(pid, Path::new(program), metrics).as_deref() != Some(expected) {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: this descriptor is still open and points to the child checked above.
        if unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                descriptor.as_raw_fd(),
                libc::SIGTERM,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        } != 0
        {
            return;
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    // SAFETY: the process matches this home's original start, program and metrics endpoint.
    if unsafe { libc::kill(pid as i32, libc::SIGTERM) } != 0 {
        return;
    }
    #[cfg(unix)]
    diag::info(
        "tunnel",
        &format!("ended the cloudflared ({pid}) an earlier run left"),
    );
}

fn platform_key() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// The cloudflared to run: the pinned release in `<home>/bin` (fetched the first time), else one on PATH.
async fn cloudflared(app: &App) -> Result<PathBuf, String> {
    let key = platform_key();
    let file = CLOUDFLARED_FILES
        .iter()
        .find(|(platform, _, _)| *platform == key);
    let kept = app
        .store
        .home()
        .join("bin")
        .join(format!("cloudflared-{CLOUDFLARED_VERSION}"));
    let on_path = || crate::process::which("cloudflared");
    let Some((_, name, sum)) = file else {
        return on_path().ok_or_else(|| format!("no cloudflared for {key}"));
    };
    if kept.exists() {
        return Ok(kept);
    }
    match fetch_cloudflared(app, name, sum, &kept).await {
        Ok(()) => Ok(kept),
        Err(error) => match on_path() {
            Some(found) => {
                diag::warn(
                    "tunnel",
                    &format!(
                        "fetching cloudflared {CLOUDFLARED_VERSION}: {error}; using {}",
                        found.display()
                    ),
                );
                Ok(found)
            }
            None => Err(format!(
                "fetching cloudflared {CLOUDFLARED_VERSION}: {error}"
            )),
        },
    }
}

async fn fetch_cloudflared(app: &App, name: &str, sum: &str, kept: &Path) -> Result<(), String> {
    let url = format!(
        "https://github.com/cloudflare/cloudflared/releases/download/{CLOUDFLARED_VERSION}/{name}"
    );
    diag::info(
        "tunnel",
        &format!("fetching cloudflared {CLOUDFLARED_VERSION} ({name})"),
    );
    let answer = app
        .relay
        .http()
        .get(&url)
        .timeout(Duration::from_secs(300))
        .send()
        .await
        .map_err(|error| crate::service::words(&error))?;
    if !answer.status().is_success() {
        return Err(format!("GitHub answered {}", answer.status().as_u16()));
    }
    let bytes = answer
        .bytes()
        .await
        .map_err(|error| crate::service::words(&error))?;
    let got = hex(&Sha256::digest(&bytes));
    if got != sum {
        return Err(format!("its SHA-256 was {got}, not the release's"));
    }
    let (name, kept) = (name.to_owned(), kept.to_path_buf());
    tokio::task::spawn_blocking(move || put_cloudflared(&name, &bytes, &kept))
        .await
        .map_err(|error| error.to_string())?
}

fn put_cloudflared(name: &str, bytes: &[u8], kept: &Path) -> Result<(), String> {
    let dir = kept.parent().ok_or("no folder for cloudflared")?;
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let part = dir.join(format!(
        "cloudflared-{CLOUDFLARED_VERSION}.part-{}",
        std::process::id()
    ));
    if name.ends_with(".tgz") {
        let unpack = dir.join(format!("cloudflared-unpack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&unpack);
        std::fs::create_dir_all(&unpack).map_err(|error| error.to_string())?;
        let archive = unpack.join(name);
        std::fs::write(&archive, bytes).map_err(|error| error.to_string())?;
        let out = crate::process::run(
            &[
                "tar".to_owned(),
                "-xzf".to_owned(),
                archive.to_string_lossy().into_owned(),
                "-C".to_owned(),
                unpack.to_string_lossy().into_owned(),
            ],
            Duration::from_secs(120),
        )
        .map_err(|error| error.to_string())?;
        if !out.status.success() {
            return Err(format!(
                "unpacking it: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        std::fs::rename(unpack.join("cloudflared"), &part).map_err(|error| error.to_string())?;
        let _ = std::fs::remove_dir_all(&unpack);
    } else {
        std::fs::write(&part, bytes).map_err(|error| error.to_string())?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o755))
            .map_err(|error| error.to_string())?;
    }
    std::fs::rename(&part, kept).map_err(|error| error.to_string())
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// What the computer is, for the phone's icon: a laptop, a desktop or a server, and its model; `None` when unknown.
pub async fn hardware() -> (Option<&'static str>, Option<String>) {
    static READ: std::sync::OnceLock<(Option<&'static str>, Option<String>)> =
        std::sync::OnceLock::new();
    if let Some(read) = READ.get() {
        return read.clone();
    }
    let read = tokio::task::spawn_blocking(read_hardware)
        .await
        .unwrap_or((None, None));
    READ.get_or_init(|| read).clone()
}

fn read_hardware() -> (Option<&'static str>, Option<String>) {
    let time = Duration::from_secs(5);
    if cfg!(target_os = "macos") {
        let model = crate::process::output_of(&["sysctl", "-n", "hw.model"], time)
            .map(|model| model.trim().to_owned())
            .filter(|model| !model.is_empty());
        let kind = model.as_deref().map(|model| {
            let battery = crate::process::output_of(&["pmset", "-g", "batt"], time)
                .is_some_and(|said| said.contains("InternalBattery"));
            if model.starts_with("MacBook") || battery {
                "laptop"
            } else {
                "desktop"
            }
        });
        return (kind, model);
    }
    let dmi = |name: &str| {
        std::fs::read_to_string(Path::new("/sys/class/dmi/id").join(name))
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
    };
    let kind = dmi("chassis_type")
        .and_then(|text| text.parse::<u32>().ok())
        .map(|chassis| match chassis {
            8 | 9 | 10 | 11 | 14 | 30 | 31 | 32 => "laptop",
            17 | 23 | 25 | 28 | 29 => "server",
            _ => "desktop",
        });
    (kind, dmi("product_name"))
}

// ── One Edit per computer and relay ──

/// Who comes first for a computer's tunnel: the default home's Edit (prod), then `~/.edit-dev`'s, then any other.
pub fn rank_of(home: &Path, default_home: &Path, user_home: &Path) -> u64 {
    if home == default_home {
        2
    } else if home == user_home.join(".edit-dev") {
        1
    } else {
        0
    }
}

/// The lock's file in `dir`: one per relay, so dev's and prod's tunnels never wait on each other.
pub fn lock_file(dir: &Path, relay_url: &str) -> PathBuf {
    let sum = hex(&Sha256::digest(relay_url.as_bytes()));
    dir.join(format!("{}.json", sum.get(..12).unwrap_or(&sum)))
}

pub fn alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = i32::try_from(pid) else {
            return false;
        };
        // SAFETY: signal 0 only asks whether the process exists.
        let found = unsafe { libc::kill(pid, 0) } == 0;
        found || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

fn read_lock(file: &Path) -> Option<(u32, u64)> {
    let value: Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    let pid = u32::try_from(value.get("pid")?.as_u64()?).ok()?;
    value.get("home")?.as_str()?;
    Some((pid, value.get("rank")?.as_u64()?))
}

/// Whether this Edit holds the computer's tunnel for its relay now: free, or held by an Edit that's gone or comes
/// after this one (it lets go at its next look). Ties keep the one holding it.
pub fn hold_lock(home: &Path, file: &Path, pid: u32, is_alive: impl Fn(u32) -> bool) -> bool {
    let rank = rank_of(
        home,
        &crate::config::default_home(),
        &crate::files::user_home(),
    );
    let held = read_lock(file);
    if held.is_some_and(|(holder, _)| holder == pid) {
        return true;
    }
    if held.is_some_and(|(holder, theirs)| is_alive(holder) && theirs >= rank) {
        return false;
    }
    let mine = json!({ "pid": pid, "home": home, "rank": rank });
    let written = file
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| crate::files::write_atomic(file, mine.to_string().as_bytes()));
    if let Err(error) = written {
        diag::warn("tunnel", &format!("the tunnel's lock: {error}"));
        return false;
    }
    // Two that wrote at once: the one whose write stayed holds it.
    read_lock(file).is_some_and(|(holder, _)| holder == pid)
}

fn release_lock(file: &Path) {
    if read_lock(file).is_some_and(|(holder, _)| holder == std::process::id()) {
        let _ = std::fs::remove_file(file);
    }
}

// ── Accounts tokens (RS256 JWTs) ──

/// One of the accounts site's RSA keys: its id, modulus and exponent (big-endian, no leading zeros).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Jwk {
    pub kid: Option<String>,
    pub n: Vec<u8>,
    pub e: Vec<u8>,
}

/// Why a token wasn't taken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// No key of the set has its `kid`: the set may have changed.
    NoKey,
    Bad(String),
}

/// What a good token says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claims {
    pub sub: String,
    pub admin: bool,
    pub name: Option<String>,
    pub email: Option<String>,
    /// Seconds since the epoch.
    pub exp: Option<u64>,
    /// When it was made; 0 when it doesn't say.
    pub iat: u64,
    /// The bot it was made for (bots.rs); never in a person's own.
    pub bot: Option<crate::bots::Bot>,
}

fn unbase64(text: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(text.trim_end_matches('='))
        .ok()
}

fn unsigned(bytes: Vec<u8>) -> Vec<u8> {
    let first = bytes
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(bytes.len());
    bytes.get(first..).map(<[u8]>::to_vec).unwrap_or_default()
}

/// The RSA signing keys of a JWKS document.
pub fn parse_jwks(value: &Value) -> Vec<Jwk> {
    value
        .get("keys")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|key| key.get("kty").and_then(Value::as_str) == Some("RSA"))
        .filter(|key| {
            key.get("alg")
                .and_then(Value::as_str)
                .is_none_or(|alg| alg == "RS256")
        })
        .filter(|key| {
            key.get("use")
                .and_then(Value::as_str)
                .is_none_or(|used| used == "sig")
        })
        .filter_map(|key| {
            Some(Jwk {
                kid: key.get("kid").and_then(Value::as_str).map(str::to_owned),
                n: unsigned(unbase64(key.get("n")?.as_str()?)?),
                e: unsigned(unbase64(key.get("e")?.as_str()?)?),
            })
        })
        .collect()
}

fn seconds(value: Option<&Value>) -> Option<u64> {
    value.and_then(|value| {
        value
            .as_u64()
            .or_else(|| value.as_f64().map(|seconds| seconds.max(0.0) as u64))
    })
}

/// The claims of `token` once its RS256 signature (by one of `keys`), issuer, audience, expiry and not-before are
/// good at `now` (ms), a minute's slack either way.
pub fn verify(
    token: &str,
    keys: &[Jwk],
    issuer: &str,
    audience: &str,
    now: u64,
) -> Result<Claims, Refused> {
    let bad = |why: &str| Refused::Bad(why.to_owned());
    let mut parts = token.split('.');
    let (Some(head), Some(body), Some(signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad("not a JWT"));
    };
    let header: Value = unbase64(head)
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or_else(|| bad("its header isn't JSON"))?;
    if header.get("alg").and_then(Value::as_str) != Some("RS256") {
        return Err(bad("not signed with RS256"));
    }
    let signature = unbase64(signature).ok_or_else(|| bad("its signature isn't base64url"))?;
    let kid = header.get("kid").and_then(Value::as_str);
    let candidates: Vec<&Jwk> = keys
        .iter()
        .filter(|key| kid.is_none() || key.kid.as_deref() == kid)
        .collect();
    if candidates.is_empty() {
        return Err(Refused::NoKey);
    }
    let signed = format!("{head}.{body}");
    let good = candidates.iter().any(|key| {
        aws_lc_rs::signature::RsaPublicKeyComponents {
            n: key.n.as_slice(),
            e: key.e.as_slice(),
        }
        .verify(
            &aws_lc_rs::signature::RSA_PKCS1_2048_8192_SHA256,
            signed.as_bytes(),
            &signature,
        )
        .is_ok()
    });
    if !good {
        return Err(bad("its signature doesn't verify"));
    }
    let payload: Map<String, Value> = unbase64(body)
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or_else(|| bad("its payload isn't a JSON object"))?;
    if payload.get("iss").and_then(Value::as_str) != Some(issuer) {
        return Err(bad("another issuer's"));
    }
    let heard = match payload.get("aud") {
        Some(Value::String(one)) => one == audience,
        Some(Value::Array(all)) => all.iter().any(|one| one.as_str() == Some(audience)),
        _ => false,
    };
    if !heard {
        return Err(bad("for another audience"));
    }
    let exp = seconds(payload.get("exp"));
    if payload.contains_key("exp") && exp.is_none() {
        return Err(bad("its exp isn't a number"));
    }
    if exp.is_some_and(|exp| now > exp.saturating_mul(1000) + SLACK_MS) {
        return Err(bad("expired"));
    }
    if seconds(payload.get("nbf")).is_some_and(|nbf| nbf.saturating_mul(1000) > now + SLACK_MS) {
        return Err(bad("not good yet"));
    }
    let text = |name: &str| {
        payload
            .get(name)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    let sub = text("sub").ok_or_else(|| bad("names nobody"))?;
    let bot = match payload.get("bot") {
        None | Some(Value::Null) => None,
        Some(bot) => {
            let said = |name: &str| {
                bot.get(name)
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned)
            };
            Some(crate::bots::Bot {
                name: said("name").unwrap_or_else(|| "A bot".to_owned()),
                connection: said("connection").ok_or_else(|| bad("a bot with no connection"))?,
            })
        }
    };
    Ok(Claims {
        sub,
        admin: payload.get("admin") == Some(&Value::Bool(true)),
        name: text("name"),
        email: text("email"),
        exp,
        iat: seconds(payload.get("iat")).unwrap_or(0),
        bot,
    })
}

/// The accounts site's keys: kept ten minutes; asked again (at most every 30 s) when a token names one not in them.
async fn keys_for(app: &App, refresh: bool) -> Vec<Jwk> {
    let issuer = app.accounts.url();
    let mut kept = app.tunnel.keys.lock().await;
    let now = now_ms();
    let fresh = kept.from == issuer && now.saturating_sub(kept.at) < KEYS_KEPT_MS;
    let cooling = kept.from == issuer && now.saturating_sub(kept.at) < KEYS_COOLDOWN_MS;
    if fresh && (!refresh || cooling) {
        return kept.keys.clone();
    }
    let asked = app
        .relay
        .http()
        .get(format!("{issuer}/.well-known/jwks.json"))
        .timeout(Duration::from_secs(10))
        .send()
        .await;
    let keys = match asked {
        Ok(answer) if answer.status().is_success() => answer
            .bytes()
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .map(|value| parse_jwks(&value))
            .unwrap_or_default(),
        Ok(answer) => {
            diag::warn(
                "tunnel",
                &format!(
                    "the accounts site's keys: it answered {}",
                    answer.status().as_u16()
                ),
            );
            Vec::new()
        }
        Err(error) => {
            diag::warn(
                "tunnel",
                &format!(
                    "the accounts site's keys: {}",
                    crate::service::words(&error)
                ),
            );
            Vec::new()
        }
    };
    if keys.is_empty() && kept.from == issuer && !kept.keys.is_empty() {
        // Not reached this time: the last set still stands.
        return kept.keys.clone();
    }
    *kept = Keys {
        from: issuer,
        at: now,
        keys: keys.clone(),
    };
    keys
}

/// The person an accounts access token names, once it's good; `None` otherwise.
async fn person_of(app: &App, token: &str) -> Option<Caller> {
    let now = now_ms();
    if let Some(kept) = app.tunnel.checked.lock().get(token) {
        if kept.until > now {
            return Some(kept.clone());
        }
    }
    let issuer = app.accounts.url();
    // A bot's token is made for the MCP server alone, and says it's a bot's; the person's for "edit", and doesn't.
    let resource = crate::bots::resource(&app.relay.url());
    let read = |keys: &[Jwk]| match verify(token, keys, &issuer, "edit", now) {
        Err(Refused::Bad(_)) => {
            verify(token, keys, &issuer, &resource, now).and_then(|claims| match claims.bot {
                Some(_) => Ok(claims),
                None => Err(Refused::Bad("for the MCP server, but no bot's".to_owned())),
            })
        }
        Ok(claims) if claims.bot.is_some() => Err(Refused::Bad(
            "a bot's, but not for the MCP server".to_owned(),
        )),
        read => read,
    };
    let mut claims = read(&keys_for(app, false).await);
    if claims == Err(Refused::NoKey) {
        claims = read(&keys_for(app, true).await);
    }
    let claims = claims.ok()?;
    let expires = claims.exp.map_or(now + SESSION_MS, |exp| {
        exp.saturating_mul(1000).saturating_add(SLACK_MS)
    });
    let caller = Caller {
        sub: claims.sub,
        admin: claims.admin,
        name: claims.name,
        email: claims.email,
        issued: claims.iat,
        until: (now + CHECKED_MS).min(expires),
        expires,
        bot: claims.bot,
    };
    let mut checked = app.tunnel.checked.lock();
    if checked.len() > 256 {
        checked.clear();
    }
    checked.insert(token.to_owned(), caller.clone());
    Some(caller)
}

fn cookie_of(header: Option<&str>, name: &str) -> Option<String> {
    header?.split(';').find_map(|part| {
        let (key, value) = part.split_once('=')?;
        (key.trim() == name).then(|| value.trim().to_owned())
    })
}

/// Who's knocking: the person their bearer token or session cookie names (and which it was), or `None`.
async fn knocking(app: &App, headers: &axum::http::HeaderMap) -> Option<(Caller, bool)> {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            let (scheme, token) = value.trim().split_once(char::is_whitespace)?;
            let token = token.trim();
            (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty() && !token.contains(' '))
                .then(|| token.to_owned())
        });
    if let Some(bearer) = bearer {
        return person_of(app, &bearer).await.map(|caller| (caller, true));
    }
    let cookies = headers
        .get(header::COOKIE)
        .and_then(|value| value.to_str().ok());
    let session = cookie_of(cookies, SESSION_COOKIE)?;
    let mut sessions = app.tunnel.sessions.lock();
    match sessions.get(&session) {
        Some(kept) if kept.until > now_ms() => Some((kept.clone(), false)),
        _ => {
            sessions.remove(&session);
            None
        }
    }
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn refuse(status: StatusCode, error: &str) -> Response {
    no_store((status, Json(json!({ "error": error }))).into_response())
}

fn answered(value: Value) -> Response {
    no_store(Json(value).into_response())
}

/// Every request through the tunnel: answered here (a refusal, `/remote/*`), or let in to the routes.
pub async fn door(State(app): State<Arc<App>>, mut request: Request, next: Next) -> Response {
    // A clip a bot was made, by its unguessable link (bots.rs).
    if matches!(*request.method(), Method::GET | Method::HEAD)
        && request.uri().path().starts_with("/files/")
    {
        let (method, path) = (request.method().clone(), request.uri().path().to_owned());
        return crate::bots::file(&app, &method, request.headers(), &path).await;
    }
    let owner = app
        .accounts
        .person()
        .map(|person| person.sub)
        .filter(|sub| !sub.is_empty());
    let Some(owner) = owner else {
        return refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "Nobody is signed in to Edit on this computer.",
        );
    };
    let Some((who, by_token)) = knocking(&app, request.headers()).await else {
        return refuse(
            StatusCode::UNAUTHORIZED,
            "Sign in to Edit to reach this computer.",
        );
    };
    // The personal picker always names its computer. Even an admin using it must match
    // both the account and the machine. A stale tunnel must not accept somebody else's job.
    let device = request.headers().get("x-edit-device");
    if who.bot.is_some()
        && (device.is_none() || !crate::bots::permitted(request.method(), request.uri().path()))
    {
        return refuse(
            StatusCode::FORBIDDEN,
            "Bots can't do this. The person does it themselves in Edit.",
        );
    }
    if who.sub != owner && (!who.admin || device.is_some()) {
        return refuse(
            StatusCode::FORBIDDEN,
            "This computer's Edit is signed in to someone else.",
        );
    }
    if let Some(expected) = device {
        let actual = tokio::task::spawn_blocking(crate::accounts::machine_id).await;
        if !actual.is_ok_and(|id| expected.as_bytes() == id.as_bytes()) {
            return refuse(StatusCode::FORBIDDEN, "This isn't the selected computer.");
        }
        if app
            .accounts
            .person()
            .is_none_or(|person| person.sub != owner)
        {
            return refuse(
                StatusCode::FORBIDDEN,
                "The account on this computer has changed.",
            );
        }
        request.extensions_mut().insert(who.clone());
    }
    request.extensions_mut().insert(ThroughDoor);
    if who.sub != owner {
        return guest(&app, who, by_token, request, next).await;
    }
    if who.bot.is_some() {
        request = match bots_request(request).await {
            Some(request) => request,
            None => return refuse(StatusCode::BAD_REQUEST, "Send a JSON object."),
        };
    }
    answer(&app, who, by_token, None, request, next).await
}

/// An admin's request where someone else is signed in: answered only while its owner lets admins in, and cut off when
/// they no longer do (support.rs).
async fn guest(
    app: &Arc<App>,
    who: Caller,
    by_token: bool,
    mut request: Request,
    next: Next,
) -> Response {
    use crate::support;
    let guest = who.guest();
    let path = request.uri().path();
    let what = match path {
        // Named by what it asks to do, once it's read (`answer`).
        "/remote/hello" | "/remote/admin" => None,
        path => Some(support::use_of(request.method(), path)),
    };
    let refused = |why: &support::Refused| refuse(StatusCode::FORBIDDEN, why.words());
    if let Err(why) = support::let_in(app, &guest, what).await {
        return refused(&why);
    }
    // What they set going goes with their access too.
    let agent = what
        .filter(|what| *what == "agent")
        .and_then(|_| support::agent_asked(path));
    // A socket outlives its request: it ends by this (routes/streams.rs).
    request.extensions_mut().insert(guest.clone());
    let answered = tokio::select! {
        response = answer(app, who, by_token, Some(&guest), request, next) => response,
        () = support::ended(Arc::clone(app), guest.clone()) => {
            return refuse(StatusCode::FORBIDDEN, "Access to this computer ended.");
        }
    };
    if let Some(agent) = agent.filter(|_| answered.status().is_success()) {
        support::left_for_later(app, &guest, Some(&agent));
    }
    if axum::body::HttpBody::size_hint(answered.body())
        .exact()
        .is_some_and(|bytes| bytes <= 256 * 1024)
    {
        return answered;
    }
    let app = Arc::clone(app);
    answered.map(|body| {
        axum::body::Body::from_stream(futures_util::StreamExt::take_until(
            body.into_data_stream(),
            Box::pin(support::ended(app, guest)),
        ))
    })
}

/// What a request let in gets.
async fn answer(
    app: &Arc<App>,
    who: Caller,
    by_token: bool,
    guest: Option<&crate::support::Guest>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path().to_owned();
    let method = request.method().clone();
    match (path.as_str(), method) {
        ("/remote/hello", Method::GET) => {
            let (kind, model) = hardware().await;
            answered(json!({
                "machine": crate::accounts::machine_id(),
                "name": app.machine,
                "build": current_build(),
                "persistent": host_on(app.store.home()).await,
                "person": app.accounts.email(),
                "kind": kind,
                "model": model,
            }))
        }
        ("/remote/session", Method::POST) => {
            if !by_token {
                return refuse(
                    StatusCode::UNAUTHORIZED,
                    "A session is made with the access token.",
                );
            }
            let mut bytes = [0_u8; 32];
            if getrandom::fill(&mut bytes).is_err() {
                return refuse(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "no randomness for a session",
                );
            }
            let id = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
            let now = now_ms();
            let lasts = guest.map_or(SESSION_MS, |_| crate::support::SESSION_MS);
            {
                let mut sessions = app.tunnel.sessions.lock();
                sessions.retain(|_, one| one.until > now);
                sessions.insert(
                    id.clone(),
                    Caller {
                        until: now + lasts,
                        expires: now + lasts,
                        ..who
                    },
                );
            }
            let seconds = lasts / 1000;
            let mut response = answered(json!({ "ok": true, "expires_in": seconds }));
            if let Ok(cookie) = HeaderValue::from_str(&format!(
                "{SESSION_COOKIE}={id}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={seconds}"
            )) {
                response.headers_mut().insert(header::SET_COOKIE, cookie);
            }
            response
        }
        ("/remote/diagnostics", Method::GET) => {
            if !who.admin {
                return refuse(StatusCode::FORBIDDEN, "Admins only.");
            }
            let text = crate::remote_actions::report_for_team(
                app,
                "Diagnostics asked for by an admin (edit remote diagnostics).",
            )
            .await;
            no_store(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response())
        }
        ("/remote/logs", Method::GET) => {
            if !who.admin {
                return refuse(StatusCode::FORBIDDEN, "Admins only.");
            }
            let query = request.uri().query().unwrap_or("").to_owned();
            logs(app, &query).await
        }
        ("/remote/admin", Method::POST) => {
            if !who.admin {
                return refuse(StatusCode::FORBIDDEN, "Admins only.");
            }
            let body = axum::body::to_bytes(request.into_body(), ADMIN_BODY).await;
            let body = body
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .and_then(|value| value.as_object().cloned());
            let Some(body) = body else {
                return refuse(StatusCode::BAD_REQUEST, "Send a JSON object.");
            };
            let by = who
                .name
                .clone()
                .or_else(|| who.email.clone())
                .unwrap_or_else(|| "Admin".to_owned());
            let action = body.get("do").and_then(Value::as_str).unwrap_or("");
            if let Some(guest) = guest {
                let what = crate::support::use_of_action(action);
                if let Err(why) = crate::support::let_in(app, guest, Some(what)).await {
                    return refuse(StatusCode::FORBIDDEN, why.words());
                }
                if action == "hold" || action == "update-when-idle" || body.contains_key("hold") {
                    crate::support::left_for_later(app, guest, None);
                }
            }
            admin(app, &by, &body).await
        }
        _ if path.starts_with("/remote/") => refuse(StatusCode::NOT_FOUND, "not found"),
        _ => {
            let mut response = next.run(request).await;
            crate::http::host::secure(response.headers_mut());
            response
        }
    }
}

/// A bot's request as the routes get it: only the fields a bot may send, and from afar, as the person's own would be.
/// None when it isn't a JSON object.
async fn bots_request(request: Request) -> Option<Request> {
    let (mut parts, body) = request.into_parts();
    let kept = axum::body::to_bytes(body, crate::bots::BODY)
        .await
        .ok()
        .and_then(|bytes| crate::bots::only_fields(&bytes))?;
    parts.headers.remove(header::CONTENT_LENGTH);
    parts
        .headers
        .insert("x-edit-from-afar", HeaderValue::from_static("1"));
    Some(Request::from_parts(parts, axum::body::Body::from(kept)))
}

async fn logs(app: &Arc<App>, query: &str) -> Response {
    let param =
        |name: &str| crate::http::host::query_param(query, name).filter(|value| !value.is_empty());
    let ms = param("since")
        .and_then(|since| crate::log_read::duration(&since))
        .unwrap_or(2 * 3_600_000);
    let limit = param("lines")
        .and_then(|lines| lines.parse::<usize>().ok())
        .filter(|lines| *lines > 0)
        .unwrap_or(200)
        .clamp(1, 2000);
    let asked = crate::log_read::LogQuery {
        from: now_ms().saturating_sub(ms),
        level: param("level"),
        area: param("area"),
        grep: param("grep"),
        job: param("job"),
        limit,
    };
    let home = app.store.home().to_path_buf();
    // Its lines, a job's story and what was left out, all as the team may read them.
    let picked = tokio::task::spawn_blocking(move || {
        crate::log_read::logs(&home, &asked)
            .map(|picked| diag::value_for_team(serde_json::to_value(picked).unwrap_or(Value::Null)))
    })
    .await;
    match picked {
        Ok(Ok(picked)) => answered(picked),
        Ok(Err(why)) => refuse(StatusCode::BAD_REQUEST, &why),
        Err(error) => refuse(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

const HOLD_GROUPS: [(&str, &[&str]); 3] = [
    ("agents", &["turn", "fix", "idea", "thumbnail"]),
    ("exports", &["export", "archive", "share", "full"]),
    ("imports", &["case", "drive", "footage", "script", "upload"]),
];
const ALL_HOLD_KINDS: [&str; 17] = [
    "export",
    "archive",
    "drive",
    "smooth",
    "watch",
    "upload",
    "map",
    "case",
    "full",
    "share",
    "fix",
    "turn",
    "idea",
    "thumbnail",
    "playback",
    "script",
    "footage",
];

/// The job kinds `names` asks to hold (groups, `all`, or kinds), or why one isn't work Edit can hold.
pub fn hold_kinds_of(names: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |kind: &str| {
        if !out.iter().any(|one| one == kind) {
            out.push(kind.to_owned());
        }
    };
    for raw in names
        .iter()
        .flat_map(|one| one.split(','))
        .map(|one| one.trim().to_lowercase())
        .filter(|one| !one.is_empty())
    {
        if raw == "all" {
            ALL_HOLD_KINDS.iter().for_each(|kind| add(kind));
        } else if let Some((_, kinds)) = HOLD_GROUPS.iter().find(|(group, _)| *group == raw) {
            kinds.iter().for_each(|kind| add(kind));
        } else if ALL_HOLD_KINDS.contains(&raw.as_str()) {
            add(&raw);
        } else {
            return Err(format!(
                "\"{raw}\" isn't work Edit can hold (agents, exports, imports, all, or a job kind)"
            ));
        }
    }
    Ok(out)
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|one| match one {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        })
        .collect()
}

fn hold_asked(app: &App, body: &Map<String, Value>) -> Result<(), String> {
    let asked = strings(body.get("hold"));
    if !asked.is_empty() {
        app.jobs.hold(&hold_kinds_of(&asked)?);
    }
    Ok(())
}

async fn admin(app: &Arc<App>, by: &str, body: &Map<String, Value>) -> Response {
    let action = body.get("do").and_then(Value::as_str).unwrap_or("");
    let tell = |text: &str| {
        app.store
            .events
            .emit_value(&json!({ "type": "remote-say", "by": by, "text": text }));
    };
    let ok = |detail: &str| answered(json!({ "ok": true, "detail": detail }));
    let text = |name: &str| {
        body.get(name)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_owned()
    };
    let done: Result<Response, String> = async {
        match action {
            "unstick" => {
                let detail = crate::remote_actions::unstick(app).await;
                tell(&format!("Unstuck: {detail}"));
                Ok(ok(&detail))
            }
            "resume" => {
                let target = text("project");
                if target.is_empty() {
                    return Ok(refuse(
                        StatusCode::BAD_REQUEST,
                        "resume needs project (project or script id)",
                    ));
                }
                let detail = crate::remote_actions::resume(app, &target).await?;
                tell(&format!("Resumed: {detail}"));
                Ok(ok(&detail))
            }
            "restart" => {
                hold_asked(app, body)?;
                if body.get("now") == Some(&Value::Bool(true)) {
                    tell("Restarting Edit now.");
                    diag::info("tunnel", &format!("admin {by}: restarting now"));
                    crate::update::restart_soon(
                        app,
                        Duration::from_millis(1_500),
                        "an admin asked for a restart now, from afar",
                    );
                    return Ok(ok("restarting in 1.5 s"));
                }
                let detail = crate::remote_actions::restart(app)?;
                tell("Restarting Edit.");
                Ok(ok(&detail))
            }
            "update" => {
                hold_asked(app, body)?;
                tell("Installing the latest Edit update.");
                diag::info("tunnel", &format!("admin {by}: installing update"));
                // An agent turn or a script's build under way is waited for before Edit starts again (#195), unless
                // the admin said now.
                let now = body.get("now") == Some(&Value::Bool(true));
                let waiting = crate::update::turns_running(app);
                crate::update::install(app, if now { crate::update::at_once() } else { None })
                    .await?;
                Ok(ok(&if now || waiting.is_empty() {
                    "update installed".to_owned()
                } else {
                    format!(
                        "update installed; Edit starts again on it once {} {} done",
                        waiting.join(" and "),
                        if waiting.len() == 1 { "is" } else { "are" }
                    )
                }))
            }
            "update-when-idle" => Ok(ok(&crate::remote_actions::update_when_idle(app)?)),
            "hold" => {
                let kinds = hold_kinds_of(&strings(body.get("what")))?;
                if kinds.is_empty() {
                    return Ok(refuse(
                        StatusCode::BAD_REQUEST,
                        "hold needs what (agents, exports, imports, all, or job kinds)",
                    ));
                }
                app.jobs.hold(&kinds);
                tell(&format!("Held {}", kinds.join(", ")));
                Ok(ok(&format!("holding {}", kinds.join(", "))))
            }
            "release" => {
                app.jobs.release().await;
                tell("Released held work.");
                Ok(ok("released held work"))
            }
            "say" => {
                let message = text("message");
                if message.is_empty() {
                    return Ok(refuse(StatusCode::BAD_REQUEST, "say needs message"));
                }
                tell(&message);
                Ok(ok("shown"))
            }
            "open" => {
                app.platform.window.focus();
                Ok(ok("opened"))
            }
            "sh" => {
                let command = body
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if command.trim().is_empty() {
                    return Ok(refuse(StatusCode::BAD_REQUEST, "sh needs command"));
                }
                let seconds = body.get("seconds").and_then(Value::as_f64).unwrap_or(60.0);
                diag::info("tunnel", &format!("admin {by}: ran a command"));
                let (code, output) = run_shell(command, seconds).await;
                Ok(answered(
                    json!({ "ok": code == Some(0), "code": code, "output": output }),
                ))
            }
            _ => Ok(refuse(
                StatusCode::BAD_REQUEST,
                &format!("unknown admin action \"{action}\""),
            )),
        }
    }
    .await;
    done.unwrap_or_else(|why| refuse(StatusCode::BAD_REQUEST, &why))
}

/// `sh -c command`, its output (stdout and stderr, 1 MB at most) scrubbed, killed after `seconds` (1–600), or once
/// nobody waits for it (the caller gone, or no longer let in).
async fn run_shell(command: String, seconds: f64) -> (Option<i32>, String) {
    struct Gone(Arc<AtomicBool>);
    impl Drop for Gone {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let limit = Duration::from_secs_f64(seconds.clamp(1.0, 600.0));
    let gone = Arc::new(AtomicBool::new(false));
    let _gone = Gone(Arc::clone(&gone));
    tokio::task::spawn_blocking(move || {
        let mut shell = Command::new("/bin/sh");
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut shell, 0);
        let spawned = shell
            .args(["-c", &command])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(error) => return (None, error.to_string()),
        };
        let take = |stream: Option<Box<dyn std::io::Read + Send>>| {
            std::thread::spawn(move || {
                let mut kept = Vec::new();
                if let Some(stream) = stream {
                    let _ = std::io::Read::read_to_end(
                        &mut std::io::Read::take(stream, 1_000_000),
                        &mut kept,
                    );
                }
                kept
            })
        };
        let out = take(child.stdout.take().map(|one| Box::new(one) as Box<_>));
        let err = take(child.stderr.take().map(|one| Box::new(one) as Box<_>));
        let began = std::time::Instant::now();
        let mut timed_out = false;
        let code = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.code(),
                Ok(None) if began.elapsed() >= limit || gone.load(Ordering::Acquire) => {
                    timed_out = true;
                    end_group(&mut child);
                    break None;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                Err(_) => break None,
            }
        };
        let mut bytes = out.join().unwrap_or_default();
        bytes.extend(err.join().unwrap_or_default());
        bytes.truncate(1_000_000);
        let text = diag::scrub(&String::from_utf8_lossy(&bytes));
        let text = if timed_out {
            format!("{text}\n[timed out after {} s]", limit.as_secs())
        } else {
            text
        };
        (code, text)
    })
    .await
    .unwrap_or((None, "the command's thread crashed".to_owned()))
}

/// The router the door serves: every route and the UI, behind the door instead of the loopback guard.
pub fn door_router(app: Arc<App>) -> Router {
    crate::routes::routes()
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&app),
            crate::folder_access::before_route,
        ))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&app),
            crate::routes::project_guard,
        ))
        .fallback(crate::http::assets::fallback)
        .layer(CatchPanicLayer::new())
        .layer(middleware::from_fn_with_state(Arc::clone(&app), door))
        .with_state(app)
}

/// The door's port: opened the first time it's asked for.
async fn open_door(app: &Arc<App>) -> Result<u16, String> {
    if let Some((port, _)) = app.tunnel.door.lock().as_ref() {
        return Ok(*port);
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|error| format!("opening the tunnel's door: {error}"))?;
    let port = listener
        .local_addr()
        .map_err(|error| error.to_string())?
        .port();
    let (closing, closed) = oneshot::channel::<()>();
    let router = door_router(Arc::clone(app));
    tokio::spawn(async move {
        let served = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = closed.await;
        })
        .await;
        if let Err(error) = served {
            diag::warn("tunnel", &format!("the door stopped: {error}"));
        }
    });
    diag::info("tunnel", &format!("the door listens on 127.0.0.1:{port}"));
    let mut door = app.tunnel.door.lock();
    if let Some((port, _)) = door.as_ref() {
        // Opened by another look meanwhile: that one stands, this one closes.
        let _ = closing.send(());
        return Ok(*port);
    }
    *door = Some((port, closing));
    Ok(port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recycled_pid_or_a_command_mentioning_cloudflared_is_not_our_tunnel() {
        let program = Path::new("/a b/cloudflared-1.2.3");
        let line = "Wed Dec 16 11:12:13 2026 /a b/cloudflared-1.2.3 tunnel --no-autoupdate --metrics 127.0.0.1:1234 --loglevel warn run";
        let first = tunnel_identity(line, program, 1234);
        assert!(first.is_some());
        assert_ne!(
            first,
            tunnel_identity(&line.replace("11:12", "11:13"), program, 1234)
        );
        assert!(tunnel_identity(line, program, 5678).is_none());
        assert!(
            tunnel_identity(&line.replace("2026 ", "2026 /bin/echo "), program, 1234).is_none()
        );
    }

    #[test]
    fn ranks_prod_then_dev_then_others() {
        let user = Path::new("/u");
        let default = Path::new("/u/.edit");
        assert_eq!(rank_of(Path::new("/u/.edit"), default, user), 2);
        assert_eq!(rank_of(Path::new("/u/.edit-dev"), default, user), 1);
        assert_eq!(rank_of(Path::new("/tmp/x"), default, user), 0);
    }

    #[test]
    fn hold_groups_expand() {
        assert_eq!(
            hold_kinds_of(&["exports".to_owned()]).ok(),
            Some(vec![
                "export".to_owned(),
                "archive".to_owned(),
                "share".to_owned(),
                "full".to_owned()
            ])
        );
        assert!(hold_kinds_of(&["nope".to_owned()]).is_err());
        assert_eq!(
            hold_kinds_of(&["all".to_owned()]).map(|all| all.len()),
            Ok(17)
        );
    }

    #[test]
    fn cookies_are_found_by_name() {
        assert_eq!(
            cookie_of(Some("a=1; edit_remote=xyz; b=2"), SESSION_COOKIE).as_deref(),
            Some("xyz")
        );
        assert_eq!(cookie_of(Some("a=1"), SESSION_COOKIE), None);
    }
}
