//! Signing in to Edit with the team's accounts (accounts.ts), so the relay
//! answers a person, not a token every copy of Edit carries.
//!
//! As RFC 8252 has native apps do it: the authorization code with PKCE
//! (S256) and `state`, the browser sent to `/app/authorize`, and the code
//! back on this server's own loopback address
//! (`http://127.0.0.1:<port>/callback`), exchanged at `/app/token`. The
//! refresh token lives in the Keychain or the home's private file
//! (keychain.rs); the access token (a JWT) only in memory, renewed quietly
//! five minutes before it runs out (and asked for again in its last half
//! minute, `RENEW_BEFORE_MS`). Refresh tokens rotate on every use, so one
//! renewal runs at a time, in this process (`renew_gate`) and across
//! processes sharing a home (`<home>/.sign-in.lock`): a server just
//! restarted and a dying one never spend the same token. Signing out
//! revokes the refresh token there and forgets it here.
//!
//! Each sign-in names this machine (`machine_id`): kicking the machine from
//! the farm ends it, so its next renewal is refused (`invalid_grant`, after
//! one more try: signed out, said once).
//!
//! A browserless Edit (headless, or reached over Tailscale) signs in with
//! RFC 8628's device code instead (`POST /api/account/device`); either flow
//! may finish the sign-in. When a kept session's renewal fails for a passing
//! reason it's still a session, but the status says renewing has failed,
//! since when and why, and the first failure raises a notice. The retries:
//! three 15 s apart (inside the minute the site still takes a token it has
//! just rotated), then once a minute; a Retry-After the site gives is waited
//! instead. Asks that come while a failed renewal's retry isn't due wait for
//! that retry, never asking the site themselves.
//!
//! Every change of session is told (`subscribe`): "signed-in" where there
//! was no good token, "renewed" for a routine renewal, "signed-out". Only
//! "signed-in" wakes the jobs that wait on a sign-in.
//!
//! Whether the accounts site answers (its JWKS) is looked at by itself: at start, every few seconds while it
//! can't be reached (3 s, doubling to 30 s), then every ten minutes once it answers, and at once when the page
//! asks (`POST /api/account/check`: the browser saw the network come back). Until a look has answered it's
//! unknown, and the sign-in screen claims nothing (a Mac that opened Edit offline kept "Can't reach
//! accounts.spheceo.com" for up to ten minutes after it was back, Dec 16). One look runs at a time; a look
//! asked while one is under way takes its answer. A change is told to the page (an `account` event). A home in
//! the temporary folders (tests, smoke runs, the M4's test copies) never looks on its own, only when asked.
//!
//! Nothing here ever logs or prints a token.

use crate::checked_work as blocking;
use crate::fields::Fields as _;
pub mod who;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use edit_core::Creator;
use parking_lot::{Mutex, RwLock};
use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, watch, Notify};

use crate::events::Events;
use crate::files::now_ms;
use crate::kinds::Signed;
use crate::service::{self, ServiceError};
use crate::{diag, keychain};

pub const DEFAULT_ACCOUNTS: &str = "https://accounts.spheceo.com";
const CLIENT: &str = "edit";
const SERVICE: &str = "the accounts site";
/// Renewed this long before it runs out.
const EARLY_MS: u64 = 5 * 60_000;
/// A sign-in started and never finished is forgotten after this.
const PENDING_MS: u64 = 30 * 60_000;
/// A renewal is asked for this long before the token runs out (the relay allows 60 s of skew).
pub const RENEW_BEFORE_MS: u64 = 30_000;
/// At a wake, the sign-in is renewed only with less than this left.
pub const WAKE_RENEW_UNDER_MS: u64 = 5 * 60_000;
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// Who's signed in.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Person {
    /// The account's id (the token's `sub`).
    pub sub: String,
    pub email: String,
    pub name: String,
    pub image: Option<String>,
}

/// What changed (accounts.ts `SessionChange`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionChange {
    /// A sign-in where there was no good token.
    SignedIn,
    /// A routine renewal while the old token was still good.
    Renewed,
    SignedOut,
}

/// Personal streams can survive a token renewal. A missed sign-out
/// invalidates the old grants too. Only channel closure ends the watcher.
pub(crate) async fn session_changed(changes: &mut broadcast::Receiver<SessionChange>) -> bool {
    loop {
        match changes.recv().await {
            Ok(SessionChange::Renewed) => {}
            Err(broadcast::error::RecvError::Closed) => return false,
            Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => return true,
        }
    }
}

/// Where this server signs in, and how it's started (tests point these at their own mocks).
#[derive(Clone, Debug)]
pub struct Settings {
    /// The accounts site, without a trailing slash (`EDIT_ACCOUNTS_URL`).
    pub url: String,
    /// `EDIT_RELAY_TOKEN`: tests and local relays work without signing in.
    pub relay_token: Option<String>,
    /// Whether starting a sign-in opens this computer's browser (`EDIT_NO_BROWSER=1`: never).
    pub open_browser: bool,
    /// Whether a notice also shows on this computer's desktop.
    pub desktop_notices: bool,
}

impl Settings {
    pub fn from_env() -> Self {
        let relay_token = std::env::var("EDIT_RELAY_TOKEN")
            .ok()
            .filter(|token| !token.is_empty());
        Self {
            url: std::env::var("EDIT_ACCOUNTS_URL")
                .ok()
                .filter(|url| !url.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_ACCOUNTS.to_owned())
                .trim_end_matches('/')
                .to_owned(),
            relay_token,
            open_browser: std::env::var("EDIT_NO_BROWSER").as_deref() != Ok("1"),
            desktop_notices: true,
        }
    }
}

/// How long things take (tests make them short).
#[derive(Clone, Debug)]
pub struct Timing {
    /// One call to the accounts site.
    pub accounts: Duration,
    /// The pause before an `invalid_grant` is tried once more.
    pub invalid_grant: Duration,
    /// How long a renewal waits for another process's.
    pub lock_wait: Duration,
    /// A lock older than this is a dead server's.
    pub lock_stale: Duration,
    /// How long a call waits for a renewal under way before it goes as it is.
    pub token_wait: Duration,
    /// How much longer each device poll waits after `slow_down`.
    pub slow_down: Duration,
    /// After a failed renewal: `first_tries` tries `first` apart, then every `then`.
    pub first: Duration,
    pub first_tries: u32,
    pub then: Duration,
    /// While the accounts site can't be reached it's looked at again after `unreachable_first`, each wait doubled up
    /// to `unreachable_most`; once it answers, every `reachable_every`.
    pub unreachable_first: Duration,
    pub unreachable_most: Duration,
    pub reachable_every: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            accounts: Duration::from_secs(20),
            invalid_grant: Duration::from_millis(1_500),
            lock_wait: Duration::from_secs(20),
            lock_stale: Duration::from_secs(30),
            token_wait: Duration::from_secs(10),
            slow_down: Duration::from_secs(5),
            first: Duration::from_secs(15),
            first_tries: 3,
            then: Duration::from_secs(60),
            unreachable_first: Duration::from_secs(3),
            unreachable_most: Duration::from_secs(30),
            reachable_every: Duration::from_secs(10 * 60),
        }
    }
}

/// Whether `origin` is Edit's secure address on the owner's tailnet, which the accounts site sends a sign-in back to
/// (its `EDIT_REDIRECTS`; the page's `googleComesBack`). Anybody can have a ts.net name, so only this tailnet's.
pub fn tailnet_page(origin: &str) -> bool {
    reqwest::Url::parse(origin).is_ok_and(|url| {
        url.scheme() == "https"
            && url.origin().ascii_serialization() == origin
            && url
                .host_str()
                .and_then(|host| host.strip_suffix(".tail863066.ts.net"))
                .is_some_and(|machine| !machine.is_empty() && !machine.contains('.'))
    })
}

/// A sign-in in progress: its state, PKCE verifier and redirect.
#[derive(Clone)]
struct Pending {
    state: String,
    verifier: String,
    redirect: String,
    at: u64,
}

/// A device sign-in in progress (RFC 8628): what the person types or opens, and when it runs out.
#[derive(Clone, Debug)]
pub struct Device {
    pub user_code: String,
    pub uri: String,
    pub complete: Option<String>,
    pub expires: u64,
    pub via: String,
    id: u64,
}

#[derive(Default)]
struct State {
    access: Option<String>,
    /// When the access token runs out (ms).
    expires: u64,
    person: Option<Person>,
    perms: Vec<String>,
    admin: bool,
    /// A refresh token was found kept (or one was just taken): a session, even while its access token is renewed.
    kept: bool,
    pending: Option<Pending>,
    device: Option<Device>,
    /// Why the last sign-in or renewal failed, for the UI.
    problem: Option<String>,
    /// Until the kept sign-in is restored at start, this Edit doesn't know whether it's signed in.
    restoring: bool,
    /// Whether the accounts site answers (its JWKS): `None` until a look has answered.
    available: Option<bool>,
    renewing: bool,
    /// The last renewal failed for a reason that passes and none has worked since.
    lapsed: bool,
    lapsed_since: u64,
    /// While `lapsed`: when the failed renewal is tried again.
    retry_at: u64,
    /// Failed renewals since the last that worked (the retry schedule's step).
    failures: u32,
    /// When the renewer renews without being asked.
    due: Option<u64>,
    /// The token the relay last refused: a token after it comes where there was none good.
    refused_token: Option<String>,
    last_refused: u64,
    last_tokenless: u64,
}

/// What one POST to the accounts site answered.
struct Posted {
    status: u16,
    /// Its body as an object (empty when it isn't JSON, as an error page).
    value: Map<String, Value>,
    retry_after: Option<u64>,
}

impl Posted {
    fn text(&self, name: &str) -> Option<&str> {
        self.value.string(name)
    }

