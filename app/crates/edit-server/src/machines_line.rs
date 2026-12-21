//! The farm's and remote support's line to the cloud (machines_line.ts): every call goes through Edit's relay
//! (`POST /v1/machines/call`), and every live answer comes on one WebSocket per relay to its `Machines` object
//! (`/v1/machines/socket`, the token in the Authorization header, never the URL), so the store behind them can be
//! switched in the relay alone.
//!
//! A watch hears its query's answers until stopped, whatever happens to the socket:
//! - It reads the answer itself (an HTTP call, authoritative) when it starts, when the socket opens again after a
//!   drop, when the computer wakes, and when the sign-in changes; then it takes what the socket pushes. An answer read
//!   that way is dropped if the socket brought a newer one meanwhile.
//! - While the line isn't healthy (the socket closed or connecting, a ping unanswered for `pong`, or `Machines` saying
//!   its own line to the store is down), every watch is read again every 15–20 s.
//! - A pushed answer lost on a connection that stays open is seen at the next pong, which carries the number of each
//!   watch's last answer: a newer one than this side has is asked for again (`resend`); one the server lacks is
//!   subscribed again.
//! - The socket that closes is made again after a backoff (1 s, then longer, at most 30 s); 4001 (the sign-in ended)
//!   renews the token first. One unanswered ping closes it.
//! - An error from the query itself (the store said so) ends the watch.
//!
//! The same socket carries the team's feed (team_feed.rs): `{t: "hello", feed: true}` as it opens, then
//! `{t: "changed", topics}` after each write. `follow` hears them (and keeps the line open as a watch does);
//! `feed_live` says whether they can be trusted now. A socket opened again after a drop tells its followers that
//! anything may have changed (`None`).
//! A signed-in Edit also announces its own storage root and project holder on that socket. A backfill frame asks
//! that Edit to upload missing footage for a cloud project it already has. Older relays ignore the announcement.
//!
//! Each line is one task (its actor) holding the socket; every wait in it names what ends it: the ticker's next tick,
//! the socket's next message or close, a command, the reconnect timer, a read's answer.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use parking_lot::{Mutex, RwLock};
use reqwest::Method;
use serde_json::{json, Map, Value};
use sha1::Digest;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::protocol::{frame::coding::CloseCode, CloseFrame, Role};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use crate::files::now_ms;
use crate::{diag, App};

/// How long one call waits for its answer.
pub const CALL: Duration = Duration::from_secs(25);
/// The line down this long is said in the computer's report (remote_actions.rs `self_check`).
const SAID_DOWN_MS: u64 = 2 * 60_000;
const SIGN_IN_FIRST: &str = "Sign in to Edit first.";

/// How long things take (tests make them short).
#[derive(Clone, Debug)]
pub struct Times {
    /// How often the line looks at itself: pings due, a pong missing, reads due, a wake.
    pub tick: u64,
    /// A ping every this long on an open socket.
    pub ping: u64,
    /// A ping unanswered this long closes the socket.
    pub pong: u64,
    /// The waits before connecting again, one after another; the last repeats.
    pub backoff: Vec<u64>,
    /// With nothing watched for this long, the socket is closed.
    pub idle: u64,
    /// How often each watch is read while the line isn't healthy (`None`: by area and query, 15–20 s).
    pub fallback: Option<u64>,
    /// A socket not open this long after it was asked for is closed and asked for again.
    pub connect: u64,
}

impl Default for Times {
    fn default() -> Self {
        Self {
            tick: 5_000,
            ping: 20_000,
            pong: 10_000,
            backoff: vec![1_000, 2_000, 5_000, 10_000, 20_000, 30_000],
            idle: 30_000,
            fallback: None,
            connect: 10_000,
        }
    }
}

fn fallback_ms(area: &str, name: &str) -> u64 {
    match (area, name) {
        ("support", "pending") => 20_000,
        _ => 15_000,
    }
}

/// Why a call failed: the store's own words (the function threw), or the line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallError {
    StoreSaid(String),
    Line(String),
}

impl CallError {
    pub fn message(&self) -> &str {
        match self {
            Self::StoreSaid(said) | Self::Line(said) => said,
        }
    }
}

