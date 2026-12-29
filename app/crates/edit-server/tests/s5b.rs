//! Slice 5b: the team's live line and feed (the relay's `Machines` socket), reviews, shares and notes on an edit,
//! Google Drive (uploads, links, imports), problem reports and the shipped log, the computer's self-check, the
//! self-update, and the tunnel's door (RS256 tokens against the accounts site's keys, its session cookie and
//! `/remote/*`). Everything answers from a mock relay, R2, Convex, Google gateway, GitHub and accounts site in this
//! process; each Edit runs on a temporary home.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice
)]

mod common;

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path as FsPath, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::KeySize;
use aws_lc_rs::signature::{KeyPair as _, RsaKeyPair, RSA_PKCS1_SHA256};
use axum::body::{Body, Bytes};
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, RawQuery, State};
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post, put};
use axum::{Json, Router};
use base64::Engine as _;
use common::{Answer, Client, Home};
use edit_server::exports::ExportRecord;
use edit_server::{
    drive, drive_import, exports, log_ship, machines_line, problem_reports, remote_actions,
    reviews, team_feed, tunnel,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;
use tower::ServiceExt;

/// What a test waits for at most.
const PATIENCE: Duration = Duration::from_secs(60);

/// Drive's upload cache, the updater's restart and the log are the process's: tests take turns.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// ── The mock relay, R2, Convex, Google, GitHub and accounts site ──

#[derive(Default)]
struct World {
    base: String,
    objects: HashMap<String, Vec<u8>>,
    object_pages: std::collections::VecDeque<Value>,
    delete_batches: Vec<usize>,
    // The ranges asked of them, and how many answers to break off half-way.
    ranges: Vec<String>,
    broken: usize,
    // What one download gets of the line, however much of it is free (bytes a second).
    each: usize,
    // Every object sent here, by key.
    sent: Vec<String>,
    uploads: HashMap<String, HashMap<u64, Vec<u8>>>,
    creates: u32,
    calls: Vec<(String, Value)>,
    // Reviews.
    versions: HashMap<String, i64>,
    metadata: HashMap<String, Value>,
    reject_transcript: bool,
    hold_poster: Option<Arc<tokio::sync::Notify>>,
    open: HashMap<String, Value>,
    incomplete: bool,
    review_notes: Vec<Value>,
    // Notes on an edit.
    edit_notes: Vec<Value>,
    next_note: u32,
    // The machines line.
    sockets: u32,
    pings: u32,
    subs: Vec<Value>,
    unsubs: Vec<String>,
    machine_calls: Vec<Value>,
    // Google Drive: files by id (name, bytes), a folder's listing, sessions (name, parents, replacing).
    drive_files: HashMap<String, (String, Vec<u8>)>,
    folder: Vec<(String, String, String)>,
    sessions: HashMap<String, (String, Value, Option<String>)>,
    drive_prefix: Option<Vec<u8>>,
    made: u32,
    permissions: Vec<String>,
    // GitHub and the accounts site.
    releases: Value,
    bad_releases: Value,
    archive: Vec<u8>,
    jwks: Value,
    // Whether admins may reach this computer, as the accounts site answers (null: it's down), and what it was asked.
    support: Value,
    support_asked: Vec<Value>,
    // When each part of an upload came, and the line's speed in bytes a second (0: as fast as it goes).
    part_times: HashMap<(String, u64), std::time::Instant>,
    completed: HashMap<String, String>,
    line: u64,
    // Parts taken out of files already here, and what came over the line for the others.
    parts_copied: usize,
    part_bytes: usize,
}

type Shared = Arc<StdMutex<World>>;

#[derive(Clone)]
struct Mock {
    world: Shared,
    push: broadcast::Sender<String>,
    // One at a time over the line, when it has a speed.
    sending: Arc<tokio::sync::Mutex<()>>,
}

/// Takes the time `bytes` take over the line.
async fn slowly(mock: &Mock, bytes: usize) {
    let line = mock.world.lock().unwrap().line;
    if line > 0 {
        let _turn = mock.sending.lock().await;
        tokio::time::sleep(Duration::from_secs_f64(bytes as f64 / line as f64)).await;
    }
}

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

async fn r2(
    State(mock): State<Mock>,
    Path(route): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let mut world = mock.world.lock().unwrap();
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
            if let Some(page) = world.object_pages.pop_front() {
                return Json(page).into_response();
            }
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
            world
                .delete_batches
                .push(body["keys"].as_array().unwrap().len());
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
                    json!({ "ok": true, "size": size })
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
        "multipart/copy" => {
            let id = body["uploadId"].as_str().unwrap_or_default().to_owned();
            let at = |name: &str| usize::try_from(body[name].as_u64().unwrap()).unwrap();
            let from = body["from"].as_str().unwrap_or_default();
            let Some(bytes) = world.objects.get(from) else {
                return Json(json!({ "gone": true })).into_response();
            };
            let (start, end) = (at("start"), at("start") + at("length"));
            let Some(bytes) = bytes.get(start..end).map(<[u8]>::to_vec) else {
                return refused(StatusCode::BAD_GATEWAY, "R2: InvalidRange");
            };
            let etag = format!("\"{:x}\"", md5::Md5::digest(&bytes));
            world.parts_copied += 1;
            let Some(upload) = world.uploads.get_mut(&id) else {
                return Json(json!({ "gone": true })).into_response();
            };
            upload.insert(body["part"].as_u64().unwrap(), bytes);
            json!({ "etag": etag })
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
            world.completed.insert(id.to_owned(), key.clone());
            world.sent.push(key.clone());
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

async fn object_put(State(mock): State<Mock>, Path(key): Path<String>, bytes: Bytes) -> Response {
    slowly(&mock, bytes.len()).await;
    if key.ends_with("/poster.jpg") {
        let hold = mock.world.lock().unwrap().hold_poster.take();
        if let Some(hold) = hold {
            tokio::time::timeout(PATIENCE, hold.notified())
                .await
                .expect("the test released the poster");
        }
    }
    if key.ends_with("/transcript.json") && mock.world.lock().unwrap().reject_transcript {
        return refused(StatusCode::FORBIDDEN, "transcript refused");
    }
    let etag = format!("\"e{}\"", bytes.len());
    let mut world = mock.world.lock().unwrap();
    world.sent.push(key.clone());
    world.objects.insert(key, bytes.to_vec());
    ([(header::ETAG, etag)], "").into_response()
}

/// An object, or the range asked of it (206).
fn ranged(bytes: Vec<u8>, headers: &HeaderMap) -> Response {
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
        ],
        bytes[from as usize..=to as usize].to_vec(),
    )
        .into_response()
}

async fn object_get(
    State(mock): State<Mock>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(bytes) = mock.world.lock().unwrap().objects.get(&key).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let answer = ranged(bytes, &headers);
    let (broken, each) = {
        let mut world = mock.world.lock().unwrap();
        let range = headers.get(header::RANGE).map(|range| range.to_str());
        let range = range.unwrap_or(Ok("whole")).unwrap().to_owned();
        world.ranges.push(range);
        let broken = world.broken > 0;
        world.broken = world.broken.saturating_sub(1);
        (broken, world.each)
    };
    if !broken && each == 0 {
        return answer;
    }
    let (parts, body) = answer.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let whole = if broken { bytes.len() / 2 } else { bytes.len() };
    let chunks: Vec<Bytes> = bytes[..whole]
        .chunks(256 << 10)
        .map(Bytes::copy_from_slice)
        .collect();
    use futures_util::StreamExt as _;
    let body = futures_util::stream::iter(chunks).then(move |chunk| async move {
        if each > 0 {
            tokio::time::sleep(Duration::from_secs_f64(chunk.len() as f64 / each as f64)).await;
        }
        Ok::<_, std::io::Error>(chunk)
    });
    let end = futures_util::stream::iter(broken.then(|| Err(std::io::Error::other("cut off"))));
    Response::from_parts(parts, axum::body::Body::from_stream(body.chain(end)))
}

async fn part_put(
    State(mock): State<Mock>,
    Path((id, n)): Path<(String, u64)>,
    bytes: Bytes,
) -> Response {
    {
        let mut world = mock.world.lock().unwrap();
        let Some(upload) = world.uploads.get_mut(&id) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        upload.insert(n, bytes.to_vec());
        // A replaced part counts at its last PUT, when the bytes we kept arrived.
        world.part_times.insert((id, n), std::time::Instant::now());
        world.part_bytes += bytes.len();
    }
    slowly(&mock, bytes.len()).await;
    ([(header::ETAG, format!("\"p{n}\""))], "").into_response()
}

fn store_said(message: &str) -> Response {
    Json(json!({ "status": "error", "errorMessage": message, "errorData": {} })).into_response()
}

async fn convex(State(mock): State<Mock>, Json(body): Json<Value>) -> Response {
    let mut world = mock.world.lock().unwrap();
    let path = body["path"].as_str().unwrap_or_default().to_owned();
    let args = body["args"].clone();
    world.calls.push((path.clone(), args.clone()));
    let source = args["sourceId"].as_str().unwrap_or_default().to_owned();
    let value = match path.as_str() {
        "reviews:publish" => {
            let version = {
                let version = world.versions.entry(source.clone()).or_insert(0);
                *version += 1;
                *version
            };
            world.metadata.insert(source.clone(), args["meta"].clone());
            let review = format!("rev-{source}");
            world.open.insert(
                source.clone(),
                json!({ "reviewId": review, "sourceId": source, "approved": null }),
            );
            json!({ "reviewId": review, "url": format!("https://review.test/r/c{version}x"), "version": version })
        }
        "reviews:changes" => {
            let cursor = usize::try_from(args["cursor"].as_u64().unwrap_or(0)).unwrap();
            let notes: Vec<Value> = world.review_notes.iter().skip(cursor).cloned().collect();
            json!({ "notes": notes, "cursor": world.review_notes.len(), "more": false })
        }
        "reviews:open" => {
            let rows: Vec<Value> = world.open.values().cloned().collect();
            if args["withCoverage"] == true {
                json!({"rows":rows,"complete":!world.incomplete})
            } else {
                json!(rows)
            }
        }
        "reviews:get" => {
            let notes: Vec<Value> = world
                .review_notes
                .iter()
                .filter(|note| note["sourceId"] == json!(source))
                .cloned()
                .collect();
            let versions = world
                .metadata
                .get(&source)
                .map(|meta| json!([{"n":world.versions[&source],"meta":meta}]))
                .unwrap_or(json!([]));
            json!({ "notes": notes, "title": "a review","versions":versions })
        }
        "reviews:setMeta" => {
            if let Some(meta) = world.metadata.get_mut(&source) {
                meta.as_object_mut()
                    .unwrap()
                    .extend(args["meta"].as_object().unwrap().clone());
            }
            json!({})
        }
        "reviews:approve" => {
            let approved = json!({ "version": args["version"], "by": args["by"], "at": now_ms() });
            if let Some(row) = world.open.get_mut(&source) {
                row["approved"] = approved.clone();
            }
            json!({ "approved": approved })
        }
        "reviews:remove" => {
            let removed = world.open.remove(&source).is_some();
            let keys: Vec<String> = world
                .objects
                .keys()
                .filter(|key| {
                    key.starts_with(&format!("edit/reviews/{source}/"))
                        && key.ends_with("video.mp4")
                })
                .cloned()
                .collect();
            let notes = world.review_notes.len();
            json!({ "removed": removed, "versions": 1, "notes": notes, "keys": keys })
        }
        "edit:listNotes" => {
            let notes: Vec<Value> = world
                .edit_notes
                .iter()
                .filter(|note| note["projectId"] == args["projectId"])
                .cloned()
                .collect();
            json!(notes)
        }
        "edit:addNote" => {
            world.next_note += 1;
            let mut note = args.clone();
            note["id"] = json!(format!("note-{}", world.next_note));
            note["author"] = json!("Test Person");
            world.edit_notes.push(note.clone());
            note
        }
        "edit:editNote" => {
            let Some(note) = world
                .edit_notes
                .iter_mut()
                .find(|note| note["id"] == args["id"])
            else {
                return store_said("no such note");
            };
            note["text"] = args["text"].clone();
            note.clone()
        }
        "edit:removeNote" => {
            world.edit_notes.retain(|note| note["id"] != args["id"]);
            Value::Null
        }
        _ => Value::Null,
    };
    Json(json!({ "status": "success", "value": value })).into_response()
}

async fn machines_call(State(mock): State<Mock>, Json(body): Json<Value>) -> Json<Value> {
    mock.world.lock().unwrap().machine_calls.push(body.clone());
    Json(json!({ "status": "success", "value": { "read": true, "name": body["name"] } }))
}

async fn machines_socket(State(mock): State<Mock>, upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(move |socket| serve_socket(socket, mock))
}

fn text(value: &Value) -> Message {
    Message::Text(value.to_string().into())
}

/// `Machines` as the relay keeps it: hello with the feed, pongs with what each watch was sent, a value per sub, and
/// whatever the test pushes (`__close__` drops the socket as a restarting relay does).
async fn serve_socket(mut socket: WebSocket, mock: Mock) {
    let mut pushes = mock.push.subscribe();
    mock.world.lock().unwrap().sockets += 1;
    let mut seqs: HashMap<String, u64> = HashMap::new();
    if socket
        .send(text(&json!({ "t": "hello", "feed": true })))
        .await
        .is_err()
    {
        return;
    }
    loop {
        tokio::select! {
            got = socket.recv() => {
                let Some(Ok(Message::Text(said))) = got else {
                    if matches!(got, Some(Ok(_))) {
                        continue;
                    }
                    return;
                };
                let said: Value = serde_json::from_str(said.as_str()).unwrap_or(Value::Null);
                let id = said["id"].as_str().unwrap_or_default().to_owned();
                let answer = match said["t"].as_str() {
                    Some("ping") => {
                        mock.world.lock().unwrap().pings += 1;
                        Some(json!({ "t": "pong", "upstream": true, "seqs": seqs }))
                    }
                    Some("sub") => {
                        mock.world.lock().unwrap().subs.push(said.clone());
                        let seq = seqs.entry(id.clone()).or_insert(0);
                        *seq += 1;
                        Some(json!({ "t": "value", "id": id, "seq": *seq, "value": { "pushed": *seq } }))
                    }
                    Some("unsub") => {
                        seqs.remove(&id);
                        mock.world.lock().unwrap().unsubs.push(id);
                        None
                    }
                    _ => None,
                };
                if let Some(answer) = answer {
                    if socket.send(text(&answer)).await.is_err() {
                        return;
                    }
                }
            }
            pushed = pushes.recv() => {
                let Ok(pushed) = pushed else { return };
                if pushed == "__close__" {
                    let _ = socket
                        .send(Message::Close(Some(CloseFrame { code: 1012, reason: "restarting".into() })))
                        .await;
                    return;
                }
                let value: Value = serde_json::from_str(&pushed).unwrap();
                if let (Some(id), Some(seq)) = (value["id"].as_str(), value["seq"].as_u64()) {
                    seqs.insert(id.to_owned(), seq);
                }
                if socket.send(Message::Text(pushed.into())).await.is_err() {
                    return;
                }
            }
        }
    }
}

/// Google's Drive API through the relay's gateway (`/v1/google/www.googleapis.com/…`).
async fn google(
    State(mock): State<Mock>,
    method: Method,
    Path(rest): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let query = query.unwrap_or_default();
    let mut world = mock.world.lock().unwrap();
    let base = world.base.clone();
    if let Some(target) = rest.strip_prefix("www.googleapis.com/upload/drive/v3/files") {
        let target = target.trim_start_matches('/').to_owned();
        if let Some(session) = query
            .split('&')
            .find_map(|pair| pair.strip_prefix("upload_id="))
        {
            if method != Method::PUT {
                return StatusCode::METHOD_NOT_ALLOWED.into_response();
            }
            let Some((name, _, replacing)) = world.sessions.get(session).cloned() else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let mut upload = body.to_vec();
            if let Some(prefix) = world.drive_prefix.as_ref() {
                let range = headers
                    .get("content-range")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default();
                if range.starts_with("bytes */") {
                    return (
                        StatusCode::PERMANENT_REDIRECT,
                        [("range", format!("bytes=0-{}", prefix.len() - 1))],
                    )
                        .into_response();
                }
                if !range.starts_with(&format!("bytes {}-", prefix.len())) {
                    return StatusCode::BAD_REQUEST.into_response();
                }
                upload.splice(0..0, prefix.clone());
                world.drive_prefix = None;
            }
            let id = replacing.unwrap_or_else(|| {
                world.made += 1;
                format!("upfile{:08}", world.made)
            });
            world.drive_files.insert(id.clone(), (name, upload));
            return Json(json!({ "id": id })).into_response();
        }
        if !target.is_empty() && !world.drive_files.contains_key(&target) {
            return refused(StatusCode::NOT_FOUND, "File not found");
        }
        let meta: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        world.made += 1;
        let session = format!("session{}", world.made);
        world.sessions.insert(
            session.clone(),
            (
                meta["name"].as_str().unwrap_or_default().to_owned(),
                meta["parents"].clone(),
                (!target.is_empty()).then_some(target),
            ),
        );
        let location = format!(
            "{base}/v1/google/www.googleapis.com/upload/drive/v3/files?uploadType=resumable&upload_id={session}"
        );
        return (StatusCode::OK, [(header::LOCATION, location)], "").into_response();
    }
    let Some(file) = rest.strip_prefix("www.googleapis.com/drive/v3/files") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let file = file.trim_start_matches('/');
    if file.is_empty() {
        let files: Vec<Value> = world
            .folder
            .iter()
            .map(|(id, name, kind)| {
                let size = world
                    .drive_files
                    .get(id)
                    .map(|(_, bytes)| bytes.len().to_string());
                json!({ "id": id, "name": name, "mimeType": kind, "size": size })
            })
            .collect();
        return Json(json!({ "files": files })).into_response();
    }
    if let Some(id) = file.strip_suffix("/permissions") {
        world.permissions.push(id.to_owned());
        return Json(json!({ "id": "anyoneWithLink" })).into_response();
    }
    let Some((name, bytes)) = world.drive_files.get(file).cloned() else {
        return refused(StatusCode::NOT_FOUND, "File not found");
    };
    if query.contains("alt=media") {
        return ranged(bytes, &headers);
    }
    if query.contains("fields=trashed") {
        return Json(json!({ "trashed": false })).into_response();
    }
    let sum = format!("{:x}", md5::Md5::digest(&bytes));
    Json(json!({ "name": name,"size":bytes.len().to_string(),"version":"1","md5Checksum":sum }))
        .into_response()
}

async fn releases(State(mock): State<Mock>) -> Json<Value> {
    Json(mock.world.lock().unwrap().releases.clone())
}

async fn bad_releases(State(mock): State<Mock>) -> Json<Value> {
    Json(mock.world.lock().unwrap().bad_releases.clone())
}

async fn archive(State(mock): State<Mock>) -> Vec<u8> {
    mock.world.lock().unwrap().archive.clone()
}

async fn jwks(State(mock): State<Mock>) -> Json<Value> {
    Json(mock.world.lock().unwrap().jwks.clone())
}

async fn app_support(
    State(mock): State<Mock>,
    headers: axum::http::HeaderMap,
    body: String,
) -> Response<Body> {
    let mut world = mock.world.lock().unwrap();
    let mut asked: Value = serde_json::from_str(&body).unwrap();
    asked["auth"] = json!(headers[header::AUTHORIZATION].to_str().unwrap());
    world.support_asked.push(asked);
    let (status, said) = match &world.support {
        Value::Null => (StatusCode::SERVICE_UNAVAILABLE, String::new()),
        said => (StatusCode::OK, said.to_string()),
    };
    Response::builder()
        .status(status)
        .body(Body::from(said))
        .unwrap()
}

/// The mock, listening on loopback: its base URL and its world.
async fn mock() -> (String, Mock) {
    let (push, _) = broadcast::channel(64);
    let mock = Mock {
        world: Arc::default(),
        push,
        sending: Arc::default(),
    };
    let router = Router::new()
        .route("/v1/cloud/r2/{*route}", post(r2))
        .route("/v1/cloud/convex", post(convex))
        .route("/v1/machines/call", post(machines_call))
        .route("/v1/machines/socket", get(machines_socket))
        .route("/v1/google/{*rest}", any(google))
        .route("/r2/{*key}", put(object_put).get(object_get))
        .route("/part/{id}/{n}", put(part_put))
        .route("/gh/releases", get(releases))
        .route(
            "/gh/releases/latest",
            get(|| async { StatusCode::NOT_FOUND }),
        )
        .route("/gh-bad/releases", get(bad_releases))
        .route("/gh/download/edit.tar.gz", get(archive))
        .route("/.well-known/jwks.json", get(jwks))
        .route("/app/support", post(app_support))
        .with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    mock.world.lock().unwrap().base = base.clone();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (base, mock)
}

/// An Edit on a temporary home with the cloud on (a relay token), asking the mock, with short waits.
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
    app.machines.set_times(|times| {
        times.tick = 50;
        times.ping = 200;
        times.pong = 5_000;
        times.backoff = vec![100];
        times.idle = 60_000;
        times.fallback = Some(1_000);
        times.connect = 5_000;
    });
    client
}

