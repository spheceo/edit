//! Slice 3a: media in (imports and streamed uploads, the 100 GiB check), each file's previews and analysis served
//! with ranges, the native window's sources, footage that isn't here, the sound library through a mock relay, stills,
//! the clean routes on FFmpeg-made footage, and smooth slow motion's checks. Tests that need FFmpeg skip without it.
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
use axum::extract::{Path as UrlPath, RawQuery, State};
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use common::{Client, Home, HOST};
use serde_json::{json, Value};

/// What a test waits for at most.
const PATIENCE: Duration = Duration::from_secs(300);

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

/// A test pattern with a tone, `seconds` long, 320×240 at 30 fps (H.264 and AAC).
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

/// A short tone (a sound effect).
fn tone(dir: &Path, name: &str) -> Option<PathBuf> {
    run_ffmpeg(
        &["-f", "lavfi", "-i", "sine=frequency=880:duration=1"],
        &dir.join(name),
    )
}

/// `path` into project `id`, placed on the timeline: the answer.
async fn import(client: &Client, id: &str, path: &Path, place: bool) -> Value {
    let answer = client
        .post(
            &format!("/api/projects/{id}/import"),
            json!({ "paths": [path.to_string_lossy()], "place": place }),
        )
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    answer.json()
}

async fn project(client: &Client, id: &str) -> Value {
    let answer = client.get(&format!("/api/projects/{id}")).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let body = answer.json();
    body.get("project").cloned().unwrap_or(body)
}

/// Asks `path` until `done` holds of its answer.
async fn until(client: &Client, path: &str, done: impl Fn(&Value) -> bool) -> Value {
    let began = Instant::now();
    loop {
        let answer = client.get(path).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
        let value = answer.json();
        if done(&value) {
            return value;
        }
        assert!(
            began.elapsed() < PATIENCE,
            "{path} never got there: {value}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn settled(stage: &Value) -> bool {
    !matches!(stage.as_str(), Some("pending" | "working"))
}

/// A request with the token and these headers.
fn asked(client: &Client, method: Method, path: &str, headers: &[(&str, &str)]) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, HOST)
        .header("x-edit-token", &client.token);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request.body(Body::empty()).unwrap()
}

/// An upload streamed in `pieces`.
fn upload(client: &Client, id: &str, query: &str, pieces: Vec<Vec<u8>>) -> Request<Body> {
    let stream = futures_util::stream::iter(
        pieces
            .into_iter()
            .map(|piece| Ok::<_, std::io::Error>(Bytes::from(piece))),
    );
    Request::builder()
        .method(Method::POST)
        .uri(format!("/api/projects/{id}/upload?{query}"))
        .header(header::HOST, HOST)
        .header("x-edit-token", &client.token)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(Body::from_stream(stream))
        .unwrap()
}

fn chunks(bytes: &[u8], size: usize) -> Vec<Vec<u8>> {
    bytes.chunks(size).map(<[u8]>::to_vec).collect()
}

