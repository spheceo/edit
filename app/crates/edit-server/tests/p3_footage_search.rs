//! A script's build or revision asked for more of the case's footage searches YouTube for it first (script/finder.rs),
//! as it did on the Bun server: Opus plans the searches, the relay's YouTube search answers, Sonnet reads each video's
//! captions, the clearly right ones are added to the footage (fetched as an import's are, made into pieces of the
//! preview and heard), the chat says what came, and then the build runs, told what was added. A plain note builds at
//! once, and a restart after the search adds what it chose without searching again. Claude's answers, the relay
//! (YouTube's search, Edit's Convex and R2), captions, hearing and the build's `claude` are stand-ins in this process:
//! no real relay, YouTube or Claude is ever asked.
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

use axum::extract::{Path, RawQuery, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use common::{Client, Home};
use edit_server::script::finder::{Chosen, Hit, Hunting, Moment, Pick, Plan};
use edit_server::App;
use futures_util::FutureExt;
use serde_json::{json, Value};

/// What a test waits for at most.
const PATIENCE: Duration = Duration::from_secs(120);

/// The recogniser stand-in is the process's: tests take turns.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const FOUND: &str = "addme000001";
const MAYBE: &str = "maybe000002";
const OTHER: &str = "skipt000003";
const HAVE: &str = "have0000000";
const FOOTAGE_NOTE: &str = "Find more interrogation footage of Jane Doe on YouTube and put it in";

// ── The mock relay ──

#[derive(Default)]
struct World {
    base: String,
    /// Each YouTube search: its words.
    searches: Vec<String>,
    /// Edit's media registry, by source.
    media: HashMap<String, Value>,
    objects: HashMap<String, Vec<u8>>,
}

type Shared = Arc<StdMutex<World>>;

fn video(id: &str, title: &str, seconds: u64) -> Value {
    json!({ "id": id, "title": title, "channel": "Court TV", "durationSeconds": seconds, "live": "none" })
}

/// YouTube's Data API through the relay: the same four videos for every search.
async fn youtube_search(State(world): State<Shared>, RawQuery(query): RawQuery) -> Response {
    let query = query.unwrap_or_default();
    world.lock().unwrap().searches.push(query);
    Json(json!({ "videos": [
        video(HAVE, "Jane Doe interview", 600),
        video(FOUND, "Jane Doe interrogation full", 600),
        video(MAYBE, "Jane Doe case explained", 900),
        video(OTHER, "Another case bodycam", 700),
    ] }))
    .into_response()
}

async fn convex(State(world): State<Shared>, Json(body): Json<Value>) -> Response {
    let mut world = world.lock().unwrap();
    let path = body["path"].as_str().unwrap_or_default().to_owned();
    let args = body["args"].clone();
    let source = args["source"].as_str().unwrap_or_default().to_owned();
    let value = match path.as_str() {
        // Every lock is this Mac's.
        "edit:acquireLock" => json!({ "acquired": true, "token": "token-1" }),
        "edit:renewLock" => json!({ "renewed": true }),
        "edit:getMedia" => world.media.get(&source).cloned().unwrap_or(Value::Null),
        "edit:putMedia" => {
            let record = world.media.entry(source).or_insert_with(|| json!({}));
            for (name, value) in args.as_object().unwrap() {
                record[name] = value.clone();
            }
            Value::Null
        }
        _ => Value::Null,
    };
    Json(json!({ "status": "success", "value": value })).into_response()
}

async fn r2(
    State(world): State<Shared>,
    Path(route): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let world = world.lock().unwrap();
    let key = body["key"].as_str().unwrap_or_default().to_owned();
    match route.as_str() {
        "url" => Json(json!({ "url": format!("{}/r2/{key}", world.base) })).into_response(),
        "head" => Json(json!({ "exists": world.objects.contains_key(&key) })).into_response(),
        _ => Json(json!({})).into_response(),
    }
}

/// An object, or the range asked of it (206).
async fn object_get(
    State(world): State<Shared>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(bytes) = world.lock().unwrap().objects.get(&key).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let size = bytes.len() as u64;
    let range = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let Some((from, to)) = range
        .strip_prefix("bytes=")
        .and_then(|range| range.split_once('-'))
    else {
        return ([(header::ACCEPT_RANGES, "bytes")], bytes).into_response();
    };
    let from: u64 = from.parse().unwrap();
    let to: u64 = if to.is_empty() {
        size - 1
    } else {
        to.parse::<u64>().unwrap().min(size - 1)
    };
    if from >= size {
        return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
    }
    (
        StatusCode::PARTIAL_CONTENT,
        [
            (header::CONTENT_RANGE, format!("bytes {from}-{to}/{size}")),
            (header::ACCEPT_RANGES, "bytes".to_owned()),
        ],
        bytes[from as usize..=to as usize].to_vec(),
    )
        .into_response()
}

/// Anything else the relay is asked: answered empty.
async fn elsewhere() -> Response {
    Json(json!({})).into_response()
}

async fn mock() -> (String, Shared) {
    let world: Shared = Arc::default();
    let router = Router::new()
        .route("/v1/youtube/search", get(youtube_search))
        .route("/v1/cloud/convex", post(convex))
        .route("/v1/cloud/r2/{*route}", post(r2))
        .route("/v1/cloud/scripts/r2/{*route}", post(r2))
        .route("/r2/{*key}", get(object_get))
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

// ── Media, words and Claude's stand-ins ──

/// FFmpeg and FFprobe, when this machine has them, and a python3 for the stand-in `claude`.
fn tools() -> bool {
    let has = |tool: &str, arg: &str| {
        std::process::Command::new(tool)
            .arg(arg)
            .output()
            .is_ok_and(|output| output.status.success())
    };
    let found =
        has("ffmpeg", "-version") && has("ffprobe", "-version") && has("python3", "--version");
    if !found {
        eprintln!("skipped: FFmpeg, FFprobe or python3 isn't on this machine");
    }
    found
}

/// Six seconds of picture and sound, made by FFmpeg (its index first, so it's read as it comes over HTTP).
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
            "-movflags",
            "+faststart",
            "-shortest",
        ])
        .arg(path)
        .status()
        .unwrap();
    assert!(made.success());
}

