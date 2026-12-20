//! What the server program does for `edit` (MIGRATION.md S10). This command stays slim (no engine, GPU or TLS
//! linked), so `cloud`, `support`, `remote` and `launcher` are handed to the server program whole (`edit-server`, or the
//! window's binary: host.rs `server_binary`), its output and exit code theirs; `serve` becomes it (misc.rs); and
//! `update` has it install the build (one JSON line back), then restarts the running Edit from here as asked.
//!
//! `edit app` opens Edit's window. On a Mac that's the window's binary, the server inside it (`--port`, `--home`
//! passed on). On Linux it's Chrome's app window (WebKitGTK has no WebGPU) onto the server, started headless first
//! when none runs and stopped again when the window closes; the window's Chrome profile lets Edit's page show
//! notifications without asking (linux_desktop.ts `allowNotifications`).

mod desktop;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::client::{Client, Found};
use crate::flags::Flags;
use crate::host::{self, no_server, server_binary, DEFAULT_PORT};
use crate::json::J;
use crate::{err_raw, obj, out, say, Fail, Res};

/// The server program's `sub` in this process's place, with `args`.
pub(crate) fn hand_over(sub: &str, args: &[String]) -> Res<()> {
    use std::os::unix::process::CommandExt;
    let program = server_binary().ok_or_else(|| Fail::new(no_server()))?;
    let error = std::process::Command::new(&program)
        .arg(sub)
        .args(args)
        .exec();
    Err(Fail::new(format!(
        "couldn't start {}: {error}",
        program.display()
    )))
}

const BACKFILL_USAGE: &str = "usage: edit cloud backfill <project id> [--port N]";

/// `edit cloud …`: `backfill` through the running Edit (cloud.ts `backfillCli`), the rest by the server program.
pub async fn cloud(client: &Client, args: &[String]) -> Res<()> {
    if args.first().map(String::as_str) != Some("backfill") {
        return hand_over("cloud", args);
    }
    let given = Flags::parse(args.get(1..).unwrap_or_default());
    let Some(asked) = given.rest.first() else {
        return Err(Fail::new(BACKFILL_USAGE));
    };
    let looks_like_path = asked.starts_with('.')
        || asked.chars().any(char::is_whitespace)
        || (asked.contains('/') && !asked.starts_with("http://") && !asked.starts_with("https://"));
    if looks_like_path {
        return Err(Fail::new(BACKFILL_USAGE));
    }
    let id = match client.resolve_project(asked).await {
        Ok(found) => found.id,
        Err(_) => asked.clone(),
    };
    err_raw(&format!(
        "backfilling {id} through the Edit on port {} (big files take a while)…\n",
        client.port
    ));
    let done = client
        .api("POST", &format!("/api/projects/{id}/cloud/backfill"), None)
        .await?;
    out(&done.compact());
    Ok(())
}

/// `edit support …`: the server program's (it calls an owner's shared Edit over HTTPS).
pub fn support(args: &[String]) -> Res<()> {
    hand_over("support", args)
}

/// `edit remote …`: the server program's (remote_cli.rs: the team's computers through their tunnels, and what they
/// sent to the cloud).
pub fn remote(args: &[String]) -> Res<()> {
    hand_over("remote", args)
}

/// `edit launcher`: `edit` first on PATH, and on Linux Edit in the desktop's apps.
pub fn launcher(args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if given.want_help() {
        out("usage: edit launcher  (puts edit on PATH, and Edit in a Linux desktop's apps)");
        return Ok(());
    }
    hand_over("launcher", &[])
}

// ---------------------------------------------------------------------------------------------------- app

