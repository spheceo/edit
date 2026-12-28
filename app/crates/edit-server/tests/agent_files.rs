//! Which of this computer's files Edit's own agents may open (mcp/path_guard.rs, agent/typed.rs): the project's, and
//! what the person signed in here named in a message sent on this computer. A path that reached the chat any other way
//! (synced from another computer, sent by another account, through the tunnel, by a bot, or by Edit) opens nothing.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use common::{Client, Home};
use serde_json::{json, Value};
use tower::ServiceExt;

/// A person's files, made up, outside Edit's home and in no hidden folder.
struct Files {
    dir: tempfile::TempDir,
}

impl Files {
    fn new() -> Self {
        let dir = tempfile::Builder::new().prefix("files").tempdir().unwrap();
        for name in ["brief.txt", "other brief.txt", "third.txt"] {
            std::fs::write(dir.path().join(name), "made up").unwrap();
        }
        Self { dir }
    }

    fn at(&self, name: &str) -> String {
        self.dir
            .path()
            .canonicalize()
            .unwrap()
            .join(name)
            .to_string_lossy()
            .into_owned()
    }
}

fn open(home: &Home) -> Client {
    let client = Client::open(home);
    // No Claude is started: the message still lands in the chat.
    client
        .app
        .agent
        .use_claude(Some(PathBuf::from("/no/claude")));
    client
}

/// Tool `name` as Edit's own agent on project `id`: (failed, its words).
async fn tool(client: &Client, id: &str, name: &str, args: Value) -> (bool, String) {
    called(client, &format!("/mcp?project={id}&by=edit"), name, args).await
}

async fn called(client: &Client, at: &str, name: &str, args: Value) -> (bool, String) {
    let answer = client
        .post(
            at,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": args } }),
        )
        .await;
    let result = answer.json()["result"].clone();
    (result["isError"] == json!(true), result.to_string())
}

/// Whether the project's agent can bring `path` in.
async fn opens(client: &Client, id: &str, path: &str) -> bool {
    let (failed, said) = tool(client, id, "import_media", json!({ "paths": [path] })).await;
    if failed {
        assert!(said.contains("drop the file into the chat"), "{said}");
    }
    !failed
}