fn files_in(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

// ── Imports ──

#[tokio::test]
async fn imports_are_checked_before_anything_is_read() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Imports").await;
    let path = format!("/api/projects/{id}/import");

    let missing = client.post(&path, json!({})).await;
    assert_eq!(missing.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        missing.text().ends_with("missing field `paths`"),
        "{}",
        missing.text()
    );

    let wrong = client.post(&path, json!({ "paths": "a.mp4" })).await;
    assert_eq!(wrong.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        wrong
            .text()
            .ends_with("paths: invalid type, expected a sequence of strings"),
        "{}",
        wrong.text()
    );

    let none = client.post(&path, json!({ "paths": [] })).await;
    assert_eq!(none.status, StatusCode::BAD_REQUEST);
    assert_eq!(none.json(), json!({ "error": "no paths" }));

    let not_json = client
        .send(asked(
            &client,
            Method::POST,
            &path,
            &[("content-type", "text/plain")],
        ))
        .await;
    assert_eq!(not_json.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // A file that isn't there is said, and nothing changes.
    let gone = home.path().join("nowhere.mp4");
    let answer = client
        .post(&path, json!({ "paths": [gone.to_string_lossy()] }))
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let body = answer.json();
    assert_eq!(body["added"], json!([]));
    assert_eq!(
        body["errors"],
        json!([format!(
            "{} is not a supported local media file",
            gone.display()
        )])
    );
    assert_eq!(body["project"]["id"], json!(id));
    assert!(body["rev"].is_u64());
}

#[tokio::test]
async fn footage_comes_in_and_its_previews_are_served() {
    let home = Home::new();
    let Some(file) = footage(home.path(), "pattern.mp4", 3) else {
        eprintln!("no FFmpeg with libx264: skipped");
        return;
    };
    let client = Client::open(&home);
    let id = client.new_project("Footage").await;

    let body = import(&client, &id, &file, true).await;
    assert_eq!(body["errors"], json!([]));
    let media_id = body["added"][0].as_str().unwrap().to_owned();
    let media = body["project"]["media"]
        .as_array()
        .unwrap()
        .iter()
        .find(|one| one["id"] == json!(media_id))
        .cloned()
        .unwrap();
    assert_eq!(media["kind"], "video");
    assert_eq!(media["width"], 320);
    assert_eq!(media["height"], 240);
    assert_eq!(media["has_audio"], true);
    // Placed: a clip of it on the timeline.
    let clips = body["project"]["clips"].as_array().unwrap();
    assert!(
        clips.iter().any(|clip| clip["media"] == json!(media_id)),
        "{clips:?}"
    );
    // What was added is noted for the agent.
    let noted = edit_server::uploads::list(&client.app.store.uploads_dir(&id));
    assert_eq!(noted.len(), 1);
    assert_eq!(noted[0].media.as_deref(), Some(media_id.as_str()));

    // Thumbnails, the waveform and the preview are made in the background.
    let status = until(
        &client,
        &format!("/api/projects/{id}/media-status"),
        |value| {
            let row = &value["media"][&media_id];
            ["thumbs", "peaks", "proxy"]
                .iter()
                .all(|stage| settled(&row[*stage]))
                && (row["proxy"] != "ready" || settled(&row["light"]))
        },
    )
    .await;
    let row = &status["media"][&media_id];
    assert_eq!(row["thumbs"], "ready", "{row}");
    assert!(row["thumb_count"].as_u64().unwrap() >= 1, "{row}");
    assert_eq!(row["peaks"], "ready", "{row}");
    assert_eq!(row["proxy"], "ready", "{row}");
    assert_eq!(row["proxy_progress"], 1);
    assert_eq!(row["transcript"], "pending");
    let stamp = row["stamps"]["preview"].as_str().unwrap().to_owned();

    // Reading the project starts any missing work, and answers at once.
    project(&client, &id).await;

    let base = format!("/api/projects/{id}/media/{media_id}");
    // The preview, as the page names it: kept by the browser for good.
    let whole = client.get(&format!("{base}/proxy?v=preview~{stamp}")).await;
    assert_eq!(whole.status, StatusCode::OK);
    assert_eq!(
        whole.header("cache-control"),
        Some("private, max-age=31536000, immutable")
    );
    assert_eq!(whole.header("accept-ranges"), Some("bytes"));
    let size = whole.bytes.len();
    assert!(size > 1000);
    // A stamp that isn't the file's now: checked every time.
    let stale = client.get(&format!("{base}/proxy?v=preview~0-0")).await;
    assert_eq!(stale.header("cache-control"), Some("no-cache"));
    // Ranges.
    let part = client
        .send(asked(
            &client,
            Method::GET,
            &format!("{base}/proxy"),
            &[("range", "bytes=0-99")],
        ))
        .await;
    assert_eq!(part.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.bytes.len(), 100);
    assert_eq!(
        part.header("content-range"),
        Some(format!("bytes 0-99/{size}").as_str())
    );
    assert_eq!(part.bytes, whole.bytes[..100]);
    let past = client
        .send(asked(
            &client,
            Method::GET,
            &format!("{base}/proxy"),
            &[("range", &format!("bytes={}-", size + 10))],
        ))
        .await;
    assert_eq!(past.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        past.header("content-range"),
        Some(format!("bytes */{size}").as_str())
    );
    let head = client
        .send(asked(&client, Method::HEAD, &format!("{base}/proxy"), &[]))
        .await;
    assert_eq!(head.status, StatusCode::OK);
    assert!(head.bytes.is_empty());
    assert_eq!(
        head.header("content-length"),
        Some(size.to_string().as_str())
    );
    if let Some(etag) = whole.header("etag") {
        let again = client
            .send(asked(
                &client,
                Method::GET,
                &format!("{base}/proxy"),
                &[("if-none-match", etag)],
            ))
            .await;
        assert_eq!(again.status, StatusCode::NOT_MODIFIED);
    }
    // The original, as the page asks before a preview exists.
    let original = client.get(&format!("{base}/proxy?v=source")).await;
    assert_eq!(original.status, StatusCode::OK);
    assert_eq!(original.bytes, std::fs::read(&file).unwrap());
    assert_eq!(original.header("cache-control"), Some("no-cache"));

    let audio = client.get(&format!("{base}/audio")).await;
    assert_eq!(audio.status, StatusCode::OK);
    let thumbs = client.get(&format!("{base}/thumbs")).await;
    assert_eq!(thumbs.status, StatusCode::OK);
    assert!(thumbs.bytes.starts_with(&[0xFF, 0xD8]), "a JPEG strip");
    let peaks = client.get(&format!("{base}/peaks")).await;
    assert_eq!(peaks.status, StatusCode::OK);
    assert_eq!(
        peaks.header("content-type"),
        Some("application/octet-stream")
    );
    assert!(!peaks.bytes.is_empty());

    let transcript = client.get(&format!("{base}/transcript")).await;
    assert_eq!(transcript.status, StatusCode::NOT_FOUND);
    assert_eq!(transcript.json(), json!({ "error": "not ready" }));
    let unknown = client.get(&format!("{base}/sideways")).await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(unknown.json(), json!({ "error": "unknown media file" }));
    let nobody = client
        .get(&format!("/api/projects/{id}/media/nobody/proxy"))
        .await;
    assert_eq!(nobody.status, StatusCode::NOT_FOUND);
    assert_eq!(nobody.json(), json!({ "error": "no such media" }));

    // The timeline's pictures, packed: their count, each one's length, then the JPEGs.
    let frames = client.get(&format!("{base}/frames?t=0.5,1.5&h=72")).await;
    assert_eq!(frames.status, StatusCode::OK, "{}", frames.text());
    assert_eq!(
        frames.header("content-type"),
        Some("application/octet-stream")
    );
    let count = u32::from_le_bytes(frames.bytes[..4].try_into().unwrap());
    assert_eq!(count, 2);
    let lengths: Vec<usize> = (0..2)
        .map(|at| {
            u32::from_le_bytes(frames.bytes[4 + at * 4..8 + at * 4].try_into().unwrap()) as usize
        })
        .collect();
    assert_eq!(frames.bytes.len(), 12 + lengths.iter().sum::<usize>());
    if lengths.iter().all(|length| *length > 0) {
        assert_eq!(
            frames.header("cache-control"),
            Some("private, max-age=86400")
        );
        assert_eq!(frames.bytes[12..14], [0xFF, 0xD8]);
    }
    let bad = client.get(&format!("{base}/frames?t=1&h=50")).await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        bad.json(),
        json!({ "error": "t must be up to 32 seconds of the media, and h one of 36, 72, 108 or 144" })
    );

    // The native window's sources: the preview and its sound once made.
    let sources = client
        .get(&format!("/api/projects/{id}/native-sources"))
        .await;
    assert_eq!(sources.status, StatusCode::OK);
    let sources = sources.json();
    let paths = client.app.media.paths(media["path"].as_str().unwrap());
    assert_eq!(
        sources["cache"],
        json!(client.app.store.cache_dir().to_string_lossy())
    );
    assert_eq!(
        sources["sources"][&media_id],
        json!(paths.proxy.to_string_lossy())
    );
    assert_eq!(
        sources["sounds"][&media_id],
        json!(paths.audio.to_string_lossy())
    );
    assert_eq!(
        sources["of"][&media_id],
        json!(format!("video:{}", media["path"].as_str().unwrap()))
    );
    assert_eq!(sources["excerpts"], json!({}));
    assert_eq!(sources["coming"], false);

    // All of it is here: the project plays from the start.
    let ready = client
        .get(&format!("/api/projects/{id}/footage/ready"))
        .await;
    assert_eq!(ready.status, StatusCode::OK);
    let ready = ready.json();
    assert_eq!(ready["ready"], true);
    assert_eq!(ready["done"], true);
    assert_eq!(ready["steps"], json!([]));
    assert!(ready["length_s"].as_f64().unwrap() > 2.5, "{ready}");

    let none = client.get("/api/projects/nope/media-status").await;
    assert_eq!(none.status, StatusCode::NOT_FOUND);
    let none = client.get("/api/projects/nope/native-sources").await;
    assert_eq!(none.status, StatusCode::NOT_FOUND);
}

// ── Uploads ──

