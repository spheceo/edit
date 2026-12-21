//! `edit wait` follows the server's `/api/wait` NDJSON (`{hello}`, `{status}`, `{event}`, one `{end}`) and exits as
//! cli_wait.ts does: 0 done, 1 failed, 2 nothing to wait on, 3 the server gone, 4 timed out; a server that stops and
//! comes back is said, and the wait carries on.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::{
    edit, edit_within, free_port, json, mock, running_home, status, stream, Reply, TOKEN,
};
use serde_json::json as j;

fn project_list() -> Reply {
    json(j!({ "projects": [{ "id": "proj-0001-alpha", "name": "Bodycam One" }] }))
}

/// A mock whose `/api/wait` answers with `wait`, and whose projects list has one project.
fn waiting(wait: impl Fn() -> Reply + Send + Sync + 'static) -> common::Mock {
    mock(move |req| match req.route() {
        "/api/wait" => Some(wait()),
        "/api/host/projects" => Some(project_list()),
        _ => None,
    })
}

fn hello(pid: u32) -> serde_json::Value {
    j!({ "hello": { "pid": pid } })
}

#[test]
fn done_exits_0_with_its_line_and_asks_for_the_project() {
    let server = waiting(|| {
        stream(&[
            hello(std::process::id()),
            j!({ "status": { "line": "exporting 40%" } }),
            j!({ "end": { "state": "done", "line": "Exported Bodycam One.mp4", "data": { "path": "/x/Bodycam One.mp4" } } }),
        ])
    });
    let home = running_home(server.port);
    let ran = edit(
        home.path(),
        server.port,
        &["wait", "export", "proj-0001-alpha"],
    );
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout.trim(), "Exported Bodycam One.mp4");
    assert!(ran.stderr.contains("exporting 40%"), "{}", ran.stderr);
    let asked = server.find("GET", "/api/wait").unwrap();
    assert_eq!(asked.query("what").as_deref(), Some("export"));
    assert_eq!(asked.query("project").as_deref(), Some("proj-0001-alpha"));
    assert!(asked
        .query("since")
        .is_some_and(|since| since.parse::<f64>().is_ok()));
    assert_eq!(asked.header("x-edit-token"), Some(TOKEN));
}

#[test]
fn json_says_the_outcome_and_its_code() {
    let server = waiting(|| {
        stream(&[
            hello(std::process::id()),
            j!({ "end": { "state": "done", "line": "Done", "data": { "path": "/x.mp4" } } }),
        ])
    });
    let home = running_home(server.port);
    let ran = edit(home.path(), server.port, &["wait", "task", "t-1", "--json"]);
    assert_eq!(ran.code, 0);
    let said: serde_json::Value = serde_json::from_str(&ran.stdout).unwrap();
    assert_eq!(
        said,
        j!({ "state": "done", "line": "Done", "data": { "path": "/x.mp4" }, "code": 0 })
    );
    let asked = server.find("GET", "/api/wait").unwrap();
    assert_eq!(
        (
            asked.query("what").as_deref(),
            asked.query("task").as_deref()
        ),
        (Some("task"), Some("t-1"))
    );
}

#[test]
fn failed_exits_1() {
    let server = waiting(|| {
        stream(&[
            hello(std::process::id()),
            j!({ "end": { "state": "failed", "line": "export failed: disk full" } }),
        ])
    });
    let home = running_home(server.port);
    let ran = edit(home.path(), server.port, &["wait", "task", "t-1"]);
    assert_eq!(ran.code, 1);
    assert!(
        ran.stderr.contains("edit: export failed: disk full"),
        "{}",
        ran.stderr
    );
    assert!(ran.stdout.is_empty());
}

#[test]
fn nothing_to_wait_on_exits_2() {
    // Said by the stream's end…
    let server = waiting(|| {
        stream(&[
            hello(std::process::id()),
            j!({ "end": { "state": "none", "line": "nothing is exporting" } }),
        ])
    });
    let home = running_home(server.port);
    let ran = edit(home.path(), server.port, &["wait", "task", "t-1"]);
    assert_eq!(ran.code, 2, "{}", ran.stderr);
    assert!(ran.stderr.contains("nothing is exporting"));
    // …or by the server refusing the wait.
    let refusing = waiting(|| status(404, j!({ "error": "no task t-2" })));
    let home = running_home(refusing.port);
    let ran = edit(home.path(), refusing.port, &["wait", "task", "t-2"]);
    assert_eq!(ran.code, 2, "{}", ran.stderr);
    assert!(ran.stderr.contains("no task t-2"), "{}", ran.stderr);
}

#[test]
fn no_server_exits_3_and_starts_none() {
    let home = tempfile::tempdir().unwrap();
    let port = free_port();
    let ran = edit(home.path(), port, &["wait", "task", "t-1"]);
    assert_eq!(ran.code, 3, "{}", ran.stderr);
    assert!(
        ran.stderr
            .contains(&format!("Edit isn't running on :{port}")),
        "{}",
        ran.stderr
    );
    assert!(
        !home.path().join("logs").exists(),
        "edit wait started a server"
    );
}