/// One call through `base`'s relay: the store's answer, or its words.
pub async fn call(
    app: &App,
    base: &str,
    area: &str,
    kind: &str,
    name: &str,
    args: &Value,
) -> Result<Value, CallError> {
    if !app.relay.cloud_enabled() {
        return Err(CallError::Line(SIGN_IN_FIRST.to_owned()));
    }
    let body = json!({ "area": area, "kind": kind, "name": name, "args": args });
    let answer = app
        .relay
        .ask(
            Method::POST,
            "/v1/machines/call",
            Some(&body),
            CALL,
            Some(base),
        )
        .await
        .map_err(|error| CallError::Line(error.message().to_owned()))?;
    if answer.status != 200 {
        return Err(CallError::Line(crate::relay::failure(
            answer.status,
            &answer.body,
            "the farm and remote support",
        )));
    }
    let parsed: Value = serde_json::from_slice(&answer.body)
        .map_err(|_| CallError::Line("The relay's answer for the farm wasn't JSON.".to_owned()))?;
    match parsed.get("status").and_then(Value::as_str) {
        Some("success") => Ok(parsed.get("value").cloned().unwrap_or(Value::Null)),
        Some("error") => Err(CallError::StoreSaid(
            parsed
                .get("errorMessage")
                .and_then(Value::as_str)
                .unwrap_or("unknown error")
                .to_owned(),
        )),
        _ => Err(CallError::Line(
            "The relay's answer for the farm had no value.".to_owned(),
        )),
    }
}

pub type OnValue = Arc<dyn Fn(Value) + Send + Sync>;
pub type OnError = Arc<dyn Fn(String) + Send + Sync>;
pub type Follower = Arc<dyn Fn(Option<Vec<String>>) + Send + Sync>;

enum Command {
    Watch {
        id: String,
        area: String,
        name: String,
        args: Value,
        on_value: OnValue,
        on_error: OnError,
    },
    Unwatch(String),
    Follow(u64, Follower, Arc<AtomicBool>),
    Unfollow(u64),
    Read {
        id: String,
        began: u64,
        result: Result<Value, CallError>,
    },
    Close,
}

/// What the line's state says to those outside its task.
#[derive(Clone, Debug, Default)]
struct Shown {
    open: bool,
    upstream: bool,
    ping_at: u64,
    pong_at: u64,
    pong_ms: u64,
    feed: bool,
    down_since: Option<u64>,
    watches: usize,
}

impl Shown {
    fn healthy(&self, now: u64) -> bool {
        self.open
            && self.upstream
            && !(self.ping_at > self.pong_at && now.saturating_sub(self.ping_at) > self.pong_ms)
    }
}

/// One relay's line.
pub struct Line {
    pub base: String,
    commands: Mutex<Option<mpsc::UnboundedSender<Command>>>,
    shown: Arc<Mutex<Shown>>,
    next: AtomicU64,
    app: Weak<App>,
    times: Times,
}

/// A watch until dropped (or `stop`).
pub struct WatchHandle {
    line: Weak<Line>,
    id: String,
}

impl WatchHandle {
    pub fn stop(&self) {
        if let Some(line) = self.line.upgrade() {
            line.send(Command::Unwatch(self.id.clone()));
        }
    }
}

impl Drop for WatchHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A follower of the team's feed until dropped.
pub struct FollowHandle {
    line: Weak<Line>,
    id: u64,
    registered: Arc<AtomicBool>,
}

impl FollowHandle {
    // Another watch may have opened this socket before the team feed
    // started. Keep polling until the actor can deliver notices to us.
    pub fn live(&self) -> bool {
        self.registered.load(Ordering::Acquire)
            && self.line.upgrade().is_some_and(|line| line.feed_live())
    }
}

impl Drop for FollowHandle {
    fn drop(&mut self) {
        if let Some(line) = self.line.upgrade() {
            line.send(Command::Unfollow(self.id));
        }
    }
}

impl Line {
    /// Whether pushes can be trusted now: the socket open, its last ping answered, and `Machines`' own line up.
    pub fn healthy(&self) -> bool {
        self.shown.lock().healthy(now_ms())
    }

    /// Whether the team's feed is live now: its relay sends it, and the line is healthy.
    pub fn feed_live(&self) -> bool {
        let shown = self.shown.lock();
        shown.feed && shown.healthy(now_ms())
    }

    /// How many watches it holds.
    pub fn watching(&self) -> usize {
        self.shown.lock().watches
    }

    /// Since when it hasn't been healthy, while it holds watches.
    pub fn down_since(&self) -> Option<u64> {
        self.shown.lock().down_since
    }

