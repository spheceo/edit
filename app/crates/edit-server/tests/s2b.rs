//! Slice 2b: files served by range, the window's and the page's own calls,
//! host mode's asks, the cache's ledger and cleaner, a project's small local
//! asks, and the house rules every save keeps.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use common::{Client, Home};
use edit_core::{Clip, Media, Project, Settings, TextStyle, Track};
use edit_server::house_rules;
use edit_server::http::files::serve_file;
use http_body_util::BodyExt;
use serde_json::{json, Value};

// ---------------------------------------------------------------------------
// Files by range

struct Served {
    status: StatusCode,
    headers: HeaderMap,
    bytes: Vec<u8>,
}

async fn serve(
    method: Method,
    path: &std::path::Path,
    asked: &[(header::HeaderName, &str)],
) -> Served {
    let mut headers = HeaderMap::new();
    for (name, value) in asked {
        headers.insert(name.clone(), HeaderValue::from_str(value).unwrap());
    }
    let response = serve_file(&method, &headers, path.to_path_buf()).await;
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    Served {
        status,
        headers,
        bytes,
    }
}

fn header_of(served: &Served, name: header::HeaderName) -> &str {
    served
        .headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
}

#[tokio::test]
async fn files_are_served_whole_by_range_and_not_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clip.mp4");
    let bytes: Vec<u8> = (0..100_u8).collect();
    std::fs::write(&path, &bytes).unwrap();

    let whole = serve(Method::GET, &path, &[]).await;
    assert_eq!(whole.status, StatusCode::OK);
    assert_eq!(whole.bytes, bytes);
    assert_eq!(header_of(&whole, header::CONTENT_TYPE), "video/mp4");
    assert_eq!(header_of(&whole, header::ACCEPT_RANGES), "bytes");
    assert_eq!(header_of(&whole, header::CONTENT_LENGTH), "100");
    let modified = header_of(&whole, header::LAST_MODIFIED).to_owned();
    let etag = header_of(&whole, header::ETAG).to_owned();
    assert!(modified.ends_with(" GMT"), "{modified}");
    assert!(!etag.is_empty());

    let first = serve(Method::GET, &path, &[(header::RANGE, "bytes=0-9")]).await;
    assert_eq!(first.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(first.bytes, bytes[0..10]);
    assert_eq!(header_of(&first, header::CONTENT_RANGE), "bytes 0-9/100");
    assert_eq!(header_of(&first, header::CONTENT_LENGTH), "10");

    let rest = serve(Method::GET, &path, &[(header::RANGE, "bytes=90-")]).await;
    assert_eq!(rest.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(rest.bytes, bytes[90..]);
    assert_eq!(header_of(&rest, header::CONTENT_RANGE), "bytes 90-99/100");

    let last = serve(Method::GET, &path, &[(header::RANGE, "bytes=-5")]).await;
    assert_eq!(last.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(last.bytes, bytes[95..]);

    let past = serve(Method::GET, &path, &[(header::RANGE, "bytes=200-")]).await;
    assert_eq!(past.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(header_of(&past, header::CONTENT_RANGE), "bytes */100");

    let same_time = serve(
        Method::GET,
        &path,
        &[(header::IF_MODIFIED_SINCE, &modified)],
    )
    .await;
    assert_eq!(same_time.status, StatusCode::NOT_MODIFIED);
    assert!(same_time.bytes.is_empty());
    let same_tag = serve(Method::GET, &path, &[(header::IF_NONE_MATCH, &etag)]).await;
    assert_eq!(same_tag.status, StatusCode::NOT_MODIFIED);
    let other_tag = serve(Method::GET, &path, &[(header::IF_NONE_MATCH, "W/\"0-0\"")]).await;
    assert_eq!(other_tag.status, StatusCode::OK);

    let head = serve(Method::HEAD, &path, &[]).await;
    assert_eq!(head.status, StatusCode::OK);
    assert!(head.bytes.is_empty());
    assert_eq!(header_of(&head, header::CONTENT_LENGTH), "100");

    let missing = serve(Method::GET, &dir.path().join("none.mp4"), &[]).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_big_file_streams_in_pieces() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.bin");
    let bytes: Vec<u8> = (0..(700 * 1024)).map(|at| (at % 251) as u8).collect();
    std::fs::write(&path, &bytes).unwrap();
    let whole = serve(Method::GET, &path, &[]).await;
    assert_eq!(whole.bytes, bytes);
    let middle = serve(Method::GET, &path, &[(header::RANGE, "bytes=1000-400000")]).await;
    assert_eq!(middle.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(middle.bytes, bytes[1000..=400_000]);
}

// ---------------------------------------------------------------------------
// The window's and the page's own calls

#[tokio::test]
async fn bundled_fonts_are_served_for_a_year() {
    let home = Home::new();
    let client = Client::open(&home);
    let (_, _, file) = edit_render::text::BUNDLED_FONTS[0];
    let font = client.get(&format!("/fonts/{file}")).await;
    assert_eq!(font.status, StatusCode::OK);
    assert_eq!(font.header("content-type"), Some("font/ttf"));
    assert_eq!(
        font.header("cache-control"),
        Some("public, max-age=31536000, immutable")
    );
    assert!(font.bytes.len() > 1000);
    let none = client.get("/fonts/nothing.ttf").await;
    assert_eq!(none.status, StatusCode::NOT_FOUND);
    assert_eq!(none.json(), json!({ "error": "no such font" }));
}

#[tokio::test]
async fn the_shell_answers_presence_memory_access_and_setup() {
    let home = Home::new();
    let client = Client::open(&home);
    assert!(client.app.platform.used_at().is_none());
    let presence = client.post("/api/presence", json!({})).await;
    assert_eq!(presence.json(), json!({ "ok": true }));
    assert!(client.app.platform.used_at().is_some());

    let reopen = client.post("/api/notifications/reopen", json!({})).await;
    assert_eq!(reopen.json(), json!({ "reopening": false }));

    let access = client.get("/api/access").await;
    assert_eq!(access.json(), json!({ "waiting": [] }));

    let memory = client.get("/api/memory").await;
    assert_eq!(memory.status, StatusCode::OK);
    assert!(memory.json()["low"].is_boolean(), "{}", memory.text());

    let record = client.get("/api/memory/record").await;
    assert_eq!(record.status, StatusCode::OK);
    assert!(
        record.json()["estimates"]["export"].is_u64(),
        "{}",
        record.text()
    );

    let setup = client.get("/api/setup").await;
    assert_eq!(setup.status, StatusCode::OK);
    let checks = setup.json()["checks"].as_array().cloned().unwrap();
    let ids: Vec<&str> = checks
        .iter()
        .map(|check| check["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["ffmpeg", "claude", "chrome"]);
    for check in &checks {
        assert!(check["ok"].is_boolean());
        assert!(check["fix"].is_string() && check["title"].is_string() && check["why"].is_string());
    }
}

#[tokio::test]
async fn the_window_poll_is_answered_nothing_after_its_hold() {
    let home = Home::new();
    let client = Client::open(&home);
    client
        .app
        .platform
        .window
        .set_hold(Duration::from_millis(100));
    let answer = client.get("/api/window/next").await;
    assert_eq!(answer.status, StatusCode::OK);
    let answer = answer.json();
    assert_eq!(answer["focus"], json!(false));
    assert_eq!(answer["notices"], json!([]));
    assert_eq!(answer["build"], json!(edit_server::config::current_build()));
    // A window of another build is told to relaunch, at once.
    let other = client
        .get("/api/window/next?build=some-other-build")
        .await
        .json();
    assert_eq!(other["relaunch"], json!(true));
    // A badge that isn't the window's is answered at once.
    client.app.platform.window.set_badge(3);
    let badge = client.get("/api/window/next?badge=0").await.json();
    assert_eq!(badge["badge"], json!(3));
}

#[tokio::test]
async fn the_window_poll_wakes_for_a_page_to_open() {
    let home = Home::new();
    let client = Arc::new(Client::open(&home));
    client.app.platform.window.set_hold(Duration::from_secs(20));
    let started = std::time::Instant::now();
    let polling = {
        let client = Arc::clone(&client);
        tokio::spawn(async move { client.get("/api/window/next").await.json() })
    };
    // The poll waits first, then the page is asked for.
    while !client.app.platform.window.attached() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let opened = client
        .post("/api/host/open", json!({ "path": "/p/p1" }))
        .await;
    assert_eq!(opened.json(), json!({ "shown": true }));
    let answer = polling.await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(answer["focus"], json!(true));
    assert_eq!(answer["open"], json!("/p/p1"));

    let bad = client
        .post("/api/host/open", json!({ "path": "p/p1" }))
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        bad.json()["error"],
        "path is a page of Edit's, starting with /"
    );
}

#[tokio::test]
async fn host_mode_asks_a_yes_or_no() {
    let home = Home::new();
    let client = Client::open(&home);
    let bad = client.post("/api/host/mode", json!({ "on": "yes" })).await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    assert_eq!(bad.json()["error"], "on: true or false");
}

#[tokio::test]
async fn a_stop_is_asked_after_the_window_goes() {
    let home = Home::new();
    let client = Client::open(&home);
    let renders = &client.app.effects.renders;
    let first = renders.begin_preparation("p1").unwrap();
    let second = renders.begin_preparation("p1").unwrap();
    assert_eq!(
        client.get("/api/health").await.json()["busy"],
        json!(["effects:p1"])
    );
    assert!(
        edit_server::remote_actions::busy_with(&client.app).contains(&"effects for p1".to_owned())
    );
    drop(first);
    assert_eq!(
        client.get("/api/host/status").await.json()["running"],
        json!(["effects:p1"])
    );
    let stopping = client.post("/api/host/stop", json!({})).await.json();
    assert_eq!(stopping["stopping"], json!(true));
    assert_eq!(stopping["pid"], json!(std::process::id()));
    tokio::time::timeout(Duration::from_secs(5), client.app.platform.stop_asked())
        .await
        .expect("the stop is asked within 300 ms");
    renders.stop();
    assert!(second.cancel.load(std::sync::atomic::Ordering::Acquire));
    assert!(renders.begin_preparation("p2").is_err());
    drop(second);
    assert!(renders.busy_projects().is_empty());
}

// ---------------------------------------------------------------------------
// The cache

/// A file written `days` ago.
fn old_file(path: &std::path::Path, bytes: &[u8], days: u64) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(days * 86_400))
        .unwrap();
}

#[tokio::test]
async fn a_scripts_footage_is_listed_and_let_go_once_the_cloud_has_it() {
    let home = Home::new();
    let client = Client::open(&home);
    let data = edit_server::script::data_of(&client.app);
    let (kept, held) = (
        "0123abcd-0000-4000-8000-00000000c0b1",
        "0123abcd-0000-4000-8000-00000000c0b2",
    );
    let mut files = Vec::new();
    for (id, title) in [(kept, "Only here"), (held, "In the cloud")] {
        let dir = edit_server::script::store::script_dir(&data, id).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("script.json"),
            json!({ "id": id, "title": title, "status": "ready", "updatedAt": 1.0 }).to_string(),
        )
        .unwrap();
        old_file(&dir.join("proxy.mp4"), &[1; 4096], 2);
        files.push(dir.join("proxy.mp4"));
    }
    let at = std::fs::metadata(&files[1])
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    std::fs::create_dir_all(data.join("cloud")).unwrap();
    std::fs::write(
        data.join("cloud").join("ledger.json"),
        json!({ "scripts": {
            kept: { "rev": 1, "body": "b", "files": {} },
            held: { "rev": 1, "body": "b", "files": {
                "proxy.mp4": { "key": "edit/x/proxy.mp4", "size": 4096, "mtime": at },
            } },
        } })
        .to_string(),
    )
    .unwrap();

    let view = client.get("/api/host/cache").await.json();
    let scripts = view["scripts"].as_array().unwrap();
    assert_eq!(scripts.len(), 2, "{view}");
    let of = |id: &str| scripts.iter().find(|one| one["id"] == id).unwrap();
    assert_eq!(of(kept)["bytes"], 4096);
    assert_eq!(of(kept)["copies"], 0);
    assert!(of(kept)["why"].as_str().unwrap().contains("only on this"));
    assert_eq!(of(held)["copies"], 4096, "{view}");

    let clean = |id: &str| client.post("/api/host/cache/clean", json!({ "script": id }));
    let stayed = clean(kept).await.json();
    assert_eq!(stayed["bytes"], 0, "{stayed}");
    assert!(stayed["kept"].as_str().unwrap().contains("only on this"));
    assert!(files[0].exists());
    let gone = clean(held).await.json();
    assert_eq!((&gone["files"], &gone["bytes"]), (&json!(1), &json!(4096)));
    assert!(gone["kept"].is_null(), "{gone}");
    assert!(!files[1].exists());
    let unknown = clean("0123abcd-0000-4000-8000-00000000c0b3").await;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_cache_is_counted_and_cleaned_of_half_written_files() {
    let home = Home::new();
    let client = Client::open(&home);
    let cache = client.app.store.cache_dir();
    let folder = cache.join("0123456789abcdef");
    old_file(&folder.join("preview.mp4.partial"), &[1; 4096], 2);
    old_file(&folder.join("thumbs.jpg"), &[2; 2048], 3);
    old_file(&folder.join("transcript.json"), b"{\"words\":[]}", 3);
    let fresh = folder.join("peaks.bin.partial");
    std::fs::write(&fresh, [3; 1024]).unwrap();

    let view = client.get("/api/host/cache").await;
    assert_eq!(view.status, StatusCode::OK, "{}", view.text());
    let view = view.json();
    assert!(view["bytes"].as_u64().unwrap() >= 4096 + 2048, "{view}");
    assert!(
        view["areas"].is_array() || view["areas"].is_object(),
        "{view}"
    );
    assert!(view["projects"].is_array());
    // Retention can exceed the working reserve only on a large disk.
    let working = client
        .app
        .cloud_media
        .keep_free
        .load(std::sync::atomic::Ordering::Relaxed);
    let keep_free = view["keepFree"].as_u64().unwrap();
    assert!(
        keep_free.min(15_000_000_000) == working && keep_free <= 30_000_000_000,
        "{view}"
    );

    let unknown = client
        .post("/api/host/cache/clean", json!({ "project": "p404-1" }))
        .await;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
    assert_eq!(unknown.json()["error"], "no project p404-1 here");

    // An older client posts nothing: the pass now.
    let cleaned = client
        .send(common::bare(
            Method::POST,
            "/api/host/cache/clean",
            &[("host", common::HOST), ("x-edit-token", &client.token)],
        ))
        .await;
    assert_eq!(cleaned.status, StatusCode::OK, "{}", cleaned.text());
    let cleaned = cleaned.json();
    assert!(cleaned["view"].is_object(), "{cleaned}");
    assert!(
        !folder.join("preview.mp4.partial").exists(),
        "a day-old partial goes"
    );
    assert!(
        !folder.join("thumbs.jpg").exists(),
        "what's made again cheaply of media no project uses goes"
    );
    assert!(
        folder.join("transcript.json").exists(),
        "a paid analysis stays"
    );
    assert!(fresh.exists(), "a partial still being written stays");
}

#[test]
fn the_ledger_counts_a_hard_link_once() {
    let home = tempfile::tempdir().unwrap();
    let cache = home.path().join("cache");
    let folder = cache.join("fedcba9876543210");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("preview.mp4"), [0; 10_000]).unwrap();
    std::fs::hard_link(folder.join("preview.mp4"), folder.join("preview-light.mp4")).unwrap();
    let ledger = edit_server::ledger::Ledger::default();
    ledger.use_roots(edit_server::ledger::roots_of(home.path(), &cache));
    assert_eq!(ledger.rebuild().len(), 2, "two names");
    let total: u64 = ledger.disks().values().map(|one| one.bytes).sum();
    assert_eq!(total, 10_000, "one file");
}

// ---------------------------------------------------------------------------
// A project's small asks

#[tokio::test]
async fn test_projects_are_marked_shown_and_promoted() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Marks").await;
    // A project made here without a person's say is a test project: a person's once promoted.
    let promoted = client
        .post(&format!("/api/projects/{id}/promote"), json!({}))
        .await;
    assert_eq!(promoted.json(), json!({ "ok": true }));
    let refused = client
        .post(&format!("/api/projects/{id}/show"), json!({}))
        .await;
    assert_eq!(refused.status, StatusCode::CONFLICT);
    assert_eq!(
        refused.json()["error"],
        "not a test project: it's on Home already"
    );

    for (route, origin, shown) in [
        ("test", Some("dev"), false),
        ("show", Some("dev"), true),
        ("hide", Some("dev"), false),
        ("promote", None, false),
    ] {
        let done = client
            .post(&format!("/api/projects/{id}/{route}"), json!({}))
            .await;
        assert_eq!(done.json(), json!({ "ok": true }), "{route}");
        let project = client.app.store.get(&id).unwrap().project;
        assert_eq!(project.origin.as_deref(), origin, "{route}");
        assert_eq!(project.shown, shown, "{route}");
    }
    let none = client.post("/api/projects/p404-1/promote", json!({})).await;
    assert_eq!(none.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_reset_is_answered_only_when_asked() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Reset").await;
    let path = format!("/api/projects/{id}/reset");
    assert_eq!(client.get(&path).await.json(), json!({ "pending": null }));
    let bad = client.post(&path, json!({ "accept": "yes" })).await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    assert_eq!(bad.json()["error"], "accept: true or false");
    let nothing = client.post(&path, json!({ "accept": true })).await;
    assert_eq!(nothing.status, StatusCode::CONFLICT);
    let mut answer = client.app.platform.resets.ask(&id);
    assert!(client.get(&path).await.json()["pending"]["asked_ms"].is_u64());
    let answered = client.post(&path, json!({ "accept": true })).await;
    assert_eq!(answered.json(), json!({ "answered": true }));
    assert!(answer.try_recv().unwrap());
}

#[tokio::test]
async fn a_first_prompt_waits_for_its_import() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("First").await;
    let path = format!("/api/projects/{id}/first-prompt");
    let empty = client.post(&path, json!({ "text": "   " })).await;
    assert_eq!(empty.status, StatusCode::BAD_REQUEST);
    assert_eq!(empty.json()["error"], "say something");
    let given = client
        .post(&path, json!({ "text": " Cut it tight " }))
        .await;
    assert_eq!(given.json(), json!({ "ok": true }));
    assert_eq!(
        edit_server::local::first_prompt(client.app.store.home(), &id).as_deref(),
        Some("Cut it tight")
    );
    let none = client
        .post("/api/projects/p404-1/first-prompt", json!({ "text": "hi" }))
        .await;
    assert_eq!(none.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn signed_out_marks_and_notes_say_so() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Signed out").await;
    assert_eq!(
        client.get("/api/seen").await.json(),
        json!({ "on": false, "seen": {} })
    );
    let bad = client.post("/api/seen", json!({ "key": "card:1" })).await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        bad.json()["error"],
        "key is edit:, script: or idea: and an id."
    );
    assert_eq!(
        client
            .post("/api/seen", json!({ "key": "edit:p1-2" }))
            .await
            .json(),
        json!({ "ok": false })
    );
    assert_eq!(
        client.get("/api/later").await.json(),
        json!({ "entries": [] })
    );
    let later = client
        .post("/api/later", json!({ "key": "edit:p1-2", "done": true }))
        .await;
    assert_eq!(later.status, StatusCode::CONFLICT);

    let notes = client.get(&format!("/api/projects/{id}/notes")).await;
    assert_eq!(notes.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        notes.json()["error"],
        "notes on an edit need Edit's cloud: sign in first"
    );
    let no_frame = client
        .post(
            &format!("/api/projects/{id}/notes"),
            json!({ "text": "tighter" }),
        )
        .await;
    assert_eq!(no_frame.json()["error"], "frame (a number) is required");
}

#[tokio::test]
async fn background_work_is_listed_and_stopped_by_kind() {
    struct Exporting;
    impl edit_server::local::Kind for Exporting {
        fn line(&self, project: &str) -> Option<edit_server::local::Line> {
            (project != "none").then(|| edit_server::local::Line {
                label: "Rendering effects".to_owned(),
                done: 2,
                total: 5,
                started_at: 10,
                unit: None,
            })
        }
        fn stop(&self, _project: &str) -> serde_json::Map<String, Value> {
            let mut said = serde_json::Map::new();
            said.insert("kept".to_owned(), json!("2 effects kept"));
            said
        }
        fn under_way(&self, _project: &str) -> bool {
            true
        }
    }
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Background").await;
    let path = format!("/api/projects/{id}/background");
    assert_eq!(client.get(&path).await.json(), json!({ "lines": [] }));
    client
        .app
        .platform
        .background
        .provide("effects", Arc::new(Exporting));
    let lines = client.get(&path).await.json();
    assert_eq!(lines["lines"][0]["key"], "effects");
    assert_eq!(lines["lines"][0]["total"], 5);
    let stopped = client
        .post(&format!("{path}/effects/stop"), json!({}))
        .await
        .json();
    assert_eq!(stopped["said"], json!({ "kept": "2 effects kept" }));
    let unknown = client
        .post(&format!("{path}/nothing/stop"), json!({}))
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(
        unknown.json()["error"],
        "nothing of that kind runs in the background"
    );
}

// ---------------------------------------------------------------------------
// The house rules

fn track(id: &str, kind: &str) -> Track {
    serde_json::from_value(json!({ "id": id, "kind": kind })).unwrap()
}

fn clip(value: Value) -> Clip {
    serde_json::from_value(value).unwrap()
}

fn media(value: Value) -> Media {
    serde_json::from_value(value).unwrap()
}

fn project() -> Project {
    let mut project = Project::new("p1-1".into(), "Rules".into(), Settings::default());
    project.next_id = 100;
    project
}

fn subtitle_style() -> Value {
    serde_json::to_value(TextStyle {
        font: "Geist".into(),
        weight: 600,
        size: 80.0,
        max_width: Some(700.0),
        ..TextStyle::default()
    })
    .unwrap()
}

#[test]
fn a_two_line_subtitle_is_split_into_one_line_cues() {
    let mut after = project();
    after.tracks.push(track("t1", "video"));
    let text = "Nobody in that courtroom expected the judge to say it out loud, least of all him.";
    after.clips.push(clip(json!({
        "id": "c1", "track": "t1", "start": 30, "duration": 300, "fade_in": 4, "fade_out": 6,
        "name": "Subtitle · Judge", "type": "text", "text": text, "style": subtitle_style(),
    })));
    assert!(house_rules::lines_of(&after.clips[0]).len() > 1);
    let split = house_rules::enforce_one_line(None, &mut after);
    assert_eq!(split, 1);
    assert!(after.clips.len() >= 2);
    assert_eq!(after.clips[0].id, "c1");
    assert_eq!(after.clips[0].start, 30);
    assert_eq!(after.clips[0].fade_in, 4);
    assert_eq!(after.clips.last().unwrap().fade_out, 6);
    assert_eq!(after.clips.last().unwrap().end(), 330);
    let mut words = Vec::new();
    for (at, piece) in after.clips.iter().enumerate() {
        assert_eq!(house_rules::lines_of(piece).len(), 1, "piece {at}");
        assert!(piece.duration >= 15);
        if at > 0 {
            assert_eq!(piece.start, after.clips[at - 1].end());
        }
        if let edit_core::ClipContent::Text { text, .. } = &piece.content {
            words.push(text.clone());
        }
    }
    assert_eq!(words.join(" "), text);
    // Left as it was, a subtitle isn't looked at again.
    let before = after.clone();
    assert_eq!(house_rules::enforce_one_line(Some(&before), &mut after), 0);
}

/// Two shots on t1 cut at frame 60, of two files that fill the frame.
fn two_shots() -> Project {
    let mut project = project();
    project.tracks.push(track("t1", "video"));
    project.tracks.push(track("t2", "video"));
    for id in ["m1", "m2"] {
        project.media.push(media(json!({
            "id": id, "name": id, "path": format!("/x/{id}.mp4"), "kind": "video",
            "duration": 100.0, "width": 1920, "height": 1080,
        })));
    }
    project.clips.push(clip(json!({ "id": "c1", "track": "t1", "start": 0, "duration": 60, "type": "video", "media": "m1" })));
    project.clips.push(clip(json!({ "id": "c2", "track": "t1", "start": 60, "duration": 120, "type": "video", "media": "m2" })));
    project
}

#[test]
fn a_callout_ends_with_its_shot() {
    let mut after = two_shots();
    after.clips.push(clip(json!({
        "id": "c3", "track": "t2", "start": 10, "duration": 110, "fade_out": 8,
        "name": "Callout · Tim", "type": "text", "text": "Tim",
    })));
    assert_eq!(house_rules::first_cut(&after, &after.clips[2]), Some(60));
    assert_eq!(house_rules::enforce_pointers(None, &mut after), 1);
    assert_eq!(after.clips[2].end(), 60);
    assert_eq!(after.clips[2].fade_out, 8);
    // A piece of the same take running on is the same shot.
    let mut one_take = two_shots();
    if let edit_core::ClipContent::Video {
        media, source_in, ..
    } = &mut one_take.clips[1].content
    {
        *media = "m1".into();
        *source_in = 2.0;
    }
    one_take.clips.push(clip(json!({
        "id": "c3", "track": "t2", "start": 10, "duration": 110,
        "name": "Callout · Tim", "type": "text", "text": "Tim",
    })));
    assert_eq!(house_rules::first_cut(&one_take, &one_take.clips[2]), None);
}

#[test]
fn words_are_lifted_over_a_blur() {
    let mut after = project();
    after.tracks.push(track("t1", "video"));
    after.tracks.push(track("t2", "video"));
    after.clips.push(clip(json!({ "id": "c1", "track": "t1", "start": 0, "duration": 60, "type": "text", "text": "Hi" })));
    after.clips.push(clip(json!({
        "id": "c2", "track": "t2", "start": 20, "duration": 60, "type": "adjustment",
        "blur": { "radius": 20.0, "shape": "rect" },
    })));
    assert_eq!(house_rules::enforce_above_blurs(None, &mut after), 1);
    let level = |id: &str| {
        after
            .tracks
            .iter()
            .position(|track| track.id == id)
            .unwrap()
    };
    assert!(level(&after.clips[0].track) > level("t2"));
    // Nothing changed since: nothing is looked at.
    let before = after.clone();
    assert_eq!(
        house_rules::enforce_above_blurs(Some(&before), &mut after),
        0
    );
}

#[test]
fn the_agent_never_takes_a_name_kept_for_the_strips() {
    let before = project();
    let mut after = project();
    after.tracks.push(track("t1", "video"));
    after.clips.push(clip(json!({
        "id": "c1", "track": "t1", "start": 0, "duration": 30, "type": "adjustment",
        "name": "Text blur · c9", "blur": { "radius": 10.0 },
    })));
    let refusal = house_rules::reserved_refusal(Some(&before), &after, "agent").unwrap();
    assert!(
        refusal.starts_with("\"Text blur · c9\" is a name Edit keeps"),
        "{refusal}"
    );
    assert!(house_rules::reserved_refusal(Some(&before), &after, "page").is_none());
    // One already there under that very name is allowed.
    assert!(house_rules::reserved_refusal(Some(&after), &after, "agent").is_none());
}

#[test]
fn cleaned_strips_are_laid_over_their_footage_once() {
    let mut after = project();
    after.tracks.push(track("t1", "video"));
    after.media.push(media(json!({
        "id": "m1", "name": "footage", "path": "/x/footage.mp4", "kind": "video",
        "duration": 60.0, "width": 1920, "height": 1080,
    })));
    after.media.push(media(json!({
        "id": "s1", "name": "strip", "path": "/x/strip.mp4", "kind": "video",
        "duration": 10.0, "width": 1920, "height": 216, "stacked_alpha": true,
        "cleans": { "media": "m1", "from": 0.0, "to": 10.0, "box": [0.0, 0.8, 1.0, 1.0] },
    })));
    after.clips.push(clip(json!({ "id": "c1", "track": "t1", "start": 0, "duration": 600, "type": "video", "media": "m1" })));
    house_rules::enforce_clean_strips(&mut after);
    let overlays: Vec<&Clip> = after
        .clips
        .iter()
        .filter(|clip| house_rules::is_overlay(clip))
        .collect();
    assert_eq!(overlays.len(), 1);
    let overlay = overlays[0].clone();
    assert_eq!(overlay.name.as_deref(), Some("Subtitles removed · c1"));
    assert_eq!(overlay.parent.as_deref(), Some("c1"));
    assert_eq!((overlay.start, overlay.duration), (0, 300));
    assert_ne!(overlay.track, "t1");
    // Laid again, nothing changes: the same overlay on the same lane.
    let tracks = after.tracks.len();
    house_rules::enforce_clean_strips(&mut after);
    let again: Vec<&Clip> = after
        .clips
        .iter()
        .filter(|clip| house_rules::is_overlay(clip))
        .collect();
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].id, overlay.id);
    assert_eq!(again[0].track, overlay.track);
    assert_eq!(after.tracks.len(), tracks);
    // The footage cut away, its overlay and its lane go with it.
    after
        .clips
        .retain(|clip| clip.id == "c1" || !house_rules::is_overlay(clip));
    after.clips.retain(|clip| clip.id != "c1");
    house_rules::enforce_clean_strips(&mut after);
    assert!(after.clips.is_empty());
}

