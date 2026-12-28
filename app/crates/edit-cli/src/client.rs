//! The command's side of this machine's one Edit server (cli_client.ts).
//!
//! The command never serves anything itself: `server()` finds the one running. Running means its process is
//! alive, not that it answers quickly: a server whose thread is held answers `/api/health` in seconds, so the port
//! taking connections (the kernel takes them while the server is busy) and the server's own mark
//! (`<home>/logs/running.json`: its pid, port and token) say it runs; a call then waits its turn (Dec 1, #20).
//! Only commands that ask Edit to do something start one when none runs (`start`, from `dispatch::starts_server`;
//! #21: `edit whoami` started a signed-out server). It starts headless: through the login service when host mode
//! is on, else owned by the system's service manager, else detached, its output in `<home>/logs/serve.log`.
//! `stop_server()` stops it even while it's too busy to answer: asked, then signalled after a grace. `api()` calls
//! it with JSON and the home's token (`X-Edit-Token`); a refusal comes back as a `Fail` in the server's words.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::host;
use crate::json::J;
use crate::short_id::{encode, match_projects, short_id};
use crate::table::table;
use crate::words::{js_round, now_ms};
use crate::{err_raw, obj, Fail, Res};

/// The header the command's token goes in.
pub const TOKEN_HEADER: &str = "x-edit-token";

/// How long a server started here has to take connections: a first start may wait for macOS to answer about a folder.
const START: Duration = Duration::from_secs(90);

/// How long a call waits its turn on a busy server, unless it says otherwise.
pub const CALL: Duration = Duration::from_secs(600);

/// A running server's mark: it writes it as it starts, and clears it as it quits.
#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub pid: i32,
    pub started: f64,
    pub build: String,
    pub port: Option<u16>,
    pub token: Option<String>,
}

/// What `/api/health` says.
#[derive(Clone, Debug, PartialEq)]
pub struct Health {
    pub machine: String,
    pub version: String,
    pub busy: Vec<String>,
}

/// What runs on the port, as the command tells it apart.
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    /// Edit answered its health within the wait.
    Answering {
        pid: Option<i32>,
        health: Health,
    },
    /// Edit's own process holds the port, but didn't answer within the wait: its thread is held.
    Busy {
        pid: i32,
    },
    /// Edit's process is starting: marked running, not taking connections yet.
    Starting {
        pid: i32,
    },
    /// Something takes connections on the port, but isn't (or doesn't answer as) Edit.
    Other,
    Stopped,
}

/// Who the running server is signed in as.
#[derive(Clone, Debug, PartialEq)]
pub enum SignIn {
    /// No answer (or still checking a kept sign-in).
    Unknown,
    Out,
    In {
        person: Option<String>,
        pid: f64,
    },
}

/// A project as commands name it: its id, short id and name.
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub id: String,
    pub short: String,
    pub name: String,
}

/// The server the command talks to, and how.
pub struct Client {
    pub port: u16,
    pub home: String,
    /// Whether this command starts a server when none runs (None: a call that changes something does, a GET doesn't).
    pub start: Option<bool>,
    http: reqwest::Client,
    /// Chosen once from this server's personal directory. Reconnecting never changes the destination.
    machine: Option<crate::commands::devices::Chosen>,
    ready: Mutex<Option<String>>,
}

/// Whether process `pid` is alive (one of another user's answers EPERM: alive too).
pub fn alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 only asks whether the process exists; nothing is sent.
    let done = unsafe { libc::kill(pid, 0) };
    done == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

fn edit_executable(path: &str) -> bool {
    matches!(
        Path::new(path).file_name().and_then(|file| file.to_str()),
        Some("edit" | "edit-server" | "edit-window" | "Edit")
    )
}

/// Sends `signal` to `pid`, if it's still there.
pub fn signal(pid: i32, signal: i32) {
    if pid > 0 {
        // SAFETY: kill only sends a signal; a pid that's gone answers ESRCH, which is fine.
        unsafe {
            libc::kill(pid, signal);
        }
    }
}

