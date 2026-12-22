//! Edit's relay (apps/relay/): the Cloudflare Worker that holds every API key,
//! so Edit installs never do (relay.ts). It answers signed-in people only:
//! every call carries the person's access token (accounts.rs).
//! `EDIT_RELAY_URL` points at another relay (`wrangler dev`, a test's mock),
//! and `EDIT_RELAY_TOKEN`, for tests and local relays only, is sent as the
//! bearer instead. Requests go out through reqwest: no curl, and nothing
//! secret ever in a child process's arguments.
//!
//! One request (`ask`): timed, a dropped connection and a timeout both said
//! as "could not reach Edit's relay" (what the sync loops read as offline),
//! a 401 with a person's token renewed once and asked again, a 401 while the
//! sign-in is being renewed said as that moment's (never as signed out), and
//! the relay's own 503 "couldn't check your sign-in" waited out for up to
//! 90 s, one wait shared by every caller. Its JSON (`json`): a status other
//! than 200 is `Refused` in the relay's own words (`failure`), an answer
//! that isn't JSON is `Invalid`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::Method;
use serde_json::Value;

use crate::accounts::Accounts;
use crate::diag;
use crate::files::now_ms;
use crate::service::{self, Answer, ServiceError};

pub const DEFAULT_RELAY: &str = "https://edit-relay.sphe-g-personal.workers.dev";
/// The start of every error that means the relay couldn't be reached at all (offline), not one it answered.
pub const UNREACHABLE: &str = "could not reach Edit's relay";
pub const SERVICE: &str = "Edit's relay";
/// How long a call waits out the relay's "couldn't check your sign-in" before passing it on.
const UNCHECKED_WAIT_MS: u64 = 90_000;

/// How the relay has been answering: when a request last couldn't reach it and what was said, and when one last
/// got an answer of any kind.
#[derive(Clone, Debug, Default)]
pub struct Reach {
    pub failed_at: u64,
    pub failed: String,
    pub answered_at: u64,
}

/// What `/health` said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Health {
    pub ok: bool,
    pub maps: Option<bool>,
}

type RefusedHook = Box<dyn Fn(&str, u16) + Send + Sync>;

/// This server's relay.
pub struct Relay {
    pub accounts: Arc<Accounts>,
    pub(crate) line: crate::network::Line,
    /// Asks on a connection of its own each time: while nothing answers, a kept one may be what's dead.
    alone: reqwest::Client,
    base: RwLock<String>,
    reach: Mutex<Reach>,
    pub(crate) outages: crate::outages::Outages,
    /// Told of a 401 or a 5xx (the feed's `relay_refused`), set when the server starts.
    refused: OnceLock<RefusedHook>,
    /// The one wait every caller shares while the relay can't check the sign-in: until when (ms).
    unchecked_until: Mutex<u64>,
    unchecked_warned_at: AtomicU64,
    /// How long the relay's "couldn't check your sign-in" is waited out (tests make it short).
    unchecked_wait_ms: AtomicU64,
    /// The map's tiles (map_tiles.rs): the shared root session and the tiles being fetched.
    pub(crate) tiles: crate::map_tiles::Tiles,
}

/// The relay's base URL from the environment.
fn base_from_env() -> String {
    std::env::var("EDIT_RELAY_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_RELAY.to_owned())
        .trim_end_matches('/')
        .to_owned()
}

/// Whether `value` holds a control character (a token that could add headers).
fn has_control(value: &str) -> bool {
    value
        .chars()
        .any(|char| char.is_control() || ('\u{7f}'..='\u{9f}').contains(&char))
}

/// The relay's auth header (none without a token); refuses a token that could add headers.
pub fn auth_headers(token: Option<&str>) -> Result<HeaderMap, String> {
    let mut headers = HeaderMap::new();
    let Some(token) = token.filter(|token| !token.is_empty()) else {
        return Ok(headers);
    };
    if has_control(token) {
        return Err("EDIT_RELAY_TOKEN contains a control character".to_owned());
    }
    let value = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| "EDIT_RELAY_TOKEN isn't a header value".to_owned())?;
    headers.insert("authorization", value);
    Ok(headers)
}

/// The relay's reason for a failed request: its `{error}`, else the start of the body, then ` (code)`. A 404
/// `not found` from the relay itself means it predates `feature` (it needs deploying).
pub fn failure(code: u16, body: &[u8], feature: &str) -> String {
    let text = String::from_utf8_lossy(body);
    let message = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|value| {
            value
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| text.chars().take(300).collect());
    if code == 404 && message == "not found" {
        return format!("Edit's relay doesn't do {feature} yet (it needs deploying).");
    }
    format!("{message} ({code})")
}

/// The relay's own 503 for a sign-in it couldn't check (relay auth.ts `uncheckable`), not a service's behind it.
fn sign_in_unchecked(answer: &Answer) -> bool {
    answer.status == 503 && answer.text().contains("couldn't check your sign-in")
}

