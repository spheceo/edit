//! Slice 6a-3: the subtitles, music removal and languages. Subtitles from a file's words heard through a mock relay
//! (`repack_subtitles` and its route, `add_subtitles`, the house words muted and starred with `mute_house_words`,
//! one kept unmuted), the subtitle tools' checks (`set_segments`, `place_subtitles`, `one_line_subtitles`), a
//! channel's word list, `redo_speakers` without pyannote, music taken out through the mock's `/v1/isolate` and a
//! stretch brought back, and an edit made in Spanish and French by a stand-in for Claude (`translate_edit`,
//! `set_in_language`, the languages routes, and an export in a language not made yet), all on a temporary home.
//! Tests that need FFmpeg skip without it.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice
)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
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

// ── The mock relay ──

#[derive(Default)]
struct World {
    /// Each request: its method and path.
    asked: Vec<String>,
    /// What `/health` says of pyannote's voices.
    voices: bool,
}

type Shared = Arc<StdMutex<World>>;

/// Scribe's words: an officer swearing, then someone answering.
fn scribe() -> Value {
    json!({
        "language_code": "eng",
        "words": [
            {"text": "Hello", "start": 0.1, "end": 0.4, "type": "word", "speaker_id": "speaker_0", "logprob": 0.0},
            {"text": " ", "start": 0.4, "end": 0.5, "type": "spacing"},
            {"text": "there,", "start": 0.5, "end": 0.9, "type": "word", "speaker_id": "speaker_0", "logprob": 0.0},
            {"text": "shit", "start": 1.0, "end": 1.3, "type": "word", "speaker_id": "speaker_0", "logprob": 0.0},
            {"text": "happens.", "start": 1.35, "end": 1.8, "type": "word", "speaker_id": "speaker_0", "logprob": 0.0},
            {"text": "Yes", "start": 2.4, "end": 2.6, "type": "word", "speaker_id": "speaker_1", "logprob": 0.0},
            {"text": "officer.", "start": 2.65, "end": 3.2, "type": "word", "speaker_id": "speaker_1", "logprob": -0.1},
        ],
    })
}

async fn transcribe(State(world): State<Shared>, body: Bytes) -> Response {
    world
        .lock()
        .unwrap()
        .asked
        .push(format!("POST /v1/transcribe ({} bytes)", body.len()));
    Json(scribe()).into_response()
}

async fn health(State(world): State<Shared>) -> Response {
    let mut world = world.lock().unwrap();
    world.asked.push("GET /health".to_owned());
    Json(json!({ "ok": true, "jobs": false, "voices": if world.voices { "pyannote" } else { "scribe" } }))
        .into_response()
}

/// The music taken out: the piece sent comes back as it went (a WAV is audio all the same).
async fn isolate(State(world): State<Shared>, body: Bytes) -> Response {
    world
        .lock()
        .unwrap()
        .asked
        .push(format!("POST /v1/isolate ({} bytes)", body.len()));
    ([(header::CONTENT_TYPE, "audio/mpeg")], body).into_response()
}

async fn mock(voices: bool) -> (String, Shared) {
    let world: Shared = Arc::new(StdMutex::new(World {
        asked: Vec::new(),
        voices,
    }));
    let router = Router::new()
        .route("/v1/transcribe", post(transcribe))
        .route("/v1/isolate", post(isolate))
        .route("/health", get(health))
        .with_state(Arc::clone(&world));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (base, world)
}

/// An Edit on a temporary home signed in to the mock relay, hearing without waits.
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
    app.hearing
        .set_timing(|timing| *timing = edit_server::transcribe::Timing::instant());
    app.hearing.set_poll(Duration::from_millis(50));
    edit_server::music_removal::set_timing(edit_server::music_removal::IsolateTiming {
        least_answer: Duration::from_secs(30),
        busy: Duration::from_millis(10),
        again: Duration::from_millis(10),
    });
    client
}

