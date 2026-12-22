//! The commands of this machine's Edit (cli.ts `hostCommand`, cli_project.ts, cli_narration.ts):
//!
//!   edit [status] | start | stop | host [on|off] | login | logout | whoami
//!   edit projects [--channel "<name|id>"] | project <id|link> | open <id|link> | jobs [--all] [cancel <key>]

use std::time::{Duration, Instant};

use crate::client::{sign_in_line, Client, Found, SignIn};
use crate::commands::cache::cache_status_line;
use crate::commands::new::channel_named;
use crate::flags::Flags;
use crate::host::{disable_host, enable_host, host_on, host_registered, stale_unit, started_words};
use crate::json::J;
use crate::short_id::encode;
use crate::table::{table, table_fit, width, Fit};
use crate::words::{
    ago, ago_of, cancel_words, channel_words, js_round, lasting, machine_words, now_ms, size,
    this_machine, to_fixed,
};
use crate::{err_raw, obj, out, say, Fail, Res};

fn usage(command: &str) -> String {
    match command {
        "status" => "usage: edit [status] [--json]".to_owned(),
        "start" => "usage: edit start [--json]".to_owned(),
        "stop" => "usage: edit stop [--json]".to_owned(),
        "host" => "usage: edit host [on|off | show dock|both|menu-bar] [--json]".to_owned(),
        "login" => "usage: edit login [--host] [--json]".to_owned(),
        "logout" => "usage: edit logout [--json]".to_owned(),
        "whoami" => "usage: edit whoami [--json]".to_owned(),
        "projects" => "usage: edit projects [--channel \"<name|id>\"] [--json]".to_owned(),
        "project" => "usage: edit project <id|link> [--json]".to_owned(),
        "open" => "usage: edit open <id|link> [--machine <name|id>] [--json]".to_owned(),
        "jobs" => "usage: edit jobs [--all] [cancel <key>] [--json]".to_owned(),
        other => format!("usage: edit {other} [--json]"),
    }
}

/// Runs one of this machine's Edit's commands.
pub async fn run(client: &Client, command: &str, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    let usage = usage(command);
    if given.want_help() {
        out(&usage);
        return Ok(());
    }
    let allowed: &[&str] = match command {
        "login" => &["host"],
        "projects" => &["channel"],
        "jobs" => &["all"],
        _ => &[],
    };
    given.check(allowed, &usage)?;
    let first = given.rest.first().map(String::as_str);
    let second = given.rest.get(1).map(String::as_str);
    match command {
        "status" => status(client, &given).await,
        "start" => start(client, &given).await,
        "stop" => stop(client, &given).await,
        "host" => match (first, second) {
            (Some("show"), Some(place)) => show_in(client, &given, place).await,
            (Some("show"), None) => Err(Fail::new(usage)),
            _ => host_mode(client, &given, first).await,
        },
        "login" => login(client, &given).await,
        "logout" => {
            let after = client.api("POST", "/api/account/sign-out", None).await?;
            say(given.json, &after, "Signed out");
            Ok(())
        }
        "whoami" => whoami(client, &given).await,
        "projects" => projects(client, &given).await,
        "project" => match first {
            None => Err(Fail::new("usage: edit project <id>")),
            Some(query) => project(client, &given, query).await,
        },
        "open" => match first {
            None => Err(Fail::new("usage: edit open <id|link>")),
            Some(query) => {
                let found = client.resolve_project(query).await?;
                // Resolve there, open here. A headless server should never get a window request.
                let mut path = format!("/p/{}", encode(&found.id));
                if let Some(machine) = client.machine() {
                    path.push_str(&format!("?machine={machine}"));
                    let local = Client::new(client.port, &client.home, Some(false));
                    open_page(&local, &path).await?;
                } else {
                    open_page(client, &path).await?;
                }
                say(
                    given.json,
                    &obj! { "opened" => found.id.as_str() },
                    &format!("Opened {} ({})", found.name, found.short),
                );
                Ok(())
            }
        },
        "jobs" => jobs(client, &given, first, second).await,
        other => Err(Fail::new(format!(
            "unknown command {other} (edit help lists the commands)"
        ))),
    }
}

/// Who's signed in, as `edit whoami` and `edit status` say it, and, while renewing keeps failing, why (#86).
pub fn whoami_line(email: &str, admin: bool, renewal: Option<&str>) -> String {
    format!(
        "{email}{}{}",
        if admin { " (admin)" } else { "" },
        renewal
            .map(|renewal| format!(" · but {renewal}"))
            .unwrap_or_default()
    )
}

/// The sign-in line of `edit status`: "checking" until a kept sign-in's first renewal has answered (#172).
pub fn sign_in_status_line(now: &J) -> String {
    if now.get("sign_in_restoring").is_true() {
        return "Checking sign-in…".to_owned();
    }
    if now.get("signed_in").is_true() {
        return format!(
            "Signed in as {}",
            whoami_line(
                now.get("person").str().unwrap_or("?"),
                now.get("admin").is_true(),
                now.get("sign_in_renewal").str()
            )
        );
    }
    let problem = now
        .get("sign_in_problem")
        .str()
        .filter(|problem| !problem.is_empty())
        .map(|problem| format!(" ({problem})"))
        .unwrap_or_default();
    format!("NOT SIGNED IN: cloud work (footage, cleaning, renders, exports) is blocked until edit login{problem}")
}

/// `edit status`'s host mode line: on or off, how the server running now was started, its window, a stale unit (#99).
pub fn host_line(now: &J) -> String {
    let started = now.get("started");
    let how = if started.is_null() {
        String::new()
    } else {
        format!(" · {}", started_words(started))
    };
    let stale = now.get("stale_unit").str().map(|stale| format!(" · {stale} isn't enabled, so it isn't host mode (edit host on replaces it, edit host off removes it)")).unwrap_or_default();
    format!(
        "Host mode {}{how}{}{stale}",
        if now.get("host").is_true() {
            "on"
        } else {
            "off"
        },
        if now.get("window").is_true() {
            " · window open"
        } else {
            " · no window"
        }
    )
}

