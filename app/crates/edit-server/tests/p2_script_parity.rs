//! Script mode's remaining routes on the Rust server, field for field with script/routes.ts, and issues #200–#202:
//! three imports run at once and a fourth waits its turn and starts by itself (#200); a Trello card's links pasted
//! beside the same Drive folder or YouTube video are read once and the dropped said (#201); `edit jobs cancel
//! script:<id>` and the script's Stop end the import's work, mark the script stopped, never start its build, and
//! nothing carries it on after a restart (#202). The relay (Drive through Google's gateway, Trello, Script mode's
//! Convex and R2) is a mock in this process, whose Drive downloads are held open until a test lets them go, and every
//! Edit runs on a temporary home: no real relay, Drive, YouTube or Claude is ever asked.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice
)]

mod common;

use std::collections::{HashMap, HashSet};
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{Path, RawQuery, State};
use axum::http::{header, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post, put};
use axum::{Json, Router};
use common::{Client, Home, HOST};
use edit_server::cloud::SCRIPT_KEYS;
use edit_server::script::imports::FirstBuild;
use serde_json::{json, Value};

/// What a test waits for at most.
const PATIENCE: Duration = Duration::from_secs(60);

/// Process-wide settings (the share's preview wait) are changed by one test at a time.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// ── The mock relay ──

#[derive(Default)]
struct World {
    base: String,
    /// Drive files' names, by id.
    names: HashMap<String, String>,
    /// Drive folders' files, by folder id: (id, name).
    folders: HashMap<String, Vec<(String, String)>>,
    /// Drive files' bytes (none: bytes no player reads).
    bytes: HashMap<String, Vec<u8>>,
    /// Drive downloads held open until let go.
    held: HashSet<String>,
    /// Drive downloads Google turns away for now (a 503), until taken off.
    failing: HashSet<String>,
    /// Each Drive download asked for, in order.
    asked: Vec<String>,
    /// Script mode's R2.
    objects: HashMap<String, Vec<u8>>,
    review_keys: Vec<String>,
    /// Each `reviews:`/`scripts:` call: its path and args.
    calls: Vec<(String, Value)>,
    /// Notes on Repack's review, as `reviews:changes` sends them.
    notes: Vec<Value>,
    version: i64,
    approved: Option<Value>,
    /// Trello cards, by id.
    cards: HashMap<String, Value>,
}

type Shared = Arc<StdMutex<World>>;

fn decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'%' if at + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[at + 1..at + 3]).unwrap_or("00");
                out.push(u8::from_str_radix(hex, 16).unwrap_or(b'?'));
                at += 3;
            }
            b'+' => {
                out.push(b' ');
                at += 1;
            }
            byte => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Google's Drive API through the relay's gateway: a folder's listing, a file's name, its bytes (held while asked).
async fn google(
    State(world): State<Shared>,
    Path(rest): Path<String>,
    RawQuery(query): RawQuery,
) -> Response {
    let query = decoded(&query.unwrap_or_default());
    let files = "www.googleapis.com/drive/v3/files";
    if rest == files {
        let folder = query.split('\'').nth(1).unwrap_or_default().to_owned();
        let world = world.lock().unwrap();
        let listed: Vec<Value> = world
            .folders
            .get(&folder)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|(id, name)| json!({"id": id, "name": name, "mimeType": "video/mp4", "size": "100"}))
            .collect();
        return Json(json!({ "files": listed })).into_response();
    }
    let Some(id) = rest.strip_prefix(&format!("{files}/")) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let id = id.to_owned();
    if query.contains("alt=media") {
        world.lock().unwrap().asked.push(id.clone());
        if world.lock().unwrap().failing.contains(&id) {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": { "message": "Backend Error" } })),
            )
                .into_response();
        }
        loop {
            if !world.lock().unwrap().held.contains(&id) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let bytes = world
            .lock()
            .unwrap()
            .bytes
            .get(&id)
            .cloned()
            .unwrap_or_else(|| b"not a video at all".to_vec());
        return bytes.into_response();
    }
    let world = world.lock().unwrap();
    // Folder entries also answer the downloader's metadata request. Use
    // the actual bytes so the size check covers the complete download.
    if let Some(bytes) = world.bytes.get(&id) {
        let name = world.names.get(&id).or_else(|| {
            world
                .folders
                .values()
                .flatten()
                .find(|(file, _)| file == &id)
                .map(|(_, name)| name)
        });
        return Json(json!({"name": name, "size": bytes.len().to_string(), "version": "1"}))
            .into_response();
    }
    match world.names.get(&id) {
        Some(name) => Json(json!({ "name": name })).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": { "message": "File not found" } })),
        )
            .into_response(),
    }
}

async fn trello_card(State(world): State<Shared>, RawQuery(query): RawQuery) -> Response {
    let query = decoded(&query.unwrap_or_default());
    let card = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("card="))
        .unwrap_or_default()
        .to_owned();
    match world.lock().unwrap().cards.get(&card) {
        Some(found) => Json(found.clone()).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "That card isn't on Trello." })),
        )
            .into_response(),
    }
}

async fn r2(
    State(world): State<Shared>,
    Path(route): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let mut world = world.lock().unwrap();
    let key = body["key"].as_str().unwrap_or_default().to_owned();
    let base = world.base.clone();
    let answer = match route.as_str() {
        "url" => json!({ "url": format!("{base}/r2/{key}") }),
        "head" => match world.objects.get(&key) {
            Some(bytes) => json!({ "exists": true, "size": bytes.len() }),
            None => json!({ "exists": false }),
        },
        "list" => {
            let prefix = body["prefix"].as_str().unwrap_or_default();
            let objects: Vec<Value> = world
                .objects
                .iter()
                .filter(|(key, _)| key.starts_with(prefix))
                .map(|(key, bytes)| json!({ "key": key, "size": bytes.len() }))
                .collect();
            json!({ "objects": objects })
        }
        "delete" => {
            for key in body["keys"].as_array().into_iter().flatten() {
                world.objects.remove(key.as_str().unwrap_or_default());
            }
            json!({ "ok": true })
        }
        _ => json!({}),
    };
    Json(answer).into_response()
}

async fn object_put(
    State(world): State<Shared>,
    Path(key): Path<String>,
    bytes: Bytes,
) -> Response {
    world.lock().unwrap().objects.insert(key, bytes.to_vec());
    "".into_response()
}

