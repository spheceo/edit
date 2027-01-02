//! The Host, files and folders routes brought over from the Bun server (folders.ts, local_files.ts, project_state.ts,
//! take_voice.ts, teaching_read.ts, captions_tools.ts), the standalone `remote` tooling, and issues #195 (a long build
//! turn's limit, updates mid-turn, `edit script detach`, `edit do`'s queued turn, dense looks) and #161 (soft, upscaled
//! re-uploads). Every test runs on temporary homes, with `HOME` itself a temporary folder (Downloads, the picker's
//! places), a stand-in for the file manager and a stand-in `claude` (Python) for agent turns.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice
)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use common::{Client, Home};
use edit_server::agent::Timing;
use serde_json::{json, Value};

/// What a test waits for at most.
const PATIENCE: Duration = Duration::from_secs(60);

/// `HOME` for every test here: a temporary folder, set once before any server opens.
fn person_home() -> &'static Path {
    static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
    HOME.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("HOME", dir.path());
        dir
    })
    .path()
}

/// Files the stand-in file manager was asked to show.
fn revealed() -> &'static Mutex<Vec<PathBuf>> {
    static SHOWN: OnceLock<Mutex<Vec<PathBuf>>> = OnceLock::new();
    SHOWN.get_or_init(|| {
        edit_server::local_files::use_revealer(Some(Arc::new(|path: &Path| {
            revealed().lock().unwrap().push(path.to_path_buf());
            Ok(())
        })));
        Mutex::new(Vec::new())
    })
}

fn open() -> (Home, Client) {
    person_home();
    revealed();
    let home = Home::new();
    let client = Client::open(&home);
    (home, client)
}

// ------------------------------------------------------------------------------------------------ folders

#[tokio::test]
async fn the_picker_browses_folders_and_makes_new_ones_inside_home() {
    let (_home, client) = open();
    let mine = std::fs::canonicalize(person_home()).unwrap();
    let place = mine.join("Footage");
    std::fs::create_dir_all(place.join("Case B")).unwrap();
    std::fs::create_dir_all(place.join("case a")).unwrap();
    std::fs::write(place.join("bodycam.MP4"), b"x").unwrap();
    std::fs::write(place.join("notes.txt"), b"hello").unwrap();
    std::fs::write(place.join(".hidden.mp4"), b"x").unwrap();
    std::fs::create_dir_all(mine.join("Downloads")).unwrap();

    let path = place.to_string_lossy();
    let answer = client
        .get(&format!(
            "/api/fs?path={}",
            edit_server::library::encode(&path)
        ))
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let listed = answer.json();
    let names: Vec<&str> = listed["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|one| one["name"].as_str().unwrap())
        .collect();
    // Folders first, by name without case; then media; text, dot files and the rest left out.
    assert_eq!(names, vec!["case a", "Case B", "bodycam.MP4"]);
    assert_eq!(listed["entries"][2]["dir"], false);
    assert_eq!(listed["entries"][2]["size"], 1);
    assert_eq!(listed["path"], json!(path));
    assert_eq!(listed["parent"], json!(mine.to_string_lossy()));
    let places = listed["places"].as_array().unwrap();
    // Home ends the places; the drives plugged in (none on CI, any here) come after it.
    let last_local = places.iter().rfind(|one| one["drive"] != true);
    assert_eq!(last_local.unwrap()["name"], "Home");
    assert!(
        places.iter().any(|one| one["name"] == "Downloads"),
        "{places:?}"
    );

    // `ext=`: Script mode's text sources instead of media.
    let texts = client
        .get(&format!(
            "/api/fs?path={}&ext=TXT,md",
            edit_server::library::encode(&path)
        ))
        .await
        .json();
    let names: Vec<&str> = texts["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|one| one["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["case a", "Case B", "notes.txt"]);

    // `~/` is home; none at all is home too.
    let home_listed = client.get("/api/fs?path=~/Footage").await.json();
    assert_eq!(home_listed["path"], json!(path));
    assert_eq!(
        client.get("/api/fs").await.json()["path"],
        json!(mine.to_string_lossy())
    );

    let missing = client.get("/api/fs?path=/nowhere/at/all").await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(missing.json()["error"], "folder not found");

    // A folder Edit may not open: a 403 that says so and where the picker is.
    let shut = mine.join("Shut");
    std::fs::create_dir_all(&shut).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o000)).unwrap();
    }
    let refused = client
        .get(&format!(
            "/api/fs?path={}",
            edit_server::library::encode(&shut.to_string_lossy())
        ))
        .await;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // Root reads anything: only a person's account is refused.
    if refused.status != StatusCode::OK {
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.text());
        let said = refused.json();
        assert_eq!(said["refused"], "permission");
        assert_eq!(said["error"], "Edit isn't allowed to open Shut");
        assert_eq!(said["parent"], json!(mine.to_string_lossy()));
        assert!(said["places"].is_array());
    }

    // A new folder, inside home only, named as Finder would allow.
    let made = client
        .post(
            "/api/fs/folder",
            json!({ "path": path, "name": "  Case C " }),
        )
        .await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.text());
    assert_eq!(
        made.json()["path"],
        json!(place.join("Case C").to_string_lossy())
    );
    assert!(place.join("Case C").is_dir());
    let again = client
        .post("/api/fs/folder", json!({ "path": path, "name": "Case C" }))
        .await;
    assert_eq!(again.status, StatusCode::CONFLICT);
    assert_eq!(
        again.json()["error"],
        "There's already a folder called “Case C” here"
    );
    let file = client
        .post(
            "/api/fs/folder",
            json!({ "path": path, "name": "notes.txt" }),
        )
        .await;
    assert_eq!(
        file.json()["error"],
        "There's already a file called “notes.txt” here"
    );
    let dotted = client
        .post("/api/fs/folder", json!({ "path": path, "name": ".git" }))
        .await;
    assert_eq!(dotted.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        dotted.json()["error"],
        "A folder's name can't start with a dot"
    );
    let outside = client
        .post(
            "/api/fs/folder",
            json!({ "path": "/tmp", "name": "Elsewhere" }),
        )
        .await;
    assert_eq!(outside.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        outside.json()["error"],
        "New folders go inside your home folder or on a drive"
    );
    let missing = client.post("/api/fs/folder", json!({ "path": path })).await;
    assert_eq!(missing.json()["error"], "path and name are required");

    // macOS's Files and Folders settings: a Mac's alone.
    let privacy = client.post("/api/fs/privacy", json!({})).await;
    if cfg!(target_os = "macos") {
        assert_eq!(privacy.status, StatusCode::OK);
    } else {
        assert_eq!(privacy.status, StatusCode::BAD_REQUEST);
        assert_eq!(privacy.json()["error"], "Only a Mac has these settings");
    }
}

// ------------------------------------------------------------------------------------------------ files

