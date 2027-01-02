//! Slice 5a: cloud projects (the lock's lease, push and pull between two machines, take-over, release, delete),
//! cloud media (the backfill's uploads, the shared analysis, streams and the 2 MiB blocks, the loopback reader),
//! archived projects, where footage is (pull, evict) and the sidecars (chat, research). Everything answers from a
//! mock relay, R2 and Convex in this process; each Edit runs on a temporary home.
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
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use common::{bare, Client, Home, HOST};
use edit_core::{Clip, Media, Project, Track};
use edit_server::cloud::SCRIPT_KEYS;
use edit_server::cloud_blocks::Priority;
use edit_server::script::locks::LOCK_PREFIX;
use edit_server::{archive, cloud_media, cloud_projects, refetch, research_cloud};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// What a test waits for at most.
const PATIENCE: Duration = Duration::from_secs(30);

/// The chat's sync state and the log are the process's: tests take turns.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// ── The mock relay, R2 and Convex ──

#[derive(Clone, Debug)]
struct Lock {
    holder: String,
    token: String,
    until: u64,
}

#[derive(Clone, Debug, Default)]
struct Row {
    rev: u64,
    storage: String,
    name: String,
    summary: Value,
    updated_by: String,
    archived: Value,
    restore: Value,
    footage_cleared: Value,
}

#[derive(Default)]
struct World {
    base: String,
    objects: HashMap<String, Vec<u8>>,
    // Model an original larger than the test disk without allocating it.
    head_sizes: HashMap<String, u64>,
    uploads: HashMap<String, HashMap<u64, Vec<u8>>>,
    creates: u32,
    /// R2 reads: (key, range asked).
    gets: Vec<(String, String)>,
    storage: HashMap<String, String>,
    slow_body_started: Option<tokio::sync::oneshot::Sender<()>>,
    pause_get: Option<(String, tokio::sync::oneshot::Receiver<()>)>,
    pause_put: Option<(String, tokio::sync::oneshot::Receiver<()>)>,
    stored: u32,
    projects: BTreeMap<String, Row>,
    locks: HashMap<String, Lock>,
    lease_ms: Option<u64>,
    tokens: u32,
    media: BTreeMap<String, Value>,
    calls: Vec<(String, Value)>,
    /// How long Convex takes to answer (ms).
    answer_ms: u64,
    /// Google Drive's files, by id: name and bytes.
    drive: HashMap<String, (String, Vec<u8>)>,
    backfill_sockets: HashMap<String, tokio::sync::mpsc::UnboundedSender<Value>>,
    backfill_file: Option<(PathBuf, PathBuf)>,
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
        "head" => {
            world
                .calls
                .push(("mock:head".to_owned(), json!({"key":key})));
            let size = world
                .head_sizes
                .get(&key)
                .copied()
                .or_else(|| world.objects.get(&key).map(|bytes| bytes.len() as u64));
            match size {
                Some(size) => {
                    json!({ "exists": true, "size": size, "etag": format!("\"e{size}\"") })
                }
                None => json!({ "exists": false }),
            }
        }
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
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let etag = format!("\"e{}\"", bytes.len());
    let release = {
        let mut remote = world.lock().unwrap();
        if remote
            .pause_put
            .as_ref()
            .is_some_and(|(wait, _)| *wait == key)
        {
            remote.pause_put.take().map(|(_, release)| release)
        } else {
            None
        }
    };
    if let Some(release) = release {
        let _ = release.await;
    }
    let mut remote = world.lock().unwrap();
    remote
        .calls
        .push(("mock:objectPut".to_owned(), json!({"key":key})));
    if headers.get(header::IF_NONE_MATCH).is_some_and(|v| v == "*")
        && remote.objects.contains_key(&key)
    {
        return refused(StatusCode::PRECONDITION_FAILED, "PreconditionFailed");
    }
    if let Some(expected) = headers.get(header::IF_MATCH) {
        if remote
            .objects
            .get(&key)
            .is_none_or(|body| expected != format!("\"e{}\"", body.len()).as_str())
        {
            return refused(StatusCode::PRECONDITION_FAILED, "PreconditionFailed");
        }
    }
    if key.starts_with("edit/footage-recovery/") {
        if let Some((fixture, file)) = remote.backfill_file.take() {
            std::fs::rename(file, fixture).unwrap();
        }
    }
    remote.objects.insert(key, bytes.to_vec());
    ([(header::ETAG, etag)], "").into_response()
}

/// An object, or the range asked of it (206).
async fn object_get(
    State(world): State<Shared>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Response {
    let range = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let paused = {
        let mut remote = world.lock().unwrap();
        remote.gets.push((key.clone(), range.clone()));
        if remote.pause_get.as_ref().is_some_and(|(id, _)| id == &key) {
            remote.pause_get.take().map(|(_, release)| release)
        } else {
            None
        }
    };
    if let Some(paused) = paused {
        let _ = tokio::time::timeout(PATIENCE, paused).await;
    }
    let world = world.lock().unwrap();
    let Some(bytes) = world.objects.get(&key).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let etag = format!("\"e{}\"", bytes.len());
    if headers
        .get(header::IF_MATCH)
        .is_some_and(|expected| expected != etag.as_str())
    {
        return StatusCode::PRECONDITION_FAILED.into_response();
    }
    let size = bytes.len() as u64;
    let Some((from, to)) = range
        .strip_prefix("bytes=")
        .and_then(|range| range.split_once('-'))
    else {
        return (
            [
                (header::ETAG, etag),
                (header::CONTENT_TYPE, "video/mp4".to_owned()),
            ],
            bytes,
        )
            .into_response();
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
    let piece = bytes[from as usize..=to as usize].to_vec();
    (
        StatusCode::PARTIAL_CONTENT,
        [
            (header::ETAG, etag),
            (header::CONTENT_TYPE, "video/mp4".to_owned()),
            (header::CONTENT_RANGE, format!("bytes {from}-{to}/{size}")),
            (header::ACCEPT_RANGES, "bytes".to_owned()),
        ],
        piece,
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

async fn storage_post(State(world): State<Shared>, body: String) -> Json<Value> {
    let mut world = world.lock().unwrap();
    world.stored += 1;
    let id = format!("storage-{}", world.stored);
    world.storage.insert(id.clone(), body);
    Json(json!({ "storageId": id }))
}

async fn storage_get(State(world): State<Shared>, Path(id): Path<String>) -> Response {
    let (body, slow) = {
        let mut world = world.lock().unwrap();
        (
            world.storage.get(&id).cloned(),
            world.slow_body_started.take(),
        )
    };
    match (body, slow) {
        (Some(body), Some(started)) => {
            let body = futures_util::stream::once(async move {
                let _ = started.send(());
                // The old blocking deadline was 2 × quick + 5 s, or 5.4 s in this test.
                tokio::time::sleep(Duration::from_secs(6)).await;
                Ok::<_, std::convert::Infallible>(body)
            });
            axum::body::Body::from_stream(body).into_response()
        }
        (Some(body), None) => body.into_response(),
        (None, _) => StatusCode::NOT_FOUND.into_response(),
    }
}

fn failed(code: &str, message: &str, data: Value) -> Response {
    let mut data = data;
    data["code"] = json!(code);
    Json(json!({ "status": "error", "errorMessage": message, "errorData": data })).into_response()
}

fn lock_of(world: &World, id: &str) -> Option<Lock> {
    world
        .locks
        .get(id)
        .filter(|lock| lock.until > now_ms())
        .cloned()
}

fn row_json(world: &World, id: &str, row: &Row) -> Value {
    let lock = lock_of(world, id).map_or(
        Value::Null,
        |lock| json!({ "holder": lock.holder, "until": lock.until }),
    );
    json!({
        "projectId": id,
        "name": row.name,
        "rev": row.rev,
        "bodyUrl": format!("{}/storage/{}", world.base, row.storage),
        "lock": lock,
        "summary": row.summary,
        "updatedBy": row.updated_by,
        "updatedAt": now_ms(),
        "archived": row.archived,
        "restore": row.restore,
        "footageCleared": row.footage_cleared,
    })
}

async fn convex(State(world): State<Shared>, Json(body): Json<Value>) -> Response {
    let answer_ms = world.lock().unwrap().answer_ms;
    if answer_ms > 0 {
        tokio::time::sleep(Duration::from_millis(answer_ms)).await;
    }
    let mut world = world.lock().unwrap();
    let path = body["path"].as_str().unwrap_or_default().to_owned();
    let args = body["args"].clone();
    world.calls.push((path.clone(), args.clone()));
    let id = args["projectId"].as_str().unwrap_or_default().to_owned();
    let lock_until = now_ms() + world.lease_ms.unwrap_or(3_000);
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
                            until: lock_until,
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
                    lock.until = lock_until;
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
        "edit:getProject" => match world.projects.get(&id).cloned() {
            Some(row) => row_json(&world, &id, &row),
            None => Value::Null,
        },
        "edit:listProjects" => {
            let rows: Vec<Value> = world
                .projects
                .clone()
                .iter()
                .map(|(id, row)| row_json(&world, id, row))
                .collect();
            json!(rows)
        }
        "edit:deleteProject" => {
            let token = args["lockToken"].as_str();
            if let Some(lock) = lock_of(&world, &id) {
                if Some(lock.token.as_str()) != token {
                    return failed(
                        "locked",
                        "someone else is editing it",
                        json!({ "heldBy": lock.holder }),
                    );
                }
            }
            let deleted = world.projects.remove(&id).is_some();
            world.locks.remove(&id);
            json!({ "deleted": deleted })
        }
        "edit:uploadUrl" => json!(format!("{}/upload", world.base)),
        "edit:commitProject" => {
            let holder = args["holder"].as_str().unwrap_or_default().to_owned();
            if let Some(lock) = lock_of(&world, &id) {
                if lock.holder != holder || args["lockToken"].as_str() != Some(lock.token.as_str())
                {
                    return failed(
                        "locked",
                        "someone else is editing it",
                        json!({ "heldBy": lock.holder }),
                    );
                }
            }
            let base = args["baseRev"].as_u64().unwrap_or(0);
            let row = world.projects.entry(id).or_default();
            if row.rev != base {
                return failed("conflict", "the cloud has a newer version", json!({}));
            }
            row.rev += 1;
            row.storage = args["storageId"].as_str().unwrap_or_default().to_owned();
            row.name = args["name"].as_str().unwrap_or_default().to_owned();
            row.summary = args["summary"].clone();
            row.updated_by = holder;
            json!({ "rev": row.rev })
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
        "edit:clearRestore" => {
            if let Some(row) = world.projects.get_mut(&id) {
                row.archived = Value::Null;
                row.restore = Value::Null;
                row.footage_cleared = Value::Null;
            }
            Value::Null
        }
        _ => Value::Null,
    };
    Json(json!({ "status": "success", "value": value })).into_response()
}

/// Google Drive's files through the relay's gateway (`/v1/google/www.googleapis.com/drive/v3/files/<id>`): a file's
/// name, or its bytes (`alt=media`, from a range when asked).
async fn google(
    State(world): State<Shared>,
    Path(rest): Path<String>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
    headers: HeaderMap,
) -> Response {
    let world = world.lock().unwrap();
    let Some(id) = rest.strip_prefix("www.googleapis.com/drive/v3/files/") else {
        return refused(StatusCode::NOT_FOUND, "not found");
    };
    let Some((name, bytes)) = world.drive.get(id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": { "message": "File not found" } })),
        )
            .into_response();
    };
    if !query.unwrap_or_default().contains("alt=media") {
        let md5 = format!("{:x}", md5::Md5::digest(bytes));
        return Json(
            json!({ "name": name,"size":bytes.len().to_string(),"version":"1","md5Checksum":md5 }),
        )
        .into_response();
    }
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|r| r.strip_prefix("bytes="))
        .and_then(|s| s.split_once('-'));
    let Some((start, end)) = range else {
        return bytes.clone().into_response();
    };
    let start = start.parse::<usize>().unwrap();
    let end = end
        .parse::<usize>()
        .unwrap_or(bytes.len().saturating_sub(1));
    let Some(part) = bytes.get(start..=end) else {
        return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
    };
    (
        StatusCode::PARTIAL_CONTENT,
        [(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{}", bytes.len()),
        )],
        part.to_vec(),
    )
        .into_response()
}

/// The relay can copy a Drive recording into R2 without using the local uplink.
async fn drive_job(
    State(world): State<Shared>,
    Path(route): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let mut world = world.lock().unwrap();
    world.calls.push((format!("jobs/{route}"), body.clone()));
    match route.as_str() {
        "drive" => Json(json!({"id":body["file"],"status":"queued"})).into_response(),
        "status" => {
            let id = body["id"].as_str().unwrap();
            let Some((_, bytes)) = world.drive.get(id).cloned() else {
                return Json(json!({"status":"errored"})).into_response();
            };
            let size = bytes.len();
            world
                .objects
                .insert(body["key"].as_str().unwrap().to_owned(), bytes);
            Json(json!({"status":"complete","bytes":size})).into_response()
        }
        _ => refused(StatusCode::NOT_FOUND, "not found"),
    }
}

/// The upgraded machines line registers a storage root and receives backfill frames.
async fn backfill_socket(State(world): State<Shared>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |mut socket| async move {
        let (send, mut receive) = tokio::sync::mpsc::unbounded_channel::<Value>();
        loop {
            tokio::select! {
                incoming = socket.recv() => match incoming {
                    Some(Ok(Message::Text(text))) => {
                        let frame: Value = serde_json::from_str(&text).unwrap();
                        if frame["t"] == "backfill-address" {
                            let root = frame["root"].as_str().unwrap().to_owned();
                            world.lock().unwrap().backfill_sockets.insert(root, send.clone());
                        }
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    _ => {}
                },
                frame = receive.recv() => {
                    let Some(frame) = frame else { break };
                    if socket.send(Message::Text(frame.to_string().into())).await.is_err() {
                        break;
                    }
                }
            }
        }
    })
}

async fn ask_backfill(State(world): State<Shared>, Json(body): Json<Value>) -> Json<Value> {
    let mut world = world.lock().unwrap();
    world.calls.push(("mock:askBackfill".into(), body.clone()));
    let Some(root) = body["roots"].get(0).and_then(Value::as_str) else {
        return Json(json!({"asked":[]}));
    };
    let Some(send) = world.backfill_sockets.get(root) else {
        return Json(json!({"asked":[]}));
    };
    if let Some((fixture, file)) = &world.backfill_file {
        // Both Apps share the test's filesystem. Make the file visible for A's upload only.
        std::fs::rename(fixture, file).unwrap();
    }
    send.send(json!({"t":"backfill","project":body["project"]}))
        .unwrap();
    Json(json!({"asked":[{"root":root,"machine":"source-mac"}]}))
}

/// The mock, listening on loopback: its base URL and its world.
async fn mock() -> (String, Shared) {
    let world: Shared = Arc::default();
    let router = Router::new()
        .route("/v1/cloud/r2/{*route}", post(r2))
        .route("/v1/cloud/jobs/{route}", post(drive_job))
        .route("/v1/cloud/convex", post(convex))
        .route("/v1/cloud/scripts/convex", post(convex))
        .route("/v1/machines/socket", get(backfill_socket))
        .route("/v1/machines/backfill", post(ask_backfill))
        .route("/r2/{*key}", put(object_put).get(object_get))
        .route(
            "/api/cloud/reader/{*path}",
            get(|| async { StatusCode::BAD_GATEWAY }),
        )
        .route("/part/{id}/{n}", put(part_put))
        .route("/upload", post(storage_post))
        .route("/storage/{id}", get(storage_get))
        .route("/v1/google/{*rest}", get(google))
        .with_state(Arc::clone(&world));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    world.lock().unwrap().base = base.clone();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (base, world)
}

/// An Edit on a temporary home with the cloud on (a relay token), asking the mock, with short waits.
fn open(home: &Home, base: &str, start: bool) -> Client {
    with_cloud(Client::open(home), base, start)
}

fn with_cloud(client: Client, base: &str, start: bool) -> Client {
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
    assert!(cloud_projects::timing_problems(&app.cloud_projects.timing()).is_empty());
    app.cloud_media
        .keep_free
        .store(0, std::sync::atomic::Ordering::Relaxed);
    app.blocks.set_floor(0);
    if start {
        cloud_projects::start(app);
    }
    client
}

/// Waits until `check` holds, saying `what` when it never does.
async fn until(what: &str, check: impl FnMut() -> bool) {
    until_within(what, PATIENCE, check).await;
}

/// `until`, for work that encodes footage for real (a bring-back): a busy Mac runner takes past `PATIENCE`.
async fn until_within(what: &str, patience: Duration, mut check: impl FnMut() -> bool) {
    let began = std::time::Instant::now();
    while !check() {
        assert!(began.elapsed() < patience, "never happened: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn until_async<F, Fut>(what: &str, check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    until_async_within(what, PATIENCE, check).await;
}

/// `until_async`, for an export that draws its graphics first: twelve took a busy Mac runner past `PATIENCE`.
async fn until_async_within<F, Fut>(what: &str, patience: Duration, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let began = std::time::Instant::now();
    while !check().await {
        assert!(began.elapsed() < patience, "never happened: {what}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

/// A page with project `id` open on `client`'s machine, saying so as the editor does (until dropped).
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
            app.cloud_projects.viewing(&id, &page);
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }))
}

fn called(world: &Shared, path: &str) -> usize {
    world
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter(|(one, _)| one == path)
        .count()
}

/// Changes project `id` as a person here does (on a blocking thread: the cloud's gate may wait on the lock).
async fn change(client: &Client, id: &str, edit: impl FnOnce(&mut Project) + Send + 'static) {
    let (app, id) = (Arc::clone(&client.app), id.to_owned());
    tokio::task::spawn_blocking(move || {
        app.store
            .update(&id, "", |project| {
                edit(project);
                Ok(())
            })
            .unwrap();
    })
    .await
    .unwrap();
}

fn project_of(client: &Client, id: &str) -> Option<Arc<Project>> {
    client.app.store.cached(id).map(|live| live.project)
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

fn media(value: Value) -> Media {
    serde_json::from_value(value).unwrap()
}

/// A request with a range, as the page's player and FFmpeg read.
async fn ranged(client: &Client, path: &str, range: &str) -> common::Answer {
    client
        .send(bare(
            Method::GET,
            path,
            &[
                ("host", HOST),
                ("x-edit-token", client.token.as_str()),
                ("range", range),
            ],
        ))
        .await
}

// ── Cloud projects ──

#[tokio::test]
async fn concurrent_writes_wait_for_one_claim_and_its_slow_body() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let app = &client.app;
    let id = client.new_project("Local copy").await;
    app.cloud_projects.adopt(&id);
    app.cloud_projects.with(&id, |entry| {
        *entry = cloud_projects::Entry::new(cloud_projects::Saved::default());
    });
    app.cloud_projects.set_timing(|t| {
        t.quick = 200;
        t.slow = 15_000;
    });
    cloud_projects::start(app);
    // Register the runtime without a sync loop to independently acquire the lock.
    app.cloud_projects.stop();
    let (started, downloading) = tokio::sync::oneshot::channel();
    {
        let mut row = world.lock().unwrap();
        row.lease_ms = Some(15_000);
        let mut project = (*project_of(&client, &id).unwrap()).clone();
        project.name = "Newer cloud copy".to_owned();
        row.storage
            .insert("body".to_owned(), serde_json::to_string(&project).unwrap());
        row.projects.insert(
            id.clone(),
            Row {
                rev: 1,
                storage: "body".to_owned(),
                ..Row::default()
            },
        );
        row.slow_body_started = Some(started);
    }
    let write = || {
        let (projects, id) = (Arc::clone(&app.cloud_projects), id.clone());
        tokio::task::spawn_blocking(move || {
            projects.may_write_blocking(&id, false, false)?;
            Ok::<_, String>(projects.saved_rev(&id))
        })
    };
    let first = write();
    tokio::time::timeout(PATIENCE, downloading)
        .await
        .unwrap()
        .unwrap();
    let second = write();
    let (first, second) = tokio::join!(first, second);
    assert_eq!((first.unwrap(), second.unwrap()), (Ok(1), Ok(1)));
    assert_eq!(called(&world, "edit:acquireLock"), 1);
}

// Dec 19: the Science Teacher share hung on "making the Spanish version". A language's save ran on a runtime worker
// (`languages.rs` `fitted`), and the claim it started sat in that worker's own slot while the worker waited on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_save_on_a_runtime_worker_gets_its_claim_answered() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let app = Arc::clone(&client.app);
    let id = client.new_project("Saved from async").await;
    app.cloud_projects.adopt(&id);
    app.cloud_projects.with(&id, |entry| {
        *entry = cloud_projects::Entry::new(cloud_projects::Saved::default());
    });
    cloud_projects::start(&app);
    app.cloud_projects.stop();
    world.lock().unwrap().lease_ms = Some(15_000);
    let saving = {
        let (app, id) = (Arc::clone(&app), id.clone());
        // On a worker, as an async step's save is: not spawn_blocking.
        tokio::spawn(async move {
            app.store
                .update(&id, "agent", |project| {
                    project.name = "Fitted".to_owned();
                    Ok(())
                })
                .map(|_| ())
        })
    };
    let saved = tokio::time::timeout(PATIENCE, saving)
        .await
        .expect("the save waited on a claim that never ran")
        .unwrap();
    assert_eq!(saved, Ok(()));
    assert_eq!(project_of(&client, &id).unwrap().name, "Fitted");
    assert_eq!(called(&world, "edit:acquireLock"), 1);
}

#[tokio::test]
async fn requested_graphics_hold_a_cloud_project_without_an_editor_or_a_timeline_edit() {
    use edit_server::effects::render;

    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, true);
    let app = &client.app;
    let id = client.new_project("Headless export").await;
    until("initial project synced and released", || {
        let state = world.lock().unwrap();
        state.projects.contains_key(&id)
            && lock_of(&state, &id).is_none()
            && app
                .cloud_projects
                .with(&id, |e| e.lock == cloud_projects::Lock::Unknown)
                == Some(true)
    })
    .await;
    let rev = app.cloud_projects.saved_rev(&id);
    assert!(!render::can_auto_render(app, &id));
    let request = render::request(app, &id).await.unwrap().unwrap();
    assert!(render::can_auto_render(app, &id));
    let renewals = called(&world, "edit:renewLock");
    until("renewed during render preparation", || {
        called(&world, "edit:renewLock") > renewals
    })
    .await;
    assert!(app
        .cloud_projects
        .may_write_blocking(&id, true, false)
        .is_ok());
    assert_eq!(app.cloud_projects.saved_rev(&id), rev);
    drop(request);
    until("released after render preparation", || {
        !app.cloud_projects.holds_here(&id) && lock_of(&world.lock().unwrap(), &id).is_none()
    })
    .await;

    // Looking at the edit alone does not permit background writes. An explicit render does.
    app.cloud_projects.viewing(&id, "editor");
    until("editor's lease", || {
        app.cloud_projects
            .with(&id, |e| e.lock == cloud_projects::Lock::Held)
            == Some(true)
    })
    .await;
    assert!(!render::can_auto_render(app, &id));
    let request = render::request(app, &id).await.unwrap().unwrap();
    app.cloud_projects.closed(&id, "editor");
    let renewals = called(&world, "edit:renewLock");
    until("renewed after the editor closed", || {
        called(&world, "edit:renewLock") > renewals
    })
    .await;
    assert!(render::can_auto_render(app, &id));
    drop(request);
    until("released after closing", || {
        !app.cloud_projects.holds_here(&id)
    })
    .await;
}

/// A cloud edit with an out-of-date graphic, exported after its editor and lease are gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_headless_export_places_the_graphic_before_encoding() {
    if common::ffmpeg().is_none() || edit_engine::render::new_renderer(64, 64).is_err() {
        return;
    }
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, true);
    let id = client.new_project("Waiting for ck21").await;
    change(&client, &id, |project| {
        project.settings.width = 320;
        project.settings.height = 180;
        project.settings.fps = 30;
        project
            .tracks
            .push(serde_json::from_value::<Track>(json!({"id":"t1","kind":"video"})).unwrap());
        project.media.push(media(json!({
            "id":"m1","name":"ck21","effect":"ck21","path":"old.mp4","kind":"video",
            "width":320,"height":180,"duration":1.0,"effect_key":"old"
        })));
        project.clips.push(
            serde_json::from_value::<Clip>(json!({
                "id":"c1","track":"t1","start":0,"duration":30,"type":"video","media":"m1"
            }))
            .unwrap(),
        );
    })
    .await;
    until("saved and closed", || {
        !client.app.cloud_projects.dirty(&id)
            && lock_of(&world.lock().unwrap(), &id).is_none()
            && client
                .app
                .cloud_projects
                .with(&id, |e| e.lock == cloud_projects::Lock::Unknown)
                == Some(true)
    })
    .await;
    let folder = edit_server::effects::folder(&client.app.store, &id, "ck21").unwrap();
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("scene.json"),
        r#"{"width":320,"height":180,"fps":30,"duration":1,
        "background":[0.0,0.0,1.0,1.0],"layers":[]}"#,
    )
    .unwrap();
    let route = format!("/api/projects/{id}/export");
    let started = client
        .post(&route, json!({"path": home.path().join("ck21.mp4")}))
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.text());
    until_async_within("export finished", PATIENCE * 4, || async {
        let state = client.get(&route).await.json()["export"].clone();
        assert_ne!(state["state"], "failed", "{state}");
        state["state"] == "done"
    })
    .await;
    let live = project_of(&client, &id).unwrap();
    assert_ne!(live.media[0].effect_key.as_deref().unwrap(), "old");
}

