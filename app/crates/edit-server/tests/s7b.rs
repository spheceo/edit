//! Slice 7b: Script mode's script agent, the handoff to Edit and the project-side script tools. Script mode's turns
//! run a stand-in `claude` (Python, written per test into its home) that speaks stream-json and calls the turn's
//! scoped MCP server (`/mcp/script/<token>`, `/mcp/script-turn/<token>`) as the test's script says; a script built
//! with a handoff queued becomes an Edit project by itself. Handoffs make projects whose import (FFmpeg-made footage:
//! script mode's own copy, or a shared original from the mock R2) is fetched, cut, imported and laid out by the real
//! runner; the script tools and `reset_edit` are called over `/mcp` as the agent calls them. The relay, Convex, R2,
//! web search and article pages are a mock in this process, every Edit runs on a temporary home, and no real relay or
//! Claude is ever asked.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice
)]

mod common;

use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use common::{Client, Home, HOST};
use edit_core::ScriptBlock;
use edit_server::cloud::SCRIPT_KEYS;
use edit_server::script::long::{Limits, LIMITS};
use edit_server::skills::{use_for_tests, Skill};
use edit_server::App;
use serde_json::{json, Value};
use tower::ServiceExt;

/// What a test waits for at most.
const PATIENCE: Duration = Duration::from_secs(120);

/// Web search's address is the process's: tests take turns.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const SCRIPT: &str = "5a1f2a3b-4c5d-4e6f-8a9b-0c1d2e3f4a5b";
const FOOTAGE: &str = "1AbCdEfGhIjKlMnOp";
const MISSING: &str = "1ZyXwVuTsRqPoNmLk";
const HEX: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

// ── The mock relay ──

#[derive(Default)]
struct World {
    base: String,
    /// Each request: its method and path.
    asked: Vec<String>,
    /// Script mode's cloud rows.
    rows: Vec<Value>,
    objects: HashMap<String, Vec<u8>>,
    /// An article's photo.
    photo: Vec<u8>,
}

type Shared = Arc<StdMutex<World>>;

async fn scripts_convex(State(world): State<Shared>, Json(body): Json<Value>) -> Response {
    let mut world = world.lock().unwrap();
    let path = body["path"].as_str().unwrap_or_default().to_owned();
    world.asked.push(format!("convex {path}"));
    let id = body["args"]["scriptId"].as_str().unwrap_or_default();
    let value = match path.as_str() {
        "scripts:scriptChanges" => {
            json!({ "full": true, "cursor": now_ms(), "scripts": world.rows, "gone": [] })
        }
        "scripts:listScripts" => json!(world.rows),
        "scripts:getScript" => world
            .rows
            .iter()
            .find(|row| row["scriptId"] == id)
            .cloned()
            .unwrap_or(Value::Null),
        _ => Value::Null,
    };
    Json(json!({ "status": "success", "value": value })).into_response()
}

async fn scripts_r2(
    State(world): State<Shared>,
    Path(route): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let mut world = world.lock().unwrap();
    let key = body["key"].as_str().unwrap_or_default().to_owned();
    world.asked.push(format!("r2 {route} {key}"));
    match route.as_str() {
        "url" => Json(json!({ "url": format!("{}/r2/{key}", world.base) })).into_response(),
        _ => (StatusCode::NOT_FOUND, Json(json!({ "error": "not found" }))).into_response(),
    }
}