#[tokio::test]
async fn what_the_page_makes_is_saved_into_downloads_and_shown_in_the_file_manager() {
    let (_home, client) = open();
    let save = |name: &str, bytes: &'static [u8]| {
        let request = axum::http::Request::builder()
            .method("POST")
            .uri(format!(
                "/api/files/save?name={}",
                edit_server::library::encode(name)
            ))
            .header(axum::http::header::HOST, common::HOST)
            .header("x-edit-token", &client.token)
            .body(axum::body::Body::from(bytes))
            .unwrap();
        client.send(request)
    };
    let first = save("Thumbnail – v2.png", b"\x89PNG one").await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text());
    let first_path = PathBuf::from(first.json()["path"].as_str().unwrap());
    let downloads = person_home().join("Downloads");
    assert_eq!(first_path.parent().unwrap(), downloads);
    assert_eq!(std::fs::read(&first_path).unwrap(), b"\x89PNG one");
    let second = save("Thumbnail – v2.png", b"\x89PNG two").await;
    let second_path = PathBuf::from(second.json()["path"].as_str().unwrap());
    assert_ne!(first_path, second_path);
    assert!(
        second_path
            .to_string_lossy()
            .ends_with("Thumbnail – v2 (2).png"),
        "{}",
        second_path.display()
    );
    let unnamed = save("  ", b"x").await;
    assert_eq!(unnamed.status, StatusCode::BAD_REQUEST);
    assert_eq!(unnamed.json()["error"], "name is required");

    // A file Edit saved is shown; any other path is refused, as is a missing one.
    let shown = client
        .post("/api/files/reveal", json!({ "path": second_path }))
        .await;
    assert_eq!(shown.status, StatusCode::OK, "{}", shown.text());
    assert_eq!(shown.json(), json!({ "ok": true }));
    assert!(revealed().lock().unwrap().contains(&second_path));
    let stranger = person_home().join("not-edits.mp4");
    std::fs::write(&stranger, b"x").unwrap();
    let refused = client
        .post("/api/files/reveal", json!({ "path": stranger }))
        .await;
    assert_eq!(refused.status, StatusCode::NOT_FOUND);
    assert!(refused.json()["error"]
        .as_str()
        .unwrap()
        .starts_with("not a file Edit made on "));
    std::fs::remove_file(&first_path).unwrap();
    assert_eq!(
        client
            .post("/api/files/reveal", json!({ "path": first_path }))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .post("/api/files/reveal", json!({ "path": "" }))
            .await
            .json()["error"],
        "path is required"
    );

    // An export Settings → Storage lists is Edit's too.
    let exported = client.app.store.home().join("exports").join("Case.mp4");
    std::fs::create_dir_all(exported.parent().unwrap()).unwrap();
    std::fs::write(&exported, b"mp4").unwrap();
    let listed = client
        .post("/api/files/reveal", json!({ "path": exported }))
        .await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.text());
}

// ------------------------------------------------------------------------------------------------ a project's state

/// A project with a script: a footage range, a narration read by a voice-over Edit spoke (its voice kept), one it
/// spoke before records were kept, and one with no voice-over.
async fn scripted(client: &Client, name: &str) -> String {
    let id = client.new_project(name).await;
    client
        .app
        .store
        .update(&id, "test", |project| {
            let added: Value = json!({
                "tracks": [{ "id": "v1", "kind": "video" }, { "id": "a1", "kind": "audio" }],
                "media": [
                    { "id": "m1", "name": "Bodycam.mp4", "path": "/nowhere/bodycam.mp4", "kind": "video", "duration": 60.0, "width": 1920, "height": 1080, "fps": 30.0 },
                    { "id": "m2", "name": "Six (voice-over) - Cut-in 1 (t1).mp3", "path": "/nowhere/t1.mp3", "kind": "audio", "duration": 3.0,
                      "spoken_by": { "voice_id": "v-sphe", "voice_name": "Sphe's voice", "model": "eleven_v4", "made_ms": 1_795_392_000_000_u64 } },
                    { "id": "m3", "name": "Six (voice-over) - Cut-in 2 (t2).mp3", "path": "/nowhere/t2.mp3", "kind": "audio", "duration": 3.0 }
                ],
                "clips": [
                    { "id": "c1", "track": "v1", "start": 0, "duration": 90, "type": "video", "media": "m1", "source_in": 0.0 },
                    { "id": "c2", "track": "a1", "start": 90, "duration": 90, "type": "audio", "media": "m2", "source_in": 0.0 },
                    { "id": "c3", "track": "a1", "start": 180, "duration": 90, "type": "audio", "media": "m3", "source_in": 0.0 }
                ],
                "script": { "source": "script:6f1c2a9e-1d2b-4c3d-8e9f-0a1b2c3d4e50", "blocks": [
                    { "kind": "footage", "url": "https://drive.google.com/file/d/abc", "file": "abc", "start": 0.0, "end": 3.0, "label": "00:00 - 00:03", "media": "m1", "clip": "c1" },
                    { "kind": "narration", "text": "It began at night.", "voiceover": "c2" },
                    { "kind": "narration", "text": "Then the call came.", "voiceover": "c3" },
                    { "kind": "narration", "text": "Nobody answered." }
                ] }
            });
            project.tracks = serde_json::from_value(added["tracks"].clone()).unwrap();
            project.media = serde_json::from_value(added["media"].clone()).unwrap();
            project.clips = serde_json::from_value(added["clips"].clone()).unwrap();
            project.script = serde_json::from_value(added["script"].clone()).unwrap();
            Ok(())
        })
        .unwrap();
    id
}