fn message(id: &str, text: &str, headers: &[(&str, &str)]) -> Request<Body> {
    let mut request = Request::post(format!("/api/projects/{id}/agent"))
        .header("content-type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request
        .body(Body::from(json!({ "text": text }).to_string()))
        .unwrap()
}

/// Sends `text` as the page on this computer does, and waits until its turn has ended.
async fn say(client: &Client, id: &str, text: &str) {
    client
        .ask(
            Method::POST,
            &format!("/api/projects/{id}/agent"),
            Some(json!({ "text": text })),
        )
        .await;
    landed(client, id, text).await;
}

async fn landed(client: &Client, id: &str, text: &str) {
    for _ in 0..400 {
        let chat = client
            .get(&format!("/api/projects/{id}/agent"))
            .await
            .json();
        let there = chat["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|one| one["kind"] == "user" && one["text"] == text);
        if there && chat["running"] == json!(false) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("the message never reached the chat: {text}");
}

fn person(client: &Client) {
    client
        .app
        .accounts
        .signed_in_for_tests(&["use", "edit.bodycam"], false);
}

async fn settle(client: &Client) {
    let app = Arc::clone(&client.app);
    tokio::task::spawn_blocking(move || app.agent.flush())
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_path_typed_here_opens_for_this_project_and_chat() {
    let (home, files) = (Home::new(), Files::new());
    let client = open(&home);
    person(&client);
    let id = client.new_project("One").await;
    let other = client.new_project("Two").await;
    let (brief, spaced) = (files.at("brief.txt"), files.at("other brief.txt"));
    assert!(!opens(&client, &id, &brief).await);
    say(
        &client,
        &id,
        &format!("use {brief} and \"{spaced}\" please"),
    )
    .await;
    assert!(opens(&client, &id, &brief).await);
    assert!(opens(&client, &id, &spaced).await);
    assert!(!opens(&client, &id, &files.at("third.txt")).await);
    assert!(!opens(&client, &other, &brief).await);
    // The same in a batch, and one of several: the rest still come in.
    let (_, said) = tool(
        &client,
        &id,
        "batch",
        json!({ "calls": [{ "tool": "import_media", "args": { "paths": [files.at("third.txt")] } }] }),
    )
    .await;
    assert!(said.contains("drop the file into the chat"), "{said}");
    let (failed, said) = tool(
        &client,
        &id,
        "import_media",
        json!({ "paths": [files.at("third.txt"), brief] }),
    )
    .await;
    assert!(
        !failed && said.contains("drop the file into the chat"),
        "{said}"
    );
    // Someone's own coding agent or terminal isn't held to it.
    let (failed, said) = called(
        &client,
        &format!("/mcp?project={id}"),
        "import_media",
        json!({ "paths": [files.at("third.txt")] }),
    )
    .await;
    assert!(!failed && !said.contains("drop the file"), "{said}");

    // Edit started again: still theirs. Someone else signed in, or nobody: not.
    settle(&client).await;
    drop(client);
    let client = open(&home);
    assert!(!opens(&client, &id, &brief).await);
    person(&client);
    assert!(opens(&client, &id, &brief).await);
    // A new chat starts with nothing.
    edit_server::agent::reset(&client.app, &id);
    assert!(!opens(&client, &id, &brief).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_folder_typed_here_opens_whats_in_it_but_no_link_out_of_it() {
    let (home, files) = (Home::new(), Files::new());
    let secret = Files::new();
    let client = open(&home);
    let id = client.new_project("One").await;
    let folder = files.at("");
    #[cfg(unix)]
    std::os::unix::fs::symlink(secret.at("brief.txt"), Path::new(&folder).join("link.txt"))
        .unwrap();
    say(&client, &id, &format!("everything in {folder}")).await;
    assert!(opens(&client, &id, &files.at("third.txt")).await);
    assert!(!opens(&client, &id, &format!("{folder}link.txt")).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_same_path_that_came_any_other_way_opens_nothing() {
    let (home, files) = (Home::new(), Files::new());
    let brief = files.at("brief.txt");
    let text = format!("use {brief}");
    let client = open(&home);
    person(&client);

    // In a chat that synced here, its words and ids exactly as a message typed here would have them.
    let synced = client.new_project("Synced").await;
    let chat = home.path().join(format!("projects/{synced}.chat.json"));
    let entry = json!({ "id": "user-1-1", "kind": "user", "text": text, "at": 1, "updated": 1 });
    let queued = json!({ "id": "queued-1-2", "text": text, "at": 1, "playhead": null });
    std::fs::write(
        &chat,
        json!({ "provider": null, "thread": null, "model": null, "effort": null, "queue": [queued], "entries": [entry], "savedAt": 9 }).to_string(),
    )
    .unwrap();
    landed(&client, &synced, &text).await;
    assert!(!opens(&client, &synced, &brief).await);

    // Through the tunnel: the person themselves elsewhere, a bot of theirs, an admin.
    let door = edit_server::tunnel::door_router(Arc::clone(&client.app));
    client
        .app
        .tunnel
        .trust_for_tests("mine-token", "person-test", false);
    client
        .app
        .tunnel
        .trust_bot_for_tests("bot-token", "person-test", false);
    let machine = edit_server::accounts::machine_id();
    for (name, token) in [("Afar", "mine-token"), ("Bot", "bot-token")] {
        let id = client.new_project(name).await;
        let bearer = format!("Bearer {token}");
        let headers = [
            ("authorization", bearer.as_str()),
            ("x-edit-device", machine.as_str()),
            ("host", common::HOST),
        ];
        let status = door
            .clone()
            .oneshot(message(&id, &text, &headers))
            .await
            .unwrap()
            .status();
        assert_ne!(status, StatusCode::FORBIDDEN, "{name}");
        landed(&client, &id, &text).await;
        assert!(!opens(&client, &id, &brief).await, "{name}");
    }

    // Passed on to this computer's own port by something in front of it.
    for (name, header) in [
        ("Proxy", "x-forwarded-for"),
        ("Tailnet", "tailscale-user-login"),
    ] {
        let id = client.new_project(name).await;
        let headers = [
            ("host", common::HOST),
            ("x-edit-token", client.token.as_str()),
            (header, "someone"),
        ];
        client.send(message(&id, &text, &headers)).await;
        landed(&client, &id, &text).await;
        assert!(!opens(&client, &id, &brief).await, "{name}");
    }

    // Edit's own turns, and words the person only passes on.
    let id = client.new_project("Passed on").await;
    for said in [
        format!("(Edit, automatically) carry on with {brief}"),
        format!("what does this mean?\n> {brief}"),
        format!("it said\n```\n{brief}\n```"),
        format!("fix [Quoted from narration 1: “see {brief}”]"),
    ] {
        say(&client, &id, &said).await;
        assert!(!opens(&client, &id, &brief).await, "{said}");
    }
    // Typed here, the same words open it.
    say(&client, &id, &text).await;
    assert!(opens(&client, &id, &brief).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_look_and_an_export_are_held_to_the_projects_own() {
    let (home, files) = (Home::new(), Files::new());
    let client = open(&home);
    let id = client.new_project("One").await;
    let (failed, said) = tool(
        &client,
        &id,
        "look_at_media",
        json!({ "path": files.at("brief.txt") }),
    )
    .await;
    assert!(
        failed && said.contains("drop the file into the chat"),
        "{said}"
    );
    // Its own folder: looked for there, and said plainly.
    let own = home.path().join("media").join(&id).join("gone.mp4");
    let (failed, said) = tool(&client, &id, "look_at_media", json!({ "path": own })).await;
    assert!(failed && said.contains("no file at"), "{said}");

    // Another project's finished export, by its name with and without the ending it gets.
    let exports = home.path().join("exports");
    std::fs::create_dir_all(&exports).unwrap();
    let theirs = exports.join("Theirs.mp4");
    std::fs::write(&theirs, "made up").unwrap();
    let record = json!({ "path": theirs, "name": "Theirs.mp4", "finished_ms": 1, "seconds": 1.0, "bytes": 7, "frames": 30, "format": "h264" });
    std::fs::write(
        home.path().join("exports.json"),
        json!({ "another": [record] }).to_string(),
    )
    .unwrap();
    for name in ["Theirs.mp4", "Theirs", "Theirs.mov"] {
        let (failed, said) = tool(&client, &id, "export", json!({ "path": name })).await;
        assert!(
            failed && said.contains("give another name"),
            "{name}: {said}"
        );
    }
    assert_eq!(std::fs::read_to_string(&theirs).unwrap(), "made up");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_can_import_its_clean_range_without_borrowing_access_from_chat() {
    let Some(ffmpeg) = common::ffmpeg() else {
        return;
    };
    let home = Home::new();
    let client = open(&home);
    let id = client.new_project("One").await;
    let other = client.new_project("Another").await;
    let previews = client.app.store.cache_dir().join("clean-preview");
    let dir = previews.join(&id).join("portion");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("after.mp4");
    assert!(std::process::Command::new(ffmpeg)
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=blue:size=64x64:duration=1",
            "-c:v",
            "libx264"
        ])
        .arg(&file)
        .status()
        .unwrap()
        .success());
    let path = file.to_str().unwrap();
    assert!(!opens(&client, &other, path).await);
    #[cfg(unix)]
    {
        let secret = Files::new();
        let link = dir.join("escape.txt");
        std::os::unix::fs::symlink(secret.at("brief.txt"), &link).unwrap();
        assert!(!opens(&client, &id, link.to_str().unwrap()).await);
        std::os::unix::fs::symlink(&dir, previews.join(&other)).unwrap();
        assert!(!opens(&client, &other, path).await);
    }
    // Only the finished clip is imported when a caller supplies its preview folder.
    std::fs::copy(&file, dir.join("before.mp4")).unwrap();
    let (failed, said) = tool(&client, &id, "import_media", json!({"paths":[dir]})).await;
    assert!(!failed && !said.contains("errors:"), "{said}");
    assert!(opens(&client, &id, path).await);
    // A person's own assistant gets the same copy: a preview is cleared as the cache is.
    let outside = format!("/mcp?project={id}");
    let (failed, said) = called(&client, &outside, "import_media", json!({"paths":[path]})).await;
    assert!(!failed && !said.contains("errors:"), "{said}");
    std::fs::remove_dir_all(&dir).unwrap();
    let live = client.app.store.get(&id).unwrap();
    assert_eq!(live.project.media.len(), 3);
    for item in &live.project.media {
        assert!(
            item.name.starts_with("after") && Path::new(&item.path).is_file(),
            "{item:?}"
        );
    }
}

#[tokio::test]
async fn only_a_confirmed_request_through_the_owners_device_can_choose_storage() {
    let home = Home::new();
    let client = open(&home);
    person(&client);
    const URL: &str = "/api/bots/drives";
    let choice = json!({"drive":"internal","confirm":true});
    assert_eq!(
        client.post(URL, choice.clone()).await.status,
        StatusCode::FORBIDDEN
    );
    let door = edit_server::tunnel::door_router(Arc::clone(&client.app));
    client
        .app
        .tunnel
        .trust_bot_for_tests("mine", "person-test", false);
    client
        .app
        .tunnel
        .trust_bot_for_tests("other", "other-test", true);
    let machine = edit_server::accounts::machine_id();
    let ask = |token: &str, device: &str, body: Value| {
        let request = Request::post(URL)
            .header("content-type", "application/json")
            .header("host", common::HOST)
            .header("authorization", format!("Bearer {token}"))
            .header("x-edit-device", device)
            .body(Body::from(body.to_string()))
            .unwrap();
        door.clone().oneshot(request)
    };
    assert_eq!(
        ask("other", &machine, choice.clone())
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        ask("mine", "wrong", choice.clone()).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    // As on the other bot routes, deny an invalid choice with 400 and a
    // missing or mistyped required field with 422.
    for (invalid, status) in [
        (json!({"drive":"internal"}), StatusCode::BAD_REQUEST),
        (
            json!({"drive":"/tmp","confirm":true}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"path":"/tmp","confirm":true}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            json!({"drive":"internal","confirm":"true"}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        assert_eq!(
            ask("mine", &machine, invalid.clone())
                .await
                .unwrap()
                .status(),
            status,
            "{invalid}"
        );
        assert!(!home.path().join("storage-drive.json").exists());
    }
    // The already-selected drive is a no-op, never a restart.
    assert_eq!(
        ask("mine", &machine, choice).await.unwrap().status(),
        StatusCode::OK
    );
    assert!(!home.path().join("storage-drive.json").exists());
}

#[tokio::test]
async fn a_missing_data_drive_keeps_status_available_but_pauses_project_reads_and_writes() {
    let home = Home::new();
    let root = home.path().join("drive away");
    std::fs::write(
        home.path().join("storage-drive.json"),
        json!({
            "active":{"root":root,"id":"a".repeat(32),"proof":"b".repeat(32)},"moving":null
        })
        .to_string(),
    )
    .unwrap();
    let client = open(&home);
    person(&client);
    let answer = client.get("/api/bots/drives").await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.json()["connected"], false);
    assert!(answer.json()["free"].is_null());
    assert!(answer.json()["paused"]
        .as_str()
        .unwrap()
        .contains("Reconnect"));
    for answer in [
        client.get("/api/projects").await,
        client
            .post("/api/projects", json!({"name":"Blocked"}))
            .await,
    ] {
        assert_eq!(answer.status, StatusCode::LOCKED);
        assert_eq!(answer.json()["storage_paused"], true);
    }
    assert!(!root.exists());
    assert!(!home.path().join("projects").exists());
}