#[tokio::test]
async fn uploads_stream_to_disk_and_are_checked() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Uploads").await;
    let dir = client.app.store.uploads_dir(&id);

    // Past the JSON body limit, streamed in pieces: kept as one of the project's files.
    let text: Vec<u8> = b"notes from the shoot\n".repeat(600_000);
    assert!(text.len() > 3 * edit_server::http::body::BODY_LIMIT);
    let answer = client
        .send(upload(
            &client,
            &id,
            &format!("name=notes.txt&size={}", text.len()),
            chunks(&text, 256 * 1024),
        ))
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let body = answer.json();
    assert_eq!(body["added"], json!([]));
    assert_eq!(body["file"], "notes.txt");
    assert_eq!(body["project"]["id"], json!(id));
    assert_eq!(std::fs::read(dir.join("files/notes.txt")).unwrap(), text);
    // The same name again is numbered as Bun numbers it.
    let again = client
        .send(upload(
            &client,
            &id,
            "name=notes.txt",
            vec![b"second".to_vec()],
        ))
        .await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.text());
    assert_eq!(
        std::fs::read(dir.join("files/notes 2.txt")).unwrap(),
        b"second"
    );
    let noted = edit_server::uploads::list(&dir);
    assert_eq!(noted.len(), 2);
    assert!(noted
        .iter()
        .all(|one| one.media.is_none() && one.file.is_some()));

    // The 100 GiB check, before a byte is read.
    let limit = edit_server::uploads::LIMIT;
    assert_eq!(limit, 107_374_182_400);
    for size in ["0", "107374182401"] {
        let refused = client
            .send(upload(
                &client,
                &id,
                &format!("name=big.mp4&size={size}"),
                vec![],
            ))
            .await;
        assert_eq!(refused.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(
            refused.json(),
            json!({ "error": "upload must be between 1 and 107374182400 bytes" })
        );
    }
    let hidden = client
        .send(upload(&client, &id, "name=.hidden", vec![b"x".to_vec()]))
        .await;
    assert_eq!(hidden.status, StatusCode::BAD_REQUEST);
    assert_eq!(hidden.json(), json!({ "error": "invalid file name" }));
    let nameless = client
        .send(upload(&client, &id, "size=3", vec![b"abc".to_vec()]))
        .await;
    assert_eq!(nameless.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        nameless.text(),
        "Failed to deserialize query string: missing field `name`"
    );
    let bad_size = client
        .send(upload(
            &client,
            &id,
            "name=a.txt&size=lots",
            vec![b"abc".to_vec()],
        ))
        .await;
    assert_eq!(bad_size.status, StatusCode::BAD_REQUEST);
    assert!(bad_size
        .text()
        .starts_with("Failed to deserialize query string"));

    // Fewer bytes than announced: refused, and nothing is left behind.
    let before = files_in(&dir);
    let short = client
        .send(upload(
            &client,
            &id,
            "name=short.txt&size=10",
            vec![b"abc".to_vec()],
        ))
        .await;
    assert_eq!(short.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        short.json(),
        json!({ "error": "upload of short.txt failed: received 3 of 10 bytes" })
    );
    let long = client
        .send(upload(
            &client,
            &id,
            "name=long.txt&size=2",
            vec![b"abc".to_vec()],
        ))
        .await;
    assert_eq!(long.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        long.json(),
        json!({ "error": "upload of long.txt failed: upload exceeds its size limit" })
    );
    assert_eq!(files_in(&dir), before);

    let nowhere = client
        .send(upload(&client, "nope", "name=a.txt", vec![b"abc".to_vec()]))
        .await;
    assert_eq!(nowhere.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn uploaded_media_is_imported_and_other_kinds_converted() {
    let home = Home::new();
    let Some(file) = footage(home.path(), "clip.mp4", 2) else {
        eprintln!("no FFmpeg with libx264: skipped");
        return;
    };
    let client = Client::open(&home);
    let id = client.new_project("Uploaded media").await;
    let dir = client.app.store.uploads_dir(&id);

    let bytes = std::fs::read(&file).unwrap();
    let answer = client
        .send(upload(
            &client,
            &id,
            &format!("name=clip.mp4&size={}", bytes.len()),
            chunks(&bytes, 8 * 1024),
        ))
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let body = answer.json();
    let media_id = body["added"][0].as_str().unwrap().to_owned();
    assert!(body.get("file").is_none());
    let media = body["project"]["media"]
        .as_array()
        .unwrap()
        .iter()
        .find(|one| one["id"] == json!(media_id))
        .cloned()
        .unwrap();
    assert_eq!(
        media["path"],
        json!(std::fs::canonicalize(dir.join("clip.mp4"))
            .unwrap()
            .to_string_lossy())
    );
    assert_eq!(std::fs::read(dir.join("clip.mp4")).unwrap(), bytes);
    assert!(!dir.join("clip.mp4.uploading").exists());
    // Not placed: an upload only adds to the media.
    assert!(body["project"]["clips"]
        .as_array()
        .unwrap()
        .iter()
        .all(|clip| clip["media"] != json!(media_id)));

    // A kind Edit doesn't play as it is (FLV) becomes an MP4 beside the media; the dropped file isn't kept.
    let Some(flv) = run_ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=160x120:rate=25:duration=1",
            "-f",
            "flv",
        ],
        &home.path().join("old.flv"),
    ) else {
        return;
    };
    let bytes = std::fs::read(&flv).unwrap();
    let answer = client
        .send(upload(
            &client,
            &id,
            &format!("name=old.flv&size={}", bytes.len()),
            vec![bytes],
        ))
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let body = answer.json();
    let converted = body["added"][0].as_str().unwrap().to_owned();
    let media = body["project"]["media"]
        .as_array()
        .unwrap()
        .iter()
        .find(|one| one["id"] == json!(converted))
        .cloned()
        .unwrap();
    assert!(media["path"].as_str().unwrap().ends_with(".mp4"), "{media}");
    assert_eq!(media["kind"], "video");
    assert!(!dir.join("old.flv").exists());
    let noted = edit_server::uploads::list(&dir);
    let last = noted.last().unwrap();
    assert_eq!(last.name, "old.flv");
    assert_eq!(last.from.as_deref(), Some("flv"));
    assert_eq!(last.media.as_deref(), Some(converted.as_str()));
}

// ── Footage that isn't here ──