/// An edit open here whose graphics are all rendered: its export asked the cloud about each one's code first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_export_of_an_edit_held_here_asks_nothing_of_its_finished_graphics() {
    if common::ffmpeg().is_none() || edit_engine::render::new_renderer(64, 64).is_err() {
        return;
    }
    const GRAPHICS: usize = 12;
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    world.lock().unwrap().lease_ms = Some(60_000);
    let home = Home::new();
    let client = open(&home, &base, true);
    let app = &client.app;
    let id = client.new_project("Many graphics").await;
    let _view = view(&client, &id, "holder");
    for at in 0..GRAPHICS {
        let folder = edit_server::effects::folder(&app.store, &id, &format!("g{at}")).unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        let scene = json!({"width":320,"height":180,"fps":30,"duration":0.5,
            "background":[1.0, at as f64 / 20.0, 0.0, 1.0],"layers":[]});
        std::fs::write(folder.join("scene.json"), scene.to_string()).unwrap();
    }
    change(&client, &id, |project| {
        project.settings.width = 320;
        project.settings.height = 180;
        project.settings.fps = 30;
        project
            .tracks
            .push(serde_json::from_value::<Track>(json!({"id":"t1","kind":"video"})).unwrap());
        for at in 0..GRAPHICS {
            project.media.push(media(json!({
                "id":format!("m{at}"),"name":format!("g{at}"),"effect":format!("g{at}"),"path":"old.mp4",
                "kind":"video","width":320,"height":180,"fps":30,"duration":0.5
            })));
            project.clips.push(
                serde_json::from_value::<Clip>(json!({
                    "id":format!("c{at}"),"track":"t1","start":at * 15,"duration":15,"type":"video",
                    "media":format!("m{at}")
                }))
                .unwrap(),
            );
        }
    })
    .await;
    let route = format!("/api/projects/{id}/export");
    let export = || async {
        let into = json!({"path": home.path().join("many.mp4")});
        let started = client.post(&route, into).await;
        assert_eq!(started.status, StatusCode::OK, "{}", started.text());
        started
    };
    let finished = || {
        until_async_within("export finished", PATIENCE * 4, || async {
            let state = client.get(&route).await.json()["export"].clone();
            assert_ne!(state["state"], "failed", "{state}");
            state["state"] == "done"
        })
    };
    // The first draws them all.
    export().await;
    finished().await;
    assert!(app.cloud_projects.holds_here(&id));

    app.effects.forget_looks();
    world.lock().unwrap().answer_ms = 100;
    let asked = world.lock().unwrap().calls.len();
    let began = std::time::Instant::now();
    export().await;
    eprintln!("started after {} ms", began.elapsed().as_millis());
    let library: Vec<String> = world.lock().unwrap().calls[asked..]
        .iter()
        .map(|(path, _)| path.clone())
        .filter(|path| path.starts_with("edit:library"))
        .collect();
    assert_eq!(library, Vec::<String>::new());
    finished().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_graphic_is_restored_at_its_original_key_once_by_the_lock_holder() {
    if common::ffmpeg().is_none() || edit_engine::render::new_renderer(64, 64).is_err() {
        eprintln!("skipped: the graphic needs FFmpeg and Edit's compositor");
        return;
    }
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, true);
    let app = &client.app;
    let id = client.new_project("A missing graphic").await;
    let name = "title";
    let folder = edit_server::effects::folder(&app.store, &id, name).unwrap();
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("scene.json"), r#"{"width":320,"height":180,"fps":30,"duration":0.5,"background":[1.0,0.0,0.0,1.0],"layers":[]}"#).unwrap();
    change(&client, &id, |project| {
        project.settings.width = 320;
        project.settings.height = 180;
        project.settings.fps = 30;
    })
    .await;
    let code = app.effects.code_now(&app.store, &id, name, true).unwrap();
    // A previous manual repair can give the object a different suffix from its code key.
    let key = edit_server::effect_cloud::key_of(&id, "title-0123456789ab.mp4");
    let uploads = || {
        world
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|(route, body)| route == "mock:objectPut" && body["key"] == key)
            .count()
    };
    let path = cloud_media::playback_path(&key, app.port());
    let (saved_key, saved_code) = (key.clone(), code.clone());
    change(&client, &id, move |project| {
        project
            .tracks
            .push(serde_json::from_value::<Track>(json!({"id":"t1","kind":"video"})).unwrap());
        project.media.push(media(json!({
            "id":"m1", "name":name, "effect":name, "effect_key":saved_code, "path":path,
            "kind":"video", "width":320, "height":180, "fps":30, "duration":0.5,
            "cloud":{"original":saved_key,"proxy":saved_key,"source":"sha256:lost","size":42}
        })));
        project.clips.push(
            serde_json::from_value::<Clip>(json!({
                "id":"c1","track":"t1","start":0,"duration":15,"type":"video","media":"m1"
            }))
            .unwrap(),
        );
    })
    .await;
    until("the edit saved and released its lease", || {
        !app.cloud_projects.dirty(&id)
            && lock_of(&world.lock().unwrap(), &id).is_none()
            && app
                .cloud_projects
                .with(&id, |e| e.lock == cloud_projects::Lock::Unknown)
                == Some(true)
    })
    .await;
    let reader = cloud_media::reader_url(app, &key, "title.mp4");
    let reader = reqwest::Url::parse(&reader).unwrap().path().to_owned();
    assert_eq!(
        ranged(&client, &reader, "bytes=0-99").await.status,
        StatusCode::NOT_FOUND
    );

    // The agent can inspect the reference even though the project's shared video is missing.
    for (tool, args) in [
        ("look_at_media", json!({"media_id":"m1","times":[0.0]})),
        ("render_frame", json!({"frame":0})),
    ] {
        let look = client.post(&format!("/mcp?project={id}&by=edit"), json!({
            "jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":args}
        })).await;
        assert_eq!(look.status, StatusCode::OK, "{}", look.text());
        let answer = look.json();
        assert_eq!(
            answer.pointer("/result/content/0/type"),
            Some(&json!("image")),
            "{answer}"
        );
        if tool == "render_frame" {
            assert!(
                look.text().contains("drawn now from its current code"),
                "{answer}"
            );
        }
    }
    assert!(!app.cloud_projects.holds_here(&id));
    assert_eq!(uploads(), 0);
    assert!(edit_server::effects::render::under_way(app).is_empty());

    let _view = view(&client, &id, "holder");
    until("the editor's lease", || {
        app.cloud_projects
            .with(&id, |e| e.lock == cloud_projects::Lock::Held)
            == Some(true)
    })
    .await;
    // A block's 404 by itself queues the redraw, even if no player retries the request.
    let missing = cloud_media::fetch_whole_copy(app, &key).await.unwrap_err();
    assert!(missing.message().contains("404"), "{missing:?}");
    // A real render and encode: a busy Mac runner takes past `PATIENCE`.
    until_within(
        "the redraw uploaded at the key the project names",
        Duration::from_secs(180),
        || world.lock().unwrap().objects.contains_key(&key),
    )
    .await;
    until("the redraw finished placing", || {
        let live = project_of(&client, &id).unwrap();
        live.media[0]
            .cloud
            .as_ref()
            .is_some_and(|cloud| cloud.size > 42)
            && edit_server::effects::render::under_way(app).is_empty()
    })
    .await;
    let live = project_of(&client, &id).unwrap();
    assert_eq!(live.media[0].effect_key.as_deref(), Some(code.as_str()));
    assert_eq!(live.media[0].cloud.as_ref().unwrap().original, key);
    assert_eq!(uploads(), 1);
    assert_eq!(
        ranged(&client, &reader, "bytes=0-99").await.status,
        StatusCode::PARTIAL_CONTENT
    );

    world.lock().unwrap().objects.remove(&key);
    std::fs::remove_file(edit_server::effect_cloud::cache_path(
        &app.store.cache_dir(),
        &key,
    ))
    .unwrap();
    let preview = format!(
        "/api/cloud/preview?key={}",
        cloud_media::encode_component(&key)
    );
    assert_eq!(
        ranged(&client, &preview, "bytes=0-99").await.status,
        StatusCode::NOT_FOUND
    );
    // A new queue entry or upload would make this wait finish early.
    assert!(tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if !edit_server::effects::render::under_way(app).is_empty() || uploads() > 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_err());
}