fn executable(path: &FsPath) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The on-device recogniser, as edit-speech answers: two words for whatever it hears.
fn hearing(dir: &FsPath) {
    let helper = dir.join("edit-speech");
    std::fs::write(
        &helper,
        "#!/bin/sh\necho '{\"words\":[{\"text\":\"I\",\"start\":0.5,\"end\":0.8},{\"text\":\"confess.\",\"start\":1.0,\"end\":1.6}],\"language\":\"en-US\",\"ms\":12}'\n",
    )
    .unwrap();
    executable(&helper);
    edit_server::script::speech::use_helper(Some(helper));
}

/// Every video's captions: Jane Doe in the interrogation room.
fn captions(app: &App) {
    app.ideas.hooks.lock().words = Some(Arc::new(|_| {
        async {
            let words: Vec<Value> = "Jane Doe you were home alone that night yes I was"
                .split(' ')
                .enumerate()
                .map(|(at, text)| json!({ "text": text, "start": at as f64 * 0.4, "end": at as f64 * 0.4 + 0.3 }))
                .collect();
            edit_server::transcribe::Transcript::from_json(&json!({ "model": "captions", "language": "en", "words": words }))
                .ok_or_else(|| edit_server::ideas::youtube::NoWords { message: "No captions.".to_owned(), turned_away: false })
        }
        .boxed()
    }));
}

