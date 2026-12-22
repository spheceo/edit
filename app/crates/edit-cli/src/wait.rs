//! `edit wait` and `edit watches` (cli_wait.ts, #38): the command waits so nobody writes a polling loop.
//!
//!   edit wait <render|renders|export|review|full|task|agent|notes|feedback|idle|import|script|clean> [<ref>…]
//!   edit wait <job key|task id>   a row `edit jobs` lists, by its key (a prefix too), else a task id
//!   edit watches [rm <id>]
//!
//! It follows the server's `/api/wait` NDJSON (`{hello}`, `{status}`, `{event}`, one `{end}`): one line on stdout
//! once it's done (exit 0); at once, with the reason, when it fails or stalls (1), when there's nothing to wait on
//! (2), when the server stops and doesn't come back within half a minute (3), or at --timeout (4). A server that
//! stops and comes back is said, and so is whether the work carried on. --notify tells the desktop how it ended,
//! --then runs a command once it's done with EDIT_* set, --detach leaves the wait to the server (a watch).

use std::cell::RefCell;
use std::time::Duration;

use crate::client::{alive, Client};
use crate::events;
use crate::flags::Flags;
use crate::json::J;
use crate::table::{table_fit, Fit};
use crate::words::{clock, duration, js_round, now_ms};
use crate::{err, obj, out, Fail, Res};

pub const WHATS: &[&str] = &[
    "render", "renders", "export", "review", "full", "task", "agent", "notes", "feedback", "idle",
    "import", "script", "clean", "job",
];

pub const USAGE: &str = "usage: edit wait <render|renders|export|review|full|task|agent|notes|feedback|idle|import|script|clean> [<project|script|task>] | edit wait <job key|task id> [--effect <name>] [--idle 30m] [--open] [--since 2h] [--timeout 8h] [--notify] [--then '<cmd>'] [--detach] [--json]";
pub const WATCHES_USAGE: &str = "usage: edit watches [rm <id>] [--json]";

/// Exit codes: done, failed or stalled, nothing to wait on, the server gone, timed out.
pub const DONE: i32 = 0;
pub const FAILED: i32 = 1;
pub const NONE: i32 = 2;
pub const GONE: i32 = 3;
pub const TIMEOUT: i32 = 4;

/// How long a stopped server has to come back, and how often it's looked for.
pub const BACK: Duration = Duration::from_secs(30);
pub const LOOK: Duration = Duration::from_secs(1);

/// This file's flags that take a value as `--name value`.
pub const VALUED: &[&str] = &["--effect", "--timeout", "--then", "--since", "--idle"];

/// A wait's query, in order.
pub type Query = Vec<(String, String)>;

fn pair(name: &str, value: &str) -> (String, String) {
    (name.to_owned(), value.to_owned())
}

fn query_get<'a>(query: &'a Query, name: &str) -> Option<&'a str> {
    query
        .iter()
        .find(|(one, _)| one == name)
        .map(|(_, value)| value.as_str())
}

/// The wait for a row `edit jobs` lists, by its key: those with a wait of their own by it, the rest as a job.
pub fn key_query(key: &str) -> Query {
    let mut parts = key.split(':');
    let kind = parts.next().unwrap_or("");
    let project = parts.next().unwrap_or("");
    let part = parts.collect::<Vec<_>>().join(":");
    match (kind, part.is_empty()) {
        ("export", true) => vec![pair("what", "export"), pair("project", project)],
        ("share", true) => vec![pair("what", "review"), pair("project", project)],
        ("full", _) => vec![pair("what", "full"), pair("project", project)],
        ("clean", true) => vec![pair("what", "clean"), pair("project", project)],
        ("effect", false) => vec![
            pair("what", "render"),
            pair("project", project),
            pair("effect", &part),
        ],
        _ => vec![pair("what", "job"), pair("job", key)],
    }
}

