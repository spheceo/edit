//! `edit <command> …`: where Edit is (`--port`, `--home`, `--dev`, `EDIT_HOME`), whether this command may start
//! it (`starts_server`), and which command runs (cli.ts `main`). Every command's `--help` prints its usage and
//! exits 0 before anything is called, so it never reaches the network and never starts Edit.

use crate::client::Client;
use crate::commands;
use crate::help::HELP;
use crate::host::{default_home, dev_home, DEFAULT_PORT};
use crate::{out, Fail, Res};

/// This build as people see it: `nightly-12`, `v1.2.3`, or the crate's version in a dev build.
pub const BUILD: &str = match option_env!("EDIT_BUILD") {
    Some(build) => build,
    None => concat!("v", env!("CARGO_PKG_VERSION")),
};

/// Whether `edit <command> <rest>` starts Edit when none runs: the commands that ask it to do something do, the
/// ones that only read never do (Dec 1, #21: `edit whoami` started prod, signed out). None: a call that changes
/// something starts one, a read doesn't (cli.ts `startsServer`).
pub fn starts_server(command: Option<&str>, rest: &[String]) -> Option<bool> {
    let has = |flag: &str| rest.iter().any(|one| one == flag);
    if has("--help") || has("-h") {
        return Some(false);
    }
    let first = rest.first().map(String::as_str);
    let Some(command) = command else {
        return Some(false);
    };
    const READS: &[&str] = &[
        "status", "stop", "logs", "timeline", "timings", "host", "whoami", "logout", "projects",
        "devices", "project", "jobs", "hold", "release", "scripts", "mcp", "wait", "watches",
        "events",
    ];
    if command.starts_with('-') || READS.contains(&command) {
        return Some(false);
    }
    match command {
        "tool" => Some(!has("--list")),
        "footage" => Some(first == Some("pull")),
        // `edit cache` only reads; `edit cache clean` asks Edit to free room.
        "cache" => Some(first == Some("clean")),
        "script" => Some(matches!(
            first,
            Some("revise" | "proposals" | "share" | "new" | "build")
        )),
        "clips" | "media" | "channels" | "agents" | "queue" | "models" | "chat" | "lessons"
        | "thumbs" | "ideas" => Some(false),
        // The server program's own (program.rs): `app` and `update --restart` start Edit themselves when they mean to.
        "serve" | "app" | "launcher" | "cloud" | "update" | "support" | "remote" => Some(false),
        "effect" => Some(matches!(
            rest.get(2).map(String::as_str),
            Some("set" | "edit")
        )),
        "card" => Some(
            rest.iter()
                .any(|one| one == "--move" || one.starts_with("--move=")),
        ),
        "done" | "steer" | "pause" | "resume" | "remember" => Some(true),
        "channel" => Some(has("watermark") || has("--open")),
        "feedback" => Some(matches!(first, Some("done" | "unfixed" | "answer"))),
        // `edit thumb <id>`, `edit idea <id>` and a thumbnail's `save` read; a new one and a message ask Claude.
        "thumb" | "idea" => Some(
            first == Some("new")
                || rest.get(1).is_some_and(|second| {
                    !["save", "stop"].contains(&second.as_str()) && !second.starts_with('-')
                }),
        ),
        "start" | "login" | "open" | "export" | "report" | "do" | "on" | "brief" | "finish"
        | "frame" | "sheet" | "frames" | "clip" | "import" | "new" | "stills" | "render"
        | "take" | "overlay" => Some(true),
        _ => None,
    }
}

/// Read global flags in the same two forms as the individual command parsers.
/// A missing target must never silently route a write to the installed app.
fn flag<'a>(args: &'a [String], name: &str) -> Res<Option<&'a str>> {
    for (at, arg) in args.iter().enumerate() {
        let value = if arg == name {
            args.get(at + 1)
                .map(String::as_str)
                .filter(|s| !s.starts_with("--"))
        } else if let Some(value) = arg.strip_prefix(name).and_then(|s| s.strip_prefix('=')) {
            Some(value)
        } else {
            continue;
        };
        return value
            .filter(|s| !s.is_empty())
            .map(Some)
            .ok_or_else(|| Fail::new(format!("{name} requires a value")));
    }
    Ok(None)
}

/// Where Edit is: `--port` (else 7700), `--home` (else `--dev`'s `~/.edit-dev`, else `EDIT_HOME`, else `~/.edit`).
pub fn target(args: &[String]) -> Res<(u16, String)> {
    let explicit_port = flag(args, "--port")?;
    let port = match explicit_port {
        None => DEFAULT_PORT,
        Some(given) => {
            let digits = given.strip_prefix('+').unwrap_or(given);
            match digits.parse::<u32>() {
                Ok(port)
                    if !digits.is_empty()
                        && digits.bytes().all(|one| one.is_ascii_digit())
                        && port <= 65535 =>
                {
                    port as u16
                }
                _ => return Err(Fail::new("--port must be a number")),
            }
        }
    };
    let home = if let Some(home) = flag(args, "--home")? {
        home.to_owned()
    } else if args.iter().any(|one| one == "--dev") {
        dev_home()
    } else {
        match std::env::var("EDIT_HOME") {
            Ok(home) => home,
            Err(_) => default_home(),
        }
    };
    let port = if explicit_port.is_none() {
        Client::home_mark(&home)
            .and_then(|mark| mark.port)
            .unwrap_or(port)
    } else {
        port
    };
    Ok((port, home))
}

