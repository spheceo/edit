//! Slice 8: Ideas and Thumbnails. Every test runs on a temporary home against an in-process mock relay: the team's
//! Convex (ideas and thumbnails, with revisions and conflicts, and the team's overlays: the REC overlay is one, as in the
//! real cloud), R2 (presigned PUT/GET), YouTube's details, the board's
//! approved titles, and OpenArt's MCP on both accounts (sessions, models, forms, uploads, a picture queued then made).
//! Claude is a stand-in `claude` (Python, written per test into its home) that speaks stream-json and calls the
//! turn's scoped MCP server (`/mcp/ideas/<token>`, `/mcp/thumbnails/<token>`) as the test's script says, logging what
//! it was asked and each tool's answer. Chrome, the Mac's Vision and OpenArt's picture host are the hooks' stand-ins,
//! except one real Chrome render when this machine has Chrome. No real relay, Claude or OpenArt is ever asked.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice
)]

mod common;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post, put};
use axum::{Json, Router};
use common::Home;
use edit_server::thumbnails::render::{self, Options};
use edit_server::thumbnails::types::Design;
use edit_server::App;
use futures_util::FutureExt;
use serde_json::{json, Value};

/// What a test waits for at most.
const PATIENCE: Duration = Duration::from_secs(60);

// ── The mock relay ──

struct Row {
    rev: i64,
    body: Value,
    created_by: Value,
    summary: Value,
    workspace: Option<String>,
    by: String,
}

#[derive(Default)]
struct World {
    base: String,
    /// Each request: its method and path.
    asked: Vec<String>,
    complete: Option<bool>,
    /// Simulate a teammate removing the first title just ahead of a tool's removal.
    race_removal: Option<String>,
    board_matches: Value,
    board_writes: Vec<(String, Value)>,
    /// The team's documents, by (table, id).
    docs: BTreeMap<(String, String), Row>,
    /// The team's overlays and pictures (`thumbnails:listAssets`), by id: their bodies.
    assets: BTreeMap<String, Value>,
    objects: HashMap<String, Vec<u8>>,
    refuse_put: Option<StatusCode>,
    refused: Vec<(String, Vec<u8>)>,
    /// OpenArt's tools as called: (route, tool, arguments).
    openart: Vec<(String, String, Value)>,
    /// Pictures handed to OpenArt, by upload.
    uploads: HashMap<String, Vec<u8>>,
    /// The shared thumbnail's review (`reviews:get`), null until it's shared.
    review: Value,
    /// OpenArt sessions opened.
    sessions: u32,
}

type Shared = Arc<StdMutex<World>>;

fn table_of(path: &str) -> (&str, &str, &'static str) {
    let (table, verb) = path.split_once(':').unwrap_or((path, ""));
    (
        table,
        verb,
        if table == "ideas" {
            "ideaId"
        } else {
            "thumbId"
        },
    )
}

/// A channel's videos, as the relay reads them from YouTube.
async fn channel_videos(State(world): State<Shared>, RawQuery(query): RawQuery) -> Response {
    world
        .lock()
        .unwrap()
        .asked
        .push(format!("channel {}", query.unwrap_or_default()));
    Json(
        json!({ "channel": { "youtubeId": "UCx", "title": "Dr Insanity" }, "videos": [
        { "id": "aaaaaaaaaaa", "title": "The Biggest One", "views": 12_300_000, "seconds": 2390 },
        { "id": "bbbbbbbbbbb", "title": "The Next One", "views": 8_000_000, "seconds": 1800 },
    ] }),
    )
    .into_response()
}

async fn convex(State(world): State<Shared>, Json(body): Json<Value>) -> Response {
    let path = body["path"].as_str().unwrap_or_default().to_owned();
    let args = body["args"].clone();
    if let Some(verb) = path.strip_prefix("reviews:") {
        return reviews(&mut world.lock().unwrap(), verb, &args);
    }
    let (table, verb, id_key) = table_of(&path);
    let id = args[id_key].as_str().unwrap_or_default().to_owned();
    let mut world = world.lock().unwrap();
    world.asked.push(format!("convex {path}"));
    let key = (table.to_owned(), id.clone());
    let value = match verb {
        "get" => world
            .docs
            .get(&key)
            .map_or(Value::Null, |row| json!({ "rev": row.rev, "body": row.body, "createdBy": row.created_by })),
        "list" => Value::Array(
            world
                .docs
                .iter()
                .filter(|((each, _), _)| each == table)
                .map(|((_, id), row)| {
                    json!({ id_key: id, "rev": row.rev, "summary": row.summary, "workspace": row.workspace,
                            "updatedAt": row.body["updatedAt"], "updatedBy": row.by, "createdBy": row.created_by })
                })
                .collect(),
        ),
        "listAssets" => Value::Array(
            world
                .assets
                .iter()
                .map(|(id, body)| json!({ "assetId": id, "body": body }))
                .collect(),
        ),
        "putAsset" => {
            let id = args["assetId"].as_str().unwrap_or_default().to_owned();
            world.assets.insert(id, args["body"].clone());
            json!({ "ok": true })
        }
        "commit" => {
            if table=="ideas" && world.race_removal.as_deref()==Some(id.as_str()) &&
                args["body"]["titles"].as_array().is_some_and(|titles|titles.len()==1) {
                let row=world.docs.get_mut(&key).unwrap();
                row.body["titles"].as_array_mut().unwrap().remove(0);
                row.rev+=1;
                world.race_removal=None;
            }
            let current = world.docs.get(&key).map_or(0, |row| row.rev);
            if args["baseRev"].as_i64().unwrap_or(-1) != current {
                return Json(json!({ "status": "error", "errorData": { "code": "conflict", "message": "changed meanwhile" } }))
                    .into_response();
            }
            world.docs.insert(
                key,
                Row {
                    rev: current + 1,
                    body: args["body"].clone(),
                    created_by: Value::Null,
                    summary: args["summary"].clone(),
                    workspace: args["workspace"].as_str().map(str::to_owned),
                    by: args["by"].as_str().unwrap_or_default().to_owned(),
                },
            );
            json!({ "rev": current + 1 })
        }
        "remove" => {
            world.docs.remove(&key);
            Value::Null
        }
        _ => {
            return Json(json!({ "status": "error", "errorMessage": format!("no {path}") })).into_response();
        }
    };
    let value = match (verb, args["withCoverage"].as_bool(), world.complete) {
        ("list", Some(true), Some(complete)) => json!({"rows":value,"complete":complete}),
        _ => value,
    };
    Json(json!({ "status": "success", "value": value })).into_response()
}