/// The key of `edit jobs` that `reference` names, whole or as the start of only one; None when none does.
pub fn job_key_of(reference: &str, keys: &[String]) -> Result<Option<String>, String> {
    if keys.iter().any(|key| key == reference) {
        return Ok(Some(reference.to_owned()));
    }
    let found: Vec<&String> = keys
        .iter()
        .filter(|key| key.starts_with(reference))
        .collect();
    if found.len() > 1 {
        return Err(format!(
            "\"{reference}\" matches {}",
            found
                .iter()
                .map(|one| one.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Ok(found.first().map(|one| (*one).clone()))
}

/// `application/x-www-form-urlencoded`, as URLSearchParams writes it.
pub fn form(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(name, value)| format!("{}={}", form_part(name), form_part(value)))
        .collect::<Vec<_>>()
        .join("&")
}

fn form_part(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"*-._".contains(&byte) {
            out.push(char::from(byte));
        } else if byte == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// How a stream read ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Read {
    /// The stream ended (or the connection dropped: the server went).
    Ended,
    /// `on_line` asked to stop.
    Stopped,
}

/// Why a stream couldn't be read.
#[derive(Debug, PartialEq, Eq)]
pub enum Unread {
    /// The server refused the request (its words): nothing to retry.
    Refused(String),
    /// Nothing answered, or the computer `--machine` chose can't be reached now (its Edit stopped, its tunnel down).
    Unreachable,
}

/// Reads an NDJSON stream from the server, each line to `on_line` (true from it ends the read).
pub async fn ndjson(
    client: &Client,
    url: &str,
    on_line: &mut dyn FnMut(&J) -> bool,
) -> Result<Read, Unread> {
    let mut response = client.stream(url).await.map_err(|_| Unread::Unreachable)?;
    let status = response.status();
    if !status.is_success() {
        if client.remote() && matches!(status.as_u16(), 502..=504) {
            return Err(Unread::Unreachable);
        }
        let text = response.text().await.unwrap_or_default();
        let words = J::parse(&text)
            .ok()
            .and_then(|value| value.get("error").str().map(str::to_owned))
            .unwrap_or(text);
        return Err(Unread::Refused(if words.is_empty() {
            format!("{} from {url}", status.as_u16())
        } else {
            words
        }));
    }
    let mut left: Vec<u8> = Vec::new();
    loop {
        let chunk = match response.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) | Err(_) => return Ok(Read::Ended),
        };
        left.extend_from_slice(&chunk);
        while let Some(at) = left.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = left.drain(..=at).collect();
            let text = String::from_utf8_lossy(&line);
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            let Ok(value) = J::parse(text) else { continue };
            if on_line(&value) {
                return Ok(Read::Stopped);
            }
        }
    }
}

/// Whether the server at the other end of a dropped stream is still the process `pid`: only a local pid can be looked
/// at from here, so another computer's is asked for again (`came_back`).
pub fn still_there(client: &Client, pid: Option<f64>) -> bool {
    !client.remote() && pid.is_some_and(|pid| alive(pid as i32))
}

/// Waits for Edit to answer again (on the client's port, or on the computer `--machine` chose), up to `within`.
pub async fn came_back(client: &Client, within: Duration) -> bool {
    let until = tokio::time::Instant::now() + within;
    while tokio::time::Instant::now() < until {
        let left = until.saturating_duration_since(tokio::time::Instant::now());
        if client
            .target_health(left.clamp(Duration::from_secs(1), Duration::from_secs(5)))
            .await
            .is_some()
        {
            return true;
        }
        tokio::time::sleep(LOOK).await;
    }
    false
}

/// How a wait ended: its exit code and outcome (`{state, line, data?}`).
#[derive(Clone, Debug, PartialEq)]
pub struct Waited {
    pub code: i32,
    pub outcome: J,
}

fn outcome(state: &str, line: &str) -> J {
    obj! { "state" => state, "line" => line }
}

/// What `wait_on` keeps between lines.
#[derive(Default)]
struct Heard {
    pid: Option<f64>,
    reason: Option<String>,
    back: bool,
    said: String,
    ended: Option<J>,
}