/// Waits until `check` holds, saying `what` when it never does.
async fn until(what: &str, mut check: impl FnMut() -> bool) {
    let began = std::time::Instant::now();
    while !check() {
        assert!(began.elapsed() < PATIENCE, "never happened: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn called(mock: &Mock, path: &str) -> Vec<Value> {
    mock.world
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter(|(one, _)| one == path)
        .map(|(_, args)| args.clone())
        .collect()
}

fn noise(size: usize, seed: u8) -> Vec<u8> {
    (0..size)
        .map(|at| (at as u8).wrapping_mul(31).wrapping_add(seed) ^ ((at >> 9) as u8))
        .collect()
}

fn hex_of(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn gunzip(bytes: &[u8]) -> String {
    let mut text = String::new();
    flate2::read::GzDecoder::new(bytes)
        .read_to_string(&mut text)
        .unwrap();
    text
}

/// A test pattern with a tone, `seconds` long, 320×240 at 30 fps (H.264 and AAC), when this machine has FFmpeg.
fn footage(dir: &FsPath, name: &str, seconds: u32) -> Option<PathBuf> {
    common::ffmpeg()?;
    std::fs::create_dir_all(dir).unwrap();
    let out = dir.join(name);
    let picture = format!("testsrc=size=320x240:rate=30:duration={seconds}");
    let sound = format!("sine=frequency=440:duration={seconds}");
    let done = std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
        ])
        .arg(&picture)
        .args(["-f", "lavfi", "-i"])
        .arg(&sound)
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

/// `path` listed as one of project `id`'s whole exports, `frames` long at 30 fps.
fn remember(client: &Client, id: &str, path: &FsPath, frames: i64) {
    let record: ExportRecord = serde_json::from_value(json!({
        "path": path.to_string_lossy(),
        "name": path.file_name().unwrap().to_string_lossy(),
        "finished_ms": now_ms(),
        "seconds": frames as f64 / 30.0,
        "bytes": std::fs::metadata(path).unwrap().len(),
        "frames": frames,
        "whole": true,
        "format": "mp4",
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

// ── The machines line and the team's feed ──

// On a single thread the actor cannot handle the second subscription
// until the next await, even though the first already has a healthy line.
#[tokio::test]
async fn an_open_socket_does_not_make_a_pending_subscription_live() {
    let _turn = SERIAL.lock().await;
    let (base, _mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let line = machines_line::line(&client.app, &base);
    let first = line.follow(Arc::new(|_| {}));
    until("the first listener is live", || first.live()).await;
    team_feed::start(&client.app);
    assert!(!team_feed::live(&client.app));
    until("the team listener is live", || team_feed::live(&client.app)).await;
    team_feed::stop(&client.app);
    line.close();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_line_watches_pings_reconnects_and_carries_the_teams_feed() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();

    // Signed out, a call says so without asking anyone.
    let signed_out = Client::open(&home);
    let refused =
        machines_line::call(&signed_out.app, &base, "farm", "query", "jobs", &json!({})).await;
    assert_eq!(
        refused.unwrap_err(),
        machines_line::CallError::Line("Sign in to Edit first.".to_owned())
    );
    drop(signed_out);

    let other = Home::new();
    let client = open(&other, &base);
    let app = Arc::clone(&client.app);
    let called = machines_line::call(&app, &base, "farm", "mutation", "claim", &json!({ "n": 1 }))
        .await
        .unwrap();
    assert_eq!(called, json!({ "read": true, "name": "claim" }));
    assert_eq!(
        mock.world.lock().unwrap().machine_calls[0],
        json!({ "area": "farm", "kind": "mutation", "name": "claim", "args": { "n": 1 } })
    );

    // A watch hears what it's read and what the socket pushes, newest only.
    let heard: Arc<StdMutex<Vec<Value>>> = Arc::default();
    let line = machines_line::line(&app, &base);
    let watch = {
        let heard = Arc::clone(&heard);
        line.watch(
            "farm",
            "jobs",
            json!({ "mine": true }),
            Arc::new(move |value| heard.lock().unwrap().push(value)),
            Arc::new(|error| panic!("the watch ended: {error}")),
        )
    };
    until("the socket's first value", || {
        heard
            .lock()
            .unwrap()
            .iter()
            .any(|value| value["pushed"] == json!(1))
    })
    .await;
    until("pings answered", || mock.world.lock().unwrap().pings >= 2).await;
    assert!(line.healthy());
    assert_eq!(line.watching(), 1);
    let sub = mock.world.lock().unwrap().subs[0].clone();
    assert_eq!(sub["area"], "farm");
    assert_eq!(sub["name"], "jobs");
    assert_eq!(sub["args"], json!({ "mine": true }));
    let id = sub["id"].as_str().unwrap().to_owned();
    mock.push
        .send(json!({ "t": "value", "id": id, "seq": 5, "value": { "pushed": 5 } }).to_string())
        .unwrap();
    until("a pushed value", || {
        heard
            .lock()
            .unwrap()
            .iter()
            .any(|value| value["pushed"] == json!(5))
    })
    .await;
    // An older one is dropped.
    mock.push
        .send(json!({ "t": "value", "id": id, "seq": 4, "value": { "pushed": 4 } }).to_string())
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!heard
        .lock()
        .unwrap()
        .iter()
        .any(|value| value["pushed"] == json!(4)));

    // The team's feed: live on the same line, a notice runs the topic's refresh and tells the pages.
    let refreshed = Arc::new(AtomicUsize::new(0));
    let on = {
        let refreshed = Arc::clone(&refreshed);
        team_feed::on(
            &app,
            "reviews",
            Arc::new(move || {
                refreshed.fetch_add(1, Ordering::SeqCst);
            }),
        )
    };
    assert!(!team_feed::live(&app), "not live before it's started");
    assert_eq!(team_feed::every(&app, 120_000), 120_000);
    team_feed::start(&app);
    until("the feed is live", || team_feed::live(&app)).await;
    assert_eq!(team_feed::every(&app, 120_000), team_feed::RECONCILE_MS);
    let mut events = app.store.events.subscribe();
    mock.push
        .send(json!({ "t": "changed", "topics": ["reviews"] }).to_string())
        .unwrap();
    until("the reviews refresh ran", || {
        refreshed.load(Ordering::SeqCst) == 1
    })
    .await;
    let told = tokio::time::timeout(PATIENCE, async {
        loop {
            let event = events.recv().await.unwrap();
            let value: Value = serde_json::from_str(event.text()).unwrap();
            if value["type"] == "team" {
                return value;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(told, json!({ "type": "team", "topics": ["reviews"] }));

    // The relay restarting: the socket comes back by itself, the watch is asked for again, and every topic is read
    // once (anything may have changed meanwhile).
    mock.push.send("__close__".to_owned()).unwrap();
    until("the socket opened again", || {
        mock.world.lock().unwrap().sockets >= 2
    })
    .await;
    until("the watch subscribed again", || {
        mock.world
            .lock()
            .unwrap()
            .subs
            .iter()
            .filter(|one| one["id"] == json!(id))
            .count()
            >= 2
    })
    .await;
    until("the feed is live again", || team_feed::live(&app)).await;
    until("every topic read after the drop", || {
        refreshed.load(Ordering::SeqCst) >= 2
    })
    .await;
    assert!(machines_line::report(&app).is_empty());

    // A watch stopped is unsubscribed; the feed stopped is no longer live.
    drop(watch);
    until("unsubscribed", || {
        mock.world.lock().unwrap().unsubs.contains(&id)
    })
    .await;
    drop(on);
    team_feed::stop(&app);
    assert!(!team_feed::live(&app));
    app.machines.close_all();
}

// ── Notes on an edit ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn notes_on_an_edit_need_the_cloud_and_round_trip_through_it() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let out_home = Home::new();
    let signed_out = Client::open(&out_home);
    let id = signed_out.new_project("No cloud").await;
    let notes = signed_out.get(&format!("/api/projects/{id}/notes")).await;
    assert_eq!(notes.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        notes.json()["error"],
        "notes on an edit need Edit's cloud: sign in first"
    );

    let home = Home::new();
    let client = open(&home, &base);
    let id = client.new_project("Noted").await;
    let path = format!("/api/projects/{id}/notes");
    assert_eq!(client.get(&path).await.json(), json!([]));
    let no_words = client
        .post(&path, json!({ "frame": 3, "text": "  " }))
        .await;
    assert_eq!(no_words.status, StatusCode::BAD_REQUEST);
    assert_eq!(no_words.json()["error"], "a note needs words");
    let added = client
        .post(
            &path,
            json!({ "frame": 12, "end_frame": 40, "text": "tighter here", "box": { "x": 0.1, "y": 0.2, "w": 0.3, "h": 0.4 } }),
        )
        .await;
    assert_eq!(added.status, StatusCode::OK, "{}", added.text());
    let added = added.json();
    assert_eq!(added["text"], "tighter here");
    assert_eq!(added["now"], 12);
    assert_eq!(added["nowEnd"], 40);
    let sent = called(&mock, "edit:addNote").remove(0);
    assert_eq!(sent["projectId"], json!(id));
    assert_eq!(sent["frame"], 12);
    assert_eq!(sent["endFrame"], 40);
    assert_eq!(
        sent["box"],
        json!({ "x": 0.1, "y": 0.2, "w": 0.3, "h": 0.4 })
    );
    assert!(sent["fps"].as_f64().unwrap() > 0.0);
    let note = added["id"].as_str().unwrap().to_owned();
    let listed = client.get(&path).await.json();
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["now"], 12);

    let edited = client
        .put(&format!("{path}/{note}"), json!({ "text": "looser" }))
        .await;
    assert_eq!(edited.status, StatusCode::OK, "{}", edited.text());
    assert_eq!(edited.json()["text"], "looser");
    let missing = client
        .put(&format!("{path}/note-404"), json!({ "text": "x" }))
        .await;
    assert_eq!(missing.status, StatusCode::BAD_REQUEST);
    assert!(missing.json()["error"]
        .as_str()
        .unwrap()
        .contains("no such note"));

    let removed = client.delete(&format!("{path}/{note}")).await;
    assert_eq!(removed.json(), json!({ "removed": true }));
    assert_eq!(client.get(&path).await.json(), json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_multilingual_share_keeps_its_order_downloads_and_destination() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let project = client.new_project("Translated").await;
    let target = client.new_project("Review owner").await;
    let dir = home.path().join("exports");
    let Some(path) = footage(&dir, "Spanish.mp4", 2) else {
        eprintln!("no FFmpeg here: the multilingual share isn't tried");
        return;
    };
    let english = dir.join("English.mp4");
    let german = dir.join("German.mp4");
    std::fs::copy(&path, &english).unwrap();
    std::fs::copy(&path, &german).unwrap();
    let app = &client.app;
    let snapshot = home
        .path()
        .join("jobs")
        .join(format!("share-{project}.json"));
    std::fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
    // The live project has since changed. Only the snapshot has this clip.
    let mut edit = (*app.store.get(&project).unwrap().project).clone();
    edit.media.push(serde_json::from_value(json!({
        "id":"recording","name":"Spanish","path":path,"kind":"audio","duration":3,"has_audio":true
    })).unwrap());
    edit.clips.push(
        serde_json::from_value(json!({
            "type":"audio","media":"recording","track":"a1","id":"speech","start":0,"duration":90,
            "mutes":[{"from":0.3,"to":0.5}]
        }))
        .unwrap(),
    );
    let cached = app.media.paths(path.to_str().unwrap()).transcript;
    std::fs::create_dir_all(cached.parent().unwrap()).unwrap();
    std::fs::write(
        cached,
        json!({"words":[
            {"text":"private","start":0.2,"end":0.4},
            {"text":"hola","start":1.0,"end":1.5},
            {"text":"outside","start":2.1,"end":2.4}
        ]})
        .to_string(),
    )
    .unwrap();
    std::fs::write(&snapshot, serde_json::to_vec(&edit).unwrap()).unwrap();
    let record: ExportRecord = serde_json::from_value(json!({
        "path":path,"name":"Spanish.mp4","language":"es","finished_ms":now_ms(),"seconds":2.0,
        "frames":60,"whole":true,"format":"mp4","timeline":"translated"
    }))
    .unwrap();
    app.exports.remember(app.store.home(), &project, record);
    let args = json!({"id":"test-share","into":target,"export":{},"path":path,"snapshot":snapshot,
        "languages":["es","en","de"],"inLanguages":{"en":english,"de":german}});
    let key = app.jobs.begin(
        "share",
        &project,
        args.as_object().unwrap().clone(),
        "",
        Some("review copy"),
    );
    let resume = reviews::resumers(app).remove("share").unwrap();
    mock.world.lock().unwrap().reject_transcript = true;
    assert!(resume(app.jobs.get(&key).unwrap()).await.is_ok());
    until("the failed upload stops", || {
        !app.reviews.sharing_now(&project)
    })
    .await;
    assert!(called(&mock, "reviews:publish").is_empty());
    assert!(snapshot.exists());
    assert!(!mock
        .world
        .lock()
        .unwrap()
        .objects
        .keys()
        .any(|key| key.ends_with("/video.mp4")));
    let interrupted = app.jobs.get(&key).unwrap();
    assert_eq!(interrupted.args["checked"], true);
    mock.world.lock().unwrap().reject_transcript = false;
    app.jobs.begin(
        "share",
        &project,
        interrupted.args,
        "",
        interrupted.step.as_deref(),
    );
    assert!(resume(app.jobs.get(&key).unwrap()).await.is_ok());
    until("all three downloads are named", || {
        let world = mock.world.lock().unwrap();
        let Some(meta) = world.metadata.get(&target) else {
            return false;
        };
        meta["fullKey"].is_string()
            && meta["languages"][1]["fullKey"].is_string()
            && meta["languages"][2]["fullKey"].is_string()
    })
    .await;
    assert_eq!(called(&mock, "reviews:publish").len(), 1);
    let state = reviews_json(&home);
    assert!(state["shared"][&project].is_null());
    assert_eq!(
        state["shared"][&target]["versions"][0]["exportProject"],
        project
    );
    assert_eq!(reviews::next_share(app, &target), (2, false));
    let world = mock.world.lock().unwrap();
    let meta = &world.metadata[&target];
    let transcript: Value =
        serde_json::from_slice(&world.objects[meta["transcriptKey"].as_str().unwrap()]).unwrap();
    assert_eq!(
        transcript["words"],
        json!([{"t":"hola","s":1000,"e":1500,"who":"Narrator"}])
    );
    let langs = &meta["languages"];
    assert_eq!(langs[0], json!({"code":"es","original":true}));
    for (at, code) in [(1, "en"), (2, "de")] {
        let entry = &langs[at];
        assert_eq!(entry["code"], code);
        assert_eq!(entry["durationMs"], 2000);
        for field in ["key", "posterKey", "waveformKey", "fullKey"] {
            assert!(
                !world.objects[entry[field].as_str().unwrap()].is_empty(),
                "{entry}"
            );
        }
    }
}

// ── Reviews and shares ──

/// A project `seconds` long cut from moving footage with sound, shared for review from the Share button.
struct Shared720 {
    client: Client,
    id: String,
    /// How long the export took, and the time from its end to the link and to the full-quality file being up.
    exporting: Duration,
    link: Duration,
    full: Duration,
    ended: std::time::Instant,
}

/// Shares a new edit of `cuts` cuts of 5 s at `size`, the line as slow as the mock's; `None` without FFmpeg.
async fn share_an_edit(
    home: &Home,
    base: &str,
    mock: &Mock,
    cuts: i64,
    size: (u32, u32),
) -> Option<Shared720> {
    let (client, id) = an_edit(home, base, cuts, size).await?;
    Some(share_it(client, id, mock).await)
}

/// Presses Share, and waits for all of it.
async fn share_it(client: Client, id: String, mock: &Mock) -> Shared720 {
    let mut events = client.app.store.events.subscribe();
    let began = std::time::Instant::now();
    let asked = client
        .post(&format!("/api/projects/{id}/share"), json!({}))
        .await;
    assert_eq!(asked.status, StatusCode::OK, "{}", asked.text());
    let exported = loop {
        let event = tokio::time::timeout(Duration::from_secs(3600), events.recv())
            .await
            .expect("the export ends");
        let Ok(event) = event else { continue };
        let value: Value = serde_json::from_str(event.text()).unwrap_or_default();
        if value["type"] == "export" && value["id"] == json!(id) {
            assert_ne!(value["state"], "failed", "{value}");
            if value["state"] == "done" {
                break std::time::Instant::now();
            }
        }
    };
    let (mut link, mut full) = (None, None);
    while full.is_none() {
        assert!(
            exported.elapsed() < Duration::from_secs(1800),
            "it never went up"
        );
        if link.is_none() && !called(mock, "reviews:publish").is_empty() {
            link = Some(exported.elapsed());
        }
        full = mock
            .world
            .lock()
            .unwrap()
            .metadata
            .get(&id)
            .is_some_and(|meta| meta["fullKey"].is_string())
            .then(|| exported.elapsed());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Shared720 {
        client,
        id,
        exporting: exported - began,
        link: link.unwrap_or_default(),
        full: full.unwrap_or_default(),
        ended: exported,
    }
}

/// A project of `cuts` cuts of 5 s at `size`; `None` without FFmpeg.
async fn an_edit(home: &Home, base: &str, cuts: i64, size: (u32, u32)) -> Option<(Client, String)> {
    common::ffmpeg()?;
    let client = open(home, base);
    let id = client.new_project("Goes up as it's made").await;
    let clip = home.path().join("clip.mp4");
    let (width, height) = size;
    let made = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!(
            "testsrc2=size={width}x{height}:rate=30:duration=20,noise=alls=12:allf=t"
        ))
        .args([
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=20",
        ])
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ])
        .arg(&clip)
        .status()
        .unwrap();
    assert!(made.success());
    client
        .app
        .store
        .update(&id, "test", |edit| {
            edit.settings.width = width;
            edit.settings.height = height;
            edit.tracks = serde_json::from_value(
                json!([{ "id": "v1", "kind": "video" }, { "id": "a1", "kind": "audio" }]),
            )
            .unwrap();
            edit.media.push(
                serde_json::from_value(json!({
                    "id":"m","name":"clip","path":clip,"kind":"video","duration":20,
                    "width":width,"height":height,"fps":30,"has_audio":true
                }))
                .unwrap(),
            );
            for at in 0..cuts {
                let source_in = (at * 7 % 15) as f64;
                edit.clips.push(
                    serde_json::from_value(json!({
                        "type":"video","media":"m","track":"v1","id":format!("v{at}"),
                        "start":at * 150,"duration":150,"source_in":source_in
                    }))
                    .unwrap(),
                );
                edit.clips.push(
                    serde_json::from_value(json!({
                        "type":"audio","media":"m","track":"a1","id":format!("a{at}"),
                        "start":at * 150,"duration":150,"source_in":source_in
                    }))
                    .unwrap(),
                );
            }
            Ok(())
        })
        .unwrap();
    // These tests measure exporting and sharing a finished edit. Complete the
    // real picture check before timing either, as a normal edit turn does.
    // A cold OCR job can outlast Share's interactive wait on a busy runner.
    let live = client.app.store.get(&id).unwrap();
    tokio::time::timeout(Duration::from_secs(180), async {
        loop {
            let audit = edit_server::checks::audited(&client.app, &live)
                .await
                .unwrap();
            if audit.get("source_text_unchecked").is_none() {
                break;
            }
            assert!(
                audit.get("picture_check_pending").is_some(),
                "source text scan failed: {audit}"
            );
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .expect("the share fixture's footage must be checked without overriding warnings");
    Some((client, id))
}

#[tokio::test]
async fn a_partial_listing_neither_deletes_local_notes_nor_approves_a_different_link() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let app = &client.app;
    let project = "kept";
    reviews::update(app, |state| {
        state.insert(
            "shared".into(),
            json!({"kept":{"reviewId":"live","approved":{"version":2}}}),
        );
        state.insert(
            "notes".into(),
            json!({"n":{"id":"n","project":"kept","status":"open"}}),
        );
    });
    {
        let mut world = mock.world.lock().unwrap();
        world.incomplete = true;
        world.open.insert(
            project.into(),
            json!({"sourceId":project,"reviewId":"old","approved":{"version":1}}),
        );
    }
    reviews::poll(app).await.unwrap();
    assert_eq!(reviews::approved_version(app, project), Some(2));
    assert_eq!(reviews::read(app)["notes"]["n"]["status"], "open");
    mock.world.lock().unwrap().open.clear();
    reviews::poll(app).await.unwrap();
    assert_eq!(reviews::approved_version(app, project), Some(2));
    mock.world.lock().unwrap().incomplete = false;
    reviews::poll(app).await.unwrap();
    assert_eq!(reviews::approved_version(app, project), None);
    assert!(reviews::read(app)["notes"].get("n").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sharing_checks_the_whole_cut_and_an_exception_is_only_for_the_inspected_version() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let id = client.new_project("Examine the last cut").await;
    client.app.store.update(&id, "test", |edit| {
        edit.settings.fps = 30;
        edit.tracks = serde_json::from_value(json!([
            {"kind":"video","id":"v1"}, {"kind":"video","id":"v2"}
        ])).unwrap();
        edit.media = serde_json::from_value(json!([{
            "id":"source","kind":"video","path":"/no-such-recording","name":"Tape",
            "fps":30,"width":1920,"height":1080,"duration":4350
        }])).unwrap();
        edit.clips = serde_json::from_value(json!([
            {"id":"scene","track":"v1","type":"video","media":"source","source_in":0,"start":0,"duration":130500},
            {"id":"fx","track":"v2","name":"Flash","type":"solid","fill":[1,1,1,1],"start":128755,"duration":10}
        ])).unwrap();
        Ok(())
    }).unwrap();
    let url = format!("/api/projects/{id}/share");
    let first = client.post(&url, json!({})).await;
    assert_eq!(first.status, StatusCode::CONFLICT, "{}", first.text());
    let problem = first.json();
    assert!(
        problem["error"]
            .as_str()
            .unwrap()
            .contains("1:11:32 · Transition without a cut"),
        "{problem}"
    );
    assert!(
        problem["error"].as_str().unwrap().contains("unchecked"),
        "{problem}"
    );
    let key = problem["review_check"].as_str().unwrap();
    let mcp = client
        .post(
            &format!("/mcp?project={id}&by=edit"),
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"share_for_review","arguments":{"project_id":id}}}),
        )
        .await;
    assert!(mcp.text().contains(key), "{}", mcp.text());
    client
        .app
        .store
        .update(&id, "move cut", |edit| {
            edit.clips[1].start -= 30;
            Ok(())
        })
        .unwrap();
    let changed = client.post(&url, json!({"reviewed":key})).await;
    assert_eq!(changed.status, StatusCode::CONFLICT);
    assert_ne!(changed.json()["review_check"], key);
    assert!(client.app.jobs.get(&reviews::share_key(&id)).is_none());
    assert!(called(&mock, "reviews:publish").is_empty());
}

/// A share's copy is made and both files' parts go up while its export renders (reviews/ahead.rs), and what's up in the
/// end is the finished files, byte for byte.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_share_goes_up_while_its_export_renders() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    // At least four chunks, even at the 30s maximum. On a fast encoder a two-chunk
    // export can cross the upload threshold and finish between consecutive polls.
    // Keep the mock's 1 MiB parts so the finished upload can actually reuse them.
    const CUTS: i64 = 20;
    let Some((client, id)) = an_edit(&home, &base, CUTS, (640, 360)).await else {
        eprintln!("no FFmpeg here: nothing is shared");
        return;
    };
    let shared = share_it(client, id, &mock).await;
    let state = reviews_json(&home);
    let version = &state["shared"][&shared.id]["versions"][0];
    let file = version["path"].as_str().unwrap();
    let prefix = format!(
        "edit/reviews/{}/{}",
        shared.id,
        version["timeline"].as_str().unwrap()
    );
    let world = mock.world.lock().unwrap();
    let full = &world.objects[&format!("{prefix}/full.mp4")];
    assert!(
        *full == std::fs::read(file).unwrap(),
        "the full quality is the export's file"
    );
    let copy = home.path().join("up.mp4");
    std::fs::write(&copy, &world.objects[&format!("{prefix}/video.mp4")]).unwrap();
    assert_eq!(
        edit_engine::chunks::frames_indexed(&copy).unwrap(),
        CUTS * 150
    );
    let info = edit_engine::probe::info(&copy).unwrap();
    let picture = info.selected("v:0").unwrap();
    assert_eq!((picture.width, picture.height), (Some(1280), Some(720)));
    assert!(info.selected("a:0").is_some());
    assert!(
        world.part_times.iter().any(|((upload, _), at)| {
            *at < shared.ended
                && world.completed.get(upload).is_some_and(|key| {
                    key == &format!("{prefix}/full.mp4") || key == &format!("{prefix}/video.mp4")
                })
        }),
        "none of {} final parts went up before the export ended",
        world.part_times.len()
    );
    // Nothing sent early is left open in the cloud, nor any of its working files here.
    assert!(world.uploads.is_empty());
    let left: Vec<String> = std::fs::read_dir(home.path().join("cache/reviews").join(&shared.id))
        .unwrap()
        .flatten()
        .map(|one| one.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("growing"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// A file mostly like one sent before is put together in the cloud from that one (cloud/known.rs), and is its own bytes
/// whatever became of the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_the_cloud_has_of_a_file_isnt_sent_again() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let cloud = &client.app.cloud;
    let mut seed = 9_u64;
    let mut noise = |length: usize| -> Vec<u8> {
        std::iter::repeat_with(|| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed.to_le_bytes()
        })
        .flatten()
        .take(length)
        .collect()
    };
    const MIB: usize = 1 << 20;
    let first = noise(20 * MIB + 777);
    // Its index is another one, and what was changed is a little longer: all after it moved.
    let (index, changed) = (noise(3000), noise(MIB + 4321));
    let second = [&index, &first[3000..9 * MIB], &changed, &first[10 * MIB..]].concat();
    let send = |name: &'static str, bytes: Vec<u8>| {
        let file = home.path().join(name);
        std::fs::write(&file, &bytes).unwrap();
        let mock = mock.clone();
        async move {
            let key = format!("edit/reviews/p/{name}/full.mp4");
            {
                let mut world = mock.world.lock().unwrap();
                (world.parts_copied, world.part_bytes) = (0, 0);
            }
            cloud.upload_file(&file, &key, None, None).await.unwrap();
            let world = mock.world.lock().unwrap();
            assert!(world.objects[&key] == bytes, "{name} is its own bytes");
            (world.parts_copied, world.part_bytes)
        }
    };
    assert_eq!(send("one", first.clone()).await, (0, first.len()));
    let (copied, sent) = send("two", second.clone()).await;
    assert!(copied >= 17, "{copied} of 21 parts were there");
    assert!(sent <= 4 * MIB, "{sent} bytes went up");
    // Again, now that the first is gone: out of the second, but for an end too short to look for.
    let end = second.len() % MIB;
    mock.world
        .lock()
        .unwrap()
        .objects
        .remove("edit/reviews/p/one/full.mp4");
    assert_eq!(send("three", second.clone()).await, (20, end));
    // Something else at the keys it remembers: nothing of that is taken for this file's.
    for object in mock.world.lock().unwrap().objects.values_mut() {
        object.iter_mut().for_each(|byte| *byte ^= 1);
    }
    let (_, sent) = send("four", second.clone()).await;
    assert_eq!(sent, second.len());
    // Written while it's sent, as an export is.
    let (file, key) = (
        home.path().join("five.mp4"),
        "edit/exports/p/0123456789abcdef0123456789abcdef/five.mp4",
    );
    std::fs::write(&file, &second).unwrap();
    {
        let mut world = mock.world.lock().unwrap();
        (world.parts_copied, world.part_bytes) = (0, 0);
    }
    let ended = AtomicBool::new(false);
    let written = edit_server::cloud::growing::Written {
        head: 100,
        behind: false,
    };
    let ending = async {
        until("its parts are up", || {
            mock.world.lock().unwrap().parts_copied >= 18
        })
        .await;
        ended.store(true, Ordering::Release);
    };
    let (growing, ()) = tokio::join!(cloud.upload_growing(&file, key, written, &ended), ending);
    cloud.settle(growing.unwrap(), &file).await.unwrap();
    cloud.upload_file(&file, key, None, None).await.unwrap();
    let world = mock.world.lock().unwrap();
    assert!(world.objects[key] == second);
    assert_eq!((world.parts_copied, world.part_bytes), (20, end));
}

/// A second share after an edit cannot join the older cut still uploading, or collect its finished result (#296).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_share_after_a_revision_never_publishes_the_cut_still_uploading() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let Some(shared) = share_an_edit(&home, &base, &mock, 2, (640, 360)).await else {
        return;
    };
    let (client, id) = (&shared.client, &shared.id);
    let app = &client.app;
    until("the first share ends", || !app.reviews.sharing_now(id)).await;
    let original = &called(&mock, "reviews:publish")[0];
    let first_key = original["key"].as_str().unwrap();
    let share = || async {
        client
            .post(
                &format!("/mcp?project={id}&by=edit"),
                json!({
                   "jsonrpc":"2.0", "id":1, "method":"tools/call",
                   "params":{"name":"share_for_review","arguments":{"project_id":id}}
                }),
            )
            .await
            .text()
    };
    let hold = Arc::new(tokio::sync::Notify::new());
    mock.world.lock().unwrap().hold_poster = Some(hold.clone());
    let normal = *app.mcp.timing.lock();
    app.mcp.timing.lock().answer_after = Duration::from_millis(10);
    let first = share().await;
    *app.mcp.timing.lock() = normal;
    assert!(first.contains("still working"), "{first}");
    until("the poster is uploading", || {
        mock.world.lock().unwrap().hold_poster.is_none()
    })
    .await;
    app.store
        .update(id, "revision", |edit| {
            edit.clips.retain(|clip| clip.start < 150);
            Ok(())
        })
        .unwrap();
    let current = app.store.get(id).unwrap();
    let fingerprint = exports::timeline_hash(&current.project);
    let retry = share();
    tokio::pin!(retry);
    tokio::select! {
       result = &mut retry => panic!("the revised share should wait for the first to stop: {result}"),
       () = tokio::time::sleep(Duration::from_millis(50)) => {}
    }
    hold.notify_one();
    let result = retry.await;
    let made = app.exports.list(home.path(), id);
    assert_eq!(made[0].0.frames, 150, "{result}");
    assert_eq!(made[0].0.timeline.as_deref(), Some(fingerprint.as_str()));
    let switches = called(&mock, "reviews:setMeta")
        .into_iter()
        .filter(|args| !args["meta"]["share"].is_null())
        .collect::<Vec<_>>();
    assert_eq!(switches.len(), 1, "only the revised video was published");
    let switch = &switches[0];
    let now = &switch["meta"];
    assert_eq!(now["made"], fingerprint);
    assert_eq!(now["exportRev"], current.rev);
    assert!(
        result.contains(&fingerprint) && result.contains(&format!("revision {}", current.rev)),
        "{result}"
    );
    let folder = format!("edit/reviews/{id}/{}", now["timeline"].as_str().unwrap());
    assert_eq!(switch["replacement"]["key"], format!("{folder}/video.mp4"));
    assert_eq!(
        switch["replacement"]["posterKey"],
        format!("{folder}/poster.jpg")
    );
    let local = &reviews_json(&home)["shared"][id]["versions"][0];
    assert_eq!(local["timeline"], now["timeline"]);
    assert_eq!(local["made"], fingerprint);
    assert_eq!(local["exportRev"], current.rev);
    let world = mock.world.lock().unwrap();
    assert_eq!(
        world.sent.iter().filter(|key| *key == first_key).count(),
        1,
        "the active video never gets overwritten"
    );
    assert_eq!(world.versions[id], 1);
}

/// Sharing an edit that was just exported shares that file: nothing renders again (#231), until the edit changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_share_right_after_an_export_shares_that_file() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let Some(shared) = share_an_edit(&home, &base, &mock, 2, (640, 360)).await else {
        eprintln!("no FFmpeg here: nothing is shared");
        return;
    };
    let (client, id) = (&shared.client, &shared.id);
    let exports = || client.app.exports.list(home.path(), id).len();
    let versions = || {
        let state = reviews_json(&home);
        state["shared"][id]["versions"].as_array().unwrap().len()
    };
    let share = || async {
        let asked = client
            .post(&format!("/api/projects/{id}/share"), json!({}))
            .await;
        assert_eq!(asked.status, StatusCode::OK, "{}", asked.text());
        let key = reviews::share_key(id);
        until("it's shared again", || {
            let job = client.app.jobs.get(&key).unwrap();
            assert_ne!(job.state, edit_server::jobs::State::Failed, "{job:?}");
            job.state == edit_server::jobs::State::Done && !client.app.reviews.sharing_now(id)
        })
        .await;
    };
    until("the first share ends", || {
        !client.app.reviews.sharing_now(id)
    })
    .await;
    assert_eq!((exports(), versions()), (1, 1));
    share().await;
    assert_eq!(exports(), 1, "the export it has is the one shared");
    assert_eq!(versions(), 1, "the same edit goes over its own version");
    client
        .app
        .store
        .update(id, "test", |edit| {
            edit.clips.retain(|clip| clip.start < 150);
            Ok(())
        })
        .unwrap();
    share().await;
    // With no note on it, the version there takes the new video, and the share says so (#229).
    assert_eq!(versions(), 1, "a changed edit takes its place");
    let job = client.app.jobs.get(&reviews::share_key(id)).unwrap();
    assert_eq!(job.args["published"]["replaced"], true);
    let made = client.app.exports.list(home.path(), id);
    assert_eq!(made.len(), 1, "exported over the last one's file");
    assert_eq!(made[0].0.frames, 150, "and it's the edit as it is now");
    // In and out points left on the timeline: an export made from them was refused for not being whole (#268).
    client
        .app
        .store
        .update(id, "test", |edit| {
            (edit.mark_in, edit.mark_out) = (Some(30), Some(89));
            edit.clips.retain(|clip| clip.start < 120);
            Ok(())
        })
        .unwrap();
    let whole = client.app.store.get(id).unwrap().project.duration();
    share().await;
    let (made, _) = client.app.exports.list(home.path(), id).remove(0);
    assert!(made.whole && made.frames == whole, "{made:?}");
}

/// The finished edit made before anyone asks (exports/ahead.rs) is the file, and the review copy, its share sends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_share_of_an_edit_made_ahead_sends_what_was_made() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let Some((client, id)) = an_edit(&home, &base, 4, (640, 360)).await else {
        eprintln!("no FFmpeg here: nothing is made");
        return;
    };
    let app = &client.app;
    let stop = Arc::new(AtomicBool::new(false));
    assert_eq!(exports::ahead::now(app, &id, &stop).await, Ok(true));
    assert_eq!(
        exports::ahead::now(app, &id, &stop).await,
        Ok(false),
        "it's made already"
    );
    let ahead = home.path().join("cache/ahead");
    let file = std::fs::read(ahead.join(format!("{id}.mp4"))).unwrap();
    let copy = std::fs::read(ahead.join(format!("{id}.copy.mp4"))).unwrap();
    assert!(
        mock.world.lock().unwrap().metadata.is_empty(),
        "nothing is shared by it"
    );
    let began = std::time::Instant::now();
    let asked = client
        .post(&format!("/api/projects/{id}/share"), json!({}))
        .await;
    assert_eq!(asked.status, StatusCode::OK, "{}", asked.text());
    until("its full quality is up", || {
        let world = mock.world.lock().unwrap();
        world
            .metadata
            .get(&id)
            .is_some_and(|meta| meta["fullKey"].is_string())
    })
    .await;
    println!("shared in {:.2} s", began.elapsed().as_secs_f64());
    until("the share ends", || !app.reviews.sharing_now(&id)).await;
    let state = reviews_json(&home);
    let version = &state["shared"][&id]["versions"][0];
    assert!(
        std::fs::read(version["path"].as_str().unwrap()).unwrap() == file,
        "the export is that file"
    );
    let prefix = format!(
        "edit/reviews/{id}/{}",
        version["timeline"].as_str().unwrap()
    );
    {
        let world = mock.world.lock().unwrap();
        assert!(world.objects[&format!("{prefix}/full.mp4")] == file);
        assert!(
            world.objects[&format!("{prefix}/video.mp4")] == copy,
            "and its copy the one made with it"
        );
        for name in ["full.mp4", "video.mp4"] {
            let key = format!("{prefix}/{name}");
            let times = world.sent.iter().filter(|sent| **sent == key).count();
            assert_eq!(times, 1, "{name} went up once, before the share");
        }
    }
    assert!(
        !ahead.join(format!("{id}.mp4")).exists(),
        "one file of it stays: the export"
    );
    assert_eq!(
        exports::ahead::now(app, &id, &stop).await,
        Ok(false),
        "it's exported"
    );

    // Changed, made ahead, and changed again before anyone asks: only what changed is rendered each time.
    app.store
        .update(&id, "test", |edit| {
            edit.clips.retain(|clip| clip.start < 450);
            Ok(())
        })
        .unwrap();
    assert_eq!(exports::ahead::now(app, &id, &stop).await, Ok(true));
    let shorter = ahead.join(format!("{id}.mp4"));
    assert_eq!(edit_engine::chunks::frames_indexed(&shorter), Ok(450));
}