#[test]
fn a_sound_trimmed_past_its_cleaning_plays_its_original() {
    let mut after = project();
    after.tracks.push(track("a1", "audio"));
    after.media.push(media(json!({ "id": "m1", "name": "f", "path": "/x/f.mp4", "kind": "video", "duration": 60.0, "has_audio": true })));
    after.media.push(media(json!({
        "id": "m2", "name": "f clean", "path": "/x/f-clean.m4a", "kind": "audio", "duration": 60.0, "has_audio": true,
        "markers": [{ "time": 0.0, "name": "music removed", "note": "{\"of\":\"m1\",\"stretches\":[[0,5]]}" }],
    })));
    // 0–4 s is cleaned; 0–10 s isn't all.
    after.clips.push(clip(json!({ "id": "c1", "track": "a1", "start": 0, "duration": 120, "type": "audio", "media": "m2" })));
    after.clips.push(clip(json!({ "id": "c2", "track": "a1", "start": 200, "duration": 300, "type": "audio", "media": "m2" })));
    assert_eq!(house_rules::enforce_cleaned_sound(&mut after), 1);
    assert_eq!(after.clips[0].media_id(), Some("m2"));
    assert_eq!(after.clips[1].media_id(), Some("m1"));
}

#[test]
fn a_footage_sound_has_room_from_its_words() {
    let mut after = project();
    after.tracks.push(track("a1", "audio"));
    after.media.push(media(json!({ "id": "m1", "name": "f", "path": "/x/f.mp4", "kind": "video", "duration": 60.0, "has_audio": true })));
    after.media.push(media(json!({ "id": "m2", "name": "song", "path": "/x/song.mp3", "kind": "audio", "duration": 60.0, "has_audio": true, "library": "music" })));
    after.clips.push(clip(json!({ "id": "c1", "track": "a1", "start": 0, "duration": 60, "type": "audio", "media": "m1", "source_in": 2.0 })));
    after.clips.push(clip(json!({
        "id": "c2", "track": "a1", "start": 60, "duration": 60, "type": "audio", "media": "m2",
        "room": { "from": 0.0, "to": 1.0, "words_from": 0.0, "words_to": 1.0 },
    })));
    let words = Arc::new(house_rules::words_of(&[
        json!({ "start": 1.0, "end": 1.5, "text": "one" }),
        json!({ "start": 3.0, "end": 3.5, "text": "two" }),
        json!({ "start": 5.2, "end": 5.6, "text": "three" }),
    ]));
    let mut read = |media: &Media| (media.id == "m1").then(|| Arc::clone(&words));
    assert_eq!(
        house_rules::enforce_sound_room(None, &mut after, &mut read),
        2
    );
    let room_of = |clip: &Clip| match &clip.content {
        edit_core::ClipContent::Audio { room, .. } => *room,
        _ => None,
    };
    let room = room_of(&after.clips[0]).unwrap();
    assert_eq!(
        (room.from, room.to, room.words_from, room.words_to),
        (1.55, 5.0, 2.95, 3.55)
    );
    assert!(
        room_of(&after.clips[1]).is_none(),
        "the library's music keeps its own fades"
    );
    // Without words here, a room carried over stays while the clip's edges do.
    let before = after.clone();
    let mut unknown = |_: &Media| None;
    assert_eq!(
        house_rules::enforce_sound_room(Some(&before), &mut after, &mut unknown),
        0
    );
    after.clips[0].duration = 30;
    assert_eq!(
        house_rules::enforce_sound_room(Some(&before), &mut after, &mut unknown),
        1
    );
    assert!(room_of(&after.clips[0]).is_none());
}