/// The review site's side of a shared thumbnail, as the relay's `reviews:*` answer: one review, `world.review`.
fn reviews(world: &mut World, verb: &str, args: &Value) -> Response {
    world.asked.push(format!("reviews:{verb} {args}"));
    let value = match verb {
        "publish" => {
            let versions = world.review["versions"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let same = versions.last().is_some_and(|one| one["key"] == args["key"]);
            if !same {
                let mut versions = versions.clone();
                versions.push(
                    json!({ "n": versions.len() + 1, "key": args["key"], "meta": args["meta"] }),
                );
                let notes = world.review["notes"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                world.review = json!({ "versions": versions, "notes": notes });
            }
            json!({ "url": "https://feedback.test/r/link", "version": world.review["versions"].as_array().unwrap().len() })
        }
        "setMeta" => {
            let at = args["version"].as_u64().unwrap() as usize - 1;
            world.review["versions"][at]["meta"] = args["meta"].clone();
            json!({ "meta": args["meta"] })
        }
        "get" => world.review.clone(),
        "reply" => json!({ "noteId": "answer" }),
        "resolve" => {
            for note in world.review["notes"].as_array_mut().unwrap() {
                if note["noteId"] == args["noteId"] {
                    note["status"] = json!("done");
                }
            }
            json!({ "status": "done" })
        }
        _ => {
            return Json(json!({ "status": "error", "errorMessage": format!("no reviews:{verb}") }))
                .into_response()
        }
    };
    Json(json!({ "status": "success", "value": value })).into_response()
}

async fn r2(
    State(world): State<Shared>,
    Path(route): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let mut world = world.lock().unwrap();
    let key = body["key"].as_str().unwrap_or_default().to_owned();
    world.asked.push(format!("r2 {route} {key}"));
    let answer = match route.as_str() {
        "url" => json!({ "url": format!("{}/r2/{key}", world.base) }),
        "head" => match world.objects.get(&key) {
            Some(bytes) => json!({ "exists": true, "size": bytes.len(), "etag": "\"e\"" }),
            None => json!({ "exists": false }),
        },
        _ => return (StatusCode::NOT_FOUND, Json(json!({ "error": "not found" }))).into_response(),
    };
    Json(answer).into_response()
}

async fn object_put(
    State(world): State<Shared>,
    Path(key): Path<String>,
    bytes: Bytes,
) -> Response {
    let mut world = world.lock().unwrap();
    if let Some(code) = world.refuse_put.take() {
        world.refused.push((key, bytes.to_vec()));
        return code.into_response();
    }
    world.objects.insert(key, bytes.to_vec());
    ([(header::ETAG, "\"e\"")], "").into_response()
}

async fn object_get(State(world): State<Shared>, Path(key): Path<String>) -> Response {
    match world.lock().unwrap().objects.get(&key).cloned() {
        Some(bytes) => bytes.into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn youtube(State(world): State<Shared>, RawQuery(query): RawQuery) -> Response {
    world
        .lock()
        .unwrap()
        .asked
        .push(format!("youtube {}", query.unwrap_or_default()));
    Json(json!({
        "title": "Officer Stops A Car And Finds Something Strange",
        "channel": "Bodycam Files",
        "views": 120_000,
        "outlier": "3.2x",
        "description": "A traffic stop on a quiet road.",
        "durationSeconds": 600,
    }))
    .into_response()
}

async fn board(
    State(world): State<Shared>,
    Path(action): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let mut world = world.lock().unwrap();
    if action == "duplicates" {
        return Json(json!({"found":world.board_matches})).into_response();
    }
    if !matches!(action.as_str(), "send" | "update") {
        return StatusCode::NOT_FOUND.into_response();
    }
    world.board_writes.push((action, body));
    Json(json!({"cardId":"kept","url":"https://trello.com/c/kept","lane":"make","list":"Make","labelled":true})).into_response()
}

async fn approved(State(world): State<Shared>) -> Response {
    world.lock().unwrap().asked.push("approved".to_owned());
    Json(json!({ "titles": [
        { "title": "Driver Lies To The Wrong Officer", "url": "https://trello.com/c/one" },
        { "title": "Cop Finds A Hidden Room In The Trunk", "url": "https://trello.com/c/two" },
    ] }))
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

// ── OpenArt's MCP, through the relay ──

fn text_result(data: &Value) -> Value {
    json!({ "content": [{ "type": "text", "text": data.to_string() }] })
}

fn models() -> Value {
    let modes = |credits: u32| {
        json!({ "image": [
            { "mode": "text2image", "totalCredits": credits, "affordable": true },
            { "mode": "image2image", "totalCredits": credits, "affordable": true },
        ] })
    };
    json!({ "models": [
        { "id": "seedream-4-pro", "displayName": "Seedream 4 Pro", "modes": modes(12) },
        { "id": "nano-banana-pro", "displayName": "Nano Banana Pro", "modes": modes(20) },
        { "id": "nano-banana-2", "displayName": "Nano Banana 2", "modes": modes(8) },
    ] })
}

async fn openart(
    State(world): State<Shared>,
    Path(route): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let mut world = world.lock().unwrap();
    let id = body["id"].clone();
    let method = body["method"].as_str().unwrap_or_default();
    match method {
        "initialize" => {
            world.sessions += 1;
            let session = format!("session-{}", world.sessions);
            let answer = json!({ "jsonrpc": "2.0", "id": id, "result": { "protocolVersion": "2025-06-18", "capabilities": {}, "serverInfo": { "name": "openart" } } });
            ([("mcp-session-id", session)], Json(answer)).into_response()
        }
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/call" => {
            let name = body["params"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let args = body["params"]["arguments"].clone();
            world
                .openart
                .push((route.clone(), name.clone(), args.clone()));
            let base = world.base.clone();
            let data = match name.as_str() {
                "openart_account_get" => {
                    json!({ "plan": "pro", "credits": if route == "mcp" { 500 } else { 100 } })
                }
                "openart_model_list" => models(),
                "openart_model_form_get" => json!({ "jsonSchema": {
                    "properties": {
                        "prompt": { "type": "string" },
                        "aspect_ratio": { "enum": ["1:1", "16:9"], "default": "16:9" },
                        "quality": { "enum": ["high", "low"], "default": "high" },
                        "visualReferences": { "type": "array", "maxItems": 6 },
                    },
                    "required": ["prompt"],
                } }),
                "openart_upload_sign" => json!({
                    "signURL": format!("{base}/openart-upload/u1"),
                    "accessURL": "https://cdn.openart.test/u1.png",
                    "uploadId": "u1",
                }),
                "openart_upload_metadata_get" => {
                    json!({ "visualReference": { "id": "vr1", "url": "https://cdn.openart.test/u1.png", "label": args["label"] } })
                }
                "openart_generate_image" => json!({ "status": "queued", "historyId": "h1" }),
                "openart_creation_get" => {
                    json!({ "status": "done", "resources": [{ "url": "https://cdn.openart.test/h1.png", "mediaType": "image" }] })
                }
                _ => json!({ "message": format!("no tool {name}") }),
            };
            Json(json!({ "jsonrpc": "2.0", "id": id, "result": text_result(&data) }))
                .into_response()
        }
        _ => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "unknown method" })),
        )
            .into_response(),
    }
}

async fn openart_first(world: State<Shared>, body: Json<Value>) -> Response {
    openart(world, Path("mcp".to_owned()), body).await
}

async fn openart_upload(
    State(world): State<Shared>,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Response {
    world.lock().unwrap().uploads.insert(id, bytes.to_vec());
    StatusCode::OK.into_response()
}

async fn mock() -> (String, Shared) {
    let world: Shared = Arc::default();
    let router = Router::new()
        .route("/v1/ideas/convex", post(convex))
        .route("/v1/ideas/youtube", get(youtube))
        .route("/v1/channels/videos", get(channel_videos))
        .route("/v1/ideas/trello/approved", get(approved))
        .route("/v1/ideas/trello/{action}", post(board))
        .route("/v1/cloud/r2/{*route}", post(r2))
        .route("/r2/{*key}", put(object_put).get(object_get))
        .route("/v1/openart/mcp", post(openart_first))
        .route("/v1/openart/{account}/mcp", post(openart))
        .route("/openart-upload/{id}", put(openart_upload))
        .fallback(any(elsewhere))
        .with_state(Arc::clone(&world));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    {
        let mut world = world.lock().unwrap();
        world.base = base.clone();
        // The team's REC overlay, as the cloud has it.
        let key = "edit/thumbnails/assets/rec.png";
        world.objects.insert(key.to_owned(), png(1832, 1015));
        world.assets.insert(
            "bodycam-rec".to_owned(),
            json!({ "key": key, "name": "Bodycam REC", "note": "A body camera's viewfinder over the whole picture.",
                    "kind": "overlay", "width": 1832, "height": 1015 }),
        );
    }
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (base, world)
}

// ── The stand-in claude ──

/// Answers `--version` and `auth status`; for its one turn, calls the tools the script names on the turn's MCP server
/// (`{{made}}` is the picture the last make_picture made), then answers with the script's words.
const MOCK: &str = r#"#!/usr/bin/env python3
import json, os, re, sys, urllib.request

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

log({"start": argv, "cwd": os.getcwd()})
session = "session-1"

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
    log({"mcp": tool, "url": config["url"], "error": bool(result.get("isError")), "text": said,
         "pictures": sum(1 for item in result.get("content", []) if item.get("type") == "image")})
    return said

def turn(message):
    text = text_of(message)
    log({"prompt": text, "system": arg("--system-prompt") or arg("--append-system-prompt") or ""})
    emit({"type": "system", "subtype": "init", "session_id": session, "model": arg("--model"), "cwd": os.getcwd(), "tools": ["Read"], "mcp_servers": [{"name": "script", "status": "connected"}]})
    script = {"calls": [], "answer": "Done."}
    if os.path.exists(SCRIPT):
        with open(SCRIPT) as f:
            script = json.load(f)
    made = ""
    for tool, arguments in script["calls"]:
        said = call(tool, json.loads(json.dumps(arguments).replace("{{made}}", made)))
        found = re.match(r"Made (\S+) ", said)
        if tool == "make_picture" and found:
            made = found.group(1)
    answer = script["answer"].replace("{{made}}", made)
    emit({"type": "assistant", "session_id": session, "parent_tool_use_id": None,
          "message": {"id": "msg_1", "role": "assistant", "model": arg("--model"), "content": [{"type": "text", "text": answer}]}})
    emit({"type": "result", "subtype": "success", "is_error": False, "duration_ms": 12, "num_turns": 1, "session_id": session,
          "total_cost_usd": 0.01, "result": answer, "usage": {"input_tokens": 10, "output_tokens": 5}})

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

/// A PNG's signature and header (what Edit reads of it): `width`×`height`.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    bytes.extend_from_slice(b"\0\0\0\0IEND");
    bytes
}

// ── Edit, served ──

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
    /// A served Edit on `home`, signed in to the mock relay at `relay`, its Claude the stand-in, Chrome, Vision and
    /// OpenArt's picture host the hooks' stand-ins.
    async fn start(home: &Home, relay: &str) -> Self {
        let server = edit_server::serve(home.config()).await.unwrap();
        let app = Arc::clone(&server.app);
        app.accounts.configure(|settings| {
            settings.url = relay.to_owned();
            settings.relay_token = Some("test-token".to_owned());
            settings.open_browser = false;
            settings.desktop_notices = false;
        });
        app.relay.set_url(relay);
        app.relay.set_unchecked_wait(Duration::from_millis(0));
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
        *edit_server::team_turn::AGAIN_MS.lock() = [10, 10];
        *app.thumbnails.openart.timing.lock() =
            (Duration::from_secs(30), Duration::from_millis(20));
        {
            let mut hooks = app.thumbnails.hooks.lock();
            hooks.draw = Some(Arc::new(|_, _: Design, _: Options| {
                async { Ok((png(1280, 720), Vec::new())) }.boxed()
            }));
            hooks.graphic = Some(Arc::new(|_, width, height| {
                async move { Ok(png(width, height)) }.boxed()
            }));
            hooks.cutout = Some(Arc::new(|_, output, _| {
                std::fs::write(output, png(1600, 900)).map_err(|error| error.to_string())?;
                Ok([0.25, 0.1, 0.75, 1.0])
            }));
            hooks.download = Some(Arc::new(|url: String| {
                async move {
                    assert!(url.starts_with("https://cdn.openart.test/"), "{url}");
                    Ok((png(1920, 1080), "image/png".to_owned()))
                }
                .boxed()
            }));
        }
        {
            let mut hooks = app.ideas.hooks.lock();
            hooks.words = Some(Arc::new(|_| {
                async {
                    let words: Vec<Value> = "The officer pulls the car over and the driver says he has nothing in the trunk"
                        .split(' ')
                        .enumerate()
                        .map(|(at, text)| json!({ "text": text, "start": at as f64 * 0.4, "end": at as f64 * 0.4 + 0.3 }))
                        .collect();
                    edit_server::transcribe::Transcript::from_json(&json!({ "model": "captions", "language": "en", "words": words }))
                        .ok_or_else(|| edit_server::ideas::youtube::NoWords {
                            message: "No captions on this one.".to_owned(),
                            turned_away: false,
                        })
                }
                .boxed()
            }));
            hooks.picture = Some(Arc::new(|_| async { Ok(png(1280, 720)) }.boxed()));
        }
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

    /// The stand-in's next turn: these tool calls, then these words.
    fn script(&self, calls: &Value, answer: &str) {
        std::fs::write(
            &self.script,
            json!({ "calls": calls, "answer": answer }).to_string(),
        )
        .unwrap();
    }

    /// The stand-in's log, one entry a line.
    fn log(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    async fn send(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> (u16, Value) {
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
        let value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        (status, value)
    }

    async fn bytes(&self, path: &str, token: bool) -> (u16, HeaderMap, Vec<u8>) {
        let mut request = self.http.get(format!("{}{path}", self.base));
        if token {
            request = request.header("x-edit-token", &self.token);
        }
        let response = request.send().await.unwrap();
        let (status, headers) = (response.status().as_u16(), response.headers().clone());
        (status, headers, response.bytes().await.unwrap().to_vec())
    }

    async fn get(&self, path: &str) -> Value {
        let (status, value) = self.send(reqwest::Method::GET, path, None).await;
        assert_eq!(status, 200, "GET {path}: {value}");
        value
    }

    async fn post(&self, path: &str, body: Value) -> Value {
        let (status, value) = self.send(reqwest::Method::POST, path, Some(body)).await;
        assert_eq!(status, 200, "POST {path}: {value}");
        value
    }

    async fn put(&self, path: &str, body: Value) -> Value {
        let (status, value) = self.send(reqwest::Method::PUT, path, Some(body)).await;
        assert_eq!(status, 200, "PUT {path}: {value}");
        value
    }

    /// `path`'s JSON once `done` holds of it.
    async fn until(&self, path: &str, done: impl Fn(&Value) -> bool) -> Value {
        let began = Instant::now();
        loop {
            let value = self.get(path).await;
            if done(&value) {
                return value;
            }
            assert!(began.elapsed() < PATIENCE, "{path} never settled: {value}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

fn ended(run: &Value) -> bool {
    matches!(run["state"].as_str(), Some("done" | "failed" | "stopped"))
}

fn calls(log: &[Value]) -> Vec<(String, bool, String)> {
    log.iter()
        .filter_map(|entry| {
            Some((
                entry["mcp"].as_str()?.to_owned(),
                entry["error"].as_bool().unwrap_or(false),
                entry["text"].as_str().unwrap_or_default().to_owned(),
            ))
        })
        .collect()
}

// ── Ideas ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_pictures_retry_with_a_fresh_url_and_identical_bytes_only_on_temporary_failures() {
    let home = Home::new();
    let (relay, world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    edit.app
        .cloud
        .set_timing(|timing| timing.retry_unit = Duration::ZERO);
    let upload = |size| {
        edit.http
            .post(format!(
                "{}/api/ideas/example/chat-images?name=one.png",
                edit.base
            ))
            .header("x-edit-token", &edit.token)
            .header("content-type", "image/png")
            .body(png(size, size))
            .send()
    };

    world.lock().unwrap().refuse_put = Some(StatusCode::SERVICE_UNAVAILABLE);
    let sent = upload(64).await.unwrap();
    assert_eq!(sent.status(), 200);
    let answer: Value = serde_json::from_slice(&sent.bytes().await.unwrap()).unwrap();
    let key = answer["image"]["key"].as_str().unwrap();
    assert!(key.starts_with("edit/ideas/example/"));
    {
        let world = world.lock().unwrap();
        assert_eq!(world.refused, [(key.to_owned(), png(64, 64))]);
        assert_eq!(world.objects.get(key), Some(&png(64, 64)));
        assert_eq!(
            world
                .asked
                .iter()
                .filter(|q| **q == format!("r2 url {key}"))
                .count(),
            2
        );
    }

    world.lock().unwrap().refuse_put = Some(StatusCode::FORBIDDEN);
    let refused = upload(65).await.unwrap();
    assert_eq!(refused.status(), 502);
    assert!(refused.text().await.unwrap().contains("403"));
    let world = world.lock().unwrap();
    assert_eq!(world.refused.len(), 2);
    assert!(!world.objects.contains_key(&world.refused[1].0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idea_is_made_from_a_link_titled_by_claude_through_its_tools_changed_and_removed() {
    if !python() {
        return;
    }
    let home = Home::new();
    let (relay, world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    assert_eq!(
        edit.get("/api/ideas/workspaces").await["workspaces"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    edit.script(
        &json!([
            ["save_titles", { "titles": [
                "Officer Finds A Hidden Room In A Stopped Car",
                "The Strangest Traffic Stop Yet",
                "Driver Hides A Room In His Car",
                "What The Officer Found Inside",
            ] }],
            ["set_main_title", { "title": "What The Officer Found Inside" }],
            ["save_thumbnail_guide", {
                "guide": "Find an image of the officer. put him at the open trunk at night with a hidden door behind the seats. add “What Was Inside?”",
                "subject_from": "find",
                "new_from_original": "the trunk at night with the hidden door open",
            }],
            ["no_such_tool", {}],
        ]),
        "Three titles, the last leading.",
    );
    let made = edit
        .post(
            "/api/ideas",
            json!({ "links": "look at https://youtu.be/abcdefghijk please" }),
        )
        .await;
    let id = made["ideas"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{made}"))
        .to_owned();
    assert_eq!(made["refused"], json!([]));
    let page = edit
        .until(&format!("/api/ideas/{id}"), |page| {
            ended(&page["idea"]["run"])
        })
        .await;
    let idea = &page["idea"];
    assert_eq!(idea["run"]["state"], "done", "{page}");
    let titles: Vec<&str> = idea["titles"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|one| one["text"].as_str())
        .collect();
    // The title longer than the board's approved ones was refused; the rest kept, the one Claude chose naming the card.
    assert_eq!(
        titles,
        [
            "The Strangest Traffic Stop Yet",
            "Driver Hides A Room In His Car",
            "What The Officer Found Inside"
        ],
        "{idea}"
    );
    assert_eq!(idea["main"], "What The Officer Found Inside", "{idea}");
    assert_eq!(
        idea["thumbnailGuide"],
        "find an image of the officer. put him at the open trunk at night with a hidden door behind the seats. add “What Was Inside?”",
        "{idea}"
    );
    assert_eq!(idea["guideBy"], "claude", "{idea}");
    assert!(
        idea["chat"]
            .as_array()
            .unwrap()
            .iter()
            .any(|turn| turn["text"] == "Three titles, the last leading."),
        "{idea}"
    );
    // Claude was asked with the case's details and the board's approved titles, and its tools answered on the run's own
    // MCP server, a tool it doesn't have refused in words.
    let log = edit.log();
    let prompt = log
        .iter()
        .find_map(|entry| entry["prompt"].as_str())
        .unwrap();
    assert!(
        prompt.contains("Officer Stops A Car And Finds Something Strange"),
        "{prompt}"
    );
    assert!(
        prompt.contains("Driver Lies To The Wrong Officer"),
        "{prompt}"
    );
    let called = calls(&log);
    assert!(
        log.iter()
            .filter_map(|entry| entry["url"].as_str())
            .all(|url| url.contains("/mcp/ideas/")),
        "{log:?}"
    );
    assert_eq!(called.len(), 4, "{called:?}");
    assert!(
        !called[0].1
            && called[0].2.contains("Saved 3 titles")
            && called[0].2.contains("44 characters"),
        "{called:?}"
    );
    assert!(!called[2].1, "{called:?}");
    assert!(
        called[3].1 && called[3].2.contains("no_such_tool"),
        "{called:?}"
    );
    // The run's token is gone with it: its MCP server says the run has ended.
    let url = log
        .iter()
        .find_map(|entry| entry["url"].as_str())
        .unwrap()
        .to_owned();
    let after: Value = edit
        .http
        .post(&url)
        .header("content-type", "application/json")
        .body(json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": "save_titles", "arguments": { "titles": ["x"] } } }).to_string())
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .map(|bytes| serde_json::from_slice::<Value>(&bytes).unwrap())
        .unwrap();
    assert_eq!(after["error"]["message"], "This run has ended.", "{after}");
    // The person's change, the list, and the idea gone.
    let changed = edit
        .put(
            &format!("/api/ideas/{id}"),
            json!({ "thumbnailGuide": "The officer at the trunk, the hidden door open." }),
        )
        .await;
    // Kept as the board writes a guide (its first letter lowercase), and now the person's.
    assert_eq!(
        changed["idea"]["thumbnailGuide"], "the officer at the trunk, the hidden door open.",
        "{changed}"
    );
    assert_eq!(changed["idea"]["guideBy"], "Edit", "{changed}");
    // A refused replacement must leave every saved title intact. The competing
    // change removes one of our two picks. Only the other counts in the report.
    let mut timing = edit.app.ideas.docs.timing();
    timing.settle_ms = 5_000;
    edit.app.ideas.docs.set_timing(timing);
    world.lock().unwrap().race_removal = Some(id.clone());
    edit.script(&json!([
        ["save_titles",{"mode":"replace","titles":["Officer Finds A Hidden Room In A Stopped Car"]}],
        ["rename_title",{"title":titles[0],"to":titles[1]}],
        ["set_main_title",{"title":"Not saved"}],
        ["save_thumbnail_guide",{
            "guide":"Find a picture of the driver. place the driver to the left of the open door.",
            "subject_from":"find","new_from_original":"open car door"
        }],
        ["remove_titles",{"titles":[titles[0],titles[1]]}],
        ["rename_title",{"title":titles[2],"to":"Inside The Hidden Room"}]
    ]),"Only the renamed title remains.");
    edit.post(&format!("/api/ideas/{id}/repackage"), json!({}))
        .await;
    let latest = edit
        .until(&format!("/api/ideas/{id}"), |page| {
            ended(&page["idea"]["run"])
        })
        .await;
    let idea = &latest["idea"];
    // Only one title remains. The repackage must report that the set is incomplete.
    assert_eq!(idea["run"]["state"], "failed", "{latest}");
    assert_eq!(
        idea["run"]["error"],
        "Claude stopped before saving 3–5 titles."
    );
    let log = calls(&edit.log());
    let later = &log[called.len()..];
    assert_eq!(later.len(), 6, "{log:?}");
    assert!(
        !later[0].1 && later[0].2.contains("Nothing saved."),
        "{later:?}"
    );
    assert!(
        later[1].1 && later[1].2.contains("already saved"),
        "{later:?}"
    );
    assert!(
        later[2].1 && later[2].2.contains("isn't saved"),
        "{later:?}"
    );
    assert!(!later[3].1 && later[3].2.contains("by hand"), "{later:?}");
    assert!(world.lock().unwrap().race_removal.is_none());
    assert_eq!(later[4].2, "Removed 1 title.", "{later:?}");
    assert!(!later[5].1, "{later:?}");
    assert_eq!(idea["titles"].as_array().unwrap().len(), 1);
    assert_eq!(idea["main"], "Inside The Hidden Room");
    assert_eq!(idea["thumbnailGuide"], changed["idea"]["thumbnailGuide"]);
    assert_eq!(idea["guideBy"], "Edit");

    let home_page = edit.get("/api/ideas").await;
    assert!(
        home_page["ideas"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == id.as_str()),
        "{home_page}"
    );
    let (status, _) = edit
        .send(reqwest::Method::DELETE, &format!("/api/ideas/{id}"), None)
        .await;
    assert_eq!(status, 204);
    let (status, gone) = edit
        .send(reqwest::Method::GET, &format!("/api/ideas/{id}"), None)
        .await;
    assert_eq!(status, 404, "{gone}");
    let asked = world.lock().unwrap().asked.clone();
    assert!(
        asked.iter().any(|one| one == "convex ideas:remove"),
        "{asked:?}"
    );
    assert!(
        asked
            .iter()
            .any(|one| one.starts_with("youtube id=abcdefghijk")),
        "{asked:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repackaging_and_sending_name_the_same_duplicate_before_an_explicit_override() {
    use edit_server::ideas::types::{fresh, Fresh};
    let home = Home::new();
    let (relay, world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    let ids = ["zyxwvutsrqp", "abcdefghijk"];
    let sources = ids
        .iter()
        .map(|id| {
            serde_json::from_value(json!({
                "kind":"youtube","url":format!("https://youtu.be/{id}"),"videoId":id
            }))
            .unwrap()
        })
        .collect();
    let idea = fresh(
        "pair".into(),
        "Edit",
        Fresh {
            workspace: "interrogation".into(),
            channel: None,
            sources,
            steer: String::new(),
            wants_summary: false,
            images: vec![],
            footage: vec![],
        },
    );
    edit.app
        .ideas
        .docs
        .create(idea, "Edit", Some(5000))
        .await
        .unwrap();
    world.lock().unwrap().board_matches = json!({
        "abcdefghijk":{"cardId":"other","name":"Second link","list":"Other"},
        "zyxwvutsrqp":{"cardId":"first","name":"First link","list":""}
    });
    let path = "/api/ideas/pair";
    edit.post(&format!("{path}/repackage"), json!({})).await;
    let found = edit.until(path, |p| ended(&p["idea"]["run"])).await;
    assert_eq!(found["idea"]["duplicate"]["cardId"], "first", "{found}");
    assert!(
        found["idea"]["chat"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["text"]
                .as_str()
                .is_some_and(|s| s.contains("First link") && s.contains("archived"))),
        "{found}"
    );
    edit.put(path,json!({"titles":[{"text":"Second Choice"},{"text":"First Choice"}],"main":"First Choice","thumbnailGuide":"Show the open door."})).await;
    let send = format!("{path}/send");
    let (status, refused) = edit
        .send(reqwest::Method::POST, &send, Some(json!({"lane":"make"})))
        .await;
    assert_eq!(status, 409, "{refused}");
    assert!(
        refused.to_string().contains("First link") && refused.to_string().contains("archived"),
        "{refused}"
    );
    assert!(world.lock().unwrap().board_writes.is_empty());
    let sent = edit.post(&send, json!({"lane":"make","anyway":true})).await;
    assert_eq!(sent["idea"]["card"]["cardId"], "kept", "{sent}");
    let (status, again) = edit
        .send(
            reqwest::Method::POST,
            &send,
            Some(json!({"lane":"make","anyway":true})),
        )
        .await;
    assert_eq!(status, 400, "{again}");
    let updated = edit.post(&format!("{path}/update-card"), json!({})).await;
    assert_eq!(updated["labelled"], true, "{updated}");
    let world = world.lock().unwrap();
    let writes = &world.board_writes;
    assert_eq!(writes.len(), 2, "{writes:?}");
    let ((first, send), (second, update)) = (&writes[0], &writes[1]);
    assert_eq!(first, "send");
    assert_eq!(second, "update");
    assert_eq!(send["lane"], "make");
    assert!(send.get("cardId").is_none());
    assert_eq!(update["cardId"], "kept");
    assert!(update.get("lane").is_none());
    assert_eq!(send["name"], "First Choice");
    assert!(send["desc"]
        .as_str()
        .unwrap()
        .starts_with("Titles:\n- First Choice\n- Second Choice\n"));
    for field in ["name", "desc", "images", "workspace"] {
        assert_eq!(send[field], update[field]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ideas_frames_forwarder_needs_no_api_token_but_its_own() {
    let home = Home::new();
    let (relay, world) = mock().await;
    world
        .lock()
        .unwrap()
        .objects
        .insert("video.mp4".to_owned(), b"the case's video".to_vec());
    let edit = Edit::start(&home, &relay).await;
    // Any other /api route still needs the token.
    let (status, _, _) = edit.bytes("/api/ideas/workspaces", false).await;
    assert_eq!(status, 403);
    // A token no grab holds: nothing there.
    let (status, _, _) = edit
        .bytes("/api/ideas/frames/0123456789abcdef/video.mp4", false)
        .await;
    assert_eq!(status, 404);
    // A grab's token: its video forwarded, no API token asked.
    edit.app.ideas.forwarding.lock().insert(
        "f00d".to_owned(),
        edit_server::ideas::frames::Forwarding {
            stream: format!("{relay}/r2/video.mp4"),
            way: edit_server::ideas::youtube::Way::Straight,
            proxy: String::new(),
        },
    );
    let (status, _, bytes) = edit.bytes("/api/ideas/frames/f00d/video.mp4", false).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    assert_eq!(bytes, b"the case's video");
    // Only reads are let in by the path.
    let refused = edit
        .http
        .post(format!("{}/api/ideas/frames/f00d/video.mp4", edit.base))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status().as_u16(), 403);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn storyboards_in_one_turn_never_reuse_a_different_videos_sheets() {
    use edit_server::ideas::{
        frames::{scan, Sheet, Video},
        youtube::Way,
    };
    let home = Home::new();
    let (relay, world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    let work = home.path().join("turn");
    let video = |id: &str| Video {
        id: id.to_owned(),
        duration: 90.,
        every: 5.,
        columns: 3,
        rows: 3,
        sheets: (0..2)
            .map(|n| Sheet {
                url: format!("{relay}/r2/{id}-{n}"),
                start: 45. * n as f64,
                tiles: 9,
            })
            .collect(),
        stream: None,
        way: Way::Straight,
        proxy: String::new(),
    };
    let (first, second) = (video("Abcdefghijk"), video("abcdefghijk"));
    for (name, bytes) in [
        ("Abcdefghijk-0", vec![1]),
        ("Abcdefghijk-1", vec![2]),
        ("abcdefghijk-0", vec![3]),
    ] {
        world.lock().unwrap().objects.insert(name.into(), bytes);
    }
    let a = scan(&edit.app, &first, &work, 0., 90.).await.unwrap();
    assert_eq!(std::fs::read(&a[0].path).unwrap(), [1]);
    assert!(scan(&edit.app, &second, &work, 0., 90.).await.is_err());
    world
        .lock()
        .unwrap()
        .objects
        .insert("abcdefghijk-1".into(), vec![4]);
    let b = scan(&edit.app, &second, &work, 0., 90.).await.unwrap();
    assert_ne!(a[1].path, b[1].path);
    assert_eq!(std::fs::read(&b[0].path).unwrap(), [3]);
    assert_eq!(std::fs::read(&b[1].path).unwrap(), [4]);
    world.lock().unwrap().objects.clear();
    let again = scan(&edit.app, &first, &work, 45., 90.).await.unwrap();
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].path, a[1].path);
    assert_eq!(std::fs::read(&again[0].path).unwrap(), [2]);
}

// ── Thumbnails ──

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cached_ideas_and_thumbnails_use_the_account_not_the_name_in_the_body() {
    use edit_server::{ideas::types as ideas, thumbnails::types as thumbs};
    let home = Home::new();
    let (relay, world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    let app = &edit.app;
    for (id, sub) in [("mine", "person-test"), ("peer", "another-person")] {
        let idea = ideas::fresh(
            id.into(),
            "Test Person",
            ideas::Fresh {
                workspace: "bodycam".into(),
                channel: Some("ted".into()),
                sources: vec![],
                steer: String::new(),
                wants_summary: false,
                images: vec![],
                footage: vec![],
            },
        );
        let mut thumbnail = thumbs::fresh(id, "Test Person", "Title", "Brief");
        thumbnail.channel = Some("ted".into());
        for (table, body) in [("ideas", json!(idea)), ("thumbnails", json!(thumbnail))] {
            world.lock().unwrap().docs.insert(
                (table.into(), id.into()),
                Row {
                    rev: 1,
                    body,
                    summary: json!({"channel": "ted"}),
                    workspace: Some("bodycam".into()),
                    by: "Test Person".into(),
                    created_by: json!({"sub": sub, "name": "Test Person"}),
                },
            );
        }
        assert!(app.ideas.docs.get(id).await.unwrap().is_some());
        assert!(app.thumbnails.docs.get(id).await.unwrap().is_some());
    }
    assert_eq!(app.ideas.docs.list().await.unwrap().len(), 2);
    assert_eq!(app.thumbnails.docs.list().await.unwrap().len(), 2);
    for (limit, only_ideas) in [("own.ted.idea", true), ("own.ted.thumbnail", false)] {
        app.accounts
            .signed_in_for_tests(&["use", "channel.ted.label", limit], false);
        assert!(app.ideas.docs.get("mine").await.unwrap().is_some());
        assert!(app.thumbnails.docs.get("mine").await.unwrap().is_some());
        assert_eq!(
            app.ideas.docs.get("peer").await.unwrap().is_none(),
            only_ideas
        );
        assert_eq!(
            app.thumbnails.docs.get("peer").await.unwrap().is_none(),
            !only_ideas
        );
        assert_eq!(
            app.ideas.docs.list().await.unwrap().len(),
            if only_ideas { 1 } else { 2 }
        );
        assert_eq!(
            app.thumbnails.docs.list().await.unwrap().len(),
            if only_ideas { 2 } else { 1 }
        );
    }
    assert!(app
        .thumbnails
        .docs
        .change("peer", "Test Person", Arc::new(|_| Ok(true)), None)
        .await
        .is_err());
}

#[tokio::test]
async fn workspace_permissions_follow_cached_documents_when_the_account_changes() {
    use edit_server::{ideas::types as ideas, thumbnails::types as thumbs};
    let home = Home::new();
    let (relay, world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    let app = &edit.app;
    let id = "cached";
    let idea = ideas::fresh(
        id.into(),
        "Test Person",
        ideas::Fresh {
            workspace: "bodycam".into(),
            channel: None,
            sources: vec![],
            steer: String::new(),
            wants_summary: false,
            images: vec![],
            footage: vec![],
        },
    );
    let mut thumb = thumbs::fresh(id, "Test Person", "Title", "Brief");
    thumb.workspace = Some("bodycam".into());
    for (kind, body) in [("ideas", json!(idea)), ("thumbnails", json!(thumb))] {
        world.lock().unwrap().docs.insert(
            (kind.into(), id.into()),
            Row {
                rev: 1,
                body,
                summary: json!({}),
                workspace: Some("bodycam".into()),
                by: "Test Person".into(),
                created_by: json!({"sub":"person-test"}),
            },
        );
    }
    for (permission, visible) in [
        ("ideas.bodycam", true),
        ("ideas.interrogation", false),
        ("channel.ted.label", false),
        ("ideas.bodycam", true),
    ] {
        app.accounts
            .signed_in_for_tests(&["use", permission], false);
        assert_eq!(app.ideas.docs.get(id).await.unwrap().is_some(), visible);
        assert_eq!(
            app.thumbnails.docs.get(id).await.unwrap().is_some(),
            visible
        );
        assert_eq!(
            app.ideas.docs.list().await.unwrap().len(),
            usize::from(visible)
        );
        assert_eq!(
            app.thumbnails.docs.list().await.unwrap().len(),
            usize::from(visible)
        );
        if !visible {
            assert!(app
                .ideas
                .docs
                .change(id, "Test Person", Arc::new(|_| Ok(true)), None)
                .await
                .is_err());
            assert!(app
                .thumbnails
                .docs
                .change(id, "Test Person", Arc::new(|_| Ok(true)), None)
                .await
                .is_err());
            for kind in ["ideas", "thumbnails"] {
                assert_eq!(edit.bytes(&format!("/api/{kind}/{id}"), true).await.0, 404);
            }
        }
    }
    let refused = app
        .thumbnails
        .docs
        .change(
            id,
            "Test Person",
            Arc::new(|doc| {
                doc.workspace = Some("interrogation".into());
                Ok(true)
            }),
            None,
        )
        .await;
    assert!(refused.is_err());
    assert_eq!(
        app.thumbnails
            .docs
            .get(id)
            .await
            .unwrap()
            .unwrap()
            .0
            .workspace
            .as_deref(),
        Some("bodycam")
    );
}

#[tokio::test]
async fn only_a_complete_list_can_forget_a_saved_document() {
    use edit_server::{team_docs::Timing, thumbnails::types as thumbs};
    let home = Home::new();
    let (relay, world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    let docs = &edit.app.thumbnails.docs;
    docs.set_timing(Timing {
        fresh_ms: 0,
        peek_ms: 5000,
        ..Timing::default()
    });
    let id = "saved";
    let thumb = thumbs::fresh(id, "Test Person", "Title", "Brief");
    world.lock().unwrap().docs.insert(
        ("thumbnails".into(), id.into()),
        Row {
            rev: 1,
            body: json!(thumb),
            summary: json!({}),
            workspace: None,
            by: "Test Person".into(),
            created_by: json!({"sub":"person-test"}),
        },
    );
    assert!(docs.get(id).await.unwrap().is_some());
    assert_eq!(docs.list().await.unwrap().len(), 1);
    let saved = home.path().join("team-docs/thumbnails/saved.json");
    assert!(saved.is_file());
    world.lock().unwrap().docs.clear();
    for complete in [None, Some(false), Some(true)] {
        world.lock().unwrap().complete = complete;
        // Be past the previous refresh even on a millisecond clock.
        tokio::time::sleep(Duration::from_millis(2)).await;
        let rows = docs.list().await.unwrap();
        let expected = complete != Some(true);
        assert_eq!(!rows.is_empty(), expected, "{complete:?}");
        assert_eq!(saved.is_file(), expected, "{complete:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thumbnails_are_made_listed_changed_commented_and_removed() {
    let home = Home::new();
    let (relay, world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    let first = edit.post("/api/thumbnails", json!({})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let second = edit
        .post(
            "/api/thumbnails",
            json!({ "brief": "  the house at night  " }),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Both made, and both up in the cloud: a change answers at once with the rev it has (team_docs.rs `settle_ms`
    // is 0), so one made a moment before can still be at rev 0 on a slow machine.
    let list = edit
        .until("/api/thumbnails", |list| {
            list["thumbnails"].as_array().is_some_and(|rows| {
                rows.len() == 2
                    && rows
                        .iter()
                        .all(|row| row["rev"].as_i64().is_some_and(|rev| rev >= 1))
            })
        })
        .await;
    let titles: Vec<&str> = list["thumbnails"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["summary"]["title"].as_str())
        .collect();
    assert!(
        titles.contains(&"Thumbnail 1") && titles.contains(&"Thumbnail 2"),
        "{list}"
    );
    let page = edit.get(&format!("/api/thumbnails/{second}")).await;
    assert_eq!(page["thumb"]["brief"], "the house at night");
    assert_eq!(page["thumb"]["workspace"], "interrogation");
    assert_eq!(page["thumb"]["run"], Value::Null);
    // The person's words: title and brief; the layout isn't theirs.
    let changed = edit
        .put(
            &format!("/api/thumbnails/{first}"),
            json!({ "title": "The Hidden Room", "design": { "layers": [1] } }),
        )
        .await;
    assert_eq!(changed["thumb"]["title"], "The Hidden Room");
    assert_eq!(changed["thumb"]["design"]["layers"], json!([]));
    assert!(changed["rev"].as_i64().unwrap() >= 1);
    // A picture of theirs, read back as it was given.
    let picture = png(1600, 900);
    let added: Value = edit
        .http
        .post(format!(
            "{}/api/thumbnails/{first}/images?name=my%20house.png",
            edit.base
        ))
        .header("x-edit-token", &edit.token)
        .header("content-type", "image/png")
        .body(picture.clone())
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .map(|bytes| serde_json::from_slice::<Value>(&bytes).unwrap())
        .unwrap();
    let image = added["image"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{added}"))
        .to_owned();
    assert_eq!(added["image"]["name"], "my house");
    assert_eq!(added["image"]["width"], 1600);
    let (status, _, bytes) = edit
        .bytes(&format!("/api/thumbnails/{first}/images/{image}"), true)
        .await;
    assert_eq!((status, bytes), (200, picture));
    // The same as small as a chat shows it: far fewer bytes, 192 px high.
    for (format, mime) in [("rgb24", "image/jpeg"), ("rgba", "image/png")] {
        let photo = std::process::Command::new("ffmpeg")
        .args(format!("-loglevel error -f lavfi -i testsrc2=s=1600x900 -frames:v 1 -pix_fmt {format} -c:v png -f image2pipe -").split(' '))
        .output()
        .unwrap()
        .stdout;
        let added: Value = edit
            .http
            .post(format!("{}/api/thumbnails/{first}/images", edit.base))
            .header("x-edit-token", &edit.token)
            .header("content-type", "image/png")
            .body(photo.clone())
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .map(|bytes| serde_json::from_slice::<Value>(&bytes).unwrap())
            .unwrap();
        let small = format!(
            "/api/thumbnails/{first}/images/{}?small",
            added["image"]["id"].as_str().unwrap()
        );
        let original = added["image"]["key"].as_str().unwrap();
        let cache =
            edit_server::thumbnails::assets::cache_path(&edit.app.store.cache_dir(), original);
        let mut preview = None;
        for _ in 0..2 {
            let (status, headers, bytes) = edit.bytes(&small, true).await;
            assert_eq!(
                (status, &headers["content-type"]),
                (200, &mime.parse().unwrap())
            );
            if format == "rgba" {
                assert_eq!(bytes[25], 6, "alpha channel");
                assert!(bytes.len() < photo.len());
            } else {
                assert!(bytes.len() * 4 < photo.len(), "{} bytes", bytes.len());
            }
            assert_eq!(
                edit_server::thumbnails::size::size_of(&bytes),
                Some((342, 192))
            );
            if let Some(kept) = &preview {
                assert_eq!(kept, &bytes);
            }
            preview = Some(bytes);
        }
        // Evicting the large original mustn't force a download for a cached tile.
        std::fs::remove_file(&cache).unwrap();
        let reads = || {
            world
                .lock()
                .unwrap()
                .asked
                .iter()
                .filter(|s| s.starts_with("r2 ") && s.contains(original))
                .count()
        };
        let before = reads();
        let (status, headers, bytes) = edit.bytes(&small, true).await;
        assert_eq!(&headers["content-type"], mime);
        assert_eq!(status, 200);
        assert_eq!(Some(bytes), preview);
        assert_eq!(reads(), before);
        assert!(!cache.exists());
        let (status, _, full) = edit.bytes(small.trim_end_matches("?small"), true).await;
        assert_eq!((status, full), (200, photo));
        assert!(cache.is_file());
        assert!(reads() > before);
    }
    let refused = edit
        .http
        .post(format!("{}/api/thumbnails/{first}/images", edit.base))
        .header("x-edit-token", &edit.token)
        .header("content-type", "image/gif")
        .body(vec![1, 2, 3])
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status().as_u16(), 400);
    let (status, _, _) = edit
        .bytes(&format!("/api/thumbnails/{first}/files/secret.png"), true)
        .await;
    assert_eq!(status, 404);
    // Comments: pinned, moved, worded, refused when empty, removed.
    let pinned = edit
        .post(
            &format!("/api/thumbnails/{first}/comments"),
            json!({ "x": 2000, "y": "100", "text": "brighter here" }),
        )
        .await;
    let comment = &pinned["thumb"]["comments"][0];
    assert_eq!(
        (
            comment["n"].clone(),
            comment["x"].clone(),
            comment["y"].clone()
        ),
        (json!(1), json!(1280), json!(100)),
        "{pinned}"
    );
    let comment_id = comment["id"].as_str().unwrap().to_owned();
    let (status, said) = edit
        .send(
            reqwest::Method::POST,
            &format!("/api/thumbnails/{first}/comments"),
            Some(json!({ "x": 1, "y": 1, "text": "  " })),
        )
        .await;
    assert_eq!(
        (status, said["error"].as_str()),
        (400, Some("Write the comment."))
    );
    let moved = edit
        .put(
            &format!("/api/thumbnails/{first}/comments/{comment_id}"),
            json!({ "x": 640, "text": "much brighter" }),
        )
        .await;
    assert_eq!(moved["thumb"]["comments"][0]["x"], 640);
    assert_eq!(moved["thumb"]["comments"][0]["text"], "much brighter");
    let (status, removed) = edit
        .send(
            reqwest::Method::DELETE,
            &format!("/api/thumbnails/{first}/comments/{comment_id}"),
            None,
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(removed["thumb"]["comments"], json!([]));
    // Versions it doesn't have, said plainly.
    let (status, said) = edit
        .send(
            reqwest::Method::POST,
            &format!("/api/thumbnails/{first}/versions/final"),
            Some(json!({ "version": "V3" })),
        )
        .await;
    assert_eq!(
        (status, said["error"].as_str()),
        (400, Some("No version V3 to take as final."))
    );
    let (status, said) = edit
        .send(
            reqwest::Method::POST,
            &format!("/api/thumbnails/{first}/versions/switch"),
            Some(json!({})),
        )
        .await;
    assert_eq!(
        (status, said["error"].as_str()),
        (400, Some("No version undefined to show."))
    );
    // Nothing on it yet: nothing to draw; a chat with no words refused.
    let (status, _, _) = edit
        .bytes(&format!("/api/thumbnails/{second}/render"), true)
        .await;
    assert_eq!(status, 404);
    let (status, said) = edit
        .send(
            reqwest::Method::POST,
            &format!("/api/thumbnails/{first}/chat"),
            Some(json!({ "text": " " })),
        )
        .await;
    assert_eq!(
        (status, said["error"].as_str()),
        (400, Some("Write what you'd like."))
    );
    assert_eq!(
        edit.post(&format!("/api/thumbnails/{first}/stop"), json!({}))
            .await["stopped"],
        false
    );
    // Removed: gone from the list and the cloud.
    let (status, _) = edit
        .send(
            reqwest::Method::DELETE,
            &format!("/api/thumbnails/{first}"),
            None,
        )
        .await;
    assert_eq!(status, 204);
    let (status, said) = edit
        .send(
            reqwest::Method::GET,
            &format!("/api/thumbnails/{first}"),
            None,
        )
        .await;
    assert_eq!(
        (status, said["error"].as_str()),
        (404, Some("This thumbnail was deleted."))
    );
    assert!(!world
        .lock()
        .unwrap()
        .docs
        .contains_key(&("thumbnails".to_owned(), first)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shared_thumbnails_review_comes_back_as_comments_claude_answers() {
    let home = Home::new();
    let (relay, world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    // Another layout is another picture.
    edit.app.thumbnails.hooks.lock().draw = Some(Arc::new(|_, design: Design, _: Options| {
        async move {
            let mut bytes = png(1280, 720);
            bytes.extend(serde_json::to_vec(&design).unwrap());
            Ok((bytes, Vec::new()))
        }
        .boxed()
    }));
    let id = edit
        .post("/api/thumbnails", json!({ "title": "Room" }))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let share = format!("/api/thumbnails/{id}/share");
    let page = format!("/api/thumbnails/{id}");
    let (status, _) = edit
        .send(reqwest::Method::POST, &share, Some(json!({})))
        .await;
    assert_eq!(status, 404, "nothing on it to share");
    edit.app
        .thumbnails
        .docs
        .change(
            &id,
            "me",
            Arc::new(|thumb| {
                thumb.design.layers =
                    vec![json!({ "id": "l", "kind": "text", "text": "ROOM", "x": 640, "y": 360 })];
                Ok(true)
            }),
            None,
        )
        .await
        .unwrap();
    let shared = edit.post(&share, json!({})).await;
    assert_eq!(shared["url"], "https://feedback.test/r/link");
    {
        let mut world = world.lock().unwrap();
        let key = world.review["versions"][0]["key"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            key.starts_with(&format!("edit/thumbnails/{id}/review/")),
            "{key}"
        );
        assert!(world.objects.contains_key(&key));
        world.review["notes"] = json!([{ "noteId": "n1", "version": 1, "parentId": null, "text": "Bigger words", "author": "Wes", "fromApp": false,
            "status": "open", "createdAt": 5, "marks": [{ "shape": "circle", "color": "yellow", "x": 0.25, "y": 0.25, "w": 0.5, "h": 0.5 }] }]);
    }
    // Before Claude's turn, what they said comes in: it answers one, and settles it.
    edit.script(
        &json!([
            ["comments", {}],
            ["change_layers", { "changes": [{ "id": "l", "size": 200 }] }],
            ["reply_to_comment", { "comment": "#1", "text": "As big as fits, see /home/me/x.png" }],
            ["settle_comment", { "comment": "#1", "note": "Bigger words" }],
        ]),
        "Done.",
    );
    edit.post(
        &format!("{page}/chat"),
        json!({ "text": "do the comments" }),
    )
    .await;
    let done = edit.until(&page, |page| ended(&page["thumb"]["run"])).await;
    let comments = &done["thumb"]["comments"];
    assert_eq!(comments.as_array().unwrap().len(), 1, "{comments}");
    assert_eq!(comments[0]["by"], "Wes");
    assert_eq!(
        (&comments[0]["x"], &comments[0]["y"]),
        (&json!(640), &json!(360))
    );
    assert_eq!(comments[0]["settled"]["note"], "Bigger words");
    let said = calls(&edit.log());
    assert!(
        said.iter()
            .any(|(tool, _, text)| tool == "comments" && text.contains("drew a yellow circle")),
        "{said:?}"
    );
    let asked = |what: &str| {
        world
            .lock()
            .unwrap()
            .asked
            .iter()
            .filter(|one| one.starts_with(what))
            .cloned()
            .collect::<Vec<_>>()
    };
    let replies = asked("reviews:reply");
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert!(replies[0].contains("[path removed]"), "{replies:?}");
    // Not done there until the link is updated to show it.
    assert!(asked("reviews:resolve").is_empty());
    assert_eq!(
        done["thumb"]["review"]["pictures"][0]["design"]["layers"][0]["text"],
        "ROOM"
    );
    edit.post(&share, json!({})).await;
    let now = edit.get(&page).await;
    assert_eq!(
        now["thumb"]["review"]["pictures"][0]["design"],
        now["thumb"]["design"]
    );
    let began = Instant::now();
    while asked("reviews:resolve").is_empty() {
        assert!(began.elapsed() < PATIENCE, "never marked done");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(asked("reviews:resolve")[0].contains("Bigger words"));

    // A version added, then one removed: the link shows just what the thumbnail has.
    let change = |make: bool| {
        edit.app.thumbnails.docs.change(
            &id,
            "me",
            Arc::new(move |thumb| {
                if make {
                    edit_server::thumbnails::design::make_version(thumb, "me");
                } else {
                    edit_server::thumbnails::design::remove_version(thumb, "V1").unwrap();
                }
                Ok(true)
            }),
            None,
        )
    };
    let shown = || {
        let world = world.lock().unwrap();
        let last = world.review["versions"].as_array().unwrap().last().unwrap();
        last["meta"]["pictures"].clone()
    };
    assert_eq!(shown(), json!([{ "name": "", "n": 2, "was": [1, 2] }]));
    change(true).await.unwrap();
    edit.post(&share, json!({})).await;
    assert_eq!(
        shown(),
        json!([{ "name": "V1", "n": 2, "was": [1, 2] }, { "name": "V2", "n": 3, "was": [3] }])
    );
    let published = asked("reviews:publish").len();
    change(false).await.unwrap();
    edit.post(&share, json!({})).await;
    assert_eq!(shown(), json!([{ "name": "", "n": 3, "was": [3] }]));
    assert_eq!(asked("reviews:publish").len(), published, "no new picture");
}

/// Dec 22: a note linked a channel and two videos for reference, and Claude "couldn't open the reference thumbnails".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_thumbnails_claude_sees_the_channel_and_the_videos_a_message_links() {
    if !python() {
        return;
    }
    let home = Home::new();
    let (relay, world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    // A picture that really draws, and a video's card.
    let (picture, _) = edit_engine::render::encode_for_agent(&edit_engine::render::RgbaImage {
        width: 1280,
        height: 720,
        pixels: [200, 40, 40, 255].repeat(1280 * 720),
    })
    .unwrap();
    edit.app.ideas.hooks.lock().picture = Some(Arc::new(move |url: String| {
        let picture = picture.clone();
        async move {
            Ok(if url.contains("/oembed?") {
                json!({ "title": "He Thought He Got Away", "author_name": "Dr Insanity" })
                    .to_string()
                    .into_bytes()
            } else if url.ends_with("/maxresdefault.jpg") {
                // Not every video has one this large.
                Vec::new()
            } else {
                picture
            })
        }
        .boxed()
    }));
    let id = edit
        .post("/api/thumbnails", json!({ "title": "The Hidden Room" }))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let channel = "https://www.youtube.com/@DrInsanityCrime/videos";
    edit.script(
        &json!([
            ["channel_videos", { "channel": channel }],
            ["read_youtube", { "url": channel }],
            ["read_youtube", { "url": "https://www.youtube.com/watch?v=oUhQqS62A9w&t=1s", "words": false }],
            ["read_page", { "url": "youtu.be/oUhQqS62A9w", "words": false }],
            ["grab_frames", { "video": "https://youtu.be/oUhQqS62A9w", "thumbnail": true }],
            ["channel_videos", {}],
        ]),
        "Matched to them.",
    );
    edit.post(
        &format!("/api/thumbnails/{id}/chat"),
        json!({ "text": format!("Take a look at these for reference: {channel}") }),
    )
    .await;
    let page = edit
        .until(&format!("/api/thumbnails/{id}"), |page| {
            ended(&page["thumb"]["run"])
        })
        .await;
    let log = edit.log();
    let called = calls(&log);
    assert_eq!(called.len(), 6, "{page}\n{called:#?}");
    let pictures: Vec<i64> = log
        .iter()
        .filter_map(|entry| entry["pictures"].as_i64())
        .collect();
    for (_, failed, text) in &called[..2] {
        assert!(!failed && text.contains("Dr Insanity's most viewed videos."));
        assert!(text.contains("numbered as here (1 to 2)"), "{text}");
        assert!(text
            .contains("1. \"The Biggest One\" (12.3M views · 39:50) https://youtu.be/aaaaaaaaaaa"));
    }
    for (_, failed, text) in &called[2..4] {
        assert!(
            !failed && text.contains("He Thought He Got Away · Dr Insanity"),
            "{text}"
        );
        assert!(text.contains("(1280×720)"), "{text}");
    }
    assert!(
        !called[4].1 && called[4].2.contains("the video's thumbnail (1280×720)"),
        "{called:#?}"
    );
    // A thumbnail of no channel has none of its own to list.
    assert!(
        called[5].1 && called[5].2.starts_with("Name the channel"),
        "{called:#?}"
    );
    assert_eq!(pictures, [1, 1, 1, 1, 0, 0]);
    assert_eq!(
        page["thumb"]["images"][0]["name"],
        "YouTube thumbnail of oUhQqS62A9w"
    );
    let system = log
        .iter()
        .find_map(|entry| entry["system"].as_str())
        .unwrap();
    assert!(system.contains(edit_server::web_tools::LINKS));
    let asked = world.lock().unwrap().asked.clone();
    assert!(
        asked
            .iter()
            .any(|one| one.starts_with("channel ") && one.contains("DrInsanityCrime")),
        "{asked:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_makes_a_thumbnail_with_openart_through_the_relay_and_lays_it_out() {
    if !python() {
        return;
    }
    let home = Home::new();
    let (relay, world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    // The team's credits, all accounts together, and what a picture costs on the house's model.
    let state = edit.get("/api/thumbnails/openart").await;
    assert_eq!(
        state,
        json!({ "credits": 600.0, "picture": { "model": "Nano Banana Pro", "credits": 20.0 } })
    );
    let id = edit
        .post("/api/thumbnails", json!({ "title": "The Hidden Room" }))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let layer = json!({ "id": "base", "kind": "image", "source": "{{made}}", "x": 0, "y": 0, "width": 1280, "height": 720, "fit": "cover" });
    edit.script(
        &json!([
            ["openart_models", {}],
            ["make_picture", { "prompt": "A police officer at an open car trunk at night, looking at us", "name": "the base" }],
            ["set_layers", { "layers": [layer] }],
            ["change_layers", { "add": [{ "id": "words", "kind": "text", "text": "HIDDEN ROOM", "x": 640, "y": 600, "color": "#ffffff" }] }],
            ["undo", {}],
            ["look", { "grid": true }],
            ["new_version", {}],
            ["take_final", { "version": "V1" }],
            ["make_picture", { "prompt": "Clean the base of every overlay", "references": ["{{made}}"] }],
            ["cut_out", { "image": "{{made}}", "point": [0.5, 0.3] }],
            ["make_graphic", { "name": "red stamp", "code": "<div style='color:red'>CASE</div>", "width": 300, "height": 120 }],
            ["compare", { "pictures": ["V1", "V2"], "area": { "x": 100, "y": 100, "width": 400, "height": 300 } }],
            ["comments", {}],
            ["picture_prompt", { "image": "{{made}}" }],
            ["rename", { "title": "The Room Behind The Trunk" }],
            ["remove_version", { "version": "V9" }],
        ]),
        "Made it, with a second version. ![the base]({{made}})",
    );
    edit.post(
        &format!("/api/thumbnails/{id}/chat"),
        json!({ "text": "Make the thumbnail" }),
    )
    .await;
    let page = edit
        .until(&format!("/api/thumbnails/{id}"), |page| {
            ended(&page["thumb"]["run"])
        })
        .await;
    let thumb = &page["thumb"];
    let log = edit.log();
    let called = calls(&log);
    assert_eq!(thumb["run"]["state"], "done", "{page}\n{called:#?}");
    for (name, failed, text) in &called {
        assert_eq!(*failed, name == "remove_version", "{name}: {text}");
    }
    let said = |name: &str| {
        called
            .iter()
            .find(|(each, _, _)| each == name)
            .map(|(_, _, text)| text.clone())
            .unwrap()
    };
    assert!(said("openart_models").contains("nano-banana-pro: Nano Banana Pro, 20 credits, edits pictures (default for a new or complex picture)"), "{}", said("openart_models"));
    assert!(
        said("make_picture").starts_with("Made "),
        "{}",
        said("make_picture")
    );
    assert!(
        said("set_layers").starts_with("Laid out:"),
        "{}",
        said("set_layers")
    );
    assert!(said("undo").starts_with("Undid: "), "{}", said("undo"));
    assert!(
        said("cut_out").contains("the subject spans 0.25, 0.10, 0.75, 1.00"),
        "{}",
        said("cut_out")
    );
    assert!(
        said("picture_prompt").contains("Clean the base of every overlay"),
        "{}",
        said("picture_prompt")
    );
    assert_eq!(said("rename"), "Named “The Room Behind The Trunk”.");
    assert!(
        said("remove_version").starts_with("There's no version V9"),
        "{}",
        said("remove_version")
    );
    // What it made is the thumbnail's: OpenArt's pictures with their prompts, the cut-out, the graphic, two versions.
    assert_eq!(thumb["title"], "The Room Behind The Trunk");
    let images = thumb["images"].as_array().unwrap();
    let from: Vec<&str> = images
        .iter()
        .filter_map(|one| one["from"].as_str())
        .collect();
    assert_eq!(
        from.iter().filter(|one| **one == "openart").count(),
        2,
        "{from:?}"
    );
    assert!(
        from.contains(&"cutout") && from.contains(&"graphic"),
        "{from:?}"
    );
    let base = images.iter().find(|one| one["from"] == "openart").unwrap();
    assert_eq!(base["request"], "Make the thumbnail");
    assert_eq!(base["model"], "nano-banana-pro");
    assert_eq!(base["account"], "mamagi-openart-1");
    assert_eq!(
        (base["width"].clone(), base["height"].clone()),
        (json!(1920), json!(1080))
    );
    let touched = images
        .iter()
        .filter(|one| one["from"] == "openart")
        .nth(1)
        .unwrap();
    assert_eq!(
        touched["model"], "nano-banana-2",
        "a touch-up of a picture given is Nano Banana 2's"
    );
    assert_eq!(
        thumb["versions"].as_array().map(Vec::len),
        Some(2),
        "{thumb}"
    );
    assert_eq!(thumb["finalVersion"], thumb["versions"][0]["id"]);
    // Its answer's picture placed for the page, the turn's ending in the chat.
    let last = thumb["chat"].as_array().unwrap().last().unwrap();
    assert_eq!(last["role"], "claude");
    assert!(
        last["text"]
            .as_str()
            .unwrap()
            .contains(&format!("/api/thumbnails/{id}/images/")),
        "{last}"
    );
    // The prompt Claude was asked with, and its tools on this turn's own MCP server.
    let prompt = log
        .iter()
        .find_map(|entry| entry["prompt"].as_str())
        .unwrap();
    assert!(
        prompt.contains("# The person asks\nMake the thumbnail"),
        "{prompt}"
    );
    assert!(prompt.contains("asset:bodycam-rec"), "{prompt}");
    assert!(log
        .iter()
        .filter_map(|entry| entry["url"].as_str())
        .all(|url| url.contains("/mcp/thumbnails/")));
    // OpenArt, through the relay: a session, the form, the reference handed over, the picture asked once and read back.
    {
        let world = world.lock().unwrap();
        let tools: Vec<&str> = world
            .openart
            .iter()
            .map(|(_, tool, _)| tool.as_str())
            .collect();
        for wanted in [
            "openart_account_get",
            "openart_model_list",
            "openart_model_form_get",
            "openart_upload_sign",
            "openart_upload_metadata_get",
            "openart_generate_image",
            "openart_creation_get",
        ] {
            assert!(tools.contains(&wanted), "{wanted}: {tools:?}");
        }
        assert_eq!(
            tools
                .iter()
                .filter(|one| **one == "openart_generate_image")
                .count(),
            2
        );
        let asked = world
            .openart
            .iter()
            .find(|(_, tool, _)| tool == "openart_generate_image")
            .unwrap();
        assert_eq!(asked.2["params"]["aspect_ratio"], "16:9");
        // An option Claude didn't choose is left to OpenArt's own default.
        assert!(asked.2["params"].get("quality").is_none(), "{asked:?}");
        assert_eq!(
            world.uploads.get("u1").map(Vec::len),
            Some(png(1920, 1080).len())
        );
        assert!(
            world
                .objects
                .keys()
                .any(|key| key.starts_with(&format!("edit/thumbnails/{id}/"))),
            "{:?}",
            world.objects.keys()
        );
    }
    // Its drawing, kept: read back from the cloud.
    let (status, headers, bytes) = edit
        .bytes(&format!("/api/thumbnails/{id}/render"), true)
        .await;
    assert_eq!(status, 200);
    assert_eq!(headers.get("content-type").unwrap(), "image/png");
    assert!(bytes.starts_with(&[0x89, b'P', b'N', b'G']));
}

/// Sphe, Dec 30: "it will be able to know, 'Oh these are the changes made. Let me remember this for the future.'"
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_a_person_moves_by_hand_is_told_to_claude_and_stays_where_they_put_it() {
    if !python() {
        return;
    }
    let home = Home::new();
    let (relay, _world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    let id = edit
        .post("/api/thumbnails", json!({ "title": "Moved By Hand" }))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let page = format!("/api/thumbnails/{id}");
    let words = |id: &str, text: &str, y: i32| json!({ "id": id, "kind": "text", "text": text, "x": 300, "y": y, "size": 60, "color": "#ffffff" });
    let turn = |calls: Value, text: &'static str| {
        let (edit, page) = (&edit, &page);
        async move {
            edit.script(&calls, "Done.");
            let from = edit.log().len();
            edit.post(&format!("{page}/chat"), json!({ "text": text }))
                .await;
            let thumb = edit
                .until(page, |now| {
                    ended(&now["thumb"]["run"])
                        && now["thumb"]["chat"]
                            .as_array()
                            .unwrap()
                            .last()
                            .is_some_and(|one| one["role"] == "claude")
                })
                .await["thumb"]
                .clone();
            let log = edit.log()[from..].to_vec();
            let prompt = log
                .iter()
                .find_map(|entry| entry["prompt"].as_str())
                .unwrap()
                .to_owned();
            (thumb, prompt, self::calls(&log))
        }
    };
    let (_, prompt, _) = turn(
        json!([["set_layers", { "layers": [words("top", "moments", 150), words("big", "before", 220)] }]]),
        "Lay it out",
    )
    .await;
    assert!(!prompt.contains("changed by hand"), "{prompt}");

    // Moved twice, then a change that isn't one: Claude hears where it was and where it ended up, once.
    for x in [340, 380] {
        edit.put(
            &format!("{page}/layers"),
            json!({ "changes": [{ "id": "top", "x": x }], "places": { "top": "centred on “before”" } }),
        )
        .await;
    }
    let moved = edit
        .put(
            &format!("{page}/layers"),
            json!({ "changes": [{ "id": "big", "text": "after" }], "places": { "top": "centred on “after”" } }),
        )
        .await;
    assert_eq!(moved["thumb"]["design"]["layers"][0]["x"], 380);
    assert_eq!(moved["thumb"]["design"]["layers"][1]["text"], "after");
    let (status, _) = edit
        .send(
            reqwest::Method::PUT,
            &format!("{page}/layers"),
            Some(json!({ "add": [{ "id": "new", "kind": "image", "source": "nowhere", "x": 0, "y": 0, "width": 9, "height": 9 }] })),
        )
        .await;
    assert_ne!(status, 200, "a picture that isn't the thumbnail's");

    // While Claude works on the next message, the big caption is moved too (as its first layout is being drawn).
    let (http, url, token) = (
        edit.http.clone(),
        format!("{}{page}/layers", edit.base),
        edit.token.clone(),
    );
    let meanwhile = Arc::new(std::sync::atomic::AtomicBool::new(false));
    edit.app.thumbnails.hooks.lock().draw = Some(Arc::new(move |_, _: Design, _: Options| {
        let first = !meanwhile.swap(true, std::sync::atomic::Ordering::SeqCst);
        let (http, url, token) = (http.clone(), url.clone(), token.clone());
        async move {
            if first {
                let answer = http
                    .put(url)
                    .header("x-edit-token", token)
                    .header("content-type", "application/json")
                    .body(json!({ "changes": [{ "id": "big", "y": 400 }] }).to_string())
                    .send()
                    .await
                    .unwrap();
                assert!(answer.status().is_success());
            }
            Ok((png(1280, 720), Vec::new()))
        }
        .boxed()
    }));
    let (thumb, prompt, called) = turn(
        json!([
            ["change_layers", { "changes": [{ "id": "top", "color": "#ff0000" }] }],
            ["change_layers", { "changes": [{ "id": "top", "size": 70 }] }],
        ]),
        "Remember this for the future",
    )
    .await;
    let by_hand = "# What they changed by hand since your last turn\n";
    let told = prompt
        .split(by_hand)
        .nth(1)
        .unwrap_or_else(|| panic!("{prompt}"));
    assert!(
        told.contains("(top)") && told.contains("centred on “after”"),
        "{told}"
    );
    assert!(told.contains("words changed to “after”"), "{told}");
    assert!(
        told.contains("# The person asks\nRemember this for the future"),
        "{told}"
    );
    assert!(
        called[0].2.contains("the person changed this by hand") && called[0].2.contains("(big)"),
        "{called:#?}"
    );
    assert!(
        !called[1].2.contains("changed this by hand"),
        "said once: {called:#?}"
    );
    let layers = &thumb["design"]["layers"];
    assert_eq!(
        (&layers[0]["x"], &layers[0]["size"], &layers[1]["y"]),
        (&json!(380), &json!(70), &json!(400))
    );

    // Its own message keeps what went with it; the next is told only what's new since.
    let (_, prompt, _) = turn(json!([]), "And the next one?").await;
    let (before, since) = prompt.split_once(by_hand).unwrap();
    assert!(
        before.contains("What they had changed by hand before that"),
        "{before}"
    );
    assert!(
        since.contains("(big)") && !since.contains("(top)"),
        "{since}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queued_turn_cannot_revive_a_newer_finished_turn_on_the_same_machine() {
    let home = Home::new();
    let (relay, _world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    let app = &edit.app;
    let ideas = &app.ideas;
    let thumbs = &app.thumbnails;
    let hold = |slots: &Arc<tokio::sync::Semaphore>| {
        Arc::clone(slots).acquire_many_owned(slots.available_permits().try_into().unwrap())
    };
    let idea_slot = hold(&ideas.slots).await.unwrap();
    let thumb_slot = hold(&thumbs.slots).await.unwrap();

    let idea = edit
        .post(
            "/api/ideas",
            json!({"links":"https://youtu.be/abcdefghijk"}),
        )
        .await;
    let idea_id = idea["ideas"][0]["id"].as_str().unwrap();
    let thumb = edit.post("/api/thumbnails", json!({"title":"Late"})).await;
    let thumb_id = thumb["id"].as_str().unwrap();
    edit.post(
        &format!("/api/thumbnails/{thumb_id}/chat"),
        json!({"text":"first"}),
    )
    .await;
    for (runs, id) in [(&ideas.runs, idea_id), (&thumbs.runs, thumb_id)] {
        assert!(runs.is_running(id));
    }
    // Another turn already finished while the old worker was waiting for a slot.
    // Use the real document mutation and relay paths so the page reads that copy.
    let replace = |run: &mut edit_server::ideas::types::Run| {
        run.started_at += 1000;
        run.state = "done".into();
        run.ended_at = Some(run.started_at + 1);
        run.step = None;
        Ok(true)
    };
    ideas
        .docs
        .change(
            idea_id,
            "Test",
            Arc::new(move |idea| replace(idea.run.as_mut().unwrap())),
            Some(5000),
        )
        .await
        .unwrap();
    thumbs
        .docs
        .change(
            thumb_id,
            "Test",
            Arc::new(move |thumb| replace(thumb.run.as_mut().unwrap())),
            Some(5000),
        )
        .await
        .unwrap();
    drop((idea_slot, thumb_slot));
    tokio::time::timeout(Duration::from_secs(10), async {
        while ideas.runs.is_running(idea_id) || thumbs.runs.is_running(thumb_id) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("both stale turns must release their slots");
    for run in [
        ideas
            .docs
            .get(idea_id)
            .await
            .unwrap()
            .unwrap()
            .0
            .run
            .unwrap(),
        thumbs
            .docs
            .get(thumb_id)
            .await
            .unwrap()
            .unwrap()
            .0
            .run
            .unwrap(),
    ] {
        assert_eq!(run.state, "done");
        assert_eq!(run.step, None);
    }
    assert!(
        edit.log().is_empty(),
        "a stale turn must never reach Claude"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turns_mcp_server_is_its_own_and_ends_with_it() {
    let home = Home::new();
    let (relay, _world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    for (server, ended) in [
        ("thumbnails", "This turn has ended."),
        ("ideas", "This run has ended."),
    ] {
        let answer: Value = edit
            .http
            .post(format!("{}/mcp/{server}/{}", edit.base, "0".repeat(32)))
            .header("content-type", "application/json")
            .body(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "look", "arguments": {} } }).to_string())
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .map(|bytes| serde_json::from_slice::<Value>(&bytes).unwrap())
            .unwrap();
        assert_eq!(answer["error"]["message"], ended, "{answer}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_renderer_page_its_fonts_and_a_real_drawing() {
    let home = Home::new();
    let (relay, world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    let (status, headers, page) = edit.bytes("/api/thumbnails/renderer", true).await;
    assert_eq!(status, 200);
    assert_eq!(headers.get("cache-control").unwrap(), "no-store");
    let page = String::from_utf8(page).unwrap();
    assert!(
        page.contains("drawThumbnail") && page.contains("window.ready"),
        "{}",
        &page[..400.min(page.len())]
    );
    let (status, headers, font) = edit
        .bytes("/api/thumbnails/fonts/Montserrat.ttf", true)
        .await;
    assert_eq!(status, 200);
    assert_eq!(headers.get("access-control-allow-origin").unwrap(), "*");
    assert!(font.len() > 10_000);
    let (status, _, _) = edit.bytes("/api/thumbnails/fonts/nope.ttf", true).await;
    assert_eq!(status, 404);
    let (status, headers, overlay) = edit
        .bytes("/api/thumbnails/assets/bodycam-rec/file", true)
        .await;
    assert_eq!(
        (
            status,
            headers.get("content-type").unwrap().to_str().unwrap()
        ),
        (200, "image/png")
    );
    assert_eq!(overlay, png(1832, 1015));
    // One of the team's overlays added from Edit: up to R2 under the assets' folder, listed, its bytes served.
    let arrow = png(400, 300);
    let added: Value = edit
        .http
        .post(format!(
            "{}/api/thumbnails/assets?name=Red%20Arrow&note=Points%20at%20the%20evidence.",
            edit.base
        ))
        .header("x-edit-token", &edit.token)
        .header("content-type", "image/png")
        .body(arrow.clone())
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .map(|bytes| serde_json::from_slice::<Value>(&bytes).unwrap())
        .unwrap();
    let asset = &added["asset"];
    assert_eq!(
        (
            &asset["id"],
            &asset["name"],
            &asset["kind"],
            &asset["width"]
        ),
        (
            &json!("red-arrow"),
            &json!("Red Arrow"),
            &json!("overlay"),
            &json!(400)
        ),
        "{added}"
    );
    let key = asset["key"].as_str().unwrap().to_owned();
    assert!(key.starts_with("edit/thumbnails/assets/"), "{key}");
    {
        let world = world.lock().unwrap();
        assert_eq!(world.objects[&key], arrow);
        assert_eq!(world.assets["red-arrow"]["note"], "Points at the evidence.");
    }
    let (status, _, served) = edit
        .bytes("/api/thumbnails/assets/red-arrow/file", true)
        .await;
    assert_eq!((status, served), (200, arrow));
    let (status, _) = edit
        .send(
            reqwest::Method::POST,
            "/api/thumbnails/assets?name=x",
            Some(json!({})),
        )
        .await;
    assert_eq!(status, 400);
    // Chrome itself, when this machine has it: the page's own drawing of a caption, as a PNG the canvas's size.
    if !edit.app.effects.browsers.has_chrome() {
        eprintln!("skipped the real drawing: no Chrome here");
        return;
    }
    edit.app.thumbnails.hooks.lock().draw = None;
    let design = Design {
        layers: vec![
            json!({ "id": "words", "kind": "text", "text": "HIDDEN ROOM", "x": 640, "y": 360, "width": 1000, "size": 120, "color": "#ffffff", "font": "Arabic-font-2013", "weight": 900 }),
        ],
    };
    let (bytes, missing) = render::draw(
        &edit.app,
        "t-real",
        &design,
        Options {
            grid: true,
            ..Options::default()
        },
    )
    .await
    .unwrap();
    assert!(missing.is_empty(), "{missing:?}");
    assert!(bytes.starts_with(&[0x89, b'P', b'N', b'G']));
    assert_eq!(
        edit_server::thumbnails::size::size_of(&bytes),
        Some((1280, 720))
    );
    edit.app.thumbnails.renderer.close();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queued_chat_runs_once_in_order_without_the_page_and_a_steer_can_jump_the_line() {
    if !python() {
        return;
    }
    let home = Home::new();
    let (relay, _world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    let slots = &edit.app.thumbnails.slots;
    let held = slots
        .acquire_many(slots.available_permits().try_into().unwrap())
        .await
        .unwrap();
    let made = edit
        .post("/api/thumbnails", json!({"title": "Waiting"}))
        .await;
    let id = made["id"].as_str().unwrap();
    let page = format!("/api/thumbnails/{id}");
    let queue = format!("/api/chat-queue/thumbnail/{id}");
    let key = |n: u8| format!("{n:024x}");
    let add = |n, text: &str| json!({"action": "add", "message": {"id": key(n), "text": text}});
    edit.post(
        &queue,
        json!({"action":"add", "message":{"id":key(5),"text":"wrong version","version":"gone"}}),
    )
    .await;
    let failed = edit.until(&queue, |q| q[0]["failure"].is_string()).await;
    assert!(failed[0]["failure"]
        .as_str()
        .unwrap()
        .contains("version is gone"));
    edit.post(&queue, json!({"action":"cancel","id":key(5)}))
        .await;
    edit.post(
        &queue,
        json!({"action":"add", "message": {
            "id":key(6), "text":"use my picture",
            "files":[{"kind":"image","size":12,"name":"photo","landed":"removed"}]
        }}),
    )
    .await;
    let failed = edit.until(&queue, |q| q[0]["failure"].is_string()).await;
    assert!(
        failed[0]["failure"].as_str().unwrap().contains("picture"),
        "{failed}"
    );
    assert!(edit.get(&page).await["thumb"]["chat"]
        .as_array()
        .unwrap()
        .is_empty());
    edit.post(&queue, json!({"action":"cancel","id":key(6)}))
        .await;
    edit.post(&format!("{page}/chat"), json!({"text": "first"}))
        .await;
    edit.post(&queue, add(1, "last")).await;
    edit.post(&queue, add(1, "last")).await;
    edit.post(&queue, add(2, "discard")).await;
    edit.post(&queue, add(3, "steered")).await;
    let pending = edit
        .post(&queue, json!({"action": "cancel", "id": key(2)}))
        .await;
    assert_eq!(pending.as_array().unwrap().len(), 2);
    assert_eq!(
        edit.get(&format!("/api/chat-queue/idea/{id}")).await,
        json!([])
    );
    let moved = edit
        .post(&queue, json!({"action": "steer", "id":key(3)}))
        .await;
    assert_eq!(moved[0]["text"], "steered");
    // The queue is never read while it drains. Only the server advances it.
    drop(held);
    let done = edit
        .until(&page, |p| {
            ended(&p["thumb"]["run"])
                && p["thumb"]["chat"]
                    .as_array()
                    .is_some_and(|turns| turns.iter().any(|turn| turn["text"] == "last"))
        })
        .await;
    let sent: Vec<_> = done["thumb"]["chat"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|turn| turn["text"].as_str())
        .filter(|text| ["first", "last", "discard", "steered"].contains(text))
        .collect();
    assert_eq!(sent, ["first", "steered", "last"]);
    assert_eq!(edit.post(&queue, add(1, "last")).await, json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queued_picture_has_the_same_ownership_check_as_a_direct_idea_message() {
    if !python() {
        return;
    }
    let home = Home::new();
    let (relay, _world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    let queue = "/api/chat-queue/idea/example";
    let id = "abcdabcdabcdabcdabcdabcd";
    edit.post(queue, json!({"action":"add","message":{"id":id, "text":"keep this",
        "files":[{"kind":"image","size":14,"name":"pic","landed":{"id":"pic","key":"edit/ideas/another/pic"}}]}})).await;
    let failed = edit.until(queue, |q| q[0]["failure"].is_string()).await;
    assert!(
        failed[0]["failure"]
            .as_str()
            .unwrap()
            .contains("isn't this idea's"),
        "{failed}"
    );
    assert_eq!(failed[0]["files"][0]["name"], "pic");
    assert_eq!(
        edit.post(queue, json!({"action":"cancel","id":id})).await,
        json!([])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_follow_up_waits_for_the_other_mac_and_cannot_steer_it() {
    if !python() {
        return;
    }
    let home = Home::new();
    let (relay, _world) = mock().await;
    let edit = Edit::start(&home, &relay).await;
    let made = edit
        .post("/api/thumbnails", json!({"title":"Two Macs"}))
        .await;
    let id = made["id"].as_str().unwrap();
    let queue = format!("/api/chat-queue/thumbnail/{id}");
    let docs = &edit.app.thumbnails.docs;
    docs.change(
        id,
        "Other",
        Arc::new(|thumb| {
            let now = edit_server::team_docs::now();
            thumb.run = Some(edit_server::thumbnails::types::ThumbRun {
                state: "running".into(),
                holder: "Other Mac".into(),
                by: "Other".into(),
                started_at: now,
                renewed_at: Some(now),
                ..Default::default()
            });
            Ok(true)
        }),
        Some(5000),
    )
    .await
    .unwrap();
    let key = "1234567890abcdef12345678";
    edit.post(
        &queue,
        json!({"action":"add","message":{"id":key,"text":"after the other Mac"}}),
    )
    .await;
    let (status, error) = edit
        .send(
            reqwest::Method::POST,
            &queue,
            Some(json!({"action":"steer","id":key})),
        )
        .await;
    assert_eq!(status, 400, "{error}");
    assert!(error.to_string().contains("another Mac"));
    let waiting = edit.get(&queue).await;
    assert_eq!(waiting[0]["id"], key);
    assert!(waiting[0]["failure"].is_null());
    assert_eq!(waiting[0]["sending"], false);
    docs.change(
        id,
        "Other",
        Arc::new(|thumb| {
            let run = thumb.run.as_mut().unwrap();
            assert_eq!(run.holder, "Other Mac");
            run.state = "done".into();
            Ok(true)
        }),
        Some(5000),
    )
    .await
    .unwrap();
    let done = edit
        .until(&format!("/api/thumbnails/{id}"), |p| {
            p["thumb"]["chat"][0]["text"] == "after the other Mac" && ended(&p["thumb"]["run"])
        })
        .await;
    assert_eq!(done["thumb"]["run"]["state"], "done");
    assert_eq!(edit.get(&queue).await, json!([]));
}