    fn send(self: &Arc<Self>, command: Command) {
        let mut commands = self.commands.lock();
        let command = match commands.as_ref() {
            Some(sender) => match sender.send(command) {
                Ok(()) => return,
                Err(mpsc::error::SendError(command)) => command,
            },
            None => command,
        };
        if matches!(
            command,
            Command::Unwatch(_) | Command::Unfollow(_) | Command::Close
        ) {
            return;
        }
        // The task ended (idle): a new one for what's asked now.
        let (sender, receiver) = mpsc::unbounded_channel();
        let _ = sender.send(command);
        *commands = Some(sender.clone());
        drop(commands);
        let actor = Actor::new(Arc::downgrade(self), sender, receiver);
        tokio::spawn(actor.run());
    }

    /// Hears `name`'s answers (`area`: "farm" or "support") until the handle is dropped or the store ends it.
    pub fn watch(
        self: &Arc<Self>,
        area: &str,
        name: &str,
        args: Value,
        on_value: OnValue,
        on_error: OnError,
    ) -> WatchHandle {
        let id = format!("w{}", self.next.fetch_add(1, Ordering::Relaxed) + 1);
        self.send(Command::Watch {
            id: id.clone(),
            area: area.to_owned(),
            name: name.to_owned(),
            args,
            on_value,
            on_error,
        });
        WatchHandle {
            line: Arc::downgrade(self),
            id,
        }
    }

    /// Hears the team's feed (topics, or `None` for anything) until the handle is dropped; keeps the line open.
    pub fn follow(self: &Arc<Self>, listener: Follower) -> FollowHandle {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let registered = Arc::new(AtomicBool::new(false));
        self.send(Command::Follow(id, listener, Arc::clone(&registered)));
        FollowHandle {
            registered,
            line: Arc::downgrade(self),
            id,
        }
    }

    /// Closes everything and forgets every watch and follower (Edit quitting, tests).
    pub fn close(self: &Arc<Self>) {
        self.send(Command::Close);
        *self.commands.lock() = None;
    }
}

/// Every relay's line, made when first needed.
#[derive(Default)]
pub struct Lines {
    lines: Mutex<HashMap<String, Arc<Line>>>,
    times: RwLock<Times>,
}

impl Lines {
    /// Tests: how long things take, for the lines made from now on.
    pub fn set_times(&self, change: impl FnOnce(&mut Times)) {
        change(&mut self.times.write());
    }

    /// Closes every line (Edit quitting, tests).
    pub fn close_all(&self) {
        let all: Vec<Arc<Line>> = self.lines.lock().drain().map(|(_, line)| line).collect();
        for line in all {
            line.close();
        }
    }
}

/// The line to `base`'s relay (one per relay).
pub fn line(app: &Arc<App>, base: &str) -> Arc<Line> {
    let base = base.trim_end_matches('/').to_owned();
    let times = app.machines.times.read().clone();
    let mut lines = app.machines.lines.lock();
    Arc::clone(lines.entry(base.clone()).or_insert_with(|| {
        Arc::new(Line {
            base,
            commands: Mutex::new(None),
            shown: Arc::new(Mutex::new(Shown {
                pong_ms: times.pong,
                upstream: true,
                ..Shown::default()
            })),
            next: AtomicU64::new(0),
            app: Arc::downgrade(app),
            times,
        })
    }))
}

/// Lines down long enough to say so (remote_actions.rs `self_check`): what's watched still comes, by reads.
pub fn report(app: &App) -> Vec<String> {
    let now = now_ms();
    let lines: Vec<Arc<Line>> = app.machines.lines.lock().values().cloned().collect();
    lines
        .iter()
        .filter_map(|one| {
            let shown = one.shown.lock().clone();
            let since = shown.down_since?;
            (shown.watches > 0 && now.saturating_sub(since) >= SAID_DOWN_MS).then(|| {
                format!(
                    "The live line for the farm and remote support ({}) has been down {} min: what it watches is read every 15–20 s meanwhile, and it connects again by itself.",
                    one.base,
                    (now.saturating_sub(since) + 30_000) / 60_000
                )
            })
        })
        .collect()
}

// ── The socket ──

type Socket = WebSocketStream<reqwest::Upgraded>;
type Connecting = Pin<Box<dyn Future<Output = Result<Socket, String>> + Send>>;

fn client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .http1_only()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_default()
    })
}