#[tokio::test]
async fn shutdown_waits_for_the_in_flight_save_before_deciding_to_push() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let a = open(&home, &base, false);
    let id = a.new_project("Closing").await;
    let projects = &a.app.cloud_projects;
    projects.adopt(&id);
    cloud_projects::start(&a.app);
    projects.with(&id, |entry| {
        entry.saved.token = Some("held".into());
        entry.saved.dirty = true;
        entry.busy = Some(cloud_projects::Step::Push);
    });
    let mut quit = Box::pin(cloud_projects::shutdown(&a.app));
    assert!(tokio::time::timeout(Duration::from_millis(30), &mut quit)
        .await
        .is_err());
    projects.with(&id, |entry| {
        entry.pushed(1, entry.edits);
        entry.busy = None;
    });
    quit.await;
    assert_eq!(called(&world, "edit:commitProject"), 0);
    assert_eq!(cloud_projects::synced(&a.app, &id), Some((1, false)));
    assert_eq!(called(&world, "edit:releaseLock"), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_lock_is_leased_renewed_taken_over_and_released_between_two_machines() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let (home_a, home_b) = (Home::new(), Home::new());
    let a = open(&home_a, &base, true);
    let b = open(&home_b, &base, true);
    let holder_a = a.app.cloud_projects.holder().to_owned();
    let holder_b = b.app.cloud_projects.holder().to_owned();
    assert_ne!(holder_a, holder_b);

    // A project made on A while the cloud was off is only on A.
    a.app
        .accounts
        .configure(|settings| settings.relay_token = None);
    let id = a.new_project("Two Macs").await;
    a.app
        .accounts
        .configure(|settings| settings.relay_token = Some("test-token".to_owned()));
    let local = a.get(&format!("/api/projects/{id}/cloud")).await.json();
    assert_eq!(local, json!({ "cloud": false, "on": true }));

    // Moved to the cloud while open on A: pushed under A's lock, its state kept in cloud/projects.json.
    let _page_a = view(&a, &id, "page-a");
    let moved = a
        .post(&format!("/api/projects/{id}/cloud/upload"), json!({}))
        .await;
    assert_eq!(moved.status, StatusCode::OK, "{}", moved.text());
    assert_eq!(moved.json()["cloud"], true);
    until("A's first push", || {
        world
            .lock()
            .unwrap()
            .projects
            .get(&id)
            .is_some_and(|row| row.rev >= 1)
    })
    .await;
    until("A holds the lock", || {
        world
            .lock()
            .unwrap()
            .locks
            .get(&id)
            .is_some_and(|lock| lock.holder == holder_a)
    })
    .await;
    let state = home_a.path().join("cloud/projects.json");
    until("A's state saved", || {
        std::fs::read_to_string(&state)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .is_some_and(|saved| {
                saved[&id]["rev"].as_u64() >= Some(1) && saved[&id]["token"].is_string()
            })
    })
    .await;
    until_async("A's status says it holds it", || async {
        let status = a.get(&format!("/api/projects/{id}/cloud")).await.json();
        status["lock"] == "held" && status["sync"] == "synced"
    })
    .await;

    // The lease is renewed while A has it open.
    let renewed = called(&world, "edit:renewLock");
    until("a renewal", || called(&world, "edit:renewLock") > renewed).await;

    // B opens it: brought down from the cloud, read only while A holds it.
    let opened = b
        .post(
            &format!("/api/projects/{id}/cloud/open"),
            json!({ "client": "page-b" }),
        )
        .await;
    assert_eq!(opened.status, StatusCode::OK, "{}", opened.text());
    let _page_b = view(&b, &id, "page-b");
    assert!(!b.app.store.home().join("opened.json").exists());
    assert_eq!(project_of(&b, &id).unwrap().name, "Two Macs");
    let shown = b.get(&format!("/api/projects/{id}/cloud")).await.json();
    assert_eq!(shown["lock"], "elsewhere", "{shown}");
    assert_eq!(shown["sync"], "readonly", "{shown}");
    assert_eq!(shown["writable"], false, "{shown}");
    // B cannot take the lease for a render either.
    assert!(edit_server::effects::render::request(&b.app, &id)
        .await
        .is_err());
    assert!(!b.app.effects.renders.busy(&id));
    // B's edit is refused while A edits it.
    let (app_b, refused_id) = (Arc::clone(&b.app), id.clone());
    let refused = tokio::task::spawn_blocking(move || {
        app_b.store.update(&refused_id, "", |project| {
            project.name = "Too soon".to_owned();
            Ok(())
        })
    })
    .await
    .unwrap();
    assert!(refused.is_err());
    // A heartbeat answers the status as it is.
    let beat = b
        .post(
            &format!("/api/projects/{id}/cloud/open"),
            json!({ "client": "page-b", "heartbeat": true }),
        )
        .await
        .json();
    assert_eq!(beat["cloud"], true);
    // A wrong body is refused as serde refuses it.
    let wrong = b
        .post(
            &format!("/api/projects/{id}/cloud/open"),
            json!({ "client": 5 }),
        )
        .await;
    assert_eq!(
        wrong.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        wrong.text()
    );

    // B takes it over; A hears it at its next renewal.
    let taken = b
        .post(&format!("/api/projects/{id}/cloud/takeover"), json!({}))
        .await;
    assert_eq!(taken.status, StatusCode::OK, "{}", taken.text());
    until("B holds the lock", || {
        world
            .lock()
            .unwrap()
            .locks
            .get(&id)
            .is_some_and(|lock| lock.holder == holder_b)
    })
    .await;
    until_async("A hears it lost the lock", || async {
        a.get(&format!("/api/projects/{id}/cloud")).await.json()["lock"] == "elsewhere"
    })
    .await;
    let held = b.get("/api/cloud/held").await.json();
    assert!(
        held["held"]
            .as_array()
            .unwrap()
            .iter()
            .any(|one| one["id"] == id.as_str()),
        "{held}"
    );

    // B edits: pushed as the next rev; A, with it open, pulls it.
    change(&b, &id, |project| {
        "Renamed on B".clone_into(&mut project.name)
    })
    .await;
    until("B's push", || {
        world
            .lock()
            .unwrap()
            .projects
            .get(&id)
            .is_some_and(|row| row.name == "Renamed on B" && row.rev >= 2)
    })
    .await;
    until("A pulls B's edit", || {
        project_of(&a, &id).is_some_and(|project| project.name == "Renamed on B")
    })
    .await;

    // The cloud's list for Home: one project, held by B.
    let listed = a.get("/api/cloud/projects").await.json();
    let row = listed["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id.as_str())
        .unwrap()
        .clone();
    assert_eq!(row["here"], false, "{row}");
    assert!(row["holder"].is_string(), "{row}");
    assert_eq!(row["local"], true, "{row}");
    let host = a.get("/api/host/projects").await.json();
    let mine = host["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id.as_str())
        .unwrap()
        .clone();
    assert_eq!(mine["cloud"], true, "{mine}");
    assert_eq!(mine["here"], true, "{mine}");
    assert_eq!(mine["name"], "Renamed on B", "{mine}");

    // A can't delete it while B edits it.
    let refused = a.delete(&format!("/api/projects/{id}")).await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.text());
    assert!(world.lock().unwrap().projects.contains_key(&id));

    // B closes it and lets it go; then deletes it from everywhere.
    drop(_page_b);
    let closed = b
        .post(
            &format!("/api/projects/{id}/cloud/close"),
            json!({ "client": "page-b" }),
        )
        .await;
    assert_eq!(closed.status, StatusCode::OK, "{}", closed.text());
    let released = b
        .post(&format!("/api/projects/{id}/cloud/release"), json!({}))
        .await;
    assert_eq!(released.status, StatusCode::OK, "{}", released.text());
    until("B's lock let go", || {
        world
            .lock()
            .unwrap()
            .locks
            .get(&id)
            .is_none_or(|lock| lock.holder != holder_b)
    })
    .await;
    drop(_page_a);
    a.post(
        &format!("/api/projects/{id}/cloud/close"),
        json!({ "client": "page-a" }),
    )
    .await;
    until("A's lock let go", || {
        !world.lock().unwrap().locks.contains_key(&id)
    })
    .await;
    let gone = b.delete(&format!("/api/projects/{id}")).await;
    assert_eq!(gone.status, StatusCode::OK, "{}", gone.text());
    assert!(!world.lock().unwrap().projects.contains_key(&id));
    assert!(b.app.store.get(&id).is_none());
    let saved: Value = serde_json::from_str(
        &std::fs::read_to_string(home_b.path().join("cloud/projects.json")).unwrap(),
    )
    .unwrap();
    assert!(saved.get(&id).is_none(), "{saved}");

    cloud_projects::shutdown(&a.app).await;
    cloud_projects::shutdown(&b.app).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_cloud_state_reads_as_the_ts_server_kept_it_and_survives_a_restart() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;

    // A home the TypeScript server kept: its name for teammates and each project's state read as they are.
    let old = Home::new();
    std::fs::write(old.path().join("cloud.json"), r#"{"holder":"Studio Mac"}"#).unwrap();
    std::fs::create_dir_all(old.path().join("cloud")).unwrap();
    std::fs::write(
        old.path().join("cloud/projects.json"),
        r#"{"p1-old":{"rev":3,"dirty":true,"token":"t-1"},"p2-bad":{"rev":"three"}}"#,
    )
    .unwrap();
    let kept = open(&old, &base, false);
    assert!(
        kept.app.cloud_projects.holder().starts_with("Studio Mac #"),
        "{}",
        kept.app.cloud_projects.holder()
    );
    let status = kept.app.cloud_projects.status("p1-old");
    assert_eq!(
        (
            status["cloud"].clone(),
            status["rev"].clone(),
            status["dirty"].clone()
        ),
        (json!(true), json!(3), json!(true))
    );
    assert_eq!(kept.app.cloud_projects.status("p2-bad")["cloud"], false);

    // Pushed and held, then Edit quits: the lock let go, the rev kept; started again, it's the same cloud project.
    let home = Home::new();
    let a = open(&home, &base, true);
    let holder = a.app.cloud_projects.holder().to_owned();
    let id = a.new_project("Kept").await;
    let page = view(&a, &id, "page-a");
    until("the push", || {
        world
            .lock()
            .unwrap()
            .projects
            .get(&id)
            .is_some_and(|row| row.rev >= 1)
    })
    .await;
    until("the lock", || {
        world
            .lock()
            .unwrap()
            .locks
            .get(&id)
            .is_some_and(|lock| lock.holder == holder)
    })
    .await;
    let rev = world.lock().unwrap().projects[&id].rev;
    drop(page);
    cloud_projects::shutdown(&a.app).await;
    assert!(!world.lock().unwrap().locks.contains_key(&id));
    let saved: Value = serde_json::from_str(
        &std::fs::read_to_string(home.path().join("cloud/projects.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(saved[&id]["rev"], rev, "{saved}");
    assert!(
        saved[&id].get("token").is_none_or(Value::is_null),
        "{saved}"
    );
    drop(a);

    let again = open(&home, &base, true);
    assert_eq!(again.app.cloud_projects.holder(), holder);
    let status = again.app.cloud_projects.status(&id);
    assert_eq!(status["cloud"], true, "{status}");
    assert_eq!(status["rev"], rev, "{status}");
    let _page = view(&again, &id, "page-a");
    until_async("held again", || async {
        again.get(&format!("/api/projects/{id}/cloud")).await.json()["lock"] == "held"
    })
    .await;
    cloud_projects::shutdown(&again.app).await;
}

// ── Cloud media ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cloud_export_asks_the_source_machine_and_finishes_without_giving_up_its_lock() {
    let _turn = SERIAL.lock().await;
    assert!(common::ffmpeg().is_some());
    let (base, world) = mock().await;
    let (home_a, home_b) = (Home::new(), Home::new());
    let a = open(&home_a, &base, true);
    let b = open(&home_b, &base, true);
    a.app.accounts.signed_in_for_tests(&["use"], true);
    a.app.accounts.hold_token_for_tests("test-token");
    let _line = edit_server::machines_line::line(&a.app, &base).follow(Arc::new(|_| {}));
    until("A announces its backfill address", || {
        !world.lock().unwrap().backfill_sockets.is_empty()
    })
    .await;

    let id = a.new_project("Footage recovery").await;
    let file = home_a
        .path()
        .join("media")
        .join(&id)
        .join("maps")
        .join("map.png");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let fixture = home_a.path().join("held-map.png");
    assert!(std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=red:s=320x240",
            "-frames:v",
            "1",
            "-threads",
            "1"
        ])
        .arg(&fixture)
        .status()
        .unwrap()
        .success());
    world.lock().unwrap().backfill_file = Some((fixture, file.clone()));
    let missing = file.clone();
    change(&a, &id, move |project| {
        project.settings.width = 320;
        project.settings.height = 240;
        project.settings.fps = 30;
        project.tracks.push(serde_json::from_value::<Track>(json!({"id":"t1","kind":"video"})).unwrap());
        project.media.push(media(json!({"id":"m1","name":"map.png","path":missing,"kind":"image","width":320,"height":240,"duration":1})));
        project.clips.push(serde_json::from_value::<Clip>(json!({"id":"c1","track":"t1","start":0,"duration":30,"type":"video","media":"m1"})).unwrap());
    }).await;
    until(
        "the project with the missing footage pushed, and A released it",
        || {
            let world = world.lock().unwrap();
            world
                .projects
                .get(&id)
                .and_then(|row| world.storage.get(&row.storage))
                .is_some_and(|body| body.contains("map.png"))
                && lock_of(&world, &id).is_none()
        },
    )
    .await;
    cloud_projects::fetch_here(&b.app, &id).await.unwrap();
    let _viewer = view(&b, &id, "exporter");
    until("B has the edit lock", || {
        b.app.cloud_projects.background_refusal(&id, true).is_none()
    })
    .await;
    assert!(!file.exists());
    assert!(project_of(&b, &id).unwrap().media[0].cloud.is_none());

    let route = format!("/api/projects/{id}/export");
    let output = home_b.path().join("recovered.mp4");
    let asked = b.post(&route, json!({"path":output})).await;
    assert_eq!(asked.status, StatusCode::OK, "{}", asked.text());
    assert_eq!(asked.json()["started"], true);
    until_async("B's export says who it asked", || async {
        b.get(&route)
            .await
            .json()
            .pointer("/export/waiting")
            .and_then(Value::as_str)
            .is_some_and(|line| line.contains("Asked source-mac for map.png"))
    })
    .await;
    until("the source backfill landed in R2", || {
        world
            .lock()
            .unwrap()
            .objects
            .keys()
            .any(|key| key.starts_with("edit/footage-recovery/"))
    })
    .await;
    until_async("the original export finished on B", || async {
        let state = b.get(&route).await.json()["export"].clone();
        assert_ne!(state["state"], "failed", "{state}");
        state["state"] == "done"
    })
    .await;
    let frame = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&output)
        .args([
            "-vf",
            "scale=1:1",
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-",
        ])
        .output()
        .unwrap();
    assert!(frame.status.success());
    assert!(
        matches!(frame.stdout.as_slice(), [red, green, blue] if *red > 200 && *green < 40 && *blue < 40)
    );
    assert!(!file.exists());
    assert_eq!(called(&world, "mock:askBackfill"), 1);
    assert_eq!(
        lock_of(&world.lock().unwrap(), &id).unwrap().holder,
        b.app.cloud_projects.holder()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_watch_key_upload_merges_the_other_computer_and_checks_the_version() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let id = client.new_project("Watch keys").await;
    let original = "edit/originals/drive/tape/audio.wav";
    let path = cloud_media::playback_path(original, client.app.port());
    let dir = client.app.media.media_dir(&path);
    change(&client, &id, move |p| {
        p.media = vec![media(json!({
            "id":"m","name":"audio.wav","kind":"audio","duration":1.0,"path":path,
            "cloud":{"source":"drive:tape","original":original,"size":128}
        }))];
    })
    .await;
    let key = "edit/analysis/drive/tape/watch/keys.json";
    let file = dir.join(cloud_media::WATCH_KEYS);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let list = |keys: &[&str]| json!({"keys":keys}).to_string().into_bytes();
    let put = || cloud_media::share_analysis(&client.app, &id);
    for (i, prior) in [None, Some(list(&["earlier"]))].into_iter().enumerate() {
        std::fs::write(&file, list(&["here", &i.to_string()])).unwrap();
        let (release, hold) = tokio::sync::oneshot::channel();
        {
            let mut state = world.lock().unwrap();
            if let Some(bytes) = prior {
                state.objects.insert(key.into(), bytes);
            }
            state.pause_put = Some((key.into(), hold));
        }
        let other = list(&["earlier", "elsewhere"]);
        let late = async {
            until("the watch list is ready to send", || {
                world.lock().unwrap().pause_put.is_none()
            })
            .await;
            world
                .lock()
                .unwrap()
                .objects
                .insert(key.into(), other.clone());
            release.send(()).unwrap();
        };
        let (sent, ()) = tokio::join!(put(), late);
        assert_eq!(world.lock().unwrap().objects[key], other);
        assert_eq!(sent, 0);
        assert!(!cloud_media::analysis_held(&dir).1);
        assert_eq!(put().await, 1);
        assert_eq!(
            world.lock().unwrap().objects[key],
            list(&["here", &i.to_string(), "earlier", "elsewhere"])
        );
        assert_eq!(
            cloud_media::watch_keys(&dir),
            ["here", &i.to_string(), "earlier", "elsewhere"]
        );
        assert!(cloud_media::analysis_held(&dir).1);
        assert_eq!(put().await, 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_backfill_puts_footage_and_its_analysis_up_and_another_machine_streams_it() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let (home_a, home_b) = (Home::new(), Home::new());
    let a = open(&home_a, &base, true);
    let b = open(&home_b, &base, true);

    // A project made with the cloud on is a cloud project from the start; open on A.
    let id = a.new_project("Backfilled").await;
    let _page_a = view(&a, &id, "page-a");
    until("A's first push", || {
        world
            .lock()
            .unwrap()
            .projects
            .get(&id)
            .is_some_and(|row| row.rev >= 1)
    })
    .await;

    // A sound only on A, with a transcript paid for here.
    let file = home_a.path().join("uploads").join(&id).join("tone.wav");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let bytes = noise(300_000, 7);
    std::fs::write(&file, &bytes).unwrap();
    let path = file.to_string_lossy().into_owned();
    let dir = a.app.media.media_dir(&path);
    std::fs::create_dir_all(&dir).unwrap();
    let transcript =
        json!({ "model": "scribe_v1", "words": [{ "text": "hello", "start": 0.0, "end": 0.5 }] });
    std::fs::write(dir.join("transcript.json"), transcript.to_string()).unwrap();
    let added = path.clone();
    change(&a, &id, move |project| {
        project.media.push(media(json!({
            "id": "m1", "name": "tone.wav", "path": added, "kind": "audio", "duration": 1.0,
        })));
    })
    .await;

    // The push's backfill puts the sound up as its own preview, the transcript beside it, and the change goes up.
    until("the backfill", || {
        project_of(&a, &id)
            .is_some_and(|project| project.media.iter().any(|media| media.cloud.is_some()))
    })
    .await;
    let hex = hex_of(&bytes);
    let original = format!("edit/originals/sha256/{hex}/tone.wav");
    let sound = project_of(&a, &id).unwrap().media[0].clone();
    let cloud = sound.cloud.clone().unwrap();
    assert_eq!(cloud.source, format!("sha256:{hex}"));
    assert_eq!(cloud.original, original);
    assert_eq!(cloud.proxy.as_deref(), Some(original.as_str()));
    assert_eq!(cloud.size, bytes.len() as u64);
    assert_eq!(
        sound.path,
        cloud_media::playback_path(&original, a.app.port())
    );
    assert_eq!(world.lock().unwrap().objects.get(&original), Some(&bytes));
    let record = world
        .lock()
        .unwrap()
        .media
        .get(&cloud.source)
        .cloned()
        .unwrap();
    assert_eq!(record["originalReady"], true, "{record}");
    assert_eq!(record["proxyReady"], true, "{record}");
    assert_eq!(record["proxyKey"], original.as_str(), "{record}");
    let shared = format!("edit/analysis/sha256/{hex}/transcript.json");
    until("the transcript shared", || {
        world.lock().unwrap().objects.contains_key(&shared)
    })
    .await;
    until("the backfill's change pushed", || {
        let world = world.lock().unwrap();
        world
            .projects
            .get(&id)
            .and_then(|row| world.storage.get(&row.storage))
            .is_some_and(|body| body.contains(&original))
    })
    .await;
    // Its hash is remembered by the file's size and times.
    let hashes = std::fs::read_to_string(home_a.path().join("hashes.json")).unwrap();
    assert!(hashes.contains(&hex), "{hashes}");

    // A person's backfill answers what it did: nothing left (a sound is its own preview, not an original kept here).
    let again = a
        .post(&format!("/api/projects/{id}/cloud/backfill"), json!({}))
        .await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.text());
    assert_eq!(
        again.json(),
        json!({
            "analysis_shared": 0, "failed": [], "missing": [], "skipped": [], "uploaded": [],
            "originals": { "differs": [], "going_up": [], "held": [], "unknown": [] },
        })
    );
    // A project that isn't here has nothing to backfill.
    let nowhere = a
        .post("/api/projects/p1-404/cloud/backfill", json!({}))
        .await;
    assert_eq!(nowhere.status, StatusCode::BAD_REQUEST);

    // B already knows a local media key. Fetching A's list must keep both and
    // must not mark the merged copy as already shared.
    let b_path = cloud_media::playback_path(&original, b.app.port());
    let before = b.app.media.media_dir(&b_path);
    std::fs::create_dir_all(before.join("watch")).unwrap();
    std::fs::write(
        before.join("watch/keys.json"),
        json!({"keys":["local"]}).to_string(),
    )
    .unwrap();
    world.lock().unwrap().objects.insert(
        format!("edit/analysis/sha256/{hex}/watch/keys.json"),
        json!({"keys":["remote","local"]}).to_string().into_bytes(),
    );

    // B opens it: the sound streams from R2 and the transcript comes down, nothing heard again.
    let opened = b
        .post(
            &format!("/api/projects/{id}/cloud/open"),
            json!({ "client": "page-b" }),
        )
        .await;
    assert_eq!(opened.status, StatusCode::OK, "{}", opened.text());
    let _page_b = view(&b, &id, "page-b");
    let there = project_of(&b, &id).unwrap().media[0].path.clone();
    assert_eq!(there, cloud_media::playback_path(&original, b.app.port()));
    let b_dir = b.app.media.media_dir(&there);
    until("B has the transcript", || {
        b_dir.join("transcript.json").is_file()
    })
    .await;
    until("B merged both media keys", || {
        cloud_media::watch_keys(&b_dir) == ["local", "remote"]
    })
    .await;
    assert!(!cloud_media::analysis_held(&b_dir).1);
    let fetched: Value =
        serde_json::from_str(&std::fs::read_to_string(b_dir.join("transcript.json")).unwrap())
            .unwrap();
    assert_eq!(fetched["words"][0]["text"], "hello");
    let streamed = ranged(
        &b,
        &format!("/api/projects/{id}/media/m1/audio"),
        "bytes=100-199",
    )
    .await;
    assert_eq!(
        streamed.status,
        StatusCode::PARTIAL_CONTENT,
        "{}",
        streamed.text()
    );
    assert_eq!(streamed.bytes, bytes[100..200].to_vec());
    let whole = b.get(&format!("/api/projects/{id}/media/m1/audio")).await;
    assert!(whole.status.is_success(), "{}", whole.text());
    assert_eq!(whole.bytes, bytes);

    // A file only A has, added later, is named until A puts it up.
    change(&a, &id, |project| {
        project.media.push(media(json!({
            "id": "m2", "name": "only-on-a.wav", "path": "/nowhere/only-on-a.wav", "kind": "audio", "duration": 1.0,
        })));
    })
    .await;
    assert_eq!(
        cloud_media::stranded(&project_of(&a, &id).unwrap()),
        vec!["only-on-a.wav".to_owned()]
    );

    cloud_projects::shutdown(&a.app).await;
    cloud_projects::shutdown(&b.app).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn previews_blocks_and_the_reader_read_cloud_ranges() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let app = Arc::clone(&client.app);
    let bytes = noise(5 << 20, 3);
    let hex = hex_of(&bytes);
    let proxy = format!("edit/proxies/sha256/{hex}.mp4");
    let original = format!("edit/originals/sha256/{hex}/a.mp4");
    {
        let mut world = world.lock().unwrap();
        world.objects.insert(proxy.clone(), bytes.clone());
        world.objects.insert(original.clone(), bytes.clone());
    }

    // The preview: a range of the proxy, the connection closed after it (FFmpeg reopens to seek).
    let preview = format!(
        "/api/cloud/preview?key={}",
        cloud_media::encode_component(&proxy)
    );
    let read = ranged(&client, &preview, "bytes=0-99").await;
    assert_eq!(read.status, StatusCode::PARTIAL_CONTENT, "{}", read.text());
    assert_eq!(read.bytes, bytes[..100].to_vec());
    assert_eq!(read.header("connection"), Some("close"));
    let piece = "edit/pieces/v3/youtube/m8UqNAnazoc/proxy.mp4";
    world
        .lock()
        .unwrap()
        .objects
        .insert(piece.into(), bytes.clone());
    let url = format!(
        "/api/cloud/preview?key={}",
        cloud_media::encode_component(piece)
    );
    let read = ranged(&client, &url, "bytes=100-199").await;
    assert_eq!(read.status, StatusCode::PARTIAL_CONTENT, "{}", read.text());
    assert_eq!(read.bytes, bytes[100..200]);
    let private = client
        .get(&url.replace("proxy.mp4", "transcript.json"))
        .await;
    assert_eq!(private.status, StatusCode::BAD_REQUEST);
    let invalid = client.get("/api/cloud/preview?key=nope").await;
    assert_eq!(invalid.status, StatusCode::BAD_REQUEST);
    assert!(invalid.text().contains("invalid cloud preview key"));
    let export = client
        .get("/api/cloud/preview?key=edit%2Fexports%2Fp1-1%2Ffinal.mp4")
        .await;
    assert_eq!(export.status, StatusCode::BAD_REQUEST);
    assert!(
        export
            .text()
            .contains("aren't served through /api/cloud/preview"),
        "{}",
        export.text()
    );

    // A block asked twice at once is read from R2 once, and kept on disk in its 2 MiB file.
    let (cache_key, source) = cloud_media::blocks_for(&app, &proxy).await.unwrap();
    let before = world.lock().unwrap().gets.len();
    let (one, two) = tokio::join!(
        app.blocks
            .block(&cache_key, 1, &source, Priority::Asked, false),
        app.blocks
            .block(&cache_key, 1, &source, Priority::Asked, false),
    );
    let (one, two) = (one.unwrap(), two.unwrap());
    assert_eq!(one, two);
    assert_eq!(one.to_vec(), bytes[2 << 20..4 << 20].to_vec());
    let asked: Vec<(String, String)> = world.lock().unwrap().gets[before..].to_vec();
    let second = asked
        .iter()
        .filter(|(key, range)| *key == proxy && range == "bytes=2097152-4194303")
        .count();
    assert_eq!(second, 1, "{asked:?}");
    until("the block kept on disk", || {
        app.blocks
            .blocks_here(&cache_key)
            .is_some_and(|(_, here)| here.contains(&1))
    })
    .await;

    // A whole copy here: served from the disk, R2 not asked.
    cloud_media::fetch_whole_copy(&app, &proxy).await.unwrap();
    let copy = cloud_media::local_path(&app.store.cache_dir(), &proxy);
    assert_eq!(std::fs::read(&copy).unwrap(), bytes);
    let read = ranged(&client, &preview, "bytes=10-19").await;
    assert_eq!(read.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(read.bytes, bytes[10..20].to_vec());
    assert!(!world
        .lock()
        .unwrap()
        .gets
        .iter()
        .any(|(_, range)| range == "bytes=10-19"));

    // The reader: ranges of the original, open-ended reads in pieces growing from 256 KiB.
    let url = cloud_media::reader_url(&app, &original, "a.mp4");
    let path = url.split_once("127.0.0.1:").unwrap().1;
    let path = &path[path.find('/').unwrap()..];
    let size = bytes.len();
    let piece = ranged(&client, path, "bytes=10-19").await;
    assert_eq!(
        piece.status,
        StatusCode::PARTIAL_CONTENT,
        "{}",
        piece.text()
    );
    assert_eq!(piece.bytes, bytes[10..20].to_vec());
    assert_eq!(
        piece.header("content-range"),
        Some(format!("bytes 10-19/{size}").as_str())
    );
    assert_eq!(piece.header("connection"), Some("close"));
    let first = ranged(&client, path, "bytes=0-").await;
    assert_eq!(first.bytes.len(), 256 << 10);
    assert_eq!(
        first.header("content-range"),
        Some(format!("bytes 0-262143/{size}").as_str())
    );
    let next = ranged(&client, path, "bytes=262144-").await;
    assert_eq!(next.bytes.len(), 512 << 10);
    assert_eq!(next.bytes, bytes[262_144..262_144 + (512 << 10)].to_vec());
    let bad = ranged(&client, path, "bytes=x-").await;
    assert_eq!(bad.status, StatusCode::RANGE_NOT_SATISFIABLE);
    let past = ranged(&client, path, &format!("bytes={size}-")).await;
    assert_eq!(past.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        past.header("content-range"),
        Some(format!("bytes */{size}").as_str())
    );
    let unknown = client
        .get("/api/cloud/reader/0123456789abcdef0123456789abcdef/a.mp4")
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);

    // An export reads the original: its file here when there is one, else through the reader.
    let mut project = Project::new(
        "p1-1".into(),
        "Export".into(),
        edit_core::Settings::default(),
    );
    project.media.push(media(json!({
        "id": "m1", "name": "a.mp4", "path": cloud_media::playback_path(&proxy, app.port()), "kind": "video",
        "duration": 10.0, "width": 1920, "height": 1080,
        "cloud": { "source": format!("sha256:{hex}"), "original": original, "proxy": proxy, "size": size },
    })));
    project.clips.push(
        serde_json::from_value(json!({
            "id": "c1", "track": "v1", "type": "video", "media": "m1", "start": 0, "duration": 30,
        }))
        .unwrap(),
    );
    let reading = cloud_media::for_export(&app, &project);
    assert!(
        reading.media[0].path.contains("/api/cloud/reader/"),
        "{}",
        reading.media[0].path
    );
    let mine = home.path().join("a.mp4");
    std::fs::write(&mine, &bytes).unwrap();
    cloud_media::remember_local_original(&app.store.cache_dir(), &original, &mine);
    let reading = cloud_media::for_export(&app, &project);
    assert_eq!(reading.media[0].path, mine.to_string_lossy());

    // Signed out: no stream.
    let off_home = Home::new();
    let off = Client::open(&off_home);
    let refused = off.get(&preview).await;
    assert_eq!(
        refused.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        refused.text()
    );
}

// ── Archives and footage ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_archived_project_is_freed_here_and_restored() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let app = Arc::clone(&client.app);
    let id = client.new_project("Archived").await;
    let file = home.path().join("uploads").join(&id).join("clip.wav");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, noise(50_000, 1)).unwrap();
    let path = file.to_string_lossy().into_owned();
    let dir = app.media.media_dir(&path);
    std::fs::create_dir_all(dir.join("watch")).unwrap();
    std::fs::write(dir.join("transcript.json"), "{}").unwrap();
    std::fs::write(dir.join("watch/abc.json"), "{}").unwrap();
    std::fs::write(dir.join("thumbs.jpg"), "picture").unwrap();
    // Beside it: one the cloud has whole, one it has some of, one an upload still reads, one a queued export reads,
    // one another project uses, one through a link out of Edit's folders, and one of the person's own.
    let elsewhere = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), file.parent().unwrap().join("linked")).unwrap();
    let names = [
        "whole",
        "part",
        "going",
        "pinned",
        "shared",
        "linked/out",
        "mine",
    ];
    let key = |name: &str| {
        let at = names.iter().position(|one| *one == name).unwrap();
        format!("edit/originals/sha256/{at:064x}/a.wav")
    };
    let kept = names.map(|name| {
        let path = if name == "mine" {
            elsewhere.path().join("mine.wav")
        } else {
            file.with_file_name(format!("{name}.wav"))
        };
        std::fs::write(&path, noise(30_000, 2)).unwrap();
        let held = 30_000 - u64::from(name == "part");
        world.lock().unwrap().head_sizes.insert(key(name), held);
        path
    });
    let added = path.clone();
    let row = |name: &str, path: &std::path::Path| {
        media(
            json!({ "id": name, "name": name, "path": path, "kind": "audio", "duration": 1.0,
            "cloud": { "source": "sha256:x", "original": key(name), "size": 30_000 } }),
        )
    };
    let rows: Vec<_> = names
        .iter()
        .zip(&kept)
        .map(|(name, path)| row(name, path))
        .collect();
    change(&client, &id, move |project| {
        project.media.push(media(json!({ "id": "m1", "name": "clip.wav", "path": added, "kind": "audio", "duration": 1.0 })));
        project.media.extend(rows);
    })
    .await;
    let other = client.new_project("Still going").await;
    let used = row("shared", &kept[4]);
    change(&client, &other, move |project| project.media.push(used)).await;
    app.jobs.begin(
        "upload",
        &id,
        json!({ "file": kept[2] }).as_object().unwrap().clone(),
        "",
        None,
    );
    let _pin = edit_server::file_pins::pin([&kept[3]]);

    // Exports: Edit's own render, and one someone saved.
    let exports = home.path().join("exports");
    std::fs::create_dir_all(&exports).unwrap();
    for (name, rest) in [
        ("own.mp4", json!({})),
        ("saved.mp4", json!({ "saved": true })),
        ("old.mp4", json!({})),
    ] {
        let path = exports.join(name);
        std::fs::write(&path, noise(1000, 3)).unwrap();
        let mut record = json!({ "path": path, "name": name, "finished_ms": 1, "seconds": 1, "bytes": 1000,
            "frames": 30, "format": "h264" });
        let fields = record.as_object_mut().unwrap();
        fields.extend(rest.as_object().unwrap().clone());
        if name == "own.mp4" {
            use std::os::unix::fs::MetadataExt;
            let meta = path.metadata().unwrap();
            fields.insert("managed".into(), json!({ "device": meta.dev(), "inode": meta.ino(), "change": meta.ctime(),
                "changeNs": meta.ctime_nsec(), "mtime": meta.mtime(), "mtimeNs": meta.mtime_nsec(), "bytes": 1000 }));
        }
        app.exports
            .remember(home.path(), &id, serde_json::from_value(record).unwrap());
    }

    // Archived on Repack: heard at the next look. Only what the cloud has whole goes, with what's made again and
    // Edit's own export; the paid analysis stays.
    world.lock().unwrap().projects.insert(
        id.clone(),
        Row {
            rev: 1,
            name: "Archived".into(),
            archived: json!({ "at": 1 }),
            ..Row::default()
        },
    );
    archive::poll(&app).await.unwrap();
    assert!(file.exists(), "the cloud never had it");
    for (name, path) in names.iter().zip(&kept) {
        assert_eq!(path.exists(), *name != "whole", "{name}");
    }
    for (name, stays) in [("own.mp4", false), ("saved.mp4", true), ("old.mp4", true)] {
        assert_eq!(exports.join(name).exists(), stays, "{name}");
    }
    assert!(dir.join("transcript.json").is_file());
    assert!(dir.join("watch/abc.json").is_file());
    assert!(!dir.join("thumbs.jpg").exists());
    let here = archive::archived(home.path());
    // The recording, the preview and the export.
    assert_eq!(here[&id].freed, 30_000 + 7 + 1000);
    assert!(cloud_media::no_footage(home.path()).contains(&id));
    let status = client.get("/api/projects/status").await.json();
    assert_eq!(
        status[&id]["archived"],
        json!({ "restoring": false, "error": null }),
        "{status}"
    );
    assert_eq!(status[&id]["exported"], false);

    // Restored by hand: nothing of it was in the cloud, so nothing to bring; the cloud told, the marks gone.
    let started = client
        .post(&format!("/api/projects/{id}/restore"), json!({}))
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.text());
    assert_eq!(started.json(), json!({ "started": true }));
    until("the restore", || {
        !archive::archived(home.path()).contains_key(&id)
    })
    .await;
    assert!(called(&world, "edit:clearRestore") >= 1);
    assert!(!cloud_media::no_footage(home.path()).contains(&id));
    let again = client
        .post(&format!("/api/projects/{id}/restore"), json!({}))
        .await;
    assert_eq!(again.status, StatusCode::BAD_REQUEST);
    assert!(again.text().contains("this project isn't archived"));

    // Cleared footage: none here, asked of the cloud on opening.
    let footage = client
        .get(&format!("/api/projects/{id}/footage"))
        .await
        .json();
    assert_eq!(footage, json!({ "cleared": null, "job": null }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cloud_transport_stream_waits_for_room_before_starting_its_download() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let id = client.new_project("Not enough space").await;
    let key = "edit/excerpts/drive/tape/0-9000.ts";
    let size = 1_u64 << 50;
    world.lock().unwrap().head_sizes.insert(key.into(), size);
    let path = cloud_media::playback_path(key, client.app.port());
    change(&client, &id, move |p| {
        p.tracks = serde_json::from_value(json!([{"id":"v","kind":"video"}])).unwrap();
        p.media = vec![media(json!({
            "id":"m","name":"large.ts","kind":"video","width":320,"height":240,
            "duration":9.0,"fps":30,"path":path,
            "cloud":{"source":"drive:tape","original":key,"size":size}
        }))];
        p.clips = serde_json::from_value(json!([
            {"id":"c","track":"v","type":"video","media":"m","start":0,"duration":90}
        ]))
        .unwrap();
    })
    .await;
    let route = format!("/api/projects/{id}/export");
    let output = home.path().join("out.mp4");
    let start = client.post(&route, json!({"path":output})).await;
    assert_eq!(start.status, StatusCode::OK, "{}", start.text());
    let job = || client.app.jobs.get(&format!("export:{id}"));
    until("the export waiting for disk space", || {
        job().is_some_and(|row| row.state == edit_server::jobs::State::Waiting)
    })
    .await;
    let waiting = job().unwrap();
    assert!(waiting.retry_at.is_some());
    // It reserves both the original and the space to render and join it.
    assert!(waiting.args["room_bytes"].as_u64().unwrap() > size);
    assert_eq!(waiting.args["output"], json!(output));
    assert!(!output.exists());
    assert!(world.lock().unwrap().gets.iter().all(|(k, _)| k != key));
}

/// Dec 21: nine exports in a row ran for three minutes each into footage a dead VPN kept them from.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_export_of_cloud_footage_waits_for_the_connection_and_starts_by_itself() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let id = client.new_project("No connection").await;
    let bytes = std::fs::read(video(home.path(), "original.ts", 1, 18)).unwrap();
    let size = bytes.len();
    let key = "edit/excerpts/drive/tape/0-1000.ts";
    world.lock().unwrap().objects.insert(key.into(), bytes);
    let path = cloud_media::playback_path(key, client.app.port());
    change(&client, &id, move |p| {
        p.settings.width = 320;
        p.settings.height = 240;
        p.settings.fps = 30;
        p.tracks = serde_json::from_value(json!([{"id":"v","kind":"video"}])).unwrap();
        p.media = vec![media(json!({
            "id":"m","name":"tape.ts","kind":"video","width":320,"height":240,
            "duration":1.0,"fps":30,"path":path,
            "cloud":{"source":"drive:tape","original":key,"size":size}
        }))];
        p.clips = serde_json::from_value(json!([
            {"id":"c","track":"v","type":"video","media":"m","start":0,"duration":15}
        ]))
        .unwrap();
    })
    .await;
    // Nothing listens there: the first request that fails is enough for an export to ask before it starts.
    let silent = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    client.app.relay.set_url(&format!("http://{silent}"));
    client.app.relay.note_unreachable("offline");

    // One already in the line when the connection went: put to wait at once, nothing read or rendered.
    let project = (*client.app.store.get(&id).unwrap().project).clone();
    let output = home.path().join("out.mp4");
    let (app, into) = (Arc::clone(&client.app), output.clone());
    tokio::task::spawn_blocking(move || {
        let options = edit_server::exports::options_of(None).unwrap();
        edit_server::exports::start(&app, project, options, &into, Default::default(), None)
    })
    .await
    .unwrap()
    .unwrap();
    let job = || client.app.jobs.get(&format!("export:{id}"));
    until("the started export waiting", || {
        job().is_some_and(|row| row.state == edit_server::jobs::State::Waiting)
    })
    .await;
    assert_eq!(job().unwrap().why.unwrap(), "Waiting for the connection");
    let route = format!("/api/projects/{id}/export");
    until_async("it says so", || async {
        let waiting = client.get(&route).await.json()["export"]["waiting"].clone();
        waiting == "in line · Waiting for the connection"
    })
    .await;
    let cancel = client.post(&format!("{route}/cancel"), json!({})).await;
    assert_eq!(cancel.json(), json!({"cancelled":true}));
    assert!(job().is_none());
    let shown = client.get(&route).await.json()["export"].clone();
    assert_eq!(shown["state"], "cancelled", "{shown}");

    // One asked for now is taken, waits, and starts by itself.
    let asked = client.post(&route, json!({"path":output})).await;
    assert_eq!(asked.status, StatusCode::OK, "{}", asked.text());
    until_async("the asked export waiting", || async {
        client.get(&route).await.json()["export"]["waiting"] == "Waiting for the connection"
    })
    .await;
    assert!(world.lock().unwrap().gets.iter().all(|(k, _)| k != key));
    assert!(!output.exists());
    client.app.relay.set_url(&base);
    assert!(client.app.relay.health(PATIENCE).await.is_some());
    until_async("the export done", || async {
        let row = client.get(&route).await.json()["export"].clone();
        assert_ne!(row["state"], "failed", "{row}");
        row["state"] == "done"
    })
    .await;
    assert!(output.exists());
}

