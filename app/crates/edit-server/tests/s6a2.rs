//! Slice 6a-2: what the agent hears and does to its footage. A file's words through a mock relay (Scribe's answer kept
//! and read back by `media_transcript`, `read_transcript`, `find_in_footage` and `listen`, the HTTP route's checks, a
//! refusal kept on the file's status, a second ask served from what's kept), the footage's loudness (`set_loudness`,
//! `level_footage`), the clean's arguments (`clean_footage`'s specs and refusals, `clean_detect`) and smooth slow
//! motion's checks, all on FFmpeg-made footage in a temporary home. Tests that need FFmpeg skip without it.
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
use axum::extract::{RawQuery, State};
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

fn run_ffmpeg(args: &[&str], out: &Path) -> Option<PathBuf> {
    common::ffmpeg()?;
    let done = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .arg(out)
        .status()
        .ok()?;
    done.success().then(|| out.to_path_buf())
}

/// A test pattern with a tone, `seconds` long, 320×240 at 30 fps.
fn footage(dir: &Path, name: &str, seconds: u32) -> Option<PathBuf> {
    let picture = format!("testsrc=size=320x240:rate=30:duration={seconds}");
    let sound = format!("sine=frequency=440:duration={seconds}");
    run_ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            &picture,
            "-f",
            "lavfi",
            "-i",
            &sound,
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ],
        &dir.join(name),
    )
}

/// A still with no sound.
fn still(dir: &Path, name: &str) -> Option<PathBuf> {
    run_ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "color=c=red:size=64x64",
            "-frames:v",
            "1",
        ],
        &dir.join(name),
    )
}

// ── The mock relay: Scribe's answers ──

#[derive(Default)]
struct World {
    /// Each request: its method, path and query.
    asked: Vec<String>,
    /// How `/v1/transcribe` answers: status and body.
    answer: Option<(u16, Value)>,
}

type Shared = Arc<StdMutex<World>>;

/// Scribe's words for "Hello there officer" (and a cough), as the relay passes them on.
fn scribe() -> Value {
    json!({
        "language_code": "eng",
        "words": [
            {"text": "Hello", "start": 0.1, "end": 0.4, "type": "word", "speaker_id": "speaker_0", "logprob": 0.0},
            {"text": " ", "start": 0.4, "end": 0.5, "type": "spacing"},
            {"text": "there", "start": 0.5, "end": 0.9, "type": "word", "speaker_id": "speaker_0", "logprob": 0.0},
            {"text": "(cough)", "start": 1.0, "end": 1.2, "type": "audio_event"},
            {"text": "officer.", "start": 1.3, "end": 1.9, "type": "word", "speaker_id": "speaker_1", "logprob": -0.1},
        ],
    })
}

async fn transcribe(
    State(world): State<Shared>,
    RawQuery(query): RawQuery,
    body: Bytes,
) -> Response {
    let mut world = world.lock().unwrap();
    world.asked.push(format!(
        "POST /v1/transcribe?{} ({} bytes)",
        query.unwrap_or_default(),
        body.len()
    ));
    let (status, value) = world.answer.clone().unwrap_or((200, scribe()));
    (StatusCode::from_u16(status).unwrap(), Json(value)).into_response()
}

async fn health(State(world): State<Shared>) -> Response {
    world.lock().unwrap().asked.push("GET /health".to_owned());
    Json(json!({ "ok": true, "jobs": false })).into_response()
}