/// Follows one wait to its end, through a server that stops and comes back (said, and whether the work carried
/// on). `hear`: each status goes to it instead of stderr, and the events beside them aren't said.
pub async fn wait_on(
    client: &Client,
    query: &Query,
    timeout: Option<Duration>,
    mut hear: Option<&mut dyn FnMut(&J)>,
) -> Waited {
    let heard = RefCell::new(Heard::default());
    let follow = async {
        let since = query_get(query, "since")
            .map_or_else(|| J::number_text(now_ms().floor()), str::to_owned);
        let mut asked = query.clone();
        match asked.iter_mut().find(|(name, _)| name == "since") {
            Some(one) => one.1 = since,
            None => asked.push(pair("since", &since)),
        }
        loop {
            let base = match client.server(false, false).await {
                Ok((base, _)) => base,
                Err(error) => {
                    return Waited {
                        code: GONE,
                        outcome: outcome("failed", &error.message),
                    }
                }
            };
            let url = format!("{base}/api/wait?{}", form(&asked));
            let mut on_line = |line: &J| -> bool {
                let mut now = heard.borrow_mut();
                let hello = line.get("hello");
                if !hello.is_null() {
                    let said_pid = hello.get("pid").num();
                    if now.pid.is_some() && said_pid != now.pid {
                        now.back = true;
                    }
                    if now.back {
                        let was = now
                            .pid
                            .map(|pid| format!(", was {}", J::number_text(pid)))
                            .unwrap_or_default();
                        let pid = said_pid.map_or_else(|| "?".to_owned(), J::number_text);
                        err(&format!(
                            "{} edit: Edit is back (pid {pid}{was})",
                            clock(now_ms())
                        ));
                    }
                    if said_pid.is_some() {
                        now.pid = said_pid;
                    }
                    return false;
                }
                let status = line.get("status");
                if !status.is_null() {
                    if let Some(hear) = hear.as_mut() {
                        now.back = false;
                        hear(status);
                        return false;
                    }
                    let words = if now.back {
                        format!("the work carried on: {}", status.get("line").text())
                    } else {
                        status.get("line").text().to_owned()
                    };
                    now.back = false;
                    if words != now.said {
                        err(&format!("{} {words}", clock(now_ms())));
                    }
                    now.said = words;
                    return false;
                }
                let event = line.get("event");
                if !event.is_null() {
                    if event.get("kind").str() == Some("server") {
                        now.reason = Some(
                            event
                                .get("data")
                                .get("why")
                                .str()
                                .unwrap_or(event.get("text").text())
                                .to_owned(),
                        );
                    }
                    if hear.is_none() {
                        err(&events::line(event));
                    }
                    return false;
                }
                if line.has("end") {
                    now.ended = Some(line.get("end").clone());
                    return true;
                }
                false
            };
            if let Err(Unread::Refused(words)) = ndjson(client, &url, &mut on_line).await {
                return Waited {
                    code: NONE,
                    outcome: outcome("none", &words),
                };
            }
            // What the stream left: its end, a dropped connection to a server still there, or a stop (said).
            let left = {
                let mut now = heard.borrow_mut();
                match now.ended.take() {
                    Some(ended) => {
                        let state = ended.get("state").text().to_owned();
                        // Lost to a restart: what was waited on didn't carry on.
                        if now.back && state == "none" {
                            return Waited {
                                code: FAILED,
                                outcome: outcome(
                                    "failed",
                                    &format!(
                                        "the work didn't carry on after the restart: {}",
                                        ended.get("line").text()
                                    ),
                                ),
                            };
                        }
                        let code = match state.as_str() {
                            "done" => DONE,
                            "none" => NONE,
                            _ => FAILED,
                        };
                        return Waited {
                            code,
                            outcome: ended,
                        };
                    }
                    // The stream ended with no end: the server stopped, or only the connection dropped (its process still there).
                    None if still_there(client, now.pid) => None,
                    None => {
                        let pid = now
                            .pid
                            .map(|pid| format!(" (pid {})", J::number_text(pid)))
                            .unwrap_or_default();
                        let reason = now
                            .reason
                            .as_ref()
                            .map(|reason| format!(": {reason}"))
                            .unwrap_or_default();
                        Some(if client.remote() && now.reason.is_none() {
                            "lost the connection to that computer".to_owned()
                        } else {
                            format!("Edit stopped{pid}{reason}")
                        })
                    }
                }
            };
            let Some(stopped) = left else {
                tokio::time::sleep(LOOK).await;
                continue;
            };
            err(&format!("{} edit: {stopped}", clock(now_ms())));
            if client.remote() {
                // Its health can answer while the stream still fails: never asked in a tight loop.
                tokio::time::sleep(LOOK).await;
            }
            if !came_back(client, BACK).await {
                return Waited {
                    code: GONE,
                    outcome: outcome(
                        "failed",
                        &format!("{stopped} and didn't come back within {} s", BACK.as_secs()),
                    ),
                };
            }
            let mut now = heard.borrow_mut();
            now.back = true;
            now.reason = None;
        }
    };
    match timeout {
        None => follow.await,
        Some(limit) => match tokio::time::timeout(limit, follow).await {
            Ok(waited) => waited,
            Err(_) => {
                let said = heard.borrow().said.clone();
                Waited {
                    code: TIMEOUT,
                    outcome: outcome(
                        "failed",
                        &format!(
                            "timed out{}",
                            if said.is_empty() {
                                String::new()
                            } else {
                                format!("; still {said}")
                            }
                        ),
                    ),
                }
            }
        },
    }
}