#[test]
fn timeout_exits_4_while_the_work_goes_on() {
    let server = waiting(|| {
        Reply::Stream(
            vec![
                (0, hello(std::process::id()).to_string()),
                (
                    20,
                    j!({ "status": { "line": "exporting 10%" } }).to_string(),
                ),
            ],
            8_000,
        )
    });
    let home = running_home(server.port);
    let ran = edit_within(
        home.path(),
        server.port,
        &["wait", "task", "t-1", "--timeout", "1s"],
        Duration::from_secs(6),
    );
    assert_eq!(ran.code, 4, "{}", ran.stderr);
    assert!(
        ran.stderr.contains("timed out; still exporting 10%"),
        "{}",
        ran.stderr
    );
}

#[test]
fn a_bad_timeout_is_refused() {
    let server = waiting(|| stream(&[]));
    let home = running_home(server.port);
    let ran = edit(
        home.path(),
        server.port,
        &["wait", "task", "t-1", "--timeout", "soon"],
    );
    assert_eq!(ran.code, 2);
    assert!(
        ran.stderr
            .contains("--timeout soon: say it as 2h, 90m, 1h30m or 45s"),
        "{}",
        ran.stderr
    );
    assert!(server.find("GET", "/api/wait").is_none());
}

#[test]
fn a_server_that_stops_and_comes_back_is_said_and_followed() {
    // The first stream is from a server whose process is gone (a pid that exited), and ends without an end; the
    // second, from the one that came back, carries the work to its end.
    let mut gone = std::process::Command::new("true").spawn().unwrap();
    let dead = gone.id();
    gone.wait().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let server = waiting(move || {
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            stream(&[hello(dead), j!({ "status": { "line": "exporting 30%" } })])
        } else {
            stream(&[
                hello(std::process::id()),
                j!({ "status": { "line": "exporting 60%" } }),
                j!({ "end": { "state": "done", "line": "Exported" } }),
            ])
        }
    });
    let home = running_home(server.port);
    let ran = edit(home.path(), server.port, &["wait", "task", "t-1"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout.trim(), "Exported");
    assert!(
        ran.stderr.contains(&format!("Edit stopped (pid {dead})")),
        "{}",
        ran.stderr
    );
    assert!(
        ran.stderr.contains(&format!(
            "Edit is back (pid {}, was {dead})",
            std::process::id()
        )),
        "{}",
        ran.stderr
    );
    assert!(
        ran.stderr.contains("the work carried on: exporting 60%"),
        "{}",
        ran.stderr
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn a_wait_on_another_computer_follows_that_computers_restart() {
    // Its stream drops and its Edit is down for the next two looks; the healthy server here never ends the wait.
    let waits = Arc::new(AtomicUsize::new(0));
    let looks = Arc::new(AtomicUsize::new(0));
    let (waited, looked) = (waits.clone(), looks.clone());
    let server = common::mock(move |req| match req.route() {
        "/api/devices" => Some(json(j!({ "local": "local-123", "devices": [
            { "machine": "local-123", "name": "Laptop", "online": true },
            { "machine": "mini-12345", "name": "Studio", "online": true }
        ] }))),
        "/api/devices/mini-12345/api/wait" => {
            Some(match waited.fetch_add(1, Ordering::SeqCst) {
                0 => stream(&[
                    // A pid that also runs here: it says nothing about the other computer's Edit.
                    hello(std::process::id()),
                    j!({ "status": { "line": "exporting 30%" } }),
                ]),
                1 => status(502, j!({ "error": "The tunnel isn't answering." })),
                _ => stream(&[
                    hello(4242),
                    j!({ "status": { "line": "exporting 60%" } }),
                    j!({ "end": { "state": "done", "line": "Exported" } }),
                ]),
            })
        }
        "/api/devices/mini-12345/api/health" => (looked.fetch_add(1, Ordering::SeqCst) < 2)
            .then(|| status(502, j!({ "error": "The tunnel isn't answering." })))
            .or_else(|| {
                Some(json(
                    j!({ "name": "edit", "machine": "Studio", "version": "t", "busy": [] }),
                ))
            }),
        _ => None,
    });
    let home = running_home(server.port);
    let ran = edit(
        home.path(),
        server.port,
        &["wait", "task", "t-1", "--machine", "Studio"],
    );
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout.trim(), "Exported");
    assert!(
        ran.stderr.contains("the work carried on: exporting 60%"),
        "{}",
        ran.stderr
    );
    assert_eq!(waits.load(Ordering::SeqCst), 3);
    assert!(looks.load(Ordering::SeqCst) >= 3);
}