/// The socket to `url` (http or https), the token in the Authorization header: an HTTP/1.1 upgrade over reqwest's
/// connection (its TLS), the server's accept checked.
pub(crate) async fn open_socket(
    url: String,
    token: String,
    device: Option<&str>,
) -> Result<Socket, String> {
    let mut key = [0_u8; 16];
    getrandom::fill(&mut key).map_err(|error| error.to_string())?;
    let key = base64::engine::general_purpose::STANDARD.encode(key);
    let request = client().get(&url);
    let request = match device {
        Some(id) => request.header("x-edit-device", id),
        None => request,
    };
    let answer = request
        .header("connection", "Upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", &key)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|error| crate::service::words(&error))?;
    if answer.status().as_u16() != 101 {
        return Err(format!("the relay answered {}", answer.status().as_u16()));
    }
    let mut hasher = sha1::Sha1::new();
    hasher.update(key.as_bytes());
    hasher.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let expected = base64::engine::general_purpose::STANDARD.encode(hasher.finalize());
    let accepted = answer
        .headers()
        .get("sec-websocket-accept")
        .and_then(|value| value.to_str().ok());
    if accepted != Some(expected.as_str()) {
        return Err("the relay's socket answered with the wrong accept".to_owned());
    }
    let upgraded = answer
        .upgrade()
        .await
        .map_err(|error| crate::service::words(&error))?;
    Ok(WebSocketStream::from_raw_socket(upgraded, Role::Client, None).await)
}

struct Watch {
    area: String,
    name: String,
    args: Value,
    on_value: OnValue,
    on_error: OnError,
    every: u64,
    seq: u64,
    pushed_at: u64,
    read_at: u64,
    reading: bool,
}

struct Actor {
    line: Weak<Line>,
    me: mpsc::UnboundedSender<Command>,
    commands: mpsc::UnboundedReceiver<Command>,
    watches: HashMap<String, Watch>,
    followers: HashMap<u64, Follower>,
    socket: Option<Socket>,
    connecting: Option<Connecting>,
    connecting_at: u64,
    reconnect_at: Option<u64>,
    tries: usize,
    was_open: bool,
    reopened: bool,
    as_person: Option<String>,
    ping_n: u64,
    last_tick: u64,
    idle_since: Option<u64>,
    warned_at: u64,
    sessions: Option<tokio::sync::broadcast::Receiver<crate::accounts::SessionChange>>,
}

enum Woke {
    Command(Option<Command>),
    Heard(Option<Result<Message, String>>),
    Opened(Result<Socket, String>),
    Tick,
    Reconnect,
    Session(crate::accounts::SessionChange),
}

impl Actor {
    fn new(
        line: Weak<Line>,
        me: mpsc::UnboundedSender<Command>,
        commands: mpsc::UnboundedReceiver<Command>,
    ) -> Self {
        Self {
            line,
            me,
            commands,
            watches: HashMap::new(),
            followers: HashMap::new(),
            socket: None,
            connecting: None,
            connecting_at: 0,
            reconnect_at: None,
            tries: 0,
            was_open: false,
            reopened: false,
            as_person: None,
            ping_n: 0,
            last_tick: now_ms(),
            idle_since: None,
            warned_at: 0,
            sessions: None,
        }
    }

    fn shown<T>(&self, look: impl FnOnce(&mut Shown) -> T) -> Option<T> {
        let line = self.line.upgrade()?;
        let mut shown = line.shown.lock();
        Some(look(&mut shown))
    }

    fn times(&self) -> Times {
        self.line
            .upgrade()
            .map(|line| line.times.clone())
            .unwrap_or_default()
    }

    fn busy(&self) -> bool {
        !self.watches.is_empty() || !self.followers.is_empty()
    }

    fn note(&mut self, said: &str) {
        let now = now_ms();
        if now.saturating_sub(self.warned_at) < 60_000 {
            return;
        }
        self.warned_at = now;
        let base = self
            .line
            .upgrade()
            .map(|line| line.base.clone())
            .unwrap_or_default();
        diag::warn("machines", &format!("{base}: {said}"));
    }