#[tokio::test]
async fn footage_gone_from_this_machine_is_said_and_can_be_gone_without() {
    let home = Home::new();
    let Some(file) = footage(home.path(), "lost.mp4", 1) else {
        eprintln!("no FFmpeg with libx264: skipped");
        return;
    };
    let client = Client::open(&home);
    let id = client.new_project("Missing").await;
    let body = import(&client, &id, &file, true).await;
    let media_id = body["added"][0].as_str().unwrap().to_owned();
    let path = format!("/api/projects/{id}/missing");

    let here = client.get(&path).await;
    assert_eq!(here.status, StatusCode::OK);
    assert_eq!(here.json(), json!({ "used": 1, "missing": [] }));

    let real = std::fs::canonicalize(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    let gone = client.get(&path).await.json();
    assert_eq!(gone["used"], 1);
    assert_eq!(
        gone["missing"],
        json!([{
            "id": media_id,
            "name": "lost.mp4",
            "path": real.to_string_lossy(),
            "asked": true,
        }])
    );
    let retried = client.post(&format!("{path}/retry"), json!({})).await;
    assert_eq!(retried.status, StatusCode::OK);
    assert_eq!(retried.json()["missing"][0]["id"], json!(media_id));

    let without = client
        .post(&format!("{path}/{media_id}/without"), json!({}))
        .await;
    assert_eq!(without.status, StatusCode::OK, "{}", without.text());
    assert_eq!(without.json(), json!({ "used": 1, "missing": [] }));
    assert_eq!(
        edit_server::missing_media::waived(home.path(), &id),
        vec![media_id.clone()]
    );

    let no_media = client
        .post(&format!("{path}/nothing/without"), json!({}))
        .await;
    assert_eq!(no_media.status, StatusCode::NOT_FOUND);
    assert_eq!(
        no_media.json(),
        json!({ "error": "That file isn't in this project." })
    );
    for answer in [
        client.get("/api/projects/nope/missing").await,
        client
            .post("/api/projects/nope/missing/retry", json!({}))
            .await,
        client
            .post("/api/projects/nope/missing/x/without", json!({}))
            .await,
    ] {
        assert_eq!(answer.status, StatusCode::NOT_FOUND);
        assert_eq!(answer.json(), json!({ "error": "no such project" }));
    }
}

// ── Stills ──

#[tokio::test]
async fn stills_are_grabbed_and_named_for_where_they_are_from() {
    let home = Home::new();
    let Some(file) = footage(home.path(), "scene.mp4", 2) else {
        eprintln!("no FFmpeg with libx264: skipped");
        return;
    };
    let client = Client::open(&home);
    let id = client.new_project("Stills").await;
    let body = import(&client, &id, &file, false).await;
    let media_id = body["added"][0].as_str().unwrap().to_owned();
    let app = Arc::clone(&client.app);
    let (project_id, from) = (id.clone(), media_id.clone());
    let (whole, cropped) = tokio::task::spawn_blocking(move || {
        let live = app.store.get(&project_id).unwrap();
        let media = live.project.media(&from).unwrap().clone();
        let whole =
            edit_server::stills::grab_still(&app, &project_id, &media, 1.0, "Door", None, "agent")
                .unwrap();
        let crop = edit_server::stills::Crop {
            x: 10,
            y: 20,
            width: 100,
            height: 50,
        };
        let cropped = edit_server::stills::grab_still(
            &app,
            &project_id,
            &media,
            1.125,
            "Door",
            Some(crop),
            "agent",
        )
        .unwrap();
        (whole, cropped)
    })
    .await
    .unwrap();
    let live = client.app.store.get(&id).unwrap();
    let whole = live.project.media(&whole).unwrap();
    assert_eq!(whole.name, format!("Door 1.00s from {media_id}.png"));
    assert_eq!(whole.kind, edit_core::MediaKind::Image);
    assert_eq!((whole.width, whole.height), (320, 240));
    let source = edit_server::stills::still_source(&whole.name).unwrap();
    assert_eq!(source.label, "Door");
    assert_eq!(source.time, 1.0);
    assert_eq!(source.crop, None);
    assert_eq!(source.from.as_deref(), Some(media_id.as_str()));
    assert!(edit_server::stills::is_grabbed(&whole.path));

    let cropped = live.project.media(&cropped).unwrap();
    // toFixed: a half rounds away from zero.
    assert_eq!(
        cropped.name,
        format!("Door 1.13s 10-20-100x50 from {media_id}.png")
    );
    assert_eq!((cropped.width, cropped.height), (100, 50));
    let source = edit_server::stills::still_source(&cropped.name).unwrap();
    assert_eq!(
        source.crop,
        Some(edit_server::stills::Crop {
            x: 10,
            y: 20,
            width: 100,
            height: 50
        })
    );
    // Only the cropped one is kept for it.
    assert!(!client
        .app
        .store
        .uploads_dir(&id)
        .join(format!("Door 1.13s from {media_id}.png"))
        .exists());
    assert!(!edit_server::stills::is_grabbed("/footage/Door.png"));
}

// ── The sound library, through a mock relay ──

#[derive(Default)]
struct Drive {
    tone: Vec<u8>,
    /// Every path the relay was asked for, and whether it carried the sign-in.
    asked: Vec<(String, bool)>,
}

type SharedDrive = Arc<StdMutex<Drive>>;

const ROOT: &str = "1GngDWLQUNOYEnI068QsEkoAfHPAuZAyM";

fn decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' && at + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(&text[at + 1..at + 3], 16) {
                out.push(byte);
                at += 3;
                continue;
            }
        }
        out.push(if bytes[at] == b'+' { b' ' } else { bytes[at] });
        at += 1;
    }
    String::from_utf8(out).unwrap()
}

fn folder_listing(folder: &str) -> Value {
    let folder_of = |id: &str, name: &str| json!({ "id": id, "name": name, "mimeType": "application/vnd.google-apps.folder" });
    match folder {
        ROOT => json!({ "files": [
            folder_of("f-music", "Music"),
            folder_of("f-sfx", "Sound effects"),
            { "id": "guide", "name": "How to use the library", "mimeType": "application/vnd.google-apps.document" },
            { "id": "index", "name": "index.txt", "mimeType": "text/plain", "size": "120" },
        ]}),
        "f-music" => json!({ "files": [folder_of("f-dark", "Dark")] }),
        "f-dark" => json!({ "files": [
            { "id": "s1", "name": "Drone - Epidemic Sound.mp3", "mimeType": "audio/mpeg", "size": "2048", "md5Checksum": "aaaabbbbccccdddd" },
        ]}),
        // Two pages, as Drive pages a long folder.
        "f-sfx" => json!({ "files": [folder_of("f-hits", "Hits")], "nextPageToken": "more" }),
        "f-sfx#more" => json!({ "files": [
            { "id": "pdf", "name": "licence.pdf", "mimeType": "application/pdf", "size": "10" },
        ]}),
        "f-hits" => json!({ "files": [
            { "id": "s2", "name": "Boom.wav", "mimeType": "audio/wav", "size": "4096", "md5Checksum": "1111222233334444" },
        ]}),
        _ => json!({ "files": [] }),
    }
}