/// `edit status`'s machine-contention line: load, Edit's heavy-work budget, and the jobs competing for it (#123).
pub fn heavy_line(heavy: &J) -> Option<String> {
    let entries = heavy.get("entries").arr();
    let waits = heavy.get("memoryWaits").arr();
    let load = heavy.get("load").num().unwrap_or(0.0);
    let cores = heavy.get("cores").num().unwrap_or(0.0);
    if entries.is_empty() && waits.is_empty() && load < cores * 0.7 {
        return None;
    }
    let work = entries
        .iter()
        .take(4)
        .map(|one| one.get("label").cell())
        .collect::<Vec<_>>()
        .join(", ");
    let more = if entries.len() > 4 {
        format!(", and {} more", entries.len() - 4)
    } else {
        String::new()
    };
    let waiting = if waits.is_empty() {
        String::new()
    } else {
        format!(
            " · agent turns waiting for memory: {}",
            waits.iter().map(J::cell).collect::<Vec<_>>().join(", ")
        )
    };
    let work = if work.is_empty() {
        String::new()
    } else {
        format!(" · {work}{more}")
    };
    // The Rust server has no machine-wide heavy-work budget yet (MIGRATION.md S10b): the load alone, not blanks.
    let budget = if heavy.get("budget").is_null() {
        String::new()
    } else {
        format!(
            "{} of this machine's budget {} · ",
            heavy.get("used").cell(),
            heavy.get("budget").cell()
        )
    };
    Some(format!(
        "Heavy work: {budget}load {}/{}{work}{waiting}",
        to_fixed(load, 1),
        J::number_text(cores)
    ))
}