#[tokio::test]
async fn saves_keep_the_house_rules_and_refuse_a_reserved_name() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Saved").await;
    let read = client.get(&format!("/api/projects/{id}")).await.json();
    let mut project = read["project"].clone();
    let rev = read["rev"].as_u64().unwrap();
    project["tracks"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "tx", "kind": "video" }));
    let text = "Nobody in that courtroom expected the judge to say it out loud, least of all him.";
    project["clips"].as_array_mut().unwrap().push(json!({
        "id": "cx1", "track": "tx", "start": 0, "duration": 300,
        "name": "Subtitle · Judge", "type": "text", "text": text, "style": subtitle_style(),
    }));
    let saved = client
        .put(
            &format!("/api/projects/{id}"),
            json!({ "project": project, "base_rev": rev }),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.text());
    let now = client.app.store.get(&id).unwrap().project;
    let subtitles: Vec<&Clip> = now
        .clips
        .iter()
        .filter(|clip| house_rules::is_subtitle(clip))
        .collect();
    assert!(subtitles.len() >= 2, "split on save");
    assert!(subtitles
        .iter()
        .all(|clip| house_rules::lines_of(clip).len() == 1));

    let read = client.get(&format!("/api/projects/{id}")).await.json();
    let mut project = read["project"].clone();
    project["clips"].as_array_mut().unwrap().push(json!({
        "id": "cx9", "track": "tx", "start": 400, "duration": 30, "type": "adjustment",
        "name": "Text blur · cx1", "blur": { "radius": 10.0 },
    }));
    let refused = client
        .put(
            &format!("/api/projects/{id}"),
            json!({ "project": project, "base_rev": read["rev"], "origin": "agent" }),
        )
        .await;
    assert_eq!(refused.status, StatusCode::LOCKED, "{}", refused.text());
    assert!(refused.json()["error"]
        .as_str()
        .unwrap()
        .contains("is a name Edit keeps"));
}

#[test]
fn kept_versions_stay_aside() {
    let home = tempfile::tempdir().unwrap();
    let project = project();
    let stem = edit_server::local::keep_aside(home.path(), "p1-1", &project, None).unwrap();
    let kept = edit_server::local::kept(home.path(), "p1-1");
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].name, stem);
    assert_eq!(kept[0].why, "overtaken");
    let back = edit_server::local::kept_version(home.path(), "p1-1", &stem).unwrap();
    assert_eq!(back.name, "Rules");
    assert!(edit_server::local::kept_version(home.path(), "p1-1", "nope").is_err());
}