/// Transport streams made from Drive excerpts must be local before the
/// first picture or its linked sound. The proxy and unused source are absent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cloud_transport_stream_export_resumes_the_original_before_rendering() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let id = client.new_project("Transport export").await;
    let source = video(home.path(), "original.ts", 4, 18);
    let bytes = std::fs::read(source).unwrap();
    let size = bytes.len();
    let key = "edit/excerpts/drive/tape/0-4000.ts";
    let proxy = "edit/proxies/drive/tape/0-4000.mp4";
    let preview = cloud_media::playback_path(proxy, client.app.port());
    let path = preview.clone();
    let file = cloud_media::local_path(&client.app.store.cache_dir(), key);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    // An invalid old cache entry and a resumable partial from a previous try.
    std::fs::write(&file, b"short").unwrap();
    let part = edit_server::cloud::partial_path(&file);
    std::fs::write(&part, &bytes[..1024]).unwrap();
    std::fs::write(
        file.with_extension("ts.partial.etag"),
        format!("\"e{size}\""),
    )
    .unwrap();
    let (release, hold) = tokio::sync::oneshot::channel();
    {
        let mut mock = world.lock().unwrap();
        mock.objects.insert(key.into(), bytes.clone());
        mock.pause_get = Some((key.into(), hold));
    }
    change(&client, &id, move |p| {
        p.settings.width = 320;
        p.settings.height = 240;
        p.settings.fps = 30;
        p.tracks = serde_json::from_value(json!([
            {"id":"v","kind":"video"}, {"id":"a","kind":"audio"},
            {"id":"hidden","kind":"video","hidden":true}
        ])).unwrap();
        let first = media(json!({
            "id":"m1","name":"tape.ts","kind":"video","width":320,"height":240,
            "duration":4.0,"has_audio":true,"fps":30,"path":path,
            "cloud":{"source":"drive:tape","original":key,"proxy":proxy,"size":size}
        }));
        let mut other = first.clone();
        other.id = "m2".into();
        other.cloud.as_mut().unwrap().original = "edit/excerpts/drive/tape/4000-8000.ts".into();
        p.media = vec![first,other];
        p.clips = serde_json::from_value(json!([
            {"id":"v1","track":"v","type":"video","media":"m1","source_in":3.0,"start":0,"duration":15},
            {"id":"a1","track":"a","type":"audio","media":"m1","source_in":3.0,"start":0,"duration":15},
            {"id":"h1","track":"hidden","type":"video","media":"m2","start":0,"duration":15},
            {"id":"v2","track":"v","type":"video","media":"m2","start":15,"duration":15}
        ])).unwrap();
    }).await;
    let route = format!("/api/projects/{id}/export");
    let output = home.path().join("out.mp4");
    let start = client
        .post(&route, json!({"path":output, "options":{"range":[0,15]}}))
        .await;
    assert_eq!(start.status, StatusCode::OK, "{}", start.text());
    until("the original's resumed GET", || {
        world.lock().unwrap().pause_get.is_none()
    })
    .await;
    let active = client.get(&route).await.json()["export"].clone();
    assert!(
        active["steps"]["steps"][0]["note"]
            .as_str()
            .unwrap_or_default()
            .contains("downloading original footage, 1 of 1"),
        "{active}"
    );
    assert!(!output.exists());
    assert_eq!(std::fs::read(&file).unwrap(), b"short");
    // Its row is crossed off before it says it's cancelled, or a Retry pressed
    // at once is refused as already in the queue.
    let early = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (said, app, project) = (Arc::clone(&early), Arc::downgrade(&client.app), id.clone());
    client.app.jobs.on_ended(move |ended| {
        let now = app.upgrade().and_then(|app| app.exports.now(&project));
        if ended.key == format!("export:{project}")
            && ended.cancelled
            && now.is_some_and(|one| one.state == "cancelled")
        {
            said.store(true, std::sync::atomic::Ordering::Release);
        }
    });
    // Stop even when the server hasn't answered. Retry must reuse the partial
    // and the saved range, without replacing anything until the GET finishes.
    let cancel = client.post(&format!("{route}/cancel"), json!({})).await;
    assert_eq!(cancel.json(), json!({"cancelled":true}));
    until_async("cancelling the original download", || async {
        client.get(&route).await.json()["export"]["state"] == "cancelled"
    })
    .await;
    assert!(!early.load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(std::fs::read(&file).unwrap(), b"short");
    assert_eq!(std::fs::metadata(&part).unwrap().len(), 1024);
    let _ = release.send(());
    // A second connection also accepts the GET and sends no headers. This
    // time don't press Stop. The downloader must resume by itself.
    let (_held, silent) = tokio::sync::oneshot::channel();
    world.lock().unwrap().pause_get = Some((key.into(), silent));
    client
        .app
        .cloud
        .set_timing(|t| t.stall = Duration::from_secs(2));
    let retry = client.post(&format!("{route}/retry"), json!({})).await;
    assert_eq!(retry.status, StatusCode::OK, "{}", retry.text());
    until_async("the export finished with its original", || async {
        let row = client.get(&route).await.json()["export"].clone();
        assert_ne!(row["state"], "failed", "{row}");
        row["state"] == "done"
    })
    .await;
    assert!(std::fs::read(&file).unwrap() == bytes);
    assert!(!part.exists());
    let played = edit_engine::media::probe(&output).unwrap();
    assert!(
        played.has_audio && (played.duration - 0.5).abs() < 0.1,
        "{played:?}"
    );
    assert_eq!(project_of(&client, &id).unwrap().media[0].path, preview);
    let mock = world.lock().unwrap();
    assert_eq!(
        mock.gets
            .iter()
            .filter(|(id, _)| id.starts_with("edit/excerpts/drive/tape/"))
            .map(|(id, range)| (id.as_str(), range.as_str()))
            .collect::<Vec<_>>(),
        [(key, format!("bytes=1024-{}", bytes.len() - 1).as_str()); 3]
    );
}

/// A bad range reader can fail in video or while mixing. Both should
/// download exactly the original that failed, in the same export job.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bad_cloud_reader_recovers_on_the_original_for_picture_or_sound() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    // The mock returns 502 for every FFmpeg range read but serves the real
    // object on its download route. The app itself runs in-process.
    let mut config = home.config();
    config.port = base.rsplit_once(':').unwrap().1.parse().unwrap();
    let app = edit_server::App::open(&config).unwrap();
    let client = with_cloud(
        Client {
            router: edit_server::http::router(Arc::clone(&app)),
            token: app.api_token.clone().unwrap(),
            app,
        },
        &base,
        false,
    );
    let bytes = std::fs::read(video(home.path(), "camera.mp4", 2, 18)).unwrap();
    for (kind, format, ext) in [("audio", "wav", "wav"), ("video", "h264", "mp4")] {
        let id = client.new_project(kind).await;
        let key = format!("edit/excerpts/drive/{kind}/0-2000.master.mp4");
        let size = bytes.len();
        world
            .lock()
            .unwrap()
            .objects
            .insert(key.clone(), bytes.clone());
        let path = cloud_media::playback_path(&key, client.app.port());
        let original = key.clone();
        change(&client, &id, move |p| {
            p.settings.width = 320;
            p.settings.height = 240;
            p.tracks = serde_json::from_value(json!([{"id":"track","kind":kind}])).unwrap();
            p.media = vec![media(json!({
                "id":"m","name":"camera.mp4","kind":"video","width":320,"height":240,
                "duration":2.0,"has_audio":true,"fps":30,"path":path,
                "cloud":{"source":"drive:camera","original":original,"size":size}
            }))];
            p.clips = serde_json::from_value(json!([
                {"id":"clip","track":"track","type":kind,"media":"m","source_in":0.5,"start":0,"duration":15}
            ])).unwrap();
        }).await;
        let route = format!("/api/projects/{id}/export");
        let output = home.path().join(format!("out.{ext}"));
        let start = client
            .post(
                &route,
                json!({
                    "path":output, "options":{"format":format,"audio":kind=="audio"}
                }),
            )
            .await;
        assert_eq!(start.status, StatusCode::OK, "{}", start.text());
        until_async("the export recovering from a 502", || async {
            let row = client.get(&route).await.json()["export"].clone();
            assert_ne!(row["state"], "failed", "{row}");
            row["state"] == "done"
        })
        .await;
        let info = edit_engine::media::probe(&output).unwrap();
        assert!((info.duration - 0.5).abs() < 0.1, "{info:?}");
        assert_eq!(info.has_audio, kind == "audio");
        assert_eq!(
            world
                .lock()
                .unwrap()
                .gets
                .iter()
                .filter(|(k, _)| k == &key)
                .count(),
            1
        );
    }
}

/// A test pattern with a tone, `seconds` long, 320×240 at 30 fps, a keyframe a second; `crf` makes another file of
/// the same footage.
fn video(dir: &std::path::Path, name: &str, seconds: u32, crf: u32) -> std::path::PathBuf {
    footage(dir, name, seconds, crf, "null")
}

/// The same with a camera's grain, so it has the bits a master is made for (H.264 already small is kept as it came).
fn grainy(dir: &std::path::Path, name: &str, seconds: u32, crf: u32) -> std::path::PathBuf {
    footage(dir, name, seconds, crf, "noise=alls=20:allf=t")
}

fn footage(
    dir: &std::path::Path,
    name: &str,
    seconds: u32,
    crf: u32,
    look: &str,
) -> std::path::PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let out = dir.join(name);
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
            "testsrc=size=320x240:rate=30:duration={seconds},{look}"
        ))
        .args(["-f", "lavfi", "-i"])
        .arg(format!("sine=frequency=440:duration={seconds}"))
        .args(["-c:v", "libx264", "-g", "30", "-crf", &crf.to_string()])
        .args(["-pix_fmt", "yuv420p", "-c:a", "aac", "-shortest"])
        .arg(&out)
        .status()
        .unwrap();
    assert!(made.success());
    out
}

/// A cleared medium of `path` in the cloud (as another machine sees it: streamed), with where it came from.
fn cleared_media(
    world: &Shared,
    port: u16,
    id: &str,
    path: &std::path::Path,
    origin: Option<String>,
) -> (Media, String) {
    let bytes = std::fs::read(path).unwrap();
    let hex = hex_of(&bytes);
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    let original = format!("edit/originals/sha256/{hex}/{name}");
    let proxy = format!("edit/proxies/sha256/{hex}.mp4");
    let probe = edit_engine::media::probe(path).unwrap();
    let source = format!("sha256:{hex}");
    world.lock().unwrap().media.insert(
        source.clone(),
        json!({
            "source": source, "name": name, "originalKey": original, "originalReady": false,
            "proxyKey": proxy, "proxyReady": false, "size": bytes.len(), "updatedAt": now_ms(),
        }),
    );
    let one = media(json!({
        "id": id, "name": name, "path": cloud_media::playback_path(&proxy, port), "kind": "video",
        "duration": probe.duration, "width": probe.width, "height": probe.height, "fps": probe.fps,
        "has_audio": probe.has_audio, "origin": origin,
        "cloud": { "source": source, "original": original, "proxy": proxy, "size": bytes.len() },
    }));
    (one, source)
}

/// `media`, a second of each after the last, on a picture track.
fn on_timeline(project: &mut Project, media: &[&str]) {
    let fps = project.settings.fps;
    project.tracks =
        serde_json::from_value(json!([{ "id": "v1", "kind": "video", "name": "V1" }])).unwrap();
    project.clips = media
        .iter()
        .enumerate()
        .map(|(at, media)| {
            serde_json::from_value(json!({
                "id": format!("clip-{media}"), "track": "v1", "type": "video", "media": media, "source_in": 0.0,
                "start": at as i64 * fps as i64, "duration": fps as i64,
            }))
            .unwrap()
        })
        .collect();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cleared_footage_is_fetched_again_from_where_it_came_from() {
    if common::ffmpeg().is_none() {
        return;
    }
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let app = Arc::clone(&client.app);
    let port = app.port();
    let id = client.new_project("Cleared").await;
    let made = tempfile::tempdir().unwrap();

    // A Drive file imported whole; an excerpt a script's import cut from another; a file from someone's disk.
    let whole = video(made.path(), "whole.mp4", 3, 23);
    let long = video(made.path(), "long.mp4", 40, 23);
    let cut = edit_server::script_import::excerpts(&long, &[(30.0, 32.0)])
        .await
        .unwrap();
    assert_eq!(cut.len(), 1);
    let excerpt = cut[0].clone();
    assert_ne!(excerpt.path, long, "an excerpt, not the whole file");
    let disk = video(made.path(), "disk.mp4", 3, 30);
    // The same footage as the disk's file, another file; and a longer video.
    let like = video(made.path(), "like.mp4", 3, 20);
    let longer = video(made.path(), "longer.mp4", 5, 23);
    {
        let mut world = world.lock().unwrap();
        for (file, path) in [
            ("WHOLEfile0000001", &whole),
            ("LONGfile00000001", &long),
            ("LIKEfile00000001", &like),
            ("LONGERfile000001", &longer),
        ] {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            world
                .drive
                .insert(file.to_owned(), (name, std::fs::read(path).unwrap()));
        }
    }
    let (m1, s1) = cleared_media(
        &world,
        port,
        "m1",
        &whole,
        Some("drive:WHOLEfile0000001".into()),
    );
    let (m2, s2) = cleared_media(
        &world,
        port,
        "m2",
        &excerpt.path,
        Some(format!(
            "drive:LONGfile00000001#{}-{}",
            excerpt.from, excerpt.to
        )),
    );
    let (m3, s3) = cleared_media(&world, port, "m3", &disk, None);
    let all = vec![m1.clone(), m2.clone(), m3.clone()];
    change(&client, &id, move |project| {
        project.media.extend(all);
        on_timeline(project, &["m1", "m2", "m3"]);
    })
    .await;
    world.lock().unwrap().projects.insert(
        id.clone(),
        Row {
            rev: 1,
            name: "Cleared".into(),
            footage_cleared: json!({ "at": 1, "media": [] }),
            ..Row::default()
        },
    );

    // Opened: cleared.
    let footage = client
        .get(&format!("/api/projects/{id}/footage"))
        .await
        .json();
    assert_eq!(footage["cleared"]["at"], 1, "{footage}");

    // A link that names nothing Edit fetches from is refused at once.
    let odd = client
        .post(
            &format!("/api/projects/{id}/footage/back"),
            json!({ "replacements": { s3.clone(): "https://example.com/a.mp4" } }),
        )
        .await;
    assert_eq!(odd.status, StatusCode::BAD_REQUEST, "{}", odd.text());

    // Brought back with nothing asked: the disk's file, which nothing has now, holds up neither of the others. It's said
    // at the top bar's cloud, and the cloud's mark stays.
    let started = client
        .post(&format!("/api/projects/{id}/footage/back"), json!({}))
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.text());
    until_within("the rest back", Duration::from_secs(120), || {
        !archive::back_running(&app, &id)
    })
    .await;
    let job = archive::back_job(&app, &id).unwrap();
    assert_eq!(job["state"], "failed", "{job}");
    assert_eq!(job.get("quiet"), None, "{job}");
    {
        let world = world.lock().unwrap();
        for one in [&m1, &m2] {
            let original = &one.cloud.as_ref().unwrap().original;
            assert!(world.objects.contains_key(original), "{original}");
        }
    }
    let missing = client
        .get(&format!("/api/projects/{id}/missing"))
        .await
        .json();
    assert_eq!(
        missing["missing"],
        json!([{
            "id": format!("cloud:{s3}"), "name": "disk.mp4", "path": s3, "clips": 1, "at": [[2.0, 3.0]],
            "link": true, "why": "It came from someone's disk, so it can't be downloaded again.",
        }])
    );
    assert_eq!(called(&world, "edit:clearRestore"), 0);

    // A link to another video (longer): it doesn't stand in, it's said, and the cloud's mark stays.
    let started = client
        .post(
            &format!("/api/projects/{id}/footage/back"),
            json!({ "replacements": { s3.clone(): "https://drive.google.com/file/d/LONGERfile000001/view" } }),
        )
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.text());
    let job = {
        let mut job = Value::Null;
        until_async("the first bring-back ends", || {
            let (app, id) = (Arc::clone(&app), id.clone());
            let found = archive::back_job(&app, &id);
            let ended = found
                .as_ref()
                .is_some_and(|job| job["state"] == "failed" || job["state"] == "done");
            if ended {
                job = found.unwrap_or_default();
            }
            async move { ended }
        })
        .await;
        job
    };
    assert_eq!(job["state"], "failed", "{job}");
    let row = job["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["file"] == s3.as_str())
        .unwrap()
        .clone();
    assert!(
        row["error"]
            .as_str()
            .unwrap()
            .contains("came back as a different file")
            && row["error"].as_str().unwrap().contains("5.0 s long"),
        "{row}"
    );
    // Tried behind the edit, the person working on the rest.
    assert_eq!(job["quiet"], true, "{job}");
    assert_eq!(called(&world, "edit:clearRestore"), 0);
    assert_eq!(project_of(&client, &id).unwrap().media(&m3.id), Some(&m3));

    // Another Mac's proxy of the copy that will stand in is up already: it's used, never sent over.
    let like_hex = hex_of(&std::fs::read(&like).unwrap());
    let theirs = format!("edit/proxies/sha256/{like_hex}.mp4");
    world
        .lock()
        .unwrap()
        .objects
        .insert(theirs.clone(), b"another Mac's proxy".to_vec());

    // With a link to the same footage: every source comes back and the mark goes.
    let started = client
        .post(
            &format!("/api/projects/{id}/footage/back"),
            json!({ "replacements": { s3.clone(): "https://drive.google.com/file/d/LIKEfile00000001/view" } }),
        )
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.text());
    // Footage downloaded, cut, encoded and analysed again: ~20 s here, past 30 s on a busy Mac runner (Dec 16).
    // The mark comes off just before the job is noted done (Dec 18: read in between, it was still "downloading"), and a
    // finished job is handed out once: both are waited for, and the job kept.
    let mut job = Value::Null;
    until_within("the footage back", Duration::from_secs(120), || {
        if called(&world, "edit:clearRestore") == 1 {
            if let Some(now) =
                archive::back_job(&app, &id).filter(|now| now["state"] != "downloading")
            {
                job = now;
                return true;
            }
        }
        false
    })
    .await;
    assert_eq!(job["state"], "done", "{job}");
    let now = project_of(&client, &id).unwrap();
    {
        let world = world.lock().unwrap();
        // The Drive file and the excerpt cut from it again: byte for byte, at their own keys. Their proxies are made
        // again at keys of their own beside the old (never at the old: Macs keep its blocks by the key), and the
        // registry and the media point at them.
        for (one, path) in [(&m1, &whole), (&m2, &excerpt.path)] {
            let cloud = one.cloud.as_ref().unwrap();
            assert_eq!(
                world.objects.get(&cloud.original),
                Some(&std::fs::read(path).unwrap()),
                "{}",
                one.name
            );
            let old = cloud.proxy.as_deref().unwrap();
            assert!(!world.objects.contains_key(old), "{old}");
            let back = now.media(&one.id).unwrap();
            let new = back.cloud.as_ref().unwrap().proxy.clone().unwrap();
            assert!(cloud_media::is_proxy_again(old, &new), "{new}");
            assert!(world.objects.contains_key(&new), "{new}");
            assert_eq!(back.path, cloud_media::playback_path(&new, port));
            assert_eq!(back.cloud.as_ref().unwrap().original, cloud.original);
            let record = &world.media[&cloud.source];
            assert_eq!(record["originalReady"], true, "{record}");
            assert_eq!(record["proxyReady"], true, "{record}");
            assert_eq!(record["proxyKey"], new.as_str(), "{record}");
        }
        assert_eq!(
            world.objects.get(&theirs),
            Some(&b"another Mac's proxy".to_vec())
        );
        // The disk's file never went up again under its own keys.
        assert!(!world
            .objects
            .contains_key(&m3.cloud.as_ref().unwrap().original));
        assert!(world.projects[&id].footage_cleared.is_null());
    }
    // The disk's file stands in as a new copy: the media points at it (and the proxy already up), says where it came
    // from, and the job says so.
    let m3_now = now.media(&m3.id).unwrap();
    let cloud = m3_now.cloud.clone().unwrap();
    assert_eq!(cloud.proxy.as_deref(), Some(theirs.as_str()));
    assert_eq!(cloud.source, format!("sha256:{like_hex}"));
    assert_eq!(m3_now.origin.as_deref(), Some("drive:LIKEfile00000001"));
    assert_eq!(
        m3_now.path,
        cloud_media::playback_path(cloud.proxy.as_deref().unwrap(), port)
    );
    assert_eq!(
        world.lock().unwrap().objects.get(&cloud.original),
        Some(&std::fs::read(&like).unwrap())
    );
    let row = job["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["file"] == s3.as_str())
        .unwrap()
        .clone();
    assert!(row["note"].as_str().unwrap().contains("new copy"), "{row}");
    assert!(s1 != s2);
    let missing = client
        .get(&format!("/api/projects/{id}/missing"))
        .await
        .json();
    assert_eq!(missing["missing"], json!([]), "{missing}");
}