async fn google(
    State(drive): State<SharedDrive>,
    UrlPath(rest): UrlPath<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let signed = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        == Some("Bearer drive-test");
    let rest = rest.trim_start_matches('/').to_owned();
    drive.lock().unwrap().asked.push((rest.clone(), signed));
    if !signed {
        return (StatusCode::UNAUTHORIZED, "no sign-in").into_response();
    }
    let query = decoded(&query.unwrap_or_default());
    let Some(file) = rest.strip_prefix("www.googleapis.com/drive/v3/files") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match file {
        "" => {
            let folder = query
                .split('\'')
                .nth(1)
                .unwrap_or_default()
                .to_owned();
            let page = query
                .split('&')
                .find_map(|pair| pair.strip_prefix("pageToken="))
                .map(|page| format!("#{page}"))
                .unwrap_or_default();
            axum::Json(folder_listing(&format!("{folder}{page}"))).into_response()
        }
        "/guide/export" => "\u{feff}Use drones under tension.\n".into_response(),
        "/index" => "[1]\nBoom.wav\nSource note: Boom 1, very loud: Epidemic Sound\nDrive file: https://drive.google.com/file/d/s2/view\n\n[2]\nDrone - Epidemic Sound.mp3\n".into_response(),
        "/s2" => drive.lock().unwrap().tone.clone().into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn relay() -> (String, SharedDrive) {
    let drive: SharedDrive = Arc::default();
    let router = Router::new()
        .route("/v1/google/{*rest}", get(google))
        .with_state(Arc::clone(&drive));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (base, drive)
}

#[tokio::test]
async fn the_sound_library_is_listed_and_a_sound_brought_in() {
    let home = Home::new();
    let client = Client::open(&home);
    let (base, drive) = relay().await;
    let app = &client.app;
    app.accounts.configure(|settings| {
        settings.url = base.clone();
        settings.relay_token = None;
        settings.open_browser = false;
        settings.desktop_notices = false;
    });
    app.accounts
        .set_timing(|timing| timing.token_wait = Duration::from_millis(20));
    app.relay.set_url(&base);
    app.relay.set_unchecked_wait(Duration::from_millis(0));

    // Signed out: the library can't be read.
    let out = client.get("/api/library").await;
    assert_eq!(out.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        out.json(),
        json!({ "error": "The sound library and Google Drive need you signed in to Edit." })
    );
    let bad = client.get("/api/library?refresh=maybe").await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        bad.text(),
        "Failed to deserialize query string: refresh: provided string was not `true` or `false`"
    );

    app.accounts
        .configure(|settings| settings.relay_token = Some("drive-test".to_owned()));
    let listed = client.get("/api/library").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.text());
    assert_eq!(
        listed.json(),
        json!({
            "sounds": [
                { "id": "s1", "name": "Drone", "kind": "music", "category": "Dark", "bytes": 2048 },
                { "id": "s2", "name": "Boom", "kind": "sfx", "category": "Hits", "note": "very loud", "bytes": 4096 },
            ],
            "guide": "Use drones under tension.",
        })
    );
    assert!(drive
        .lock()
        .unwrap()
        .asked
        .iter()
        .all(|(_, signed)| *signed));
    // Read once: the second answer comes from memory.
    let asked = drive.lock().unwrap().asked.len();
    let again = client.get("/api/library").await;
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(drive.lock().unwrap().asked.len(), asked);
    let fresh = client.get("/api/library?refresh=true").await;
    assert_eq!(fresh.status, StatusCode::OK);
    assert!(drive.lock().unwrap().asked.len() > asked);

    let id = client.new_project("Sounds").await;
    let path = format!("/api/projects/{id}/library");
    let wrong = client.post(&path, json!(["s2"])).await;
    assert_eq!(wrong.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        wrong
            .text()
            .ends_with("invalid type: sequence, expected struct LibraryImportBody"),
        "{}",
        wrong.text()
    );
    let missing = client.post(&path, json!({ "sound": "s2" })).await;
    assert_eq!(missing.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        missing.text().ends_with("missing field `origin`"),
        "{}",
        missing.text()
    );
    let unknown = client
        .post(&path, json!({ "sound": "zzz", "origin": "user" }))
        .await;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        unknown.json(),
        json!({ "error": "no sound zzz in the library; list_library shows what's there" })
    );

    let Some(tone) = tone(home.path(), "tone.wav") else {
        eprintln!("no FFmpeg: the download is skipped");
        return;
    };
    drive.lock().unwrap().tone = std::fs::read(tone).unwrap();
    let brought = client
        .post(&path, json!({ "sound": "s2", "origin": "user" }))
        .await;
    assert_eq!(brought.status, StatusCode::OK, "{}", brought.text());
    let body = brought.json();
    let keys: Vec<&String> = body.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["media", "project", "rev"]);
    let media_id = body["media"].as_str().unwrap();
    let media = body["project"]["media"]
        .as_array()
        .unwrap()
        .iter()
        .find(|one| one["id"] == json!(media_id))
        .cloned()
        .unwrap();
    assert_eq!(media["library"], "sfx");
    assert_eq!(media["kind"], "audio");
    let kept = home.path().join("library/sfx/111122223333/Boom.wav");
    assert!(kept.is_file());
    let kept = std::fs::canonicalize(kept).unwrap();
    assert_eq!(media["path"], json!(kept.to_string_lossy()));
    // A short sound effect is marked on its hit.
    let markers = media["markers"].as_array().unwrap();
    assert!(
        markers.iter().any(|marker| marker["name"] == "hit"),
        "{markers:?}"
    );
    assert_eq!(
        client
            .app
            .library
            .category_of(&kept.to_string_lossy())
            .as_deref(),
        Some("Hits")
    );
}

// ── Clean ──

#[tokio::test]
async fn clean_routes_refuse_what_they_cannot_do() {
    let home = Home::new();
    let client = Client::open(&home);
    for route in ["start", "detect", "remove"] {
        let answer = client
            .post(&format!("/api/projects/nope/clean/{route}"), json!({}))
            .await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{route}");
        assert_eq!(answer.json(), json!({ "error": "no such project" }));
    }
    let id = client.new_project("Nothing to clean").await;
    let status = client
        .get(&format!("/api/projects/{id}/clean/status"))
        .await;
    assert_eq!(status.status, StatusCode::NOT_FOUND);
    assert_eq!(
        status.json(),
        json!({ "error": "clean job no longer available" })
    );
    // No footage on the timeline: nothing to start.
    let started = client
        .post(&format!("/api/projects/{id}/clean/start"), json!({}))
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.text());
    assert_eq!(
        started.json(),
        json!({ "key": format!("clean:{id}"), "items": [] })
    );
    let removed = client
        .post(&format!("/api/projects/{id}/clean/remove"), json!({}))
        .await;
    assert_eq!(removed.status, StatusCode::OK);
    assert_eq!(removed.json(), json!({ "items": [] }));
    let not_object = client
        .post(&format!("/api/projects/{id}/clean/start"), json!([1]))
        .await;
    assert_eq!(not_object.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(not_object
        .text()
        .ends_with("invalid type: sequence, expected a struct"));
    let no_span = client
        .post(&format!("/api/projects/{id}/clean/preview"), json!({}))
        .await;
    assert_eq!(no_span.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        no_span.json(),
        json!({ "error": "span must be [start, end] in seconds" })
    );
    let unknown = client
        .post(
            &format!("/api/projects/{id}/clean/verify"),
            json!({ "media": "ghost" }),
        )
        .await;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        unknown.json(),
        json!({ "error": "no media matching 'ghost' in project" })
    );
}