/// `edit status`'s memory record in one readable line; the whole record stays under `--json` (#49).
pub fn memory_line(rss: f64, memory: &J) -> String {
    match memory {
        J::Null => format!("Memory: {}", size(rss)),
        J::Str(text) => format!("Memory: {} · {text}", size(rss)),
        J::Obj(_) => {
            let minute = memory.get("now");
            let (Some(available), Some(total_bytes)) = (
                minute.get("availableBytes").num(),
                minute.get("totalBytes").num(),
            ) else {
                return format!("Memory: {}", size(rss));
            };
            let children: Vec<&J> = minute
                .get("parts")
                .arr()
                .iter()
                .filter(|one| one.get("bytes").num().unwrap_or(0.0) >= 10_000_000.0)
                .collect();
            let held = match minute.get("total").num() {
                Some(total) if total > rss && !children.is_empty() => {
                    let parts = children
                        .iter()
                        .take(3)
                        .map(|one| {
                            let count = one.get("count").num().unwrap_or(1.0);
                            format!(
                                "{}{} {}",
                                one.get("kind").cell(),
                                if count > 1.0 {
                                    format!(" ×{}", J::number_text(count))
                                } else {
                                    String::new()
                                },
                                size(one.get("bytes").num().unwrap_or(0.0))
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("{} (server {}, {parts})", size(total), size(rss))
                }
                _ => size(rss),
            };
            let level = minute
                .get("level")
                .str()
                .map(|level| format!(" · {level}"))
                .unwrap_or_default();
            format!(
                "Memory: {held} · {} free of {}{level}",
                size(available),
                size(total_bytes)
            )
        }
        _ => format!("Memory: {}", size(rss)),
    }
}

/// The lines of what a project has going on (none when it's quiet), indented by `pad` (cli_project.ts `stateLines`).
pub fn state_lines(state: &J, pad: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut said = |line: String| lines.push(format!("{pad}{line}"));
    let import = state.get("import");
    if !import.is_null() && import.get("state").str() != Some("done") {
        said(format!("Import: {}", import.get("line").text()));
    }
    let agent = state.get("agent");
    let queued = agent.get("queued").num().unwrap_or(0.0);
    let queued_words = |queued: f64| {
        format!(
            "{} message{} queued",
            J::number_text(queued),
            if queued == 1.0 { "" } else { "s" }
        )
    };
    if agent.get("running").is_true() {
        let working = match agent.get("line").str() {
            Some(line) => line.to_owned(),
            None => format!(
                "working{}",
                if agent.get("since").is_null() {
                    String::new()
                } else {
                    format!(" for {}", ago_of(agent.get("since")))
                }
            ),
        };
        let waiting = if queued > 0.0 {
            format!(" · {}", queued_words(queued))
        } else {
            String::new()
        };
        said(format!("Agent: {working}{waiting}"));
    } else if !agent.get("first").is_null() {
        said(format!(
            "Agent: its first message waits ({})",
            agent.get("first").get("why").text()
        ));
    } else if queued > 0.0 {
        said(format!("Agent: {}", queued_words(queued)));
    }
    let lock = state.get("lock");
    if lock.get("cloud").is_true() && !lock.get("holder").is_null() {
        said(format!(
            "Lock: {}",
            if lock.get("here").is_true() {
                "held here".to_owned()
            } else {
                format!("held by {}", lock.get("holder").text())
            }
        ));
    }
    if let Some(renders) = state.get("renders").str() {
        said(format!("Renders: {renders}"));
    }
    for line in state.get("library").arr() {
        said(format!("Library: {}", line.text()));
    }
    let export = state.get("export");
    if !export.is_null() {
        said(format!("Export: {}", export.get("line").text()));
    }
    if let Some(share) = state.get("share").str() {
        said(format!("Share: {share}"));
    }
    for why in state.get("waiting").arr() {
        said(format!("Waiting: {}", why.text()));
    }
    for question in state.get("questions").arr() {
        said(format!(
            "Question {}: {}\n{pad}  edit answer {} {} <{}>",
            question.get("id").text(),
            question.get("asks").text(),
            state.get("short").text(),
            question.get("id").text(),
            question.get("answers").text()
        ));
    }
    lines
}

/// `edit status`'s per-project part (#40): a block for each project with something going on here.
async fn in_flight(client: &Client) -> Res<(J, Vec<String>)> {
    let answer = client.api("GET", "/api/host/inflight", None).await?;
    let mut projects = Vec::new();
    let mut lines = Vec::new();
    for state in answer.get("projects").arr() {
        lines.push(format!(
            "{} ({})",
            state.get("name").text(),
            state.get("short").text()
        ));
        lines.extend(state_lines(state, "  "));
        projects.push(
            state
                .clone()
                .spread(&obj! { "tasks" => J::Arr(Vec::new()) }),
        );
    }
    if !lines.is_empty() {
        lines.splice(0..0, [String::new(), "In flight:".to_owned()]);
    }
    Ok((J::Arr(projects), lines))
}

/// "1–3, 5".
fn runs(list: &[f64]) -> String {
    let mut out = Vec::new();
    let mut at = 0;
    while at < list.len() {
        let mut end = at;
        while list
            .get(end + 1)
            .is_some_and(|next| list.get(end).is_some_and(|now| *next == now + 1.0))
        {
            end += 1;
        }
        let (first, last) = (
            list.get(at).copied().unwrap_or(0.0),
            list.get(end).copied().unwrap_or(0.0),
        );
        out.push(if end == at {
            J::number_text(first)
        } else {
            format!("{}–{}", J::number_text(first), J::number_text(last))
        });
        at = end + 1;
    }
    out.join(", ")
}

/// Which voice spoke each cut-in's take, against the channel's voice now (cli_narration.ts, #45).
pub fn narration_lines(narration: &J) -> Vec<String> {
    let voiced: Vec<&J> = narration
        .get("cut_ins")
        .arr()
        .iter()
        .filter(|row| !row.get("media").is_null())
        .collect();
    if voiced.is_empty() {
        return Vec::new();
    }
    let channel = narration.get("channel_voice");
    let whose = |row: &J| {
        let spoken = row.get("spoken_by");
        if spoken.is_null() {
            row.get("voice").text().to_owned()
        } else {
            spoken
                .get("voice_name")
                .str()
                .unwrap_or(spoken.get("voice_id").text())
                .to_owned()
        }
    };
    let mut groups: Vec<(String, Vec<f64>, bool)> = Vec::new();
    for row in &voiced {
        let name = whose(row);
        let number = row.get("cut_in").num().unwrap_or(0.0);
        match groups.iter_mut().find(|(one, _, _)| *one == name) {
            Some(group) => group.1.push(number),
            None => groups.push((name, vec![number], row.get("mismatch").is_true())),
        }
    }
    let said = |name: &str, mismatch: bool| {
        if mismatch {
            format!(
                "{name} (not the channel's voice, {}: revoice_cut_in speaks them again)",
                channel.get("name").text()
            )
        } else if !channel.is_null() && name == channel.get("name").text() {
            format!("{name} (the channel's)")
        } else {
            name.to_owned()
        }
    };
    if let [(name, _, mismatch)] = groups.as_slice() {
        let count = voiced.len();
        return vec![format!(
            "Narration: {count} cut-in{}, {}{}",
            if count == 1 { "" } else { "s" },
            if count == 1 { "" } else { "all " },
            said(name, *mismatch)
        )];
    }
    let mut lines = vec!["Narration:".to_owned()];
    for (name, numbers, mismatch) in &groups {
        lines.push(format!(
            "  {}: cut-in{} {}",
            said(name, *mismatch),
            if numbers.len() == 1 { "" } else { "s" },
            runs(numbers)
        ));
    }
    lines
}

async fn status(client: &Client, given: &Flags) -> Res<()> {
    let port = client.port;
    let host = host_on(&client.home);
    let mode = if host { "on" } else { "off" };
    let found = client.find(Duration::from_secs(10)).await;
    let busy = match found {
        Found::Stopped => {
            say(
                given.json,
                &obj! { "serving" => false, "port" => port, "host" => host },
                &format!("Edit isn't running on :{port} (edit start starts it) · host mode {mode}"),
            );
            return Ok(());
        }
        Found::Other => {
            say(
                given.json,
                &obj! { "serving" => false, "port" => port, "host" => host, "taken" => true },
                &format!("Something that isn't Edit holds :{port} · host mode {mode}"),
            );
            return Ok(());
        }
        Found::Busy { pid } | Found::Starting { pid } => {
            let starting = matches!(found, Found::Starting { .. });
            let why = if starting {
                "is starting"
            } else {
                "hasn't answered for 10 s: busy (edit logs says with what)"
            };
            say(
                given.json,
                &obj! { "serving" => true, "answering" => false, "starting" => starting, "port" => port, "pid" => i64::from(pid), "host" => host },
                &format!("Edit runs on :{port} (pid {pid}) but {why} · host mode {mode}"),
            );
            return Ok(());
        }
        Found::Answering { health, .. } => health.busy,
    };
    let now = client.api("GET", "/api/host/status", None).await?;
    let running = now.get("running").arr();
    let heavy = now.get("heavy");
    let mut lines = vec![
        format!(
            "Edit {} on {} · :{port} · pid {} · up {}",
            now.get("build").cell(),
            now.get("machine").cell(),
            now.get("pid").cell(),
            ago(Some(now_ms() - now.get("up_ms").num().unwrap_or(0.0)))
        ),
        sign_in_status_line(&now),
        host_line(&now),
    ];
    if let Some(gpu) = now.get("gpu").str() {
        lines.push(gpu.to_owned());
    }
    let load = heavy.get("load").num().unwrap_or(0.0);
    let cores = heavy.get("cores").num().unwrap_or(0.0);
    lines.push(if !running.is_empty() {
        format!(
            "Running: {}",
            running.iter().map(J::cell).collect::<Vec<_>>().join("; ")
        )
    } else if !busy.is_empty() {
        format!("Busy: {}", busy.join("; "))
    } else if !heavy.is_null() && heavy.get("entries").arr().is_empty() && load >= cores * 0.7 {
        format!(
            "Nothing of Edit's is running; the machine is loaded by other processes (load {}/{})",
            to_fixed(load, 1),
            J::number_text(cores)
        )
    } else {
        "Nothing running".to_owned()
    });
    if !heavy.is_null() {
        lines.extend(heavy_line(heavy));
    }
    let jobs = now.get("jobs").num().unwrap_or(0.0);
    if jobs > 0.0 {
        lines.push(format!(
            "{} job{} to do (edit jobs)",
            J::number_text(jobs),
            if jobs == 1.0 { "" } else { "s" }
        ));
    }
    for one in now.get("replaced").arr() {
        lines.push(format!("Media replaced: {}", one.cell()));
    }
    lines.push(memory_line(
        now.get("rss").num().unwrap_or(0.0),
        now.get("memory"),
    ));
    if !now.get("cache").is_null() {
        lines.push(cache_status_line(now.get("cache")));
    }
    let (projects, flight) = in_flight(client)
        .await
        .unwrap_or_else(|_| (J::Arr(Vec::new()), Vec::new()));
    lines.extend(flight);
    let value = obj! { "serving" => true, "answering" => true, "port" => port }
        .spread(&now)
        .spread(&obj! { "projects" => projects });
    say(given.json, &value, &lines.join("\n"));
    Ok(())
}

async fn start(client: &Client, given: &Flags) -> Res<()> {
    let (_, started) = client.server(true, true).await?;
    // The sign-in, said loudly when there's none: a signed-out server's cloud work waits for one (#23).
    let account = client.signed_in(Duration::from_secs(60)).await;
    let pid = match &account {
        SignIn::In { pid, .. } => Some(*pid),
        _ => match client.find(Duration::from_secs(1)).await {
            Found::Answering { pid, .. } => pid.map(f64::from),
            Found::Busy { pid } | Found::Starting { pid } => Some(f64::from(pid)),
            Found::Other | Found::Stopped => None,
        },
    };
    let words = format!(
        "Edit {} on :{}{}, {}",
        if started {
            "is running"
        } else {
            "was already running"
        },
        client.port,
        pid.map(|pid| format!(" (pid {})", J::number_text(pid)))
            .unwrap_or_default(),
        sign_in_line(&account)
    );
    let (signed, person) = match &account {
        SignIn::Unknown => (J::Null, J::Null),
        SignIn::Out => (J::Bool(false), J::Null),
        SignIn::In { person, .. } => (J::Bool(true), J::from(person.clone())),
    };
    say(
        given.json,
        &obj! { "running" => true, "port" => client.port, "pid" => pid, "started" => started, "signed_in" => signed, "person" => person },
        &words,
    );
    Ok(())
}

async fn stop(client: &Client, given: &Flags) -> Res<()> {
    let (stopped, pid, forced) = client.stop_server(Duration::from_secs(20)).await?;
    if !stopped {
        say(
            given.json,
            &obj! { "running" => false },
            "Edit isn't running",
        );
        return Ok(());
    }
    let how = if forced {
        format!(
            " (too busy to stop when asked: stopped from outside{})",
            pid.map(|pid| format!(", pid {pid}")).unwrap_or_default()
        )
    } else {
        String::new()
    };
    let host = host_on(&client.home);
    let words = if host {
        format!("Edit stopped{how} (host mode stays on: it starts again at login; edit host off ends that)")
    } else {
        format!("Edit stopped{how}")
    };
    say(
        given.json,
        &obj! { "running" => false, "host" => host, "pid" => pid.map(i64::from), "forced" => forced },
        &words,
    );
    Ok(())
}

async fn host_mode(client: &Client, given: &Flags, what: Option<&str>) -> Res<()> {
    let home = client.home.clone();
    match what {
        Some("on") => {
            let running = client.health(Duration::from_secs(5)).await;
            let note = enable_host(&home, client.port).map_err(Fail::new)?;
            let mut words = vec!["Host mode is on: Edit serves from login and after a reboot, and keeps serving with its window closed.".to_owned()];
            if running.is_some() {
                words.push(
                    "The Edit running now carries on; the login service takes over once it stops."
                        .to_owned(),
                );
            }
            words.extend(note.clone());
            say(
                given.json,
                &obj! { "host" => true, "note" => note },
                &words.join("\n"),
            );
            Ok(())
        }
        Some("off") => {
            if !host_on(&home) {
                // A unit file of host mode's name that isn't enabled (#99): nothing starts it, and it goes now.
                let stale = stale_unit(&home);
                if stale.is_some() {
                    disable_host(&home);
                }
                let words = match &stale {
                    None => "Host mode is off".to_owned(),
                    Some(stale) => {
                        format!("Host mode is off; removed {stale}, which wasn't enabled")
                    }
                };
                say(
                    given.json,
                    &obj! { "host" => false, "removed" => stale },
                    &words,
                );
                return Ok(());
            }
            // The service's server really stops (its window closes with it); a window's own server is left as it is.
            if client.health(Duration::from_secs(5)).await.is_some() {
                let now = client.api("GET", "/api/host/status", None).await?;
                if now.get("service").is_true() {
                    client.api("POST", "/api/host/stop", None).await?;
                    client.wait_for(true, Duration::from_secs(20)).await;
                }
            }
            disable_host(&home);
            say(
                given.json,
                &obj! { "host" => false },
                "Host mode is off: Edit runs only while its window is open (or edit start)",
            );
            Ok(())
        }
        Some(_) => Err(Fail::new("usage: edit host on|off")),
        None => {
            let on = host_on(&home);
            say(
                given.json,
                &obj! { "host" => on },
                &format!(
                    "Host mode is {}",
                    if on {
                        "on (edit host off ends it)"
                    } else {
                        "off (edit host on: Edit serves from login, with its window closed too)"
                    }
                ),
            );
            Ok(())
        }
    }
}

/// Where Edit shows on this computer (the server's show_in.rs).
async fn show_in(client: &Client, given: &Flags, place: &str) -> Res<()> {
    let now = client
        .api("PUT", "/api/show-in", Some(&obj! { "show_in" => place }))
        .await?;
    let words = match (now.get("show_in").text(), cfg!(target_os = "macos")) {
        ("both", true) => "Edit shows in the Dock and the menu bar",
        ("menu-bar", true) => "Edit shows in the menu bar, not the Dock",
        (_, true) => "Edit shows in the Dock",
        ("dock", false) => "Edit isn't in the system tray",
        (_, false) => "Edit shows in the system tray",
    };
    say(given.json, &now, words);
    Ok(())
}

/// A headless computer can be set up in one command. Only install a login service after approval.
fn signed_in(client: &Client, given: &Flags, mut account: J, already: bool) -> Res<()> {
    let email = account.get("person").get("email").str().unwrap_or("?");
    let mut words = format!(
        "{} as {email}",
        if already {
            "Already signed in"
        } else {
            "Signed in"
        }
    );
    if given.has("host") {
        if !host_registered(&client.home) {
            let note = enable_host(&client.home, client.port)
                .map_err(|why| Fail::new(format!("{words}. Couldn’t enable host mode: {why}")))?;
            if let Some(note) = note {
                words.push_str(&format!("\n{note}"));
                account.set("note", J::from(note));
            }
        }
        words.push_str("\nHost mode is on. This computer will appear in edit devices.");
        account.set("host", J::Bool(true));
    }
    say(given.json, &account, &words);
    Ok(())
}

/// Signs in through the running Edit: its browser sign-in on this machine's screen, else a code for any browser.
async fn login(client: &Client, given: &Flags) -> Res<()> {
    let before = client.api("GET", "/api/account", None).await?;
    if before.get("signed_in").is_true() {
        return signed_in(client, given, before, true);
    }
    let env = |name: &str| std::env::var_os(name).is_some();
    let ssh = env("SSH_CONNECTION") || env("SSH_TTY");
    let screen = !ssh && (cfg!(target_os = "macos") || env("DISPLAY") || env("WAYLAND_DISPLAY"));
    // A device code works from any browser, so remote sign-in never depends on the loopback callback.
    let asked = client
        .api("POST", "/api/account/device", Some(&obj! {}))
        .await;
    let mut lines = Vec::new();
    if screen {
        let signing = client
            .api("POST", "/api/account/sign-in", Some(&obj! {}))
            .await?;
        lines.push(format!(
            "finish signing in in the browser that opened (or open {})",
            signing.get("url").text()
        ));
    }
    let device = asked
        .as_ref()
        .map(|asked| asked.get("device").clone())
        .unwrap_or_default();
    if !device.is_null() {
        let complete = device
            .get("verification_uri_complete")
            .str()
            .map(|uri| format!(" (or open {uri})"))
            .unwrap_or_default();
        lines.push(format!(
            "or open {} and enter {}{complete}",
            device.get("verification_uri").text(),
            device.get("user_code").text()
        ));
    }
    if lines.is_empty() {
        let why = match &asked {
            Ok(asked) => asked
                .get("problem")
                .str()
                .unwrap_or("couldn't start signing in")
                .to_owned(),
            Err(error) => error.message.clone(),
        };
        return Err(Fail::new(why));
    }
    err_raw(&format!("edit: {}\n", lines.join("\n      ")));
    let until = Instant::now() + Duration::from_secs(30 * 60);
    while Instant::now() < until {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let now = client.api("GET", "/api/account", None).await?;
        if now.get("signed_in").is_true() {
            return signed_in(client, given, now, false);
        }
        if !now.get("signing_in").is_true() {
            if let Some(problem) = now
                .get("problem")
                .str()
                .filter(|problem| !problem.is_empty())
            {
                return Err(Fail::new(problem));
            }
        }
    }
    Err(Fail::new(
        "nobody finished signing in within 30 minutes; edit login starts again",
    ))
}

async fn whoami(client: &Client, given: &Flags) -> Res<()> {
    let account = client.api("GET", "/api/account", None).await?;
    if account.get("restoring").is_true() {
        say(given.json, &account, "Checking sign-in…");
        return Ok(());
    }
    if !account.get("signed_in").is_true() {
        say(given.json, &account, "Not signed in (edit login)");
        return Err(Fail::silent(1));
    }
    say(
        given.json,
        &account,
        &whoami_line(
            account.get("person").get("email").str().unwrap_or("?"),
            account.get("admin").is_true(),
            account.get("renewal").get("words").str(),
        ),
    );
    Ok(())
}

/// Every channel this person is given (`/api/channels`); none when the server can't say.
pub async fn channel_list(client: &Client) -> Vec<J> {
    client
        .api("GET", "/api/channels", None)
        .await
        .map(|answer| answer.get("channels").arr().to_vec())
        .unwrap_or_default()
}

/// A project as `--json` gives it: its channel's title beside the id (#64).
fn named(one: &J, names: &[(String, String)]) -> J {
    let title = one
        .get("channel")
        .str()
        .and_then(|key| names.iter().find(|(name, _)| name == key))
        .map(|(_, title)| title.clone());
    one.clone().spread(&obj! { "channel_name" => title })
}

/// `edit projects --channel <name|id>`: those on the channel it names, by title, label or handle, or by id (#64).
pub fn projects_on_channel(projects: &[J], wanted: &str, channels: &[J]) -> Res<Vec<J>> {
    let by_id = projects
        .iter()
        .any(|one| one.get("channel").str() == Some(wanted))
        && !channels
            .iter()
            .any(|one| one.get("key").str() == Some(wanted));
    let key = if by_id {
        wanted.to_owned()
    } else {
        channel_named(wanted, channels)?
            .get("key")
            .text()
            .to_owned()
    };
    Ok(projects
        .iter()
        .filter(|one| one.get("channel").str() == Some(key.as_str()))
        .cloned()
        .collect())
}

/// `edit projects`: a line each, whatever the terminal's width: its name cut first, then where its footage is, then
/// its channel; who's editing it only when someone is. A machine holding part of its footage is marked `*`.
pub fn projects_table(projects: &[J], channels: &[(String, String)], room: usize) -> String {
    if projects.is_empty() {
        return "No projects yet".to_owned();
    }
    let mut partly = false;
    let rows: Vec<J> = projects
        .iter()
        .map(|one| {
            let mut machines: Vec<&J> = one.get("machines").arr().iter().collect();
            // Those holding all of it first: a cell cut in the middle keeps its end, and a partial one's `*` with it.
            machines.sort_by_key(|where_| !where_.get("complete").is_true());
            let machines: Vec<String> = machines
                .iter()
                .map(|where_| {
                    let complete = where_.get("complete").is_true();
                    partly |= !complete;
                    format!(
                        "{}{}",
                        machine_words(where_.get("machine")),
                        if complete { "" } else { "*" }
                    )
                })
                .collect();
            let channel = match one.get("channel").str() {
                None => String::new(),
                Some(key) => channels
                    .iter()
                    .find(|(name, _)| name == key)
                    .map_or_else(|| key.to_owned(), |(_, title)| title.clone()),
            };
            let footage = if !machines.is_empty() {
                machines.join(", ")
            } else if one.get("here").is_true() {
                format!(
                    "{}{}",
                    this_machine(),
                    if one.get("cloud").is_true() {
                        ""
                    } else {
                        " only"
                    }
                )
            } else {
                String::new()
            };
            obj! {
                "id" => one.get("short").cell(),
                "name" => one.get("name").cell(),
                "channel" => channel,
                "done" => if one.get("done").is_true() { "done" } else { "" },
                "footage" => footage,
                "editing on" => machine_words(one.get("locked_by")),
                "changed" => ago_of(one.get("modified_ms")),
            }
        })
        .collect();
    let listed = table_fit(
        &rows,
        &[
            "id",
            "name",
            "channel",
            "done",
            "footage",
            "editing on",
            "changed",
        ],
        Fit {
            fit: &["name", "footage", "channel", "editing on", "done"],
            room,
            drop: &["editing on", "footage", "channel", "done"],
            middle: &["footage", "editing on"],
        },
    );
    if partly && listed.contains('*') {
        format!("{listed}\n* holds part of its footage")
    } else {
        listed
    }
}

async fn projects(client: &Client, given: &Flags) -> Res<()> {
    let answer = client
        .api("GET", "/api/host/projects?machines=1", None)
        .await?;
    let channels = channel_list(client).await;
    let done = client.done_keys().await;
    let names: Vec<(String, String)> = channels
        .iter()
        .map(|one| {
            (
                one.get("key").text().to_owned(),
                one.get("title").text().to_owned(),
            )
        })
        .collect();
    let all = answer.get("projects").arr();
    let picked = match given.get("channel") {
        None => all.to_vec(),
        Some(wanted) => projects_on_channel(all, &wanted, &channels)?,
    };
    let shown: Vec<J> = picked
        .into_iter()
        .map(|one| {
            let is_done = done.contains(&format!("edit:{}", one.get("id").text()));
            one.spread(&obj! { "done" => is_done })
        })
        .collect();
    let value = J::Arr(shown.iter().map(|one| named(one, &names)).collect());
    say(given.json, &value, &projects_table(&shown, &names, width()));
    Ok(())
}

async fn project(client: &Client, given: &Flags, query: &str) -> Res<()> {
    let found = client.resolve_project(query).await?;
    let path = encode(&found.id);
    let listed = client
        .api("GET", "/api/host/projects?machines=1", None)
        .await?;
    let exports = client
        .api("GET", &format!("/api/projects/{path}/exports"), None)
        .await
        .unwrap_or(J::Arr(Vec::new()));
    let review = client
        .api("GET", &format!("/api/projects/{path}/review"), None)
        .await
        .unwrap_or(J::Null);
    let jobs = client.api("GET", "/api/host/jobs", None).await?;
    let state = client
        .api("GET", &format!("/api/host/projects/{path}/state"), None)
        .await
        .unwrap_or(J::Null);
    let narration = client
        .api("GET", &format!("/api/host/projects/{path}/narration"), None)
        .await
        .unwrap_or(J::Null);
    let channels = client.channel_names().await;
    let one = listed.get("projects").arr().iter().find(|row| row.get("id").str() == Some(found.id.as_str())).cloned().unwrap_or_else(|| obj! { "id" => found.id.as_str(), "short" => found.short.as_str(), "name" => found.name.as_str() });
    let own: Vec<J> = jobs
        .get("jobs")
        .arr()
        .iter()
        .filter(|job| job.get("project").str() == Some(found.id.as_str()))
        .cloned()
        .collect();
    let review_url = review.get("review").get("url").clone();
    let value = named(&one, &channels).spread(&obj! {
        "exports" => exports.clone(),
        "review" => review_url.clone(),
        "jobs" => J::Arr(own.clone()),
        "state" => state.clone(),
        "tasks" => J::Arr(Vec::new()),
        "narration" => narration.clone(),
    });
    let locked = one.get("locked_by");
    let place = if one.get("cloud").is_true() {
        format!(
            "cloud{}",
            if locked.is_null() {
                String::new()
            } else {
                format!(", being edited on {}", machine_words(locked))
            }
        )
    } else {
        format!("{} only", this_machine())
    };
    let changed = ago_of(one.get("modified_ms"));
    let edited_on = if one.get("edited_on").is_null() {
        String::new()
    } else {
        format!(" on {}", machine_words(one.get("edited_on")))
    };
    let footage = one
        .get("machines")
        .arr()
        .iter()
        .map(|where_| {
            format!(
                "{} {}{}",
                machine_words(where_.get("machine")),
                size(where_.get("bytes").num().unwrap_or(0.0)),
                if where_.get("complete").is_true() {
                    ""
                } else {
                    " (partly)"
                }
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let footage = if !footage.is_empty() {
        footage
    } else if one.get("here").is_true() {
        this_machine()
    } else if one.get("cloud").is_true() {
        "in the cloud, on no computer whole".to_owned()
    } else {
        "not on any machine yet".to_owned()
    };
    let mut lines = vec![
        format!(
            "{} · {} · {}",
            one.get("name").text(),
            one.get("short").text(),
            one.get("id").text()
        ),
        format!(
            "Channel {} · {place} · changed {} ago{edited_on}",
            channel_words(one.get("channel"), &channels),
            if changed.is_empty() {
                "?"
            } else {
                changed.as_str()
            }
        ),
        format!("Footage: {footage}"),
    ];
    if let Some(url) = review_url.str() {
        lines.push(format!("Review: {url}"));
    }
    if !exports.arr().is_empty() {
        let rows: Vec<J> = exports
            .arr()
            .iter()
            .take(5)
            .map(|made| {
                let place = made.get("place").str();
                let file = if place == Some("cloud-only") {
                    format!("{} (cloud only)", made.get("name").text())
                } else if made.get("missing").is_true() || place == Some("gone") {
                    format!("{} (gone)", made.get("name").text())
                } else {
                    made.get("path").cell()
                };
                let upload = made.get("upload").str();
                let review = match made.get("version").num() {
                    Some(version) => format!("v{}", J::number_text(version)),
                    None => match upload {
                        Some(state @ ("uploading" | "failed")) => state.to_owned(),
                        _ => String::new(),
                    },
                };
                obj! {
                    "file" => file,
                    "size" => made.get("bytes").num().map(size).unwrap_or_default(),
                    "when" => format!("{} ago", ago_of(made.get("finished_ms"))),
                    "review" => review,
                    "rev" => made.get("revision").num().map(|revision| format!("r{}", J::number_text(revision))).unwrap_or_default(),
                    "stale" => match made.get("stale").bool() { None => "", Some(true) => "yes", Some(false) => "no" },
                }
            })
            .collect();
        lines.push("Exports:".to_owned());
        lines.push(table(
            &rows,
            &["file", "size", "when", "review", "rev", "stale"],
        ));
    }
    if !own.is_empty() {
        let rows: Vec<J> = own.iter().map(|job| obj! { "key" => job.get("key").cell(), "state" => job.get("state").cell(), "step" => job.get("step").cell() }).collect();
        lines.push("Jobs:".to_owned());
        lines.push(table_fit(
            &rows,
            &["key", "state", "step"],
            Fit::cut(&["step", "key"]),
        ));
    }
    if !narration.is_null() {
        lines.extend(narration_lines(&narration));
    }
    if !state.is_null() {
        lines.extend(state_lines(&state, ""));
    }
    say(given.json, &value, &lines.join("\n"));
    Ok(())
}

/// Shows an Edit page (`/p/<id>`, `/channels/<key>`) in Edit's window: the open one, told to; else a window opened onto it.
pub async fn open_page(client: &Client, page: &str) -> Res<()> {
    let shown = client
        .api("POST", "/api/host/open", Some(&obj! { "path" => page }))
        .await?;
    if shown.get("shown").is_true() {
        return Ok(());
    }
    let url = format!("http://127.0.0.1:{}{page}", client.port);
    let command: Option<Vec<String>> = if cfg!(target_os = "macos") {
        let now = client.api("GET", "/api/host/status", None).await?;
        Some(match now.get("bundle").str() {
            Some(bundle) => vec![
                "/usr/bin/open".to_owned(),
                "-a".to_owned(),
                bundle.to_owned(),
                "--args".to_owned(),
                "--port".to_owned(),
                client.port.to_string(),
                "--page".to_owned(),
                url.clone(),
            ],
            None => vec!["/usr/bin/open".to_owned(), url.clone()],
        })
    } else {
        window_command(&client.home, client.port).map(|command| {
            command
                .into_iter()
                .map(|arg| {
                    if arg.starts_with("--app=") {
                        format!("{}{page}", arg.trim_end_matches('/'))
                    } else {
                        arg
                    }
                })
                .collect()
        })
    };
    let Some(command) = command else {
        return Err(Fail::new(format!(
            "Edit's window is Google Chrome's, and there's none here: open {url} in a browser"
        )));
    };
    let Some((program, args)) = command.split_first() else {
        return Ok(());
    };
    std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| Fail::new(format!("couldn't open Edit's window: {error}")))?;
    Ok(())
}

/// Chrome's command for Edit's window onto the server at `port` (linux_desktop.ts `windowCommand`), or None.
pub fn window_command(home: &str, port: u16) -> Option<Vec<String>> {
    const CHROMES: &[&str] = &[
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "/opt/google/chrome/chrome",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/google-chrome",
        "/usr/bin/chromium",
        "/usr/bin/microsoft-edge",
    ];
    let browser = CHROMES
        .iter()
        .find(|path| std::path::Path::new(path).is_file())?;
    let mut command = vec![
        (*browser).to_owned(),
        format!("--app=http://edit.localhost:{port}/"),
        format!(
            "--user-data-dir={}",
            std::path::Path::new(home).join("window").display()
        ),
        "--class=Edit".to_owned(),
        "--no-first-run".to_owned(),
        "--no-default-browser-check".to_owned(),
        "--password-store=basic".to_owned(),
        "--hide-crash-restore-bubble".to_owned(),
        "--window-size=1600,1000".to_owned(),
    ];
    // On NVIDIA Linux, Chrome can expose navigator.gpu yet return no adapter.
    // Let ANGLE use Vulkan for rendering while Chrome presents the window.
    if cfg!(target_os = "linux") && std::path::Path::new("/dev/nvidiactl").exists() {
        command.extend([
            "--enable-features=Vulkan".to_owned(),
            "--use-angle=vulkan".to_owned(),
            "--disable-vulkan-surface".to_owned(),
        ]);
    }
    Some(command)
}

/// An ended job (done, failed, given up) shows for this long after its last change; then only under --all (#98).
pub const JOBS_ENDED_SHOWN_MS: f64 = 10.0 * 60_000.0;

/// The key `edit jobs` shows: an archive's whole output path cut to its file's name (#144).
pub fn job_key_shown(key: &str) -> String {
    let mut parts = key.split(':');
    let kind = parts.next().unwrap_or("");
    let project = parts.next().unwrap_or("");
    let part = parts.collect::<Vec<_>>().join(":");
    if kind != "archive" || part.is_empty() {
        return key.to_owned();
    }
    let name = part
        .split(['/', '\\'])
        .rfind(|one| !one.is_empty())
        .unwrap_or(&part);
    format!("{kind}:{project}:{name}")
}

/// The jobs `edit jobs` shows: those under way, and those that ended in the last ten minutes; every one with --all.
pub fn shown_jobs(jobs: &[J], all: bool, now: f64) -> (Vec<J>, usize) {
    let shown: Vec<J> = if all {
        jobs.to_vec()
    } else {
        jobs.iter()
            .filter(|job| {
                matches!(job.get("state").text(), "queued" | "running" | "waiting")
                    || now - job.get("updated_ms").num().unwrap_or(0.0) < JOBS_ENDED_SHOWN_MS
            })
            .cloned()
            .collect()
    };
    let hidden = jobs.len() - shown.len();
    (shown, hidden)
}

/// `edit jobs`: a line each; the key whole as long as it can be (what `edit jobs cancel` and `edit wait` take). Each
/// time says what it is in its own cell, "17 min left" and "19m ago", so a line read alone isn't misread (#98).
pub fn jobs_table(jobs: &[J], room: usize, hidden: usize) -> String {
    let more = if hidden == 0 {
        String::new()
    } else {
        format!("{hidden} that ended earlier: edit jobs --all")
    };
    if jobs.is_empty() {
        return if hidden == 0 {
            "No jobs".to_owned()
        } else {
            format!("No jobs under way ({more})")
        };
    }
    let rows: Vec<J> = jobs
        .iter()
        .map(|job| {
            let progress = job.get("progress").num().map(|share| format!(" {}%", js_round(share * 100.0))).unwrap_or_default();
            let why = [job.get("error"), job.get("why"), job.get("given_up")].into_iter().find_map(J::str).unwrap_or("");
            obj! {
                "key" => job_key_shown(job.get("key").text()),
                "project" => job.get("short").cell(),
                "state" => job.get("state").cell(),
                "step" => format!("{}{progress}", job.get("step").cell()).trim().to_owned(),
                "left" => job.get("eta_s").num().map(|eta| format!("{} left", lasting(eta))).unwrap_or_default(),
                "changed" => if job.get("updated_ms").num().unwrap_or(0.0) > 0.0 { format!("{} ago", ago_of(job.get("updated_ms"))) } else { String::new() },
                "why" => why,
            }
        })
        .collect();
    let listed = table_fit(
        &rows,
        &["key", "project", "state", "step", "left", "changed", "why"],
        Fit {
            fit: &["why", "step", "key"],
            room,
            drop: &["changed", "left", "why"],
            middle: &[],
        },
    );
    if hidden == 0 {
        listed
    } else {
        format!("{listed}\n{more}")
    }
}

async fn jobs(client: &Client, given: &Flags, what: Option<&str>, key: Option<&str>) -> Res<()> {
    let answer = client.api("GET", "/api/host/jobs", None).await?;
    let jobs = answer.get("jobs").arr();
    if what == Some("cancel") {
        let Some(key) = key else {
            return Err(Fail::new("usage: edit jobs cancel <key>"));
        };
        let exact = jobs
            .iter()
            .filter(|job| job.get("key").str() == Some(key))
            .count()
            == 1;
        let mut matches: Vec<String> = if exact {
            vec![key.to_owned()]
        } else {
            jobs.iter()
                .map(|job| job.get("key").text().to_owned())
                .filter(|one| one.starts_with(key))
                .collect()
        };
        if matches.len() != 1 {
            if matches.len() > 1 {
                return Err(Fail::new(format!(
                    "\"{key}\" matches {}",
                    matches.join(", ")
                )));
            }
            if !key.contains(':') {
                return Err(Fail::new(format!("no job {key} (edit jobs lists them)")));
            }
            matches.push(key.to_owned());
        }
        let chosen = matches.first().cloned().unwrap_or_default();
        let done = client
            .api(
                "POST",
                "/api/host/jobs/cancel",
                Some(&obj! { "key" => chosen }),
            )
            .await?;
        let words = if done.get("ended").is_true() {
            format!("Already ended {}", done.get("cancelled").cell())
        } else {
            format!(
                "Cancelled {}{}",
                done.get("cancelled").cell(),
                cancel_words(&done)
            )
        };
        say(given.json, &done, &words);
        return Ok(());
    }
    if what.is_some() {
        return Err(Fail::new("usage: edit jobs [--all] [cancel <key>]"));
    }
    let (shown, hidden) = shown_jobs(jobs, given.has("all"), now_ms());
    say(
        given.json,
        &J::Arr(shown.clone()),
        &jobs_table(&shown, width(), hidden),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::ANY;

    #[test]
    fn heavy_work_says_the_budget_only_when_the_server_keeps_one() {
        let empty: Vec<J> = Vec::new();
        let bun = obj! { "entries" => empty.clone(), "memoryWaits" => empty.clone(), "load" => 30.0, "cores" => 32.0, "used" => 1.0, "budget" => 2.0 };
        assert_eq!(
            heavy_line(&bun).as_deref(),
            Some("Heavy work: 1 of this machine's budget 2 · load 30.0/32")
        );
        let rust = obj! { "entries" => empty.clone(), "memoryWaits" => empty.clone(), "load" => 30.0, "cores" => 32.0 };
        assert_eq!(
            heavy_line(&rust).as_deref(),
            Some("Heavy work: load 30.0/32")
        );
        let idle = obj! { "entries" => empty.clone(), "memoryWaits" => empty, "load" => 1.0, "cores" => 32.0 };
        assert_eq!(heavy_line(&idle), None);
    }

    #[test]
    fn jobs_say_their_times_in_their_own_cells() {
        let now = now_ms();
        let jobs = vec![
            obj! { "key" => "export:p1", "short" => "abcde", "state" => "running", "step" => "encoding", "progress" => 0.42, "eta_s" => 1020.0, "updated_ms" => now - 60_000.0 },
            obj! { "key" => "archive:p1:/a/b/c.zip", "short" => "abcde", "state" => "done", "updated_ms" => now - 3_600_000.0 },
        ];
        let (shown, hidden) = shown_jobs(&jobs, false, now);
        assert_eq!((shown.len(), hidden), (1, 1));
        let text = jobs_table(&shown, ANY, hidden);
        assert!(text.contains("encoding 42%"), "{text}");
        assert!(text.contains("17 min left"));
        assert!(text.contains("1m ago"));
        assert!(text.ends_with("1 that ended earlier: edit jobs --all"));
        assert_eq!(job_key_shown("archive:p1:/a/b/c.zip"), "archive:p1:c.zip");
        assert_eq!(jobs_table(&[], ANY, 0), "No jobs");
    }

    #[test]
    fn projects_fit_eighty_columns() {
        let projects = vec![
            obj! { "id" => "p1", "short" => "abcde", "name" => "A project with a long and winding name that goes on", "channel" => "ch-1", "cloud" => true, "here" => true, "locked_by" => J::Null, "modified_ms" => now_ms() - 120_000.0, "machines" => J::Arr(vec![obj! { "machine" => "Someone's MacBook Pro M4 Max", "bytes" => 1.0, "complete" => false }]) },
        ];
        let text = projects_table(
            &projects,
            &[("ch-1".to_owned(), "Sam's Compilations".to_owned())],
            80,
        );
        for line in text.lines() {
            assert!(crate::table::chars(line) <= 80, "{line}");
        }
        assert!(text.ends_with("* holds part of its footage"));
    }
}
