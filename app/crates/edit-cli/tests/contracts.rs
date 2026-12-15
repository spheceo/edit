//! The HTTP the commands send and read, against a mock Edit: the routes and bodies of `projects`, `scripts --all`,
//! `jobs`, `export --wait` and `do`, the home's token on every call, and the words or JSON they print.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use common::{edit, json, mock, running_home, stream, TOKEN};
use serde_json::json as j;

const ID: &str = "proj-0001-alpha";

fn projects() -> serde_json::Value {
    j!({ "projects": [
        { "id": ID, "name": "Bodycam One", "channel": "ch-1", "cloud": true, "here": true, "modified_ms": 1_700_000_000_000_u64, "machines": [] },
        { "id": "proj-0002-beta", "name": "Interrogation Two", "channel": null, "cloud": false, "here": true, "modified_ms": 1_700_000_000_000_u64, "machines": [] }
    ] })
}

fn channels() -> serde_json::Value {
    j!({ "channels": [{ "key": "ch-1", "title": "Female Felons", "handle": "femalefelons" }] })
}

#[test]
fn projects_lists_them_with_their_channels() {
    let server = mock(|req| match req.route() {
        "/api/host/projects" => Some(json(projects())),
        "/api/channels" => Some(json(channels())),
        "/api/later" => Some(json(
            j!({ "entries": [{ "key": format!("edit:{ID}"), "done": true }] }),
        )),
        _ => None,
    });
    let home = running_home(server.port);
    let ran = edit(home.path(), server.port, &["projects"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(
        ran.stdout.contains("Bodycam One") && ran.stdout.contains("Interrogation Two"),
        "{}",
        ran.stdout
    );
    assert!(ran.stdout.contains("Female Felons"), "{}", ran.stdout);
    let asked = server.find("GET", "/api/host/projects").unwrap();
    assert_eq!(asked.query("machines").as_deref(), Some("1"));
    assert_eq!(asked.header("x-edit-token"), Some(TOKEN));
    let ran = edit(home.path(), server.port, &["projects", "--json"]);
    let listed: serde_json::Value = serde_json::from_str(&ran.stdout).unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 2);
    assert_eq!(listed[0]["id"], ID);
    assert_eq!(listed[0]["done"], true);
    assert_eq!(listed[1]["done"], false);
    // Every call carried the home's token.
    assert!(server
        .requests()
        .iter()
        .filter(|one| one.route() != "/api/health")
        .all(|one| one.header("x-edit-token") == Some(TOKEN)));
}

#[test]
fn scripts_all_asks_for_every_script() {
    let server = mock(|req| match req.route() {
        "/api/host/writer-scripts" => Some(json(j!({ "scripts": [
            { "id": "6f1c2a9e-1d2b-4c3d-8e9f-0a1b2c3d4e50", "short": "abcd0", "title": "The traffic stop", "channel": "ch-1", "status": "ready", "proposalsCount": 0, "editProject": { "id": ID } }
        ] }))),
        "/api/channels" => Some(json(channels())),
        "/api/later" => Some(json(
            j!({ "entries": [{ "key": format!("edit:{ID}"), "done": true }] }),
        )),
        _ => None,
    });
    let home = running_home(server.port);
    let ran = edit(home.path(), server.port, &["scripts", "--all", "--json"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let asked = server.find("GET", "/api/host/writer-scripts").unwrap();
    assert_eq!(asked.query("all").as_deref(), Some("1"));
    let listed: serde_json::Value = serde_json::from_str(&ran.stdout).unwrap();
    assert_eq!(listed[0]["title"], "The traffic stop");
    assert_eq!(
        listed[0]["done"], true,
        "a script whose edit is done is done"
    );
    let ran = edit(home.path(), server.port, &["scripts"]);
    assert_eq!(ran.code, 0);
    assert!(ran.stdout.contains("The traffic stop"));
    let plain = server
        .requests()
        .into_iter()
        .filter(|one| one.route() == "/api/host/writer-scripts")
        .nth(1)
        .unwrap();
    assert_eq!(plain.query("all"), None);
}

#[test]
fn jobs_lists_and_cancels() {
    let server = mock(|req| match (req.method.as_str(), req.route()) {
        ("GET", "/api/host/jobs") => Some(json(j!({ "jobs": [
            { "key": format!("export:{ID}"), "short": "abcde", "state": "running", "step": "encoding", "progress": 0.42, "eta_s": 1020, "updated_ms": common::now_ms() as f64 },
        ] }))),
        ("POST", "/api/host/jobs/cancel") => {
            Some(json(j!({ "cancelled": req.json()["key"], "ended": false })))
        }
        _ => None,
    });
    let home = running_home(server.port);
    let ran = edit(home.path(), server.port, &["jobs"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(
        ran.stdout.contains("encoding 42%") && ran.stdout.contains("17 min left"),
        "{}",
        ran.stdout
    );
    let ran = edit(home.path(), server.port, &["jobs", "cancel", "export:proj"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        server.find("POST", "/api/host/jobs/cancel").unwrap().json(),
        j!({ "key": format!("export:{ID}") })
    );
    assert!(
        ran.stdout.starts_with(&format!("Cancelled export:{ID}")),
        "{}",
        ran.stdout
    );
}

#[test]
fn export_wait_starts_the_export_and_follows_it_to_its_end() {
    let server = mock(|req| match (req.method.as_str(), req.route()) {
        ("GET", "/api/host/projects") => Some(json(projects())),
        ("POST", "/api/projects/proj-0001-alpha/export") => Some(json(
            j!({ "path": "/exports/Bodycam One.mp4", "taskId": "t-9" }),
        )),
        ("GET", "/api/wait") => Some(stream(&[
            j!({ "hello": { "pid": std::process::id() } }),
            j!({ "status": { "line": "exporting 50%", "data": { "progress": 0.5 } } }),
            j!({ "end": { "state": "done", "line": "Exported Bodycam One.mp4", "data": { "path": "/exports/Bodycam One.mp4" } } }),
        ])),
        _ => None,
    });
    let home = running_home(server.port);
    let ran = edit(
        home.path(),
        server.port,
        &["export", "proj-0001-alpha", "--wait"],
    );
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let lines: Vec<&str> = ran.stdout.lines().collect();
    assert_eq!(
        lines,
        vec!["/exports/Bodycam One.mp4", "Exported Bodycam One.mp4"]
    );
    assert_eq!(
        server
            .find("POST", "/api/projects/proj-0001-alpha/export")
            .unwrap()
            .json(),
        j!({})
    );
    let asked = server.find("GET", "/api/wait").unwrap();
    assert_eq!(
        (
            asked.query("what").as_deref(),
            asked.query("project").as_deref()
        ),
        (Some("export"), Some(ID))
    );
    // The export was asked before the wait.
    let order: Vec<String> = server
        .requests()
        .into_iter()
        .map(|one| one.route().to_owned())
        .filter(|route| route != "/api/health" && route != "/api/host/projects")
        .collect();
    assert_eq!(
        order,
        vec![
            "/api/projects/proj-0001-alpha/export".to_owned(),
            "/api/wait".to_owned()
        ]
    );
}

#[test]
fn do_sends_the_turn_with_its_budget_and_model() {
    let server = mock(|req| match (req.method.as_str(), req.route()) {
        ("GET", "/api/host/projects") => Some(json(projects())),
        ("POST", "/api/projects/proj-0001-alpha/agent") => {
            Some(json(j!({ "ok": true, "taskId": "t-3" })))
        }
        _ => None,
    });
    let home = running_home(server.port);
    let ran = edit(
        home.path(),
        server.port,
        &[
            "do",
            "proj-0001-alpha",
            "cut",
            "the",
            "intro",
            "--budget",
            "$7.50",
            "--model",
            "opus",
            "--effort",
            "high",
        ],
    );
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(
        ran.stdout
            .starts_with("Started agent turn on Bodycam One ("),
        "{}",
        ran.stdout
    );
    let sent = server
        .find("POST", "/api/projects/proj-0001-alpha/agent")
        .unwrap();
    // As the route takes it (routes/agent.rs `send`): the words as `text`, its fields strings, and the message's own
    // id, so `--wait` follows its turn (#195).
    let body = sent.json();
    let send_id = body["send_id"].as_str().unwrap_or_default().to_owned();
    assert_eq!(send_id.len(), 36, "{body}");
    assert_eq!(
        body,
        j!({ "text": "cut the intro", "send_id": send_id.as_str(), "budget_usd": "7.5", "model": "opus", "effort": "high" })
    );
    assert_eq!(sent.header("content-type"), Some("application/json"));
    assert_eq!(sent.header("x-edit-token"), Some(TOKEN));
    // A project nobody has is refused in the command's words, and nothing is sent.
    let ran = edit(home.path(), server.port, &["do", "nope", "cut it"]);
    assert_eq!(ran.code, 2);
    assert!(
        ran.stderr.contains("no project matches \"nope\""),
        "{}",
        ran.stderr
    );
    assert_eq!(
        server
            .requests()
            .iter()
            .filter(|one| one.route().ends_with("/agent"))
            .count(),
        1
    );
}