impl Relay {
    pub fn new(accounts: Arc<Accounts>) -> Self {
        let alone = reqwest::Client::builder()
            .pool_max_idle_per_host(0)
            .build()
            .unwrap_or_default();
        Self {
            accounts,
            line: crate::network::Line::new(),
            alone,
            base: RwLock::new(base_from_env()),
            reach: Mutex::new(Reach::default()),
            outages: crate::outages::Outages::default(),
            refused: OnceLock::new(),
            unchecked_until: Mutex::new(0),
            unchecked_warned_at: AtomicU64::new(0),
            unchecked_wait_ms: AtomicU64::new(UNCHECKED_WAIT_MS),
            tiles: crate::map_tiles::Tiles::default(),
        }
    }

    /// The relay's base URL.
    pub fn url(&self) -> String {
        self.base.read().clone()
    }

    /// Points this server at another relay (tests, `wrangler dev`).
    pub fn set_url(&self, url: &str) {
        *self.base.write() = url.trim_end_matches('/').to_owned();
    }

    /// How long the relay's "couldn't check your sign-in" is waited out (tests).
    pub fn set_unchecked_wait(&self, wait: Duration) {
        self.unchecked_wait_ms.store(
            u64::try_from(wait.as_millis()).unwrap_or(UNCHECKED_WAIT_MS),
            Ordering::Release,
        );
    }

    /// Who's told of a 401 or a 5xx (the feed), once.
    pub fn on_refused(&self, hook: RefusedHook) {
        let _ = self.refused.set(hook);
    }

    /// The HTTP client relay calls share (cloud.rs's presigned requests use their own).
    pub fn http(&self) -> reqwest::Client {
        self.line.client()
    }

    pub fn reach(&self) -> Reach {
        self.reach.lock().clone()
    }

    /// A request that couldn't reach the relay.
    pub fn note_unreachable(&self, said: &str) {
        let mut reach = self.reach.lock();
        reach.failed_at = now_ms();
        reach.failed = said.to_owned();
        drop(reach);
        self.outages
            .failed(crate::outages::Destination::Relay, said);
    }

    /// A request the relay answered (any status).
    pub fn note_answered(&self) {
        self.reach.lock().answered_at = now_ms();
        self.outages.answered(crate::outages::Destination::Relay);
    }

    /// `EDIT_RELAY_TOKEN`, when set: tests and local relays.
    pub fn env_token(&self) -> Option<String> {
        self.accounts.relay_token()
    }

    /// Whether cloud calls can work: someone is signed in (a sign-in kept, even while it's renewed), or
    /// `EDIT_RELAY_TOKEN` is set.
    pub fn cloud_enabled(&self) -> bool {
        self.env_token().is_some() || self.accounts.has_session()
    }

    /// The signed-in person's access token, waited for while it's restored or renewed, else `EDIT_RELAY_TOKEN`.
    pub async fn token(&self) -> Option<String> {
        if let Some(held) = self.accounts.access_token() {
            return Some(held);
        }
        if let Some(ready) = self.accounts.token_when_ready().await {
            return Some(ready);
        }
        self.env_token()
    }

    /// The headers a call made outside `ask` sends: the token waited for as `ask` does.
    pub async fn signed_headers(&self) -> Result<HeaderMap, String> {
        auth_headers(self.token().await.as_deref())
    }

    /// The relay's `/health` (no sign-in needed), within `timeout`; `None` when it can't be reached.
    pub async fn health(&self, timeout: Duration) -> Option<Health> {
        let url = format!("{}/health", self.url());
        let down = self.outages.down(crate::outages::Destination::Relay);
        let client = if down {
            self.alone.clone()
        } else {
            self.http()
        };
        match service::request(
            &client,
            SERVICE,
            Method::GET,
            &url,
            HeaderMap::new(),
            None,
            timeout,
        )
        .await
        {
            Ok(answer) => {
                self.note_answered();
                let body = serde_json::from_slice::<Value>(&answer.body).ok();
                let ok = (200..300).contains(&answer.status)
                    && body.as_ref().and_then(|body| body.get("ok")) != Some(&Value::Bool(false));
                let maps = body
                    .as_ref()
                    .and_then(|body| body.get("maps"))
                    .and_then(Value::as_bool);
                Some(Health { ok, maps })
            }
            Err(error) => {
                self.note_unreachable(&format!("{UNREACHABLE}: {}", error.message()));
                None
            }
        }
    }

    /// Whether the relay answers now.
    pub async fn answers(&self, timeout: Duration) -> bool {
        self.health(timeout).await.is_some_and(|health| health.ok)
    }

    /// A call that waits on the sign-in's renewal: temporary, as a relay out of reach is, so it's tried again and
    /// nothing says "Sign in".
    fn renewing(&self) -> ServiceError {
        ServiceError::Unreachable {
            service: SERVICE.to_owned(),
            message: format!("{UNREACHABLE}: {}", self.accounts.renewal_words()),
        }
    }

