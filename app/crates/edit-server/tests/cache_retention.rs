//! Cache retention uses temporary Edit homes and a relay that can stop answering HEADs.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

mod common;

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use common::{Client, Home};
use edit_server::cache_cleanup::{Context, Limits};
use serde_json::{json, Value};

const ORIGINAL: &[u8] = b"a full recording";
const DAY: Duration = Duration::from_secs(86_400);

#[derive(Default)]
struct Relay {
    done: std::sync::Mutex<String>,
    slow: AtomicBool,
    wrong_size: AtomicBool,
    heads: AtomicUsize,
    download: std::sync::Mutex<String>,
}

async fn head(State(relay): State<Arc<Relay>>) -> Json<Value> {
    relay.heads.fetch_add(1, Ordering::Relaxed);
    if relay.slow.load(Ordering::Relaxed) {
        std::future::pending::<()>().await;
    }
    let size = ORIGINAL.len() + usize::from(relay.wrong_size.load(Ordering::Relaxed));
    Json(json!({"exists": true, "size": size, "etag": "original"}))
}

async fn download_url(State(relay): State<Arc<Relay>>) -> Json<Value> {
    Json(json!({"url": relay.download.lock().unwrap().clone()}))
}

async fn query(State(relay): State<Arc<Relay>>, Json(body): Json<Value>) -> Json<Value> {
    let rows = if body["path"] == "edit:listLater" {
        json!([{ "key": format!("edit:{}", relay.done.lock().unwrap()), "done": true, "at": 1 }])
    } else {
        json!([])
    };
    Json(json!({"status": "success", "value": rows}))
}