    async fn run(mut self) {
        let tick = self.times().tick;
        let mut ticker = tokio::time::interval(Duration::from_millis(tick.max(1)));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        if let Some(line) = self.line.upgrade() {
            if let Some(app) = line.app.upgrade() {
                self.sessions = Some(app.accounts.subscribe());
            }
        }
        loop {
            let woke = {
                let reconnect = self.reconnect_at.map(|at| {
                    tokio::time::sleep(Duration::from_millis(at.saturating_sub(now_ms())))
                });
                let commands = &mut self.commands;
                let socket = &mut self.socket;
                let connecting = &mut self.connecting;
                let sessions = &mut self.sessions;
                tokio::select! {
                    command = commands.recv() => Woke::Command(command),
                    heard = async {
                        match socket.as_mut() {
                            Some(socket) => socket.next().await.map(|one| one.map_err(|error| error.to_string())),
                            None => std::future::pending().await,
                        }
                    } => Woke::Heard(heard),
                    opened = async {
                        match connecting.as_mut() {
                            Some(connecting) => connecting.await,
                            None => std::future::pending().await,
                        }
                    } => Woke::Opened(opened),
                    () = async {
                        match reconnect {
                            Some(sleep) => sleep.await,
                            None => std::future::pending().await,
                        }
                    } => Woke::Reconnect,
                    change = async {
                        match sessions.as_mut() {
                            Some(sessions) => loop {
                                match sessions.recv().await {
                                    Ok(change) => break change,
                                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                                    Err(_) => std::future::pending::<()>().await,
                                }
                            },
                            None => std::future::pending().await,
                        }
                    } => Woke::Session(change),
                    _ = ticker.tick() => Woke::Tick,
                }
            };
            let going = match woke {
                Woke::Command(None) => false,
                Woke::Command(Some(command)) => self.command(command).await,
                Woke::Heard(heard) => {
                    self.heard(heard).await;
                    true
                }
                Woke::Opened(opened) => {
                    self.connecting = None;
                    self.opened(opened).await;
                    true
                }
                Woke::Reconnect => {
                    self.reconnect_at = None;
                    self.connect();
                    true
                }
                Woke::Session(change) => {
                    self.session(change).await;
                    true
                }
                Woke::Tick => self.tick().await,
            };
            self.shown(|shown| shown.watches = self.watches.len());
            if !going || self.line.strong_count() == 0 {
                self.stop().await;
                return;
            }
        }
    }

    async fn send(&mut self, message: Value) {
        let open = self.shown(|shown| shown.open).unwrap_or(false);
        let Some(socket) = self.socket.as_mut() else {
            return;
        };
        if !open {
            return;
        }
        if socket
            .send(Message::text(message.to_string()))
            .await
            .is_err()
        {
            self.drop_socket(1000, "").await;
        }
    }

    async fn command(&mut self, command: Command) -> bool {
        match command {
            Command::Watch {
                id,
                area,
                name,
                args,
                on_value,
                on_error,
            } => {
                let every = self
                    .times()
                    .fallback
                    .unwrap_or_else(|| fallback_ms(&area, &name));
                let sub = json!({ "t": "sub", "id": id, "area": area, "name": name, "args": args });
                self.watches.insert(
                    id.clone(),
                    Watch {
                        area,
                        name,
                        args,
                        on_value,
                        on_error,
                        every,
                        seq: 0,
                        pushed_at: 0,
                        read_at: 0,
                        reading: false,
                    },
                );
                self.idle_since = None;
                self.start();
                self.send(sub).await;
                self.read(&id);
            }
            Command::Unwatch(id) => {
                if self.watches.remove(&id).is_some() {
                    self.send(json!({ "t": "unsub", "id": id })).await;
                    if !self.busy() {
                        self.idle_since = Some(now_ms());
                    }
                }
            }
            Command::Follow(id, listener, registered) => {
                self.followers.insert(id, listener);
                registered.store(true, Ordering::Release);
                self.idle_since = None;
                self.start();
            }
            Command::Unfollow(id) => {
                if self.followers.remove(&id).is_some() && !self.busy() {
                    self.idle_since = Some(now_ms());
                }
            }
            Command::Read { id, began, result } => self.read_done(&id, began, result),
            Command::Close => {
                self.watches.clear();
                self.followers.clear();
                return false;
            }
        }
        true
    }

    fn start(&mut self) {
        if self.socket.is_none() && self.connecting.is_none() && self.reconnect_at.is_none() {
            self.connect();
        }
    }