async fn object_get(State(world): State<Shared>, Path(key): Path<String>) -> Response {
    match world.lock().unwrap().objects.get(&key) {
        Some(bytes) => bytes.clone().into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn success(value: Value) -> Response {
    Json(json!({ "status": "success", "value": value })).into_response()
}

/// Script mode's Convex: Repack's `reviews:*` (one review per test), and nothing synced (`scripts:*`).
async fn scripts_convex(State(world): State<Shared>, Json(body): Json<Value>) -> Response {
    let mut world = world.lock().unwrap();
    let path = body["path"].as_str().unwrap_or_default().to_owned();
    let args = body["args"].clone();
    world.calls.push((path.clone(), args.clone()));
    let now = 1_765_000_000_000_i64 + world.calls.len() as i64;
    let value = match path.as_str() {
        "edit:listLibrary" => json!([]),
        "edit:saveLibraryVersion" => json!({ "n": 1 }),
        "reviews:publish" => {
            world.version += 1;
            json!({ "reviewId": "review1", "url": "https://feedback.example.com/r/review1", "token": "t", "version": world.version })
        }
        "reviews:open" => {
            json!([{ "reviewId": "review1", "sourceId": args["sourceId"], "approved": world.approved }])
        }
        "reviews:changes" => {
            let since = args["cursor"].as_i64().unwrap_or(0);
            let notes: Vec<Value> = world
                .notes
                .iter()
                .filter(|note| note["updatedAt"].as_i64().unwrap_or(0) > since)
                .cloned()
                .collect();
            let cursor = world
                .notes
                .iter()
                .map(|note| note["updatedAt"].as_i64().unwrap_or(0))
                .max()
                .unwrap_or(since)
                .max(since);
            json!({ "notes": notes, "cursor": cursor, "more": false })
        }
        "reviews:note" => {
            let id = format!("note{}", world.notes.len() + 1);
            let note = json!({ "_id": id, "reviewId": args["reviewId"], "version": args["version"], "text": args["text"], "author": args["author"], "anchor": args["anchor"], "status": "open", "createdAt": now, "updatedAt": now, "fromApp": true });
            world.notes.push(note);
            json!({ "noteId": id })
        }
        "reviews:reply" => {
            let id = format!("note{}", world.notes.len() + 1);
            let reply = json!({ "_id": id, "reviewId": "review1", "parentId": args["noteId"], "text": args["text"], "author": args["author"], "status": "open", "createdAt": now, "updatedAt": now });
            world.notes.push(reply);
            json!({ "noteId": id })
        }
        "reviews:check" => {
            for note in &mut world.notes {
                if note["_id"] == args["noteId"] {
                    note["status"] = json!(if args["verdict"] == "confirmed" {
                        "done"
                    } else {
                        "open"
                    });
                    note["confirmed"] = json!({ "by": args["author"] });
                    note["updatedAt"] = json!(now);
                }
            }
            json!({ "ok": true })
        }
        "reviews:deleteNote" => {
            for note in &mut world.notes {
                if note["_id"] == args["noteId"] {
                    note["deleted"] = json!(true);
                    note["updatedAt"] = json!(now);
                }
            }
            json!({ "ok": true })
        }
        "reviews:approve" => {
            let approved = json!({ "version": args["version"], "by": args["by"], "at": now });
            world.approved = Some(approved.clone());
            json!({ "approved": approved })
        }
        "reviews:unapprove" => {
            world.approved = None;
            json!({ "ok": true })
        }
        "reviews:compress" => {
            let removed: Vec<i64> = (2..=world.version).collect();
            world.version = 1;
            json!({ "removed": removed })
        }
        "reviews:remove" => {
            json!({ "removed": true, "keys": world.review_keys, "notes": world.notes.len() })
        }
        _ => Value::Null,
    };
    success(value)
}

async fn mock() -> (String, Shared) {
    let world: Shared = Arc::default();
    let router = Router::new()
        .route("/v1/google/{*rest}", any(google))
        .route("/v1/trello/card", get(trello_card))
        .route("/v1/cloud/scripts/r2/{*route}", post(r2))
        .route("/v1/cloud/scripts/convex", post(scripts_convex))
        .route(
            "/v1/cloud/convex",
            post(
                |State(world): State<Shared>, Json(body): Json<Value>| async move {
                    match body["path"].as_str() {
                        Some("edit:listLibrary" | "edit:saveLibraryVersion") => {
                            scripts_convex(State(world), Json(body)).await
                        }
                        _ => StatusCode::NOT_FOUND.into_response(),
                    }
                },
            ),
        )
        .route("/r2/{*key}", put(object_put).get(object_get))
        .with_state(Arc::clone(&world));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    world.lock().unwrap().base = base.clone();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (base, world)
}

/// A stand-in yt-dlp at `<home>/bin/yt-dlp` that answers nothing: no test ever reaches YouTube.
fn no_youtube(home: &Home) {
    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let path = bin.join("yt-dlp");
    common::program::test_program(
        &path,
        "#!/bin/sh\necho 'ERROR: [youtube] Video unavailable' >&2\nexit 1\n",
    );
}

/// An Edit on `home`, signed in and asking the mock.
fn open(home: &Home, base: &str) -> Client {
    no_youtube(home);
    let client = Client::open(home);
    client.app.accounts.configure(|settings| {
        settings.url = base.to_owned();
        settings.relay_token = Some("test-token".to_owned());
        settings.open_browser = false;
        settings.desktop_notices = false;
    });
    client.app.relay.set_url(base);
    client
        .app
        .relay
        .set_unchecked_wait(Duration::from_millis(0));
    client
}

// ── Helpers ──

async fn until(what: &str, mut check: impl FnMut() -> bool) {
    let began = Instant::now();
    while !check() {
        assert!(began.elapsed() < PATIENCE, "never happened: {what}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

fn data_of(client: &Client) -> PathBuf {
    client.app.store.home().join("script")
}

fn script_dir(client: &Client, id: &str) -> PathBuf {
    data_of(client).join("scripts").join(id)
}

fn read_json(path: &FsPath) -> Value {
    let text =
        std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(&text).unwrap()
}

fn on_disk(client: &Client, id: &str) -> Value {
    read_json(&script_dir(client, id).join("script.json"))
}

fn error_of(answer: &common::Answer) -> String {
    answer.json()["error"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// A ready footage script, written where Script mode keeps it.
fn put_script(client: &Client, id: &str, extra: Value) -> PathBuf {
    let mut script = json!({
        "id": id,
        "title": "Interview with Jane",
        "sourceKind": "youtube",
        "sourceUrl": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        "originalPath": "",
        "status": "ready",
        "progress": 100,
        "error": null,
        "durationMs": 10000,
        "words": [
            { "id": "w00000", "text": "so", "startMs": 0, "endMs": 400, "speaker": "speaker_0" },
            { "id": "w00001", "text": "I", "startMs": 400, "endMs": 600, "speaker": "speaker_1" },
            { "id": "w00002", "text": "went", "startMs": 600, "endMs": 900, "speaker": "speaker_0" }
        ],
        "clips": [{ "id": "c1", "startMs": 0, "endMs": 10000 }],
        "overview": [],
        "parts": [],
        "notes": [],
        "kind": "interrogation",
        "revision": 1,
        "createdAt": 1_700_000_000_000_u64,
        "updatedAt": 1_700_000_000_000_u64,
    });
    for (key, value) in extra.as_object().cloned().unwrap_or_default() {
        script[key] = value;
    }
    let dir = script_dir(client, id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("script.json"),
        serde_json::to_string_pretty(&script).unwrap(),
    )
    .unwrap();
    dir
}

/// A Drive file the mock serves (held open until let go when `held`).
fn drive_file(world: &Shared, id: &str, name: &str, held: bool) {
    let mut world = world.lock().unwrap();
    world.names.insert(id.to_owned(), name.to_owned());
    if held {
        world.held.insert(id.to_owned());
    }
}

fn let_go(world: &Shared, id: &str) {
    world.lock().unwrap().held.remove(id);
}

fn asked(world: &Shared, id: &str) -> bool {
    world.lock().unwrap().asked.iter().any(|one| one == id)
}

async fn from_drive(client: &Client, file: &str, extra: Value) -> Value {
    let mut body = json!({ "url": format!("https://drive.google.com/file/d/{file}/view?usp=sharing"), "title": format!("Case {file}") });
    for (key, value) in extra.as_object().cloned().unwrap_or_default() {
        body[key] = value;
    }
    let made = client.post("/api/script/scripts/drive", body).await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.text());
    made.json()
}

async fn job_row(client: &Client, key: &str) -> Option<Value> {
    let listed = client.get("/api/host/jobs").await.json();
    listed["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["key"] == key)
        .cloned()
}

fn media_tools() -> bool {
    common::ffmpeg().is_some()
}

/// A short test video (picture and sound), made by FFmpeg.
fn test_video(dir: &FsPath, name: &str) -> PathBuf {
    let path = dir.join(name);
    let made = std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x240:rate=15",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440",
            "-t",
            "2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(made.success());
    path
}

// ── #200: a fourth import waits its turn ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fourth_import_waits_its_turn_and_starts_when_a_slot_frees() {
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    for file in [
        "1FileAaaaaaaaaaa1",
        "1FileBbbbbbbbbbb2",
        "1FileCcccccccccc3",
        "1FileDddddddddddd4",
        "1FileEeeeeeeeeeee5",
    ] {
        drive_file(&world, file, &format!("{file}.mp4"), true);
    }
    let first = from_drive(&client, "1FileAaaaaaaaaaa1", json!({})).await;
    let second = from_drive(&client, "1FileBbbbbbbbbbb2", json!({})).await;
    let third = from_drive(&client, "1FileCcccccccccc3", json!({})).await;
    for made in [&first, &second, &third] {
        assert_ne!(made["stage"], "queued", "{made}");
        assert!(made.get("queued").is_none(), "{made}");
    }
    // The fourth is made and answered all the same: in line, not refused (#200).
    let fourth = from_drive(
        &client,
        "1FileDddddddddddd4",
        json!({ "build": "Write it" }),
    )
    .await;
    assert_eq!(fourth["queued"], true, "{fourth}");
    assert_eq!(fourth["stage"], "queued");
    assert_eq!(fourth["place"], 1);
    assert_eq!(fourth["importStatus"], "processing");
    let fourth_id = fourth["id"].as_str().unwrap().to_owned();
    let fifth = from_drive(&client, "1FileEeeeeeeeeeee5", json!({})).await;
    assert_eq!(fifth["place"], 2);
    let fifth_id = fifth["id"].as_str().unwrap().to_owned();

    until("the three running ask for their footage", || {
        asked(&world, "1FileAaaaaaaaaaa1")
            && asked(&world, "1FileBbbbbbbbbbb2")
            && asked(&world, "1FileCcccccccccc3")
    })
    .await;
    assert!(!asked(&world, "1FileDddddddddddd4"));
    assert_eq!(client.app.script.imports.running_count(), 3);

    // The page and Home follow them honestly: running ones, then those in line with their place.
    let progress = client.get("/api/script/progress").await.json();
    let progress = progress.as_array().unwrap();
    assert_eq!(progress.len(), 5, "{progress:?}");
    let waiting: Vec<&Value> = progress
        .iter()
        .filter(|one| one["queued"] == true)
        .collect();
    assert_eq!(waiting.len(), 2);
    assert_eq!(waiting[0]["id"], fourth_id.as_str());
    assert_eq!(waiting[0]["stage"], "Queued");
    assert!(
        waiting[0]["detail"]
            .as_str()
            .unwrap()
            .contains("1st in line"),
        "{}",
        waiting[0]
    );
    assert!(waiting[1]["detail"]
        .as_str()
        .unwrap()
        .contains("2nd in line"));
    let rows = client.get("/api/script/scripts").await.json();
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == fourth_id.as_str())
        .unwrap()
        .clone();
    assert_eq!(row["status"], "processing");
    assert_eq!(row["stage"], "queued");
    assert_eq!(on_disk(&client, &fourth_id)["stage"], "queued");
    // `edit jobs` lists it, queued.
    let row = job_row(&client, &format!("script:{fourth_id}"))
        .await
        .unwrap();
    assert_eq!(row["state"], "queued", "{row}");
    assert_eq!(row["kind"], "script");

    // One of the three ends (its footage isn't a video): the first in line starts by itself.
    let_go(&world, "1FileAaaaaaaaaaa1");
    until("the fourth starts", || asked(&world, "1FileDddddddddddd4")).await;
    let first_id = first["id"].as_str().unwrap();
    until(
        "an unreadable recording stops instead of retrying the same bytes",
        || on_disk(&client, first_id)["status"] == "error",
    )
    .await;
    assert!(!asked(&world, "1FileEeeeeeeeeeee5"));
    assert_eq!(client.app.script.imports.running_count(), 3);
    assert!(client.app.script.imports.queued(&fifth_id));

    // One is stopped: the next in line starts too.
    let second_id = second["id"].as_str().unwrap();
    let stopped = client
        .post(&format!("/api/script/scripts/{second_id}/stop"), json!({}))
        .await;
    assert_eq!(stopped.status, StatusCode::OK, "{}", stopped.text());
    until("the fifth starts", || asked(&world, "1FileEeeeeeeeeeee5")).await;
    assert!(!client.app.script.imports.queued(&fifth_id));
    for file in [
        "1FileBbbbbbbbbbb2",
        "1FileCcccccccccc3",
        "1FileDddddddddddd4",
        "1FileEeeeeeeeeeee5",
    ] {
        let_go(&world, file);
    }
    until("every import has ended", || {
        client.app.script.imports.running_count() == 0
    })
    .await;
}

// ── #202: stopped, never built, never carried on ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_or_stopping_a_script_stops_its_import_for_good() {
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    for file in [
        "1StopAaaaaaaaaaa1",
        "1StopBbbbbbbbbbb2",
        "1StopCccccccccccc3",
        "1StopDddddddddddd4",
    ] {
        drive_file(&world, file, &format!("{file}.mp4"), true);
    }
    let running = from_drive(&client, "1StopAaaaaaaaaaa1", json!({ "build": "Write it" })).await;
    let running_id = running["id"].as_str().unwrap().to_owned();
    assert_eq!(running["firstBuild"], json!({ "note": "Write it" }));
    let other = from_drive(&client, "1StopBbbbbbbbbbb2", json!({})).await;
    let third = from_drive(&client, "1StopCccccccccccc3", json!({})).await;
    let queued = from_drive(
        &client,
        "1StopDddddddddddd4",
        json!({ "build": "Write it too" }),
    )
    .await;
    let queued_id = queued["id"].as_str().unwrap().to_owned();
    assert_eq!(queued["queued"], true);
    until("the running imports ask for their footage", || {
        asked(&world, "1StopAaaaaaaaaaa1")
    })
    .await;

    // Stopped from the script, while in line: off the line, marked stopped, no build, its row crossed off.
    let stopped = client
        .post(&format!("/api/script/scripts/{queued_id}/stop"), json!({}))
        .await;
    assert_eq!(stopped.status, StatusCode::OK, "{}", stopped.text());
    assert_eq!(
        stopped.json(),
        json!({ "stopped": true, "import": true, "claude": false })
    );
    assert!(!client.app.script.importing(&queued_id));
    let kept = on_disk(&client, &queued_id);
    assert_eq!(kept["status"], "error", "{kept}");
    assert_eq!(kept["error"], "Stopped.");
    assert!(kept["stoppedAt"].as_u64().unwrap() > 0);
    assert!(kept.get("firstBuild").is_none(), "{kept}");
    assert!(job_row(&client, &format!("script:{queued_id}"))
        .await
        .is_none());
    let progress = client.get("/api/script/progress").await.json();
    assert!(!progress
        .as_array()
        .unwrap()
        .iter()
        .any(|one| one["id"] == queued_id.as_str()));
    // Still there: stopping isn't deleting.
    let read = client
        .get(&format!("/api/script/scripts/{queued_id}"))
        .await;
    assert_eq!(read.status, StatusCode::OK);
    assert_eq!(read.json()["status"], "error");

    // `edit jobs cancel script:<id>` while it runs: its work ends at once, the script says it was stopped.
    let row = job_row(&client, &format!("script:{running_id}"))
        .await
        .unwrap();
    assert_eq!(row["state"], "running", "{row}");
    let cancelled = client
        .post(
            "/api/host/jobs/cancel",
            json!({ "key": format!("script:{running_id}") }),
        )
        .await;
    assert_eq!(cancelled.status, StatusCode::OK, "{}", cancelled.text());
    let cancelled = cancelled.json();
    assert_eq!(cancelled["cancelled"], format!("script:{running_id}"));
    assert_eq!(cancelled["ended"], false);
    assert!(
        cancelled["kept"]
            .as_str()
            .unwrap()
            .contains("import stopped"),
        "{cancelled}"
    );
    until("its slot is let go", || {
        !client.app.script.imports.running(&running_id)
    })
    .await;
    let kept = on_disk(&client, &running_id);
    assert_eq!(kept["status"], "error");
    assert_eq!(kept["error"], "Stopped.");
    assert!(kept.get("firstBuild").is_none());
    assert!(job_row(&client, &format!("script:{running_id}"))
        .await
        .is_none());
    // Its footage arriving now changes nothing: the work is gone, and nothing builds.
    let_go(&world, "1StopAaaaaaaaaaa1");
    tokio::time::sleep(Duration::from_millis(400)).await;
    let kept = on_disk(&client, &running_id);
    assert_eq!(kept["status"], "error");
    assert!(!client.app.script.jobs.running(&running_id));
    // Cancelled again: it says it ended.
    let again = client
        .post(
            "/api/host/jobs/cancel",
            json!({ "key": format!("script:{running_id}") }),
        )
        .await;
    assert_eq!(again.json()["ended"], true);
    // A key that names nothing is refused.
    let unknown = client
        .post(
            "/api/host/jobs/cancel",
            json!({ "key": "script:00000000-0000-4000-8000-000000000000" }),
        )
        .await;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST);

    // The rest end; then Edit restarts (`edit stop` / `edit start`).
    for file in ["1StopBbbbbbbbbbb2", "1StopCccccccccccc3"] {
        let_go(&world, file);
    }
    until("every import has ended", || {
        client.app.script.imports.running_count() == 0
    })
    .await;
    // An import a restart cut off before it had a row (an older build's): carried on, unlike the stopped ones.
    drive_file(&world, "1CutAaaaaaaaaaaa1", "cut.mp4", true);
    let cut = "1a2b3c4d-0000-4000-8000-00000000c0de";
    put_script(
        &client,
        cut,
        json!({ "sourceKind": "drive", "sourceUrl": "https://drive.google.com/file/d/1CutAaaaaaaaaaaa1/view", "status": "processing", "words": [], "clips": [] }),
    );
    let (other_id, third_id) = (
        other["id"].as_str().unwrap().to_owned(),
        third["id"].as_str().unwrap().to_owned(),
    );
    drop(client);
    let restarted = open(&home, &base);
    let data = data_of(&restarted);
    edit_server::script::imports::adopt_cut(&restarted.app, &data);
    restarted
        .app
        .jobs
        .resume(edit_server::script::imports::resumers(&restarted.app))
        .await;
    until("the cut import carries on", || {
        asked(&world, "1CutAaaaaaaaaaaa1")
    })
    .await;
    for id in [&running_id, &queued_id] {
        assert!(!restarted.app.script.importing(id), "{id} came back");
        let kept = on_disk(&restarted, id);
        assert_eq!(kept["status"], "error", "{kept}");
        assert_eq!(kept["error"], "Stopped.");
        assert!(edit_server::script::imports::carry_on(&restarted.app, id).is_err());
    }
    // Those that only failed keep their own rows, tried again when due; not stopped.
    for id in [&other_id, &third_id] {
        assert!(on_disk(&restarted, id).get("stoppedAt").is_none());
    }
    // Retry on a stopped script starts it again from what it kept.
    drive_file(&world, "1StopDddddddddddd4", "again.mp4", true);
    world.lock().unwrap().asked.clear();
    let retried = restarted
        .post(
            &format!("/api/script/scripts/{queued_id}/resume"),
            json!({ "kind": "retry" }),
        )
        .await;
    assert_eq!(retried.status, StatusCode::OK, "{}", retried.text());
    assert_eq!(retried.json()["importStatus"], "processing");
    assert!(on_disk(&restarted, &queued_id).get("stoppedAt").is_none());
    until("the retried import asks for its footage", || {
        asked(&world, "1StopDddddddddddd4")
    })
    .await;
    let busy = restarted
        .post(
            &format!("/api/script/scripts/{queued_id}/resume"),
            json!({ "kind": "retry" }),
        )
        .await;
    assert_eq!(busy.status, StatusCode::BAD_REQUEST);
    assert_eq!(error_of(&busy), "This import is already running.");
    let stop = restarted
        .post(&format!("/api/script/scripts/{queued_id}/stop"), json!({}))
        .await;
    assert_eq!(stop.json()["import"], true);
    let_go(&world, "1StopDddddddddddd4");
    let_go(&world, "1CutAaaaaaaaaaaa1");
    until("every import has ended", || {
        restarted.app.script.imports.running_count() == 0
    })
    .await;
}

// ── A script's first build, once its import is ready ──

/// A stand-in `claude` that fails at once: a first build started here never reaches a real one.
fn no_claude(client: &Client, home: &Home) {
    let path = home.path().join("no-claude");
    common::program::test_program(&path, "#!/bin/sh\necho 'no Claude in tests' >&2\nexit 1\n");
    client.app.agent.use_claude(Some(path));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn style_learning_resumes_after_youtube_temporarily_fails() {
    use edit_server::script::{scripting::Message, style_learn};
    use edit_server::transcribe::{Transcript, Word};

    let _serial = SERIAL.lock().await;
    let home = Home::new();
    let (relay, world) = mock().await;
    let client = open(&home, &relay);
    let id = "a7a0b000-0000-4000-8000-000000000008";
    let reference = "dQw4w9WgXcQ";
    put_script(&client, id, json!({ "channel": "bodycam" }));
    let ytdlp = home.path().join("bin/yt-dlp");
    std::fs::write(
        ytdlp,
        r#"#!/bin/sh
marker="${0%/*}/first-attempt"
if [ ! -f "$marker" ]; then
    touch "$marker"
    echo 'ERROR: Temporary failure in name resolution' >&2
    exit 1
fi
echo '{"title":"Recovered reference","duration":900}'
"#,
    )
    .unwrap();

    // The video's words were heard on an earlier run. A fake Claude marks them and learns from the rebuilt reference.
    let cache = home.path().join("cache/style-references").join(reference);
    std::fs::create_dir_all(&cache).unwrap();
    let heard = Transcript {
        words: (0..12)
            .map(|line| {
                let start = f64::from(line) * 5.0;
                Word::new("The witness waited.", start, start + 1.0)
            })
            .collect(),
        ..Transcript::default()
    };
    std::fs::write(cache.join("heard.json"), heard.serialize()).unwrap();
    let claude = home.path().join("fake-style-claude");
    common::program::test_program(
        &claude,
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
    echo '2.1.346 (Claude Code)'
    exit 0
fi
IFS= read -r message
case "$message" in
    *"THE MESSAGE"*) answer='{"learn":true}' ;;
    *"VIDEO: "*"Recovered reference"*) answer='{"narrator":"Narrator","voices":[],"narration":[{"from":1,"to":12}],"furniture":[]}' ;;
    *"REFERENCE 1: "*"Recovered reference"*) answer='{"asks_style":true,"name":"Recovered Style","guide":"Open with the witness.","default":false,"use_here":true,"channel_only":true,"also":"","reply":"The style opens with the witness.","sample":""}' ;;
    *) exit 1 ;;
esac
printf '{"type":"result","subtype":"success","is_error":false,"structured_output":%s}\n' "$answer"
"#,
    );
    client.app.agent.use_claude(Some(claude));

    let app = &client.app;
    let data = data_of(&client);
    let ask = Message::new(&format!(
        "Learn the writing style from https://youtu.be/{reference}"
    ));
    style_learn::start(app, id, &ask, false).unwrap();
    until("the job is waiting to retry YouTube", || {
        app.script.jobs.status(&data, id).is_some_and(|status| {
            status["stage"]
                .as_str()
                .is_some_and(|stage| stage.contains("Trying again at"))
        })
    })
    .await;
    until("the style job ends", || !app.script.jobs.running(id)).await;

    let status = app.script.jobs.status(&data, id).unwrap();
    assert_eq!(status["error"], Value::Null, "{status}");
    assert!(status["report"]
        .as_str()
        .unwrap()
        .contains("The style opens with the witness."));
    assert!(cache.join("reference.json").is_file());
    assert!(world.lock().unwrap().calls.iter().any(|(path, args)| {
        path == "edit:saveLibraryVersion"
            && args["text"]
                .as_str()
                .is_some_and(|text| text.contains("Recovered reference"))
    }));
}