/// Claude's answers: Opus plans two searches, Sonnet adds one video, isn't sure of one, and skips the rest. Every
/// question's label is kept.
fn claude_answers(app: &App) -> Arc<StdMutex<Vec<String>>> {
    let asked: Arc<StdMutex<Vec<String>>> = Arc::default();
    let kept = Arc::clone(&asked);
    app.asks.stand_in(Arc::new(move |question: &edit_server::ask_claude::Question| {
        // Who speaks, what the case calls things and its research are asked of every script: not the search's.
        if ["haiku", "names", "which project", "reading who says each line"]
            .iter()
            .any(|one| question.label.contains(one))
        {
            return Err("not asked here".to_owned());
        }
        kept.lock().unwrap().push(question.label.clone());
        let answer = if question.label.contains("planning") {
            assert!(question.model.contains("opus"), "{}", question.model);
            json!({ "find": true, "count": 8, "queries": ["Jane Doe interrogation", "Jane Doe police interview"], "looking": "Jane Doe's interrogation", "place": true })
        } else if question.label.contains(FOUND) {
            assert!(question.model.contains("sonnet"), "{}", question.model);
            json!({ "verdict": "add", "label": "Interrogation", "why": "Jane Doe questioned about the night", "sameAs": "",
                    "moments": [{ "from": "0:01", "to": "0:04", "what": "Jane says she was home" }] })
        } else if question.label.contains(MAYBE) {
            json!({ "verdict": "maybe", "label": "Explainer", "why": "mostly someone talking about the case", "sameAs": "", "moments": [] })
        } else {
            json!({ "verdict": "skip", "label": "", "why": "another case", "sameAs": "", "moments": [] })
        };
        Ok(answer.to_string())
    }));
    asked
}

/// Answers `--version` and `auth status`; for its one turn, calls the tools the script names on the turn's MCP server,
/// then answers with its words. Logs each prompt.
const MOCK: &str = r#"#!/usr/bin/env python3
import json, os, sys, urllib.request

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
    log({"mcp": tool, "error": bool(result.get("isError")), "text": said})