/// When process `pid` started (ms), from `ps`'s elapsed time ("[[dd-]hh:]mm:ss"), or None.
fn started_at(pid: i32) -> Option<f64> {
    let done = std::process::Command::new("ps")
        .args(["-o", "etime=", "-p", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let shown = String::from_utf8_lossy(&done.stdout).trim().to_owned();
    elapsed_ms(&shown).map(|ms| now_ms() - ms)
}

/// `ps`'s "[[dd-]hh:]mm:ss" as milliseconds.
pub fn elapsed_ms(shown: &str) -> Option<f64> {
    let (days, rest) = match shown.split_once('-') {
        Some((days, rest)) => (days.parse::<f64>().ok()?, rest),
        None => (0.0, shown),
    };
    let parts: Vec<f64> = rest
        .split(':')
        .map(|part| part.parse::<f64>().ok())
        .collect::<Option<_>>()?;
    let (hours, minutes, seconds) = match parts.as_slice() {
        [minutes, seconds] => (0.0, *minutes, *seconds),
        [hours, minutes, seconds] => (*hours, *minutes, *seconds),
        _ => return None,
    };
    Some((((days * 24.0 + hours) * 60.0 + minutes) * 60.0 + seconds) * 1000.0)
}

/// The words of a server's refusal: its `error` (or `message`), else the text it answered.
pub fn said(value: &J, fallback: &str) -> String {
    if let Some(text) = value.str() {
        if !text.trim().is_empty() {
            return text.trim().to_owned();
        }
    }
    if let Some(error) = value.string("error") {
        return error.to_owned();
    }
    if let Some(message) = value.string("message") {
        return message.to_owned();
    }
    fallback.to_owned()
}

/// Whether `text` is a review link (`https://feedback.<host>/r/…`).
pub fn is_review_link(text: &str) -> bool {
    let lower = text.trim().to_lowercase();
    let Some(rest) = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
    else {
        return false;
    };
    let Some(host) = rest.strip_prefix("feedback.") else {
        return false;
    };
    match host.find('/') {
        Some(slash) => {
            slash > 0
                && host
                    .get(slash..)
                    .is_some_and(|path| path.starts_with("/r/"))
        }
        None => false,
    }
}

/// The line that says how a server is signed in: loud when it isn't, as its cloud work waits for a sign-in (#23).
pub fn sign_in_line(account: &SignIn) -> String {
    match account {
        SignIn::Unknown => "sign-in not known yet (edit status says)".to_owned(),
        SignIn::Out => "NOT SIGNED IN: its cloud work (footage, cleaning, renders, exports) waits until edit login".to_owned(),
        SignIn::In { person, .. } => format!("signed in as {}", person.as_deref().unwrap_or("?")),
    }
}

fn http_error(method: &str, path: &str, error: &reqwest::Error) -> Fail {
    if error.is_timeout() {
        Fail::new(format!(
            "{method} {path}: Edit didn't answer in time (edit status says what it's doing)"
        ))
    } else {
        Fail::new(format!("{method} {path}: {error}"))
    }
}

impl Client {
    pub fn new(port: u16, home: impl Into<String>, start: Option<bool>) -> Client {
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap_or_default();
        Client {
            port,
            home: home.into(),
            start,
            http,
            machine: None,
            ready: Mutex::new(None),
        }
    }

    /// `http://127.0.0.1:<port>`.
    pub fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn home_path(&self) -> PathBuf {
        PathBuf::from(&self.home)
    }

    /// The server of this home on this port, as its mark says, when that process still runs; None when there's
    /// none. A mark left by a server that crashed names a pid the system may have given to another program since:
    /// one that started after the mark was written isn't Edit's.
    pub fn running_mark(&self) -> Option<Mark> {
        Self::home_mark(&self.home).filter(|mark| mark.port.is_none_or(|port| port == self.port))
    }

    /// A window may have selected a free port because another home owns the default.
    pub fn home_mark(home: &str) -> Option<Mark> {
        let text =
            std::fs::read_to_string(Path::new(home).join("logs").join("running.json")).ok()?;
        let value = J::parse(&text).ok()?;
        let pid = value.number("pid")?;
        let started = value.number("started")?;
        let mark = Mark {
            pid: pid as i32,
            started,
            build: value.cell_at("build"),
            port: value.number("port").map(|port| port as u16),
            token: value
                .string("token")
                .filter(|token| !token.is_empty())
                .map(str::to_owned),
        };

        if mark.pid == std::process::id() as i32 || !alive(mark.pid) {
            return None;
        }
        if started_at(mark.pid).is_some_and(|since| since > mark.started + 5_000.0) {
            return None;
        }
        Some(mark)
    }

    /// The home's token for the running server: its mark's, else the home's `.api-token`.
    pub fn token(&self) -> Option<String> {
        if let Some(token) = self.running_mark().and_then(|mark| mark.token) {
            return Some(token);
        }
        let text = std::fs::read_to_string(Path::new(&self.home).join(".api-token")).ok()?;
        let token = text.trim();
        ((32..=128).contains(&token.len())
            && token
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
        .then(|| token.to_owned())
    }

    fn request(&self, method: reqwest::Method, url: &str) -> reqwest::RequestBuilder {
        let builder = self.http.request(method, url);
        match self.token() {
            Some(token) => builder.header(TOKEN_HEADER, token),
            None => builder,
        }
    }

    /// Whether something takes connections on 127.0.0.1:`port` within `wait`.
    pub async fn listening(&self, wait: Duration) -> bool {
        matches!(
            tokio::time::timeout(
                wait,
                tokio::net::TcpStream::connect(("127.0.0.1", self.port))
            )
            .await,
            Ok(Ok(_))
        )
    }

    /// What `/api/health` says, or None when nothing (or not Edit) answers within `wait`. A refused or dropped
    /// connection is asked again until then; a slow answer is waited for, not asked again (each ask queues).
    pub async fn health(&self, wait: Duration) -> Option<Health> {
        // Asked without the token: what holds the port may not be Edit.
        self.health_at(
            || self.http.get(format!("{}/api/health", self.base())),
            wait,
        )
        .await
    }

    /// `health` of the server the command's calls go to: the computer `--machine` chose, through this one's server.
    pub async fn target_health(&self, wait: Duration) -> Option<Health> {
        match self.machine() {
            Some(machine) => {
                let url = format!("{}/api/devices/{machine}/api/health", self.base());
                self.health_at(|| self.request(reqwest::Method::GET, &url), wait)
                    .await
            }
            None => self.health(wait).await,
        }
    }

    async fn health_at(
        &self,
        ask: impl Fn() -> reqwest::RequestBuilder,
        wait: Duration,
    ) -> Option<Health> {
        let until = Instant::now() + wait;
        loop {
            let left = until.checked_duration_since(Instant::now())?;
            if left.is_zero() {
                return None;
            }
            match ask().timeout(left).send().await {
                Ok(response) => {
                    if !response.status().is_success() {
                        return None;
                    }
                    let value = J::parse(&response.text().await.ok()?).ok()?;
                    if value.string("name") != Some("edit") {
                        return None;
                    }
                    return Some(Health {
                        machine: value.text_at("machine").to_owned(),
                        version: value.text_at("version").to_owned(),
                        busy: value.items("busy").iter().map(J::cell).collect(),
                    });
                }
                Err(error) if error.is_timeout() => return None,
                Err(_) => {
                    let pause = until
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(300));
                    tokio::time::sleep(pause).await;
                }
            }
        }
    }

    /// What runs on the port, waiting up to `wait` for an answer from a server that's busy.
    pub async fn find(&self, wait: Duration) -> Found {
        let mark = self.running_mark();
        if !self.listening(Duration::from_secs(2)).await {
            return match mark {
                None => Found::Stopped,
                Some(mark) => Found::Starting { pid: mark.pid },
            };
        }
        // A production server on the default port must never be mistaken for a stopped dev server.
        if mark.is_none() && self.home == host::dev_home() {
            return Found::Other;
        }
        if let Some(health) = self.health(wait).await {
            return Found::Answering {
                pid: mark.map(|mark| mark.pid),
                health,
            };
        }
        match mark {
            None => Found::Other,
            Some(mark) => Found::Busy { pid: mark.pid },
        }
    }

    /// Waits up to `ms` for Edit to answer (true) or, `gone`, for nothing to answer any more.
    pub async fn wait_for(&self, gone: bool, wait: Duration) -> bool {
        let until = Instant::now() + wait;
        loop {
            let up = if gone {
                self.listening(Duration::from_secs(2)).await
            } else {
                self.health(
                    until
                        .saturating_duration_since(Instant::now())
                        .max(Duration::from_secs(1)),
                )
                .await
                .is_some()
            };
            if up != gone {
                return true;
            }
            if Instant::now() > until {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    /// Starts the server headless: as host mode has it, else owned by the service manager, else in the background.
    fn start_headless(&self) -> Res<()> {
        if host::host_on(&self.home) && host::start_service(&self.home) {
            return Ok(());
        }
        let program = host::server_program().ok_or_else(host::no_server)?;
        let logs = Path::new(&self.home).join("logs");
        std::fs::create_dir_all(&logs)
            .map_err(|error| Fail::new(format!("{}: {error}", logs.display())))?;
        let log = logs.join("serve.log");
        if host::start_once(&self.home, self.port, &log.to_string_lossy(), &program) {
            return Ok(());
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .map_err(|error| Fail::new(format!("{}: {error}", log.display())))?;
        let copy = file
            .try_clone()
            .map_err(|error| Fail::new(error.to_string()))?;
        let (name, args) = program.split_first().ok_or_else(host::no_server)?;
        let mut command = std::process::Command::new(name);
        command
            .args(args)
            .args(host::serve_args(&self.home, self.port))
            .stdin(std::process::Stdio::null())
            .stdout(file)
            .stderr(copy);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: setsid only makes the child a session of its own (it outlives this command and its terminal);
            // it is async-signal-safe, as pre_exec asks.
            unsafe {
                command.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            }
        }
        command
            .spawn()
            .map_err(|error| format!("couldn't start {name}: {error}"))?;
        Ok(())
    }

    /// Waits for a server starting to take connections, and answers its pid when it marked itself.
    async fn started(&self, quiet: bool) -> Res<Option<i32>> {
        if !quiet {
            err_raw(&format!("edit: starting Edit on :{}…\n", self.port));
        }
        let until = Instant::now() + START;
        while !self.listening(Duration::from_secs(2)).await {
            if Instant::now() > until {
                return Err(Fail::new(format!(
                    "Edit didn't start on :{} within {} s (edit logs says why)",
                    self.port,
                    START.as_secs()
                )));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        Ok(self.running_mark().map(|mark| mark.pid))
    }

    /// Who the running server is signed in as, asked with the patience of a busy server.
    pub async fn signed_in(&self, wait: Duration) -> SignIn {
        let Ok(response) = self
            .request(
                reqwest::Method::GET,
                &format!("{}/api/host/status", self.base()),
            )
            .timeout(wait)
            .send()
            .await
        else {
            return SignIn::Unknown;
        };
        if !response.status().is_success() {
            return SignIn::Unknown;
        }
        let Some(now) = response
            .text()
            .await
            .ok()
            .and_then(|text| J::parse(&text).ok())
        else {
            return SignIn::Unknown;
        };
        if now.flag("sign_in_restoring") {
            return SignIn::Unknown;
        }
        if now.flag("signed_in") {
            SignIn::In {
                person: now.string("person").map(str::to_owned),
                pid: now.number("pid").unwrap_or(0.0),
            }
        } else {
            SignIn::Out
        }
    }

    /// The command's API base, including its machine for every call and event stream.
    pub async fn server(&self, start: bool, quiet: bool) -> Res<(String, bool)> {
        let (base, started) = self.local_server(start, quiet).await?;
        let url = match self.machine() {
            Some(machine) => format!("{base}/api/devices/{machine}"),
            None => base,
        };
        Ok((url, started))
    }

    pub fn machine(&self) -> Option<&str> {
        self.machine.as_ref().and_then(|chosen| chosen.remote())
    }

    pub fn remote(&self) -> bool {
        self.machine().is_some()
    }

    /// A link to newly created work also pins subsequent CLI commands. Test and dev
    /// homes use their own local gateway, never the production directory.
    pub fn work_link(&self, lane: &str, id: &str) -> Option<String> {
        let machine = self.machine()?;
        let site = if self.home == host::default_home() {
            "https://edit.spheceo.com".to_owned()
        } else {
            self.base()
        };
        Some(format!("{site}/{lane}/{}?machine={machine}", encode(id)))
    }

    pub async fn choose_machine(&mut self, name: &str) -> Res<()> {
        let directory = self.get("/api/devices").await?;
        self.machine = Some(crate::commands::devices::choose(&directory, name)?);
        Ok(())
    }

    pub fn check_machine(&self, expected: &str) -> Res<()> {
        if self
            .machine
            .as_ref()
            .is_some_and(|chosen| chosen.id == expected)
        {
            return Ok(());
        }
        Err(Fail::new(format!(
            "This link names another computer. Use --machine {expected}."
        )))
    }

    /// The running server's base URL, started headless first when `start` and none runs (said on stderr: its pid
    /// and sign-in; `quiet` leaves that to the caller). A server busy or still starting is the one running.
    async fn local_server(&self, start: bool, quiet: bool) -> Res<(String, bool)> {
        let base = self.base();
        if let Some(ready) = self.ready.lock().ok().and_then(|ready| ready.clone()) {
            return Ok((ready, false));
        }
        if self.listening(Duration::from_secs(2)).await {
            // Edit's own mark: it runs, however long it takes to answer. Without one, an Edit of another data folder
            // answers its health; anything else isn't Edit.
            let unmarked = self.running_mark().is_none();
            if unmarked && self.home == host::dev_home() {
                return Err(Fail::new(format!("Port {} is in use outside this dev home. Use edit app --dev or choose a free --port.", self.port)));
            }
            if unmarked && self.health(Duration::from_secs(15)).await.is_none() {
                return Err(Fail::new(format!(
                    "something on :{} takes connections but doesn't answer as Edit within 15 s",
                    self.port
                )));
            }
            self.remember(&base);
            return Ok((base, false));
        }
        let starting = self.running_mark();
        if starting.is_none() {
            if !start {
                return Err(Fail::new(format!(
                    "Edit isn't running on :{} (edit start starts it)",
                    self.port
                )));
            }
            self.start_headless()?;
        }
        let pid = self.started(quiet || starting.is_some()).await?;
        self.remember(&base);
        if starting.is_none() && !quiet {
            let account = self.signed_in(Duration::from_secs(60)).await;
            let pid = pid.map(|pid| format!(" (pid {pid})")).unwrap_or_default();
            err_raw(&format!(
                "edit: started Edit on :{}{pid}, {}\n",
                self.port,
                sign_in_line(&account)
            ));
        }
        Ok((base, starting.is_none()))
    }

    fn remember(&self, base: &str) {
        if let Ok(mut ready) = self.ready.lock() {
            *ready = Some(base.to_owned());
        }
    }

    fn forget(&self) {
        if let Ok(mut ready) = self.ready.lock() {
            *ready = None;
        }
    }

    /// The HTTP answer alone is not authority to signal a process. Require
    /// the same running mark and an independently identified Edit process,
    /// including after the grace period if its port was taken over.
    fn force_if_owned(&self, expected: Option<&Mark>, target: i32, kind: i32) -> Res<()> {
        let refused = || {
            Fail::new(format!(
                "Can't verify that pid {target} still belongs to Edit on :{}. Left it running.",
                self.port
            ))
        };
        let mark = expected
            .filter(|mark| mark.pid == target && target > 1)
            .ok_or_else(refused)?;
        let current = self.running_mark().ok_or_else(refused)?;
        let name = std::process::Command::new("ps")
            .args(["-p", &target.to_string(), "-o", "comm="])
            .output()
            .ok()
            .filter(|done| done.status.success())
            .ok_or_else(refused)?;
        let executable = String::from_utf8_lossy(&name.stdout);
        let same = mark.pid == current.pid
            && mark.started.to_bits() == current.started.to_bits()
            && mark.port == current.port
            && mark.token == current.token;
        if !same
            || !edit_executable(executable.trim())
            || !started_at(target).is_some_and(|since| since <= mark.started + 1000.)
        {
            return Err(refused());
        }
        signal(target, kind);
        Ok(())
    }

    /// Stops the server on this port, even one too busy to answer: asked first, then after `grace` through host
    /// mode's manager (a signal would read as a crash and start it again), else SIGTERM, then SIGKILL.
    /// Answers whether one was stopped, its pid, and whether it had to be stopped from outside.
    pub async fn stop_server(&self, grace: Duration) -> Res<(bool, Option<i32>, bool)> {
        let found = self.find(Duration::from_secs(5)).await;
        let (mut pid, starting) = match found {
            Found::Stopped => return Ok((false, None, false)),
            Found::Other => return Err(Fail::new(format!("something on :{} takes connections but isn't Edit (or doesn't answer as Edit): not stopped", self.port))),
            Found::Answering { pid, .. } => (pid, false),
            Found::Busy { pid } => (Some(pid), false),
            Found::Starting { pid } => (Some(pid), true),
        };
        let expected = self.running_mark();
        // Asked even when busy: the ask waits its turn on the server's thread, and it quits cleanly once it gets there.
        let asked = if starting {
            None
        } else {
            let request = self
                .request(
                    reqwest::Method::POST,
                    &format!("{}/api/host/stop", self.base()),
                )
                .timeout(grace);
            Some(tokio::spawn(async move {
                let answer = request.send().await.ok()?.text().await.ok()?;
                J::parse(&answer).ok()?.number("pid").map(|pid| pid as i32)
            }))
        };
        let gone = |within: Duration, pid: Option<i32>| async move {
            let until = Instant::now() + within;
            loop {
                if pid.is_none_or(|pid| !alive(pid))
                    && !self.listening(Duration::from_secs(2)).await
                {
                    return true;
                }
                if Instant::now() > until {
                    return false;
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        };
        let mut forced = false;
        if !gone(if starting { Duration::ZERO } else { grace }, pid).await {
            forced = true;
            if pid.is_none() {
                if let Some(task) = asked {
                    pid = task.await.ok().flatten();
                }
            }
            if !(host::host_on(&self.home)
                && host::stop_service(&self.home)
                && gone(grace, pid).await)
            {
                let Some(target) = pid else {
                    return Err(Fail::new(format!("Edit on :{} is still serving {} s after being asked to stop, and didn't say its pid", self.port, grace.as_secs())));
                };
                self.force_if_owned(expected.as_ref(), target, libc::SIGTERM)?;
                if !gone(grace, pid).await {
                    self.force_if_owned(expected.as_ref(), target, libc::SIGKILL)?;
                    if !gone(Duration::from_secs(5), pid).await {
                        return Err(Fail::new(format!(
                            "Edit (pid {target}) on :{} is still running after SIGKILL",
                            self.port
                        )));
                    }
                }
            }
        }
        host::end_once(&self.home);
        self.forget();
        Ok((true, pid, forced))
    }

    /// Reads never start a server by default. A write always sends its JSON body,
    /// including an empty object. Calls without a body use api explicitly.
    pub async fn get(&self, path: &str) -> Res<J> {
        self.api("GET", path, None).await
    }

    pub async fn post(&self, path: &str, body: &J) -> Res<J> {
        self.api("POST", path, Some(body)).await
    }

    /// A JSON call to the running server, waiting its turn on a busy one (up to ten minutes).
    pub async fn api(&self, method: &str, path: &str, body: Option<&J>) -> Res<J> {
        self.api_wait(method, path, body, CALL).await
    }

    /// A failed JSON request, download or upload has one wire format. The
    /// success case stays streamed until the caller chooses bytes or text.
    async fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<(&str, reqwest::Body)>,
        wait: Duration,
    ) -> Res<reqwest::Response> {
        let start = self.start.unwrap_or(method != "GET");
        let (base, _) = self.server(start, false).await?;
        let verb = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|_| format!("no such method {method}"))?;
        let mut request = self.request(verb, &format!("{base}{path}")).timeout(wait);
        if let Some((kind, data)) = body {
            request = request.header("content-type", kind).body(data);
        }
        let fail = |error| http_error(method, path, &error);
        let response = request.send().await.map_err(fail)?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let text = response.text().await.map_err(fail)?;
        let value = J::parse(&text).unwrap_or(J::Str(text));
        Err(Fail::answered(
            said(&value, &format!("{method} {path}: {}", status.as_u16())),
            status.as_u16(),
        ))
    }

    fn json_body(body: &J) -> (&'static str, reqwest::Body) {
        ("application/json", body.compact().into())
    }

    pub async fn api_wait(
        &self,
        method: &str,
        path: &str,
        body: Option<&J>,
        wait: Duration,
    ) -> Res<J> {
        let response = self
            .send(method, path, body.map(Self::json_body), wait)
            .await?;
        let text = response
            .text()
            .await
            .map_err(|e| http_error(method, path, &e))?;
        Ok(J::parse(&text).unwrap_or(J::Str(text)))
    }

    /// A call whose answer is a file's bytes and media type.
    pub async fn api_bytes(
        &self,
        method: &str,
        path: &str,
        body: Option<&J>,
        wait: Duration,
    ) -> Res<(Vec<u8>, String)> {
        let response = self
            .send(method, path, body.map(Self::json_body), wait)
            .await?;
        let kind = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .unwrap_or("")
            .trim()
            .to_owned();
        let bytes = response
            .bytes()
            .await
            .map_err(|e| http_error(method, path, &e))?;
        Ok((bytes.to_vec(), kind))
    }

    /// An optional file upload, returning the full response headers.
    pub async fn api_upload(
        &self,
        method: &str,
        path: &str,
        upload: Option<(&[u8], &str)>,
    ) -> Res<(Vec<u8>, reqwest::header::HeaderMap)> {
        let body = upload.map(|(bytes, kind)| (kind, bytes.to_vec().into()));
        let response = self.send(method, path, body, CALL).await?;
        let headers = response.headers().clone();
        let bytes = response
            .bytes()
            .await
            .map_err(|e| http_error(method, path, &e))?;
        Ok((bytes.to_vec(), headers))
    }

    /// A streamed GET (NDJSON): the response, once the server answered its head.
    pub async fn stream(&self, url: &str) -> Result<reqwest::Response, reqwest::Error> {
        self.request(reqwest::Method::GET, url).send().await
    }

    /// A script by review link, full UUID, short id, unique prefix, or title (#50, #54).
    pub async fn resolve_script(&self, reference: &str) -> Res<J> {
        let id = crate::commands::devices::linked_id(reference, "scripts");
        let reference = id.as_deref().unwrap_or(reference);
        self.get(&format!(
            "/api/host/scripts/resolve?ref={}",
            encode(reference.trim())
        ))
        .await
    }

    /// A project by its full id, short id, a unique prefix (3+), a link to it, its review link, or a script
    /// id or review link (#50).
    pub async fn resolve_project(&self, query: &str) -> Res<Project> {
        self.lookup_project(query, false).await.map(|(one, _)| one)
    }

    /// Resolve against the same list the detail command displays. Review
    /// links still check the machine and the link before requesting the list.
    pub(crate) async fn lookup_project(&self, query: &str, machines: bool) -> Res<(Project, J)> {
        if let Some(expected) = crate::commands::devices::link_machine(query)? {
            self.check_machine(&expected)?;
        }
        let review = if is_review_link(query) {
            let found = self
                .get(&format!(
                    "/api/host/review-project?link={}",
                    encode(query.trim())
                ))
                .await?;
            let id = found.text_at("id").to_owned();
            Some(Project {
                short: short_id(&id),
                name: found.text_at("name").to_owned(),
                id,
            })
        } else {
            None
        };
        let listed = if machines {
            self.get("/api/host/projects?machines=1").await?
        } else if review.is_some() {
            J::Null
        } else {
            self.get("/api/host/projects").await?
        };
        let found = match review {
            Some(found) => found,
            None => self.project_from(query, listed.items("projects")).await?,
        };
        Ok((found, listed))
    }

    async fn project_from(&self, query: &str, projects: &[J]) -> Res<Project> {
        let ids: Vec<&str> = projects.iter().map(|one| one.text_at("id")).collect();
        let found = match_projects(query, &ids);
        let name_of = |id: &str| {
            projects
                .iter()
                .find(|one| one.text_at("id") == id)
                .map(|one| one.text_at("name").to_owned())
                .unwrap_or_default()
        };
        match found.as_slice() {
            [id] => Ok(Project {
                id: (*id).to_owned(),
                short: short_id(id),
                name: name_of(id),
            }),
            [] => {
                // A script id (UUID, short id, prefix) stands for its Edit project (#50).
                if let Ok(found) = self.resolve_script(query).await {
                    let project = found.get("editProject");
                    if !project.is_null() {
                        return Ok(Project {
                            id: project.text_at("id").to_owned(),
                            short: project.text_at("short").to_owned(),
                            name: project.text_at("name").to_owned(),
                        });
                    }
                    return Err(Fail::new(format!(
                        "a script (\"{}\"), no edit yet: edit new {query} starts one",
                        found.text_at("title")
                    )));
                }
                Err(Fail::new(format!(
                    "no project matches \"{query}\" (edit projects lists them)"
                )))
            }
            many => {
                let rows: Vec<J> = many
                    .iter()
                    .map(|id| obj! { "id" => short_id(id), "name" => name_of(id), "full" => *id })
                    .collect();
                Err(Fail::new(format!(
                    "\"{query}\" matches {} projects:\n{}",
                    many.len(),
                    table(&rows, &["id", "name", "full"])
                )))
            }
        }
    }

    /// Reuse the project listing we just resolved. A review link is the
    /// exception: it resolves directly, without asking for the list first.
    pub(crate) async fn project_channel(
        &self,
        project: &Project,
        listed: J,
    ) -> Res<Option<String>> {
        let listed = if listed.is_null() {
            self.get("/api/host/projects").await?
        } else {
            listed
        };
        Ok(listed
            .items("projects")
            .iter()
            .find(|one| one.string("id") == Some(&project.id))
            .and_then(|one| one.string("channel"))
            .map(str::to_owned))
    }

    /// One listing per command. Callers that only display names may fall
    /// back to keys; resolving a channel to write to must propagate errors.
    pub(crate) async fn channels(&self) -> Res<Vec<J>> {
        Ok(
            match self.get("/api/channels").await?.into_field("channels") {
                J::Arr(rows) => rows,
                _ => Vec::new(),
            },
        )
    }

    /// The channels' titles by key; none when the server can't say.
    pub async fn channel_names(&self) -> Vec<(String, String)> {
        self.channels()
            .await
            .map(|rows| Self::names_of(&rows))
            .unwrap_or_default()
    }

    pub(crate) fn names_of(channels: &[J]) -> Vec<(String, String)> {
        channels
            .iter()
            .map(|one| {
                (
                    one.text_at("key").to_owned(),
                    one.text_at("title").to_owned(),
                )
            })
            .collect()
    }

    /// The keys Later holds done (`edit done`), for `edit projects` and `edit scripts` to show.
    pub async fn done_keys(&self) -> Vec<String> {
        match self.get("/api/later").await {
            Ok(answer) => answer
                .items("entries")
                .iter()
                .filter(|one| one.flag("done"))
                .map(|one| one.text_at("key").to_owned())
                .collect(),
            Err(_) => Vec::new(),
        }
    }
}

/// Rounds a share to a percent, as `Math.round(x * 100)` does.
pub fn percent(share: f64) -> f64 {
    js_round(share * 100.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dev_never_adopts_an_unmarked_listener() {
        let socket = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let client = Client::new(socket.local_addr().unwrap().port(), host::dev_home(), None);
        assert!(matches!(
            client.find(Duration::from_secs(1)).await,
            Found::Other
        ));
        assert!(client.server(true, true).await.is_err());
    }

    #[test]
    fn only_edit_process_names_can_match_a_running_mark() {
        assert!(edit_executable(
            "/Applications/Edit.app/Contents/MacOS/edit-window"
        ));
        assert!(edit_executable("edit-server"));
        assert!(!edit_executable("edit-other"));
        assert!(!edit_executable("bash"));
    }

    #[test]
    fn reads_ps_elapsed_times() {
        assert_eq!(elapsed_ms("01:02"), Some(62_000.0));
        assert_eq!(elapsed_ms("1:00:00"), Some(3_600_000.0));
        assert_eq!(elapsed_ms("2-00:00:01"), Some(172_801_000.0));
        assert_eq!(elapsed_ms("x"), None);
    }

    #[test]
    fn tells_review_links_and_refusals_apart() {
        assert!(is_review_link("https://feedback.spheceo.com/r/abc"));
        assert!(!is_review_link("https://feedback.spheceo.com/x/abc"));
        assert!(!is_review_link("p123"));
        assert_eq!(
            said(&crate::obj! { "error" => "no such project" }, "x"),
            "no such project"
        );
        assert_eq!(
            said(&J::Str("  plain words ".to_owned()), "x"),
            "plain words"
        );
        assert_eq!(said(&J::Null, "GET /x: 500"), "GET /x: 500");
    }
}