    fn connect(&mut self) {
        if self.socket.is_some() || self.connecting.is_some() || !self.busy() {
            return;
        }
        let Some(line) = self.line.upgrade() else {
            return;
        };
        let Some(app) = line.app.upgrade() else {
            return;
        };
        let token = app
            .accounts
            .access_token()
            .or_else(|| app.relay.env_token());
        let Some(token) = token else {
            self.later();
            return;
        };
        let url = format!(
            "{}/v1/machines/socket",
            line.base
                .strip_prefix("http")
                .map_or(line.base.clone(), |rest| format!("http{rest}"))
        );
        self.as_person = app.accounts.person().map(|person| person.sub);
        self.connecting_at = now_ms();
        let limit = Duration::from_millis(self.times().connect.max(1));
        self.connecting = Some(Box::pin(async move {
            match tokio::time::timeout(limit, open_socket(url, token, None)).await {
                Ok(opened) => opened,
                Err(_) => Err(format!(
                    "the line didn't open in {} s; connecting again",
                    limit.as_secs()
                )),
            }
        }));
    }

    async fn opened(&mut self, opened: Result<Socket, String>) {
        let socket = match opened {
            Ok(socket) => socket,
            Err(why) => {
                self.note(&format!("the line couldn't be opened: {why}"));
                self.shown(|shown| shown.down_since.get_or_insert(now_ms()).to_owned());
                self.later();
                return;
            }
        };
        if !self.busy() {
            let mut socket = socket;
            let _ = socket.close(None).await;
            return;
        }
        let again = self.was_open;
        self.socket = Some(socket);
        self.was_open = true;
        self.tries = 0;
        self.reopened = again;
        let now = now_ms();
        self.shown(|shown| {
            shown.open = true;
            shown.upstream = true;
            shown.ping_at = 0;
            shown.pong_at = now;
            shown.feed = false;
        });
        if let Some(app) = self.backfill_app() {
            self.send(crate::cloud_media::recover::address(&app)).await;
        }
        let subs: Vec<Value> = self
            .watches
            .iter_mut()
            .map(|(id, watch)| {
                watch.seq = 0;
                json!({ "t": "sub", "id": id, "area": watch.area, "name": watch.name, "args": watch.args })
            })
            .collect();
        for sub in subs {
            self.send(sub).await;
        }
        if again {
            self.read_all();
        }
    }

    /// Connects again after the backoff (nothing if nothing is watched then).
    fn later(&mut self) {
        if self.reconnect_at.is_some() || !self.busy() {
            return;
        }
        let backoff = self.times().backoff;
        let wait = backoff
            .get(self.tries.min(backoff.len().saturating_sub(1)))
            .copied()
            .unwrap_or(1_000);
        self.tries += 1;
        self.reconnect_at = Some(now_ms() + wait);
    }

    /// Closes the socket (made again after the backoff while anything is watched).
    async fn drop_socket(&mut self, code: u16, reason: &str) {
        let socket = self.socket.take();
        self.connecting = None;
        self.shown(|shown| {
            shown.open = false;
            shown.feed = false;
            shown.down_since.get_or_insert(now_ms());
        });
        if let Some(mut socket) = socket {
            let _ = socket
                .close(Some(CloseFrame {
                    code: CloseCode::from(code),
                    reason: reason.to_owned().into(),
                }))
                .await;
        }
        self.later();
    }

    fn backfill_app(&self) -> Option<Arc<App>> {
        let line = self.line.upgrade()?;
        let app = line.app.upgrade()?;
        let person = app.accounts.person()?;
        (line.base == app.relay.url() && self.as_person.as_deref() == Some(&person.sub))
            .then_some(app)
    }