/// `edit app`: Edit's window, on this home and port.
pub async fn app(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if given.want_help() {
        out("usage: edit app [--port N] [--home DIR | --dev]  (Edit's window, its server started when none runs)");
        return Ok(());
    }
    given.check(&[], "usage: edit app [--port N] [--home DIR | --dev]")?;
    if cfg!(target_os = "macos") {
        return open_window(client);
    }
    // Chrome must never open another home's server just because it answered on the requested port.
    let alternate;
    let client =
        if client.running_mark().is_none() && client.listening(Duration::from_secs(2)).await {
            let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
                .map_err(|e| Fail::new(e.to_string()))?;
            let port = listener
                .local_addr()
                .map_err(|e| Fail::new(e.to_string()))?
                .port();
            alternate = Client::new(port, &client.home, Some(true));
            &alternate
        } else {
            client
        };
    let url = format!("http://127.0.0.1:{}/", client.port);
    let window = crate::commands::host::window_command(&client.home, client.port).ok_or_else(|| {
        Fail::new(format!("Edit's window is Google Chrome's: install it (https://www.google.com/chrome/), or open {url} in a browser"))
    })?;
    allow_notifications(&client.home, client.port);
    let (_, started) = client.server(true, false).await?;
    if !started
        && client
            .api("POST", "/api/host/open", Some(&obj! { "focus" => true }))
            .await
            .is_ok_and(|answer| answer.get("shown").is_true())
    {
        return Ok(());
    }
    let (program, rest) = window
        .split_first()
        .ok_or_else(|| Fail::new("no window to open"))?;
    let opened = Instant::now();
    let status = desktop::run(program, rest, &client.home, client.port)
        .await
        .map_err(|error| Fail::new(format!("couldn't open Edit's window: {error}")))?;
    // A window that stayed open, closed: the server this started goes with it. One handed to a Chrome already open
    // on Edit's profile returns at once and leaves the server to that window.
    if started && opened.elapsed() > Duration::from_secs(5) {
        err_raw("edit: the window closed: stopping Edit\n");
        client.stop_server(Duration::from_secs(20)).await?;
    }
    if status.success() {
        Ok(())
    } else {
        Err(Fail::silent(status.code().unwrap_or(1)))
    }
}

/// A Mac's window binary in this process's place: it serves inside itself, or opens onto the Edit on the port.
fn open_window(client: &Client) -> Res<()> {
    use std::os::unix::process::CommandExt;
    let window = host::window_binary().ok_or_else(|| {
        Fail::new(format!(
            "this edit has no window beside it (Edit.app's, or edit-window): open http://127.0.0.1:{}/ in a browser",
            client.port
        ))
    })?;
    let mut command = std::process::Command::new(&window);
    if client.port != DEFAULT_PORT {
        command.args(["--port", &client.port.to_string()]);
    }
    if client.home != host::default_home() {
        command.args(["--home", &client.home]);
    }
    let error = command.exec();
    Err(Fail::new(format!(
        "couldn't open {}: {error}",
        window.display()
    )))
}

/// Lets Edit's page in the Linux window show notifications without asking: the window's own Chrome profile allows
/// them for its origin, written before Chrome starts (it reads its profile only then). A block set in the window
/// stays.
pub fn allow_notifications(home: &str, port: u16) {
    set_notifications(home, port, false);
}

fn set_notifications(home: &str, port: u16, again: bool) {
    let profile = Path::new(home).join("window");
    if chrome_on(&profile) {
        return;
    }
    let path = profile.join("Default").join("Preferences");
    let mut prefs = match std::fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice::<serde_json::Value>(&bytes) {
            Ok(value) if value.is_object() => value,
            _ => return, // Never replace an unreadable profile with an empty one.
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(_) => return,
    };
    let origin = format!("http://edit.localhost:{port},*");
    let mut at = &mut prefs;
    for key in ["profile", "content_settings", "exceptions", "notifications"] {
        if !at.get(key).is_some_and(serde_json::Value::is_object) {
            if let Some(map) = at.as_object_mut() {
                map.insert(key.to_owned(), serde_json::json!({}));
            }
        }
        let Some(next) = at.get_mut(key) else { return };
        at = next;
    }
    if at
        .get(&origin)
        .and_then(|setting| setting.get("setting"))
        .is_some_and(|value| !again || value.as_u64() == Some(1))
    {
        return;
    }
    if let Some(map) = at.as_object_mut() {
        map.insert(origin, serde_json::json!({ "setting": 1 }));
    }
    let written = (|| -> std::io::Result<()> {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        std::fs::create_dir_all(profile.join("Default"))?;
        let stage = path.with_extension(format!("edit-{}", std::process::id()));
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&stage)?;
        let written = out.write_all(prefs.to_string().as_bytes()).and_then(|()| {
            if chrome_on(&profile) {
                return Err(std::io::Error::other("Chrome has opened this profile"));
            }
            std::fs::rename(&stage, &path)
        });
        if written.is_err() {
            let _ = std::fs::remove_file(stage);
        }
        written
    })();
    if let Err(error) = written {
        err_raw(&format!(
            "edit: letting Edit's window show notifications: {error}\n"
        ));
    }
}