/// A wait's `EDIT_*` for `--then`.
pub fn then_env(query: &Query, name: Option<&str>, ended: &J) -> Vec<(String, String)> {
    let data = ended.get("data");
    let text = |value: &J| match value {
        J::Str(text) => text.clone(),
        J::Num(number) => J::number_text(*number),
        _ => String::new(),
    };
    let task = if data.get("task").is_null() {
        query_get(query, "task").unwrap_or("").to_owned()
    } else {
        text(data.get("task"))
    };
    vec![
        pair("EDIT_WHAT", query_get(query, "what").unwrap_or("")),
        pair("EDIT_STATE", ended.get("state").text()),
        pair("EDIT_LINE", ended.get("line").text()),
        pair("EDIT_PROJECT", query_get(query, "project").unwrap_or("")),
        pair("EDIT_PROJECT_NAME", name.unwrap_or("")),
        pair("EDIT_TASK", &task),
        pair("EDIT_URL", &text(data.get("url"))),
        pair("EDIT_PATH", &text(data.get("path"))),
        pair("EDIT_VERSION", &text(data.get("version"))),
    ]
}

/// Tells the desktop how a wait ended (`--notify`).
pub fn tell(what: &str, name: Option<&str>, ended: &J) {
    let of = name.map_or_else(|| what.to_owned(), |name| format!("{what} of {name}"));
    let title = match ended.get("state").text() {
        "done" => format!("Edit: {of} done"),
        "none" => format!("Edit: {of} not running"),
        _ => format!("Edit: {of} failed"),
    };
    events::notify(&title, ended.get("line").text());
}

/// Whether, and when, the desktop is told how a wait ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notify {
    No,
    Yes,
    Failure,
}

/// How a command waits and says it.
pub struct Say<'a> {
    pub name: Option<&'a str>,
    pub timeout: Option<Duration>,
    pub notify: Notify,
    pub then: Option<&'a str>,
    pub json: bool,
}

/// Waits on `query` as a command does: progress on stderr, the outcome's line on stdout (or JSON), the desktop
/// told with `notify`, `then` run once it's done. Its exit code.
pub async fn wait_and_say(client: &Client, query: &Query, how: Say<'_>) -> i32 {
    let Waited { code, outcome } = wait_on(client, query, how.timeout, None).await;
    let done = outcome.get("state").str() == Some("done");
    if how.json {
        out(&outcome
            .clone()
            .spread(&obj! { "code" => i64::from(code) })
            .pretty());
    } else if done {
        out(outcome.get("line").text());
    } else {
        err(&format!("edit: {}", outcome.get("line").text()));
    }
    if how.notify == Notify::Yes || (how.notify == Notify::Failure && !done) {
        tell(
            query_get(query, "what").unwrap_or("wait"),
            how.name,
            &outcome,
        );
    }
    if done {
        if let Some(then) = how.then {
            let status = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(then)
                .envs(then_env(query, how.name, &outcome))
                .status();
            match status {
                Ok(status) if !status.success() => return status.code().unwrap_or(1),
                Err(error) => {
                    err(&format!("edit: --then: {error}"));
                    return 1;
                }
                Ok(_) => {}
            }
        }
    }
    code
}