#[tokio::test]
async fn verification_catches_a_surviving_first_word_outside_an_old_subtitle_box() {
    use edit_server::clean::{dets, reappeared_notes, verify_files, Options};
    let home = Home::new();
    let make = |name, count| {
        let mut picture = "color=gray:s=640x360:r=30:d=2".to_owned();
        for x in (168..472).step_by(22).take(count) {
            picture.push_str(&format!(
                ",drawbox={x}:278:20:24:black:fill,drawbox={}:280:16:20:white:4",
                x + 2
            ));
        }
        run_ffmpeg(
            &["-f", "lavfi", "-i", &picture, "-c:v", "libx264"],
            &home.path().join(name),
        )
    };
    let Some(input) = make("source.mp4", 14) else {
        eprintln!("no FFmpeg with libx264: skipped");
        return;
    };
    let client = Client::open(&home);
    let subs = dets(&[json!({
        "id":"subs1","kind":"subs","hash":"abcd","frame":[640,360],
        "bbox":[212,278,472,302],
        "spans":[{"start":0.25,"end":1.75,"bbox":[212,278,472,302]}]
    })]);
    let scope = [[0.5, 1.25]];
    let before = input.to_str().unwrap();
    for (name, count) in [("partial.mp4", 2), ("complete.mp4", 0)] {
        let path = make(name, count).unwrap();
        let after = path.to_str().unwrap();
        let checked = verify_files(
            &client.app,
            before,
            after,
            &home.path().join("sheet.png"),
            &subs,
            true,
            None,
            Some(&scope),
        )
        .unwrap();
        let notes = reappeared_notes(before, after, &subs, &Options::new(), &scope, 640, 360, 2.);
        if count == 0 {
            assert!(checked.windows.is_empty(), "{:?}", checked.windows);
            assert!(notes.is_empty(), "{notes:?}");
        } else {
            let word = checked
                .windows
                .iter()
                .find(|w| w.text == "Possible remaining letters")
                .unwrap();
            assert_eq!(word.id, "subs1");
            assert_eq!([word.from, word.to], scope[0]);
            assert!(notes.iter().any(|s| s.contains("letters")), "{notes:?}");
        }
    }
}