/// Presses Share on an edit shared before: seconds until the link has it, and until the full-quality file is up.
async fn shared_again(client: &Client, id: &str, mock: &Mock) -> (f64, f64) {
    {
        let mut world = mock.world.lock().unwrap();
        world.calls.clear();
        world.metadata.clear();
    }
    let began = std::time::Instant::now();
    let asked = client
        .post(&format!("/api/projects/{id}/share"), json!({}))
        .await;
    assert_eq!(asked.status, StatusCode::OK, "{}", asked.text());
    let (mut link, mut full) = (None, None);
    while link.is_none() || full.is_none() {
        let gone = began.elapsed().as_secs_f64();
        assert!(gone < 3600.0, "it never went up");
        if link.is_none() && !called(mock, "reviews:publish").is_empty() {
            link = Some(gone);
        }
        let up = mock.world.lock().unwrap().metadata.get(id).cloned();
        if full.is_none() && up.is_some_and(|meta| meta["fullKey"].is_string()) {
            full = Some(gone);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    (link.unwrap_or_default(), full.unwrap_or_default())
}

/// How long the link takes after its export, on a line as fast as the team's median upload:
/// `cargo test -p edit-server --test s5b share_speed -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement, minutes long"]
async fn share_speed() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let line = 8_700_000;
    let cuts = std::env::var("CUTS").map_or(60, |cuts| cuts.parse().unwrap());
    mock.world.lock().unwrap().line = line;
    let home = Home::new();
    let Some(shared) = share_an_edit(&home, &base, &mock, cuts, (1920, 1080)).await else {
        return;
    };
    let state = reviews_json(&home);
    let file = state["shared"][&shared.id]["versions"][0]["path"]
        .as_str()
        .unwrap()
        .to_owned();
    let sizes: Vec<(String, usize)> = mock
        .world
        .lock()
        .unwrap()
        .objects
        .iter()
        .map(|(key, bytes)| {
            (
                key.rsplit('/').next().unwrap_or(key).to_owned(),
                bytes.len(),
            )
        })
        .collect();
    println!(
        "{} s of 1080p: exported in {:.1} s ({} MB); the link {:.1} s after it; the full quality {:.1} s after it; up: {sizes:?}",
        cuts * 5,
        shared.exporting.as_secs_f64(),
        std::fs::metadata(&file).unwrap().len() / 1_000_000,
        shared.link.as_secs_f64(),
        shared.full.as_secs_f64(),
    );
    let (client, id) = (shared.client, shared.id);
    until("the first share ends", || {
        !client.app.reviews.sharing_now(&id)
    })
    .await;
    client
        .app
        .store
        .update(&id, "test", |edit| {
            for clip in edit.clips.iter_mut().filter(|clip| clip.start == 4500) {
                clip.duration = 120;
            }
            Ok(())
        })
        .unwrap();
    {
        let mut world = mock.world.lock().unwrap();
        (world.parts_copied, world.part_bytes) = (0, 0);
    }
    let (link, full) = shared_again(&client, &id, &mock).await;
    let (copied, sent) = {
        let world = mock.world.lock().unwrap();
        (world.parts_copied, world.part_bytes / 1_000_000)
    };
    println!("one cut changed, shared again: the link {link:.1} s after Share, the full quality {full:.1} s; {sent} MB of its big files went up, {copied} parts were there");
    drop(client);

    // The same edit made ahead, once its agent's turn was over.
    let home = Home::new();
    let Some((client, id)) = an_edit(&home, &base, cuts, (1920, 1080)).await else {
        return;
    };
    mock.world.lock().unwrap().calls.clear();
    let began = std::time::Instant::now();
    let stop = Arc::new(AtomicBool::new(false));
    assert_eq!(exports::ahead::now(&client.app, &id, &stop).await, Ok(true));
    let making = began.elapsed().as_secs_f64();
    let shared = share_it(client, id, &mock).await;
    let pressed = shared.exporting.as_secs_f64();
    println!(
        "made ahead in {making:.1} s; Share pressed then: the link after {:.2} s, the full quality after {:.2} s",
        pressed + shared.link.as_secs_f64(),
        pressed + shared.full.as_secs_f64(),
    );
    drop(shared.client);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn earlier_videos_reuse_the_same_countdown_translation() {
    let _turn = SERIAL.lock().await;
    let (base, _) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let Some(path) = footage(home.path(), "camera.mp4", 1) else {
        eprintln!("no FFmpeg here: the earlier videos aren't exported");
        return;
    };
    let whole = client.new_project("Compilation").await;
    let part_names = ["First story", "Second story"];
    let mut parts = Vec::new();
    let app = &client.app;
    let count = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&count);
    app.asks.stand_in(Arc::new(move |question| {
        let asked: Value = serde_json::from_str(&question.prompt).unwrap();
        assert_eq!(asked["items"][0]["text"], "INTERROGATION STARTS IN");
        let text = match calls.fetch_add(1, Ordering::SeqCst) {
            0 => "INTERROGATORIO EN",
            _ => "EL INTERROGATORIO EMPIEZA EN",
        };
        Ok(json!({"items":[{"n":0,"text":text}]}).to_string())
    }));
    for (index, name) in part_names.into_iter().enumerate() {
        let part = client.new_project(name).await;
        app.store
            .update(&part, "test", |edit| {
                edit.settings.width = 320;
                edit.settings.height = 240;
                edit.media.push(
                    serde_json::from_value(json!({
                        "id":"camera","kind":"video","path":path,"name":"camera.mp4","duration":1,
                        "width":320,"height":240,"fps":30
                    }))
                    .unwrap(),
                );
                edit.clips.push(serde_json::from_value(json!({
                "id":"picture","type":"video","media":"camera","track":"v1","start":0,"duration":30
            })).unwrap());
                edit.clips.push(serde_json::from_value(json!({
                "id":"card","type":"text","name":"Countdown","text":"INTERROGATION STARTS IN",
                "track":"v2","start":0,"duration":30,"style":{"size":18}
            })).unwrap());
                Ok(())
            })
            .unwrap();
        app.store
            .update(&whole, "test", |edit| {
                let media = format!("part-{index}");
                edit.media.push(serde_json::from_value(json!({
                        "id":media,"kind":"video","path":path,"name":format!("{name}.mp4"),"duration":1,
                        "width":320,"height":240,"fps":30
            })).unwrap());
                edit.clips.push(serde_json::from_value(json!({
                "id":media,"type":"video","media":media,"track":"v1","start":index*30,"duration":30
            })).unwrap());
                Ok(())
            })
            .unwrap();
        parts.push(part);
    }

    let report = edit_server::languages::translate(app, &whole, "es")
        .await
        .unwrap();
    assert_eq!(report.earlier, 2, "{report:?}");
    for part in parts {
        let live = app.store.get(&part).unwrap();
        let translated = &live.project.languages["es"].clips["card"];
        assert_eq!(translated.text.as_deref(), Some("INTERROGATORIO EN"));
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn earlier_video_is_replaced_and_a_share_remakes_its_swept_original() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let path = footage(home.path(), "First story.mp4", 2).expect("FFmpeg for the share");
    let part = client.new_project("First story").await;
    let compilation = client.new_project("Compilation").await;
    let app = &client.app;
    app.cloud_media.keep_free.store(0, Ordering::Relaxed);
    app.blocks.set_floor(0);
    app.cloud_projects.adopt(&compilation);
    for id in [&part, &compilation] {
        app.store
            .update(id, "test", |project| {
                project.settings.width = 320;
                project.settings.height = 240;
                project.media.push(serde_json::from_value(json!({
                "id":"camera","kind":"video","path":path,"name":"First story.mp4","duration":2,
                "width":320,"height":240,"fps":30
            })).unwrap());
                project.clips.push(serde_json::from_value(json!({
                "id":"picture","type":"video","media":"camera","track":"v1","start":0,"duration":60
            })).unwrap());
                Ok(())
            })
            .unwrap();
    }
    let excerpt = || {
        let live = app.store.get(&compilation).unwrap();
        let id = live.project.languages["es"].clips["picture"]
            .media
            .as_deref()
            .unwrap();
        live.project.media(id).unwrap().clone()
    };
    edit_server::languages::translate(app, &compilation, "es")
        .await
        .unwrap();
    let folder = app.store.uploads_dir(&compilation).join("languages");
    let old = excerpt();
    let old_path = folder.join(&old.name);
    assert!(old_path.is_file());
    app.store
        .update(&part, "test", |project| {
            let edit_core::ClipContent::Video { opacity, .. } = &mut project.clips[0].content
            else {
                panic!("expected the earlier video's picture");
            };
            *opacity = 0.5;
            Ok(())
        })
        .unwrap();
    edit_server::languages::translate(app, &compilation, "es")
        .await
        .unwrap();
    let current = excerpt();
    assert_ne!(current.id, old.id);
    assert!(!old_path.exists());
    assert!(app
        .store
        .get(&compilation)
        .unwrap()
        .project
        .media(&old.id)
        .is_none());

    let share = || async {
        let started = client
            .post(
                &format!("/api/projects/{compilation}/share"),
                json!({"languages":["es"]}),
            )
            .await;
        assert_eq!(started.status, StatusCode::OK, "{}", started.text());
        let job_key = reviews::share_key(&compilation);
        until("the Spanish share is published", || {
            let job = app.jobs.get(&job_key).unwrap();
            assert_ne!(job.state, edit_server::jobs::State::Failed, "{job:?}");
            job.state == edit_server::jobs::State::Done && !app.reviews.sharing_now(&compilation)
        })
        .await;
    };
    share().await;
    assert_eq!(called(&mock, "reviews:publish").len(), 1);

    let cloud = current.cloud.as_ref().unwrap();
    until("the original and its working copy have uploaded", || {
        let world = mock.world.lock().unwrap();
        world.objects.contains_key(&cloud.original)
            && cloud
                .proxy
                .as_ref()
                .is_none_or(|proxy| world.objects.contains_key(proxy))
    })
    .await;
    let path = folder.join(&current.name);
    std::fs::remove_file(&path).unwrap();
    for key in std::iter::once(&cloud.original).chain(cloud.proxy.as_ref()) {
        mock.world.lock().unwrap().objects.remove(key);
        let cached = edit_server::cloud_media::local_path(&app.store.cache_dir(), key);
        if cached.is_file() {
            std::fs::remove_file(cached).unwrap();
        }
    }

    share().await;
    let rebuilt = excerpt();
    assert_eq!(rebuilt.id, current.id);
    assert_eq!(rebuilt.name, current.name);
    assert!(path.is_file());
    let job = app.jobs.get(&reviews::share_key(&compilation)).unwrap();
    assert_eq!(job.args["published"]["replaced"], true);
    assert!(job.args["published"]["url"].is_string());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_share_keeps_english_when_an_earlier_parts_spanish_export_fails() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let Some(path) = footage(home.path(), "Predator Teacher.mp4", 2) else {
        eprintln!("no FFmpeg here: the multilingual share isn't tried");
        return;
    };
    let part = client.new_project("Predator Teacher").await;
    let whole = client.new_project("Compilation").await;
    let app = &client.app;
    app.asks
        .stand_in(Arc::new(|_| Err("unexpected Claude request".into())));
    let original = json!({
        "id":"original","kind":"video","path":path,"name":"Predator Teacher.mp4","duration":2,
        "width":320,"height":240,"fps":30
    });
    let clip = json!({
        "id":"picture","type":"video","media":"original","track":"v1","start":0,"duration":60
    });
    for id in [&part, &whole] {
        app.store
            .update(id, "test", |edit| {
                edit.settings.width = 320;
                edit.settings.height = 240;
                edit.media
                    .push(serde_json::from_value(original.clone()).unwrap());
                edit.clips
                    .push(serde_json::from_value(clip.clone()).unwrap());
                Ok(())
            })
            .unwrap();
    }
    app.store
        .update(&part, "test", |edit| {
            edit.media.push(
                serde_json::from_value(json!({
                    "id":"dub","kind":"video","path":home.path().join("missing-dub.mp4"),
                    "name":"Spanish shot.mp4","duration":2,"width":320,"height":240,"fps":30
                }))
                .unwrap(),
            );
            edit.languages = serde_json::from_value(json!({
                "es":{"clips":{"picture":{"from":"original","media":"dub","own":true}}}
            }))
            .unwrap();
            Ok(())
        })
        .unwrap();

    let started = client
        .post(
            &format!("/api/projects/{whole}/share"),
            json!({"languages":["es","en"]}),
        )
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.text());
    let key = reviews::share_key(&whole);
    until("the share reaches publication", || {
        let job = app.jobs.get(&key).unwrap();
        assert_ne!(job.state, edit_server::jobs::State::Failed, "{job:?}");
        job.state == edit_server::jobs::State::Done
    })
    .await;
    let review = client
        .get(&format!("/api/projects/{whole}/review"))
        .await
        .json();
    assert_eq!(review["share"]["state"], "done", "{review}");
    assert!(review["share"]["url"].is_string(), "{review}");
    let reason = review["share"]["languageFailures"]["es"].as_str().unwrap();
    assert!(
        reason.starts_with("Spanish: the \"Predator Teacher\" part: export failed:"),
        "{reason}"
    );
    assert!(reason.contains("Spanish shot.mp4"), "{reason}");
    let job = app.jobs.get(&key).unwrap();
    assert!(job
        .args
        .get("inLanguages")
        .and_then(|languages| languages.get("es"))
        .is_none());
    let published = called(&mock, "reviews:publish");
    assert_eq!(published.len(), 1, "{published:?}");
    assert_eq!(
        published[0]["meta"]["languages"],
        json!([{"code":"en","original":true}])
    );
    let world = mock.world.lock().unwrap();
    assert!(world
        .objects
        .contains_key(published[0]["key"].as_str().unwrap()));
    assert!(!world.objects.keys().any(|key| key.contains("/es/")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replaced_review_file_cannot_pass_for_the_recorded_export() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let id = client.new_project("Archive").await;
    let path = home.path().join("exports/cut.mp4");
    let key = format!("edit/reviews/{id}/old/full.mp4");
    let record = serde_json::from_value(json!({
        "name":"cut.mp4", "path":path, "cloudKey":key, "bytes":1234,
        "finished_ms":now_ms(), "seconds":1.0, "frames":30, "format":"mp4"
    }))
    .unwrap();
    client.app.exports.remember(home.path(), &id, record);
    let url = format!("/api/projects/{id}/exports/cloud?path={}", path.display());
    mock.world
        .lock()
        .unwrap()
        .objects
        .insert(key.clone(), vec![7; 1235]);
    assert_eq!(client.get(&url).await.status, StatusCode::CONFLICT);
    let fetch = format!("/api/projects/{id}/exports/fetch");
    let failed = client.post(&fetch, json!({})).await;
    assert!(failed.text().contains("1234") && !path.exists());
    mock.world
        .lock()
        .unwrap()
        .objects
        .insert(key, vec![8; 1234]);
    assert_eq!(client.get(&url).await.json()["bytes"], 1234);
    assert_eq!(client.post(&fetch, json!({})).await.status, StatusCode::OK);
    assert_eq!(std::fs::read(&path).unwrap(), vec![8; 1234]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_export_is_shared_heard_approved_pulled_and_its_link_deleted() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;

    // Signed out: nothing is shared.
    let out_home = Home::new();
    let signed_out = Client::open(&out_home);
    let lone = signed_out.new_project("Alone").await;
    let refused = signed_out
        .post(&format!("/api/projects/{lone}/review/share"), json!({}))
        .await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        refused.json()["error"],
        "sharing needs Edit's cloud (the relay token)"
    );

    let home = Home::new();
    let client = open(&home, &base);
    let id = client.new_project("Review me").await;
    let none = client
        .post(&format!("/api/projects/{id}/review/share"), json!({}))
        .await;
    assert_eq!(none.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        none.json()["error"],
        "export the whole edit first: a review shares an export"
    );
    let unknown_language = client
        .post(
            &format!("/api/projects/{id}/share"),
            json!({ "languages": ["no-such-language"] }),
        )
        .await;
    assert_eq!(unknown_language.status, StatusCode::BAD_REQUEST);
    let bad_language = client
        .post(
            &format!("/api/projects/{id}/share"),
            json!({ "languages": ["en", "en"] }),
        )
        .await;
    assert_eq!(bad_language.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        client
            .post(&format!("/api/projects/{id}/share/cancel"), json!({}))
            .await
            .json(),
        json!({ "cancelled": false })
    );

    // Its cloud copy, by name: not up yet, then up.
    let cloud = format!("/api/projects/{id}/exports/cloud");
    assert_eq!(client.get(&cloud).await.status, StatusCode::BAD_REQUEST);
    let not_yet = client.get(&format!("{cloud}?name=cut.mp4")).await;
    assert_eq!(not_yet.status, StatusCode::NOT_FOUND);
    assert_eq!(not_yet.json()["error"], "cut.mp4 isn't in the cloud yet");
    mock.world
        .lock()
        .unwrap()
        .objects
        .insert(format!("edit/exports/{id}/cut.mp4"), vec![7; 1234]);
    let up = client.get(&format!("{cloud}?name=cut.mp4")).await.json();
    assert_eq!(up["bytes"], 1234);
    assert!(up["url"]
        .as_str()
        .unwrap()
        .ends_with(&format!("edit/exports/{id}/cut.mp4")));

    let Some(exported) = footage(&home.path().join("exports"), "Review me.mp4", 2) else {
        eprintln!("no FFmpeg here: the share itself isn't tried");
        return;
    };
    remember(&client, &id, &exported, 60);
    let chunks = edit_server::exports::chunk_folder(&client.app.store.cache_dir(), &id);
    std::fs::create_dir_all(&chunks).unwrap();
    std::fs::write(
        chunks.join("manifest-v1.json"),
        json!({
            "output":exported,"fps":30,"size":exported.metadata().unwrap().len(),
            "chunks":[{"key":"first","frames":30,"at":0},{"key":"second","frames":30,"at":30}]
        })
        .to_string(),
    )
    .unwrap();
    // This pre-timeline export has no saved edit to inspect. The team can check the file itself.
    let url = format!("/api/projects/{id}/review/share");
    let paused = client.post(&url, json!({})).await;
    assert_eq!(paused.status, StatusCode::CONFLICT, "{}", paused.text());
    assert!(paused.text().contains("Check the file itself"));
    assert!(called(&mock, "reviews:publish").is_empty());
    let started = client
        .post(&url, json!({"reviewed":paused.json()["review_check"]}))
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.text());
    until("the share is published", || {
        reviews_json(&home)["shared"][&id]["url"].is_string()
    })
    .await;
    let state = reviews_json(&home);
    let shared = &state["shared"][&id];
    assert_eq!(shared["reviewId"], format!("rev-{id}"));
    assert_eq!(shared["url"], "https://review.test/r/c1x");
    assert_eq!(
        reviews::review_target(&client.app, "https://review.test/r/c1x?at=4")
            .await
            .unwrap(),
        id
    );
    for link in [
        "https://review.test/r/",
        "https://review.test/r/c1",
        "https://review.test/r/c1x/more",
    ] {
        assert!(
            reviews::review_target(&client.app, link).await.is_err(),
            "{link}"
        );
    }
    assert_eq!(shared["versions"][0]["n"], 1);
    assert_eq!(
        shared["versions"][0]["path"],
        json!(exported.to_string_lossy())
    );
    let timeline = shared["versions"][0]["timeline"]
        .as_str()
        .unwrap()
        .to_owned();
    let prefix = format!("edit/reviews/{id}/{timeline}");
    {
        let world = mock.world.lock().unwrap();
        let copy = &world.objects[&format!("{prefix}/video.mp4")];
        assert!(copy.len() > 1000);
        assert!(world.objects.contains_key(&format!("{prefix}/poster.jpg")));
    }
    let published = called(&mock, "reviews:publish").remove(0);
    assert_eq!(published["sourceId"], json!(id));
    assert_eq!(published["title"], "Review me");
    assert_eq!(published["kind"], "video");
    assert_eq!(published["key"], format!("{prefix}/video.mp4"));
    assert_eq!(published["posterKey"], format!("{prefix}/poster.jpg"));
    assert_eq!(published["meta"]["timeline"], json!(timeline));
    assert_eq!(published["meta"]["durationMs"], 2000);
    assert!(published["meta"]["sections"].is_array());
    if !cfg!(target_os = "macos") {
        assert!(chunks.join("review/x264/first.mp4").is_file());
        assert!(chunks.join("review/x264/second.mp4").is_file());
    }

    // The export itself goes up behind it, at full quality, and the review is told.
    until("the full-quality upload is told", || {
        called(&mock, "reviews:setMeta")
            .iter()
            .any(|args| args["meta"]["fullKey"].is_string() && args["meta"]["fullUpload"].is_null())
    })
    .await;
    let told = called(&mock, "reviews:setMeta")
        .into_iter()
        .find(|args| args["meta"]["fullKey"].is_string())
        .unwrap();
    let full_key = told["meta"]["fullKey"].as_str().unwrap().to_owned();
    assert_eq!(told["version"], 1);
    assert_eq!(
        full_key,
        reviews::full_key_of(&prefix, &exported.to_string_lossy())
    );
    assert_eq!(
        mock.world.lock().unwrap().objects[&full_key],
        std::fs::read(&exported).unwrap()
    );

    let view = client
        .get(&format!("/api/projects/{id}/review"))
        .await
        .json();
    assert_eq!(view["review"]["url"], "https://review.test/r/c1x");
    assert_eq!(
        view["review"]["versions"],
        json!([{ "n": 1, "path": exported.to_string_lossy() }])
    );
    assert_eq!(view["notes"], json!([]));
    assert_eq!(view["next"]["replace"], true, "{view}");

    // A reviewer's note is heard: it's on the review and counts as feedback.
    mock.world.lock().unwrap().review_notes.push(json!({
        "noteId": "n1", "sourceId": id, "reviewId": format!("rev-{id}"), "version": 1, "text": "Cut the pause",
        "author": "Sam", "status": "open", "anchor": { "kind": "time", "ms": 500 }, "createdAt": 1, "updatedAt": 2,
    }));
    reviews::poll(&client.app).await.unwrap();
    let view = client
        .get(&format!("/api/projects/{id}/review"))
        .await
        .json();
    assert_eq!(view["notes"][0]["id"], "n1");
    assert_eq!(view["notes"][0]["text"], "Cut the pause");
    assert_eq!(view["notes"][0]["author"], "Sam");
    assert_eq!(view["notes"][0]["status"], "open");
    // A note on the latest version: the next share is a new version (the edit, unchanged, still says so).
    assert_eq!(
        view["next"],
        json!({ "version": 1, "replace": false, "unchanged": true })
    );
    assert_eq!(reviews::next_share(&client.app, &id), (2, false));
    assert_eq!(reviews::open_counts(&client.app).get(&id), Some(&1));
    assert_eq!(reviews_json(&home)["notes"]["n1"]["project"], json!(id));
    assert_eq!(reviews_json(&home)["cursor"], 1);
    // A note the cursor missed is found by the reconciliation.
    mock.world.lock().unwrap().review_notes.insert(
        0,
        json!({ "noteId": "n0", "sourceId": id, "version": 1, "text": "Missed", "author": "Kim", "status": "open" }),
    );
    assert_eq!(reviews::reconcile(&client.app).await, vec![id.clone()]);
    assert_eq!(reviews::open_counts(&client.app).get(&id), Some(&2));

    // The reviewer's own file comes down beside the export.
    let pulled = client
        .post(&format!("/api/projects/{id}/review/pull"), json!({}))
        .await;
    assert_eq!(pulled.status, StatusCode::OK, "{}", pulled.text());
    let pulled = pulled.json();
    assert_eq!(pulled["version"], 1);
    assert!(pulled["path"]
        .as_str()
        .unwrap()
        .ends_with("Review me-review-v1.mp4"));
    assert!(pulled["bytes"].as_u64().unwrap() > 1000);

    // Approved: the cloud notes it and so does reviews.json.
    let approved = client
        .post(&format!("/api/projects/{id}/review/approve"), json!({}))
        .await;
    assert_eq!(approved.status, StatusCode::OK, "{}", approved.text());
    assert_eq!(approved.json(), json!({ "version": 1, "deleted": [] }));
    assert_eq!(reviews_json(&home)["shared"][&id]["approved"]["version"], 1);
    assert_eq!(reviews::approved_version(&client.app, &id), Some(1));

    // Deleted for good: the cloud's review, its files and what this computer kept of it.
    let removed = client.delete(&format!("/api/projects/{id}/review")).await;
    assert_eq!(removed.status, StatusCode::OK, "{}", removed.text());
    let removed = removed.json();
    assert_eq!(removed["removed"], true);
    assert!(removed["files"].as_u64().unwrap() >= 2);
    let state = reviews_json(&home);
    assert!(state["shared"].get(&id).is_none());
    assert!(state["notes"].as_object().unwrap().is_empty());
    assert!(!mock
        .world
        .lock()
        .unwrap()
        .objects
        .keys()
        .any(|key| key.starts_with(&format!("edit/reviews/{id}/"))));
    assert!(exported.exists(), "the export itself stays");
    let gone = client.delete(&format!("/api/projects/{id}/review")).await;
    assert_eq!(gone.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        gone.json()["error"],
        "this project has no review link to delete"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approval_deletes_edits_own_older_exports_and_never_a_saved_one() {
    let _turn = SERIAL.lock().await;
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Versions").await;
    let dir = home.path().join("exports");
    std::fs::create_dir_all(&dir).unwrap();
    let names = ["own.mp4", "saved.mp4", "old.mp4", "approved.mp4"];
    let versions: Vec<Value> = names
        .iter()
        .enumerate()
        .map(|(n, name)| {
            let path = dir.join(name);
            std::fs::write(&path, noise(1000, n as u8)).unwrap();
            remember(&client, &id, &path, 60);
            json!({ "n": n + 1, "path": path })
        })
        .collect();
    // As a share's render lists its file, and as one asked for here does.
    let file = home.path().join("exports.json");
    let mut listed: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    for (name, row) in names.iter().zip(listed[&id].as_array_mut().unwrap()) {
        use std::os::unix::fs::MetadataExt;
        let meta = dir.join(name).metadata().unwrap();
        row.as_object_mut().unwrap().remove("saved");
        match *name {
            "saved.mp4" => row["saved"] = json!(true),
            "old.mp4" => {}
            _ => {
                row["managed"] = json!({ "device": meta.dev(), "inode": meta.ino(), "change": meta.ctime(),
                "changeNs": meta.ctime_nsec(), "mtime": meta.mtime(), "mtimeNs": meta.mtime_nsec(), "bytes": 1000 });
            }
        }
    }
    std::fs::write(&file, listed.to_string()).unwrap();
    std::fs::write(
        home.path().join("reviews.json"),
        json!({ "shared": { &id: { "versions": versions } } }).to_string(),
    )
    .unwrap();
    drop(client);
    let client = Client::open(&home);
    assert_eq!(
        reviews::clear_others(&client.app, &id, 4),
        [dir.join("own.mp4").to_string_lossy()]
    );
    assert!(!dir.join("own.mp4").exists());
    for name in ["saved.mp4", "old.mp4", "approved.mp4"] {
        assert!(dir.join(name).exists(), "{name}");
    }
}

// ── Google Drive ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn drive_uploads_exports_checks_links_and_imports_a_folders_videos() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    drive::forget();
    let home = Home::new();
    let client = open(&home, &base);
    let id = client.new_project("Drive me").await;
    let exports = home.path().join("exports");
    std::fs::create_dir_all(&exports).unwrap();
    let file = exports.join("Drive me.mp4");
    std::fs::write(&file, noise(300_000, 3)).unwrap();
    remember(&client, &id, &file, 60);

    // Into a folder, then again over the same file (its link kept).
    let folder = "https://drive.google.com/drive/folders/FOLDERabc123456";
    let route = format!("/api/projects/{id}/exports/drive");
    let up = client
        .post(
            &route,
            json!({ "path": file.to_string_lossy(), "folder": folder }),
        )
        .await;
    assert_eq!(up.status, StatusCode::OK, "{}", up.text());
    let up = up.json();
    let file_id = up["file_id"].as_str().unwrap().to_owned();
    assert_eq!(up["url"], drive::view_url(&file_id));
    assert_eq!(up["name"], "Drive me.mp4");
    {
        let world = mock.world.lock().unwrap();
        assert_eq!(world.drive_files[&file_id].1, noise(300_000, 3));
        assert_eq!(world.permissions, vec![file_id.clone()]);
        let (name, parents, replacing) = world.sessions.values().next().unwrap().clone();
        assert_eq!(name, "Drive me.mp4");
        assert_eq!(parents, json!(["FOLDERabc123456"]));
        assert_eq!(replacing, None);
    }
    std::fs::write(&file, noise(200_000, 9)).unwrap();
    let again = client
        .post(
            &route,
            json!({ "path": file.to_string_lossy(), "folder": folder, "replace": true }),
        )
        .await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.text());
    assert_eq!(again.json()["file_id"], json!(file_id));
    {
        let world = mock.world.lock().unwrap();
        assert_eq!(world.drive_files[&file_id].1, noise(200_000, 9));
        assert_eq!(
            world.permissions.len(),
            1,
            "a replaced file was shared already"
        );
    }
    let stranger = client
        .post(
            &route,
            json!({ "path": "/nowhere/else.mp4", "folder": folder }),
        )
        .await;
    assert_eq!(stranger.status, StatusCode::BAD_REQUEST);
    let no_folder = client
        .post(
            &route,
            json!({ "path": file.to_string_lossy(), "folder": "a folder?" }),
        )
        .await;
    assert_eq!(no_folder.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        no_folder.json()["error"],
        "the Drive folder as its link or id"
    );

    // The project's own Drive link: kept while the file is there, cleared once it's gone.
    let link = format!("/api/projects/{id}/drive");
    assert_eq!(client.get(&link).await.json(), json!({ "drive": null }));
    let set = |file: &str| {
        let file = file.to_owned();
        client
            .app
            .store
            .update(&id, "test", move |project| {
                project.drive = Some(edit_core::DriveFile {
                    url: drive::view_url(&file),
                    file_id: file,
                    name: "Drive me.mp4".to_owned(),
                    uploaded_ms: 1,
                });
                Ok(())
            })
            .unwrap();
    };
    set(&file_id);
    assert_eq!(
        client.get(&link).await.json()["drive"]["file_id"],
        json!(file_id)
    );
    set("gonefile123456");
    assert_eq!(client.get(&link).await.json(), json!({ "drive": null }));
    assert!(client.app.store.get(&id).unwrap().project.drive.is_none());

    // Footage from a link: neither a folder nor a file is refused.
    let import = format!("/api/projects/{id}/import-drive");
    let neither = client
        .post(&import, json!({ "url": "https://example.com/video" }))
        .await;
    assert_eq!(neither.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        neither.json()["error"],
        "that isn't a Google Drive folder or file link"
    );
    let empty = client
        .post(
            &import,
            json!({ "url": "https://drive.google.com/drive/folders/EMPTYabc1234567" }),
        )
        .await;
    assert_eq!(empty.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        empty.json()["error"],
        "there's no video in that Drive folder"
    );

    let Some(clip) = footage(&home.path().join("made"), "clip.mp4", 2) else {
        eprintln!("no FFmpeg here: the import itself isn't tried");
        return;
    };
    {
        let mut world = mock.world.lock().unwrap();
        world.drive_files.insert(
            "vidfile0000001".to_owned(),
            ("clip one.mp4".to_owned(), std::fs::read(&clip).unwrap()),
        );
        world.drive_files.insert(
            "docfile0000001".to_owned(),
            ("Notes".to_owned(), b"the doc".to_vec()),
        );
        world.folder = vec![
            (
                "docfile0000001".to_owned(),
                "Notes".to_owned(),
                "application/vnd.google-apps.document".to_owned(),
            ),
            (
                "vidfile0000001".to_owned(),
                "clip one.mp4".to_owned(),
                "video/mp4".to_owned(),
            ),
        ];
    }
    let url = "https://drive.google.com/drive/folders/IMPORTabc12345";
    let imported = client.post(&import, json!({ "url": url })).await;
    assert_eq!(imported.status, StatusCode::OK, "{}", imported.text());
    let imported = imported.json();
    assert_eq!(imported["added"].as_array().unwrap().len(), 1, "{imported}");
    assert_eq!(imported["errors"], json!([]));
    assert!(!imported["project"]["clips"].as_array().unwrap().is_empty());
    // Its media keeps where it came from, so it can be fetched again once the cloud's copy is cleared.
    let added = imported["added"][0].as_str().unwrap();
    let media = imported["project"]["media"]
        .as_array()
        .unwrap()
        .iter()
        .find(|media| media["id"] == added)
        .unwrap();
    assert_eq!(media["origin"], "drive:vidfile0000001", "{media}");
    let landed = client
        .app
        .store
        .uploads_dir(&id)
        .join("drive")
        .join("vidfile0000001")
        .join("clip one.mp4");
    assert_eq!(
        std::fs::read(&landed).unwrap(),
        std::fs::read(&clip).unwrap()
    );
    assert!(!client
        .app
        .store
        .uploads_dir(&id)
        .join("drive")
        .join("docfile0000001")
        .exists());
    let key = drive_import::import_key(&id, url);
    assert!(client.app.jobs.get(&key).is_none_or(|job| !job.live()));

    // One file by its link: named as Drive names it.
    let one = client
        .post(
            &import,
            json!({ "url": "https://drive.google.com/file/d/vidfile0000001/view", "place": false }),
        )
        .await;
    assert_eq!(one.status, StatusCode::OK, "{}", one.text());
}

// ── Problem reports, the log and the self-check ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reports_go_to_the_team_and_only_admins_read_them() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let app = Arc::clone(&client.app);
    assert_eq!(
        problem_reports::send(&app, "It froze").await.unwrap_err(),
        "Sign in to Edit to send a report."
    );
    let not_admin = client.get("/api/reports").await;
    assert_eq!(not_admin.status, StatusCode::BAD_REQUEST);
    assert_eq!(not_admin.json()["error"], problem_reports::ADMINS_ONLY);

    app.accounts.signed_in_for_tests(&[], false);
    app.accounts.hold_token_for_tests("test-access");
    assert_eq!(
        problem_reports::send(&app, "   ").await.unwrap_err(),
        "the report is empty"
    );
    let key = problem_reports::send(&app, "It froze\non the second cut\n\nthen came back")
        .await
        .unwrap();
    assert!(key.starts_with("edit/reports/2"), "{key}");
    let sent = String::from_utf8(mock.world.lock().unwrap().objects[&key].clone()).unwrap();
    assert!(
        sent.starts_with("From: Test Person <test@example.com>\nMac: "),
        "{sent}"
    );
    assert!(sent.ends_with("It froze\non the second cut\n\nthen came back"));
    let kept = std::fs::read_dir(home.path().join("reports-sent"))
        .unwrap()
        .count();
    assert_eq!(kept, 1);
    problem_reports::publish_latest(&app, "the latest report")
        .await
        .unwrap();
    assert!(mock
        .world
        .lock()
        .unwrap()
        .objects
        .keys()
        .any(|key| key.starts_with("edit/reports/latest/")));
    assert_eq!(
        client.get("/api/reports/latest").await.json()["error"],
        problem_reports::ADMINS_ONLY
    );

    app.accounts.signed_in_for_tests(&[], true);
    let pulled = client.get("/api/reports?days=1").await;
    assert_eq!(pulled.status, StatusCode::OK, "{}", pulled.text());
    let reports = pulled.json()["reports"].clone();
    assert_eq!(reports.as_array().unwrap().len(), 1, "{reports}");
    assert_eq!(reports[0]["key"], json!(key));
    assert_eq!(reports[0]["from"], "Test Person <test@example.com>");
    assert_eq!(reports[0]["mac"], json!(app.machine));
    assert_eq!(
        reports[0]["summary"],
        "It froze on the second cut then came back"
    );
    let latest = client.get("/api/reports/latest").await.json()["reports"].clone();
    assert_eq!(latest.as_array().unwrap().len(), 1);
    assert!(latest[0]["summary"]
        .as_str()
        .unwrap()
        .contains("the latest report"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_log_is_shipped_once_a_line_and_the_self_check_says_what_it_sees() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let app = Arc::clone(&client.app);
    let logs = home.path().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let log = logs.join("edit.log");
    std::fs::write(
        &log,
        "first line shipped\nreading /Users/jo/Private Case/tape.mp4 token=abcdef0123456789abcdef\nsecond line shipped\npartial",
    )
    .unwrap();
    let crashes = tempfile::tempdir().unwrap();
    log_ship::start(&app, Some(crashes.path().to_path_buf()));
    let shipped = |mock: &Mock| -> Vec<String> {
        let world = mock.world.lock().unwrap();
        let mut keys: Vec<&String> = world
            .objects
            .keys()
            .filter(|key| key.starts_with(log_ship::LOGS) && !key.contains("timings"))
            .collect();
        keys.sort();
        keys.iter()
            .map(|key| gunzip(&world.objects[*key]))
            .collect()
    };
    until("the log is shipped", || {
        shipped(&mock)
            .iter()
            .any(|text| text.contains("second line shipped"))
    })
    .await;
    let first = shipped(&mock).join("");
    assert!(first.contains("first line shipped"));
    for gone in ["jo/", "Private Case", "tape", "abcdef0123456789"] {
        assert!(!first.contains(gone), "{gone}: {first}");
    }
    assert!(
        !first.contains("partial"),
        "a line still being written waits"
    );
    let mut file = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
    std::io::Write::write_all(&mut file, b" now whole\nthird line shipped\n").unwrap();
    drop(file);
    log_ship::ship(&app).await;
    let all = shipped(&mock);
    let last = all
        .iter()
        .find(|text| text.contains("third line shipped"))
        .unwrap();
    assert!(last.contains("partial now whole"));
    assert!(!last.contains("first line shipped"), "each line once");

    // Edit's own crash is sent (after the lines above: saying so is a line of the log itself); the video editor
    // someone also has open isn't, whatever its name begins with.
    let report = |program: &str| {
        format!(
            "{}\n{}",
            json!({ "app_name": program, "bug_type": "309", "os_version": "macOS 26.1", "incident_id": "INCIDENT-1" }),
            json!({ "procName": program, "parentProc": "PrivateShell", "crashReporterKey": "DEVICE-1",
                "procPath": "/Users/jo/Apps/thing", "exception": { "type": "EXC_BAD_ACCESS", "signal": "SIGSEGV" },
                "threads": [], "usedImages": [] })
        )
    };
    let stamp = "2026-12-23-101500";
    for program in ["edit-window", "Editor", "Chat"] {
        std::fs::write(
            crashes.path().join(format!("{program}-{stamp}.ips")),
            report(program),
        )
        .unwrap();
    }
    let sent = || -> Vec<(String, String)> {
        let world = mock.world.lock().unwrap();
        let sent = world.objects.iter();
        sent.filter(|(key, _)| key.starts_with(log_ship::CRASHES) && key.contains(".ips"))
            .map(|(key, bytes)| (key.clone(), gunzip(bytes)))
            .collect()
    };
    log_ship::ship(&app).await;
    let crashed = sent();
    assert_eq!(crashed.len(), 1, "{crashed:?}");
    assert!(crashed[0].0.contains("edit-window"));
    assert!(crashed[0].1.contains("EXC_BAD_ACCESS"));
    for gone in ["PrivateShell", "DEVICE-1", "INCIDENT-1", "/Users/jo"] {
        assert!(!crashed[0].1.contains(gone), "{gone}");
    }

    // The self-check: Edit's own rules against this computer.
    let free = edit_server::cache_cleanup::free_bytes(home.path());
    app.cloud_media
        .keep_free
        .store(free + 10_000_000_000, Ordering::Relaxed);
    let said = remote_actions::self_check(&app);
    assert!(
        said.iter()
            .any(|line| line.contains("nothing new is kept on this computer, footage streams")),
        "{said:?}"
    );
    app.cloud_media.keep_free.store(0, Ordering::Relaxed);
    let said = remote_actions::self_check(&app);
    assert_eq!(
        said.iter()
            .any(|line| line.contains("nothing new is kept on this computer")),
        free < 2_000_000_000,
        "{said:?}"
    );
}

// ── Self-update ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_update_is_found_per_channel_checked_and_swapped_in() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let work = tempfile::tempdir().unwrap();
    let package = work.path().join("package");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(package.join("edit"), "#!/bin/sh\necho new\n").unwrap();
    std::fs::write(package.join("edit-helper"), "#!/bin/sh\necho helper\n").unwrap();
    // The existing updater installs the nightly UI through the executable bit in the tarball.
    let ui = b"#!/usr/bin/false\nnew UI";
    std::fs::write(package.join("edit-ui"), ui).unwrap();
    #[cfg(unix)]
    for name in ["edit", "edit-helper", "edit-ui"] {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(package.join(name), std::fs::Permissions::from_mode(0o755))
            .unwrap();
    }
    let tarball = work.path().join("edit.tar.gz");
    let made = std::process::Command::new("tar")
        .arg("-czf")
        .arg(&tarball)
        .arg("-C")
        .arg(&package)
        .args(["edit", "edit-helper", "edit-ui"])
        .status()
        .unwrap();
    assert!(made.success());
    let bytes = std::fs::read(&tarball).unwrap();
    let asset = format!("edit-{}.tar.gz", edit_server::update::asset_target());
    let release = |tag: &str, published: &str, digest: &str| {
        json!({
            "tag_name": tag,
            "published_at": published,
            "draft": false,
            "assets": [{
                "name": asset,
                "browser_download_url": format!("{base}/gh/download/edit.tar.gz"),
                "size": bytes.len(),
                "digest": format!("sha256:{digest}"),
            }],
        })
    };
    {
        let mut world = mock.world.lock().unwrap();
        world.releases = json!([
            release("nightly-5", "2026-01-01T00:00:00Z", &hex_of(&bytes)),
            release("nightly-99999", "2026-12-01T00:00:00Z", &hex_of(&bytes)),
            { "tag_name": "nightly-100000", "published_at": "2026-12-02T00:00:00Z", "assets": [] },
        ]);
        world.bad_releases = json!([release(
            "nightly-99999",
            "2026-12-01T00:00:00Z",
            &"0".repeat(64)
        )]);
        world.archive = bytes.clone();
    }
    let bin = work.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let exe = bin.join("edit");
    std::fs::write(&exe, "old").unwrap();

    // A download that doesn't match its checksum is refused, and nothing is swapped.
    let bad_home = Home::new();
    let bad = Client::open(&bad_home);
    let untouched = bin.join("untouched");
    std::fs::write(&untouched, "old").unwrap();
    bad.app.updater.use_sources(|sources| {
        sources.api = format!("{base}/gh-bad/releases");
        sources.feed = None;
        sources.enabled = Some(true);
        sources.exe = Some(untouched.clone());
    });
    assert_eq!(
        bad.get("/api/update").await.json()["latest"],
        "nightly-99999"
    );
    assert_eq!(
        bad.post("/api/update", json!({})).await.json()["phase"],
        "downloading"
    );
    let began = std::time::Instant::now();
    let failed = loop {
        let now = bad.get("/api/update").await.json();
        if now["phase"] == "idle" {
            break now;
        }
        assert!(
            began.elapsed() < PATIENCE,
            "the bad update never ended: {now}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(
        failed["error"]
            .as_str()
            .unwrap()
            .starts_with("the download is corrupt"),
        "{failed}"
    );
    assert_eq!(std::fs::read_to_string(&untouched).unwrap(), "old");

    let home = Home::new();
    let client = Client::open(&home);
    client.app.updater.use_sources(|sources| {
        sources.api = format!("{base}/gh/releases");
        sources.feed = None;
        sources.enabled = Some(true);
        sources.exe = Some(exe.clone());
    });
    let status = client.get("/api/update").await.json();
    assert_eq!(status["latest"], "nightly-99999", "{status}");
    assert_eq!(status["channel"], "nightly");
    assert_eq!(status["phase"], "idle");
    assert_eq!(status["enabled"], true);

    let wrong = client
        .put("/api/update/channel", json!({ "channel": "beta" }))
        .await;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        wrong.json()["error"],
        "no such channel: beta (nightly or stable)"
    );
    let stable = client
        .put("/api/update/channel", json!({ "channel": "stable" }))
        .await
        .json();
    assert_eq!(stable["channel"], "stable");
    assert_eq!(stable["latest"], Value::Null, "no stable release yet");
    assert_eq!(edit_server::update::read_channel(home.path()), "stable");
    let nightly = client
        .put("/api/update/channel", json!({ "channel": "nightly" }))
        .await
        .json();
    assert_eq!(nightly["latest"], "nightly-99999");

    let installing = client.post("/api/update", json!({})).await;
    assert_eq!(installing.status, StatusCode::OK, "{}", installing.text());
    assert_eq!(installing.json()["phase"], "downloading");
    let began = std::time::Instant::now();
    loop {
        let now = client.get("/api/update").await.json();
        if now["phase"] == "restarting" {
            break;
        }
        assert_eq!(now["error"], Value::Null, "{now}");
        assert!(began.elapsed() < PATIENCE, "never installed: {now}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        std::fs::read_to_string(&exe).unwrap(),
        "#!/bin/sh\necho new\n"
    );
    assert_eq!(
        std::fs::read_to_string(bin.join("edit.prev")).unwrap(),
        "old"
    );
    assert_eq!(
        std::fs::read_to_string(bin.join("edit-helper")).unwrap(),
        "#!/bin/sh\necho helper\n"
    );
    assert_eq!(std::fs::read(bin.join("edit-ui")).unwrap(), ui);
    until("the restart is asked for", edit_server::update::restarting).await;
}

/// Stable is there to pick once a release is out, and moves a nightly onto it, releases only from then on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stable_can_be_picked_once_a_release_is_out() {
    let _turn = SERIAL.lock().await;
    let build = |tag: &str| {
        json!({
            "tag_name": tag, "published_at": if tag.starts_with('v') { "2026-12-01T00:00:00Z" } else { "2026-12-02T00:00:00Z" },
            "draft": false,
            "assets": ([
                format!("edit-{}.tar.gz", edit_server::update::asset_target()),
                format!("Edit-{}.zip", edit_server::update::asset_target()),
            ].map(|name| json!({
                "name": name, "browser_download_url": "http://127.0.0.1:9/edit", "size": 1,
                "digest": format!("sha256:{}", "0".repeat(64)),
            }))),
        })
    };
    let newest = Arc::new(std::sync::Mutex::new("v0.0.0"));
    let latest = Arc::clone(&newest);
    let github = Router::new()
        .route(
            "/releases",
            get(move || async move { Json(json!([build("nightly-99999")])) }),
        )
        .route(
            "/releases/latest",
            get(move || async move { Json(build(*latest.lock().unwrap())) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}/releases", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, github).await.unwrap() });
    let home = Home::new();
    let client = Client::open(&home);
    let look = || {
        client.app.updater.use_sources(|sources| {
            sources.api.clone_from(&api);
            sources.feed = None;
            sources.enabled = Some(true);
        });
        client.get("/api/update")
    };
    // The first release, from before Stable was a channel, isn't one to move to.
    let status = look().await.json();
    assert_eq!(status["stable"], Value::Null, "{status}");
    *newest.lock().unwrap() = "v9.9.9";
    let status = look().await.json();
    assert_eq!(status["stable"], "v9.9.9", "{status}");
    assert_eq!(status["latest"], "nightly-99999");
    let moved = client
        .put("/api/update/channel", json!({ "channel": "stable" }))
        .await
        .json();
    assert_eq!(moved["latest"], "v9.9.9", "{moved}");
}

/// The window may disconnect before GitHub answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn update_check_finishes_after_the_client_disconnects() {
    let _turn = SERIAL.lock().await;
    let asked = Arc::new(AtomicUsize::new(0));
    let answers = Arc::new(tokio::sync::Semaphore::new(0));
    let github = Router::new().route(
        "/releases",
        get({
            let (asked, answers) = (Arc::clone(&asked), Arc::clone(&answers));
            move || async move {
                asked.fetch_add(1, Ordering::SeqCst);
                let _open = answers.acquire().await.unwrap();
                Json(json!([{
                    "tag_name": "nightly-99999",
                    "published_at": "2026-12-01T00:00:00Z",
                    "draft": false,
                    "assets": ([
                        format!("edit-{}.tar.gz", edit_server::update::asset_target()),
                        format!("Edit-{}.zip", edit_server::update::asset_target()),
                    ].map(|name| json!({
                        "name": name,
                        "browser_download_url": "http://127.0.0.1:9/edit",
                        "size": 1,
                        "digest": format!("sha256:{}", "0".repeat(64)),
                    }))),
                }]))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}/releases", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, github).await.unwrap() });
    let home = Home::new();
    let client = Client::open(&home);
    client.app.updater.use_sources(|sources| {
        sources.api = api;
        sources.feed = None;
        sources.enabled = Some(true);
    });

    // Drop the request future just as the server does on disconnect, after the
    // check starts but before the release server is allowed to reply.
    tokio::select! {
        _ = client.get("/api/update") => panic!("returned before GitHub answered"),
        _ = until("GitHub receives the check", || asked.load(Ordering::SeqCst) > 0) => {}
    }
    answers.add_permits(1);
    let began = std::time::Instant::now();
    loop {
        let now = client.get("/api/update").await.json();
        if now["latest"] == "nightly-99999" {
            break;
        }
        assert!(
            began.elapsed() < Duration::from_secs(10),
            "never found, GitHub asked {} time(s): {now}",
            asked.load(Ordering::SeqCst)
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        asked.load(Ordering::SeqCst),
        1,
        "the original check completed"
    );
}

// ── The tunnel's door ──

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// The modulus and exponent of an RSAPublicKey (RFC 8017 DER).
fn rsa_parts(der: &[u8]) -> (Vec<u8>, Vec<u8>) {
    fn length(der: &[u8], at: &mut usize) -> usize {
        let first = der[*at];
        *at += 1;
        if first < 0x80 {
            return usize::from(first);
        }
        let mut length = 0;
        for _ in 0..(first & 0x7f) {
            length = (length << 8) | usize::from(der[*at]);
            *at += 1;
        }
        length
    }
    fn integer(der: &[u8], at: &mut usize) -> Vec<u8> {
        assert_eq!(der[*at], 0x02);
        *at += 1;
        let size = length(der, at);
        let bytes = der[*at..*at + size].to_vec();
        *at += size;
        let first = bytes
            .iter()
            .position(|byte| *byte != 0)
            .unwrap_or(bytes.len());
        bytes[first..].to_vec()
    }
    let mut at = 0;
    assert_eq!(der[at], 0x30);
    at += 1;
    length(der, &mut at);
    let n = integer(der, &mut at);
    let e = integer(der, &mut at);
    (n, e)
}

fn jwt(key: &RsaKeyPair, kid: &str, claims: &Value) -> String {
    let head = b64(json!({ "alg": "RS256", "typ": "JWT", "kid": kid })
        .to_string()
        .as_bytes());
    let body = b64(claims.to_string().as_bytes());
    let signing = format!("{head}.{body}");
    let mut signature = vec![0; key.public_modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        signing.as_bytes(),
        &mut signature,
    )
    .unwrap();
    format!("{signing}.{}", b64(&signature))
}

/// A request through the door, as the tunnel brings it.
async fn knock(
    door: &Router,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> Answer {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let body = match body {
        Some(body) => {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    let response = door
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    Answer {
        status,
        headers,
        bytes,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_door_takes_good_tokens_keeps_a_session_and_answers_remote() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let key = RsaKeyPair::generate(KeySize::Rsa2048).unwrap();
    let stranger_key = RsaKeyPair::generate(KeySize::Rsa2048).unwrap();
    let (n, e) = rsa_parts(key.public_key().as_ref());
    let jwks = json!({ "keys": [{ "kty": "RSA", "kid": "k1", "alg": "RS256", "use": "sig", "n": b64(&n), "e": b64(&e) }] });
    mock.world.lock().unwrap().jwks = jwks.clone();
    let now = now_ms() / 1000;
    let claims = |sub: &str, admin: bool| json!({ "iss": base, "aud": "edit", "sub": sub, "exp": now + 3600, "iat": now, "admin": admin, "name": "Ada" });

    // The keys and the checks, on their own.
    let keys = tunnel::parse_jwks(&jwks);
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].n, n);
    let good = jwt(&key, "k1", &claims("person-test", false));
    let verified = tunnel::verify(&good, &keys, &base, "edit", now_ms()).unwrap();
    assert_eq!(verified.sub, "person-test");
    assert!(!verified.admin);
    assert_eq!(verified.name.as_deref(), Some("Ada"));
    assert!(tunnel::verify(&good, &keys, "https://elsewhere.test", "edit", now_ms()).is_err());
    assert!(tunnel::verify(&good, &keys, &base, "edit", now_ms() + 2 * 3_600_000).is_err());
    assert_eq!(
        tunnel::verify(
            &jwt(&key, "k9", &claims("person-test", false)),
            &keys,
            &base,
            "edit",
            now_ms()
        ),
        Err(tunnel::Refused::NoKey)
    );
    let forged = jwt(&stranger_key, "k1", &claims("person-test", true));
    assert!(tunnel::verify(&forged, &keys, &base, "edit", now_ms()).is_err());
    let mut tampered: Vec<&str> = good.split('.').collect();
    let admin_body = b64(claims("person-test", true).to_string().as_bytes());
    tampered[1] = &admin_body;
    assert!(tunnel::verify(&tampered.join("."), &keys, &base, "edit", now_ms()).is_err());

    let home = Home::new();
    let client = open(&home, &base);
    assert_eq!(
        client.get("/api/host/status").await.json()["tunnel"],
        Value::Null
    );
    let door = tunnel::door_router(Arc::clone(&client.app));
    let hello = "/remote/hello";
    assert_eq!(
        knock(&door, Method::GET, hello, &[], None).await.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "nobody signed in here"
    );
    client
        .app
        .accounts
        .signed_in_for_tests(&["use", "edit.bodycam"], false);
    client.app.accounts.hold_token_for_tests("owner-token");
    let unsigned = knock(&door, Method::GET, hello, &[], None).await;
    assert_eq!(unsigned.status, StatusCode::UNAUTHORIZED);
    assert_eq!(unsigned.header("cache-control"), Some("no-store"));
    let bearer = |token: &str| format!("Bearer {token}");
    for token in [
        "nonsense".to_owned(),
        forged.clone(),
        tampered.join("."),
        jwt(
            &key,
            "k1",
            &json!({ "iss": base, "aud": "other", "sub": "person-test", "exp": now + 60 }),
        ),
        jwt(
            &key,
            "k1",
            &json!({ "iss": base, "aud": "edit", "sub": "person-test", "exp": now - 3600 }),
        ),
    ] {
        let answer = knock(
            &door,
            Method::GET,
            hello,
            &[("authorization", &bearer(&token))],
            None,
        )
        .await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{token}");
    }
    let someone = jwt(&key, "k1", &claims("someone-else", false));
    let elsewhere = knock(
        &door,
        Method::GET,
        hello,
        &[("authorization", &bearer(&someone))],
        None,
    )
    .await;
    assert_eq!(elsewhere.status, StatusCode::FORBIDDEN);
    assert_eq!(
        elsewhere.json()["error"],
        "This computer's Edit is signed in to someone else."
    );

    // The owner: hello, then a session cookie that stands for the token.
    let owner = bearer(&good);
    let this = edit_server::accounts::machine_id();
    let admin = bearer(&jwt(&key, "k1", &claims("another-person", true)));
    for (auth, machine, expected) in [
        (owner.as_str(), this.as_str(), StatusCode::OK),
        (owner.as_str(), "some-other-machine", StatusCode::FORBIDDEN),
        (admin.as_str(), this.as_str(), StatusCode::FORBIDDEN),
    ] {
        let answer = knock(
            &door,
            Method::POST,
            "/api/projects",
            &[
                ("authorization", auth),
                ("x-edit-device", machine),
                ("x-edit-from-afar", "1"),
            ],
            Some(json!({"name":"On the Mini"})),
        )
        .await;
        assert_eq!(answer.status, expected, "{}", answer.text());
    }
    // Only the selected computer, on the owner's request, accepted the job.
    let found = client.get("/api/projects").await.json();
    let projects = found["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 1, "{found}");
    assert_eq!(projects[0]["name"], "On the Mini");
    assert_ne!(projects[0]["test"], true);
    let said = knock(
        &door,
        Method::GET,
        hello,
        &[("authorization", &owner)],
        None,
    )
    .await;
    assert_eq!(said.status, StatusCode::OK, "{}", said.text());
    let said = said.json();
    assert_eq!(said["name"], json!(client.app.machine));
    assert_eq!(said["person"], "test@example.com");
    assert!(said["build"].is_string());
    let session = knock(
        &door,
        Method::POST,
        "/remote/session",
        &[("authorization", &owner)],
        None,
    )
    .await;
    assert_eq!(session.status, StatusCode::OK);
    assert_eq!(
        session.json(),
        json!({ "ok": true, "expires_in": tunnel::SESSION_MS / 1000 })
    );
    let cookie = session.header("set-cookie").unwrap().to_owned();
    assert!(cookie.starts_with("edit_remote="));
    assert!(
        cookie.contains("HttpOnly")
            && cookie.contains("Secure")
            && cookie.contains("Max-Age=43200")
    );
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let by_cookie = knock(&door, Method::GET, hello, &[("cookie", &cookie)], None).await;
    assert_eq!(by_cookie.status, StatusCode::OK);
    let no_new = knock(
        &door,
        Method::POST,
        "/remote/session",
        &[("cookie", &cookie)],
        None,
    )
    .await;
    assert_eq!(no_new.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        no_new.json()["error"],
        "A session is made with the access token."
    );
    let unknown_cookie = knock(
        &door,
        Method::GET,
        hello,
        &[("cookie", "edit_remote=made-up")],
        None,
    )
    .await;
    assert_eq!(unknown_cookie.status, StatusCode::UNAUTHORIZED);
    // Behind the door, Edit's own routes.
    let routed = knock(
        &door,
        Method::GET,
        "/api/host/status",
        &[("cookie", &cookie)],
        None,
    )
    .await;
    assert_eq!(routed.status, StatusCode::OK, "{}", routed.text());
    assert_eq!(routed.json()["tunnel"], Value::Null);

    // Admin-only answers.
    for (method, path) in [
        (Method::GET, "/remote/diagnostics"),
        (Method::GET, "/remote/logs"),
        (Method::POST, "/remote/admin"),
    ] {
        let refused = knock(
            &door,
            method,
            path,
            &[("authorization", &owner)],
            Some(json!({ "do": "say" })),
        )
        .await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(refused.json()["error"], "Admins only.");
    }
    let admin = bearer(&jwt(&key, "k1", &claims("admin-person", true)));
    mock.world.lock().unwrap().support = json!({ "allowed": true, "name": "Ada" });
    let diagnostics = knock(
        &door,
        Method::GET,
        "/remote/diagnostics",
        &[("authorization", &admin)],
        None,
    )
    .await;
    assert_eq!(diagnostics.status, StatusCode::OK);
    assert!(diagnostics
        .header("content-type")
        .unwrap()
        .starts_with("text/plain"));
    assert!(!diagnostics.text().is_empty());
    let logs = knock(
        &door,
        Method::GET,
        "/remote/logs?since=1h&lines=5",
        &[("authorization", &admin)],
        None,
    )
    .await;
    assert_eq!(logs.status, StatusCode::OK, "{}", logs.text());
    assert!(logs.json()["lines"].is_array());
    // The window's own routes, reached from elsewhere: what Edit was doing, and nothing else of this computer.
    edit_server::diag::warn("import", "reading /Users/jo/Private Case/tape.mp4");
    let local = client.get("/api/logs?since=0").await.text();
    assert!(
        local.contains("Private Case"),
        "whole at the computer itself"
    );
    let away = knock(
        &door,
        Method::GET,
        "/api/logs?since=0",
        &[("authorization", &owner)],
        None,
    )
    .await;
    assert_eq!(away.status, StatusCode::OK);
    assert!(away.json()["lines"].is_array());
    assert!(away.text().contains("[path].mp4"));
    assert!(!away.text().contains("Private Case"));
    let turned_on = knock(
        &door,
        Method::POST,
        "/api/youtube/sign-in/check",
        &[("authorization", &owner)],
        Some(json!({})),
    )
    .await;
    assert_eq!(turned_on.status, StatusCode::BAD_REQUEST);
    let mut events = client.app.store.events.subscribe();
    let say = knock(
        &door,
        Method::POST,
        "/remote/admin",
        &[("authorization", &admin)],
        Some(json!({ "do": "say", "message": "Looking at your exports" })),
    )
    .await;
    assert_eq!(say.json(), json!({ "ok": true, "detail": "shown" }));
    let told = tokio::time::timeout(PATIENCE, async {
        loop {
            let event = events.recv().await.unwrap();
            let value: Value = serde_json::from_str(event.text()).unwrap();
            if value["type"] == "remote-say" {
                return value;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        told,
        json!({ "type": "remote-say", "by": "Ada", "text": "Looking at your exports" })
    );
    let unknown = knock(
        &door,
        Method::POST,
        "/remote/admin",
        &[("authorization", &admin)],
        Some(json!({ "do": "dance" })),
    )
    .await;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
    assert_eq!(unknown.json()["error"], "unknown admin action \"dance\"");
    let not_json = knock(
        &door,
        Method::POST,
        "/remote/admin",
        &[("authorization", &admin)],
        None,
    )
    .await;
    assert_eq!(not_json.status, StatusCode::BAD_REQUEST);
    let missing = knock(
        &door,
        Method::GET,
        "/remote/nothing",
        &[("authorization", &admin)],
        None,
    )
    .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}

/// "Let admins access my computers" (support.rs): an admin is let in only on the accounts site's yes, asked as the
/// owner, and what they have going ends when it says no. The owner is never asked about.
#[tokio::test]
async fn an_admin_is_let_in_only_while_the_owner_allows_it() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let key = RsaKeyPair::generate(KeySize::Rsa2048).unwrap();
    let (n, e) = rsa_parts(key.public_key().as_ref());
    mock.world.lock().unwrap().jwks = json!({ "keys": [{ "kty": "RSA", "kid": "k1", "alg": "RS256", "use": "sig", "n": b64(&n), "e": b64(&e) }] });
    let now = now_ms() / 1000;
    let bearer = |sub: &str, admin: bool| {
        let claims = json!({ "iss": base, "aud": "edit", "sub": sub, "exp": now + 3600, "iat": now, "admin": admin, "name": "Ada" });
        format!("Bearer {}", jwt(&key, "k1", &claims))
    };
    let (owner, admin) = (bearer("person-test", false), bearer("admin-person", true));
    let home = Home::new();
    let client = open(&home, &base);
    let app = &client.app;
    app.accounts
        .signed_in_for_tests(&["use", "edit.bodycam"], false);
    app.accounts.hold_token_for_tests("owner-token");
    // Every ask is a new one, and what's going is asked about ten times a second.
    app.support.ask_every_for_tests(100);
    let door = tunnel::door_router(Arc::clone(app));
    let say = |yes: Value| {
        mock.world.lock().unwrap().support = yes;
        app.support.forget();
    };
    let yes = || json!({ "allowed": true, "name": "Ada" });
    let everything = [
        (Method::GET, "/remote/hello", None),
        (Method::POST, "/remote/session", None),
        (Method::GET, "/remote/logs", None),
        (Method::GET, "/remote/diagnostics", None),
        (
            Method::POST,
            "/remote/admin",
            Some(json!({ "do": "sh", "command": "echo in" })),
        ),
        (
            Method::POST,
            "/remote/admin",
            Some(json!({ "do": "update-when-idle" })),
        ),
        (Method::GET, "/", None),
        (Method::GET, "/api/projects", None),
        (Method::GET, "/api/logs?since=0", None),
        (Method::GET, "/api/events", None),
        (Method::GET, "/api/ws", None),
        (Method::POST, "/api/exports/folder", Some(json!({}))),
        (Method::GET, "/api/host/status", None),
    ];

    // Off, no longer an admin, signed out, answers that aren't a yes, and a site that's down: nobody but the owner.
    for no in [
        json!({ "allowed": false, "why": "off" }),
        json!({ "allowed": false, "why": "not_admin" }),
        json!({ "allowed": false, "why": "signed_out" }),
        json!({ "allowed": "true" }),
        json!({}),
        json!([]),
        Value::Null,
    ] {
        say(no.clone());
        for (method, path, body) in &everything {
            let refused = knock(
                &door,
                method.clone(),
                path,
                &[("authorization", &admin)],
                body.clone(),
            )
            .await;
            assert_eq!(refused.status, StatusCode::FORBIDDEN, "{no} {path}");
            assert!(refused.header("set-cookie").is_none());
        }
    }
    assert!(!edit_server::remote_actions::update_waits_for_idle(app));
    let asked = std::mem::take(&mut mock.world.lock().unwrap().support_asked);
    assert!(
        asked.len() >= everything.len(),
        "the site was asked: {}",
        asked.len()
    );
    for one in &asked {
        assert_eq!(one["auth"], "Bearer owner-token", "asked as the owner");
        assert_eq!(one["caller"], "admin-person");
        assert_eq!(one["issued"], now.to_string());
        assert!(
            !one.to_string().contains("echo"),
            "never what was asked for"
        );
    }
    let hello = knock(
        &door,
        Method::GET,
        "/remote/hello",
        &[("authorization", &owner)],
        None,
    )
    .await;
    assert_eq!(
        hello.status,
        StatusCode::OK,
        "the owner's own way in, with the site down"
    );
    let listed = knock(
        &door,
        Method::GET,
        "/api/projects",
        &[("authorization", &owner)],
        None,
    )
    .await;
    assert_eq!(listed.status, StatusCode::OK);
    assert!(
        mock.world.lock().unwrap().support_asked.is_empty(),
        "the owner is never asked about"
    );

    // On: let in, each use named to the site and nothing more; a session ends with the permission.
    say(yes());
    let ran = knock(
        &door,
        Method::POST,
        "/remote/admin",
        &[("authorization", &admin)],
        Some(json!({ "do": "sh", "command": "echo in" })),
    )
    .await;
    assert_eq!(ran.status, StatusCode::OK, "{}", ran.text());
    assert!(ran.text().contains("in"));
    let session = knock(
        &door,
        Method::POST,
        "/remote/session",
        &[("authorization", &admin)],
        None,
    )
    .await;
    assert_eq!(
        session.json()["expires_in"],
        json!(edit_server::support::SESSION_MS / 1000)
    );
    let cookie = session
        .header("set-cookie")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let paged = knock(
        &door,
        Method::GET,
        "/api/projects",
        &[("cookie", &cookie)],
        None,
    )
    .await;
    assert_eq!(paged.status, StatusCode::OK);
    let uses: Vec<Value> = mock
        .world
        .lock()
        .unwrap()
        .support_asked
        .iter()
        .map(|one| one["what"].clone())
        .collect();
    assert!(
        uses.contains(&json!("command")) && uses.contains(&json!("edit")),
        "{uses:?}"
    );
    say(json!({ "allowed": false, "why": "off" }));
    let shut = knock(
        &door,
        Method::GET,
        "/api/projects",
        &[("cookie", &cookie)],
        None,
    )
    .await;
    assert_eq!(shut.status, StatusCode::FORBIDDEN);

    // A command still running ends within moments of the owner turning it off, and so does what it started.
    say(yes());
    let beats = home.path().join("beats");
    let command = format!(
        "while true; do echo x >> '{}'; sleep 0.05; done",
        beats.display()
    );
    let long = {
        let (door, admin) = (door.clone(), admin.clone());
        tokio::spawn(async move {
            knock(
                &door,
                Method::POST,
                "/remote/admin",
                &[("authorization", &admin)],
                Some(json!({ "do": "sh", "command": command, "seconds": 600 })),
            )
            .await
        })
    };
    let size = || std::fs::metadata(&beats).map_or(0, |one| one.len());
    until("the command runs", || size() > 4).await;
    say(json!({ "allowed": false, "why": "off" }));
    let cut = tokio::time::timeout(PATIENCE, long).await.unwrap().unwrap();
    assert_eq!(cut.status, StatusCode::FORBIDDEN);
    tokio::time::sleep(Duration::from_millis(400)).await;
    let then = size();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(size(), then, "the command went on");

    // An update left waiting for idle: not on an answer that never came, and forgotten on a no.
    say(yes());
    let left = knock(
        &door,
        Method::POST,
        "/remote/admin",
        &[("authorization", &admin)],
        Some(json!({ "do": "update-when-idle" })),
    )
    .await;
    assert_eq!(left.status, StatusCode::OK, "{}", left.text());
    assert!(edit_server::support::later_allowed(app).await);
    say(Value::Null);
    assert!(!edit_server::support::later_allowed(app).await);
    assert!(
        edit_server::remote_actions::update_waits_for_idle(app),
        "a site that's down takes nothing back"
    );
    say(json!({ "allowed": false, "why": "not_admin" }));
    assert!(!edit_server::support::later_allowed(app).await);
    assert!(!edit_server::remote_actions::update_waits_for_idle(app));
    // With nothing of an admin's left, what's waiting is the owner's own.
    assert!(edit_server::support::later_allowed(app).await);
}

#[test]
fn a_single_program_rollback_replaces_the_cli_and_retires_the_server() {
    let bin = tempfile::tempdir().unwrap();
    let unpacked = tempfile::tempdir().unwrap();
    let cli = bin.path().join("edit");
    let server = bin.path().join("edit-server");
    std::fs::write(&cli, "cli").unwrap();
    std::fs::write(&server, "server").unwrap();
    std::fs::write(unpacked.path().join("edit"), "legacy").unwrap();
    assert_eq!(
        edit_server::update::swap_all(unpacked.path(), &server).unwrap(),
        cli
    );
    assert_eq!(std::fs::read_to_string(cli).unwrap(), "legacy");
    assert!(!server.exists());
    assert_eq!(
        std::fs::read_to_string(bin.path().join("edit.prev")).unwrap(),
        "cli"
    );
    assert_eq!(
        std::fs::read_to_string(bin.path().join("edit-server.prev")).unwrap(),
        "server"
    );
}
#[tokio::test]
async fn archive_restarts_verify_the_file_and_never_replace_a_newer_export() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let app = &client.app;
    let id = "movie";
    let path = home.path().join("movie.mp4");
    let remote = "edit/exports/movie/movie.mp4";
    let bytes = noise(4096, 11);
    std::fs::write(&path, &bytes).unwrap();
    remember(&client, id, &path, 30);
    let record = app.exports.list(app.store.home(), id).remove(0).0;
    let args = json!({"output":path,"key":remote,"record":record});
    let resume = edit_server::exports::resumers(app)
        .remove("archive")
        .unwrap();
    let run = || {
        app.jobs.begin(
            "archive",
            id,
            args.as_object().unwrap().clone(),
            "",
            Some("uploading"),
        )
    };
    let job = run();
    assert!(resume(app.jobs.get(&job).unwrap()).await.is_ok());
    until("archive confirmed", || app.jobs.get(&job).is_none()).await;
    let saved = app.exports.list(app.store.home(), id).remove(0).0;
    assert_eq!(saved.cloud_key.as_deref(), Some(remote));
    assert_eq!(mock.world.lock().unwrap().objects[remote], bytes);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);

    // Killed after verification but before exports.json was updated. The
    // already uploaded version is rediscovered even if the file has gone.
    app.exports.remember(app.store.home(), id, record.clone());
    std::fs::remove_file(&path).unwrap();
    let job = run();
    assert!(resume(app.jobs.get(&job).unwrap()).await.is_ok());
    until("archive rediscovered", || app.jobs.get(&job).is_none()).await;
    assert_eq!(app.exports.list(app.store.home(), id).remove(0).0, saved);
    for endpoint in ["/api/projects/movie/exports/file", "/api/exports/file"] {
        let response = client
            .get(&format!("{endpoint}?path={}", path.display()))
            .await;
        assert_eq!(response.status, StatusCode::FOUND);
    }
    let mut wrong = saved.clone();
    wrong.cloud_key = Some("edit/exports/someone-else/movie.mp4".to_owned());
    app.exports.remember(app.store.home(), id, wrong);
    assert_eq!(
        client
            .get(&format!(
                "/api/projects/movie/exports/file?path={}",
                path.display()
            ))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    app.exports.remember(app.store.home(), id, saved.clone());
    mock.world
        .lock()
        .unwrap()
        .objects
        .insert(remote.to_owned(), vec![1, 2, 3]);
    assert!(reviews::fetch_export(app, id).await.is_err());
    assert!(!path.exists());
    mock.world
        .lock()
        .unwrap()
        .objects
        .insert(remote.to_owned(), bytes.clone());
    let fetched = reviews::fetch_export(app, id).await.unwrap();
    assert_eq!(fetched["path"], path.to_string_lossy().as_ref());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);

    let mut replacement = record;
    replacement.finished_ms += 1;
    app.exports
        .remember(app.store.home(), id, replacement.clone());
    let job = run();
    assert!(resume(app.jobs.get(&job).unwrap()).await.is_ok());
    until("superseded archive crossed off", || {
        app.jobs.get(&job).is_none()
    })
    .await;
    assert_eq!(
        app.exports.list(app.store.home(), id).remove(0).0,
        replacement
    );
}

#[tokio::test]
async fn a_resumed_full_upload_reports_real_progress_to_other_machines_until_ready() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let app = &client.app;
    app.reviews.set_timing(|timing| {
        timing.full_tries = 1;
        timing.full_report_ms = 10;
    });
    mock.world.lock().unwrap().line = 16 << 20;
    let path = home.path().join("full.mp4");
    let bytes = 11 << 20;
    std::fs::write(&path, vec![127u8; bytes]).unwrap();
    let file = reviews::Full {
        language: None,
        name: "Video".into(),
        path: path.to_string_lossy().into_owned(),
        key: "edit/reviews/video/test/full.mp4".into(),
    };
    let args = json!({"name":file.name,"key":file.key,"path":path,"version":1,"bytes":bytes});
    let job = app.jobs.begin(
        "full",
        "video",
        args.as_object().unwrap().clone(),
        &file.key,
        Some("uploading"),
    );
    let since = app.jobs.get(&job).unwrap().started_ms;
    tokio::time::sleep(Duration::from_millis(20)).await;
    reviews::full_behind(app, "video", &file, Some(1), "video").await;
    let calls = called(&mock, "reviews:setMeta");
    let mut last = 0;
    for progress in calls
        .iter()
        .map(|args| &args["meta"]["fullUpload"])
        .filter(|p| p.is_object())
    {
        assert_eq!(progress["since"], since);
        assert_eq!(progress["total"], bytes);
        let sent = progress["sent"].as_u64().unwrap();
        assert!(sent >= last && sent <= bytes as u64);
        last = sent;
    }
    assert!(last > 0, "a second computer saw no progress");
    assert_eq!(calls.last().unwrap()["meta"]["fullKey"], file.key);
    assert!(calls.last().unwrap()["meta"]["fullUpload"].is_null());
    assert!(app.jobs.get(&job).is_none());
}

#[tokio::test]
async fn a_refused_cloud_copy_never_promises_a_missing_review_download() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let app = &client.app;
    app.reviews.set_timing(|timing| timing.full_tries = 1);
    let id = "video";
    let remote = "edit/exports/video/missing.mp4";
    let path = home.path().join("missing.mp4");
    let record: ExportRecord = serde_json::from_value(json!({
        "path":path,"name":"missing.mp4","finished_ms":1,"seconds":1,"bytes":4,
        "frames":30,"whole":true,"format":"mp4","cloudKey":remote
    }))
    .unwrap();
    app.exports.remember(app.store.home(), id, record);
    let full = reviews::Full {
        language: None,
        name: "Video".to_owned(),
        path: path.to_string_lossy().into_owned(),
        key: "edit/reviews/video/test/full.mp4".to_owned(),
    };
    reviews::full_behind(app, id, &full, Some(1), id).await;
    let calls = called(&mock, "reviews:setMeta");
    assert!(!calls.is_empty());
    assert!(calls
        .iter()
        .all(|args| !args["meta"]["fullKey"].is_string()));
    assert!(app
        .jobs
        .list()
        .iter()
        .any(|job| job.kind == "full" && job.live()));

    mock.world
        .lock()
        .unwrap()
        .objects
        .insert(remote.to_owned(), vec![1, 2, 3, 4]);
    reviews::full_behind(app, id, &full, Some(1), id).await;
    assert_eq!(
        mock.world.lock().unwrap().objects[&full.key],
        vec![1, 2, 3, 4]
    );
    assert!(called(&mock, "reviews:setMeta")
        .iter()
        .any(|args| args["meta"]["fullKey"] == full.key));
}

#[tokio::test]
async fn a_repeated_storage_cursor_stops_the_listing_and_the_next_call_can_retry() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let prefix = "edit/reviews/sample/";
    {
        let mut world = mock.world.lock().unwrap();
        for token in ["first", "second", "first"] {
            world
                .object_pages
                .push_back(json!({"objects":[],"cursor":token}));
        }
        world
            .objects
            .insert(format!("{prefix}latest"), vec![1, 2, 3]);
    }
    let error = client.app.cloud.list(prefix).await.unwrap_err();
    assert!(error.to_string().contains("cursor"), "{error}");
    let retry = client.app.cloud.list(prefix).await.unwrap();
    assert_eq!(retry.len(), 1);
    assert_eq!(retry[0].size, 3);
}

#[tokio::test]
async fn a_review_deletes_each_of_its_files_once_even_across_pages() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let app = &client.app;
    reviews::update(app, |state| {
        state.insert("shared".into(),json!({"sample":{"url":"https://review.local/r/sample","reviewId":"sample","versions":[]}}));
    });
    let other = "edit/reviews/sample2/video.mp4";
    let video = "edit/reviews/sample/video.mp4";
    {
        let mut world = mock.world.lock().unwrap();
        world.objects.insert(other.into(), vec![2]);
        world.objects.insert(video.into(), vec![3]);
        let mut listed = vec![json!({"key":other}), json!({"key":video})];
        for n in 0..41 {
            let key = format!("edit/reviews/sample/thumb-{n}.jpg");
            listed.push(json!({"key":key}));
            world.objects.insert(key, vec![4]);
        }
        world
            .object_pages
            .push_back(json!({"objects":listed,"cursor":"last"}));
        world.object_pages.push_back(
            json!({"objects":[{"key":video},{"key":"edit/reviews/sample/thumb-2.jpg"}]}),
        );
    }
    let answer = reviews::remove_link(app, "sample").await.unwrap();
    assert_eq!(answer["files"], 42);
    let world = mock.world.lock().unwrap();
    assert_eq!(world.delete_batches, [40, 2]);
    assert_eq!(world.objects.get(other), Some(&vec![2]));
    assert!(!world
        .objects
        .keys()
        .any(|k| k.starts_with("edit/reviews/sample/")));
}

#[tokio::test]
async fn deleting_a_review_preserves_a_legacy_exports_last_copy() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let app = &client.app;
    let id = "legacy";
    let old = "edit/reviews/legacy/old/full.mp4";
    let path = home.path().join("video.mp4");
    let record: ExportRecord = serde_json::from_value(json!({
        "path":path,"name":"video.mp4","finished_ms":1,"seconds":1,
        "bytes":4,"frames":30,"whole":true,"format":"mp4","cloudKey":old
    }))
    .unwrap();
    app.exports.remember(app.store.home(), id, record);
    reviews::update(app, |state| {
        state.insert(
            "shared".into(),
            json!({"legacy":{"url":"https://review.local/r/old","reviewId":"old","versions":[]}}),
        );
    });
    assert!(reviews::remove_link(app, id).await.is_err());
    assert!(called(&mock, "reviews:remove").is_empty());
    mock.world
        .lock()
        .unwrap()
        .objects
        .insert(old.to_owned(), vec![3, 4, 5, 6]);
    reviews::remove_link(app, id).await.unwrap();
    let key = app
        .exports
        .list(app.store.home(), id)
        .remove(0)
        .0
        .cloud_key
        .unwrap();
    assert!(key.starts_with("edit/exports/legacy/"));
    assert_eq!(mock.world.lock().unwrap().objects[&key], vec![3, 4, 5, 6]);
    assert!(!mock.world.lock().unwrap().objects.contains_key(old));

    let second_home = Home::new();
    let second = open(&second_home, &base);
    let record: ExportRecord = serde_json::from_value(json!({
        "path":second_home.path().join("video.mp4"),"name":"video.mp4","finished_ms":1,
        "seconds":1,"bytes":4,"frames":30,"whole":true,"format":"mp4","cloudKey":old
    }))
    .unwrap();
    second
        .app
        .exports
        .remember(second.app.store.home(), id, record);
    reviews::update(&second.app, |state| {
        state.insert(
            "shared".into(),
            json!({"legacy":{"url":"https://review.local/r/old","reviewId":"old","versions":[]}}),
        );
    });
    reviews::poll(&second.app).await.unwrap();
    until("the second Mac finds the verified archive", || {
        second.app.exports.list(second.app.store.home(), id)[0]
            .0
            .cloud_key
            .as_ref()
            == Some(&key)
    })
    .await;
}

#[tokio::test]
async fn drive_resume_asks_the_saved_session_and_only_sends_missing_bytes() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    drive::forget();
    let home = Home::new();
    let client = open(&home, &base);
    let id = client.new_project("Drive resume").await;
    let file = home.path().join("export.mp4");
    let bytes = noise(300_000, 4);
    std::fs::write(&file, &bytes).unwrap();
    remember(&client, &id, &file, 60);
    let uri=format!("{base}/v1/google/www.googleapis.com/upload/drive/v3/files?uploadType=resumable&upload_id=already");
    let stamp = file
        .metadata()
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let args = json!({"path":file,"session":{"uri":uri,"size":bytes.len(),"mtime_ms":stamp}});
    {
        let mut remote = mock.world.lock().unwrap();
        remote.sessions.insert(
            "already".to_owned(),
            ("resume.mp4".to_owned(), json!([]), None),
        );
        remote.drive_prefix = Some(bytes[..262_144].to_vec());
    }
    let app = &client.app;
    let restart = drive::resumers(app).remove("drive").unwrap();
    let key = app
        .jobs
        .begin("drive", &id, args.as_object().unwrap().clone(), "", None);
    assert!(restart(app.jobs.get(&key).unwrap()).await.is_ok());
    until("Drive resumed", || app.jobs.get(&key).is_none()).await;
    let linked = app.store.get(&id).unwrap().project.drive.clone().unwrap();
    {
        let remote = mock.world.lock().unwrap();
        assert_eq!(remote.sessions.len(), 1);
        assert_eq!(remote.drive_files[&linked.file_id].1, bytes);
    }
    std::fs::write(&file, b"a new recording").unwrap();
    app.jobs
        .begin("drive", &id, args.as_object().unwrap().clone(), "", None);
    assert!(matches!(
        restart(app.jobs.get(&key).unwrap()).await,
        Err(edit_server::jobs::Resume::Gone(_))
    ));
    assert_eq!(mock.world.lock().unwrap().sessions.len(), 1);
}

/// A cloud file comes down in pieces, several at once, and is byte for byte what's there: a piece cut off goes on from
/// where it got to, a download begun before a restart from the end of what it has, and one of another version of the
/// file starts over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cloud_file_comes_down_in_pieces_and_carries_on() {
    const MIB: usize = 1 << 20;
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    client
        .app
        .cloud
        .set_timing(|timing| timing.retry_unit = Duration::from_millis(5));
    let key = "edit/originals/big.mp4";
    let bytes: Vec<u8> = (0..21 * MIB as u32 + 77)
        .map(|at| (at.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    mock.world
        .lock()
        .unwrap()
        .objects
        .insert(key.to_owned(), bytes.clone());
    let dest = home.path().join("down/big.mp4");
    let (partial, version) = (
        home.path().join("down/big.mp4.partial"),
        home.path().join("down/big.mp4.partial.etag"),
    );
    let fetched = || async {
        mock.world.lock().unwrap().ranges.clear();
        client.app.cloud.download(key, &dest, None).await.unwrap();
        assert!(std::fs::read(&dest).unwrap() == bytes);
        assert!(!partial.exists() && !version.exists());
        std::fs::remove_file(&dest).unwrap();
        mock.world.lock().unwrap().ranges.clone()
    };
    assert_eq!(fetched().await.len(), 6);
    // The first three answers cut off halfway, of whichever pieces they are: each goes on from what came of it, not from
    // its start. What the server hadn't sent yet goes with the connection: hyper holds up to 408 KiB
    // and one more of its chunks.
    mock.world.lock().unwrap().broken = 3;
    let asked = fetched().await;
    assert_eq!(asked.len(), 9, "{asked:?}");
    let mut pieces: HashMap<usize, usize> = HashMap::new();
    for range in &asked {
        let (start, last) = range["bytes=".len()..].split_once('-').unwrap();
        let (start, end) = (
            start.parse::<usize>().unwrap(),
            last.parse::<usize>().unwrap() + 1,
        );
        if let Some(before) = pieces.insert(end, start) {
            let half = before + (end - before) / 2;
            assert!(start <= half && start + MIB > half, "{asked:?}");
        }
    }
    assert_eq!(pieces.len(), 6, "{asked:?}");
    // Begun before a restart.
    let etag = format!("\"e{}\"", bytes.len());
    std::fs::write(&version, &etag).unwrap();
    std::fs::write(&partial, &bytes[..9 * MIB + 5]).unwrap();
    let asked = fetched().await;
    assert_eq!(asked.len(), 4, "{asked:?}");
    assert!(asked.contains(&format!("bytes={}-{}", 9 * MIB + 5, 13 * MIB + 4)));
    // What's here is of another version.
    std::fs::write(&version, "\"other\"").unwrap();
    std::fs::write(&partial, vec![7; 9 * MIB]).unwrap();
    assert_eq!(fetched().await.len(), 6);
    // While somebody watches a play it comes down too, two pieces at a time.
    edit_engine::util::set_playing(true);
    let asked = fetched().await;
    edit_engine::util::set_playing(false);
    assert_eq!(asked.len(), 6);
}

/// How long a cloud file takes where one download gets 2.3 MB/s of the line, the team's median.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement: run by hand"]
async fn download_speed() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let key = "edit/originals/big.mp4";
    {
        let mut world = mock.world.lock().unwrap();
        world.each = 2_300_000;
        world.objects.insert(key.to_owned(), vec![3; 100_000_000]);
    }
    let began = std::time::Instant::now();
    let dest = home.path().join("big.mp4");
    client.app.cloud.download(key, &dest, None).await.unwrap();
    println!("100 MB in {:.1} s", began.elapsed().as_secs_f64());
}

#[tokio::test]
async fn a_restarted_download_does_not_publish_a_same_size_replacement() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let app = &client.app;
    app.reviews.set_timing(|timing| timing.full_tries = 1);
    let path = home.path().join("cut.mp4");
    std::fs::write(&path, b"new!").unwrap();
    let file = reviews::Full {
        language: None,
        key: "edit/reviews/video/abc/full.mp4".to_owned(),
        name: "Video".to_owned(),
        path: path.to_string_lossy().into_owned(),
    };
    let args =
        json!({"name":file.name,"path":path,"key":file.key,"version":1,"modifiedNs":"1","bytes":4});
    app.jobs.begin(
        "full",
        "video",
        args.as_object().unwrap().clone(),
        &file.key,
        Some("uploading"),
    );
    reviews::full_behind(app, "video", &file, Some(1), "video").await;
    assert!(!mock.world.lock().unwrap().objects.contains_key(&file.key));
    assert!(called(&mock, "reviews:setMeta")
        .iter()
        .all(|args| !args["meta"]["fullKey"].is_string()));
    assert_eq!(std::fs::read(&path).unwrap(), b"new!");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cache_cleanup_frees_only_whole_confirmed_originals_and_unused_folders() {
    use edit_server::cache_cleanup::{Context, Limits};
    use std::time::SystemTime;

    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let app = Arc::clone(&client.app);
    let cache = app.store.cache_dir();
    let day = Duration::from_secs(86_400);
    let old = |path: &std::path::Path, days| {
        std::fs::File::open(path)
            .unwrap()
            .set_modified(SystemTime::now() - day * days)
            .unwrap();
    };
    let file = |path: &std::path::Path, bytes: &[u8], days| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
        old(path, days);
    };
    let recording = |id: &str, remote: Option<&[u8]>| {
        let relative = format!("originals/youtube/{id}/clip.mp4");
        let key = format!("edit/{relative}");
        let path = cache.join("cloud").join(relative);
        file(&path, b"whole recording", 2);
        if let Some(remote) = remote {
            mock.world
                .lock()
                .unwrap()
                .objects
                .insert(key.clone(), remote.to_vec());
        }
        (key, path)
    };
    let project = |id: &str, original: &str, proxy: Option<&str>, days| {
        file(
            &home.path().join("projects").join(format!("{id}.json")),
            &serde_json::to_vec(&json!({
                "media": [{"id":"clip","cloud":{"original":original, "proxy":proxy}}]
            }))
            .unwrap(),
            days,
        );
    };
    let (done, done_path) = recording("done-id", Some(b"whole recording"));
    let (short, short_path) = recording("short-id", Some(b"short"));
    let (absent, absent_path) = recording("absent-id", None);
    let (resting, resting_path) = recording("resting-id", Some(b"whole recording"));
    let (recent, recent_path) = recording("recent-id", Some(b"whole recording"));
    let (queued, queued_path) = recording("queued-id", Some(b"whole recording"));
    let (held, held_path) = recording("held-id", Some(b"whole recording"));
    let (active, active_path) = recording("active-id", Some(b"whole recording"));
    project("done", &done, None, 10);
    project("short", &short, None, 10);
    project("absent", &absent, None, 10);
    project("resting", &resting, None, 0);
    project("recent", &recent, None, 0);
    project("active", &active, None, 0);
    project("queued", &queued, None, 10);
    project("held", &held, None, 10);
    file(
        &home.path().join("jobs.json"),
        &serde_json::to_vec(&json!([
            {"kind":"upload","state":"queued","args":{"originalKey":queued}}
        ]))
        .unwrap(),
        0,
    );
    let _pin = edit_server::file_pins::pin([&held_path]);
    file(
        &home.path().join("opened.json"),
        &serde_json::to_vec(&json!({
            "recent": edit_server::files::now_ms() - 3_600_000
        }))
        .unwrap(),
        0,
    );

    let old_folder = cache.join("0123456789abcdef");
    let paid = cache.join("1123456789abcdef");
    file(&old_folder.join("preview.mp4"), b"preview", 31);
    file(&paid.join("transcript.json"), b"paid analysis", 31);
    old(&old_folder, 31);
    old(&paid, 31);

    let script = home.path().join("script/scripts/test-script");
    let local = ".originals/youtube-script-id/clip.mp4";
    let script_key = "edit/originals/youtube/script-id/clip.mp4";
    let script_path = script.join(local);
    file(&script_path, b"whole recording", 2);
    file(
        &script.join("edit-shared.json"),
        &serde_json::to_vec(&json!([
            {"source":"youtube:script-id","key":script_key,"file":local}
        ]))
        .unwrap(),
        2,
    );
    mock.world
        .lock()
        .unwrap()
        .objects
        .insert(script_key.to_owned(), b"whole recording".to_vec());

    let context = Context {
        home: home.path().to_owned(),
        cache,
        busy: ["active".to_owned()].into(),
        free: Some(0),
        ..Context::default()
    };
    let pass = |free_bytes| {
        let app = Arc::clone(&app);
        let context = context.clone();
        tokio::task::spawn_blocking(move || {
            app.platform.cleaner.pass(
                &context,
                &Limits {
                    free_bytes,
                    unused: true,
                    ..Limits::default()
                },
                edit_server::files::now_ms(),
            );
        })
    };
    pass(0).await.unwrap();
    assert!(!done_path.exists());
    assert!(!old_folder.exists());
    assert!(paid.exists());
    assert!(resting_path.exists());
    assert!(script_path.exists());

    pass(1_000_000).await.unwrap();
    assert!(!resting_path.exists());
    assert!(!script_path.exists());
    for held in [
        &short_path,
        &absent_path,
        &recent_path,
        &active_path,
        &queued_path,
        &held_path,
    ] {
        assert!(held.exists(), "kept {}", held.display());
    }
    let proxy = "edit/proxies/youtube/recent-id/clip.mp4";
    project("recent", &recent, Some(proxy), 0);
    file(
        &edit_server::cloud_media::local_path(&context.cache, proxy),
        b"proxy",
        2,
    );
    pass(1_000_000).await.unwrap();
    assert!(
        !recent_path.exists(),
        "a recently opened project can give up its original once its proxy is here"
    );
}

#[tokio::test]
async fn review_poll_rearchives_a_local_export_when_its_link_is_gone() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let app = &client.app;
    let path = home.path().join("video.mp4");
    let bytes = vec![3, 4, 5, 6];
    std::fs::write(&path, &bytes).unwrap();
    let record: ExportRecord = serde_json::from_value(json!({
        "path":path,"name":"video.mp4","finished_ms":1,"seconds":1,"bytes":4,
        "frames":30,"whole":true,"format":"mp4","cloudKey":"edit/reviews/remote/old/full.mp4"
    }))
    .unwrap();
    app.exports.remember(app.store.home(), "remote", record);
    reviews::update(app, |state| {
        state.insert(
            "shared".into(),
            json!({"remote":{"url":"https://review.local/r/old","reviewId":"old","versions":[]}}),
        );
    });
    reviews::poll(app).await.unwrap();
    let key = || {
        app.exports.list(app.store.home(), "remote")[0]
            .0
            .cloud_key
            .clone()
            .unwrap()
    };
    until("the export gets its own archive", || {
        key().starts_with("edit/exports/remote/")
    })
    .await;
    assert_eq!(mock.world.lock().unwrap().objects[&key()], bytes);
}

#[tokio::test]
async fn check_in_reports_a_cloud_import_as_busy() {
    let _turn = SERIAL.lock().await;
    let (base, mock) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let app = &client.app;
    reviews::check_in(app).await.unwrap();
    app.jobs.begin(
        "media",
        "project",
        serde_json::Map::new(),
        "",
        Some("importing footage"),
    );
    reviews::check_in(app).await.unwrap();
    let calls = called(&mock, "reviews:checkIn");
    assert_eq!(calls[0]["busy"], false);
    assert_eq!(calls[1]["busy"], true);
}

#[tokio::test]
async fn devices_only_names_this_persons_computers_and_never_falls_back_to_local() {
    let _turn = SERIAL.lock().await;
    let home = Home::new();
    let client = Client::open(&home);
    let route = "/api/devices";
    let personal = |id: &str| {
        let hash = format!("{:x}", Sha256::digest(format!("edit-dev:person-test:{id}")));
        json!({"machine": id, "name":"Mini", "hostname":format!("edit-dev-{:.16}.spheceo.com",hash),
              "persistent":true, "online":false, "build":"1"})
    };
    let mut stranger = personal("other-1234");
    stranger["sub"] = json!("someone-else");
    let mut injection = personal("typo-12345");
    injection["hostname"] = json!("elsewhere.example");
    let directory = json!({"devices":[personal("mini-12345"), stranger, injection]});
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let relay = Router::new().route(
        "/v1/devices",
        get(move |headers: HeaderMap| async move {
            assert_eq!(
                headers.get(header::AUTHORIZATION).unwrap(),
                "Bearer device-test"
            );
            Json(directory)
        }),
    );
    let forgotten = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let kept = Arc::clone(&forgotten);
    let relay = relay.route(
        "/v1/devices/{machine}",
        axum::routing::delete(
            move |axum::extract::Path(machine): axum::extract::Path<String>| async move {
                kept.lock().unwrap().push(machine.clone());
                Json(json!({"forgotten": machine}))
            },
        ),
    );
    tokio::spawn(async move {
        axum::serve(listener, relay).await.unwrap();
    });
    client.app.relay.set_url(&base);
    assert_eq!(client.get(route).await.status, StatusCode::UNAUTHORIZED);
    client.app.accounts.signed_in_for_tests(&["use"], true);
    client.app.accounts.hold_token_for_tests("device-test");
    let answer = client.get(route).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let found = answer.json();
    assert_eq!(found["devices"].as_array().unwrap().len(), 2);
    assert_eq!(found["devices"][0]["machine"], found["local"]);
    assert_eq!(found["devices"][0]["online"], true);
    assert_eq!(
        found["devices"][0]["build"],
        edit_server::config::current_build()
    );
    assert_eq!(found["devices"][1]["machine"], "mini-12345");
    assert_eq!(found["devices"][1]["build"], "1");
    for private in [
        "hostname",
        "person-test",
        "device-test",
        "other-1234",
        "typo-12345",
    ] {
        assert!(!answer.text().contains(private));
    }
    for path in [
        "other-1234/api/projects",
        "typo-12345/api/projects",
        "mini-12345/api/account/sign-out",
        "mini-12345/api/devices/other-1234/api/projects",
        "mini-12345/remote/admin",
    ] {
        assert_eq!(
            client.get(&format!("{route}/{path}")).await.status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    // Only this person's own computers can be taken off the list, and never the one in use.
    let local = found["local"].as_str().unwrap();
    for id in ["other-1234", "typo-12345", local] {
        let answer = client.delete(&format!("{route}/{id}")).await;
        assert!(answer.status.is_client_error(), "{id}");
    }
    assert!(forgotten.lock().unwrap().is_empty());
    let answer = client.delete(&format!("{route}/mini-12345")).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    assert_eq!(*forgotten.lock().unwrap(), ["mini-12345"]);
    // Its update is asked of it, like any other request.
    let update = client
        .post("/api/devices/mini-12345/api/update", json!({}))
        .await;
    assert_eq!(update.status, StatusCode::SERVICE_UNAVAILABLE);
    let queued = client
        .post(
            "/api/devices/mini-12345/api/chat-queue/thumbnail/doc",
            json!({"action":"add", "message":{"id":"123456789012345678901234","text":"Only on the Mini"}}),
        )
        .await;
    assert_eq!(queued.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(!home.path().join("chat-queues").exists());
    let made = client
        .post(
            "/api/devices/mini-12345/api/projects",
            json!({"name":"Wrong place"}),
        )
        .await;
    assert_eq!(made.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(client.get("/api/projects").await.json()["projects"]
        .as_array()
        .unwrap()
        .is_empty());
}