async fn open(home: &Home) -> (Client, Arc<Relay>) {
    let relay = Arc::new(Relay::default());
    let router = Router::new()
        .route("/v1/cloud/r2/head", post(head))
        .route("/v1/cloud/r2/url", post(download_url))
        .route("/object", get(|| async { ORIGINAL }))
        .route("/v1/cloud/convex", post(query))
        .with_state(Arc::clone(&relay));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    *relay.download.lock().unwrap() = format!("{base}/object");
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let client = Client::open(home);
    let app = &client.app;
    app.accounts.configure(|settings| {
        settings.url = base.clone();
        settings.relay_token = Some("test-token".to_owned());
    });
    app.relay.set_url(&base);
    app.relay.set_unchecked_wait(Duration::ZERO);
    (client, relay)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn done_language_render_is_evicted_and_the_export_can_be_fetched_again() {
    let home = Home::new();
    let (client, relay) = open(&home).await;
    let id = client.new_project("Spanish review").await;
    let path = client
        .app
        .store
        .uploads_dir(&id)
        .join("languages/spanish.mp4");
    original_file(&path);
    let record = json!({
        "path": path, "name": "spanish.mp4", "finished_ms": edit_server::files::now_ms(),
        "bytes": ORIGINAL.len(), "frames": 30, "seconds": 1.0, "format": "mp4", "language": "es",
    });
    std::fs::write(
        home.path().join("exports.json"),
        json!({ &id: [record] }).to_string(),
    )
    .unwrap();
    let key = format!("edit/reviews/{id}/version/es/full.mp4");
    edit_server::reviews::full_behind(
        &client.app,
        &id,
        &edit_server::reviews::Full {
            language: Some("es".to_owned()),
            name: "Spanish review".to_owned(),
            path: path.to_str().unwrap().to_owned(),
            key: key.clone(),
        },
        None,
        &id,
    )
    .await;
    let (_, record) = client
        .app
        .exports
        .record_of(home.path(), path.to_str().unwrap())
        .unwrap();
    assert_eq!(record.cloud_key.as_deref(), Some(key.as_str()));
    assert!(record.rest.contains_key("archiveModifiedNs"));

    let clean = || client.post("/api/host/cache/clean", json!({}));
    let response = clean().await;
    assert_eq!(response.status, axum::http::StatusCode::OK);
    assert!(
        path.exists(),
        "a project outside Home's Done list keeps its render"
    );
    *relay.done.lock().unwrap() = id.clone();
    relay.wrong_size.store(true, Ordering::Relaxed);
    let response = clean().await;
    assert_eq!(response.status, axum::http::StatusCode::OK);
    assert!(
        path.exists(),
        "a different object size leaves the file alone"
    );

    relay.wrong_size.store(false, Ordering::Relaxed);
    let response = clean().await;
    assert_eq!(
        response.json()["bytes"],
        ORIGINAL.len(),
        "{}",
        response.text()
    );
    assert!(!path.exists());

    let restored = client
        .post(&format!("/api/projects/{id}/exports/fetch"), json!({}))
        .await;
    assert_eq!(
        restored.status,
        axum::http::StatusCode::OK,
        "{}",
        restored.text()
    );
    assert_eq!(std::fs::read(&path).unwrap(), ORIGINAL);

    std::fs::remove_file(&path).unwrap();
    let folder = tempfile::tempdir_in(home.path()).unwrap();
    let copied = client
        .post(
            "/api/exports/copy",
            json!({"path": path, "folder": folder.path()}),
        )
        .await;
    assert_eq!(
        copied.status,
        axum::http::StatusCode::OK,
        "{}",
        copied.text()
    );
    let shown = copied.json()["path"].as_str().unwrap().to_owned();
    assert_eq!(std::fs::read(shown).unwrap(), ORIGINAL);
}

fn original_file(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, ORIGINAL).unwrap();
    std::fs::File::open(path)
        .unwrap()
        .set_modified(SystemTime::now() - DAY * 2)
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_done_edit_reuses_backfills_confirmation_even_with_a_recent_save() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Done on Home").await;
    let original = "edit/originals/youtube/clip-id/footage.mp4";
    let path = edit_server::cloud_media::local_path(&client.app.store.cache_dir(), original);
    original_file(&path);
    let media = serde_json::from_value(json!({
        "id": "clip", "name": "footage.mp4", "kind": "video", "path": path,
        "duration": 1.0, "cloud": { "source": "youtube:clip-id", "original": original },
    }))
    .unwrap();
    client
        .app
        .store
        .update(&id, "test", |project| {
            project.media.push(media);
            Ok(())
        })
        .unwrap();
    drop(client);
    let cloud = home.path().join("cloud");
    std::fs::create_dir_all(&cloud).unwrap();
    std::fs::write(
        cloud.join("projects.json"),
        json!({ &id: { "rev": 1 } }).to_string(),
    )
    .unwrap();

    let (client, relay) = open(&home).await;
    *relay.done.lock().unwrap() = id.clone();
    let backfill = edit_server::cloud_media::backfill(&client.app, &id)
        .await
        .unwrap();
    assert_eq!(backfill["uploaded"], json!([]));
    assert_eq!(backfill["missing"], json!([]));
    assert_eq!(backfill["originals"]["held"], json!(["footage.mp4"]));
    assert_eq!(relay.heads.load(Ordering::Relaxed), 1);

    relay.slow.store(true, Ordering::Relaxed);
    let response = client.post("/api/host/cache/clean", json!({})).await;
    assert_eq!(
        response.status,
        axum::http::StatusCode::OK,
        "{}",
        response.text()
    );
    assert_eq!(response.json()["bytes"], ORIGINAL.len());
    assert!(!path.exists());
    assert_eq!(relay.heads.load(Ordering::Relaxed), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn five_hundred_originals_with_slow_r2_keep_cleanup_bounded() {
    let home = Home::new();
    let (client, relay) = open(&home).await;
    relay.slow.store(true, Ordering::Relaxed);
    let cache = client.app.store.cache_dir();
    for n in 0..500 {
        original_file(&cache.join(format!("cloud/originals/youtube/clip-{n}/video.mp4")));
    }

    let ctx = Context {
        home: home.path().to_path_buf(),
        cache,
        free: Some(0),
        ..Context::default()
    };
    let began = Instant::now();
    let (report, _, _) = tokio::time::timeout(
        Duration::from_secs(4),
        tokio::task::spawn_blocking(move || {
            client.app.platform.cleaner.pass(
                &ctx,
                &Limits {
                    unused: true,
                    ..Limits::default()
                },
                edit_server::files::now_ms(),
            )
        }),
    )
    .await
    .unwrap()
    .unwrap();
    let heads = relay.heads.load(Ordering::Relaxed);
    assert!(
        (1..=32).contains(&heads),
        "{heads} requests in {:?}",
        began.elapsed()
    );
    assert_eq!(report.bytes, 0);
}