#[tokio::test]
async fn a_projects_state_says_its_import_its_questions_and_answers_them() {
    let (_home, client) = open();
    let id = client.new_project("Night Shift").await;
    let short = edit_server::routes::short_id(&id);
    // Nothing going on: not in flight.
    assert_eq!(
        client.get("/api/host/inflight").await.json(),
        json!({ "projects": [] })
    );
    let quiet = client.get(&format!("/api/host/projects/{id}/state")).await;
    assert_eq!(quiet.status, StatusCode::OK, "{}", quiet.text());
    let state = quiet.json();
    assert_eq!(state["short"], json!(short));
    assert_eq!(state["import"], Value::Null);
    assert_eq!(state["agent"]["running"], false);
    assert_eq!(state["agent"]["queued"], 0);
    assert_eq!(state["lock"], Value::Null);
    assert_eq!(state["library"], json!([]));
    assert_eq!(state["waiting"], json!([]));

    // An import waiting on footage it couldn't fetch asks about it, by the file's short id.
    client.app.project_scripts.set(
        &id,
        json!({ "state": "waiting", "error": null, "files": [
            { "file": "drive-abc", "name": "Bodycam 2", "state": "failed", "error": "404:\n gone", "bytes": 0 },
            { "file": "drive-def", "name": "Dashcam", "state": "done", "bytes": 10 }
        ] }),
    );
    let state = client
        .get(&format!("/api/host/projects/{id}/state"))
        .await
        .json();
    assert_eq!(
        state["import"],
        json!({ "state": "waiting", "done": 1, "total": 2, "line": "waiting for an answer (edit answer)" })
    );
    let question = &state["questions"][0];
    assert_eq!(
        question["id"],
        json!(edit_server::routes::short_id("drive-abc"))
    );
    assert_eq!(question["kind"], "footage");
    assert_eq!(question["asks"], "“Bodycam 2” couldn't be fetched (404: gone): is there another link for it, or should the edit go on without it?");
    let flying = client.get("/api/host/inflight").await.json();
    assert_eq!(flying["projects"][0]["id"], json!(id));

    let wrong = client
        .post(
            &format!("/api/host/projects/{id}/answer"),
            json!({ "question": "zzzzz", "value": "skip" }),
        )
        .await;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        wrong.json()["error"],
        json!(format!(
            "No question zzzzz here: {}.",
            question["id"].as_str().unwrap()
        ))
    );
    let not_a_link = client
        .post(
            &format!("/api/host/projects/{id}/answer"),
            json!({ "question": question["id"], "value": "maybe" }),
        )
        .await;
    assert_eq!(
        not_a_link.json()["error"],
        "Answer with another link (a Drive file or YouTube video), or skip."
    );
    let empty = client
        .post(
            &format!("/api/host/projects/{id}/answer"),
            json!({ "question": "x", "value": " " }),
        )
        .await;
    assert_eq!(
        empty.json()["error"],
        "question (its id) and value (the answer) are required"
    );

    // A stopped import asks to be tried again.
    client.app.project_scripts.set(
        &id,
        json!({ "state": "failed", "error": "the Doc went away", "files": [] }),
    );
    let state = client
        .get(&format!("/api/host/projects/{id}/state"))
        .await
        .json();
    assert_eq!(state["import"]["line"], "stopped: the Doc went away");
    assert_eq!(
        state["questions"],
        json!([{ "id": "import", "kind": "import", "asks": "The import stopped: the Doc went away.", "answers": "retry" }])
    );
    let refused = client
        .post(
            &format!("/api/host/projects/{id}/answer"),
            json!({ "question": "IMPORT", "value": "later" }),
        )
        .await;
    assert_eq!(
        refused.json()["error"],
        "Answer retry to start the import again."
    );

    assert_eq!(
        client.get("/api/host/projects/nope/state").await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn reviews_notes_and_review_links_are_read_without_taking_anything() {
    let (_home, client) = open();
    let id = client.new_project("Reviewed").await;
    let notes = client
        .get(&format!("/api/host/projects/{id}/feedback"))
        .await;
    assert_eq!(notes.status, StatusCode::OK, "{}", notes.text());
    assert_eq!(notes.json(), json!({ "notes": [] }));
    assert_eq!(
        client.get("/api/host/projects/nope/feedback").await.status,
        StatusCode::NOT_FOUND
    );

    let unknown = client.get("/api/host/note-project?note=abcdef123").await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(unknown.json()["error"], "No review note abcdef123 is known here: give --project <p>, or --script <s> for a script's (edit feedback <p> lists its notes).");
    let not_link = client
        .get("/api/host/review-project?link=https%3A%2F%2Fexample.com%2Fx")
        .await;
    assert_eq!(not_link.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        not_link.json()["error"],
        "That isn't a review link (feedback…/r/…)."
    );
}

#[tokio::test]
async fn each_cut_ins_take_says_whose_voice_it_is() {
    let (_home, client) = open();
    let id = scripted(&client, "Six Cases").await;
    let answer = client
        .get(&format!("/api/host/projects/{id}/narration"))
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let narration = answer.json();
    assert_eq!(narration["channel_voice"], Value::Null);
    let cut_ins = narration["cut_ins"].as_array().unwrap();
    assert_eq!(cut_ins.len(), 3);
    assert_eq!(cut_ins[0]["cut_in"], 1);
    assert_eq!(cut_ins[0]["text"], "It began at night.");
    assert_eq!(cut_ins[0]["clip"], "c2");
    assert_eq!(cut_ins[0]["media"], "m2");
    assert_eq!(cut_ins[0]["start"], 90);
    assert_eq!(
        cut_ins[0]["voice"],
        "Sphe's voice · eleven_v4 · Nov 23, 2026"
    );
    assert_eq!(cut_ins[0]["spoken_by"]["voice_id"], "v-sphe");
    assert_eq!(cut_ins[0]["mismatch"], false);
    assert_eq!(cut_ins[1]["voice"], "unknown voice");
    assert_eq!(cut_ins[2]["voice"], "no voice-over");
    assert_eq!(cut_ins[2]["clip"], Value::Null);
    assert_eq!(
        client.get("/api/host/projects/nope/narration").await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_projects_chat_and_lessons_are_read_without_opening_it() {
    let (_home, client) = open();
    let id = client.new_project("Taught").await;
    let none = client.get(&format!("/api/host/projects/{id}/chat")).await;
    assert_eq!(none.status, StatusCode::NOT_FOUND);
    assert_eq!(
        none.json()["error"],
        "Taught's agent hasn't been asked anything yet"
    );

    let kept = json!({ "entries": [
        { "id": "u1", "kind": "user", "text": "Always box the intro captions.", "at": 1000 },
        { "id": "t1", "kind": "tool", "tool": "mcp__edit__remember", "text": "", "status": "done", "detail": "{\"skill\":\"intro-captions\",\"text\":\"Box the intro captions.\",\"reason\":\"Always box the intro captions.\"}", "at": 1100 },
        { "id": "a1", "kind": "assistant", "text": "Kept as a lesson. Anything else?", "at": 1200 },
        { "id": "u2", "kind": "user", "text": "(Edit, automatically) the render ended", "at": 1300, "by": "edit" }
    ], "savedAt": 1400 });
    std::fs::write(client.app.store.chat_path(&id), kept.to_string()).unwrap();
    let chat = client.get(&format!("/api/host/projects/{id}/chat")).await;
    assert_eq!(chat.status, StatusCode::OK, "{}", chat.text());
    let chat = chat.json();
    assert_eq!(chat["from"], "here");
    assert_eq!(chat["saved_ms"], 1400.0);
    assert_eq!(chat["project"]["name"], "Taught");
    let said: Vec<&str> = chat["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|one| one["who"].as_str().unwrap())
        .collect();
    assert_eq!(said, vec!["person", "agent", "edit"]);
    assert_eq!(chat["messages"][1]["tools"], 1);
    let person = client
        .get(&format!("/api/host/projects/{id}/chat?view=user"))
        .await
        .json();
    assert_eq!(person["messages"].as_array().unwrap().len(), 1);
    let calls = client
        .get(&format!(
            "/api/host/projects/{id}/chat?view=teaching,entries&since=1050"
        ))
        .await
        .json();
    assert_eq!(calls["calls"][0]["name"], "intro-captions");
    assert_eq!(calls["calls"][0]["quote"], "Always box the intro captions.");
    assert_eq!(calls["entries"].as_array().unwrap().len(), 3);

    // The check needs a channel's project; a lesson needs its words.
    let check = client
        .post(&format!("/api/host/projects/{id}/lessons/check"), json!({}))
        .await;
    assert_eq!(check.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        check.json()["error"],
        "Taught isn't a channel's project, so nothing it was told is kept as teaching"
    );
    let empty = client
        .post("/api/host/lessons/c-one", json!({ "text": "  " }))
        .await;
    assert_eq!(empty.status, StatusCode::BAD_REQUEST);
    assert_eq!(empty.json()["error"], "text is required: the lesson");
    // Without a sign-in the channel's teaching can't be read: said, never a crash or a missing route.
    for (method, path) in [
        ("GET", "/api/host/lessons/c-one"),
        ("POST", "/api/host/lessons/c-one/check"),
    ] {
        let answer = client
            .ask(method.parse().unwrap(), path, Some(json!({})))
            .await;
        assert!(
            answer.status.is_client_error() || answer.status.is_server_error(),
            "{path}: {}",
            answer.text()
        );
        assert_ne!(
            answer.status,
            StatusCode::NOT_FOUND,
            "{path}: {}",
            answer.text()
        );
        assert!(
            answer.json()["error"].is_string(),
            "{path}: {}",
            answer.text()
        );
    }
    // The channel's word list (captions_tools.ts) is here as well.
    assert_eq!(
        client.get("/api/host/channels/c-none/words").await.json()["channel"],
        "c-none"
    );
}

#[tokio::test]
async fn scripts_are_listed_resolved_outlined_and_their_notes_read() {
    let (home, client) = open();
    let id = "6f1c2a9e-1d2b-4c3d-8e9f-0a1b2c3d4e50";
    let data = edit_server::script::store::data_dir(home.path());
    let dir = edit_server::script::store::scripts_root(&data).join(id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("script.json"),
        json!({
            "id": id, "title": "Six Cases", "status": "ready", "revision": 4, "updatedAt": 1_765_800_000_000_u64,
            "parts": [{ "title": "Bodycam", "startMs": 0, "durationMs": 9000 }],
            "words": [
                { "id": "w1", "text": "we", "startMs": 100, "endMs": 300 },
                { "id": "w2", "text": "found", "startMs": 300, "endMs": 600 },
                { "id": "w3", "text": "him", "startMs": 2100, "endMs": 2300 }
            ],
            "corrections": { "w2": "FOUND" },
            "clips": [
                { "id": "k1", "kind": "cut-in", "narration": " It began. ", "notes": [{ "id": "n1", "text": "a map here" }] },
                { "id": "f1", "kind": "clip", "startMs": 0, "endMs": 1000 },
                { "id": "k2", "kind": "cut-in", "narration": "Then." },
                { "id": "f2", "kind": "clip", "startMs": 2000, "endMs": 2500 },
                { "id": "k3", "kind": "cut-in", "narration": "The end." }
            ]
        })
        .to_string(),
    )
    .unwrap();
    let short = edit_server::routes::short_id(id);
    let listed = client.get("/api/host/scripts").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.text());
    let row = &listed.json()["scripts"][0];
    assert_eq!(row["id"], id);
    assert_eq!(row["short"], json!(short));
    assert_eq!(row["title"], "Six Cases");
    assert_eq!(row["revision"], 4);
    assert_eq!(row["here"], true);
    assert_eq!(row["building"], false);
    assert_eq!(row["editProject"], Value::Null);
    assert_eq!(
        client.get("/api/host/scripts?all=1").await.json()["scripts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    for reference in [short.as_str(), "six cases", "6f1c", "cases"] {
        let found = client
            .get(&format!(
                "/api/host/scripts/resolve?ref={}",
                edit_server::library::encode(reference)
            ))
            .await;
        assert_eq!(
            found.status,
            StatusCode::OK,
            "{reference}: {}",
            found.text()
        );
        assert_eq!(found.json()["id"], id);
    }
    let none = client
        .get("/api/host/scripts/resolve?ref=nothing-like-it")
        .await;
    assert_eq!(none.status, StatusCode::NOT_FOUND);
    assert_eq!(
        none.json()["error"],
        "no script matches \"nothing-like-it\" (edit scripts lists them)"
    );
    let pulled = client
        .post("/api/host/scripts/pull", json!({ "ref": short }))
        .await;
    assert_eq!(pulled.json()["id"], id);
    let bare = client.post("/api/host/scripts/pull", json!({})).await;
    assert_eq!(
        bare.json()["error"],
        "ref (a script id, short id, title, or review link) is required"
    );

    let outline = client.get(&format!("/api/host/scripts/{id}/outline")).await;
    assert_eq!(outline.status, StatusCode::OK, "{}", outline.text());
    let outline = outline.json();
    assert_eq!(outline["durationMs"], 1500.0);
    let items = outline["items"].as_array().unwrap();
    assert_eq!(items[0]["role"], "intro");
    assert_eq!(items[0]["narration"], "It began.");
    assert_eq!(items[0]["notes"], json!(["a map here"]));
    assert_eq!(items[1]["words"], "we FOUND");
    assert_eq!(items[1]["wordCount"], 2);
    assert_eq!(items[1]["part"], "Bodycam");
    assert_eq!(items[2]["role"], "case-opening");
    assert_eq!(items[4]["role"], "conclusion");

    std::fs::create_dir_all(data.join("reviews")).unwrap();
    std::fs::write(
        data.join("reviews").join("notes.json"),
        json!({ "notes": {
            "r1": { "id": "r1", "scriptId": id, "version": 2, "author": "JJ", "text": "Cut the map", "status": "open", "anchor": { "quote": "It began", "blockId": "k1" }, "createdAt": 5, "updatedAt": 6 },
            "r2": { "id": "r2", "scriptId": id, "parentId": "r1", "author": "Sphe", "text": "Agreed", "createdAt": 7 },
            "r3": { "id": "r3", "scriptId": "other", "author": "JJ", "text": "Not this one", "createdAt": 8 }
        } })
        .to_string(),
    )
    .unwrap();
    let feedback = client
        .get(&format!("/api/host/scripts/{short}/feedback"))
        .await;
    assert_eq!(feedback.status, StatusCode::OK, "{}", feedback.text());
    let feedback = feedback.json();
    assert_eq!(feedback["script"]["id"], id);
    assert_eq!(feedback["notes"].as_array().unwrap().len(), 1);
    assert_eq!(feedback["notes"][0]["quote"], "It began");
    assert_eq!(feedback["notes"][0]["replies"][0]["text"], "Agreed");
}

// ------------------------------------------------------------------------------------------------ #195: detach

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wrong_edit_is_detached_from_its_script_with_edit_script_detach() {
    person_home();
    let home = Home::new();
    let server = edit_server::serve(home.config()).await.unwrap();
    let app = Arc::clone(&server.app);
    let port = server.addr.port();
    let client = Client {
        app: Arc::clone(&app),
        router: edit_server::http::router(Arc::clone(&app)),
        token: app.api_token.clone().unwrap(),
    };
    let id = scripted(&client, "Wrong Edit").await;
    let script_id = "6f1c2a9e-1d2b-4c3d-8e9f-0a1b2c3d4e50";
    std::fs::write(
        home.path().join("script-imports.json"),
        json!({ script_id: id, "other": "p-else" }).to_string(),
    )
    .unwrap();
    let before = app.store.get(&id).unwrap();
    let at = home.path().to_string_lossy().into_owned();
    let words: Vec<String> = [
        "script",
        "detach",
        &edit_server::routes::short_id(&id),
        "--port",
        &port.to_string(),
        "--home",
        &at,
    ]
    .iter()
    .map(|one| (*one).to_owned())
    .collect();
    edit_cli::dispatch::main(&words).await.unwrap();

    let after = app.store.get(&id).unwrap();
    assert!(after.project.script.is_none());
    assert_eq!(after.project.clips, before.project.clips, "its clips stay");
    assert_eq!(after.project.media, before.project.media, "its media stays");
    assert_eq!(after.rev, before.rev + 1, "a revision of its own");
    let imports: Value = serde_json::from_str(
        &std::fs::read_to_string(home.path().join("script-imports.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        imports,
        json!({ "other": "p-else" }),
        "the script no longer names it"
    );
    let changes = app.store.changes.of(&id);
    assert_eq!(changes.last().unwrap().by, "script-detach");

    let again = client
        .post(&format!("/api/projects/{id}/script/detach"), json!({}))
        .await;
    assert_eq!(again.status, StatusCode::CONFLICT);
    assert_eq!(
        again.json()["error"],
        "this project has no script to detach"
    );
    assert_eq!(
        client
            .post("/api/projects/nope/script/detach", json!({}))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    tokio::time::timeout(Duration::from_secs(20), server.stop())
        .await
        .unwrap();
}

// ------------------------------------------------------------------------------------------------ #195: turns

const MOCK: &str = r#"#!/usr/bin/env python3
import json, sys, threading, time, uuid

argv = sys.argv[1:]
if argv[:1] == ["--version"]:
    print("2.1.99 (Claude Code)")
    sys.exit(0)
if argv[:2] == ["auth", "status"]:
    print(json.dumps({"loggedIn": True, "authMethod": "claude.ai", "apiProvider": "firstParty", "subscriptionType": "max"}))
    sys.exit(0)

def arg(name):
    if name in argv:
        at = argv.index(name)
        return argv[at + 1] if at + 1 < len(argv) else None
    return None

lock = threading.Lock()
def emit(message):
    with lock:
        sys.stdout.write(json.dumps(message) + "\n")
        sys.stdout.flush()

turns = []
cond = threading.Condition()
interrupted = threading.Event()
ended = [False]

def reader():
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        message = json.loads(line)
        if message.get("type") == "control_request":
            request = message.get("request", {})
            if request.get("subtype") == "interrupt":
                interrupted.set()
            emit({"type": "control_response", "response": {"subtype": "success", "request_id": message.get("request_id"), "response": {"commands": [], "models": [], "account": {"subscriptionType": "max"}}}})
        elif message.get("type") == "user":
            with cond:
                turns.append(message)
                cond.notify()
    with cond:
        ended[0] = True
        cond.notify()

threading.Thread(target=reader, daemon=True).start()
session = arg("--resume") or str(uuid.uuid4())
model = arg("--model") or "opus"

def text_of(message):
    content = message.get("message", {}).get("content")
    if isinstance(content, str):
        return content
    return "".join(block.get("text", "") for block in content if block.get("type") == "text")

def say(message_id, words):
    emit({"type": "stream_event", "session_id": session, "event": {"type": "message_start", "message": {"id": message_id, "role": "assistant", "model": model, "content": []}}})
    emit({"type": "stream_event", "session_id": session, "event": {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}})
    emit({"type": "stream_event", "session_id": session, "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": words}}})
    emit({"type": "stream_event", "session_id": session, "event": {"type": "content_block_stop", "index": 0}})
    emit({"type": "stream_event", "session_id": session, "event": {"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 5}}})
    emit({"type": "stream_event", "session_id": session, "event": {"type": "message_stop"}})
    emit({"type": "assistant", "session_id": session, "parent_tool_use_id": None, "message": {"id": message_id, "role": "assistant", "model": model, "content": [{"type": "text", "text": words}]}})

def turn(message):
    interrupted.clear()
    text = text_of(message)
    emit({"type": "system", "subtype": "init", "session_id": session, "model": model, "cwd": "/", "tools": [], "mcp_servers": [{"name": "edit", "status": "connected"}]})
    say("msg_1", "Working on it")
    if "[slow" in text:
        start = text.index("[slow") + 5
        until = time.time() + float(text[start:text.index("]", start)])
        while time.time() < until and not interrupted.is_set():
            time.sleep(0.02)
        if interrupted.is_set():
            emit({"type": "result", "subtype": "error_during_execution", "is_error": True, "session_id": session, "errors": ["Request was aborted."], "total_cost_usd": 0.001, "duration_ms": 5, "num_turns": 1, "usage": {}})
            return
    answer = "Done: " + text.split("\n")[0].replace("[", "(")[:24]
    say("msg_2", answer)
    emit({"type": "result", "subtype": "success", "is_error": False, "session_id": session, "result": answer, "total_cost_usd": 0.01, "duration_ms": 12, "num_turns": 1, "model": model, "usage": {"input_tokens": 10, "output_tokens": 5}})

while True:
    with cond:
        while not turns and not ended[0]:
            cond.wait()
        if not turns:
            break
        message = turns.pop(0)
    turn(message)
"#;

fn python() -> bool {
    let found = std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    if !found {
        eprintln!("skipped: no python3 here for the stand-in claude");
    }
    found
}

/// A server on a home of its own whose agent runs the stand-in `claude`, its timing as asked.
async fn agent_server(
    home: &Home,
    timing: impl FnOnce(&mut Timing),
) -> (edit_server::Server, Client) {
    person_home();
    let server = edit_server::serve(home.config()).await.unwrap();
    let app = Arc::clone(&server.app);
    let mock = home.path().join("fake-claude");
    common::program::test_program(&mock, MOCK);
    app.agent.use_claude(Some(mock));
    let mut given = Timing {
        settle: Duration::from_millis(100),
        edit_tools_wait: Duration::from_millis(100),
        busy_unit: Duration::from_millis(100),
        stop_grace: Duration::from_secs(5),
        first_prompt_every: Duration::from_millis(100),
        watch_every: Duration::from_millis(100),
        ..Timing::default()
    };
    timing(&mut given);
    app.agent.set_timing(given);
    let client = Client {
        app: Arc::clone(&app),
        router: edit_server::http::router(Arc::clone(&app)),
        token: app.api_token.clone().unwrap(),
    };
    (server, client)
}

async fn chat(client: &Client, id: &str) -> Value {
    client
        .get(&format!("/api/projects/{id}/agent"))
        .await
        .json()
}

async fn until(client: &Client, id: &str, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    let started = Instant::now();
    loop {
        let now = chat(client, id).await;
        if done(&now) {
            return now;
        }
        assert!(started.elapsed() < PATIENCE, "{what}: {now}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn errors(chat: &Value) -> Vec<String> {
    chat["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|one| one["kind"] == "error")
        .map(|one| one["text"].as_str().unwrap_or("").to_owned())
        .collect()
}

fn ended(chat: &Value) -> bool {
    chat["running"] == false && chat["queue"].as_array().is_none_or(Vec::is_empty)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_quiet_turn_is_ended_but_one_whose_tools_are_working_is_not() {
    if !python() {
        return;
    }
    let home = Home::new();
    let (server, client) =
        agent_server(&home, |timing| timing.stall = Duration::from_millis(1500)).await;

    // Nothing from the agent and no tool working: ended once the stall time passes.
    let quiet = client.new_project("Quiet").await;
    client
        .post(
            &format!("/api/projects/{quiet}/agent"),
            json!({ "text": "think [slow 6]" }),
        )
        .await;
    let now = until(&client, &quiet, "the quiet turn ended", ended).await;
    assert!(
        errors(&now)
            .iter()
            .any(|error| error.contains("stopped answering")),
        "{now}"
    );

    // The agent quiet but Edit's tool working for it (an export, a render it waits on): never stalled.
    let busy = client.new_project("Busy").await;
    let working = edit_server::mcp::Working::begin(&client.app, &busy);
    client
        .post(
            &format!("/api/projects/{busy}/agent"),
            json!({ "text": "export [slow 3]" }),
        )
        .await;
    let now = until(&client, &busy, "the busy turn ended", |chat| {
        ended(chat)
            && chat["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|one| one["text"].as_str().unwrap_or("").starts_with("Done:"))
    })
    .await;
    drop(working);
    assert!(errors(&now).is_empty(), "{now}");
    assert_eq!(
        client
            .app
            .mcp
            .tools_quiet(&busy)
            .map(|quiet| quiet < Duration::from_secs(5)),
        Some(true)
    );
    tokio::time::timeout(Duration::from_secs(20), server.stop())
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turn_past_the_longest_is_ended_however_busy() {
    if !python() {
        return;
    }
    let home = Home::new();
    let (server, client) = agent_server(&home, |timing| {
        timing.longest = Duration::from_millis(1200);
        timing.stall = Duration::from_secs(600);
    })
    .await;
    let id = client.new_project("Long").await;
    let _working = edit_server::mcp::Working::begin(&client.app, &id);
    client
        .post(
            &format!("/api/projects/{id}/agent"),
            json!({ "text": "build [slow 8]" }),
        )
        .await;
    let now = until(&client, &id, "the long turn ended", ended).await;
    assert!(
        errors(&now)
            .iter()
            .any(|error| error.contains("the longest Edit lets one run")),
        "{now}"
    );
    // The defaults: a generous quiet time and a high cap, never a three-hour wall clock (#195).
    let defaults = Timing::default();
    assert!(defaults.stall >= Duration::from_secs(45 * 60));
    assert_eq!(
        defaults.longest,
        Duration::from_millis(edit_server::agent::TURN_LONGEST_MS)
    );
    assert!(defaults.longest >= Duration::from_secs(12 * 3600));
    tokio::time::timeout(Duration::from_secs(20), server.stop())
        .await
        .unwrap();
}

fn agent_spec(project: &str, send: Option<&str>, since: u64) -> edit_server::waits::Spec {
    let mut given = serde_json::Map::new();
    given.insert("what".to_owned(), json!("agent"));
    given.insert("project".to_owned(), json!(project));
    given.insert("since".to_owned(), json!(since));
    if let Some(send) = send {
        given.insert("send".to_owned(), json!(send));
    }
    edit_server::waits::spec_of(&given).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn edit_do_waits_on_its_own_queued_turn_and_updates_wait_for_turns() {
    if !python() {
        return;
    }
    let home = Home::new();
    let (server, client) = agent_server(&home, |_| {}).await;
    let app = Arc::clone(&client.app);
    let id = client.new_project("Queued").await;
    let since = edit_server::files::now_ms();
    client
        .post(
            &format!("/api/projects/{id}/agent"),
            json!({ "text": "first [slow 3]", "send_id": "s-first" }),
        )
        .await;
    until(&client, &id, "the first turn ran", |chat| {
        chat["running"] == true
    })
    .await;

    // An update installed now waits for the turn: nothing restarts Edit under it (#195).
    assert_eq!(
        edit_server::update::turns_running(&app),
        vec!["an agent turn".to_owned()]
    );
    let (idle, why) = edit_server::remote_actions::idle_now(&app);
    assert!(!idle);
    assert!(why.contains("an agent turn running"), "{why}");
    assert!(edit_server::remote_actions::busy_with(&app).contains(&"an agent turn".to_owned()));

    // `edit do` while a turn runs: its message is queued, and its wait follows that message's own turn.
    let sent = client
        .post(
            &format!("/api/projects/{id}/agent"),
            json!({ "text": "second", "send_id": "s-second" }),
        )
        .await
        .json();
    assert_eq!(sent["queued"]["send_id"], "s-second", "{sent}");
    let queued =
        edit_server::waits::check(&app, &agent_spec(&id, Some("s-second"), since)).unwrap();
    assert_eq!(
        queued.state,
        edit_server::waits::OutcomeState::Pending,
        "{queued:?}"
    );
    assert!(
        queued.line.starts_with("its message is queued"),
        "{}",
        queued.line
    );
    // The agent is read here now (a wait used to see no agent at all, and said none had started).
    let running = edit_server::waits::check(&app, &agent_spec(&id, None, since)).unwrap();
    assert_eq!(
        running.state,
        edit_server::waits::OutcomeState::Pending,
        "{running:?}"
    );
    assert!(
        running.line.starts_with("the agent is working"),
        "{}",
        running.line
    );

    let mut saw = Vec::new();
    let started = Instant::now();
    let outcome = loop {
        let now =
            edit_server::waits::check(&app, &agent_spec(&id, Some("s-second"), since)).unwrap();
        if now.state != edit_server::waits::OutcomeState::Pending {
            break now;
        }
        saw.push(now.line.clone());
        assert!(started.elapsed() < PATIENCE, "{saw:?}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(
        outcome.state,
        edit_server::waits::OutcomeState::Done,
        "{outcome:?} after {saw:?}"
    );
    assert_eq!(
        outcome.line, "the agent's turn ended: Done: second",
        "{saw:?}"
    );
    let first = edit_server::waits::check(&app, &agent_spec(&id, Some("s-first"), since)).unwrap();
    assert_eq!(first.line, "the agent's turn ended: Done: first (slow 3]");
    let unknown =
        edit_server::waits::check(&app, &agent_spec(&id, Some("s-never"), since)).unwrap();
    assert_eq!(unknown.state, edit_server::waits::OutcomeState::None);

    // Idle again: nothing holds an update back.
    let started = Instant::now();
    while !edit_server::update::turns_running(&app).is_empty() {
        assert!(started.elapsed() < PATIENCE);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::timeout(Duration::from_secs(20), server.stop())
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn edit_do_wait_behind_a_running_turn_ends_with_its_own_turn() {
    if !python() {
        return;
    }
    let home = Home::new();
    let (server, client) = agent_server(&home, |_| {}).await;
    let id = client.new_project("Behind").await;
    client
        .post(
            &format!("/api/projects/{id}/agent"),
            json!({ "text": "first [slow 2]" }),
        )
        .await;
    until(&client, &id, "the first turn ran", |chat| {
        chat["running"] == true
    })
    .await;
    let (port, at) = (
        server.addr.port().to_string(),
        home.path().to_string_lossy().into_owned(),
    );
    let words: Vec<String> = [
        "do", &id, "second", "thing", "--wait", "--port", &port, "--home", &at,
    ]
    .iter()
    .map(|one| (*one).to_owned())
    .collect();
    tokio::time::timeout(PATIENCE, edit_cli::dispatch::main(&words))
        .await
        .expect("edit do --wait ended")
        .unwrap();
    // It came back once its own turn was over, never at the end of the turn it queued behind.
    let now = chat(&client, &id).await;
    assert_eq!(now["running"], false, "{now}");
    let entries = now["entries"].as_array().unwrap();
    let asked = entries
        .iter()
        .position(|one| one["kind"] == "user" && one["text"] == "second thing")
        .expect("its message");
    assert_eq!(
        entries[asked]["send_id"].as_str().map(str::len),
        Some(36),
        "{now}"
    );
    assert!(
        entries[asked..]
            .iter()
            .any(|one| one["kind"] == "assistant" && one["text"] == "Done: second thing"),
        "{now}"
    );
    tokio::time::timeout(Duration::from_secs(20), server.stop())
        .await
        .unwrap();
}

// ------------------------------------------------------------------------------------------------ #195: dense looks

#[test]
fn a_dense_look_takes_two_frames_a_second_at_most_and_says_where_to_go_on() {
    use edit_server::mcp::tools::look::{dense_times, DENSE_MOST};
    let (times, next) = dense_times(10.0, 100.0, 0.25);
    assert_eq!(times.len(), DENSE_MOST);
    assert_eq!(times[0], 10.0);
    assert_eq!(times[1], 10.5, "never closer than two a second");
    assert_eq!(next, Some(34.0));
    let (times, next) = dense_times(0.0, 4.0, 1.0);
    assert_eq!(times, vec![0.0, 1.0, 2.0, 3.0, 4.0]);
    assert_eq!(next, None);
    // The tool says how: every_s and fps beside count, and the agent is told to look densely before sign-off.
    let sheet = edit_server::mcp::registry::declared()
        .iter()
        .find(|tool| tool["name"] == "contact_sheet")
        .unwrap();
    assert!(sheet["inputSchema"]["properties"]["every_s"].is_object());
    assert!(sheet["inputSchema"]["properties"]["fps"].is_object());
    assert!(sheet["description"]
        .as_str()
        .unwrap()
        .contains("watermarks"));
    assert!(edit_server::agent::instructions::VIDEO_INSTRUCTIONS.contains("two frames a second"));
}

// ------------------------------------------------------------------------------------------------ #161

fn ffmpeg(args: &[&str]) -> bool {
    std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y"])
        .args(args)
        .status()
        .is_ok_and(|status| status.success())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_soft_upscaled_source_is_capped_near_fill_and_the_audit_says_so() {
    if common::ffmpeg().is_none() {
        eprintln!("skipped: no ffmpeg here");
        return;
    }
    let (home, client) = open();
    let sharp = home.path().join("sharp.mp4");
    let soft = home.path().join("soft.mp4");
    assert!(ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=1920x1080:d=2:r=30",
        "-pix_fmt",
        "yuv420p",
        &sharp.to_string_lossy()
    ]));
    assert!(ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=854x480:d=2:r=30",
        "-vf",
        "scale=1920:1080:flags=bicubic",
        "-pix_fmt",
        "yuv420p",
        &soft.to_string_lossy(),
    ]));
    let media = |id: &str, path: &Path| -> edit_core::Media {
        serde_json::from_value(json!({
            "id": id, "name": path.file_name().unwrap().to_string_lossy(), "path": path.to_string_lossy(), "kind": "video",
            "duration": 2.0, "width": 1920, "height": 1080, "fps": 30.0
        }))
        .unwrap()
    };
    let (sharp_media, soft_media) = (media("m1", &sharp), media("m2", &soft));
    let measured = tokio::task::spawn_blocking({
        let (sharp_media, soft_media) = (sharp_media.clone(), soft_media.clone());
        move || {
            (
                edit_server::sharpness::measure(&sharp_media),
                edit_server::sharpness::measure(&soft_media),
            )
        }
    })
    .await
    .unwrap();
    assert_eq!(
        measured.0,
        Some(1.0),
        "a sharp 1080p source is as sharp as it says"
    );
    let soft_share = measured.1.unwrap();
    // 480p's picture in a 1080p file: about where it came from (FFmpeg's bicubic leaves a little past it).
    assert!((0.33..=0.6).contains(&soft_share), "{soft_share}");

    let id = client.new_project("Zooms").await;
    client
        .app
        .store
        .update(&id, "test", |project| {
            project.tracks = serde_json::from_value(json!([{ "id": "v1", "kind": "video" }])).unwrap();
            project.media = vec![sharp_media.clone(), soft_media.clone()];
            project.clips = serde_json::from_value(json!([
                { "id": "c1", "track": "v1", "start": 0, "duration": 60, "type": "video", "media": "m1", "source_in": 0.0 },
                { "id": "c2", "track": "v1", "start": 60, "duration": 60, "type": "video", "media": "m2", "source_in": 0.0 }
            ]))
            .unwrap();
            Ok(())
        })
        .unwrap();
    let live = client.app.store.get(&id).unwrap();
    edit_server::sharpness::ensure(&client.app, &live.project).await;
    assert_eq!(
        edit_server::sharpness::share_of(&soft_media),
        Some(soft_share),
        "measured once and kept"
    );
    assert!(client
        .app
        .store
        .cache_dir()
        .join("sharpness.json")
        .is_file());

    // A plan zooming both to 1.6×: the sharp 1080p source holds it, the soft one is brought back near fill.
    let plan = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "apply_edit_plan", "arguments": {
        "base_rev": live.rev,
        "operations": [{ "op": "update", "select": { "ids": ["c1", "c2"] }, "patch": { "transform": { "scale": 1.6 } } }]
    } } });
    let answer = client
        .post(&format!("/mcp?project={id}&by=edit"), plan)
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let said = answer.json()["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(said.contains("zoom_capped"), "{said}");
    assert!(said.contains("a soft source"), "{said}");
    let after = client.app.store.get(&id).unwrap();
    let scale = |clip: &str| match &after.project.clip(clip).unwrap().content {
        edit_core::ClipContent::Video { transform, .. } => f64::from(transform.scale),
        _ => 0.0,
    };
    assert!((scale("c1") - 1.6).abs() < 1e-3, "{}", scale("c1"));
    assert!(scale("c2") <= 1.06 + 1e-3, "{}", scale("c2"));

    // A zoom past it made by hand: the audit flags the soft source by its real size.
    client
        .app
        .store
        .update(&id, "test", |project| {
            for clip in &mut project.clips {
                if let edit_core::ClipContent::Video { transform, .. } = &mut clip.content {
                    transform.scale = 1.3;
                }
            }
            Ok(())
        })
        .unwrap();
    // Keep both files and the GPU alive until the audit's readers have finished.
    let audit = edit_server::checks::wait_for_readings(
        &client.app,
        &client.app.store.get(&id).unwrap(),
        PATIENCE,
        edit_server::checks::is_pending,
    )
    .await
    .unwrap();
    assert!(!edit_server::checks::is_pending(&audit), "{audit}");
    let flagged: Vec<&Value> = audit["issues"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|one| one["kind"] == "zoom_past_source")
        .collect();
    assert_eq!(flagged.len(), 1, "{audit}");
    assert_eq!(flagged[0]["media"], "m2");
    assert!(
        flagged[0]["effective"]["height"].as_u64().unwrap() < 864,
        "{}",
        flagged[0]
    );
    assert!(
        flagged[0]["fix"]
            .as_str()
            .unwrap()
            .starts_with("a soft source"),
        "{}",
        flagged[0]
    );
}

// ------------------------------------------------------------------------------------------------ remote

#[test]
fn remote_runs_without_the_bun_server() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/remote.ts");
    let text = std::fs::read_to_string(&script).unwrap();
    for line in text.lines().filter(|line| line.starts_with("import ")) {
        assert!(line.contains("\"node:"), "only Node's own modules: {line}");
        assert!(!line.contains("apps/server"), "{line}");
    }
    let bun = std::process::Command::new("bun")
        .arg(&script)
        .arg("--help")
        .output();
    match bun {
        Ok(output) => {
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let said = String::from_utf8_lossy(&output.stdout);
            assert!(said.contains("devices"), "{said}");
            assert!(said.contains("Nothing of apps/server"), "{said}");
        }
        Err(_) => eprintln!("bun isn't here: only the imports were checked"),
    }
    assert!(edit_server::commands::COMMANDS.contains(&"remote"));
    assert!(edit_server::remote_cli::HELP.contains("live-logs"));
}

// ------------------------------------------------------------------------------------------------ finish_edit

/// finish_edit puts one-sided speech in both ears, mutes the house words heard and stars the ones on screen, says so,
/// and does nothing the second time.
#[tokio::test]
async fn finish_edit_routes_one_sided_speech_and_does_the_house_words() {
    if common::ffmpeg().is_none() {
        eprintln!("skipped: no ffmpeg here");
        return;
    }
    let (home, client) = open();
    let call = home.path().join("call.wav");
    assert!(ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "aevalsrc='0.3*sin(2*PI*440*t)|0':s=48000:d=8",
        &call.to_string_lossy(),
    ]));
    let words = client.app.media.paths(&call.to_string_lossy()).transcript;
    std::fs::create_dir_all(words.parent().unwrap()).unwrap();
    std::fs::write(
        &words,
        json!({ "model": "scribe_v2", "language": "eng", "speakers": {}, "roles": {}, "colors": {}, "words": [
            { "text": "Stop", "start": 1.0, "end": 1.3, "speaker": "speaker_0" },
            { "text": "fucking", "start": 1.35, "end": 1.7, "speaker": "speaker_0" },
            { "text": "moving.", "start": 1.75, "end": 2.0, "speaker": "speaker_0" }
        ] })
        .to_string(),
    )
    .unwrap();
    let id = client.new_project("Ears").await;
    client
        .app
        .store
        .update(&id, "test", |project| {
            project.tracks =
                serde_json::from_value(json!([{ "id": "v1", "kind": "video" }, { "id": "a1", "kind": "audio" }]))
                    .unwrap();
            project.media = serde_json::from_value(json!([
                { "id": "m", "name": "call.wav", "path": call.to_string_lossy(), "kind": "audio", "duration": 8.0, "has_audio": true }
            ]))
            .unwrap();
            project.clips = serde_json::from_value(json!([
                { "id": "a", "type": "audio", "track": "a1", "start": 0, "duration": 240, "media": "m", "source_in": 0.0 },
                { "id": "c", "type": "text", "track": "v1", "start": 0, "duration": 60, "text": "Drug deal gone wrong" }
            ]))
            .unwrap();
            Ok(())
        })
        .unwrap();
    let finish = || async {
        let asked = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "finish_edit", "arguments": {} } });
        let answer = client
            .post(&format!("/mcp?project={id}&by=edit"), asked)
            .await
            .json();
        serde_json::from_str::<Value>(answer["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap()
    };
    let first = finish().await;
    assert_eq!(first["stereo_clips_fixed"], 1, "{first}");
    assert_eq!(
        first["house_words"]["line"],
        "Muted 1 house word in the footage's sound, and starred 1 on screen."
    );
    let live = client.app.store.get(&id).unwrap();
    assert_eq!(first["rev"], live.rev);
    let project = serde_json::to_value(&*live.project).unwrap();
    assert_eq!(project["clips"][0]["channel"], "left");
    assert_eq!(project["clips"][0]["mutes"].as_array().unwrap().len(), 1);
    assert_eq!(project["clips"][1]["text"], "D*** deal gone wrong");
    let again = finish().await;
    assert_eq!(
        (
            &again["stereo_clips_fixed"],
            &again["house_words"],
            &again["rev"]
        ),
        (&json!(0), &Value::Null, &first["rev"])
    );
}

/// A quiet recording with a crack and its ringing at each of `shots` (seconds), as 32 kHz mono WAV.
fn shooting(seconds: u32, shots: &[f64]) -> Vec<u8> {
    let rate = 32_000_u32;
    let mut seed = 77_u32;
    let mut noise = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        f64::from(seed) / f64::from(u32::MAX) * 2.0 - 1.0
    };
    let length = seconds * rate;
    let mut out = Vec::new();
    out.extend(b"RIFF");
    out.extend((36 + length * 2).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16_u32.to_le_bytes());
    out.extend([1, 0, 1, 0]);
    out.extend(rate.to_le_bytes());
    out.extend((rate * 2).to_le_bytes());
    out.extend([2, 0, 16, 0]);
    out.extend(b"data");
    out.extend((length * 2).to_le_bytes());
    for at in 0..length {
        let time = f64::from(at) / f64::from(rate);
        let ringing: f64 = shots
            .iter()
            .filter(|shot| (0.0..0.5).contains(&(time - **shot)))
            .map(|shot| (-(time - shot) / 0.06).exp())
            .sum();
        let sample = (noise() * (0.003 + 0.9 * ringing)).clamp(-1.0, 1.0);
        #[allow(clippy::cast_possible_truncation)]
        out.extend(((sample * 32_000.0) as i16).to_le_bytes());
    }
    out
}

/// finish_edit lowers the gunfire it hears, once; lower_gunfire keep brings a shot back and it stays; and the files of
/// the edit are untouched.
#[tokio::test]
async fn finish_edit_lowers_gunfire_and_leaves_what_is_kept_loud() {
    if common::ffmpeg().is_none() {
        eprintln!("skipped: no ffmpeg here");
        return;
    }
    let (home, client) = open();
    let bodycam = home.path().join("bodycam.wav");
    let sound = shooting(20, &[5.0, 5.3, 5.6, 9.0, 9.4, 9.8]);
    std::fs::write(&bodycam, &sound).unwrap();
    let id = client.new_project("Standoff").await;
    client
        .app
        .store
        .update(&id, "test", |project| {
            project.tracks =
                serde_json::from_value(json!([{ "id": "v1", "kind": "video" }, { "id": "a1", "kind": "audio" }]))
                    .unwrap();
            project.media = serde_json::from_value(json!([
                { "id": "m", "name": "bodycam.wav", "path": bodycam.to_string_lossy(), "kind": "audio", "duration": 20.0, "has_audio": true }
            ]))
            .unwrap();
            project.clips = serde_json::from_value(json!([
                { "id": "a", "type": "audio", "track": "a1", "start": 0, "duration": 450, "media": "m", "source_in": 4.0, "channel": "both" }
            ]))
            .unwrap();
            Ok(())
        })
        .unwrap();
    let call = |name: &'static str, arguments: Value| {
        let (client, id) = (&client, &id);
        async move {
            let asked = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": arguments } });
            let answer = client
                .post(&format!("/mcp?project={id}&by=edit"), asked)
                .await
                .json();
            serde_json::from_str::<Value>(answer["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap_or_else(|_| panic!("{answer}"))
        }
    };
    let lowered = || {
        let live = client.app.store.get(&id).unwrap();
        serde_json::to_value(&*live.project).unwrap()["clips"][0]["lowered"].clone()
    };
    let first = call("finish_edit", json!({})).await;
    assert_eq!(
        first["gunfire"]["line"], "Lowered 6 gunshots in the footage's sound.",
        "{first}"
    );
    let stretches = lowered();
    assert_eq!(stretches.as_array().unwrap().len(), 2, "{stretches}");
    let (from, to) = (
        stretches[0]["from"].as_f64().unwrap(),
        stretches[0]["to"].as_f64().unwrap(),
    );
    assert!((from - 4.997).abs() < 0.005, "{stretches}");
    assert!((5.8..6.2).contains(&to), "{stretches}");
    assert_eq!(stretches[0]["db"], -30.0);
    let again = call("finish_edit", json!({})).await;
    assert_eq!(
        (&again["gunfire"], &again["rev"]),
        (&Value::Null, &first["rev"])
    );

    // The last three, 5 s into the timeline, as loud as they were: later passes leave them.
    let kept = call(
        "lower_gunfire",
        json!({ "start": 4.5, "end": 6.0, "keep": true }),
    )
    .await;
    assert_eq!(kept["kept_loud"].as_array().unwrap().len(), 1, "{kept}");
    assert_eq!(lowered().as_array().unwrap().len(), 1);
    let after = call("finish_edit", json!({})).await;
    assert_eq!(after["gunfire"], Value::Null);
    assert_eq!(lowered().as_array().unwrap().len(), 1);
    // And pointed at, they're lowered again, by as much as asked.
    let down = call(
        "lower_gunfire",
        json!({ "start": 4.5, "end": 6.0, "db": -18 }),
    )
    .await;
    assert_eq!(down["lowered"][0]["shots"], 3, "{down}");
    assert_eq!(lowered()[1]["db"], -18.0);
    assert_eq!(std::fs::read(&bodycam).unwrap(), sound);
}

/// An agent's turn that changed the edit ends with the house words done and one line said of it; one that changed
/// nothing is left alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turn_that_changed_the_edit_ends_with_its_house_words_starred() {
    if !python() {
        return;
    }
    let home = Home::new();
    let (server, client) = agent_server(&home, |_| {}).await;
    let id = client.new_project("Turn").await;
    let add = |text: &'static str| {
        client
            .app
            .store
            .update(&id, "agent", move |project| {
                let track = project.tracks.first().unwrap().id.clone();
                project.clips = vec![serde_json::from_value(
                    json!({ "id": "c", "type": "text", "track": track, "start": 0, "duration": 60, "text": text }),
                )
                .unwrap()];
                Ok(())
            })
            .unwrap();
    };
    let chat_path = format!("/api/projects/{id}/agent");
    let ask = |text: &'static str| client.post(&chat_path, json!({ "text": text }));
    let notes = |chat: &Value| {
        let entries = chat["entries"].as_array().unwrap();
        entries.iter().filter(|one| one["kind"] == "note").count()
    };
    // The edit already wrong, and a turn that changes nothing: not this turn's to fix.
    add("Drug deal");
    ask("look").await;
    until(&client, &id, "the first turn ended", ended).await;
    ask("write a caption [slow 1.5]").await;
    until(&client, &id, "the turn started", |chat| {
        chat["running"] == true
    })
    .await;
    assert_eq!(notes(&chat(&client, &id).await), 0);
    add("Drug deal gone wrong");
    let now = until(&client, &id, "Edit's line", |chat| notes(chat) == 1).await;
    assert!(
        now.to_string().contains("Starred 1 house word on screen."),
        "{now}"
    );
    let live = client.app.store.get(&id).unwrap();
    let clip = serde_json::to_value(&live.project.clips[0]).unwrap();
    assert_eq!(clip["text"], "D*** deal gone wrong");
    tokio::time::timeout(Duration::from_secs(20), server.stop())
        .await
        .unwrap();
}