async fn object_get(State(world): State<Shared>, Path(key): Path<String>) -> Response {
    let mut world = world.lock().unwrap();
    world.asked.push(format!("GET /r2/{key}"));
    match world.objects.get(&key).cloned() {
        Some(bytes) => bytes.into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// DuckDuckGo's HTML results: one story on this server.
async fn search(State(world): State<Shared>) -> Response {
    let base = world.lock().unwrap().base.clone();
    let encoded = format!("{base}/news/story")
        .replace(':', "%3A")
        .replace('/', "%2F");
    axum::response::Html(format!(
        r#"<div class="result"><a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg={encoded}&amp;rut=x">Woman questioned over <b>neighbour</b></a>
        <a class="result__snippet" href="x">Detectives spoke to Jane Doe on Monday.</a></div>"#
    ))
    .into_response()
}

async fn story(State(world): State<Shared>) -> Response {
    let base = world.lock().unwrap().base.clone();
    axum::response::Html(format!(
        r#"<html><head><title>Woman questioned over neighbour | Daily Test</title>
        <meta property="og:site_name" content="Daily Test"><meta property="article:published_time" content="2024-03-04T10:00:00Z"></head>
        <body><article><h1>Woman questioned over neighbour</h1><p>Detectives spoke to Jane Doe on Monday about the night her neighbour went missing.</p>
        <img src="{base}/img/scene.png"></article></body></html>"#
    ))
    .into_response()
}

async fn photo(State(world): State<Shared>) -> Response {
    let bytes = world.lock().unwrap().photo.clone();
    ([(header::CONTENT_TYPE, "image/png")], bytes).into_response()
}

/// No voice is made in these tests: the relay refuses.
async fn no_voices(State(world): State<Shared>) -> Response {
    world
        .lock()
        .unwrap()
        .asked
        .push("POST /v1/speech".to_owned());
    (
        StatusCode::FORBIDDEN,
        Json(json!({ "error": "no voices in tests" })),
    )
        .into_response()
}

/// Anything else the relay is asked: noted, and answered empty.
async fn elsewhere(State(world): State<Shared>, request: axum::extract::Request) -> Response {
    world
        .lock()
        .unwrap()
        .asked
        .push(format!("{} {}", request.method(), request.uri()));
    Json(json!({})).into_response()
}

async fn mock() -> (String, Shared) {
    let world: Shared = Arc::default();
    let router = Router::new()
        .route("/v1/cloud/scripts/convex", post(scripts_convex))
        .route("/v1/cloud/scripts/r2/{*route}", post(scripts_r2))
        .route("/r2/{*key}", get(object_get))
        .route("/html/", get(search))
        .route("/news/story", get(story))
        .route("/img/scene.png", get(photo))
        .route("/v1/speech", post(no_voices))
        .fallback(any(elsewhere))
        .with_state(Arc::clone(&world));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    world.lock().unwrap().base = base.clone();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (base, world)
}

// ── Media ──

/// FFmpeg and FFprobe, when this machine has them (cutting and probing footage needs both).
fn media_tools() -> bool {
    let has = |tool: &str| {
        std::process::Command::new(tool)
            .arg("-version")
            .output()
            .is_ok_and(|output| output.status.success())
    };
    let found = common::ffmpeg().is_some() && has("ffprobe");
    if !found {
        eprintln!("skipped: no FFmpeg here to make and cut footage");
    }
    found
}

/// Six seconds of picture and sound, made by FFmpeg.
fn test_video(path: &FsPath) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let made = std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x240:rate=25",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440",
            "-t",
            "6",
            "-c:v",
            "libx264",
            "-g",
            "25",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(path)
        .status()
        .unwrap();
    assert!(made.success());
}

fn png(dir: &FsPath) -> Vec<u8> {
    let path = dir.join("scene.png");
    let made = std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=navy:s=900x600",
            "-frames:v",
            "1",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(made.success());
    std::fs::read(path).unwrap()
}

// ── Scripts as Script mode keeps them ──

fn word(id: usize, text: &str, start: u64, end: u64, speaker: &str) -> Value {
    json!({ "id": format!("w{id:05}"), "text": text, "startMs": start, "endMs": end, "speaker": speaker })
}

/// A footage script from a Drive file: an interview's words, nothing written yet.
fn footage_script(id: &str, title: &str) -> Value {
    json!({
        "id": id,
        "title": title,
        "sourceKind": "drive",
        "sourceUrl": format!("https://drive.google.com/file/d/{FOOTAGE}/view"),
        "originalPath": "",
        "status": "ready",
        "progress": 100,
        "error": null,
        "durationMs": 6000,
        "words": [
            word(0, "Where", 500, 800, "Detective"),
            word(1, "were", 800, 1000, "Detective"),
            word(2, "you?", 1000, 1400, "Detective"),
            word(3, "I", 2000, 2200, "Jane"),
            word(4, "was", 2200, 2500, "Jane"),
            word(5, "home.", 2500, 3000, "Jane"),
            word(6, "Alone?", 3500, 4000, "Detective"),
            word(7, "Yes.", 4500, 5000, "Jane"),
        ],
        "clips": [],
        "overview": [],
        "parts": [],
        "notes": [],
        "kind": "interrogation",
        "revision": 1,
        "createdAt": 1_700_000_000_000_u64,
        "updatedAt": 1_700_000_000_000_u64,
    })
}

/// The same script written: two cut-ins, each before a range of the interview (one with a producer's note).
fn written_script(id: &str, title: &str) -> Value {
    let mut script = footage_script(id, title);
    script["clips"] = json!([
        { "id": "k1", "startMs": 0, "endMs": 3000, "kind": "cut-in", "narration": "She came in on a Monday.",
          "notes": [{ "id": "n1", "text": "Show the station", "anchor": { "quote": "Monday" } }] },
        { "id": "f1", "startMs": 380, "endMs": 1700 },
        { "id": "k2", "startMs": 0, "endMs": 3000, "kind": "cut-in", "narration": "Her answer never changed." },
        { "id": "f2", "startMs": 1880, "endMs": 5300 },
    ]);
    script["builtAt"] = json!(1_700_000_100_000_u64);
    script
}

/// Writes `script` where Script mode keeps it, with its footage's copy beside it (`edit-shared.json`).
fn put_script(app: &App, script: &Value, footage: bool) -> PathBuf {
    let dir = app
        .store
        .home()
        .join("script/scripts")
        .join(script["id"].as_str().unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("script.json"),
        serde_json::to_string_pretty(script).unwrap(),
    )
    .unwrap();
    if footage {
        test_video(&dir.join("source.mp4"));
        std::fs::write(
            dir.join("edit-shared.json"),
            json!([{ "source": FOOTAGE, "key": format!("edit/originals/sha256/{HEX}/source.mp4"), "file": "source.mp4" }]).to_string(),
        )
        .unwrap();
    }
    dir
}

fn read_json(path: &FsPath) -> Value {
    let text =
        std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(&text).unwrap()
}

/// A stand-in `claude` that fails at once: nothing in these tests may reach a real one.
fn no_claude(home: &FsPath) -> PathBuf {
    let path = home.join("no-claude");
    common::program::test_program(&path, "#!/bin/sh\necho 'no Claude in tests' >&2\nexit 1\n");
    path
}

async fn until(what: &str, mut check: impl FnMut() -> bool) {
    let began = Instant::now();
    while !check() {
        assert!(began.elapsed() < PATIENCE, "never happened: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// ── Edit in this process (no background rounds) ──

/// The cloud's settings on `client`: asking the mock, signed in (a relay token) or not.
fn sign_in(client: &Client, base: &str, on: bool) {
    client.app.accounts.configure(|settings| {
        settings.url = base.to_owned();
        settings.relay_token = on.then(|| "test-token".to_owned());
        settings.open_browser = false;
        settings.desktop_notices = false;
    });
    client.app.relay.set_url(base);
}

/// An Edit on a temporary home asking the mock, with the import runner as `serve` sets them.
fn open(home: &Home, base: &str, on: bool) -> Client {
    let client = Client::open(home);
    sign_in(&client, base, on);
    let app = &client.app;
    app.relay.set_unchecked_wait(Duration::from_millis(0));
    app.cloud.set_timing(|timing| {
        timing.retry_unit = Duration::from_millis(1);
        timing.query_retry = Duration::from_millis(10);
    });
    app.agent.use_claude(Some(no_claude(home.path())));
    edit_server::script_import::register(app);
    client
}

fn script_of(app: &App, id: &str) -> Vec<ScriptBlock> {
    app.store
        .get(id)
        .and_then(|live| live.project.script.clone())
        .map(|script| script.blocks)
        .unwrap_or_default()
}

async fn job_of(client: &Client, id: &str) -> Value {
    let job = client.get(&format!("/api/projects/{id}/script/job")).await;
    assert_eq!(job.status, StatusCode::OK, "{}", job.text());
    job.json()["job"].clone()
}

/// Waits for project `id`'s import to reach `state` (and let go of the project): its job.
async fn import_reaches(client: &Client, id: &str, state: &str) -> Value {
    let began = Instant::now();
    loop {
        let job = job_of(client, id).await;
        if (job["state"] == state || state == "done" && only_voice_refused(&job))
            && !client.app.project_scripts.working(id)
        {
            return job;
        }
        assert!(
            job["state"] != "failed" || state == "failed",
            "the import failed: {job}"
        );
        assert!(
            began.elapsed() < PATIENCE,
            "the import never reached {state}: {job}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Laid out, with only the stand-in voice waiting on these tests' relay, which refuses every voice (`no_voices`).
fn only_voice_refused(job: &Value) -> bool {
    let after = job["after"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    job["state"] == "waiting"
        && after.iter().any(|line| line["step"] == "voiceover")
        && after.iter().all(|line| {
            line["state"] != "waiting"
                || line["step"] == "voiceover"
                    && line["note"]
                        .as_str()
                        .is_some_and(|note| note.contains("no voices in tests"))
        })
}

fn error_of(answer: &common::Answer) -> String {
    answer.json()["error"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

// ── MCP ──

fn tool_request(token: &str, id: &str, name: &str, args: &Value) -> Request<Body> {
    Request::builder()
        .method(Method::POST)
        .uri(format!("/mcp?project={id}&by=edit"))
        .header(header::HOST, HOST)
        .header("x-edit-token", token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": args } })
                .to_string(),
        ))
        .unwrap()
}

/// What a tool's answer said: (failed, its words).
async fn said_of(response: Response) -> (bool, String) {
    use http_body_util::BodyExt;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let answer: Value = serde_json::from_slice(&bytes).unwrap();
    let result = answer["result"].clone();
    assert!(result.is_object(), "{answer}");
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

/// Tool `name` called as Edit's own agent on project `id`.
async fn tool(client: &Client, id: &str, name: &str, args: Value) -> (bool, String) {
    let response = client
        .router
        .clone()
        .oneshot(tool_request(&client.token, id, name, &args))
        .await
        .unwrap();
    said_of(response).await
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

/// `reset_edit` on project `id`, answered `accept` once Edit asks: what it said.
async fn reset_answered(client: &Client, id: &str, accept: bool) -> String {
    let (router, request) = (
        client.router.clone(),
        tool_request(&client.token, id, "reset_edit", &json!({})),
    );
    let call = tokio::spawn(async move { said_of(router.oneshot(request).await.unwrap()).await });
    let began = Instant::now();
    loop {
        let pending = client
            .get(&format!("/api/projects/{id}/reset"))
            .await
            .json();
        if !pending["pending"].is_null() {
            break;
        }
        assert!(began.elapsed() < PATIENCE, "the reset was never asked");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let answered = client
        .post(
            &format!("/api/projects/{id}/reset"),
            json!({ "accept": accept }),
        )
        .await;
    assert_eq!(answered.status, StatusCode::OK, "{}", answered.text());
    let (failed, said) = call.await.unwrap();
    assert!(!failed, "reset_edit failed: {said}");
    said
}

// ── The handoff, in this process ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_handoff_makes_an_edit_project_and_its_import_lays_the_script_out() {
    let _turn = SERIAL.lock().await;
    if !media_tools() {
        return;
    }
    let home = Home::new();
    let (base, _world) = mock().await;
    let client = open(&home, &base, false);
    let app = Arc::clone(&client.app);

    // Nothing written yet: refused, and nothing made.
    put_script(&app, &footage_script(SCRIPT, "Jane Doe Interview"), true);
    let projects = app.store.list().len();
    let early = client
        .post(&format!("/api/script/handoff/{SCRIPT}/import"), json!({}))
        .await;
    assert_eq!(early.status, StatusCode::BAD_REQUEST, "{}", early.text());
    assert_eq!(
        error_of(&early),
        "This script isn't written yet. Build it first."
    );
    assert_eq!(app.store.list().len(), projects);

    // Written: a project of its own, its blocks the script's, laid out once its footage is cut and imported.
    put_script(&app, &written_script(SCRIPT, "Jane Doe Interview"), false);
    let made = client
        .post(
            &format!("/api/script/handoff/{SCRIPT}/import"),
            json!({ "prompt": "Start the editing workflow." }),
        )
        .await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.text());
    let id = made.json()["project"].as_str().unwrap().to_owned();
    // The message that starts the edit is kept from the moment it's made.
    assert_eq!(
        edit_server::local::first_prompt(app.store.home(), &id).as_deref(),
        Some("Start the editing workflow.")
    );
    let live = app.store.get(&id).unwrap();
    assert_eq!(live.project.name, "Jane Doe Interview");
    assert_eq!(live.project.style, edit_core::Style::Interrogation);
    let source = live.project.script.as_ref().unwrap().source.clone();
    assert_eq!(source.as_deref(), Some(format!("script:{SCRIPT}").as_str()));

    let job = import_reaches(&client, &id, "done").await;
    assert_eq!(job["files"][0]["state"], "done", "{job}");
    let blocks = script_of(&app, &id);
    assert_eq!(blocks.len(), 4);
    match &blocks[0] {
        ScriptBlock::Narration {
            text,
            comments,
            origin,
            clip,
            ..
        } => {
            assert_eq!(text, "She came in on a Monday.");
            assert_eq!(comments[0].text, "Show the station");
            assert_eq!(comments[0].on.as_deref(), Some("Monday"));
            assert_eq!(origin.as_deref(), Some("k1"));
            assert!(clip.is_some(), "the cut-in has its card");
        }
        other => panic!("not narration: {other:?}"),
    }
    match &blocks[3] {
        ScriptBlock::Footage {
            file,
            start,
            end,
            media,
            clip,
            ..
        } => {
            assert_eq!(file, FOOTAGE);
            assert!((start - 1.88).abs() < 1e-6 && (end - 5.3).abs() < 1e-6);
            assert!(media.is_some() && clip.is_some(), "the range is laid out");
            // Its media keeps the Drive file it came from, and which seconds of it the excerpt holds.
            let live = app.store.get(&id).unwrap();
            let used = live.project.media(media.as_deref().unwrap()).unwrap();
            let origin = used.origin.clone().unwrap_or_default();
            assert!(
                origin == format!("drive:{FOOTAGE}")
                    || origin.starts_with(&format!("drive:{FOOTAGE}#")),
                "{origin}"
            );
        }
        other => panic!("not footage: {other:?}"),
    }
    let live = app.store.get(&id).unwrap();
    assert!(edit_server::project_script::laid_out(&live.project));
    assert!(
        live.project.clips.len() >= 4,
        "{}",
        live.project.clips.len()
    );

    // Script mode knows which project the script became, as the record says.
    let edit = client
        .get(&format!("/api/script/scripts/{SCRIPT}/edit"))
        .await;
    assert_eq!(edit.json()["project"], json!(id));
    let record = read_json(&home.path().join("script-imports.json"));
    assert_eq!(record[SCRIPT], json!(id));

    // script mode's list is the cloud's: signed out, it says so.
    let listed = client.get("/api/script/handoff").await;
    assert_eq!(listed.status, StatusCode::BAD_REQUEST);
    assert!(
        error_of(&listed).contains("Edit's cloud"),
        "{}",
        listed.text()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cloud_scripts_are_listed_and_a_shared_original_comes_down_for_the_import() {
    let _turn = SERIAL.lock().await;
    if !media_tools() {
        return;
    }
    let home = Home::new();
    let (base, world) = mock().await;
    let client = open(&home, &base, false);
    let app = Arc::clone(&client.app);
    // A project only this machine has, made from script d4 before.
    let made_before = client.new_project("Made here").await;
    std::fs::write(
        home.path().join("script-imports.json"),
        json!({ "d4": made_before, "gone": "p-no-such-project" }).to_string(),
    )
    .unwrap();
    sign_in(&client, &base, true);

    let original = format!("edit/originals/sha256/{HEX}/interview.mp4");
    let video = home.path().join("upload/interview.mp4");
    test_video(&video);
    let mut shared = written_script("e5", "Shared Interview");
    shared["sourceUrl"] = json!("");
    shared["parts"] = json!([{
        "title": "Interview", "startMs": 0, "durationMs": 6000,
        "mediaSource": format!("sha256:{HEX}"), "originalKey": original,
    }]);
    {
        let mut world = world.lock().unwrap();
        world
            .objects
            .insert(original.clone(), std::fs::read(&video).unwrap());
        world.objects.insert(
            format!("{SCRIPT_KEYS}bodies/e5.json"),
            shared.to_string().into_bytes(),
        );
        world.objects.insert(
            format!("{SCRIPT_KEYS}bodies/b2.json"),
            footage_script("b2", "Newest").to_string().into_bytes(),
        );
        world.rows = vec![
            json!({ "scriptId": "a1", "title": "Older, handed over", "rev": 3, "updatedAt": 1000,
                    "summary": { "kind": "courtroom", "clipCount": 4, "durationMs": 60_000, "cutInCount": 2, "builtAt": 900 },
                    "handoff": { "at": 2000, "by": "Sam", "rev": 2 } }),
            json!({ "scriptId": "b2", "title": "Newest", "rev": 1, "updatedAt": 5000, "bodyKey": format!("{SCRIPT_KEYS}bodies/b2.json"),
                    "summary": { "kind": "foia", "clipCount": 0 } }),
            json!({ "scriptId": "c3", "title": "Deleted", "rev": 1, "updatedAt": 6000, "deletedAt": 6500, "summary": {} }),
            json!({ "scriptId": "d4", "title": "Made here", "rev": 2, "updatedAt": 3000,
                    "summary": { "sourceKind": "commentary", "draftWords": 800 },
                    "handoff": { "at": 1500, "rev": 2 } }),
            json!({ "scriptId": "e5", "title": "Shared Interview", "rev": 1, "updatedAt": 4000, "bodyKey": format!("{SCRIPT_KEYS}bodies/e5.json"),
                    "summary": { "kind": "interrogation", "clipCount": 4, "cutInCount": 2, "builtAt": 3900 } }),
        ];
    }

    // Those handed over first (latest handoff first), then the newest; a deleted one left out.
    let listed = client.get("/api/script/handoff").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.text());
    let scripts = listed.json()["scripts"].as_array().unwrap().clone();
    let ids: Vec<&str> = scripts
        .iter()
        .map(|one| one["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["a1", "d4", "b2", "e5"]);
    assert_eq!(scripts[0]["style"], "courtroom");
    assert_eq!(scripts[0]["built"], true);
    assert_eq!(scripts[0]["builtAt"], 900);
    assert_eq!(scripts[0]["handoff"]["changed"], true);
    assert_eq!(scripts[0]["handoff"]["by"], "Sam");
    // A commentary written before Edit took them out (Dec 2026) still lists, in no style.
    assert!(scripts[1]["style"].is_null());
    assert_eq!(scripts[1]["project"], json!(made_before));
    assert_eq!(scripts[1]["handoff"]["changed"], false);
    assert_eq!(scripts[2]["style"], "bodycam");
    assert_eq!(scripts[2]["built"], false);
    assert!(scripts[2]["project"].is_null());

    // The cloud's body is read when this machine has no copy: not written, refused.
    let unwritten = client
        .post("/api/script/handoff/b2/import", json!({}))
        .await;
    assert_eq!(
        unwritten.status,
        StatusCode::BAD_REQUEST,
        "{}",
        unwritten.text()
    );
    assert_eq!(
        error_of(&unwritten),
        "This script isn't written yet. Build it first."
    );

    // A folder's recording shared through Edit's originals comes down from R2 for the import.
    let made = client
        .post("/api/script/handoff/e5/import", json!({}))
        .await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.text());
    let id = made.json()["project"].as_str().unwrap().to_owned();
    import_reaches(&client, &id, "done").await;
    let blocks = script_of(&app, &id);
    match &blocks[1] {
        ScriptBlock::Footage {
            file, notes, media, ..
        } => {
            assert_eq!(file, &format!("sha256:{HEX}"));
            assert_eq!(notes[0], format!("Shared original: {original}"));
            assert!(media.is_some());
        }
        other => panic!("not footage: {other:?}"),
    }
    let kept = home
        .path()
        .join("media/drive/shared")
        .join(HEX)
        .join("interview.mp4");
    assert!(kept.is_file(), "the original is kept at {}", kept.display());
    let asked = world.lock().unwrap().asked.clone();
    assert!(asked.contains(&format!("GET /r2/{original}")), "{asked:?}");
    assert!(
        asked.contains(&format!("GET /r2/{SCRIPT_KEYS}bodies/e5.json")),
        "{asked:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_script_tools_research_answer_the_import_and_reset_the_edit() {
    let _turn = SERIAL.lock().await;
    if !media_tools() {
        return;
    }
    let home = Home::new();
    let (base, world) = mock().await;
    world.lock().unwrap().photo = png(home.path());
    let client = open(&home, &base, false);
    let app = Arc::clone(&client.app);
    *edit_server::mcp::tools::script::RESET_WAIT.lock() = Duration::from_secs(60);

    // A script with a second recording nobody can fetch here: the import waits on it.
    let mut script = written_script(SCRIPT, "Two Recordings");
    script["sourceUrl"] = json!("");
    script["durationMs"] = json!(12_000);
    script["parts"] = json!([
        { "title": "One", "startMs": 0, "durationMs": 6000, "url": format!("https://drive.google.com/file/d/{FOOTAGE}/view") },
        { "title": "Two", "startMs": 6000, "durationMs": 6000, "url": format!("https://drive.google.com/file/d/{MISSING}/view") },
    ]);
    script["clips"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "f3", "startMs": 7000, "endMs": 9000 }));
    put_script(&app, &script, true);
    let made = client
        .post(&format!("/api/script/handoff/{SCRIPT}/import"), json!({}))
        .await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.text());
    let id = made.json()["project"].as_str().unwrap().to_owned();
    let waiting = import_reaches(&client, &id, "waiting").await;
    assert!(
        waiting["error"]
            .as_str()
            .unwrap()
            .starts_with("1 of 2 files couldn't be downloaded"),
        "{waiting}"
    );

    // The agent's answers to the import: a bad link refused, then going on without the file.
    let unknown = refused(
        &client,
        &id,
        "skip_footage",
        json!({ "file": "1NotInTheScript00" }),
    )
    .await;
    assert!(unknown.contains("no footage file"), "{unknown}");
    let bad_link = refused(
        &client,
        &id,
        "replace_footage",
        json!({ "file": MISSING, "url": "https://example.com/folder" }),
    )
    .await;
    assert!(bad_link.contains("Give a link to one video"), "{bad_link}");
    // A signed-out Drive account can recover. Never turn that wait into a black card.
    let pending = refused(&client, &id, "skip_footage", json!({ "file": MISSING })).await;
    assert!(pending.contains("still bringing"), "{pending}");
    let mut job = app.project_scripts.get(&id).unwrap();
    let row = job["files"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|row| row["file"] == MISSING)
        .unwrap();
    assert_eq!(row["state"], "waiting");
    // Once the storage provider confirms the recording was deleted, the question is the person's.
    row["state"] = json!("failed");
    row["why"] = json!("person");
    row["error"] = json!("File deleted");
    row.as_object_mut().unwrap().remove("retry_at");
    app.project_scripts.set(&id, job);
    let skipped = ok(&client, &id, "skip_footage", json!({ "file": MISSING })).await;
    assert!(skipped.contains("black cards"), "{skipped}");
    import_reaches(&client, &id, "done").await;
    let live = app.store.get(&id).unwrap();
    assert!(edit_server::project_script::laid_out(&live.project));
    let laid = live.project.clips.len();

    // The project's state for recovery, then realigning (no words heard: nothing moves).
    let recovery: Value =
        serde_json::from_str(&ok(&client, &id, "recover_project", json!({})).await).unwrap();
    assert_eq!(
        recovery["narration"].as_array().unwrap().len(),
        2,
        "{recovery}"
    );
    assert!(recovery.get("subtitle_coverage").is_some(), "{recovery}");
    assert_eq!(app.store.get(&id).unwrap().rev, live.rev);
    assert_eq!(recovery["unresolved_blocks"], json!([]), "{recovery}");
    let realigned = ok(&client, &id, "realign_script", json!({})).await;
    assert_eq!(
        realigned,
        "every range already starts and ends on its words"
    );

    // A cut-in added at the start: a card, the script's new block, the rest moved along.
    let added = ok(
        &client,
        &id,
        "add_cut_in",
        json!({ "text": "It was a cold night.", "at": 0 }),
    )
    .await;
    assert!(added.starts_with("added cut-in "), "{added}");
    let live = app.store.get(&id).unwrap();
    let blocks = script_of(&app, &id);
    assert!(
        matches!(&blocks[0], ScriptBlock::Narration { text, .. } if text == "It was a cold night.")
    );
    assert!(live.project.clips.len() > laid);
    let with_added = live.project.clips.len();
    let off_cut = refused(
        &client,
        &id,
        "add_cut_in",
        json!({ "text": "Nope.", "at": 7 }),
    )
    .await;
    assert!(off_cut.contains("at must be a cut"), "{off_cut}");

    // The case researched on the web (the mock's search and story).
    edit_server::research_web::use_web(Some(base.clone()));
    edit_server::research::use_search(Some(base.clone()));
    let found = ok(
        &client,
        &id,
        "search_web",
        json!({ "query": "Jane Doe neighbour" }),
    )
    .await;
    assert!(found.contains(&format!("{base}/news/story")), "{found}");
    let page = ok(
        &client,
        &id,
        "read_page",
        json!({ "url": format!("{base}/news/story") }),
    )
    .await;
    assert!(page.contains("Detectives spoke to Jane Doe"), "{page}");
    let saved = ok(
        &client,
        &id,
        "add_article",
        json!({ "url": format!("{base}/news/story"), "summary": "The first interview." }),
    )
    .await;
    assert!(saved.contains("Woman questioned over neighbour"), "{saved}");
    let articles = ok(&client, &id, "case_articles", json!({})).await;
    assert!(articles.contains("Daily Test"), "{articles}");
    edit_server::research_web::use_web(None);
    edit_server::research::use_search(None);
    let review = refused(
        &client,
        &id,
        "read_review",
        json!({ "url": "https://feedback.spheceo.com/r/abc" }),
    )
    .await;
    assert!(review.contains("Frame.io share link"), "{review}");

    // Someone edits, then the agent asks to reset: declined, nothing changes; accepted, the first layout is back.
    app.store
        .update(&id, "edit", |project| {
            project.clips.truncate(2);
            Ok(())
        })
        .unwrap();
    let declined = reset_answered(&client, &id, false).await;
    assert!(declined.contains("didn't accept the reset"), "{declined}");
    assert_eq!(app.store.get(&id).unwrap().project.clips.len(), 2);
    let accepted = reset_answered(&client, &id, true).await;
    assert!(
        accepted.starts_with("Reset: the edit is back to the script's first layout"),
        "{accepted}"
    );
    let live = app.store.get(&id).unwrap();
    assert_eq!(
        live.project.clips.len(),
        with_added,
        "the script laid out again"
    );
    assert!(edit_server::project_script::laid_out(&live.project));
}

// ── The script agent, served (its turns call back into Edit's port) ──

/// Answers `--version` and `auth status`; for its one turn, calls the tools the script names on the turn's MCP server,
/// sleeps if it says so, then answers with its words (and its structured answer). A script may hold `phases`: the first
/// whose `when` is in the prompt is the turn's.
const MOCK: &str = r#"#!/usr/bin/env python3
import json, os, sys, time, urllib.request

LOG = __LOG__
SCRIPT = __SCRIPT__
argv = sys.argv[1:]

def log(entry):
    with open(LOG, "a") as f:
        f.write(json.dumps(entry) + "\n")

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

log({"start": argv})
session = "session-" + str(os.getpid())

def emit(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()

def text_of(message):
    content = message.get("message", {}).get("content")
    if isinstance(content, str):
        return content
    return "".join(block.get("text", "") for block in content if block.get("type") == "text")

def call(tool, arguments):
    config = json.loads(arg("--mcp-config"))["mcpServers"]["script"]
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": arguments}}).encode()
    request = urllib.request.Request(config["url"], data=body, headers={"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}, method="POST")
    with urllib.request.urlopen(request, timeout=60) as answer:
        result = json.loads(answer.read())["result"]
    said = "".join(item.get("text", "") for item in result.get("content", []))
    log({"mcp": tool, "url": config["url"], "error": bool(result.get("isError")), "text": said})

def turn(message):
    log({"prompt": text_of(message), "system": arg("--system-prompt") or ""})
    emit({"type": "system", "subtype": "init", "session_id": session, "model": arg("--model"), "cwd": os.getcwd(), "tools": [], "mcp_servers": [{"name": "script", "status": "connected"}]})
    script = {"calls": [], "answer": "Done."}
    if os.path.exists(SCRIPT):
        with open(SCRIPT) as f:
            script = json.load(f)
    for phase in script.get("phases", []):
        if phase["when"] in text_of(message):
            script = phase
            break
    if arg("--effort") in script.get("overthinkAt", []):
        # Claude Code 2.1.346 when a reply's thinking meets the output limit: it says so and thinks on, for minutes.
        emit({"type": "assistant", "session_id": session, "parent_tool_use_id": None,
              "message": {"id": "msg_0", "role": "assistant", "model": arg("--model"), "content": [{"type": "thinking", "thinking": ""}]}})
        emit({"type": "user", "session_id": session, "isSynthetic": True, "parent_tool_use_id": None,
              "message": {"role": "user", "content": [{"type": "text", "text": "Output token limit hit. Resume directly."}]}})
        time.sleep(600)
    for tool, arguments in script["calls"]:
        call(tool, arguments)
    time.sleep(script.get("sleep", 0))
    answer = script["answer"]
    emit({"type": "assistant", "session_id": session, "parent_tool_use_id": None,
          "message": {"id": "msg_1", "role": "assistant", "model": arg("--model"), "content": [{"type": "text", "text": answer}]}})
    emit({"type": "result", "subtype": "success", "is_error": False, "duration_ms": 12, "num_turns": 1, "session_id": session,
          "total_cost_usd": 0.02, "result": answer, "structured_output": script.get("structured"), "usage": {"input_tokens": 10, "output_tokens": 5}})

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    message = json.loads(line)
    kind = message.get("type")
    if kind == "control_request":
        answer = {}
        if message.get("request", {}).get("subtype") == "initialize":
            answer = {"commands": [], "models": [], "account": {"subscriptionType": "max"}}
        emit({"type": "control_response", "response": {"subtype": "success", "request_id": message.get("request_id"), "response": answer}})
    elif kind == "user":
        turn(message)
"#;

/// A python3 on this machine, or the test is skipped.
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

struct Edit {
    _server: edit_server::Server,
    app: Arc<App>,
    http: reqwest::Client,
    base: String,
    token: String,
    log: PathBuf,
    script: PathBuf,
}

impl Edit {
    /// A served Edit on `home`, signed out, asking the mock at `relay`; its Claude the stand-in.
    async fn start(home: &Home, relay: &str) -> Self {
        let server = edit_server::serve(home.config()).await.unwrap();
        let app = Arc::clone(&server.app);
        app.asks
            .stand_in(Arc::new(|question: &edit_server::ask_claude::Question| {
                Err(format!("{}: Claude isn't asked in tests", question.label))
            }));
        app.accounts.configure(|settings| {
            settings.url = relay.to_owned();
            settings.relay_token = None;
            settings.open_browser = false;
            settings.desktop_notices = false;
        });
        app.relay.set_url(relay);
        app.script.sync.stop();
        let log = home.path().join("fake-claude.log");
        let script = home.path().join("fake-claude.json");
        let mock = home.path().join("fake-claude");
        common::program::test_program(
            &mock,
            &MOCK
                .replace("__LOG__", &json!(log.to_string_lossy()).to_string())
                .replace("__SCRIPT__", &json!(script.to_string_lossy()).to_string()),
        );
        app.agent.use_claude(Some(mock));
        let token = app.api_token.clone().unwrap();
        let base = format!("http://{}", server.addr);
        Self {
            _server: server,
            app,
            http: reqwest::Client::new(),
            base,
            token,
            log,
            script,
        }
    }

    /// The stand-in's next turn: these tool calls, then these words (after `sleep` seconds).
    fn script(&self, calls: &Value, answer: &str, sleep: u64) {
        std::fs::write(
            &self.script,
            json!({ "calls": calls, "answer": answer, "sleep": sleep }).to_string(),
        )
        .unwrap();
    }

    /// The stand-in's next turns, each told apart by what its prompt holds.
    fn phases(&self, phases: &Value) {
        std::fs::write(
            &self.script,
            json!({ "calls": [], "answer": "Done.", "phases": phases }).to_string(),
        )
        .unwrap();
    }

    /// The prompts Claude was given (`prompt`, `system`), in order.
    fn prompts(&self) -> Vec<Value> {
        let mut all = self.log();
        all.retain(|entry| entry.get("prompt").is_some());
        all
    }

    /// The stand-in's log, one entry a line.
    fn log(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    async fn send(&self, method: Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.base))
            .header("x-edit-token", &self.token);
        if let Some(body) = body {
            request = request
                .header("content-type", "application/json")
                .body(body.to_string());
        }
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        let bytes = response.bytes().await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// Waits for script `id`'s job to end: its status.
    async fn job_ended(&self, id: &str) -> Value {
        let began = Instant::now();
        loop {
            let (status, job) = self
                .send(
                    Method::GET,
                    &format!("/api/script/scripts/{id}/build"),
                    None,
                )
                .await;
            assert_eq!(status, 200, "{job}");
            if job["running"] == false {
                return job;
            }
            assert!(began.elapsed() < PATIENCE, "the job never ended: {job}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_short_follow_up_keeps_legacy_feedback_and_a_long_transcript() {
    let _turn = SERIAL.lock().await;
    if !python() {
        return;
    }
    let home = Home::new();
    let (relay, _world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    let mut script = written_script(SCRIPT, "Interview");
    script["clips"][0]["notes"][0]["anchor"] = json!({"quote": "Monday", "start": 17, "end": 23});
    let words = script["words"].as_array_mut().unwrap();
    for i in 8..50_000 {
        let start = 6000 + i as u64 * 300;
        words.push(word(i, "interview", start, start + 280, "Jane"));
    }
    words.push(word(50_000, "Goodbye.", 15_006_000, 15_006_300, "Jane"));
    script["durationMs"] = json!(15_007_000);
    let dir = put_script(&edit.app, &script, false);
    std::fs::write(
        dir.join("chat.json"),
        json!([
            {"role":"user","text":"Open on the first answer.","at":1},
            {"role":"assistant","text":"Move the first cut-in after it?","at":2}
        ])
        .to_string(),
    )
    .unwrap();
    edit.phases(&json!([{
        "when": "The producer asks: Do so", "calls": [], "answer": "",
        "structured": { "answer": "Moved the opening.", "edits": [
            { "op": "move", "ids": ["i1"], "afterId": "i2" }
        ] }
    }]));
    let (status, started) = edit
        .send(
            Method::POST,
            &format!("/api/script/scripts/{SCRIPT}/revise"),
            Some(json!({"request":"Do so"})),
        )
        .await;
    assert_eq!(status, 200, "{started}");
    let job = edit.job_ended(SCRIPT).await;
    assert!(job["error"].is_null(), "{job}");
    let prompts = edit.prompts();
    let prompt = prompts
        .iter()
        .find_map(|entry| {
            entry["prompt"]
                .as_str()
                .filter(|text| text.contains("The producer asks: Do so"))
        })
        .unwrap();
    assert!(prompt.len() > 500_000 && prompt.contains("Goodbye."));
    assert!(prompt.contains("Producer: Open on the first answer."));
    assert!(prompt.contains("Editor: Move the first cut-in after it?"));
    assert_eq!(read_json(&dir.join("script.json"))["clips"][0]["id"], "f1");
    let chat = read_json(&dir.join("chat.json"));
    assert_eq!(chat[0]["role"], "producer");
    assert_eq!(chat[1]["role"], "editor");
}

/// Claude's window shrunk for a test, put back as it ends.
struct SmallClaude(Limits);

impl SmallClaude {
    fn now() -> Self {
        let small = Limits {
            whole: 6_000,
            part: 3_000,
            kept: 2_000,
        };
        Self(std::mem::replace(&mut *LIMITS.lock(), small))
    }
}

impl Drop for SmallClaude {
    fn drop(&mut self) {
        *LIMITS.lock() = self.0;
    }
}

/// JJ's 64 hours (Dec 27), refused whole: read in parts first, the script written from what they kept, the rest a tool
/// away. A part that fails leaves the others read for the next build, and a revision reads nothing again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_transcript_too_long_for_claude_is_read_in_parts_and_built_from_them() {
    let _turn = SERIAL.lock().await;
    if !python() || !media_tools() {
        return;
    }
    let _sizes = SmallClaude::now();
    let home = Home::new();
    let (relay, _world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    let mut script = footage_script(SCRIPT, "Jane Doe Interview");
    let words: Vec<Value> = (0..1_500)
        .map(|i| {
            let at = i as u64 * 1_000;
            let text = match i {
                1_400 => "Trooper".to_owned(),
                _ if i % 5 == 4 => format!("said{i}."),
                _ => format!("said{i}"),
            };
            let speaker = if i / 10 % 2 == 0 { "Detective" } else { "Jane" };
            word(i, &text, at, at + 900, speaker)
        })
        .collect();
    script["words"] = json!(words);
    script["durationMs"] = json!(1_500_000);
    let dir = put_script(&edit.app, &script, true);

    let kept = |part: usize, first: usize| {
        json!({
            "when": format!("YOUR PART: {part} of "), "answer": "", "calls": [],
            "structured": { "summary": format!("Part {part}'s map."), "stretches": [
                { "firstWordId": format!("w{first}"), "lastWordId": format!("w{}", first + 9), "worth": 3 },
            ] },
        })
    };
    let path = format!("/api/script/scripts/{SCRIPT}/build");
    let build = || edit.send(Method::POST, &path, Some(json!({})));
    let part_prompts = || {
        edit.prompts()
            .iter()
            .filter(|entry| entry["prompt"].as_str().unwrap().contains("YOUR PART: "))
            .count()
    };

    // The second part's reader answers with nothing, twice: the build stops, the others' parts kept.
    let silent = json!({ "when": "YOUR PART: 2 of ", "answer": "Nothing.", "calls": [] });
    edit.phases(&json!([
        kept(1, 100),
        silent,
        kept(3, 1_100),
        kept(4, 1_200)
    ]));
    assert_eq!(build().await.0, 200);
    let job = edit.job_ended(SCRIPT).await;
    assert!(
        job["error"].as_str().unwrap().contains("expected shape"),
        "{job}"
    );
    let first = part_prompts();
    let read = read_json(&dir.join("long-read.json"));
    assert_eq!(read["whole"], false);
    let count = read["parts"].as_array().unwrap().len() + 1;
    assert_eq!(first, count + 1);

    edit.phases(&json!([
        kept(2, 700),
        { "when": "YOUR PHASE: THE OUTLINE", "answer": "Outlined.", "calls": [
            ["read_transcript", { "find": "trooper" }],
            ["read_transcript", { "from": "w1400", "to": "w1404" }],
            ["set_outline", {
                "opening": "one-run",
                "report": "One cut-in before the interview.",
                "sections": [{ "title": "Opening", "plan": "Her answer, w100 to w109.", "seconds": 10 }],
            }],
        ] },
        { "when": "YOUR PHASE: SECTION 1 OF 1", "answer": "Written.", "calls": [
            ["add_section", { "items": [
                { "kind": "clip", "firstWordId": "w100", "lastWordId": "w104" },
                { "kind": "cut-in", "narration": "She came in on a Monday." },
                { "kind": "clip", "firstWordId": "w100", "lastWordId": "w109" },
                { "kind": "clip", "firstWordId": "w1400", "lastWordId": "w1404" },
                { "kind": "cut-in", "narration": "Her answer never changed." },
            ] }],
            ["finish_section", {}],
        ] },
        { "when": "YOUR PHASE: THE FINISH", "answer": "Finished.", "calls": [
            ["finish", { "report": "One cut-in before the interview.", "blockers": [] }],
        ] },
        { "when": "fresh eyes", "answer": "", "calls": [], "structured": { "answer": "Nothing to fix.", "edits": [], "blockers": [] } },
        { "when": "The producer asks: Do so", "answer": "", "calls": [["read_transcript", { "from": "w700", "to": "w704" }]],
          "structured": { "answer": "It stands.", "edits": [] } },
    ]));
    assert_eq!(build().await.0, 200);
    let job = edit.job_ended(SCRIPT).await;
    assert!(job["error"].is_null(), "{job}");
    assert_eq!(part_prompts(), first + 1, "only the missing part is read");
    assert_eq!(read_json(&dir.join("long-read.json"))["whole"], true);

    let prompts = edit.prompts();
    let outline = prompts
        .iter()
        .find(|entry| entry["prompt"].as_str().unwrap().contains("THE OUTLINE"))
        .unwrap()["system"]
        .as_str()
        .unwrap();
    assert!(outline.contains("Part 2's map.") && outline.contains("said705"));
    assert!(outline.contains("left out …]") && !outline.contains("said800"));
    let fresh = prompts
        .iter()
        .filter_map(|entry| entry["prompt"].as_str())
        .find(|prompt| prompt.contains("with fresh eyes"))
        .unwrap();
    assert!(fresh.contains("Part 2's map.") && !fresh.contains("read_transcript"));
    // The script's own clip, which no reader kept.
    assert!(fresh.contains("Trooper"));

    let (status, started) = edit
        .send(
            Method::POST,
            &format!("/api/script/scripts/{SCRIPT}/revise"),
            Some(json!({"request":"Do so"})),
        )
        .await;
    assert_eq!(status, 200, "{started}");
    let job = edit.job_ended(SCRIPT).await;
    assert!(job["error"].is_null(), "{job}");
    assert_eq!(part_prompts(), first + 1, "a revision reads nothing again");
    let reads: Vec<Value> = edit
        .log()
        .into_iter()
        .filter(|entry| entry["mcp"] == "read_transcript")
        .collect();
    assert_eq!(reads.len(), 3, "{reads:?}");
    assert!(reads.iter().all(|read| read["error"] == false), "{reads:?}");
    assert!(reads[0]["text"].as_str().unwrap().contains("at w1400"));
    assert!(reads[1]["text"].as_str().unwrap().contains("said1404."));
    assert!(reads[2]["text"].as_str().unwrap().contains("said704."));
}

/// JJ's 19-hour case at Max (Dec 18): the outline's thinking met the output limit and Claude Code thought on until the
/// turn's 40 minutes ran out. Stopped there and asked a level lower, the build carries on at once. At Max the outline
/// now starts at xhigh (`build.rs` `outline_effort`), so this one overthinks there and goes on at high.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_outline_that_thinks_through_its_whole_output_is_asked_again_a_level_lower() {
    let _turn = SERIAL.lock().await;
    if !python() || !media_tools() {
        return;
    }
    let home = Home::new();
    let (relay, _world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    put_script(
        &edit.app,
        &footage_script(SCRIPT, "Jane Doe Interview"),
        true,
    );
    let (status, picked) = edit
        .send(
            Method::PUT,
            "/api/models",
            Some(json!({ "effort": "xhigh" })),
        )
        .await;
    assert_eq!(status, 200, "{picked}");
    edit.phases(&json!([
        { "when": "YOUR PHASE: THE OUTLINE", "overthinkAt": ["xhigh"], "answer": "Outlined.", "calls": [["set_outline", {
            "opening": "one-run",
            "report": "One cut-in before the interview.",
            "sections": [{ "title": "Opening", "plan": "Her first answer, w00000 to w00002.", "seconds": 2 }],
        }]] },
        { "when": "YOUR PHASE: SECTION 1 OF 1", "answer": "Written.", "calls": [
            ["add_section", { "items": [
                { "kind": "clip", "firstWordId": "w00000", "lastWordId": "w00002" },
                { "kind": "cut-in", "narration": "She came in on a Monday." },
                { "kind": "clip", "firstWordId": "w00000", "lastWordId": "w00007" },
                { "kind": "cut-in", "narration": "Her answer never changed." },
            ] }],
            ["finish_section", {}],
        ] },
        { "when": "YOUR PHASE: THE FINISH", "answer": "Finished.", "calls": [
            ["finish", { "report": "One cut-in before the interview.", "blockers": [] }],
        ] },
        { "when": "fresh eyes", "answer": "", "calls": [], "structured": { "answer": "Nothing to fix.", "edits": [], "blockers": [] } },
    ]));
    let began = Instant::now();
    let (status, started) = edit
        .send(
            Method::POST,
            &format!("/api/script/scripts/{SCRIPT}/build"),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, 200, "{started}");
    let job = edit.job_ended(SCRIPT).await;
    assert!(job["error"].is_null(), "{job}");
    assert!(
        began.elapsed() < Duration::from_secs(60),
        "{:?}",
        began.elapsed()
    );

    // Each outline asked, at the level its Claude Code was started with.
    let mut effort = String::new();
    let mut outlines = Vec::new();
    for entry in edit.log() {
        if let Some(argv) = entry["start"].as_array() {
            let at = argv.iter().position(|one| one == "--effort");
            effort = at
                .and_then(|at| argv.get(at + 1))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
        }
        if entry["prompt"]
            .as_str()
            .is_some_and(|prompt| prompt.contains("YOUR PHASE: THE OUTLINE"))
        {
            outlines.push(effort.clone());
        }
    }
    assert_eq!(outlines, ["xhigh", "high"]);
}

/// JJ's "Ultra Psycho": a compilation written without one of its cases was Ready to edit. Now the case is written in
/// once by itself and looked at again; a final read that never finishes leaves the script needing someone, with why, on
/// the library row every computer reads, until a later turn says nothing is left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_script_missing_a_case_or_its_final_read_is_not_ready_to_edit() {
    const WHOLE: &str = "a7a0b000-0000-4000-8000-0000000000b1";
    const CUT_OFF: &str = "a7a0b000-0000-4000-8000-0000000000b2";
    let _turn = SERIAL.lock().await;
    if !python() || !media_tools() {
        return;
    }
    let home = Home::new();
    let (relay, _world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    let app = Arc::clone(&edit.app);
    let mut lesson = Skill::new("openings", "# Openings\n\nOpen on the strongest answer.");
    lesson.key = Some("skill:@bodycam--script/openings".to_owned());
    use_for_tests(&app, vec![lesson], Vec::new(), true);
    let (home_case, park) = (
        "https://youtu.be/aaaaaaaaaaa",
        "https://youtu.be/bbbbbbbbbbb",
    );
    let two_cases = |id: &str| {
        let mut script = footage_script(id, "Two Cases");
        let fields = script.as_object_mut().unwrap();
        fields.remove("kind");
        for (field, value) in [
            ("channel", json!("bodycam")),
            ("sourceKind", json!("compilation")),
            ("sourceUrl", json!(format!("{home_case}\n{park}"))),
            ("compilation", json!(true)),
            (
                "brief",
                json!([{ "url": home_case, "title": "Home" }, { "url": park, "title": "The park" }]),
            ),
            ("durationMs", json!(12_000)),
            (
                "parts",
                json!([
                    { "title": "Home", "url": home_case, "source": 1, "startMs": 0, "durationMs": 6000 },
                    { "title": "The park", "url": park, "source": 2, "startMs": 6000, "durationMs": 6000 },
                ]),
            ),
        ] {
            fields.insert(field.to_owned(), value);
        }
        let words = fields["words"].as_array_mut().unwrap();
        words.push(word(8, "Stop", 6500, 6900, "Officer"));
        words.push(word(9, "right", 7000, 7300, "Officer"));
        words.push(word(10, "there.", 7400, 7900, "Officer"));
        put_script(&app, &script, true)
    };
    let phases = |fresh: Value| {
        edit.phases(&json!([
            { "when": "The producer asks: Is it all there now?", "answer": "", "calls": [], "structured": { "answer": "Both cases are in.", "edits": [], "blockers": [] } },
            { "when": "The final check found this still missing", "answer": "", "calls": [], "structured": { "answer": "Added the park.", "blockers": [], "edits": [
                { "op": "insert_words", "firstWordId": "w00008", "lastWordId": "w00010" },
                { "op": "insert_cut_in", "afterId": "n1", "narration": "The park came next." },
            ] } },
            { "when": "YOUR PHASE: THE OUTLINE", "answer": "", "calls": [["set_outline", {
                "report": "Built.", "sections": [{ "title": "Home", "plan": "Her answers.", "footageSeconds": 4 }],
            }]] },
            { "when": "YOUR PHASE: SECTION 1 OF 1", "answer": "", "calls": [["add_section", { "items": [
                { "kind": "clip", "firstWordId": "w00000", "lastWordId": "w00002" },
                { "kind": "cut-in", "narration": "She came in on a Monday." },
                { "kind": "clip", "firstWordId": "w00003", "lastWordId": "w00007" },
                { "kind": "cut-in", "narration": "Her answer never changed." },
            ] }]] },
            { "when": "YOUR PHASE: THE FINISH", "answer": "", "calls": [
                ["finish", { "report": "Built." }],
                ["finish", { "report": "Built.", "blockers": [] }],
            ] },
            fresh,
        ]));
    };
    let build = async |id: &str| {
        let (status, started) = edit
            .send(
                Method::POST,
                &format!("/api/script/scripts/{id}/build"),
                Some(json!({})),
            )
            .await;
        assert_eq!(status, 200, "{started}");
        let job = edit.job_ended(id).await;
        assert!(job["error"].is_null(), "{job}");
        job
    };
    let readiness = |dir: &FsPath| {
        edit_server::script::store::summary(&read_json(&dir.join("script.json")), Some(dir))
            ["readiness"]
            .clone()
    };

    // The final read misses it too; Edit doesn't.
    let whole = two_cases(WHOLE);
    phases(
        json!({ "when": "fresh eyes", "answer": "", "calls": [], "structured": { "answer": "Nothing to fix.", "edits": [], "blockers": [] } }),
    );
    let job = build(WHOLE).await;
    assert_eq!(readiness(&whole)["state"], "ready", "{job}");
    assert_eq!(readiness(&whole)["reasons"], json!([]));
    let refused: Vec<Value> = edit
        .log()
        .into_iter()
        .filter(|entry| entry["mcp"] == "finish" && entry["error"] == true)
        .collect();
    assert_eq!(
        refused.len(),
        1,
        "a finish that doesn't say what's left isn't one: {refused:?}"
    );
    let clips = read_json(&whole.join("script.json"))["clips"].clone();
    assert!(
        clips
            .as_array()
            .unwrap()
            .iter()
            .any(|clip| clip["startMs"].as_f64().unwrap() > 6000.0),
        "{clips}"
    );
    assert!(
        job["report"]
            .as_str()
            .unwrap()
            .ends_with("Final check: Added the park."),
        "{job}"
    );

    // The final read never answers: asked again, then left for someone, with the draft kept.
    let cut_off = two_cases(CUT_OFF);
    let before = edit.prompts().len();
    phases(json!({ "when": "", "answer": "", "calls": [] }));
    let job = build(CUT_OFF).await;
    let asked = edit
        .prompts()
        .split_off(before)
        .iter()
        .filter(|one| one["prompt"].as_str().unwrap().contains("with fresh eyes"))
        .count();
    assert_eq!(asked, 2, "read once more, and no further");
    let left = readiness(&cut_off);
    assert_eq!(left["state"], "attention", "{job}");
    let why = left["reasons"][0].as_str().unwrap();
    assert!(why.starts_with("The final read didn't finish"), "{left}");
    let chat = read_json(&cut_off.join("chat.json"));
    let last = chat.as_array().unwrap().last().unwrap();
    assert!(
        last["text"]
            .as_str()
            .unwrap()
            .starts_with("Not ready to edit yet:"),
        "{last}"
    );
    // The producer asks, and the answer settles it.
    let (status, started) = edit
        .send(
            Method::POST,
            &format!("/api/script/scripts/{CUT_OFF}/revise"),
            Some(json!({ "request": "Is it all there now?" })),
        )
        .await;
    assert_eq!(status, 200, "{started}");
    edit.job_ended(CUT_OFF).await;
    assert_eq!(readiness(&cut_off)["state"], "ready");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_script_agent_builds_and_revises_through_its_scoped_servers_and_the_queued_edit_follows(
) {
    let _turn = SERIAL.lock().await;
    if !python() || !media_tools() {
        return;
    }
    let home = Home::new();
    let (relay, _world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    let app = Arc::clone(&edit.app);
    let dir = put_script(&app, &footage_script(SCRIPT, "Jane Doe Interview"), true);

    // Not written: a revision is refused, and an edit queued now waits for the build.
    let (status, refused) = edit
        .send(
            Method::POST,
            &format!("/api/script/scripts/{SCRIPT}/revise"),
            Some(json!({ "request": "Shorter" })),
        )
        .await;
    assert_eq!(status, 400, "{refused}");
    assert_eq!(
        refused["error"],
        "This script isn't written yet. Build it first."
    );
    let (status, queued) = edit
        .send(
            Method::POST,
            &format!("/api/script/scripts/{SCRIPT}/auto-edit"),
            Some(json!({ "start": false, "hold": true, "card": "https://trello.com/c/one" })),
        )
        .await;
    assert_eq!((status, queued), (200, json!({ "ok": true })));
    assert!(edit_server::script_auto_edit::waiting(app.store.home(), SCRIPT).is_some());

    // The build: outlined, its two sections written at once (an item with an em dash refused), joined and finished.
    edit.phases(&json!([
        { "when": "YOUR PHASE: THE OUTLINE", "answer": "Outlined.", "calls": [["set_outline", {
            "opening": "one-run",
            "report": "Two cut-ins around the interview.",
            "sections": [
                { "title": "Opening", "plan": "Her first answer, w00000 to w00002.", "seconds": 2 },
                { "title": "Ending", "plan": "Her first answer again where it happens, then the rest, w00000 to w00007.", "seconds": 4 },
            ],
        }]] },
        { "when": "YOUR PHASE: SECTION 1 OF 2", "answer": "Written.", "calls": [
            ["add_section", { "items": [{ "kind": "cut-in", "narration": "Then — it began." }] }],
            ["add_section", { "items": [
                { "kind": "clip", "firstWordId": "w00000", "lastWordId": "w00002" },
                { "kind": "cut-in", "narration": "She came in on a Monday.", "notes": [{ "on": "Monday", "text": "Show the station" }] },
            ] }],
            ["finish_section", {}],
        ] },
        { "when": "YOUR PHASE: SECTION 2 OF 2", "answer": "Written.", "calls": [
            ["add_section", { "items": [
                { "kind": "clip", "firstWordId": "w00000", "lastWordId": "w00007" },
                { "kind": "cut-in", "narration": "Her answer never changed." },
            ] }],
            ["finish_section", { "note": "Ends on her answer." }],
        ] },
        { "when": "YOUR PHASE: THE FINISH", "answer": "Finished.", "calls": [
            ["read_plan", {}],
            ["finish", { "report": "Two cut-ins around the interview.", "blockers": [] }],
        ] },
        { "when": "fresh eyes", "answer": "", "calls": [], "structured": { "answer": "Nothing to fix.", "edits": [], "blockers": [] } },
    ]));
    let (status, started) = edit
        .send(
            Method::POST,
            &format!("/api/script/scripts/{SCRIPT}/build"),
            Some(json!({ "note": "Keep it tight" })),
        )
        .await;
    assert_eq!(status, 200, "{started}");
    assert_eq!(started["running"], true);
    let job = edit.job_ended(SCRIPT).await;
    assert!(job["error"].is_null(), "{job}");
    let report = job["report"].as_str().unwrap();
    assert!(
        report.starts_with("Two cut-ins around the interview.")
            && report.contains("Research: ")
            && report.ends_with("Fresh eyes: Nothing to fix."),
        "{report}"
    );
    assert!(
        (job["costUsd"].as_f64().unwrap() - 0.1).abs() < 1e-9,
        "{job}"
    );

    let calls: Vec<Value> = edit
        .log()
        .into_iter()
        .filter(|entry| entry.get("mcp").is_some())
        .collect();
    let refused: Vec<&Value> = calls.iter().filter(|call| call["error"] == true).collect();
    assert_eq!(refused.len(), 1, "{calls:?}");
    assert!(
        refused[0]["text"].as_str().unwrap().contains("em dash"),
        "{refused:?}"
    );
    let build_url = calls[0]["url"].as_str().unwrap().to_owned();
    assert!(build_url.contains("/mcp/script/"), "{build_url}");
    // The script's own turns; the queued edit's may have started already.
    let prompts: Vec<Value> = edit
        .prompts()
        .into_iter()
        .filter(|one| {
            !one["prompt"]
                .as_str()
                .unwrap()
                .starts_with("(Edit, automatically)")
        })
        .collect();
    assert_eq!(prompts.len(), 5, "{prompts:?}");
    let told = format!("{}\n{}", prompts[0]["system"], prompts[0]["prompt"]);
    for said in ["A: w0 Where were you?", "Keep it tight"] {
        assert!(told.contains(said), "{said}: {told}");
    }

    let script = read_json(&dir.join("script.json"));
    let clips = script["clips"].as_array().unwrap();
    assert_eq!(clips.len(), 4);
    assert_eq!(clips[1]["kind"], "cut-in");
    assert_eq!(clips[1]["notes"][0]["anchor"]["quote"], "Monday");
    assert_eq!(
        (clips[0]["startMs"].as_f64(), clips[0]["endMs"].as_f64()),
        (Some(350.0), Some(1800.0)),
        "150 ms before its first word, 400 after its last"
    );
    assert_eq!(
        (clips[2]["startMs"].as_f64(), clips[2]["endMs"].as_f64()),
        (Some(350.0), Some(4400.0)),
        "a lone \"Yes.\" after the thought is trimmed, as the clip-edge review always has"
    );
    assert!(script["builtAt"].is_number());
    let chat = read_json(&dir.join("chat.json"));
    let said: Vec<&str> = chat
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|turn| turn["text"].as_str())
        .collect();
    assert!(
        said.first() == Some(&"Build the script. Keep it tight")
            && said[1].starts_with("Two cut-ins around the interview.")
            && said[2..] == ["Fresh eyes: the final read.", "Nothing to fix."],
        "{chat}"
    );
    let roles: Vec<&str> = chat
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|turn| turn["role"].as_str())
        .collect();
    assert_eq!(roles, ["producer", "editor", "producer", "editor"]);
    // Its lock was kept while it worked, and its MCP server went with the turn.
    assert!(app.script.locks.state(SCRIPT).is_some());
    let gone = edit
        .http
        .post(&build_url)
        .header("content-type", "application/json")
        .body(json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": { "name": "read_plan", "arguments": {} } }).to_string())
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let gone: Value = serde_json::from_slice(&gone).unwrap();
    assert_eq!(gone["error"]["message"], "This build has ended.", "{gone}");

    // Written, so the queued edit is made: a project from the script, its narration held, its import laid out.
    let began = Instant::now();
    let project = loop {
        let (_, made) = edit
            .send(
                Method::GET,
                &format!("/api/script/scripts/{SCRIPT}/edit"),
                None,
            )
            .await;
        if let Some(project) = made["project"].as_str() {
            break project.to_owned();
        }
        assert!(began.elapsed() < PATIENCE, "the queued edit was never made");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    // The queue lets go of it once the edit is made (the edit shows first, so it's waited for); its narration was
    // held before its import began.
    until("the queue lets go of the made edit", || {
        edit_server::script_auto_edit::waiting(app.store.home(), SCRIPT).is_none()
    })
    .await;
    assert!(edit_server::project_script::held(
        app.store.home(),
        &project
    ));
    until("the queued edit's import is laid out", || {
        app.store
            .get(&project)
            .is_some_and(|live| edit_server::project_script::laid_out(&live.project))
            && !app.project_scripts.working(&project)
    })
    .await;

    // A revision: its edits come with its answer, a refused one sent back once, the rewrite of saved narration proposed.
    edit.phases(&json!([
        { "when": "The app refused your edits", "answer": "", "calls": [], "structured": {
            "answer": "Moved her arrival to dawn.",
            "edits": [{ "op": "write", "id": "i2", "narration": "She came in at dawn." }],
        } },
        { "when": "Make it dawn", "answer": "", "calls": [["pull_feedback", {}]], "structured": {
            "answer": "Moved her arrival to dawn.",
            "edits": [{ "op": "write", "id": "nope", "narration": "No such card." }],
        } },
    ]));
    let (status, started) = edit
        .send(
            Method::POST,
            &format!("/api/script/scripts/{SCRIPT}/revise"),
            Some(json!({ "request": "Make it dawn" })),
        )
        .await;
    assert_eq!(status, 200, "{started}");
    let job = edit.job_ended(SCRIPT).await;
    let report = job["report"].as_str().unwrap_or_default();
    assert!(
        report.starts_with("Moved her arrival to dawn.")
            && report.contains("1 wording change is pending as proposal"),
        "{job}"
    );
    let turn_calls: Vec<Value> = edit
        .log()
        .into_iter()
        .filter(|entry| entry["mcp"] == "pull_feedback")
        .collect();
    assert!(
        turn_calls[0]["url"]
            .as_str()
            .unwrap()
            .contains("/mcp/script-turn/"),
        "{turn_calls:?}"
    );
    let script = read_json(&dir.join("script.json"));
    assert_eq!(
        script["clips"][1]["narration"], "She came in on a Monday.",
        "proposed, not written over"
    );
    assert_eq!(script["proposals"].as_array().unwrap().len(), 1, "{script}");
    let (status, accepted) = edit
        .send(
            Method::POST,
            &format!("/api/script/scripts/{SCRIPT}/proposals"),
            Some(json!({ "revision": script["revision"], "proposals": [script["proposals"][0]["id"]], "accept": true })),
        )
        .await;
    assert_eq!(status, 200, "{accepted}");
    let script = read_json(&dir.join("script.json"));
    assert_eq!(script["clips"][1]["narration"], "She came in at dawn.");
    assert_eq!(script["clips"][0], clips[0], "the rest as it was");

    // One job at a time: a second is refused while a slow turn runs, and Stop ends it.
    edit.script(&json!([]), "Still thinking.", 30);
    let (status, _) = edit
        .send(
            Method::POST,
            &format!("/api/script/scripts/{SCRIPT}/revise"),
            Some(json!({ "request": "Take your time" })),
        )
        .await;
    assert_eq!(status, 200);
    let (status, busy) = edit
        .send(
            Method::POST,
            &format!("/api/script/scripts/{SCRIPT}/build"),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, 400, "{busy}");
    assert_eq!(busy["error"], "Claude is already writing this script.");
    let (status, stopped) = edit
        .send(
            Method::POST,
            &format!("/api/script/scripts/{SCRIPT}/build/stop"),
            None,
        )
        .await;
    assert_eq!((status, stopped), (200, json!({ "ok": true })));
    let job = edit.job_ended(SCRIPT).await;
    assert_eq!(
        job["error"], "Stopped by you. Completed work is saved.",
        "{job}"
    );
    assert_eq!(
        read_json(&dir.join("script.json"))["clips"][1]["narration"],
        "She came in at dawn."
    );
}

// ── What a channel taught its scripts reaches what Claude is told ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_taught_channels_lessons_reach_the_build_and_the_revision_and_an_untaught_ones_invent_none(
) {
    const TAUGHT: &str = "a7a0b000-0000-4000-8000-0000000000a1";
    const UNTAUGHT: &str = "a7a0b000-0000-4000-8000-0000000000a2";
    const HOUSE: &str = "a7a0b000-0000-4000-8000-0000000000a3";
    const LESSON: &str = "Open on the 911 call and never name the dispatcher.";
    const STYLE: &str = "Every paragraph ends on a question the next clip answers.";
    const ELSEWHERE: &str = "Pace thumbnails around one yellow arrow.";
    let _turn = SERIAL.lock().await;
    if !python() || !media_tools() {
        return;
    }
    let home = Home::new();
    let (relay, _world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    let app = Arc::clone(&edit.app);
    let lesson = |place: &str, name: &str, text: &str| {
        let mut one = Skill::new(name, text);
        one.key = Some(format!("skill:@{place}/{name}"));
        one
    };
    use_for_tests(
        &app,
        vec![
            lesson("bodycam--script", "openings", LESSON),
            lesson(
                "bodycam--script",
                "style-questions",
                &format!("# Questions\n\n{STYLE}"),
            ),
            lesson("bodycam--script", "style-default", "style-questions"),
            lesson("bodycam--thumbnails", "arrows", ELSEWHERE),
        ],
        Vec::new(),
        true,
    );
    let channel = |id: &str, channel: Option<&str>| {
        let mut script = footage_script(id, "Jane Doe Interview");
        if let Some(channel) = channel {
            let fields = script.as_object_mut().unwrap();
            fields.insert("channel".to_owned(), json!(channel));
            fields.remove("kind");
        }
        put_script(&app, &script, true);
    };
    channel(TAUGHT, Some("bodycam"));
    channel(UNTAUGHT, Some("courtcam"));
    channel(HOUSE, None);
    edit.phases(&json!([
        { "when": "YOUR PHASE: THE OUTLINE", "answer": "Outlined.", "calls": [["set_outline", {
            "opening": "one-run",
            "report": "Built.",
            "sections": [
                { "title": "Opening", "plan": "Her first answer.", "seconds": 2 },
                { "title": "Ending", "plan": "The rest.", "seconds": 4 },
            ],
        }]] },
        { "when": "YOUR PHASE: SECTION 1 OF 2", "answer": "", "calls": [["add_section", { "items": [
            { "kind": "clip", "firstWordId": "w0", "lastWordId": "w2" },
            { "kind": "cut-in", "narration": "She came in on a Monday." },
        ] }]] },
        { "when": "YOUR PHASE: SECTION 2 OF 2", "answer": "", "calls": [["add_section", { "items": [
            { "kind": "clip", "firstWordId": "w0", "lastWordId": "w7" },
            { "kind": "cut-in", "narration": "Her answer never changed." },
        ] }]] },
        { "when": "YOUR PHASE: THE FINISH", "answer": "", "calls": [["finish", { "report": "Built.", "blockers": [] }]] },
        { "when": "", "answer": "", "calls": [], "structured": { "answer": "Done.", "edits": [], "blockers": [] } },
    ]));

    // What each script's build (four turns and the fresh read) and its revision were told, whole.
    let mut told = Vec::new();
    for id in [TAUGHT, UNTAUGHT, HOUSE] {
        let before = edit.prompts().len();
        for (path, body) in [
            ("build", json!({ "note": "Keep it tight" })),
            ("revise", json!({ "request": "Shorter" })),
        ] {
            let (status, started) = edit
                .send(
                    Method::POST,
                    &format!("/api/script/scripts/{id}/{path}"),
                    Some(body),
                )
                .await;
            assert_eq!(status, 200, "{started}");
            let job = edit.job_ended(id).await;
            assert!(job["error"].is_null(), "{job}");
        }
        let prompts = edit.prompts().split_off(before);
        assert_eq!(prompts.len(), 6, "{prompts:?}");
        told.push(
            prompts
                .iter()
                .map(|one| {
                    format!(
                        "{}\n{}",
                        one["system"].as_str().unwrap(),
                        one["prompt"].as_str().unwrap()
                    )
                })
                .collect::<Vec<_>>(),
        );
    }

    for (at, one) in told[0].iter().enumerate() {
        assert!(one.contains(LESSON), "turn {at} has the lesson: {one}");
        assert!(one.contains(STYLE), "turn {at} has the style: {one}");
        assert!(!one.contains(ELSEWHERE), "turn {at}: another lane's");
    }
    // Nothing of another channel's, nothing of the house's, and it's said that nothing was taught.
    for (at, one) in told[1].iter().enumerate() {
        for theirs in [LESSON, STYLE, ELSEWHERE, "openings"] {
            assert!(!one.contains(theirs), "turn {at} has {theirs}: {one}");
        }
        assert!(one.contains("ISN'T TAUGHT YET"), "turn {at}: {one}");
    }
    // A script of no channel is written from the house's guides, and no channel's lane.
    for (at, one) in told[2].iter().enumerate() {
        assert!(!one.contains("THIS CHANNEL:"), "turn {at}: {one}");
        assert!(!one.contains(LESSON), "turn {at}");
    }
    // Only its plan is held to the house's lengths.
    assert!(told[0][0].contains("the length this channel was taught"));
    assert!(told[1][0].contains("the length this channel was taught"));
    assert!(told[2][0].contains("the format's length target"));

    // Lessons that can't be read now are never taken for untaught: a build waits for them, with a note or without.
    use_for_tests(&app, Vec::new(), Vec::new(), false);
    let (status, refused) = edit
        .send(
            Method::POST,
            &format!("/api/script/scripts/{TAUGHT}/build"),
            Some(json!({ "note": "Keep it tight" })),
        )
        .await;
    assert_eq!(status, 400, "{refused}");
    assert_eq!(refused["error"], edit_server::script_agent::UNREAD);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queued_script_requests_keep_their_words_uploads_and_clip_boundaries() {
    let _turn = SERIAL.lock().await;
    if !python() {
        return;
    }
    let home = Home::new();
    let (relay, _world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    put_script(&edit.app, &written_script(SCRIPT, "Interview"), false);
    let queue = format!("/api/chat-queue/script/{SCRIPT}");
    for (n, clip, expected) in [
        (1, "deleted", "The selected clips changed"),
        (2, "k1", "An attached file isn't on this computer"),
    ] {
        let id = format!("{n:024x}");
        let message = json!({"id": id, "text": "Use this here",
            "focus": {"selected": [clip], "pointed":true},
            "files": [{"name":"clip.mp4","kind":"video","size":12,"landed":{"upload":"up1","name":"clip.mp4"}}]});
        refused_follow_up(&edit, &queue, message, expected).await;
    }

    // When a first draft was stopped, a follow-up needs a build. A reason for
    // waiting is not a receipt for the words, and a previous build owns its note.
    let mut first = footage_script(SCRIPT, "Interview");
    first["channel"] = json!("bodycam");
    first.as_object_mut().unwrap().remove("kind");
    use_for_tests(&edit.app, Vec::new(), Vec::new(), false);
    put_script(&edit.app, &first, false);
    let follow_up =
        |n: u8| json!({"id":format!("{n:024x}"), "text":"Start at the interview", "files":[]});
    refused_follow_up(
        &edit,
        &queue,
        follow_up(3),
        edit_server::script_agent::UNREAD,
    )
    .await;
    first["missing"] = json!([{"title":"Opening", "error":"timed out"}]);
    let dir = put_script(&edit.app, &first, false);
    let note = json!({"id":format!("{:024x}", 4), "text":"Keep the intro"});
    let (status, added) = edit
        .send(
            Method::POST,
            &queue,
            Some(json!({"action":"add","message": note})),
        )
        .await;
    assert_eq!(status, 200, "{added}");
    refused_follow_up(
        &edit,
        &queue,
        follow_up(5),
        "The first build is still waiting",
    )
    .await;
    assert_eq!(
        read_json(&dir.join("script.json"))["firstBuild"],
        json!({"note": "Keep the intro"})
    );
    assert!(edit.prompts().is_empty());
}

async fn refused_follow_up(edit: &Edit, queue: &str, message: Value, expected: &str) {
    let (status, added) = edit
        .send(
            Method::POST,
            queue,
            Some(json!({"action":"add","message":message})),
        )
        .await;
    assert_eq!(status, 200, "{added}");
    let started = Instant::now();
    loop {
        let (status, now) = edit.send(Method::GET, queue, None).await;
        assert_eq!(status, 200, "{now}");
        assert_ne!(
            now,
            json!([]),
            "dropped a message without starting: {message}"
        );
        if let Some(reason) = now[0]["failure"].as_str() {
            assert!(reason.starts_with(expected), "{now}");
            assert_eq!(now[0]["id"], message["id"]);
            assert_eq!(now[0]["text"], message["text"]);
            assert_eq!(now[0]["files"], message["files"]);
            assert_eq!(now[0]["focus"], message["focus"]);
            break;
        }
        assert!(
            started.elapsed() < PATIENCE,
            "the refusal never appeared: {now}"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let (status, empty) = edit
        .send(
            Method::POST,
            queue,
            Some(json!({"action":"cancel","id":message["id"]})),
        )
        .await;
    assert_eq!((status, empty), (200, json!([])));
}