async fn mock() -> (String, Shared) {
    let world: Shared = Arc::default();
    let router = Router::new()
        .route("/v1/transcribe", post(transcribe))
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

// ── A project with footage ──

async fn project(client: &Client, id: &str) -> Value {
    let answer = client.get(&format!("/api/projects/{id}")).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let body = answer.json();
    body.get("project").cloned().unwrap_or(body)
}

/// `path` imported into project `id` and placed: the project after.
async fn import(client: &Client, id: &str, path: &Path) -> Value {
    let answer = client
        .post(
            &format!("/api/projects/{id}/import"),
            json!({ "paths": [path.to_string_lossy()], "place": true }),
        )
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    project(client, id).await
}

/// The project's media named `name`: its id and path.
fn media_named(project: &Value, name: &str) -> (String, String) {
    let media = project["media"]
        .as_array()
        .unwrap()
        .iter()
        .find(|one| one["name"] == json!(name))
        .unwrap_or_else(|| panic!("no media {name}: {project}"));
    (
        media["id"].as_str().unwrap().to_owned(),
        media["path"].as_str().unwrap().to_owned(),
    )
}

/// The project's clip of `kind` ("audio" or "video") playing media `media`.
fn clip_of(project: &Value, media: &str, kind: &str) -> String {
    project["clips"]
        .as_array()
        .unwrap()
        .iter()
        .find(|clip| clip["media"] == json!(media) && clip["type"] == json!(kind))
        .unwrap_or_else(|| panic!("no {kind} clip of {media}: {project}"))["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn until(what: &str, mut check: impl FnMut() -> bool) {
    let began = Instant::now();
    while !check() {
        assert!(began.elapsed() < PATIENCE, "never happened: {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// A project with a 3 s footage placed, its words heard through the mock: (client, project id, media id, path, world).
async fn heard_footage(home: &Home) -> Option<(Client, String, String, String, Shared)> {
    let dir = tempfile::tempdir().unwrap();
    let file = footage(dir.path(), "interview.mp4", 3)?;
    let kept = home.path().join("footage.mp4");
    std::fs::copy(&file, &kept).unwrap();
    let (base, world) = mock().await;
    let client = open(home, &base);
    let id = client.new_project("Hearing").await;
    let after = import(&client, &id, &kept).await;
    let (media, path) = media_named(&after, "footage.mp4");
    let answer = client
        .post(
            &format!("/api/projects/{id}/media/{media}/transcribe"),
            json!({}),
        )
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let stage = answer.json()["status"]["transcript"].clone();
    assert!(
        matches!(stage.as_str(), Some("pending" | "working" | "ready")),
        "{}",
        answer.text()
    );
    let app = Arc::clone(&client.app);
    let watched = path.clone();
    until("the words are heard", || {
        let status = app.media.status(&watched);
        assert_ne!(
            status.transcript,
            Stage::Failed,
            "{:?}",
            status.transcript_error
        );
        status.transcript == Stage::Ready
    })
    .await;
    Some((client, id, media, path, world))
}

// ── Hearing ──

#[tokio::test]
async fn a_files_words_are_heard_through_the_relay_and_read_back() {
    let home = Home::new();
    let Some((client, id, media, path, world)) = heard_footage(&home).await else {
        eprintln!("skipped: no FFmpeg");
        return;
    };
    {
        let asked = world.lock().unwrap().asked.clone();
        let heard: Vec<&String> = asked
            .iter()
            .filter(|one| one.starts_with("POST /v1/transcribe"))
            .collect();
        assert_eq!(heard.len(), 1, "{asked:?}");
        assert!(!heard[0].contains("(0 bytes)"), "the audio went: {asked:?}");
    }
    // Kept as the Bun server keeps it.
    let kept: Value =
        serde_json::from_slice(&std::fs::read(client.app.media.paths(&path).transcript).unwrap())
            .unwrap();
    assert_eq!(kept["model"], "scribe_v3");
    assert_eq!(kept["language"], "eng");
    let words: Vec<&str> = kept["words"]
        .as_array()
        .unwrap()
        .iter()
        .map(|word| word["text"].as_str().unwrap())
        .collect();
    assert_eq!(words, ["Hello", "there", "officer."]);
    assert_eq!(kept["words"][2]["speaker"], "speaker_1");
    assert_eq!(kept["events"][0]["label"], "cough");

    // The agent reads it back.
    let said = ok(
        &client,
        &id,
        "media_transcript",
        json!({ "media_id": media }),
    )
    .await;
    assert!(said.contains("Hello there"), "{said}");
    let said = ok(&client, &id, "read_transcript", json!({})).await;
    assert!(said.contains("Hello"), "{said}");
    let found = ok(
        &client,
        &id,
        "find_in_footage",
        json!({ "query": "hello there" }),
    )
    .await;
    assert!(found.contains(&media), "{found}");
    assert!(found.contains("\"exact\":true"), "{found}");
    let missing = ok(
        &client,
        &id,
        "find_in_footage",
        json!({ "query": "nothing like it" }),
    )
    .await;
    assert!(!missing.contains("\"exact\":true"), "{missing}");

    // Asked again, the words are there: nothing more is paid for.
    let again = ok(&client, &id, "transcribe", json!({ "media_id": media })).await;
    assert!(
        again.starts_with("transcript for footage.mp4: \"ready\", Scribe heard all of it already"),
        "{again}"
    );
    let asked = world.lock().unwrap().asked.clone();
    assert_eq!(
        asked
            .iter()
            .filter(|one| one.starts_with("POST /v1/transcribe"))
            .count(),
        1,
        "{asked:?}"
    );

    // What's heard over a stretch of it.
    let (failed, listened) = tool(
        &client,
        &id,
        "listen",
        json!({ "media_id": media, "start": 0, "end": 3 }),
    )
    .await;
    assert!(!failed, "{listened}");
    assert!(!listened.is_empty());
    let refused_listen = refused(
        &client,
        &id,
        "listen",
        json!({ "media_id": media, "start": 2, "end": 1 }),
    )
    .await;
    assert!(
        refused_listen.contains("end must be after start"),
        "{refused_listen}"
    );
}

#[tokio::test]
async fn the_transcribe_route_checks_what_it_is_asked() {
    let home = Home::new();
    let dir = tempfile::tempdir().unwrap();
    let Some(picture) = still(dir.path(), "card.png") else {
        eprintln!("skipped: no FFmpeg");
        return;
    };
    let (base, world) = mock().await;
    let client = open(&home, &base);
    let id = client.new_project("Checks").await;
    let after = import(&client, &id, &picture).await;
    let (media, _) = media_named(&after, "card.png");

    let none = client
        .post(
            &format!("/api/projects/{id}/media/m404/transcribe"),
            json!({}),
        )
        .await;
    assert_eq!(none.status, StatusCode::NOT_FOUND, "{}", none.text());
    let gone = client
        .post("/api/projects/nope/media/m1/transcribe", json!({}))
        .await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND, "{}", gone.text());
    let silent = client
        .post(
            &format!("/api/projects/{id}/media/{media}/transcribe"),
            json!({}),
        )
        .await;
    assert_eq!(silent.status, StatusCode::BAD_REQUEST, "{}", silent.text());
    assert!(
        silent
            .text()
            .contains("card.png has no audio to transcribe"),
        "{}",
        silent.text()
    );
    assert!(world.lock().unwrap().asked.is_empty());
}

#[tokio::test]
async fn a_refusal_is_kept_on_the_files_status() {
    let home = Home::new();
    let dir = tempfile::tempdir().unwrap();
    let Some(file) = footage(dir.path(), "refused.mp4", 2) else {
        eprintln!("skipped: no FFmpeg");
        return;
    };
    let (base, world) = mock().await;
    world.lock().unwrap().answer = Some((400, json!({ "error": "the audio couldn't be read" })));
    let client = open(&home, &base);
    let id = client.new_project("Refused").await;
    let after = import(&client, &id, &file).await;
    let (media, path) = media_named(&after, "refused.mp4");
    let started = client
        .post(
            &format!("/api/projects/{id}/media/{media}/transcribe"),
            json!({}),
        )
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.text());
    let app = Arc::clone(&client.app);
    until("the refusal is kept", || {
        app.media.status(&path).transcript == Stage::Failed
    })
    .await;
    let status = client.app.media.status(&path);
    assert!(
        status
            .transcript_error
            .as_deref()
            .is_some_and(|error| !error.is_empty()),
        "{status:?}"
    );
    // The agent hears why rather than waiting on it.
    let said = refused(
        &client,
        &id,
        "media_transcript",
        json!({ "media_id": media }),
    )
    .await;
    assert!(!said.is_empty());
}

// ── The footage's loudness ──

#[tokio::test]
async fn loudness_is_set_and_footage_speech_levelled() {
    let home = Home::new();
    let Some((client, id, media, _, _)) = heard_footage(&home).await else {
        eprintln!("skipped: no FFmpeg");
        return;
    };
    let before = project(&client, &id).await;
    let sound = clip_of(&before, &media, "audio");
    let said = ok(
        &client,
        &id,
        "set_loudness",
        json!({ "clip_ids": [sound], "loudness": -20 }),
    )
    .await;
    assert!(said.starts_with("set to -20.0 LUFS: "), "{said}");
    assert!(said.contains(&format!("{sound} volume ")), "{said}");
    let after = project(&client, &id).await;
    let clip = after["clips"]
        .as_array()
        .unwrap()
        .iter()
        .find(|clip| clip["id"] == json!(sound))
        .unwrap()
        .clone();
    assert_ne!(clip["volume_db"], json!(0.0), "{clip}");
    // Matched to the footage itself, it stays where it is.
    let matched = ok(&client, &id, "set_loudness", json!({ "clip_ids": [sound] })).await;
    assert!(matched.starts_with("set to -"), "{matched}");
    let missing = refused(
        &client,
        &id,
        "set_loudness",
        json!({ "clip_ids": ["c404"], "loudness": -20 }),
    )
    .await;
    assert_eq!(missing, "no clip c404");

    // No voice-over to match: a loudness is asked for.
    let none = refused(&client, &id, "level_footage", json!({})).await;
    assert_eq!(none, "no voice-overs to match: give loudness in LUFS");
    let levelled = ok(&client, &id, "level_footage", json!({ "loudness": -18 })).await;
    assert!(
        levelled.starts_with("footage speech to -18.0 LUFS:\n"),
        "{levelled}"
    );
    assert!(levelled.contains(&format!("{sound} ")), "{levelled}");
    assert!(levelled.contains(" LUFS → "), "{levelled}");
    // Every clip has been levelled: only_untouched leaves them.
    let untouched = ok(
        &client,
        &id,
        "level_footage",
        json!({ "loudness": -18, "only_untouched": true }),
    )
    .await;
    assert!(
        untouched.starts_with("every footage clip has been levelled already"),
        "{untouched}"
    );
}

// ── The clean ──

#[tokio::test]
async fn the_cleans_arguments_are_read_as_the_bun_server_reads_them() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Clean").await;
    let said = refused(
        &client,
        &id,
        "clean_footage",
        json!({ "method": "sparkle" }),
    )
    .await;
    assert_eq!(
        said,
        "unknown method 'sparkle' (expected auto, math, texture, smooth, or keep)"
    );
    let said = refused(
        &client,
        &id,
        "clean_footage",
        json!({ "ranges": ["subs1@0:55-0:48=smooth"] }),
    )
    .await;
    assert_eq!(
        said,
        "range end must be after start in 'subs1@0:55-0:48=smooth'"
    );
    let said = refused(&client, &id, "clean_footage", json!({ "add": ["1,2,3"] })).await;
    assert!(said.starts_with("invalid box '1,2,3'"), "{said}");
    let said = refused(
        &client,
        &id,
        "clean_footage",
        json!({ "add": [{ "from": 1 }] }),
    )
    .await;
    assert_eq!(said, "each add entry needs box: [x0, y0, x1, y1]");
    let said = refused(&client, &id, "clean_footage", json!({ "encoder": "gpu9" })).await;
    assert!(said.starts_with("unknown encoder 'gpu9'"), "{said}");
    for (args, reason) in [
        (json!({"model":"old"}), "retired"),
        (json!({"removeTimestamp":true}), "Name one media"),
        (
            json!({"media":"m1","guides":[{"kind":"logo","bounds":[0.,0.94,0.3,1.],"start":1.,"end":5.}]}),
            "bottom corner",
        ),
        (
            json!({"media":"m1","guides":[{"kind":"subtitle","bounds":[0.03,0.5,0.9,0.9],"start":1.,"end":5.}]}),
            "normalized",
        ),
    ] {
        let said = refused(&client, &id, "clean_footage", args).await;
        assert!(said.contains(reason), "{said}");
    }
    // Nothing to clean in an empty edit: its items are none.
    let done = ok(&client, &id, "clean_footage", json!({})).await;
    let value: Value = serde_json::from_str(&done).unwrap();
    assert_eq!(value, json!({ "items": [] }));
    let detected = ok(&client, &id, "clean_detect", json!({})).await;
    let value: Value = serde_json::from_str(&detected).unwrap();
    assert_eq!(value, json!({ "items": [] }));
}

// ── Smooth slow motion ──

#[tokio::test]
async fn smooth_slow_motion_checks_its_clips() {
    let home = Home::new();
    let dir = tempfile::tempdir().unwrap();
    let Some(file) = footage(dir.path(), "slow.mp4", 2) else {
        eprintln!("skipped: no FFmpeg");
        return;
    };
    let client = Client::open(&home);
    let id = client.new_project("Slow").await;
    let after = import(&client, &id, &file).await;
    let (media, _) = media_named(&after, "slow.mp4");
    let picture = clip_of(&after, &media, "video");
    let sound = clip_of(&after, &media, "audio");
    assert_eq!(
        refused(&client, &id, "smooth_slow_motion", json!({})).await,
        "give clip_id or clip_ids"
    );
    assert_eq!(
        refused(
            &client,
            &id,
            "smooth_slow_motion",
            json!({ "clip_id": sound, "wait": true })
        )
        .await,
        format!("{sound}: only video clips can be slowed smoothly")
    );
    assert_eq!(
        refused(
            &client,
            &id,
            "smooth_slow_motion",
            json!({ "clip_id": picture, "wait": true })
        )
        .await,
        format!("{picture}: {picture} plays at 1×; slow it first (speed below 1, e.g. 0.5)")
    );
    // In the background, it says what it started.
    let started = ok(
        &client,
        &id,
        "smooth_slow_motion",
        json!({ "clip_ids": [picture] }),
    )
    .await;
    assert!(
        started.starts_with(&format!(
            "smoothing 1 clip(s) in the background ({picture}); each swaps in when done."
        )),
        "{started}"
    );
}

// ── What isn't here yet ──

#[tokio::test]
async fn the_captions_and_subtitles_say_they_are_not_here_yet() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Pending").await;
    // Speaker captions still answer on a project without footage.
    let said = refused(&client, &id, "caption_speakers", json!({})).await;
    assert!(said.contains("No speech"), "{said}");
    for name in ["reframe", "import_music"] {
        let said = refused(&client, &id, name, json!({})).await;
        assert!(said.contains("unknown tool"), "{said}");
    }
    // Watching footage is S6a-5's now: with no footage it says so.
    let said = refused(&client, &id, "watch_footage", json!({})).await;
    assert_eq!(said, "there is no footage with sound to watch");
}

#[tokio::test]
async fn footage_heard_before_the_cases_names_is_heard_again_with_them_once() {
    let home = Home::new();
    let Some((client, id, media, _, world)) = heard_footage(&home).await else {
        return;
    };
    let app = &client.app;
    let words = || async {
        let project = app.store.get(&id).unwrap().project;
        let media = project.media(&media).unwrap().clone();
        let heard = edit_server::captions_core::transcript_of(app, &media, Some(&project)).await;
        heard.unwrap().keyterms
    };
    let hearings = || {
        let world = world.lock().unwrap();
        let mut asked: Vec<String> = world.asked.clone();
        asked.retain(|one| one.starts_with("POST /v1/transcribe"));
        asked
    };
    let first = hearings().len();
    // No research: nothing asked, nothing heard again.
    assert!(words().await.is_empty());
    assert_eq!(hearings().len(), first);
    let folder = home.config().home.join("research").join(&id);
    std::fs::create_dir_all(&folder).unwrap();
    let article = "Stephanie Lazarus, a former LAPD detective, was convicted of killing Sherri Rasmussen, the wife of her ex-boyfriend John Ruetten, in their Van Nuys condo in 1986.";
    std::fs::write(
        folder.join("articles.json"),
        json!([{"id": "a", "url": "https://x.test/a", "title": "Lazarus convicted", "outlet": "X", "summary": "", "text": article}]).to_string(),
    )
    .unwrap();
    app.asks.stand_in(Arc::new(|question| {
        if question.label == "Claude opus listing the case's names" {
            return Ok(
                json!({"people": ["John Ruetten", "Stephanie Lazarus"], "places": ["Van Nuys"]})
                    .to_string(),
            );
        }
        Err("not asked here".into())
    }));
    let names = [
        "John Ruetten",
        "Ruetten",
        "Stephanie Lazarus",
        "Lazarus",
        "Van Nuys",
    ];
    assert_eq!(words().await, names);
    let asked = hearings();
    assert_eq!(asked.len(), first + 1);
    assert!(asked[first].contains("keyterm=John"), "{}", asked[first]);
    assert!(folder.join("names.json").is_file());
    // Asked again: the names are kept and the transcript has them.
    assert_eq!(words().await, names);
    assert_eq!(hearings().len(), first + 1);
}
