//! Cache retention uses temporary Edit homes and a relay that can stop answering HEADs.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

mod common;

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use axum::{extract::State, routing::post, Json, Router};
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
    keys: std::sync::Mutex<Vec<String>>,
}

async fn head(State(relay): State<Arc<Relay>>, Json(body): Json<Value>) -> Json<Value> {
    relay.heads.fetch_add(1, Ordering::Relaxed);
    relay
        .keys
        .lock()
        .unwrap()
        .push(body["key"].as_str().unwrap().to_owned());
    if relay.slow.load(Ordering::Relaxed) {
        std::future::pending::<()>().await;
    }
    let size = ORIGINAL.len() + usize::from(relay.wrong_size.load(Ordering::Relaxed));
    Json(json!({"exists": true, "size": size, "etag": "original"}))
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
        .route("/v1/cloud/convex", post(query))
        .with_state(Arc::clone(&relay));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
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

fn original_file(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, ORIGINAL).unwrap();
    std::fs::File::open(path)
        .unwrap()
        .set_modified(SystemTime::now() - DAY * 2)
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_download_needs_its_own_import_and_the_raw_source_beside_a_master() {
    use edit_server::cloud_media::{original_key, remember_local_original, sha256_file};
    let home = Home::new();
    let (client, relay) = open(&home).await;
    let cache = client.app.store.cache_dir();
    let dir = home.path().join("media/drive/youtube/abc123");
    let raw = dir.join("raw.mp4");
    let cut = dir.join("excerpts/cut.mp4");
    let changed = dir.join("changed.mp4");
    let direct = dir.join("excerpts/direct.mp4");
    for path in [&raw, &cut, &changed, &direct] {
        original_file(path);
        let hex = sha256_file(&client.app, path).unwrap();
        let name = if path == &raw {
            "raw.master.mp4"
        } else {
            path.file_name().unwrap().to_str().unwrap()
        };
        let key = original_key(&hex, name);
        let file = edit_server::cloud_media::local_path(&cache, &key);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"cached").unwrap();
        remember_local_original(&cache, &key, &file);
    }
    let hex = sha256_file(&client.app, &raw).unwrap();
    let previous = dir.join("previous");
    std::fs::rename(&changed, &previous).unwrap();
    original_file(&changed);
    let projects = home.path().join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    std::fs::write(
        projects.join("shared.json"),
        json!({"media":[{"path":direct}]}).to_string(),
    )
    .unwrap();
    let ctx = Context {
        home: home.path().into(),
        cache,
        ..Context::default()
    };
    let app = Arc::clone(&client.app);
    let n = tokio::task::spawn_blocking(move || {
        app.platform
            .cleaner
            .pass(&ctx, &Limits::default(), edit_server::files::now_ms())
            .0
            .files
    })
    .await
    .unwrap();
    assert_eq!(n, 2);
    assert!(!raw.exists() && !cut.exists() && changed.exists() && direct.exists());
    let mut keys = relay.keys.lock().unwrap().clone();
    keys.sort();
    assert_eq!(
        keys,
        [
            original_key(&hex, "cut.mp4"),
            format!("edit/originals/sha256/{hex}/source/raw.mp4")
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn superseded_cleans_wait_for_the_last_owner_and_a_confirmed_original() {
    let home = Home::new();
    let (client, relay) = open(&home).await;
    let cache = client.app.store.cache_dir();
    let projects = home.path().join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    let hash = "a".repeat(64);
    let key = format!("edit/originals/sha256/{hash}/clip (cleaned my792p2p).mp4");
    let proxy = format!("edit/proxies/v720/sha256/{hash}.mp4");
    let master = edit_server::cloud_media::local_path(&cache, &key);
    let working = edit_server::cloud_media::local_path(&cache, &proxy);
    let unrelated = cache.join(format!(
        "cloud/originals/sha256/{}/clip.mp4",
        "b".repeat(64)
    ));
    for file in [&master, &working, &unrelated] {
        original_file(file);
    }
    let project = projects.join("shared.json");
    std::fs::write(
        &project,
        json!({"media":[{"id":"v","kind":"video",
        "cloud":{"original":key,"proxy":proxy}}]})
        .to_string(),
    )
    .unwrap();
    let pass = |hours: u64| {
        let app = Arc::clone(&client.app);
        let ctx = Context {
            home: home.path().into(),
            cache: cache.clone(),
            ..Context::default()
        };
        tokio::task::spawn_blocking(move || {
            app.platform
                .cleaner
                .pass(
                    &ctx,
                    &Limits::default(),
                    edit_server::files::now_ms() + hours * 3_600_000,
                )
                .0
                .files
        })
    };
    assert_eq!(pass(0).await.unwrap(), 0);
    std::fs::write(&project, b"{}").unwrap();
    let jobs = home.path().join("jobs.json");
    for job in [
        json!({"kind":"clean","state":"waiting"}),
        json!({"kind":"upload","state":"running","args":{"originalKey":key}}),
    ] {
        std::fs::write(&jobs, json!([job]).to_string()).unwrap();
        assert_eq!(pass(0).await.unwrap(), 0);
    }
    std::fs::write(jobs, b"[]").unwrap();
    let pin = edit_server::file_pins::pin([&master]);
    assert_eq!(pass(0).await.unwrap(), 0);
    drop(pin);
    assert_eq!(relay.heads.load(Ordering::Relaxed), 0);
    relay.wrong_size.store(true, Ordering::Relaxed);
    assert_eq!(pass(0).await.unwrap(), 0);
    assert_eq!(relay.heads.load(Ordering::Relaxed), 1);
    relay.wrong_size.store(false, Ordering::Relaxed);
    assert_eq!(pass(2).await.unwrap(), 2);
    assert!(!master.exists() && !working.exists() && unrelated.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_short_disk_can_release_an_idle_recording_after_exact_cloud_confirmation() {
    let home = Home::new();
    let (client, relay) = open(&home).await;
    let cache = client.app.store.cache_dir();
    let projects = home.path().join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    let video = |id: &str, local: bool| {
        let key = format!("edit/originals/youtube/{id}/clip.mp4");
        let path = edit_server::cloud_media::local_path(&cache, &key);
        original_file(&path);
        let project = projects.join(format!("{id}.json"));
        let proxy = if local {
            key.clone()
        } else {
            format!("edit/proxies/youtube/{id}/clip.mp4")
        };
        std::fs::write(
            &project,
            json!({
                "local_media":local, "media":[{"id":"video","kind":"video",
                    "cloud":{"source":format!("youtube:{id}"),"original":key,"proxy":proxy}}]
            })
            .to_string(),
        )
        .unwrap();
        std::fs::File::open(project)
            .unwrap()
            .set_modified(SystemTime::now() - DAY * 6)
            .unwrap();
        path
    };
    let idle = video("idle", false);
    let local = video("local", true);
    let pass = |need| {
        let app = Arc::clone(&client.app);
        let ctx = Context {
            home: home.path().to_owned(),
            cache: cache.clone(),
            free: Some(0),
            ..Context::default()
        };
        tokio::task::spawn_blocking(move || {
            app.platform
                .cleaner
                .pass(
                    &ctx,
                    &Limits {
                        free_bytes: need,
                        unused: true,
                        ..Limits::default()
                    },
                    edit_server::files::now_ms(),
                )
                .0
                .bytes
        })
    };
    assert_eq!(pass(0).await.unwrap(), 0);
    assert_eq!(relay.heads.load(Ordering::Relaxed), 0);
    relay.wrong_size.store(true, Ordering::Relaxed);
    assert_eq!(pass(100).await.unwrap(), 0);
    assert!(idle.exists());
    relay.wrong_size.store(false, Ordering::Relaxed);
    assert_eq!(pass(100).await.unwrap(), ORIGINAL.len() as u64);
    assert!(!idle.exists());
    assert!(local.exists());
    assert_eq!(relay.heads.load(Ordering::Relaxed), 2);
}

/// Settings > Storage's Free up space: what it says it would free is what it frees, and nothing in work, unconfirmed,
/// waiting to upload or saved by someone goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn space_freed_by_hand_is_what_was_said_and_never_unsynced_or_in_work() {
    let home = Home::new();
    let (client, relay) = open(&home).await;
    let cache = client.app.store.cache_dir();
    let projects = home.path().join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    let video = |id: &str, days: u32| {
        let key = format!("edit/originals/youtube/{id}/clip.mp4");
        let path = edit_server::cloud_media::local_path(&cache, &key);
        original_file(&path);
        let project = projects.join(format!("{id}.json"));
        let proxy = format!("edit/proxies/youtube/{id}/clip.mp4");
        std::fs::write(
            &project,
            json!({"media":[{"id":"video","kind":"video",
                "cloud":{"source":format!("youtube:{id}"),"original":key,"proxy":proxy}}]})
            .to_string(),
        )
        .unwrap();
        std::fs::File::open(project)
            .unwrap()
            .set_modified(SystemTime::now() - DAY * days)
            .unwrap();
        path
    };
    let idle = video("idle", 6);
    let other = video("other", 6);
    let working = video("working", 0);
    let waiting = video("waiting", 6);
    std::fs::write(
        home.path().join("jobs.json"),
        json!([{"id":"up","kind":"upload","state":"waiting","args":{"local":waiting}}]).to_string(),
    )
    .unwrap();
    let saved = home.path().join("exports/Mine.mp4");
    original_file(&saved);

    let ask = |free: bool| {
        let client = &client;
        async move {
            let response = if free {
                client.post("/api/storage/space", json!({})).await
            } else {
                client.get("/api/storage/space").await
            };
            assert_eq!(
                response.status,
                axum::http::StatusCode::OK,
                "{}",
                response.text()
            );
            response.json()["bytes"].as_u64().unwrap()
        }
    };
    relay.wrong_size.store(true, Ordering::Relaxed);
    assert_eq!(ask(false).await, 0);
    assert_eq!(ask(true).await, 0);
    assert!(idle.exists() && other.exists());

    relay.wrong_size.store(false, Ordering::Relaxed);
    let both = 2 * ORIGINAL.len() as u64;
    assert_eq!(ask(false).await, both);
    assert!(idle.exists() && other.exists(), "asking deletes nothing");
    assert_eq!(ask(true).await, both);
    assert!(!idle.exists() && !other.exists());
    assert!(working.exists() && waiting.exists() && saved.exists());
    assert_eq!(ask(false).await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn earlier_video_cleanup_removes_superseded_media_and_checks_current_originals() {
    let home = Home::new();
    let (client, relay) = open(&home).await;
    let id = client.new_project("Compilation").await;
    let app = &client.app;
    let names = [
        "First story (es, 30, 0123456789).mp4",
        "First story (es, 30, 1234567890).mp4",
        "First story (es, 35, 2345678901).mp4",
    ];
    let paths = names.map(|name| app.store.uploads_dir(&id).join("languages").join(name));
    app.store.update(&id, "test", |project| {
        for (n, (name, path)) in names.iter().zip(paths.iter()).enumerate() {
            original_file(path);
            let hash = format!("{n:064x}");
            let key = edit_server::cloud_media::original_key(&hash, name);
            project.media.push(serde_json::from_value(json!({
                "id": format!("m{n}"), "name": name, "kind": "video", "path": path,
                "duration": 1.0, "cloud": {"source": format!("sha256:{hash}"), "original": key, "size": ORIGINAL.len()}
            })).unwrap());
        }
        project.languages = serde_json::from_value(json!({
            "es": {"clips": {"picture": {"from": "camera", "media": "m2"}}},
            "de": {"clips": {"picture": {"from": "camera", "media": "m0", "own": true}}}
        })).unwrap();
        Ok(())
    }).unwrap();
    let clean = |done: bool| {
        let app = Arc::clone(app);
        let id = id.clone();
        tokio::task::spawn_blocking(move || {
            let mut ctx = edit_server::platform::cache_context(&app);
            // The Done policy here is independent of how full the test's disk is.
            ctx.free = Some(100_000_000_000);
            ctx.done.extend(done.then_some(id));
            let limits = Limits {
                unused: true,
                ..Limits::default()
            };
            app.platform
                .cleaner
                .pass(&ctx, &limits, edit_server::files::now_ms())
                .0
                .bytes
        })
    };
    assert_eq!(clean(false).await.unwrap(), ORIGINAL.len() as u64);
    assert!(paths[0].exists());
    assert!(!paths[1].exists());
    assert!(paths[2].exists());
    let live = app.store.get(&id).unwrap();
    assert!(live.project.media("m1").is_none());
    assert_eq!(live.project.media.len(), 2);

    relay.wrong_size.store(true, Ordering::Relaxed);
    assert_eq!(clean(true).await.unwrap(), 0);
    assert!(paths[2].exists());
    assert_eq!(relay.heads.load(Ordering::Relaxed), 1);

    relay.wrong_size.store(false, Ordering::Relaxed);
    assert_eq!(clean(true).await.unwrap(), ORIGINAL.len() as u64);
    assert!(paths[0].exists());
    assert!(!paths[2].exists());
    let live = app.store.get(&id).unwrap();
    assert!(live.project.media("m2").is_some());
    assert_eq!(
        live.project.languages["es"].clips["picture"]
            .media
            .as_deref(),
        Some("m2")
    );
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