/// A `--timeout` (or another time) flag as a Duration; a refusal in the command's words when it isn't one.
pub fn timeout_of(text: Option<&str>) -> Res<Option<Duration>> {
    let Some(text) = text else { return Ok(None) };
    match duration(text) {
        Some(ms) => Ok(Some(Duration::from_millis(ms.max(0.0) as u64))),
        None => Err(Fail::new(format!(
            "--timeout {text}: say it as 2h, 90m, 1h30m or 45s"
        ))),
    }
}

/// What a query resolves to: the query, and the name of what's waited on.
struct Asked {
    query: Query,
    name: Option<String>,
}

/// Extra parts of a project's query.
#[derive(Default)]
struct Opts {
    effect: Option<String>,
    idle_ms: Option<f64>,
    open: bool,
    since: Option<f64>,
}

/// The query for `edit wait <what> <ref>`: the project or script resolved, or the task as given.
async fn query_of(client: &Client, what: &str, reference: Option<&str>, opts: &Opts) -> Res<Asked> {
    if what == "idle" || (what == "renders" && reference.is_none()) {
        return Ok(Asked {
            query: vec![pair("what", what)],
            name: None,
        });
    }
    let Some(reference) = reference else {
        let thing = match what {
            "task" => "task",
            "script" => "script",
            "job" => "job",
            _ => "project",
        };
        return Err(Fail::new(format!("name the {thing}: {USAGE}")));
    };
    if what == "task" {
        return Ok(Asked {
            query: vec![pair("what", what), pair("task", reference)],
            name: None,
        });
    }
    if what == "job" {
        return Ok(Asked {
            query: key_query(reference),
            name: Some(reference.to_owned()),
        });
    }
    if what == "script" {
        let found = client.resolve_script(reference).await?;
        return Ok(Asked {
            query: vec![pair("what", what), pair("script", found.get("id").text())],
            name: Some(found.get("title").text().to_owned()),
        });
    }
    let mut extra: Query = Vec::new();
    if let Some(effect) = &opts.effect {
        extra.push(pair("effect", effect));
    }
    if let Some(idle) = opts.idle_ms {
        extra.push(pair("idle_ms", &J::number_text(idle)));
    }
    if opts.open {
        extra.push(pair("open", "1"));
    }
    if let Some(since) = opts.since {
        extra.push(pair("since", &J::number_text(since.floor())));
    }
    // For `notes` / `feedback`, both Edit video reviews and script review links / script ids.
    if what == "notes" || what == "feedback" {
        if let Ok(found) = client.resolve_script(reference).await {
            if crate::client::is_review_link(reference) || found.get("editProject").is_null() {
                let mut query = vec![pair("what", what), pair("script", found.get("id").text())];
                query.extend(extra);
                return Ok(Asked {
                    query,
                    name: Some(found.get("title").text().to_owned()),
                });
            }
        }
    }
    // The task id `edit export` or `edit do` answered stands for its project's export, share or turn.
    match client.resolve_project(reference).await {
        Ok(found) => {
            let mut query = vec![pair("what", what), pair("project", &found.id)];
            query.extend(extra);
            Ok(Asked {
                query,
                name: Some(found.name),
            })
        }
        Err(error)
            if matches!(what, "export" | "review" | "agent")
                && error.message.starts_with("no project matches") =>
        {
            Ok(Asked {
                query: vec![pair("what", "task"), pair("task", reference)],
                name: None,
            })
        }
        Err(error) => Err(error),
    }
}

/// `edit wait …` or `edit watches …` (`command` is which): its exit code.
pub async fn run(client: &Client, command: &str, args: &[String]) -> Res<()> {
    // A refusal of the command's own exits 2 (Fail's own code, as cli_wait.ts's catch does); an outcome its own.
    run_given(client, command, &Flags::parse_with(args, VALUED)).await
}

