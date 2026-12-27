//! Slice 6a-4: speaker captions, framing, extend_clip and the library and teaching tools, over MCP on a temporary
//! home. A mock relay hears the footage's words and keeps a channel's library in memory as Convex would; a stand-in
//! for Claude says who speaks in each still and checks lessons; face detections are seeded in the media's cache, so
//! nothing calls a real service. Tests that need FFmpeg skip without it.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice
)]

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use common::{Answer, Client, Home, HOST};
use edit_server::media::Stage;
use serde_json::{json, Value};

/// What a test waits for at most.
const PATIENCE: Duration = Duration::from_secs(120);

// ── Footage, made with FFmpeg ──

/// A test pattern with a tone, `seconds` long, 320×240 at 30 fps.
fn footage(dir: &Path, name: &str, seconds: u32) -> Option<PathBuf> {
    common::ffmpeg()?;
    let out = dir.join(name);
    let picture = format!("testsrc=size=320x240:rate=30:duration={seconds}");
    let sound = format!("sine=frequency=440:duration={seconds}");
    let done = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i", &picture, "-f", "lavfi", "-i", &sound])
        .args([
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(&out)
        .status()
        .ok()?;
    done.success().then_some(out)
}

// ── The mock relay: words heard, and a channel's library kept as Convex keeps it ──

#[derive(Clone, Debug)]
struct Kept {
    kind: String,
    name: String,
    note: Option<String>,
    archived: bool,
    current: u64,
    versions: Vec<Value>,
}

#[derive(Default)]
struct World {
    base: String,
    objects: BTreeMap<String, Vec<u8>>,
    downloads: Vec<String>,
    /// The team's projects, as the cloud lists them.
    projects: Vec<Value>,
    /// Each Convex call: its path and args.
    convex: Vec<(String, Value)>,
    library: BTreeMap<String, Kept>,
}

type Shared = Arc<StdMutex<World>>;

/// Scribe's words: an officer, then someone answering.
fn scribe() -> Value {
    json!({
        "language_code": "eng",
        "words": [
            {"text": "Hello", "start": 0.1, "end": 0.4, "type": "word", "speaker_id": "speaker_0", "logprob": 0.0},
            {"text": " ", "start": 0.4, "end": 0.5, "type": "spacing"},
            {"text": "there,", "start": 0.5, "end": 0.9, "type": "word", "speaker_id": "speaker_0", "logprob": 0.0},
            {"text": "step", "start": 1.0, "end": 1.3, "type": "word", "speaker_id": "speaker_0", "logprob": 0.0},
            {"text": "outside.", "start": 1.35, "end": 1.8, "type": "word", "speaker_id": "speaker_0", "logprob": 0.0},
            {"text": "Yes", "start": 2.4, "end": 2.6, "type": "word", "speaker_id": "speaker_1", "logprob": 0.0},
            {"text": "officer.", "start": 2.65, "end": 3.2, "type": "word", "speaker_id": "speaker_1", "logprob": -0.1},
        ],
    })
}

async fn transcribe() -> Response {
    Json(scribe()).into_response()
}

async fn health() -> Response {
    Json(json!({ "ok": true, "jobs": false, "voices": "scribe" })).into_response()
}

fn channel(key: &str, title: &str) -> Value {
    json!({ "key": key, "title": title, "youtubeId": "UC123", "archived": false, "group": null })
}

fn item_json(key: &str, kept: &Kept) -> Value {
    json!({
        "key": key,
        "kind": kept.kind,
        "name": kept.name,
        "current": kept.current,
        "latest": kept.versions.len(),
        "note": kept.note,
        "archived": kept.archived,
        "at": 1.0,
    })
}

fn version_json(key: &str, kept: &Kept, n: u64) -> Value {
    let version = &kept.versions[(n - 1) as usize];
    json!({ "key": key, "n": n, "text": version["text"], "reason": version["reason"], "files": version["files"], "at": 1.0 })
}

fn answer(world: &mut World, path: &str, args: &Value) -> Result<Value, String> {
    let key = args["key"].as_str().unwrap_or_default().to_owned();
    Ok(match path {
        "channels:listChannels" => json!([
            channel("case-files", "Case Files"),
            channel("cold-cases", "Cold Cases")
        ]),
        "channels:getChannel" => {
            channel(args["key"].as_str().unwrap_or("case-files"), "Case Files")
        }
        "groups:listGroups" => json!([]),
        "edit:listLibrary" => {
            let kind = args["kind"].as_str().unwrap_or_default();
            let archived = args["archived"] == json!(true);
            Value::Array(
                world
                    .library
                    .iter()
                    .filter(|(_, kept)| kept.kind == kind && (archived || !kept.archived))
                    .map(|(key, kept)| item_json(key, kept))
                    .collect(),
            )
        }
        "edit:libraryVersion" => match world.library.get(&key) {
            None => Value::Null,
            Some(kept) => {
                let n = args["n"].as_u64().unwrap_or(kept.current);
                json!({ "item": item_json(&key, kept), "version": version_json(&key, kept, n) })
            }
        },
        "edit:libraryVersions" => match world.library.get(&key) {
            None => json!([]),
            Some(kept) => Value::Array(
                (1..=kept.versions.len() as u64)
                    .rev()
                    .map(|n| version_json(&key, kept, n))
                    .collect(),
            ),
        },
        "edit:saveLibraryVersion" => {
            let kind = key.split(':').next().unwrap_or_default().to_owned();
            let kept = world.library.entry(key.clone()).or_insert_with(|| Kept {
                kind,
                name: args["name"].as_str().unwrap_or_default().to_owned(),
                note: None,
                archived: false,
                current: 0,
                versions: Vec::new(),
            });
            if let Some(latest) = args["latest"].as_u64() {
                if latest != kept.versions.len() as u64 {
                    return Err("a newer version is kept: read the latest".to_owned());
                }
            }
            kept.versions.push(args.clone());
            if let Some(note) = args["note"].as_str() {
                kept.note = Some(note.to_owned());
            }
            kept.current = kept.versions.len() as u64;
            kept.archived = false;
            json!({ "n": kept.current })
        }
        "edit:archiveLibrary" => {
            if let Some(kept) = world.library.get_mut(&key) {
                kept.archived = args["archived"] == json!(true);
            }
            Value::Null
        }
        "edit:setLibraryCurrent" => {
            if let Some(kept) = world.library.get_mut(&key) {
                kept.current = args["n"].as_u64().unwrap_or(kept.current);
            }
            Value::Null
        }
        "edit:listProjects" => Value::Array(world.projects.clone()),
        other if other.contains(":list") => json!([]),
        _ => Value::Null,
    })
}

async fn convex(State(world): State<Shared>, Json(body): Json<Value>) -> Response {
    let path = body["path"].as_str().unwrap_or_default().to_owned();
    let args = body["args"].clone();
    let mut world = world.lock().unwrap();
    world.convex.push((path.clone(), args.clone()));
    match answer(&mut world, &path, &args) {
        Ok(value) => Json(json!({ "status": "success", "value": value })).into_response(),
        Err(said) => Json(json!({ "status": "error", "errorMessage": said, "errorData": { "code": "conflict", "message": said } }))
            .into_response(),
    }
}

async fn r2(
    State(world): State<Shared>,
    axum::extract::Path(op): axum::extract::Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let world = world.lock().unwrap();
    if op == "list" {
        let under = body["prefix"].as_str().unwrap();
        let objects: Vec<Value> = world
            .objects
            .iter()
            .filter(|(key, _)| key.starts_with(under))
            .map(|(key, bytes)| json!({ "key": key, "size": bytes.len() }))
            .collect();
        return Json(json!({ "objects": objects }));
    }
    let key = body["key"].as_str().unwrap();
    Json(match op.as_str() {
        "url" => json!({"url":format!("{}/objects/{key}",world.base)}),
        "head" => match world.objects.get(key) {
            Some(bytes) => json!({"exists":true,"size":bytes.len()}),
            None => json!({"exists":false}),
        },
        _ => panic!("unexpected R2 operation: {op}"),
    })
}

async fn put_object(
    State(world): State<Shared>,
    axum::extract::Path(key): axum::extract::Path<String>,
    body: axum::body::Bytes,
) -> StatusCode {
    world.lock().unwrap().objects.insert(key, body.to_vec());
    StatusCode::OK
}

async fn get_object(
    State(world): State<Shared>,
    axum::extract::Path(key): axum::extract::Path<String>,
) -> Vec<u8> {
    let mut world = world.lock().unwrap();
    world.downloads.push(key.clone());
    world.objects[&key].clone()
}

async fn mock() -> (String, Shared) {
    let world: Shared = Arc::default();
    let router = Router::new()
        .route("/v1/transcribe", post(transcribe))
        .route("/health", get(health))
        .route("/v1/cloud/convex", post(convex))
        .route("/v1/cloud/r2/{op}", post(r2))
        .route("/objects/{*key}", get(get_object).put(put_object))
        .with_state(Arc::clone(&world));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    world.lock().unwrap().base = base.clone();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (base, world)
}

/// An Edit on a temporary home signed in to the mock relay (a relay token, so a teacher), hearing without waits.
fn open(home: &Home, base: &str) -> Client {
    // The engine keeps one cache folder for the whole process: left to itself it's the first test's home, gone (with
    // the faces the other tests put there) as that test ends.
    edit_engine::util::use_cache_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("s6a4-cache"));
    let client = Client::open(home);
    let app = &client.app;
    app.accounts.configure(|settings| {
        settings.url = base.to_owned();
        settings.relay_token = Some("test-token".to_owned());
        settings.open_browser = false;
        settings.desktop_notices = false;
    });
    app.relay.set_url(base);
    app.relay.set_unchecked_wait(Duration::from_millis(0));
    app.hearing
        .set_timing(|timing| *timing = edit_server::transcribe::Timing::instant());
    app.hearing.set_poll(Duration::from_millis(50));
    client
}

/// The stand-in for Claude: who speaks in each still (speaker 0 on the left, speaker 1 on the right, in every
/// still), and a lesson's check finding nothing wrong. What it was asked is kept.
fn claude(client: &Client) -> Arc<StdMutex<Vec<String>>> {
    let asked: Arc<StdMutex<Vec<String>>> = Arc::default();
    let kept = Arc::clone(&asked);
    client.app.asks.stand_in(Arc::new(
        move |question: &edit_server::ask_claude::Question| {
            kept.lock().unwrap().push(question.label.clone());
            if question.label.contains("seeing who speaks") {
                let lines: Vec<Value> = (0..8)
                    .map(|n| {
                        json!({
                            "n": n,
                            "above": true,
                            "people": [
                                { "who": "speaker_0", "face": [200, 100, 500, 300] },
                                { "who": "speaker_1", "face": [200, 600, 500, 800] },
                            ],
                            "overlays": [],
                        })
                    })
                    .collect();
                return Ok(json!({ "lines": lines }).to_string());
            }
            if question.label.contains("checking a lesson") {
                return Ok(json!({ "conflicts": [], "scope_problems": [] }).to_string());
            }
            Err(format!("{}: not asked of this stand-in", question.label))
        },
    ));
    asked
}

/// Two faces at every sample of `media`'s first `seconds`, as the face detector would keep them.
fn seed_faces(media: &str, seconds: u32) {
    let mut samples = serde_json::Map::new();
    for index in 0..=(seconds as i64 * 2) {
        samples.insert(
            index.to_string(),
            json!([[0.1, 0.2, 0.3, 0.5], [0.6, 0.2, 0.8, 0.5]]),
        );
    }
    let dir = edit_engine::util::media_cache(Path::new(media)).expect("the media cache");
    std::fs::create_dir_all(&dir).unwrap();
    let found = json!({ "samples": samples }).to_string();
    for file in ["faces-yunet-v1.json", "faces-v1.json"] {
        std::fs::write(dir.join(file), &found).unwrap();
    }
}

// ── MCP ──

async fn rpc(client: &Client, path: &str, body: &Value) -> Answer {
    let request = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::HOST, HOST)
        .header("x-edit-token", &client.token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    client.send(request).await
}

/// Tool `name` called as Edit's own agent on project `id`: (failed, its words).
async fn tool(client: &Client, id: &str, name: &str, args: Value) -> (bool, String) {
    let answer = rpc(
        client,
        &format!("/mcp?project={id}&by=edit"),
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": args } }),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let result = answer.json()["result"].clone();
    assert!(result.is_object(), "{}", answer.text());
    let said = result["content"]
        .as_array()
        .map(|content| {
            content
                .iter()
                .filter_map(|item| item["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    (result["isError"] == json!(true), said)
}

async fn ok(client: &Client, id: &str, name: &str, args: Value) -> String {
    let (failed, said) = tool(client, id, name, args).await;
    assert!(!failed, "{name} failed: {said}");
    said
}

async fn refused(client: &Client, id: &str, name: &str, args: Value) -> String {
    let (failed, said) = tool(client, id, name, args).await;
    assert!(failed, "{name} should have failed: {said}");
    said
}

/// The JSON in a tool's words ("captioned 0–3s: {…}").
fn json_after(said: &str) -> Value {
    let at = said
        .find('{')
        .unwrap_or_else(|| panic!("no JSON in: {said}"));
    serde_json::from_str(&said[at..]).unwrap_or_else(|error| panic!("{error}: {said}"))
}

async fn project(client: &Client, id: &str) -> Value {
    let answer = client.get(&format!("/api/projects/{id}")).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let body = answer.json();
    body.get("project").cloned().unwrap_or(body)
}

fn clips_named(project: &Value, prefix: &str) -> Vec<Value> {
    project["clips"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|clip| {
            clip["name"]
                .as_str()
                .is_some_and(|name| name.starts_with(prefix))
        })
        .cloned()
        .collect()
}

fn clip_of<'a>(project: &'a Value, id: &str) -> &'a Value {
    project["clips"]
        .as_array()
        .unwrap()
        .iter()
        .find(|clip| clip["id"] == json!(id))
        .unwrap_or_else(|| panic!("no clip {id}: {project}"))
}

async fn until(what: &str, mut check: impl FnMut() -> bool) {
    let began = Instant::now();
    while !check() {
        assert!(began.elapsed() < PATIENCE, "never happened: {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// A project with `seconds` of footage placed and its words heard through the mock: (client, world, project id,
/// media id, media path, the folder the footage came from).
async fn heard_footage(
    home: &Home,
    seconds: u32,
) -> Option<(Client, Shared, String, String, String, tempfile::TempDir)> {
    let dir = tempfile::tempdir().unwrap();
    let file = footage(dir.path(), "bodycam.mp4", seconds)?;
    let (base, world) = mock().await;
    let client = open(home, &base);
    let id = client.new_project("Captioned").await;
    let answer = client
        .post(
            &format!("/api/projects/{id}/import"),
            json!({ "paths": [file.to_string_lossy()], "place": true }),
        )
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let after = project(&client, &id).await;
    let media = after["media"]
        .as_array()
        .unwrap()
        .iter()
        .find(|one| one["name"] == json!("bodycam.mp4"))
        .unwrap()
        .clone();
    let (media_id, path) = (
        media["id"].as_str().unwrap().to_owned(),
        media["path"].as_str().unwrap().to_owned(),
    );
    let heard = client
        .post(
            &format!("/api/projects/{id}/media/{media_id}/transcribe"),
            json!({}),
        )
        .await;
    assert_eq!(heard.status, StatusCode::OK, "{}", heard.text());
    let app = Arc::clone(&client.app);
    let waiting = path.clone();
    until("the words are heard", || {
        let status = app.media.status(&waiting);
        assert_ne!(
            status.transcript,
            Stage::Failed,
            "{:?}",
            status.transcript_error
        );
        status.transcript == Stage::Ready
    })
    .await;
    Some((client, world, id, media_id, path, dir))
}

// ── Speaker captions ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn speaker_captions_go_under_whoever_says_them_and_are_laid_out_again() {
    let home = Home::new();
    let Some((client, _world, id, _media, path, _dir)) = heard_footage(&home, 4).await else {
        eprintln!("skipped: no FFmpeg");
        return;
    };
    seed_faces(&path, 4);
    let asked = claude(&client);

    let said = ok(
        &client,
        &id,
        "caption_speakers",
        json!({ "start": 0, "end": 4 }),
    )
    .await;
    assert!(said.starts_with("captioned 0–4s: "), "{said}");
    let summary = json_after(&said);
    assert_eq!(summary["lines"], 2, "{summary}");
    assert_eq!(summary["placed"], 2, "{summary}");
    assert_eq!(
        summary["under_the_speakers_face"], 2,
        "two people on screen: each caption says who's talking: {summary}"
    );
    assert!(asked
        .lock()
        .unwrap()
        .iter()
        .any(|label| label.contains("seeing who speaks")));
    let stills = home.path().join("agent/workspace/captions").join(&id);
    assert!(
        stills.join("still-0.jpg").is_file(),
        "the stills Claude saw are kept"
    );
    assert!(stills.join("answer.json").is_file());

    let after = project(&client, &id).await;
    let captions = clips_named(&after, "Caption ·");
    assert_eq!(captions.len(), 2, "{after}");
    let first = &captions[0];
    assert_eq!(first["type"], "text");
    assert_eq!(first["animation"]["preset"], "words");
    assert_eq!(first["word_times"].as_array().unwrap().len(), 4, "{first}");
    assert!(
        first["text"].as_str().unwrap().starts_with("Hello there"),
        "{first}"
    );
    // Under the left face (x 0.1–0.3 of a 320-wide picture fitted to the frame): left of the middle, below its chin.
    let x = first["transform"]["x"].as_f64().unwrap();
    assert!(x < 0.0, "{first}");
    let second = &captions[1];
    assert!(second["transform"]["x"].as_f64().unwrap() > 0.0, "{second}");

    // A second run replaces the first.
    ok(
        &client,
        &id,
        "caption_speakers",
        json!({ "start": 0, "end": 4 }),
    )
    .await;
    let again = clips_named(&project(&client, &id).await, "Caption ·");
    assert_eq!(again.len(), 2);
    assert!(
        again
            .iter()
            .all(|one| one["id"] != first["id"] && one["id"] != second["id"]),
        "{again:?}"
    );

    // Laid out again: one asked for bottom middle, the other left to its face.
    let bottom_id = again[0]["id"].as_str().unwrap().to_owned();
    let said = ok(
        &client,
        &id,
        "place_captions",
        json!({ "under": { (bottom_id.clone()): "bottom" } }),
    )
    .await;
    let report = json_after(&said);
    assert_eq!(report["captions"], 2, "{report}");
    let after = project(&client, &id).await;
    let moved = clip_of(&after, &bottom_id);
    let height = after["settings"]["height"].as_f64().unwrap();
    assert!(
        (moved["transform"]["x"].as_f64().unwrap()).abs() < 1.0,
        "{moved}"
    );
    assert!(
        moved["transform"]["y"].as_f64().unwrap() > 0.3 * height,
        "{moved}"
    );
    let said = refused(
        &client,
        &id,
        "place_captions",
        json!({ "under": { "c1": "middle" } }),
    )
    .await;
    assert!(said.contains("\"bottom\", \"auto\""), "{said}");

    // The route says the same as the tool; a project that isn't there is a 404.
    let answer = client
        .post(
            &format!("/api/projects/{id}/captions"),
            json!({ "start": 0, "end": 4 }),
        )
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    assert_eq!(answer.json()["placed"], 2);
    let gone = client
        .post("/api/projects/p-none/captions", json!({}))
        .await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
    let shape = client
        .post(
            &format!("/api/projects/{id}/captions"),
            json!({ "start": "zero" }),
        )
        .await;
    assert_eq!(
        shape.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        shape.text()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_said_is_nothing_captioned() {
    let home = Home::new();
    let (base, _world) = mock().await;
    let client = open(&home, &base);
    let id = client.new_project("Quiet").await;
    let said = refused(&client, &id, "caption_speakers", json!({})).await;
    assert!(
        said.contains("No speech in that part of the timeline"),
        "{said}"
    );
    let said = ok(&client, &id, "place_captions", json!({})).await;
    assert_eq!(json_after(&said)["captions"], 0);
    let answer = client
        .post(&format!("/api/projects/{id}/captions"), json!({}))
        .await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.text());
    assert!(answer.text().contains("No speech"), "{}", answer.text());
}

// ── Tracking and framing ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_blur_follows_a_box_and_a_short_follows_its_subject() {
    let home = Home::new();
    let Some((client, _world, id, _media, path, _dir)) = heard_footage(&home, 4).await else {
        eprintln!("skipped: no FFmpeg");
        return;
    };
    seed_faces(&path, 4);
    // A blur over the footage's first two seconds, on a track above it.
    let blur_id = client
        .app
        .store
        .update(&id, "test", |project| {
            let track = "v-blur".to_owned();
            project.tracks.push(
                serde_json::from_value(json!({ "id": track, "kind": "video" })).map_err(|error| error.to_string())?,
            );
            let id = project.fresh_id("c");
            let clip: edit_core::Clip = serde_json::from_value(json!({
                "id": id, "track": track, "start": 0, "duration": 60, "name": "Blur · plate",
                "type": "adjustment", "blur": { "radius": 30.0, "width": 200.0, "height": 120.0, "shape": "rect" },
            }))
            .map_err(|error| error.to_string())?;
            project.clips.push(clip);
            Ok(id)
        })
        .unwrap()
        .1;
    let said = ok(
        &client,
        &id,
        "track_region",
        json!({ "time": 0.5, "box": [700, 400, 1100, 700], "follow": blur_id, "target": "blur", "purpose": "label" }),
    )
    .await;
    assert!(said.contains("now follows the box"), "{said}");
    let after = project(&client, &id).await;
    let blur = clip_of(&after, &blur_id);
    assert!(
        blur["keyframes"]["blur.x"].as_array().unwrap().len() >= 2,
        "{blur}"
    );
    assert_eq!(blur["blur"]["purpose"], "label", "{blur}");
    let said = refused(
        &client,
        &id,
        "track_region",
        json!({ "time": 0.5, "box": [1, 2, 3], "follow": blur_id }),
    )
    .await;
    assert_eq!(said, "box is [x0, y0, x1, y1]");
    let said = refused(
        &client,
        &id,
        "track_region",
        json!({ "time": 0.5, "box": [0, 0, 10, 10], "follow": blur_id, "purpose": "plate" }),
    )
    .await;
    assert!(said.contains("purpose is one of"), "{said}");

    // Landscape: reframe is a Short's.
    let said = refused(&client, &id, "reframe", json!({})).await;
    assert!(said.contains("9:16"), "{said}");
    client
        .app
        .store
        .update(&id, "test", |project| {
            project.settings.width = 1080;
            project.settings.height = 1920;
            Ok(())
        })
        .unwrap();
    let said = ok(&client, &id, "reframe", json!({})).await;
    assert!(said.contains("filled ×"), "{said}");
    assert!(said.contains("faces in 100% of it"), "{said}");
    let after = project(&client, &id).await;
    let footage = after["clips"]
        .as_array()
        .unwrap()
        .iter()
        .find(|clip| clip["type"] == "video")
        .unwrap();
    // A 4:3 picture fitted to 1080 wide, filled to 1920 tall: 1920 / 810.
    let scale = footage["transform"]["scale"].as_f64().unwrap();
    assert!((scale - 1920.0 / 810.0).abs() < 0.01, "{footage}");
    // The biggest face, on the left of the picture, is brought to the middle: the picture moves right.
    assert!(
        footage["transform"]["x"].as_f64().unwrap() > 0.0,
        "{footage}"
    );
    let said = ok(
        &client,
        &id,
        "reframe",
        json!({ "centres": [{ "time": 0.5, "x": 0.5 }] }),
    )
    .await;
    assert!(said.contains("your 1 centre"), "{said}");
    let said = refused(
        &client,
        &id,
        "reframe",
        json!({ "centres": [{ "time": 0.5, "x": 2 }] }),
    )
    .await;
    assert!(said.contains("each of centres"), "{said}");
}

// ── extend_clip ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cut_that_clips_a_word_gets_its_time_back() {
    let home = Home::new();
    let Some((client, _world, id, _media, _path, _dir)) = heard_footage(&home, 4).await else {
        eprintln!("skipped: no FFmpeg");
        return;
    };
    let said = ok(&client, &id, "extend_clip", json!({})).await;
    assert_eq!(said, "no cut clips a word");
    // Both halves of the footage cut at 1.5 s, in the middle of "outside." (1.35–1.8 s), the rest after it.
    let (sound, picture) = client
        .app
        .store
        .update(&id, "test", |project| {
            let mut sound = String::new();
            let mut picture = String::new();
            for clip in &mut project.clips {
                clip.duration = 45;
                match clip.content {
                    edit_core::ClipContent::Audio { .. } => sound.clone_from(&clip.id),
                    _ => picture.clone_from(&clip.id),
                }
            }
            Ok((sound, picture))
        })
        .unwrap()
        .1;
    let said = refused(&client, &id, "extend_clip", json!({ "seconds": 3 })).await;
    assert!(said.contains("at most 1"), "{said}");
    let said = ok(&client, &id, "extend_clip", json!({})).await;
    let report = json_after(&said);
    let cut = &report["cuts"][0];
    assert_eq!(cut["clip"], json!(sound), "{report}");
    assert_eq!(cut["side"], "out");
    assert!(
        report["then"]
            .as_str()
            .unwrap()
            .starts_with("add_subtitles over each span"),
        "{report}"
    );
    let after = project(&client, &id).await;
    let heard = clip_of(&after, &sound)["duration"].as_i64().unwrap();
    assert!(
        (55..=60).contains(&heard),
        "the word ends by 1.85 s: {heard}"
    );
    assert_eq!(
        clip_of(&after, &picture)["duration"].as_i64().unwrap(),
        heard,
        "its picture goes with it"
    );
    // Whole again: nothing left to put back.
    assert_eq!(
        ok(&client, &id, "extend_clip", json!({})).await,
        "no cut clips a word"
    );
}

// ── Waiting on smoothing ──

#[tokio::test]
async fn project_reads_and_review_only_report_active_background_work() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Background").await;
    let download =
        edit_server::coming::begin(&client.app, edit_server::coming::Kind::Link, &id, "source");
    download.say("downloading a source, 35%");
    for name in ["get_project", "get_edit_context", "review_edit"] {
        let report = json_after(&ok(&client, &id, name, json!({})).await);
        let line = report["background"].as_str().unwrap();
        assert!(line.contains("35%") && line.contains("60 s"), "{line}");
        if name == "review_edit" {
            assert_eq!(report["subtitle_coverage"]["checked_words"], 0);
        }
    }
    drop(download);
    let report = json_after(&ok(&client, &id, "get_project", json!({})).await);
    assert!(report.get("background").is_none());
}

#[tokio::test]
async fn wait_knows_smoothing() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Smooth").await;
    let said = ok(&client, &id, "wait", json!({ "for": ["smooth"] })).await;
    assert_eq!(said, "nothing of that is running: go on");
}

// ── The library, teaching and the channel's places ──

/// What's drafted on one video is answered with what's like it from the channel's others, never kept (Dec 26: the same
/// asks came back on video after video).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_draft_is_told_what_other_videos_asked_for() {
    let home = Home::new();
    let (base, world) = mock().await;
    let client = open(&home, &base);
    let _asked = claude(&client);
    let id = client.new_project("Case 10").await;
    client
        .app
        .store
        .update(&id, "test", |project| {
            project.channel = Some("case-files".to_owned());
            Ok(())
        })
        .unwrap();
    {
        let mut world = world.lock().unwrap();
        world.projects = vec![json!({
            "projectId": "p2-2", "name": "Case 9", "rev": 1, "updatedAt": 1,
            "summary": { "channel": "case-files", "style": "video" },
        })];
        let draft = json!({ "savedAt": 5, "effects": [], "lessons": [
            { "name": "officer-captions", "lane": "edit", "text": "Every officer line has a caption.", "said": "we need captions on the officers", "at": 1_796_651_207_357_u64 },
            { "name": "map-dates", "lane": "edit", "text": "The date sits over the map.", "said": "date on the map", "at": 1 },
        ] });
        world.objects.insert(
            "edit/drafts/p2-2.json".to_owned(),
            draft.to_string().into_bytes(),
        );
    }
    edit_server::cloud_projects::start(&client.app);
    let said = ok(
        &client,
        &id,
        "draft_teaching",
        json!({ "lessons": [
            { "name": "captions", "lane": "edit", "text": "Caption every officer line.", "said": "caption the officers" },
        ] }),
    )
    .await;
    assert!(
        said.contains("ASKED FOR ON OTHER VIDEOS")
            && said.contains("\"Case 9\"")
            && said.contains("we need captions on the officers")
            && !said.contains("date on the map"),
        "{said}"
    );
    assert!(said.contains("p2-2 \"Case 9\""), "{said}");

    // Kept as a repeat for both videos' words, without the rest of the draft.
    ok(
        &client,
        &id,
        "draft_teaching",
        json!({ "lessons": [
            { "name": "outro-length", "lane": "edit", "text": "The outro is short.", "said": "short outro" },
        ] }),
    )
    .await;
    let said = ok(
        &client,
        &id,
        "teach_drafted",
        json!({ "repeats": [{ "name": "captions", "videos": ["p2-2"] }] }),
    )
    .await;
    assert!(said.contains("Remembered as captions"), "{said}");
    {
        let world = world.lock().unwrap();
        let kept = &world.library["skill:@case-files--edit/captions"].versions[0];
        let reason = kept["reason"].as_str().unwrap();
        assert!(
            reason.starts_with("Asked for on 2 videos: ")
                && reason.contains("caption the officers")
                && reason.contains("we need captions on the officers"),
            "{reason}"
        );
        assert!(!world
            .library
            .contains_key("skill:@case-files--edit/outro-length"));
    }

    // One nobody else asked for isn't a repeat, and one that would replace a lesson waits, with why.
    let said = ok(
        &client,
        &id,
        "teach_drafted",
        json!({ "repeats": [{ "name": "outro-length", "videos": ["p2-2"] }] }),
    )
    .await;
    assert!(
        said.contains("Nothing was kept") && said.contains("asked for nothing like it"),
        "{said}"
    );
    ok(
        &client,
        &id,
        "draft_teaching",
        json!({ "lessons": [
            { "name": "captions", "lane": "edit", "text": "No officer line has a caption.", "said": "no captions on officers" },
        ] }),
    )
    .await;
    let said = ok(
        &client,
        &id,
        "teach_drafted",
        json!({ "repeats": [{ "name": "captions", "videos": ["p2-2"] }] }),
    )
    .await;
    assert!(said.contains("nothing is changed"), "{said}");
    let draft = std::fs::read_to_string(
        home.path()
            .join("projects")
            .join(format!("{id}.draft.json")),
    )
    .unwrap();
    assert!(
        draft.contains("is taught already, and says: Caption every officer line."),
        "{draft}"
    );
    let answer = client.get("/api/host/lessons/waiting").await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_channel_keeps_its_lessons_drafts_and_add_ons() {
    let home = Home::new();
    let (base, world) = mock().await;
    let client = open(&home, &base);
    let asked = claude(&client);
    let id = client.new_project("Teaching").await;

    // Not a channel's project: nothing is kept from it.
    let said = refused(
        &client,
        &id,
        "remember",
        json!({ "skill": "pacing", "text": "Cut on every sentence.", "reason": "the person said cut tighter" }),
    )
    .await;
    assert!(said.contains("isn't a channel's"), "{said}");

    client
        .app
        .store
        .update(&id, "test", |project| {
            project.channel = Some("case-files".to_owned());
            Ok(())
        })
        .unwrap();
    let said = ok(
        &client,
        &id,
        "remember",
        json!({ "skill": "pacing", "text": "Cut on every sentence.", "reason": "the person said cut tighter" }),
    )
    .await;
    assert!(
        said.starts_with("Remembered as pacing (version 1) in this channel's edit style"),
        "{said}"
    );
    assert!(
        world
            .lock()
            .unwrap()
            .library
            .contains_key("skill:@case-files--edit/pacing"),
        "kept as the channel's own"
    );
    assert!(asked
        .lock()
        .unwrap()
        .iter()
        .any(|label| label.contains("checking a lesson")));

    // It reads back, and a change keeps the rest.
    let said = ok(&client, &id, "read_skill", json!({ "name": "pacing" })).await;
    assert!(said.contains("Cut on every sentence."), "{said}");
    let said = ok(
        &client,
        &id,
        "remember",
        json!({ "skill": "pacing", "change": [{ "old": "Cut on every sentence.", "new": "Cut on every sentence. Hold a reaction for a beat." }], "reason": "the person said let reactions land" }),
    )
    .await;
    assert!(said.starts_with("Changed pacing (version 2)"), "{said}");
    let said = ok(&client, &id, "read_skill", json!({ "name": "pacing" })).await;
    assert!(
        said.contains("Cut on every sentence.") && said.contains("Hold a reaction"),
        "{said}"
    );

    // The library lists it; put away, it's gone from the list.
    ok(&client, &id, "library", json!({ "kind": "sound" })).await;
    let said = ok(
        &client,
        &id,
        "archive_in_library",
        json!({ "kind": "skill", "name": "pacing" }),
    )
    .await;
    assert!(said.contains("pacing"), "{said}");
    assert!(world.lock().unwrap().library["skill:@case-files--edit/pacing"].archived);

    // A draft, then taught: each lesson kept in its own lane.
    let said = ok(
        &client,
        &id,
        "draft_teaching",
        json!({ "lessons": [
            { "name": "captions", "lane": "edit", "text": "Caption every officer line.", "said": "caption the officers" },
            { "name": "hooks", "lane": "script", "text": "Open on the call.", "said": "start scripts on the 911 call" },
        ] }),
    )
    .await;
    assert!(
        said.contains("captions") && said.contains("hooks"),
        "{said}"
    );
    assert!(home
        .path()
        .join("projects")
        .join(format!("{id}.draft.json"))
        .is_file());
    let said = ok(&client, &id, "teach_drafted", json!({})).await;
    assert!(said.contains("captions"), "{said}");
    assert!(
        said.contains("Kept as hooks (version 1)") && said.contains("script style"),
        "{said}"
    );
    assert!(!said.contains("Left in the draft"), "{said}");
    assert!(world
        .lock()
        .unwrap()
        .library
        .contains_key("skill:@case-files--script/hooks"));
    assert!(world
        .lock()
        .unwrap()
        .library
        .contains_key("skill:@case-files--edit/captions"));

    // An add-on set for the channel is kept as its own skill.
    let said = ok(
        &client,
        &id,
        "set_addon",
        json!({ "name": "muted-words", "on": true, "settings": { "words": ["damn"] }, "reason": "the person said mute damn too" }),
    )
    .await;
    assert!(said.contains("muted-words"), "{said}");
    assert!(
        world
            .lock()
            .unwrap()
            .library
            .keys()
            .any(|key| key.starts_with("skill:@case-files--edit/addon-muted-words")),
        "{:?}",
        world.lock().unwrap().library.keys().collect::<Vec<_>>()
    );

    // The other channels, by name.
    let said = ok(&client, &id, "other_channels", json!({})).await;
    assert!(
        said.contains("cold-cases") || said.contains("Cold Cases"),
        "{said}"
    );
    assert!(
        !said.contains("Case Files ("),
        "this channel isn't another: {said}"
    );

    // channel_uses reads the channel's other edits: none here (the cloud's projects are off).
    let (_, said) = tool(&client, &id, "channel_uses", json!({})).await;
    assert!(!said.is_empty());

    let calls: Vec<String> = world
        .lock()
        .unwrap()
        .convex
        .iter()
        .map(|(path, _)| path.clone())
        .collect();
    assert!(
        calls.iter().any(|path| path == "edit:saveLibraryVersion"),
        "{calls:?}"
    );
    assert!(
        calls.iter().any(|path| path == "edit:archiveLibrary"),
        "{calls:?}"
    );
}

#[tokio::test]
async fn effect_specs_round_trip_through_the_library_and_project_tools() {
    let home = Home::new();
    let (base, world) = mock().await;
    let client = open(&home, &base);
    let asked = claude(&client);
    let id = client.new_project("Graphics").await;
    client
        .app
        .store
        .update(&id, "test", |project| {
            project.channel = Some("case-files".into());
            Ok(())
        })
        .unwrap();
    let root = edit_server::effects::root(&client.app.store, &id);
    let source = root.join("date");
    std::fs::create_dir_all(&source).unwrap();
    let page = r#"<script>const SETTINGS={date:'May 3', x:0.25, picture:"a.png"};
        window.duration=2; window.ready=Promise.resolve();
        window.seek=()=>{document.body.textContent=SETTINGS.date};</script>"#;
    std::fs::write(source.join("scene.html"), page).unwrap();
    std::fs::write(source.join("a.png"), "picture").unwrap();
    let save = json!({"kind":"effect","name":"date","category":"titles","note":"The date","brief":"Set date to the day in the story"});
    ok(&client, &id, "save_to_library", save.clone()).await;
    assert_eq!(
        std::fs::read_to_string(source.join("scene.html")).unwrap(),
        page
    );
    for file in ["spec.json", "values.json"] {
        assert!(source.join(file).is_file());
    }
    let read = json!({"kind":"effect","name":"date"});
    let said = ok(&client, &id, "library", read.clone()).await;
    assert!(
        said.contains("May 3") && !said.contains("window.seek") && !said.contains("0.25"),
        "{said}"
    );
    assert_eq!(
        world.lock().unwrap().downloads.len(),
        3,
        "only page and sidecars, no picture"
    );
    let full = ok(
        &client,
        &id,
        "library",
        json!({"name":"date","kind":"effect","detail":"source"}),
    )
    .await;
    assert!(full.contains("window.seek"));
    let failed = refused(
        &client,
        &id,
        "use_from_library",
        json!({"kind":"effect","name":"date","as":"event","values":{"picture":"missing.jpg"}}),
    )
    .await;
    assert!(failed.contains("missing.jpg"), "{failed}");
    let event = root.join("event");
    assert!(
        !event.exists(),
        "failed setup cannot leave half an instance"
    );
    let imported = ok(
        &client,
        &id,
        "use_from_library",
        json!({"kind":"effect","name":"date","as":"event","values":{"date":"May 6"}}),
    )
    .await;
    assert!(!imported.contains("window.seek") && imported.contains("May 6"));
    assert_eq!(
        std::fs::read_to_string(event.join("a.png")).unwrap(),
        "picture"
    );
    let origin: Value =
        serde_json::from_slice(&std::fs::read(event.join(edit_server::effects::FROM)).unwrap())
            .unwrap();
    assert_eq!(origin["name"], "date");
    assert_eq!(origin["n"], 1);
    let inspect = ok(
        &client,
        &id,
        "effect_settings",
        json!({"name":"event","detail":"controls"}),
    )
    .await;
    let info: Value = serde_json::from_str(&inspect).unwrap();
    assert_eq!(info["values"]["date"], "May 6");
    assert_eq!(info["values"]["x"], 0.25);
    let patch =
        json!({"name":"event","revision":info["revision"],"values":{"date":"May 7","x":0.8}});
    ok(&client, &id, "effect_settings", patch.clone()).await;
    assert!(refused(&client, &id, "effect_settings", patch)
        .await
        .contains("changed"));
    let saved = std::fs::read_to_string(event.join("scene.html")).unwrap();
    assert!(saved.contains("May 7") && saved.contains("0.8"));
    assert_eq!(
        std::fs::read_to_string(source.join("scene.html")).unwrap(),
        page
    );
    assert!(refused(&client, &id, "save_to_library", save.clone())
        .await
        .contains("base_version"));
    let mut update = save;
    update["name"] = json!("event");
    update["as"] = json!("date");
    update["base_version"] = json!(1);
    ok(&client, &id, "save_to_library", update.clone()).await;
    assert!(refused(&client, &id, "save_to_library", update)
        .await
        .contains("latest version 2"));
    let latest = ok(&client, &id, "library", read).await;
    assert!(latest.contains("May 7"), "{latest}");
    let first = ok(
        &client,
        &id,
        "use_from_library",
        json!({"kind":"effect","name":"date","as":"original","version":1}),
    )
    .await;
    assert!(first.contains("May 3"), "{first}");

    // Both copies see the original values, even if the first one changes them.
    let downloads = || world.lock().unwrap().downloads.len();
    let before = downloads();
    let copy = |dest: &str| {
        json!({
            "tool":"use_from_library","args":{"kind":"effect","name":"date","as":dest}
        })
    };
    let mut edited = copy("edited");
    edited["args"]["values"] = json!({"date":"July 5"});
    ok(
        &client,
        &id,
        "batch",
        json!({"calls":[edited, copy("untouched")]}),
    )
    .await;
    assert_eq!(
        downloads() - before,
        4,
        "one download of the four original files"
    );
    let value = |name: &str| {
        let bytes = std::fs::read(root.join(name).join("values.json")).unwrap();
        serde_json::from_slice::<Value>(&bytes).unwrap()["date"].clone()
    };
    assert_eq!(value("edited"), "July 5");
    assert_eq!(value("untouched"), "May 7");
    std::fs::write(root.join("edited/a.png"), "changed").unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("untouched/a.png")).unwrap(),
        "picture"
    );

    // A new batch, a different version or an intervening tool each needs its own read.
    let before = downloads();
    let first_copy = |dest: &str| {
        let mut call = copy(dest);
        call["args"]["version"] = json!(1);
        call
    };
    ok(
        &client,
        &id,
        "batch",
        json!({"calls":[
            copy("new-batch"), first_copy("earlier"),
            {"tool":"get_project","args":{}}, first_copy("after")
        ]}),
    )
    .await;
    assert_eq!(downloads() - before, 12);
    assert_eq!(value("new-batch"), "May 7");
    assert_eq!(value("earlier"), "May 3");
    assert_eq!(value("after"), "May 3");
    assert!(
        asked.lock().unwrap().is_empty(),
        "reading and changing settings never calls another model"
    );
}

#[tokio::test]
async fn signed_out_the_library_says_so() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Signed out").await;
    let said = refused(&client, &id, "library", json!({ "kind": "sound" })).await;
    assert!(said.contains("signed in"), "{said}");
    let said = refused(
        &client,
        &id,
        "remember",
        json!({ "skill": "pacing", "text": "Cut.", "reason": "said" }),
    )
    .await;
    assert!(said.contains("signed in"), "{said}");
}