/// Whether a Chrome runs on `profile` now: its lock names this machine and a live process (one killed leaves it).
fn chrome_on(profile: &Path) -> bool {
    let Ok(target) = std::fs::read_link(profile.join("SingletonLock")) else {
        return false;
    };
    let target = target.to_string_lossy().into_owned();
    let Some((machine, pid)) = target.rsplit_once('-') else {
        return true;
    };
    let Ok(pid) = pid.parse::<i32>() else {
        return true;
    };
    // Another machine's lock (a shared home): not ours to judge.
    machine != hostname() || crate::client::alive(pid)
}

fn hostname() -> String {
    let mut name = [0_u8; 256];
    // SAFETY: gethostname writes at most `len` bytes into the buffer we own.
    let ok = unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } == 0;
    if !ok {
        return String::new();
    }
    let end = name
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(name.len());
    String::from_utf8_lossy(name.get(..end).unwrap_or_default()).into_owned()
}

// ---------------------------------------------------------------------------------------------------- update

pub const UPDATE_USAGE: &str = "usage: edit update [--channel nightly|stable | --to <tag>] [--check] [--restart] [--json]
  --channel nightly|stable   install that channel's newest build and remember it
  --to <tag>                 install a specific build (e.g. nightly-110, v0.2.0)
  --check                    only check what's newest (changes nothing)
  --restart                  restart the running Edit onto the installed build
  --restart-when-idle        install now; restart the running Edit once the window has been idle 20 minutes";