def turn(message):
    log({"prompt": text_of(message), "system": arg("--system-prompt") or ""})
    emit({"type": "system", "subtype": "init", "session_id": "session-1", "model": arg("--model"), "cwd": os.getcwd(), "tools": [], "mcp_servers": [{"name": "script", "status": "connected"}]})
    script = {"calls": [], "answer": "Done."}
    if os.path.exists(SCRIPT):
        with open(SCRIPT) as f:
            script = json.load(f)
    for phase in script.get("phases", []):
        if phase["when"] in text_of(message):
            script = phase
            break
    for tool, arguments in script["calls"]:
        call(tool, arguments)
    answer = script["answer"]
    emit({"type": "assistant", "session_id": "session-1", "parent_tool_use_id": None,
          "message": {"id": "msg_1", "role": "assistant", "model": arg("--model"), "content": [{"type": "text", "text": answer}]}})
    emit({"type": "result", "subtype": "success", "is_error": False, "duration_ms": 12, "num_turns": 1, "session_id": "session-1",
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

/// The stand-in `claude` in `home`: its log and the file that says its next turn.
struct Stand {
    log: PathBuf,
    script: PathBuf,
}

impl Stand {
    fn new(app: &App, home: &FsPath) -> Self {
        let log = home.join("fake-claude.log");
        let script = home.join("fake-claude.json");
        let mock = home.join("fake-claude");
        std::fs::write(
            &mock,
            MOCK.replace("__LOG__", &json!(log.to_string_lossy()).to_string())
                .replace("__SCRIPT__", &json!(script.to_string_lossy()).to_string()),
        )
        .unwrap();
        executable(&mock);
        app.agent.use_claude(Some(mock));
        Self { log, script }
    }

    /// Its next build: an outline of one section, the section's `items`, the finish and the last read.
    fn builds(&self, items: &Value, report: &str) {
        let phases = json!([
            { "when": "YOUR PHASE: THE OUTLINE", "answer": "", "calls": [["set_outline", {
                "opening": "one-run", "report": report,
                "sections": [{ "title": "Whole", "plan": "All of it.", "seconds": 5 }],
            }]] },
            { "when": "YOUR PHASE: SECTION", "answer": "", "calls": [["add_section", { "items": items }]] },
            { "when": "YOUR PHASE: THE FINISH", "answer": "", "calls": [["finish", { "report": report, "blockers": [] }]] },
            { "when": "fresh eyes", "answer": "", "calls": [], "structured": { "answer": "Nothing to fix.", "edits": [], "blockers": [] } },
        ]);
        std::fs::write(
            &self.script,
            json!({ "calls": [], "answer": "Done.", "phases": phases }).to_string(),
        )
        .unwrap();
    }

    /// What it was given, in order: each turn's system prompt and prompt.
    fn prompts(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter_map(|entry| {
                let prompt = entry["prompt"].as_str()?;
                Some(format!("{}\n{prompt}", entry["system"].as_str()?))
            })
            .collect()
    }
}

// ── Scripts ──

fn word(id: usize, text: &str, start: u64, end: u64, speaker: &str) -> Value {
    json!({ "id": format!("w{id:05}"), "text": text, "startMs": start, "endMs": end, "speaker": speaker })
}

/// A ready footage script from a YouTube video, with its preview: an interview's words, nothing written yet.
fn put_script(app: &App, id: &str) -> PathBuf {
    let script = json!({
        "id": id,
        "title": "Jane Doe Interview",
        "sourceKind": "youtube",
        "sourceUrl": format!("https://www.youtube.com/watch?v={HAVE}"),
        "originalPath": "",
        "status": "ready",
        "progress": 100,
        "error": null,
        "durationMs": 6000,
        "words": [
            word(0, "Where", 500, 800, "speaker_0"),
            word(1, "were", 800, 1000, "speaker_0"),
            word(2, "you?", 1000, 1400, "speaker_0"),
            word(3, "I", 2000, 2200, "speaker_1"),
            word(4, "was", 2200, 2500, "speaker_1"),
            word(5, "home.", 2500, 3000, "speaker_1"),
            word(6, "Alone?", 3500, 4000, "speaker_0"),
            word(7, "Yes.", 4500, 5000, "speaker_1"),
        ],
        "clips": [{ "id": "c1", "startMs": 0, "endMs": 6000 }],
        "overview": [],
        "parts": [],
        "notes": [],
        "kind": "interrogation",
        "revision": 1,
        "createdAt": 1_700_000_000_000_u64,
        "updatedAt": 1_700_000_000_000_u64,
    });
    let dir = app.store.home().join("script/scripts").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("script.json"),
        serde_json::to_string_pretty(&script).unwrap(),
    )
    .unwrap();
    test_video(&dir.join("proxy.mp4"));
    dir
}

fn read_json(path: &FsPath) -> Value {
    serde_json::from_str(
        &std::fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display())),
    )
    .unwrap()
}

