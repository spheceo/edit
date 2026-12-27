//! Slice 3b on temporary homes: smooth playback (a render served whole, as HLS for a phone, as fragments for the
//! page, cut into the progress bar's frames), frames drawn into a folder, and the export pipeline (the line and its
//! capacity, cancel and retry, marked stretches, a re-export reusing what didn't change, and the files made: listed,
//! opened, downloaded, copied, deleted and counted in Settings → Storage).
//!
//! Renders need FFmpeg and a GPU: without them those tests say so and pass.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use common::{Client, Home};
use edit_engine::chunks::{Manifest, Saved};
use edit_server::playback::{self, Made};
use edit_server::playback_stream;
use serde_json::{json, Value};

const PATIENCE: Duration = Duration::from_secs(180);

// The encoder queue is process-wide. Exports and playback can run together, but they
// have priority over remaking a missing preview. Give that test the encoder to itself
// so its 30-second deadline measures the actual request even on a busy machine.
static ENCODER: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

// ---------------------------------------------------------------- a server on a socket

struct Live {
    server: edit_server::Server,
    http: reqwest::Client,
    base: String,
    token: String,
}

struct Got {
    status: u16,
    headers: reqwest::header::HeaderMap,
    bytes: Vec<u8>,
}

impl Got {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes)
            .unwrap_or_else(|error| panic!("{} not JSON ({error}): {}", self.status, self.text()))
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }

    fn header(&self, name: &str) -> Option<String> {
        self.headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    }
}

impl Live {
    async fn start(home: &Home) -> Self {
        let server = edit_server::serve(home.config()).await.unwrap();
        let token = server.app.api_token.clone().unwrap();
        let base = format!("http://{}", server.addr);
        Self {
            server,
            http: reqwest::Client::new(),
            base,
            token,
        }
    }

