//! `--help` on every command prints its usage and exits 0 before anything is called: against a listening mock
//! Edit that records every request, not one arrives, and no server is started.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use common::{edit, mock};

/// Every command `edit help` lists (the farm's `tasks`/`task` are gone), and the subcommands that parse on their own.
const COMMANDS: &[&[&str]] = &[
    &["status"],
    &["start"],
    &["stop"],
    &["host"],
    &["host", "on"],
    &["login"],
    &["login", "--host"],
    &["devices"],
    &["--machine", "Studio", "new"],
    &["logout"],
    &["whoami"],
    &["projects"],
    &["project"],
    &["open"],
    &["jobs"],
    &["jobs", "cancel"],
    &["serve"],
    &["app"],
    &["mcp"],
    &["launcher"],
    &["remote"],
    &["cloud"],
    &["update"],
    &["support"],
    &["export"],
    &["do"],
    &["render"],
    &["wait"],
    &["watches"],
    &["events"],
    &["scripts"],
    &["script"],
    &["script", "new"],
    &["script", "revise"],
    &["review"],
    &["done"],
    &["new"],
    &["card"],
    &["footage"],
    &["footage", "pull"],
    &["hold"],
    &["release"],
    &["take"],
    &["agents"],
    &["models"],
    &["steer"],
    &["queue"],
    &["pause"],
    &["resume"],
    &["chat"],
    &["lessons"],
    &["lessons", "check"],
    &["lessons", "add"],
    &["channel"],
    &["channel", "x", "watermark"],
    &["channels"],
    &["remember"],
    &["clean"],
    &["clean", "remove"],
    &["cache"],
    &["cache", "clean"],
    &["brief"],
    &["finish"],
    &["tool"],
    &["frame"],
    &["sheet"],
    &["logs"],
    &["timeline"],
    &["timings"],
    &["answer"],
    &["import"],
    &["clips"],
    &["media"],
    &["effect"],
    &["feedback"],
    &["feedback", "done"],
    &["stills"],
    &["frames"],
    &["clip"],
    &["thumbs"],
    &["overlay"],
    &["thumb"],
    &["thumb", "new"],
    &["ideas"],
    &["idea"],
    &["idea", "new"],
    &["transcribe"],
    &["words"],
    &["words", "add"],
    &["help"],
];

#[test]
fn every_command_says_its_usage_and_calls_nothing() {
    let server = mock(|_| None);
    let home = tempfile::tempdir().unwrap();
    for command in COMMANDS {
        for asked in ["--help", "-h"] {
            let mut args = command.to_vec();
            args.push(asked);
            let ran = edit(home.path(), server.port, &args);
            assert_eq!(
                ran.code, 0,
                "edit {args:?} exited {}: {}",
                ran.code, ran.stderr
            );
            let said = ran.stdout.to_lowercase();
            assert!(
                said.contains("usage") || said.contains("edit "),
                "edit {args:?} said: {}",
                ran.stdout
            );
            assert!(
                ran.stderr.is_empty(),
                "edit {args:?} said on stderr: {}",
                ran.stderr
            );
        }
    }
    let asked = server.requests();
    assert!(
        asked.is_empty(),
        "--help reached Edit: {:?}",
        asked
            .iter()
            .map(|one| format!("{} {}", one.method, one.path))
            .collect::<Vec<_>>()
    );
    assert!(
        !home.path().join("logs").join("serve.log").exists(),
        "--help started a server"
    );
}

#[test]
fn edit_alone_and_help_list_the_commands_without_the_farm() {
    let home = tempfile::tempdir().unwrap();
    let ran = edit(home.path(), common::free_port(), &["help"]);
    assert_eq!(ran.code, 0);
    for command in [
        "edit projects",
        "edit wait",
        "edit do",
        "edit stills",
        "edit thumb",
        "edit remember",
    ] {
        assert!(ran.stdout.contains(command), "help doesn't list {command}");
    }
    assert!(
        !ran.stdout.contains("edit tasks"),
        "help lists the farm's tasks"
    );
    assert!(
        !ran.stdout.contains("--anywhere, as edit export does"),
        "help offers the farm"
    );
    let version = edit(home.path(), common::free_port(), &["--version"]);
    assert_eq!(version.code, 0);
    assert!(version.stdout.starts_with("edit "));
}
