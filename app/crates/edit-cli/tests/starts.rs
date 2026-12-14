//! Which commands may start Edit (cli.ts `startsServer`): the ones that ask it to do something, never the ones that
//! only read (Dec 1, #21: `edit whoami` started prod, signed out). A read with no Edit running says so, exits 2 and
//! starts nothing; `--budget` is refused before Edit is even looked for.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use common::{edit, free_port};
use edit_cli::commands::act::budget_of;
use edit_cli::dispatch::starts_server;

fn words(text: &[&str]) -> Vec<String> {
    text.iter().map(|one| (*one).to_owned()).collect()
}

#[test]
fn reads_never_start_edit_and_asks_do() {
    let reads: &[&[&str]] = &[
        &["status"],
        &["stop"],
        &["logs"],
        &["timeline", "p1"],
        &["timings"],
        &["host"],
        &["whoami"],
        &["logout"],
        &["projects"],
        &["project", "p1"],
        &["jobs"],
        &["hold"],
        &["release"],
        &["scripts", "--all"],
        &["mcp"],
        &["wait", "export", "p1"],
        &["watches"],
        &["events"],
        &["clips", "p1"],
        &["media", "p1"],
        &["channels"],
        &["agents"],
        &["queue", "p1"],
        &["models"],
        &["chat", "p1"],
        &["lessons", "ch"],
        &["thumbs"],
        &["ideas"],
        &["tool", "--list"],
        &["footage", "p1"],
        &["cache"],
        &["script", "abc"],
        &["effect", "p1", "title"],
        &["card", "p1"],
        &["channel", "ch"],
        &["feedback", "p1"],
        &["thumb", "t1"],
        &["thumb", "t1", "save"],
        &["idea", "i1", "stop"],
        &["export", "p1", "--help"],
    ];
    for read in reads {
        let (command, rest) = read.split_first().unwrap();
        assert_eq!(
            starts_server(Some(command), &words(rest)),
            Some(false),
            "edit {read:?} would start Edit"
        );
    }
    let asks: &[&[&str]] = &[
        &["start"],
        &["login"],
        &["open", "p1"],
        &["export", "p1"],
        &["do", "p1", "cut it"],
        &["brief", "p1"],
        &["finish", "p1"],
        &["frame", "p1", "3"],
        &["sheet", "p1"],
        &["frames", "p1", "--all"],
        &["clip", "p1", "1-2"],
        &["import", "p1", "a.mp4"],
        &["new", "u"],
        &["stills", "p1", "3"],
        &["render", "p1"],
        &["take", "p1"],
        &["tool", "get_state"],
        &["footage", "pull", "p1"],
        &["cache", "clean"],
        &["script", "new", "u"],
        &["effect", "p1", "title", "set", "A=1"],
        &["card", "p1", "--move", "Done"],
        &["done", "p1"],
        &["steer", "p1", "x"],
        &["pause", "p1"],
        &["resume", "p1"],
        &["remember", "p1", "n", "x"],
        &["channel", "ch", "watermark", "a.png"],
        &["channel", "ch", "--open"],
        &["feedback", "done", "n1", "fixed"],
        &["thumb", "new", "an idea"],
        &["thumb", "t1", "make it red"],
        &["idea", "new", "https://x.y"],
        &["idea", "i1", "shorter"],
    ];
    for ask in asks {
        let (command, rest) = ask.split_first().unwrap();
        assert_eq!(
            starts_server(Some(command), &words(rest)),
            Some(true),
            "edit {ask:?} wouldn't start Edit"
        );
    }
    // Neither: a change starts it, a read doesn't (the call's method decides).
    assert_eq!(
        starts_server(Some("answer"), &words(&["p1", "q", "v"])),
        None
    );
    assert_eq!(starts_server(None, &[]), Some(false));
}

#[test]
fn a_read_with_no_edit_running_says_so_and_starts_nothing() {
    let home = tempfile::tempdir().unwrap();
    let port = free_port();
    let reads: &[&[&str]] = &[
        &["projects"],
        &["jobs"],
        &["scripts", "--all"],
        &["clips", "p1"],
        &["channels"],
        &["thumbs"],
        &["ideas"],
        &["agents"],
        &["whoami"],
        &["chat", "p1"],
    ];
    for read in reads {
        let ran = edit(home.path(), port, read);
        // Thumbnails' and ideas' commands exit 1 on any failure (cli_thumbs.ts, cli_ideas.ts); the rest 2.
        let code = if matches!(read[0], "thumbs" | "ideas") {
            1
        } else {
            2
        };
        assert_eq!(
            ran.code, code,
            "edit {read:?}: {} {}",
            ran.stdout, ran.stderr
        );
        assert!(
            ran.stderr.contains(&format!(
                "Edit isn't running on :{port} (edit start starts it)"
            )),
            "edit {read:?} said: {}",
            ran.stderr
        );
        assert!(
            !ran.stderr.contains("starting Edit"),
            "edit {read:?} started Edit"
        );
    }
    assert!(
        !home.path().join("logs").join("serve.log").exists(),
        "a read started a server"
    );
}

#[test]
fn a_budget_too_small_is_refused_before_edit_is_looked_for() {
    assert_eq!(budget_of("7.50").unwrap(), 7.5);
    assert_eq!(budget_of("$12").unwrap(), 12.0);
    assert_eq!(budget_of("5").unwrap(), 5.0);
    for refused in ["4.99", "0", "-3", "abc", "", "$"] {
        assert!(budget_of(refused).is_err(), "--budget {refused} was taken");
    }
    assert!(budget_of("2")
        .unwrap_err()
        .message
        .starts_with("--budget: at least $5"));
    assert!(budget_of("abc").unwrap_err().message.contains("US dollars"));
    // With nothing on the port, a budget checked late would say Edit isn't running (or try to start it).
    let home = tempfile::tempdir().unwrap();
    let ran = edit(
        home.path(),
        free_port(),
        &["do", "p1", "cut", "the", "intro", "--budget", "2"],
    );
    assert_eq!(ran.code, 2);
    assert!(
        ran.stderr.starts_with("edit: --budget: at least $5"),
        "{}",
        ran.stderr
    );
    assert!(
        !ran.stderr.contains("Edit isn't running") && !ran.stderr.contains("starting Edit"),
        "{}",
        ran.stderr
    );
    assert!(
        !home.path().join("logs").exists(),
        "--budget started a server"
    );
}