    async fn ask(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> Got {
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
        let headers = response.headers().clone();
        let bytes = response.bytes().await.unwrap().to_vec();
        Got {
            status,
            headers,
            bytes,
        }
    }

    async fn get(&self, path: &str) -> Got {
        self.ask(reqwest::Method::GET, path, None).await
    }

    async fn post(&self, path: &str, body: Value) -> Got {
        self.ask(reqwest::Method::POST, path, Some(body)).await
    }

    async fn ok(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> Value {
        let got = self.ask(method, path, body).await;
        assert!(got.status < 400, "{path}: {} {}", got.status, got.text());
        got.json()
    }

    /// A 320×180 project of solids laid end to end on its first track (`(frames, [r, g, b])` each): its id.
    async fn solids(&self, name: &str, solids: &[(i64, [f64; 3])]) -> String {
        let made = self
            .ok(
                reqwest::Method::POST,
                "/api/projects",
                Some(json!({ "name": name, "width": 320, "height": 180 })),
            )
            .await;
        let id = made["project"]["id"].as_str().unwrap().to_owned();
        let track = made["project"]["tracks"][0]["id"].clone();
        let mut at = 0;
        let clips: Vec<Value> = solids
            .iter()
            .enumerate()
            .map(|(n, (frames, [r, g, b]))| {
                let clip = json!({ "id": format!("s{n}"), "track": track, "type": "solid", "fill": [r, g, b, 1.0], "start": at, "duration": frames });
                at += frames;
                clip
            })
            .collect();
        self.patch(&id, json!({ "lists": { "clips": { "put": clips } } }))
            .await;
        id
    }

    async fn patch(&self, id: &str, patch: Value) {
        let rev = self.server.app.store.get(id).unwrap().rev;
        self.ok(
            reqwest::Method::PUT,
            &format!("/api/projects/{id}"),
            Some(json!({ "base_rev": rev, "patch": patch })),
        )
        .await;
    }

    /// Starts an export of `id` into `path` as H.264: its file, or `None` when this machine can't export.
    async fn export(&self, id: &str, path: &Path) -> Option<String> {
        let got = self
            .post(
                &format!("/api/projects/{id}/export"),
                json!({ "path": path, "options": { "format": "h264" } }),
            )
            .await;
        if got.status == 400 && got.text().contains("no GPU") {
            eprintln!("no GPU here: nothing is exported");
            return None;
        }
        assert_eq!(got.status, 200, "{}", got.text());
        Some(got.json()["path"].as_str().unwrap().to_owned())
    }

    /// Project `id`'s export once it has ended.
    async fn ended(&self, id: &str) -> Value {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let now = self
                .ok(
                    reqwest::Method::GET,
                    &format!("/api/projects/{id}/export"),
                    None,
                )
                .await["export"]
                .clone();
            if matches!(now["state"].as_str(), Some("done" | "failed" | "cancelled")) {
                return now;
            }
            assert!(Instant::now() < deadline, "the export didn't end: {now}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Project `id`'s smooth playback once it's ready (or failed).
    async fn smooth(&self, id: &str, rev: u64) -> Value {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let status = self
                .ok(
                    reqwest::Method::GET,
                    &format!("/api/projects/{id}/playback"),
                    None,
                )
                .await;
            let ready = status["state"] == "ready" && status["rev"] == rev;
            if ready || status["state"] == "failed" {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "smooth playback didn't finish: {status}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// The exports a home lists for project `id` (`exports.json`).
fn records(home: &Path, id: &str) -> Vec<Value> {
    let all: Value =
        serde_json::from_slice(&std::fs::read(home.join("exports.json")).unwrap()).unwrap();
    all[id].as_array().cloned().unwrap_or_default()
}

/// The chunk keys of the last whole export of `id`, in order.
fn chunk_keys(cache: &Path, id: &str) -> Vec<String> {
    let folder = edit_server::exports::chunk_folder(cache, id);
    let manifest: Manifest =
        serde_json::from_slice(&std::fs::read(folder.join("manifest-v1.json")).unwrap()).unwrap();
    manifest.chunks.into_iter().map(|chunk| chunk.key).collect()
}

// ---------------------------------------------------------------- a render made by hand

/// A 30 fps H.264 test picture `seconds` long, a keyframe each second.
fn test_picture(path: &Path, seconds: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let status = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("testsrc=size=320x180:rate=30:duration={seconds}"))
        .args(["-c:v", "libx264", "-g", "30", "-pix_fmt", "yuv420p"])
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success());
}

/// Project `id`'s smooth render as playback.rs leaves one: the file, its record, and where its chunks sit in it.
fn rendered_by_hand(
    client: &Client,
    id: &str,
    stamp: &str,
    heard: bool,
    chunks: &[(&str, i64, i64)],
) {
    let app = &client.app;
    let live = app.store.get(id).unwrap();
    let file = playback::file(app, id);
    test_picture(&file, 4);
    let made = Made {
        rev: live.rev,
        hash: playback::picture_hash(&live.project),
        stamp: stamp.to_owned(),
        heard: Some(heard),
        whole: false,
        key: None,
    };
    std::fs::write(
        file.with_extension("json"),
        serde_json::to_vec(&made).unwrap(),
    )
    .unwrap();
    let meta = std::fs::metadata(&file).unwrap();
    let manifest = Manifest {
        version: 1,
        output: file.clone(),
        size: meta.len(),
        modified_ns: meta
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64,
        fps: 30.0,
        chunks: chunks
            .iter()
            .map(|(key, at, frames)| Saved {
                key: (*key).to_owned(),
                at: *at,
                frames: *frames,
            })
            .collect(),
        sound: None,
        whole: None,
    };
    let dir = playback_stream::chunk_dir(&app.store.cache_dir(), id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("manifest-v1.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
}

async fn get_with(
    client: &Client,
    path: &str,
    headers: &[(header::HeaderName, &str)],
) -> common::Answer {
    let mut request = Request::builder()
        .method(Method::GET)
        .uri(path)
        .header(header::HOST, common::HOST)
        .header("x-edit-token", &client.token);
    for (name, value) in headers {
        request = request.header(name, *value);
    }
    client.send(request.body(Body::empty()).unwrap()).await
}

/// A project at 320×180, its id.
async fn small_project(client: &Client, name: &str) -> String {
    let made = client
        .post(
            "/api/projects",
            json!({ "name": name, "width": 320, "height": 180 }),
        )
        .await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.text());
    made.json()["project"]["id"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_render_is_served_whole_as_hls_and_as_fragments() {
    if common::ffmpeg().is_none() {
        eprintln!("no FFmpeg here: nothing is served");
        return;
    }
    let home = Home::new();
    let client = Client::open(&home);
    let id = small_project(&client, "Smooth").await;
    let base = format!("/api/projects/{id}");

    // Nothing rendered yet: nothing to play, and no revision is served.
    let none = client.get(&format!("{base}/playback")).await.json();
    assert_eq!(none["state"], "none");
    assert_eq!(
        client.get(&format!("{base}/playback/file")).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .get(&format!("{base}/playback/live.m3u8?rev=1"))
            .await
            .status,
        StatusCode::GONE
    );

    rendered_by_hand(
        &client,
        &id,
        "s1",
        false,
        &[("aaa", 0, 60), ("bbb", 60, 60)],
    );
    let live = client.app.store.get(&id).unwrap();
    let rev = live.rev;
    let fps = live.project.fps();

    // Ready, at its own address.
    let status = client.get(&format!("{base}/playback")).await.json();
    assert_eq!(status["state"], "ready", "{status}");
    assert_eq!(status["rev"], rev);
    assert_eq!(status["stream"], true);
    let url = status["url"].as_str().unwrap().to_owned();
    assert_eq!(url, format!("{base}/playback/file?v=s1"));
    let whole = client.get(&url).await;
    assert_eq!(whole.status, StatusCode::OK);
    assert_eq!(
        whole.bytes,
        std::fs::read(playback::file(&client.app, &id)).unwrap()
    );
    let part = get_with(&client, &url, &[(header::RANGE, "bytes=0-99")]).await;
    assert_eq!(part.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.bytes.len(), 100);
    // The address before Dec 9 serves it too; a stamp a newer render replaced is gone.
    assert_eq!(
        client
            .get(&format!("{base}/playback.mp4?v=s1"))
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        client
            .get(&format!("{base}/playback/file?v=older"))
            .await
            .status,
        StatusCode::GONE
    );

    // The page's stream: each chunk ready, with its codec.
    let stream = client
        .get(&format!("{base}/playback/stream?rev={rev}"))
        .await
        .json();
    let segments = stream["segments"].as_array().unwrap();
    assert_eq!(segments.len(), 2);
    assert!(segments.iter().all(|one| one["ready"] == true), "{stream}");
    assert!(
        stream["codec"].as_str().unwrap().starts_with("avc1."),
        "{stream}"
    );
    assert_eq!(stream["sound"], "none");

    // A phone's playlist: every chunk, and the end.
    let playlist = client
        .get(&format!("{base}/playback/live.m3u8?rev={rev}"))
        .await;
    assert_eq!(playlist.status, StatusCode::OK);
    assert_eq!(
        playlist.header("content-type"),
        Some("application/vnd.apple.mpegurl")
    );
    assert_eq!(playlist.header("cache-control"), Some("no-store"));
    let seconds = 60.0 / fps;
    assert_eq!(
        playlist.text(),
        format!(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-TARGETDURATION:{}\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-START:TIME-OFFSET=0,PRECISE=YES\n#EXT-X-INDEPENDENT-SEGMENTS\n#EXTINF:{seconds:.6},\nhls/{rev}/aaa.ts\n#EXTINF:{seconds:.6},\nhls/{rev}/bbb.ts\n#EXT-X-ENDLIST\n",
            seconds.ceil() as u64
        )
    );
    // From a frame on: the chunk holding it and those after.
    let later = client
        .get(&format!("{base}/playback/live.m3u8?rev={rev}&from=70"))
        .await
        .text();
    assert!(
        !later.contains("aaa.ts")
            && later.contains("bbb.ts")
            && later.ends_with("#EXT-X-ENDLIST\n"),
        "{later}"
    );
    // A revision not here is gone, and so is no revision at all.
    for stale in [format!("rev={}", rev + 1), String::new()] {
        let gone = client
            .get(&format!("{base}/playback/live.m3u8?{stale}"))
            .await;
        assert_eq!(gone.status, StatusCode::GONE, "{stale}: {}", gone.text());
    }

    // Each chunk as MPEG-TS.
    for key in ["aaa", "bbb"] {
        let chunk = client
            .get(&format!("{base}/playback/hls/{rev}/{key}.ts"))
            .await;
        assert_eq!(chunk.status, StatusCode::OK, "{key}: {}", chunk.text());
        assert_eq!(chunk.header("content-type"), Some("video/mp2t"));
        assert_eq!(
            chunk.bytes.first(),
            Some(&0x47),
            "{key}: not a transport stream"
        );
        assert_eq!(chunk.bytes.len() % 188, 0);
    }
    assert_eq!(
        client
            .get(&format!("{base}/playback/hls/{rev}/zzz.ts"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .get(&format!("{base}/playback/hls/{rev}/a.b.ts"))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    for stale in [format!("{}", rev + 1), "x".to_owned()] {
        assert_eq!(
            client
                .get(&format!("{base}/playback/hls/{stale}/aaa.ts"))
                .await
                .status,
            StatusCode::GONE,
            "{stale}"
        );
    }

    // The page's MediaSource takes a chunk as fragmented MP4, every frame of it.
    let fragment = client.get(&format!("{base}/playback/segment/aaa")).await;
    assert_eq!(fragment.status, StatusCode::OK, "{}", fragment.text());
    assert_eq!(fragment.header("content-type"), Some("video/mp4"));
    assert_eq!(playback_stream::fragment_frames(&fragment.bytes), 60);
    assert_eq!(
        client
            .get(&format!("{base}/playback/segment/zzz"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    // Nothing heard: no sound to give.
    assert_eq!(
        client.get(&format!("{base}/playback/sound")).await.status,
        StatusCode::NOT_FOUND
    );

    // The edit's sections, what's here to play, and warming answer at once.
    let sections = client.get(&format!("{base}/sections")).await.json();
    assert_eq!(sections["rev"], rev);
    assert!(sections["sections"].is_array(), "{sections}");
    let ready = client.get(&format!("{base}/playback/ready")).await.json();
    assert_eq!(ready["keeping"], true);
    assert!(ready["ready"].is_array());
    let warm = client
        .post(
            &format!("{base}/playback/warm"),
            json!({ "frame": 10, "playing": true }),
        )
        .await;
    assert_eq!(warm.json(), json!({ "ok": true }));

    // The chunks' places gone (a render being redone): a chunk isn't made yet, asked again in a second.
    std::fs::remove_file(
        playback_stream::chunk_dir(&client.app.store.cache_dir(), &id).join("manifest-v1.json"),
    )
    .unwrap();
    let not_yet = client
        .get(&format!("{base}/playback/hls/{rev}/aaa.ts"))
        .await;
    assert_eq!(not_yet.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(not_yet.header("retry-after"), Some("1"));
    assert_eq!(not_yet.header("cache-control"), Some("no-store"));
    let open = client
        .get(&format!("{base}/playback/live.m3u8?rev={rev}"))
        .await
        .text();
    assert!(!open.contains(".ts") && !open.contains("ENDLIST"), "{open}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chunk_waits_for_its_sound() {
    if common::ffmpeg().is_none() {
        eprintln!("no FFmpeg here: nothing is served");
        return;
    }
    let home = Home::new();
    let client = Client::open(&home);
    let id = small_project(&client, "Heard").await;
    let base = format!("/api/projects/{id}");
    rendered_by_hand(&client, &id, "h1", true, &[("aaa", 0, 60)]);
    let rev = client.app.store.get(&id).unwrap().rev;
    // Its picture is made, its sound isn't mixed: 503, Retry-After: 1.
    let chunk = client
        .get(&format!("{base}/playback/hls/{rev}/aaa.ts"))
        .await;
    assert_eq!(
        chunk.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        chunk.text()
    );
    assert_eq!(chunk.header("retry-after"), Some("1"));
    assert!(chunk.text().contains("sound"), "{}", chunk.text());
    // Nothing a phone can play yet, and no end.
    let playlist = client
        .get(&format!("{base}/playback/live.m3u8?rev={rev}"))
        .await
        .text();
    assert!(
        !playlist.contains("aaa.ts") && !playlist.contains("ENDLIST"),
        "{playlist}"
    );
    let stream = client
        .get(&format!("{base}/playback/stream?rev={rev}"))
        .await
        .json();
    assert_eq!(stream["sound"], "pending");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_render_is_cut_into_the_progress_bars_frames() {
    if common::ffmpeg().is_none() {
        eprintln!("no FFmpeg here: nothing is cut");
        return;
    }
    let home = Home::new();
    let client = Client::open(&home);
    let id = small_project(&client, "Board").await;
    let base = format!("/api/projects/{id}");
    // No render, no board.
    assert_eq!(
        client.get(&format!("{base}/storyboard?v=b1")).await.status,
        StatusCode::NOT_FOUND
    );
    rendered_by_hand(&client, &id, "b1", false, &[("aaa", 0, 120)]);
    // Another render's stamp has none.
    assert_eq!(
        client.get(&format!("{base}/storyboard?v=b0")).await.status,
        StatusCode::NOT_FOUND
    );
    let deadline = Instant::now() + PATIENCE;
    let board = loop {
        let board = client.get(&format!("{base}/storyboard?v=b1")).await;
        assert_eq!(board.status, StatusCode::OK, "{}", board.text());
        let board = board.json();
        if board["state"] == "ready" {
            break board;
        }
        assert_eq!(board["state"], "making");
        assert!(Instant::now() < deadline, "the board wasn't cut");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(board["stamp"], "b1");
    assert_eq!(board["columns"], 10);
    assert_eq!(board["rows"], 10);
    assert_eq!(board["width"], 192);
    assert_eq!(board["height"], 108);
    let times = board["times"].as_array().unwrap();
    assert!(!times.is_empty(), "{board}");
    let sheet = client.get(&format!("{base}/storyboard/0.jpg?v=b1")).await;
    assert_eq!(sheet.status, StatusCode::OK);
    assert_eq!(sheet.bytes.get(..2), Some(&[0xff, 0xd8][..]), "not a JPEG");
    assert_eq!(
        client
            .get(&format!("{base}/storyboard/9.jpg?v=b1"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .get(&format!("{base}/storyboard/0.jpg?v=b0"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

// ---------------------------------------------------------------- smooth playback rendered

#[tokio::test(flavor = "multi_thread")]
async fn smooth_playback_is_rendered_and_the_one_before_kept_for_its_viewer() {
    if common::ffmpeg().is_none() {
        eprintln!("no FFmpeg here: nothing is rendered");
        return;
    }
    let home = Home::new();
    let _encoder = ENCODER.read().await;
    let live = Live::start(&home).await;
    let id = live.solids("Smooth", &[(60, [1.0, 0.0, 0.0])]).await;
    let base = format!("/api/projects/{id}");
    let first = live.server.app.store.get(&id).unwrap().rev;
    let asked = live
        .post(&format!("{base}/playback"), json!({ "frame": 0 }))
        .await;
    assert_eq!(asked.status, 200, "{}", asked.text());
    let status = live.smooth(&id, first).await;
    if status["state"] == "failed" {
        let error = status["error"].as_str().unwrap_or_default();
        assert!(error.contains("GPU"), "{status}");
        eprintln!("no GPU here: nothing is rendered");
        return;
    }
    let url = status["url"].as_str().unwrap().to_owned();
    let file = live.get(&url).await;
    assert_eq!(file.status, 200);
    assert!(file.bytes.len() > 1000);

    let playlist = live
        .get(&format!("{base}/playback/live.m3u8?rev={first}"))
        .await
        .text();
    assert!(playlist.ends_with("#EXT-X-ENDLIST\n"), "{playlist}");
    let key = playlist
        .lines()
        .find_map(|line| line.strip_prefix(&format!("hls/{first}/")))
        .unwrap()
        .to_owned();
    let chunk = live
        .get(&format!("{base}/playback/hls/{first}/{key}"))
        .await;
    assert_eq!(chunk.status, 200, "{}", chunk.text());
    assert_eq!(chunk.bytes.first(), Some(&0x47));

    // An edit: the new render replaces it, the one before kept for whoever is still on it.
    live.patch(
        &id,
        json!({ "lists": { "clips": { "put": [{ "id": "s0", "track": live.server.app.store.get(&id).unwrap().project.tracks[0].id, "type": "solid", "fill": [0.0, 0.0, 1.0, 1.0], "start": 0, "duration": 60 }] } } }),
    )
    .await;
    let second = live.server.app.store.get(&id).unwrap().rev;
    assert!(second > first);
    live.post(&format!("{base}/playback"), json!({})).await;
    let status = live.smooth(&id, second).await;
    assert_eq!(status["state"], "ready", "{status}");
    assert_ne!(status["url"].as_str().unwrap(), url);
    // The old address is the one kept.
    assert_eq!(live.get(&url).await.status, 200);
    let kept = live
        .get(&format!("{base}/playback/live.m3u8?rev={first}"))
        .await;
    assert_eq!(kept.status, 200, "{}", kept.text());
    assert!(kept.text().contains(".ts"));
    assert_eq!(
        live.get(&format!("{base}/playback/live.m3u8?rev={}", second + 5))
            .await
            .status,
        410
    );
    // Asked again with nothing changed: ready at once.
    let again = live
        .post(&format!("{base}/playback"), json!({}))
        .await
        .json();
    assert_eq!(again["state"], "ready");
    assert_eq!(again["rev"], second);
}

// ---------------------------------------------------------------- frames into a folder

#[tokio::test(flavor = "multi_thread")]
async fn frames_are_drawn_into_a_folder() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = small_project(&client, "Frames").await;
    let base = format!("/api/projects/{id}/frames");
    let dir = home.path().join("drawn");
    // What's asked is checked first: 1 to 48 frame numbers, then a folder (a field missing is the body's shape).
    let many: Vec<i64> = (0..49).collect();
    for (wrong, status) in [
        (json!({ "frames": [], "dir": dir }), StatusCode::BAD_REQUEST),
        (
            json!({ "frames": many, "dir": dir }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "frames": [-1], "dir": dir }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "frames": ["x"], "dir": dir }),
            StatusCode::BAD_REQUEST,
        ),
        (json!({ "frames": [0] }), StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let refused = client.post(&base, wrong.clone()).await;
        assert_eq!(refused.status, status, "{wrong}: {}", refused.text());
    }
    assert_eq!(
        client
            .post(
                "/api/projects/p-none/frames",
                json!({ "frames": [0], "dir": dir })
            )
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let drawn = client
        .post(
            &base,
            json!({ "frames": [0, 12], "dir": dir, "prefix": "a/b" }),
        )
        .await;
    if drawn.status != StatusCode::OK {
        assert!(
            drawn.text().to_lowercase().contains("gpu") || drawn.text().contains("adapter"),
            "{}",
            drawn.text()
        );
        eprintln!("no GPU here: no frames drawn ({})", drawn.text());
        return;
    }
    let files: Vec<PathBuf> = drawn.json()["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|one| PathBuf::from(one.as_str().unwrap()))
        .collect();
    assert_eq!(
        files,
        vec![dir.join("a-bf000000.png"), dir.join("a-bf000012.png")]
    );
    for file in files {
        let bytes = std::fs::read(&file).unwrap();
        assert_eq!(bytes.get(..8), Some(&b"\x89PNG\r\n\x1a\n"[..]));
    }
}

// ---------------------------------------------------------------- what an export is refused

#[tokio::test(flavor = "multi_thread")]
async fn an_export_says_what_holds_it() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = small_project(&client, "Held").await;
    let base = format!("/api/projects/{id}");
    let out = home.path().join("out").join("Held");

    // Nothing yet: no export, nothing to cancel or retry.
    assert_eq!(
        client.get(&format!("{base}/export")).await.json(),
        json!({ "export": null })
    );
    assert_eq!(
        client
            .post(&format!("{base}/export/cancel"), json!({}))
            .await
            .json(),
        json!({ "cancelled": false })
    );
    let retry = client
        .post(&format!("{base}/export/retry"), json!({}))
        .await;
    assert_eq!(retry.status, StatusCode::BAD_REQUEST);
    assert!(
        retry.text().contains("nothing to retry"),
        "{}",
        retry.text()
    );
    assert_eq!(
        client.get(&format!("{base}/exports")).await.json(),
        json!([])
    );

    // Options of the wrong shape, a language Edit doesn't make, one this edit isn't in yet.
    let shape = client
        .post(
            &format!("{base}/export"),
            json!({ "path": out, "options": 3 }),
        )
        .await;
    assert_eq!(
        shape.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        shape.text()
    );
    let unknown = client
        .post(
            &format!("{base}/export"),
            json!({ "path": out, "language": "xx" }),
        )
        .await;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
    let untranslated = client
        .post(
            &format!("{base}/export"),
            json!({ "path": out, "language": "es" }),
        )
        .await;
    // Nothing to make in Spanish here: the export's own checks answer at once (an edit with words to translate is
    // made first, in the background: s6a3).
    assert_eq!(
        untranslated.status,
        StatusCode::BAD_REQUEST,
        "{}",
        untranslated.text()
    );
    assert!(
        untranslated.text().contains("the timeline is empty"),
        "{}",
        untranslated.text()
    );
    assert_eq!(
        client
            .post("/api/projects/p-none/export", json!({ "path": out }))
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    // Footage that didn't come in holds it, by name.
    let live = client.app.store.get(&id).unwrap();
    let track = live.project.tracks[0].id.clone();
    let patch = json!({
        "base_rev": live.rev,
        "patch": { "lists": {
            "media": { "put": [{ "id": "m1", "name": "Bodycam", "path": "/nowhere/bodycam.mp4", "kind": "video", "duration": 10.0, "width": 320, "height": 180 }] },
            "clips": { "put": [{ "id": "c1", "track": track, "type": "video", "media": "m1", "start": 0, "duration": 30 }] },
        } },
    });
    let saved = client.put(&base, patch).await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.text());
    let held = client
        .post(&format!("{base}/export"), json!({ "path": out }))
        .await;
    assert_eq!(held.status, StatusCode::BAD_REQUEST);
    assert!(
        held.text()
            .contains("The export waits: 1 file didn't come in: Bodycam"),
        "{}",
        held.text()
    );
    assert!(!client.app.exports.busy(&id));

    // Marked stretches: a bad mode, and nothing marked.
    let mode = client
        .post(&format!("{base}/export-ranges"), json!({ "mode": "some" }))
        .await;
    assert_eq!(mode.status, StatusCode::BAD_REQUEST);
    let unmarked = client
        .post(&format!("{base}/export-ranges"), json!({ "mode": "each" }))
        .await;
    assert_eq!(unmarked.status, StatusCode::BAD_REQUEST);
    assert!(
        unmarked.text().contains("no parts are marked"),
        "{}",
        unmarked.text()
    );
    assert_eq!(
        client.get(&format!("{base}/export-ranges")).await.json(),
        Value::Null
    );
    assert_eq!(
        client.delete(&format!("{base}/export-ranges")).await.json(),
        json!({ "cancelled": false })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_exports_folder_and_storage_list_only_exports() {
    let home = Home::new();
    let client = Client::open(&home);
    let folder = home.path().join("Exports");
    let before = client.get("/api/exports/folder").await.json();
    assert_eq!(before["chosen"], false);
    // A folder that isn't there is made when the one above it is; one nowhere is refused.
    let chosen = client
        .post("/api/exports/folder", json!({ "path": folder }))
        .await;
    assert_eq!(chosen.status, StatusCode::OK, "{}", chosen.text());
    let chosen = chosen.json();
    assert_eq!(chosen["chosen"], true);
    let real = std::fs::canonicalize(&folder).unwrap();
    assert_eq!(chosen["path"], real.to_string_lossy().as_ref());
    assert_eq!(client.get("/api/exports/folder").await.json(), chosen);
    let nowhere = client
        .post("/api/exports/folder", json!({ "path": "/nowhere/at/all" }))
        .await;
    assert_eq!(nowhere.status, StatusCode::BAD_REQUEST);

    // A video left in it is counted, a note beside it isn't.
    let stray = real.join("Old cut.mp4");
    std::fs::write(&stray, vec![0_u8; 4096]).unwrap();
    std::fs::write(real.join("notes.txt"), b"not an export").unwrap();
    let stored = client.get("/api/storage/exports").await.json();
    let listed: Vec<&Value> = stored["exports"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|one| {
            one["path"]
                .as_str()
                .unwrap()
                .starts_with(real.to_str().unwrap())
        })
        .collect();
    assert_eq!(listed.len(), 1, "{stored}");
    assert_eq!(listed[0]["path"], stray.to_string_lossy().as_ref());
    assert_eq!(listed[0]["bytes"], 4096);
    assert_eq!(listed[0]["project"], Value::Null);
    assert!(stored["free"].as_u64().unwrap() > 0);

    // Deleted from Settings → Storage: only what it lists.
    let deleted = client
        .post(
            "/api/storage/exports/delete",
            json!({ "paths": [stray, real.join("notes.txt"), "/etc/hosts"] }),
        )
        .await
        .json();
    assert_eq!(deleted["files"], 1);
    assert_eq!(deleted["bytes"], 4096);
    assert_eq!(deleted["refused"].as_array().unwrap().len(), 2, "{deleted}");
    assert!(!stray.exists());
    assert!(real.join("notes.txt").exists());
    assert!(Path::new("/etc/hosts").exists());
    let wrong = client
        .post("/api/storage/exports/delete", json!({ "paths": "all" }))
        .await;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST);

    // Home's Exports view: nothing exported, and when it was last looked at.
    let list = client.get("/api/exports/list").await.json();
    assert_eq!(list["exports"], json!([]));
    let first = list["viewed_ms"].as_u64().unwrap();
    assert!(first > 0);
    let viewed = client.post("/api/exports/viewed", json!({})).await.json();
    assert!(viewed["viewed_ms"].as_u64().unwrap() >= first);
    assert_eq!(
        client.get("/api/exports/list").await.json()["viewed_ms"],
        viewed["viewed_ms"]
    );
    // A file that isn't an export of Edit's is never handed out or copied.
    assert_eq!(
        client
            .get("/api/exports/file?path=%2Fetc%2Fhostname")
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client.get("/api/exports/file").await.status,
        StatusCode::BAD_REQUEST
    );
    let copy = client
        .post(
            "/api/exports/copy",
            json!({ "path": "/etc/hostname", "folder": home.path() }),
        )
        .await;
    assert_eq!(copy.status, StatusCode::BAD_REQUEST);
    assert_eq!(client.get("/api/exports/activity").await.json(), json!([]));
}

// ---------------------------------------------------------------- exports rendered

#[tokio::test(flavor = "multi_thread")]
async fn exports_wait_their_turn_and_their_files_are_kept() {
    if common::ffmpeg().is_none() {
        eprintln!("no FFmpeg here: nothing is exported");
        return;
    }
    let home = Home::new();
    let _encoder = ENCODER.read().await;
    let live = Live::start(&home).await;
    let app = &live.server.app;
    app.exports.use_most(Some(1));
    let out = home.path().join("Exports");
    live.ok(
        reqwest::Method::POST,
        "/api/exports/folder",
        Some(json!({ "path": out })),
    )
    .await;
    let out = std::fs::canonicalize(&out).unwrap();
    let long = live.solids("Long", &[(1800, [1.0, 0.0, 0.0])]).await;
    let short = live.solids("Short", &[(30, [0.0, 1.0, 0.0])]).await;

    let Some(long_file) = live.export(&long, &out.join("Long")).await else {
        return;
    };
    assert_eq!(long_file, out.join("Long.mp4").to_string_lossy());
    // The POST returns before the renderer starts and even the first export can be queued for
    // memory on a busy machine. Wait for it to run before putting a second export behind it.
    let deadline = Instant::now() + PATIENCE;
    while app.exports.now(&long).is_none_or(|a| a.state != "running") {
        assert!(
            Instant::now() < deadline,
            "Long never started rendering: {:?}",
            app.exports.now(&long).map(|a| (a.state, a.waiting))
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // The same project twice is refused while the first runs; a second project waits its turn.
    let twice = live
        .post(
            &format!("/api/projects/{long}/export"),
            json!({ "path": out.join("Again") }),
        )
        .await;
    assert_eq!(twice.status, 400);
    assert!(
        twice.text().contains("already has an export running"),
        "{}",
        twice.text()
    );
    let short_file = live.export(&short, &out.join("Short")).await.unwrap();
    let waiting = live
        .ok(
            reqwest::Method::GET,
            &format!("/api/projects/{short}/export"),
            None,
        )
        .await["export"]
        .clone();
    assert_eq!(waiting["state"], "queued", "{waiting}");
    assert!(
        waiting["waiting"]
            .as_str()
            .unwrap()
            .starts_with("#2 behind Long export"),
        "{waiting}"
    );
    // The Exports view: both going, each with its steps, the one waiting with its place in the line.
    let activity = live
        .ok(reqwest::Method::GET, "/api/exports/activity", None)
        .await;
    let rows = activity.as_array().unwrap();
    assert_eq!(rows.len(), 2, "{activity}");
    let row = |id: &str| rows.iter().find(|row| row["id"] == id).unwrap().clone();
    assert_eq!(row(&long)["state"], "running", "{activity}");
    assert!(row(&long)["steps"].is_object(), "{activity}");
    let queued = row(&short);
    assert_eq!(queued["state"], "queued", "{activity}");
    assert_eq!(queued["queue_position"], 2, "{activity}");
    assert_eq!(queued["queue_length"], 2, "{activity}");
    assert!(
        queued["queue_behind"].as_str().unwrap().starts_with("Long"),
        "{activity}"
    );
    // A running export has nothing to retry.
    let retry = live
        .post(&format!("/api/projects/{long}/export/retry"), json!({}))
        .await;
    assert_eq!(retry.status, 400);

    // Taken out of the line, then asked again the way it was started.
    let cancelled = live
        .ok(
            reqwest::Method::POST,
            &format!("/api/projects/{short}/export/cancel"),
            Some(json!({})),
        )
        .await;
    assert_eq!(cancelled, json!({ "cancelled": true }));
    assert_eq!(live.ended(&short).await["state"], "cancelled");
    let again = live
        .ok(
            reqwest::Method::POST,
            &format!("/api/projects/{short}/export/retry"),
            Some(json!({})),
        )
        .await;
    assert_eq!(again["path"], short_file.as_str());

    let long_done = live.ended(&long).await;
    assert_eq!(long_done["state"], "done", "{long_done}");
    let short_done = live.ended(&short).await;
    assert_eq!(short_done["state"], "done", "{short_done}");
    assert!(Path::new(&long_file).is_file() && Path::new(&short_file).is_file());
    // A fresh H.264 export of a minute or more notes this computer's pace with it.
    let long_record = &records(home.path(), &long)[0];
    assert_eq!(long_record["frames"], 1800);
    assert!(
        long_record["fresh_fps"].as_f64().unwrap() > 0.0,
        "{long_record}"
    );
    assert!(edit_server::export_speeds::export_spf(home.path()).is_some());
    // Its clip map, for the agent to read the export back.
    assert!(home.path().join("export-maps").read_dir().unwrap().count() >= 2);

    // Listed with the project, opened inline and downloaded whole.
    let listed = live
        .ok(
            reqwest::Method::GET,
            &format!("/api/projects/{long}/exports"),
            None,
        )
        .await;
    assert_eq!(listed[0]["path"], long_file.as_str(), "{listed}");
    assert_eq!(listed[0]["stale"], false, "{listed}");
    let path = urlencode(&long_file);
    let inline = live
        .get(&format!("/api/projects/{long}/exports/file?path={path}"))
        .await;
    assert_eq!(inline.status, 200);
    assert!(inline
        .header("content-disposition")
        .unwrap()
        .starts_with("inline"));
    assert_eq!(
        inline.bytes.len() as u64,
        std::fs::metadata(&long_file).unwrap().len()
    );
    let other = live
        .get(&format!(
            "/api/projects/{long}/exports/file?path={}",
            urlencode(&short_file)
        ))
        .await;
    assert_eq!(other.status, 404);
    let download = live.get(&format!("/api/exports/file?path={path}")).await;
    assert_eq!(download.status, 200);
    assert_eq!(
        download.header("content-disposition").unwrap(),
        "attachment; filename=\"Long.mp4\""
    );

    // Home's Exports view, newest first.
    let list = live
        .ok(reqwest::Method::GET, "/api/exports/list", None)
        .await;
    let paths: Vec<&str> = list["exports"]
        .as_array()
        .unwrap()
        .iter()
        .map(|one| one["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        vec![short_file.as_str(), long_file.as_str()],
        "{list}"
    );
    assert_eq!(list["exports"][1]["seconds"], 60.0);

    // Copied elsewhere under a free name.
    let copies = home.path().join("copies");
    std::fs::create_dir_all(&copies).unwrap();
    for name in ["Long.mp4", "Long (2).mp4"] {
        let copied = live
            .ok(
                reqwest::Method::POST,
                "/api/exports/copy",
                Some(json!({ "path": long_file, "folder": copies })),
            )
            .await;
        assert_eq!(copied["path"], copies.join(name).to_string_lossy().as_ref());
    }
    let no_folder = live
        .post(
            "/api/exports/copy",
            json!({ "path": long_file, "folder": home.path().join("none") }),
        )
        .await;
    assert_eq!(no_folder.status, 400);

    // Settings → Storage: both, the newest of each project marked; one deleted there leaves the list.
    let stored = live
        .ok(reqwest::Method::GET, "/api/storage/exports", None)
        .await;
    let ours: Vec<&Value> = stored["exports"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|one| one["project"].is_string())
        .collect();
    assert_eq!(ours.len(), 2, "{stored}");
    assert!(ours
        .iter()
        .all(|one| one["newest"] == true && one["busy"] == false));
    assert_eq!(ours[0]["path"], long_file.as_str(), "largest first");
    assert_eq!(ours[0]["projectName"], "Long");
    let deleted = live
        .ok(
            reqwest::Method::POST,
            "/api/storage/exports/delete",
            Some(json!({ "paths": [short_file] })),
        )
        .await;
    assert_eq!(deleted["files"], 1, "{deleted}");
    assert!(!Path::new(&short_file).exists());
    assert_eq!(
        live.ok(
            reqwest::Method::GET,
            &format!("/api/projects/{short}/exports"),
            None
        )
        .await,
        json!([])
    );

    // Deleted from the project's list: the file goes with it.
    let left = live
        .ok(
            reqwest::Method::POST,
            &format!("/api/projects/{long}/exports/delete"),
            Some(json!({ "path": long_file })),
        )
        .await;
    assert_eq!(left, json!([]));
    assert!(!Path::new(&long_file).exists());
    let again = live
        .post(
            &format!("/api/projects/{long}/exports/delete"),
            json!({ "path": long_file }),
        )
        .await;
    assert_eq!(again.status, 400);
    // Nothing left waiting in the jobs table.
    assert_eq!(
        live.ok(reqwest::Method::GET, "/api/host/jobs", None).await["jobs"],
        json!([])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_re_export_reuses_the_chunks_that_did_not_change() {
    if common::ffmpeg().is_none() {
        eprintln!("no FFmpeg here: nothing is exported");
        return;
    }
    let home = Home::new();
    let _encoder = ENCODER.read().await;
    let live = Live::start(&home).await;
    let app = &live.server.app;
    let out = home.path().join("out");
    // A minute and a half: chunks of 30 s, the first red, the rest green.
    let id = live
        .solids("Chunks", &[(900, [1.0, 0.0, 0.0]), (1800, [0.0, 1.0, 0.0])])
        .await;
    let Some(first) = live.export(&id, &out.join("First")).await else {
        return;
    };
    let done = live.ended(&id).await;
    assert_eq!(done["state"], "done", "{done}");
    let cache = app.store.cache_dir();
    let before = chunk_keys(&cache, &id);
    assert_eq!(before.len(), 3, "{before:?}");
    // Nothing kept from before: every frame rendered here, and the pace noted.
    // The export record must already be visible to a client that observed completion.
    let fresh = {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(found) = records(home.path(), &id)
                .into_iter()
                .find(|one| one["path"] == first.as_str())
            {
                break found;
            }
            assert!(Instant::now() < deadline, "first export record not written");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    assert!(fresh["fresh_fps"].as_f64().is_some(), "{fresh}");

    // Only the first 30 s change.
    let track = app.store.get(&id).unwrap().project.tracks[0].id.clone();
    live.patch(
        &id,
        json!({ "lists": { "clips": { "put": [{ "id": "s0", "track": track, "type": "solid", "fill": [0.0, 0.0, 1.0, 1.0], "start": 0, "duration": 900 }] } } }),
    )
    .await;
    // The share made before shows while it runs (the bar starts there): watched until it ends.
    let ended_before = app.exports.now(&id).unwrap().updated_ms;
    let watch = {
        let app = std::sync::Arc::clone(app);
        let id = id.clone();
        tokio::spawn(async move {
            let deadline = Instant::now() + PATIENCE;
            let mut made = 0.0_f64;
            loop {
                if let Some(now) = app
                    .exports
                    .now(&id)
                    .filter(|now| now.updated_ms > ended_before)
                {
                    made = made.max(now.made.unwrap_or(0.0));
                    if matches!(now.state, "done" | "failed" | "cancelled") {
                        return made;
                    }
                }
                assert!(Instant::now() < deadline, "the second export didn't end");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
    };
    let second = live.export(&id, &out.join("Second")).await.unwrap();
    // Wait for the watcher (which ignores the first export's timestamp) before reading the final state.
    let made = watch.await.unwrap();
    let done = live.ended(&id).await;
    assert_eq!(done["state"], "done", "{done}");
    let after = chunk_keys(&cache, &id);
    assert_eq!(after.len(), 3, "{after:?}");
    assert_ne!(after[0], before[0], "the changed chunk is made again");
    assert_eq!(after[1..], before[1..], "the rest are the same chunks");
    // Two thirds of it were copied out of the first export, not rendered again.
    assert!((made - 2.0 / 3.0).abs() < 0.02, "{made}");
    // The export record must already be visible to a client that observed completion.
    let reused = {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(found) = records(home.path(), &id)
                .into_iter()
                .find(|one| one["path"] == second.as_str())
            {
                break found;
            }
            assert!(
                Instant::now() < deadline,
                "second export record not written"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    assert_eq!(reused["frames"], 2700);
    assert!(
        reused.get("fresh_fps").is_none_or(Value::is_null),
        "{reused}"
    );
    assert!(Path::new(&first).is_file() && Path::new(&second).is_file());
    assert_eq!(
        edit_engine::chunks::frames_in(Path::new(&second)).unwrap(),
        2700
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn marked_stretches_export_each_and_joined() {
    if common::ffmpeg().is_none() {
        eprintln!("no FFmpeg here: nothing is exported");
        return;
    }
    let home = Home::new();
    let _encoder = ENCODER.read().await;
    let live = Live::start(&home).await;
    let out = home.path().join("Exports");
    live.ok(
        reqwest::Method::POST,
        "/api/exports/folder",
        Some(json!({ "path": out })),
    )
    .await;
    let out = std::fs::canonicalize(&out).unwrap();
    let id = live.solids("Stretches", &[(90, [1.0, 0.0, 0.0])]).await;
    live.patch(
        &id,
        json!({ "set": { "ranges": [
            { "start": 0, "end": 30, "name": "Open" },
            { "start": 45, "end": 75, "name": "Close" },
        ] } }),
    )
    .await;
    let base = format!("/api/projects/{id}/export-ranges");

    let mut files = Vec::new();
    for mode in ["each", "joined"] {
        let started = live.post(&base, json!({ "mode": mode })).await;
        if started.status == 400 && started.text().contains("no GPU") {
            eprintln!("no GPU here: nothing is exported");
            return;
        }
        assert_eq!(started.status, 200, "{}", started.text());
        let batch = started.json();
        assert_eq!(batch["mode"], mode);
        assert_eq!(batch["total"], 2);
        // One batch at a time.
        let twice = live.post(&base, json!({ "mode": mode })).await;
        assert_eq!(twice.status, 400, "{}", twice.text());
        let deadline = Instant::now() + PATIENCE;
        let batch = loop {
            let batch = live.ok(reqwest::Method::GET, &base, None).await;
            if batch["finished"] == true {
                break batch;
            }
            assert!(
                Instant::now() < deadline,
                "the stretches didn't finish: {batch}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert_eq!(batch["error"], Value::Null, "{batch}");
        assert_eq!(batch["cancelled"], false);
        assert_eq!(batch["done"], 2, "{batch}");
        let outputs: Vec<String> = batch["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|one| one.as_str().unwrap().to_owned())
            .collect();
        assert_eq!(outputs.len(), if mode == "each" { 2 } else { 1 }, "{batch}");
        for output in &outputs {
            assert!(Path::new(output).starts_with(&out), "{output}");
            assert!(Path::new(output).is_file(), "{output}");
        }
        files.push(outputs);
    }
    // Each stretch its own length; joined, the two end to end.
    let each = &files[0];
    for file in each {
        assert_eq!(
            edit_engine::chunks::frames_in(Path::new(file)).unwrap(),
            30,
            "{file}"
        );
    }
    let joined = &files[1][0];
    assert_eq!(
        edit_engine::chunks::frames_in(Path::new(joined)).unwrap(),
        60
    );
    // Every file is listed as the project's, the whole edit never claimed.
    let listed = records(home.path(), &id);
    for file in each.iter().chain(std::iter::once(joined)) {
        let record = listed
            .iter()
            .find(|one| one["path"] == file.as_str())
            .unwrap_or_else(|| panic!("{file} isn't listed: {listed:?}"));
        assert_eq!(record["whole"], false, "{record}");
    }
    // Nothing running: nothing to cancel.
    assert_eq!(
        live.ok(reqwest::Method::DELETE, &base, None).await,
        json!({ "cancelled": false })
    );
}

/// `encodeURIComponent` for a path in a query.
fn urlencode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn writer_cut_uses_cumulative_frames_and_serves_a_private_phone_playlist() {
    if common::ffmpeg().is_none() {
        eprintln!("no FFmpeg here: cannot prepare a writer proxy");
        return;
    }
    let home = Home::new();
    let _encoder = ENCODER.read().await;
    let live = Live::start(&home).await;
    let id = "01234567-1234-1234-1234-123456789abc";
    let data = edit_server::script::data_of(&live.server.app);
    let dir = edit_server::script::store::script_dir(&data, id).unwrap();
    let base = format!("/api/writer/scripts/{id}");
    test_picture(&dir.join("proxy.mp4"), 2);
    let script = json!({"id":id,"revision":7,"clips":[
        {"id":"a","kind":"footage","startMs":0,"endMs":450},
        {"id":"b","kind":"cut-in","startMs":0,"endMs":450},
        {"id":"c","kind":"footage","startMs":1000,"endMs":1500}
    ]});
    std::fs::write(dir.join("script.json"), script.to_string()).unwrap();
    let clock = live
        .ok(reqwest::Method::GET, &format!("{base}/cut"), None)
        .await;
    assert_eq!(clock["frames"], 42);
    assert_eq!(clock["clips"][0]["end_frame"], 14);
    assert_eq!(clock["clips"][1]["end_frame"], 27);
    assert!(clock["clips"][1]["source_start_ms"].is_null());
    assert_eq!(clock["clips"][2]["source_start_ms"].as_f64(), Some(1000.));
    assert_eq!(live.get(&format!("{base}/cut?rev=7")).await.json(), clock);
    assert_eq!(live.get(&format!("{base}/cut?rev=6")).await.status, 410);
    assert_eq!(
        live.get(&format!("{base}/playback/live.m3u8?rev=6"))
            .await
            .status,
        410
    );
    let asked = live
        .ok(
            reqwest::Method::POST,
            &format!("{base}/playback"),
            Some(json!({"frame":10})),
        )
        .await;
    assert_eq!(asked["project_rev"], 7);
    assert!(live.server.app.store.get(id).is_none());
    assert_eq!(
        live.get(&format!("/api/projects/script-{id}/playback"))
            .await
            .status,
        404
    );
    let started = std::time::Instant::now();
    loop {
        let state = live.get(&format!("{base}/playback")).await.json();
        if state["state"] == "failed" {
            assert!(
                state["error"].as_str().unwrap_or_default().contains("GPU"),
                "{state}"
            );
            eprintln!("no GPU here: cannot render the writer playlist");
            return;
        }
        if state["state"] == "ready" {
            let url = state["url"].as_str().unwrap();
            assert!(
                url.starts_with(&format!("{base}/playback/file?v=")),
                "{url}"
            );
            assert_eq!(live.get(url).await.status, 200);
            break;
        }
        assert!(started.elapsed() < PATIENCE, "{state}");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let playlist = live
        .get(&format!("{base}/playback/live.m3u8?rev=7"))
        .await
        .text();
    assert!(playlist.ends_with("#EXT-X-ENDLIST\n"), "{playlist}");
    let chunk = playlist
        .lines()
        .find(|line| line.starts_with("hls/7/"))
        .unwrap();
    assert_eq!(
        live.get(&format!("{base}/playback/{chunk}")).await.status,
        200
    );
    std::fs::remove_file(dir.join("script.json")).unwrap();
    assert_eq!(
        live.get(&format!("{base}/playback/{chunk}")).await.status,
        404
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_cut_preview_waits_refuses_wrong_duration_and_retries_on_request() {
    if common::ffmpeg().is_none() {
        return;
    }
    let home = Home::new();
    let _encoder = ENCODER.write().await;
    let live = Live::start(&home).await;
    let id = "01234567-1234-1234-1234-123456789abc";
    let data = edit_server::script::data_of(&live.server.app);
    let dir = edit_server::script::store::script_dir(&data, id).unwrap();
    let source = dir.join("recording.mp4");
    test_picture(&source, 1);
    let url = format!("/api/writer/scripts/{id}/playback");
    let script = json!({"id":id,"revision":9,"durationMs":2000,"originalPath":source,
        "clips":[{"id":"a","kind":"footage","startMs":0,"endMs":950}]});
    std::fs::write(dir.join("script.json"), script.to_string()).unwrap();
    let first = live.get(&url).await.json();
    assert_eq!(first["state"], "waiting", "{first}");
    assert_eq!(first["note"], "preparing");
    assert_eq!(first["project_rev"], 9);
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while live.get(&url).await.json()["state"] != "failed" {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert!(!dir.join("proxy.mp4").exists());
    test_picture(&source, 2);
    assert_eq!(live.get(&url).await.json()["state"], "failed");
    let asked = live
        .ok(reqwest::Method::POST, &url, Some(json!({"frame":5})))
        .await;
    assert_eq!(asked["state"], "waiting", "{asked}");
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let status = live.get(&url).await.json();
            assert_ne!(status["state"], "failed", "{status}");
            if dir.join("proxy.mp4").exists() && status["note"] != "preparing" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        live.get(&format!("/api/writer/scripts/{id}/cut"))
            .await
            .json()["frames"],
        29
    );
}