    /// Waits with every other caller while the relay can't check the sign-in.
    async fn wait_for_unchecked(&self, route: &str, unchecked: u64) {
        let now = now_ms();
        let until = {
            let mut until = self.unchecked_until.lock();
            if *until <= now {
                *until = now + (1000 * unchecked).min(5000);
                let warned = self.unchecked_warned_at.load(Ordering::Acquire);
                let most = self.unchecked_wait_ms.load(Ordering::Acquire);
                if now.saturating_sub(warned) >= most {
                    self.unchecked_warned_at.store(now, Ordering::Release);
                    diag::warn(
                        "relay",
                        &format!(
                            "{route}: the relay couldn't check the sign-in; asking again for up to {} s",
                            most / 1000
                        ),
                    );
                }
            }
            *until
        };
        tokio::time::sleep(Duration::from_millis(until.saturating_sub(now))).await;
    }

    /// One request to the relay (`base`: another relay than this Edit's); any status is answered.
    pub async fn ask(
        &self,
        method: Method,
        route: &str,
        body: Option<&Value>,
        timeout: Duration,
        base: Option<&str>,
    ) -> Result<Answer, ServiceError> {
        let began = now_ms();
        let base = base.map_or_else(|| self.url(), |base| base.trim_end_matches('/').to_owned());
        let env = self.env_token();
        let mut again = false;
        let mut unchecked = 0;
        loop {
            let used = self.token().await;
            if used.is_none() && self.accounts.renewal_under_way() {
                return Err(self.renewing());
            }
            let mut headers = auth_headers(used.as_deref())
                .map_err(|message| ServiceError::invalid(SERVICE, message))?;
            let payload = body.map(|body| {
                headers.insert("content-type", HeaderValue::from_static("application/json"));
                body.to_string().into_bytes()
            });
            let asked = service::request(
                &self.http(),
                SERVICE,
                method.clone(),
                &format!("{base}{route}"),
                headers,
                payload,
                timeout,
            )
            .await;
            let answer = match asked {
                Ok(answer) => {
                    self.note_answered();
                    answer
                }
                Err(ServiceError::TimedOut { after_ms, .. }) => {
                    let error = ServiceError::TimedOut {
                        service: SERVICE.to_owned(),
                        after_ms,
                        message: format!(
                            "{UNREACHABLE}: it didn't answer within {} s",
                            (after_ms + 500) / 1000
                        ),
                    };
                    self.note_unreachable(error.message());
                    return Err(error);
                }
                Err(error) => {
                    self.note_unreachable(error.message());
                    return Err(error);
                }
            };
            let most = self.unchecked_wait_ms.load(Ordering::Acquire);
            if sign_in_unchecked(&answer) && now_ms().saturating_sub(began) < most {
                unchecked += 1;
                self.wait_for_unchecked(route, unchecked).await;
                continue;
            }
            let personal = used.is_some() && used != env;
            if answer.status == 401 && !again && personal {
                if let Some(used) = used.as_deref() {
                    if self.accounts.renew_refused(used).await {
                        again = true;
                        continue;
                    }
                }
            }
            if answer.status == 401 && used != env && self.accounts.renewal_under_way() {
                return Err(self.renewing());
            }
            if !sign_in_unchecked(&answer) {
                self.unchecked_warned_at.store(0, Ordering::Release);
            }
            if answer.status == 401 || answer.status >= 500 {
                if let Some(hook) = self.refused.get() {
                    hook(route, answer.status);
                }
            }
            return Ok(answer);
        }
    }

    /// A relay request whose answer is JSON: anything but a 200 is `Refused` in the relay's words.
    pub async fn json(
        &self,
        method: Method,
        route: &str,
        body: Option<&Value>,
        feature: &str,
        timeout: Duration,
    ) -> Result<Value, ServiceError> {
        let answer = self.ask(method, route, body, timeout, None).await?;
        if answer.status != 200 {
            return Err(ServiceError::Refused {
                service: SERVICE.to_owned(),
                status: answer.status,
                retry_after_ms: answer.retry_after_ms(),
                message: failure(answer.status, &answer.body, feature),
            });
        }
        serde_json::from_slice::<Value>(&answer.body)
            .map_err(|error| ServiceError::invalid(SERVICE, format!("the relay's answer: {error}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_say_the_relays_words() {
        assert_eq!(failure(500, br#"{"error":"boom"}"#, "x"), "boom (500)");
        assert_eq!(failure(502, b"bad gateway", "x"), "bad gateway (502)");
        assert_eq!(
            failure(404, br#"{"error":"not found"}"#, "channels"),
            "Edit's relay doesn't do channels yet (it needs deploying)."
        );
    }

    #[test]
    fn tokens_that_could_add_headers_are_refused() {
        assert!(auth_headers(Some("a\nb")).is_err());
        assert!(auth_headers(None).unwrap().is_empty());
        assert_eq!(
            auth_headers(Some("abc")).unwrap()["authorization"],
            "Bearer abc"
        );
    }
}