#[tokio::test]
async fn footage_is_detected_cleaned_adopted_and_verified() {
    let home = Home::new();
    let Some(file) = footage(home.path(), "bodycam.mp4", 3) else {
        eprintln!("no FFmpeg with libx264: skipped");
        return;
    };
    let client = Client::open(&home);
    let id = client.new_project("Clean").await;
    let body = import(&client, &id, &file, true).await;
    let original = body["added"][0].as_str().unwrap().to_owned();
    let base = format!("/api/projects/{id}/clean");

    // Nothing cleaned yet.
    let unverified = client.post(&format!("{base}/verify"), json!({})).await;
    assert_eq!(unverified.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        unverified.json(),
        json!({ "error": "bodycam.mp4 has no cleaned copy yet" })
    );
    // A selector that can't name anything is refused before any work.
    let refused = client
        .post(&format!("{base}/remove"), json!({ "only": ["none"] }))
        .await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert!(
        refused.json()["error"]
            .as_str()
            .unwrap()
            .starts_with("'none' isn't a selector"),
        "{}",
        refused.text()
    );
    let past = client
        .post(
            &format!("{base}/preview"),
            json!({ "media": original, "span": [10, 12] }),
        )
        .await;
    assert_eq!(past.status, StatusCode::BAD_REQUEST);
    assert!(
        past.json()["error"]
            .as_str()
            .unwrap()
            .contains("past the footage's end"),
        "{}",
        past.text()
    );

    // Detection: what's burned in, under a job of its own.
    let detected = client
        .post(&format!("{base}/detect"), json!({ "media": original }))
        .await;
    assert_eq!(detected.status, StatusCode::OK, "{}", detected.text());
    let items = detected.json()["items"].clone();
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(items[0]["mediaId"], json!(original));
    assert_eq!(items[0]["name"], "bodycam.mp4");
    assert_eq!(items[0]["width"], 320);
    assert_eq!(items[0]["height"], 240);
    assert!((items[0]["duration"].as_f64().unwrap() - 3.0).abs() < 0.2);
    assert!(items[0]["detections"].is_array());
    let played = items[0]["playedRanges"].as_array().unwrap();
    assert_eq!(played.len(), 1);
    assert_eq!(played[0][0].as_f64(), Some(0.0));
    assert!((played[0][1].as_f64().unwrap() - 3.0).abs() < 0.2);
    let job = client
        .app
        .jobs
        .get(&format!("clean:{id}:detect"))
        .expect("the detection's job");
    assert_eq!(job.state, edit_server::jobs::State::Done);
    let source = std::fs::canonicalize(&file).unwrap();
    let state = client
        .app
        .media
        .media_dir(&source.to_string_lossy())
        .join("clean-v2.json");
    assert!(state.is_file(), "the detection is kept for next time");

    // A hand-drawn box, smoothed away; the clip moves onto the cleaned copy.
    let asked = json!({
        "media": original,
        "only": ["boxes"],
        "add": [{ "bbox": [0.05, 0.05, 0.3, 0.2] }],
        "method": "smooth",
        "encoder": "sw-x264",
    });
    let removed = client.post(&format!("{base}/remove"), asked).await;
    assert_eq!(removed.status, StatusCode::OK, "{}", removed.text());
    let items = removed.json()["items"].clone();
    let item = &items[0];
    assert_eq!(item["originalMediaId"], json!(original));
    assert_eq!(item["name"], "bodycam.mp4");
    assert!(item["chunksTotal"].as_u64().unwrap() >= 1, "{item}");
    assert_eq!(item["encoder"], "sw-x265");
    let cleaned = item["cleanedMediaId"].as_str().unwrap().to_owned();
    assert_ne!(cleaned, original);
    let project = project(&client, &id).await;
    let copy = project["media"]
        .as_array()
        .unwrap()
        .iter()
        .find(|one| one["id"] == json!(cleaned))
        .cloned()
        .expect("the cleaned copy is in the project");
    assert_eq!(copy["cleaned_from"], json!(original));
    let path = Path::new(copy["path"].as_str().unwrap());
    assert!(std::fs::read(path)
        .unwrap()
        .windows(4)
        .any(|part| part == b"hvc1"));
    assert!(project["clips"]
        .as_array()
        .unwrap()
        .iter()
        .any(|clip| clip["media"] == json!(cleaned)));
    // A run the request held ends with its answer: its row goes.
    let status = client.get(&format!("{base}/status")).await;
    assert_eq!(status.status, StatusCode::NOT_FOUND);

    // Before and after, side by side.
    let verified = client.post(&format!("{base}/verify"), json!({})).await;
    assert_eq!(verified.status, StatusCode::OK, "{}", verified.text());
    let verified = verified.json()["items"][0].clone();
    assert_eq!(verified["mediaId"], json!(original));
    assert_eq!(verified["cleanedMediaId"], json!(cleaned));
    assert!(Path::new(verified["sheet"].as_str().unwrap()).is_file());

    // An identical background request keeps the same master without moving any clips.
    let started = client
        .post(
            &format!("{base}/start"),
            json!({ "media": original, "encoder": "sw-x264" }),
        )
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.text());
    let started = started.json();
    assert_eq!(started["key"], json!(format!("clean:{id}")));
    let ticket = started["ticket"].as_str().unwrap().to_owned();
    assert_eq!(started["options"][0]["media"], json!(original));
    assert_eq!(started["options"][0]["options"]["only"], json!(["boxes"]));
    let finished = until(&client, &format!("{base}/status"), |row| {
        row["args"]["ticket"] == json!(ticket)
            && matches!(row["state"].as_str(), Some("done" | "failed"))
    })
    .await;
    assert_eq!(finished["state"], "done", "{finished}");
    let items = finished["args"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{finished}");
    let newest = items[0]["cleanedMediaId"].as_str().unwrap();
    assert_eq!(newest, cleaned);
    assert_eq!(items[0]["clipsUpdated"], 0);
    assert!(
        items[0]["chunksReused"].as_u64().unwrap() >= 1,
        "{finished}"
    );
    let project = self::project(&client, &id).await;
    let copies: Vec<&Value> = project["media"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|one| one["cleaned_from"] == json!(original))
        .collect();
    assert_eq!(
        copies.len(),
        1,
        "the clean was needlessly duplicated: {copies:?}"
    );
    assert_eq!(copies[0]["id"], json!(newest));

    // A receipt must never claim a missing local master is ready to play.
    // Reassemble its surviving chunks and move only the picture again.
    std::fs::remove_file(path).unwrap();
    let rebuilt = client
        .post(
            &format!("{base}/remove"),
            json!({ "media": original, "encoder": "sw-x264" }),
        )
        .await;
    assert_eq!(rebuilt.status, StatusCode::OK, "{}", rebuilt.text());
    let item = rebuilt.json()["items"][0].clone();
    assert_ne!(item["cleanedMediaId"], json!(newest));
    assert_eq!(item["clipsUpdated"], 1);
    assert_eq!(item["chunksReused"], item["chunksTotal"]);
    let project = self::project(&client, &id).await;
    let restored = project["media"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == item["cleanedMediaId"])
        .unwrap();
    assert!(Path::new(restored["path"].as_str().unwrap()).is_file());
    assert!(file.is_file());

    // A normal project also contains sources for which removal never
    // needed a master. Only a completed scan can excuse a missing copy.
    let plain = footage(home.path(), "plain.mp4", 2).unwrap();
    let added = import(&client, &id, &plain, true).await;
    let select = json!({"media": added["added"][0]});
    let verify = format!("{base}/verify");
    let unscanned = client.post(&verify, json!({})).await;
    assert_eq!(unscanned.status, StatusCode::BAD_REQUEST);
    let scan = client.post(&format!("{base}/detect"), select.clone()).await;
    assert_eq!(scan.json()["items"][0]["detections"], json!([]));
    let mixed = client.post(&verify, json!({})).await;
    assert_eq!(mixed.status, StatusCode::OK, "{}", mixed.text());
    let sheets = &mixed.json()["items"];
    assert_eq!(sheets.as_array().unwrap().len(), 1);
    assert_eq!(sheets[0]["cleanedMediaId"], item["cleanedMediaId"]);
    let named = client.post(&verify, select).await;
    assert_eq!(named.status, StatusCode::BAD_REQUEST);
    assert_eq!(named.json()["error"], "plain.mp4 has no cleaned copy yet");
}

// ── Smooth slow motion ──

fn ask(input: &str, out: PathBuf) -> edit_server::slowed::Ask {
    edit_server::slowed::Ask {
        input: input.to_owned(),
        start: 0.5,
        length: 0.5,
        speed: 0.5,
        fps: 30.0,
        width: 320,
        height: 240,
        out,
        limit: Duration::from_secs(120),
    }
}

#[test]
fn slow_motion_asks_are_checked() {
    use edit_server::slowed::check_ask;
    let base = ask("in.mp4", PathBuf::from("out.mp4"));
    assert_eq!(check_ask(&base), None);
    for speed in [0.0, 1.0, 1.5, -0.5, f64::NAN] {
        let said = check_ask(&edit_server::slowed::Ask {
            speed,
            ..base.clone()
        })
        .unwrap();
        assert!(
            said.starts_with("speed must be above 0 and below 1"),
            "{said}"
        );
    }
    assert_eq!(
        check_ask(&edit_server::slowed::Ask {
            speed: 1.0,
            ..base.clone()
        }),
        Some("speed must be above 0 and below 1 to slow down (got 1)".to_owned())
    );
    for (start, length) in [(-1.0, 1.0), (0.0, 0.0), (0.0, f64::INFINITY)] {
        assert_eq!(
            check_ask(&edit_server::slowed::Ask {
                start,
                length,
                ..base.clone()
            }),
            Some("the stretch to smooth must start at or after 0 and last a while".to_owned())
        );
    }
    assert_eq!(
        check_ask(&edit_server::slowed::Ask {
            width: 1,
            ..base.clone()
        }),
        Some("the frame rate and size to smooth to must be set".to_owned())
    );
    assert_eq!(edit_server::slowed::rate(30000.0 / 1001.0), "30000/1001");
    assert_eq!(edit_server::slowed::rate(29.97), "30");
    assert_eq!(edit_server::slowed::rate(25.0), "25");
    assert_eq!(
        edit_server::slowed::seekable(30.0),
        vec!["-g", "15", "-bf", "0"]
    );
}