/// What the producer asked in script `id`'s chat, turn by turn.
fn asked_in_chat(client: &Client, id: &str) -> Vec<String> {
    std::fs::read_to_string(script_dir(client, id).join("chat.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|chat| chat.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter(|turn| turn["role"] == "producer")
        .map(|turn| turn["text"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// Edit opened again on `home`, and what a restart cut off carried on.
async fn restart(home: &Home, base: &str) -> Client {
    let client = open(home, base);
    no_claude(&client, home);
    client
        .app
        .jobs
        .resume(edit_server::script::imports::resumers(&client.app))
        .await;
    client
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_ready_import_starts_its_first_build_once_and_a_stopped_one_never() {
    let (base, _world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    no_claude(&client, &home);
    let asked = "f1757b00-0000-4000-8000-000000000001";
    let plain = "f1757b00-0000-4000-8000-000000000002";
    let stopped = "f1757b00-0000-4000-8000-000000000003";
    let written = "f1757b00-0000-4000-8000-000000000004";
    // Each import ready on disk with its row still live: Edit restarted between the import's end and its first build.
    put_script(
        &client,
        asked,
        json!({ "firstBuild": { "note": "Find more bodycam footage, then write" } }),
    );
    put_script(&client, plain, json!({}));
    put_script(
        &client,
        stopped,
        json!({ "firstBuild": { "note": "Write it" } }),
    );
    put_script(
        &client,
        written,
        json!({ "firstBuild": { "note": "Write it" }, "builtAt": 1_700_000_100_000_u64 }),
    );
    for id in [asked, plain, stopped, written] {
        client
            .app
            .jobs
            .begin("script", id, serde_json::Map::new(), "", Some("importing"));
    }
    // Stopped before it started: its first build goes with it.
    let answer = client
        .post(&format!("/api/script/scripts/{stopped}/stop"), json!({}))
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    assert_eq!(answer.json()["import"], true);
    assert!(on_disk(&client, stopped).get("firstBuild").is_none());
    drop(client);

    // The restart finds the rows: the one made with a first build starts it, the producer's request its note.
    let client = restart(&home, &base).await;
    let data = data_of(&client);
    until("the first build has run", || {
        client
            .app
            .script
            .jobs
            .status(&data, asked)
            .is_some_and(|job| job["running"] == false)
    })
    .await;
    assert_eq!(
        asked_in_chat(&client, asked),
        vec!["Find more bodycam footage, then write".to_owned()]
    );
    assert!(on_disk(&client, asked).get("firstBuild").is_none());
    for id in [asked, plain, stopped, written] {
        until("its row is crossed off", || {
            client.app.jobs.get(&format!("script:{id}")).is_none()
        })
        .await;
    }
    // Made without one, stopped, or written already: nothing built, nothing said.
    for id in [plain, stopped, written] {
        assert!(client.app.script.jobs.status(&data, id).is_none(), "{id}");
        assert!(asked_in_chat(&client, id).is_empty(), "{id}");
        assert!(on_disk(&client, id).get("firstBuild").is_none(), "{id}");
    }

    // Edit restarts again: nothing starts it twice.
    let began = client.app.script.jobs.status(&data, asked).unwrap()["startedAt"].clone();
    drop(client);
    let client = restart(&home, &base).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    for id in [asked, plain, stopped, written] {
        assert_eq!(
            edit_server::script::imports::start_first_build(&client.app, id),
            FirstBuild::No
        );
        assert!(!client.app.script.jobs.running(id), "{id}");
    }
    assert_eq!(asked_in_chat(&client, asked).len(), 1);
    assert_eq!(
        client.app.script.jobs.status(&data, asked).unwrap()["startedAt"],
        began
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_first_build_stays_on_its_script_until_it_has_started_so_a_restart_between_starts_it() {
    let (base, _world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    no_claude(&client, &home);
    let data = data_of(&client);
    let started = "f1757b00-0000-4000-8000-000000000011";
    let cut = "f1757b00-0000-4000-8000-000000000012";
    let twice = "f1757b00-0000-4000-8000-000000000013";
    for id in [started, cut, twice] {
        put_script(&client, id, json!({ "firstBuild": { "note": "Write it" } }));
    }

    // Taken off the script only once its start is written (`build.json`): Edit closing at any point in between
    // leaves it kept for the restart.
    let seen: Arc<StdMutex<Vec<bool>>> = Arc::default();
    {
        let (seen, dir) = (Arc::clone(&seen), script_dir(&client, started));
        client.app.script.on_saved(move |id, script| {
            if id == started && script.get("firstBuild").is_none() {
                let admitted = std::fs::read_to_string(dir.join("build.json"))
                    .ok()
                    .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                    .is_some_and(|job| job["running"] == true);
                seen.lock().unwrap().push(admitted);
            }
        });
    }
    assert_eq!(
        edit_server::script::imports::start_first_build(&client.app, started),
        FirstBuild::Started
    );
    assert_eq!(seen.lock().unwrap().first(), Some(&true), "{seen:?}");
    assert!(on_disk(&client, started).get("firstBuild").is_none());
    built(&client, started).await;

    // Two at once (the import ending and its missing footage's tries): one starts it, the other finds it gone.
    let (one, other) = (Arc::clone(&client.app), Arc::clone(&client.app));
    let (a, b) = tokio::join!(
        tokio::task::spawn_blocking(move || {
            edit_server::script::imports::start_first_build(&one, twice)
        }),
        tokio::task::spawn_blocking(move || {
            edit_server::script::imports::start_first_build(&other, twice)
        })
    );
    let both = [a.unwrap(), b.unwrap()];
    assert_eq!(
        both.iter()
            .filter(|first| **first == FirstBuild::Started)
            .count(),
        1,
        "{both:?}"
    );
    built(&client, twice).await;
    assert_eq!(
        asked_in_chat(&client, twice),
        vec!["Build the script. Write it".to_owned()]
    );

    // Edit closed after the build's start was written and before it was taken off: the build was cut off with Edit,
    // the import's row is still live, and the restart starts it again, once.
    std::fs::write(
        script_dir(&client, cut).join("build.json"),
        json!({ "running": true, "stage": "Starting", "startedAt": 1_700_000_200_000_u64, "finishedAt": null, "report": null, "costUsd": null, "error": null }).to_string(),
    )
    .unwrap();
    client
        .app
        .jobs
        .begin("script", cut, serde_json::Map::new(), "", Some("importing"));
    drop(client);
    let client = restart(&home, &base).await;
    until("the cut-off build has run again", || {
        client
            .app
            .script
            .jobs
            .status(&data, cut)
            .is_some_and(|job| job["running"] == false && job["startedAt"] != 1_700_000_200_000_u64)
    })
    .await;
    assert!(on_disk(&client, cut).get("firstBuild").is_none());
    until("its row is crossed off", || {
        client.app.jobs.get(&format!("script:{cut}")).is_none()
    })
    .await;
    let began = client.app.script.jobs.status(&data, cut).unwrap()["startedAt"].clone();
    drop(client);
    let client = restart(&home, &base).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!client.app.script.jobs.running(cut));
    assert_eq!(
        client.app.script.jobs.status(&data, cut).unwrap()["startedAt"],
        began
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_build_waits_for_lessons_not_read_yet_with_a_note_or_without() {
    use edit_server::script_agent::UNREAD;
    use edit_server::skills::{use_for_tests, Skill};
    let (base, _world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    // Signed out: what's taught is as the test says, never read from the cloud.
    client
        .app
        .accounts
        .configure(|settings| settings.relay_token = None);
    no_claude(&client, &home);
    client
        .app
        .jobs
        .resume(edit_server::script::imports::resumers(&client.app))
        .await;
    let app = Arc::clone(&client.app);
    let noted = "a7a0b000-0000-4000-8000-000000000011";
    let first = "a7a0b000-0000-4000-8000-000000000012";
    put_script(&client, noted, json!({ "channel": "bodycam", "clips": [] }));
    put_script(
        &client,
        first,
        json!({ "channel": "bodycam", "clips": [], "firstBuild": { "note": "" } }),
    );
    use_for_tests(&app, Vec::new(), Vec::new(), false);

    // A note says what to write, not how the channel's scripts are written: it waits for the lessons too.
    let answer = client
        .post(
            &format!("/api/script/scripts/{noted}/build"),
            json!({ "note": "Open on the arrest" }),
        )
        .await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.text());
    assert_eq!(error_of(&answer), UNREAD);
    assert_eq!(on_disk(&client, noted)["buildWaits"], UNREAD);

    // No note: the import's first build waits, kept on the script, its row waiting to try again by itself, and the
    // script isn't shown as importing.
    app.jobs.begin(
        "script",
        first,
        serde_json::Map::new(),
        "",
        Some("importing"),
    );
    assert_eq!(
        edit_server::script::imports::start_first_build(&app, first),
        FirstBuild::WaitsForLessons
    );
    let script = on_disk(&client, first);
    assert_eq!(script["buildWaits"], UNREAD, "{script}");
    assert_eq!(script["firstBuild"], json!({ "note": "" }), "{script}");
    assert!(app.script.jobs.status(&data_of(&client), first).is_none());
    let row = job_row(&client, &format!("script:{first}")).await.unwrap();
    assert_eq!(row["state"], "waiting", "{row}");
    let progress = client.get("/api/script/progress").await.json();
    assert!(
        !progress
            .as_array()
            .unwrap()
            .iter()
            .any(|one| one["id"] == first),
        "{progress}"
    );

    // Once the lessons are read (the channel taught), its row's next try builds it, and the row is crossed off.
    let mut lesson = Skill::new("openings", "Open on the most shocking moment.");
    lesson.key = Some("skill:@bodycam--script/openings".to_owned());
    use_for_tests(&app, vec![lesson], Vec::new(), true);
    app.jobs.wake_passing("signed in");
    built(&client, first).await;
    let script = on_disk(&client, first);
    assert!(script.get("firstBuild").is_none(), "{script}");
    assert!(script.get("buildWaits").is_none(), "{script}");
    until("its row is crossed off", || {
        client.app.jobs.get(&format!("script:{first}")).is_none()
    })
    .await;
}

// ── What holds a script's build: footage still on its way, a channel taught nothing ──

/// Waits for script `id`'s job to have run and ended (a build started and, with no Claude here, failed).
async fn built(client: &Client, id: &str) -> Value {
    let data = data_of(client);
    let mut last = Value::Null;
    until("its build has run", || {
        // The preceding missing-footage job also publishes running=false. The
        // build consumes firstBuild only after publishing its own running row.
        if on_disk(client, id).get("firstBuild").is_some() {
            return false;
        }
        last = client
            .app
            .script
            .jobs
            .status(&data, id)
            .unwrap_or(Value::Null);
        last["running"] == false
    })
    .await;
    last
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn footage_still_on_its_way_holds_the_build_until_it_comes_or_is_gone_without() {
    if !media_tools() {
        eprintln!("skipped: FFmpeg isn't on this machine");
        return;
    }
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    no_claude(&client, &home);
    let mut resumers = edit_server::script::missing::resumers(&client.app);
    resumers.extend(edit_server::script::imports::resumers(&client.app));
    client.app.jobs.use_resumers(resumers);
    let scratch = tempfile::tempdir().unwrap();
    let one = std::fs::read(test_video(scratch.path(), "one.mp4")).unwrap();
    let two = std::fs::read(test_video(scratch.path(), "two.mp4")).unwrap();
    let (late, gone) = ("1HoldTwoBbbbbbbb2", "1SkipTwoBbbbbbbb2");
    {
        let mut world = world.lock().unwrap();
        for (folder, name, files) in [
            (
                "1HoldFolderAbCdEf",
                "Hold folder",
                ["1HoldOneAaaaaaaa1", late],
            ),
            (
                "1SkipFolderAbCdEf",
                "Skip folder",
                ["1SkipOneAaaaaaaa1", gone],
            ),
        ] {
            world.names.insert(folder.to_owned(), name.to_owned());
            world.folders.insert(
                folder.to_owned(),
                vec![
                    (files[0].to_owned(), "a.mp4".to_owned()),
                    (files[1].to_owned(), "b.mp4".to_owned()),
                ],
            );
            world.bytes.insert(files[0].to_owned(), one.clone());
            world.bytes.insert(files[1].to_owned(), two.clone());
            world.failing.insert(files[1].to_owned());
        }
    }
    let helper = scratch.path().join("edit-speech");
    common::program::test_program(&helper, "#!/bin/sh\necho '{\"words\":[{\"text\":\"hello\",\"start\":0.1,\"end\":0.4}],\"language\":\"en-US\",\"ms\":12}'\n");
    edit_server::script::speech::use_helper(Some(helper));
    let mut made = Vec::new();
    for folder in ["1HoldFolderAbCdEf", "1SkipFolderAbCdEf"] {
        let answer = client
            .post(
                "/api/script/scripts/drive",
                json!({ "url": format!("https://drive.google.com/drive/folders/{folder}"), "build": "Write it" }),
            )
            .await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
        made.push(answer.json()["id"].as_str().unwrap().to_owned());
    }
    let (held, skipped) = (made[0].clone(), made[1].clone());
    for id in [&held, &skipped] {
        let mut last = Value::Null;
        until("the import ends", || {
            last = on_disk(&client, id);
            last["status"] == "ready" || last["status"] == "error"
        })
        .await;
        assert_eq!(last["status"], "ready", "{last}");
        until("its import's row is crossed off", || {
            client.app.jobs.get(&format!("script:{id}")).is_none()
        })
        .await;
    }

    // Ready without one recording still on its way: the build waits, kept on the script, and its tries wait in a row.
    let data = data_of(&client);
    for id in [&held, &skipped] {
        let script = on_disk(&client, id);
        let missing = script["missing"].as_array().unwrap();
        assert_eq!(missing.len(), 1, "{script}");
        assert_eq!(missing[0]["tries"], 0, "{script}");
        assert!(missing[0]["nextAt"].as_u64().unwrap() > 1_700_000_000_000);
        assert_eq!(
            script["firstBuild"],
            json!({ "note": "Write it" }),
            "{script}"
        );
        assert!(client.app.script.jobs.status(&data, id).is_none());
        assert!(asked_in_chat(&client, id).is_empty());
        let row = job_row(&client, &format!("missing:{id}")).await.unwrap();
        assert_eq!(row["state"], "waiting", "{row}");
    }
    // The Build button says why, and keeps it.
    let answer = client
        .post(
            &format!("/api/script/scripts/{held}/build"),
            json!({ "note": "Write it" }),
        )
        .await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.text());
    assert_eq!(
        error_of(&answer),
        "Writing waits: b is still on its way. It starts by itself in a few minutes, with or without it."
    );
    assert!(client.app.script.jobs.status(&data, &held).is_none());
    assert_eq!(
        on_disk(&client, &held)["firstBuild"],
        json!({ "note": "Write it" })
    );

    // It comes on its next try: it is joined to the first recording before the build starts.
    world.lock().unwrap().failing.remove(late);
    let dir = script_dir(&client, &held);
    client
        .app
        .script
        .update(
            &dir,
            |script| {
                for one in script["missing"].as_array_mut().unwrap() {
                    one["nextAt"] = json!(0);
                }
            },
            true,
        )
        .unwrap();
    assert!(client
        .app
        .jobs
        .wake_now(&format!("missing:{held}"), "its try is due"));
    let job = built(&client, &held).await;
    assert!(!job["error"].is_null(), "no Claude here: {job}");
    let script = on_disk(&client, &held);
    assert_eq!(script["status"], "ready", "{script}");
    assert!(script.get("missing").is_none(), "{script}");
    assert_eq!(script["parts"].as_array().unwrap().len(), 2, "{script}");
    assert!(script.get("firstBuild").is_none(), "{script}");
    assert_eq!(
        asked_in_chat(&client, &held),
        vec!["Build the script. Write it".to_owned()]
    );
    until("its tries' row is crossed off", || {
        client.app.jobs.get(&format!("missing:{held}")).is_none()
    })
    .await;

    // Gone without, as the person asked: the build starts from what came.
    let answer = client
        .post(
            &format!("/api/script/scripts/{skipped}/resume"),
            json!({ "kind": "skip_missing", "id": gone }),
        )
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    built(&client, &skipped).await;
    let script = on_disk(&client, &skipped);
    assert!(script.get("firstBuild").is_none(), "{script}");
    assert_eq!(script["missing"], json!([]), "{script}");
    assert_eq!(script["words"].as_array().unwrap().len(), 1, "{script}");
    assert_eq!(
        asked_in_chat(&client, &skipped),
        vec!["Build the script. Write it".to_owned()]
    );
    assert!(client.app.jobs.get(&format!("missing:{skipped}")).is_none());
    edit_server::script::speech::use_helper(None);
}

/// #326: a recording that hadn't come in when the script was written was dropped from the list, so nothing said it was
/// missing or tried it again. It stays listed, Retry never imports over what's written, and it's joined after the
/// footage when it comes, then written in unless the script has gone on to a review.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn footage_that_comes_after_the_script_was_written_is_still_brought_in() {
    if !media_tools() {
        eprintln!("skipped: FFmpeg isn't on this machine");
        return;
    }
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    no_claude(&client, &home);
    let mut resumers = edit_server::script::missing::resumers(&client.app);
    resumers.extend(edit_server::script::imports::resumers(&client.app));
    client.app.jobs.use_resumers(resumers);
    let scratch = tempfile::tempdir().unwrap();
    let video = std::fs::read(test_video(scratch.path(), "one.mp4")).unwrap();
    let folders = [
        (
            "1LateFolderAbCdEf",
            "1LateOneAaaaaaaa1",
            "1LateTwoBbbbbbbb2",
        ),
        (
            "1GoneFolderAbCdEf",
            "1GoneOneAaaaaaaa1",
            "1GoneTwoBbbbbbbb2",
        ),
    ];
    {
        let mut world = world.lock().unwrap();
        for (folder, one, two) in folders {
            world.names.insert(folder.to_owned(), "Folder".to_owned());
            world.folders.insert(
                folder.to_owned(),
                vec![
                    (one.to_owned(), "a.mp4".to_owned()),
                    (two.to_owned(), "b.mp4".to_owned()),
                ],
            );
            world.bytes.insert(one.to_owned(), video.clone());
            world.bytes.insert(two.to_owned(), video.clone());
            world.failing.insert(two.to_owned());
        }
    }
    let helper = scratch.path().join("edit-speech");
    common::program::test_program(&helper, "#!/bin/sh\necho '{\"words\":[{\"text\":\"hello\",\"start\":0.1,\"end\":0.4}],\"language\":\"en-US\",\"ms\":12}'\n");
    edit_server::script::speech::use_helper(Some(helper));
    let mut made = Vec::new();
    for (folder, _, late) in folders {
        let answer = client
            .post(
                "/api/script/scripts/drive",
                json!({ "url": format!("https://drive.google.com/drive/folders/{folder}") }),
            )
            .await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
        made.push((answer.json()["id"].as_str().unwrap().to_owned(), late));
    }
    for (at, (id, late)) in made.into_iter().enumerate() {
        let reviewed = at == 1;
        until("the import ends", || {
            on_disk(&client, &id)["status"] == "ready"
                && client.app.jobs.get(&format!("script:{id}")).is_none()
        })
        .await;
        let dir = script_dir(&client, &id);
        let tries = format!("missing:{id}");
        client
            .app
            .script
            .update(
                &dir,
                |script| {
                    script["builtAt"] = json!(1);
                    script["clips"] = json!([
                        { "id": "n1", "kind": "cut-in", "narration": "He walked in.", "startMs": 100, "endMs": 100 },
                        { "id": "f1", "startMs": 100, "endMs": 900 },
                    ]);
                    if reviewed {
                        script["review"] = json!({ "url": "https://review.example.test/one" });
                    }
                    script["missing"][0]["nextAt"] = json!(0);
                },
                true,
            )
            .unwrap();
        let clips = on_disk(&client, &id)["clips"].clone();

        // Still not here: it stays listed, with its next try, and the written script is as it was.
        if !reviewed {
            assert!(client.app.jobs.wake_now(&tries, "its try is due"));
            until("its try has failed", || {
                on_disk(&client, &id)["missing"][0]["tries"] == 1
            })
            .await;
            let script = on_disk(&client, &id);
            assert!(script["missing"][0].get("asked").is_none(), "{script}");
            assert_eq!(script["clips"], clips, "{script}");
            until("its next try waits", || {
                client
                    .app
                    .jobs
                    .get(&tries)
                    .is_some_and(|job| job.state == edit_server::jobs::State::Waiting)
            })
            .await;
        }

        // Retry brings in only what's missing.
        world.lock().unwrap().failing.remove(late);
        let answer = client
            .post(
                &format!("/api/script/scripts/{id}/resume"),
                json!({ "kind": "retry_missing" }),
            )
            .await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
        assert_eq!(answer.json()["status"], "ready", "{}", answer.text());
        client.app.jobs.wake_now(&tries, "Retry");
        until("the late recording is joined", || {
            on_disk(&client, &id)["parts"]
                .as_array()
                .is_some_and(|parts| parts.len() == 2)
        })
        .await;
        let script = on_disk(&client, &id);
        assert_eq!(script["clips"], clips, "no clip moves: {script}");
        assert_eq!(script["words"].as_array().unwrap().len(), 2, "{script}");
        assert!(script.get("missing").is_none(), "{script}");
        let data = data_of(&client);
        if reviewed {
            until("the chat says it's there", || {
                std::fs::read_to_string(dir.join("chat.json"))
                    .is_ok_and(|chat| chat.contains("“b” came in late"))
            })
            .await;
        } else {
            until("the agent was asked to write it in", || {
                client
                    .app
                    .script
                    .jobs
                    .status(&data, &id)
                    .is_some_and(|job| job["running"] == false && !job["error"].is_null())
            })
            .await;
            assert!(asked_in_chat(&client, &id).is_empty());
        }
        until("its tries' row is crossed off", || {
            client.app.jobs.get(&tries).is_none()
        })
        .await;
    }
    edit_server::script::speech::use_helper(None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_untaught_channels_script_waits_for_a_note_or_its_teaching() {
    use edit_server::script_agent::{UNREAD, UNTAUGHT};
    use edit_server::skills::{use_for_tests, Skill};
    let (base, _world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    // Signed out: what's taught is as the test says, never read from the cloud.
    client
        .app
        .accounts
        .configure(|settings| settings.relay_token = None);
    no_claude(&client, &home);
    let app = Arc::clone(&client.app);
    let data = data_of(&client);
    let noted = "a7a0b000-0000-4000-8000-000000000001";
    let taught = "a7a0b000-0000-4000-8000-000000000002";
    let elsewhere = "a7a0b000-0000-4000-8000-000000000003";
    for id in [noted, taught] {
        put_script(
            &client,
            id,
            json!({ "channel": "bodycam", "clips": [], "firstBuild": { "note": "" } }),
        );
    }
    put_script(&client, elsewhere, json!({ "clips": [] }));

    // Taught nothing, told nothing: the import's first build waits, why kept on the script, nothing said in the chat.
    use_for_tests(&app, Vec::new(), Vec::new(), true);
    for id in [noted, taught] {
        assert_eq!(
            edit_server::script::imports::start_first_build(&app, id),
            FirstBuild::No
        );
        let script = on_disk(&client, id);
        assert_eq!(script["buildWaits"], UNTAUGHT, "{script}");
        assert!(script.get("firstBuild").is_none(), "{script}");
        assert!(app.script.jobs.status(&data, id).is_none());
        assert!(asked_in_chat(&client, id).is_empty());
    }
    let answer = client
        .post(
            &format!("/api/script/scripts/{noted}/build"),
            json!({ "note": "  " }),
        )
        .await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    assert_eq!(error_of(&answer), UNTAUGHT);
    // Lessons that can't be read are never taken for untaught.
    use_for_tests(&app, Vec::new(), Vec::new(), false);
    let answer = client
        .post(&format!("/api/script/scripts/{noted}/build"), json!({}))
        .await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    assert_eq!(error_of(&answer), UNREAD);
    use_for_tests(&app, Vec::new(), Vec::new(), true);
    // A script of no channel builds as it always did.
    let answer = client
        .post(&format!("/api/script/scripts/{elsewhere}/build"), json!({}))
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    built(&client, elsewhere).await;

    // A note says what to write: it builds, and the reason goes.
    let answer = client
        .post(
            &format!("/api/script/scripts/{noted}/build"),
            json!({ "note": "Open on the arrest, then the interview" }),
        )
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    built(&client, noted).await;
    assert!(on_disk(&client, noted).get("buildWaits").is_none());
    assert_eq!(
        asked_in_chat(&client, noted),
        vec!["Build the script. Open on the arrest, then the interview".to_owned()]
    );

    // Once the channel is taught, the Build button builds it with no note.
    let mut lesson = Skill::new("openings", "Open on the most shocking moment.");
    lesson.key = Some("skill:@bodycam--script/openings".to_owned());
    use_for_tests(&app, vec![lesson], Vec::new(), true);
    let answer = client
        .post(&format!("/api/script/scripts/{taught}/build"), json!({}))
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    built(&client, taught).await;
    assert!(on_disk(&client, taught).get("buildWaits").is_none());
}

// ── #201: one source, however its link is written ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cards_links_pasted_again_are_imported_once_and_the_dropped_said() {
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let folder = "1FolderAbCdEfGhIjK";
    {
        let mut world = world.lock().unwrap();
        world.folders.insert(
            folder.to_owned(),
            vec![
                ("1RecBbbbbbbbbbbb2".to_owned(), "two.mp4".to_owned()),
                ("1RecAaaaaaaaaaaa1".to_owned(), "one.mp4".to_owned()),
            ],
        );
        world
            .names
            .insert(folder.to_owned(), "Case folder".to_owned());
        world.held.insert("1RecAaaaaaaaaaaa1".to_owned());
        world.cards.insert(
            "AbCdEf12".to_owned(),
            json!({
                "id": "AbCdEf12",
                "name": "Two cases",
                "desc": format!("Case 1: https://drive.google.com/drive/folders/{folder}?usp=sharing\nCase 2: https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=10"),
                "url": "https://trello.com/c/AbCdEf12/two-cases",
            }),
        );
    }
    // `edit script new <card> <link>`: the card's lines and the link pasted beside it (cli_script_start.ts).
    let made = client
        .post(
            "/api/script/scripts/compilation",
            json!({
                "title": "Two cases",
                "urls": [
                    format!("Case 1: https://drive.google.com/drive/folders/{folder}?usp=sharing"),
                    "Case 2: https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=10",
                    format!("https://drive.google.com/drive/folders/{folder}"),
                    "https://youtu.be/dQw4w9WgXcQ",
                ],
            }),
        )
        .await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.text());
    let made = made.json();
    assert_eq!(
        made["sourceUrl"].as_str().unwrap().lines().count(),
        2,
        "{made}"
    );
    let dropped = made["duplicatesDropped"].as_array().unwrap();
    assert_eq!(dropped.len(), 2, "{made}");
    assert_eq!(
        dropped[0]["url"],
        format!("https://drive.google.com/drive/folders/{folder}")
    );
    assert_eq!(
        dropped[0]["sameAs"],
        format!("https://drive.google.com/drive/folders/{folder}?usp=sharing")
    );
    assert_eq!(dropped[1]["url"], "https://youtu.be/dQw4w9WgXcQ");
    assert!(
        made["notes"][0]
            .as_str()
            .unwrap()
            .starts_with("Left out as already listed"),
        "{made}"
    );
    assert_eq!(made["compilation"], true);
    let id = made["id"].as_str().unwrap().to_owned();
    // Its videos are listed once on disk too.
    until("its videos are listed", || {
        script_dir(&client, &id)
            .join("compilation/videos.json")
            .is_file()
    })
    .await;
    let videos = read_json(&script_dir(&client, &id).join("compilation/videos.json"));
    assert_eq!(videos["videos"].as_array().unwrap().len(), 3, "{videos}");
    assert_eq!(videos["videos"][0]["title"], "one");
    assert_eq!(videos["videos"][1]["title"], "two");
    assert_eq!(
        videos["videos"][1]["url"],
        "https://drive.google.com/file/d/1RecBbbbbbbbbbbb2/view"
    );
    let stopped = client
        .post(&format!("/api/script/scripts/{id}/stop"), json!({}))
        .await;
    assert_eq!(stopped.status, StatusCode::OK);

    // The import dialog's preview reads the card and the link pasted beside it once each, and says so.
    let preview = client
        .post(
            "/api/scripts/preview",
            json!({ "url": format!("https://trello.com/c/AbCdEf12\nhttps://drive.google.com/drive/folders/{folder}\nhttps://youtu.be/dQw4w9WgXcQ") }),
        )
        .await;
    assert_eq!(preview.status, StatusCode::OK, "{}", preview.text());
    let preview = preview.json();
    assert_eq!(preview["files"], 3, "{preview}");
    let dropped = preview["duplicatesDropped"].as_array().unwrap();
    assert_eq!(dropped.len(), 2, "{preview}");

    // Checking the lines checks each source once.
    let checked = client
        .post(
            "/api/script/videos/check",
            json!({ "lines": [format!("https://drive.google.com/drive/folders/{folder}?usp=sharing"), format!("https://drive.google.com/drive/folders/{folder}/")] }),
        )
        .await;
    assert_eq!(checked.status, StatusCode::OK, "{}", checked.text());
    let checked = checked.json();
    assert_eq!(checked.as_array().unwrap().len(), 1, "{checked}");
    assert_eq!(checked[0]["title"], "Case folder");
    assert_eq!(checked[0]["channel"], "Google Drive");
    assert_eq!(checked[0]["problem"], Value::Null);
    assert_eq!(checked[0]["reuse"], false);
    // A YouTube video yt-dlp can't read here says why, never stopping the others.
    let youtube = client
        .post(
            "/api/script/videos/check",
            json!({ "lines": ["https://youtu.be/dQw4w9WgXcQ"] }),
        )
        .await;
    let youtube = youtube.json();
    assert_eq!(
        youtube[0]["problem"], "[youtube] Video unavailable",
        "{youtube}"
    );
    assert_eq!(youtube[0]["title"], "");
    let bad = client
        .post(
            "/api/script/videos/check",
            json!({ "lines": ["https://example.com/v", "https://www.youtube.com/watch?v=", "https://youtu.be/dQw4w9WgXcQ"] }),
        )
        .await;
    // A link Edit can't bring in is its own row's problem, never the whole check refused (JJ, Dec 22).
    assert_eq!(bad.status, StatusCode::OK, "{}", bad.text());
    let bad = bad.json();
    assert_eq!(bad.as_array().unwrap().len(), 3, "{bad}");
    assert_eq!(bad[0]["url"], "https://youtu.be/dQw4w9WgXcQ");
    assert_eq!(bad[1]["url"], "https://example.com/v");
    assert_eq!(bad[2]["url"], "https://www.youtube.com/watch?v=");
    for row in [&bad[1], &bad[2]] {
        assert!(
            row["problem"]
                .as_str()
                .unwrap()
                .starts_with("Edit can't use this link."),
            "{bad}"
        );
    }
    // The cases a paste names without a link are read as a card's are.
    let unlinked = client
        .post(
            "/api/script/unlinked",
            json!({ "lines": ["Case 1: The arrest", "https://youtu.be/dQw4w9WgXcQ", "Case 2: The park"] }),
        )
        .await;
    assert_eq!(unlinked.json(), json!(["Case 2: The park"]));
    // A compilation needs two cases.
    let one = client.post("/api/script/scripts/compilation", json!({ "title": "One", "urls": ["https://youtu.be/dQw4w9WgXcQ", "https://youtu.be/dQw4w9WgXcQ"] })).await;
    assert_eq!(one.status, StatusCode::BAD_REQUEST);
    assert!(error_of(&one).starts_with("A compilation takes at least two cases"));
    let untitled = client
        .post("/api/script/scripts/compilation", json!({ "urls": [] }))
        .await;
    assert_eq!(
        error_of(&untitled),
        "Give it a title (up to 180 characters)."
    );
    world.lock().unwrap().held.clear();
}

// ── The other routes ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_drive_import_runs_through_to_ready_with_its_recordings_joined() {
    if !media_tools() {
        eprintln!("skipped: FFmpeg isn't on this machine");
        return;
    }
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let scratch = tempfile::tempdir().unwrap();
    let one = std::fs::read(test_video(scratch.path(), "one.mp4")).unwrap();
    let two = std::fs::read(test_video(scratch.path(), "two.mp4")).unwrap();
    {
        let mut world = world.lock().unwrap();
        world.folders.insert(
            "1JoinFolderAbCdEf".to_owned(),
            vec![
                ("1JoinOneAaaaaaaa1".to_owned(), "a.mp4".to_owned()),
                ("1JoinTwoBbbbbbbb2".to_owned(), "b.mp4".to_owned()),
            ],
        );
        world
            .names
            .insert("1JoinFolderAbCdEf".to_owned(), "Bodycam folder".to_owned());
        world.bytes.insert("1JoinOneAaaaaaaa1".to_owned(), one);
        world.bytes.insert("1JoinTwoBbbbbbbb2".to_owned(), two);
    }
    let helper = scratch.path().join("edit-speech");
    common::program::test_program(&helper, "#!/bin/sh\necho '{\"words\":[{\"text\":\"hello\",\"start\":0.1,\"end\":0.4}],\"language\":\"en-US\",\"ms\":12}'\n");
    edit_server::script::speech::use_helper(Some(helper));
    let made = client.post("/api/script/scripts/drive", json!({ "url": "https://drive.google.com/drive/folders/1JoinFolderAbCdEf?usp=sharing" })).await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.text());
    let made = made.json();
    assert_eq!(made["sourceKind"], "drive");
    assert_eq!(made["title"], "Google Drive footage");
    let id = made["id"].as_str().unwrap().to_owned();
    let mut last = Value::Null;
    until("the import ends", || {
        last = on_disk(&client, &id);
        last["status"] == "ready" || last["status"] == "error"
    })
    .await;
    edit_server::script::speech::use_helper(None);
    assert_eq!(last["status"], "ready", "{last}");
    assert_eq!(last["title"], "Bodycam folder");
    let parts = last["parts"].as_array().unwrap();
    assert_eq!(parts.len(), 2, "{last}");
    assert_eq!(parts[0]["title"], "a");
    assert_eq!(parts[1]["startMs"], parts[0]["durationMs"]);
    let words = last["words"].as_array().unwrap();
    assert_eq!(words.len(), 2);
    assert_eq!(words[1]["id"], "w00001");
    assert!(words[1]["startMs"].as_f64().unwrap() > 1000.0, "{last}");
    assert!(script_dir(&client, &id).join("proxy.mp4").is_file());
    assert!(script_dir(&client, &id)
        .join("drive/manifest.json")
        .is_file());
    assert!(script_dir(&client, &id)
        .join("transcript/part-02/transcript.json")
        .is_file());
    until("its row is crossed off", || {
        client.app.jobs.get(&format!("script:{id}")).is_none()
    })
    .await;
    // A ready import has nothing to resume.
    let resumed = client
        .post(
            &format!("/api/script/scripts/{id}/resume"),
            json!({ "kind": "retry" }),
        )
        .await;
    assert_eq!(error_of(&resumed), "This import isn't waiting on anything.");

    // The window's player: the preview's file and what's in it; an address of another script, or none, left out.
    let srcs = json!({ "srcs": [format!("/api/script/scripts/{id}/proxy"), "/api/script/scripts/00000000-0000-4000-8000-000000000000/proxy", "/elsewhere", 7] });
    let sources = client.post("/api/script/window-sources", srcs).await;
    assert_eq!(sources.status, StatusCode::OK, "{}", sources.text());
    let sources = sources.json();
    let proxy = &sources["sources"][format!("/api/script/scripts/{id}/proxy")];
    assert_eq!(proxy["width"], 854, "{sources}");
    assert_eq!(proxy["height"], 480);
    assert_eq!(proxy["sound"], true);
    assert!(proxy["durationMs"].as_f64().unwrap() > 3000.0);
    assert_eq!(sources["sources"].as_object().unwrap().len(), 1);
    assert_eq!(sources["coming"], json!([]));

    // A file attached to the chat: kept until its message adds it; one that isn't video or sound refused.
    let video = std::fs::read(scratch.path().join("one.mp4")).unwrap();
    // A client's staged file must take the same validation and storage path as a direct attachment.
    let root = format!("/api/script/scripts/{id}");
    let start = client
        .post(&format!("{root}/uploads"), json!({ "size": video.len() }))
        .await;
    assert_eq!(start.status, StatusCode::OK, "{}", start.text());
    let started = start.json();
    let key = started["transfer"].as_str().unwrap();
    let part = started["chunk"].as_u64().unwrap() as usize;
    for (n, piece) in video.chunks(part).enumerate() {
        let request = Request::builder()
            .method(Method::PUT)
            .uri(format!("{root}/uploads/{key}?offset={}", n * part))
            .header(header::HOST, HOST)
            .header("x-edit-token", &client.token)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .body(Body::from(piece.to_vec()))
            .unwrap();
        let received = client.send(request).await;
        assert_eq!(
            received.json()["next"],
            n * part + piece.len(),
            "{}",
            received.text()
        );
    }
    let transfer = client
        .post(
            &format!(
                "{root}/upload?name=remote.mp4&size={}&transfer={key}",
                video.len()
            ),
            json!({}),
        )
        .await;
    assert_eq!(transfer.status, StatusCode::OK, "{}", transfer.text());
    let transfer = transfer.json();
    assert_eq!(transfer["name"], "remote.mp4");
    let path = script_dir(&client, &id)
        .join(".added/uploads")
        .join(transfer["upload"].as_str().unwrap())
        .join("remote.mp4");
    assert_eq!(std::fs::read(path).unwrap(), video);
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!(
            "/api/script/scripts/{id}/upload?name=clip.mp4&size={}",
            video.len()
        ))
        .header(header::HOST, HOST)
        .header("x-edit-token", &client.token)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(Body::from(video))
        .unwrap();
    let uploaded = client.send(request).await;
    assert_eq!(uploaded.status, StatusCode::OK, "{}", uploaded.text());
    let uploaded = uploaded.json();
    assert_eq!(uploaded["name"], "clip.mp4");
    let upload = uploaded["upload"].as_str().unwrap();
    assert!(script_dir(&client, &id)
        .join(".added/uploads")
        .join(upload)
        .join("clip.mp4")
        .is_file());
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/script/scripts/{id}/upload?name=notes.txt"))
        .header(header::HOST, HOST)
        .header("x-edit-token", &client.token)
        .body(Body::from("just words"))
        .unwrap();
    let refused = client.send(request).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        error_of(&refused),
        "notes.txt isn't video or sound, so it can't be added to the footage."
    );
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!(
            "/api/script/scripts/{id}/upload?name=clip.mp4&size=lots"
        ))
        .header(header::HOST, HOST)
        .header("x-edit-token", &client.token)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        error_of(&client.send(request).await),
        "That upload's size isn't a number."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn research_audit_speakers_reuses_and_transcription_answer_as_the_bun_server_did() {
    let (base, _world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let id = "5a1f2a3b-4c5d-4e6f-8a9b-0c1d2e3f4a5b";
    let dir = put_script(&client, id, json!({}));

    // Research: none yet; one kept is shown with the case folder's documents first.
    assert_eq!(
        client
            .get(&format!("/api/script/scripts/{id}/research"))
            .await
            .json(),
        Value::Null
    );
    std::fs::write(dir.join("research.json"), json!({"articles": [{"title": "Brief", "outlet": "The producer's brief", "url": null, "summary": "s", "facts": []}], "queries": ["q"], "at": 5}).to_string()).unwrap();
    std::fs::write(dir.join("documents.json"), json!({"read": [{"title": "Report", "incidentReport": true, "url": "u", "summary": "r", "facts": ["f"]}]}).to_string()).unwrap();
    let shown = client
        .get(&format!("/api/script/scripts/{id}/research"))
        .await
        .json();
    assert_eq!(
        shown["articles"][0]["outlet"], "Incident report (PDF in the case folder)",
        "{shown}"
    );
    assert_eq!(shown["articles"][1]["outlet"], "The producer's brief");
    // Looked for again: Claude can't be asked here, so it says why, and the producer's brief stays first.
    let again = client
        .post(&format!("/api/script/scripts/{id}/research"), json!({}))
        .await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.text());
    let again = again.json();
    assert!(again.get("problem").is_none(), "{again}");
    assert_eq!(again["articles"][1]["outlet"], "The producer's brief");
    let empty = "6b2f3a4b-4c5d-4e6f-8a9b-0c1d2e3f4a5b";
    put_script(&client, empty, json!({ "words": [] }));
    let refused = client
        .post(&format!("/api/script/scripts/{empty}/research"), json!({}))
        .await;
    assert_eq!(
        error_of(&refused),
        "Transcribe the footage before researching it."
    );

    // The audit: its pages and what the team would flag.
    let audit = client.get(&format!("/api/script/scripts/{id}/audit")).await;
    assert_eq!(audit.status, StatusCode::OK, "{}", audit.text());
    let audit = audit.json();
    assert_eq!(audit["measures"], Value::Null);
    assert_eq!(audit["pages"], 1);
    assert!(audit["flags"].is_array());
    let missing = client
        .get("/api/script/scripts/00000000-0000-4000-8000-000000000000/audit")
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    // Reused cases: only a compilation has them.
    let reuses = client
        .post(&format!("/api/script/scripts/{id}/reuses"), json!({}))
        .await;
    assert_eq!(reuses.status, StatusCode::BAD_REQUEST);
    assert_eq!(error_of(&reuses), "Only a compilation has reused cases.");

    // Who each voice is: Opus's answer kept as the script's speakers.
    client
        .app
        .asks
        .stand_in(Arc::new(|question: &edit_server::ask_claude::Question| {
            if question
                .prompt
                .contains("Lines (number [time] speaker: text)")
            {
                assert!(question.prompt.contains("Jane Doe (Detective)"));
                return Ok(json!({"cuts": []}).to_string());
            }
            assert!(question.prompt.contains("speaker_0"), "{}", question.prompt);
            Ok(json!({"speakers": [
                {"id": "speaker_0", "name": "Jane Doe", "title": "Detective", "role": "leader"},
                {"id": "speaker_1", "name": null, "title": "Suspect", "role": "suspect"}
            ]})
            .to_string())
        }));
    let started = client
        .post(
            &format!("/api/script/scripts/{id}/speakers/retry"),
            json!({}),
        )
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.text());
    assert_eq!(started.json()["running"], true);
    until("the speakers are named", || {
        on_disk(&client, id)["speakers"].is_object()
    })
    .await;
    let named = on_disk(&client, id);
    assert_eq!(named["speakers"]["speaker_1"], "Suspect", "{named}");
    assert!(named["speakers"]["speaker_0"]
        .as_str()
        .unwrap()
        .contains("Jane Doe"));
    until("the job ends", || !client.app.script.jobs.running(id)).await;

    // Completing the transcription needs the footage: with none here or in the cloud it's fetched again from its video,
    // and why it can't be is said.
    let started = client
        .post(
            &format!("/api/script/scripts/{id}/complete-transcription"),
            json!({}),
        )
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.text());
    assert_eq!(started.json()["stage"], "Completing transcription");
    until("the job ends", || !client.app.script.jobs.running(id)).await;
    let status = client
        .get(&format!("/api/script/scripts/{id}/build"))
        .await
        .json();
    assert!(
        status["error"]
            .as_str()
            .unwrap()
            .contains("didn't come back from YouTube"),
        "{status}"
    );
}

fn preview_in_cloud(client: &Client, world: &Shared, id: &str) {
    // Its preview already in the cloud, as this computer last synced it: the review page plays it from there.
    let proxy_key = format!("{SCRIPT_KEYS}scripts/{id}/proxy.mp4");
    world
        .lock()
        .unwrap()
        .objects
        .insert(proxy_key.clone(), vec![0; 64]);
    let mut ledger = json!({ "scripts": {} });
    ledger["scripts"][id] = json!({ "rev": 0, "body": "", "files": { "proxy.mp4": { "key": proxy_key, "size": 64, "mtime": 0 } } });
    let ledger_path = data_of(client).join("cloud").join("ledger.json");
    std::fs::create_dir_all(ledger_path.parent().unwrap()).unwrap();
    std::fs::write(&ledger_path, ledger.to_string()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sharing_when_ready_follows_only_the_requested_successful_draft() {
    use edit_server::script::jobs::Work;
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let id = "7c3d4e5f-4c5d-4e6f-8a9b-0c1d2e3f4a5b";
    let share = format!("/api/script/scripts/{id}/share");
    let when = format!("{share}?when_ready=true");
    let jobs = &client.app.script.jobs;
    let data = data_of(&client);
    put_script(
        &client,
        id,
        json!({"clips":[{"id":"c1","kind":"cut-in","startMs":0,"endMs":1000,"narration":"Before"}]}),
    );
    let begin = |result: Result<&'static str, &'static str>| {
        let (send, receive) = tokio::sync::oneshot::channel::<()>();
        jobs.start(
            &data,
            id,
            "Words",
            Work {
                kind: "revise",
                what: "revising".into(),
            },
            move |_| async move {
                receive.await.unwrap();
                result
                    .map(|said| (said.to_owned(), 0.0))
                    .map_err(str::to_owned)
            },
        )
        .unwrap();
        send
    };
    for (why, result) in [
        ("cancel", Ok("Done.")),
        ("stop", Ok("Done.")),
        ("error", Err("No footage.")),
        ("question", Ok("Which scene should I keep?")),
    ] {
        let end = begin(result);
        let plain = client.post(&share, json!({})).await;
        assert!(error_of(&plain).contains("still working"));
        let asked = client.post(&when, json!({})).await;
        assert_eq!(asked.status, StatusCode::OK, "{}", asked.text());
        assert_eq!(asked.json()["sharing"]["stage"], "waiting for the script");
        assert!(client.post(&when, json!({})).await.status.is_client_error());
        if why == "cancel" {
            assert_eq!(
                client
                    .post(&format!("{share}/cancel"), json!({}))
                    .await
                    .json()["cancelled"],
                true
            );
            until("cancel the share while the agent is still running", || {
                client.app.script.share_state(id)["shareFailed"]["why"] == "cancelled"
            })
            .await;
            assert!(jobs.running(id));
        }
        if why == "stop" {
            jobs.stop(id, &edit_server::stop::By::Here).unwrap();
        }
        end.send(()).unwrap();
        until("the writing job and share both end", || {
            !jobs.running(id) && client.app.script.share_state(id)["shareFailed"].is_object()
        })
        .await;
        assert!(on_disk(&client, id)["review"].is_null());
    }
    let end = begin(Ok("All done."));
    let asked = client.post(&when, json!({})).await;
    assert_eq!(asked.status, StatusCode::OK, "{}", asked.text());
    preview_in_cloud(&client, &world, id);

    put_script(
        &client,
        id,
        json!({"clips":[{"id":"c1","kind":"cut-in","startMs":0,"endMs":1000,"narration":"After"}]}),
    );
    end.send(()).unwrap();
    until("the requested share is published", || {
        client.app.script.share_state(id)["shared"]["version"] == 1
    })
    .await;
    assert_eq!(on_disk(&client, id)["review"]["version"], 1);
    assert!(on_disk(&client, id)["review"]["url"].is_string());
    let world = world.lock().unwrap();
    assert_eq!(world.version, 1);
    let uploaded = &world.objects[&format!("{SCRIPT_KEYS}reviews/{id}/v1/script.json")];
    let body: Value = serde_json::from_slice(uploaded).unwrap();
    assert_eq!(body["clips"][0]["narration"], "After");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_script_is_shared_for_review_and_its_notes_answered_from_edit() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let id = "7c3d4e5f-4c5d-4e6f-8a9b-0c1d2e3f4a5b";
    put_script(
        &client,
        id,
        json!({
            "clips": [
                {"id": "c1", "kind": "cut-in", "startMs": 0, "endMs": 3000, "narration": "In March a woman walked into the station."},
                {"id": "c2", "kind": "cut-in", "startMs": 3000, "endMs": 6000, "narration": "In the end, he was charged.", "narrationRole": "conclusion"}
            ]
        }),
    );
    preview_in_cloud(&client, &world, id);
    // Nothing to review yet.
    let none = client
        .post(
            &format!("/api/script/scripts/{id}/review/notes"),
            json!({ "text": "Hi" }),
        )
        .await;
    assert_eq!(
        error_of(&none),
        "Share the script for review first: notes live on its review page."
    );
    assert_eq!(
        client
            .post(&format!("/api/script/scripts/{id}/share/cancel"), json!({}))
            .await
            .json(),
        json!({ "cancelled": false })
    );

    let shared = client
        .post(&format!("/api/script/scripts/{id}/share"), json!({}))
        .await;
    assert_eq!(shared.status, StatusCode::OK, "{}", shared.text());
    // The review link can already be on disk while the job is still publishing.
    until("the first share finishes", || {
        client.app.script.share_state(id)["shared"]["version"] == 1
    })
    .await;
    assert_eq!(on_disk(&client, id)["review"]["reviewId"], "review1");
    let detail = client
        .get(&format!("/api/script/scripts/{id}"))
        .await
        .json();
    assert_eq!(detail["review"]["version"], 1, "{detail}");
    assert_eq!(
        detail["review"]["url"],
        "https://feedback.example.com/r/review1"
    );
    assert_eq!(detail["shared"]["version"], 1, "{detail}");
    {
        let world = world.lock().unwrap();
        let (_, publish) = world
            .calls
            .iter()
            .find(|(path, _)| path == "reviews:publish")
            .unwrap();
        assert_eq!(publish["kind"], "script");
        assert_eq!(
            publish["key"],
            format!("{SCRIPT_KEYS}reviews/{id}/v1/script.json")
        );
        assert_eq!(publish["meta"]["format"], "footage");
        assert_eq!(publish["meta"]["preview"]["sizeBytes"], 64);
        assert_eq!(publish["meta"]["blocks"].as_array().unwrap().len(), 2);
        assert_eq!(publish["meta"]["outline"][1]["title"], "Ending");
        assert!(world
            .objects
            .contains_key(&format!("{SCRIPT_KEYS}reviews/{id}/v1/script.json")));
    }

    // A note on the shared words, a reply, a check, a delete: each Repack's, read back.
    let noted = client
        .post(
            &format!("/api/script/scripts/{id}/review/notes"),
            json!({ "text": "Name the station.", "details": { "anchor": { "kind": "text", "blockId": "c1", "start": 2, "end": 7, "quote": "March" }, "intent": "fact" } }),
        )
        .await;
    assert_eq!(noted.status, StatusCode::OK, "{}", noted.text());
    let review = client
        .get(&format!("/api/script/scripts/{id}/review"))
        .await;
    assert_eq!(review.status, StatusCode::OK, "{}", review.text());
    let review = review.json();
    assert_eq!(review["notes"].as_array().unwrap().len(), 1, "{review}");
    assert_eq!(review["notes"][0]["text"], "Name the station.");
    assert_eq!(review["notes"][0]["anchor"]["quote"], "March");
    assert_eq!(
        review["blocks"][0]["text"],
        "In March a woman walked into the station."
    );
    assert_eq!(review["approved"], Value::Null);
    let off = client
        .post(
            &format!("/api/script/scripts/{id}/review/notes"),
            json!({ "text": "x", "details": { "anchor": { "kind": "text", "blockId": "c1", "start": 0, "end": 5, "quote": "Never" } } }),
        )
        .await;
    assert!(
        error_of(&off).starts_with("Those words aren't on the review page"),
        "{}",
        off.text()
    );
    let replied = client
        .post(
            &format!("/api/script/scripts/{id}/review/notes/note1/replies"),
            json!({ "text": "Done." }),
        )
        .await;
    assert_eq!(replied.json(), json!({ "ok": true }));
    let empty = client
        .post(
            &format!("/api/script/scripts/{id}/review/notes/note1/replies"),
            json!({ "text": " " }),
        )
        .await;
    assert_eq!(error_of(&empty), "Write the reply first.");
    let checked = client
        .post(
            &format!("/api/script/scripts/{id}/review/notes/note1/check"),
            json!({ "verdict": "confirmed" }),
        )
        .await;
    assert_eq!(checked.json(), json!({ "ok": true }));
    let wrong = client
        .post(
            &format!("/api/script/scripts/{id}/review/notes/note1/check"),
            json!({ "verdict": "maybe" }),
        )
        .await;
    assert_eq!(error_of(&wrong), "A fix is confirmed or sent back.");
    let notes = edit_server::script::reviews::notes_of(&data_of(&client), id);
    assert_eq!(notes.len(), 2);
    assert_eq!(notes[0]["status"], "done");
    assert_eq!(notes[1]["parentId"], "note1");
    let deleted = client
        .delete(&format!("/api/script/scripts/{id}/review/notes/note1"))
        .await;
    assert_eq!(deleted.json(), json!({ "ok": true }));
    assert!(edit_server::script::reviews::notes_of(&data_of(&client), id).is_empty());

    // Approved, then taken back.
    let approved = client
        .put(
            &format!("/api/script/scripts/{id}/review/approval"),
            json!({ "approve": true }),
        )
        .await;
    assert_eq!(approved.status, StatusCode::OK, "{}", approved.text());
    assert_eq!(approved.json()["approved"]["version"], 1);
    let unapproved = client
        .put(
            &format!("/api/script/scripts/{id}/review/approval"),
            json!({ "approve": false }),
        )
        .await;
    assert_eq!(unapproved.json()["approved"], Value::Null);

    // Shared again (v2), then made v1 on the same link.
    let again = client
        .post(&format!("/api/script/scripts/{id}/share"), json!({}))
        .await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.text());
    until("the second share finishes before compressing it", || {
        client.app.script.share_state(id)["shared"]["version"] == 2
    })
    .await;
    assert_eq!(on_disk(&client, id)["review"]["version"], 2);
    // A disconnected client drops the delete request while the cloud is answering.
    // Until then no other operation may change this link. Afterwards v1 and delete both work.
    {
        use edit_server::script::reviews::{compress, remove_link, start_share};
        use futures_util::FutureExt;
        let data = data_of(&client);
        let mut deleting = Box::pin(remove_link(&client.app, &data, id));
        assert!(deleting.as_mut().now_or_never().is_none());
        assert!(start_share(&client.app, &data, id, false).is_err());
        let concurrent = compress(&client.app, &data, id).now_or_never();
        assert!(matches!(concurrent,Some(Err(message)) if message.contains("review link")));
        drop(deleting);
    }
    let compressed = client
        .post(
            &format!("/api/script/scripts/{id}/review/compress"),
            json!({}),
        )
        .await;
    assert_eq!(compressed.status, StatusCode::OK, "{}", compressed.text());
    assert_eq!(compressed.json()["review"]["version"], 1);
    assert_eq!(client.app.script.share_state(id)["shared"]["version"], 1);

    // The link deleted for good: the script keeps its words.
    let removed = client
        .delete(&format!("/api/script/scripts/{id}/review"))
        .await;
    assert_eq!(removed.status, StatusCode::OK, "{}", removed.text());
    assert!(removed.json().get("review").is_none());
    assert_eq!(client.app.script.share_state(id), json!({}));
    assert!(on_disk(&client, id).get("review").is_none());
    let gone = client
        .delete(&format!("/api/script/scripts/{id}/review"))
        .await;
    assert_eq!(error_of(&gone), "This script has no review link to delete.");
    let compress = client
        .post(
            &format!("/api/script/scripts/{id}/review/compress"),
            json!({}),
        )
        .await;
    assert_eq!(
        error_of(&compress),
        "Share the script first: there's no review to make v1."
    );

    // One still importing isn't shared.
    let importing = "8d4e5f60-4c5d-4e6f-8a9b-0c1d2e3f4a5b";
    put_script(&client, importing, json!({ "status": "processing" }));
    let refused = client
        .post(&format!("/api/script/scripts/{importing}/share"), json!({}))
        .await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        error_of(&refused),
        "Share a script once its import has finished."
    );
    let state = client
        .get(&format!("/api/script/scripts/{importing}"))
        .await
        .json();
    assert_eq!(state["shareFailed"]["why"], "refused", "{state}");
}

#[tokio::test]
async fn deleting_a_script_link_does_not_remove_a_different_scripts_review_or_source() {
    let _serial = SERIAL.lock().await;
    let home = Home::new();
    let (base, world) = mock().await;
    let client = open(&home, &base);
    let id = "a7a0b000-0000-4000-8000-000000000009";
    put_script(
        &client,
        id,
        json!({"review":{"url":"https://review.local/r/own","reviewId":"ours","version":1}}),
    );
    let keep = [
        "writer/reviews/other/preview.mp4",
        "writer/scripts/source.mp4",
    ];
    let ours = format!("writer/reviews/{id}/v1/script.json");
    {
        let mut world = world.lock().unwrap();
        for key in keep {
            world.objects.insert(key.into(), vec![1]);
            world.review_keys.push(key.into());
        }
        world.review_keys.push(ours.clone());
        world.objects.insert(ours.clone(), vec![2]);
    }
    let deleted = client
        .delete(&format!("/api/script/scripts/{id}/review"))
        .await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.text());
    let world = world.lock().unwrap();
    assert!(!world.objects.contains_key(&ours));
    for key in keep {
        assert_eq!(world.objects.get(key), Some(&vec![1]), "{key}");
    }
}