    fn number(&self, name: &str) -> Option<f64> {
        self.value.number(name)
    }

    /// "the accounts site answered 503 (temporarily_unavailable)".
    fn said(&self) -> String {
        match self.text("error") {
            Some(error) => format!("the accounts site answered {} ({error})", self.status),
            None => format!("the accounts site answered {}", self.status),
        }
    }
}

enum Renewed {
    Renewed,
    SignedOut,
}

/// Why a renewal didn't work.
enum RenewError {
    /// The site ended the sign-in (`invalid_grant`): the only answer that signs out here.
    Ended {
        message: String,
        token: String,
        /// Its person was removed from the team: this Edit clears the team's files it keeps (offboard.rs).
        removed: Option<crate::offboard::Order>,
    },
    /// The site answered, but not with tokens (its per-minute limit, a 5xx).
    SaidLater {
        retry_after: Option<u64>,
        message: String,
    },
    /// The site couldn't be reached, the Keychain read or written, or the answer had no tokens.
    Failed(String),
}

impl RenewError {
    fn message(&self) -> &str {
        match self {
            Self::Ended { message, .. }
            | Self::SaidLater { message, .. }
            | Self::Failed(message) => message,
        }
    }
}

/// Work run before signing out, while the token still works (the cloud's locks let go).
pub type BeforeSignOut =
    Arc<dyn Fn() -> futures_util::future::BoxFuture<'static, Result<(), String>> + Send + Sync>;

/// The renewal trouble the status shows while a kept sign-in can't be renewed.
#[derive(Clone, Debug, Serialize)]
pub struct Trouble {
    pub why: String,
    pub since_ms: u64,
    pub retry_in_s: u64,
    pub waits: bool,
    pub words: String,
}

#[derive(Serialize)]
struct DeviceShown {
    user_code: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    expires_in: u64,
}

/// What the UI shows (`GET /api/account`), field for field.
#[derive(Serialize)]
pub struct Status {
    signed_in: bool,
    restoring: bool,
    /// Whether the accounts site answers: `null` until a look has answered (nothing is claimed then).
    available: Option<bool>,
    person: Option<Person>,
    perms: Vec<String>,
    admin: bool,
    signing_in: bool,
    device: Option<DeviceShown>,
    problem: Option<String>,
    renewal: Option<Trouble>,
    accounts: String,
    required: bool,
}

/// The sign-in of one Edit home.
pub struct Accounts {
    home: PathBuf,
    http: reqwest::Client,
    settings: RwLock<Settings>,
    timing: RwLock<Timing>,
    state: Mutex<State>,
    /// The page's events (`account`, `notice`).
    events: Events,
    /// Who's signed in, as the store reads it.
    signed: Signed,
    changes: broadcast::Sender<SessionChange>,
    /// One renewal at a time; `attempts` counts those made, `attempted` tells each as it's answered.
    renew_gate: tokio::sync::Mutex<()>,
    attempts: AtomicU64,
    attempted: Notify,
    /// One look at the accounts site at a time; `looks` counts those answered.
    look_gate: tokio::sync::Mutex<()>,
    looks: AtomicU64,
    /// Wakes the renewer: a new token, or when it's due changed.
    wake: Arc<Notify>,
    renewer: AtomicBool,
    /// False while the kept sign-in is being restored at start.
    restored: watch::Sender<bool>,
    /// Runs once a sign-in here has ended, however it did.
    when_ended: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    kept_who: Mutex<Option<who::Kept>>,
    before_sign_out: Mutex<Option<BeforeSignOut>>,
    /// Headless `edit serve`: a device code is printed on the terminal until someone signs in.
    headless: AtomicBool,
    devices: AtomicU64,
    /// True while a device sign-in is being polled.
    polling: watch::Sender<bool>,
    /// Notices said lately, by key: one a key every ten minutes.
    noticed: Mutex<Vec<(String, u64)>>,
}

/// `Edit/<build> (Linux)`, or `(macOS; edit serve)` for a device sign-in: what admins and the approval page show.
fn user_agent(via: &str) -> String {
    let system = if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else {
        std::env::consts::OS
    };
    let build = crate::config::current_build().trim_start_matches('v');
    if via.is_empty() {
        format!("Edit/{build} ({system})")
    } else {
        format!("Edit/{build} ({system}; {via})")
    }
}

/// `bytes` as base64url without padding.
pub fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len() * 4 / 3 + 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk.first().copied().unwrap_or(0),
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        let take = chunk.len() + 1;
        for at in 0..take {
            let index = usize::try_from((n >> (18 - 6 * at)) & 63).unwrap_or(0);
            out.push(char::from(ALPHABET.get(index).copied().unwrap_or(b'A')));
        }
    }
    out
}

/// base64url (or base64) text as bytes; `None` when it isn't.
pub fn unbase64url(text: &str) -> Option<Vec<u8>> {
    let mut bits: u32 = 0;
    let mut count = 0;
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push(u8::try_from((bits >> count) & 0xff).unwrap_or(0));
        }
    }
    Some(out)
}

/// The access token's claims, read (not verified: the relay does that) for who and what.
pub fn claims(token: &str) -> Map<String, Value> {
    token
        .split('.')
        .nth(1)
        .and_then(unbase64url)
        .and_then(|bytes| serde_json::from_slice::<Map<String, Value>>(&bytes).ok())
        .unwrap_or_default()
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0_u8; N];
    if getrandom::fill(&mut bytes).is_err() {
        // No randomness from the system: the time and the process, mixed (never a sign-in to rely on).
        let seed = Sha256::digest(format!("{}:{}", now_ms(), std::process::id()).as_bytes());
        for (byte, from) in bytes.iter_mut().zip(seed.iter().cycle()) {
            *byte = *from;
        }
    }
    bytes
}

/// This machine's id as the accounts site keeps it on a sign-in (machine.ts `id`).
pub fn machine_id() -> String {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        let hardware = hardware_id();
        let digest = Sha256::digest(format!("spheceo-machine:{hardware}").as_bytes());
        let hex: String = crate::ids::hex(&digest);
        hex.get(..24).unwrap_or(&hex).to_owned()
    })
    .clone()
}