// ── Covering a cut-in ──

#[tokio::test]
async fn cover_checks_its_input_before_touching_the_timeline() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Pending").await;
    let said = refused(&client, &id, "cover_cut_in", json!({})).await;
    assert!(said.contains("missing field `cut_in`"), "{said}");
    assert!(client.app.store.get(&id).unwrap().project.clips.is_empty());
}

// ── What an effect is given: footage, its sound, and points followed ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_effect_is_given_its_footage_its_sound_and_a_followed_point() {
    let home = Home::new();
    let Some((client, _world, id, media, _path, _dir)) = heard_footage(&home, 4).await else {
        eprintln!("skipped: no FFmpeg");
        return;
    };
    let dir = client
        .app
        .store
        .uploads_dir(&id)
        .join("effects")
        .join("pulse");
    let said = ok(
        &client,
        &id,
        "effect_footage",
        json!({ "name": "pulse", "media_id": media, "start": 0.5, "end": 2.5 }),
    )
    .await;
    assert!(
        said.starts_with(&format!("2.00 s of {media} from 0.50 s, in effects/pulse/")),
        "{said}"
    );
    for file in ["bodycam.mp4", "bodycam.levels.js", "bodycam.wave.js"] {
        assert!(dir.join(file).is_file(), "{file} missing: {said}");
        assert!(
            said.contains(&format!("\"{file}\"")),
            "{file} not said: {said}"
        );
    }
    let levels = std::fs::read_to_string(dir.join("bodycam.levels.js")).unwrap();
    let body = levels
        .trim()
        .strip_prefix("(window.levels = window.levels || {})[\"bodycam\"] = ")
        .and_then(|rest| rest.strip_suffix(';'))
        .unwrap_or_else(|| panic!("{levels}"));
    let levels: Value = serde_json::from_str(body).unwrap();
    // Two seconds at the project's 30 fps, a steady tone: every frame heard, 16 bands each.
    let frames = levels["frames"].as_u64().unwrap();
    assert!((59..=60).contains(&frames), "{levels}");
    let rms = levels["rms"].as_array().unwrap();
    assert_eq!(rms.len() as u64, frames);
    assert!(rms.iter().all(|one| one.as_f64().unwrap() > 0.3), "{rms:?}");
    assert!(levels["bands"].as_array().unwrap().iter().all(|bands| bands
        .as_array()
        .unwrap()
        .len()
        == 16));
    let wave = std::fs::read_to_string(dir.join("bodycam.wave.js")).unwrap();
    assert!(
        wave.starts_with("(window.waves = window.waves || {})[\"bodycam\"] = { rate: "),
        "{wave}"
    );
    // Its own file is the stretch asked for (two seconds, no sound).
    let probe = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration:stream=codec_type",
            "-of",
            "json",
        ])
        .arg(dir.join("bodycam.mp4"))
        .output();
    if let Some(probe) = probe.ok().filter(|out| out.status.success()) {
        let probe: Value = serde_json::from_slice(&probe.stdout).unwrap();
        let seconds: f64 = probe["format"]["duration"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!((seconds - 2.0).abs() < 0.1, "{probe}");
        assert!(
            probe["streams"]
                .as_array()
                .unwrap()
                .iter()
                .all(|one| one["codec_type"] == json!("video")),
            "{probe}"
        );
    }
    // A stretch the media hasn't, and a picture's own name, are refused.
    let wrong = refused(
        &client,
        &id,
        "effect_footage",
        json!({ "name": "pulse", "media_id": media, "start": 4.5, "end": 9.0 }),
    )
    .await;
    assert!(wrong.contains("start and end are seconds of"), "{wrong}");
    let bad = refused(
        &client,
        &id,
        "effect_footage",
        json!({ "name": "Pulse!", "media_id": media }),
    )
    .await;
    assert!(
        bad.contains("lower-case letters, digits and hyphens"),
        "{bad}"
    );

    // A point followed through the footage needs the effect's page first.
    let point = json!([{ "name": "centre", "box": [860, 440, 1060, 640] }]);
    let early = refused(
        &client,
        &id,
        "effect_track",
        json!({ "name": "follow", "time": 0.5, "points": point }),
    )
    .await;
    assert!(early.contains("write its scene.html first"), "{early}");
    let follow = client
        .app
        .store
        .uploads_dir(&id)
        .join("effects")
        .join("follow");
    std::fs::create_dir_all(&follow).unwrap();
    std::fs::write(follow.join("scene.html"), "<!doctype html><p>follow</p>").unwrap();
    let named = refused(
        &client,
        &id,
        "effect_track",
        json!({ "name": "follow", "time": 0.5, "points": [{ "name": "Centre Box", "box": [860, 440, 1060, 640] }] }),
    )
    .await;
    assert!(named.contains("a short lower-case word"), "{named}");
    let tracked = ok(
        &client,
        &id,
        "effect_track",
        json!({ "name": "follow", "time": 0.5, "from": 0.0, "to": 2.0, "points": point, "as": "lamp" }),
    )
    .await;
    assert!(
        tracked.starts_with("effects/follow/lamp.track.js: centre over 0.00–2.00 s of "),
        "{tracked}"
    );
    let script = std::fs::read_to_string(follow.join("lamp.track.js")).unwrap();
    let data = script
        .lines()
        .find_map(|line| line.strip_prefix("(window.tracks = window.tracks || {})[\"lamp\"] = "))
        .and_then(|rest| rest.strip_suffix(';'))
        .unwrap_or_else(|| panic!("{script}"));
    let data: Value = serde_json::from_str(data).unwrap();
    assert_eq!(data["frames"], json!(60), "{data}");
    let centre = &data["points"]["centre"];
    for key in ["x", "y", "w", "h"] {
        assert_eq!(centre[key].as_array().unwrap().len(), 60, "{key}: {data}");
    }
    // The box given is where it starts: its centre, at the size given.
    let at = 15;
    assert!(
        (centre["x"][at].as_f64().unwrap() - 960.0).abs() < 40.0,
        "{data}"
    );
    assert!(
        (centre["y"][at].as_f64().unwrap() - 540.0).abs() < 40.0,
        "{data}"
    );
    assert!(
        (centre["w"][at].as_f64().unwrap() - 200.0).abs() < 20.0,
        "{data}"
    );
}