async fn run_given(client: &Client, command: &str, given: &Flags) -> Res<()> {
    if given.want_help() {
        out(if command == "watches" {
            WATCHES_USAGE
        } else {
            USAGE
        });
        return Ok(());
    }
    if command == "watches" {
        given.check(&[], WATCHES_USAGE)?;
    } else {
        given.check(
            &[
                "effect", "timeout", "then", "since", "idle", "open", "notify", "detach",
            ],
            USAGE,
        )?;
    }
    // Never starts a server: there's nothing to wait on in one that wasn't running.
    if let Err(error) = client.server(false, false).await {
        return Err(Fail::code(GONE, error.message));
    }
    if command == "watches" {
        return watches(client, given).await;
    }
    let mut rest = given.rest.clone();
    if rest.is_empty() {
        return Err(Fail::new(USAGE));
    }
    let mut what = rest.remove(0);
    let mut refs = rest;
    // `edit wait <key|task id>`: a row edit jobs lists, else a task.
    if !WHATS.contains(&what.as_str()) {
        if !refs.is_empty() {
            return Err(Fail::new(USAGE));
        }
        let jobs = client.api("GET", "/api/host/jobs", None).await?;
        let keys: Vec<String> = jobs
            .get("jobs")
            .arr()
            .iter()
            .map(|one| one.get("key").text().to_owned())
            .collect();
        match job_key_of(&what, &keys)? {
            Some(key) => {
                refs = vec![key];
                what = "job".to_owned();
            }
            None => {
                refs = vec![what];
                what = "task".to_owned();
            }
        }
    }
    let effect = given.get("effect");
    if effect.is_some() && what != "render" {
        return Err(Fail::new("--effect goes with edit wait render"));
    }
    let idle_text = given.get("idle");
    let idle_ms = match &idle_text {
        None => None,
        Some(text) => Some(
            duration(text)
                .ok_or_else(|| Fail::new(format!("--idle {text}: say it as 30m, 1h, 45m or 0")))?,
        ),
    };
    if (idle_ms.is_some() || given.has("open")) && what != "notes" && what != "feedback" {
        return Err(Fail::new(
            "--idle and --open go with edit wait feedback or edit wait notes",
        ));
    }
    let since = match given.get("since") {
        None => None,
        Some(text) => Some(
            now_ms()
                - duration(&text)
                    .ok_or_else(|| Fail::new(format!("--since {text}: say it as 30m, 2h or 1d")))?,
        ),
    };
    let timeout = timeout_of(given.get("timeout").as_deref())?;
    let then = given.get("then");
    let opts = Opts {
        effect,
        idle_ms,
        open: given.has("open"),
        since,
    };
    let notify = if given.has("notify") {
        Notify::Yes
    } else {
        Notify::No
    };
    if refs.len() > 1 {
        if matches!(what.as_str(), "task" | "job" | "script" | "idle") {
            return Err(Fail::new(format!("one {what} at a time: {USAGE}")));
        }
        if given.has("detach") {
            return Err(Fail::new(
                "several projects can't go with --detach: make one watch for each",
            ));
        }
        if then.is_some() {
            return Err(Fail::new(
                "--then goes with one wait, not several projects: its EDIT_* would be ambiguous",
            ));
        }
        let json = given.json;
        let waits = refs.iter().map(|one| {
            let (what, opts) = (&what, &opts);
            async move {
                let asked = match query_of(client, what, Some(one), opts).await {
                    Ok(asked) => asked,
                    Err(error) => {
                        err(&format!("edit: {}: {}", one, error.message));
                        return NONE;
                    }
                };
                // Progress is swallowed here: concurrent waits never interleave their lines. Each end is one whole
                // line, prefixed with the project it belongs to.
                let mut quiet = |_: &J| {};
                let Waited { code, outcome } =
                    wait_on(client, &asked.query, timeout, Some(&mut quiet)).await;
                let shown = asked.name.clone().unwrap_or_else(|| one.clone());
                if json {
                    out(&obj! { "project" => shown.as_str() }
                        .spread(&outcome)
                        .spread(&obj! { "code" => i64::from(code) })
                        .pretty());
                } else if outcome.get("state").str() == Some("done") {
                    out(&format!("{shown}: {}", outcome.get("line").text()));
                } else {
                    err(&format!("edit: {shown}: {}", outcome.get("line").text()));
                }
                if notify == Notify::Yes {
                    tell(
                        query_get(&asked.query, "what").unwrap_or("wait"),
                        asked.name.as_deref(),
                        &outcome,
                    );
                }
                code
            }
        });
        let codes = futures_util::future::join_all(waits).await;
        let code = codes.into_iter().find(|code| *code != 0).unwrap_or(0);
        return if code == 0 {
            Ok(())
        } else {
            Err(Fail::silent(code))
        };
    }
    let asked = query_of(client, &what, refs.first().map(String::as_str), &opts).await?;
    if given.has("detach") {
        if then.is_some() {
            return Err(Fail::new("--then runs in this shell, so it can't go with --detach (--notify tells you instead)"));
        }
        let mut body = J::obj(
            asked
                .query
                .iter()
                .map(|(name, value)| (name.clone(), J::from(value.as_str()))),
        );
        body.set("since", J::from(since.unwrap_or_else(now_ms).floor()));
        body.set("notify", J::from(given.has("notify")));
        if let Some(limit) = timeout {
            body.set(
                "until",
                J::from((now_ms() + limit.as_millis() as f64).floor()),
            );
        }
        let watch = client.api("POST", "/api/watches", Some(&body)).await?;
        let told = if watch.get("notify").is_true() {
            ": the desktop is told when it's done or fails"
        } else {
            ""
        };
        let id = watch.get("id").cell();
        crate::say(given.json, &watch, &format!("Watching {} (watch {id}){told}. edit watches lists it; edit watches rm {id} ends it", watch.get("title").text()));
        return Ok(());
    }
    let code = wait_and_say(
        client,
        &asked.query,
        Say {
            name: asked.name.as_deref(),
            timeout,
            notify,
            then: then.as_deref(),
            json: given.json,
        },
    )
    .await;
    if code == 0 {
        Ok(())
    } else {
        Err(Fail::silent(code))
    }
}