/// The command and its arguments: leading global flags (`--port N`, `--home DIR`, `--dev`) are passed over, so
/// `edit --home X projects` is `edit projects`.
pub fn command_of(args: &[String]) -> (Option<&str>, Vec<String>) {
    let mut at = 0;
    while let Some(arg) = args.get(at) {
        match arg.as_str() {
            "--port" | "--home" => at += 2,
            "--dev" => at += 1,
            option if option.starts_with("--port=") || option.starts_with("--home=") => at += 1,
            _ => break,
        }
    }
    let rest: Vec<String> = args
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != at)
        .map(|(_, one)| one.clone())
        .collect();
    (args.get(at).map(String::as_str), rest)
}

/// Runs `edit <args>`.
pub async fn main(args: &[String]) -> Res<()> {
    let (machine, rest) = commands::devices::take_machine(args)?;
    let args = rest.as_slice();
    let (port, home) = target(args)?;
    let (command, all) = command_of(args);
    // The command's own arguments: everything but the command word (global flags stay; each command's parser takes them).
    let rest: Vec<String> = all;
    let start = starts_server(command, &rest);
    let mut client = Client::new(port, home, start);
    let wants_help = rest.iter().any(|one| one == "--help" || one == "-h");
    let linked = if wants_help {
        None
    } else {
        commands::devices::reference_machine(command, &rest)?
    };
    if let Some(machine) = machine
        .or(linked.as_deref())
        .filter(|_| !wants_help && !matches!(command, Some("help" | "--help" | "-h")))
    {
        if !matches!(
            command,
            Some(
                "new"
                    | "open"
                    | "projects"
                    | "project"
                    | "jobs"
                    | "import"
                    | "answer"
                    | "do"
                    | "export"
                    | "script"
                    | "scripts"
                    | "channels"
                    | "agents"
                    | "models"
                    | "chat"
                    | "queue"
                    | "steer"
                    | "pause"
                    | "resume"
                    | "feedback"
                    | "clips"
                    | "media"
                    | "frame"
                    | "wait"
                    | "watches"
                    | "events"
                    | "idea"
                    | "ideas"
                    | "thumb"
                    | "thumbs"
            )
        ) {
            return Err(Fail::new(
                "Use --machine with a project or work command (edit help).",
            ));
        }
        client.choose_machine(machine).await?;
        if let Some(wanted) = linked {
            client.check_machine(&wanted)?;
        }
    }
    if matches!(
        command,
        Some(
            "serve"
                | "app"
                | "mcp"
                | "launcher"
                | "remote"
                | "cloud"
                | "update"
                | "support"
                | "on"
                | "version"
        )
    ) && wants_help
    {
        std::io::Write::write_all(&mut std::io::stdout(), HELP.as_bytes()).ok();
        return Ok(());
    }
    let Some(command) = command else {
        return commands::host::run(&client, "status", &rest).await;
    };
    match command {
        "devices" => commands::devices::list(&client, &rest).await,
        "--version" | "-V" | "-v" | "version" => {
            // The nightly number travels with the UI. Ask the installed server without starting it.
            if BUILD.starts_with("packaged-") {
                return commands::program::hand_over("--version", &[]);
            }
            out(&format!("edit {BUILD}"));
            Ok(())
        }
        "--help" | "-h" | "help" => {
            std::io::Write::write_all(&mut std::io::stdout(), HELP.as_bytes()).ok();
            Ok(())
        }
        "--json" | "status" | "start" | "stop" | "host" | "login" | "logout" | "whoami"
        | "projects" | "project" | "open" | "jobs" => {
            let name = if command.starts_with('-') {
                "status"
            } else {
                command
            };
            let rest = if command.starts_with('-') {
                [vec![command.to_owned()], rest].concat()
            } else {
                rest
            };
            commands::host::run(&client, name, &rest).await
        }
        "serve" => commands::misc::serve(&client, &rest),
        "app" => commands::program::app(&client, &rest).await,
        "launcher" => commands::program::launcher(&rest),
        "cloud" => commands::program::cloud(&client, &rest).await,
        "update" => commands::program::update(&client, &rest).await,
        "support" => commands::program::support(&rest),
        "remote" => commands::program::remote(&rest),
        "mcp" => commands::misc::mcp(&client, &rest).await,
        "export" => commands::act::export(&client, &rest).await,
        "report" => commands::act::report(&client, &rest).await,
        "do" => commands::act::do_turn(&client, &rest).await,
        "render" => commands::act::render(&client, &rest).await,
        "wait" | "watches" => crate::wait::run(&client, command, &rest).await,
        "events" => commands::feed::run(&client, &rest).await,
        "scripts" | "script" => commands::script::run(&client, command, &rest).await,
        "review" => commands::review::run(&client, &rest).await,
        "done" => commands::done::run(&client, &rest).await,
        "new" => commands::new::run(&client, &rest).await,
        "card" => commands::card::run(&client, &rest).await,
        "footage" => commands::footage::run(&client, &rest).await,
        "hold" | "release" | "take" => commands::footage::hold(&client, command, &rest).await,
        "agents" => commands::agents::agents(&client, &rest).await,
        "models" => commands::agents::models(&client, &rest).await,
        "steer" | "queue" | "pause" | "resume" => {
            commands::agents::control(&client, command, &rest).await
        }
        "chat" | "lessons" | "channel" | "channels" | "remember" => {
            commands::teaching::run(&client, command, &rest).await
        }
        "clean" => commands::clean::run(&client, &rest).await,
        "cache" => commands::cache::run(&client, &rest).await,
        "brief" | "finish" | "tool" | "frame" | "sheet" => {
            commands::tool::run(&client, command, &rest).await
        }
        "logs" | "timeline" | "timings" => commands::trace::run(&client, command, &rest).await,
        "answer" => commands::misc::answer(&client, &rest).await,
        "import" => commands::misc::import(&client, &rest).await,
        "clips" | "media" => commands::clips::run(&client, command, &rest).await,
        "effect" => commands::clips::effect(&client, &rest).await,
        "feedback" => commands::feedback::run(&client, &rest).await,
        "stills" | "frames" | "clip" => commands::make::run(&client, command, &rest).await,
        "thumbs" | "thumb" | "ideas" | "idea" | "overlay" => {
            commands::thumbs::run(&client, command, &rest).await
        }
        "transcribe" | "words" => commands::captions::run(&client, command, &rest).await,
        other => Err(Fail::new(format!(
            "unknown command {other} (edit help lists the commands)"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &[&str]) -> Vec<String> {
        text.iter().map(|one| (*one).to_owned()).collect()
    }

    #[test]
    fn reads_never_start_edit_and_asks_do() {
        assert_eq!(starts_server(Some("projects"), &[]), Some(false));
        assert_eq!(starts_server(None, &[]), Some(false));
        assert_eq!(starts_server(Some("whoami"), &[]), Some(false));
        assert_eq!(starts_server(Some("export"), &words(&["p1"])), Some(true));
        assert_eq!(
            starts_server(Some("export"), &words(&["p1", "--help"])),
            Some(false)
        );
        assert_eq!(starts_server(Some("cache"), &words(&["clean"])), Some(true));
        assert_eq!(starts_server(Some("cache"), &[]), Some(false));
        assert_eq!(
            starts_server(Some("script"), &words(&["new", "u"])),
            Some(true)
        );
        assert_eq!(starts_server(Some("script"), &words(&["abc"])), Some(false));
        assert_eq!(
            starts_server(Some("thumb"), &words(&["t1", "save"])),
            Some(false)
        );
        assert_eq!(
            starts_server(Some("thumb"), &words(&["t1", "make it red"])),
            Some(true)
        );
        assert_eq!(
            starts_server(Some("answer"), &words(&["p", "q", "v"])),
            None
        );
    }

    #[test]
    fn follows_the_windows_port_unless_explicit() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_str().unwrap();
        std::fs::create_dir(dir.path().join("logs")).unwrap();
        let pid = std::os::unix::process::parent_id();
        std::fs::write(
            dir.path().join("logs/running.json"),
            format!(r#"{{"pid":{pid},"port":43210,"started":9999999999999}}"#),
        )
        .unwrap();
        assert_eq!(
            target(&words(&["status", "--home", home])).unwrap().0,
            43210
        );
        assert_eq!(
            target(&words(&["status", "--home", home, "--port", "7700"]))
                .unwrap()
                .0,
            7700
        );
    }

    #[test]
    fn inline_and_missing_targets_never_fall_through_to_the_default_server() {
        let args = words(&["--home=/tmp/dev", "--port=7777", "clean", "remove", "p"]);
        assert_eq!(target(&args).unwrap(), (7777, "/tmp/dev".into()));
        assert_eq!(command_of(&args).0, Some("clean"));
        for flag in ["--port", "--home", "--home=", "--port="] {
            assert!(target(&words(&["clean", "remove", "p", flag])).is_err());
        }
    }
    #[test]
    fn finds_where_edit_is_and_the_command() {
        let (port, home) =
            target(&words(&["projects", "--port", "7710", "--home", "/tmp/h"])).unwrap();
        assert_eq!((port, home.as_str()), (7710, "/tmp/h"));
        assert!(target(&words(&["x", "--port", "70000"])).is_err());
        let args = words(&["--home", "/tmp/h", "projects", "--json"]);
        let (command, rest) = command_of(&args);
        assert_eq!(command, Some("projects"));
        assert_eq!(rest, words(&["--home", "/tmp/h", "--json"]));
    }
}
