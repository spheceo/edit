//! Slice 7a: Script mode's core. Scripts on disk as the Bun server keeps them (listed, read, renamed, noted, marked
//! test, deleted), the producer's edits and versions, two machines sharing a script through the cloud (push, pull,
//! the lock, take-over, delete), `/api/scripts/preview`, a YouTube original streamed to R2 (and a whole YouTube
//! import where FFmpeg is here), Trello and Google Docs through the relay, and a project's script and research
//! routes. Everything answers from a mock relay, R2, Convex, Trello, Google and image search in this process; each
//! Edit runs on a temporary home.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice
)]

mod common;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Path, RawQuery, State};
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post, put};
use axum::{Json, Router};
use base64::Engine;
use common::{Client, Home};
use edit_core::ScriptBlock;
use edit_server::cloud::SCRIPT_KEYS;
use edit_server::mcp::scoped::Server;
use edit_server::script::docs::{KIND_PROPERTY, SCRIPT_PROPERTY};
use edit_server::script::locks::{State as LockState, LOCK_PREFIX};
use edit_server::script::turn_tools;
use edit_server::script::{cloud as script_cloud, speech, storage, streamed};
use serde_json::{json, Value};

/// What a test waits for at most.
const PATIENCE: Duration = Duration::from_secs(90);

/// The image search, the speech helper and Docs' exports are the process's: tests take turns.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const SCRIPT: &str = "0d1f2a3b-4c5d-4e6f-8a9b-0c1d2e3f4a5b";
const DOC: &str = "1DocAbCdEfGhIjKlMn";
const FOOTAGE: &str = "1AbCdEfGhIjKlMnOp";

/// A Google Doc as Docs exports it: a heading, two narrations and two linked ranges, one with a comment.
const DOC_HTML: &str = r##"<html><head><title>INTERRO Jane Doe</title><style>.c1{font-weight:700}</style></head><body>
<p><span>INTERRO Jane Doe - The Interview</span></p>
<p><span>In March a woman walked into the station and asked to speak with a detective about her neighbour.</span></p>
<p><a href="https://www.google.com/url?q=https://drive.google.com/file/d/1AbCdEfGhIjKlMnOp/view&amp;sa=D">(00:10 - 00:20)</a><a href="#cmnt1" id="cmnt_ref1">[a]</a></p>
<p><span>She sat down and the questions began right away.</span></p>
<p>(00:30 - 00:42)</p>
<div><p><a href="#cmnt_ref1" id="cmnt1">[a]</a>so I....went home</p></div>
</body></html>"##;