async fn watches(client: &Client, given: &Flags) -> Res<()> {
    let what = given.rest.first().map(String::as_str);
    if what == Some("rm") {
        let Some(id) = given.rest.get(1) else {
            return Err(Fail::new("edit watches rm <id>"));
        };
        let done = client
            .api(
                "DELETE",
                &format!("/api/watches/{}", crate::short_id::encode(id)),
                None,
            )
            .await?;
        out(&if given.json {
            done.compact()
        } else {
            format!("Removed watch {}", done.get("removed").cell())
        });
        return Ok(());
    }
    if what.is_some() {
        return Err(Fail::new(WATCHES_USAGE));
    }
    let answer = client.api("GET", "/api/watches", None).await?;
    let watches = answer.get("watches");
    if given.json {
        out(&watches.pretty());
        return Ok(());
    }
    if watches.arr().is_empty() {
        out("No watches (edit wait … --detach --notify makes one)");
        return Ok(());
    }
    let now = now_ms();
    let rows: Vec<J> = watches
        .arr()
        .iter()
        .map(|one| {
            let minutes = js_round((now - one.get("made").num().unwrap_or(now)) / 60_000.0).max(1.0);
            obj! { "id" => one.get("id").cell(), "watching" => one.get("title").text(), "for" => format!("{minutes} min"), "now" => one.get("line").text() }
        })
        .collect();
    out(&table_fit(
        &rows,
        &["id", "watching", "for", "now"],
        Fit::cut(&["now", "watching"]),
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_key_waits_as_its_kind_does() {
        assert_eq!(
            key_query("export:p1"),
            vec![pair("what", "export"), pair("project", "p1")]
        );
        assert_eq!(
            key_query("share:p1"),
            vec![pair("what", "review"), pair("project", "p1")]
        );
        assert_eq!(
            key_query("effect:p1:glow"),
            vec![
                pair("what", "render"),
                pair("project", "p1"),
                pair("effect", "glow")
            ]
        );
        assert_eq!(
            key_query("archive:p1:/a/b"),
            vec![pair("what", "job"), pair("job", "archive:p1:/a/b")]
        );
        let keys = vec!["export:p1".to_owned(), "export:p2".to_owned()];
        assert_eq!(
            job_key_of("export:p1", &keys).unwrap(),
            Some("export:p1".to_owned())
        );
        assert!(job_key_of("export:", &keys).is_err());
        assert_eq!(job_key_of("nope", &keys).unwrap(), None);
        assert_eq!(
            form(&[pair("what", "a b"), pair("x", "é/")]),
            "what=a+b&x=%C3%A9%2F"
        );
    }
}