/// Claude, as the tests have it: every on-screen item said back in "Spanish" (each wrapped in ¡ and !).
fn translator(client: &Client) {
    client
        .app
        .asks
        .stand_in(Arc::new(|question: &edit_server::ask_claude::Question| {
            let asked: Value = serde_json::from_str(&question.prompt).unwrap_or(Value::Null);
            let Some(items) = asked["items"].as_array() else {
                return Err(format!("{}: not a translation", question.label));
            };
            let said: Vec<Value> = items
                .iter()
                .map(|item| json!({ "n": item["n"], "text": format!("¡{}!", item["text"].as_str().unwrap_or("")) }))
                .collect();
            Ok(json!({ "items": said }).to_string())
        }));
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

/// The JSON after a tool's words ("subtitled 0.00–3.00s: {…}").
fn json_after(said: &str) -> Value {
    let at = said
        .find('{')
        .unwrap_or_else(|| panic!("no JSON in: {said}"));
    serde_json::from_str(&said[at..]).unwrap_or_else(|error| panic!("{error}: {said}"))
}

// ── Projects ──

async fn project(client: &Client, id: &str) -> Value {
    let answer = client.get(&format!("/api/projects/{id}")).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let body = answer.json();
    body.get("project").cloned().unwrap_or(body)
}

/// Clips put straight into project `id` (as a test's own save), on its first video track.
fn put_clips(client: &Client, id: &str, clips: Vec<Value>) {
    client
        .app
        .store
        .update(id, "test", |project| {
            let track = project
                .tracks
                .iter()
                .find(|track| track.kind == edit_core::TrackKind::Video)
                .map(|track| track.id.clone())
                .unwrap();
            for mut clip in clips {
                clip["track"] = json!(track);
                project
                    .clips
                    .push(serde_json::from_value(clip).map_err(|error| error.to_string())?);
            }
            Ok(())
        })
        .unwrap();
}

fn clip<'a>(project: &'a Value, id: &str) -> &'a Value {
    project["clips"]
        .as_array()
        .unwrap()
        .iter()
        .find(|clip| clip["id"] == json!(id))
        .unwrap_or_else(|| panic!("no clip {id}: {project}"))
}

fn subtitles_of(project: &Value) -> Vec<Value> {
    project["clips"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|clip| {
            clip["name"]
                .as_str()
                .is_some_and(|name| name.starts_with("Subtitle"))
        })
        .cloned()
        .collect()
}