fn chat_of(dir: &FsPath) -> Vec<(String, String)> {
    std::fs::read_to_string(dir.join("chat.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|chat| chat.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .map(|turn| {
            (
                turn["role"].as_str().unwrap_or_default().to_owned(),
                turn["text"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

/// The video the search adds, in Edit's originals already (read from there, never downloaded).
fn in_originals(world: &Shared, bytes: Vec<u8>) {
    let key = format!("edit/originals/youtube/{FOUND}/interrogation.mp4");
    let mut world = world.lock().unwrap();
    world.media.insert(
        format!("youtube:{FOUND}"),
        json!({ "source": format!("youtube:{FOUND}"), "originalKey": key, "originalReady": true, "name": "interrogation.mp4", "size": bytes.len() }),
    );
    world.objects.insert(key, bytes);
}

/// Signed in and asking the mock.
fn sign_in(app: &App, base: &str) {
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
        timing.query_retry = Duration::from_millis(10);
    });
    app.script.sync.stop();
}

async fn ended(app: &App, id: &str) -> Value {
    let data = app.store.home().join("script");
    let began = Instant::now();
    loop {
        if let Some(job) = app
            .script
            .jobs
            .status(&data, id)
            .filter(|job| job["running"] == false)
        {
            return job;
        }
        assert!(
            began.elapsed() < PATIENCE,
            "the job never ended: {:?}",
            app.script.jobs.status(&data, id)
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

// ── The tests ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_note_asking_for_more_footage_searches_adds_it_then_builds_and_a_plain_one_just_builds() {
    let _turn = SERIAL.lock().await;
    if !tools() {
        return;
    }
    let home = Home::new();
    let (base, world) = mock().await;
    let server = edit_server::serve(home.config()).await.unwrap();
    let app = Arc::clone(&server.app);
    let asked = claude_answers(&app);
    sign_in(&app, &base);
    let stand = Stand::new(&app, home.path());
    captions(&app);
    let scratch = tempfile::tempdir().unwrap();
    hearing(scratch.path());
    let found = scratch.path().join("found.mp4");
    test_video(&found);
    in_originals(&world, std::fs::read(&found).unwrap());
    let http = reqwest::Client::new();
    let token = app.api_token.clone().unwrap();
    let build = |id: &str, note: &str| {
        let request = http
            .post(format!(
                "http://{}/api/script/scripts/{id}/build",
                server.addr
            ))
            .header("x-edit-token", &token)
            .header("content-type", "application/json")
            .body(json!({ "note": note }).to_string());
        async move {
            let answer = request.send().await.unwrap();
            let status = answer.status().as_u16();
            let bytes = answer.bytes().await.unwrap();
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
            )
        }
    };

    // A plain note: the build, and nothing searched or asked first.
    let plain = "b1a1d000-0000-4000-8000-000000000001";
    put_script(&app, plain);
    stand.builds(
        &json!([
            { "kind": "clip", "firstWordId": "w0", "lastWordId": "w2" },
            { "kind": "cut-in", "narration": "She was asked again." },
            { "kind": "clip", "firstWordId": "w0", "lastWordId": "w7" },
            { "kind": "cut-in", "narration": "Her answer never changed." },
        ]),
        "Two clips.",
    );
    let (status, started) = build(plain, "Keep it tight").await;
    assert_eq!(status, 200, "{started}");
    let job = ended(&app, plain).await;
    assert!(job["error"].is_null(), "{job}");
    assert!(
        job["report"].as_str().unwrap().starts_with("Two clips."),
        "{job}"
    );
    assert!(world.lock().unwrap().searches.is_empty());
    assert!(
        asked.lock().unwrap().is_empty(),
        "{:?}",
        asked.lock().unwrap()
    );

    // A note asking for more footage: searched, read, the right one added and said, then the build uses it.
    let hunted = "b1a1d000-0000-4000-8000-000000000002";
    let dir = put_script(&app, hunted);
    stand.builds(
        &json!([
            { "kind": "clip", "firstWordId": "w3", "lastWordId": "w5" },
            { "kind": "cut-in", "narration": "Then she was asked once more." },
            { "kind": "clip", "firstWordId": "w3", "lastWordId": "w7" },
            { "kind": "clip", "firstWordId": "w8", "lastWordId": "w9" },
            { "kind": "cut-in", "narration": "It was over." },
        ]),
        "Two clips, the confession last.",
    );
    let (status, started) = build(hunted, FOOTAGE_NOTE).await;
    assert_eq!(status, 200, "{started}");
    let job = ended(&app, hunted).await;
    assert!(job["error"].is_null(), "{job}");
    let report = job["report"].as_str().unwrap();
    assert!(
        report.contains("Two clips, the confession last."),
        "{report}"
    );

    // Two searches, every new video read by Sonnet after Opus's plan; the one already in the case never read.
    assert_eq!(world.lock().unwrap().searches.len(), 2);
    let labels = asked.lock().unwrap().clone();
    assert!(labels[0].contains("planning"), "{labels:?}");
    assert_eq!(labels.len(), 4, "{labels:?}");
    assert!(
        !labels.iter().any(|label| label.contains(HAVE)),
        "{labels:?}"
    );

    // The video joined after the footage: its own recording, its words after everything already said.
    let script = read_json(&dir.join("script.json"));
    let parts = script["parts"].as_array().unwrap();
    assert_eq!(parts.len(), 2, "{script}");
    assert_eq!(
        parts[1]["url"],
        format!("https://www.youtube.com/watch?v={FOUND}")
    );
    let words = script["words"].as_array().unwrap();
    assert_eq!(words.len(), 10, "{script}");
    assert_eq!(words[8]["id"], "w00008");
    assert_eq!(words[9]["text"], "confess.");
    assert!(words[8]["startMs"].as_f64().unwrap() >= 6000.0, "{script}");
    assert!(
        script["durationMs"].as_f64().unwrap() > 11_000.0,
        "{script}"
    );
    assert!(script["builtAt"].is_number(), "built from it: {script}");
    assert!(!dir.join(".added/hunt.json").exists());
    assert!(app.jobs.get(&format!("hunt:{hunted}")).is_none());

    // The chat: the ask, what was added with its moment, the maybe with its link, then the build's report.
    let chat = chat_of(&dir);
    assert_eq!(chat[0], ("producer".to_owned(), FOOTAGE_NOTE.to_owned()));
    let said = &chat[1].1;
    assert!(said.contains("Recording 2"), "{said}");
    assert!(said.contains("Jane says she was home"), "{said}");
    assert!(
        said.contains(&format!("https://www.youtube.com/watch?v={MAYBE}")),
        "{said}"
    );
    assert!(!said.contains(OTHER), "{said}");
    let prompts = stand.prompts();
    for told in ["The footage search added Recording 2", "w8 "] {
        assert!(
            prompts.iter().any(|prompt| prompt.contains(told)),
            "the build reads the new footage ({told}): {prompts:?}"
        );
    }
    edit_server::script::speech::use_helper(None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_after_the_search_adds_what_it_chose_without_searching_again() {
    let _turn = SERIAL.lock().await;
    if !tools() {
        return;
    }
    let home = Home::new();
    let (base, world) = mock().await;
    let id = "b1a1d000-0000-4000-8000-000000000003";
    // Edit stopped after the search chose: what it chose kept beside the script, its row still in the table.
    let client = Client::open(&home);
    let dir = put_script(&client.app, id);
    let hunting = Hunting {
        request: FOOTAGE_NOTE.to_owned(),
        build: true,
        plan: Some(Plan {
            find: true,
            count: 8,
            queries: vec!["Jane Doe interrogation".to_owned()],
            looking: "Jane Doe's interrogation".to_owned(),
            place: true,
        }),
        chosen: Some(Chosen {
            add: vec![Pick {
                hit: Hit {
                    id: FOUND.to_owned(),
                    title: "Jane Doe interrogation full".to_owned(),
                    channel: "Court TV".to_owned(),
                    duration_ms: 600_000.0,
                    ..Hit::default()
                },
                label: "Interrogation".to_owned(),
                why: "Jane Doe questioned about the night".to_owned(),
                moments: vec![Moment {
                    from_ms: 1000.0,
                    to_ms: 4000.0,
                    what: "Jane says she was home".to_owned(),
                }],
            }],
            maybe: Vec::new(),
            searches: 2,
            read: 3,
        }),
        ..Hunting::default()
    };
    std::fs::create_dir_all(dir.join(".added")).unwrap();
    std::fs::write(
        dir.join(".added/hunt.json"),
        serde_json::to_string(&hunting).unwrap(),
    )
    .unwrap();
    let mut args = serde_json::Map::new();
    args.insert("title".to_owned(), json!("Jane Doe Interview"));
    client.app.jobs.begin("hunt", id, args, "", Some("chosen"));
    drop(client);

    // Opened again: the hunt carries on from what it kept.
    let client = Client::open(&home);
    let app = Arc::clone(&client.app);
    let asked = claude_answers(&app);
    sign_in(&app, &base);
    let stand = Stand::new(&app, home.path());
    stand.builds(&json!([]), "Done.");
    let scratch = tempfile::tempdir().unwrap();
    hearing(scratch.path());
    let found = scratch.path().join("found.mp4");
    test_video(&found);
    in_originals(&world, std::fs::read(&found).unwrap());
    app.jobs
        .resume(edit_server::script::finder::resumers(&app))
        .await;
    ended(&app, id).await;
    edit_server::script::speech::use_helper(None);

    assert!(world.lock().unwrap().searches.is_empty(), "searched again");
    assert!(
        asked.lock().unwrap().is_empty(),
        "{:?}",
        asked.lock().unwrap()
    );
    let script = read_json(&dir.join("script.json"));
    assert_eq!(script["parts"].as_array().unwrap().len(), 2, "{script}");
    assert_eq!(script["words"].as_array().unwrap().len(), 10, "{script}");
    let reports: Vec<String> = chat_of(&dir)
        .into_iter()
        .filter(|(role, text)| role == "editor" && text.contains("Recording 2"))
        .map(|(_, text)| text)
        .collect();
    assert_eq!(reports.len(), 1, "{reports:?}");
    let prompts = stand.prompts();
    assert!(
        prompts
            .iter()
            .any(|prompt| prompt.contains("The footage search added Recording 2")),
        "{prompts:?}"
    );
    assert!(!dir.join(".added/hunt.json").exists());
    assert!(app.jobs.get(&format!("hunt:{id}")).is_none());
}

/// A file's length in seconds, as FFprobe reads it.
fn seconds(path: &FsPath) -> f64 {
    let probed = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .unwrap();
    String::from_utf8_lossy(&probed.stdout)
        .trim()
        .parse()
        .unwrap()
}

/// The search's video added to script `id`'s footage as a job of the script's (links.rs `add_videos`): how it ended.
async fn add_found(app: &Arc<App>, id: &str, dir: &FsPath) -> Value {
    let data = app.store.home().join("script");
    let (run, which, folder) = (Arc::clone(app), id.to_owned(), dir.to_path_buf());
    let work = edit_server::script::jobs::Work {
        kind: "link",
        what: "adding the footage".to_owned(),
    };
    app.script
        .jobs
        .start(
            &data,
            id,
            "Jane Doe Interview",
            work,
            move |job| async move {
                let videos = [edit_server::script::links::Video {
                    url: format!("https://www.youtube.com/watch?v={FOUND}"),
                    title: "Jane Doe interrogation full".to_owned(),
                }];
                let (added, failed) =
                    edit_server::script::links::add_videos(&run, &job, &which, &folder, &videos)
                        .await?;
                Ok((format!("{} added; {failed:?}", added.len()), 0.0))
            },
        )
        .unwrap();
    ended(app, id).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn footage_the_script_couldnt_save_leaves_the_preview_as_it_was_and_goes_in_once_when_asked_again(
) {
    let _turn = SERIAL.lock().await;
    if !tools() {
        return;
    }
    let home = Home::new();
    let (base, world) = mock().await;
    let id = "b1a1d000-0000-4000-8000-000000000004";
    let client = Client::open(&home);
    let app = Arc::clone(&client.app);
    sign_in(&app, &base);
    let dir = put_script(&app, id);
    let scratch = tempfile::tempdir().unwrap();
    hearing(scratch.path());
    let found = scratch.path().join("found.mp4");
    test_video(&found);
    in_originals(&world, std::fs::read(&found).unwrap());
    let proxy = dir.join("proxy.mp4");
    let alone = seconds(&proxy);

    // Another computer holds the script as the video is joined on: its save is refused, and the preview stays as the
    // script still says it is.
    app.script.locks.elsewhere_for_tests(id, Some("Studio Mac"));
    let refused = add_found(&app, id, &dir).await;
    assert!(
        refused["error"]
            .as_str()
            .is_some_and(|error| error.contains("read-only")),
        "{refused}"
    );
    let script = read_json(&dir.join("script.json"));
    assert!(script["parts"].as_array().unwrap().is_empty(), "{script}");
    assert_eq!(script["durationMs"], 6000);
    assert!((seconds(&proxy) - alone).abs() < 0.5, "{}", seconds(&proxy));

    // Asked again once it's this Mac's: the video goes in once, the preview and the script agreeing.
    app.script.locks.elsewhere_for_tests(id, None);
    let added = add_found(&app, id, &dir).await;
    assert!(added["error"].is_null(), "{added}");
    let script = read_json(&dir.join("script.json"));
    assert_eq!(script["parts"].as_array().unwrap().len(), 2, "{script}");
    let length = script["durationMs"].as_f64().unwrap() / 1000.0;
    let preview = seconds(&proxy);
    assert!((preview - 2.0 * alone).abs() < 1.0, "{preview} s");
    assert!(
        (preview - length).abs() < 0.5,
        "{preview} s against {length} s"
    );
    edit_server::script::speech::use_helper(None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn footage_goes_onto_a_preview_left_to_the_cloud_once_it_is_brought_back() {
    let _turn = SERIAL.lock().await;
    if !tools() {
        return;
    }
    let home = Home::new();
    let (base, world) = mock().await;
    let id = "b1a1d000-0000-4000-8000-000000000005";
    let client = Client::open(&home);
    let app = Arc::clone(&client.app);
    sign_in(&app, &base);
    let dir = put_script(&app, id);
    let scratch = tempfile::tempdir().unwrap();
    hearing(scratch.path());
    let found = scratch.path().join("found.mp4");
    test_video(&found);
    in_originals(&world, std::fs::read(&found).unwrap());
    let proxy = dir.join("proxy.mp4");
    let alone = seconds(&proxy);

    // The room rule left the preview to the cloud (JJ's Mac, Dec 18): it plays from there, and isn't here.
    let key = format!(
        "{}scripts/{id}/files/u-1/proxy.mp4",
        edit_server::cloud::SCRIPT_KEYS
    );
    let bytes = std::fs::read(&proxy).unwrap();
    let size = bytes.len();
    world.lock().unwrap().objects.insert(key.clone(), bytes);
    std::fs::remove_file(&proxy).unwrap();
    // Its recording is in the cloud too, and stays there: the join reads only the preview (JJ, Dec 19: a 19-hour
    // case's recordings came down first, tens of GB onto a Mac with 18 GB free, before the video was looked at).
    let recording = format!(
        "{}scripts/{id}/files/u-2/recording.mp4",
        edit_server::cloud::SCRIPT_KEYS
    );
    let recorded = std::fs::read(&found).unwrap();
    let recorded_size = recorded.len();
    world
        .lock()
        .unwrap()
        .objects
        .insert(recording.clone(), recorded);
    let data = app.store.home().join("script");
    std::fs::create_dir_all(data.join("cloud")).unwrap();
    std::fs::write(
        data.join("cloud").join("ledger.json"),
        serde_json::to_vec(
            &json!({ "scripts": { id: { "rev": 1, "body": "b", "files": {
            "proxy.mp4": { "key": key, "size": size, "mtime": 1 },
            "recording.mp4": { "key": recording, "size": recorded_size, "mtime": 1 },
        } } } }),
        )
        .unwrap(),
    )
    .unwrap();

    // Asked for more footage, the preview alone comes back first and the video goes on after it.
    let added = add_found(&app, id, &dir).await;
    assert!(added["error"].is_null(), "{added}");
    let script = read_json(&dir.join("script.json"));
    assert_eq!(script["parts"].as_array().unwrap().len(), 2, "{script}");
    let preview = seconds(&proxy);
    assert!((preview - 2.0 * alone).abs() < 1.0, "{preview} s");
    assert!(
        !dir.join("recording.mp4").exists(),
        "the recording came down too"
    );
    edit_server::script::speech::use_helper(None);
}