/// Dec 21: footage is never left behind by an answer. What can't come back keeps the project's mark until no clip uses
/// it any more (the agent took them out), and holds its export meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cleared_footage_nothing_has_is_done_with_only_once_no_clip_uses_it() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let app = Arc::clone(&client.app);
    let id = client.new_project("Nobody has it").await;
    let source = format!("sha256:{}", "a".repeat(64));
    let gone = media(json!({
        "id": "m1", "name": "gone.mp4", "path": "http://127.0.0.1/gone", "kind": "video", "duration": 3.0,
        "width": 320, "height": 240, "fps": 30.0, "has_audio": false,
        "cloud": { "source": source, "original": "edit/originals/gone.mp4", "proxy": "edit/proxies/gone.mp4", "size": 9 },
    }));
    change(&client, &id, move |project| {
        project.media.push(gone);
        on_timeline(project, &["m1"]);
    })
    .await;
    world.lock().unwrap().projects.insert(
        id.clone(),
        Row {
            rev: 1,
            name: "Nobody has it".into(),
            footage_cleared: json!({ "at": 1, "media": [] }),
            ..Row::default()
        },
    );
    archive::bring_back(&app, &id, &std::collections::BTreeMap::new())
        .await
        .unwrap();
    assert_eq!(called(&world, "edit:clearRestore"), 0);
    let held = |app: &edit_server::App| {
        let project = app.store.get(&id).unwrap().project;
        edit_server::missing_media::held(app.store.home(), &project)
    };
    assert!(held(&app).unwrap().contains("gone.mp4"));

    change(&client, &id, |project| project.clips.clear()).await;
    assert_eq!(held(&app), None);
    archive::bring_back(&app, &id, &std::collections::BTreeMap::new())
        .await
        .unwrap();
    assert_eq!(called(&world, "edit:clearRestore"), 1);
    assert!(archive::cleared_of(&app, &id).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_missing_proxy_uses_its_original_and_only_the_writer_restores_the_saved_key() {
    assert!(
        common::ffmpeg().is_some(),
        "this regression test needs FFmpeg"
    );
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let app = &client.app;
    let id = client.new_project("Missing Drive excerpt proxy").await;
    app.cloud_projects.adopt(&id);
    let file = video(home.path(), "excerpt.mp4", 2, 27);
    let (mut media, _) = cleared_media(&world, app.port(), "m1", &file, None);
    let proxy = "edit/proxies/drive/LOSTfile00000001/1000-3000.mp4";
    let path = format!(
        "/api/cloud/preview?key={}",
        cloud_media::encode_component(proxy)
    );
    let cloud = media.cloud.as_mut().unwrap();
    cloud.source = "drive:LOSTfile00000001#1000-3000".into();
    cloud.proxy = Some(proxy.into());
    media.path = cloud_media::playback_path(proxy, app.port());
    let original = std::fs::read(file).unwrap();
    {
        let mut world = world.lock().unwrap();
        world
            .objects
            .insert(cloud.original.clone(), original.clone());
        world.objects.insert(proxy.into(), vec![5; 6 * 1024 * 1024]);
    }
    change(&client, &id, move |project| project.media.push(media)).await;
    app.cloud_projects.with(&id, |entry| {
        entry.lock = cloud_projects::Lock::Elsewhere("Studio Mac".into());
    });
    assert!(!app.cloud_projects.holds_here(&id));
    let old = ranged(&client, &path, "bytes=0-99").await;
    assert_eq!(old.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(old.bytes, vec![5; 100]);
    world.lock().unwrap().objects.remove(proxy);

    // Start a whole-copy fill after the first positive HEAD, so a block read discovers the 404.
    let missing = cloud_media::fetch_whole_copy(app, proxy).await.unwrap_err();
    assert!(missing.message().contains("404"), "{missing:?}");
    let counts = || {
        let world = world.lock().unwrap();
        (
            world
                .calls
                .iter()
                .filter(|(route, body)| route == "mock:head" && body["key"] == proxy)
                .count(),
            world.gets.iter().filter(|(key, _)| key == proxy).count(),
            world
                .calls
                .iter()
                .filter(|(route, body)| route == "mock:objectPut" && body["key"] == proxy)
                .count(),
        )
    };
    let before = counts();
    assert_eq!(before.2, 0);
    for _ in 0..6 {
        for route in [&path, &format!("/api/projects/{id}/media/m1/proxy")] {
            let answer = ranged(&client, route, "bytes=0-99").await;
            assert_eq!(
                answer.status,
                StatusCode::PARTIAL_CONTENT,
                "{}",
                answer.text()
            );
            assert_eq!(answer.bytes, original[..100]);
        }
    }
    assert_eq!(counts(), before);
    assert!(!world.lock().unwrap().objects.contains_key(proxy));

    // Retrying with the write lease starts one repair, even with the 404 still remembered.
    // Attach to the mock cloud while keeping the periodic sync loop out of the test.
    app.cloud_projects.stop();
    cloud_projects::start(app);
    cloud_projects::run_step(app, &id, cloud_projects::Step::Acquire).await;
    app.cloud_projects.with(&id, |entry| entry.worked_on());
    assert!(app.cloud_projects.holds_here(&id));
    let reads = (0..4).map(|_| ranged(&client, &path, "bytes=0-99"));
    futures_util::future::join_all(reads).await;
    until(
        "the repaired proxy is being served at its saved key",
        || counts().2 == 1 && !world.lock().unwrap().objects[proxy].is_empty(),
    )
    .await;
    let new_size = world.lock().unwrap().objects[proxy].len();
    let new_range = format!("bytes 0-99/{new_size}");
    let began = std::time::Instant::now();
    loop {
        let response = ranged(&client, &path, "bytes=0-99").await;
        if response.header("content-range") == Some(new_range.as_str()) {
            let repaired = world.lock().unwrap().objects[proxy][..100].to_vec();
            assert_eq!(response.bytes, repaired);
            assert_ne!(response.bytes, old.bytes);
            break;
        }
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "still streaming the original"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let saved = project_of(&client, &id).unwrap();
    assert_eq!(
        saved.media[0].cloud.as_ref().unwrap().proxy.as_deref(),
        Some(proxy)
    );
    world.lock().unwrap().objects.remove(proxy);
    let _ = ranged(&client, &path, "bytes=2097152-2097251").await;
    for _ in 0..4 {
        let _ = ranged(&client, &path, "bytes=0-99").await;
    }
    assert_eq!(counts().2, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_legacy_drive_proxy_is_cut_again_when_its_original_is_also_missing() {
    assert!(
        common::ffmpeg().is_some(),
        "this regression test needs FFmpeg"
    );
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let app = &client.app;
    let id = client.new_project("Lost excerpt").await;
    app.cloud_projects.adopt(&id);
    let from = video(home.path(), "recording.mp4", 4, 23);
    let excerpt = edit_server::script_import::excerpt_again(&from, 1.0, 3.0)
        .await
        .unwrap();
    let (mut media, _) = cleared_media(&world, app.port(), "m1", &excerpt, None);
    let drive = "LOSTfile00000001";
    let proxy = format!("edit/proxies/drive/{drive}/1000-3000.mp4");
    let cloud = media.cloud.as_mut().unwrap();
    cloud.source = format!("drive:{drive}#1000-3000");
    cloud.proxy = Some(proxy.clone());
    let original = cloud.original.clone();
    let duration = media.duration;
    media.path = cloud_media::playback_path(&proxy, app.port());
    world.lock().unwrap().drive.insert(
        drive.into(),
        ("recording.mp4".into(), std::fs::read(from).unwrap()),
    );
    change(&client, &id, move |project| project.media.push(media)).await;
    // Attach to the mock cloud while keeping the periodic sync loop out of the test.
    app.cloud_projects.stop();
    cloud_projects::start(app);
    cloud_projects::run_step(app, &id, cloud_projects::Step::Acquire).await;
    app.cloud_projects.with(&id, |entry| entry.worked_on());
    let miss = cloud_media::fetch_whole_copy(app, &proxy)
        .await
        .unwrap_err();
    assert!(miss.message().contains("404"), "{miss:?}");
    until(
        "the Drive excerpt's replacement lands at its saved key",
        || world.lock().unwrap().objects.contains_key(&proxy),
    )
    .await;
    let recovered = home.path().join("recovered.mp4");
    {
        let remote = world.lock().unwrap();
        assert!(!remote.objects.contains_key(&original));
        std::fs::write(&recovered, &remote.objects[&proxy]).unwrap();
    }
    let probe = edit_engine::media::probe(&recovered).unwrap();
    assert!((probe.duration - duration).abs() < 0.25, "{probe:?}");
}

/// Dec 21: a live project's Drive excerpts were left out of a bring-back (their millisecond cuts unread then), and
/// every fetch back by itself was refused: cut again, an excerpt is encoded anew, never the same bytes. It's the same
/// footage of the same Drive file, so it goes up as a file of its own, and the clip keeps where it came from.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_drive_excerpt_cut_again_comes_back_by_itself_as_a_file_of_its_own() {
    assert!(
        common::ffmpeg().is_some(),
        "this regression test needs FFmpeg"
    );
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let app = &client.app;
    refetch::attach(app);
    let id = client.new_project("Left out").await;
    app.cloud_projects.adopt(&id);
    let from = video(home.path(), "recording.mp4", 4, 23);
    // The excerpt the import made long ago: the same two seconds of footage, other bytes than a cut made now.
    let then = video(home.path(), "then.mp4", 2, 31);
    let (mut media, _) = cleared_media(&world, app.port(), "m1", &then, None);
    let drive = "LEFTfile00000001";
    let source = format!("drive:{drive}#1000-3000");
    let original = format!("edit/excerpts/drive/{drive}/1000-3000.mp4");
    let proxy = format!("edit/proxies/drive/{drive}/1000-3000.mp4");
    let size = std::fs::metadata(&then).unwrap().len();
    let cloud = media.cloud.as_mut().unwrap();
    cloud.source = source.clone();
    cloud.original = original.clone();
    cloud.proxy = Some(proxy.clone());
    media.path = cloud_media::playback_path(&proxy, app.port());
    {
        let mut world = world.lock().unwrap();
        world.drive.insert(
            drive.into(),
            ("recording.mp4".into(), std::fs::read(&from).unwrap()),
        );
        world.media.insert(
            source.clone(),
            json!({
                "source": source, "name": "recording 0h00m01s-0h00m03s.mp4", "originalKey": original,
                "originalReady": true, "proxyKey": proxy, "proxyReady": true, "size": size,
                "updatedAt": now_ms() - 7 * 3_600_000,
            }),
        );
    }
    change(&client, &id, move |project| project.media.push(media)).await;
    app.cloud_projects.stop();
    cloud_projects::start(app);
    cloud_projects::run_step(app, &id, cloud_projects::Step::Acquire).await;
    app.cloud_projects.with(&id, |entry| entry.worked_on());

    // Reading its original finds R2 hasn't it.
    let preview = format!(
        "/api/cloud/preview?key={}",
        cloud_media::encode_component(&original)
    );
    let gone = ranged(&client, &preview, "bytes=0-99").await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
    let now = || {
        project_of(&client, &id)
            .unwrap()
            .media("m1")
            .cloned()
            .unwrap()
    };
    until("the excerpt back as a file of its own", || {
        now().cloud.as_ref().unwrap().source != source
    })
    .await;
    let back = now();
    let cloud = back.cloud.as_ref().unwrap();
    assert!(cloud.source.starts_with("sha256:"), "{cloud:?}");
    assert_eq!(back.origin.as_deref(), Some("drive:LEFTfile00000001#1-3"));
    assert_eq!(
        refetch::origin_of(&back, None),
        Some(refetch::Origin {
            place: refetch::Place::Drive(drive.into()),
            cut: Some((1.0, 3.0)),
        })
    );
    let world = world.lock().unwrap();
    assert!(world.objects.contains_key(&cloud.original), "{cloud:?}");
    assert!(
        !world.objects.contains_key(&original),
        "never over the old key"
    );
    let landed = home.path().join("landed.mp4");
    std::fs::write(&landed, &world.objects[&cloud.original]).unwrap();
    let probe = edit_engine::media::probe(&landed).unwrap();
    assert!((probe.duration - 2.0).abs() < 0.25, "{probe:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_projects_footage_the_cloud_lost_is_fetched_back_by_itself() {
    if common::ffmpeg().is_none() {
        return;
    }
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let app = Arc::clone(&client.app);
    refetch::attach(&app);
    let port = app.port();
    let id = client.new_project("Live").await;
    app.cloud_projects.adopt(&id);
    assert!(cloud_media::cloud_project(&app, &id));
    assert!(app.cloud_projects.holds_here(&id));
    let made = tempfile::tempdir().unwrap();
    let file = |name: &str, crf: u32| video(made.path(), name, 3, crf);
    let (lost, never, late, disk) = (
        file("lost.mp4", 23),
        file("never.mp4", 26),
        file("late.mp4", 29),
        file("disk.mp4", 31),
    );
    let (kept, tube, elsewhere, swept) = (
        file("kept.mp4", 33),
        file("tube.mp4", 35),
        file("elsewhere.mp4", 37),
        file("swept.mp4", 39),
    );
    {
        let mut world = world.lock().unwrap();
        for (file, path) in [
            ("LOSTfile00000001", &lost),
            ("NEVERfile0000001", &never),
            ("ELSEfile00000001", &elsewhere),
            ("SWEPTfile0000001", &swept),
        ] {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            world
                .drive
                .insert(file.to_owned(), (name, std::fs::read(path).unwrap()));
        }
    }
    // m1 was up (marked ready) and the cloud lost it; m2's upload never landed, hours ago; m3's is under way; m4 came
    // from someone's disk and the cloud lost it; m5 from someone's disk too, only its proxy lost; m6 from YouTube, lost;
    // m7 lost while another Mac edits the project; m8 lost as the sweep cleared the project.
    let drive = |id: &str| Some(format!("drive:{id}"));
    let (m1, s1) = cleared_media(&world, port, "m1", &lost, drive("LOSTfile00000001"));
    let (m2, s2) = cleared_media(&world, port, "m2", &never, drive("NEVERfile0000001"));
    let (m3, s3) = cleared_media(&world, port, "m3", &late, drive("LATEfile00000001"));
    let (m4, s4) = cleared_media(&world, port, "m4", &disk, None);
    let (m5, s5) = cleared_media(&world, port, "m5", &kept, None);
    let (m6, s6) = cleared_media(
        &world,
        port,
        "m6",
        &tube,
        Some("youtube:dQw4w9WgXcQ".into()),
    );
    let (m7, s7) = cleared_media(&world, port, "m7", &elsewhere, drive("ELSEfile00000001"));
    let (m8, s8) = cleared_media(&world, port, "m8", &swept, drive("SWEPTfile0000001"));
    {
        let mut world = world.lock().unwrap();
        for source in [&s1, &s4, &s5, &s6, &s7, &s8] {
            let record = world.media.get_mut(source).unwrap();
            record["originalReady"] = json!(true);
            record["proxyReady"] = json!(true);
        }
        world.media.get_mut(&s2).unwrap()["updatedAt"] = json!(now_ms() - 7 * 3_600_000);
        world.objects.insert(
            m5.cloud.as_ref().unwrap().original.clone(),
            std::fs::read(&kept).unwrap(),
        );
    }
    let all = vec![
        m1.clone(),
        m2.clone(),
        m3.clone(),
        m4.clone(),
        m5.clone(),
        m6.clone(),
        m7.clone(),
        m8.clone(),
    ];
    change(&client, &id, move |project| {
        project.media.extend(all);
        on_timeline(project, &["m4", "m6"]);
    })
    .await;
    let heals = |app: &Arc<edit_server::App>| -> Vec<edit_server::jobs::Job> {
        app.jobs
            .list()
            .into_iter()
            .filter(|job| job.kind == refetch::HEAL)
            .collect()
    };
    let preview = |key: &str| {
        format!(
            "/api/cloud/preview?key={}",
            cloud_media::encode_component(key)
        )
    };
    let proxy_of = |one: &Media| one.cloud.as_ref().unwrap().proxy.clone().unwrap();
    let original_of = |one: &Media| one.cloud.as_ref().unwrap().original.clone();
    let now_of = |one: &Media| {
        project_of(&client, &id)
            .unwrap()
            .media(&one.id)
            .cloned()
            .unwrap()
    };

    // Reading m1's original finds R2 hasn't it: it's fetched back from Drive, its original at its own key, its proxy made again
    // at a key of its own (the old one is never written: Macs keep its blocks by the key), the media pointed at it.
    let first = ranged(&client, &preview(&original_of(&m1)), "bytes=0-99").await;
    assert_eq!(first.status, StatusCode::NOT_FOUND);
    until("m1 back in the cloud", || {
        world
            .lock()
            .unwrap()
            .objects
            .contains_key(&original_of(&m1))
    })
    .await;
    until("its fetch ended", || heals(&app).is_empty()).await;
    let m1_now = now_of(&m1);
    let new = proxy_of(&m1_now);
    assert!(cloud_media::is_proxy_again(&proxy_of(&m1), &new), "{new}");
    assert_eq!(m1_now.path, cloud_media::playback_path(&new, port));
    {
        let world = world.lock().unwrap();
        assert_eq!(
            world.objects[&original_of(&m1)],
            std::fs::read(&lost).unwrap()
        );
        assert!(!world.objects.contains_key(&proxy_of(&m1)));
        assert_eq!(world.media[&s1]["proxyKey"], new.as_str());
    }
    let again = ranged(&client, &preview(&new), "bytes=0-99").await;
    assert_eq!(
        again.status,
        StatusCode::PARTIAL_CONTENT,
        "{}",
        again.text()
    );

    // m4 (nothing has it), m6 (YouTube never comes back the same) and m7 (another Mac edits the project): their losses
    // are noted, and no job starts. The first two are said at the top bar's cloud, for a person to answer.
    for one in [&m4, &m6] {
        let gone = ranged(&client, &preview(&original_of(one)), "bytes=0-99").await;
        assert_eq!(gone.status, StatusCode::NOT_FOUND);
    }
    let said = || {
        edit_server::missing_media::state(&app, &id, false).unwrap()["missing"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["name"].as_str().unwrap().to_owned(),
                    row.get("asked").is_some(),
                )
            })
            .collect::<std::collections::BTreeSet<_>>()
    };
    until("both said to be missing", || said().len() == 2).await;
    // Pressing Retry downloads the YouTube one again as a new file; the disk's can't be.
    assert_eq!(
        said(),
        [
            ("disk.mp4".to_owned(), false),
            ("tube.mp4".to_owned(), true)
        ]
        .into()
    );
    app.cloud_projects.with(&id, |entry| {
        entry.lock = edit_server::cloud_projects::Lock::Elsewhere("Studio Mac".into());
    });
    assert!(!app.cloud_projects.holds_here(&id));
    let gone = ranged(&client, &preview(&original_of(&m7)), "bytes=0-99").await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
    refetch::look(&app, &id).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(heals(&app).is_empty(), "{:?}", heals(&app));
    assert!(!world
        .lock()
        .unwrap()
        .objects
        .contains_key(&original_of(&m7)));
    app.cloud_projects.with(&id, |entry| {
        entry.lock = edit_server::cloud_projects::Lock::Provisional
    });

    // Opening the project looks over the registry: m2's upload that never landed is fetched back, m3's isn't touched.
    refetch::look(&app, &id).await;
    until("m2 back in the cloud", || {
        world.lock().unwrap().media[&s2]["proxyReady"] == true
    })
    .await;
    until("its fetch ended", || heals(&app).is_empty()).await;
    {
        let world = world.lock().unwrap();
        assert_eq!(
            world.objects.get(&original_of(&m2)),
            Some(&std::fs::read(&never).unwrap())
        );
        assert_eq!(world.media[&s2]["originalReady"], true);
        assert_eq!(world.media[&s3]["originalReady"], false);
        assert!(!world.objects.contains_key(&original_of(&m3)));
    }

    // A fetch waiting to be tried again isn't started over, and a person's cancel of it holds.
    let key = refetch::heal_key(&id, &s7);
    app.jobs.begin(
        refetch::HEAL,
        &id,
        serde_json::Map::new(),
        key.rsplit(':').next().unwrap(),
        Some("fetching again"),
    );
    app.jobs.wait(
        &key,
        &edit_server::failure::Failure::new("network is unreachable"),
        None,
    );
    let waiting = app.jobs.get(&key).unwrap();
    assert!(
        waiting.live() && waiting.state != edit_server::jobs::State::Running,
        "{waiting:?}"
    );
    refetch::heal(&app, &id, &m7.id, &s7);
    assert_eq!(app.jobs.get(&key), Some(waiting));
    let cancelled = client
        .post("/api/host/jobs/cancel", json!({ "key": key }))
        .await;
    assert_eq!(cancelled.status, StatusCode::OK, "{}", cancelled.text());
    assert!(app.jobs.get(&key).is_none());
    refetch::heal(&app, &id, &m7.id, &s7);
    assert!(app.jobs.get(&key).is_none());
    assert!(
        std::fs::read_to_string(home.path().join("cloud").join("heal-stopped.json"))
            .unwrap()
            .contains(&key)
    );

    // The sweep cleared the project (this Mac hasn't heard yet): asked afresh as it starts, nothing is fetched or
    // marked ready.
    world.lock().unwrap().projects.insert(
        id.clone(),
        Row {
            rev: 1,
            name: "Live".into(),
            footage_cleared: json!({ "at": 1, "media": [] }),
            ..Row::default()
        },
    );
    let gone = ranged(&client, &preview(&original_of(&m8)), "bytes=0-99").await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
    until("a fetch started and stopped", || {
        archive::cleared_of(&app, &id).is_some() && heals(&app).is_empty()
    })
    .await;
    {
        let world = world.lock().unwrap();
        assert!(!world.objects.contains_key(&original_of(&m8)));
        assert!(!world
            .objects
            .keys()
            .any(|key| key.starts_with(&proxy_of(&m8).replace(".mp4", ""))));
    }
    // What nothing could fetch is as it was.
    for one in [&m3, &m4, &m6, &m7, &m8] {
        assert_eq!(now_of(one), *one);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_mac_editing_a_project_fetches_its_footage_back() {
    if common::ffmpeg().is_none() {
        return;
    }
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    // A keeps the project through a stall of the whole computer longer than the usual 3 s (Dec 25, CI's Mac: B had it
    // before the footage was back).
    world.lock().unwrap().lease_ms = Some(60_000);
    let (home_a, home_b) = (Home::new(), Home::new());
    let a = open(&home_a, &base, true);
    let b = open(&home_b, &base, true);
    let holder_a = a.app.cloud_projects.holder().to_owned();
    let port = a.app.port();
    let made = tempfile::tempdir().unwrap();
    let shot = video(made.path(), "shot.mp4", 3, 23);
    world.lock().unwrap().drive.insert(
        "SHOTfile00000001".into(),
        ("shot.mp4".into(), std::fs::read(&shot).unwrap()),
    );
    let (m1, s1) = cleared_media(
        &world,
        port,
        "m1",
        &shot,
        Some("drive:SHOTfile00000001".into()),
    );
    let original = m1.cloud.as_ref().unwrap().original.clone();

    // A makes and edits the project; B opens it to look.
    let id = a.new_project("Two Macs").await;
    let _page_a = view(&a, &id, "page-a");
    change(&a, &id, move |project| project.media.push(m1)).await;
    until("A holds the lock", || {
        world
            .lock()
            .unwrap()
            .locks
            .get(&id)
            .is_some_and(|lock| lock.holder == holder_a)
    })
    .await;
    until("A's push", || {
        world
            .lock()
            .unwrap()
            .projects
            .get(&id)
            .is_some_and(|row| row.rev >= 1)
    })
    .await;
    let opened = b
        .post(
            &format!("/api/projects/{id}/cloud/open"),
            json!({ "client": "page-b" }),
        )
        .await;
    assert_eq!(opened.status, StatusCode::OK, "{}", opened.text());
    let _page_b = view(&b, &id, "page-b");
    until("B has the project", || {
        project_of(&b, &id).is_some_and(|project| project.media("m1").is_some())
    })
    .await;
    assert!(!b.app.cloud_projects.holds_here(&id));
    assert!(edit_server::effects::render::can_auto_render(&a.app, &id));
    assert!(!edit_server::effects::render::can_auto_render(&b.app, &id));

    // B fetches nothing by itself, and an archive's restore it hears waits for A.
    refetch::look(&b.app, &id).await;
    let refused = cloud_media::restore_here(&b.app, &id).await.unwrap_err();
    assert!(
        refused.contains("another Mac brings its footage back"),
        "{refused}"
    );
    assert!(b.app.jobs.list_kind(refetch::HEAL).is_empty());
    assert!(!world.lock().unwrap().objects.contains_key(&original));

    // A brings it back; then B's restore finds it there.
    assert_eq!(cloud_media::restore_here(&a.app, &id).await, Ok(Vec::new()));
    assert_eq!(
        world.lock().unwrap().objects.get(&original),
        Some(&std::fs::read(&shot).unwrap())
    );
    assert_eq!(world.lock().unwrap().media[&s1]["proxyReady"], true);
    assert_eq!(cloud_media::restore_here(&b.app, &id).await, Ok(Vec::new()));
    cloud_projects::shutdown(&a.app).await;
    cloud_projects::shutdown(&b.app).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_drive_cases_recordings_come_back_from_drive() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let app = Arc::clone(&client.app);
    let (first, second) = (noise(300_000, 4), noise(200_000, 5));
    let (third, fourth) = (noise(100_000, 6), noise(50_000, 7));
    {
        let mut world = world.lock().unwrap();
        for (file, name, bytes) in [
            ("RECfile000000001", "a.mp4", &first),
            ("RECfile000000002", "b.mp4", &second),
            ("RECfile000000003", "c.mp4", &third),
            ("RECfile000000004", "d.mp4", &fourth),
        ] {
            world
                .drive
                .insert(file.into(), (name.into(), bytes.clone()));
        }
    }
    // A Drive case of four recordings, their files gone from this Mac and from the cloud: the second changed on Drive
    // since (another size than its import listed); the third and fourth were listed with no size, the third's hash
    // known from Edit's originals, nothing known of the fourth.
    let data = edit_server::script::data_of(&app);
    let id = "0123abcd-0000-4000-8000-00000000d5ab";
    let dir = data.join("scripts").join(id);
    std::fs::create_dir_all(dir.join("drive")).unwrap();
    let recording = dir.join("drive").join("00.mp4");
    std::fs::write(
        dir.join("script.json"),
        serde_json::to_vec(&json!({
            "id": id, "title": "Case", "sourceKind": "drive",
            "sourceUrl": "https://drive.google.com/drive/folders/CASEfolder00001",
            "originalPath": recording, "status": "ready",
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        dir.join("drive").join("manifest.json"),
        serde_json::to_vec(&json!({
            "recordings": [
                { "id": "RECfile000000001", "name": "a.mp4", "size": first.len() },
                { "id": "RECfile000000002", "name": "b.mp4", "size": 999 },
                { "id": "RECfile000000003", "name": "c.mp4" },
                { "id": "RECfile000000004", "name": "d.mp4" },
            ],
            "skipped": [],
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        dir.join("edit-shared.json"),
        serde_json::to_vec(&json!([
            { "file": "drive/01.mp4", "key": "edit/originals/sha256/0000/b.mp4" },
            { "file": "drive/02.mp4", "key": format!("edit/originals/sha256/{}/c.mp4", hex_of(&third)) },
            { "file": "drive/03.mp4", "key": "edit/originals/drive/RECfile000000004/d.mp4" },
        ]))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(dir.join("proxy.mp4"), b"preview").unwrap();

    let missing = edit_server::script::storage::recordings(&app, &data, id, None)
        .await
        .unwrap();
    // The first is back, byte for byte, and the third by its hash; the second isn't put in its place, and the fourth
    // isn't even downloaded.
    assert_eq!(std::fs::read(&recording).unwrap(), first);
    assert_eq!(
        std::fs::read(dir.join("drive").join("02.mp4")).unwrap(),
        third
    );
    assert_eq!(
        missing,
        vec!["drive/01.mp4".to_owned(), "drive/03.mp4".to_owned()]
    );
    let again = dir.join("drive").join(".again");
    for name in ["00.mp4", "01.mp4", "02.mp4", "03.mp4", "03.mp4.partial"] {
        assert!(!again.join(name).exists(), "{name}");
    }
    assert!(!dir.join("drive").join("01.mp4").exists());
    assert!(!dir.join("drive").join("03.mp4").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn footage_is_pulled_here_held_and_let_go() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let app = Arc::clone(&client.app);
    let bytes = noise(400_000, 9);
    let hex = hex_of(&bytes);
    let original = format!("edit/originals/sha256/{hex}/shot.mp4");
    let proxy = format!("edit/proxies/sha256/{hex}.mp4");
    world
        .lock()
        .unwrap()
        .objects
        .insert(original.clone(), bytes.clone());
    let id = client.new_project("Pulled").await;
    let (path, cloud_original, cloud_proxy) = (
        cloud_media::playback_path(&proxy, app.port()),
        original.clone(),
        proxy.clone(),
    );
    let size = bytes.len();
    change(&client, &id, move |project| {
        project.tracks.push(serde_json::from_value::<Track>(json!({ "id": "t1", "kind": "video" })).unwrap());
        project.media.push(media(json!({
            "id": "m1", "name": "shot.mp4", "path": path, "kind": "video", "duration": 10.0, "width": 1920, "height": 1080,
            "cloud": { "source": format!("sha256:{hex}"), "original": cloud_original, "proxy": cloud_proxy, "size": size },
        })));
        project.clips.push(
            serde_json::from_value::<Clip>(json!({ "id": "c1", "track": "t1", "start": 0, "duration": 60, "type": "video", "media": "m1" }))
                .unwrap(),
        );
    })
    .await;

    let pulled = client
        .post(&format!("/api/projects/{id}/footage/pull"), json!({}))
        .await;
    assert_eq!(pulled.status, StatusCode::OK, "{}", pulled.text());
    let state = pulled.json();
    assert_eq!(state["files"], 1, "{state}");
    assert_eq!(state["total"], size, "{state}");
    until_async("the pull", || async {
        client
            .get(&format!("/api/projects/{id}/footage/where"))
            .await
            .json()["pulling"]["finished"]
            == true
    })
    .await;
    let here = cloud_media::local_path(&app.store.cache_dir(), &original);
    assert_eq!(std::fs::read(&here).unwrap(), bytes);
    let known = cloud_media::read_local_originals(&app.store.cache_dir());
    assert!(known.contains_key(&original));
    app.footage.forget();
    let place = client
        .get(&format!("/api/projects/{id}/footage/where"))
        .await
        .json();
    assert_eq!(
        place["here"],
        json!({ "bytes": size, "complete": true }),
        "{place}"
    );
    assert_eq!(place["where"], json!([]));
    assert_eq!(place["pulling"]["error"], Value::Null);
    let held = client.get("/api/footage/held").await.json();
    assert_eq!(held["projects"][&id]["bytes"], size, "{held}");
    assert!(held["totalBytes"].as_u64().unwrap() >= size as u64);

    let evicted = client
        .post(&format!("/api/projects/{id}/footage/evict"), json!({}))
        .await;
    assert_eq!(evicted.status, StatusCode::OK, "{}", evicted.text());
    let evicted = evicted.json();
    for field in ["freed", "files", "kept", "held"] {
        assert!(evicted.get(field).is_some(), "{evicted}");
    }

    // The same for a bot, which names the one edit to free up (#267).
    let freed = client
        .post("/api/bots/space", json!({ "project": id }))
        .await;
    assert_eq!(freed.status, StatusCode::OK, "{}", freed.text());
    let freed = freed.json();
    assert!(freed["freed"].is_u64() && freed["free"].is_u64(), "{freed}");
    let unknown = client
        .post("/api/bots/space", json!({ "project": "p1-404" }))
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND, "{}", unknown.text());

    let nowhere = client
        .post("/api/projects/p1-404/footage/pull", json!({}))
        .await;
    assert_eq!(nowhere.status, StatusCode::NOT_FOUND, "{}", nowhere.text());
    assert!(nowhere.text().contains("No such project here."));
    let idle = client.get("/api/footage/idle?fresh=1").await;
    assert_eq!(idle.status, StatusCode::OK, "{}", idle.text());
    assert_eq!(idle.json()["fresh"], true);
}

// ── Sidecars ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_research_download_cannot_replace_or_claim_a_local_review() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let edit = open(&home, &base, false);
    let id = "local-review";
    let index = format!("edit/research/projects/{id}/index.json");
    let articles = format!("edit/research/projects/{id}/articles.json");
    let (release, wait) = tokio::sync::oneshot::channel();
    {
        let mut remote = world.lock().unwrap();
        remote.objects.insert(index.clone(), b"[]".to_vec());
        remote.objects.insert(articles.clone(), b"[]".to_vec());
        remote.pause_get = Some((index.clone(), wait));
    }
    let folder = research_cloud::dir(home.path(), id);
    let local = br#"[{"id":"ours","status":"kept","extra":true}]"#;
    let (result, ()) = tokio::join!(research_cloud::pull(&edit.app, id), async {
        until("the research request leaves", || {
            world.lock().unwrap().pause_get.is_none()
        })
        .await;
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("index.json"), local).unwrap();
        release.send(()).unwrap();
    });
    result.unwrap();
    assert_eq!(std::fs::read(folder.join("index.json")).unwrap(), local);
    let saved: Value =
        serde_json::from_slice(&std::fs::read(folder.join("cloud.json")).unwrap()).unwrap();
    assert!(saved["lists"].get("index.json").is_none());
    assert!(saved["lists"]["articles.json"].is_number());
    for key in [&index, &articles] {
        assert_eq!(
            world
                .lock()
                .unwrap()
                .calls
                .iter()
                .filter(|(name, body)| name == "mock:head"
                    && body["key"].as_str() == Some(key.as_str()))
                .count(),
            1
        );
    }
    assert_eq!(research_cloud::push(&edit.app, id).await.unwrap(), 1);
    assert_eq!(world.lock().unwrap().objects[&index], local);
    assert_eq!(research_cloud::push(&edit.app, id).await.unwrap(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_chat_and_research_follow_a_cloud_project_to_another_machine() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let (home_a, home_b) = (Home::new(), Home::new());
    let a = open(&home_a, &base, true);
    let b = open(&home_b, &base, true);
    let id = a.new_project("With a chat").await;
    let _page_a = view(&a, &id, "page-a");
    until("A's first push", || {
        world
            .lock()
            .unwrap()
            .projects
            .get(&id)
            .is_some_and(|row| row.rev >= 1)
    })
    .await;

    // A chat and research on A: the chat goes up after the next push, once its saves settle; the research's lists
    // on their own round.
    let chat = json!({ "savedAt": 5, "entries": [{ "kind": "user", "text": "cut it tighter" }] });
    std::fs::write(a.app.store.chat_path(&id), chat.to_string()).unwrap();
    let research: PathBuf = research_cloud::dir(home_a.path(), &id);
    std::fs::create_dir_all(&research).unwrap();
    std::fs::write(research.join("index.json"), "[]").unwrap();
    std::fs::write(research.join("articles.json"), "[{\"title\":\"A case\"}]").unwrap();
    change(&a, &id, |project| {
        "With a chat, cut".clone_into(&mut project.name)
    })
    .await;
    let chat_key = edit_server::chat_sync::chat_key(&id);
    until("the chat up", || {
        world.lock().unwrap().objects.contains_key(&chat_key)
    })
    .await;
    assert_eq!(research_cloud::push(&a.app, &id).await.unwrap(), 2);
    assert_eq!(research_cloud::push(&a.app, &id).await.unwrap(), 0);
    assert!(world
        .lock()
        .unwrap()
        .objects
        .contains_key(&format!("edit/research/projects/{id}/articles.json")));

    // B opens it: the chat and the research come with it.
    let opened = b
        .post(
            &format!("/api/projects/{id}/cloud/open"),
            json!({ "client": "page-b" }),
        )
        .await;
    assert_eq!(opened.status, StatusCode::OK, "{}", opened.text());
    let b_chat = b.app.store.chat_path(&id);
    until("B has the chat", || b_chat.is_file()).await;
    let read: Value = serde_json::from_str(&std::fs::read_to_string(&b_chat).unwrap()).unwrap();
    assert_eq!(read["entries"][0]["text"], "cut it tighter");
    let b_research = research_cloud::dir(home_b.path(), &id);
    until("B has the research", || {
        b_research.join("articles.json").is_file()
    })
    .await;
    assert_eq!(
        std::fs::read_to_string(b_research.join("articles.json")).unwrap(),
        "[{\"title\":\"A case\"}]"
    );

    cloud_projects::shutdown(&a.app).await;
    cloud_projects::shutdown(&b.app).await;
}

// ── An archived script's footage, back as it's opened ──

/// A stand-in yt-dlp at `<home>/bin/yt-dlp` that "downloads" any video by copying `source` to its `-o`.
fn fake_ytdlp(app: &edit_server::App, source: &std::path::Path) {
    let bin = app.store.home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let path = bin.join("yt-dlp");
    common::program::test_program(&path, &format!(
            "#!/bin/sh\nout=\"\"\nprev=\"\"\nfor arg in \"$@\"; do\n  if [ \"$prev\" = \"-o\" ]; then out=\"$arg\"; fi\n  prev=\"$arg\"\ndone\ncp \"{}\" \"$out\"\n",
            source.display()
        ));
}

/// A compilation of a YouTube video and a Drive file, archived by the footage sweep: no copy of either on this Mac, no
/// preview, its preview's key in the cloud as this Mac last synced it. Answers its folder.
fn archived_compilation(
    app: &edit_server::App,
    world: &Shared,
    id: &str,
    youtube: &std::path::Path,
    on_drive: &std::path::Path,
    drive_ms: f64,
) -> PathBuf {
    let data = edit_server::script::data_of(app);
    let dir = data.join("scripts").join(id);
    std::fs::create_dir_all(dir.join("compilation")).unwrap();
    let length =
        |path: &std::path::Path| edit_engine::media::probe(path).unwrap().duration * 1000.0;
    let first = length(youtube);
    fake_ytdlp(app, youtube);
    world.lock().unwrap().drive.insert(
        "1AbCdEfGhIjKlMnOp".into(),
        ("two.mp4".into(), std::fs::read(on_drive).unwrap()),
    );
    let (yt, drive) = (
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        "https://drive.google.com/file/d/1AbCdEfGhIjKlMnOp/view",
    );
    std::fs::write(
        dir.join("script.json"),
        serde_json::to_vec(&json!({
            "id": id, "title": "Compiled", "sourceKind": "compilation", "status": "ready",
            "originalPath": dir.join("proxy.mp4"), "durationMs": first + drive_ms,
            "parts": [
                { "title": "One", "startMs": 0.0, "durationMs": first, "audio": "", "url": yt },
                { "title": "Two", "startMs": first, "durationMs": drive_ms, "audio": "", "url": drive },
            ],
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        dir.join("compilation").join("videos.json"),
        serde_json::to_vec(&json!({
            "videos": [{ "url": yt, "title": "One" }, { "url": drive, "title": "Two" }],
            "skipped": [],
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(dir.join("edit-shared.json"), b"[]").unwrap();
    std::fs::create_dir_all(data.join("cloud")).unwrap();
    std::fs::write(
        data.join("cloud").join("ledger.json"),
        serde_json::to_vec(&json!({ "scripts": { id: { "rev": 1, "body": "b", "files": {
            "proxy.mp4": { "key": format!("{SCRIPT_KEYS}scripts/{id}/files/u-1/proxy.mp4"), "size": 1, "mtime": 1 },
        } } } }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        data.join("cloud").join("archive.json"),
        serde_json::to_vec(&json!({ id: {
            "archived": { "at": 5.0, "by": "the footage sweep", "freedBytes": 1 }, "restore": null,
        } }))
        .unwrap(),
    )
    .unwrap();
    dir
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_compilations_preview_is_made_again_from_youtube_and_drive() {
    if common::ffmpeg().is_none() {
        return;
    }
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let app = Arc::clone(&client.app);
    let made = tempfile::tempdir().unwrap();
    let one = video(made.path(), "one.mp4", 2, 30);
    let two = video(made.path(), "two.mp4", 3, 30);
    let longer = video(made.path(), "longer.mp4", 5, 30);
    let data = edit_server::script::data_of(&app);
    let two_ms = edit_engine::media::probe(&two).unwrap().duration * 1000.0;

    // Drive's file at the link isn't the one the words were heard on now: it isn't put in, and its part plays black for
    // as long as it was, the rest as it was.
    let id = "0123abcd-0000-4000-8000-00000000c0a1";
    let dir = archived_compilation(&app, &world, id, &one, &longer, two_ms);
    let one_ms = edit_engine::media::probe(&one).unwrap().duration * 1000.0;
    let proxy = edit_server::script::storage::preview_here(&app, &data, id, None, true)
        .await
        .unwrap();
    let whole = (one_ms + two_ms) / 1000.0;
    let length = |path: &std::path::Path| edit_engine::media::probe(path).unwrap().duration;
    assert!((length(&proxy) - whole).abs() < 0.3, "{}", length(&proxy));
    assert!(brightness(&proxy, 1.0) > 40.0);
    assert!(brightness(&proxy, one_ms / 1000.0 + 1.5) < 20.0);
    let shown = client
        .get(&format!("/api/script/scripts/{id}"))
        .await
        .json();
    let archive = &shown["archive"];
    assert_eq!(archive["archived"], json!(false), "{shown}");
    assert_eq!(archive["missing"].as_array().unwrap().len(), 1, "{archive}");
    let gone = &archive["missing"][0];
    assert_eq!(gone["title"], json!("Two"));
    assert!(
        gone["why"].as_str().unwrap().contains("Two came back"),
        "{gone}"
    );
    let slot = gone["id"].as_str().unwrap().to_owned();

    // Neither a link Edit can't fetch nor one to another video takes its place.
    let give = |url: &str| json!({ "links": { slot.clone(): url } });
    let restore = format!("/api/script/scripts/{id}/restore");
    let refused = client
        .post(&restore, give("https://example.com/two.mp4"))
        .await;
    assert_eq!(
        refused.status,
        StatusCode::BAD_REQUEST,
        "{}",
        refused.text()
    );
    world.lock().unwrap().drive.insert(
        "1AnotherCopyOfTwo".into(),
        ("again.mp4".into(), std::fs::read(&longer).unwrap()),
    );
    let link = "https://drive.google.com/file/d/1AnotherCopyOfTwo/view";
    let settle = || async {
        until_within("the try to end", Duration::from_secs(120), || {
            !app.script.footage.running(id)
        })
        .await;
    };
    assert!(client.post(&restore, give(link)).await.status.is_success());
    settle().await;
    assert!(brightness(&proxy, one_ms / 1000.0 + 1.5) < 20.0);

    // One to the same video does: only it is fetched, the rest kept from the preview, and the script names it from now on.
    world.lock().unwrap().drive.insert(
        "1AnotherCopyOfTwo".into(),
        ("again.mp4".into(), std::fs::read(&two).unwrap()),
    );
    fake_ytdlp(&app, &made.path().join("nothing.mp4"));
    assert!(client.post(&restore, give(link)).await.status.is_success());
    settle().await;
    assert!((length(&proxy) - whole).abs() < 0.3, "{}", length(&proxy));
    assert!(brightness(&proxy, 1.0) > 40.0);
    assert!(brightness(&proxy, one_ms / 1000.0 + 1.5) > 40.0);
    let shown = client
        .get(&format!("/api/script/scripts/{id}"))
        .await
        .json();
    assert!(shown["archive"].is_null(), "{shown}");
    assert_eq!(shown["parts"][1]["url"], json!(link));
    assert!(!dir.join(".back").exists());
}

/// How bright the picture is at `at` seconds, 0 to 255.
fn brightness(path: &std::path::Path, at: f64) -> f64 {
    let out = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-ss", &at.to_string(), "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-vf", "scale=8:8,format=gray", "-f"])
        .args(["rawvideo", "pipe:1"])
        .output()
        .unwrap()
        .stdout;
    assert_eq!(out.len(), 64, "no picture at {at} s of {}", path.display());
    out.iter().map(|one| f64::from(*one)).sum::<f64>() / 64.0
}

/// With no way to reach where the footage came from, the preview waits rather than going black, the script is worked on
/// and synced meanwhile, and work that needs the preview goes on without it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_archived_scripts_work_never_waits_for_footage_that_cant_come() {
    if common::ffmpeg().is_none() {
        return;
    }
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let app = Arc::clone(&client.app);
    let made = tempfile::tempdir().unwrap();
    let one = video(made.path(), "one.mp4", 2, 30);
    let one_ms = edit_engine::media::probe(&one).unwrap().duration * 1000.0;
    let data = edit_server::script::data_of(&app);
    let id = "0123abcd-0000-4000-8000-00000000c0a4";
    let dir = archived_compilation(&app, &world, id, &one, &one, one_ms);
    let bin = app.store.home().join("bin").join("yt-dlp");
    std::fs::write(
        &bin,
        "#!/bin/sh\necho 'ERROR: Unable to download webpage: connection reset by peer' >&2\nexit 1\n",
    )
    .unwrap();
    let mut script: Value =
        serde_json::from_slice(&std::fs::read(dir.join("script.json")).unwrap()).unwrap();
    script["parts"][1]["url"] = json!("https://www.youtube.com/watch?v=dQw4w9WgXcQ");
    std::fs::write(
        dir.join("script.json"),
        serde_json::to_vec(&script).unwrap(),
    )
    .unwrap();

    let why = edit_server::script::storage::preview_here(&app, &data, id, None, false)
        .await
        .unwrap_err();
    assert!(!dir.join("proxy.mp4").exists(), "{why}");
    assert!(!edit_server::script::archive::archived(&data, id));
    assert!(!app.script.working(id));
    let gone = edit_server::script::archive::gone(&data, id);
    assert_eq!(
        gone.get("proxy.mp4").map(String::as_str),
        Some(format!("{SCRIPT_KEYS}scripts/{id}/files/u-1/proxy.mp4").as_str())
    );

    let proxy = edit_server::script::storage::preview_here(&app, &data, id, None, true)
        .await
        .unwrap();
    let length = edit_engine::media::probe(&proxy).unwrap().duration * 1000.0;
    assert!((length - one_ms * 2.0).abs() < 300.0, "{length}");
    assert!(brightness(&proxy, 1.0) < 20.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_archived_script_comes_back_as_it_opens_on_the_mac_working_on_it() {
    if common::ffmpeg().is_none() {
        return;
    }
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let app = Arc::clone(&client.app);
    let made = tempfile::tempdir().unwrap();
    let one = video(made.path(), "one.mp4", 2, 30);
    let two = video(made.path(), "two.mp4", 2, 30);
    let two_ms = edit_engine::media::probe(&two).unwrap().duration * 1000.0;
    let id = "0123abcd-0000-4000-8000-00000000c0a2";
    let held = "0123abcd-0000-4000-8000-00000000c0a3";
    let dir = archived_compilation(&app, &world, id, &one, &two, two_ms);
    // Another, held by a teammate (the ledger and archive name only one script at a time: both written again).
    let theirs = archived_compilation(&app, &world, held, &one, &two, two_ms);
    let data = edit_server::script::data_of(&app);
    for (name, file) in [("ledger.json", "scripts"), ("archive.json", "")] {
        let path = data.join("cloud").join(name);
        let mut all: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let entry = |id: &str| -> Value {
            if file.is_empty() {
                json!({ "archived": { "at": 5.0, "by": "the footage sweep", "freedBytes": 1 }, "restore": null })
            } else {
                json!({ "rev": 1, "body": "b", "files": {
                    "proxy.mp4": { "key": format!("{SCRIPT_KEYS}scripts/{id}/files/u-1/proxy.mp4"), "size": 1, "mtime": 1 },
                } })
            }
        };
        let into = if file.is_empty() {
            &mut all
        } else {
            &mut all[file]
        };
        into[id] = entry(id);
        into[held] = entry(held);
        std::fs::write(&path, serde_json::to_vec(&all).unwrap()).unwrap();
    }
    // An Edit that quit mid-restore left its mark: it holds nothing.
    std::fs::write(
        data.join("cloud").join("archive-local.json"),
        serde_json::to_vec(&json!({ id: { "restoring": true } })).unwrap(),
    )
    .unwrap();
    let shown = client
        .get(&format!("/api/script/scripts/{id}"))
        .await
        .json();
    assert_eq!(shown["archive"]["coming"], json!(false), "{shown}");
    world.lock().unwrap().locks.insert(
        format!("{LOCK_PREFIX}{held}"),
        Lock {
            holder: "a teammate's Mac".into(),
            token: "theirs".into(),
            until: now_ms() + 600_000,
        },
    );

    // Opened here with nothing asked: the one this Mac may work on comes back, and the cloud hears it's back; the
    // teammate's is only looked at, and nothing of it is fetched.
    let began = std::time::Instant::now();
    loop {
        for one in [id, held] {
            assert!(client
                .post(&format!("/api/script/scripts/{one}/open"), json!({}))
                .await
                .status
                .is_success());
        }
        let told = world.lock().unwrap().calls.iter().any(|(path, args)| {
            path == "scripts:clearRestore"
                && args["scriptId"] == json!(id)
                && args["back"] == json!(true)
        });
        if dir.join("proxy.mp4").is_file() && told && !app.script.footage.running(id) {
            break;
        }
        assert!(
            began.elapsed() < PATIENCE * 2,
            "never came back: {:?}, {}, {:?}, {:?}",
            app.script.locks.state(id),
            std::fs::read_to_string(data.join("cloud").join("archive-local.json"))
                .unwrap_or_default(),
            world
                .lock()
                .unwrap()
                .calls
                .iter()
                .map(|(path, _)| path.clone())
                .collect::<Vec<_>>(),
            std::fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .map(|one| one.file_name())
                .collect::<Vec<_>>(),
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(!theirs.join("proxy.mp4").exists());
    assert!(!theirs.join(".back").exists());
    assert!(!world
        .lock()
        .unwrap()
        .calls
        .iter()
        .any(|(path, args)| path == "scripts:clearRestore" && args["scriptId"] == json!(held)));
    let script = client.get(&format!("/api/script/scripts/{id}")).await;
    assert!(script.json()["archive"].is_null(), "{}", script.json());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sweeps_archive_takes_here_only_what_the_cloud_lost_and_one_video_comes_back_from_its_link(
) {
    if common::ffmpeg().is_none() {
        return;
    }
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let app = Arc::clone(&client.app);
    let made = tempfile::tempdir().unwrap();
    let one = video(made.path(), "one.mp4", 2, 30);
    let one_ms = edit_engine::media::probe(&one).unwrap().duration * 1000.0;
    let data = edit_server::script::data_of(&app);
    let (id, left) = (
        "0123abcd-0000-4000-8000-00000000c0b1",
        "0123abcd-0000-4000-8000-00000000c0b2",
    );
    let drive = "https://drive.google.com/file/d/1AbCdEfGhIjKlMnOp/view";
    world.lock().unwrap().drive.insert(
        "1AbCdEfGhIjKlMnOp".into(),
        ("one.mp4".into(), std::fs::read(&one).unwrap()),
    );
    // A compilation of one Drive video (its preview made from `compilation/00.mp4`, which the sync put in the cloud),
    // and a recording of a second that failed, only ever on this Mac.
    let mut ledger = json!({ "scripts": {} });
    let mut states = json!({});
    for script in [id, left] {
        let dir = data.join("scripts").join(script);
        std::fs::create_dir_all(dir.join("compilation")).unwrap();
        std::fs::write(
            dir.join("script.json"),
            serde_json::to_vec(&json!({
                "id": script, "title": "One video", "sourceKind": "compilation", "status": "ready",
                "originalPath": dir.join("compilation").join("00.mp4"), "durationMs": one_ms,
                "missing": [{ "id": "1", "title": "Failed" }],
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.join("compilation").join("videos.json"),
            serde_json::to_vec(&json!({
                "videos": [{ "url": drive, "title": "One" }, { "url": "https://example.com/x.mp4", "title": "Failed" }],
                "skipped": [],
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::copy(&one, dir.join("compilation").join("00.mp4")).unwrap();
        std::fs::copy(&one, dir.join("proxy.mp4")).unwrap();
        std::fs::write(dir.join("compilation").join("01.mp4"), b"only here").unwrap();
        let key = |name: &str| format!("{SCRIPT_KEYS}scripts/{script}/files/u-1/{name}");
        ledger["scripts"][script] = json!({ "rev": 1, "body": "b", "files": {
            "proxy.mp4": { "key": key("proxy.mp4"), "size": 1, "mtime": 1 },
            "compilation/00.mp4": { "key": key("compilation/00.mp4"), "size": 1, "mtime": 1 },
        } });
        states[script] = json!({ "archived": { "at": 5.0, "by": "the footage sweep", "freedBytes": 2 }, "restore": null });
    }
    std::fs::create_dir_all(data.join("cloud")).unwrap();
    std::fs::write(
        data.join("cloud").join("ledger.json"),
        serde_json::to_vec(&ledger).unwrap(),
    )
    .unwrap();
    std::fs::write(
        data.join("cloud").join("archive.json"),
        serde_json::to_vec(&states).unwrap(),
    )
    .unwrap();

    // The archive heard: what the sweep took from the cloud goes here too; what only this Mac had stays.
    edit_server::script::archive::react(&app, &data);
    let dir = data.join("scripts").join(id);
    assert!(!dir.join("proxy.mp4").exists());
    assert!(!dir.join("compilation").join("00.mp4").exists());
    assert_eq!(
        std::fs::read(dir.join("compilation").join("01.mp4")).unwrap(),
        b"only here"
    );

    // The one video comes back from its link, and the preview is made from it.
    edit_server::script::storage::preview_here(&app, &data, id, None, true)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(dir.join("compilation").join("00.mp4")).unwrap(),
        std::fs::read(&one).unwrap()
    );
    let preview = edit_engine::media::probe(&dir.join("proxy.mp4")).unwrap();
    assert!(
        (preview.duration * 1000.0 - one_ms).abs() < 300.0,
        "{}",
        preview.duration
    );
    assert!(edit_server::script::archive::away(&dir).is_none());

    // Tried by the person: the archive comes off whatever comes of it. The cloud hears so, and what the archive deleted
    // is gone, by its dead key, so the next push names it no more.
    world.lock().unwrap().drive.clear();
    let answer = client
        .post(&format!("/api/script/scripts/{left}/restore"), json!({}))
        .await;
    assert!(answer.status.is_success(), "{}", answer.text());
    let gone = edit_server::script::archive::gone(&data, left);
    assert_eq!(
        gone.get("proxy.mp4").map(String::as_str),
        Some(format!("{SCRIPT_KEYS}scripts/{left}/files/u-1/proxy.mp4").as_str())
    );
    assert!(gone.contains_key("compilation/00.mp4"));
    until("the cloud told it's back", || {
        world.lock().unwrap().calls.iter().any(|(path, args)| {
            path == "scripts:clearRestore"
                && args["scriptId"] == json!(left)
                && args["back"] == json!(true)
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn local_first_video_import_retains_the_source_and_publishes_verified_copies() {
    let _turn = SERIAL.lock().await;
    if common::ffmpeg().is_none() {
        eprintln!("no FFmpeg: no local-first encode");
        return;
    }
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, true);
    let id = client.new_project("Local first").await;
    let _page = view(&client, &id, "watch");
    until("cloud project created", || {
        world.lock().unwrap().projects.contains_key(&id)
    })
    .await;
    let input = home.path().join("untouched.mp4");
    let made = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x180:rate=60:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2",
            "-c:v",
            "libx264",
            "-threads",
            "2",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(&input)
        .status()
        .unwrap();
    assert!(made.success());
    let bytes = std::fs::read(&input).unwrap();
    let hash = hex_of(&bytes);
    let proxy = format!("edit/proxies/v720/sha256/{hash}.mp4");
    let (release, held) = tokio::sync::oneshot::channel();
    world.lock().unwrap().pause_put = Some((proxy.clone(), held));
    let worker = Arc::clone(&client.app);
    let project = id.clone();
    let path = input.to_string_lossy().into_owned();
    let imported = tokio::task::spawn_blocking(move || {
        edit_server::import::import_paths(&worker, &project, &[path], true, "import")
    })
    .await
    .unwrap()
    .unwrap();
    assert!(imported.errors.is_empty(), "{:?}", imported.errors);
    assert_eq!(imported.added.len(), 1);
    let project = project_of(&client, &id).unwrap();
    assert!(project.local_media);
    let media = &project.media[0];
    assert_ne!(media.path, input.to_string_lossy());
    assert_eq!(imported.by_input.get(&input), Some(&media.id));
    let cloud = media.cloud.as_ref().unwrap();
    let source = format!("edit/originals/sha256/{hash}/source/untouched.mp4");
    assert_eq!(cloud.source, format!("sha256:{hash}"));
    assert_eq!(
        cloud.original,
        format!("edit/originals/sha256/{hash}/untouched.master.mp4")
    );
    assert_eq!(cloud.proxy.as_deref(), Some(proxy.as_str()));
    assert_eq!(
        media.path,
        cloud_media::playback_path(&proxy, client.app.port())
    );
    // The project has the master's shape at once, and reads the recording until there is one.
    assert_eq!(media.fps, 30.);
    let cache = client.app.store.cache_dir();
    let here = |key: &str| {
        cloud_media::local_path(&cache, key)
            .to_string_lossy()
            .into_owned()
    };
    let read = |project: &Project| {
        cloud_media::for_export(&client.app, project).media[0]
            .path
            .clone()
    };
    if cloud.size == 0 {
        assert_eq!(read(&project), here(&source));
    }
    until("the master takes the recording's place", || {
        project_of(&client, &id).is_some_and(|now| {
            now.media[0]
                .cloud
                .as_ref()
                .is_some_and(|cloud| cloud.size > 0)
                && read(&now) == here(&cloud.original)
        })
    })
    .await;
    let landed = project_of(&client, &id).unwrap();
    let master = edit_engine::media::probe(std::path::Path::new(&here(&cloud.original))).unwrap();
    assert_eq!(
        (master.width, master.height, master.fps),
        (media.width, media.height, media.fps)
    );
    assert!(media.duration <= master.duration + 1e-6);
    assert_eq!(
        landed.media[0].cloud.as_ref().unwrap().original,
        cloud.original
    );
    until("sharing waits for the proxy PUT", || {
        let remote = world.lock().unwrap();
        remote.pause_put.is_none()
            && remote
                .calls
                .iter()
                .filter(|(route, value)| route == "mock:head" && value["key"] == proxy)
                .count()
                >= 2
    })
    .await;
    {
        let remote = world.lock().unwrap();
        let row = &remote.projects[&id];
        assert!(!remote.storage[&row.storage].contains(&proxy));
        assert!(!remote.objects.contains_key(&proxy));
    }
    release.send(()).unwrap();
    until("verified originals and preview", || {
        let remote = world.lock().unwrap();
        remote.objects.contains_key(&source)
            && remote.objects.contains_key(&cloud.original)
            && remote.objects.contains_key(&proxy)
            && remote
                .media
                .get(&cloud.source)
                .is_some_and(|m| m["originalReady"] == true)
    })
    .await;
    until("the shared project names the confirmed proxy", || {
        let remote = world.lock().unwrap();
        remote.storage[&remote.projects[&id].storage].contains(&proxy)
    })
    .await;
    // Working copies must not replace the shared proxy of older projects.
    assert!(world.lock().unwrap().media[&cloud.source]["proxyKey"].is_null());
    assert_eq!(world.lock().unwrap().objects[&source], bytes);
    assert_eq!(std::fs::read(input).unwrap(), bytes);
    client.app.cloud_projects.stop();
}

/// How long a camera's file takes to be in the edit and exportable, for comparing two versions of it. `CAMERA` is a
/// recording to bring in, else three minutes of grainy 1080p60 are made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement"]
async fn camera_import_speed() {
    let _turn = SERIAL.lock().await;
    let (base, _world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, true);
    let id = client.new_project("Camera").await;
    let input = std::env::var_os("CAMERA").map_or_else(
        || {
            let out = home.path().join("camera.mp4");
            let made = std::process::Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
                .arg("testsrc2=size=1920x1080:rate=60,noise=alls=8:allf=t")
                .args(["-f", "lavfi", "-i", "sine=frequency=300", "-t", "180"])
                .args(["-c:v", "libx264", "-preset", "ultrafast", "-b:v", "12M"])
                .args(["-maxrate", "12M", "-bufsize", "24M", "-g", "60"])
                .args(["-pix_fmt", "yuv420p", "-c:a", "aac"])
                .arg(&out)
                .status()
                .unwrap();
            assert!(made.success());
            out
        },
        PathBuf::from,
    );
    let size = std::fs::metadata(&input).unwrap().len();
    let (worker, project) = (Arc::clone(&client.app), id.clone());
    let path = input.to_string_lossy().into_owned();
    let began = std::time::Instant::now();
    let imported = tokio::task::spawn_blocking(move || {
        edit_server::import::import_paths(&worker, &project, &[path], true, "import")
    })
    .await
    .unwrap()
    .unwrap();
    let took = began.elapsed().as_secs_f64();
    assert!(imported.errors.is_empty(), "{:?}", imported.errors);
    let project = project_of(&client, &id).unwrap();
    let read = cloud_media::for_export(&client.app, &project).media[0]
        .path
        .clone();
    assert!(std::path::Path::new(&read).is_file(), "{read}");
    println!(
        "camera: {:.0} s of footage, {:.0} MB, in the edit after {took:.2} s",
        project.media[0].duration,
        size as f64 / 1e6
    );
    client.app.cloud_projects.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disk_imports_use_the_first_master_to_land() {
    let _turn = SERIAL.lock().await;
    let Some(ffmpeg) = common::ffmpeg() else {
        return;
    };
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, true);
    for already_landed in [true, false] {
        let id = client.new_project("Shared master").await;
        let _page = view(&client, &id, "watch");
        until("cloud project created", || {
            world.lock().unwrap().projects.contains_key(&id)
        })
        .await;
        let input = grainy(
            home.path(),
            "camera.mp4",
            if already_landed { 2 } else { 3 },
            10,
        );
        let hash = hex_of(&std::fs::read(&input).unwrap());
        let source = format!("sha256:{hash}");
        let master = format!("edit/originals/sha256/{hash}/camera.master.mp4");
        let alternate = home.path().join("winner.mp4");
        assert!(std::process::Command::new(&ffmpeg)
            .args(["-v", "error", "-y", "-i"])
            .arg(&input)
            .args([
                "-c:v",
                "libx265",
                "-preset",
                "ultrafast",
                "-crf",
                "5",
                "-x265-params",
                "pools=2:frame-threads=2:log-level=error",
                "-tag:v",
                "hvc1",
                "-c:a",
                "copy"
            ])
            .arg(&alternate)
            .status()
            .unwrap()
            .success());
        let winner = std::fs::read(alternate).unwrap();
        let (release, paused) = tokio::sync::oneshot::channel();
        {
            let mut remote = world.lock().unwrap();
            if already_landed {
                remote.objects.insert(master.clone(), winner.clone());
            } else {
                remote.pause_put = Some((master.clone(), paused));
            }
        }
        let app = Arc::clone(&client.app);
        let project = id.clone();
        let path = input.to_string_lossy().into_owned();
        let imported = tokio::task::spawn_blocking(move || {
            edit_server::import::import_paths(&app, &project, &[path], true, "import")
        })
        .await
        .unwrap()
        .unwrap();
        assert!(imported.errors.is_empty(), "{:?}", imported.errors);
        let local = cloud_media::local_path(&client.app.store.cache_dir(), &master);
        if already_landed {
            assert_eq!(std::fs::read(&local).unwrap(), winner);
            assert_eq!(
                project_of(&client, &id).unwrap().media[0]
                    .cloud
                    .as_ref()
                    .unwrap()
                    .size,
                winner.len() as u64
            );
        } else {
            until("the local master's first PUT is waiting", || {
                world.lock().unwrap().pause_put.is_none()
            })
            .await;
            assert_ne!(std::fs::read(&local).unwrap(), winner);
            world
                .lock()
                .unwrap()
                .objects
                .insert(master.clone(), winner.clone());
            release.send(()).unwrap();
        }
        until("the registry confirms the winning master size", || {
            world.lock().unwrap().media.get(&source).is_some_and(|row| {
                row["originalReady"] == true && row["size"] == winner.len() as u64
            })
        })
        .await;
        let remote = world.lock().unwrap();
        assert_eq!(remote.objects[&master], winner);
        assert_eq!(std::fs::read(&local).unwrap(), winner);
        assert_eq!(
            project_of(&client, &id).unwrap().media[0]
                .cloud
                .as_ref()
                .unwrap()
                .size,
            winner.len() as u64
        );
        assert_eq!(
            remote
                .calls
                .iter()
                .filter(|(route, body)| route == "mock:objectPut" && body["key"] == master)
                .count(),
            usize::from(!already_landed)
        );
    }
    client.app.cloud_projects.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_video_import_keeps_shared_proxies_and_reuses_the_registered_original() {
    let _turn = SERIAL.lock().await;
    if common::ffmpeg().is_none() {
        return;
    }
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let id = client.new_project("Existing cloud video").await;
    client.app.cloud_projects.adopt(&id);
    change(&client,&id,|project|{
        project.media.push(media(json!({
            "id":"earlier","kind":"video","name":"old.mp4","path":"old.mp4",
            "duration":1,"width":320,"height":240,"fps":30,
            "cloud":{"source":"drive:older","original":"edit/originals/drive/older/old.mp4","size":4064,"proxy":"edit/proxies/drive/older.mp4"}
        })));
    }).await;
    let input = video(home.path(), "new.mp4", 2, 18);
    let bytes = std::fs::read(&input).unwrap();
    let hex = hex_of(&bytes);
    let source = format!("sha256:{hex}");
    let proxy = format!("edit/proxies/sha256/{hex}.mp4");
    let import = |input: std::path::PathBuf| {
        let app = Arc::clone(&client.app);
        let id = id.clone();
        tokio::task::spawn_blocking(move || {
            edit_server::import::import_paths(
                &app,
                &id,
                &[input.to_string_lossy().into_owned()],
                false,
                "import",
            )
        })
    };
    let first = import(input.clone()).await.unwrap().unwrap();
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    let live = project_of(&client, &id).unwrap();
    assert!(!live.local_media);
    let file = live.media(&first.added[0]).unwrap().cloud.as_ref().unwrap();
    assert_eq!(file.proxy.as_deref(), Some(proxy.as_str()));
    until("legacy proxy ready", || {
        world
            .lock()
            .unwrap()
            .media
            .get(&source)
            .is_some_and(|r| r["proxyReady"] == true && r["originalReady"] == true)
    })
    .await;
    assert_eq!(world.lock().unwrap().media[&source]["proxyKey"], proxy);
    let renamed = home.path().join("again.mp4");
    std::fs::copy(&input, &renamed).unwrap();
    let second = import(renamed.clone()).await.unwrap().unwrap();
    assert!(second.errors.is_empty(), "{:?}", second.errors);
    assert_eq!(second.added, first.added);
    assert_eq!(second.by_input[&renamed], first.added[0]);
    assert_eq!(std::fs::read(input).unwrap(), bytes);
    // A corrupt registry response cannot redirect an upload or a preview.
    world.lock().unwrap().media.get_mut(&source).unwrap()["originalKey"] =
        json!("edit/exports/another/movie.mp4");
    let refused = import(renamed).await.unwrap().unwrap();
    assert!(refused.added.is_empty());
    assert!(!refused.errors.is_empty());
    assert!(!world
        .lock()
        .unwrap()
        .objects
        .contains_key("edit/exports/another/movie.mp4"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn interrupted_working_copy_replaces_the_link_before_uploading_and_reuses_remote_bytes() {
    let _turn = SERIAL.lock().await;
    let Some(ffmpeg) = common::ffmpeg() else {
        return;
    };
    let (base, world) = mock().await;
    let home = Home::new();
    let input = home.path().join("before-restart.mp4");
    let made = std::process::Command::new(ffmpeg)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=64x48:r=60:d=2",
            "-c:v",
            "libx264",
            "-threads",
            "2",
        ])
        .arg(&input)
        .status()
        .unwrap();
    assert!(made.success());
    let bytes = std::fs::read(&input).unwrap();
    let hash = hex_of(&bytes);
    let source = format!("sha256:{hash}");
    let original = cloud_media::original_key(&hash, "before-restart.mp4");
    let proxy = format!("edit/proxies/v720/sha256/{hash}.mp4");
    let cache = home.path().join("cache");
    let at = cloud_media::local_path(&cache, &proxy);
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    for remote in [false, true] {
        if remote {
            std::fs::remove_file(&at).unwrap();
        }
        std::fs::hard_link(&input, &at).unwrap();
        let key = {
            let client = open(&home, &base, false);
            let args = json!({
                "working":proxy,"cache":cache,"source":source,"originalKey":original,
                "file":input,"proxy":proxy,"probe":{"duration":2,"fps":60,"width":64,"height":48}
            });
            client.app.jobs.begin(
                "upload",
                "-",
                args.as_object().unwrap().clone(),
                &format!("{source}#working"),
                Some("making it quick to scrub"),
            )
        };
        let client = open(&home, &base, false);
        assert!(client.app.jobs.get(&key).is_some());
        client
            .app
            .jobs
            .resume(cloud_media::resumers(&client.app))
            .await;
        until("working copy replaced its stand-in and settled", || {
            client.app.jobs.list().is_empty() && world.lock().unwrap().objects.contains_key(&proxy)
        })
        .await;
        let here = std::fs::read(&at).unwrap();
        assert_ne!(here, bytes);
        assert_eq!(std::fs::read(&input).unwrap(), bytes);
        assert_eq!(edit_engine::media::probe(&at).unwrap().fps, 30.);
        let remote_state = world.lock().unwrap();
        assert_eq!(remote_state.objects[&proxy], here);
        assert_eq!(
            remote_state.gets.iter().any(|(key, _)| key == &proxy),
            remote
        );
        assert!(!remote_state.media.contains_key(&source));
        client.app.jobs.stop();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_script_plays_a_whole_drive_file_from_the_import_master() {
    let _turn = SERIAL.lock().await;
    if common::ffmpeg().is_none() {
        return;
    }
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let id = client.new_project("Whole Drive recording").await;
    client.app.cloud_projects.adopt(&id);
    let file = "wholeDriveRecording";
    let incoming = grainy(home.path(), "recording.mp4", 3, 12);
    let bytes = std::fs::read(incoming).unwrap();
    let hash = hex_of(&bytes);
    world
        .lock()
        .unwrap()
        .drive
        .insert(file.into(), ("recording.mp4".into(), bytes.clone()));
    change(&client, &id, move |project| {
        project.script = Some(
            serde_json::from_value(json!({
                "blocks": [{
                    "kind":"footage","file":file,"label":"Recording","start":0,"end":3,
                    "url":format!("https://drive.google.com/file/d/{file}/view")
                }]
            }))
            .unwrap(),
        );
    })
    .await;
    edit_server::script_import::register(&client.app);
    edit_server::project_script::start(&client.app, &id, false);
    until("the whole Drive recording is imported and laid out", || {
        !client.app.project_scripts.working(&id)
            && project_of(&client, &id).is_some_and(|p| edit_server::project_script::laid_out(&p))
    })
    .await;
    let project = project_of(&client, &id).unwrap();
    let video = &project.media[0];
    assert_eq!(video.origin.as_deref(), Some("drive:wholeDriveRecording"));
    let cloud = video.cloud.as_ref().unwrap();
    let raw = format!("edit/originals/sha256/{hash}/source/recording.mp4");
    assert_eq!(
        cloud.original,
        format!("edit/originals/sha256/{hash}/recording.master.mp4")
    );
    let working = cloud.proxy.as_deref().unwrap();
    until("the master, kept source and working copy are ready", || {
        let remote = world.lock().unwrap();
        remote.objects.contains_key(&cloud.original)
            && remote.objects.contains_key(&raw)
            && remote.objects.contains_key(working)
    })
    .await;
    let remote = world.lock().unwrap();
    assert_eq!(remote.objects[&raw], bytes);
    assert!(remote.objects[&cloud.original]
        .windows(4)
        .any(|part| part == b"hvc1"));
    assert!(remote.objects[working]
        .windows(4)
        .any(|part| part == b"avc1"));
    assert!(!remote
        .calls
        .iter()
        .any(|(route, value)| route == "jobs/drive" && value["file"] == file));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn script_import_resumes_after_disk_pressure_without_repeating_finished_work() {
    use edit_server::{encoder, jobs::State as JobState, project_script, script_import};

    let _turn = SERIAL.lock().await;
    if common::ffmpeg().is_none() {
        return;
    }
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let id = client.new_project("Room for the working copy").await;
    client.app.cloud_projects.adopt(&id);
    // One that can't stand in for its master, so the import itself encodes.
    let recording = grainy(home.path(), "recording.mkv", 3, 12);
    let audio = home.path().join("audio.wav");
    assert!(std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-f", "lavfi", "-i", "sine=duration=3"])
        .arg(&audio)
        .status()
        .unwrap()
        .success());
    let mut blocks = Vec::new();
    for (file, path) in [("audioRecording", audio), ("videoRecording", recording)] {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        world
            .lock()
            .unwrap()
            .drive
            .insert(file.into(), (name, std::fs::read(path).unwrap()));
        blocks.push(json!({
            "kind":"footage","file":file,"label":file,"start":0,"end":3,
            "url":format!("https://drive.google.com/file/d/{file}/view")
        }));
    }
    change(&client, &id, move |project| {
        project.script = Some(serde_json::from_value(json!({"blocks": blocks})).unwrap());
    })
    .await;
    script_import::register(&client.app);
    // The audio can land, but the video cannot reserve space for its working copy.
    client
        .app
        .cloud_media
        .keep_free
        .store(u64::MAX, std::sync::atomic::Ordering::Relaxed);
    project_script::start(&client.app, &id, false);
    until("the first attempt stops for space", || {
        !client.app.project_scripts.working(&id)
    })
    .await;
    let key = format!("case:{id}");
    let row = client.app.jobs.get(&key).unwrap();
    assert_eq!(row.state, JobState::Waiting, "{row:?}");
    assert!(row.retry_at.is_some());
    assert_eq!(row.args["import"]["waiting_on"], "room");
    assert!(edit_server::remote_actions::waiting_by_itself(&client.app)
        .iter()
        .any(|line| line.contains("1 import waiting for disk space")));
    assert!(row.args["import"]["error"]
        .as_str()
        .unwrap()
        .contains("MB more"));
    let first = project_of(&client, &id).unwrap();
    assert!(first.clips.is_empty());
    assert_eq!(first.media.len(), 1);
    assert_eq!(project_script::missing_files(&first), ["videoRecording"]);

    // Still out of room. A check must not save a new project revision or lose the retry.
    let rev = client.app.store.get(&id).unwrap().rev;
    project_script::start(&client.app, &id, false);
    until("the next check also waits for space", || {
        !client.app.project_scripts.working(&id)
    })
    .await;
    assert_eq!(client.app.store.get(&id).unwrap().rev, rev);
    let row = client.app.jobs.get(&key).unwrap();
    assert_eq!(row.state, JobState::Waiting);
    assert_eq!(row.args["import"]["files"].as_array().unwrap().len(), 1);
    drop(client);

    // Reopen with space, an export ahead of us, and no way to fetch the finished file again.
    world.lock().unwrap().drive.remove("audioRecording");
    let client = open(&home, &base, false);
    let app = &client.app;
    app.cloud_projects.adopt(&id);
    script_import::register(app);
    let status = client.get("/api/projects/status").await.json();
    assert_eq!(status[&id]["importing"]["waiting_on"], "room");
    assert_eq!(status[&id]["importing"]["retry_at"].as_u64(), row.retry_at);
    let export = encoder::export().unwrap();
    let mut events = app.store.events.subscribe();
    app.jobs.resume(script_import::resumers(app)).await;
    assert!(app.jobs.wake_now(&key, "space freed in the test"));
    app.jobs.wake(None).await;
    until("the resumed import waits for the export", || {
        app.jobs
            .get(&key)
            .is_some_and(|job| job.state == JobState::Queued)
    })
    .await;
    let status = client.get("/api/projects/status").await.json();
    let queued = &status[&id]["importing"];
    assert_eq!(queued["state"], "preparing");
    assert_eq!(
        queued["preparing"],
        json!({"current":1,"total":1,"queued":true})
    );
    drop(export);
    until("the resumed script finishes", || {
        !app.project_scripts.working(&id)
    })
    .await;
    assert!(app.jobs.get(&key).is_none(), "{:?}", app.jobs.get(&key));
    let finished = project_of(&client, &id).unwrap();
    assert_eq!(finished.media.len(), 2);
    assert!(finished.media(&first.media[0].id).is_some());
    assert!(project_script::missing_files(&finished).is_empty());
    assert!(project_script::laid_out(&finished));
    let mut saw_encode = false;
    while let Ok(event) = events.try_recv() {
        let event: Value = serde_json::from_str(event.text()).unwrap();
        if event["type"] == "script" && event["id"] == id {
            saw_encode |= event["job"]["preparing"]["percent"].is_number();
        }
    }
    assert!(saw_encode);
    app.jobs.stop();
}

/// #316: a clean asked for on a computer that hadn't kept the footage's original failed for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_clean_brings_the_original_it_needs_down_from_the_cloud() {
    use edit_server::clean::bring_original;
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let app = Arc::clone(&open(&home, &base, false).app);
    let key = "edit/originals/sha256/hash/tape.mp4";
    let bytes = vec![7_u8; 300_000];
    let media: Media = serde_json::from_value(json!({
        "id": "m1", "name": "tape.mp4", "duration": 30, "kind": "video", "path": "cloud:offline",
        "cloud": { "source": "sha256:hash", "original": key, "size": bytes.len() },
    }))
    .unwrap();
    let ask = |stopped: bool| {
        let (app, media) = (Arc::clone(&app), media.clone());
        tokio::task::spawn_blocking(move || {
            let said = StdMutex::new(Vec::new());
            let got = bring_original(&app, &media, &|| stopped, &|why| {
                said.lock().unwrap().push(why.to_owned());
            });
            (got, said.into_inner().unwrap())
        })
    };
    // Not in the cloud either: said, and it can be asked again.
    assert!(ask(false).await.unwrap().0.is_err());
    world
        .lock()
        .unwrap()
        .objects
        .insert(key.into(), bytes.clone());
    let (got, said) = ask(false).await.unwrap();
    assert_eq!(std::fs::read(got.unwrap()).unwrap(), bytes);
    assert_eq!(said, ["fetching tape.mp4's original from the cloud"]);
    // Here now: nothing is fetched, even when it's being stopped.
    let (got, said) = ask(true).await.unwrap();
    assert!(got.is_ok() && said.is_empty());
}

/// A clean whose copy the disk has no room for waits, what's asked meanwhile behind it, and both end by themselves once
/// there is room (#276).
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_clean_out_of_room_waits_and_goes_on_by_itself() {
    use edit_server::{clean, jobs::State as JobState};
    use std::sync::atomic::Ordering;
    let _turn = SERIAL.lock().await;
    if common::ffmpeg().is_none() {
        return;
    }
    let (base, _world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let app = Arc::clone(&client.app);
    let id = client.new_project("Out of room").await;
    app.cloud_projects.adopt(&id);
    let input = video(home.path(), "source.mp4", 3, 13);
    let (worker, project) = (Arc::clone(&app), id.clone());
    let added = tokio::task::spawn_blocking(move || {
        let paths = [input.to_string_lossy().into_owned()];
        edit_server::import::import_paths(&worker, &project, &paths, true, "script")
            .unwrap()
            .added
    })
    .await
    .unwrap();
    let key = format!("clean:{id}");
    let row = || app.jobs.get(&key).unwrap();
    let ask = |bbox: Value| {
        json!({
            "media": added[0], "only": ["boxes"], "method": "smooth", "encoder": "sw-x264",
            "add": [{ "bbox": bbox }],
        })
    };
    let route = format!("/api/projects/{id}/clean/start");
    // The clean itself fits; the cleaned copy's import finds no room.
    app.cloud_media.keep_free.store(u64::MAX, Ordering::Relaxed);
    let first = client
        .post(&route, ask(json!([0.05, 0.55, 0.3, 0.72])))
        .await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text());
    until("the clean waits for room", || {
        row().state != JobState::Running
    })
    .await;
    let waiting = row();
    assert_eq!(waiting.state, JobState::Waiting, "{waiting:?}");
    assert!(waiting.retry_at.is_some(), "{waiting:?}");
    let step = waiting.step.unwrap();
    assert!(
        step.contains("not enough disk space") && step.contains("goes on by itself"),
        "{step}"
    );
    let second = client
        .post(&route, ask(json!([0.6, 0.1, 0.9, 0.3])))
        .await
        .json();
    assert_eq!(second["queued"], true, "{second}");
    assert_eq!(row().state, JobState::Waiting);

    // Tried again with the disk still full, it waits again, and so does the one behind it.
    app.jobs.resume(clean::resumers(&app)).await;
    assert!(app.jobs.wake_now(&key, "tried anyway in the test"));
    app.jobs.wake(None).await;
    until("the clean waits for room again", || {
        let row = row();
        assert_ne!(row.state, JobState::Failed, "{row:?}");
        row.asleep() && row.retry_at > waiting.retry_at && app.cleans.running(&key) == 0
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let again = row();
    assert!(again.asleep(), "{again:?}");
    assert_eq!(again.args["ticket"], first.json()["ticket"], "{again:?}");
    assert_eq!(
        again.args["queue"].as_array().unwrap().len(),
        1,
        "{again:?}"
    );

    app.cloud_media.keep_free.store(0, Ordering::Relaxed);
    assert!(app.jobs.wake_now(&key, "space freed in the test"));
    app.jobs.wake(None).await;
    until("both cleans end", || {
        let row = row();
        assert_ne!(row.state, JobState::Failed, "{row:?}");
        row.state == JobState::Done && row.args["ticket"] == second["ticket"]
    })
    .await;
    let ended = row();
    assert_eq!(
        ended.args["ended"][0]["ticket"],
        first.json()["ticket"],
        "{ended:?}"
    );
    let edit = project_of(&client, &id).unwrap();
    let played = edit
        .media
        .iter()
        .find(|one| one.cleaned_from.as_deref() == Some(added[0].as_str()))
        .unwrap();
    assert!(edit
        .clips
        .iter()
        .any(|clip| clip.media_id() == Some(played.id.as_str())));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn cleaning_a_shared_edit_reuses_its_master_and_original_words() {
    let _turn = SERIAL.lock().await;
    if common::ffmpeg().is_none() {
        return;
    }
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let id = client.new_project("Shared clean").await;
    client.app.cloud_projects.adopt(&id);
    let input = video(home.path(), "source.mp4", 3, 13);
    let app = Arc::clone(&client.app);
    let project = id.clone();
    let added = tokio::task::spawn_blocking(move || {
        edit_server::import::import_paths(
            &app,
            &project,
            &[input.to_string_lossy().into_owned()],
            true,
            "script",
        )
        .unwrap()
        .added
    })
    .await
    .unwrap();
    let original = &added[0];
    let source = project_of(&client, &id)
        .unwrap()
        .media(original)
        .unwrap()
        .clone();
    let before = client.app.media.paths(&source.path).transcript;
    let words = json!({ "words": [{ "text": "saved", "start": 0.0, "end": 0.5 }] }).to_string();
    std::fs::create_dir_all(before.parent().unwrap()).unwrap();
    std::fs::write(&before, &words).unwrap();

    let route = format!("/api/projects/{id}/clean/remove");
    let first = client
        .post(
            &route,
            json!({
                "media": original, "only": ["boxes"], "method":"smooth", "encoder": "sw-x264",
                "add": [{ "bbox": [0.05, 0.55, 0.3, 0.72] }],
            }),
        )
        .await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text());
    let first = first.json()["items"][0].clone();
    assert_eq!(first["clipsUpdated"], 1, "{first}");
    let edited = project_of(&client, &id).unwrap();
    let copy = edited
        .media(first["cleanedMediaId"].as_str().unwrap())
        .unwrap();
    let cloud = copy.cloud.as_ref().unwrap();
    let cache = client.app.store.cache_dir();
    let master = cloud_media::local_path(&cache, &cloud.original);
    assert!(master.is_file());
    assert!(edit_server::media::playback_key(&copy.path).is_some());
    until("the shared clean has a master and a working copy", || {
        let remote = world.lock().unwrap();
        remote.objects.contains_key(&cloud.original)
            && remote.objects.contains_key(cloud.proxy.as_ref().unwrap())
    })
    .await;

    let before_repeat = client.app.store.get(&id).unwrap().rev;
    let again = client
        .post(&route, json!({"media":original, "encoder":"sw-x264"}))
        .await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.text());
    let repeat = again.json()["items"][0].clone();
    assert_eq!(repeat["cleanedMediaId"], copy.id, "{repeat}");
    assert_eq!(repeat["clipsUpdated"], 0);
    assert_eq!(repeat["backend"], "cached");
    assert_eq!(repeat["chunksReused"], first["chunksTotal"]);
    assert_eq!(client.app.store.get(&id).unwrap().rev, before_repeat);
    assert_eq!(project_of(&client, &id).unwrap().clips, edited.clips);
    let saved = client.app.media.paths(&copy.path).transcript;
    assert_eq!(std::fs::read_to_string(saved).unwrap(), words);
    assert_eq!(
        client.app.media.status(&copy.path).transcript,
        edit_server::media::Stage::Ready
    );
    let stage = client
        .app
        .store
        .uploads_dir(&id)
        .join("cleaned")
        .join(&copy.name);
    assert!(
        !stage.exists(),
        "the shared copy still has a second local master"
    );
    let verify = client
        .post(
            &format!("/api/projects/{id}/clean/verify"),
            json!({"media":original}),
        )
        .await;
    assert_eq!(verify.status, StatusCode::OK, "{}", verify.text());
    assert_eq!(verify.json()["items"][0]["cleanedMediaId"], copy.id);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn local_first_builds_a_working_copy_from_the_cleaners_hevc() {
    let _turn = SERIAL.lock().await;
    if common::ffmpeg().is_none() {
        return;
    }
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let id = client.new_project("Cleaned master").await;
    client.app.cloud_projects.adopt(&id);
    let input = video(home.path(), "source.mp4", 3, 13);
    let output = home.path().join("cleaned.mp4");
    let worker = Arc::clone(&client.app);
    let project = id.clone();
    let hash = tokio::task::spawn_blocking(move || {
        let path = input.to_string_lossy().into_owned();
        edit_server::import::import_paths(
            &worker,
            &project,
            std::slice::from_ref(&path),
            false,
            "import",
        )
        .unwrap();
        let original = worker.store.get(&project).unwrap().project.media[0].clone();
        edit_server::clean::clean_file(
            &worker,
            &path,
            &output,
            &serde_json::from_value(json!({"method":"smooth", "device":"cpu"})).unwrap(),
            edit_server::clean::CleanExtra {
                detections: Some(Vec::new()),
                ..Default::default()
            },
            |_, _| {},
        )
        .unwrap();
        edit_server::clean::adopt_cleaned(&worker, &project, &original, &output, &[], &path)
            .unwrap();
        hex_of(&std::fs::read(output).unwrap())
    })
    .await
    .unwrap();
    let project = project_of(&client, &id).unwrap();
    let clean = project
        .media
        .iter()
        .find(|one| one.cleaned_from.is_some())
        .unwrap();
    let cloud = clean.cloud.as_ref().unwrap();
    assert_eq!(
        cloud.original,
        format!("edit/originals/sha256/{hash}/cleaned.mp4")
    );
    let working = format!("edit/proxies/v720/sha256/{hash}.mp4");
    assert_eq!(cloud.proxy.as_deref(), Some(working.as_str()));
    until(
        "the cleaned original and its encoded working copy are uploaded",
        || {
            let remote = world.lock().unwrap();
            remote.objects.contains_key(&cloud.original) && remote.objects.contains_key(&working)
        },
    )
    .await;
    let remote = world.lock().unwrap();
    assert_eq!(hex_of(&remote.objects[&cloud.original]), hash);
    assert!(remote.objects[&cloud.original]
        .windows(4)
        .any(|part| part == b"hvc1"));
    assert!(remote.objects[&working]
        .windows(4)
        .any(|part| part == b"avc1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_drive_copy_uses_the_relay_with_verified_local_fallback() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    for file in ["from-relay", "fallback"] {
        let source = format!("drive:{file}");
        let key = format!("edit/originals/drive/{file}/Footage.mp4");
        let path = home.path().join(file);
        let data = b"same footage";
        std::fs::write(&path, data).unwrap();
        if file == "from-relay" {
            world
                .lock()
                .unwrap()
                .drive
                .insert(file.to_owned(), ("Footage.mp4".into(), data.to_vec()));
        }
        cloud_media::upload_later(
            &client.app,
            cloud_media::Upload {
                file: path.to_string_lossy().into_owned(),
                source: source.clone(),
                size: data.len() as u64,
                duration: 1.,
                original_key: key.clone(),
                upload_original: true,
                proxy: None,
                local: None,
                remove_after: None,
                name: Some("Footage.mp4".into()),
            },
        );
        until("drive recording is ready", || {
            world
                .lock()
                .unwrap()
                .media
                .get(&source)
                .is_some_and(|r| r["originalReady"] == true)
        })
        .await;
        let remote = world.lock().unwrap();
        assert_eq!(remote.objects[&key], data);
        assert_eq!(remote.media[&source]["originalKey"], key);
        assert!(remote
            .calls
            .iter()
            .any(|(route, body)| route == "jobs/status" && body["id"] == file));
        assert_eq!(
            remote
                .calls
                .iter()
                .any(|(route, body)| route == "mock:objectPut" && body["key"] == key),
            file == "fallback"
        );
    }
}

/// Dec 22: an edit's footage was gone from the cloud with nothing saying so, and 17 exports each failed on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_export_fetches_back_footage_the_cloud_lost_and_then_starts() {
    if common::ffmpeg().is_none() {
        return;
    }
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let mut config = home.config();
    config.port = base.rsplit_once(':').unwrap().1.parse().unwrap();
    let app = edit_server::App::open(&config).unwrap();
    let client = with_cloud(
        Client {
            router: edit_server::http::router(Arc::clone(&app)),
            token: app.api_token.clone().unwrap(),
            app,
        },
        &base,
        false,
    );
    let app = Arc::clone(&client.app);
    let id = client.new_project("Lost").await;
    app.cloud_projects.adopt(&id);
    let made = tempfile::tempdir().unwrap();
    let lost = video(made.path(), "lost.mp4", 2, 23);
    world.lock().unwrap().drive.insert(
        "LOSTfile00000001".to_owned(),
        ("lost.mp4".to_owned(), std::fs::read(&lost).unwrap()),
    );
    let (m1, source) = cleared_media(
        &world,
        app.port(),
        "m1",
        &lost,
        Some("drive:LOSTfile00000001".into()),
    );
    world.lock().unwrap().media.get_mut(&source).unwrap()["updatedAt"] =
        json!(now_ms() - 7 * 3_600_000);
    let one = m1.clone();
    change(&client, &id, move |project| {
        project.settings.width = 320;
        project.settings.height = 240;
        project.media.push(one);
        on_timeline(project, &["m1"]);
    })
    .await;
    // Nobody has it open: Edit wouldn't fetch it by itself.
    app.cloud_projects.with(&id, |entry| {
        entry.lock = edit_server::cloud_projects::Lock::Unknown;
        entry.saved.rev = 1;
    });
    assert!(!app.cloud_projects.holds_here(&id));

    let route = format!("/api/projects/{id}/export");
    let output = home.path().join("out.mp4");
    let start = client
        .post(
            &route,
            json!({ "path": output, "options": { "format": "h264" } }),
        )
        .await;
    assert_eq!(start.status, StatusCode::OK, "{}", start.text());
    let began = std::time::Instant::now();
    loop {
        let row = client.get(&route).await.json()["export"].clone();
        assert_ne!(row["state"], "failed", "{row}");
        if row["state"] == "done" {
            break;
        }
        assert!(began.elapsed() < Duration::from_secs(120), "{row}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(edit_engine::media::probe(&output).unwrap().duration > 0.9);
    let original = &m1.cloud.as_ref().unwrap().original;
    assert_eq!(
        world.lock().unwrap().objects[original],
        std::fs::read(&lost).unwrap()
    );
    let left = edit_server::missing_media::state(&app, &id, false).unwrap();
    assert_eq!(left["missing"], json!([]), "{left}");
}

/// A fetch back dropped because the project was closed here is said, never forgotten.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fetch_back_cut_off_by_closing_the_project_is_kept_as_missing() {
    if common::ffmpeg().is_none() {
        return;
    }
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let app = Arc::clone(&client.app);
    let id = client.new_project("Closed").await;
    app.cloud_projects.adopt(&id);
    let made = tempfile::tempdir().unwrap();
    let lost = video(made.path(), "lost.mp4", 1, 23);
    let (m1, source) = cleared_media(
        &world,
        app.port(),
        "m1",
        &lost,
        Some("drive:LOSTfile00000001".into()),
    );
    change(&client, &id, move |project| {
        project.media.push(m1);
        on_timeline(project, &["m1"]);
    })
    .await;
    app.cloud_projects.with(&id, |entry| {
        entry.lock = edit_server::cloud_projects::Lock::Unknown;
        entry.saved.rev = 1;
    });
    let mut args = serde_json::Map::new();
    args.insert("media".into(), json!("m1"));
    args.insert("source".into(), json!(source));
    let part = refetch::heal_key(&id, &source);
    let key = app.jobs.begin(
        refetch::HEAL,
        &id,
        args,
        part.rsplit(':').next().unwrap(),
        Some("fetching again"),
    );
    let job = app.jobs.get(&key).unwrap();
    let resume = Arc::clone(&refetch::resumers(&app)[refetch::HEAL]);
    assert!(resume(job).await.is_err());
    until("its footage said to be missing", || {
        edit_server::missing_media::state(&app, &id, false).unwrap()["missing"][0]["name"]
            == "lost.mp4"
    })
    .await;
    // Put back by another Mac meanwhile: crossed off, though it isn't this one's to fetch.
    let cloud = project_of(&client, &id).unwrap().media[0]
        .cloud
        .clone()
        .unwrap();
    {
        let mut world = world.lock().unwrap();
        let bytes = std::fs::read(&lost).unwrap();
        world.objects.insert(cloud.original, bytes.clone());
        world.objects.insert(cloud.proxy.unwrap(), bytes);
    }
    edit_server::missing_media::try_again(&app, &id, false).await;
    let left = edit_server::missing_media::state(&app, &id, false).unwrap();
    assert_eq!(left["missing"], json!([]), "{left}");
}

/// Dec 21: recordings already in the cloud under another name were tried again every half hour, for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_drive_recording_in_the_cloud_under_another_name_isnt_sent_again() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let data = b"same footage";
    for (file, theirs) in [("renamed", &data[..]), ("replaced", b"another version")] {
        let source = format!("drive:{file}");
        let there = format!("edit/originals/drive/{file}/{file}.mp4");
        let path = home.path().join(file);
        std::fs::write(&path, data).unwrap();
        {
            let mut world = world.lock().unwrap();
            world.objects.insert(there.clone(), theirs.to_vec());
            world.media.insert(
                source.clone(),
                json!({
                    "source": source, "name": file, "originalKey": there, "originalReady": true,
                    "proxyReady": false, "size": theirs.len(), "updatedAt": now_ms(),
                }),
            );
        }
        cloud_media::upload_later(
            &client.app,
            cloud_media::Upload {
                file: path.to_string_lossy().into_owned(),
                source: source.clone(),
                size: data.len() as u64,
                duration: 1.,
                original_key: format!("edit/originals/drive/{file}/Footage.mp4"),
                upload_original: true,
                proxy: None,
                local: None,
                remove_after: None,
                name: Some("Footage.mp4".into()),
            },
        );
        let uploads = || {
            client
                .app
                .jobs
                .list()
                .into_iter()
                .filter(|job| job.kind == "upload")
                .collect::<Vec<_>>()
        };
        until("its upload is over", || uploads().is_empty()).await;
        let world = world.lock().unwrap();
        assert_eq!(world.objects[&there], theirs);
        assert_eq!(world.media[&source]["originalKey"], there);
        assert!(!world
            .calls
            .iter()
            .any(|(route, _)| route == "jobs/drive" || route == "mock:objectPut"));
    }
}

/// Dec 21-23, a dozen reports: every effect stands on the same clear picture until it's rendered, so in a cloud project
/// each one added took over the media of the one before, and its clips showed the last effect added.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn every_effect_of_a_cloud_project_is_its_own_media() {
    use edit_server::effects::look::add;
    let _turn = SERIAL.lock().await;
    let (base, _world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let id = client.new_project("Graphics").await;
    client.app.cloud_projects.adopt(&id);
    let names = ["title", "map", "charges", "flash", "dip"];
    for (at, name) in names.iter().enumerate() {
        let dir = edit_server::effects::folder(&client.app.store, &id, name).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let scene =
            json!({ "width": 320, "height": 180, "fps": 30, "duration": at + 1, "layers": [] });
        std::fs::write(dir.join("scene.json"), scene.to_string()).unwrap();
    }
    // One, then the rest at once, as the agent's batches add them.
    let title = add(&client.app, &id, "title").await.unwrap().0;
    let rest = names[1..].iter().map(|name| add(&client.app, &id, name));
    let mut ids = vec![title];
    for added in futures_util::future::join_all(rest).await {
        ids.push(added.unwrap().0);
    }
    let live = project_of(&client, &id).unwrap();
    assert_eq!(live.media.len(), names.len(), "{ids:?}");
    for (at, name) in names.iter().enumerate() {
        let media = live.media(&ids[at]).unwrap();
        assert_eq!(media.effect.as_deref(), Some(*name));
        assert_eq!(media.name, *name);
        assert_eq!(media.duration, (at + 1) as f64);
        assert!(media.cloud.is_some());
    }

    // Again is the same one, also the same twice at once.
    let twice =
        futures_util::future::join(add(&client.app, &id, "map"), add(&client.app, &id, "map"))
            .await;
    assert_eq!(twice.0.unwrap().0, ids[1]);
    assert_eq!(twice.1.unwrap().0, ids[1]);

    // A project from before the fix: `title`'s media was taken over by `dip`. Adding `title` leaves that one alone.
    let (taken, gone) = (ids[0].clone(), ids[4].clone());
    change(&client, &id, move |project| {
        project.media.retain(|one| one.id != gone);
        let media = project
            .media
            .iter_mut()
            .find(|one| one.id == taken)
            .unwrap();
        media.effect = Some("dip".into());
    })
    .await;
    let again = add(&client.app, &id, "title").await.unwrap().0;
    assert_ne!(again, ids[0]);
    let live = project_of(&client, &id).unwrap();
    assert_eq!(live.media(&ids[0]).unwrap().effect.as_deref(), Some("dip"));
}

#[tokio::test]
async fn sign_out_releases_the_cloud_lock() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, true);
    let id = client.new_project("Signing out").await;
    let _page = view(&client, &id, "sign-out");
    until("the cloud lock is held", || {
        lock_of(&world.lock().unwrap(), &id).is_some() && client.app.cloud_projects.holds_here(&id)
    })
    .await;
    let releases = called(&world, "edit:releaseLock");
    assert_eq!(
        client.post("/api/account/sign-out", json!({})).await.status,
        StatusCode::OK
    );
    assert!(called(&world, "edit:releaseLock") > releases);
}

#[tokio::test]
async fn serving_cloud_stills_restores_an_evicted_local_copy() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base, false);
    let id = client.new_project("Cloud still").await;
    let key = "edit/originals/still.png";
    let path = edit_server::media::cloud_local_path(&client.app.store.cache_dir(), key);
    let bytes = vec![1, 2, 3, 4];
    world
        .lock()
        .unwrap()
        .objects
        .insert(key.into(), bytes.clone());
    let file = path.clone();
    change(&client, &id, move |project| {
        project.media.push(media(json!({
            "id":"still","name":"Still","kind":"image","path":file,
            "duration":1,"cloud":{"source":"test","original":key}
        })));
        // An export brings only the media its clips use.
        project.clips.push(
            serde_json::from_value(json!({
                "id":"c1","track":"v1","type":"video","media":"still","start":0,"duration":30
            }))
            .unwrap(),
        );
    })
    .await;
    assert!(!path.exists());
    let app = Arc::clone(&client.app);
    let mut project = (*app.store.get(&id).unwrap().project).clone();
    project.media[0].path = home
        .path()
        .join("other-mac.png")
        .to_string_lossy()
        .into_owned();
    let export = tokio::task::spawn_blocking(move || cloud_media::for_export(&app, &project))
        .await
        .unwrap();
    assert_eq!(std::path::Path::new(&export.media[0].path), path.as_path());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    std::fs::remove_file(&path).unwrap();
    let answer = client
        .get(&format!("/api/projects/{id}/media/still/proxy"))
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    assert_eq!(answer.bytes, bytes);
    assert_eq!(std::fs::read(path).unwrap(), bytes);
}

#[tokio::test]
async fn home_status_follows_imports_workflow_and_new_exports() {
    let _turn = SERIAL.lock().await;
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Home status").await;
    client.app.project_scripts.set(
        &id,
        json!({
            "state":"downloading","files":[{"state":"downloading","bytes":25,"total":100}]
        }),
    );
    let chat = client.app.store.chat_path(&id);
    std::fs::create_dir_all(chat.parent().unwrap()).unwrap();
    std::fs::write(
        chat,
        json!({"entries":[
            {"id":"tool-1","kind":"tool","tool":"read_skill","text":"name: final-pass"},
            {"id":"user-1","kind":"user","text":"One more change"}
        ]})
        .to_string(),
    )
    .unwrap();
    let first = client.get("/api/projects/status").await.json();
    assert_eq!(first[&id]["importing"]["share"], 0.25);
    assert_eq!(first[&id]["complete"], true);
    assert_eq!(first[&id]["exported_new"], false);

    client.app.project_scripts.set(
        &id,
        json!({
            "state":"failed","error":"not enough disk space to keep the source and its working copy"
        }),
    );
    let failed = client.get("/api/projects/status").await.json();
    assert_eq!(failed[&id]["importing"]["waiting_on"], "room");
    assert!(failed[&id]["importing"]["retry_at"].is_null());

    for (other, reason) in [("done", "passing"), ("failed", "person")] {
        client.app.project_scripts.set(
            &id,
            json!({
                "state":"waiting","retry_at":1234,
                "files":[{"state":"waiting","why":"passing"}, {"state":other}]
            }),
        );
        let status = client.get("/api/projects/status").await.json();
        assert_eq!(status[&id]["importing"]["waiting_on"], reason);
        assert_eq!(status[&id]["importing"]["retry_at"], 1234);
    }

    client
        .app
        .project_scripts
        .set(&id, json!({"state":"done","done_at":123}));
    let output = home.path().join("done.mp4");
    std::fs::write(&output, [1, 2, 3, 4]).unwrap();
    let project = client.app.store.get(&id).unwrap().project;
    let viewed = client.get("/api/exports/list").await.json()["viewed_ms"]
        .as_u64()
        .unwrap();
    let record = serde_json::from_value(json!({
        "path":output,"name":"done.mp4","finished_ms":viewed + 1,"seconds":1,"bytes":4,
        "frames":30,"whole":true,"format":"mp4","timeline":edit_server::exports::timeline_hash(&project)
    })).unwrap();
    client.app.exports.remember(home.path(), &id, record);
    let second = client.get("/api/projects/status").await.json();
    assert_eq!(second[&id]["imported_ms"], 123);
    assert!(second[&id]["importing"].is_null());
    assert_eq!(second[&id]["exported"], true);
    assert_eq!(second[&id]["exported_new"], true);
}