/// The same script copied out of the Doc with its links, as a person pastes it.
const PASTED: &str = "INTERRO Jane Doe - The Interview
In March a woman walked into the station and asked to speak with a detective about her neighbour.
[(00:10 - 00:20)](https://drive.google.com/file/d/1AbCdEfGhIjKlMnOp/view)
She sat down and the questions began right away.
[(00:30 - 00:42)](https://drive.google.com/file/d/1AbCdEfGhIjKlMnOp/view)";

// ── The mock relay, R2, Convex, Trello, Google and image search ──

#[derive(Clone, Debug)]
struct Lock {
    holder: String,
    token: String,
    until: u64,
}

#[derive(Default)]
struct World {
    base: String,
    objects: HashMap<String, Vec<u8>>,
    refuse_put: Option<StatusCode>,
    interrupt_read: bool,
    uploads: HashMap<String, HashMap<u64, Vec<u8>>>,
    creates: u32,
    locks: HashMap<String, Lock>,
    tokens: u32,
    media: BTreeMap<String, Value>,
    /// Script mode's rows (`scripts:*`), by script id.
    scripts: BTreeMap<String, Value>,
    calls: Vec<(String, Value)>,
    moves: Vec<Value>,
    /// What Kanban was asked: ("read", the arguments).
    kanban: Vec<(String, Value)>,
    /// Docs a script is read from: id → (name, HTML).
    docs: HashMap<String, (String, String)>,
    spoken_audio: HashMap<String, Vec<u8>>,
    speech_requests: Vec<Value>,
    folder: Option<String>,
    exported: Vec<Value>,
    images: HashMap<String, Vec<u8>>,
    image_reads: HashMap<String, usize>,
    /// What the image search finds: (image, page, title).
    hits: Vec<(String, String, String)>,
    /// Requests the relay heard without the person's sign-in.
    unsigned: Vec<String>,
    /// Drive files' bytes, sent one piece at a time down one line, `line` bytes a second (0: at once).
    footage: HashMap<String, Vec<u8>>,
    line: u64,
    /// The file held back until something was heard, and whether that came while it was.
    held: Option<String>,
    overlapped: bool,
    /// How long a hearing takes, and how many were asked for.
    hearing: Duration,
    heard: usize,
}

/// One internet connection: a file's piece waits for the one before it, whichever file that was.
static LINE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn footage_sent(world: Shared, id: String, bytes: Vec<u8>) -> Response {
    let sent = footage_stream(world, id, bytes);
    Body::from_stream(sent).into_response()
}

/// Whether `id` waits on for a hearing, 20 seconds at most.
fn still_held(world: &Shared, id: &str, began: std::time::Instant) -> bool {
    let mut world = world.lock().unwrap();
    if world.held.as_deref() != Some(id) {
        return false;
    }
    let heard = world.heard > 0;
    if heard || began.elapsed() > Duration::from_secs(20) {
        world.overlapped = heard;
        world.held = None;
    }
    world.held.is_some()
}

fn footage_stream(
    world: Shared,
    id: String,
    bytes: Vec<u8>,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> {
    const PIECE: usize = 256 << 10;
    futures_util::stream::unfold(
        (world, id, bytes, 0usize),
        |(world, id, bytes, at)| async move {
            if at >= bytes.len() {
                return None;
            }
            let began = std::time::Instant::now();
            while at == 0 && still_held(&world, &id, began) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let piece = Bytes::copy_from_slice(&bytes[at..(at + PIECE).min(bytes.len())]);
            let line = world.lock().unwrap().line;
            if line > 0 {
                let _turn = LINE.lock().await;
                tokio::time::sleep(Duration::from_secs_f64(piece.len() as f64 / line as f64)).await;
            }
            Some((Ok(piece), (world, id, bytes, at + PIECE)))
        },
    )
}

/// Scribe's answer: the same few words for every file, after `hearing`.
async fn transcribe(State(world): State<Shared>, _body: Bytes) -> Response {
    let takes = {
        let mut world = world.lock().unwrap();
        world.heard += 1;
        world.hearing
    };
    tokio::time::sleep(takes).await;
    let word = |text: &str, start: f64, end: f64| json!({"text": text, "start": start, "end": end, "type": "word", "speaker_id": "speaker_0", "logprob": 0.0});
    Json(json!({
        "language_code": "eng",
        "words": [word("Hello", 0.2, 0.5), word("there", 0.6, 0.9), word("officer.", 1.0, 1.4)],
    }))
    .into_response()
}

type Shared = Arc<StdMutex<World>>;

fn now_ms() -> u64 {
    u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

fn refused(status: StatusCode, error: &str) -> Response {
    (status, Json(json!({ "error": error }))).into_response()
}

/// A key as it travels in a URL.
fn escaped(key: &str) -> String {
    key.replace('%', "%25")
        .replace(' ', "%20")
        .replace('[', "%5B")
        .replace(']', "%5D")
        .replace('#', "%23")
        .replace('?', "%3F")
}

/// A query string read back (`%XX` and `+`).
fn decoded(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = bytes
            .get(at + 1..at + 3)
            .and_then(|pair| std::str::from_utf8(pair).ok())
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        match (bytes[at], hex) {
            (b'%', Some(byte)) => {
                out.push(byte);
                at += 3;
            }
            (b'+', _) => {
                out.push(b' ');
                at += 1;
            }
            (byte, _) => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_value(raw: &str, name: &str) -> Option<String> {
    raw.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == name).then(|| decoded(value))
    })
}

fn signed(world: &Shared, headers: &HeaderMap, what: &str) {
    let ok = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        == Some("Bearer test-token");
    if !ok {
        world.lock().unwrap().unsigned.push(what.to_owned());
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
        "url" if world.interrupt_read => {
            json!({"url":format!("{base}/r2/{}?signed=private-token",escaped(&key))})
        }
        "url" => json!({ "url": format!("{base}/r2/{}", escaped(&key)) }),
        "head" => match world.objects.get(&key) {
            Some(bytes) => {
                json!({ "exists": true, "size": bytes.len(), "etag": format!("\"e{}\"", bytes.len()) })
            }
            None => json!({ "exists": false }),
        },
        "list" => {
            let prefix = body["prefix"].as_str().unwrap_or_default();
            let mut objects: Vec<Value> = world
                .objects
                .iter()
                .filter(|(key, _)| key.starts_with(prefix))
                .map(|(key, bytes)| json!({ "key": key, "size": bytes.len() }))
                .collect();
            objects.sort_by(|a, b| a["key"].as_str().cmp(&b["key"].as_str()));
            json!({ "objects": objects })
        }
        "delete" => {
            for key in body["keys"].as_array().into_iter().flatten() {
                world.objects.remove(key.as_str().unwrap_or_default());
            }
            json!({ "ok": true })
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
        "idle" => json!({ "idle": [], "fresh": body["fresh"] }),
        _ => return refused(StatusCode::NOT_FOUND, "not found"),
    };
    Json(answer).into_response()
}

async fn object_put(
    State(world): State<Shared>,
    Path(key): Path<String>,
    bytes: Bytes,
) -> Response {
    if let Some(status) = world.lock().unwrap().refuse_put.take() {
        return status.into_response();
    }
    let etag = format!("\"e{}\"", bytes.len());
    world.lock().unwrap().objects.insert(key, bytes.to_vec());
    ([(header::ETAG, etag)], "").into_response()
}

/// An object, or the range asked of it (206).
async fn object_get(
    State(world): State<Shared>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Response {
    let world = world.lock().unwrap();
    if world.interrupt_read {
        let broken = futures_util::stream::iter([
            Ok(Bytes::from_static(b"partial")),
            Err(std::io::Error::other("dropped")),
        ]);
        return Body::from_stream(broken).into_response();
    }
    let Some(bytes) = world.objects.get(&key).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let range = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let etag = format!("\"e{}\"", bytes.len());
    let size = bytes.len() as u64;
    let Some((from, to)) = range
        .strip_prefix("bytes=")
        .and_then(|range| range.split_once('-'))
    else {
        return ([(header::ETAG, etag)], bytes).into_response();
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
            (header::ETAG, etag),
            (header::CONTENT_RANGE, format!("bytes {from}-{to}/{size}")),
            (header::ACCEPT_RANGES, "bytes".to_owned()),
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

fn failed(code: &str, message: &str) -> Response {
    Json(json!({ "status": "error", "errorMessage": message, "errorData": { "code": code } }))
        .into_response()
}

fn lock_of(world: &World, id: &str) -> Option<Lock> {
    world
        .locks
        .get(id)
        .filter(|lock| lock.until > now_ms())
        .cloned()
}

/// Edit's own Convex functions: the leases (a script's is `LOCK_PREFIX` and its id) and the media registry.
async fn convex(State(world): State<Shared>, Json(body): Json<Value>) -> Response {
    let mut world = world.lock().unwrap();
    let path = body["path"].as_str().unwrap_or_default().to_owned();
    let args = body["args"].clone();
    world.calls.push((path.clone(), args.clone()));
    let id = args["projectId"].as_str().unwrap_or_default().to_owned();
    let value = match path.as_str() {
        "edit:acquireLock" => {
            let holder = args["holder"].as_str().unwrap_or_default().to_owned();
            match lock_of(&world, &id) {
                Some(lock) if lock.holder != holder && args["force"] != json!(true) => {
                    json!({ "acquired": false, "heldBy": lock.holder })
                }
                _ => {
                    world.tokens += 1;
                    let token = format!("token-{}", world.tokens);
                    world.locks.insert(
                        id,
                        Lock {
                            holder,
                            token: token.clone(),
                            until: now_ms() + 3_000,
                        },
                    );
                    json!({ "acquired": true, "token": token })
                }
            }
        }
        "edit:renewLock" => {
            let token = args["lockToken"].as_str().unwrap_or_default();
            match world.locks.get_mut(&id) {
                Some(lock) if lock.token == token => {
                    lock.until = now_ms() + 3_000;
                    json!({ "renewed": true })
                }
                Some(lock) => {
                    json!({ "renewed": false, "until": lock.until, "heldBy": lock.holder })
                }
                None => json!({ "renewed": false }),
            }
        }
        "edit:releaseLock" => {
            let token = args["lockToken"].as_str().unwrap_or_default();
            if world.locks.get(&id).is_some_and(|lock| lock.token == token) {
                world.locks.remove(&id);
            }
            Value::Null
        }
        "edit:getMedia" => world
            .media
            .get(args["source"].as_str().unwrap_or_default())
            .cloned()
            .unwrap_or(Value::Null),
        "edit:listMedia" => {
            let found: Vec<Value> = args["sources"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|source| {
                    world
                        .media
                        .get(source.as_str().unwrap_or_default())
                        .cloned()
                })
                .collect();
            json!(found)
        }
        "edit:putMedia" => {
            let source = args["source"].as_str().unwrap_or_default().to_owned();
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

/// The R2 keys a script row names: its body and its files.
fn row_keys(row: &Value) -> Vec<String> {
    let mut keys: Vec<String> = row["bodyKey"]
        .as_str()
        .map(str::to_owned)
        .into_iter()
        .collect();
    for file in row["files"].as_array().into_iter().flatten() {
        if let Some(key) = file["key"].as_str() {
            keys.push(key.to_owned());
        }
    }
    keys
}

/// Script mode's Convex functions (`scripts:*`), as the relay's `/v1/cloud/scripts/convex` reaches them.
async fn scripts_convex(State(world): State<Shared>, Json(body): Json<Value>) -> Response {
    let mut world = world.lock().unwrap();
    let path = body["path"].as_str().unwrap_or_default().to_owned();
    let args = body["args"].clone();
    world.calls.push((path.clone(), args.clone()));
    let id = args["scriptId"].as_str().unwrap_or_default().to_owned();
    let value = match path.as_str() {
        "scripts:scriptChanges" => {
            let rows: Vec<Value> = world.scripts.values().cloned().collect();
            json!({ "full": true, "cursor": now_ms(), "scripts": rows, "gone": [] })
        }
        "scripts:listScripts" => json!(world.scripts.values().cloned().collect::<Vec<_>>()),
        "scripts:getScript" => world.scripts.get(&id).cloned().unwrap_or(Value::Null),
        "scripts:commitScript" => {
            let had = world.scripts.get(&id).cloned();
            let rev = had
                .as_ref()
                .map_or(0, |row| row["rev"].as_i64().unwrap_or(0));
            if rev != args["baseRev"].as_i64().unwrap_or(0) {
                return failed("conflict", "another computer saved it first");
            }
            let row = json!({
                "scriptId": id,
                "rev": rev + 1,
                "title": args["title"],
                "bodyKey": args["bodyKey"],
                "bodySize": args["bodySize"],
                "files": args["files"],
                "summary": args["summary"],
                "updatedBy": args["holder"],
                "updatedAt": now_ms(),
            });
            let kept = row_keys(&row);
            let stale: Vec<String> = had
                .as_ref()
                .map(row_keys)
                .unwrap_or_default()
                .into_iter()
                .filter(|key| !kept.contains(key))
                .collect();
            world.scripts.insert(id, row);
            json!({ "rev": rev + 1, "stale": stale })
        }
        "scripts:deleteScript" => match world.scripts.get_mut(&id) {
            Some(row) => {
                let keys = row_keys(row);
                row["deletedAt"] = json!(now_ms());
                row["updatedAt"] = json!(now_ms());
                json!({ "keys": keys })
            }
            None => json!({ "keys": [] }),
        },
        _ => Value::Null,
    };
    Json(json!({ "status": "success", "value": value })).into_response()
}

async fn trello_cards(
    State(world): State<Shared>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    signed(&world, &headers, "trello cards");
    match query_value(&query.unwrap_or_default(), "list").as_deref() {
        Some("raw") => Json(json!({
            "list": "Raw Channels",
            "cards": [
                {
                    "id": "c1",
                    "name": "Officer stops a speeding driver",
                    "desc": "Footage: https://drive.google.com/drive/folders/1FolderAbCdEfGhIjK\nStory: https://news.example.com/2026/stop",
                    "labels": ["Bodycam"],
                    "url": "https://trello.com/c/AbCdEf12/officer",
                    "board": "b1",
                    "boardName": "Cases",
                    "list": "l1",
                    "listName": "Raw Channels"
                },
                { "id": "c2", "name": "No footage yet", "desc": "", "labels": ["Missing footage"] },
                {
                    "id": "c3",
                    "name": "Interview with Jane",
                    "desc": "https://drive.google.com/file/d/1AbCdEfGhIjKlMnOp/view",
                    "labels": []
                }
            ]
        }))
        .into_response(),
        _ => refused(StatusCode::BAD_REQUEST, "unknown list"),
    }
}

async fn trello_card(
    State(world): State<Shared>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    signed(&world, &headers, "trello card");
    match query_value(&query.unwrap_or_default(), "card").as_deref() {
        Some("AbCdEf12") => Json(json!({
            "id": "AbCdEf12",
            "name": "Two stops",
            "desc": "Case 1: https://www.youtube.com/watch?v=aaaaaaaaaaa\nCase 2: https://youtu.be/bbbbbbbbbbb",
            "url": "https://trello.com/c/AbCdEf12/two-stops"
        }))
        .into_response(),
        _ => refused(StatusCode::NOT_FOUND, "That card isn't on Trello."),
    }
}

async fn trello_move(
    State(world): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    signed(&world, &headers, "trello move");
    if body["list"] != "Scripted" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "No list by that name on the card's board.", "lists": ["Raw Channels", "Scripted"] })),
        )
            .into_response();
    }
    world.lock().unwrap().moves.push(body.clone());
    Json(json!({ "ok": true, "list": "Scripted" })).into_response()
}

async fn kanban(
    State(world): State<Shared>,
    headers: HeaderMap,
    Path(does): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    signed(&world, &headers, "kanban");
    if body["move_to"] == "Nowhere" {
        return refused(StatusCode::NOT_FOUND, "There's no list called Nowhere.");
    }
    let picture = body["image"].as_str().map(str::to_owned);
    world.lock().unwrap().kanban.push((does, body));
    if let Some(name) = picture {
        if name == "unavailable" {
            return refused(StatusCode::FORBIDDEN, "This card is on a different board.");
        }
        if name != "legacy" {
            return image(State(world), Path(name)).await;
        }
    }
    Json(json!({ "card": "Two stops", "list": "Scripted" })).into_response()
}

fn google_refused(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": { "message": message } }))).into_response()
}

/// Google's Drive API through the relay's gateway (`/v1/google/<host>/<path>`): the "scripts" folder, Docs
/// exported into it (their metadata, comments), and Docs a script is read from.
async fn google(
    State(world): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path(rest): Path<String>,
    RawQuery(query): RawQuery,
    body: Bytes,
) -> Response {
    signed(&world, &headers, &rest);
    let query = decoded(&query.unwrap_or_default());
    if query.contains("alt=media") {
        let id = rest.rsplit('/').next().unwrap_or_default().to_owned();
        let bytes = world.lock().unwrap().footage.get(&id).cloned();
        return match bytes {
            Some(bytes) => footage_sent(Arc::clone(&world), id, bytes),
            None => google_refused(StatusCode::NOT_FOUND, "File not found"),
        };
    }
    let mut world = world.lock().unwrap();
    let files = "www.googleapis.com/drive/v3/files";
    if rest == "www.googleapis.com/upload/drive/v3/files" && method == Method::POST {
        let text = String::from_utf8_lossy(&body).into_owned();
        let start = text.find("\r\n\r\n").unwrap() + 4;
        let end = start + text[start..].find("\r\n--").unwrap();
        let metadata: Value = serde_json::from_str(&text[start..end]).unwrap();
        let id = format!("1DocExport{:06}", world.exported.len() + 1);
        world.exported.push(json!({
            "id": id,
            "name": metadata["name"],
            "createdTime": "2026-12-14T10:00:00.000Z",
            "trashed": false,
            "appProperties": metadata["appProperties"],
            "parents": metadata["parents"],
            "mimeType": metadata["mimeType"],
            "docx": text.contains("PK-fake-docx"),
        }));
        return Json(json!({ "id": id, "name": metadata["name"], "createdTime": "2026-12-14T10:00:00.000Z" }))
            .into_response();
    }
    if rest == files {
        if method == Method::POST {
            world.folder = Some("folder1".to_owned());
            return Json(json!({ "id": "folder1" })).into_response();
        }
        if query.contains("'root' in parents") {
            let found: Vec<Value> = world.folder.iter().map(|id| json!({ "id": id })).collect();
            return Json(json!({ "files": found })).into_response();
        }
        if query.contains(SCRIPT_PROPERTY) {
            let found: Vec<Value> = world
                .exported
                .iter()
                .filter(|doc| {
                    let script = doc["appProperties"][SCRIPT_PROPERTY]
                        .as_str()
                        .unwrap_or_default();
                    query.contains(&format!("value='{script}'"))
                        && doc["parents"][0].as_str() == world.folder.as_deref()
                })
                .cloned()
                .collect();
            return Json(json!({ "files": found })).into_response();
        }
        return google_refused(StatusCode::BAD_REQUEST, "Invalid query");
    }
    let Some(file) = rest.strip_prefix("www.googleapis.com/drive/v3/files/") else {
        return google_refused(StatusCode::NOT_FOUND, "Not found");
    };
    let (doc, tail) = file.split_once('/').unwrap_or((file, ""));
    match tail {
        "permissions" if method == Method::POST => {
            Json(json!({ "id": "anyoneWithLink" })).into_response()
        }
        "comments" => Json(json!({
            "comments": [{
                "id": "k1",
                "author": { "displayName": "Reviewer" },
                "content": "Tighten this part",
                "quotedFileContent": { "value": "the questions began" },
                "resolved": false,
                "createdTime": "2026-12-14T11:00:00.000Z",
                "replies": []
            }]
        }))
        .into_response(),
        "export" => match world.docs.get(doc) {
            Some((_, html)) => {
                ([(header::CONTENT_TYPE, "text/html")], html.clone()).into_response()
            }
            None => google_refused(StatusCode::NOT_FOUND, "File not found"),
        },
        "" if query.contains("appProperties") => {
            match world.exported.iter().find(|one| one["id"] == doc) {
                Some(one) => Json(
                    json!({ "appProperties": one["appProperties"], "parents": one["parents"] }),
                )
                .into_response(),
                None => Json(json!({ "appProperties": {}, "parents": ["someone-elses"] }))
                    .into_response(),
            }
        }
        "" => match world.docs.get(doc) {
            Some((name, _)) => Json(json!({ "name": name })).into_response(),
            None => google_refused(StatusCode::NOT_FOUND, "File not found"),
        },
        _ => google_refused(StatusCode::NOT_FOUND, "Not found"),
    }
}

/// Bing's images page: each hit an `iusc` anchor whose `m` attribute is its JSON.
async fn bing_search(State(world): State<Shared>) -> Response {
    let world = world.lock().unwrap();
    let mut page = String::from("<html><body>");
    for (image, from, title) in &world.hits {
        let meta = json!({ "murl": image, "purl": from, "t": title }).to_string();
        let attribute = meta.replace('&', "&amp;").replace('"', "&quot;");
        page.push_str(&format!(
            "<a class=\"iusc\" m=\"{attribute}\" href=\"/images\">x</a>"
        ));
    }
    page.push_str("</body></html>");
    ([(header::CONTENT_TYPE, "text/html")], page).into_response()
}

async fn bing_more() -> Response {
    ([(header::CONTENT_TYPE, "text/html")], "<html></html>").into_response()
}

async fn image(State(world): State<Shared>, Path(name): Path<String>) -> Response {
    let mut world = world.lock().unwrap();
    *world.image_reads.entry(name.clone()).or_default() += 1;
    match world.images.get(&name) {
        Some(bytes) => ([(header::CONTENT_TYPE, "image/png")], bytes.clone()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn speak(
    State(world): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    signed(&world, &headers, "speech");
    let mut world = world.lock().unwrap();
    let audio = world
        .spoken_audio
        .get(body["text"].as_str().unwrap_or_default())
        .cloned();
    world.speech_requests.push(body);
    match audio {
        Some(audio) => ([(header::CONTENT_TYPE, "audio/mpeg")], audio).into_response(),
        None => refused(StatusCode::BAD_REQUEST, "No fake take for this line"),
    }
}

/// The mock, listening on loopback: its base URL and its world.
async fn mock() -> (String, Shared) {
    let world: Shared = Arc::default();
    let router = Router::new()
        .route("/v1/cloud/r2/{*route}", post(r2))
        .route("/v1/cloud/scripts/r2/{*route}", post(r2))
        .route("/v1/cloud/convex", post(convex))
        .route("/v1/cloud/scripts/convex", post(scripts_convex))
        .route("/r2/{*key}", put(object_put).get(object_get))
        .route("/part/{id}/{n}", put(part_put))
        .route("/v1/proxy", get(||async {Json(json!({"proxyUrl":"http://test.invalid:9999"}))}))
        .route("/v1/youtube/check", get(||async {Json(json!({"videos":{"avTBdmwLYbs":{"title":"Relay case","channel":"Test","durationSeconds":90,"ageRestricted":false,"live":"none"}}}))}))
        .route("/v1/trello/cards", get(trello_cards))
        .route("/v1/trello/card", get(trello_card))
        .route("/v1/trello/card/move", post(trello_move))
        .route("/v1/kanban/{does}", post(kanban))
        .route("/v1/google/{*rest}", any(google))
        .route("/v1/speech", post(speak))
        .route("/v1/transcribe", post(transcribe))
        .route("/bing/images/search", get(bing_search))
        .route("/bing/images/async", get(bing_more))
        .route("/img/{name}", get(image))
        .with_state(Arc::clone(&world));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    world.lock().unwrap().base = base.clone();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (base, world)
}

/// The cloud's settings on `client`: signed in (a relay token) and asking the mock, with short waits.
fn sign_in(client: &Client, base: &str, on: bool) {
    let app = &client.app;
    app.accounts.configure(|settings| {
        settings.url = base.to_owned();
        settings.relay_token = on.then(|| "test-token".to_owned());
        settings.open_browser = false;
        settings.desktop_notices = false;
    });
    app.relay.set_url(base);
}

/// A stand-in `claude` that fails at once: a first build started here never reaches a real one.
fn no_claude(home: &FsPath) -> PathBuf {
    let path = home.join("no-claude");
    common::program::test_program(&path, "#!/bin/sh\necho 'no Claude in tests' >&2\nexit 1\n");
    path
}

/// An Edit on a temporary home with the cloud on, asking the mock, with short waits.
/// Answering on a port of its own, as cloud footage is read back through it.
async fn open_served(home: &Home, base: &str) -> Client {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = home.config();
    config.port = listener.local_addr().unwrap().port();
    let client = Client::opened(&config);
    let router = client.router.clone();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    settled(client, home, base)
}

fn open(home: &Home, base: &str) -> Client {
    settled(Client::open(home), home, base)
}

fn settled(client: Client, home: &Home, base: &str) -> Client {
    sign_in(&client, base, true);
    let app = &client.app;
    app.agent.use_claude(Some(no_claude(home.path())));
    app.relay.set_unchecked_wait(Duration::from_millis(0));
    app.cloud.set_timing(|timing| {
        timing.retry_unit = Duration::from_millis(1);
        timing.file_part = 1 << 20;
        timing.resumable_from = 1 << 20;
        timing.query_retry = Duration::from_millis(10);
    });
    app.cloud_projects.set_timing(|t| {
        t.heartbeat = 400;
        t.viewer_ttl = 1_000;
        t.renew_every = 300;
        t.lease = 3_000;
        t.quick = 1_000;
        t.renew_call = 800;
        t.renew_retry = 100;
        t.slow = 5_000;
        t.quit_budget = 1_000;
        t.quit_call = 500;
        t.linger = 300;
        t.debounce = 100;
        t.check_every = 300;
        t.backoff_max = 500;
        t.nap = 20;
        t.prefetch_after = 50;
    });
    app.script.sync.set_timing(|t| {
        t.tick_ms = 100;
        t.pull_every_ms = 300;
        t.settle_ms = 0;
    });
    client
}

/// Script mode's sync running on `client`, as it does from Edit's start.
fn start_sync(client: &Client) {
    let data = data_of(client);
    client.app.script.locks.start(&data);
    script_cloud::start(&client.app);
}

/// Waits until `check` holds, saying `what` when it never does.
async fn until(what: &str, mut check: impl FnMut() -> bool) {
    let began = std::time::Instant::now();
    while !check() {
        assert!(began.elapsed() < PATIENCE, "never happened: {what}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

async fn until_async<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let began = std::time::Instant::now();
    while !check().await {
        assert!(began.elapsed() < PATIENCE, "never happened: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A script page with `id` open on `client`'s machine, saying so as the page does (until dropped).
struct Viewer(tokio::task::JoinHandle<()>);

impl Drop for Viewer {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn view(client: &Client, id: &str, page: &str) -> Viewer {
    let (app, id, page) = (Arc::clone(&client.app), id.to_owned(), page.to_owned());
    Viewer(tokio::spawn(async move {
        loop {
            app.script.locks.viewing(&id, &page);
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }))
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

/// A footage script as the Bun server wrote it: three words, the whole footage as one clip, and a field only it
/// knows (kept as it is).
fn bun_script(id: &str, title: &str) -> Value {
    json!({
        "id": id,
        "title": title,
        "sourceKind": "youtube",
        "sourceUrl": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        "originalPath": "",
        "status": "ready",
        "progress": 100,
        "error": null,
        "durationMs": 10000,
        "words": [
            { "id": "w00000", "text": "so", "startMs": 0, "endMs": 400 },
            { "id": "w00001", "text": "I", "startMs": 400, "endMs": 600 },
            { "id": "w00002", "text": "went", "startMs": 600, "endMs": 900 }
        ],
        "clips": [{ "id": "c1", "startMs": 0, "endMs": 10000 }],
        "overview": [],
        "parts": [],
        "notes": [],
        "kind": "interrogation",
        "revision": 1,
        "createdAt": 1_700_000_000_000_u64,
        "updatedAt": 1_700_000_000_000_u64,
        "keptByBun": { "field": [1, 2] }
    })
}

/// Writes `script` where Script mode keeps it, as Bun's `JSON.stringify(script, null, 2)` does.
fn put_script(client: &Client, script: &Value) -> PathBuf {
    let dir = script_dir(client, script["id"].as_str().unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("script.json"),
        serde_json::to_string_pretty(script).unwrap(),
    )
    .unwrap();
    dir
}

async fn rows(client: &Client) -> Vec<Value> {
    let listed = client.get("/api/script/scripts").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.text());
    listed.json().as_array().unwrap().clone()
}

fn error_of(answer: &common::Answer) -> String {
    answer.json()["error"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// FFmpeg and FFprobe, when this machine has them (an import's preview and probes need both).
fn media_tools() -> bool {
    let has = |tool: &str| {
        std::process::Command::new(tool)
            .arg("-version")
            .output()
            .is_ok_and(|output| output.status.success())
    };
    common::ffmpeg().is_some() && has("ffprobe")
}

/// A short test video (picture and sound), made by FFmpeg.
fn test_video(dir: &FsPath) -> PathBuf {
    let path = dir.join("source.mp4");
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

/// A PNG of `width`×`height`: a real one where FFmpeg is here, else only its header (enough to be measured).
fn png(dir: &FsPath, width: u32, height: u32, color: &str) -> Vec<u8> {
    if common::ffmpeg().is_some() {
        let path = dir.join(format!("{color}-{width}x{height}.png"));
        let made = std::process::Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg(format!("color=c={color}:s={width}x{height}"))
            .args(["-frames:v", "1"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        return std::fs::read(path).unwrap();
    }
    let mut bytes = vec![
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
    ];
    bytes.extend(width.to_be_bytes());
    bytes.extend(height.to_be_bytes());
    bytes.extend([8, 2, 0, 0, 0, 0, 0, 0, 0]);
    bytes.extend(color.as_bytes());
    bytes
}

/// A stand-in yt-dlp at `<home>/bin/yt-dlp`: it says the video's title, or "downloads" it by copying `source`.
fn fake_ytdlp(client: &Client, source: &FsPath) -> PathBuf {
    let bin = client.app.store.home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let path = bin.join("yt-dlp");
    let script = format!(
        r#"#!/bin/sh
for arg in "$@"; do
  if [ "$arg" = "--skip-download" ]; then echo '{{"title":"A Test Video","duration":2}}'; exit 0; fi
done
out=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "-o" ]; then out="$arg"; fi
  prev="$arg"
done
echo "[download]  42.0% of 1.00MiB"
cp "{}" "$out"
echo "[download] 100.0% of 1.00MiB"
"#,
        source.display()
    );
    common::program::test_program(&path, &script);
    path
}

/// A project on `client` that only this machine has (made while the cloud was off).
async fn local_project(client: &Client, base: &str, name: &str) -> String {
    sign_in(client, base, false);
    let id = client.new_project(name).await;
    sign_in(client, base, true);
    id
}

fn script_of(client: &Client, id: &str) -> Vec<ScriptBlock> {
    client
        .app
        .store
        .get(id)
        .and_then(|live| live.project.script.clone())
        .map(|script| script.blocks)
        .unwrap_or_default()
}

async fn job_of(client: &Client, id: &str) -> Value {
    let job = client.get(&format!("/api/projects/{id}/script/job")).await;
    assert_eq!(job.status, StatusCode::OK, "{}", job.text());
    job.json()
}

/// Asks with `ask` until `done` holds of the answer: that answer.
async fn poll<F, Fut>(what: &str, ask: F, done: impl Fn(&Value) -> bool) -> Value
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Value>,
{
    poll_for(PATIENCE, what, ask, done).await
}

async fn poll_for<F, Fut>(
    most: Duration,
    what: &str,
    mut ask: F,
    done: impl Fn(&Value) -> bool,
) -> Value
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Value>,
{
    let began = std::time::Instant::now();
    loop {
        let answer = ask().await;
        if done(&answer) {
            return answer;
        }
        assert!(began.elapsed() < most, "never happened: {what}: {answer}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Waits for a project's script import to end (failed: an Edit opened without `serve` registers no import runner).
async fn import_ended(client: &Client, id: &str) -> Value {
    let ended = poll(
        "the import ends",
        || job_of(client, id),
        |job| job["job"]["state"] == "failed",
    )
    .await;
    until("the import lets go of the project", || {
        !client.app.project_scripts.working(id)
    })
    .await;
    ended
}

// ── Scripts on disk ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cached_script_respects_changes_to_the_reader_and_the_script() {
    let _turn = SERIAL.lock().await;
    let home = Home::new();
    let client = Client::open(&home);
    let mut body = bun_script(SCRIPT, "Pending review");
    body["firstBuild"] = json!(true);
    body["review"] = json!({"url":"test-link","token":"test-token"});
    let dir = put_script(&client, &body);
    let waiting = edit_server::waits::Spec {
        what: "script".into(),
        script: Some(SCRIPT.into()),
        ..Default::default()
    };
    for (kind, can_read) in [
        (None, true),
        (Some("scripts.foia"), false),
        (Some("scripts.interrogation"), true),
    ] {
        client
            .app
            .store
            .signed
            .set(kind.map(|k| [k.to_owned()].into_iter().collect()), None);
        let list = client.get("/api/host/scripts").await.json();
        assert_eq!(rows(&client).await.len(), usize::from(can_read));
        assert_eq!(
            list["scripts"].as_array().unwrap().len(),
            usize::from(can_read)
        );
        let outline = client
            .get(&format!("/api/host/scripts/{SCRIPT}/outline"))
            .await;
        assert_eq!(
            outline.status,
            if can_read {
                StatusCode::OK
            } else {
                StatusCode::FORBIDDEN
            }
        );
        let wait = edit_server::waits::check(&client.app, &waiting).unwrap();
        assert_eq!(wait.line.contains("Pending review"), can_read);
        if !can_read {
            assert!(!list.to_string().contains("test-token"));
            assert_eq!(
                client
                    .get(&format!("/api/host/scripts/resolve?ref={SCRIPT}"))
                    .await
                    .status,
                StatusCode::NOT_FOUND
            );
        }
    }
    body["kind"] = json!("foia");
    put_script(&client, &body);
    assert_eq!(
        client.get("/api/host/scripts").await.json()["scripts"],
        json!([])
    );
    std::fs::write(dir.join("script.json"), "{").unwrap();
    assert_eq!(
        client.get("/api/host/scripts").await.json()["scripts"],
        json!([])
    );
    client.app.store.signed.set(None, None);
    body["title"] = json!("Recovered");
    put_script(&client, &body);
    assert_eq!(
        client.get("/api/host/scripts").await.json()["scripts"][0]["title"],
        "Recovered"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_synced_review_clears_the_local_failure_in_the_list_and_detail() {
    let _turn = SERIAL.lock().await;
    let home = Home::new();
    let client = Client::open(&home);
    client
        .app
        .script
        .set_share_state(|_| json!({"shareFailed":{"at":100,"error":"offline"}}));
    let mut script = bun_script(SCRIPT, "Share again");
    for (at, link, failed) in [
        (99, "previous", true),
        (101, "", true),
        (102, "published", false),
    ] {
        script["review"] = json!({"url":link,"sharedAt":at,"token":"private-review-token"});
        put_script(&client, &script);
        let row = &rows(&client).await[0];
        let detail = client
            .get(&format!("/api/script/scripts/{SCRIPT}"))
            .await
            .json();
        for state in [row, &detail] {
            assert_eq!(state.get("shareFailed").is_some(), failed, "{state}");
        }
        let index = read_json(&data_of(&client).join("scripts-index.json"));
        assert!(!index.to_string().contains("private-review-token"));
        assert!(!row.to_string().contains("private-review-token"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scripts_on_disk_are_listed_read_renamed_noted_marked_and_deleted_as_bun_keeps_them() {
    let _turn = SERIAL.lock().await;
    let home = Home::new();
    let client = Client::open(&home);
    let dir = put_script(&client, &bun_script(SCRIPT, "Interview with Jane"));

    // Listed as Home lists it, the list kept in Bun's own index.
    let listed = rows(&client).await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    let row = &listed[0];
    assert_eq!(row["id"], SCRIPT);
    assert_eq!(row["title"], "Interview with Jane");
    assert_eq!(row["status"], "unwritten", "{row}");
    assert_eq!(row["wordCount"], 3);
    assert_eq!(row["clipCount"], 1);
    assert_eq!(row["cutInCount"], 0);
    assert_eq!(row["kind"], "interrogation");
    assert_eq!(row["compilation"], false);
    assert_eq!(row["building"], false);
    assert_eq!(row["docBehind"], false);
    let index = read_json(&data_of(&client).join("scripts-index.json"));
    assert_eq!(index["v"], 1);
    assert!(index["entries"][SCRIPT].is_object(), "{index}");

    // Read as the page reads it; what only Bun wrote is kept.
    let read = client.get(&format!("/api/script/scripts/{SCRIPT}")).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.text());
    let script = read.json();
    assert_eq!(script["status"], "unwritten");
    assert_eq!(script["importStatus"], "ready");
    assert_eq!(script["proxyPath"], Value::Null);
    assert_eq!(script["keptByBun"], json!({ "field": [1, 2] }));
    assert_eq!(script["words"].as_array().unwrap().len(), 3);
    let missing = client
        .get("/api/script/scripts/0d1f2a3b-0000-4e6f-8a9b-0c1d2e3f4a5b")
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(error_of(&missing), "That script is missing.");
    let malformed = client.get("/api/script/scripts/nothex").await;
    assert_eq!(malformed.status, StatusCode::BAD_REQUEST);
    assert_eq!(error_of(&malformed), "Unknown script.");

    // Renamed: a new revision, saved pretty as Bun saves it, nothing of this Mac's in the file.
    let renamed = client
        .put(
            &format!("/api/script/scripts/{SCRIPT}/title"),
            json!({ "title": "  The Jane Doe interview  " }),
        )
        .await;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.text());
    assert_eq!(renamed.json()["title"], "The Jane Doe interview");
    assert_eq!(renamed.json()["revision"], 2);
    let text = std::fs::read_to_string(dir.join("script.json")).unwrap();
    assert!(text.starts_with("{\n  \""), "{text}");
    let saved: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(saved["title"], "The Jane Doe interview");
    assert_eq!(saved["revision"], 2);
    assert_eq!(saved["keptByBun"], json!({ "field": [1, 2] }));
    assert!(saved.get("proxyPath").is_none(), "{saved}");
    assert!(saved.get("importStatus").is_none(), "{saved}");
    let refused = client
        .put(
            &format!("/api/script/scripts/{SCRIPT}/title"),
            json!({ "title": "  " }),
        )
        .await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        error_of(&refused),
        "Give it a title of up to 180 characters."
    );
    let not_json = client
        .send(
            axum::http::Request::builder()
                .method(Method::PUT)
                .uri(format!("/api/script/scripts/{SCRIPT}/title"))
                .header(header::HOST, common::HOST)
                .header("x-edit-token", &client.token)
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from("{title"))
                .unwrap(),
        )
        .await;
    assert_eq!(
        not_json.status,
        StatusCode::BAD_REQUEST,
        "{}",
        not_json.text()
    );

    // A note: one line, kept beside the script so it syncs; too long is refused.
    let noted = client
        .put(
            &format!("/api/script/scripts/{SCRIPT}/note"),
            json!({ "note": " check\nthe   ending " }),
        )
        .await;
    assert_eq!(noted.status, StatusCode::OK, "{}", noted.text());
    assert_eq!(noted.json(), json!({ "note": "check the   ending" }));
    assert_eq!(
        read_json(&dir.join("note.json"))["note"],
        "check the   ending"
    );
    let long = client
        .put(
            &format!("/api/script/scripts/{SCRIPT}/note"),
            json!({ "note": "x".repeat(501) }),
        )
        .await;
    assert_eq!(long.status, StatusCode::BAD_REQUEST);
    assert_eq!(error_of(&long), "Keep a note to 500 characters.");
    assert_eq!(rows(&client).await[0]["note"], "check the   ending");

    // A test script, brought forth, hidden and promoted, each kept in test.json.
    for (how, test, shown) in [
        ("test", true, false),
        ("show", true, true),
        ("hide", true, false),
    ] {
        let marked = client
            .post(&format!("/api/script/scripts/{SCRIPT}/{how}"), json!({}))
            .await;
        assert_eq!(marked.json(), json!({ "ok": true }), "{how}");
        let kept = read_json(&dir.join("test.json"));
        assert_eq!(kept["test"], test, "{how}: {kept}");
        assert_eq!(kept["shown"], shown, "{how}: {kept}");
    }
    let row = rows(&client).await[0].clone();
    assert_eq!(row["test"], true);
    assert!(row.get("shown").is_none(), "{row}");
    let promoted = client
        .post(&format!("/api/script/scripts/{SCRIPT}/promote"), json!({}))
        .await;
    assert_eq!(promoted.json(), json!({ "ok": true }));
    assert_eq!(read_json(&dir.join("test.json"))["test"], false);
    assert!(rows(&client).await[0].get("test").is_none());
    let not_test = client
        .post(&format!("/api/script/scripts/{SCRIPT}/show"), json!({}))
        .await;
    assert_eq!(not_test.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        error_of(&not_test),
        "Not a test script: it's on Home already."
    );

    // Its chat, build, edit and the imports running: nothing yet.
    let chat = client
        .get(&format!("/api/script/scripts/{SCRIPT}/chat"))
        .await;
    assert_eq!(chat.json(), json!([]));
    let cleared = client
        .delete(&format!("/api/script/scripts/{SCRIPT}/chat"))
        .await;
    assert_eq!(cleared.json(), json!({ "ok": true }));
    let build = client
        .get(&format!("/api/script/scripts/{SCRIPT}/build"))
        .await;
    assert_eq!(build.json(), Value::Null);
    let edit = client
        .get(&format!("/api/script/scripts/{SCRIPT}/edit"))
        .await;
    assert_eq!(edit.json(), json!({ "project": null }));
    assert_eq!(client.get("/api/script/progress").await.json(), json!([]));
    let no_preview = client
        .get(&format!("/api/script/scripts/{SCRIPT}/proxy"))
        .await;
    assert_eq!(no_preview.status, StatusCode::NOT_FOUND);

    // Deleted: gone from disk and from the list.
    let deleted = client
        .delete(&format!("/api/script/scripts/{SCRIPT}"))
        .await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.text());
    assert_eq!(deleted.json(), json!({ "ok": true }));
    assert!(!dir.exists());
    assert!(rows(&client).await.is_empty());
}

// ── Edits and versions ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn competing_corrections_cannot_both_commit_the_same_revision() {
    let _turn = SERIAL.lock().await;
    let home = Home::new();
    let client = Client::open(&home);
    let dir = put_script(&client, &bun_script(SCRIPT, "Concurrent edit"));
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let change = |text: &'static str| {
        let app = Arc::clone(&client.app);
        let ready = Arc::clone(&barrier);
        tokio::spawn(async move {
            let data = edit_server::script::data_of(&app);
            ready.wait().await;
            edit_server::script::edits::correct_word(&app.script, &data, SCRIPT, 1., "w00002", text)
                .map(|_| text)
                .map_err(|e| e.message)
        })
    };
    let a = change("walked");
    let b = change("ran");
    let (one, two) = (a.await.unwrap(), b.await.unwrap());
    let (won, lost) = if one.is_ok() { (one, two) } else { (two, one) };
    assert_eq!(lost.unwrap_err(), "This script changed. Reload it.");
    let after = read_json(&dir.join("script.json"));
    assert_eq!(after["revision"], 2);
    assert_eq!(after["corrections"]["w00002"], won.unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn edits_check_the_revision_and_every_save_is_a_version_that_can_be_restored() {
    let _turn = SERIAL.lock().await;
    let home = Home::new();
    let client = Client::open(&home);
    let dir = put_script(&client, &bun_script(SCRIPT, "Interview with Jane"));
    let at = |route: &str| format!("/api/script/scripts/{SCRIPT}/{route}");

    // The timeline: footage, a cut-in, a comment on a clip.
    let clips = json!([
        { "id": "c1", "startMs": 0, "endMs": 4000 },
        { "id": "n1", "kind": "cut-in", "startMs": 0, "endMs": 3000, "narration": "Here is what happened next." },
        { "id": "c2", "startMs": 5000, "endMs": 9000, "notes": [{ "id": "k1", "text": "Keep the pause" }] }
    ]);
    let saved = client
        .put(&at("clips"), json!({ "revision": 1, "clips": clips }))
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.text());
    let saved = saved.json();
    assert_eq!(saved["revision"], 2);
    assert_eq!(saved["status"], "ready");
    assert_eq!(saved["clips"], clips);
    assert_eq!(read_json(&dir.join("script.json"))["clips"], clips);

    // A save against an older revision, or a malformed timeline, is refused.
    for (body, said) in [
        (
            json!({ "revision": 1, "clips": clips }),
            "This script changed. Reload it.",
        ),
        (
            json!({ "revision": 2, "clips": [{ "id": "x", "startMs": 5, "endMs": 5 }] }),
            "A clip has invalid boundaries.",
        ),
        (
            json!({ "revision": 2, "clips": [{ "id": "x", "startMs": 0, "endMs": 20000 }] }),
            "A clip has invalid boundaries.",
        ),
        (
            json!({ "revision": 2, "clips": [{ "id": "x", "kind": "title", "startMs": 0, "endMs": 10 }] }),
            "Unknown timeline item.",
        ),
        (
            json!({ "revision": 2, "clips": [{ "id": "x", "startMs": 0, "endMs": 10, "narration": "no" }] }),
            "Only a cut-in holds narration.",
        ),
    ] {
        let refused = client.put(&at("clips"), body).await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{said}");
        assert_eq!(error_of(&refused), said);
    }

    // A respelled word, then the heading.
    let fixed = client
        .put(
            &at("corrections"),
            json!({ "revision": 2, "word": "w00001", "text": "I'd" }),
        )
        .await
        .json();
    assert_eq!(fixed["corrections"], json!({ "w00001": "I'd" }), "{fixed}");
    assert_eq!(fixed["revision"], 3);
    let unknown = client
        .put(
            &at("corrections"),
            json!({ "revision": 3, "word": "w99999", "text": "x" }),
        )
        .await;
    assert_eq!(error_of(&unknown), "That word is not in the transcript.");
    let headed = client
        .put(
            &at("heading"),
            json!({ "revision": 3, "heading": "The night of the call" }),
        )
        .await
        .json();
    assert_eq!(headed["heading"], "The night of the call", "{headed}");
    assert_eq!(headed["revision"], 4);
    let two_lines = client
        .put(&at("heading"), json!({ "revision": 4, "heading": "a\nb" }))
        .await;
    assert_eq!(
        error_of(&two_lines),
        "Keep the heading to one line of up to 300 characters."
    );

    // The versions: the script before the first edit, then this person's edits merged into one.
    let versions = client.get(&at("versions")).await.json();
    let versions = versions.as_array().unwrap().clone();
    assert_eq!(versions.len(), 2, "{versions:?}");
    assert_eq!(versions[0]["author"], "before");
    assert_eq!(versions[1]["author"], "you");
    let line = versions[1]["summary"].as_str().unwrap().to_lowercase();
    assert!(line.contains("heading changed"), "{line}");
    assert!(line.contains("spelling fixed"), "{line}");
    let first = versions[0]["id"].as_str().unwrap().to_owned();
    assert!(dir.join("versions").join(format!("{first}.json")).is_file());
    let snapshot = client.get(&at(&format!("versions/{first}"))).await.json();
    assert_eq!(
        snapshot,
        json!({ "clips": [{ "id": "c1", "startMs": 0, "endMs": 10000 }], "corrections": {}, "heading": null })
    );
    let bad = client.get(&at("versions/xyz")).await;
    assert_eq!(error_of(&bad), "Unknown version.");
    let gone = client.get(&at("versions/0000-aaaa")).await;
    assert_eq!(error_of(&gone), "That version is missing.");

    // Restored: the cut as it was, a new revision, and a version of its own.
    let stale = client
        .post(
            &at(&format!("versions/{first}/restore")),
            json!({ "revision": 3 }),
        )
        .await;
    assert_eq!(error_of(&stale), "This script changed. Reload it.");
    let restored = client
        .post(
            &at(&format!("versions/{first}/restore")),
            json!({ "revision": 4 }),
        )
        .await;
    assert_eq!(restored.status, StatusCode::OK, "{}", restored.text());
    let restored = restored.json();
    assert_eq!(restored["revision"], 5);
    assert_eq!(
        restored["clips"],
        json!([{ "id": "c1", "startMs": 0, "endMs": 10000 }])
    );
    assert!(restored.get("heading").is_none(), "{restored}");
    assert_eq!(restored["corrections"], json!({}));
    assert_eq!(restored["status"], "unwritten");
    let versions = client.get(&at("versions")).await.json();
    assert_eq!(versions.as_array().unwrap().len(), 3, "{versions}");
    assert_eq!(read_json(&dir.join("versions/index.json")), versions);
}

// ── Two machines ──

#[tokio::test]
async fn missing_script_body_waits_but_a_replacement_is_read_immediately() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let key = format!("{SCRIPT_KEYS}scripts/{SCRIPT}/body/missing");
    world.lock().unwrap().scripts.insert(
        SCRIPT.to_owned(),
        json!({"scriptId": SCRIPT, "rev": 1, "title": "Interview", "bodyKey": key}),
    );
    let checks = || {
        world
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|(name, _)| name == "scripts:getScript")
            .count()
    };
    script_cloud::sync_round(&client.app, true).await;
    assert_eq!(checks(), 1);
    script_cloud::sync_round(&client.app, true).await;
    assert_eq!(checks(), 1);
    {
        let mut world = world.lock().unwrap();
        let key = format!("{SCRIPT_KEYS}scripts/{SCRIPT}/body/restored");
        world.scripts.get_mut(SCRIPT).unwrap()["bodyKey"] = json!(key);
        let body = serde_json::to_vec(&bun_script(SCRIPT, "Interview")).unwrap();
        world.objects.insert(key, body);
    }
    script_cloud::sync_round(&client.app, true).await;
    assert!(script_dir(&client, SCRIPT).join("script.json").is_file());
}

#[tokio::test]
async fn script_routes_keep_json_errors_and_check_who_can_stop_a_share() {
    let _turn = SERIAL.lock().await;
    let home = Home::new();
    let client = Client::open(&home);
    put_script(&client, &bun_script(SCRIPT, "Interview"));
    let path = format!("/api/script/scripts/{SCRIPT}/share/cancel");
    assert_eq!(
        client.post(&path, json!({})).await.json()["cancelled"],
        false
    );
    let blank = client.post("/api/script/unlinked", Value::Null).await;
    assert_eq!(blank.json(), json!([]));
    for (kind, body, expected) in [
        (
            "text/plain",
            "{}".into(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
        ("application/json", "{".into(), StatusCode::BAD_REQUEST),
        (
            "application/json",
            " ".repeat((2 << 20) + 1),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ] {
        let answer = client
            .send(
                axum::http::Request::builder()
                    .method(Method::POST)
                    .uri("/api/script/unlinked")
                    .header(header::HOST, common::HOST)
                    .header("x-edit-token", &client.token)
                    .header(header::CONTENT_TYPE, kind)
                    .body(axum::body::Body::from(body))
                    .unwrap(),
            )
            .await;
        assert_eq!(answer.status, expected, "{}", answer.text());
    }
    client.app.store.signed.set(Some(Default::default()), None);
    for action in ["share", "review/notes", "share/cancel"] {
        let route = format!("/api/script/scripts/{SCRIPT}/{action}");
        let answer = client.post(&route, json!({})).await;
        assert_eq!(
            answer.status,
            StatusCode::FORBIDDEN,
            "{route} gave {}",
            answer.text()
        );
    }
}

#[tokio::test]
async fn script_transfers_retry_small_files_and_keep_link_secrets_out_of_errors() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let app = &client.app;
    let path = home.path().join("words.json");
    let contents = br#"{"text":"the entire file"}"#;
    std::fs::write(&path, contents).unwrap();
    let key = format!("{SCRIPT_KEYS}scripts/{SCRIPT}/words.json");
    assert!(script_cloud::get_bytes(app, &key).await.unwrap().is_none());
    world.lock().unwrap().refuse_put = Some(StatusCode::SERVICE_UNAVAILABLE);
    let saved = script_cloud::put_file(app, SCRIPT, &key, &path, None)
        .await
        .unwrap();
    assert_eq!(saved, contents.len() as u64);
    assert_eq!(world.lock().unwrap().objects[&key], contents);
    world.lock().unwrap().interrupt_read = true;
    let err = script_cloud::get_bytes(app, &key).await.unwrap_err();
    assert!(err.temporary && err.offline, "{err}");
    assert!(!err.message.contains("private-token"), "{err}");
    world.lock().unwrap().interrupt_read = false;
    assert_eq!(
        script_cloud::get_bytes(app, &key).await.unwrap().unwrap(),
        contents
    );
    world.lock().unwrap().refuse_put = Some(StatusCode::FORBIDDEN);
    let denied = script_cloud::put_file(app, SCRIPT, &key, &path, None)
        .await
        .unwrap_err();
    assert!(
        !denied.temporary && denied.message.contains("403"),
        "{denied}"
    );
    assert!(
        script_cloud::put_file(app, SCRIPT, "edit/footage", &path, None)
            .await
            .is_err()
    );
    assert!(
        script_cloud::put_bytes(app, "edit/footage", vec![], "text/plain")
            .await
            .is_err()
    );
    assert!(!world.lock().unwrap().objects.contains_key("edit/footage"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_machines_share_a_script_through_the_cloud_under_its_lock() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let (home_a, home_b) = (Home::new(), Home::new());
    let a = open(&home_a, &base);
    let b = open(&home_b, &base);
    let holder_a = a.app.cloud_projects.holder().to_owned();
    let holder_b = b.app.cloud_projects.holder().to_owned();
    assert_ne!(holder_a, holder_b);
    let lock_key = format!("{LOCK_PREFIX}{SCRIPT}");
    let holds = |holder: &str| {
        world
            .lock()
            .unwrap()
            .locks
            .get(&lock_key)
            .is_some_and(|lock| lock.holder == holder && lock.until > now_ms())
    };
    let rev = || {
        world
            .lock()
            .unwrap()
            .scripts
            .get(SCRIPT)
            .map_or(0, |row| row["rev"].as_i64().unwrap_or(0))
    };

    // A has the script open: pushed under A's lock, its body on R2 and the commit in Convex.
    let dir_a = put_script(&a, &bun_script(SCRIPT, "Interview with Jane"));
    let page_a = view(&a, SCRIPT, "page-a");
    let opened = a
        .post(
            &format!("/api/script/scripts/{SCRIPT}/open"),
            json!({ "client": "page-a" }),
        )
        .await;
    assert_eq!(opened.status, StatusCode::OK, "{}", opened.text());
    assert_eq!(opened.json()["writable"], true);
    start_sync(&a);
    start_sync(&b);
    until("A's first push", || rev() == 1).await;
    until("A holds the lock", || holds(&holder_a)).await;
    let body_key = {
        let world = world.lock().unwrap();
        let row = &world.scripts[SCRIPT];
        assert_eq!(row["title"], "Interview with Jane");
        assert_eq!(row["summary"]["wordCount"], 3, "{row}");
        let key = row["bodyKey"].as_str().unwrap().to_owned();
        assert!(
            key.starts_with(&format!("{SCRIPT_KEYS}scripts/{SCRIPT}/body/1-")),
            "{key}"
        );
        let body: Value = serde_json::from_slice(&world.objects[&key]).unwrap();
        assert_eq!(body["keptByBun"], json!({ "field": [1, 2] }));
        key
    };
    until("A's ledger", || {
        std::fs::read_to_string(data_of(&a).join("cloud/ledger.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .is_some_and(|ledger| ledger["scripts"][SCRIPT]["rev"] == 1)
    })
    .await;
    until("A keeps its lock's token", || {
        std::fs::read_to_string(data_of(&a).join("cloud/locks.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .is_some_and(|tokens| tokens[SCRIPT].is_string())
    })
    .await;

    // B brings it down and lists it; opened there it's read-only while A has it.
    let dir_b = script_dir(&b, SCRIPT);
    until("B pulls it", || dir_b.join("script.json").is_file()).await;
    assert_eq!(
        read_json(&dir_b.join("script.json"))["keptByBun"],
        json!({ "field": [1, 2] })
    );
    let listed = rows(&b).await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["title"], "Interview with Jane");
    let page_b = view(&b, SCRIPT, "page-b");
    until("B sees A holds it", || {
        b.app.script.locks.state(SCRIPT) == Some(LockState::Elsewhere)
    })
    .await;
    let status = b
        .post(
            &format!("/api/script/scripts/{SCRIPT}/open"),
            json!({ "client": "page-b" }),
        )
        .await
        .json();
    assert_eq!(status["writable"], false, "{status}");
    assert!(status["holder"].is_string(), "{status}");
    let locked = b
        .put(
            &format!("/api/script/scripts/{SCRIPT}/title"),
            json!({ "title": "Too soon" }),
        )
        .await;
    assert_eq!(locked.status, StatusCode::LOCKED, "{}", locked.text());
    assert!(
        error_of(&locked).ends_with("is editing this script, so it's read-only here until they close it (or you take over)."),
        "{}",
        locked.text()
    );

    // Repeating an unchanged round must not write the same revision again.
    let writes = |client: &Client| {
        client
            .app
            .script
            .sync
            .ledger_writes
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    assert!(script_cloud::sync_round(&a.app, true).await);
    assert!(script_cloud::sync_round(&b.app, true).await);
    assert_eq!(writes(&a), 2, "one pending attempt and one confirmation");
    assert_eq!(writes(&b), 1, "one write for the downloaded revision");

    // A renames it: pushed as rev 2, B takes it, and the old body leaves R2.
    let renamed = a
        .put(
            &format!("/api/script/scripts/{SCRIPT}/title"),
            json!({ "title": "Second title" }),
        )
        .await;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.text());
    until("A's second push", || rev() == 2).await;
    until("B pulls rev 2", || {
        std::fs::read_to_string(dir_b.join("script.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .is_some_and(|script| script["title"] == "Second title")
    })
    .await;
    // B can finish pulling before A's separate delete request reaches R2.
    until("A removes the old body", || {
        !world.lock().unwrap().objects.contains_key(&body_key)
    })
    .await;

    // B takes over: B may write, A can't, and B's change comes to A.
    let taken = b
        .post(&format!("/api/script/scripts/{SCRIPT}/takeover"), json!({}))
        .await;
    assert_eq!(taken.status, StatusCode::OK, "{}", taken.text());
    assert_eq!(taken.json()["writable"], true, "{}", taken.text());
    assert_eq!(taken.json()["holder"], Value::Null);
    assert!(holds(&holder_b));
    let by_b = b
        .put(
            &format!("/api/script/scripts/{SCRIPT}/title"),
            json!({ "title": "Third title" }),
        )
        .await;
    assert_eq!(by_b.status, StatusCode::OK, "{}", by_b.text());
    until("B's push", || rev() == 3).await;
    until("A sees B took it", || {
        a.app.script.locks.state(SCRIPT) == Some(LockState::Elsewhere)
    })
    .await;
    until("A pulls rev 3", || {
        read_json(&dir_a.join("script.json"))["title"] == "Third title"
    })
    .await;
    let refused = a
        .put(
            &format!("/api/script/scripts/{SCRIPT}/title"),
            json!({ "title": "Mine again" }),
        )
        .await;
    assert_eq!(refused.status, StatusCode::LOCKED, "{}", refused.text());
    assert!(world.lock().unwrap().scripts[SCRIPT]["updatedBy"].is_string());

    // B deletes it: gone from the cloud (its files too) and from A.
    drop(page_a);
    drop(page_b);
    let deleted = b.delete(&format!("/api/script/scripts/{SCRIPT}")).await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.text());
    until("the cloud's delete", || {
        let world = world.lock().unwrap();
        world.scripts[SCRIPT]["deletedAt"].is_number()
            && !world
                .objects
                .keys()
                .any(|key| key.starts_with(&format!("{SCRIPT_KEYS}scripts/{SCRIPT}/")))
    })
    .await;
    until("A deletes it too", || !dir_a.exists()).await;
    assert!(rows(&a).await.is_empty());
    assert!(world.lock().unwrap().unsigned.is_empty());
    a.app.script.sync.stop();
    b.app.script.sync.stop();
}

// ── The preview ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_preview_reads_a_pasted_script_a_doc_and_a_compilation() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    world.lock().unwrap().docs.insert(
        DOC.to_owned(),
        ("INTERRO Jane Doe".to_owned(), DOC_HTML.to_owned()),
    );
    let home = Home::new();
    let client = open(&home, &base);

    // A Doc, read through the relay's Google gateway with the person's sign-in.
    let doc = client
        .post(
            "/api/scripts/preview",
            json!({ "url": format!("https://docs.google.com/document/d/{DOC}/edit") }),
        )
        .await;
    assert_eq!(doc.status, StatusCode::OK, "{}", doc.text());
    let doc = doc.json();
    assert_eq!(doc["title"], "INTERRO Jane Doe", "{doc}");
    assert_eq!(doc["files"], 1, "{doc}");
    assert_eq!(doc["footage"], 2, "{doc}");
    assert_eq!(doc["narration"], 2, "{doc}");
    assert_eq!(doc["seconds"], 28, "{doc}");
    assert_eq!(doc["style"], "interrogation", "{doc}");

    // The same script pasted: no title of its own (only a Doc's <title> names one, as Bun's parse reads it).
    let pasted = client
        .post("/api/scripts/preview", json!({ "url": PASTED }))
        .await;
    assert_eq!(pasted.status, StatusCode::OK, "{}", pasted.text());
    let pasted = pasted.json();
    assert_eq!(pasted["files"], 1, "{pasted}");
    assert_eq!(pasted["footage"], 2, "{pasted}");
    assert_eq!(pasted["narration"], 2, "{pasted}");
    assert_eq!(pasted["seconds"], 28, "{pasted}");
    assert_eq!(pasted["title"], "", "{pasted}");
    assert_eq!(pasted["style"], "interrogation", "{pasted}");

    // A compilation of two videos, each played whole.
    let compilation = client
        .post(
            "/api/scripts/preview",
            json!({ "url": "Case 1: https://www.youtube.com/watch?v=abcdefghijk\nCase 2: https://youtu.be/bbbbbbbbbbb" }),
        )
        .await;
    assert_eq!(compilation.status, StatusCode::OK, "{}", compilation.text());
    let compilation = compilation.json();
    assert_eq!(compilation["title"], "Compilation", "{compilation}");
    assert_eq!(compilation["files"], 2, "{compilation}");
    assert_eq!(compilation["footage"], 2, "{compilation}");
    assert_eq!(compilation["whole"], 2, "{compilation}");
    assert_eq!(compilation["narration"], 0, "{compilation}");
    assert_eq!(compilation["seconds"], 0, "{compilation}");

    // What isn't a script.
    let nothing = client
        .post("/api/scripts/preview", json!({ "url": "hello there" }))
        .await;
    assert_eq!(nothing.status, StatusCode::BAD_REQUEST);
    assert!(
        error_of(&nothing).starts_with("Paste Google Docs scripts"),
        "{}",
        nothing.text()
    );
    let shapeless = client.post("/api/scripts/preview", json!({})).await;
    assert_eq!(
        shapeless.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        shapeless.text()
    );
    let number = client
        .post("/api/scripts/preview", json!({ "url": 5 }))
        .await;
    assert_eq!(
        number.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        number.text()
    );
    assert!(world.lock().unwrap().unsigned.is_empty());
}

// ── Footage streamed to the cloud ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_youtube_original_goes_to_r2_once_and_is_read_from_there_after() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("video.mp4");
    let bytes: Vec<u8> = (0..300_000_u32).map(|at| (at % 251) as u8).collect();
    std::fs::write(&source, &bytes).unwrap();
    let ytdlp = fake_ytdlp(&client, &source);
    let dir = script_dir(&client, SCRIPT);
    std::fs::create_dir_all(&dir).unwrap();

    let url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
    let report: Arc<dyn Fn(u32) + Send + Sync> = Arc::new(|percent| assert!(percent <= 100));
    let original = streamed::from_youtube(&client.app, &dir, url, Some(report))
        .await
        .unwrap();
    let name = "A Test Video [dQw4w9WgXcQ].mp4";
    let key = format!("edit/originals/youtube/dQw4w9WgXcQ/{name}");
    assert_eq!(original.source, "youtube:dQw4w9WgXcQ");
    assert_eq!(original.key, key);
    assert_eq!(original.name, name);
    assert_eq!(original.size, bytes.len() as u64);
    assert!(
        original.url.starts_with(&format!("{base}/r2/")),
        "{}",
        original.url
    );
    let here = original.here.clone().unwrap();
    assert_eq!(here, dir.join(".originals/youtube-dQw4w9WgXcQ").join(name));
    assert_eq!(std::fs::read(&here).unwrap(), bytes);
    {
        let world = world.lock().unwrap();
        assert_eq!(world.objects.get(&key), Some(&bytes));
        let record = &world.media["youtube:dQw4w9WgXcQ"];
        assert_eq!(record["originalReady"], true, "{record}");
        assert_eq!(record["originalKey"], key.as_str());
        assert_eq!(record["size"], bytes.len());
        assert_eq!(record["name"], name);
    }
    assert_eq!(
        read_json(&dir.join("edit-shared.json")),
        json!([{ "source": "youtube:dQw4w9WgXcQ", "key": key, "file": format!(".originals/youtube-dQw4w9WgXcQ/{name}") }])
    );

    // Another script of the same video reads the cloud's copy: nothing is downloaded again.
    std::fs::remove_file(&ytdlp).unwrap();
    let other = script_dir(&client, "1d1f2a3b-4c5d-4e6f-8a9b-0c1d2e3f4a5b");
    std::fs::create_dir_all(&other).unwrap();
    let again = streamed::from_youtube(&client.app, &other, url, None)
        .await
        .unwrap();
    assert_eq!(again.key, key);
    assert!(again.here.is_none());
    assert!(!other.join(".originals").exists());
    assert_eq!(
        read_json(&other.join("edit-shared.json"))[0]["file"],
        Value::Null
    );

    // Edit's own copy is what a style reference is heard from, never YouTube: the whole one here (not one being
    // downloaded), else the cloud's, and none for a video Edit doesn't have.
    let partial = here.with_extension("downloading-0a1b.mp4");
    std::fs::write(&partial, b"half").unwrap();
    assert_eq!(
        streamed::own_copy(&client.app, "dQw4w9WgXcQ")
            .await
            .as_deref(),
        Some(here.to_str().unwrap())
    );
    std::fs::remove_file(&here).unwrap();
    let cloud = streamed::own_copy(&client.app, "dQw4w9WgXcQ")
        .await
        .unwrap();
    assert!(cloud.starts_with(&format!("{base}/r2/")), "{cloud}");
    assert!(streamed::own_copy(&client.app, "aaaaaaaaaaa")
        .await
        .is_none());

    // Not a YouTube link.
    let wrong =
        streamed::from_youtube(&client.app, &other, "https://example.com/v.mp4", None).await;
    assert_eq!(
        wrong.err().as_deref(),
        Some("https://example.com/v.mp4 isn't a YouTube video link.")
    );
}

/// Dec 24: a script made from 21 Drive videos kept all 31 GB of them on a full Mac as "only on this computer", though
/// each had gone to Edit's originals beside its import: nothing had noted it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn drive_recordings_the_cloud_has_leave_the_computer_and_come_back() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let (app, data) = (&client.app, data_of(&client));
    let ids = ["1driveAAAAAAAAAA", "1driveBBBBBBBBBB", "1driveCCCCCCCCCC"];
    let bytes: Vec<u8> = (0..90_000_u32).map(|at| (at % 251) as u8).collect();
    let mut script = bun_script(SCRIPT, "Case");
    script["sourceKind"] = json!("compilation");
    let dir = put_script(&client, &script);
    std::fs::create_dir_all(dir.join("compilation")).unwrap();
    let videos: Vec<Value> = ids
        .iter()
        .map(|id| json!({ "url": format!("https://drive.google.com/file/d/{id}/view"), "title": id }))
        .collect();
    std::fs::write(
        dir.join("compilation/videos.json"),
        json!({ "videos": videos, "skipped": [] }).to_string(),
    )
    .unwrap();
    let file = |at: usize| dir.join(format!("compilation/{at:02}.mp4"));
    let key = |at: usize| format!("edit/originals/drive/{0}/{0}.mp4", ids[at]);
    for at in 0..3 {
        std::fs::write(file(at), &bytes).unwrap();
    }
    {
        // The first is there whole; the second is another version of it; the third is still going up.
        let mut world = world.lock().unwrap();
        world.objects.insert(key(0), bytes.clone());
        world.objects.insert(key(1), bytes[1..].to_vec());
        for (at, ready) in [(0, true), (1, true), (2, false)] {
            let source = format!("drive:{}", ids[at]);
            world.media.insert(
                source.clone(),
                json!({ "source": source, "name": "v.mp4", "originalKey": key(at), "originalReady": ready, "size": bytes.len() }),
            );
        }
    }
    start_sync(&client);
    until("the script is in the cloud", || {
        app.script.sync.rev_of(&data, SCRIPT).is_some()
    })
    .await;
    let kept = storage::clean_one(app, &data, SCRIPT).unwrap();
    assert_eq!(kept.files, 0, "{:?}", kept.kept);

    let mut asked = HashMap::new();
    assert_eq!(storage::note_drive(app, &data, &mut asked).await, 1);
    assert_eq!(
        read_json(&dir.join("edit-shared.json")),
        json!([{ "source": format!("drive:{}", ids[0]), "key": key(0), "file": "compilation/00.mp4" }])
    );
    let cleaned = storage::clean_one(app, &data, SCRIPT).unwrap();
    assert_eq!((cleaned.files, cleaned.bytes), (1, bytes.len() as u64));
    assert!(!file(0).exists() && file(1).exists() && file(2).exists());

    // The third lands. It isn't asked about again at once, and is once it has waited.
    {
        let mut world = world.lock().unwrap();
        world.objects.insert(key(2), bytes.clone());
        world.media.get_mut(&format!("drive:{}", ids[2])).unwrap()["originalReady"] = json!(true);
    }
    assert_eq!(storage::note_drive(app, &data, &mut asked).await, 0);
    asked.clear();
    assert_eq!(storage::note_drive(app, &data, &mut asked).await, 1);

    // What's needed again comes from Edit's originals, not Drive.
    let missing = storage::recordings(app, &data, SCRIPT, None).await.unwrap();
    assert_eq!(missing, Vec::<String>::new());
    assert_eq!(std::fs::read(file(0)).unwrap(), bytes);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_script_from_a_youtube_video_imports_its_footage_preview_and_words() {
    if !media_tools() {
        eprintln!("skipped: FFmpeg and FFprobe aren't on this machine");
        return;
    }
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let scratch = tempfile::tempdir().unwrap();
    let video = test_video(scratch.path());
    fake_ytdlp(&client, &video);
    // The on-device recogniser, as edit-speech answers.
    let helper = scratch.path().join("edit-speech");
    common::program::test_program(&helper, "#!/bin/sh\necho 'speech: 50%' >&2\necho '{\"words\":[{\"text\":\"hello\",\"start\":0.1,\"end\":0.4},{\"text\":\"there\",\"start\":0.5,\"end\":0.9}],\"language\":\"en-US\",\"ms\":12}'\n");
    speech::use_helper(Some(helper));

    // Refused before anything is made.
    let not_youtube = client
        .post(
            "/api/script/scripts/youtube",
            json!({ "url": "https://example.com/v" }),
        )
        .await;
    assert_eq!(
        not_youtube.status,
        StatusCode::BAD_REQUEST,
        "{}",
        not_youtube.text()
    );
    let person = client
        .post(
            "/api/script/scripts/youtube",
            json!({ "url": "https://youtu.be/aBcDeFgHiJk", "person": true }),
        )
        .await;
    assert_eq!(person.status, StatusCode::BAD_REQUEST);
    assert_eq!(error_of(&person), "Choose a channel for this script.");

    let made = client
        .post(
            "/api/script/scripts/youtube",
            json!({ "url": "http://youtu.be/aBcDeFgHiJk", "title": "Bodycam test", "build": "Keep it short" }),
        )
        .await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.text());
    let made = made.json();
    let id = made["id"].as_str().unwrap().to_owned();
    assert_eq!(made["title"], "Bodycam test");
    assert_eq!(made["sourceUrl"], "https://youtu.be/aBcDeFgHiJk");
    assert_eq!(made["importStatus"], "processing");
    assert_eq!(made["kind"], "interrogation");
    assert_eq!(made["firstBuild"], json!({ "note": "Keep it short" }));
    let dir = script_dir(&client, &id);
    assert_eq!(read_json(&dir.join("test.json"))["test"], true);

    let mut last = Value::Null;
    until("the import ends", || {
        last = read_json(&dir.join("script.json"));
        last["status"] == "ready" || last["status"] == "error"
    })
    .await;
    speech::use_helper(None);
    assert_eq!(last["status"], "ready", "{last}");
    assert_eq!(last["progress"], 100);
    assert_eq!(last["rough"], true);
    assert!(dir.join("peaks.bin").metadata().unwrap().len() > 0);
    assert_eq!(last["overview"].as_array().unwrap().len(), 800);
    let words = last["words"].as_array().unwrap();
    assert_eq!(words.len(), 2, "{last}");
    assert_eq!(words[0]["id"], "w00000");
    assert_eq!(words[0]["text"], "hello");
    assert_eq!(words[0]["startMs"], 100.0);
    assert_eq!(words[1]["endMs"], 900.0);
    let duration = last["durationMs"].as_f64().unwrap();
    assert!((1500.0..=2600.0).contains(&duration), "{duration}");
    assert_eq!(last["clips"].as_array().unwrap().len(), 1);
    assert!(dir.join("proxy.mp4").is_file());
    assert!(dir.join("transcript/whole/transcript.json").is_file());
    assert!(world.lock().unwrap().media["youtube:aBcDeFgHiJk"]["originalReady"] == true);
    until_async("the import leaves the progress list", || async {
        client.get("/api/script/progress").await.json() == json!([])
    })
    .await;
    // Made with a first build: it started by itself once the import was ready, with the request it was made with,
    // and was taken off the script so nothing starts it again.
    let data = data_of(&client);
    until("its first build has run", || {
        client
            .app
            .script
            .jobs
            .status(&data, &id)
            .is_some_and(|job| job["running"] == false)
    })
    .await;
    assert!(read_json(&dir.join("script.json"))
        .get("firstBuild")
        .is_none());
    let chat = read_json(&dir.join("chat.json"));
    let asked: Vec<&Value> = chat
        .as_array()
        .unwrap()
        .iter()
        .filter(|turn| turn["role"] == "producer")
        .collect();
    assert_eq!(asked.len(), 1, "{chat}");
    assert_eq!(asked[0]["text"], "Build the script. Keep it short");
    let detail = client
        .get(&format!("/api/script/scripts/{id}"))
        .await
        .json();
    assert!(detail.get("firstBuild").is_none(), "{detail}");
    assert!(detail["proxyPath"].as_str().unwrap().ends_with("proxy.mp4"));
    let preview = client.get(&format!("/api/script/scripts/{id}/proxy")).await;
    assert_eq!(preview.status, StatusCode::OK);
    assert_eq!(preview.bytes, std::fs::read(dir.join("proxy.mp4")).unwrap());
}

// ── Trello and Google Docs ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn trello_and_google_docs_answer_through_the_relay() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let dir = put_script(&client, &bun_script(SCRIPT, "Interview with Jane"));

    // A list's cards, each read for what a script needs; a script made already is marked.
    let raw = client.get("/api/script/trello/raw").await;
    assert_eq!(raw.status, StatusCode::OK, "{}", raw.text());
    let raw = raw.json();
    assert_eq!(raw["list"], "Raw Channels");
    let cards = raw["cards"].as_array().unwrap();
    assert_eq!(cards.len(), 2, "{raw}");
    assert_eq!(cards[0]["id"], "c1");
    assert_eq!(cards[0]["kind"], "case");
    assert_eq!(
        cards[0]["footage"],
        "https://drive.google.com/drive/folders/1FolderAbCdEfGhIjK"
    );
    assert_eq!(cards[0]["article"], "https://news.example.com/2026/stop");
    assert_eq!(cards[0]["problem"], Value::Null);
    assert_eq!(cards[0]["scripted"], false);
    assert_eq!(cards[0]["boardName"], "Cases");
    assert_eq!(cards[1]["id"], "c3");
    assert_eq!(cards[1]["scripted"], true);
    assert_eq!(
        cards[1]["footage"],
        format!("https://drive.google.com/file/d/{FOOTAGE}/view")
    );
    let other = client.get("/api/script/trello/other").await;
    assert_eq!(other.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        error_of(&other),
        "Choose the Raw Channels list or the compilation list."
    );

    // A pasted card: a compilation of its videos.
    let card = client
        .post(
            "/api/script/trello/card",
            json!({ "link": "https://trello.com/c/AbCdEf12/two-stops" }),
        )
        .await;
    assert_eq!(card.status, StatusCode::OK, "{}", card.text());
    let card = card.json();
    assert_eq!(card["kind"], "compilation", "{card}");
    assert_eq!(card["videos"], 2);
    assert_eq!(card["reuses"], 0);
    assert_eq!(card["lines"].as_array().unwrap().len(), 2);
    let unknown = client
        .post(
            "/api/script/trello/card",
            json!({ "link": "https://trello.com/c/ZzZzZz99/gone" }),
        )
        .await;
    assert_eq!(error_of(&unknown), "That card isn't on Trello.");
    let not_trello = client
        .post(
            "/api/script/trello/card",
            json!({ "link": "https://example.com" }),
        )
        .await;
    assert_eq!(
        error_of(&not_trello),
        "That isn't a card's link: open the card on Kanban or Trello and copy its link."
    );

    // The same card by its link on Kanban.
    let there = "https://kanban.spheceo.com/b/BoArD123/a-board?card=AbCdEf12";
    let same = client
        .post("/api/script/trello/card", json!({ "link": there }))
        .await;
    assert_eq!(same.json()["url"], card["url"], "{}", same.text());
    assert_eq!(same.json()["lines"], card["lines"]);

    // A card moved to another list; a list the board doesn't have says which it has.
    let moved = client
        .post(
            "/api/script/trello/move",
            json!({ "link": "https://trello.com/c/AbCdEf12/two-stops", "list": "Scripted" }),
        )
        .await;
    assert_eq!(moved.status, StatusCode::OK, "{}", moved.text());
    assert_eq!(moved.json()["list"], "Scripted");
    assert_eq!(
        world.lock().unwrap().moves,
        vec![json!({ "card": "AbCdEf12", "list": "Scripted" })]
    );
    let nowhere = client
        .post(
            "/api/script/trello/move",
            json!({ "link": "https://trello.com/c/AbCdEf12/two-stops", "list": "Nope" }),
        )
        .await;
    assert_eq!(
        error_of(&nowhere),
        "No list by that name on the card's board. Its lists are: Raw Channels, Scripted."
    );

    // Exported to a new Doc in the "scripts" folder (made the first time), shared by link.
    let docx = base64::engine::general_purpose::STANDARD.encode(b"PK-fake-docx bytes");
    let exported = client
        .post(
            &format!("/api/script/scripts/{SCRIPT}/docs"),
            json!({ "docx": docx.as_str(), "draft": false }),
        )
        .await;
    assert_eq!(exported.status, StatusCode::OK, "{}", exported.text());
    let exported = exported.json();
    let doc_id = "1DocExport000001";
    assert_eq!(
        exported,
        json!({
            "id": doc_id,
            "url": format!("https://docs.google.com/document/d/{doc_id}/edit"),
            "name": "Interview with Jane",
            "draft": false,
            "createdAt": "2026-12-14T10:00:00.000Z",
            "state": "live"
        })
    );
    {
        let world = world.lock().unwrap();
        assert_eq!(world.folder.as_deref(), Some("folder1"));
        let made = &world.exported[0];
        assert_eq!(
            made["appProperties"],
            json!({ SCRIPT_PROPERTY: SCRIPT, KIND_PROPERTY: "script" })
        );
        assert_eq!(made["parents"], json!(["folder1"]));
        assert_eq!(made["mimeType"], "application/vnd.google-apps.document");
        assert_eq!(made["docx"], true);
    }
    let saved = read_json(&dir.join("script.json"));
    assert_eq!(saved["docExport"]["id"], doc_id, "{saved}");
    assert_eq!(saved["docExport"]["revision"], 1);
    assert_eq!(saved["revision"], 2);
    // A draft isn't remembered as the script's Doc.
    let draft = client
        .post(
            &format!("/api/script/scripts/{SCRIPT}/docs"),
            json!({ "docx": docx.as_str(), "draft": true }),
        )
        .await
        .json();
    assert_eq!(draft["name"], "(DRAFT) Interview with Jane");
    assert_eq!(draft["draft"], true);
    assert_eq!(
        read_json(&dir.join("script.json"))["docExport"]["id"],
        doc_id
    );
    let empty = client
        .post(
            &format!("/api/script/scripts/{SCRIPT}/docs"),
            json!({ "docx": "" }),
        )
        .await;
    assert_eq!(error_of(&empty), "That script is too large to export.");

    // The Docs exported from it, and the comments left on the latest.
    let listed = client
        .get(&format!("/api/script/scripts/{SCRIPT}/docs"))
        .await
        .json();
    let listed = listed.as_array().unwrap().clone();
    assert_eq!(listed.len(), 2, "{listed:?}");
    assert_eq!(listed[0]["id"], doc_id);
    assert_eq!(listed[0]["draft"], false);
    assert_eq!(listed[1]["draft"], true);
    let comments = client
        .get(&format!("/api/script/scripts/{SCRIPT}/docs/comments"))
        .await;
    assert_eq!(comments.status, StatusCode::OK, "{}", comments.text());
    let comments = comments.json();
    assert_eq!(comments["doc"], doc_id);
    assert_eq!(comments["comments"][0]["content"], "Tighten this part");
    let theirs = client
        .get(&format!(
            "/api/script/scripts/{SCRIPT}/docs/1OtherDocAbCdEfGh/comments"
        ))
        .await;
    assert_eq!(
        error_of(&theirs),
        "That Doc is not one of this script's exports."
    );
    let which = client
        .get(&format!("/api/script/scripts/{SCRIPT}/docs/short/comments"))
        .await;
    assert_eq!(error_of(&which), "Which Doc?");
    assert!(world.lock().unwrap().unsigned.is_empty());
}

// ── A project's script and research ──

const FIRST_CUT_IN: &str = "The detective walked into the room and sat beside the door.";
const SECOND_CUT_IN: &str = "She reached for the notebook and asked him about the letter.";

async fn recording_project(client: &Client, home: &Home, world: &Shared) -> String {
    let cached = home.path().join("media").join("drive").join(FOOTAGE);
    std::fs::create_dir_all(&cached).unwrap();
    test_video(&cached);
    {
        let mut world = world.lock().unwrap();
        world
            .docs
            .insert(FOOTAGE.to_owned(), ("source.mp4".to_owned(), String::new()));
        let html = format!(
            r#"<html><body><p>{FIRST_CUT_IN}</p><p><a href="https://drive.google.com/file/d/{FOOTAGE}/view">(00:00 - 00:01)</a></p><p>{SECOND_CUT_IN}</p></body></html>"#
        );
        world
            .docs
            .insert(DOC.to_owned(), ("An interview".to_owned(), html));
    }
    edit_server::script_import::register(&client.app);
    let made = client
        .post(
            "/api/projects",
            json!({"name": "The interview", "style": "interrogation"}),
        )
        .await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.text());
    made.json()["project"]["id"].as_str().unwrap().to_owned()
}

async fn recording_upload(client: &Client, id: &str, bytes: Vec<u8>) -> common::Answer {
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!(
            "/api/projects/{id}/upload?name=narrator.wav&size={}",
            bytes.len()
        ))
        .header(header::HOST, common::HOST)
        .header("x-edit-token", &client.token)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(Body::from(bytes))
        .unwrap();
    client.send(request).await
}

async fn finish_recording_import(client: &Client, id: &str, error: Option<String>) -> Value {
    let attached = client
        .post(
            &format!("/api/projects/{id}/script"),
            json!({"url": format!("https://docs.google.com/document/d/{DOC}/edit"), "recording_error": error}),
        )
        .await;
    assert_eq!(attached.status, StatusCode::OK, "{}", attached.text());
    let ended = poll_for(
        // `import_speed` waits on a slow line.
        PATIENCE * 10,
        "the script import finishes",
        || job_of(client, id),
        |reply| {
            matches!(
                reply["job"]["state"].as_str(),
                Some("done" | "failed" | "waiting")
            )
        },
    )
    .await;
    assert_eq!(ended["job"]["state"], "done", "{ended}");
    ended["job"].clone()
}

fn after_step<'a>(job: &'a Value, step: &str) -> &'a Value {
    job["after"]
        .as_array()
        .unwrap()
        .iter()
        .find(|line| line["step"] == step)
        .unwrap()
}

fn make_recording(home: &Home, audio: &FsPath) {
    let source = home
        .path()
        .join("media")
        .join("drive")
        .join(FOOTAGE)
        .join("source.mp4");
    let made = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(source)
        .args(["-vn", "-c:a", "pcm_s16le"])
        .arg(audio)
        .status()
        .unwrap();
    assert!(made.success());
}

fn cache_recording_words(client: &Client, path: &str, text: &str) {
    let transcript = client.app.media.paths(path).transcript;
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    let words: Vec<Value> = text.split_whitespace()
        .zip(0..)
        .map(|(text, i)| json!({"text": text, "start": f64::from(i) * 0.08, "end": f64::from(i) * 0.08 + 0.07}))
        .collect();
    std::fs::write(
        transcript,
        json!({"model": "scribe", "words": words}).to_string(),
    )
    .unwrap();
}

fn placed_takes(client: &Client, id: &str) -> Vec<String> {
    let live = client.app.store.get(id).unwrap();
    let mut takes = Vec::new();
    for block in &live.project.script.as_ref().unwrap().blocks {
        if let ScriptBlock::Narration {
            clip, voiceover, ..
        } = block
        {
            let cut_in = live.project.clip(clip.as_deref().unwrap()).unwrap();
            let voiceover = live.project.clip(voiceover.as_deref().unwrap()).unwrap();
            assert!(voiceover.start >= cut_in.start && voiceover.end() <= cut_in.end());
            takes.push(voiceover.media_id().unwrap().to_owned());
        }
    }
    assert_eq!(takes.len(), 2);
    takes
}

fn fake_recording_voice(home: &Home, world: &Shared) {
    for (text, tone) in [(FIRST_CUT_IN, "440"), (SECOND_CUT_IN, "880")] {
        let path = home.path().join(format!("take-{tone}.mp3"));
        let made = std::process::Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
            .arg(format!("sine=frequency={tone}:duration=1"))
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        world
            .lock()
            .unwrap()
            .spoken_audio
            .insert(text.to_owned(), std::fs::read(path).unwrap());
    }
}

/// `count` videos of `seconds`, each linked once in a script whose comment names the words it's cut by, imported:
/// how long that took.
async fn footage_import(
    client: &Client,
    world: &Shared,
    count: usize,
    size: &str,
    seconds: u32,
    cloud: bool,
) -> Duration {
    let scratch = tempfile::tempdir().unwrap();
    let mut html = String::from("<html><body><p>The Interview</p>");
    let mut comments = String::new();
    for n in 0..count {
        let id = format!("1Footage{n:02}bCdEfGhIjKl");
        let path = scratch.path().join(format!("{n}.mp4"));
        let made = std::process::Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg(format!(
                "testsrc2=size={size}:rate=30,noise=alls=12:allf=t,eq=gamma=1.{n}"
            ))
            .args(["-f", "lavfi", "-i"])
            .arg(format!("sine=frequency={}", 300 + 40 * n))
            .args(["-t", &seconds.to_string()])
            .args([
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-crf",
                "30",
                "-g",
                "30",
            ])
            .args(["-pix_fmt", "yuv420p", "-c:a", "aac", "-shortest"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        let mut world = world.lock().unwrap();
        world
            .footage
            .insert(id.clone(), std::fs::read(&path).unwrap());
        world
            .docs
            .insert(id.clone(), (format!("{n}.mp4"), String::new()));
        html.push_str(&format!(
            r##"<p><a href="https://drive.google.com/file/d/{id}/view">(00:00 - 00:02)</a><a href="#cmnt{n}" id="cmnt_ref{n}">[{n}]</a></p>"##
        ));
        comments.push_str(&format!(
            r##"<div><p><a href="#cmnt_ref{n}" id="cmnt{n}">[{n}]</a>Hello....officer</p></div>"##
        ));
    }
    html.push_str(&comments);
    html.push_str("</body></html>");
    world
        .lock()
        .unwrap()
        .docs
        .insert(DOC.to_owned(), ("The Interview".to_owned(), html));
    client
        .app
        .hearing
        .set_timing(|timing| *timing = edit_server::transcribe::Timing::instant());
    client.app.hearing.set_poll(Duration::from_millis(50));
    edit_server::script_import::register(&client.app);
    let id = client.new_project("The interview").await;
    if cloud {
        // This measures overlap on tiny fixtures. A tmpfs smaller than the production
        // reserve would park the import forever. Disk admission is exercised in s5a/s5b.
        client
            .app
            .cloud_media
            .keep_free
            .store(0, std::sync::atomic::Ordering::Relaxed);
        client.app.cloud_projects.adopt(&id);
    }
    let began = std::time::Instant::now();
    finish_recording_import(client, &id, None).await;
    let took = began.elapsed();
    let live = client.app.store.get(&id).unwrap();
    let blocks = &live.project.script.as_ref().unwrap().blocks;
    let mut placed = 0;
    for block in blocks {
        if let ScriptBlock::Footage { words, clip, .. } = block {
            assert!(words.is_some(), "{block:?}");
            let clip = live.project.clip(clip.as_deref().unwrap()).unwrap();
            let media = live.project.media(clip.media_id().unwrap()).unwrap();
            assert_eq!(media.cloud.is_some(), cloud);
            // From "Hello" to "officer.", not the two seconds the script names.
            assert!(
                (1.0..1.9).contains(&(f64::from(clip.duration as i32) / live.project.fps())),
                "cloud {cloud}: {clip:?}"
            );
            placed += 1;
        }
    }
    assert_eq!(placed, count);
    assert_eq!(world.lock().unwrap().heard, count, "each is heard once");
    took
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scripts_footage_is_made_ready_and_heard_while_the_rest_still_downloads() {
    if !media_tools() {
        return;
    }
    let _turn = SERIAL.lock().await;
    for cloud in [true, false] {
        let (base, world) = mock().await;
        let home = Home::new();
        let client = open_served(&home, &base).await;
        // The last file's first byte waits for a hearing: only an import that gets on with the others has one by then.
        world.lock().unwrap().held = Some("1Footage02bCdEfGhIjKl".to_owned());
        footage_import(&client, &world, 3, "320x240", 3, cloud).await;
        assert!(world.lock().unwrap().overlapped, "cloud {cloud}");
    }
}

/// How long a script's import takes over a slow line, for comparing two versions of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement"]
async fn import_speed() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open_served(&home, &base).await;
    {
        let mut world = world.lock().unwrap();
        world.line = 2_300_000;
        world.hearing = Duration::from_secs(6);
    }
    let took = footage_import(&client, &world, 6, "1280x720", 60, true).await;
    let bytes: usize = world.lock().unwrap().footage.values().map(Vec::len).sum();
    println!(
        "import: 6 files, {:.1} MB, all placed after {:.1} s",
        bytes as f64 / 1e6,
        took.as_secs_f64()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recording_uploaded_with_the_edit_is_placed_on_its_cut_ins() {
    if !media_tools() {
        return;
    }
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let id = recording_project(&client, &home, &world).await;
    let audio = home.path().join("recording.wav");
    make_recording(&home, &audio);
    let uploaded = recording_upload(&client, &id, std::fs::read(audio).unwrap()).await;
    assert_eq!(uploaded.status, StatusCode::OK, "{}", uploaded.text());
    let uploaded = uploaded.json();
    let media_id = uploaded["added"][0].as_str().unwrap();
    let live = client.app.store.get(&id).unwrap();
    cache_recording_words(
        &client,
        &live.project.media(media_id).unwrap().path,
        &format!("{FIRST_CUT_IN} {SECOND_CUT_IN}"),
    );

    let job = finish_recording_import(&client, &id, None).await;
    assert_eq!(after_step(&job, "recording")["state"], "done");
    assert_eq!(placed_takes(&client, &id), [media_id, media_id]);
    assert!(world.lock().unwrap().speech_requests.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_partial_recording_linked_in_the_doc_is_placed_and_the_unread_cut_in_gets_a_stand_in() {
    if !media_tools() {
        return;
    }
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let id = recording_project(&client, &home, &world).await;
    fake_recording_voice(&home, &world);

    let file = "1RecordingAbCdEfGh";
    let cached = home.path().join("media").join("drive").join(file);
    std::fs::create_dir_all(&cached).unwrap();
    let audio = cached.join("recording.wav");
    make_recording(&home, &audio);
    cache_recording_words(&client, audio.to_str().unwrap(), FIRST_CUT_IN);
    {
        let mut world = world.lock().unwrap();
        world
            .docs
            .insert(file.to_owned(), ("recording.wav".to_owned(), String::new()));
        let html = &mut world.docs.get_mut(DOC).unwrap().1;
        *html = html.replace("</body>", &format!(
            r#"<p>Voice-over: <a href="https://drive.google.com/file/d/{file}/view">Narrator</a></p></body>"#
        ));
    }

    let job = finish_recording_import(&client, &id, None).await;
    assert_eq!(after_step(&job, "recording")["state"], "done");
    assert_eq!(after_step(&job, "voiceover")["state"], "done");
    let live = client.app.store.get(&id).unwrap();
    let origin = format!("drive:{file}");
    let media = live
        .project
        .media
        .iter()
        .find(|media| media.origin.as_deref() == Some(origin.as_str()))
        .unwrap();
    let takes = placed_takes(&client, &id);
    assert_eq!(takes[0], media.id);
    let stand_in = live.project.media(&takes[1]).unwrap();
    assert!(stand_in.name.contains("(voice-over) - Cut-in 2"));
    let requests = &world.lock().unwrap().speech_requests;
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["text"], SECOND_CUT_IN);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recording_import_voices_its_cut_ins_and_a_partial_recording_replaces_what_it_reads() {
    if !media_tools() {
        return;
    }
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let id = recording_project(&client, &home, &world).await;
    fake_recording_voice(&home, &world);

    let job = finish_recording_import(&client, &id, None).await;
    assert_eq!(after_step(&job, "voiceover")["state"], "done");
    let stand_ins = placed_takes(&client, &id);
    let live = client.app.store.get(&id).unwrap();
    for (index, take) in stand_ins.iter().enumerate() {
        let name = &live.project.media(take).unwrap().name;
        assert!(
            name.starts_with(&format!(
                "The interview (voice-over) - Cut-in {}",
                index + 1
            )),
            "{name}"
        );
    }
    let requests = world.lock().unwrap().speech_requests.clone();
    assert_eq!(requests.len(), 2);
    for (request, text) in requests.iter().zip([FIRST_CUT_IN, SECOND_CUT_IN]) {
        assert_eq!(request["text"], text);
        assert_eq!(request["voice_id"], edit_server::voice::HOUSE_VOICE);
    }

    let audio = home.path().join("recording.wav");
    make_recording(&home, &audio);
    let uploaded = recording_upload(&client, &id, std::fs::read(audio).unwrap()).await;
    assert_eq!(uploaded.status, StatusCode::OK, "{}", uploaded.text());
    let uploaded = uploaded.json();
    let media_id = uploaded["added"][0].as_str().unwrap();
    let live = client.app.store.get(&id).unwrap();
    cache_recording_words(
        &client,
        &live.project.media(media_id).unwrap().path,
        FIRST_CUT_IN,
    );

    let report = edit_server::voiceover::place(&client.app, &id, None)
        .await
        .unwrap();
    assert_eq!(report[0]["placed"], true);
    assert_eq!(
        report[1]["why"],
        "the recording doesn't read it: it stays on the stand-in voice"
    );
    assert_eq!(
        placed_takes(&client, &id),
        [media_id, stand_ins[1].as_str()]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_recording_upload_is_reported_and_held_narration_pays_for_nothing() {
    if !media_tools() {
        return;
    }
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let id = recording_project(&client, &home, &world).await;
    let held = client
        .post(&format!("/api/projects/{id}/narration-hold"), json!({}))
        .await;
    assert_eq!(held.json(), json!({ "hold": true, "ok": true }));
    let refused = recording_upload(&client, &id, Vec::new()).await;
    assert_eq!(
        refused.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        refused.text()
    );
    let error = error_of(&refused);
    let job = finish_recording_import(&client, &id, Some(error.clone())).await;
    let line = after_step(&job, "recording");
    assert_eq!(line["state"], "failed");
    assert_eq!(
        line["note"],
        format!("The recording upload failed: {error}")
    );
    assert_eq!(after_step(&job, "voiceover")["state"], "waiting");
    assert!(world.lock().unwrap().speech_requests.is_empty());
    assert_eq!(
        script_of(&client, &id)
            .iter()
            .filter(|block| {
                matches!(
                    block,
                    ScriptBlock::Narration {
                        clip: Some(_),
                        voiceover: None,
                        ..
                    }
                )
            })
            .count(),
        2
    );
}

/// A chat's tool called at `path`: (failed, its words).
async fn call_result(client: &Client, path: &str, name: &str, args: Value) -> Value {
    let answer = client
        .post(
            path,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": args } }),
        )
        .await
        .json();
    assert!(answer["result"].is_object(), "{answer}");
    answer["result"].clone()
}

async fn told(client: &Client, path: &str, name: &str, args: Value) -> (bool, String) {
    let result = call_result(client, path, name, args).await;
    (
        result["isError"] == json!(true),
        result["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chats_see_and_move_their_card_on_kanban() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let asked = || std::mem::take(&mut world.lock().unwrap().kanban);
    let card = "https://trello.com/c/AbCdEf12/two-stops";
    let there = "https://kanban.spheceo.com/b/BoArD123/a-board?card=ZzYyXx99";

    // A script's chat: its own card when none is named, another by its link, whichever tool the link is given to.
    let session = Arc::new(turn_tools::Session::new(
        home.path(),
        &json!({ "id": SCRIPT, "title": "Two stops", "trello": card }),
    ));
    let chat = "/mcp/script-turn/kanban";
    client
        .app
        .mcp
        .scoped
        .open(Server::ScriptTurn, "kanban", session.clone());
    let (failed, said) = told(&client, chat, "read_kanban", json!({})).await;
    assert!(!failed && said.contains("Scripted"), "{said}");
    told(&client, chat, "read_kanban", json!({ "boards": true })).await;
    told(&client, chat, "read_page", json!({ "url": there })).await;
    assert!(!session.touched()());
    told(&client, chat, "change_card", json!({ "move_to": "Done" })).await;
    // Something was changed, so the turn isn't asked again from the start.
    assert!(session.touched()());
    assert_eq!(
        asked(),
        [
            ("read".to_owned(), json!({ "link": card })),
            ("read".to_owned(), json!({})),
            ("read".to_owned(), json!({ "link": there })),
            (
                "change".to_owned(),
                json!({ "card": card, "move_to": "Done" })
            ),
        ]
    );
    let (failed, said) = told(
        &client,
        chat,
        "change_card",
        json!({ "move_to": "Nowhere" }),
    )
    .await;
    assert!(
        failed && said == "There's no list called Nowhere.",
        "{said}"
    );
    let pixels = png(home.path(), 640, 360, "red");
    world
        .lock()
        .unwrap()
        .images
        .insert("cover".to_owned(), pixels.clone());
    let reply = call_result(&client, chat, "read_kanban", json!({"image":"cover"})).await;
    let picture = &reply["content"][0];
    assert_eq!(picture["type"], "image", "{reply}");
    assert_eq!(picture["mimeType"], "image/png");
    assert_eq!(
        picture["data"],
        base64::engine::general_purpose::STANDARD.encode(pixels)
    );
    assert_eq!(
        asked(),
        [("read".to_owned(), json!({"link":card,"image":"cover"}))]
    );
    for (which, message) in [
        ("unavailable", "different board"),
        ("legacy", "No readable picture"),
    ] {
        let (failed, said) = told(
            &client,
            chat,
            "read_kanban",
            json!({"image":which,"link":there}),
        )
        .await;
        assert!(failed && said.contains(message), "{said}");
    }
    asked();
    if common::ffmpeg().is_some() {
        let large = png(home.path(), 3840, 2160, "blue");
        let id = "f".repeat(24);
        world.lock().unwrap().images.insert(id.clone(), large);
        let reply = call_result(
            &client,
            chat,
            "read_kanban",
            json!({"image":id,"link":there}),
        )
        .await;
        let picture = &reply["content"][0];
        assert_eq!(picture["type"], "image", "{reply}");
        assert_eq!(picture["mimeType"], "image/jpeg");
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(picture["data"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            edit_server::research::image_dimensions(&bytes),
            Some((1600, 900))
        );
        assert_eq!(
            asked(),
            [("read".to_owned(), json!({"link":there,"image":id}))]
        );
    }
    // The review's notes come from outside the team: not in a turn that has read the board.
    let (failed, said) = told(&client, chat, "pull_feedback", json!({})).await;
    assert!(
        failed && said.contains("read another project or Kanban"),
        "{said}"
    );
    client.app.mcp.scoped.close(Server::ScriptTurn, "kanban");

    // An edit's: the card it was made from, and none for a pasted script that only mentions one.
    let id = local_project(&client, &base, "Two stops").await;
    let sourced = |source: &str| {
        let source = source.to_owned();
        client
            .app
            .store
            .update(&id, "test", |project| {
                project.script.get_or_insert_default().source = Some(source);
                Ok(())
            })
            .unwrap();
    };
    let edit = format!("/mcp?project={id}&by=edit");
    sourced(there);
    let (failed, said) = told(&client, &edit, "read_kanban", json!({})).await;
    assert!(!failed, "{said}");
    assert_eq!(
        asked(),
        [(
            "read".to_owned(),
            json!({ "link": "https://trello.com/c/ZzYyXx99" })
        )]
    );
    sourced(&format!("The first case.\nREUSE {card} case 4"));
    let (failed, said) = told(&client, &edit, "change_card", json!({ "comment": "hi" })).await;
    assert!(failed && said.contains("isn't from a card"), "{said}");
    assert_eq!(asked(), []);
    assert!(world.lock().unwrap().unsigned.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_attaches_a_script_holds_narration_and_pulls_its_doc() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    world.lock().unwrap().docs.insert(
        DOC.to_owned(),
        ("INTERRO Jane Doe".to_owned(), DOC_HTML.to_owned()),
    );
    let home = Home::new();
    let client = open(&home, &base);
    let id = local_project(&client, &base, "Pasted").await;

    // A pasted script: attached, and its import started (here it ends saying it can't run yet).
    let attached = client
        .post(
            &format!("/api/projects/{id}/script"),
            json!({ "url": PASTED }),
        )
        .await;
    assert_eq!(attached.status, StatusCode::OK, "{}", attached.text());
    let attached = attached.json();
    assert!(attached["rev"].as_u64().unwrap() >= 1);
    assert_eq!(attached["project"]["script"]["source"], PASTED);
    let state = attached["job"]["state"].as_str().unwrap();
    assert!(state == "downloading" || state == "failed", "{attached}");
    let blocks = script_of(&client, &id);
    assert_eq!(blocks.len(), 4, "{blocks:?}");
    assert!(blocks.iter().any(
        |block| matches!(block, ScriptBlock::Footage { file, start, end, .. } if file == FOOTAGE && *start == 10.0 && *end == 20.0)
    ));
    let ended = import_ended(&client, &id).await;
    assert_eq!(
        ended["job"]["error"],
        "Importing a script's footage isn't on this version of Edit's server yet."
    );
    assert_eq!(ended["unfinished"], true);
    for (body, status) in [
        (json!({ "url": "hello there" }), StatusCode::BAD_REQUEST),
        (json!({}), StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let refused = client
            .post(&format!("/api/projects/{id}/script"), body)
            .await;
        assert_eq!(refused.status, status, "{}", refused.text());
    }

    // Carried on (and its query read as a bool).
    let resumed = client
        .post(&format!("/api/projects/{id}/script/job"), json!({}))
        .await;
    assert_eq!(resumed.status, StatusCode::OK, "{}", resumed.text());
    import_ended(&client, &id).await;
    let bad_query = client
        .post(
            &format!("/api/projects/{id}/script/job?recut=maybe"),
            json!({}),
        )
        .await;
    assert_eq!(
        bad_query.status,
        StatusCode::BAD_REQUEST,
        "{}",
        bad_query.text()
    );
    let unknown = client
        .get("/api/projects/00000000-0000-0000-0000-000000000000/script/job")
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);

    // The narration held, then let go, kept in narration-holds.json.
    let held = client
        .post(&format!("/api/projects/{id}/narration-hold"), json!({}))
        .await;
    assert_eq!(held.json(), json!({ "hold": true, "ok": true }));
    let holds = client.app.store.home().join("narration-holds.json");
    assert!(read_json(&holds)[&id]["since_ms"].is_u64());
    assert!(read_json(&holds)[&id].get("approved_ms").is_none());
    let approved = client
        .post(
            &format!("/api/projects/{id}/narration-hold"),
            json!({ "hold": false }),
        )
        .await;
    assert_eq!(approved.json(), json!({ "hold": false, "ok": true }));
    assert!(read_json(&holds)[&id]["approved_ms"].is_u64());

    // A pasted script has no Doc to pull.
    let changes = client
        .get(&format!("/api/projects/{id}/script/pull"))
        .await
        .json();
    assert_eq!(
        changes,
        json!({ "doc": "", "ranges": [], "narration": [], "added": [], "removed": [] })
    );
    let pulled = client
        .post(&format!("/api/projects/{id}/script/pull"), json!({}))
        .await;
    assert_eq!(
        error_of(&pulled),
        "This edit wasn't made from a script Doc, so there's nothing to pull."
    );

    // Footage that didn't come: another link for it, or go on without it.
    let neither = client
        .post(&format!("/api/projects/{id}/script/footage"), json!({}))
        .await;
    assert_eq!(error_of(&neither), "give url (another link) or skip: true");
    let folder = client
        .post(
            &format!("/api/projects/{id}/script/footage"),
            json!({ "file": FOOTAGE, "url": "https://drive.google.com/drive/folders/1FolderAbCdEfGhIjK" }),
        )
        .await;
    assert_eq!(
        error_of(&folder),
        "Give a link to one video: a Google Drive file or a YouTube video (not a folder or a Doc)."
    );
    let replaced = client
        .post(
            &format!("/api/projects/{id}/script/footage"),
            json!({ "file": FOOTAGE, "url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ" }),
        )
        .await;
    assert_eq!(replaced.status, StatusCode::OK, "{}", replaced.text());
    let footage: Vec<(String, Vec<String>)> = script_of(&client, &id)
        .into_iter()
        .filter_map(|block| match block {
            ScriptBlock::Footage { file, notes, .. } => Some((file, notes)),
            _ => None,
        })
        .collect();
    assert_eq!(footage.len(), 2);
    for (file, notes) in &footage {
        assert_eq!(file, "youtube:dQw4w9WgXcQ");
        assert!(notes.contains(&format!("Replaced: {FOOTAGE}")), "{notes:?}");
    }
    import_ended(&client, &id).await;
    let only = client
        .post(
            &format!("/api/projects/{id}/script/footage"),
            json!({ "file": "youtube:dQw4w9WgXcQ", "skip": true }),
        )
        .await;
    assert_eq!(
        error_of(&only),
        "That's the only footage in the script: give another link for it instead."
    );
    let none = client
        .post(
            &format!("/api/projects/{id}/script/footage"),
            json!({ "file": "*", "skip": true }),
        )
        .await;
    assert_eq!(error_of(&none), "Nothing is waiting to be skipped.");

    // A script read from a Doc: the Doc changed since is compared, then its changed range taken.
    let from_doc = local_project(&client, &base, "From a Doc").await;
    let doc_url = format!("https://docs.google.com/document/d/{DOC}/edit");
    let attached = client
        .post(
            &format!("/api/projects/{from_doc}/script"),
            json!({ "url": doc_url.as_str() }),
        )
        .await;
    assert_eq!(attached.status, StatusCode::OK, "{}", attached.text());
    import_ended(&client, &from_doc).await;
    let unchanged = client
        .get(&format!("/api/projects/{from_doc}/script/pull"))
        .await
        .json();
    assert_eq!(unchanged["doc"], doc_url.as_str());
    assert_eq!(unchanged["ranges"], json!([]), "{unchanged}");
    world.lock().unwrap().docs.insert(
        DOC.to_owned(),
        (
            "INTERRO Jane Doe".to_owned(),
            DOC_HTML.replace("(00:30 - 00:42)", "(00:31 - 00:45)"),
        ),
    );
    let compared = client
        .post(&format!("/api/projects/{from_doc}/script/pull"), json!({}))
        .await;
    assert_eq!(compared.status, StatusCode::OK, "{}", compared.text());
    let compared = compared.json();
    let ranges = compared["ranges"].as_array().unwrap();
    assert_eq!(ranges.len(), 1, "{compared}");
    assert_eq!(ranges[0]["was"], "00:30 - 00:42");
    assert_eq!(ranges[0]["now"], "00:31 - 00:45");
    let taken = client
        .post(
            &format!("/api/projects/{from_doc}/script/pull"),
            json!({ "apply": true }),
        )
        .await;
    assert_eq!(taken.status, StatusCode::OK, "{}", taken.text());
    assert!(script_of(&client, &from_doc).iter().any(
        |block| matches!(block, ScriptBlock::Footage { start, end, label, .. } if *start == 31.0 && *end == 45.0 && label == "00:31 - 00:45")
    ));
    let after = client
        .get(&format!("/api/projects/{from_doc}/script/pull"))
        .await
        .json();
    assert_eq!(after["ranges"], json!([]), "{after}");
    assert!(world.lock().unwrap().unsigned.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn research_collects_found_images_for_review() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let id = local_project(&client, &base, "Research").await;
    let scratch = tempfile::tempdir().unwrap();
    let wide = png(scratch.path(), 640, 480, "red");
    let tall = png(scratch.path(), 480, 800, "blue");
    let small = png(scratch.path(), 100, 100, "green");
    {
        let mut world = world.lock().unwrap();
        world.images.insert("wide.png".to_owned(), wide.clone());
        world.images.insert("tall.png".to_owned(), tall.clone());
        world.images.insert("small.png".to_owned(), small);
        world.hits = vec![
            (
                format!("{base}/img/wide.png"),
                "https://news.example.com/court".to_owned(),
                "Courthouse at night".to_owned(),
            ),
            // A second match on the same page shares the in-flight download.
            (
                format!("{base}/img/wide.png"),
                "https://news.example.com/court".to_owned(),
                "Another caption".to_owned(),
            ),
            (
                format!("{base}/img/small.png"),
                "https://news.example.com/tiny".to_owned(),
                "Too small".to_owned(),
            ),
            (
                "https://www.shutterstock.com/image-photo/court.jpg".to_owned(),
                "https://www.shutterstock.com/court".to_owned(),
                "Stock".to_owned(),
            ),
            (
                format!("{base}/img/missing.png"),
                "https://news.example.com/gone".to_owned(),
                "Gone".to_owned(),
            ),
            (
                format!("{base}/img/tall.png"),
                "https://news.example.com/steps".to_owned(),
                "The steps".to_owned(),
            ),
        ];
    }

    let empty = client.get(&format!("/api/projects/{id}/research")).await;
    assert_eq!(empty.status, StatusCode::OK, "{}", empty.text());
    assert_eq!(
        empty.json(),
        json!({ "articles": [], "collecting": false, "items": [] })
    );
    for (body, status) in [
        (json!({}), StatusCode::UNPROCESSABLE_ENTITY),
        (
            json!({ "queries": "court" }),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (json!({ "queries": [5] }), StatusCode::UNPROCESSABLE_ENTITY),
        (json!({ "queries": ["  "] }), StatusCode::BAD_REQUEST),
    ] {
        let refused = client
            .post(&format!("/api/projects/{id}/research"), body.clone())
            .await;
        assert_eq!(refused.status, status, "{body}: {}", refused.text());
    }
    let blank = client
        .post(
            &format!("/api/projects/{id}/research"),
            json!({ "queries": [""] }),
        )
        .await;
    assert_eq!(error_of(&blank), "say what to search for");

    // Collected in the background: stock, small and missing images left out.
    edit_server::research::use_search(Some(format!("{base}/bing")));
    let started = client
        .post(
            &format!("/api/projects/{id}/research"),
            json!({ "queries": ["courthouse at night"], "per_query": 10 }),
        )
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.text());
    assert_eq!(started.json(), json!({ "started": true }));
    let listing = format!("/api/projects/{id}/research");
    let found = poll(
        "the images are collected",
        || async { client.get(&listing).await.json() },
        |found| {
            found["collecting"] == false
                && found["items"]
                    .as_array()
                    .is_some_and(|items| items.len() == 2)
        },
    )
    .await;
    assert_eq!(world.lock().unwrap().image_reads["wide.png"], 1);
    let again = edit_server::research::collect(&client.app, &id, &["second".to_owned()], 10)
        .await
        .unwrap();
    edit_server::research::use_search(None);
    assert_eq!(again, (0, 3, 2));
    {
        let world = world.lock().unwrap();
        assert_eq!(world.image_reads["wide.png"], 1);
        assert_eq!(world.image_reads["missing.png"], 2);
    }
    let items = found["items"].as_array().unwrap().clone();
    let wide_item = items
        .iter()
        .find(|item| item["title"] == "Courthouse at night")
        .unwrap()
        .clone();
    assert_eq!(wide_item["width"], 640);
    assert_eq!(wide_item["height"], 480);
    assert_eq!(wide_item["status"], "new");
    assert_eq!(wide_item["query"], "courthouse at night");
    assert_eq!(wide_item["page"], "https://news.example.com/court");
    assert_eq!(wide_item["image"], format!("{base}/img/wide.png"));
    let item = wide_item["id"].as_str().unwrap().to_owned();
    assert_eq!(item.len(), 16);
    let research = client.app.store.home().join("research");
    assert_eq!(
        wide_item["file"],
        research
            .join(&id)
            .join(format!("{item}.png"))
            .to_string_lossy()
            .into_owned()
    );
    assert!(research
        .join(".images")
        .join(format!("{item}.png"))
        .is_file());
    assert!(items
        .iter()
        .any(|item| item["title"] == "The steps" && item["height"] == 800));

    // Its image, served as found.
    let served = client
        .get(&format!("/api/projects/{id}/research/{item}/image"))
        .await;
    assert_eq!(served.status, StatusCode::OK);
    assert_eq!(served.bytes, wide);
    let nowhere = client
        .get(&format!(
            "/api/projects/{id}/research/0000000000000000/image"
        ))
        .await;
    assert_eq!(nowhere.status, StatusCode::NOT_FOUND);
    assert_eq!(error_of(&nowhere), "no such found image");

    // Reviewed: rejected, new again; a status that isn't one is refused.
    let bogus = client
        .post(
            &format!("/api/projects/{id}/research/{item}"),
            json!({ "status": "maybe", "origin": "page" }),
        )
        .await;
    assert_eq!(error_of(&bogus), "status is new, kept or rejected");
    let unknown = client
        .post(
            &format!("/api/projects/{id}/research/0000000000000000"),
            json!({ "status": "new", "origin": "page" }),
        )
        .await;
    assert_eq!(error_of(&unknown), "no such found image");
    for status in ["rejected", "new"] {
        let reviewed = client
            .post(
                &format!("/api/projects/{id}/research/{item}"),
                json!({ "status": status, "origin": "page" }),
            )
            .await;
        assert_eq!(reviewed.status, StatusCode::OK, "{}", reviewed.text());
        let reviewed = reviewed.json();
        assert_eq!(reviewed["item"]["status"], status);
        assert_eq!(reviewed["project"]["id"], id.as_str());
        assert!(reviewed["rev"].is_u64());
    }

    // Kept: into the media bin, named after its caption (a real picture is needed to import).
    if media_tools() {
        let kept = client
            .post(
                &format!("/api/projects/{id}/research/{item}"),
                json!({ "status": "kept", "origin": "page" }),
            )
            .await;
        assert_eq!(kept.status, StatusCode::OK, "{}", kept.text());
        let kept = kept.json();
        let media = kept["item"]["media"].as_str().unwrap().to_owned();
        let named = kept["project"]["media"]
            .as_array()
            .unwrap()
            .iter()
            .find(|one| one["id"] == media.as_str())
            .unwrap()
            .clone();
        assert_eq!(named["name"], "Courthouse at night");
    }

    // Off the image search, a private address is never fetched.
    let folder = scratch.path().join("guarded");
    std::fs::create_dir_all(&folder).unwrap();
    let hit = (format!("{base}/img/wide.png"), String::new(), String::new());
    assert!(edit_server::research::download(&folder, &hit, "q")
        .await
        .is_none());
}

#[tokio::test]
async fn new_script_uses_relay_then_proxy_and_does_not_block_on_a_bot_check() {
    use edit_server::script::{
        imports::check_videos,
        sources::{fetch_sound, fetch_video},
    };
    let _turn = SERIAL.lock().await;
    let (base, _world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let scratch = tempfile::tempdir().unwrap();
    let binary = fake_ytdlp(&client, scratch.path());
    std::fs::write(
        &binary,
        r#"#!/bin/sh
echo "$@" >> "$0.log"
case "$*" in
  *--cookies-from-browser*--skip-download*ggggggggggg*) echo '{"title":"Signed","duration":60}'; exit 0 ;;
  *--cookies-from-browser*ggggggggggg*) ;;
  *ggggggggggg*) echo "ERROR: [youtube] ggggggggggg: Sign in to confirm you're not a bot" >&2; exit 1 ;;
  *--cookies-from-browser*ccccccccccc*) ;;
  *ccccccccccc*) echo "ERROR: Sign in to confirm your age" >&2; exit 1 ;;
  *--cookies-from-browser*) exit 10 ;;
  *--skip-download*bbbbbbbbbbb*) echo "ERROR: Sign in to confirm you're not a bot" >&2; exit 1 ;;
esac
case "$*" in
  *--skip-download*) echo '{"title":"Checked","duration":120}'; exit 0 ;;
  *--proxy*eeeeeeeeeee*) ;;
  *eeeeeeeeeee*) echo "ERROR: Connection lost" >&2; exit 1 ;;
  *--proxy*) echo "ERROR: HTTP Error 403" >&2; exit 1 ;;
esac
while [ "$1" != "-o" ]; do [ "$#" -gt 0 ] || exit 2; shift; done
echo footage > "$2"
"#,
    )
    .unwrap();
    let log = binary.with_extension("log");
    let check = check_videos(&client.app, &["https://youtu.be/avTBdmwLYbs".into()]).await;
    assert_eq!(check[0]["title"], "Relay case");
    assert_eq!(check[0]["durationMs"], 90000.);
    assert!(!log.exists());
    let url = "https://youtu.be/aaaaaaaaaaa";
    let check = check_videos(&client.app, &[url.into()]).await;
    assert_eq!(check[0]["title"], "Checked");
    assert!(std::fs::read_to_string(&log).unwrap().contains("--proxy"));
    let dest = scratch.path().join("video.mp4");
    fetch_video(&client.app, url, &dest, None, None)
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(dest).unwrap().trim(), "footage");
    let calls = std::fs::read_to_string(&log).unwrap();
    let footage: Vec<_> = calls
        .lines()
        .filter(|line| line.contains("--newline"))
        .collect();
    assert_eq!(footage.len(), 1);
    assert!(!footage[0].contains("--proxy"));
    assert!(footage[0].contains("height<=1080"));
    // Both entry points use the same runtime when Edit finds one.
    let question = calls
        .lines()
        .find(|line| line.contains("--skip-download"))
        .unwrap();
    assert_eq!(
        question.contains("--js-runtimes"),
        footage[0].contains("--js-runtimes")
    );

    fetch_video(
        &client.app,
        "https://youtu.be/eeeeeeeeeee",
        &scratch.path().join("retry.mp4"),
        None,
        None,
    )
    .await
    .unwrap();
    let calls = std::fs::read_to_string(&log).unwrap();
    let retry: Vec<_> = calls
        .lines()
        .filter(|line| line.contains("eeeeeeeeeee"))
        .collect();
    assert_eq!(retry.len(), 3);
    assert!(retry[..2].iter().all(|line| !line.contains("--proxy")));
    assert!(retry[2].contains("--proxy") && retry[2].contains("height<=720"));

    let sound = fetch_sound(
        &client.app,
        "aaaaaaaaaaa",
        &scratch.path().join("sound"),
        false,
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read_to_string(sound).unwrap().trim(), "footage");
    let calls = std::fs::read_to_string(&log).unwrap();
    let audio: Vec<_> = calls
        .lines()
        .filter(|line| line.contains("ba[ext=m4a]/ba/b"))
        .collect();
    assert_eq!(audio.len(), 4);
    assert!(audio[..3]
        .iter()
        .all(|line| line.contains("--proxy") && line.contains("--newline")));
    assert!(!audio[3].contains("--proxy"));
    let refused = check_videos(&client.app, &["https://youtu.be/bbbbbbbbbbb".into()]).await;
    assert!(refused[0]["problem"].is_null());
    assert!(refused[0]["warning"].is_string());
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(!calls.contains("--cookies-from-browser"));
    let chrome = scratch.path().join("Default/Network");
    std::fs::create_dir_all(&chrome).unwrap();
    rusqlite::Connection::open(chrome.join("Cookies")).unwrap().execute_batch(
        "CREATE TABLE cookies (host_key TEXT, name TEXT); INSERT INTO cookies VALUES ('.youtube.com','LOGIN_INFO');"
    ).unwrap();
    edit_server::youtube_auth::use_chrome_root(Some(scratch.path().to_owned()));
    let restricted = "https://youtu.be/ccccccccccc";
    // Off until the person turns it on: Chrome isn't asked, and it says where to.
    let off = check_videos(&client.app, &[restricted.into()]).await;
    assert!(
        off[0]["problem"]
            .as_str()
            .unwrap()
            .contains("Settings → YouTube"),
        "{off:?}"
    );
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(!calls.contains("--cookies-from-browser"));
    std::fs::write(
        client.app.store.home().join("youtube-sign-in.json"),
        r#"{"on":true,"profile":{"dir":"Default","name":"Me","signedIn":true}}"#,
    )
    .unwrap();
    let gated = check_videos(&client.app, &[restricted.into()]).await;
    let got = fetch_video(
        &client.app,
        restricted,
        &scratch.path().join("restricted.mp4"),
        None,
        None,
    )
    .await;
    edit_server::youtube_auth::use_chrome_root(None);
    assert_eq!(gated[0]["title"], "Checked");
    got.unwrap();
    let all = std::fs::read_to_string(&log).unwrap();
    let signed: Vec<_> = all
        .lines()
        .filter(|line| line.contains("--cookies-from-browser"))
        .collect();
    assert_eq!(signed.len(), 2);
    // The bot check on the question also cools down anonymous direct downloads.
    let gated_downloads: Vec<_> = all
        .lines()
        .filter(|line| line.contains("--newline") && line.contains("ccccccccccc"))
        .collect();
    assert_eq!(gated_downloads.len(), 2);
    assert!(gated_downloads[0].contains("--proxy"));
    assert!(gated_downloads[1].contains("--cookies-from-browser"));
    assert!(signed
        .iter()
        .all(|line| !line.contains("--proxy") && line.contains("ccccccccccc")));

    // A video an editor named (a style reference) that meets the bot check on every way is asked, and its sound
    // fetched, once more with Chrome's sign-in; anything else (ideas, searches) never uses it (Dec 19, JJ).
    use edit_server::ideas::youtube::{ask, ask_signed_in_last};
    let question: Vec<String> = ["--skip-download", "--print", "%(.{title})j"]
        .iter()
        .map(|one| (*one).to_owned())
        .collect();
    let signed_lines = || {
        std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter(|line| line.contains("ggggggggggg") && line.contains("--cookies-from-browser"))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    edit_server::youtube_auth::use_chrome_root(Some(scratch.path().to_owned()));
    let plain = ask(&client.app, "ggggggggggg", &question, |a| a.code == 0, None).await;
    let unnamed = fetch_sound(
        &client.app,
        "ggggggggggg",
        &scratch.path().join("unnamed"),
        false,
    )
    .await;
    let before = signed_lines();
    let named =
        ask_signed_in_last(&client.app, "ggggggggggg", &question, |a| a.code == 0, None).await;
    let heard = fetch_sound(
        &client.app,
        "ggggggggggg",
        &scratch.path().join("named"),
        true,
    )
    .await;
    edit_server::youtube_auth::use_chrome_root(None);
    assert!(plain.is_err());
    assert!(unnamed.is_err());
    assert!(before.is_empty(), "{before:?}");
    assert!(named.unwrap().stdout.contains("Signed"));
    assert_eq!(
        std::fs::read_to_string(heard.unwrap()).unwrap().trim(),
        "footage"
    );
    let signed = signed_lines();
    assert_eq!(signed.len(), 2, "{signed:?}");
    assert!(signed[0].contains("--skip-download"));
    assert!(signed[1].contains("ba[ext=m4a]/ba/b"));
    assert!(signed.iter().all(|line| !line.contains("--proxy")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_script_can_use_timed_youtube_captions_without_buying_a_transcript() {
    if !media_tools() {
        return;
    }
    let _turn = SERIAL.lock().await;
    let (base, _world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let scratch = tempfile::tempdir().unwrap();
    fake_ytdlp(&client, &test_video(scratch.path()));
    let folder = home.path().join("cache/youtube-captions/avTBdmwLYbs");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("transcript-v1.json"),
        json!({"model":"youtube-captions","words":[{"text":"caption","start":0.1,"end":0.4}]})
            .to_string(),
    )
    .unwrap();
    let made = client
        .post(
            "/api/script/scripts/youtube",
            json!({"url":"https://youtu.be/avTBdmwLYbs","title":"Caption test"}),
        )
        .await
        .json();
    let dir = script_dir(&client, made["id"].as_str().unwrap());
    let mut saved = Value::Null;
    until("the captioned import finishes", || {
        saved = read_json(&dir.join("script.json"));
        saved["status"] == "ready" || saved["status"] == "error"
    })
    .await;
    assert_eq!(saved["words"][0]["text"], "caption", "{saved}");
    assert_eq!(saved["rough"], true);
    assert_eq!(saved["captions"], true);
    assert!(dir.join("transcript/whole/captions.json").is_file());
    assert!(!dir.join("transcript/whole/transcript.json").exists());
}
