//! The HTTP API against the real router: who may ask, the UI, projects from
//! creation to deletion (saves, conflicts, patches, undo and redo), and the
//! job table across a restart.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;

use axum::http::{Method, StatusCode};
use common::{bare, Client, Home, HOST};
use edit_server::config::current_build;
use edit_server::http::host::INTERNAL_API_REFUSAL;
use serde_json::{json, Map, Value};

#[tokio::test]
async fn health_says_who_answers() {
    let home = Home::new();
    let client = Client::open(&home);
    // Health needs no token: a watcher uses it to know the server is alive.
    let answer = client
        .send(bare(Method::GET, "/api/health", &[("host", HOST)]))
        .await;
    assert_eq!(answer.status, StatusCode::OK);
    let health = answer.json();
    assert_eq!(health["name"], "edit");
    assert_eq!(health["version"], current_build());
    assert_eq!(health["busy"], json!([]));
    assert!(health["machine"].is_string());
    assert_eq!(answer.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(answer.header("x-frame-options"), Some("DENY"));
}

#[tokio::test]
async fn strangers_are_turned_away() {
    let home = Home::new();
    let client = Client::open(&home);
    let token = client.token.clone();

    // A host it doesn't answer to (DNS rebinding).
    let answer = client
        .send(bare(
            Method::GET,
            "/api/health",
            &[("host", "evil.example:7700")],
        ))
        .await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert_eq!(
        answer.text(),
        "host evil.example is not allowed; set EDIT_HOSTS"
    );
    // No host that reads at all: an empty refusal.
    let answer = client
        .send(bare(Method::GET, "/api/health", &[("host", "a b")]))
        .await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert!(answer.bytes.is_empty());
    // Another site's page.
    let answer = client
        .send(bare(
            Method::GET,
            "/api/health",
            &[("host", HOST), ("origin", "http://evil.example")],
        ))
        .await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert_eq!(answer.text(), "cross-origin requests are not allowed");
    let answer = client
        .send(bare(
            Method::GET,
            "/api/health",
            &[("host", HOST), ("sec-fetch-site", "cross-site")],
        ))
        .await;
    assert_eq!(answer.text(), "cross-site requests are not allowed");
    // Edit's own page on the same origin is fine.
    let answer = client
        .send(bare(
            Method::GET,
            "/api/health",
            &[("host", HOST), ("origin", "http://127.0.0.1:7700")],
        ))
        .await;
    assert_eq!(answer.status, StatusCode::OK);

    // Internal routes without the home's token: pointed at the `edit` command.
    let answer = client
        .send(bare(Method::GET, "/api/projects", &[("host", HOST)]))
        .await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert_eq!(answer.json(), json!({ "error": INTERNAL_API_REFUSAL }));
    let answer = client
        .send(bare(
            Method::GET,
            "/api/projects",
            &[("host", HOST), ("x-edit-token", "0".repeat(48).as_str())],
        ))
        .await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    // The token as the command sends it, and as the page's cookie carries it.
    let answer = client
        .send(bare(
            Method::GET,
            "/api/projects",
            &[("host", HOST), ("x-edit-token", &token)],
        ))
        .await;
    assert_eq!(answer.status, StatusCode::OK);
    let cookie = format!("other=1; edit_session={token}");
    let answer = client
        .send(bare(
            Method::GET,
            "/api/projects",
            &[("host", HOST), ("cookie", &cookie)],
        ))
        .await;
    assert_eq!(answer.status, StatusCode::OK);
    // A link opened from another app is a navigation, never the API.
    let answer = client
        .send(bare(
            Method::GET,
            "/p/some-project",
            &[
                ("host", HOST),
                ("sec-fetch-site", "cross-site"),
                ("sec-fetch-mode", "navigate"),
                ("sec-fetch-dest", "document"),
            ],
        ))
        .await;
    assert_eq!(answer.status, StatusCode::OK);
    // The token is the home's, kept beside it, private.
    let kept = std::fs::read_to_string(home.path().join(".api-token")).unwrap();
    assert_eq!(kept.trim(), token);
}

#[tokio::test]
async fn the_ui_is_served_with_its_session() {
    let home = Home::new();
    let client = Client::open(&home);
    let shell = client.send(bare(Method::GET, "/", &[("host", HOST)])).await;
    assert_eq!(shell.status, StatusCode::OK);
    assert_eq!(shell.header("content-type"), Some("text/html"));
    assert_eq!(shell.header("cache-control"), Some("no-store"));
    let cookie = shell.header("set-cookie").unwrap();
    assert_eq!(
        cookie,
        format!(
            "edit_session={}; Path=/; HttpOnly; SameSite=Strict",
            client.token
        )
    );
    // An app route is the shell too.
    let route = client
        .send(bare(Method::GET, "/p/abc/edit", &[("host", HOST)]))
        .await;
    assert_eq!(route.text(), shell.text());
    // Hashed assets are kept for good, and compressed for a browser that takes it.
    let asset = client
        .send(bare(
            Method::GET,
            "/assets/app-1234.js",
            &[("host", HOST), ("accept-encoding", "gzip")],
        ))
        .await;
    assert_eq!(
        asset.header("cache-control"),
        Some("public, max-age=31536000, immutable")
    );
    assert_eq!(asset.header("content-type"), Some("text/javascript"));
    assert_eq!(asset.header("content-encoding"), Some("gzip"));
    // Out of the UI's folder: never.
    let escape = client
        .send(bare(Method::GET, "/../../etc/passwd", &[("host", HOST)]))
        .await;
    assert_ne!(
        escape.text(),
        std::fs::read_to_string("/etc/passwd").unwrap_or_default()
    );
    // Only GET and HEAD.
    let post = client
        .send(bare(Method::POST, "/", &[("host", HOST)]))
        .await;
    assert_eq!(post.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(post.header("allow"), Some("GET,HEAD"));

    // Not built yet: said what to do.
    std::fs::remove_file(home.web.path().join("index.html")).unwrap();
    let unbuilt = client.send(bare(Method::GET, "/", &[("host", HOST)])).await;
    assert_eq!(unbuilt.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(unbuilt.text().starts_with("Edit's web UI is not built."));
}

#[tokio::test]
async fn projects_are_made_read_and_listed() {
    let home = Home::new();
    let client = Client::open(&home);
    let made = client
        .post("/api/projects", json!({ "name": "  Bodycam one " }))
        .await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.text());
    let made = made.json();
    assert_eq!(made["rev"], 1);
    let project = &made["project"];
    let id = project["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with('p'));
    assert_eq!(project["name"], "Bodycam one");
    assert_eq!(project["style"], "bodycam");
    assert_eq!(
        project["settings"],
        json!({ "width": 1920, "height": 1080, "fps": 30 })
    );
    // Made by a script, not a person at Home: a test project.
    assert_eq!(project["origin"], "dev");
    assert!(home
        .path()
        .join("projects")
        .join(format!("{id}.json"))
        .is_file());

    // Older clients must not create an unintended edit. A regular portrait project still works.
    for (path, args, status) in [
        (
            "/api/projects",
            json!({"name": "Old", "style": "shorts"}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "/api/projects",
            json!({"name": "Old", "form": "short"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/script/handoff/archived/import",
            json!({"form": "short"}),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let answer = client.post(path, args).await;
        assert_eq!(answer.status, status, "{}", answer.text());
        if status == StatusCode::BAD_REQUEST {
            assert!(answer.text().contains("long-form"), "{}", answer.text());
        }
    }
    let portrait = client
        .post(
            "/api/projects",
            json!({
                "name": "Portrait", "width": 1080, "height": 1920, "person": true, "form": "long"
            }),
        )
        .await
        .json();
    assert_eq!(
        portrait["project"]["settings"],
        json!({ "width": 1080, "height": 1920, "fps": 30 })
    );
    assert!(portrait["project"].get("origin").is_none());

    // Refused as axum refused them.
    let wrong = client
        .post("/api/projects", json!({ "name": "x", "style": "musical" }))
        .await;
    assert_eq!(wrong.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        wrong.text(),
        "Failed to deserialize the JSON body into the target type: style: unknown variant `musical`, expected one of `bodycam`, `interrogation`, `courtroom`"
    );
    let unnamed = client.post("/api/projects", json!({})).await;
    assert_eq!(
        unnamed.text(),
        "Failed to deserialize the JSON body into the target type: missing field `name`"
    );
    let untyped = client
        .send(
            axum::http::Request::builder()
                .method(Method::POST)
                .uri("/api/projects")
                .header("host", HOST)
                .header("x-edit-token", &client.token)
                .body(axum::body::Body::from("{}"))
                .unwrap(),
        )
        .await;
    assert_eq!(untyped.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(
        untyped.text(),
        "Expected request with `Content-Type: application/json`"
    );

    let read = client.get(&format!("/api/projects/{id}")).await;
    assert_eq!(read.status, StatusCode::OK);
    assert_eq!(read.header("content-type"), Some("application/json"));
    assert_eq!(read.json()["project"], *project);
    let listed = client.get("/api/projects").await.json();
    let rows = listed["projects"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let row = rows.iter().find(|row| row["id"] == id.as_str()).unwrap();
    assert_eq!(row["name"], "Bodycam one");
    assert_eq!(row["dev"], true);
    assert_eq!(row["clips"], 0);

    let missing = client.get("/api/projects/p0-none").await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(missing.json(), json!({ "error": "no such project" }));

    // The command's view: short ids.
    let host = client.get("/api/host/projects").await.json();
    let row = host["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id.as_str())
        .unwrap()
        .clone();
    assert_eq!(row["short"].as_str().unwrap().len(), 5);
    assert_eq!(row["here"], true);
    assert_eq!(row["cloud"], false);
}

#[tokio::test]
async fn a_saved_short_still_opens_and_saves_at_its_original_size() {
    let home = Home::new();
    let projects = home.path().join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    let settings = json!({"width":1080, "height":1920, "fps":30});
    let project = json!({"version":1, "id":"p-legacy", "name":"Saved", "style":"shorts",
        "settings":settings, "next_id":9, "tracks":[{"id":"v1","kind":"video"}], "clips":[]});
    std::fs::write(projects.join("p-legacy.json"), project.to_string()).unwrap();
    let client = Client::open(&home);
    let path = "/api/projects/p-legacy";
    let mut saved = client.get(path).await.json();
    assert_eq!(saved["project"]["style"], "shorts");
    saved["project"]["name"] = json!("Renamed");
    let result = client
        .put(
            path,
            json!({"base_rev":saved["rev"],"project":saved["project"]}),
        )
        .await;
    assert_eq!(result.status, StatusCode::OK, "{}", result.text());
    let read = client.get(path).await.json();
    assert_eq!(read["project"]["name"], "Renamed");
    assert_eq!(read["project"]["style"], "shorts");
    assert_eq!(read["project"]["settings"], settings);
}

#[tokio::test]
async fn saves_go_against_the_revision_they_were_made_from() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Before").await;
    let path = format!("/api/projects/{id}");
    let mut project = client.get(&path).await.json()["project"].clone();

    // The whole project.
    project["name"] = json!("Renamed");
    let saved = client
        .put(
            &path,
            json!({ "base_rev": 1, "project": project, "origin": "ui-test" }),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.text());
    assert_eq!(saved.json(), json!({ "rev": 2 }));
    // From a revision that's gone: the one there is now, to merge onto.
    project["name"] = json!("Stale");
    let stale = client
        .put(&path, json!({ "base_rev": 1, "project": project }))
        .await;
    assert_eq!(stale.status, StatusCode::CONFLICT);
    let stale = stale.json();
    assert_eq!(stale["error"], "conflict");
    assert_eq!(stale["rev"], 2);
    assert_eq!(stale["project"]["name"], "Renamed");

    // What changed (the page's save): `set` for fields.
    let patched = client
        .put(
            &path,
            json!({ "base_rev": 2, "patch": { "set": { "name": "Patched" } } }),
        )
        .await;
    assert_eq!(patched.json(), json!({ "rev": 3 }));
    let conflict = client
        .put(
            &path,
            json!({ "base_rev": 2, "patch": { "set": { "name": "Late" } } }),
        )
        .await;
    assert_eq!(conflict.status, StatusCode::CONFLICT);
    // A list by id: a clip put on the timeline.
    let clip = json!({ "id": "c1", "track": "v1", "type": "solid", "fill": [1.0, 0.0, 0.0, 1.0], "start": 0, "duration": 30 });
    let tracks = client.get(&path).await.json()["project"]["tracks"].clone();
    let track = tracks[0]["id"].as_str().unwrap().to_owned();
    let mut clip = clip;
    clip["track"] = json!(track);
    let added = client
        .post(
            &format!("{path}/patch"),
            json!({ "base_rev": 3, "patch": { "lists": { "clips": { "put": [clip] } } } }),
        )
        .await;
    assert_eq!(added.status, StatusCode::OK, "{}", added.text());
    assert_eq!(added.json(), json!({ "rev": 4 }));
    let now = client.get(&path).await.json();
    assert_eq!(now["rev"], 4);
    assert_eq!(now["project"]["name"], "Patched");
    assert_eq!(now["project"]["clips"][0]["id"], "c1");

    // Shapes refused before anything is saved.
    let bad = client.put(&path, json!({ "project": [1] })).await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(bad.text(), "Failed to deserialize the JSON body into the target type: project: invalid type: sequence, expected struct Project");
    let neither = client.put(&path, json!({ "base_rev": 4 })).await;
    assert_eq!(
        neither.text(),
        "Failed to deserialize the JSON body into the target type: missing field `project`"
    );
    let misfit = client
        .put(&path, json!({ "patch": { "set": { "clips": 3 } } }))
        .await;
    assert_eq!(misfit.status, StatusCode::BAD_REQUEST);
    assert!(misfit.json()["error"]
        .as_str()
        .unwrap()
        .starts_with("that change doesn't fit the project"));
    let elsewhere = client
        .put(
            "/api/projects/p0-none",
            json!({ "project": now["project"] }),
        )
        .await;
    assert_eq!(elsewhere.status, StatusCode::NOT_FOUND);

    // Each save is on disk with its revision, and in the change log.
    let revs: Value = serde_json::from_str(
        &std::fs::read_to_string(home.path().join(format!("projects/revs/{id}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(revs["rev"], 4);
    let changes =
        std::fs::read_to_string(home.path().join(format!("projects/changes/{id}.jsonl"))).unwrap();
    assert_eq!(changes.lines().count(), 3);
    let first: Map<String, Value> = serde_json::from_str(changes.lines().next().unwrap()).unwrap();
    assert_eq!(first["by"], "person");
    assert_eq!(first["rev"], 2);

    // A restart reads the same revision back.
    drop(client);
    let again = Client::open(&home);
    let read = again.get(&path).await.json();
    assert_eq!(read["rev"], 4);
    assert_eq!(read["project"]["name"], "Patched");
}

#[tokio::test]
async fn changes_are_undone_and_redone_as_new_revisions() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("One").await;
    let path = format!("/api/projects/{id}");
    client
        .put(
            &path,
            json!({ "base_rev": 1, "patch": { "set": { "name": "Two" } }, "origin": "agent" }),
        )
        .await;
    client
        .put(
            &path,
            json!({ "base_rev": 2, "patch": { "set": { "note": "kept" } }, "origin": "agent" }),
        )
        .await;

    // The last change taken back.
    let undo = format!("{path}/undo");
    let redo = format!("{path}/redo");
    let undone = client.post(&undo, json!({})).await;
    assert_eq!(undone.status, StatusCode::OK, "{}", undone.text());
    assert_eq!(undone.json()["rev"], 4);
    let now = client.get(&path).await.json()["project"].clone();
    assert!(now.get("note").is_none());
    assert_eq!(now["name"], "Two");
    // And put back.
    let redone = client.post(&redo, json!({})).await;
    assert_eq!(redone.status, StatusCode::OK, "{}", redone.text());
    assert_eq!(redone.json()["rev"], 5);
    assert_eq!(client.get(&path).await.json()["project"]["note"], "kept");
    // Nothing left to redo: said, and nothing changes.
    let none = client.post(&redo, json!({})).await;
    assert_eq!(none.status, StatusCode::BAD_REQUEST);
    assert_eq!(none.json(), json!({ "error": "nothing to redo" }));
    // A stack, as in an editor: undo, undo, redo walks back two and forward one.
    assert_eq!(client.post(&undo, json!({})).await.json()["rev"], 6);
    assert_eq!(client.post(&undo, json!({})).await.json()["rev"], 7);
    let now = client.get(&path).await.json()["project"].clone();
    assert_eq!(now["name"], "One");
    assert!(now.get("note").is_none());
    let empty = client.post(&undo, json!({})).await;
    assert_eq!(empty.json(), json!({ "error": "nothing to undo" }));
    assert_eq!(client.post(&redo, json!({})).await.json()["rev"], 8);
    let now = client.get(&path).await.json()["project"].clone();
    assert_eq!(now["name"], "Two");
    assert!(now.get("note").is_none());

    // Back to a revision: everything after it, as one change that `/undo` takes back in turn.
    let back = client.post(&undo, json!({ "back_to": 1 })).await;
    assert_eq!(back.status, StatusCode::OK, "{}", back.text());
    assert_eq!(client.get(&path).await.json()["project"]["name"], "One");
    assert_eq!(client.post(&undo, json!({})).await.status, StatusCode::OK);
    assert_eq!(client.get(&path).await.json()["project"]["name"], "Two");
    // A revision that isn't a change: refused with why.
    let unknown = client
        .post(&format!("{path}/undo"), json!({ "revs": [99] }))
        .await;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
    assert!(unknown.json()["error"]
        .as_str()
        .unwrap()
        .contains("no change kept at rev 99"));
    let nowhere = client.post("/api/projects/p0-none/undo", json!({})).await;
    assert_eq!(nowhere.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_deleted_project_is_set_aside() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Gone").await;
    let path = format!("/api/projects/{id}");
    let deleted = client.delete(&path).await;
    assert_eq!(deleted.json(), json!({ "ok": true }));
    assert_eq!(client.get(&path).await.status, StatusCode::NOT_FOUND);
    assert_eq!(client.delete(&path).await.status, StatusCode::NOT_FOUND);
    assert!(!home.path().join(format!("projects/{id}.json")).exists());
    let bin: Vec<String> = std::fs::read_dir(home.path().join("projects/deleted"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        bin.iter().any(|name| name.starts_with(&format!("{id}-"))),
        "{bin:?}"
    );
    assert!(client.get("/api/projects").await.json()["projects"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn the_job_table_outlives_a_restart() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Jobs").await;
    let mut args = Map::new();
    args.insert("output".to_owned(), json!("/tmp/x.mp4"));
    let key = client
        .app
        .jobs
        .begin("clean", &id, args, "", Some("cleaning"));
    assert_eq!(key, format!("clean:{id}"));
    let listed = client.get("/api/host/jobs").await.json();
    let row = &listed["jobs"][0];
    assert_eq!(row["key"], key.as_str());
    assert_eq!(row["state"], "running");
    assert_eq!(row["step"], "cleaning");
    assert_eq!(row["short"].as_str().unwrap().len(), 5);
    let table = std::fs::read_to_string(home.path().join("jobs.json")).unwrap();
    assert!(table.starts_with("[\n {"), "{table}");

    // A new server on the same home finds it, and `edit status` counts it.
    drop(client);
    let client = Client::open(&home);
    let listed = client.get("/api/host/jobs").await.json();
    assert_eq!(listed["jobs"][0]["key"], key.as_str());
    let status = client.get("/api/host/status").await.json();
    assert_eq!(status["jobs"], 1);
    assert_eq!(status["build"], current_build());
    assert_eq!(status["pid"], std::process::id());

    // Cancelled from the command: crossed off, and said so once more if asked again.
    let cancelled = client
        .post("/api/host/jobs/cancel", json!({ "key": key }))
        .await;
    assert_eq!(
        cancelled.json(),
        json!({ "cancelled": key, "ended": false })
    );
    let again = client
        .post("/api/host/jobs/cancel", json!({ "key": key }))
        .await;
    assert_eq!(again.json(), json!({ "cancelled": key, "ended": true }));
    let unknown = client
        .post("/api/host/jobs/cancel", json!({ "key": "clean:nope" }))
        .await;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        unknown.json(),
        json!({ "error": "no job clean:nope (edit jobs lists them)" })
    );
    assert!(client.get("/api/host/jobs").await.json()["jobs"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn a_route_asked_with_the_wrong_method_says_which_it_takes() {
    let home = Home::new();
    let client = Client::open(&home);
    let answer = client.ask(Method::PATCH, "/api/projects", None).await;
    assert_eq!(answer.status, StatusCode::METHOD_NOT_ALLOWED);
    let allowed = answer.header("allow").unwrap();
    assert!(
        allowed.contains("GET") && allowed.contains("POST"),
        "{allowed}"
    );
}

#[tokio::test]
async fn creator_only_projects_hide_their_chat_playback_and_exports() {
    use edit_core::{Creator, Project, Settings};
    let home = Home::new();
    let client = Client::open(&home);
    let person = |sub: &str| Creator {
        sub: sub.into(),
        name: "Same name".into(),
        picture: None,
    };
    for id in ["p1-mine", "p1-theirs"] {
        let mut project = Project::new(id.into(), "Cut".into(), Settings::default());
        project.channel = Some("ted".into());
        project.created_by = Some(person(id));
        client.app.store.put(project, "test").unwrap();
    }
    let file = home.path().join("theirs.mp4");
    std::fs::write(&file, b"video").unwrap();
    let path = file.to_string_lossy().into_owned();
    let record = json!({"path": path, "name": "theirs.mp4", "finished_ms": 1, "seconds": 1.0, "bytes": 5, "frames": 30, "format": "mp4"});
    std::fs::write(
        home.path().join("exports.json"),
        json!({ "p1-theirs": [record] }).to_string(),
    )
    .unwrap();
    // Seen before the permissions narrowed.
    assert_eq!(
        client.get("/api/exports/list").await.json()["exports"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    client.app.store.signed.set(
        Some(["channel.ted", "own.ted.edit"].map(String::from).into()),
        Some(person("p1-mine")),
    );
    for route in [
        "/api/projects/p1-theirs/agent",
        "/api/projects/p1-theirs/playback",
        "/api/projects/p1-theirs/playback.mp4",
        "/api/projects/p1-theirs/playback/file",
        "/api/projects/p1-theirs/playback/stream",
        "/api/projects/p1-theirs/playback/live.m3u8",
        "/api/projects/p1-theirs/playback/hls/1/key.ts",
        "/api/projects/p1-theirs/playback/segment/key",
        "/api/projects/p1-theirs/playback/sound",
        "/api/projects/p1-theirs/exports",
    ] {
        assert_eq!(
            client.get(route).await.status,
            StatusCode::FORBIDDEN,
            "{route}"
        );
    }
    assert_eq!(
        client
            .post("/api/projects/p1-theirs/playback", json!({}))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_ne!(
        client.get("/api/projects/p1-mine/agent").await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        client.get("/api/exports/list").await.json()["exports"],
        json!([])
    );
    let stored = client.get("/api/storage/exports").await.json();
    assert_eq!(stored["exports"], json!([]));
    let query = format!("/api/exports/file?path={}", path.replace('/', "%2F"));
    assert_eq!(client.get(&query).await.status, StatusCode::NOT_FOUND);
    let deleted = client
        .post("/api/storage/exports/delete", json!({ "paths": [path] }))
        .await
        .json();
    assert_eq!(deleted["files"], 0);
    assert!(file.is_file());
}