async fn until(what: &str, mut check: impl FnMut() -> bool) {
    let began = Instant::now();
    while !check() {
        assert!(began.elapsed() < PATIENCE, "never happened: {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// A project with `seconds` of footage placed and its words heard through the mock: (client, project id, media id,
/// world, the folder the footage came from).
async fn heard_footage(
    home: &Home,
    seconds: u32,
    voices: bool,
) -> Option<(Client, String, String, Shared, tempfile::TempDir)> {
    let dir = tempfile::tempdir().unwrap();
    let file = footage(dir.path(), "bodycam.mp4", seconds)?;
    let (base, world) = mock(voices).await;
    let client = open(home, &base);
    let id = client.new_project("Subtitled").await;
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
    Some((client, id, media_id, world, dir))
}

// ── Subtitles ──

#[tokio::test]
async fn footage_is_subtitled_and_its_house_words_muted_and_starred() {
    let home = Home::new();
    let Some((client, id, media, _world, _dir)) = heard_footage(&home, 4, false).await else {
        eprintln!("skipped: no FFmpeg");
        return;
    };
    // The route, as `edit repack` asks it.
    let answer = client
        .post(&format!("/api/projects/{id}/repack-subtitles"), json!({}))
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let summary = answer.json();
    let mutes = summary["mutes"].as_array().unwrap();
    assert_eq!(mutes.len(), 1, "{summary}");
    assert_eq!(mutes[0]["term"], "shit");
    let after = project(&client, &id).await;
    let lines = subtitles_of(&after);
    assert!(!lines.is_empty(), "{after}");
    let shown: Vec<&str> = lines
        .iter()
        .filter_map(|one| one["text"].as_str())
        .collect();
    assert!(shown.iter().any(|text| text.contains("s**t")), "{shown:?}");
    assert!(!shown.iter().any(|text| text.contains("shit")), "{shown:?}");
    let sound = after["clips"]
        .as_array()
        .unwrap()
        .iter()
        .find(|clip| clip["type"] == "audio" && clip["media"] == json!(media))
        .unwrap();
    let muted = sound["mutes"].as_array().unwrap();
    assert_eq!(muted.len(), 1, "{sound}");
    assert!(muted[0]["from"].as_f64().unwrap() < 1.0 && muted[0]["to"].as_f64().unwrap() > 1.3);

    // A bad body is serde's 422; a project that isn't there is a 404.
    let shape = client
        .post(
            &format!("/api/projects/{id}/repack-subtitles"),
            json!({ "start": "zero" }),
        )
        .await;
    assert_eq!(
        shape.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        shape.text()
    );
    assert!(
        shape
            .text()
            .contains("start: invalid type: string \"zero\", expected f64"),
        "{}",
        shape.text()
    );
    let gone = client
        .post("/api/projects/p-none/repack-subtitles", json!({}))
        .await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);

    // The tool says the same, and checks what it's given.
    let said = ok(&client, &id, "repack_subtitles", json!({ "hold_ms": 500 })).await;
    assert!(said.starts_with("subtitled 0.00–4."), "{said}");
    let said = refused(
        &client,
        &id,
        "repack_subtitles",
        json!({ "burned_in": "blur" }),
    )
    .await;
    assert!(
        said.contains("burned_in is \"leave_off\"") && said.contains("\"cover\""),
        "{said}"
    );
    let said = refused(
        &client,
        &id,
        "repack_subtitles",
        json!({ "interrogation": [[1]] }),
    )
    .await;
    assert!(
        said.contains("interrogation: each stretch is [start, end] in seconds"),
        "{said}"
    );

    // An edit's subtitles: add_subtitles makes them again, after no intro here.
    let said = ok(&client, &id, "add_subtitles", json!({})).await;
    assert!(said.starts_with("subtitled 0.00–4."), "{said}");
    let summary = json_after(&said);
    assert!(summary["placed"].as_u64().unwrap() >= 1, "{summary}");
    assert_eq!(summary["mutes"].as_array().unwrap().len(), 1, "{summary}");
    let after = project(&client, &id).await;
    let lines = subtitles_of(&after);
    let label = lines[0]["style"]["label"]["text"].as_str().unwrap();
    assert!(label.ends_with(':'), "{label}");
    assert!(lines
        .iter()
        .all(|line| !line["text"].as_str().unwrap().contains("shit")));

    // The word kept heard where it's said: marked on its file, left out of the mutes.
    let said = ok(&client, &id, "mute_house_words", json!({ "keep": [1.0] })).await;
    let summary = json_after(&said);
    assert_eq!(summary["not_muted"][0]["term"], "shit", "{summary}");
    assert_eq!(summary["mutes"], json!([]), "{summary}");
    let after = project(&client, &id).await;
    let file = after["media"]
        .as_array()
        .unwrap()
        .iter()
        .find(|one| one["id"] == json!(media))
        .unwrap();
    assert_eq!(file["markers"][0]["name"], "not muted", "{file}");
    // And a video's own words muted beside the house's.
    let said = ok(
        &client,
        &id,
        "mute_house_words",
        json!({ "words": ["officer"] }),
    )
    .await;
    let summary = json_after(&said);
    assert!(
        summary["mutes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|one| one["term"] == "officer"),
        "{summary}"
    );
    let said = refused(&client, &id, "mute_house_words", json!({ "keep": [3.9] })).await;
    assert_eq!(said, "no house word is muted near 3.90s");
}

#[tokio::test]
async fn the_subtitle_tools_check_what_they_are_given() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Subtitles").await;
    put_clips(
        &client,
        &id,
        vec![
            json!({ "id": "t1", "start": 0, "duration": 90, "type": "text", "name": "Subtitle · Officer", "text": "Get down, bitch",
                    "transform": { "x": 300, "y": -200 } }),
            json!({ "id": "t2", "start": 90, "duration": 60, "type": "text", "name": "Title", "text": "Oh shit" }),
        ],
    );

    // Segments: checked, then the gaps filled with footage.
    let said = refused(&client, &id, "set_segments", json!({ "segments": "all" })).await;
    assert_eq!(said, "segments must be a list");
    let said = refused(
        &client,
        &id,
        "set_segments",
        json!({ "segments": [{ "end": 1, "kind": "other" }] }),
    )
    .await;
    assert_eq!(said, "each segment needs start (seconds)");
    let said = refused(
        &client,
        &id,
        "set_segments",
        json!({ "segments": [{ "start": 0, "end": 1, "kind": "music" }] }),
    )
    .await;
    assert_eq!(said, "kind is footage, captioned, narration or other");
    let said = ok(&client, &id, "set_segments", json!({ "segments": [{ "start": 1, "end": 2, "kind": "narration", "note": "the narrator" }] })).await;
    assert_eq!(said, "3 segments set (gaps are footage)");
    let after = project(&client, &id).await;
    assert_eq!(
        after["segments"],
        json!([
            { "start": 0, "end": 30, "kind": "footage" },
            { "start": 30, "end": 60, "kind": "narration", "note": "the narrator" },
            { "start": 60, "end": 150, "kind": "footage" },
        ])
    );

    // An edit's (it has a script) subtitle moved by hand goes back to the bottom middle.
    client
        .app
        .store
        .update(&id, "test", |project| {
            project.script =
                Some(serde_json::from_value(json!({ "title": "T", "blocks": [] })).unwrap());
            Ok(())
        })
        .unwrap();
    let said = ok(&client, &id, "place_subtitles", json!({})).await;
    assert_eq!(said, r#"{"moved_back_to_bottom_middle":1}"#);
    let after = project(&client, &id).await;
    assert_eq!(clip(&after, "t1")["transform"]["x"], json!(0.0));
    assert!(clip(&after, "t1")["transform"]["y"].as_f64().unwrap() > 300.0);
    let said = ok(&client, &id, "place_subtitles", json!({})).await;
    assert_eq!(said, r#"{"moved_back_to_bottom_middle":0}"#);

    // Every subtitle already takes one line (the store's house rule splits them as they're saved).
    let said = ok(&client, &id, "one_line_subtitles", json!({})).await;
    assert_eq!(said, r#"{"left":[],"split":0}"#);

    // The house words starred on screen, with no footage to mute.
    let said = refused(
        &client,
        &id,
        "mute_house_words",
        json!({ "words": "murder" }),
    )
    .await;
    assert_eq!(said, "words must be a list of words or phrases");
    let said = refused(&client, &id, "mute_house_words", json!({ "keep": ["1.5"] })).await;
    assert_eq!(said, "keep must be a list of timeline seconds");
    let said = ok(&client, &id, "mute_house_words", json!({})).await;
    assert!(said.starts_with("muted 0.00–5.00s: "), "{said}");
    let summary = json_after(&said);
    assert_eq!(summary["texts_starred"], json!(2), "{summary}");
    let after = project(&client, &id).await;
    assert_eq!(clip(&after, "t1")["text"], "Get down, b****");
    assert_eq!(clip(&after, "t2")["text"], "Oh s**t");
}

#[tokio::test]
async fn a_channels_word_list_reads_as_edit_words_reads_it() {
    let home = Home::new();
    let client = Client::open(&home);
    let answer = client.get("/api/host/channels/c-none/words").await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let words = answer.json();
    assert_eq!(words["channel"], "c-none");
    assert_eq!(words["on"], false);
    let built_in = words["built_in"].as_array().unwrap();
    assert_eq!(built_in.len(), edit_server::subtitles::HOUSE_TERMS.len());
    assert_eq!(words["muted"], words["built_in"]);
    assert_eq!(words["starred"], words["built_in"]);
    assert!(words["list_additions"].is_array(), "{words}");
    // Keys in order, as the Bun server's sorted JSON.
    assert!(
        answer.text().starts_with(r#"{"built_in":["#),
        "{}",
        answer.text()
    );
    // The add-on's own list: the house's words and its own, starred.
    let listed = edit_server::subtitles::listed_terms();
    assert!(listed.contains(&"murder = m*****".to_owned()), "{listed:?}");
}

#[tokio::test]
async fn speakers_stay_as_they_are_without_pyannote() {
    let home = Home::new();
    let (base, _world) = mock(false).await;
    let client = open(&home, &base);
    let id = client.new_project("Voices").await;
    let said = ok(&client, &id, "redo_speakers", json!({})).await;
    assert!(
        said.starts_with("pyannote's voices aren't on for this relay (DIARIZE)"),
        "{said}"
    );
}

#[tokio::test]
async fn speakers_are_separated_again_when_pyannote_is_on() {
    let home = Home::new();
    let (base, _world) = mock(true).await;
    let client = open(&home, &base);
    let id = client.new_project("Voices").await;
    let said = ok(&client, &id, "redo_speakers", json!({})).await;
    assert!(
        said.starts_with("speakers separated again by pyannote for 0 of 0 footage files."),
        "{said}"
    );
}

// ── Music removal ──

#[tokio::test]
async fn music_is_taken_out_through_the_relay_and_a_stretch_brought_back() {
    let home = Home::new();
    let Some((client, id, media, world, _dir)) = heard_footage(&home, 6, false).await else {
        eprintln!("skipped: no FFmpeg");
        return;
    };
    let said = ok(&client, &id, "remove_music", json!({})).await;
    let done: Value = serde_json::from_str(&said).unwrap_or_else(|error| panic!("{error}: {said}"));
    assert_eq!(done["sounds_cleaned"], json!(1), "{done}");
    assert!(done["seconds_sent"].as_f64().unwrap() > 5.0, "{done}");
    assert!(done["then"].as_str().unwrap().contains("bring_back_sound"));
    let sent = world
        .lock()
        .unwrap()
        .asked
        .iter()
        .filter(|one| one.starts_with("POST /v1/isolate"))
        .count();
    assert_eq!(sent, 1);
    let after = project(&client, &id).await;
    let cleaned = after["media"]
        .as_array()
        .unwrap()
        .iter()
        .find(|one| one["name"].as_str().unwrap().contains("(music removed"))
        .unwrap_or_else(|| panic!("no cleaned file: {after}"))
        .clone();
    let sound = after["clips"]
        .as_array()
        .unwrap()
        .iter()
        .find(|clip| clip["type"] == "audio")
        .unwrap()
        .clone();
    assert_eq!(sound["media"], cleaned["id"], "{after}");
    // Asked again, nothing is sent twice.
    let said = ok(&client, &id, "remove_music", json!({})).await;
    let again: Value = serde_json::from_str(&said).unwrap();
    assert_eq!(again["seconds_sent"], json!(0.0), "{again}");

    // A stretch with its original sound back.
    let said = refused(&client, &id, "bring_back_sound", json!({ "start": 1 })).await;
    assert_eq!(said, "start and end are required (seconds on the timeline)");
    let said = ok(
        &client,
        &id,
        "bring_back_sound",
        json!({ "start": 2, "end": 3, "fade": 0 }),
    )
    .await;
    let back: Value = serde_json::from_str(&said).unwrap_or_else(|error| panic!("{error}: {said}"));
    assert!(back["pieces"].as_u64().unwrap() >= 1, "{back}");
    let after = project(&client, &id).await;
    let original: Vec<&Value> = after["clips"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|clip| clip["type"] == "audio" && clip["media"] == json!(media))
        .collect();
    assert_eq!(original.len(), 1, "{after}");

    // No footage sound there: said, not guessed.
    let empty = client.new_project("Empty").await;
    let said = refused(&client, &empty, "remove_music", json!({})).await;
    assert_eq!(said, "there's no footage sound in that span");
}

// ── Languages ──

#[tokio::test]
async fn an_edit_is_made_in_another_language() {
    let home = Home::new();
    let client = Client::open(&home);
    translator(&client);
    let id = client.new_project("Abroad").await;
    put_clips(
        &client,
        &id,
        vec![
            json!({ "id": "t1", "start": 0, "duration": 60, "type": "text", "name": "Title", "text": "The night of the arrest" }),
        ],
    );

    // The routes: what's being made, and a language Edit doesn't make.
    let now = client.get(&format!("/api/projects/{id}/languages")).await;
    assert_eq!(now.status, StatusCode::OK);
    assert_eq!(now.json(), json!({ "running": [], "failed": {} }));
    let unknown = client
        .post(
            &format!("/api/projects/{id}/languages"),
            json!({ "language": "xx" }),
        )
        .await;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
    assert!(
        unknown
            .text()
            .contains(r#"Edit doesn't make edits in \"xx\""#),
        "{}",
        unknown.text()
    );
    let gone = client
        .post(
            "/api/projects/p-none/languages",
            json!({ "language": "es" }),
        )
        .await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);

    // The agent's: every on-screen word made in Spanish.
    edit_server::languages::set_tool_wait(Duration::from_secs(60));
    let said = ok(&client, &id, "translate_edit", json!({ "language": "es" })).await;
    assert!(said.starts_with("Español: 1 on-screen words"), "{said}");
    let after = project(&client, &id).await;
    assert_eq!(
        after["languages"]["es"]["clips"]["t1"]["text"],
        "¡The night of the arrest!"
    );
    assert!(edit_server::languages::ready_in(
        &client.app.store.get(&id).unwrap().project,
        "es"
    ));

    // One clip set by hand.
    let said = ok(
        &client,
        &id,
        "set_in_language",
        json!({ "language": "es", "clip_id": "t1", "text": "La noche del arresto" }),
    )
    .await;
    assert_eq!(said, "t1 in Español: La noche del arresto");
    let after = project(&client, &id).await;
    assert_eq!(after["languages"]["es"]["clips"]["t1"]["own"], true);
    let said = ok(
        &client,
        &id,
        "set_in_language",
        json!({ "language": "es", "clip_id": "t1" }),
    )
    .await;
    assert_eq!(said, "text or label: what the clip says in that language");
    let said = ok(
        &client,
        &id,
        "set_in_language",
        json!({ "language": "zz", "clip_id": "t1", "text": "x" }),
    )
    .await;
    assert!(
        said.starts_with("language: one Edit makes edits in ("),
        "{said}"
    );
    let said = refused(
        &client,
        &id,
        "set_in_language",
        json!({ "language": "es", "clip_id": "nope", "text": "x" }),
    )
    .await;
    assert_eq!(said, "nope isn't a text clip of this edit");

    // Through the page's route: French made in the background.
    let asked = client
        .post(
            &format!("/api/projects/{id}/languages"),
            json!({ "language": "fr" }),
        )
        .await;
    assert_eq!(asked.status, StatusCode::OK, "{}", asked.text());
    let app = Arc::clone(&client.app);
    let watched = id.clone();
    until("French is made", || {
        app.store
            .get(&watched)
            .is_some_and(|live| live.project.languages.contains_key("fr"))
            && edit_server::languages::state_of(&watched)["running"] == json!([])
    })
    .await;
}

#[tokio::test]
async fn an_export_in_a_language_not_made_yet_makes_it_first() {
    let home = Home::new();
    let client = Client::open(&home);
    translator(&client);
    let id = client.new_project("Exported abroad").await;
    put_clips(
        &client,
        &id,
        vec![
            json!({ "id": "t1", "start": 0, "duration": 30, "type": "text", "name": "Title", "text": "Day one" }),
        ],
    );
    let out = home.path().join("abroad.mp4");
    let answer = client
        .post(
            &format!("/api/projects/{id}/export"),
            json!({ "path": out.to_string_lossy(), "language": "de" }),
        )
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let started = answer.json();
    assert_eq!(started["started"], true, "{started}");
    assert!(
        started["path"]
            .as_str()
            .unwrap()
            .ends_with("abroad (Deutsch).mp4"),
        "{started}"
    );
    let app = Arc::clone(&client.app);
    let watched = id.clone();
    until("German is made for the export", || {
        app.store.get(&watched).is_some_and(|live| {
            live.project.languages.get("de").is_some_and(|language| {
                language
                    .clips
                    .get("t1")
                    .is_some_and(|clip| clip.text.as_deref() == Some("¡Day one!"))
            })
        })
    })
    .await;
    // Translation completes before the renderer. Keep the temporary home
    // and GPU alive until the export thread has finished using them.
    until("the language export has ended", || {
        app.exports
            .now(&id)
            .is_some_and(|a| matches!(a.state, "done" | "failed" | "cancelled"))
    })
    .await;
    // A language not known is still refused at once.
    let unknown = client
        .post(
            &format!("/api/projects/{id}/export"),
            json!({ "path": out.to_string_lossy(), "language": "xx" }),
        )
        .await;
    assert_eq!(
        unknown.status,
        StatusCode::BAD_REQUEST,
        "{}",
        unknown.text()
    );
}