    async fn heard(&mut self, heard: Option<Result<Message, String>>) {
        let message = match heard {
            Some(Ok(Message::Text(text))) => text.to_string(),
            Some(Ok(Message::Close(frame))) => {
                let (code, reason) = frame.map_or((1005, String::new()), |frame| {
                    (u16::from(frame.code), frame.reason.to_string())
                });
                self.closed(code, &reason).await;
                return;
            }
            Some(Ok(_)) => return,
            Some(Err(why)) => {
                self.note(&format!("the line broke: {why}"));
                self.closed(1006, "").await;
                return;
            }
            None => {
                self.closed(1006, "").await;
                return;
            }
        };
        let Ok(message) = serde_json::from_str::<Map<String, Value>>(&message) else {
            return;
        };
        let kind = message.get("t").and_then(Value::as_str).unwrap_or("");
        let id = message
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        match kind {
            "backfill" => {
                if let (Some(app), Some(project)) = (
                    self.backfill_app(),
                    message.get("project").and_then(Value::as_str),
                ) {
                    crate::cloud_media::recover::received(&app, project);
                }
            }
            "value" => {
                let Some(seq) = message.get("seq").and_then(Value::as_u64) else {
                    return;
                };
                let Some(watch) = self.watches.get_mut(&id) else {
                    return;
                };
                if seq <= watch.seq {
                    return;
                }
                watch.seq = seq;
                watch.pushed_at = now_ms();
                let value = message.get("value").cloned().unwrap_or(Value::Null);
                (watch.on_value)(value);
            }
            "error" => {
                let said = message
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("the watch ended")
                    .to_owned();
                self.end(&id, said).await;
            }
            "pong" => {
                let upstream = message.get("upstream") != Some(&Value::Bool(false));
                let now = now_ms();
                self.shown(|shown| {
                    shown.pong_at = now;
                    shown.upstream = upstream;
                });
                let seqs = message
                    .get("seqs")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                let mut out = Vec::new();
                for (id, watch) in &self.watches {
                    match seqs.get(id).and_then(Value::as_u64) {
                        None => out.push(json!({ "t": "sub", "id": id, "area": watch.area, "name": watch.name, "args": watch.args })),
                        Some(there) if there > watch.seq => out.push(json!({ "t": "resend", "id": id })),
                        Some(_) => {}
                    }
                }
                for one in out {
                    self.send(one).await;
                }
            }
            "hello" => {
                let feed = message.get("feed") == Some(&Value::Bool(true));
                self.shown(|shown| shown.feed = feed);
                if feed && self.reopened {
                    self.told(None);
                }
            }
            "changed" => {
                if let Some(topics) = message.get("topics").and_then(Value::as_array) {
                    let topics = topics
                        .iter()
                        .filter_map(|one| one.as_str().map(str::to_owned))
                        .collect();
                    self.told(Some(topics));
                }
            }
            "need-token" => {
                let Some(app) = self.line.upgrade().and_then(|line| line.app.upgrade()) else {
                    return;
                };
                app.accounts.renew().await;
                if let Some(token) = app
                    .accounts
                    .access_token()
                    .or_else(|| app.relay.env_token())
                {
                    self.send(json!({ "t": "auth", "token": token })).await;
                }
            }
            _ => {}
        }
    }

    async fn closed(&mut self, code: u16, reason: &str) {
        self.socket = None;
        self.shown(|shown| {
            shown.open = false;
            shown.feed = false;
            shown.down_since.get_or_insert(now_ms());
        });
        if code == 4001 {
            if let Some(app) = self.line.upgrade().and_then(|line| line.app.upgrade()) {
                tokio::spawn(async move { app.accounts.renew().await });
            }
        }
        if code != 1000 {
            let reason = if reason.is_empty() {
                String::new()
            } else {
                format!(": {reason}")
            };
            let reads = if self.watches.is_empty() {
                String::new()
            } else {
                let every = self
                    .watches
                    .values()
                    .map(|watch| watch.every)
                    .min()
                    .unwrap_or(60_000)
                    .min(60_000);
                format!(
                    "; watches are read every ~{} s until it's back",
                    every / 1000
                )
            };
            self.note(&format!("the line closed ({code}{reason}){reads}"));
        }
        self.later();
    }

    fn told(&self, topics: Option<Vec<String>>) {
        for listener in self.followers.values() {
            listener(topics.clone());
        }
    }

    async fn end(&mut self, id: &str, said: String) {
        if let Some(watch) = self.watches.remove(id) {
            self.send(json!({ "t": "unsub", "id": id })).await;
            if !self.busy() {
                self.idle_since = Some(now_ms());
            }
            (watch.on_error)(said);
        }
    }

    /// An authoritative read over HTTP; its answer comes back as a command.
    fn read(&mut self, id: &str) {
        let Some(line) = self.line.upgrade() else {
            return;
        };
        let Some(watch) = self.watches.get_mut(id) else {
            return;
        };
        if watch.reading {
            return;
        }
        watch.reading = true;
        let began = now_ms();
        watch.read_at = began;
        let (area, name, args) = (watch.area.clone(), watch.name.clone(), watch.args.clone());
        let (me, id, base, app) = (
            self.me.clone(),
            id.to_owned(),
            line.base.clone(),
            line.app.clone(),
        );
        tokio::spawn(async move {
            let Some(app) = app.upgrade() else { return };
            let result = call(&app, &base, &area, "query", &name, &args).await;
            let _ = me.send(Command::Read { id, began, result });
        });
    }

