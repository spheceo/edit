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
fn only_a_local_import_can_ask_to_defer_previews() {
    let server = mock(|req| match req.route() {
        "/api/host/projects" => Some(json(projects())),
        "/api/projects/proj-0002-beta/import" => Some(json(j!({"added":["m1"],"errors":[]}))),
        _ => None,
    });
    let home = running_home(server.port);
    let file = home.path().join("camera.mp4");
    std::fs::write(&file, b"footage").unwrap();
    let path = file.to_str().unwrap();
    let id = "proj-0002-beta";
    for extra in [vec![], vec!["--defer-previews"]] {
        let mut args = vec!["import", id, path, "--place", "--json"];
        args.extend(extra);
        let result = edit(home.path(), server.port, &args);
        assert_eq!(result.code, 0, "{}", result.stderr);
    }
    let mixed = edit(
        home.path(),
        server.port,
        &[
            "import",
            id,
            path,
            "https://example.com/drive",
            "--defer-previews",
        ],
    );
    assert_ne!(mixed.code, 0);
    assert!(mixed.stderr.contains("local files"));
    let sent: Vec<_> = server
        .requests()
        .iter()
        .filter(|req| req.method == "POST")
        .map(|req| req.json())
        .collect();
    assert_eq!(
        sent,
        [
            j!({"paths":[path], "place":true}),
            j!({"paths":[path], "place":true, "defer_previews":true}),
        ]
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn login_enables_the_host_only_after_sign_in() {
    use std::{fs, os::unix::fs::PermissionsExt, process::Command};

    let mut cases = vec![(false, false, false), (true, false, false)];
    if cfg!(target_os = "macos") {
        cases.extend([(true, true, false), (true, true, true)]);
    }
    for (signed_in, no_desktop, refused) in cases {
        let server = mock(move |req| match req.route() {
            "/api/account" => Some(json(j!({
                "signed_in": signed_in, "person": {"email": "test@example.com"}
            }))),
            "/api/account/device" => Some(json(j!({"problem": "Sign-in unavailable"}))),
            _ => None,
        });
        let home = running_home(server.port);
        let dir = home.path();
        // Both service managers and their config live entirely inside this test's home.
        for name in ["edit-server", "systemctl", "loginctl", "launchctl"] {
            let path = dir.join(name);
            fs::write(
                &path,
                r#"#!/bin/sh
echo "$*" >> "$HOME/calls"
case "$*" in
    "print gui/"*/*) test "$NO_DESKTOP" != true && test "$USER_JOB" != true ;;
    "print gui/"*) test "$NO_DESKTOP" != true ;;
    "print user/"*) test "$NO_JOB" != true ;;
    "bootstrap "*) test "$REFUSE_SERVICE" != true ;;
    *) exit 0 ;;
esac
"#,
            )
            .unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut command = Command::new(env!("CARGO_BIN_EXE_edit"));
        command
            .args(["login", "--host", "--json", "--home"])
            .arg(dir)
            .args(["--port", &server.port.to_string()])
            .env("HOME", dir)
            .env("XDG_CONFIG_HOME", dir)
            .env("PATH", dir)
            .env("SSH_TTY", "test")
            .env("NO_DESKTOP", no_desktop.to_string())
            .env("REFUSE_SERVICE", refused.to_string());
        let ran = command.output().unwrap();
        let calls = dir.join("calls");
        if !signed_in {
            assert!(!ran.status.success());
            assert!(String::from_utf8_lossy(&ran.stderr).contains("Sign-in unavailable"));
            assert!(!calls.exists());
            continue;
        }
        if no_desktop {
            let registered = fs::read_to_string(&calls).unwrap();
            assert!(registered.contains("bootstrap user/"));
            assert!(!registered.contains("bootstrap gui/"));
            let agent = fs::read_dir(dir.join("Library/LaunchAgents"))
                .unwrap()
                .next();
            if refused {
                assert!(!ran.status.success());
                assert!(String::from_utf8_lossy(&ran.stderr).contains("enable host mode"));
                assert!(agent.is_none(), "a later login must retry registration");

                // Replacing an existing plist can fail after the old job was removed.
                let service = edit_cli::host::service(dir.to_str().unwrap()).unwrap();
                let plist = dir
                    .join("Library/LaunchAgents")
                    .join(format!("{}.plist", service.name));
                fs::write(&plist, "old service").unwrap();
                command.env("NO_JOB", "true");
                assert!(!command.output().unwrap().status.success());
                assert!(plist.is_file());
                fs::write(&calls, "").unwrap();
                command.env("REFUSE_SERVICE", "false");
                assert!(command.output().unwrap().status.success());
                assert!(fs::read_to_string(&calls)
                    .unwrap()
                    .contains("bootstrap user/"));

                // A second login from the desktop must leave that user-domain job alone.
                fs::write(&calls, "").unwrap();
                command
                    .env("NO_JOB", "false")
                    .env("NO_DESKTOP", "false")
                    .env("USER_JOB", "true");
                assert!(command.output().unwrap().status.success());
                assert!(!fs::read_to_string(&calls).unwrap().contains("bootstrap "));
                continue;
            }
            let plist = fs::read_to_string(agent.unwrap().unwrap().path()).unwrap();
            assert!(plist.contains("<string>Background</string>"));
            assert!(plist.contains("<string>Aqua</string>"));
        }
        assert!(
            ran.status.success(),
            "{}",
            String::from_utf8_lossy(&ran.stderr)
        );
        let data: serde_json::Value = serde_json::from_slice(&ran.stdout).unwrap();
        assert_eq!(data["host"], true);
        let calls = fs::read_to_string(calls).unwrap();
        assert!(calls.contains(if no_desktop {
            "bootstrap user/"
        } else if cfg!(target_os = "macos") {
            "bootstrap gui/"
        } else {
            "--user enable --now edit-"
        }));
    }
}

#[test]
fn project_detail_uses_one_listing_even_for_an_ambiguous_prefix_and_tolerates_missing_optional_data(
) {
    let server = mock(|req| match req.route() {
        "/api/host/projects" => Some(json(projects())),
        "/api/host/jobs" => Some(json(
            j!({"jobs":[{"project":ID,"state":"done"},{"project":"other"}]}),
        )),
        "/api/channels" => Some(json(channels())),
        _ => None,
    });
    let home = running_home(server.port);
    let ran = edit(home.path(), server.port, &["project", ID, "--json"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let value: serde_json::Value = serde_json::from_str(&ran.stdout).unwrap();
    assert_eq!(value["id"], ID);
    assert_eq!(value["jobs"], j!([{"project":ID,"state":"done"}]));
    assert_eq!(value["exports"], j!([]));
    for key in ["review", "state", "narration"] {
        assert_eq!(value.get(key), Some(&j!(null)));
    }
    let calls = server.requests();
    let lists = calls
        .iter()
        .filter(|req| req.route() == "/api/host/projects")
        .collect::<Vec<_>>();
    assert_eq!(lists.len(), 1);
    assert_eq!(lists[0].query("machines").as_deref(), Some("1"));
    let ran = edit(home.path(), server.port, &["project", "proj-000", "--json"]);
    assert_ne!(ran.code, 0);
    assert!(ran.stderr.contains("matches 2 projects"), "{}", ran.stderr);
    let all = server.requests();
    assert_eq!(
        all.iter()
            .filter(|r| r.route() == "/api/host/projects")
            .count(),
        2
    );
    assert_eq!(
        all.iter().filter(|r| r.route() == "/api/host/jobs").count(),
        1
    );
}

#[test]
fn words_and_lessons_take_one_snapshot_of_each_list() {
    let server = mock(|req| match req.route() {
        "/api/channels" => Some(json(channels())),
        "/api/host/projects" => Some(json(projects())),
        "/api/host/channels/ch-1/words" => Some(json(j!({"words":[]}))),
        "/api/host/lessons/ch-1" if req.query("project").as_deref() == Some(ID) => {
            Some(json(j!({"lessons":[]})))
        }
        _ => None,
    });
    let home = running_home(server.port);
    for args in [
        &["words", "--json"][..],
        &["words", "--channel", "@femalefelons", "--json"],
        &["lessons", ID, "--json"],
    ] {
        let ran = edit(home.path(), server.port, args);
        assert_eq!(ran.code, 0, "{args:?} {}", ran.stderr);
    }
    let sent = server.requests();
    let count = |route: &str| sent.iter().filter(|req| req.route() == route).count();
    assert_eq!(count("/api/host/projects"), 1);
    assert_eq!(count("/api/channels"), 3);
    assert_eq!(count("/api/host/channels/ch-1/words"), 2);
}

#[test]
fn ideas_and_thumbnails_only_load_channel_names_for_display() {
    for (list, command, what, field) in [
        ("ideas", "idea", "ideas", "idea"),
        ("thumbs", "thumb", "thumbnails", "thumb"),
    ] {
        let path = format!("/api/{what}");
        let row = j!({"id":"abc","summary":{"title":"A","channel":"ch-1"}});
        let data = row.clone();
        let server = mock(move |req| match req.route() {
            "/api/channels" => Some(json(channels())),
            p if p == path => Some(json(j!({(what):[data]}))),
            p if p == format!("{path}/abc") => Some(json(j!({(field):{"id":"abc","title":"A"}}))),
            p if p == format!("{path}/abc/stop") => Some(json(j!({"stopped":true}))),
            _ => None,
        });
        let home = running_home(server.port);
        for (args, want) in [
            (vec![list, "--json"], j!([row])),
            (vec![command, "abc", "--json"], j!({"id":"abc","title":"A"})),
            (
                vec![command, "abc", "stop", "--json"],
                j!({"id":"abc","stopped":true}),
            ),
        ] {
            let ran = edit(home.path(), server.port, &args);
            assert_eq!(ran.code, 0, "{args:?} {}", ran.stderr);
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&ran.stdout).unwrap(),
                want
            );
        }
        assert!(server
            .find("POST", &format!("/api/{what}/abc/stop"))
            .is_some());
        assert!(server.find("GET", "/api/channels").is_none());
        let ran = edit(home.path(), server.port, &[list]);
        assert!(
            ran.stdout.contains("Female Felons"),
            "{list} {}",
            ran.stdout
        );
    }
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

fn share_script(result: serde_json::Value, args: &[&str]) -> common::Ran {
    let server = mock(move |req| match (req.method.as_str(), req.route()) {
        ("GET", "/api/host/scripts/resolve") => {
            Some(json(j!({"id":"script-one","short":"one","title":"Trial"})))
        }
        ("POST", "/api/script/scripts/script-one/share") => Some(json(result.clone())),
        _ => None,
    });
    let home = running_home(server.port);
    edit(
        home.path(),
        server.port,
        &[&["script", "share", "one"][..], args].concat(),
    )
}

#[test]
fn a_failed_script_share_cannot_report_the_previous_link_as_new() {
    let mut reply = j!({"shareFailed":{"at":200,"error":"upload interrupted"},"review":{"url":"https://example.test/review","version":2,"sharedAt":100}});
    let failed = share_script(reply.clone(), &["--wait"]);
    assert_ne!(failed.code, 0, "{}", failed.stdout);
    assert!(
        failed.stderr.contains("upload interrupted"),
        "{}",
        failed.stderr
    );
    assert!(!failed.stdout.contains("https://"));
    reply["review"]["sharedAt"] = j!(300);
    let restored = share_script(reply, &["--wait"]);
    assert_eq!(restored.code, 0, "{}", restored.stderr);
    assert_eq!(restored.stdout.trim(), "https://example.test/review v2");
}

#[test]
fn sharing_a_script_reports_its_stage_without_dumping_the_internal_steps() {
    let reply = j!({"sharing":{"stage":"uploading","progress":0.42,"steps":[{"internal":true}]},"shareFailed":{"at":100,"error":"prior attempt"}});
    let running = share_script(reply.clone(), &[]);
    assert_eq!(running.code, 0, "{}", running.stderr);
    assert!(
        running.stdout.contains("uploading 42%"),
        "{}",
        running.stdout
    );
    assert!(!running.stdout.contains("internal"));
    let raw = share_script(reply.clone(), &["--json"]);
    assert_eq!(raw.code, 0, "{}", raw.stderr);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&raw.stdout).unwrap()["sharing"],
        reply["sharing"]
    );
}

#[test]
fn script_build_and_revision_share_progress_but_keep_distinct_requests() {
    let server = mock(|req| match (req.method.as_str(), req.route()) {
        ("GET", "/api/host/scripts/resolve") => {
            Some(json(j!({"id":"s","short":"one","title":"Trial"})))
        }
        ("GET", "/api/script/scripts/s") => Some(json(j!({"builtAt":1}))),
        ("POST", "/api/script/scripts/s/build" | "/api/script/scripts/s/revise") => {
            Some(json(j!({"stage":"preparing"})))
        }
        _ => None,
    });
    let home = running_home(server.port);
    let run = |args: &[&str]| edit(home.path(), server.port, args);
    let build = run(&["script", "build", "one", "--note", "hello", "--no-review"]);
    assert_eq!(build.code, 0, "{}", build.stderr);
    assert!(
        build.stdout.contains("build started (preparing)"),
        "{}",
        build.stdout
    );
    assert_eq!(
        server
            .find("POST", "/api/script/scripts/s/build")
            .unwrap()
            .json(),
        j!({"note":"hello","review":false})
    );
    let empty = run(&["script", "revise", "one"]);
    assert_ne!(empty.code, 0);
    assert!(server
        .find("POST", "/api/script/scripts/s/revise")
        .is_none());
    let revised = run(&["script", "revise", "one", "add", "detail", "--json"]);
    assert_eq!(revised.code, 0, "{}", revised.stderr);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&revised.stdout).unwrap(),
        j!({"script":"s","short":"one","status":{"stage":"preparing"}})
    );
    assert_eq!(
        server
            .find("POST", "/api/script/scripts/s/revise")
            .unwrap()
            .json(),
        j!({"request":"add detail"})
    );
}

#[test]
fn scripts_all_asks_for_every_script() {
    let server = mock(|req| match req.route() {
        "/api/host/scripts" => Some(json(j!({ "scripts": [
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
    let asked = server.find("GET", "/api/host/scripts").unwrap();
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
        .filter(|one| one.route() == "/api/host/scripts")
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
fn a_clip_uses_timing_without_opening_the_editor_and_still_works_on_older_servers() {
    for project in [
        j!({"settings":{"fps":30,"ntsc":true},"duration_frames":75}),
        j!({"settings":{"fps":30,"ntsc":true},"clips":[{"start":45,"duration":30},{"start":0,"duration":45}]}),
    ] {
        let server = mock(move |req| match (req.method.as_str(), req.route()) {
            ("GET", "/api/host/projects") => Some(json(projects())),
            ("GET", "/api/projects/proj-0001-alpha") => Some(json(j!({"project":project}))),
            ("POST", "/api/projects/proj-0001-alpha/export") => Some(json(j!({"path":"clip.mp4"}))),
            ("GET", "/api/wait") => Some(stream(&[
                j!({"hello":{"pid":std::process::id()}}),
                j!({"end":{"state":"done","line":"Exported","data":{"path":"clip.mp4"}}}),
            ])),
            _ => None,
        });
        let home = running_home(server.port);
        let dir = home.path().to_str().unwrap();
        let ran = edit(home.path(), server.port, &["clip", ID, "1-5", "--out", dir]);
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        let read = server.find("GET", "/api/projects/proj-0001-alpha").unwrap();
        assert_eq!(read.query("timing").as_deref(), Some("1"));
        let export = server
            .find("POST", "/api/projects/proj-0001-alpha/export")
            .unwrap()
            .json();
        assert_eq!(export["options"]["range"], j!([29, 75]));
        assert_eq!(export["keepLocal"], true);
    }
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
fn do_sends_the_turn_with_its_model() {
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
        j!({ "text": "cut the intro", "send_id": send_id.as_str(), "model": "opus", "effort": "high" })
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

const SCRIPT: &str = "6f1c2a9e-1d2b-4c3d-8e9f-0a1b2c3d4e50";

fn script_only() -> serde_json::Value {
    j!({ "id": SCRIPT, "short": "abcd0", "title": "The traffic stop", "editProject": null })
}

#[test]
fn do_sends_the_pictures_it_is_given() {
    let server = mock(|req| match (req.method.as_str(), req.route()) {
        ("GET", "/api/host/projects") => Some(json(projects())),
        ("POST", "/api/projects/proj-0001-alpha/upload") => {
            Some(json(j!({ "rev": 2, "added": ["m-7"] })))
        }
        ("POST", "/api/projects/proj-0001-alpha/agent") => Some(json(j!({ "ok": true }))),
        _ => None,
    });
    let home = running_home(server.port);
    let picture = home.path().join("look.png");
    std::fs::write(&picture, b"a picture").unwrap();
    let picture = picture.to_str().unwrap();
    let ran = edit(
        home.path(),
        server.port,
        &["do", ID, "match this look", "--image", picture],
    );
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let body = server
        .find("POST", "/api/projects/proj-0001-alpha/agent")
        .unwrap()
        .json();
    assert_eq!(body["text"], "match this look");
    let attached: serde_json::Value =
        serde_json::from_str(body["attachments"].as_str().unwrap()).unwrap();
    assert_eq!(
        attached,
        j!([{ "name": "look.png", "kind": "image", "media": "m-7" }])
    );
    // Not a picture, or not there: refused before anything is sent.
    let asked = server.requests().len();
    for wrong in ["gone.png", "Cargo.toml"] {
        let ran = edit(
            home.path(),
            server.port,
            &["do", ID, "match this look", "--image", wrong],
        );
        assert_ne!(ran.code, 0, "{wrong}");
        assert!(ran.stderr.contains(wrong), "{}", ran.stderr);
    }
    assert!(server
        .requests()
        .iter()
        .skip(asked)
        .all(|one| one.method == "GET"));
}

#[test]
fn a_script_with_no_video_is_marked_done() {
    let server = mock(|req| match (req.method.as_str(), req.route()) {
        ("GET", "/api/host/projects") => Some(json(projects())),
        ("GET", "/api/host/scripts/resolve") => Some(json(script_only())),
        ("POST", "/api/later") => Some(json(j!({ "ok": true }))),
        _ => None,
    });
    let home = running_home(server.port);
    let ran = edit(home.path(), server.port, &["done", "abcd0"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout.trim(), "The traffic stop (abcd0, script): done");
    let ran = edit(home.path(), server.port, &["done", "abcd0", "--undo"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let sent: Vec<serde_json::Value> = server
        .requests()
        .iter()
        .filter(|one| one.method == "POST")
        .map(common::Req::json)
        .collect();
    let key = format!("script:{SCRIPT}");
    assert_eq!(
        sent,
        vec![
            j!({ "key": key, "done": true }),
            j!({ "key": key, "back": true })
        ]
    );
}

#[test]
fn a_stuck_script_is_stopped_retried_and_deleted() {
    let server = mock(|req| match (req.method.as_str(), req.route()) {
        ("GET", "/api/host/scripts/resolve") => Some(json(script_only())),
        ("POST", route) if route.ends_with("/stop") => Some(json(
            j!({ "stopped": true, "import": true, "claude": false }),
        )),
        ("POST", route) if route.ends_with("/resume") => Some(json(j!({ "id": SCRIPT }))),
        ("DELETE", _) => Some(json(j!({ "ok": true }))),
        _ => None,
    });
    let home = running_home(server.port);
    let run = |args: &[&str]| edit(home.path(), server.port, args);
    let stopped = run(&["script", "stop", "abcd0"]);
    assert_eq!(stopped.code, 0, "{}", stopped.stderr);
    assert!(stopped.stdout.contains("edit script retry abcd0"));
    assert_eq!(run(&["script", "retry", "abcd0"]).code, 0);
    let path = format!("/api/script/scripts/{SCRIPT}");
    let retried = server.find("POST", &format!("{path}/resume")).unwrap();
    assert_eq!(retried.json(), j!({ "kind": "retry" }));
    // Gone for the team, for good: only once it's said twice.
    let asked = run(&["script", "delete", "abcd0"]);
    assert_ne!(asked.code, 0);
    assert!(asked.stderr.contains("--yes"), "{}", asked.stderr);
    assert!(server.find("DELETE", &path).is_none());
    assert_eq!(run(&["script", "delete", "abcd0", "--yes"]).code, 0);
    assert!(server.find("DELETE", &path).is_some());
}

#[test]
fn a_scripts_footage_is_let_go_by_its_id() {
    let server = mock(|req| match (req.method.as_str(), req.route()) {
        ("GET", "/api/host/projects") => Some(json(projects())),
        ("GET", "/api/host/scripts/resolve") => Some(json(script_only())),
        ("POST", "/api/host/cache/clean") => Some(json(j!({
            "files": 2, "bytes": 14e9, "kept": null, "held": [],
            "view": { "free": 40e9, "keepFree": 20e9, "projects": [], "scripts": [] }
        }))),
        _ => None,
    });
    let home = running_home(server.port);
    for flag in ["--script", "--project"] {
        let ran = edit(home.path(), server.port, &["cache", "clean", flag, "abcd0"]);
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        assert!(
            ran.stdout
                .starts_with("The traffic stop: let go of 2 files: 14 GB freed"),
            "{}",
            ran.stdout
        );
    }
    let sent = server.find("POST", "/api/host/cache/clean").unwrap().json();
    assert_eq!(sent, j!({ "script": SCRIPT }));
}

#[test]
fn a_scripts_note_is_marked_from_its_id_or_its_script() {
    let server = mock(|req| match (req.method.as_str(), req.route()) {
        ("GET", "/api/host/note-project") => {
            Some(json(j!({ "script": SCRIPT, "note": "note-alpha-1" })))
        }
        ("GET", "/api/host/scripts/resolve") => Some(json(script_only())),
        ("POST", _) => Some(json(j!({ "note": "note-alpha-1", "status": "done" }))),
        _ => None,
    });
    let home = running_home(server.port);
    for args in [
        vec!["feedback", "done", "note-a", "Said", "deputy"],
        vec![
            "feedback",
            "done",
            "note-a",
            "Said deputy",
            "--script",
            "abcd0",
            "--replace",
        ],
    ] {
        let ran = edit(home.path(), server.port, &args);
        assert_eq!(ran.code, 0, "{args:?} {}", ran.stderr);
        assert_eq!(ran.stdout.trim(), "note-alpha-1: done");
    }
    let sent: Vec<serde_json::Value> = server
        .requests()
        .iter()
        .filter(|one| {
            one.method == "POST" && one.route() == format!("/api/host/scripts/{SCRIPT}/feedback")
        })
        .map(common::Req::json)
        .collect();
    assert_eq!(
        sent,
        vec![
            j!({ "note": "note-alpha-1", "action": "done", "words": "Said deputy" }),
            j!({ "note": "note-a", "action": "done", "words": "Said deputy", "replace": true })
        ]
    );
}

fn personal_devices() -> serde_json::Value {
    j!({"local":"local-123", "devices":[
        {"machine":"local-123","name":"Laptop","online":true,"persistent":false},
        {"machine":"mini-12345","name":"Studio","online":true,"persistent":true},
        {"machine":"asleep-123","name":"Offline","online":false,"persistent":true}
    ]})
}

#[test]
fn an_explicit_computer_gets_the_project_the_files_and_the_agent_turn() {
    let server = mock(|req| {
        if req.route() == "/api/devices" {
            return Some(json(personal_devices()));
        }
        let path = req.route().strip_prefix("/api/devices/mini-12345")?;
        match (req.method.as_str(), path) {
            ("GET", "/api/host/projects") => Some(json(projects())),
            ("GET", "/api/channels") => Some(json(channels())),
            ("POST", "/api/projects") => Some(json(j!({"project":{"id": ID}}))),
            ("POST", "/api/projects/proj-0001-alpha/upload") => {
                Some(json(j!({"file":"shot.txt","added":[]})))
            }
            ("POST", "/api/projects/proj-0001-alpha/agent") => {
                Some(json(j!({"ok": true, "taskId": "t-3"})))
            }
            _ => None,
        }
    });
    let home = running_home(server.port);
    let local_file = home.path().join("shot.txt");
    std::fs::write(&local_file, b"shot notes").unwrap();
    for args in [
        vec!["devices", "--json"],
        vec![
            "--machine",
            "Studio",
            "new",
            "--blank",
            "--name",
            "Bodycam One",
            "--channel",
            "ch-1",
        ],
        vec![
            "import",
            ID,
            local_file.to_str().unwrap(),
            "--machine=mini-12345",
        ],
        vec!["do", "--machine", "studio", ID, "check this shot"],
    ] {
        let ran = edit(home.path(), server.port, &args);
        assert_eq!(ran.code, 0, "{args:?} {}", ran.stderr);
        if args[0] == "devices" {
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&ran.stdout).unwrap(),
                personal_devices()
            );
        }
        if args[0] == "import" {
            assert_eq!(ran.stdout.trim(), "shot.txt");
        }
        if args.contains(&"new") {
            assert!(ran.stdout.contains(&format!(
                "http://127.0.0.1:{}/p/{ID}?machine=mini-12345",
                server.port
            )));
        }
    }
    let base = "/api/devices/mini-12345/api/projects";
    assert_eq!(
        server.find("POST", base).unwrap().json(),
        j!({"name":"Bodycam One","channel":"ch-1","person":true})
    );
    let posted = server.find("POST", &format!("{base}/{ID}/upload")).unwrap();
    assert_eq!(posted.body, "shot notes");
    assert_eq!(posted.query("name").as_deref(), Some("shot.txt"));
    assert!(!posted.path.contains(home.path().to_str().unwrap()));
    let turn = server.find("POST", &format!("{base}/{ID}/agent")).unwrap();
    assert_eq!(turn.json()["text"], "check this shot");
    for request in server.requests() {
        assert!(
            matches!(request.route(), "/api/devices" | "/api/health")
                || request.route().starts_with("/api/devices/mini-12345/api/"),
            "{}",
            request.path
        );
    }
}

#[test]
fn a_pinned_script_link_creates_the_edit_on_that_computer() {
    let server = mock(|req| {
        if req.route() == "/api/devices" {
            return Some(json(personal_devices()));
        }
        let path = req.route().strip_prefix("/api/devices/mini-12345/api/")?;
        match (req.method.as_str(), path) {
            ("GET", "channels") => Some(json(channels())),
            ("GET", "host/scripts/resolve") if req.query("ref").as_deref() == Some("s42") => Some(
                json(j!({"id": "s42", "title": "Bodycam One", "status": "ready"})),
            ),
            ("POST", "script/handoff/s42/import") => Some(json(j!({"project":ID}))),
            _ => None,
        }
    });
    let home = running_home(server.port);
    let link = "https://edit.spheceo.com/scripts/s42?machine=mini-12345";
    let ran = edit(
        home.path(),
        server.port,
        &["new", link, "--channel", "ch-1", "--json"],
    );
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let data: serde_json::Value = serde_json::from_str(&ran.stdout).unwrap();
    assert_eq!(
        data["made"][0]["link"],
        format!("http://127.0.0.1:{}/p/{ID}?machine=mini-12345", server.port)
    );
    let refused = edit(
        home.path(),
        server.port,
        &["new", link, "--machine", "Laptop"],
    );
    assert_ne!(refused.code, 0);
    assert!(refused.stderr.contains("another computer"));
    assert_eq!(
        server
            .requests()
            .iter()
            .filter(|req| req.method == "POST")
            .count(),
        1
    );
}

#[test]
fn unreachable_machines_and_dangerous_local_commands_never_fall_back() {
    let server = mock(|req| (req.route() == "/api/devices").then(|| json(personal_devices())));
    let home = running_home(server.port);
    for args in [
        vec![
            "new",
            "--blank",
            "--name",
            "Never here",
            "--machine",
            "Offline",
        ],
        vec!["do", ID, "edit this", "--machine", "unknown"],
        vec![
            "do",
            "https://edit.spheceo.com/p/p1?machine=mini-12345",
            "test",
            "--machine",
            "Laptop",
        ],
        vec!["import", "/p/p1?machine=asleep-123", "shot.txt"],
        vec!["open", "/p/p1?machine=mini-12345&machine=local-123"],
        vec!["--machine", "Studio", "logout"],
        vec!["stop", "--machine=Studio"],
        vec!["--machine", "Studio", "host", "on"],
    ] {
        let ran = edit(home.path(), server.port, &args);
        assert_ne!(ran.code, 0, "{args:?}");
    }
    assert!(server
        .requests()
        .iter()
        .all(|one| matches!(one.route(), "/api/devices" | "/api/health")));
}

#[test]
fn a_lost_part_retries_at_the_same_offset_and_finalizes_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    const KEY: &str = "12345678123456781234567812345678";
    let count = AtomicUsize::new(0);
    let server = mock(move |req| {
        if req.route() == "/api/devices" {
            return Some(json(personal_devices()));
        }
        let path = req.route().strip_prefix("/api/devices/mini-12345/api/")?;
        match (req.method.as_str(), path) {
            ("GET", "host/projects") => Some(json(projects())),
            ("POST", "projects/proj-0001-alpha/uploads") => {
                Some(json(j!({"transfer":KEY,"chunk":4})))
            }
            ("PUT", _) if path.ends_with(KEY) => {
                if count.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Some(common::status(502, j!({"error":"connection lost"})));
                }
                let offset: usize = req.query("offset")?.parse().ok()?;
                Some(json(j!({"next":offset + req.body.len()})))
            }
            ("POST", "projects/proj-0001-alpha/upload") => Some(json(j!({"added":["m1"]}))),
            _ => None,
        }
    });
    let home = running_home(server.port);
    let path = home.path().join("footage.mp4");
    std::fs::write(&path, b"abcdefghij").unwrap();
    let ran = edit(
        home.path(),
        server.port,
        &[
            "import",
            ID,
            "--place",
            path.to_str().unwrap(),
            "--machine",
            "Studio",
        ],
    );
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let requests = server.requests();
    let parts = requests
        .iter()
        .filter(|one| one.method == "PUT")
        .map(|one| (one.query("offset").unwrap(), one.body.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        parts,
        vec![
            ("0".into(), "abcd"),
            ("0".into(), "abcd"),
            ("4".into(), "efgh"),
            ("8".into(), "ij")
        ]
    );
    let finishes = requests
        .iter()
        .filter(|one| one.route().ends_with("/upload"))
        .collect::<Vec<_>>();
    assert_eq!(finishes.len(), 1);
    assert_eq!(finishes[0].query("transfer").as_deref(), Some(KEY));
    assert_eq!(finishes[0].query("place").as_deref(), Some("true"));
    assert!(finishes[0].body.is_empty());
}

#[test]
fn opening_a_remote_project_opens_the_local_window_onto_that_computer() {
    let server = mock(|req| match req.route() {
        "/api/devices" => Some(json(personal_devices())),
        "/api/devices/mini-12345/api/host/projects" => Some(json(projects())),
        "/api/host/open" => Some(json(j!({"shown":true}))),
        _ => None,
    });
    let home = running_home(server.port);
    let link = format!("https://edit.spheceo.com/p/{ID}?machine=mini-12345");
    for args in [
        vec!["open", ID, "--machine", "Studio"],
        vec!["open", &link],
        vec!["open", &link, "--machine", "Studio"],
    ] {
        let ran = edit(home.path(), server.port, &args);
        assert_eq!(ran.code, 0, "{}", ran.stderr);
    }
    assert_eq!(
        server
            .requests()
            .iter()
            .filter(|r| r.route() == "/api/host/open")
            .count(),
        3
    );
    let request = server.find("POST", "/api/host/open").unwrap();
    assert_eq!(
        request.json()["path"],
        format!("/p/{ID}?machine=mini-12345")
    );
}

#[test]
fn a_frame_and_feedback_reach_the_chosen_computer_through_its_project() {
    let tools = format!("/api/devices/mini-12345/api/projects/{ID}/tools");
    let route = tools.clone();
    let server = mock(move |req| {
        if req.route() == "/api/devices" {
            return Some(json(personal_devices()));
        }
        if req.route() == "/api/devices/mini-12345/api/host/projects" {
            return Some(json(projects()));
        }
        match req.route().strip_prefix(&route)? {
            // The path its own server kept the picture at means nothing here.
            "/render_frame" => Some(json(j!({ "isError": false, "content": [
                { "type": "image", "mimeType": "image/png", "data": "aGVsbG8=" },
                { "type": "text", "text": "(file: /Users/studio/.edit/cache/tool-pictures/a.png)" }
            ] }))),
            "/feedback_done" => Some(json(j!({ "isError": false, "content": [
                { "type": "text", "text": "{\"note\":\"n1\",\"status\":\"fixed\"}" }
            ] }))),
            "/feedback_answer" => Some(json(j!({ "isError": true, "content": [
                { "type": "text", "text": "no note n9 here" }
            ] }))),
            _ => None,
        }
    });
    let home = running_home(server.port);
    let picture = home.path().join("frame.png");
    let on = |args: &[&str]| {
        let args: Vec<&str> = args
            .iter()
            .chain(&["--machine", "Studio"])
            .copied()
            .collect();
        edit(home.path(), server.port, &args)
    };
    let ran = on(&["frame", ID, "12.5", "-o", picture.to_str().unwrap()]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(std::fs::read(&picture).unwrap(), b"hello");
    let ran = on(&["frame", ID, "12.5"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(std::fs::read(ran.stdout.trim()).unwrap(), b"hello");
    let asked = server
        .find("POST", &format!("{tools}/render_frame"))
        .unwrap();
    assert_eq!(asked.json()["time"], 12.5);
    let ran = on(&["feedback", "done", "n1", "cut it", "--project", ID]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(ran.stdout.contains("n1: fixed"), "{}", ran.stdout);
    let asked = server
        .find("POST", &format!("{tools}/feedback_done"))
        .unwrap();
    assert_eq!(asked.json()["summary"], "cut it");
    let ran = on(&["feedback", "answer", "n9", "yes", "--project", ID]);
    assert_ne!(ran.code, 0);
    assert!(ran.stderr.contains("no note n9 here"), "{}", ran.stderr);
    assert!(server.requests().iter().all(|one| one.route() != "/mcp"));
}