fn hardware_id() -> String {
    if cfg!(target_os = "macos") {
        let found = std::process::Command::new("ioreg")
            .args(["-rd1", "-c", "IOPlatformExpertDevice"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output();
        if let Ok(found) = found {
            let text = String::from_utf8_lossy(&found.stdout);
            let uuid = text
                .lines()
                .find(|line| line.contains("\"IOPlatformUUID\""))
                .and_then(|line| line.split('=').nth(1))
                .map(|value| value.trim().trim_matches('"').to_owned())
                .filter(|value| !value.is_empty());
            if let Some(uuid) = uuid {
                return uuid;
            }
        }
    }
    if let Ok(machine) = std::fs::read_to_string("/etc/machine-id") {
        let machine = machine.trim();
        if !machine.is_empty() {
            return machine.to_owned();
        }
    }
    crate::config::machine_name().unwrap_or_else(|| "unknown".to_owned())
}

fn escape(text: &str) -> String {
    text.chars()
        .map(|char| match char {
            '<' => "&lt;".to_owned(),
            '>' => "&gt;".to_owned(),
            '&' => "&amp;".to_owned(),
            '"' => "&quot;".to_owned(),
            other => other.to_string(),
        })
        .collect()
}

/// The page the browser lands on after signing in: in Edit's look, the one-use code taken out of the address bar
/// at once, an "Open Edit" button, and with Edit's window open a try at closing the tab.
pub fn callback_page(ok: bool, title: &str, message: &str, window_open: bool) -> String {
    let close = ok && window_open;
    let dot = if ok { "#7fd18b" } else { "#f5a05a" };
    let title = escape(title);
    let message = escape(message);
    let closing = if close {
        "<script>setTimeout(() => window.close(), 1200);</script>"
    } else {
        ""
    };
    format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>{title}</title>
<script>history.replaceState(null, "", "/callback");</script>
<style>
:root{{color-scheme:dark}}
body{{margin:0;height:100vh;display:grid;place-items:center;background:#0b0b0b;color:#ededed;font:14px/1.5 "Inter",ui-sans-serif,-apple-system,system-ui,sans-serif;-webkit-font-smoothing:antialiased}}
main{{width:min(380px,calc(100vw - 48px));padding:28px;border:1px solid #242424;border-radius:14px;background:#111111;text-align:left}}
.mark{{display:flex;align-items:center;gap:10px;font-size:17px;font-weight:600}}
.dot{{width:8px;height:8px;border-radius:50%;background:{dot}}}
p{{margin:10px 0 0;color:#969696}}
a{{display:inline-flex;margin-top:22px;height:34px;padding:0 12px;align-items:center;border-radius:8px;background:#ff0033;color:#fff;font-weight:500;text-decoration:none}}
a:hover{{background:#ff2a55}}
</style></head><body><main>
<div class="mark"><span class="dot"></span>{title}</div>
<p>{message}</p>
<a href="/">Open Edit</a>
</main>{closing}</body></html>"#
    )
}

/// Whether process `pid` is still alive (`EPERM`: alive under another user).
fn pid_alive(pid: i64) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        if pid <= 0 {
            return false;
        }
        // SAFETY: signal 0 only asks whether the process exists.
        if unsafe { libc::kill(pid, 0) } == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        pid > 0
    }
}

/// What trying to take `<home>/.sign-in.lock` found.
enum LockTry {
    Taken,
    Held,
    /// A dead or hung server's: removed, to be taken again.
    Broken,
    /// It can't be made (a read-only home): renewals go on without it.
    Unusable,
}

fn try_lock(home: &Path, tag: &str, stale_ms: u64) -> LockTry {
    use std::io::Write;
    let path = home.join(".sign-in.lock");
    if std::fs::create_dir_all(home).is_err() {
        return LockTry::Unusable;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(&path) {
        Ok(mut file) => {
            let mark = json!({ "pid": std::process::id(), "at": now_ms(), "tag": tag });
            let _ = file.write_all(mark.to_string().as_bytes());
            LockTry::Taken
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let held = crate::files::optional_json::<Value>(&path);
            let stale = held.as_ref().is_none_or(|held| {
                let age = held
                    .unsigned("at")
                    .map_or(u64::MAX, |at| now_ms().saturating_sub(at));
                let pid = held.signed("pid");
                let dead =
                    pid.is_some_and(|pid| pid != i64::from(std::process::id()) && !pid_alive(pid));
                dead || age > stale_ms
            });
            if stale {
                let _ = std::fs::remove_file(&path);
                LockTry::Broken
            } else {
                LockTry::Held
            }
        }
        Err(_) => LockTry::Unusable,
    }
}

fn release_lock(home: &Path, tag: &str) {
    let path = home.join(".sign-in.lock");
    let ours = crate::files::optional_json::<Value>(&path)
        .is_some_and(|held| held.string("tag") == Some(tag));
    if ours {
        let _ = std::fs::remove_file(&path);
    }
}

impl Accounts {
    pub fn new(home: &Path, events: Events, signed: Signed) -> Self {
        let http = reqwest::Client::builder()
            // A connection of its own each time: renewals are an hour apart, and a kept one may be dead after a sleep.
            .pool_max_idle_per_host(0)
            .connect_timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_default();
        let me = Self {
            home: home.to_path_buf(),
            http,
            settings: RwLock::new(Settings::from_env()),
            timing: RwLock::new(Timing::default()),
            state: Mutex::new(State {
                restoring: true,
                ..State::default()
            }),
            events,
            signed,
            changes: broadcast::channel(64).0,
            renew_gate: tokio::sync::Mutex::new(()),
            attempts: AtomicU64::new(0),
            attempted: Notify::new(),
            look_gate: tokio::sync::Mutex::new(()),
            looks: AtomicU64::new(0),
            wake: Arc::new(Notify::new()),
            renewer: AtomicBool::new(false),
            restored: watch::channel(true).0,
            when_ended: Mutex::new(None),
            kept_who: Mutex::new(who::read(home)),
            before_sign_out: Mutex::new(None),
            headless: AtomicBool::new(false),
            devices: AtomicU64::new(0),
            polling: watch::channel(false).0,
            noticed: Mutex::new(Vec::new()),
        };
        // The lists answered before the sign-in is restored are its person's alone too.
        me.publish_signed();
        me
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn settings(&self) -> Settings {
        self.settings.read().clone()
    }

    /// Changes where this server signs in (tests, a local accounts site).
    pub fn configure(&self, change: impl FnOnce(&mut Settings)) {
        let mut settings = self.settings.write();
        change(&mut settings);
        settings.url = settings.url.trim_end_matches('/').to_owned();
    }

    pub fn timing(&self) -> Timing {
        self.timing.read().clone()
    }

    /// Changes how long things take (tests).
    pub fn set_timing(&self, change: impl FnOnce(&mut Timing)) {
        change(&mut self.timing.write());
    }

    /// The accounts site's base URL.
    pub fn url(&self) -> String {
        self.settings.read().url.clone()
    }

    /// `EDIT_RELAY_TOKEN`, when set: for tests and local relays (the team's relay takes only people).
    pub fn relay_token(&self) -> Option<String> {
        self.settings.read().relay_token.clone()
    }

    /// Every change of session from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<SessionChange> {
        self.changes.subscribe()
    }

    fn changed(&self, what: SessionChange) {
        let _ = self.changes.send(what);
    }

    /// Whether this Edit has a sign-in (signed in, or a kept one being renewed): the cloud is on.
    pub fn has_session(&self) -> bool {
        let state = self.state.lock();
        state.access.is_some() || state.kept
    }

    /// Whether the person signed in now is an admin: never one only shown from the last run (`seen`).
    pub fn is_admin(&self) -> bool {
        self.has_session() && self.state.lock().admin
    }

    /// Who's signed in, as a new project records its creator; `None` signed out.
    pub fn creator(&self) -> Option<Creator> {
        creator_of(self.state.lock().person.as_ref())
    }

    /// The signed-in person's email; `None` signed out.
    pub fn email(&self) -> Option<String> {
        self.state
            .lock()
            .person
            .as_ref()
            .map(|person| person.email.clone())
            .filter(|email| !email.is_empty())
    }

    /// Why the last sign-in or renewal failed, if it did.
    pub fn problem(&self) -> Option<String> {
        self.state.lock().problem.clone()
    }

    /// Whose this Edit is (accounts/who.rs), known from the start of a run.
    pub fn who(&self) -> who::Who {
        if self.settings.read().relay_token.is_some() {
            return who::Who::Unknown;
        }
        if let Some(sub) = self
            .person()
            .map(|person| person.sub)
            .filter(|sub| !sub.is_empty())
        {
            return who::Who::Person(sub);
        }
        match &*self.kept_who.lock() {
            Some(who::Kept { sub: Some(sub), .. }) => who::Who::Person(sub.clone()),
            Some(who::Kept { last: Some(_), .. }) => who::Who::Nobody,
            _ => who::Who::Unknown,
        }
    }

    /// Who's signed in and what they may do: while the token kept is still being renewed (Edit's start, or no network
    /// yet), as they were when Edit last ran. The page opens on their work at once, and nothing leaves this computer
    /// for them before the renewal (`token_when_ready`).
    fn seen(&self) -> Option<who::Shown> {
        let last = self
            .kept_who
            .lock()
            .as_ref()
            .and_then(|kept| kept.shown.clone());
        let state = self.state.lock();
        match &state.person {
            Some(person) => Some(who::Shown {
                person: person.clone(),
                perms: state.perms.clone(),
                admin: state.admin,
            }),
            None => last.filter(|_| state.kept || state.restoring),
        }
    }

    fn keep_who(&self, sub: Option<&str>, shown: Option<who::Shown>) {
        match who::keep(&self.home, sub, shown) {
            Ok(kept) => *self.kept_who.lock() = Some(kept),
            Err(error) => diag::warn!("accounts", "keeping who's signed in: {error}"),
        }
    }

    /// Sets what runs once a sign-in here has ended: signed out, or ended by the accounts site.
    pub fn when_ended(&self, work: Arc<dyn Fn() + Send + Sync>) {
        *self.when_ended.lock() = Some(work);
    }

    /// Whether Edit starts over once this sign-in ends.
    pub fn starts_over(&self) -> bool {
        self.when_ended.lock().is_some()
    }

    fn ended(&self) {
        let work = self.when_ended.lock().clone();
        if let Some(work) = work {
            work();
        }
    }

    pub fn person(&self) -> Option<Person> {
        self.state.lock().person.clone()
    }

    /// The signed-in person's access token until it has really run out, else `None`. In its last half minute it's
    /// still given (the relay allows 60 s of skew) and a renewal is asked for beside it.
    pub fn access_token(self: &Arc<Self>) -> Option<String> {
        let now = now_ms();
        let (access, ask) = {
            let state = self.state.lock();
            let access = state.access.clone()?;
            let ask = now + RENEW_BEFORE_MS >= state.expires && !state.renewing;
            ((now < state.expires).then_some(access), ask)
        };
        if ask {
            self.renew_soon();
        }
        access
    }

    /// How long the access token held has left, in ms (0 when there's none, or it has run out).
    pub fn token_left_ms(&self) -> u64 {
        let state = self.state.lock();
        if state.access.is_none() {
            return 0;
        }
        state.expires.saturating_sub(now_ms())
    }

    /// Asks for a renewal in the background, where there's a runtime to run it on.
    fn renew_soon(self: &Arc<Self>) {
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let me = Arc::clone(self);
            runtime.spawn(async move { me.renew().await });
        }
    }

    /// What the UI shows: who's signed in (or not), what they may use, and why a sign-in failed.
    pub fn status(&self) -> Status {
        let now = now_ms();
        let trouble = self.renewal_trouble();
        let (person, perms, admin) = self.seen().map_or_else(Default::default, |seen| {
            (Some(seen.person), seen.perms, seen.admin)
        });
        let settings = self.settings.read();
        let state = self.state.lock();
        Status {
            signed_in: (state.person.is_some() && state.access.is_some())
                || state.kept
                || (state.restoring && person.is_some()),
            restoring: state.restoring,
            available: if state.person.is_some() {
                Some(true)
            } else {
                state.available
            },
            person,
            perms,
            admin,
            signing_in: state
                .pending
                .as_ref()
                .is_some_and(|pending| now.saturating_sub(pending.at) < PENDING_MS)
                || state.device.is_some(),
            device: state.device.as_ref().map(|device| DeviceShown {
                user_code: device.user_code.clone(),
                verification_uri: device.uri.clone(),
                verification_uri_complete: device.complete.clone(),
                expires_in: (device.expires.saturating_sub(now) + 500) / 1000,
            }),
            problem: state.problem.clone(),
            renewal: trouble,
            accounts: settings.url.clone(),
            required: settings.relay_token.is_none(),
        }
    }

    /// The status as JSON.
    pub fn status_json(&self) -> Value {
        serde_json::to_value(self.status()).unwrap_or(Value::Null)
    }

    /// Tells every open page the account as it is now (an `account` event).
    pub fn announce(&self) {
        self.events
            .emit_value(json!({ "type": "account", "account": self.status_json() }));
    }

    /// A notice for the person, said once in ten minutes a key: on the page, and on this computer's desktop.
    fn notice(&self, key: &str, title: &str, body: &str) {
        let now = now_ms();
        {
            let mut noticed = self.noticed.lock();
            noticed.retain(|(_, at)| now.saturating_sub(*at) < 10 * 60_000);
            if noticed.iter().any(|(one, _)| one == key) {
                return;
            }
            noticed.push((key.to_owned(), now));
        }
        self.events.emit_value(json!({
            "type": "notice",
            "how": "toast",
            "notice": { "key": key, "title": title, "body": body, "path": "/" },
        }));
        if self.settings.read().desktop_notices {
            crate::events::notify(title, body);
        }
    }

    /// Why the sign-in can't be had right now, as calls held for it say.
    pub fn renewal_words(&self) -> String {
        let state = self.state.lock();
        match (&state.problem, state.lapsed) {
            (Some(problem), true) => format!(
                "Edit's sign-in couldn't be renewed ({})",
                problem
                    .strip_prefix("Couldn't renew the sign-in: ")
                    .unwrap_or(problem)
            ),
            _ => "the sign-in is being renewed".to_owned(),
        }
    }

    /// While the sign-in is kept but renewing it keeps failing: why, when it's asked again, and whether cloud work
    /// waits on it now (the token held has run out) or still goes on the one held.
    pub fn renewal_trouble(&self) -> Option<Trouble> {
        let now = now_ms();
        let state = self.state.lock();
        if !state.kept || !state.lapsed {
            return None;
        }
        let problem = state.problem.as_deref()?;
        let why = problem
            .strip_prefix("Couldn't renew the sign-in: ")
            .unwrap_or(problem)
            .to_owned();
        let since_ms = if state.lapsed_since == 0 {
            now
        } else {
            state.lapsed_since
        };
        let since: String = diag::stamp(since_ms).chars().take(16).collect();
        let retry_in_s = (state.retry_at.saturating_sub(now) + 500) / 1000;
        let left = if state.access.is_some() {
            state.expires.saturating_sub(now)
        } else {
            0
        };
        let waits = left == 0;
        let again = if retry_in_s > 0 {
            format!("asked again in {retry_in_s} s")
        } else {
            "being asked again now".to_owned()
        };
        let words = if waits {
            format!("renewing the sign-in has failed since {since} ({why}): cloud work waits for it; {again}")
        } else {
            format!(
                "renewing the sign-in has failed since {since} ({why}); {again}; cloud work goes on until the one held runs out in {} min",
                ((left + 30_000) / 60_000).max(1)
            )
        };
        Some(Trouble {
            why,
            since_ms,
            retry_in_s,
            waits,
            words,
        })
    }

    /// Whether the sign-in is kept but its token can't be had right now: being renewed, run out and not yet
    /// renewed, or a renewal that failed for a reason that passes. A call refused "Sign in to Edit" (401) then is
    /// that moment's, not the person signed out.
    pub fn renewal_under_way(&self) -> bool {
        let state = self.state.lock();
        if !state.kept {
            return false;
        }
        state.renewing
            || state.lapsed
            || state.access.is_none()
            || now_ms() + RENEW_BEFORE_MS >= state.expires
    }

    // ── The accounts site ──

    /// One POST to the accounts site, JSON both ways, within its time: a 200 that isn't its answer is `Invalid`;
    /// an error page that isn't JSON reads as an empty answer with its status.
    async fn post(&self, path: &str, body: &Value, via: &str) -> Result<Posted, ServiceError> {
        let url = format!("{}{path}", self.url());
        let mut headers = HeaderMap::new();
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        headers.insert("accept", HeaderValue::from_static("application/json"));
        if let Ok(agent) = HeaderValue::from_str(&user_agent(via)) {
            headers.insert("user-agent", agent);
        }
        let timeout = self.timing.read().accounts;
        let answer = service::request(
            &self.http,
            SERVICE,
            Method::POST,
            &url,
            headers,
            Some(body.to_string().into_bytes()),
            timeout,
        )
        .await?;
        let value = match serde_json::from_slice::<Value>(&answer.body) {
            Ok(Value::Object(value)) => value,
            _ if answer.status == 200 => {
                return Err(ServiceError::invalid(
                    SERVICE,
                    "the accounts site's answer wasn't JSON",
                ))
            }
            _ => Map::new(),
        };
        Ok(Posted {
            status: answer.status,
            value,
            retry_after: answer.retry_after_ms(),
        })
    }

    /// Takes a token answer: the access token in memory, the new refresh token kept (before it's used: a rotated
    /// token lost here would sign the person out).
    async fn take(self: &Arc<Self>, value: &Map<String, Value>) -> Result<(), String> {
        let (Some(access), Some(refresh)) =
            (value.string("access_token"), value.string("refresh_token"))
        else {
            return Err("the accounts site's answer had no tokens".to_owned());
        };
        let seconds = value
            .number("expires_in")
            .filter(|seconds| *seconds > 0.0)
            .unwrap_or(3600.0);
        let home = self.home.clone();
        let kept = refresh.to_owned();
        blocking(move || keychain::set(&home, &kept)).await??;
        let found = claims(access);
        let text = |name: &str| found.owned_string(name);
        let user = value.object("user").cloned().unwrap_or_default();
        let from_user = |name: &str| user.owned_string(name);
        let now = now_ms();
        // Whole ms: a token's life is whole seconds, or a fraction of one the clock can't tell.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let lasts = (seconds * 1000.0) as u64;
        let had_good = {
            let mut state = self.state.lock();
            // Read before it's replaced: a good token held (not run out, not refused) makes this a routine renewal.
            let had_good = state.access.as_ref().is_some_and(|held| {
                now < state.expires && state.refused_token.as_deref() != Some(held.as_str())
            });
            state.refused_token = None;
            state.kept = true;
            state.access = Some(access.to_owned());
            state.expires = now + lasts;
            state.perms = found.strings("perms");
            state.admin = found.get("admin") == Some(&Value::Bool(true));
            state.person = Some(Person {
                sub: text("sub").unwrap_or_default(),
                email: from_user("email")
                    .or_else(|| text("email"))
                    .unwrap_or_default(),
                name: from_user("name")
                    .or_else(|| text("name"))
                    .unwrap_or_default(),
                image: from_user("image").or_else(|| text("picture")),
            });
            state.problem = None;
            state.due = Some((state.expires.saturating_sub(EARLY_MS)).max(now + 5_000));
            // A new token: whatever waited on a failed renewal has one now.
            if state.lapsed {
                state.lapsed = false;
                state.lapsed_since = 0;
                self.attempted.notify_waiters();
            }
            had_good
        };
        if !had_good {
            crate::offboard::signed_in(&self.home);
        }
        self.keep_who(
            text("sub").as_deref().filter(|sub| !sub.is_empty()),
            self.seen(),
        );
        self.publish_signed();
        self.ensure_renewer();
        self.wake.notify_one();
        self.changed(if had_good {
            SessionChange::Renewed
        } else {
            SessionChange::SignedIn
        });
        Ok(())
    }

    /// Who's signed in, as the store reads it.
    fn publish_signed(&self) {
        let seen = self.seen();
        let granted = seen
            .as_ref()
            .filter(|seen| !seen.admin)
            .map(|seen| seen.perms.iter().cloned().collect::<HashSet<_>>());
        self.signed
            .set(granted, creator_of(seen.as_ref().map(|seen| &seen.person)));
    }

    fn forget(&self, problem: Option<String>) {
        {
            let mut state = self.state.lock();
            state.kept = false;
            state.access = None;
            state.expires = 0;
            state.person = None;
            state.perms = Vec::new();
            state.admin = false;
            state.problem = problem;
            state.refused_token = None;
            state.due = None;
        }
        self.keep_who(None, None);
        self.publish_signed();
        self.changed(SessionChange::SignedOut);
    }

    // ── Renewing ──

    /// Starts the one task that renews when a token is due (or a failed renewal's retry is), once.
    fn ensure_renewer(self: &Arc<Self>) {
        if self.renewer.swap(true, Ordering::AcqRel) {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            self.renewer.store(false, Ordering::Release);
            return;
        };
        let me: Weak<Self> = Arc::downgrade(self);
        let wake = Arc::clone(&self.wake);
        runtime.spawn(async move {
            loop {
                let due = {
                    let Some(this) = me.upgrade() else {
                        return;
                    };
                    let due = this.state.lock().due;
                    due
                };
                match due {
                    // Nothing to renew until a token comes (or someone asks).
                    None => wake.notified().await,
                    Some(at) => {
                        let wait = Duration::from_millis(at.saturating_sub(now_ms()));
                        tokio::select! {
                            () = tokio::time::sleep(wait) => {
                                let Some(this) = me.upgrade() else { return };
                                let still = this.state.lock().due.is_some_and(|due| due <= now_ms() + 50);
                                if still {
                                    this.renew().await;
                                }
                            }
                            () = wake.notified() => {}
                        }
                    }
                }
            }
        });
    }

    /// Renews the access token with the kept refresh token now, answering once the site has been asked (renewed,
    /// signed out, or failed and to be asked again). Asks while a failed renewal's retry isn't due wait for that
    /// retry; asks while one is under way are answered by it.
    pub async fn renew(self: &Arc<Self>) {
        self.ensure_renewer();
        let seen = self.attempts.load(Ordering::Acquire);
        {
            let notified = self.attempted.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let held = {
                let state = self.state.lock();
                state.lapsed && now_ms() < state.retry_at
            };
            if held {
                notified.await;
                return;
            }
        }
        let _gate = self.renew_gate.lock().await;
        if self.attempts.load(Ordering::Acquire) != seen {
            return;
        }
        self.attempt_now().await;
    }

    /// One renewal, and what follows from how it went.
    async fn attempt_now(self: &Arc<Self>) {
        self.state.lock().renewing = true;
        let outcome = self.attempt().await;
        let now = now_ms();
        match outcome {
            Ok(renewed) => {
                {
                    let mut state = self.state.lock();
                    state.lapsed = false;
                    state.lapsed_since = 0;
                    state.failures = 0;
                }
                if matches!(renewed, Renewed::SignedOut) {
                    let was = {
                        let state = self.state.lock();
                        state.kept || state.access.is_some()
                    };
                    self.forget(None);
                    if was {
                        self.announce();
                        self.ended();
                    }
                }
            }
            Err(RenewError::Ended {
                message,
                token,
                removed,
            }) => {
                let home = self.home.clone();
                // Kept before the sign-in goes: whatever happens next, the start after this one finds it.
                if let Some(order) = removed {
                    let at = home.clone();
                    if let Err(error) = blocking(move || crate::offboard::keep(&at, &order))
                        .await
                        .and_then(|kept| kept)
                    {
                        diag::warn!("accounts", "the team's files here: {error}");
                        let mut state = self.state.lock();
                        state.due = Some(now + 60_000);
                        state.renewing = false;
                        drop(state);
                        self.attempts.fetch_add(1, Ordering::AcqRel);
                        self.attempted.notify_waiters();
                        self.wake.notify_one();
                        return;
                    }
                }
                // Compare-and-delete: never a newer token written by another server.
                let removed = blocking(move || keychain::remove_if(&home, &token))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or(true);
                if removed {
                    self.forget(Some(message.clone()));
                    self.notice(
                        "sign-in-ended",
                        "Sign in to Edit again",
                        &format!("{message} Cloud work waits until you do."),
                    );
                    diag::info("accounts", "sign-in ended (invalid_grant); signed out");
                    self.announce();
                    self.ended();
                } else {
                    diag::info(
                        "accounts",
                        "refresh token changed while signing out; keeping newer sign-in",
                    );
                    // What the older one was told isn't about this one.
                    crate::offboard::signed_in(&self.home);
                    self.state.lock().due = Some(now + 1_000);
                }
            }
            Err(error) => {
                let message = error.message().to_owned();
                let timing = self.timing();
                let (first, wait) = {
                    let mut state = self.state.lock();
                    let first = !state.lapsed;
                    state.lapsed = true;
                    if state.lapsed_since == 0 {
                        state.lapsed_since = now;
                    }
                    state.problem = Some(format!("Couldn't renew the sign-in: {message}"));
                    let scheduled = if state.failures < timing.first_tries {
                        timing.first
                    } else {
                        timing.then
                    };
                    state.failures = state.failures.saturating_add(1);
                    let wait = match &error {
                        RenewError::SaidLater {
                            retry_after: Some(ms),
                            ..
                        } => *ms,
                        _ => u64::try_from(scheduled.as_millis()).unwrap_or(60_000),
                    };
                    state.due = Some(now + wait);
                    state.retry_at = now + wait;
                    (first, wait)
                };
                if first {
                    self.notice(
                        "sign-in-renewal-failing",
                        "Edit's sign-in isn't renewing",
                        &format!("{message}. Edit keeps trying; cloud work waits if the token held runs out."),
                    );
                }
                diag::warn!(
                    "accounts",
                    "renewing the sign-in: {message}; trying again in {} s",
                    (wait + 500) / 1000
                );
            }
        }
        self.state.lock().renewing = false;
        self.attempts.fetch_add(1, Ordering::AcqRel);
        self.attempted.notify_waiters();
        self.wake.notify_one();
    }

    /// Reads the kept refresh token (off the async workers).
    async fn read_token(&self) -> Result<Option<String>, RenewError> {
        let home = self.home.clone();
        blocking(move || keychain::get(&home))
            .await
            .and_then(|read| read)
            .map_err(|error| RenewError::Failed(format!("reading the Keychain: {error}")))
    }

    /// The refresh token exchanged at `/app/token`, asked again at once on a dropped connection (a Mac just awake:
    /// the site still takes a token it may have just rotated, for a minute).
    async fn exchange(&self, refresh: &str) -> Result<Posted, RenewError> {
        let body =
            // `clears`: this Edit knows what to do when it's told its person was removed (offboard.rs).
            json!({ "grant_type": "refresh_token", "refresh_token": refresh, "client_id": CLIENT, "clears": "1" });
        match self.post("/app/token", &body, "").await {
            Err(ServiceError::Unreachable { message, .. }) => {
                diag::info!(
                    "accounts",
                    "renewing the sign-in: {message}; asking again at once"
                );
                self.post("/app/token", &body, "")
                    .await
                    .map_err(|error| RenewError::Failed(error.message().to_owned()))
            }
            other => other.map_err(|error| RenewError::Failed(error.message().to_owned())),
        }
    }

    /// One request to the site with the kept refresh token, under the cross-process lock, with one retry on
    /// `invalid_grant` before signing out; signed out when there's none kept.
    async fn attempt(self: &Arc<Self>) -> Result<Renewed, RenewError> {
        let tag = format!(
            "{}:{}:{}",
            std::process::id(),
            now_ms(),
            crate::ids::hex(&random_bytes::<6>())
        );
        let held = self.lock_refresh(&tag).await;
        let outcome = self.attempt_locked().await;
        if held {
            let home = self.home.clone();
            let _ = blocking(move || release_lock(&home, &tag)).await;
        }
        outcome
    }

    /// Takes `<home>/.sign-in.lock` (breaking a dead or hung server's), waiting for another's at most `lock_wait`;
    /// whether it's held (a home it can't be made in, or a wait that ran out, goes on without it).
    async fn lock_refresh(&self, tag: &str) -> bool {
        let timing = self.timing();
        let deadline = tokio::time::Instant::now() + timing.lock_wait;
        let stale = u64::try_from(timing.lock_stale.as_millis()).unwrap_or(u64::MAX);
        loop {
            let home = self.home.clone();
            let mine = tag.to_owned();
            match blocking(move || try_lock(&home, &mine, stale)).await {
                Ok(LockTry::Taken) => return true,
                Ok(LockTry::Broken) => continue,
                Ok(LockTry::Unusable) | Err(_) => return false,
                Ok(LockTry::Held) => {
                    if tokio::time::Instant::now() >= deadline {
                        return false;
                    }
                    tokio::time::sleep(Duration::from_millis(150)).await;
                }
            }
        }
    }

    /// What the person of a sign-in from an older build had answered for already stays so (youtube_auth/choice.rs).
    fn carry_over(&self) {
        let Some(person) = self.person().filter(|person| !person.sub.is_empty()) else {
            return;
        };
        let home = self.home.clone();
        // It reads the logs.
        std::thread::spawn(move || {
            let name = person.email.split('@').next().unwrap_or_default();
            crate::youtube_auth::carry_over(&home, &person.sub, name);
        });
    }

    async fn attempt_locked(self: &Arc<Self>) -> Result<Renewed, RenewError> {
        let Some(refresh) = self.read_token().await? else {
            return Ok(Renewed::SignedOut);
        };
        // The sign-in of a build before this one, which never kept whose it was, carried on as Edit starts.
        let updated = {
            let mut state = self.state.lock();
            state.kept = true;
            state.access.is_none() && who::read(&self.home).is_none()
        };
        let answer = self.exchange(&refresh).await?;
        if answer.status == 200 {
            self.take(&answer.value).await.map_err(RenewError::Failed)?;
            if updated {
                self.carry_over();
            }
            return Ok(Renewed::Renewed);
        }
        if answer.text("error") != Some("invalid_grant") {
            return Err(RenewError::SaidLater {
                retry_after: answer.retry_after,
                message: answer.said(),
            });
        }
        // The last good credentials are kept until a retry also fails: an overlapping server may just have rotated
        // the token (read again, it's there at once); otherwise a short wait, and once more.
        let Some(mut next) = self.read_token().await? else {
            return Ok(Renewed::SignedOut);
        };
        if next == refresh {
            diag::warn(
                "accounts",
                "renewing the sign-in: invalid_grant; keeping credentials and retrying once",
            );
            let pause = self.timing().invalid_grant;
            if !pause.is_zero() {
                tokio::time::sleep(pause).await;
            }
            next = match self.read_token().await? {
                Some(next) => next,
                None => return Ok(Renewed::SignedOut),
            };
        } else {
            diag::info(
                "accounts",
                "renewing the sign-in: refresh token already rotated by another process; retrying with latest",
            );
        }
        let again = self.exchange(&next).await?;
        if again.status == 200 {
            self.take(&again.value).await.map_err(RenewError::Failed)?;
            if updated {
                self.carry_over();
            }
            return Ok(Renewed::Renewed);
        }
        if again.text("error") == Some("invalid_grant") {
            return Err(RenewError::Ended {
                message: again
                    .text("error_description")
                    .unwrap_or("Your sign-in ended: sign in again.")
                    .to_owned(),
                token: next,
                removed: again
                    .value
                    .get("removed")
                    .and_then(|order| serde_json::from_value(order.clone()).ok()),
            });
        }
        Err(RenewError::SaidLater {
            retry_after: again.retry_after,
            message: again.said(),
        })
    }

    /// The token to send, waiting for it when there's a sign-in to have one: while the kept sign-in is restored at
    /// start, or renewed when the one held ran out, up to `token_wait`. `None` when signed out, or when the renewal
    /// is still going after the wait.
    pub async fn token_when_ready(self: &Arc<Self>) -> Option<String> {
        if let Some(held) = self.access_token() {
            return Some(held);
        }
        let wait = self.timing().token_wait;
        let mut restored = self.restored.subscribe();
        let _ = tokio::time::timeout(wait, restored.wait_for(|done| *done)).await;
        if self.access_token().is_none() && self.has_session() {
            let notified = self.attempted.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let ask = {
                let mut state = self.state.lock();
                let ask =
                    !state.renewing && now_ms().saturating_sub(state.last_tokenless) >= 30_000;
                if ask {
                    state.last_tokenless = now_ms();
                }
                ask
            };
            if ask {
                self.renew_soon();
            }
            let _ = tokio::time::timeout(wait, notified).await;
        }
        self.access_token()
    }

    /// The relay refused the access token `used`: renewed once, at most once a minute, so a token made after a
    /// cut-off goes in its place. True when there's a different token to try.
    pub async fn renew_refused(self: &Arc<Self>, used: &str) -> bool {
        let now_held = self.access_token();
        if now_held.as_deref() != Some(used) {
            return now_held.is_some();
        }
        {
            let mut state = self.state.lock();
            if now_ms().saturating_sub(state.last_refused) < 60_000 {
                return false;
            }
            state.last_refused = now_ms();
            state.refused_token = Some(used.to_owned());
        }
        diag::info(
            "accounts",
            "the relay refused the sign-in's token; renewing it",
        );
        self.renew().await;
        self.access_token().is_some_and(|now| now != used)
    }

    /// The failed renewal's retry is due now, so the next ask goes at once (tests).
    pub fn retry_now(&self) {
        self.state.lock().retry_at = 0;
    }

    /// The access token held run out, or has `in_ms` left (tests, a Mac's sleep).
    pub fn expire_in(&self, in_ms: u64) {
        self.state.lock().expires = now_ms() + in_ms;
    }

    /// Tests: `access` held as the signed-in person's token for a day (what a whole sign-in has).
    pub fn hold_token_for_tests(&self, access: &str) {
        let mut state = self.state.lock();
        state.access = Some(access.to_owned());
        state.expires = now_ms() + 24 * 3_600_000;
    }

    /// Someone signed in with these perms, no token held (tests; kinds read them).
    pub fn signed_in_for_tests(&self, perms: &[&str], admin: bool) {
        {
            let mut state = self.state.lock();
            state.person = Some(Person {
                sub: "person-test".to_owned(),
                email: "test@example.com".to_owned(),
                name: "Test Person".to_owned(),
                image: None,
            });
            state.perms = perms.iter().map(|perm| (*perm).to_owned()).collect();
            state.admin = admin;
        }
        self.publish_signed();
    }

    // ── Starting, signing in and out ──

    /// At start: the kept sign-in restored (renewed quietly), and headless a code to type until someone signs in.
    pub async fn start(self: &Arc<Self>) {
        self.state.lock().restoring = true;
        self.restored.send_replace(false);
        // A home in the temporary folders is a test's or a smoke run's: it never asks the accounts site on its own
        // (a look the page asks for, `check_available`, still goes).
        if !keychain::temporary(&self.home) {
            self.keep_checking_available();
        }
        self.renew().await;
        self.state.lock().restoring = false;
        self.restored.send_replace(true);
        if let Some(person) = self.person() {
            let local = person
                .email
                .split('@')
                .next()
                .unwrap_or_default()
                .to_owned();
            diag::info!("accounts", "signed in as {local}");
        }
        if self.headless.load(Ordering::Acquire) {
            let me = Arc::clone(self);
            tokio::spawn(async move { me.codes_on_terminal().await });
        }
    }

    /// Whether the accounts site answers (its JWKS): now, every few seconds while it can't be reached, every ten
    /// minutes once it answers. Ends when this sign-in is let go (the server stopping).
    pub fn keep_checking_available(self: &Arc<Self>) {
        let me: Weak<Self> = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut unreachable_wait: Option<Duration> = None;
            loop {
                let Some(this) = me.upgrade() else {
                    return;
                };
                let reachable = this.check_available().await;
                let timing = this.timing();
                drop(this);
                let pause = if reachable {
                    unreachable_wait = None;
                    timing.reachable_every
                } else {
                    let wait = unreachable_wait.map_or(timing.unreachable_first, |last| {
                        (last * 2).min(timing.unreachable_most)
                    });
                    unreachable_wait = Some(wait);
                    wait
                };
                // Ends after `pause`: the next look.
                tokio::time::sleep(pause).await;
            }
        });
    }

    /// Looks at the accounts site's keys now (a look under way is waited for and its answer taken): whether it
    /// answers. A change is told to the page.
    pub async fn check_available(&self) -> bool {
        let seen = self.looks.load(Ordering::Acquire);
        // Ends when the look under way is answered (its request gives up after 10 s).
        let _gate = self.look_gate.lock().await;
        if self.looks.load(Ordering::Acquire) == seen {
            let reachable = self.look_at_keys().await;
            let was = self.state.lock().available.replace(reachable);
            self.looks.fetch_add(1, Ordering::AcqRel);
            if was != Some(reachable) {
                if was.is_some() || !reachable {
                    let said = if reachable {
                        "the accounts site answers again"
                    } else {
                        "the accounts site can't be reached; looking again every few seconds"
                    };
                    diag::info("accounts", said);
                }
                self.announce();
            }
        }
        self.state.lock().available == Some(true)
    }

    /// One GET of the accounts site's keys: whether it answered 2xx.
    async fn look_at_keys(&self) -> bool {
        let url = format!("{}/.well-known/jwks.json", self.url());
        let answered = service::request(
            &self.http,
            SERVICE,
            Method::GET,
            &url,
            HeaderMap::new(),
            None,
            Duration::from_secs(10),
        )
        .await;
        answered.is_ok_and(|answer| (200..300).contains(&answer.status))
    }

    /// Headless `edit serve` (no window, no browser): it signs in with a code printed on the terminal.
    pub fn sign_in_on_terminal(&self, on: bool) {
        self.headless.store(on, Ordering::Release);
    }

    /// Until someone signs in: a device code printed on stderr, and a new one when it runs out.
    async fn codes_on_terminal(self: &Arc<Self>) {
        while !self.has_session() {
            match self.begin_device("edit serve").await {
                Ok(device) => {
                    let mut said = format!(
                        "\nedit: sign in to Edit: open {} and enter {}",
                        device.uri, device.user_code
                    );
                    if let Some(complete) = &device.complete {
                        said.push_str(&format!("\n      (or open {complete})"));
                    }
                    said.push_str(&format!(
                        "\n      the code lasts {} minutes\n\n",
                        (device.expires.saturating_sub(now_ms()) + 30_000) / 60_000
                    ));
                    eprint!("{said}");
                    self.device_polled().await;
                    if self.has_session() {
                        let email = self.email().unwrap_or_else(|| "you".to_owned());
                        eprintln!("edit: signed in as {email}");
                    } else if let Some(problem) = self.problem() {
                        eprintln!("edit: {problem}");
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                }
                Err(error) => {
                    eprintln!(
                        "edit: couldn't start signing in ({error}); trying again in a minute"
                    );
                    tokio::time::sleep(Duration::from_secs(60)).await;
                }
            }
        }
    }

    /// Starts a sign-in: the authorize URL for the browser, with a fresh state and PKCE verifier. `from`: the page
    /// that asked, when it's one Google can come back to on another device (`tailnet_page`), else this computer.
    pub fn begin(&self, port: u16, from: Option<&str>) -> String {
        let verifier = base64url(&random_bytes::<32>());
        let challenge = base64url(&Sha256::digest(verifier.as_bytes()));
        let nonce = base64url(&random_bytes::<16>());
        let redirect = match from {
            Some(page) => format!("{page}/callback"),
            None => format!("http://127.0.0.1:{port}/callback"),
        };
        {
            let mut state = self.state.lock();
            state.pending = Some(Pending {
                state: nonce.clone(),
                verifier,
                redirect: redirect.clone(),
                at: now_ms(),
            });
            state.problem = None;
        }
        let mut url = match reqwest::Url::parse(&format!("{}/app/authorize", self.url())) {
            Ok(url) => url,
            Err(_) => return format!("{}/app/authorize", self.url()),
        };
        url.query_pairs_mut()
            .append_pair("client_id", CLIENT)
            .append_pair("redirect_uri", &redirect)
            .append_pair("response_type", "code")
            .append_pair("state", &nonce)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        url.to_string()
    }

    /// Opens a URL in this machine's browser (the sign-in page), never with a secret in it; on a Linux with no
    /// desktop, nothing (the code is the way in).
    pub fn open_browser(&self, url: &str) {
        if !self.settings.read().open_browser {
            return;
        }
        let desktop = cfg!(target_os = "macos")
            || (cfg!(target_os = "linux")
                && (std::env::var_os("WAYLAND_DISPLAY").is_some()
                    || std::env::var_os("DISPLAY").is_some()));
        if !desktop {
            return;
        }
        let program = if cfg!(target_os = "macos") {
            "/usr/bin/open"
        } else {
            "xdg-open"
        };
        let spawned = std::process::Command::new(program)
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        match spawned {
            // Reaped on its own thread: the opener exits at once.
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(error) => diag::warn!("accounts", "opening the browser: {error}"),
        }
    }

    /// A sign-in for an Edit with no browser of its own (RFC 8628's device grant). One at a time: a second call
    /// while one is waiting returns the same code.
    pub async fn begin_device(self: &Arc<Self>, via: &str) -> Result<Device, String> {
        if let Some(device) = self.state.lock().device.clone() {
            if device.expires > now_ms() + 30_000 {
                return Ok(device);
            }
        }
        let posted = self
            .post("/app/device", &json!({ "client_id": CLIENT }), via)
            .await
            .map_err(|error| format!("Couldn't start a sign-in: {}", error.message()))?;
        let (Some(device_code), Some(user_code), Some(uri)) = (
            posted.text("device_code"),
            posted.text("user_code"),
            posted.text("verification_uri"),
        ) else {
            let why = posted
                .text("error_description")
                .or_else(|| posted.text("error"))
                .map_or_else(
                    || format!("the accounts site answered {}", posted.status),
                    str::to_owned,
                );
            return Err(if posted.status == 429 {
                format!(
                    "The accounts site is busy: try again in {} s.",
                    (posted.retry_after.unwrap_or(60_000) + 500) / 1000
                )
            } else {
                format!("Couldn't start a sign-in: {why}")
            });
        };
        if posted.status != 200 {
            return Err(format!("Couldn't start a sign-in: {}", posted.said()));
        }
        // Whole seconds the site gives.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let seconds = posted
            .number("expires_in")
            .filter(|seconds| *seconds > 0.0)
            .map_or(600, |seconds| seconds as u64);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let interval = posted
            .number("interval")
            .filter(|seconds| *seconds > 0.0)
            .map_or(5_000, |seconds| (seconds * 1000.0) as u64);
        let device = Device {
            user_code: user_code.to_owned(),
            uri: uri.to_owned(),
            complete: posted.text("verification_uri_complete").map(str::to_owned),
            expires: now_ms() + seconds * 1000,
            via: via.to_owned(),
            id: self.devices.fetch_add(1, Ordering::AcqRel) + 1,
        };
        {
            let mut state = self.state.lock();
            state.device = Some(device.clone());
            state.problem = None;
        }
        let me = Arc::clone(self);
        let code = device_code.to_owned();
        let started = device.clone();
        self.polling.send_replace(true);
        tokio::spawn(async move {
            me.poll_device(started, code, interval).await;
            // However the wait ends (signed in, turned down, run out, stopped), the pages hear it.
            me.announce();
            me.polling.send_replace(false);
        });
        Ok(device)
    }

    /// Asks every `interval` while the code lasts: pending goes on, `slow_down` waits longer, the per-minute limit
    /// (429) waits its Retry-After, a connection that drops is asked again; anything else ends it.
    async fn poll_device(self: &Arc<Self>, started: Device, code: String, interval_ms: u64) {
        let still = |me: &Self| {
            me.state
                .lock()
                .device
                .as_ref()
                .is_some_and(|device| device.id == started.id)
        };
        let mut wait = interval_ms;
        while still(self) && now_ms() < started.expires {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            if !still(self) {
                return;
            }
            let body = json!({
                "grant_type": DEVICE_GRANT,
                "device_code": code,
                "client_id": CLIENT,
                "machine_id": machine_id(),
            });
            let answer = match self.post("/app/token", &body, &started.via).await {
                Ok(answer) => answer,
                Err(error) => {
                    diag::warn!(
                        "accounts",
                        "waiting for the device sign-in: {}",
                        error.message()
                    );
                    continue;
                }
            };
            if answer.status == 200 {
                match self.take(&answer.value).await {
                    Ok(()) => {
                        self.state.lock().pending = None;
                        let local = self
                            .email()
                            .and_then(|email| email.split('@').next().map(str::to_owned))
                            .unwrap_or_else(|| "?".to_owned());
                        diag::info!("accounts", "signed in as {local} (with a code)");
                    }
                    Err(error) => {
                        self.state.lock().problem = Some(format!("Signing in failed: {error}"));
                    }
                }
                self.state.lock().device = None;
                return;
            }
            let error = answer.text("error").unwrap_or_default().to_owned();
            if error == "authorization_pending" {
                continue;
            }
            if error == "slow_down" {
                wait += u64::try_from(self.timing().slow_down.as_millis()).unwrap_or(5_000);
                continue;
            }
            if answer.status == 429 {
                wait = wait.max(answer.retry_after.unwrap_or(60_000));
                continue;
            }
            let problem = match error.as_str() {
                "access_denied" => answer.text("error_description").map_or_else(
                    || "The sign-in was turned down (or your account can't use Edit yet: ask an admin).".to_owned(),
                    str::to_owned,
                ),
                "expired_token" => "The code ran out before it was used: start again.".to_owned(),
                "" => format!("Signing in failed: the accounts site answered {}", answer.status),
                other => format!("Signing in failed: {other}"),
            };
            let mut state = self.state.lock();
            state.problem = Some(problem);
            state.device = None;
            return;
        }
        let mut state = self.state.lock();
        if state
            .device
            .as_ref()
            .is_some_and(|device| device.id == started.id)
        {
            state.device = None;
            state.problem = Some("The code ran out before it was used: start again.".to_owned());
        }
    }

    /// Waits until the device sign-in being polled (if any) is done.
    pub async fn device_polled(&self) {
        let mut polling = self.polling.subscribe();
        let _ = polling.wait_for(|on| !*on).await;
    }

    /// The browser back with a code (or a refusal): exchanged, and the person signed in. Whether it worked, and
    /// what to say.
    pub async fn finish(self: &Arc<Self>, query: &str) -> (bool, String) {
        let params: Vec<(String, String)> = reqwest::Url::parse(&format!("http://edit/?{query}"))
            .map(|url| url.query_pairs().into_owned().collect())
            .unwrap_or_default();
        let param = |name: &str| {
            params
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        };
        let pending = {
            let mut state = self.state.lock();
            let fits = state.pending.as_ref().is_some_and(|pending| {
                now_ms().saturating_sub(pending.at) <= PENDING_MS
                    && param("state").as_deref() == Some(pending.state.as_str())
            });
            if !fits {
                return (
                    false,
                    "This sign-in isn't the one Edit started (or it took too long). Start it again from Edit.".to_owned(),
                );
            }
            state.pending.take()
        };
        let Some(pending) = pending else {
            return (false, "This sign-in isn't the one Edit started (or it took too long). Start it again from Edit.".to_owned());
        };
        if let Some(refused) = param("error") {
            let why = param("error_description").unwrap_or_else(|| {
                if refused == "access_denied" {
                    "Your account can't use Edit yet: ask an admin.".to_owned()
                } else {
                    refused
                }
            });
            self.state.lock().problem = Some(why.clone());
            return (false, why);
        }
        let Some(code) = param("code").filter(|code| !code.is_empty()) else {
            return (false, "The accounts site sent no code back.".to_owned());
        };
        let body = json!({
            "grant_type": "authorization_code",
            "code": code,
            "code_verifier": pending.verifier,
            "redirect_uri": pending.redirect,
            "client_id": CLIENT,
            "machine_id": machine_id(),
        });
        let exchanged = match self.post("/app/token", &body, "").await {
            Ok(answer) if answer.status == 200 => self.take(&answer.value).await,
            Ok(answer) => Err(answer
                .text("error_description")
                .or_else(|| answer.text("error"))
                .map_or_else(
                    || format!("the accounts site answered {}", answer.status),
                    str::to_owned,
                )),
            Err(error) => Err(error.message().to_owned()),
        };
        match exchanged {
            Ok(()) => {
                self.state.lock().device = None;
                let email = self.email();
                let local = email
                    .as_deref()
                    .and_then(|email| email.split('@').next())
                    .unwrap_or("?");
                diag::info!("accounts", "signed in as {local}");
                self.announce();
                (
                    true,
                    format!("Signed in as {}.", email.as_deref().unwrap_or("you")),
                )
            }
            Err(error) => {
                let problem = format!("Signing in failed: {error}");
                diag::warn("accounts", &problem);
                self.state.lock().problem = Some(problem.clone());
                self.announce();
                (false, problem)
            }
        }
    }

    /// Sets what runs before signing out, while the token still works (the cloud's locks let go).
    pub fn before_sign_out(&self, work: BeforeSignOut) {
        *self.before_sign_out.lock() = Some(work);
    }

    /// Signs out: the cloud's locks let go, the refresh token revoked at the accounts site (best effort) and
    /// forgotten here.
    pub async fn sign_out(self: &Arc<Self>) {
        let before = self.before_sign_out.lock().clone();
        if let Some(before) = before {
            // Bounded: what doesn't get sent stays here, marked as theirs (accounts/who.rs).
            match tokio::time::timeout(Duration::from_secs(20), before()).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => diag::warn!(
                    "accounts",
                    "letting go of the cloud's locks before signing out: {error}"
                ),
                Err(_) => diag::warn(
                    "accounts",
                    "letting go of the cloud's locks before signing out took too long",
                ),
            }
        }
        let refresh = self.read_token().await.ok().flatten();
        if let Some(refresh) = refresh {
            let body = json!({ "token": refresh });
            match self.post("/app/revoke", &body, "").await {
                // The per-minute limit: revoked once more after it, in the background (forgotten here now).
                Ok(answer) if answer.status == 429 => {
                    let me = Arc::clone(self);
                    let wait = answer.retry_after.unwrap_or(60_000);
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(wait)).await;
                        let _ = me.post("/app/revoke", &body, "").await;
                    });
                }
                Ok(_) => {}
                Err(error) => diag::warn!(
                    "accounts",
                    "revoking the sign-in: {} (forgotten here anyway)",
                    error.message()
                ),
            }
        }
        let home = self.home.clone();
        if let Err(error) = blocking(move || keychain::remove(&home))
            .await
            .and_then(|removed| removed)
        {
            diag::warn!("accounts", "forgetting the sign-in: {error}");
        }
        self.forget(None);
        diag::info("accounts", "signed out");
        self.announce();
        self.ended();
    }
}

/// A person as a new project records its creator; `None` for nobody, or a token with no `sub`.
fn creator_of(person: Option<&Person>) -> Option<Creator> {
    let person = person?;
    if person.sub.is_empty() {
        return None;
    }
    let name = if person.name.is_empty() {
        person
            .email
            .split('@')
            .next()
            .unwrap_or_default()
            .to_owned()
    } else {
        person.name.clone()
    };
    Some(Creator {
        sub: person.sub.clone(),
        name,
        picture: person.image.clone(),
    })
}

/// The sign-in of `home`, its relay and its cloud, as `App::open` keeps them.
pub fn open(
    home: &Path,
    store: &crate::store::Store,
) -> (
    Arc<Accounts>,
    Arc<crate::relay::Relay>,
    Arc<crate::cloud::Cloud>,
) {
    let accounts = Arc::new(Accounts::new(
        home,
        store.events.clone(),
        store.signed.clone(),
    ));
    let relay = Arc::new(crate::relay::Relay::new(Arc::clone(&accounts)));
    let cloud = Arc::new(crate::cloud::Cloud::new(Arc::clone(&relay), home));
    (accounts, relay, cloud)
}

/// Starts this server's sign-in: restored at start, and the jobs that wait for one woken when someone signs in. The
/// relay's refusals go to the feed, and upload journals R2 no longer keeps are let go.
pub fn attach(app: &Arc<crate::App>) {
    let feed = Arc::downgrade(app);
    app.relay.on_refused(Box::new(move |route, status| {
        if let Some(app) = feed.upgrade() {
            app.feed.relay_refused(route, status);
        }
    }));
    let cloud = Arc::clone(&app.cloud);
    crate::spawn_blocking(move || cloud.prune_journals());
    let mut changes = app.accounts.subscribe();
    let me = Arc::downgrade(app);
    tokio::spawn(async move {
        loop {
            let change = match changes.recv().await {
                Ok(change) => change,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return,
            };
            let Some(app) = me.upgrade() else {
                return;
            };
            if change == SessionChange::SignedIn && app.accounts.has_session() {
                let jobs = Arc::clone(&app);
                let _ = crate::spawn_blocking(move || jobs.jobs.wake_passing("signed in")).await;
                app.jobs.signed_in().await;
            }
        }
    });
    let accounts = Arc::clone(&app.accounts);
    tokio::spawn(async move { accounts.start().await });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missed_sign_out_invalidates_grants_and_the_watcher_keeps_listening() {
        use futures_util::FutureExt as _;
        use SessionChange::{Renewed, SignedIn, SignedOut};
        let (send, mut changes) = broadcast::channel(2);
        for change in [SignedOut, Renewed, Renewed] {
            send.send(change).unwrap();
        }
        assert_eq!(session_changed(&mut changes).now_or_never(), Some(true));
        assert_eq!(changes.try_recv().unwrap(), Renewed);
        send.send(SignedIn).unwrap();
        assert_eq!(session_changed(&mut changes).now_or_never(), Some(true));
        assert!(changes.is_empty());
        send.send(SignedOut).unwrap();
        assert_eq!(session_changed(&mut changes).now_or_never(), Some(true));
        send.send(Renewed).unwrap();
        drop(send);
        assert_eq!(session_changed(&mut changes).now_or_never(), Some(false));
    }

    #[test]
    fn base64url_round_trips() {
        for bytes in [&b""[..], b"f", b"fo", b"foo", b"foob", b"\xff\xfe\x00"] {
            assert_eq!(unbase64url(&base64url(bytes)).unwrap(), bytes);
        }
        assert_eq!(base64url(b"\xfb\xff"), "-_8");
    }

    #[test]
    fn claims_are_read_from_the_token() {
        let payload = base64url(br#"{"sub":"u1","perms":["edit.bodycam"],"admin":false}"#);
        let found = claims(&format!("h.{payload}.s"));
        assert_eq!(found["sub"], "u1");
        assert!(claims("not a token").is_empty());
    }

    #[test]
    fn only_the_owners_tailnet_is_a_page_google_comes_back_to() {
        assert!(tailnet_page("https://mandalorian.tail863066.ts.net:5173"));
        assert!(tailnet_page("https://kenobi.tail863066.ts.net"));
        for elsewhere in [
            "http://kenobi.tail863066.ts.net",
            "https://kenobi.tail000000.ts.net",
            "https://.tail863066.ts.net",
            "https://a.b.tail863066.ts.net",
            "https://kenobi.tail863066.ts.net/callback",
            "https://kenobi.tail863066.ts.net.evil.example",
            "http://127.0.0.1:7700",
            "null",
        ] {
            assert!(!tailnet_page(elsewhere), "{elsewhere}");
        }
    }

    #[test]
    fn the_callback_page_escapes_what_it_says() {
        let page = callback_page(false, "Couldn't sign in", "<b>no</b>", false);
        assert!(page.contains("&lt;b&gt;no&lt;/b&gt;"));
        assert!(!page.contains("window.close"));
        assert!(callback_page(true, "Signed in", "ok", true).contains("window.close"));
    }

    /// A mock accounts site's keys: whether it answers (else 503), how long it takes, and the looks it got.
    #[derive(Clone, Default)]
    struct Keys {
        answers: Arc<AtomicBool>,
        slow_ms: Arc<AtomicU64>,
        looks: Arc<AtomicU64>,
    }

    async fn keys_site() -> (String, Keys) {
        let keys = Keys::default();
        let seen = keys.clone();
        let router = axum::Router::new().route(
            "/.well-known/jwks.json",
            axum::routing::get(move || {
                let seen = seen.clone();
                async move {
                    seen.looks.fetch_add(1, Ordering::AcqRel);
                    let slow = seen.slow_ms.load(Ordering::Acquire);
                    if slow > 0 {
                        tokio::time::sleep(Duration::from_millis(slow)).await;
                    }
                    if seen.answers.load(Ordering::Acquire) {
                        (axum::http::StatusCode::OK, r#"{"keys":[]}"#)
                    } else {
                        (axum::http::StatusCode::SERVICE_UNAVAILABLE, "down")
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        (base, keys)
    }

    /// An Edit's sign-in on a temporary home asking `base`, with looks seconds made milliseconds.
    fn accounts_at(home: &Path, base: &str) -> Arc<Accounts> {
        let accounts = Arc::new(Accounts::new(home, Events::default(), Signed::default()));
        accounts.configure(|settings| {
            settings.url = base.to_owned();
            settings.relay_token = None;
            settings.open_browser = false;
            settings.desktop_notices = false;
        });
        accounts.set_timing(|timing| {
            timing.unreachable_first = Duration::from_millis(20);
            timing.unreachable_most = Duration::from_millis(60);
            timing.reachable_every = Duration::from_secs(3_600);
        });
        accounts
    }

    /// Until `available` is `want` (at most 5 s).
    async fn until_available(accounts: &Accounts, want: Option<bool>) {
        let started = std::time::Instant::now();
        while accounts.status().available != want {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "available stayed {:?}",
                accounts.status().available
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn nothing_is_claimed_about_the_accounts_site_until_a_look_answers() {
        let (base, keys) = keys_site().await;
        let home = tempfile::tempdir().unwrap();
        let accounts = accounts_at(home.path(), &base);
        assert_eq!(accounts.status_json()["available"], Value::Null);
        assert!(!accounts.check_available().await);
        assert_eq!(accounts.status_json()["available"], false);
        keys.answers.store(true, Ordering::Release);
        assert!(accounts.check_available().await);
        assert_eq!(accounts.status_json()["available"], true);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unreachable_site_is_found_back_by_the_quick_looks_and_the_page_is_told() {
        let (base, keys) = keys_site().await;
        let home = tempfile::tempdir().unwrap();
        let accounts = accounts_at(home.path(), &base);
        let mut events = accounts.events.subscribe();
        accounts.keep_checking_available();
        until_available(&accounts, Some(false)).await;
        // Looked at again every few (here milli)seconds while it can't be reached.
        let looks = keys.looks.load(Ordering::Acquire);
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(keys.looks.load(Ordering::Acquire) > looks);
        keys.answers.store(true, Ordering::Release);
        until_available(&accounts, Some(true)).await;
        // Then only every ten minutes (an hour here).
        let looks = keys.looks.load(Ordering::Acquire);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(keys.looks.load(Ordering::Acquire), looks);
        let mut told = Vec::new();
        while let Ok(event) = events.try_recv() {
            let value: Value = serde_json::from_str(event.text()).unwrap();
            if value["type"] == "account" {
                told.push(value["account"]["available"].clone());
            }
        }
        assert_eq!(told, vec![Value::Bool(false), Value::Bool(true)]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_look_asked_while_one_is_under_way_takes_its_answer() {
        let (base, keys) = keys_site().await;
        keys.answers.store(true, Ordering::Release);
        keys.slow_ms.store(200, Ordering::Release);
        let home = tempfile::tempdir().unwrap();
        let accounts = accounts_at(home.path(), &base);
        let first = tokio::spawn({
            let accounts = Arc::clone(&accounts);
            async move { accounts.check_available().await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(accounts.check_available().await);
        assert!(first.await.unwrap());
        assert_eq!(keys.looks.load(Ordering::Acquire), 1);
        // A look asked after that one answered goes on its own.
        assert!(accounts.check_available().await);
        assert_eq!(keys.looks.load(Ordering::Acquire), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_temporary_home_never_looks_on_its_own_but_does_when_asked() {
        let (base, keys) = keys_site().await;
        keys.answers.store(true, Ordering::Release);
        let home = tempfile::tempdir().unwrap();
        assert!(keychain::temporary(home.path()));
        let accounts = accounts_at(home.path(), &base);
        accounts.start().await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(keys.looks.load(Ordering::Acquire), 0);
        assert_eq!(accounts.status_json()["available"], Value::Null);
        assert!(accounts.check_available().await);
        assert_eq!(keys.looks.load(Ordering::Acquire), 1);
    }

    #[test]
    fn machine_ids_are_24_hex_digits() {
        let id = machine_id();
        assert_eq!(id.len(), 24);
        assert!(id.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }
}