    fn read_done(&mut self, id: &str, began: u64, result: Result<Value, CallError>) {
        let Some(watch) = self.watches.get_mut(id) else {
            return;
        };
        watch.reading = false;
        match result {
            Ok(value) => {
                if watch.pushed_at <= began {
                    (watch.on_value)(value);
                }
            }
            Err(CallError::StoreSaid(said)) => {
                if let Some(watch) = self.watches.remove(id) {
                    if !self.busy() {
                        self.idle_since = Some(now_ms());
                    }
                    (watch.on_error)(said);
                }
            }
            Err(CallError::Line(why)) => {
                let (area, name) = (watch.area.clone(), watch.name.clone());
                self.note(&format!("reading {area} {name}: {why}"));
            }
        }
    }

    fn read_all(&mut self) {
        let ids: Vec<String> = self.watches.keys().cloned().collect();
        for id in ids {
            self.read(&id);
        }
    }

    /// Returns whether the line goes on.
    async fn tick(&mut self) -> bool {
        let times = self.times();
        let now = now_ms();
        let slept = now.saturating_sub(self.last_tick) > 3 * times.tick.max(5_000);
        self.last_tick = now;
        if !self.busy() {
            return !self
                .idle_since
                .is_some_and(|since| now.saturating_sub(since) >= times.idle);
        }
        let (open, ping_at, pong_at) = self
            .shown(|shown| (shown.open, shown.ping_at, shown.pong_at))
            .unwrap_or_default();
        if slept {
            self.read_all();
            if open {
                self.ping(now).await;
            }
        }
        if open && ping_at > pong_at && now.saturating_sub(ping_at) > times.pong {
            self.note(&format!(
                "the line's ping went unanswered for {} s; connecting again",
                times.pong / 1000
            ));
            self.drop_socket(4000, "no pong").await;
        } else if open && now.saturating_sub(ping_at.max(pong_at)) >= times.ping {
            self.ping(now).await;
        }
        if self.socket.is_none() && self.connecting.is_none() && self.reconnect_at.is_none() {
            self.connect();
        }
        let healthy = self.shown(|shown| shown.healthy(now)).unwrap_or(false);
        if healthy {
            self.shown(|shown| shown.down_since = None);
            return true;
        }
        self.shown(|shown| shown.down_since.get_or_insert(now).to_owned());
        let due: Vec<String> = self
            .watches
            .iter()
            .filter(|(_, watch)| now.saturating_sub(watch.read_at) >= watch.every)
            .map(|(id, _)| id.clone())
            .collect();
        for id in due {
            self.read(&id);
        }
        true
    }

    async fn ping(&mut self, now: u64) {
        self.ping_n += 1;
        self.shown(|shown| shown.ping_at = now);
        let n = self.ping_n;
        self.send(json!({ "t": "ping", "n": n })).await;
    }

    async fn session(&mut self, change: crate::accounts::SessionChange) {
        if change == crate::accounts::SessionChange::SignedOut {
            if self.socket.is_some() {
                self.drop_socket(1000, "signed out").await;
            }
            return;
        }
        let Some(app) = self.line.upgrade().and_then(|line| line.app.upgrade()) else {
            return;
        };
        let token = app
            .accounts
            .access_token()
            .or_else(|| app.relay.env_token());
        let person = app.accounts.person().map(|person| person.sub);
        let open = self.shown(|shown| shown.open).unwrap_or(false);
        match token {
            Some(token) if open && self.as_person.is_some() && self.as_person == person => {
                self.send(json!({ "t": "auth", "token": token })).await;
            }
            _ if self.socket.is_some() => self.drop_socket(1000, "another sign-in").await,
            _ => {
                if self.reconnect_at.is_none() {
                    self.connect();
                }
            }
        }
        self.read_all();
    }

    async fn stop(&mut self) {
        self.reconnect_at = None;
        self.connecting = None;
        if let Some(mut socket) = self.socket.take() {
            let _ = socket
                .close(Some(CloseFrame {
                    code: CloseCode::Normal,
                    reason: "idle".into(),
                }))
                .await;
        }
        self.shown(|shown| {
            shown.open = false;
            shown.feed = false;
            shown.down_since = None;
            shown.watches = 0;
        });
        if let Some(line) = self.line.upgrade() {
            {
                let mut commands = line.commands.lock();
                if commands
                    .as_ref()
                    .is_some_and(|sender| sender.same_channel(&self.me))
                {
                    *commands = None;
                }
            }
            // Asked for as it stopped: a new task takes it.
            while let Ok(command) = self.commands.try_recv() {
                if !matches!(command, Command::Read { .. }) {
                    line.send(command);
                }
            }
        }
    }
}