/// `edit update` (cli_update.ts): the server program installs where it lives (a release's folder, Edit.app) and
/// says what it did as one JSON line; the running Edit is restarted from here when asked. A source build installs
/// nothing and says so.
pub async fn update(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if given.want_help() {
        out(UPDATE_USAGE);
        return Ok(());
    }
    given.check(
        &["channel", "to", "check", "restart", "restart-when-idle"],
        UPDATE_USAGE,
    )?;
    if !given.rest.is_empty() {
        return Err(Fail::new(format!(
            "unexpected argument {}\n{UPDATE_USAGE}",
            given.rest.join(" ")
        )));
    }
    let restart = given.has("restart");
    let when_idle = given.has("restart-when-idle");
    if restart && when_idle {
        return Err(Fail::code(
            1,
            "--restart or --restart-when-idle: give one of them",
        ));
    }
    let program = server_binary().ok_or_else(|| Fail::new(no_server()))?;
    if cfg!(target_os = "linux") && !given.has("check") {
        if let Some(mark) = client.running_mark() {
            if mark
                .build
                .strip_prefix("nightly-")
                .and_then(|n| n.parse::<u32>().ok())
                .is_some_and(|n| n <= 137)
            {
                return Err(Fail::new(
                    "Stop the old single-program Edit before replacing its tools",
                ));
            }
        }
    }
    let mut command = std::process::Command::new(&program);
    command.args(["update", "--home", &client.home]);
    for name in ["channel", "to"] {
        if let Some(value) = given.get(name) {
            command.args([format!("--{name}"), value]);
        }
    }
    if given.has("check") {
        command.arg("--check");
    }
    if given.json {
        command.arg("--quiet");
    }
    let ran = command
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .output()
        .map_err(|error| Fail::new(format!("couldn't run {}: {error}", program.display())))?;
    if !ran.status.success() {
        return Err(Fail::silent(ran.status.code().unwrap_or(1)));
    }
    let said = String::from_utf8_lossy(&ran.stdout);
    let answer = said
        .lines()
        .rev()
        .find_map(|line| {
            J::parse(line.trim())
                .ok()
                .filter(|one| matches!(one, J::Obj(_)))
        })
        .ok_or_else(|| {
            Fail::code(
                1,
                format!(
                    "{} said nothing edit understands: {said}",
                    program.display()
                ),
            )
        })?;
    let current = answer.get("current").text().to_owned();
    let channel = answer.get("channel").text().to_owned();
    if given.has("check") {
        let newest = answer.get("newest").str().unwrap_or_default().to_owned();
        let due = answer.get("update").is_true();
        let how = match (given.get("to"), given.get("channel")) {
            (Some(to), _) => format!(" --to {to}"),
            (None, Some(asked)) => format!(" --channel {asked}"),
            _ => String::new(),
        };
        let words = if due {
            format!("{newest} is out (this is {current}, {channel} channel): edit update{how} installs it")
        } else {
            format!("Edit is up to date ({current}, {channel} channel)")
        };
        say(
            given.json,
            &obj! { "current" => current.as_str(), "newest" => answer.get("newest").str(), "channel" => channel.as_str(), "update" => due },
            &words,
        );
        return Ok(());
    }
    let source = answer.get("says").str();
    if let Some(says) = source.filter(|_| !restart) {
        say(given.json, &answer, says);
        return Ok(());
    }
    let mut value = answer.clone();
    let mut words = Vec::new();
    let updated = answer.get("updated").is_true();
    if updated {
        let installed = answer.get("installed").text().to_owned();
        let previous = answer.get("previous").text().to_owned();
        words.push(match answer.get("bundle").str() {
            Some(bundle) => format!("Installed {current} at {bundle}"),
            None => {
                let name = Path::new(&installed)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "edit".to_owned());
                format!(
                    "Installed {current} at {installed} ({previous} kept as {name}.prev beside it)"
                )
            }
        });
    } else if let Some(source) = source {
        words.push(source.to_owned());
    } else {
        words.push(format!("Edit is up to date ({current}, {channel} channel)"));
    }
    let found = client.find(Duration::from_secs(10)).await;
    let (running, pid, running_build) = match &found {
        Found::Stopped | Found::Other => (false, None, None),
        Found::Answering { pid, health } => (true, *pid, Some(health.version.clone())),
        Found::Busy { pid } | Found::Starting { pid } => (true, Some(*pid), None),
    };
    let port = client.port;
    let pid_words = pid.map(|pid| format!(" (pid {pid})")).unwrap_or_default();
    let on_it = running_build.as_deref() == Some(current.as_str());
    if restart {
        if !running {
            words.push(if updated {
                "Edit wasn't running (edit start starts it)".to_owned()
            } else {
                "Edit isn't running (edit start starts it)".to_owned()
            });
        } else if on_it && !updated {
            words.push(format!(
                "Edit on :{port} is already running {current}{pid_words}"
            ));
        } else {
            let (pid, build) = restart_running(client, pid, &current).await?;
            value.set(
                "restarted",
                obj! { "pid" => pid, "build" => build.as_str() },
            );
            words.push(format!(
                "Edit on :{port} started again on {build} (pid {})",
                J::number_text(pid)
            ));
        }
    } else if when_idle {
        if !running {
            words.push(if updated {
                "Edit isn't running; the update is installed and starts normally next time"
                    .to_owned()
            } else {
                "Edit isn't running; it starts on the installed build next time".to_owned()
            });
        } else if on_it && !updated {
            words.push(format!(
                "Edit on :{port} is already running {current}{pid_words}"
            ));
        } else {
            let marker = Path::new(&client.home).join("restart-when-idle.json");
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_millis());
            std::fs::write(&marker, format!("{{\"at\":{now}}}"))
                .map_err(|error| Fail::code(1, format!("{}: {error}", marker.display())))?;
            value.set("restart_when_idle", J::Bool(true));
            words.push(format!("Edit on :{port} starts again on {current} once its window has been idle for 20 minutes and nothing is running"));
        }
    } else if updated && running {
        words.push(format!("The Edit running on :{port} is still on its old build until it starts again: edit update --restart, or edit stop then edit start"));
    }
    say(given.json, &value, &words.join("\n"));
    Ok(())
}

/// The running Edit stopped and started again on the build installed now (its login service's way in host mode):
/// its pid and build once it answers.
async fn restart_running(client: &Client, old: Option<i32>, expected: &str) -> Res<(f64, String)> {
    if !host::restart_service(&client.home, old) {
        client.stop_server(Duration::from_secs(20)).await?;
        client.server(true, true).await?;
    }
    let until = Instant::now() + Duration::from_secs(120);
    let mut last = None;
    while Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(400)).await;
        if !client.listening(Duration::from_secs(1)).await {
            continue;
        }
        let Ok(now) = client
            .api_wait("GET", "/api/host/status", None, Duration::from_secs(5))
            .await
        else {
            continue;
        };
        let Some(pid) = now
            .get("pid")
            .num()
            .filter(|n| *n > 1. && Some(*n as i32) != old)
        else {
            continue;
        };
        let Some(build) = now.get("build").str() else {
            continue;
        };
        if build == expected {
            return Ok((pid, build.to_owned()));
        }
        last = Some(build.to_owned());
    }
    Err(Fail::new(match last {
        Some(build) => format!("Edit started on {build}, but the installed build is {expected}"),
        None => format!(
            "Edit on :{} did not answer on {expected} after restarting",
            client.port
        ),
    }))
}
