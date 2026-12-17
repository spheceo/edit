//! Slice 6a-5: footage watched (`watch_footage`, `POST /watch`), a time found on the camera's own clock
//! (`find_camera_time`), the review's notes fixed, left, answered and reopened and the edit shared for review (the six
//! review tools), the picture beneath an effect rendered from the timeline (`effect_beneath`), a sound made from its
//! code in Chrome (`make_sound`), and the teaching queue started and stopped with the server. Everything answers from
//! a mock relay (words heard, Convex, R2) in this process and a stand-in for Claude and for the words-on-screen reader;
//! each Edit runs on a temporary home. Tests that need FFmpeg or Chrome skip without them.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice
)]

mod common;

use std::collections::{BTreeSet, HashMap};
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use common::{Answer, Client, Home, HOST};
use edit_engine::screen_text::{Seen, Texts};
use edit_server::effect_tools::{self, Call, Content};
use edit_server::exports::ExportRecord;
use edit_server::media::Stage;
use edit_server::{camera_clock, effects, teaching};
use serde_json::{json, Value};

/// What a test waits for at most.
const PATIENCE: Duration = Duration::from_secs(120);

fn now_ms() -> u64 {
    u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

// ── Footage, made with FFmpeg ──

/// A test pattern with a tone, `seconds` long, 320×240 at 30 fps.
fn footage(dir: &FsPath, name: &str, seconds: u32) -> Option<PathBuf> {
    common::ffmpeg()?;
    std::fs::create_dir_all(dir).unwrap();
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

/// The grey picture of `file` at `seconds`, `width`×`height` (FFmpeg scales it), as bytes.
fn grey_at(file: &FsPath, seconds: f64, crop: Option<&str>, width: u32, height: u32) -> Vec<u8> {
    let mut filter = String::new();
    if let Some(crop) = crop {
        filter.push_str(crop);
        filter.push(',');
    }
    filter.push_str(&format!("scale={width}:{height},format=gray"));
    let out = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-ss"])
        .arg(format!("{seconds:.3}"))
        .arg("-i")
        .arg(file)
        .args(["-frames:v", "1", "-vf", &filter, "-f", "rawvideo", "-"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

/// How far apart two grey pictures are: the mean difference of their pixels (0–255).
fn apart(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b)
        .map(|(x, y)| f64::from(x.abs_diff(*y)))
        .sum::<f64>()
        / a.len() as f64
}

/// A file's length and its streams' kinds, as FFprobe says them.
fn probed(file: &FsPath) -> (f64, Vec<String>) {
    let out = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration:stream=codec_type",
            "-of",
            "json",
        ])
        .arg(file)
        .output()
        .unwrap();
    let probe: Value = serde_json::from_slice(&out.stdout).unwrap();
    let seconds = probe["format"]["duration"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let kinds = probe["streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|one| one["codec_type"].as_str().unwrap().to_owned())
        .collect();
    (seconds, kinds)
}

// ── The mock relay: words heard, Convex's reviews and notes, and R2 ──

#[derive(Default)]
struct World {
    base: String,
    calls: Vec<(String, Value)>,
    objects: HashMap<String, Vec<u8>>,
    uploads: HashMap<String, HashMap<u64, Vec<u8>>>,
    creates: u32,
    versions: HashMap<String, i64>,
    open: HashMap<String, Value>,
    review_notes: Vec<Value>,
    edit_notes: Vec<Value>,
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

fn answer(world: &mut World, path: &str, args: &Value) -> Value {
    let source = args["sourceId"].as_str().unwrap_or_default().to_owned();
    let note_of = |world: &mut World, id: &Value| -> Option<usize> {
        world
            .review_notes
            .iter()
            .position(|note| note["noteId"] == *id)
    };
    match path {
        "reviews:publish" => {
            let version = {
                let version = world.versions.entry(source.clone()).or_insert(0);
                *version += 1;
                *version
            };
            let url = format!("https://review.test/r/c{version}x");
            world.open.insert(
                source.clone(),
                json!({ "reviewId": format!("rev-{source}"), "sourceId": source, "url": url, "approved": null }),
            );
            json!({ "reviewId": format!("rev-{source}"), "url": url, "version": version })
        }
        "reviews:changes" => {
            let cursor = usize::try_from(args["cursor"].as_u64().unwrap_or(0)).unwrap();
            let notes: Vec<Value> = world.review_notes.iter().skip(cursor).cloned().collect();
            json!({ "notes": notes, "cursor": world.review_notes.len(), "more": false })
        }
        "reviews:open" => Value::Array(world.open.values().cloned().collect()),
        "reviews:get" => {
            let notes: Vec<Value> = world
                .review_notes
                .iter()
                .filter(|note| note["sourceId"] == json!(source))
                .cloned()
                .collect();
            json!({ "notes": notes, "title": "a review", "versions": [] })
        }
        "reviews:claim" => json!({ "claimed": args["noteIds"] }),
        "reviews:resolve" => {
            if let Some(at) = note_of(world, &args["noteId"]) {
                world.review_notes[at]["status"] = json!("done");
            }
            Value::Null
        }
        "edit:listNotes" => Value::Array(
            world
                .edit_notes
                .iter()
                .filter(|note| note["projectId"] == args["projectId"])
                .cloned()
                .collect(),
        ),
        "edit:sendNotes" => {
            let mut sent = Vec::new();
            for note in &mut world.edit_notes {
                if note["projectId"] == args["projectId"] && note["status"] == json!("queued") {
                    note["status"] = json!("sent");
                    sent.push(note.clone());
                }
            }
            Value::Array(sent)
        }
        "edit:resolveNote" => {
            if let Some(note) = world
                .edit_notes
                .iter_mut()
                .find(|note| note["id"] == args["id"])
            {
                note["status"] = args["status"].clone();
                if let Some(summary) = args["summary"].as_str() {
                    note["fix"] = json!({ "summary": summary });
                }
            }
            Value::Null
        }
        _ => Value::Null,
    }
}

async fn convex(State(world): State<Shared>, Json(body): Json<Value>) -> Response {
    let path = body["path"].as_str().unwrap_or_default().to_owned();
    let args = body["args"].clone();
    let mut world = world.lock().unwrap();
    world.calls.push((path.clone(), args.clone()));
    let value = answer(&mut world, &path, &args);
    Json(json!({ "status": "success", "value": value })).into_response()
}

fn refused(status: StatusCode, error: &str) -> Response {
    (status, Json(json!({ "error": error }))).into_response()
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
            Some(bytes) => {
                json!({ "exists": true, "size": bytes.len(), "etag": format!("\"e{}\"", bytes.len()) })
            }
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
        "copy" => {
            let from = body["from"].as_str().unwrap_or_default().to_owned();
            let to = body["to"].as_str().unwrap_or_default().to_owned();
            match world.objects.get(&from).cloned() {
                Some(bytes) => {
                    let size = bytes.len();
                    world.objects.insert(to, bytes);
                    json!({ "size": size })
                }
                None => return refused(StatusCode::NOT_FOUND, "NoSuchKey"),
            }
        }
        "multipart/create" => {
            world.creates += 1;
            let id = format!("upload-{}", world.creates);
            world.uploads.insert(id.clone(), HashMap::new());
            json!({ "uploadId": id })
        }
        "multipart/urls" => {
            let id = body["uploadId"].as_str().unwrap_or_default();
            let urls: serde_json::Map<String, Value> = body["parts"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|n| (n.to_string(), json!(format!("{base}/part/{id}/{n}"))))
                .collect();
            json!({ "urls": urls })
        }
        "multipart/complete" => {
            let id = body["uploadId"].as_str().unwrap_or_default();
            let Some(parts) = world.uploads.remove(id) else {
                return refused(StatusCode::NOT_FOUND, "NoSuchUpload");
            };
            let mut numbers: Vec<u64> = parts.keys().copied().collect();
            numbers.sort_unstable();
            let joined: Vec<u8> = numbers.iter().flat_map(|n| parts[n].clone()).collect();
            let size = joined.len();
            world.objects.insert(key, joined);
            json!({ "size": size })
        }
        "multipart/abort" => {
            let id = body["uploadId"].as_str().unwrap_or_default().to_owned();
            world.uploads.remove(&id);
            json!({ "ok": true })
        }
        _ => return refused(StatusCode::NOT_FOUND, "not found"),
    };
    Json(answer).into_response()
}

async fn object_put(
    State(world): State<Shared>,
    Path(key): Path<String>,
    bytes: Bytes,
) -> Response {
    let etag = format!("\"e{}\"", bytes.len());
    world.lock().unwrap().objects.insert(key, bytes.to_vec());
    ([(header::ETAG, etag)], "").into_response()
}

async fn object_get(
    State(world): State<Shared>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(bytes) = world.lock().unwrap().objects.get(&key).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let etag = format!("\"e{}\"", bytes.len());
    let range = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|range| range.strip_prefix("bytes="))
        .and_then(|range| range.split_once('-'))
        .map(|(from, to)| (from.to_owned(), to.to_owned()));
    let Some((from, to)) = range else {
        return ([(header::ETAG, etag)], bytes).into_response();
    };
    let size = bytes.len() as u64;
    let from: u64 = from.parse().unwrap();
    let to: u64 = if to.is_empty() {
        size - 1
    } else {
        to.parse::<u64>().unwrap().min(size - 1)
    };
    (
        StatusCode::PARTIAL_CONTENT,
        [
            (header::ETAG, etag),
            (header::CONTENT_RANGE, format!("bytes {from}-{to}/{size}")),
        ],
        bytes[from as usize..=to as usize].to_vec(),
    )
        .into_response()
}

async fn part_put(
    State(world): State<Shared>,
    Path((id, n)): Path<(String, u64)>,
    bytes: Bytes,
) -> Response {
    let mut world = world.lock().unwrap();
    let Some(upload) = world.uploads.get_mut(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    upload.insert(n, bytes.to_vec());
    ([(header::ETAG, format!("\"p{n}\""))], "").into_response()
}

async fn mock() -> (String, Shared) {
    let world: Shared = Arc::default();
    let router = Router::new()
        .route("/v1/transcribe", post(transcribe))
        .route("/health", get(health))
        .route("/v1/cloud/convex", post(convex))
        .route("/v1/cloud/r2/{*route}", post(r2))
        .route("/r2/{*key}", put(object_put).get(object_get))
        .route("/part/{id}/{n}", put(part_put))
        .with_state(Arc::clone(&world));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    world.lock().unwrap().base = base.clone();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (base, world)
}

fn called(world: &Shared, path: &str) -> Vec<Value> {
    world
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter(|(one, _)| one == path)
        .map(|(_, args)| args.clone())
        .collect()
}

/// An Edit on a temporary home signed in to the mock relay (a relay token), hearing and asking without waits.
fn open(home: &Home, base: &str) -> Client {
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
    app.cloud.set_timing(|timing| {
        timing.retry_unit = Duration::from_millis(1);
        timing.file_part = 1 << 20;
        timing.resumable_from = 1 << 20;
        timing.query_retry = Duration::from_millis(10);
    });
    app.hearing
        .set_timing(|timing| *timing = edit_server::transcribe::Timing::instant());
    app.hearing.set_poll(Duration::from_millis(50));
    client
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

/// Tool `name` called on project `id`, as Edit's own agent (`in_app`) or another MCP client: (failed, its words).
async fn tool_by(
    client: &Client,
    id: &str,
    name: &str,
    args: Value,
    in_app: bool,
) -> (bool, String) {
    let by = if in_app { "&by=edit" } else { "" };
    let answer = rpc(
        client,
        &format!("/mcp?project={id}{by}"),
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

/// Called by another MCP client (a terminal agent): Edit's own agent isn't set on what it takes.
async fn ok(client: &Client, id: &str, name: &str, args: Value) -> String {
    let (failed, said) = tool_by(client, id, name, args, false).await;
    assert!(!failed, "{name} failed: {said}");
    said
}

async fn refused_tool(client: &Client, id: &str, name: &str, args: Value) -> String {
    let (failed, said) = tool_by(client, id, name, args, false).await;
    assert!(failed, "{name} should have failed: {said}");
    said
}

/// The JSON after a tool's first words ("watched: {…}").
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

async fn until(what: &str, mut check: impl FnMut() -> bool) {
    let began = Instant::now();
    while !check() {
        assert!(began.elapsed() < PATIENCE, "never happened: {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// `file` imported into project `id`, placed when `place`: its media id and path.
async fn imported(client: &Client, id: &str, file: &FsPath, place: bool) -> (String, String) {
    let answer = client
        .post(
            &format!("/api/projects/{id}/import"),
            json!({ "paths": [file.to_string_lossy()], "place": place }),
        )
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let name = file.file_name().unwrap().to_string_lossy().into_owned();
    let after = project(client, id).await;
    let media = after["media"]
        .as_array()
        .unwrap()
        .iter()
        .find(|one| one["name"] == json!(name))
        .unwrap()
        .clone();
    (
        media["id"].as_str().unwrap().to_owned(),
        media["path"].as_str().unwrap().to_owned(),
    )
}

/// A project with `seconds` of footage placed and its words heard through the mock: (client, project id, media id,
/// the folder the footage came from).
async fn heard_footage(
    home: &Home,
    base: &str,
    seconds: u32,
) -> Option<(Client, String, String, tempfile::TempDir)> {
    let dir = tempfile::tempdir().unwrap();
    let file = footage(dir.path(), "bodycam.mp4", seconds)?;
    let client = open(home, base);
    let id = client.new_project("Watched").await;
    let (media, path) = imported(&client, &id, &file, true).await;
    let heard = client
        .post(
            &format!("/api/projects/{id}/media/{media}/transcribe"),
            json!({}),
        )
        .await;
    assert_eq!(heard.status, StatusCode::OK, "{}", heard.text());
    let app = Arc::clone(&client.app);
    until("the words are heard", || {
        let status = app.media.status(&path);
        assert_ne!(
            status.transcript,
            Stage::Failed,
            "{:?}",
            status.transcript_error
        );
        status.transcript == Stage::Ready
    })
    .await;
    Some((client, id, media, dir))
}

// ── Watching ──

/// The stand-in for Claude watching: each numbered line said by A (the officer) when its label is speaker_0, else
/// by B (a suspect), its first second a title card and the rest live footage; across the windows, each person seen is their own. What it was asked
/// is kept.
fn watcher(client: &Client) -> Arc<StdMutex<Vec<String>>> {
    let asked: Arc<StdMutex<Vec<String>>> = Arc::default();
    let kept = Arc::clone(&asked);
    client.app.asks.stand_in(Arc::new(
        move |question: &edit_server::ask_claude::Question| {
            kept.lock().unwrap().push(question.label.clone());
            if question.label.contains("watching footage") {
                assert!(!question.images.is_empty(), "the clip's sheets are shown");
                let lines: Vec<Value> = question
                    .prompt
                    .split_once("Lines (n [start–end] label: text):\n")
                    .map(|(_, listed)| listed)
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|line| {
                        let (n, rest) = line.split_once(' ')?;
                        let n: i64 = n.parse().ok()?;
                        let who = if rest.contains("speaker_1") { "B" } else { "A" };
                        Some(json!({ "n": n, "who": who, "sure": "high" }))
                    })
                    .collect();
                let long: f64 = question
                    .prompt
                    .split_once(" seconds long")
                    .and_then(|(before, _)| before.rsplit(' ').next())
                    .and_then(|seconds| seconds.parse().ok())
                    .unwrap_or(4.0);
                return Ok(json!({
                    "people": [
                        { "id": "A", "look": "dark uniform, a radio", "where": "left", "on_screen": true, "name": "", "role": "officer" },
                        { "id": "B", "look": "grey hoodie", "where": "right", "on_screen": true, "name": "", "role": "suspect" },
                    ],
                    "lines": lines,
                    "segments": [
                        { "start": 0, "end": 1.0, "kind": "captioned", "note": "a title card" },
                        { "start": 1.0, "end": long, "kind": "footage", "note": "bodycam" },
                    ],
                    "background": [],
                })
                .to_string());
            }
            if question.label.contains("joining the people") {
                let people: Vec<Value> = question
                    .prompt
                    .lines()
                    .filter_map(|line| {
                        let (n, rest) = line.split_once(". ")?;
                        let n: u64 = n.parse().ok()?;
                        let role = if rest.contains("role suspect") { "suspect" } else { "officer" };
                        Some(json!({ "name": null, "title": if role == "officer" { "Officer" } else { "Suspect" }, "role": role, "members": [n] }))
                    })
                    .collect();
                return Ok(json!({ "people": people }).to_string());
            }
            if question.label.contains("second look") {
                return Ok(json!({ "lines": [] }).to_string());
            }
            Err(format!("{}: not asked of this stand-in", question.label))
        },
    ));
    asked
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn footage_is_watched_once_and_its_segments_set() {
    let home = Home::new();
    let (base, _world) = mock().await;
    let Some((client, id, _media, _dir)) = heard_footage(&home, &base, 4).await else {
        eprintln!("skipped: no FFmpeg");
        return;
    };
    let asked = watcher(&client);

    let said = ok(&client, &id, "watch_footage", json!({ "segments": true })).await;
    assert!(said.starts_with("watched: {"), "{said}");
    let report = json_after(&said);
    assert_eq!(report["windows"], 1, "{report}");
    assert_eq!(report["cached"], 0, "{report}");
    assert_eq!(report["failed"], json!([]), "{report}");
    assert_eq!(report["segments_set"], true, "{report}");
    // The two people seen, joined across the windows: the officer and the one answering.
    let roles: Vec<&str> = report["cast"]
        .as_array()
        .unwrap_or_else(|| panic!("{report}"))
        .iter()
        .map(|person| person["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, vec!["officer", "suspect"], "{report}");
    let watched = asked.lock().unwrap().clone();
    assert_eq!(
        watched
            .iter()
            .filter(|label| label.contains("watching footage"))
            .count(),
        1,
        "{watched:?}"
    );
    // Its stretches are the timeline's: the title card's second, then live footage to the end.
    let after = project(&client, &id).await;
    let segments = after["segments"]
        .as_array()
        .unwrap_or_else(|| panic!("{after}"))
        .clone();
    assert_eq!(segments.len(), 2, "{segments:?}");
    assert_eq!(segments[0]["kind"], "captioned", "{segments:?}");
    assert_eq!(segments[0]["start"], 0, "{segments:?}");
    assert_eq!(segments[0]["note"], "a title card", "{segments:?}");
    assert_eq!(segments[1]["kind"], "footage", "{segments:?}");
    assert_eq!(segments[1]["start"], segments[0]["end"], "{segments:?}");

    // The same edit again, through the route: answered from its receipt, Claude not asked.
    let again = client
        .post(&format!("/api/projects/{id}/watch"), json!({}))
        .await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.text());
    let again = again.json();
    assert_eq!(again["cached"], again["windows"], "{again}");
    assert_eq!(again["windows"], 1, "{again}");
    assert_eq!(again["cost"], 0, "{again}");
    assert_eq!(asked.lock().unwrap().len(), watched.len());
    // Forced: each window watched again, Claude asked again (watch.ts `watchWindow`).
    let forced = client
        .post(
            &format!("/api/projects/{id}/watch"),
            json!({ "force": true }),
        )
        .await;
    assert_eq!(forced.status, StatusCode::OK, "{}", forced.text());
    assert_eq!(forced.json()["cached"], 0, "{}", forced.text());
    assert_eq!(
        asked
            .lock()
            .unwrap()
            .iter()
            .filter(|label| label.contains("watching footage"))
            .count(),
        2
    );

    // A body of the wrong shape is a 422, and an edit with nothing to watch a 400, each with its reason.
    let wrong = client
        .post(
            &format!("/api/projects/{id}/watch"),
            json!({ "force": "yes" }),
        )
        .await;
    assert_eq!(
        wrong.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        wrong.text()
    );
    assert!(
        wrong
            .text()
            .contains("force: invalid type: string \\\"yes\\\", expected a boolean")
            || wrong
                .text()
                .contains("force: invalid type: string \"yes\", expected a boolean"),
        "{}",
        wrong.text()
    );
    let empty = client.new_project("Nothing").await;
    let nothing = client
        .post(&format!("/api/projects/{empty}/watch"), json!({}))
        .await;
    assert_eq!(
        nothing.status,
        StatusCode::BAD_REQUEST,
        "{}",
        nothing.text()
    );
    assert_eq!(
        nothing.json()["error"],
        "there is no footage with sound to watch"
    );
    let refused = refused_tool(&client, &empty, "watch_footage", json!({})).await;
    assert!(
        refused.contains("there is no footage with sound to watch"),
        "{refused}"
    );
}

// ── The camera's clock ──

/// A camera clock burned in at the top left: 2023-05-14 14:32:05 at the file's first frame, a second a second.
struct Clock;

fn shown(seconds: f64) -> Vec<Seen> {
    let at = 14 * 3600 + 32 * 60 + 5 + seconds.floor() as i64;
    vec![
        Seen {
            b: [0.02, 0.02, 0.42, 0.07],
            t: format!(
                "2023-05-14 T{:02}:{:02}:{:02} Z AXON BODY 3 X81234567",
                at / 3600,
                (at / 60) % 60,
                at % 60
            ),
        },
        Seen {
            b: [0.6, 0.9, 0.9, 0.95],
            t: "evidence.com".to_owned(),
        },
    ]
}

impl camera_clock::Reads for Clock {
    fn read_at(
        &self,
        _input: &FsPath,
        _size: (u32, u32),
        _fps: f64,
        _region: [f64; 4],
        times: &[f64],
    ) -> Result<Vec<Vec<Seen>>, String> {
        Ok(times.iter().map(|time| shown(*time)).collect())
    }

    fn detect(
        &self,
        _input: &FsPath,
        _size: (u32, u32),
        seconds: &BTreeSet<i64>,
    ) -> Result<Texts, String> {
        Ok(seconds
            .iter()
            .map(|second| (*second, shown(*second as f64)))
            .collect())
    }

    fn cached(&self, _input: &FsPath) -> Option<Texts> {
        None
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_time_on_the_cameras_clock_is_found_to_the_frame() {
    let home = Home::new();
    let folder = tempfile::tempdir().unwrap();
    let Some(file) = footage(folder.path(), "axon.mp4", 8) else {
        eprintln!("skipped: no FFmpeg");
        return;
    };
    let client = Client::open(&home);
    let id = client.new_project("Clock").await;
    let (media, _) = imported(&client, &id, &file, true).await;
    camera_clock::stand_in(Some(Arc::new(Clock)));

    let said = ok(
        &client,
        &id,
        "find_camera_time",
        json!({ "times": ["14:32:08", "2:32:11 PM", "09:00:00"] }),
    )
    .await;
    let found: Value =
        serde_json::from_str(&said).unwrap_or_else(|error| panic!("{error}: {said}"));
    assert_eq!(found["no_clock"], json!([]), "{found}");
    let first = &found["results"][0];
    assert_eq!(first["time"], "14:32:08");
    let hit = &first["found"][0];
    assert_eq!(hit["media"], json!(media), "{found}");
    assert_eq!(hit["name"], "axon.mp4");
    // The frame its second begins: three seconds in.
    let at = hit["at"].as_f64().unwrap();
    assert!((at - 3.0).abs() <= 1.0 / 30.0 + 1e-9, "{found}");
    assert!(
        hit["clock"].as_str().unwrap().contains("14:32:08"),
        "{found}"
    );
    let pm = &found["results"][1]["found"][0];
    assert!(
        (pm["at"].as_f64().unwrap() - 6.0).abs() <= 1.0 / 30.0 + 1e-9,
        "{found}"
    );
    // A time the clock never shows: nothing found, the nearest stretch said.
    let never = &found["results"][2];
    assert_eq!(never["found"], json!([]), "{found}");
    assert!(
        never["nearest"]
            .as_array()
            .is_some_and(|near| !near.is_empty()),
        "{found}"
    );
    assert!(
        never["note"]
            .as_str()
            .unwrap()
            .contains("isn't on the clock"),
        "{found}"
    );

    // Asked again: what was read is kept with the media.
    let again = ok(
        &client,
        &id,
        "find_camera_time",
        json!({ "times": ["14:32:08"] }),
    )
    .await;
    let again: Value = serde_json::from_str(&again).unwrap();
    assert_eq!(again["results"][0]["found"][0]["at"], hit["at"]);
    let path = client
        .app
        .store
        .get(&id)
        .unwrap()
        .project
        .media
        .iter()
        .find(|one| one.id == media)
        .unwrap()
        .path
        .clone();
    let kept = edit_engine::util::media_cache(FsPath::new(&path))
        .unwrap()
        .join("camera-clock-v1.json");
    assert!(kept.is_file(), "the reads are kept with the media");

    // What isn't a time, too many times, and a media that isn't the project's are refused.
    let banana = refused_tool(
        &client,
        &id,
        "find_camera_time",
        json!({ "times": ["banana"] }),
    )
    .await;
    assert!(banana.contains("\"banana\" isn't a time"), "{banana}");
    let none = refused_tool(&client, &id, "find_camera_time", json!({ "times": [] })).await;
    assert!(none.contains("give 1 to 12 times"), "{none}");
    let wrong = refused_tool(
        &client,
        &id,
        "find_camera_time",
        json!({ "times": ["14:32:08"], "media_ids": ["nope"] }),
    )
    .await;
    assert!(wrong.contains("no media nope"), "{wrong}");
    camera_clock::stand_in(None);
}

// ── The review's notes ──

/// `path` listed as one of project `id`'s whole exports of its timeline now, `frames` long at 30 fps.
fn remember(client: &Client, id: &str, path: &FsPath, frames: i64) {
    let timeline = edit_server::exports::timeline_hash(&client.app.store.get(id).unwrap().project);
    let record: ExportRecord = serde_json::from_value(json!({
        "path": path.to_string_lossy(),
        "name": path.file_name().unwrap().to_string_lossy(),
        "finished_ms": now_ms(),
        "seconds": frames as f64 / 30.0,
        "bytes": std::fs::metadata(path).unwrap().len(),
        "frames": frames,
        "whole": true,
        "format": "mp4",
        "timeline": timeline,
    }))
    .unwrap();
    client
        .app
        .exports
        .remember(client.app.store.home(), id, record);
}

fn reviews_json(home: &Home) -> Value {
    std::fs::read(home.path().join("reviews.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null)
}

fn review_note(id: &str, note: &str, text: &str, ms: u64, at: u64) -> Value {
    json!({
        "noteId": note, "sourceId": id, "reviewId": format!("rev-{id}"), "version": 1, "text": text,
        "author": "Sam", "status": "open", "anchor": { "kind": "time", "ms": ms }, "createdAt": at, "updatedAt": at,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_reviews_notes_are_fixed_left_answered_reopened_and_shared_again() {
    let home = Home::new();
    let (base, world) = mock().await;
    let client = open(&home, &base);
    let id = client.new_project("Review me").await;

    // Nothing shared and no notes of the team's: nothing to fix.
    let nothing = ok(&client, &id, "pull_feedback", json!({})).await;
    assert!(
        nothing.contains("This project hasn't been shared for review, and the team left no notes in Edit to fix.")
            && nothing.ends_with("Nothing to fix: say so to the user."),
        "{nothing}"
    );
    let none_done = ok(&client, &id, "pull_feedback", json!({ "done": true })).await;
    assert_eq!(
        none_done,
        "No notes on this project's review have been fixed yet."
    );

    // Translations require a fresh export, not an already rendered file.
    let languages = refused_tool(
        &client,
        &id,
        "share_for_review",
        json!({ "languages": ["en", "es"], "path": "/nowhere.mp4" }),
    )
    .await;
    assert!(
        languages.contains("languages goes with a fresh share"),
        "{languages}"
    );
    let unknown = refused_tool(
        &client,
        &id,
        "share_for_review",
        json!({ "path": "/nowhere.mp4" }),
    )
    .await;
    assert!(
        unknown.contains("that isn't one of this project's whole exports"),
        "{unknown}"
    );

    let Some(exported) = footage(&home.path().join("exports"), "Review me.mp4", 2) else {
        eprintln!("skipped the share and the notes: no FFmpeg");
        return;
    };
    remember(&client, &id, &exported, 60);
    let shared = ok(
        &client,
        &id,
        "share_for_review",
        json!({ "path": exported.to_string_lossy() }),
    )
    .await;
    assert!(
        shared.starts_with("Shared as v1 on the review link: https://review.test/r/c1x"),
        "{shared}"
    );
    // Through a relay that isn't the live one: said to be dev's.
    assert!(shared.contains("shares through a dev relay"), "{shared}");
    assert_eq!(called(&world, "reviews:publish")[0]["sourceId"], json!(id));

    // Reviewers' notes, and one of the team's left in Edit.
    {
        let mut world = world.lock().unwrap();
        world
            .review_notes
            .push(review_note(&id, "n1", "Cut the pause", 500, 1));
        world.review_notes.push(review_note(
            &id,
            "n2",
            "Add the house's intro sting",
            1500,
            2,
        ));
        world.review_notes.push(review_note(
            &id,
            "n3",
            "Is this the right footage?",
            1800,
            3,
        ));
        world.edit_notes.push(json!({
            "id": "t1", "projectId": id, "text": "Make the title bigger", "status": "queued", "at": 1, "ms": 200,
            "author": "Kim",
        }));
    }

    // A peek reads them as a pull would, taking nothing (the first pull, of nothing, sent the team's none).
    let sends = called(&world, "edit:sendNotes").len();
    let peeked = ok(&client, &id, "pull_feedback", json!({ "peek": true })).await;
    assert!(peeked.contains("Cut the pause"), "{peeked}");
    assert!(called(&world, "reviews:claim").is_empty());
    assert_eq!(called(&world, "edit:sendNotes").len(), sends);

    // Pulled: the review's open notes claimed, the team's sent; a terminal agent isn't followed by Edit's.
    let pulled = ok(&client, &id, "pull_feedback", json!({})).await;
    assert!(pulled.contains("The team's own notes"), "{pulled}");
    assert!(pulled.contains("Make the title bigger"), "{pulled}");
    assert!(
        pulled.contains("[n1]") && pulled.contains("Cut the pause"),
        "{pulled}"
    );
    assert!(
        pulled.contains("[n2]") && pulled.contains("[n3]"),
        "{pulled}"
    );
    assert!(pulled.contains("feedback_done"), "{pulled}");
    let claimed = called(&world, "reviews:claim");
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0]["noteIds"], json!(["n1", "n2", "n3"]));
    assert_eq!(claimed[0]["manual"], true);
    assert_eq!(called(&world, "edit:sendNotes").len(), sends + 1);
    assert!(!edit_server::feedback::readying(&client.app, &id));
    let state = reviews_json(&home);
    assert!(state["notes"]["n1"]["claimed"].is_u64(), "{state}");
    assert_eq!(state["notes"]["n1"]["attempts"], 1, "{state}");

    // n1 fixed, by the stretch it changed.
    let done = ok(
        &client,
        &id,
        "feedback_done",
        json!({ "note": "n1", "summary": "Cut the pause at 0:00.5", "ranges": [[0.4, 0.9]] }),
    )
    .await;
    let done: Value = serde_json::from_str(&done).unwrap_or_else(|error| panic!("{error}: {done}"));
    assert_eq!(done["note"], "n1");
    assert_eq!(done["changed"], json!(["0.40–0.90s"]), "{done}");
    let state = reviews_json(&home);
    assert_eq!(
        state["notes"]["n1"]["fix"]["summary"],
        "Cut the pause at 0:00.5"
    );
    assert_eq!(state["notes"]["n1"]["fix"]["ranges"], json!([[12, 27]]));
    assert_eq!(state["notes"]["n1"]["pending"], json!({ "version": null }));
    // Marked again with other words from outside Edit: refused unless it replaces them.
    let twice = refused_tool(
        &client,
        &id,
        "feedback_done",
        json!({ "note": "n1", "summary": "Something else", "ranges": [[0.4, 0.9]] }),
    )
    .await;
    assert!(
        twice.contains("n1 is done already, saying: \"Cut the pause at 0:00.5\""),
        "{twice}"
    );
    let both = refused_tool(
        &client,
        &id,
        "feedback_done",
        json!({ "note": "n1", "summary": "x", "clips": ["a"], "ranges": [[0, 1]] }),
    )
    .await;
    assert!(both.contains("give clips or ranges, not both"), "{both}");

    // n2 left: put off isn't a reason; one that says what stops it is.
    let later = refused_tool(
        &client,
        &id,
        "feedback_unfixed",
        json!({ "note": "n2", "reason": "Not done yet, next turn" }),
    )
    .await;
    assert!(later.contains("isn't done yet"), "{later}");
    let left = ok(
        &client,
        &id,
        "feedback_unfixed",
        json!({ "note": "n2", "reason": "The house has no intro sting in this project. The reviewer must pick one." }),
    )
    .await;
    assert_eq!(left, "left n2 open, saying why on the review");
    let status = called(&world, "reviews:status");
    assert_eq!(status[0]["noteId"], "n2");
    assert_eq!(status[0]["state"], "left");
    assert_eq!(
        status[0]["reason"],
        "The house has no intro sting in this project."
    );
    assert_eq!(reviews_json(&home)["notes"]["n2"]["status"], "open");

    // n3 is a question: answered on the review, in the version after the latest.
    let answered = ok(
        &client,
        &id,
        "feedback_answer",
        json!({ "note": "n3", "answer": "Yes: it's the arrest's bodycam, see https://x.test/a" }),
    )
    .await;
    assert_eq!(answered, "answered n3 on the review");
    let resolved = called(&world, "reviews:resolve");
    let n3 = resolved.iter().find(|args| args["noteId"] == "n3").unwrap();
    assert_eq!(n3["version"], 2);
    assert_eq!(
        n3["fixSummary"],
        "Answer: Yes: it's the arrest's bodycam, see [link removed]"
    );
    assert_eq!(reviews_json(&home)["notes"]["n3"]["status"], "done");

    // The team's note answered on the note, then put back in the queue by its number.
    let team = ok(
        &client,
        &id,
        "feedback_answer",
        json!({ "note": "app:t1", "answer": "It's at the house size already." }),
    )
    .await;
    assert_eq!(team, "answered app:t1 on the note");
    let resolve_t1 = called(&world, "edit:resolveNote");
    assert_eq!(resolve_t1[0]["id"], "t1");
    assert_eq!(resolve_t1[0]["status"], "done");
    assert_eq!(
        resolve_t1[0]["summary"],
        "Answer: It's at the house size already."
    );
    let reopened = ok(&client, &id, "feedback_reopen", json!({ "note": "#1" })).await;
    assert!(
        reopened.starts_with("#1 is open again (\"Make the title bigger\")"),
        "{reopened}"
    );
    assert_eq!(
        world.lock().unwrap().edit_notes[0]["status"],
        json!("queued")
    );
    let open_already = refused_tool(&client, &id, "feedback_reopen", json!({ "note": "#1" })).await;
    assert!(
        open_already.contains("#1 is open already"),
        "{open_already}"
    );
    let no_such = refused_tool(&client, &id, "feedback_reopen", json!({ "note": "#9" })).await;
    assert!(
        no_such.contains("no comment #9: they're #1 to #1"),
        "{no_such}"
    );

    // What's fixed so far, read back without taking anything.
    let fixed = ok(&client, &id, "pull_feedback", json!({ "done": true })).await;
    assert!(
        fixed.starts_with("2 notes fixed on the review, oldest first"),
        "{fixed}"
    );
    assert!(
        fixed.contains("[n1] Sam, at 0:00.5 on v1: Cut the pause\n  Done: Cut the pause at 0:00.5"),
        "{fixed}"
    );

    // Shared again: notes are on v1, so it's v2, and n1's fix goes up with it, marked on the review.
    let again = ok(
        &client,
        &id,
        "share_for_review",
        json!({ "path": exported.to_string_lossy() }),
    )
    .await;
    assert!(
        again.starts_with("Shared as v2 on the review link: https://review.test/r/c2x"),
        "{again}"
    );
    until("n1's fix is marked on the review in v2", || {
        called(&world, "reviews:resolve")
            .iter()
            .any(|args| args["noteId"] == "n1" && args["version"] == 2)
    })
    .await;
    let n1 = called(&world, "reviews:resolve")
        .into_iter()
        .find(|args| args["noteId"] == "n1")
        .unwrap();
    assert_eq!(
        n1["changedRanges"],
        json!([{ "startMs": 400, "endMs": 900 }])
    );
    assert_eq!(n1["fixSummary"], "Cut the pause at 0:00.5");
    until("n1 is done here", || {
        reviews_json(&home)["notes"]["n1"]["status"] == json!("done")
    })
    .await;
    assert!(reviews_json(&home)["notes"]["n1"].get("pending").is_none());

    // Once guest words reach Edit's own agent, even a no-project tool must
    // pass the review guard. Editing the current project remains possible.
    let (failed, text) = tool_by(&client, &id, "pull_feedback", json!({"done":true}), true).await;
    assert!(!failed && text.contains("Cut the pause"), "{text}");
    for (tool, args) in [
        ("list_projects", json!({})),
        ("get_project", json!({"project_id":"somewhere-else"})),
        ("share_for_review", json!({})),
        ("export", json!({})),
        ("read_page", json!({"url":"https://example.invalid"})),
    ] {
        let (failed, text) = tool_by(&client, &id, tool, args, true).await;
        assert!(
            failed && text.contains("while fixing review notes"),
            "{tool}: {text}"
        );
    }
    let (failed, text) = tool_by(&client, &id, "get_project", json!({}), true).await;
    assert!(!failed, "{text}");
}

#[tokio::test]
async fn signed_out_the_review_tools_say_so() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Alone").await;
    let pulled = refused_tool(&client, &id, "pull_feedback", json!({})).await;
    assert!(
        pulled.contains("pulling the feedback needs Edit's cloud (sign in)"),
        "{pulled}"
    );
    let team = refused_tool(
        &client,
        &id,
        "feedback_unfixed",
        json!({ "note": "app:x", "reason": "No such footage." }),
    )
    .await;
    assert!(
        team.contains("notes on an edit need Edit's cloud: sign in first"),
        "{team}"
    );
    let missing = refused_tool(&client, &id, "feedback_done", json!({ "note": "n1" })).await;
    assert!(missing.contains("note (its id) and summary"), "{missing}");
    let shared = refused_tool(&client, &id, "share_for_review", json!({})).await;
    assert!(
        shared.contains("sharing needs Edit's cloud (sign in)"),
        "{shared}"
    );
}

// ── The picture beneath an effect ──

/// Effect tool `name` called on project `id`: its words, or its error.
async fn effect_tool(client: &Client, id: &str, name: &str, args: Value) -> Result<String, String> {
    let call = Call {
        app: Arc::clone(&client.app),
        project: id.to_owned(),
        args,
    };
    effect_tools::dispatch(name, call)
        .await
        .expect("an effect tool")
        .map(|answer| {
            answer
                .iter()
                .filter_map(|content| match content {
                    Content::Text(text) => Some(text.clone()),
                    Content::Image { .. } => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
}

/// Effect `name` among the project's media as add_effect puts it (its clear still), without looking at its page.
async fn effect_media(client: &Client, id: &str, name: &str, seconds: f64) -> String {
    let still = effects::look::clear_still(&client.app, id, name).unwrap();
    let imported = {
        let (app, id) = (Arc::clone(&client.app), id.to_owned());
        tokio::task::spawn_blocking(move || {
            edit_server::import::import_paths(
                &app,
                &id,
                &[still.to_string_lossy().into_owned()],
                false,
                "test",
            )
        })
        .await
        .unwrap()
        .unwrap()
    };
    let media = imported.added[0].clone();
    let owned = (media.clone(), name.to_owned());
    client
        .app
        .store
        .update(id, "test", move |project| {
            let found = project
                .media
                .iter_mut()
                .find(|one| one.id == owned.0)
                .unwrap();
            found.effect = Some(owned.1.clone());
            found.name = owned.1;
            found.duration = seconds;
            Ok(())
        })
        .unwrap();
    media
}

/// `media` placed on a video track of its own above the others, from `start` for `frames`.
async fn above(client: &Client, id: &str, media: &str, start: i64, frames: i64) {
    let read = client.get(&format!("/api/projects/{id}")).await.json();
    let mut project = read["project"].clone();
    let tracks = project["tracks"].as_array_mut().unwrap();
    if !tracks.iter().any(|track| track["id"] == "v-effects") {
        // Above every other video track: after them, or before the subtitles' own when there is one.
        let at = tracks
            .iter()
            .position(|track| track["subtitles"] == json!(true))
            .unwrap_or(tracks.len());
        tracks.insert(at, json!({ "id": "v-effects", "kind": "video" }));
    }
    let clips = project["clips"].as_array_mut().unwrap();
    clips.retain(|clip| clip["id"] != "clip-effect");
    clips.push(json!({
        "id": "clip-effect", "track": "v-effects", "type": "video", "media": media,
        "start": start, "duration": frames, "source_in": 0,
    }));
    let saved = client
        .put(
            &format!("/api/projects/{id}"),
            json!({ "project": project, "base_rev": read["rev"] }),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.text());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_is_beneath_an_effect_is_the_timeline_below_it() {
    let home = Home::new();
    let folder = tempfile::tempdir().unwrap();
    let Some(file) = footage(folder.path(), "street.mp4", 4) else {
        eprintln!("skipped: no FFmpeg");
        return;
    };
    let client = Client::open(&home);
    let id = client.new_project("Beneath").await;
    client
        .app
        .store
        .update(&id, "test", |project| {
            project.settings.width = 320;
            project.settings.height = 240;
            project.settings.fps = 30;
            Ok(())
        })
        .unwrap();
    imported(&client, &id, &file, true).await;

    // No effect, and one not placed, are refused.
    let none = effect_tool(&client, &id, "effect_beneath", json!({ "name": "glow" }))
        .await
        .unwrap_err();
    assert_eq!(none, "no effect \"glow\"");
    let dir = effects::folder(&client.app.store, &id, "glow").unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("scene.html"),
        "<!doctype html><video src=\"beneath.mp4\"></video>",
    )
    .unwrap();
    let unplaced = effect_tool(&client, &id, "effect_beneath", json!({ "name": "glow" }))
        .await
        .unwrap_err();
    assert!(
        unplaced.starts_with("glow isn't on the timeline: place it first"),
        "{unplaced}"
    );

    // Placed over the footage from 0.5 s for 2 s: what's below it then, rendered from the timeline.
    let media = effect_media(&client, &id, "glow", 2.0).await;
    above(&client, &id, &media, 15, 60).await;
    let said = effect_tool(&client, &id, "effect_beneath", json!({ "name": "glow" }))
        .await
        .unwrap();
    assert!(
        said.starts_with("effects/glow/beneath.mp4: what the tracks below glow's clip show over its 2.00 s (no sound), second t of it at second t of the effect. "),
        "{said}"
    );
    let made = dir.join("beneath.mp4");
    let (seconds, kinds) = probed(&made);
    assert!((seconds - 2.0).abs() < 0.1, "{seconds}");
    assert_eq!(kinds, vec!["video".to_owned()], "no sound");
    // Its second t is the footage's second t + 0.5: nearer that frame than to the one a second away.
    let beneath = grey_at(&made, 1.0, None, 80, 60);
    let same = grey_at(&file, 1.5, None, 80, 60);
    let other = grey_at(&file, 0.5, None, 80, 60);
    let (near, far) = (apart(&beneath, &same), apart(&beneath, &other));
    assert!(
        near < 12.0 && near < far,
        "beneath at 1 s is {near} from the footage at 1.5 s and {far} from 0.5 s"
    );
    let mark: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join(".beneath.json")).unwrap()).unwrap();
    let key = mark["key"].as_str().unwrap().to_owned();
    assert_eq!(key.len(), 16, "{mark}");
    assert_eq!(mark.as_object().unwrap().len(), 1, "{mark}");
    let adopted: Value = serde_json::from_slice(
        &std::fs::read(client.app.store.cache_dir().join("beneath-adopted.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        adopted[format!("{id}/glow")]["key"],
        json!(key),
        "{adopted}"
    );

    // Asked again with nothing changed: already of what's there now.
    let again = effect_tool(&client, &id, "effect_beneath", json!({ "name": "glow" }))
        .await
        .unwrap();
    assert!(
        again.contains("second t of the effect (already of what's there now)."),
        "{again}"
    );

    // The clip moved: what's beneath it is made again, and its mark says so.
    above(&client, &id, &media, 45, 30).await;
    let moved = effect_tool(&client, &id, "effect_beneath", json!({ "name": "glow" }))
        .await
        .unwrap();
    assert!(
        moved
            .contains("over its 1.00 s (no sound), second t of it at second t of the effect. Play"),
        "{moved}"
    );
    let (seconds, _) = probed(&made);
    assert!((seconds - 1.0).abs() < 0.1, "{seconds}");
    let beneath = grey_at(&made, 0.5, None, 80, 60);
    let same = grey_at(&file, 2.0, None, 80, 60);
    assert!(apart(&beneath, &same) < 12.0);
    let remade: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join(".beneath.json")).unwrap()).unwrap();
    assert_ne!(remade["key"], json!(key));
    assert!(!dir.join("beneath.mp4.partial.mp4").exists());

    // A sound needs its own page.
    let silent = effect_tool(&client, &id, "make_sound", json!({ "name": "glow" }))
        .await
        .unwrap_err();
    assert_eq!(
        silent,
        "effects/glow/ has no sound.html: write it, with window.sound = { render(rate) } answering a Float32Array a channel (or an AudioBuffer)"
    );
}

// ── A sound made from its code ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sound_is_made_from_its_code_in_chrome_and_made_again_in_place() {
    if common::ffmpeg().is_none() {
        eprintln!("skipped: no FFmpeg");
        return;
    }
    let home = Home::new();
    let server = edit_server::serve(home.config()).await.unwrap();
    let app = Arc::clone(&server.app);
    if !app.effects.browsers.has_chrome() {
        eprintln!("skipped: no Chrome here");
        return;
    }
    app.effects.browsers.use_webkit(None);
    app.effects.browsers.allow_gpu(false);
    let client = Client {
        router: edit_server::http::router(Arc::clone(&app)),
        token: app.api_token.clone().unwrap(),
        app,
    };
    let id = client.new_project("Sounds").await;
    let dir = effects::folder(&client.app.store, &id, "tone").unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let page = |seconds: f64, level: f64| {
        format!(
            r#"<!doctype html><script>
window.duration = {seconds};
window.ready = Promise.resolve();
window.sound = {{
  render(rate) {{
    const left = new Float32Array(Math.round(rate * {seconds}));
    const right = new Float32Array(left.length);
    for (let at = 0; at < left.length; at++) {{ left[at] = {level} * Math.sin(2 * Math.PI * 440 * at / rate); right[at] = -left[at]; }}
    return new Promise((resolve) => setTimeout(() => resolve([left, right]), 50));
  }},
}};
</script>"#
        )
    };
    std::fs::write(dir.join("sound.html"), page(0.5, 0.5)).unwrap();
    let said = effect_tool(&client, &id, "make_sound", json!({ "name": "tone" }))
        .await
        .unwrap();
    assert!(said.starts_with("tone is media "), "{said}");
    assert!(
        said.ends_with(": 0.50 s. Place it as an audio clip; make_sound again after changing its code (the same media plays the new sound)."),
        "{said}"
    );
    let media_id = said
        .trim_start_matches("tone is media ")
        .split(':')
        .next()
        .unwrap()
        .to_owned();
    let media = |client: &Client| {
        client
            .app
            .store
            .get(&id)
            .unwrap()
            .project
            .media
            .iter()
            .find(|one| one.id == media_id)
            .unwrap()
            .clone()
    };
    let first = media(&client);
    assert_eq!(first.name, "tone");
    assert_eq!(first.kind, edit_core::MediaKind::Audio);
    assert!(first.path.contains("effect-sounds"), "{}", first.path);
    let wav = std::fs::read(&first.path).unwrap();
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(wav.len(), 44 + 24_000 * 4);
    // A quarter of a cycle in: the left at its peak, the right its opposite.
    let sample = |at: usize, side: usize| {
        i16::from_le_bytes([wav[44 + at * 4 + side * 2], wav[45 + at * 4 + side * 2]])
    };
    let peak = (0..120).map(|at| sample(at, 0)).max().unwrap();
    assert!((16_000..=16_400).contains(&peak), "{peak}");
    assert_eq!(sample(27, 0), -sample(27, 1));

    // Its code changed: the same media plays the new sound.
    std::fs::write(dir.join("sound.html"), page(1.0, 0.25)).unwrap();
    let again = effect_tool(&client, &id, "make_sound", json!({ "name": "tone" }))
        .await
        .unwrap();
    assert!(
        again.starts_with(&format!("tone is media {media_id}: 1.00 s.")),
        "{again}"
    );
    let second = media(&client);
    assert_ne!(second.path, first.path);
    assert!((second.duration - 1.0).abs() < 0.01);
    assert_eq!(
        client.app.store.get(&id).unwrap().project.media.len(),
        1,
        "made again in place"
    );

    // A page whose render fails says so.
    std::fs::write(
        dir.join("sound.html"),
        "<!doctype html><script>window.ready = Promise.resolve(); window.duration = 1; window.sound = { render() { throw new Error('no oscillator'); } };</script>",
    )
    .unwrap();
    let failed = effect_tool(&client, &id, "make_sound", json!({ "name": "tone" }))
        .await
        .unwrap_err();
    assert!(
        failed.starts_with("tone: render(rate) failed: Error: no oscillator"),
        "{failed}"
    );

    let app = Arc::clone(&client.app);
    tokio::task::spawn_blocking(move || effects::stop(&app))
        .await
        .unwrap();
    drop(server);
}

// ── The teaching queue ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_teaching_queue_starts_with_the_server_and_stops_with_it() {
    let home = Home::new();
    // A lesson a restart left waiting (signed out: it waits on, tried every two seconds).
    std::fs::write(
        home.path().join("teaching-queue.json"),
        json!([{ "id": "q1", "at": 1, "project": "p1", "args": { "skill": "edit", "lesson": "x" }, "state": "waiting", "tries": 0 }])
            .to_string(),
    )
    .unwrap();
    let server = edit_server::serve(home.config()).await.unwrap();
    let app = Arc::clone(&server.app);
    assert!(teaching::queue_running(&app), "started with the server");
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    assert!(teaching::queue_running(&app), "still trying what waits");
    server.stop().await;
    until("the queue stops with its server", || {
        !teaching::queue_running(&app)
    })
    .await;
    // A stopped server's queue isn't started again, and what's queued stays for the next start.
    teaching::start_queue(&app);
    assert!(!teaching::queue_running(&app));
    let kept: Value = serde_json::from_str(
        &std::fs::read_to_string(home.path().join("teaching-queue.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(kept[0]["state"], "waiting");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn project_fonts_travel_as_complete_families_and_local_changes_win() {
    use effects::fonts::{project::sync_project, project_dir, project_fonts};
    let sender = Home::new();
    let receiver = Home::new();
    let (base, world) = mock().await;
    let mine = open(&sender, &base);
    let theirs = open(&receiver, &base);
    let id = mine.new_project("Fonts").await;
    mine.app.cloud_projects.adopt(&id);
    theirs.app.cloud_projects.adopt(&id);
    let here = project_dir(&mine.app.store, &id).join("chalk");
    std::fs::create_dir_all(&here).unwrap();
    let manifest =
        json!({"family":"Chalk","faces":[{"file":"Chalk.ttf","style":"normal","weight":400}]});
    std::fs::write(here.join("font.json"), manifest.to_string()).unwrap();
    std::fs::write(here.join("Chalk.ttf"), b"chalk bytes").unwrap();
    std::fs::write(here.join("unrelated.txt"), b"private").unwrap();
    sync_project(&mine.app, &id).await.unwrap();
    let key = format!("edit/exports/{id}/fonts/");
    {
        let mut data = world.lock().unwrap();
        assert!(data.objects.contains_key(&format!("{key}chalk/font.json")));
        assert!(!data
            .objects
            .contains_key(&format!("{key}chalk/unrelated.txt")));
        data.objects.insert(
            format!("{key}unfinished/font.json"),
            manifest.to_string().into_bytes(),
        );
    }
    assert!(sync_project(&theirs.app, &id).await.is_err());
    let root = project_dir(&theirs.app.store, &id);
    assert!(!root.join("unfinished").exists());
    let face = root.join("chalk/Chalk.ttf");
    assert_eq!(std::fs::read(&face).unwrap(), b"chalk bytes");
    assert_eq!(project_fonts(&theirs.app.store, &id).len(), 1);
    std::fs::write(&face, b"mine").unwrap();
    world
        .lock()
        .unwrap()
        .objects
        .remove(&format!("{key}unfinished/font.json"));
    sync_project(&theirs.app, &id).await.unwrap();
    assert_eq!(std::fs::read(&face).unwrap(), b"mine");
}