#[tokio::test]
async fn a_smoothed_render_is_marked_and_not_slowed_again() {
    let home = Home::new();
    let Some(file) = footage(home.path(), "run.mp4", 2) else {
        eprintln!("no FFmpeg with libx264: skipped");
        return;
    };
    let client = Client::open(&home);
    let id = client.new_project("Slow").await;
    let body = import(&client, &id, &file, true).await;
    let original = body["added"][0].as_str().unwrap().to_owned();

    // Smoothed with what this machine has (FFmpeg's optical flow here), written beside and moved into place.
    let out = home.path().join("run-0.50x-0123456789ab.mp4");
    let asked = ask(&file.to_string_lossy(), out.clone());
    let smoother = tokio::task::spawn_blocking(move || edit_server::slowed::render(&asked))
        .await
        .unwrap();
    let smoother = smoother.unwrap();
    assert!(!smoother.is_empty());
    assert!(out.is_file());
    let mut partial = out.clone().into_os_string();
    partial.push(".partial.mp4");
    assert!(!Path::new(&partial).exists());
    let probe = edit_engine::media::probe(&out).unwrap();
    assert!(
        (probe.duration - 1.0).abs() < 0.2,
        "half a second slowed to a second: {}",
        probe.duration
    );

    // Brought in, it's marked with where it's from; slowing it again compounds it.
    let render = import(&client, &id, &out, false).await;
    let render_id = render["added"][0].as_str().unwrap().to_owned();
    let info = edit_server::slowed::Smoothed {
        of: Some(original.clone()),
        source_in: 0.5,
        speed: 0.5,
    };
    let (_, project) = client
        .app
        .store
        .update(&id, "test", |project| {
            let media = project
                .media
                .iter_mut()
                .find(|one| one.id == render_id)
                .unwrap();
            edit_server::slowed::mark_smoothed(media, &info);
            edit_server::slowed::mark_smoothed(media, &info);
            let clip = project
                .clips
                .iter_mut()
                .find(|clip| clip.media_id() == Some(original.as_str()))
                .unwrap();
            if let edit_core::ClipContent::Video { media, .. } = &mut clip.content {
                media.clone_from(&render_id);
            }
            Ok(project.clone())
        })
        .unwrap();
    let render = project.media(&render_id).unwrap();
    assert_eq!(
        render
            .markers
            .iter()
            .filter(|marker| marker.name == edit_server::slowed::SMOOTHED)
            .count(),
        1
    );
    assert_eq!(edit_server::slowed::smoothed_info(render), Some(info));
    let mut clip = project
        .clips
        .iter()
        .find(|clip| clip.media_id() == Some(render_id.as_str()))
        .unwrap()
        .clone();
    assert_eq!(
        edit_server::slowed::compounded_slowdown(&project, &clip, None),
        None,
        "at full speed it's as it was made"
    );
    if let edit_core::ClipContent::Video { speed, .. } = &mut clip.content {
        *speed = 0.5;
    }
    let said = edit_server::slowed::compounded_slowdown(&project, &clip, None).unwrap();
    assert_eq!(
        said,
        format!(
            "run-0.50x-0123456789ab.mp4 already has 0.5× slow motion baked into it; slowing it again compounds it. Use {original}, the original it was rendered from instead"
        )
    );
    // Already this slow before: left as it is.
    assert_eq!(
        edit_server::slowed::compounded_slowdown(&project, &clip, Some(&clip.clone())),
        None
    );
    // One from before the marker is known by its name.
    let legacy = edit_core::Media {
        markers: Vec::new(),
        ..render.clone()
    };
    assert_eq!(
        edit_server::slowed::smoothed_info(&legacy),
        Some(edit_server::slowed::Smoothed {
            of: None,
            source_in: 0.0,
            speed: 0.5
        })
    );
}

fn upload_part(client: &Client, endpoint: &str, offset: usize, bytes: Vec<u8>) -> Request<Body> {
    Request::builder()
        .method(Method::PUT)
        .uri(format!("{endpoint}?offset={offset}"))
        .header(header::HOST, HOST)
        .header("x-edit-token", &client.token)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(Body::from(bytes))
        .unwrap()
}

#[tokio::test]
async fn a_tunnel_upload_retries_only_the_same_bytes_and_lands_once_on_one_project() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("From the laptop").await;
    let other = client.new_project("Another edit").await;
    let dir = client.app.store.uploads_dir(&id);
    let start = format!("/api/projects/{id}/uploads");
    let part = 8 * 1024 * 1024;
    let size = part + 3;
    let answer = client.post(&start, json!({"size": size})).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let begun = answer.json();
    assert_eq!(begun["chunk"], part);
    let key = begun["transfer"].as_str().unwrap();
    let put = format!("{start}/{key}");
    let finish = format!("name=notes.txt&size={size}&transfer={key}");
    let last = || upload_part(&client, &put, part, b"end".to_vec());
    assert_eq!(client.send(last()).await.status, StatusCode::CONFLICT);
    assert_eq!(
        client
            .send(upload_part(&client, &put, 0, vec![1, 2]))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        client
            .send(upload_part(&client, &put, 0, vec![0; part + 1]))
            .await
            .status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        client
            .delete(&format!("/api/projects/{other}/uploads/{key}"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .delete(&format!("/api/script/scripts/{id}/uploads/{key}"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    for _ in 0..2 {
        let receipt = client
            .send(upload_part(&client, &put, 0, vec![b'x'; part]))
            .await;
        assert_eq!(receipt.json()["next"], part);
    }
    assert_eq!(
        client
            .send(upload_part(&client, &put, 0, vec![b'y'; part]))
            .await
            .status,
        StatusCode::CONFLICT
    );
    assert_eq!(
        client
            .send(upload(&client, &id, &finish, vec![]))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    assert!(!dir.join("notes.txt").exists());
    assert_eq!(client.send(last()).await.json()["next"], size);
    assert_eq!(
        client
            .send(upload(&client, &other, &finish, vec![]))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let sent = client.send(upload(&client, &id, &finish, vec![])).await;
    assert_eq!(sent.status, StatusCode::OK, "{}", sent.text());
    assert_eq!(sent.json()["file"], "notes.txt");
    let result = std::fs::read(dir.join("files/notes.txt")).unwrap();
    assert_eq!(result.len(), size);
    assert!(result[..part].iter().all(|&byte| byte == b'x'));
    assert_eq!(&result[part..], b"end");
    assert_eq!(
        client
            .send(upload(&client, &id, &finish, vec![]))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(edit_server::uploads::list(&dir).len(), 1);
    assert_eq!(
        client
            .post(&start, json!({"size": edit_server::uploads::LIMIT + 1}))
            .await
            .status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let next = client.post(&start, json!({"size": 3})).await.json();
    let cancel = format!("{start}/{}", next["transfer"].as_str().unwrap());
    assert_eq!(client.delete(&cancel).await.status, StatusCode::NO_CONTENT);
    assert_eq!(
        client
            .send(upload_part(&client, &cancel, 0, b"end".to_vec()))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert!(!std::fs::read_dir(&dir).unwrap().any(|entry| entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .contains(".partial-")));
}
