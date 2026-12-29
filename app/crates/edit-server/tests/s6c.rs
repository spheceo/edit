//! Slice 6c: coded effects. Render keys as the Bun server's to the byte, an effect's files served by this start's key
//! alone (no host or token), map tiles through a mock relay, an effect rendered by Edit's compositor and by WebKit (a
//! mock edit-webkit speaking its protocol), the render and cancel routes, `/frame/{n}` drawing an effect live from its
//! code before its render lands, and the effect tools. Tests needing the GPU, FFmpeg or Python skip without them.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice
)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use common::{Client, Home, HOST};
use edit_server::effect_tools::{self, Call, Content};
use edit_server::effects;
use serde_json::{json, Value};

/// What a render is waited for at most.
const PATIENCE: Duration = Duration::from_secs(180);

/// A new project at `width`×`height`, 30 frames a second (NTSC's 29.97 with `ntsc`).
async fn project(client: &Client, name: &str, width: u32, height: u32, ntsc: bool) -> String {
    let id = client.new_project(name).await;
    client
        .app
        .store
        .update(&id, "test", |project| {
            project.settings.width = width;
            project.settings.height = height;
            project.settings.fps = 30;
            project.settings.ntsc = ntsc;
            Ok(())
        })
        .unwrap();
    id
}

fn folder(client: &Client, id: &str, name: &str) -> PathBuf {
    let dir = effects::folder(&client.app.store, id, name).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Effect tool `name` called on project `id`.
async fn tool(client: &Client, id: &str, name: &str, args: Value) -> Result<Vec<Content>, String> {
    let call = Call {
        app: Arc::clone(&client.app),
        project: id.to_owned(),
        args,
    };
    effect_tools::dispatch(name, call)
        .await
        .expect("an effect tool")
}

fn words(answer: &[Content]) -> String {
    answer
        .iter()
        .filter_map(|content| match content {
            Content::Text(text) => Some(text.as_str()),
            Content::Image { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Effect `name` added among the project's media (add_effect) and placed on its first video track from frame 0 for
/// `frames`: its media id.
async fn placed(client: &Client, id: &str, name: &str, frames: i64) -> String {
    let added = tool(client, id, "add_effect", json!({ "name": name }))
        .await
        .unwrap();
    let said = words(&added);
    assert!(said.starts_with(&format!("{name} is media ")), "{said}");
    let media = said
        .trim_start_matches(&format!("{name} is media "))
        .split(':')
        .next()
        .unwrap()
        .to_owned();
    place(client, id, name, &media, frames).await;
    media
}

/// Effect `name` among the project's media as add_effect puts it, without looking at its page (`seconds` long).
async fn added_unseen(client: &Client, id: &str, name: &str, seconds: f64) -> String {
    let still = effects::look::clear_still(&client.app, id, name).unwrap();
    let imported = {
        let (app, id) = (Arc::clone(&client.app), id.to_owned());
        tokio::task::spawn_blocking(move || {
            edit_server::import::import_paths(
                &app,
                &id,
                &[still.to_string_lossy().into_owned()],
                false,
                "test",
            )
        })
        .await
        .unwrap()
        .unwrap()
    };
    let media = imported.added[0].clone();
    let owned = (media.clone(), name.to_owned());
    client
        .app
        .store
        .update(id, "test", move |project| {
            let found = project
                .media
                .iter_mut()
                .find(|one| one.id == owned.0)
                .unwrap();
            found.effect = Some(owned.1.clone());
            found.name = owned.1;
            found.duration = seconds;
            Ok(())
        })
        .unwrap();
    media
}

/// `media` placed on the project's first video track from frame 0 for `frames`.
async fn place(client: &Client, id: &str, name: &str, media: &str, frames: i64) {
    place_at(client, id, name, media, 0, frames).await;
}

async fn place_at(client: &Client, id: &str, name: &str, media: &str, start: i64, frames: i64) {
    let read = client.get(&format!("/api/projects/{id}")).await.json();
    let mut project = read["project"].clone();
    let track = project["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|track| track["kind"] == "video")
        .map(|track| track["id"].as_str().unwrap().to_owned())
        .unwrap_or_else(|| {
            project["tracks"]
                .as_array_mut()
                .unwrap()
                .push(json!({ "id": "v-effects", "kind": "video" }));
            "v-effects".to_owned()
        });
    project["clips"].as_array_mut().unwrap().push(json!({
        "id": format!("clip-{name}"), "track": track, "type": "video", "media": media,
        "start": start, "duration": frames, "source_in": 0,
    }));
    let saved = client
        .put(
            &format!("/api/projects/{id}"),
            json!({ "project": project, "base_rev": read["rev"] }),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.text());
}

/// The effect's media in the project now.
fn media_of(client: &Client, id: &str, name: &str) -> edit_core::Media {
    client
        .app
        .store
        .get(id)
        .unwrap()
        .project
        .media
        .iter()
        .find(|media| media.effect.as_deref() == Some(name))
        .unwrap()
        .clone()
}

/// Waits for effect `name`'s render of its code now to take its media's place.
async fn rendered(client: &Client, id: &str, name: &str) -> edit_core::Media {
    let started = Instant::now();
    loop {
        let media = media_of(client, id, name);
        let key = client
            .app
            .effects
            .code_now(&client.app.store, id, name, true)
            .unwrap();
        if media.effect_key.as_deref() == Some(key.as_str()) && media.path.ends_with(".mp4") {
            return media;
        }
        if let Some(state) = client.app.render_state(id, name, &key) {
            assert!(!state.starts_with("its render failed"), "{state}");
        }
        assert!(started.elapsed() < PATIENCE, "{name} never rendered");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The colour at the middle of a PNG.
fn middle(png_bytes: &[u8]) -> [u8; 4] {
    let decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    let mut reader = decoder.read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let frame = reader.next_frame(&mut pixels).unwrap();
    let channels = frame.color_type.samples();
    let at = ((frame.height / 2 * frame.width + frame.width / 2) as usize) * channels;
    let mut colour = [0, 0, 0, 255];
    for (index, value) in pixels[at..at + channels].iter().enumerate() {
        colour[index] = *value;
    }
    colour
}

fn near(colour: [u8; 4], wanted: [u8; 3]) -> bool {
    colour
        .iter()
        .zip(wanted)
        .all(|(got, wanted)| got.abs_diff(wanted) <= 24)
}

fn gpu() -> bool {
    match edit_engine::render::new_renderer(64, 64) {
        Ok(_) => true,
        Err(error) => {
            eprintln!("skipped: no GPU here ({error})");
            false
        }
    }
}

// ── Render keys ──

/// effects.test.ts's renderer key, and two folders' keys as the Bun server's effects.ts made them for the same files
/// (bun, Dec 14): a change to either redraws every effect of every project on every team Mac.
#[tokio::test]
async fn render_keys_are_the_bun_servers() {
    assert_eq!(effects::RENDERER.as_str(), "c5cddc666fd4");
    let home = Home::new();
    let client = Client::open(&home);
    for (name, width, height, ntsc, wanted) in [
        ("Parity plain", 1920, 1080, false, "26fb4e8b3485"),
        ("Parity ntsc", 1080, 1920, true, "e425125f6e5e"),
    ] {
        let id = project(&client, name, width, height, ntsc).await;
        let dir = folder(&client, &id, "title-card");
        std::fs::create_dir_all(dir.join("img")).unwrap();
        std::fs::write(
            dir.join("scene.html"),
            r#"<!doctype html><html><body><h1 style="font-family: 'Inter'">Hi</h1><img src="img/a.png"><script>window.duration = 2; window.seek = (t) => {};</script></body></html>"#,
        )
        .unwrap();
        std::fs::write(dir.join("img/a.png"), "not really a png").unwrap();
        std::fs::write(dir.join("notes.txt"), "plain words").unwrap();
        let listed = client.app.effects.list(&client.app.store, &id);
        let effect = listed.iter().find(|one| one.name == "title-card").unwrap();
        assert_eq!(effect.key, wanted, "{name}");
        assert_eq!(
            client
                .app
                .effects
                .code_now(&client.app.store, &id, "title-card", true)
                .as_deref(),
            Some(wanted)
        );
        let answer = client.get(&format!("/api/projects/{id}/effects")).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
        assert_eq!(answer.json()["effects"][0]["key"], wanted);
    }
}

// ── Files, by key ──

#[tokio::test]
async fn an_effects_files_are_served_by_this_starts_key_alone() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = project(&client, "Served", 320, 180, false).await;
    let dir = folder(&client, &id, "title-card");
    std::fs::write(
        dir.join("scene.html"),
        "<!doctype html><html><body><p id=marker>hello effect</p></body></html>",
    )
    .unwrap();
    std::fs::write(dir.join("data.json"), r#"{"a":1}"#).unwrap();
    let key = client.app.effects.key.clone();
    let page = format!("/api/effects/{key}/{id}/title-card/scene.html");

    // A page with no origin (its sandbox) and no token: its own files alone.
    let sandboxed = client
        .send(common::bare(
            Method::GET,
            &page,
            &[("host", HOST), ("origin", "null")],
        ))
        .await;
    assert_eq!(sandboxed.status, StatusCode::OK, "{}", sandboxed.text());
    let text = sandboxed.text();
    assert!(text.contains("hello effect"));
    assert!(text.contains("__edit"), "the runtime is put into the page");
    assert!(sandboxed
        .header("content-security-policy")
        .is_some_and(|policy| policy.contains("default-src")));
    let data = client
        .send(common::bare(
            Method::GET,
            &format!("/api/effects/{key}/{id}/title-card/data.json"),
            &[("host", HOST)],
        ))
        .await;
    assert_eq!(data.status, StatusCode::OK, "{}", data.text());
    assert_eq!(data.text(), r#"{"a":1}"#);

    // It hands a render's pictures back to that render alone, and posts nowhere else.
    for (path, answer) in [
        (
            format!("{key}/{id}/title-card/edit-pixels/0123/7"),
            StatusCode::NOT_FOUND,
        ),
        (
            format!("{key}/{id}/title-card/data.json"),
            StatusCode::FORBIDDEN,
        ),
        (
            format!("0123456789abcdef0123456789abcdef/{id}/title-card/edit-pixels/0123/7"),
            StatusCode::FORBIDDEN,
        ),
    ] {
        let posted = client
            .send(common::bare(
                Method::POST,
                &format!("/api/effects/{path}"),
                &[("host", HOST), ("origin", "null")],
            ))
            .await;
        assert_eq!(posted.status, answer, "{path}: {}", posted.text());
    }

    // Another start's key, another path or a way out of the folder: nothing.
    let wrong = client
        .send(common::bare(
            Method::GET,
            &format!("/api/effects/0123456789abcdef0123456789abcdef/{id}/title-card/scene.html"),
            &[("host", HOST), ("origin", "null")],
        ))
        .await;
    assert_ne!(wrong.status, StatusCode::OK);
    assert!(!wrong.text().contains("hello effect"));
    let tokenless = client
        .send(common::bare(
            Method::GET,
            &format!("/api/projects/{id}"),
            &[("host", HOST), ("origin", "null")],
        ))
        .await;
    assert_ne!(tokenless.status, StatusCode::OK);
    let outside = client
        .send(common::bare(
            Method::GET,
            &format!("/api/effects/{key}/{id}/title-card/..%2F..%2Fproject.json"),
            &[("host", HOST)],
        ))
        .await;
    assert_eq!(outside.status, StatusCode::NOT_FOUND);
    let missing = client
        .send(common::bare(
            Method::GET,
            &format!("/api/effects/{key}/{id}/title-card/nothing.png"),
            &[("host", HOST)],
        ))
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    let stranger = client
        .send(common::bare(
            Method::GET,
            &format!("/api/effects/{key}/{id}/title-card/scene.html"),
            &[("host", "evil.example:7700")],
        ))
        .await;
    assert_ne!(stranger.status, StatusCode::OK);
}

// ── Map tiles, through a mock relay ──

async fn tiles_relay() -> String {
    let router = Router::new().route(
        "/v1/3dtiles/{*rest}",
        get(|uri: axum::http::Uri| async move {
            (
                [(header::CONTENT_TYPE, "model/gltf-binary")],
                format!("tile {}", uri.path()),
            )
                .into_response()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    base
}

#[tokio::test]
async fn map_tiles_are_forwarded_to_the_relay() {
    let home = Home::new();
    let client = Client::open(&home);
    let base = tiles_relay().await;
    let app = &client.app;
    app.accounts.configure(|settings| {
        settings.url = base.clone();
        settings.relay_token = Some("tiles-test".to_owned());
        settings.open_browser = false;
        settings.desktop_notices = false;
    });
    app.relay.set_url(&base);
    app.relay.set_unchecked_wait(Duration::from_millis(0));

    let tile = client
        .get("/v1/3dtiles/datasets/a/files/b.glb?session=s1&key=k")
        .await;
    assert_eq!(tile.status, StatusCode::OK, "{}", tile.text());
    assert_eq!(tile.text(), "tile /v1/3dtiles/datasets/a/files/b.glb");
    assert_eq!(tile.header("content-type"), Some("model/gltf-binary"));

    // A map effect's page asks for them inside its own folder.
    let id = project(&client, "Map", 320, 180, false).await;
    let dir = folder(&client, &id, "city-map");
    std::fs::write(dir.join("scene.html"), "<!doctype html><p>map</p>").unwrap();
    let key = client.app.effects.key.clone();
    let inside = client
        .send(common::bare(
            Method::GET,
            &format!(
                "/api/effects/{key}/{id}/city-map/edit-map/v1/3dtiles/datasets/c.glb?session=s2"
            ),
            &[("host", HOST), ("origin", "null")],
        ))
        .await;
    assert_eq!(inside.status, StatusCode::OK, "{}", inside.text());
    assert_eq!(inside.text(), "tile /v1/3dtiles/datasets/c.glb");
}

// ── Rendering ──

const FAST_SCENE: &str = r#"{"width": 2, "height": 2, "fps": 1, "duration": 1, "background": [0.0, 0.0, 1.0, 1.0],
  "layers": [{"kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "from": 0.5}]}"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agent_preview_draws_live_unless_the_finished_render_was_requested() {
    if !gpu() || common::ffmpeg().is_none() {
        return;
    }
    let home = Home::new();
    let client = Client::open(&home);
    let id = project(&client, "Preview", 320, 180, false).await;
    let dir = folder(&client, &id, "title-card");
    std::fs::write(dir.join("scene.json"), FAST_SCENE).unwrap();
    placed(&client, &id, "title-card", 30).await;
    let app = &client.app;
    let preview = |args| {
        edit_server::mcp::call(
            app,
            "render_frame",
            args,
            Some(id.clone()),
            edit_server::mcp::Caller::in_app(),
        )
    };
    let has_picture = |answer: &[Content]| {
        answer
            .iter()
            .any(|part| matches!(part, Content::Image { data, .. } if !data.is_empty()))
    };
    // A viewer waiting on footage holds back the background render, never a live look.
    app.blocks
        .set_timing(|t| t.viewer_rest = Duration::from_secs(60));
    client.app.blocks.note_viewer_miss();
    let hide = |hidden| {
        app.store
            .update(&id, "test", |project| {
                for track in &mut project.tracks {
                    track.hidden = hidden;
                }
                Ok(())
            })
            .unwrap();
    };
    hide(true);
    let hidden = preview(json!({"frame": 5, "wait_for_effects": true}))
        .await
        .unwrap();
    assert!(has_picture(&hidden));
    assert!(!words(&hidden).contains("LIVE:"), "{}", words(&hidden));
    assert!(media_of(&client, &id, "title-card").effect_key.is_none());
    hide(false);
    let live = preview(json!({"frame": 5})).await.unwrap();
    assert!(
        words(&live).contains("LIVE: title-card"),
        "{}",
        words(&live)
    );
    assert!(has_picture(&live));
    let need = app.effects.needed(&app.store, &id).pop().unwrap();
    assert!(app
        .effects
        .renders
        .running(&id, &need.name, &need.current.unwrap().key)
        .is_none());

    app.blocks.set_timing(|t| t.viewer_rest = Duration::ZERO);
    let rendered = preview(json!({"frame": 20, "wait_for_effects": true}))
        .await
        .unwrap();
    assert!(!words(&rendered).contains("LIVE:"), "{}", words(&rendered));
    assert!(media_of(&client, &id, "title-card").effect_key.is_some());
    assert!(has_picture(&rendered));
}

// The full list includes unplaced graphics. A scoped readiness check must still report a
// placed graphic with no local code, and recognize the old render key until the code changes.
#[tokio::test]
async fn graphic_status_checks_only_the_requested_part_of_the_timeline() {
    if common::ffmpeg().is_none() {
        return;
    }
    let home = Home::new();
    let client = Client::open(&home);
    let id = project(&client, "Scope", 320, 180, false).await;
    let app = &client.app;
    for name in ["card", "unused"] {
        let dir = folder(&client, &id, name);
        std::fs::write(dir.join("scene.json"), FAST_SCENE).unwrap();
    }
    for (name, start) in [("card", 0), ("away", 30)] {
        let media = added_unseen(&client, &id, name, 1.).await;
        place_at(&client, &id, name, &media, start, 30).await;
    }
    let all = app.effects.list(&app.store, &id);
    assert_eq!(
        all.iter()
            .map(|effect| effect.name.as_str())
            .collect::<Vec<_>>(),
        ["card", "unused"]
    );
    let needs = app.effects.needed(&app.store, &id);
    assert_eq!(needs.len(), 2);
    assert_eq!(needs[0].current.as_ref(), Some(&all[0]));
    assert_eq!(needs[1].name, "away");
    assert!(needs[1].current.is_none() && !needs[1].fresh);
    let only = std::collections::HashSet::from(["card".to_owned(), "unused".to_owned()]);
    let pending = || effects::ready::unready(app, &id, Some(&only));
    assert_eq!(pending().await.unwrap().len(), 1);
    let old = all[0].old.clone();
    app.store
        .update(&id, "test", move |project| {
            let card = project
                .media
                .iter_mut()
                .find(|m| m.effect.as_deref() == Some("card"))
                .unwrap();
            card.effect_key = Some(old);
            Ok(())
        })
        .unwrap();
    assert!(pending().await.unwrap().is_empty());
    std::fs::write(
        folder(&client, &id, "card").join("scene.json"),
        format!("{FAST_SCENE}\n"),
    )
    .unwrap();
    let changed = pending().await.unwrap();
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].name, "card");
    assert_ne!(changed[0].current.as_ref().unwrap().key, all[0].key);
}

/// An effect of text and solids is drawn by Edit's compositor: live in `/frame/{n}` before its render, then rendered
/// and placed by the render route, its frames then the render's. The routes' refusals and the effect tools with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fast_effect_is_drawn_live_then_rendered_by_edits_compositor() {
    if !gpu() || common::ffmpeg().is_none() {
        return;
    }
    let home = Home::new();
    let client = Client::open(&home);
    let id = project(&client, "Fast", 320, 180, false).await;
    let dir = folder(&client, &id, "title-card");
    std::fs::write(dir.join("scene.json"), FAST_SCENE).unwrap();
    let media = placed(&client, &id, "title-card", 30).await;
    assert!(media_of(&client, &id, "title-card").effect_key.is_none());

    // Before its render: drawn live from its code, so never kept by the page.
    let early = client.get(&format!("/api/projects/{id}/frame/5?v=1")).await;
    assert_eq!(early.status, StatusCode::OK, "{}", early.text());
    assert!(
        near(middle(&early.bytes), [0, 0, 255]),
        "{:?}",
        middle(&early.bytes)
    );
    assert_eq!(early.header("cache-control"), None);
    let late = client
        .get(&format!("/api/projects/{id}/frame/20?v=1"))
        .await;
    assert!(
        near(middle(&late.bytes), [255, 0, 0]),
        "{:?}",
        middle(&late.bytes)
    );

    // The routes' refusals.
    let nowhere = client
        .post(
            &format!("/api/projects/{id}/effects/render"),
            json!({ "name": "nope" }),
        )
        .await;
    assert_eq!(nowhere.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        nowhere.json()["error"],
        "the nope effect isn't on the timeline"
    );
    let unknown = client
        .post("/api/projects/nothing-here/effects/render", json!({}))
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    let cancelled = client
        .post(
            &format!("/api/projects/{id}/effects/cancel"),
            json!({ "name": "nope" }),
        )
        .await;
    assert_eq!(cancelled.json(), json!({ "cancelled": 0 }));

    let started = client
        .post(
            &format!("/api/projects/{id}/effects/render"),
            json!({ "name": "title-card" }),
        )
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.text());
    let started = started.json();
    assert!(
        started["started"] == json!(["title-card"])
            || started["rendering"] == json!(["title-card"]),
        "{started}"
    );
    let done = rendered(&client, &id, "title-card").await;
    assert_eq!(done.id, media);
    assert!(Path::new(&done.path).exists());
    assert!(!done.stacked_alpha, "its background makes it opaque");
    assert_eq!((done.width, done.height), (320, 180));
    let probe = edit_engine::media::probe(Path::new(&done.path)).unwrap();
    assert!((probe.duration - 1.0).abs() < 0.1, "{}", probe.duration);

    // Rendered: the render is what's drawn, and a page may keep it.
    let after = client
        .get(&format!("/api/projects/{id}/frame/20?v=1"))
        .await;
    assert!(
        near(middle(&after.bytes), [255, 0, 0]),
        "{:?}",
        middle(&after.bytes)
    );
    assert!(after.header("cache-control").is_some());
    let again = client
        .post(&format!("/api/projects/{id}/effects/render"), json!({}))
        .await
        .json();
    assert_eq!(again["fresh"], json!(["title-card"]));
    assert_eq!(again["started"], json!([]));

    // The tools.
    let looked = tool(
        &client,
        &id,
        "look_at_effect",
        json!({ "name": "title-card", "beside": { "media_id": "x" } }),
    )
    .await;
    assert!(looked.unwrap_err().contains("beside.media_id: no media x"));
    let versions = tool(
        &client,
        &id,
        "effect_versions",
        json!({ "name": "title-card" }),
    )
    .await;
    assert!(versions.unwrap_err().contains("signed in"));
    // make_sound is here since Slice 6a-5: an effect with no sound.html is told to write one.
    let sound = tool(&client, &id, "make_sound", json!({ "name": "boom" })).await;
    assert!(sound
        .unwrap_err()
        .starts_with("effects/boom/ has no sound.html"));
    std::fs::write(dir.join("notes.txt"), "x".repeat(1500)).unwrap();
    let kept = tool(
        &client,
        &id,
        "remove_effect_files",
        json!({ "name": "title-card", "paths": ["scene.json"] }),
    )
    .await;
    assert!(kept.unwrap_err().contains("is the effect itself"));
    let removed = tool(
        &client,
        &id,
        "remove_effect_files",
        json!({ "name": "title-card", "paths": ["./notes.txt"] }),
    )
    .await
    .unwrap();
    assert_eq!(
        words(&removed),
        "Taken out of effects/title-card/: notes.txt (2 KB). Look at it again if its page used one; save_to_library keeps it as its next version, without them."
    );
    assert!(!dir.join("notes.txt").exists());
    assert!(tool(&client, &id, "add_effect", json!({}))
        .await
        .unwrap_err()
        .contains("name is required"));
    let picture = tool(
        &client,
        &id,
        "effect_picture",
        json!({ "name": "title-card", "media_id": media }),
    )
    .await;
    assert!(picture.unwrap_err().contains("is an effect itself"));
    assert_eq!(effect_tools::TOOLS.len(), 20);
    assert!(effect_tools::TOOLS
        .iter()
        .any(|(name, _)| *name == "effect_settings"));
}

/// Project `id`'s export once it's in one of `states`.
async fn export_in(client: &Client, id: &str, states: &[&str]) -> Value {
    let started = Instant::now();
    loop {
        let now = client.get(&format!("/api/projects/{id}/export")).await;
        let now = now.json()["export"].clone();
        if states.iter().any(|state| now["state"] == *state) {
            return now;
        }
        assert!(started.elapsed() < PATIENCE, "never {states:?}: {now}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_export_waiting_on_disk_keeps_its_slot_and_resumes_once() {
    if !gpu() || common::ffmpeg().is_none() {
        return;
    }
    let home = Home::new();
    let output = home.path().join("saved.mp4");
    let client = Client::open(&home);
    let id = project(&client, "Restart", 320, 180, false).await;
    let dir = folder(&client, &id, "title-card");
    std::fs::write(dir.join("scene.json"), FAST_SCENE).unwrap();
    placed(&client, &id, "title-card", 30).await;
    let args = json!({"graphics":true,"options":{"format":"h264"},"output":output,"extra":{}});
    let key = client.app.jobs.begin(
        "export",
        &id,
        args.as_object().unwrap().clone(),
        "",
        Some("waiting for its graphics"),
    );
    let old = client.app.jobs.get(&key).unwrap();
    drop(client);

    let client = Client::open(&home);
    let api = format!("/api/projects/{id}/export");
    let second = client
        .post(&api, json!({"path":home.path().join("wrong.mp4")}))
        .await;
    assert_eq!(second.status, StatusCode::BAD_REQUEST, "{}", second.text());
    assert!(
        second.text().contains("waiting for its graphics"),
        "{}",
        second.text()
    );
    assert_eq!(client.app.jobs.get(&key).unwrap().args, old.args);
    client
        .app
        .jobs
        .resume(edit_server::exports::resumers(&client.app))
        .await;
    let result = export_in(&client, &id, &["done", "failed"]).await;
    assert_eq!(result["state"], "done", "{result}");
    assert_eq!(result["path"], json!(output));
    assert!(output.is_file());
    assert!(client.app.jobs.get(&key).is_none());
    assert!(!client.app.exports.running().contains(&id));
    assert_eq!(
        client.app.exports.list(client.app.store.home(), &id).len(),
        1
    );
    let resume = edit_server::exports::resumers(&client.app)
        .remove("export")
        .unwrap();
    assert!(resume(old).await.is_ok());
    assert!(client.app.jobs.get(&key).is_none());
    assert_eq!(
        client.app.exports.list(client.app.store.home(), &id).len(),
        1
    );
    client.app.jobs.stop();
}

/// An export never goes out with a clear picture where a graphic is: it waits for the render, saying so, and takes the
/// edit the render landed in; one that can't be made fails in words; Cancel ends the wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_export_waits_for_its_graphics_and_fails_in_words_when_one_cant_be_made() {
    if !gpu() || common::ffmpeg().is_none() {
        return;
    }
    let home = Home::new();
    let client = Client::open(&home);
    let mut made = Vec::new();
    for name in ["Waits", "Elsewhere", "Cancelled"] {
        let id = project(&client, name, 320, 180, false).await;
        let dir = folder(&client, &id, "title-card");
        std::fs::write(dir.join("scene.json"), FAST_SCENE).unwrap();
        placed(&client, &id, "title-card", 30).await;
        made.push((id, dir));
    }
    let export = |id: &str| {
        let path = format!("/api/projects/{id}/export");
        let options =
            json!({"options":{"format":"h264"}, "path":home.path().join(format!("{id}.mp4"))});
        let client = &client;
        async move { client.post(&path, options).await }
    };

    let (id, _) = &made[0];
    let asked = export(id).await;
    assert_eq!(asked.status, StatusCode::OK, "{}", asked.text());
    assert_eq!(asked.json()["started"], true, "{}", asked.text());
    let done = export_in(&client, id, &["done", "failed"]).await;
    assert_eq!(done["state"], "done", "{done}");
    assert!(std::path::Path::new(done["path"].as_str().unwrap()).is_file());
    assert!(media_of(&client, id, "title-card").effect_key.is_some());

    // Whoever starts one: the edit itself is refused while a graphic was never rendered.
    let (id, dir) = &made[1];
    let edit = (*client.app.store.get(id).unwrap().project).clone();
    let parsed = edit_server::exports::options_of(None).unwrap();
    let refused = edit_server::exports::start(
        &client.app,
        edit,
        parsed,
        &home.path().join("x.mp4"),
        edit_server::exports::Extra::default(),
        None,
    );
    let refused = refused.unwrap_err();
    assert!(refused.contains("title-card"), "{refused}");
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(export(id).await.status, StatusCode::OK);
    let failed = export_in(&client, id, &["done", "failed"]).await;
    assert_eq!(failed["state"], "failed", "{failed}");
    assert!(
        failed["error"]
            .as_str()
            .unwrap()
            .contains("made on another computer and never rendered there"),
        "{failed}"
    );

    // Nothing renders any more: it waits until its Cancel, and a second one is refused meanwhile.
    client.app.effects.renders.stop();
    let (id, _) = &made[2];
    assert_eq!(export(id).await.status, StatusCode::OK);
    let waits = export_in(&client, id, &["queued"]).await;
    assert_eq!(
        waits["waiting"],
        "waiting for a graphic to render: title-card"
    );
    let key = edit_server::jobs::key_of("export", id, "");
    let held = client.app.jobs.get(&key).unwrap();
    assert!(edit_server::exports::graphics_wait(&held));
    assert_eq!(held.args["output"], waits["path"]);
    let second = export(id).await;
    assert_eq!(second.status, StatusCode::BAD_REQUEST);
    assert!(
        second.text().contains("waiting for its graphics"),
        "{}",
        second.text()
    );
    let cancelled = client
        .post(&format!("/api/projects/{id}/export/cancel"), json!({}))
        .await;
    assert_eq!(cancelled.json(), json!({ "cancelled": true }));
    export_in(&client, id, &["cancelled"]).await;
    assert!(client.app.jobs.get(&key).is_none());
    let resume = edit_server::exports::resumers(&client.app)
        .remove("export")
        .unwrap();
    assert!(resume(held).await.is_ok());
    assert!(client.app.jobs.get(&key).is_none());
}

/// A mock edit-webkit: the helper's protocol (JSON lines) with every frame a solid colour, and each op it was asked
/// noted in `ops.log` beside it.
const MOCK_WEBKIT: &str = r#"#!/usr/bin/env python3
import base64, json, os, struct, sys, zlib
width, height = int(sys.argv[1]), int(sys.argv[2])
log = os.path.join(os.path.dirname(os.path.abspath(__file__)), "ops.log")
late_alpha = False
def png(w, h, rgba):
    raw = b"".join(b"\x00" + bytes(rgba) * w for _ in range(h))
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xffffffff)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b"")
def say(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()
for line in sys.stdin:
    message = json.loads(line)
    ask, op = message.get("id"), message.get("op")
    with open(log, "a") as noted:
        noted.write(op + "\n")
    if op == "eval":
        expression = message["expression"]
        if expression == "1":
            say({"id": ask, "value": 1})
        elif "waiting()" in expression:
            say({"id": ask, "value": {"quiet": 0, "unheard": 0, "errors": [], "done": {"duration": 1, "seek": True, "longest": 0}}})
        elif "problems" in expression:
            say({"id": ask, "value": {"problems": [], "errors": []}})
        else:
            say({"id": ask, "value": None})
    elif op == "load":
        late_alpha = "fade-card" in message["url"]
        say({"id": ask, "ok": True})
        say({"event": "load"})
    elif op == "frames":
        for index in message["indexes"]:
            data = png(width, height, (0, 200, 0, 255))
            with open(os.path.join(message["dir"], "frame-%05d.png" % index), "wb") as out:
                out.write(data)
            say({"id": ask, "frame": index, "bytes": len(data), "alpha": False, "seek_ms": 1, "shot_ms": 1, "write_ms": 1})
        say({"id": ask, "ok": True})
    elif op == "stream-rgba":
        with open(message["fifo"], "wb") as pipe:
            for index in message["indexes"]:
                alpha = late_alpha and index >= 12
                if alpha and message["stopOnAlpha"]:
                    say({"id": ask, "restack": True})
                    break
                data = bytes((0, 200, 0, 96 if alpha else 255)) * (width * height)
                pipe.write(data)
                pipe.flush()
                say({"id": ask, "frame": index, "bytes": len(data), "alpha": alpha, "seek_ms": 1, "shot_ms": 1, "write_ms": 1})
            else:
                say({"id": ask, "ok": True})
    elif op == "encode":
        # A Mac's helper makes the chunk's video itself (VideoToolbox there; FFmpeg's libx264 here), BT.709 as it does.
        import subprocess
        for index in message["indexes"]:
            say({"id": ask, "frame": index, "bytes": 0, "alpha": False, "seek_ms": 1, "shot_ms": 1, "write_ms": 1})
        subprocess.run(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", "color=c=0x00c800:s=%dx%d:r=%s,format=rgb24" % (width, height, message["rate"]),
            "-frames:v", str(len(message["indexes"])), "-vf", "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709",
            "-c:v", "libx264", "-f", "mp4", message["out"]], check=True)
        say({"id": ask, "ok": True, "restack": False})
    elif op == "shot":
        say({"id": ask, "data": base64.b64encode(png(width, height, (0, 200, 0, 255))).decode()})
    elif op == "alpha":
        say({"id": ask, "alpha": False})
    else:
        say({"id": ask, "ok": True})
"#;

fn python() -> bool {
    std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|done| done.status.success())
}

/// An effect's page rendered in WebKit: the helper draws its frames, FFmpeg makes the video, and it's placed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_is_rendered_in_webkit() {
    if !python() || common::ffmpeg().is_none() {
        eprintln!("skipped: no python3 or FFmpeg here");
        return;
    }
    let home = Home::new();
    let client = Client::open(&home);
    let helper_dir = tempfile::tempdir().unwrap();
    let helper = helper_dir.path().join("edit-webkit");
    common::program::test_program(&helper, MOCK_WEBKIT);
    // The mock draws flat colours without a GPU. An unrelated render can hold all slots
    // for longer than this test's deadline, on both the live frame and the render.
    client.app.effects.browsers.allow_gpu(false);
    client.app.effects.browsers.use_webkit(Some(helper.clone()));

    let id = project(&client, "WebKit", 320, 180, false).await;
    let dir = folder(&client, &id, "green-card");
    // This fixture exercises map routing on Linux. The mock draws without loading Cesium or tiles.
    let map = if cfg!(target_os = "linux") {
        r#"<script src="edit-map/map.js"></script>"#
    } else {
        ""
    };
    std::fs::write(
        dir.join("scene.html"),
        format!("<!doctype html>{map}<body style=background:#0c0><script>window.duration = 1; window.seek = () => {{}};</script></body>"),
    )
    .unwrap();
    let media = added_unseen(&client, &id, "green-card", 1.0).await;
    place(&client, &id, "green-card", &media, 30).await;

    let live = client.get(&format!("/api/projects/{id}/frame/10")).await;
    assert_eq!(live.status, StatusCode::OK, "{}", live.text());
    assert!(near(middle(&live.bytes), [0, 200, 0]));
    let ops = std::fs::read_to_string(helper_dir.path().join("ops.log")).unwrap();
    assert!(ops.lines().any(|op| op == "shot"), "{ops}");

    let started = client
        .post(&format!("/api/projects/{id}/effects/render"), json!({}))
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.text());
    assert_eq!(started.json()["started"], json!(["green-card"]));
    let done = rendered(&client, &id, "green-card").await;
    assert!(!done.stacked_alpha);
    let ops = std::fs::read_to_string(helper_dir.path().join("ops.log")).unwrap();
    assert!(ops.lines().any(|op| op == "load"), "{ops}");
    // A Mac's helper makes the video itself; Linux streams raw frames into FFmpeg.
    let drew = if cfg!(target_os = "macos") {
        "encode"
    } else {
        "stream-rgba"
    };
    assert!(ops.lines().any(|op| op == drew), "{ops}");
    assert!(!ops.lines().any(|op| op == "frames"), "{ops}");
    let frame = client.get(&format!("/api/projects/{id}/frame/10")).await;
    assert!(
        near(middle(&frame.bytes), [0, 200, 0]),
        "{:?}",
        middle(&frame.bytes)
    );
    // #147. A replacement that failed its probe must not erase the
    // render already playing. A finished replacement can then be placed
    // from staging without asking the helper to draw again.
    let ops = std::fs::read_to_string(helper_dir.path().join("ops.log")).unwrap();
    let current = std::path::Path::new(&done.path);
    let before = std::fs::read(current).unwrap();
    let key = done.effect_key.as_deref().unwrap();
    let staged = current
        .parent()
        .unwrap()
        .join(format!(".green-card-{key}.replacing"));
    std::fs::create_dir_all(&staged).unwrap();
    let replacement = staged.join(current.file_name().unwrap());
    for valid in [false, true] {
        std::fs::write(
            &replacement,
            if valid {
                before.as_slice()
            } else {
                b"broken video"
            },
        )
        .unwrap();
        let answer = client
            .post(
                &format!("/api/projects/{id}/effects/render"),
                json!({"name":"green-card","force":true}),
            )
            .await;
        assert_eq!(answer.json()["started"], json!(["green-card"]));
        let started = Instant::now();
        while client
            .app
            .effects
            .renders
            .running(&id, "green-card", key)
            .is_some()
        {
            assert!(started.elapsed() < Duration::from_secs(30));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(std::fs::read(current).unwrap(), before);
        assert_eq!(media_of(&client, &id, "green-card").path, done.path);
        assert_eq!(staged.exists(), !valid);
        assert!(!replacement.exists());
    }
    assert_eq!(
        std::fs::read_to_string(helper_dir.path().join("ops.log")).unwrap(),
        ops
    );
    // Nothing left of its frames beside the render.
    let renders = home.path().join("uploads");
    let leftovers: Vec<PathBuf> = walk(&renders)
        .into_iter()
        .filter(|path| path.to_string_lossy().contains(".frames"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    #[cfg(target_os = "linux")]
    {
        // A late transparent frame must restart the chunk, including the opaque frames before it.
        let id = project(&client, "WebKit alpha", 320, 180, false).await;
        let dir = folder(&client, &id, "fade-card");
        std::fs::write(
            dir.join("scene.html"),
            "<!doctype html><script>window.duration = 1; window.seek = () => {};</script>",
        )
        .unwrap();
        let media = added_unseen(&client, &id, "fade-card", 1.0).await;
        place(&client, &id, "fade-card", &media, 30).await;
        let started = client
            .post(&format!("/api/projects/{id}/effects/render"), json!({}))
            .await;
        assert_eq!(started.json()["started"], json!(["fade-card"]));
        let done = rendered(&client, &id, "fade-card").await;
        assert!(done.stacked_alpha);
        let probe = edit_engine::probe::info(Path::new(&done.path)).unwrap();
        assert_eq!(probe.selected("v:0").unwrap().nb_frames, Some(30));
        let restack = std::fs::read_to_string(helper_dir.path().join("ops.log")).unwrap();
        assert_eq!(
            restack
                .strip_prefix(&ops)
                .unwrap()
                .lines()
                .filter(|op| *op == "stream-rgba")
                .count(),
            2,
            "{restack}"
        );
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        found.push(entry.path());
        if entry.path().is_dir() {
            found.extend(walk(&entry.path()));
        }
    }
    found
}

/// A page drawing a video it hides, as every footage effect does: its picture in a canvas, frame by frame.
const FOOTAGE_PAGE: &str = r##"<!doctype html><html><head><style>html,body{margin:0;background:#000}canvas{position:absolute;left:0;top:0}video{display:none}</style></head>
<body><canvas id="c" width="1280" height="720"></canvas><video id="v" muted playsinline preload="auto" src="clip.mp4"></video><script>
const v = document.getElementById("v"), c = document.getElementById("c").getContext("2d");
window.duration = 2;
window.ready = new Promise((done) => (v.readyState >= 2 ? done() : v.addEventListener("loadeddata", done, { once: true })));
window.seek = (t) => new Promise((done) => {
  const draw = () => { c.drawImage(v, 0, 0, 1280, 720); done(); };
  if (Math.abs(v.currentTime - t) < 0.0005 && v.readyState >= 2) return draw();
  v.addEventListener("seeked", draw, { once: true });
  v.currentTime = t;
});
</script></body></html>"##;

/// Each frame's PSNR of video `a` against `b` (dB, 100 for the same picture).
fn psnrs(a: &Path, b: &Path) -> Vec<f64> {
    let stats = a.with_extension("psnr.log");
    let done = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(a)
        .arg("-i")
        .arg(b)
        .arg("-lavfi")
        .arg(format!("[0:v][1:v]psnr=stats_file={}", stats.display()))
        .args(["-f", "null", "-"])
        .output()
        .unwrap();
    assert!(
        done.status.success(),
        "{}",
        String::from_utf8_lossy(&done.stderr)
    );
    std::fs::read_to_string(&stats)
        .unwrap()
        .lines()
        .filter_map(|line| line.split("psnr_avg:").nth(1))
        .map(|rest| match rest.split_whitespace().next() {
            Some("inf") => 100.0,
            Some(value) => value.parse().unwrap(),
            None => 0.0,
        })
        .collect()
}

/// An effect over footage rendered in Linux's own WebKit (off the card: its page has no WebGL) shows the clip's own
/// frame on every frame, as does Chrome (Dec 18: WebKitGTK loaded no video in its offscreen
/// window, and drew one its page hides as nothing, so every footage effect was drawn in Chrome at a third the speed).
/// Skips without a display, the helper, Chrome, FFmpeg's x264, or an H.264 decoder for WebKit (gst-libav).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn footage_is_drawn_in_webkit_as_in_chrome() {
    if !cfg!(target_os = "linux") || common::ffmpeg().is_none() {
        return;
    }
    let home = Home::new();
    let server = edit_server::serve(home.config()).await.unwrap();
    let app = Arc::clone(&server.app);
    app.effects.browsers.allow_gpu(false);
    let Some(helper) = app.effects.browsers.webkit_helper() else {
        eprintln!("skipped: no edit-webkit here");
        return;
    };
    if !app.effects.browsers.has_chrome() {
        eprintln!("skipped: no Chrome here");
        return;
    }
    app.effects.browsers.use_webkit(Some(helper));
    let decodes = {
        let browsers = Arc::clone(&app.effects.browsers);
        tokio::task::spawn_blocking(move || {
            let opening = edit_server::browser::Opening {
                profile: "edit-test-",
                width: 64,
                height: 64,
                gpu: false,
                off_card: false,
                what: "Testing WebKit".to_owned(),
                webkit: true,
                spare: false,
            };
            let page = edit_server::browser::open(&browsers, &opening).ok()?;
            let answer = page
                .webkit()
                .and_then(|_| {
                    page.evaluate(
                        r#"document.createElement("video").canPlayType('video/mp4; codecs="avc1.64001e"')"#,
                        Duration::from_secs(10),
                    )
                    .ok()
                });
            page.close();
            answer
        })
        .await
        .unwrap()
    };
    if decodes
        .as_ref()
        .and_then(Value::as_str)
        .unwrap_or("")
        .is_empty()
    {
        eprintln!("skipped: WebKit doesn't start or plays no H.264 here ({decodes:?})");
        return;
    }
    let client = Client {
        router: edit_server::http::router(Arc::clone(&app)),
        token: app.api_token.clone().unwrap(),
        app: Arc::clone(&app),
    };
    let clip = home.path().join("clip.mp4");
    let made = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1280x720:rate=30",
            "-t",
            "2",
        ])
        .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "15"])
        .args([
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
        ])
        .arg(&clip)
        .output()
        .unwrap();
    if !made.status.success() {
        eprintln!("skipped: no x264 here");
        return;
    }
    let mut videos = Vec::new();
    for (engine, webkit) in [("WebKit", true), ("Chrome", false)] {
        if !webkit {
            app.effects.browsers.use_webkit(None);
        }
        let id = project(&client, &format!("Footage in {engine}"), 1280, 720, false).await;
        let dir = folder(&client, &id, "over-footage");
        std::fs::copy(&clip, dir.join("clip.mp4")).unwrap();
        std::fs::write(dir.join("scene.html"), FOOTAGE_PAGE).unwrap();
        let media = added_unseen(&client, &id, "over-footage", 2.0).await;
        place(&client, &id, "over-footage", &media, 60).await;
        let seen = Arc::new(parking_lot::Mutex::new(std::collections::BTreeSet::new()));
        let watching = {
            let (app, seen, id) = (Arc::clone(&app), Arc::clone(&seen), id.clone());
            tokio::spawn(async move {
                loop {
                    for running in effects::render::under_way(&app) {
                        let drawn_in = running["engine"].as_str().unwrap_or("");
                        if running["project"] == id.as_str() && !drawn_in.is_empty() {
                            seen.lock().insert(drawn_in.to_owned());
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
        };
        let started = client
            .post(&format!("/api/projects/{id}/effects/render"), json!({}))
            .await;
        assert_eq!(started.status, StatusCode::OK, "{}", started.text());
        let done = rendered(&client, &id, "over-footage").await;
        watching.abort();
        assert_eq!(
            seen.lock().iter().cloned().collect::<Vec<_>>(),
            vec![engine.to_owned()],
            "drawn in {engine} alone"
        );
        videos.push(PathBuf::from(done.path));
    }
    let worst = |all: &[f64]| all.iter().copied().fold(f64::MAX, f64::min);
    let webkit = psnrs(&videos[0], &clip);
    let chrome = psnrs(&videos[1], &clip);
    let between = psnrs(&videos[0], &videos[1]);
    let said = format!("against the clip, WebKit's: {webkit:?}\nChrome's: {chrome:?}\nWebKit's against Chrome's: {between:?}");
    assert!(
        webkit.len() == 60 && chrome.len() == 60 && between.len() == 60,
        "{said}"
    );
    // The clip's own frame scores 40–42 dB. An adjacent frame scores around 24 dB.
    assert!(worst(&webkit) > 35.0, "{said}");
    assert!(worst(&chrome) > 35.0, "{said}");
    assert!(worst(&between) > 35.0, "{said}");
    server.stop().await;
}

/// The Mac helper must draw each frame at its exact 30 fps start, including when the effect hides its video.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn footage_seeks_to_its_own_frame_on_mac() {
    use edit_server::browser::{self, Browsers, Opening};

    let Some(ffmpeg) = common::ffmpeg() else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let clip = home.path().join("clip.mp4");
    let made = std::process::Command::new(ffmpeg)
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "nullsrc=s=64x32:r=30,geq=lum='16+7*N':cb=128:cr=128",
            "-frames:v",
            "30",
            "-c:v",
            "libx264",
            "-bf",
            "0",
            "-movflags",
            "+faststart",
        ])
        .arg(&clip)
        .output()
        .unwrap();
    if !made.status.success() {
        eprintln!(
            "skipped: couldn't make H.264 fixture: {}",
            String::from_utf8_lossy(&made.stderr)
        );
        return;
    }
    let browsers = Arc::new(Browsers::new(home.path()));
    let router = Router::new()
        .route("/", get(|| async { axum::response::Html(FOOTAGE_PAGE) }))
        .route(
            "/clip.mp4",
            get(move |method: Method, headers: header::HeaderMap| {
                let clip = clip.clone();
                async move { edit_server::http::files::serve_file(&method, &headers, clip).await }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let frames = tokio::task::spawn_blocking(move || {
        let opening = Opening {
            profile: "edit-test-",
            width: 1280,
            height: 720,
            gpu: false,
            off_card: false,
            what: "Testing footage seeks in WebKit".to_owned(),
            webkit: true,
            spare: false,
        };
        let page = browser::open(&browsers, &opening).unwrap();
        assert!(
            page.webkit().is_some(),
            "the Mac WebKit helper must draw the footage"
        );
        let wait = Duration::from_secs(30);
        page.navigate(&url, wait).unwrap();
        page.evaluate(
            r#"(async () => {
                await window.ready;
                const sample = async (t) => {
                    await window.seek(t);
                    return c.getImageData(32, 16, 1, 1).data[0];
                };
                const reference = [];
                for (let i = 0; i < 30; i++) reference.push(await sample((i + 0.5) / 30));
                const exact = [];
                for (let i = 0; i < 30; i++) exact.push(await sample(i / 30));
                return { reference, exact };
            })()"#,
            wait,
        )
        .unwrap()
    })
    .await
    .unwrap();
    server.abort();
    let reference = frames["reference"].as_array().unwrap();
    assert_eq!(reference.len(), 30);
    assert!(
        reference
            .windows(2)
            .all(|pair| pair[0].as_u64() < pair[1].as_u64()),
        "{reference:?}"
    );
    assert_eq!(frames["exact"], frames["reference"]);
}

/// Cancelling a project's renders with nothing under way says none, and a body that isn't JSON is no name.
#[tokio::test]
async fn cancel_takes_any_body() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = project(&client, "Cancel", 320, 180, false).await;
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/projects/{id}/effects/cancel"))
        .header(header::HOST, HOST)
        .header("x-edit-token", &client.token)
        .body(Body::from("not json"))
        .unwrap();
    let answer = client.send(request).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    assert_eq!(answer.json(), json!({ "cancelled": 0 }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn effect_spec_edits_are_atomic_and_preview_with_the_same_renderer() {
    let home = Home::new();
    let server = edit_server::serve(home.config()).await.unwrap();
    let app = Arc::clone(&server.app);
    let client = Client {
        router: edit_server::http::router(Arc::clone(&app)),
        token: app.api_token.clone().unwrap(),
        app,
    };
    let id = project(&client, "Spec", 320, 180, false).await;
    let dir = folder(&client, &id, "card");
    let page = r##"<!doctype html><body style="margin:0"><script>
        const SETTINGS={title:'One', seconds:2, color:'#cc0000', image:null};
        window.duration=SETTINGS.seconds;
        window.ready=Promise.resolve();
        window.seek=()=>{ document.body.style.background=SETTINGS.color; document.body.textContent=SETTINGS.title; };
        </script></body>"##;
    std::fs::write(dir.join("scene.html"), page).unwrap();
    let before = tool(&client, &id, "effect_settings", json!({"name":"card"}))
        .await
        .unwrap();
    let view: Value = serde_json::from_str(&words(&before)).unwrap();
    assert_eq!(view["values"]["title"], "One");
    assert!(view["values"].get("color").is_none());
    assert!(
        !dir.join("spec.json").exists(),
        "a read must not migrate a saved project"
    );
    let still = effects::look::clear_still(&client.app, &id, "other").unwrap();
    let imported = edit_server::import::import_paths(
        &client.app,
        &id,
        &[still.to_string_lossy().into_owned()],
        false,
        "test",
    )
    .unwrap();
    let picture = json!({"media_id":imported.added[0]});
    for times in [json!([-1]), json!([]), json!([0, "invalid"])] {
        assert!(tool(
            &client,
            &id,
            "effect_settings",
            json!({
                "name":"card","values":{"title":"Should not be applied"},"times":times
            })
        )
        .await
        .is_err());
        assert_eq!(
            std::fs::read_to_string(dir.join("scene.html")).unwrap(),
            page
        );
    }
    for values in [
        json!({"image":picture,"seconds":-1}),
        json!({"image":"../bad.png"}),
        json!({"image":{"media_id":"nonexistent"}}),
        json!({"title":"Replaced","typo":true}),
    ] {
        assert!(tool(
            &client,
            &id,
            "effect_settings",
            json!({"name":"card","values":values})
        )
        .await
        .is_err());
        assert_eq!(
            std::fs::read_to_string(dir.join("scene.html")).unwrap(),
            page
        );
        assert_eq!(effects::files_in(&dir).unwrap().len(), 1);
    }
    let chrome = client.app.effects.browsers.has_chrome();
    client.app.effects.browsers.use_webkit(None);
    client.app.effects.browsers.allow_gpu(false);
    let times = chrome.then_some([0.5, 1.5]);
    let changed = tool(
        &client,
        &id,
        "effect_settings",
        json!({
            "name":"card","revision":view["revision"],
            "values":{"image":picture,"title":"Two","seconds":3,"color":"#0000cc"},
            "times":times
        }),
    )
    .await
    .unwrap();
    let values: Value =
        serde_json::from_slice(&std::fs::read(dir.join("values.json")).unwrap()).unwrap();
    assert!(dir.join(values["image"].as_str().unwrap()).is_file());
    assert_eq!(values["title"], "Two");
    assert!(dir.join("spec.json").is_file());
    let now = tool(&client, &id, "effect_settings", json!({"name":"card"}))
        .await
        .unwrap();
    let fresh: Value = serde_json::from_str(&words(&now)).unwrap();
    let edit = |title: &str| {
        tool(
            &client,
            &id,
            "effect_settings",
            json!({"name":"card","revision":fresh["revision"],"values":{"title":title}}),
        )
    };
    let (a, b) = tokio::join!(edit("A"), edit("B"));
    assert_ne!(a.is_ok(), b.is_ok(), "only one writer can win");
    let mut hand = values;
    hand["title"] = json!("From JSON");
    std::fs::write(dir.join("values.json"), hand.to_string()).unwrap();
    let old = std::fs::read_to_string(dir.join("scene.html")).unwrap();
    let message = tool(&client, &id, "look_at_effect", json!({"name":"card"}))
        .await
        .unwrap_err();
    assert!(message.contains("values.json"), "{message}");
    assert_eq!(
        std::fs::read_to_string(dir.join("scene.html")).unwrap(),
        old
    );
    tool(
        &client,
        &id,
        "effect_settings",
        json!({"name":"card","values":{}}),
    )
    .await
    .unwrap();
    assert!(std::fs::read_to_string(dir.join("scene.html"))
        .unwrap()
        .contains("From JSON"));

    let title = folder(&client, &id, "title");
    let scene = json!({"width":320,"height":180,"fps":30,"duration":3,
        "layers":[{"kind":"text","text":"Before"}]});
    std::fs::write(title.join("scene.json"), scene.to_string()).unwrap();
    tool(
        &client,
        &id,
        "effect_settings",
        json!({"name":"title","values":{"layers.0.text":"After"}}),
    )
    .await
    .unwrap();
    let updated = std::fs::read_to_string(title.join("scene.json")).unwrap();
    assert!(updated.contains("After"));
    assert!(title.join("spec.json").is_file());
    assert!(tool(
        &client,
        &id,
        "effect_settings",
        json!({"name":"title","values":{"width":321}})
    )
    .await
    .is_err());
    assert_eq!(
        std::fs::read_to_string(title.join("scene.json")).unwrap(),
        updated
    );

    // A pre-spec compositor effect that uses the same filename still works.
    let legacy = folder(&client, &id, "legacy-title");
    std::fs::write(legacy.join("scene.json"), scene.to_string()).unwrap();
    std::fs::write(legacy.join("values.json"), "user-owned").unwrap();
    tool(&client, &id, "add_effect", json!({"name":"legacy-title"}))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(legacy.join("values.json")).unwrap(),
        "user-owned"
    );
    assert!(!legacy.join("spec.json").exists());
    assert!(tool(
        &client,
        &id,
        "effect_settings",
        json!({"name":"legacy-title","values":{"duration":1}})
    )
    .await
    .is_err());
    if chrome {
        let pictures = changed
            .iter()
            .filter_map(|part| match part {
                Content::Image { data, .. } => Some(data),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(pictures.len(), 2, "{}", words(&changed));
        if let Some(ffmpeg) = common::ffmpeg() {
            let image = dir.parent().unwrap().join("preview.jpg");
            std::fs::write(&image, pictures[0]).unwrap();
            let frame = std::process::Command::new(ffmpeg)
                .arg("-i")
                .arg(image)
                .args(["-frames:v", "1", "-c:v", "png", "-f", "image2pipe", "-"])
                .output()
                .unwrap();
            assert!(
                frame.status.success(),
                "{}",
                String::from_utf8_lossy(&frame.stderr)
            );
            assert!(near(middle(&frame.stdout), [0, 0, 204]));
        }
        assert!(
            words(&changed).contains("3.00 s long"),
            "{}",
            words(&changed)
        );
    }
    server.stop().await;
}

/// A page that carries on without the WebGL it asked for (#205): never a picture without it, and why is said.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_refused_its_webgl_is_never_drawn_without_it() {
    let home = Home::new();
    let server = edit_server::serve(home.config()).await.unwrap();
    let app = Arc::clone(&server.app);
    if !app.effects.browsers.has_chrome() {
        return;
    }
    app.effects.browsers.use_webkit(None);
    app.effects.browsers.allow_gpu(false);
    let client = Client {
        router: edit_server::http::router(Arc::clone(&app)),
        token: app.api_token.clone().unwrap(),
        app,
    };
    let id = project(&client, "Graded", 320, 180, false).await;
    let page = |first: &str| {
        format!(
            "<!doctype html><canvas id=c width=320 height=180></canvas><script>\
             const canvas = document.getElementById('c'); {first}\
             const gl = canvas.getContext('webgl');\
             window.duration = 1; window.ready = Promise.resolve();\
             window.seek = (t) => {{ document.body.style.background = gl ? '#00cc00' : '#cc0000'; }};\
             </script>"
        )
    };
    let dir = folder(&client, &id, "grade");
    // A canvas already drawn on in 2D is given no WebGL, as every canvas is where the browser has none.
    std::fs::write(dir.join("scene.html"), page("canvas.getContext('2d');")).unwrap();
    let said = match tool(&client, &id, "look_at_effect", json!({ "name": "grade" })).await {
        Ok(parts) => words(&parts),
        Err(said) => said,
    };
    assert!(said.contains("no WebGL"), "{said}");
    server.stop().await;
}

/// A page looked at, added and rendered in Chrome (headless, over its DevTools pipe), from a server answering on a
/// port of its own as Edit's does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_is_looked_at_added_and_rendered_in_chrome() {
    if common::ffmpeg().is_none() {
        return;
    }
    let home = Home::new();
    let server = edit_server::serve(home.config()).await.unwrap();
    let app = Arc::clone(&server.app);
    if !app.effects.browsers.has_chrome() {
        eprintln!("skipped: no Chrome here");
        return;
    }
    app.effects.browsers.use_webkit(None);
    app.effects.browsers.allow_gpu(false);
    let client = Client {
        router: edit_server::http::router(Arc::clone(&app)),
        token: app.api_token.clone().unwrap(),
        app,
    };
    let id = project(&client, "Chrome", 320, 180, false).await;
    let dir = folder(&client, &id, "red-card");
    std::fs::write(
        dir.join("scene.html"),
        r##"<!doctype html><html><body style="margin:0;background:#c00"><script>
window.duration = 2;
window.typing = [[0.5, 1.25], [1.5, 1.4], "no"];
window.ready = Promise.resolve();
window.seek = (t) => { document.body.style.background = t < 1 ? "#cc0000" : "#0000cc"; };
</script></body></html>"##,
    )
    .unwrap();

    let looked = tool(
        &client,
        &id,
        "look_at_effect",
        json!({ "name": "red-card", "times": [0.5, 1.5] }),
    )
    .await
    .unwrap();
    let pictures = looked
        .iter()
        .filter(|content| matches!(content, Content::Image { data, .. } if !data.is_empty()))
        .count();
    assert_eq!(pictures, 2, "{}", words(&looked));
    assert!(
        words(&looked).contains("red-card: 2.00 s long."),
        "{}",
        words(&looked)
    );
    assert!(!words(&looked).contains("ERRORS"), "{}", words(&looked));
    assert!(
        !words(&looked).contains("BREAKS THE EFFECT CONTRACT"),
        "{}",
        words(&looked)
    );

    placed(&client, &id, "red-card", 60).await;
    assert!(dir.join("spec.json").is_file() && dir.join("values.json").is_file());
    let started = client
        .post(
            &format!("/api/projects/{id}/effects/render"),
            json!({ "name": "red-card" }),
        )
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.text());
    let done = rendered(&client, &id, "red-card").await;
    assert!(!done.stacked_alpha, "its page paints every pixel");
    assert_eq!(done.typing, [[0.5, 1.25]], "when its line types on");
    let first = client.get(&format!("/api/projects/{id}/frame/10")).await;
    assert!(
        near(middle(&first.bytes), [204, 0, 0]),
        "{:?}",
        middle(&first.bytes)
    );
    let second = client.get(&format!("/api/projects/{id}/frame/50")).await;
    assert!(
        near(middle(&second.bytes), [0, 0, 204]),
        "{:?}",
        middle(&second.bytes)
    );
    // Stopped in place, as the window's Quit stops it: its Chromes closed, and the frame renderer's GPU let go before
    // the process ends (NVIDIA's driver crashed at exit when it wasn't, S10).
    let app = Arc::clone(&client.app);
    server.stop().await;
    assert_eq!(app.effects.looks.count(), 0);
}

/// A scene of a title over a wall, its second line red from 4 s: `later` is what that line says.
fn title_page(later: &str) -> String {
    format!(
        r##"<!doctype html><html><body style="margin:0"><canvas id=c width=640 height=360></canvas><script>
const SETTINGS = {{ title: "THE CASE", later: "{later}" }};
window.duration = 8;
const ctx = c.getContext("2d");
const wall = new OffscreenCanvas(640, 360);
{{ const w = wall.getContext("2d"); w.fillStyle = "#203040"; w.fillRect(0, 0, 640, 360);
  for (let i = 0; i < 300; i += 1) {{ w.fillStyle = `rgba(255,255,255,${{Math.random() * 0.2}})`; w.fillRect(Math.random() * 640, Math.random() * 360, 9, 9); }} }}
window.ready = Promise.resolve();
window.seek = (t) => {{
  ctx.fillStyle = "#000"; ctx.fillRect(0, 0, 640, 360); ctx.drawImage(wall, 0, 0);
  ctx.save(); ctx.globalAlpha = Math.min(1, t); ctx.fillStyle = "#fff"; ctx.font = "700 60px Arimo"; ctx.fillText(SETTINGS.title, 60, 150); ctx.restore();
  if (t >= 4) {{ ctx.fillStyle = "#f33"; ctx.font = "700 60px Arimo"; ctx.fillText(SETTINGS.later, 60 + Math.max(0, 5 - t) * 40, 280); }}
}};
</script></body></html>"##
    )
}

/// A scene where every frame is another picture, `width` by `height`, `seconds` long. `counts`: it draws how often it
/// was asked, not when, as no effect may.
fn moving_page(width: u32, height: u32, seconds: u32, counts: bool) -> String {
    let at = if counts { "(asked += 1) / 4" } else { "t" };
    format!(
        r##"<!doctype html><html><body style="margin:0"><canvas id=c width={width} height={height}></canvas><script>
window.duration = {seconds};
const x = c.getContext("2d");
let asked = 0;
window.ready = Promise.resolve();
window.seek = (t) => {{
  const now = {at};
  x.setTransform({width} / 1920, 0, 0, {height} / 1080, 0, 0);
  const wash = x.createLinearGradient(0, 0, 1920, 1080);
  wash.addColorStop(0, "#112233"); wash.addColorStop(1, `hsl(${{now * 40}} 60% 40%)`);
  x.fillStyle = wash; x.fillRect(0, 0, 1920, 1080);
  for (let i = 0; i < 60; i += 1) {{ x.fillStyle = `hsla(${{i * 6 + now * 50}} 80% 60% / .5)`; x.beginPath(); x.arc(960 + Math.cos(i + now) * 600, 540 + Math.sin(i * 1.7 + now) * 400, 30 + i, 0, 7); x.fill(); }}
  x.fillStyle = "#fff"; x.font = "700 120px Arimo"; x.fillText(`THE CASE ${{t.toFixed(2)}}`, 200, 600);
}};
</script></body></html>"##
    )
}

/// An Edit that draws effects in Chrome without a card, `pages` browsers at most at once.
async fn drawing(home: &Home, pages: usize) -> Option<(Client, edit_server::Server)> {
    common::ffmpeg()?;
    let server = edit_server::serve(home.config()).await.unwrap();
    let app = Arc::clone(&server.app);
    if !app.effects.browsers.has_chrome() {
        eprintln!("skipped: no Chrome here");
        return None;
    }
    app.effects.browsers.use_webkit(None);
    app.effects.browsers.allow_gpu(false);
    app.effects.browsers.slots.set_capacity(pages);
    let client = Client {
        router: edit_server::http::router(Arc::clone(&app)),
        token: app.api_token.clone().unwrap(),
        app,
    };
    Some((client, server))
}

/// `page` rendered as effect `name` of project `id`, and how long that took.
async fn render_of(
    client: &Client,
    id: &str,
    name: &str,
    page: &str,
    frames: u32,
) -> (edit_core::Media, Duration) {
    let dir = folder(client, id, name);
    std::fs::write(dir.join("scene.html"), page).unwrap();
    placed(client, id, name, i64::from(frames)).await;
    let began = Instant::now();
    let started = client
        .post(
            &format!("/api/projects/{id}/effects/render"),
            json!({ "name": name }),
        )
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.text());
    let made = rendered(client, id, name).await;
    (made, began.elapsed())
}

/// What Edit has logged. Its file is whichever home's was opened last, and the other tests open theirs meanwhile.
fn said() -> String {
    edit_server::diag::lines(usize::MAX)
        .iter()
        .map(|line| format!("{}\n", line.message))
        .collect()
}

/// The pictures of a video, each by its hash.
fn pictures_of(path: &str) -> String {
    let out = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-i", path, "-f", "framemd5", "-"])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap()
}

/// Videos `a` and `b` show the same pictures, frame for frame: to the pixel, or on a Mac, whose video hardware doesn't
/// encode the same pictures to the same bytes each time, within 35 dB. The nearest wrong picture is 29 dB off: a moving
/// page's next frame, or a title page's other words.
fn same_pictures(a: &Path, b: &Path) {
    let pictures = [a, b].map(|video| pictures_of(video.to_str().unwrap()));
    let [one, two] = pictures.each_ref().map(|all| all.lines().count());
    assert_eq!(one, two);
    if !cfg!(target_os = "macos") {
        assert_eq!(pictures[0], pictures[1]);
        return;
    }
    let near = psnrs(a, b);
    let worst = near.iter().copied().fold(f64::INFINITY, f64::min);
    eprintln!("{}: the worst frame is {worst} dB apart", a.display());
    assert!(!near.is_empty() && worst > 35.0, "{near:?}");
}

/// A box typed into by its value changes what shows without changing any element, as a GIF does: no frame of it is taken
/// for the one before, not even for a moment between the frames that are looked at again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_changes_by_itself_is_drawn_every_frame() {
    let home = Home::new();
    let Some((client, server)) = drawing(&home, 1).await else {
        return;
    };
    let id = project(&client, "Typed", 640, 360, false).await;
    let page = r##"<!doctype html><html><body style="margin:0;background:#fff"><input id=box style="border:0;outline:0;padding:0;width:640px;height:360px;font:700 90px Arimo;color:#000"><script>
window.duration = 2;
window.ready = Promise.resolve();
window.seek = (t) => { box.value = t > 0.31 && t < 0.55 ? "MMMMMM" : "M"; };
</script></body></html>"##;
    let (made, _) = render_of(&client, &id, "typed", page, 60).await;
    let out = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-i", &made.path])
        .args(["-f", "rawvideo", "-pix_fmt", "gray", "-"])
        .output()
        .unwrap();
    let dark: Vec<usize> = out
        .stdout
        .chunks(640 * 360)
        .map(|frame| frame.iter().filter(|pixel| **pixel < 100).count())
        .collect();
    assert_eq!(dark.len(), 60);
    for (at, dark) in dark.iter().enumerate() {
        assert_eq!(
            (10..=16).contains(&at),
            *dark > 10_000,
            "frame {at}: {dark}"
        );
    }
    let said = said();
    assert!(
        said.contains("typed rendered in Chrome")
            && !said.contains("typed's pictures aren't what their names say"),
        "{said}"
    );
    server.stop().await;
}

/// Pause during a piece. Only complete chunks count, and the browser is free even before resume (#290).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pausing_an_edit_parks_its_render_and_keeps_the_finished_pieces() {
    let home = Home::new();
    let Some((client, server)) = drawing(&home, 1).await else {
        return;
    };
    let id = project(&client, "Pause midway", 1920, 1080, false).await;
    let app = &client.app;
    let dir = folder(&client, &id, "moving");
    std::fs::write(dir.join("scene.html"), moving_page(1920, 1080, 6, false)).unwrap();
    placed(&client, &id, "moving", 180).await;
    let start = client
        .post(
            &format!("/api/projects/{id}/effects/render"),
            json!({"name":"moving"}),
        )
        .await;
    assert_eq!(start.status, StatusCode::OK, "{}", start.text());
    let began = Instant::now();
    let drawing = loop {
        let rows = effects::render::under_way(app);
        if let Some(row) = rows.first() {
            let drawn = app.effects.renders.all()[0].pace().drawn;
            if row["drawn"] == 60 && drawn > 60 {
                break row.clone();
            }
            assert!(drawn < 120, "missed the second piece: {rows:?}");
        }
        assert!(began.elapsed() < PATIENCE, "{rows:?}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    let agent = format!("/api/projects/{id}/agent");
    let paused = client.post(&format!("{agent}/pause"), json!({})).await;
    assert_eq!(paused.json()["paused"], true);
    assert_eq!(app.effects.browsers.slots.usage(), (0, 0));
    assert!(effects::render::under_way(app).is_empty());
    assert!(app.effects.renders.drawing_projects(app).is_empty());
    let status = || edit_server::project_state::state_of(app, &id, &None, None).unwrap();
    let held = status();
    let row = &held["progress"][0];
    assert_eq!(row["state"], "paused", "{held}");
    assert_eq!(row["done"], 60);
    assert_eq!(row["run_id"], drawing["run_id"]);
    assert!(row.get("in_progress").is_none() && row.get("eta_seconds").is_none());
    assert!(held["renders"].as_str().unwrap().contains("paused"));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(status()["progress"][0]["done"], 60);
    let resumed = client.post(&format!("{agent}/resume"), json!({})).await;
    assert_eq!(resumed.json()["paused"], false);
    let back = status();
    assert_eq!(back["progress"][0]["run_id"], drawing["run_id"]);
    assert_eq!(back["progress"][0]["done"], 60);
    let made = rendered(&client, &id, "moving").await;
    assert_eq!(
        pictures_of(&made.path)
            .lines()
            .filter(|line| !line.starts_with('#'))
            .count(),
        180
    );
    server.stop().await;
}

/// Several pages draw an effect at once, and its video is the one a single page makes, frame for frame. One that
/// draws by how often it's asked can't be shared out: that's seen, and one page draws all of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_effect_drawn_by_several_pages_is_the_one_a_single_page_draws() {
    let kept = tempfile::tempdir().unwrap();
    let whole = [1, 3].map(|pages| kept.path().join(format!("{pages}.mp4")));
    for (pages, whole) in [1, 3].into_iter().zip(&whole) {
        let home = Home::new();
        let Some((client, server)) = drawing(&home, pages).await else {
            return;
        };
        let id = project(&client, "Shared out", 1920, 1080, false).await;
        // 60 frames to a chunk.
        let page = moving_page(1920, 1080, 6, false);
        let (made, _) = render_of(&client, &id, "moving", &page, 180).await;
        std::fs::copy(&made.path, whole).unwrap();
        if pages > 1 {
            let id = project(&client, "See-through", 1920, 1080, false).await;
            let see_through = page.replace(
                "x.fillStyle = wash; x.fillRect(0, 0, 1920, 1080);",
                "x.clearRect(0, 0, 1920, 1080);",
            );
            let (made, _) = render_of(&client, &id, "clear", &see_through, 180).await;
            assert!(made.stacked_alpha);
            assert_eq!(
                pictures_of(&made.path)
                    .lines()
                    .filter(|line| !line.starts_with('#'))
                    .count(),
                180
            );

            let id = project(&client, "Counting", 1920, 1080, false).await;
            let counting = moving_page(1920, 1080, 6, true);
            render_of(&client, &id, "counting", &counting, 180).await;
            let said = said();
            let apart = |name: &str| {
                said.lines().any(|line| {
                    line.contains(&format!(": {name} starts over"))
                        && line.contains("doesn't draw the same picture for the same time")
                })
            };
            assert!(apart("counting") && !apart("moving"), "{said}");
        }
        server.stop().await;
    }
    same_pictures(&whole[0], &whole[1]);
}

/// A page that's only canvases is read from them, and the video is the one its screenshots make. One that shows
/// something else beside them is shot, whenever that something comes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_canvas_is_read_as_the_browser_shows_it() {
    let home = Home::new();
    let Some((client, server)) = drawing(&home, 1).await else {
        return;
    };
    let shape = |style: &str, more: &str, each: &str| {
        format!(
            r##"<!doctype html><html><head><style>
html, body {{ margin: 0; overflow: hidden }}
#stage {{ position: relative; width: 640px; height: 360px; overflow: hidden }}
canvas {{ position: absolute; left: 0; top: 0 }}
{style}</style></head><body><div id="stage"><canvas id="under" width="640" height="360"></canvas><canvas id="over" width="640" height="360"></canvas></div>{more}<script>
window.duration = 4;
const [under, over] = ["under", "over"].map((id) => document.getElementById(id).getContext("2d"));
window.ready = Promise.resolve();
window.seek = (t) => {{
  under.clearRect(0, 0, 640, 360);
  const wash = under.createLinearGradient(0, 0, 640, 360);
  wash.addColorStop(0, "rgba(200, 40, 20, 0.9)"); wash.addColorStop(1, "rgba(20, 60, 220, 0.4)");
  under.fillStyle = wash; under.fillRect(40 + t * 30, 40, 400, 240);
  over.clearRect(0, 0, 640, 360);
  over.shadowColor = "rgba(0, 0, 0, 0.6)"; over.shadowBlur = 14;
  over.fillStyle = "#ffe9b0"; over.font = "700 72px sans-serif"; over.fillText("NIGHT " + Math.floor(t * 10), 60 + t * 20, 200);
  {each}
}};
</script></body></html>"##
        )
    };
    // Words nobody can see, which only the browser knows: these are shot.
    let unseen = r#"<p style="position: absolute; margin: 0; color: transparent">x</p>"#;
    for (name, style) in [("plain", "body { background: #123a2c }"), ("clear", "")] {
        let id = project(&client, name, 640, 360, false).await;
        let (read, _) = render_of(&client, &id, "read", &shape(style, "", ""), 120).await;
        let id = project(&client, name, 640, 360, false).await;
        let (shot, _) = render_of(&client, &id, "shot", &shape(style, unseen, ""), 120).await;
        assert_eq!(read.stacked_alpha, name == "clear");
        assert_eq!(read.stacked_alpha, shot.stacked_alpha);
        let near = psnrs(Path::new(&read.path), Path::new(&shot.path));
        assert_eq!(near.len(), 120);
        let worst = near.iter().copied().fold(f64::INFINITY, f64::min);
        eprintln!("{name}: read and shot, the worst frame is {worst} dB apart");
        // A busy machine's encoder can give one of them up, which x264 then makes: 46.9 at the least. A wrong frame is
        // under 25.
        assert!(worst > 40.0, "{name}: {worst} dB");
    }
    let shot = |name: &str| {
        said().lines().any(|line| {
            line.contains(&format!(": {name} ")) && line.contains("shows more than its canvases")
        })
    };
    assert!(shot("shot") && !shot("read"), "{}", said());
    // Something else comes halfway.
    let id = project(&client, "Later", 640, 360, false).await;
    let later = shape(
        "body { background: #123a2c } #late { position: absolute; left: 0; top: 0; width: 640px; height: 360px }",
        r#"<div id="late"></div>"#,
        r##"document.getElementById("late").style.background = t >= 2.5 ? "#ff00ff" : "";"##,
    );
    let (made, _) = render_of(&client, &id, "later", &later, 120).await;
    assert!(shot("later"), "{}", said());
    let out = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-ss",
            "3",
            "-i",
            &made.path,
            "-frames:v",
            "1",
        ])
        .args(["-f", "image2pipe", "-c:v", "png", "-"])
        .output()
        .unwrap();
    assert!(near(middle(&out.stdout), [255, 0, 255]));
    server.stop().await;
}

/// A page can use a map for only a few frames. The map script selects the
/// real single-page path. A solid stand-in needs neither tiles nor a key.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_map_between_two_canvas_sections_keeps_the_picture_on_every_frame() {
    let home = Home::new();
    let Some((client, server)) = drawing(&home, 1).await else {
        return;
    };
    let id = project(&client, "Map cut", 640, 360, false).await;
    let page = |extra: &str| {
        format!(
            r##"<!doctype html><html><head><script src="edit-map/map.js"></script>
<style>html,body {{ margin:0; overflow:hidden }} canvas,#map {{ position:absolute; inset:0 }}
#map {{ background:#f04; visibility:hidden }}</style></head><body>
<div id="map"></div><canvas id="paint" width="640" height="360"></canvas>{extra}<script>
const ctx = document.getElementById("paint").getContext("2d");
window.duration = 2;
window.ready = Promise.resolve();
window.seek = (t) => {{
  document.getElementById("map").style.visibility = t >= 0.5 && t < 1.5 ? "visible" : "hidden";
  ctx.clearRect(0, 0, 640, 360);
  ctx.fillStyle = "#49e";
  ctx.fillRect(40 + Math.round(200 * t), 60, 135, 210);
}};
</script></body></html>"##
        )
    };
    let (mixed, _) = render_of(&client, &id, "mixed-map", &page(""), 60).await;
    let id = project(&client, "Map capture", 640, 360, false).await;
    let forced = page(r#"<p style="position:absolute;color:transparent">x</p>"#);
    let (shot, _) = render_of(&client, &id, "shot-map", &forced, 60).await;
    assert!(mixed.stacked_alpha && shot.stacked_alpha);
    let scores = psnrs(Path::new(&mixed.path), Path::new(&shot.path));
    assert_eq!(scores.len(), 60);
    assert!(scores.iter().all(|v| *v > 40.0), "{scores:?}");
    let fallback = |name: &str| {
        said().lines().any(|line| {
            line.contains(&format!(": {name} ")) && line.contains("shows more than its canvases")
        })
    };
    assert!(fallback("shot-map") && !fallback("mixed-map"), "{}", said());
    server.stop().await;
}

/// How long a full-size effect takes, for comparing two versions of it: `SECONDS` of 1080p with `PAGES` browsers, in
/// Chrome or the helper `WEBKIT` names.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement"]
async fn effect_speed() {
    let number =
        |name: &str, or: u32| std::env::var(name).map_or(or, |value| value.parse::<u32>().unwrap());
    let (seconds, pages) = (number("SECONDS", 20), number("PAGES", 2));
    let home = Home::new();
    let Some((client, server)) = drawing(&home, pages as usize).await else {
        return;
    };
    let webkit = std::env::var_os("WEBKIT").map(PathBuf::from);
    client.app.effects.browsers.use_webkit(webkit);
    let id = project(&client, "Speed", 1920, 1080, false).await;
    let page = moving_page(1920, 1080, seconds, false);
    let (_, took) = render_of(&client, &id, "moving", &page, seconds * 30).await;
    for file in std::fs::read_dir(home.path().join("logs")).unwrap() {
        for line in std::fs::read_to_string(file.unwrap().path())
            .unwrap()
            .lines()
        {
            if line.contains("[effects]") {
                println!("{line}");
            }
        }
    }
    println!(
        "effect: {seconds} s of 1080p with {pages} browsers in {:.1} s",
        took.as_secs_f64()
    );
    server.stop().await;
}

/// The agent changes one line of a scene: only the seconds that show it are drawn again, and what's taken from the
/// last render is the same video a whole new render makes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_changed_effect_draws_only_what_changed() {
    if common::ffmpeg().is_none() {
        return;
    }
    let home = Home::new();
    let server = edit_server::serve(home.config()).await.unwrap();
    let app = Arc::clone(&server.app);
    if !app.effects.browsers.has_chrome() {
        eprintln!("skipped: no Chrome here");
        return;
    }
    app.effects.browsers.use_webkit(None);
    app.effects.browsers.allow_gpu(false);
    let client = Client {
        router: edit_server::http::router(Arc::clone(&app)),
        token: app.api_token.clone().unwrap(),
        app,
    };
    let id = project(&client, "Again", 640, 360, false).await;
    let other = project(&client, "Whole", 640, 360, false).await;
    let render = |id: String, name: &'static str| {
        let client = &client;
        async move {
            let began = std::time::Instant::now();
            let started = client
                .post(
                    &format!("/api/projects/{id}/effects/render"),
                    json!({ "name": name }),
                )
                .await;
            assert_eq!(started.status, StatusCode::OK, "{}", started.text());
            let made = rendered(client, &id, name).await;
            (made, began.elapsed())
        }
    };
    let dir = folder(&client, &id, "title");
    std::fs::write(dir.join("scene.html"), title_page("ONE NIGHT")).unwrap();
    let seconds = 240;
    placed(&client, &id, "title", seconds).await;
    let (first, whole) = render(id.clone(), "title").await;
    let names = |media: &edit_core::Media| {
        let bytes = std::fs::read(Path::new(&media.path).with_extension("prints")).unwrap();
        let end = bytes.iter().position(|byte| *byte == b'\n').unwrap() + 1;
        bytes[end..].as_chunks::<8>().0.to_vec()
    };
    let before = names(&first);
    assert_eq!(before.len(), 240);
    assert!(
        before.iter().all(|name| *name != [0; 8]),
        "every frame has a name"
    );
    assert_eq!(before[45], before[119], "the title holds still");

    std::fs::write(dir.join("scene.html"), title_page("ANOTHER NIGHT")).unwrap();
    let (second, again) = render(id.clone(), "title").await;
    assert_ne!(second.path, first.path);
    let after = names(&second);
    assert_eq!(before[..120], after[..120]);
    assert!(before[120..]
        .iter()
        .zip(&after[120..])
        .all(|(one, two)| one != two));
    // What it makes with the first half taken is what drawing all of it makes.
    let fresh = folder(&client, &other, "fresh");
    std::fs::write(fresh.join("scene.html"), title_page("ANOTHER NIGHT")).unwrap();
    placed(&client, &other, "fresh", seconds).await;
    let (drawn, _) = render(other.clone(), "fresh").await;
    same_pictures(Path::new(&second.path), Path::new(&drawn.path));
    eprintln!("drawn whole in {whole:?}, with half of it the same in {again:?}");

    // Its colour is a state its markup and styles don't say, so its names say nothing of it: caught by looking, and all
    // of it is drawn.
    let lying = |states: &str| {
        let wide: String = (0..8)
            .map(|n| format!("x-box:state(w{n}) {{ width: {}px }}\n", n * 80))
            .collect();
        format!(
            r##"<!doctype html><html><head><style>
body {{ margin: 0; background: #000 }}
x-box {{ display: block; width: 640px; height: 360px; background: #cc0000 }}
x-box:state(blue) {{ background: #0000cc }}
{wide}</style></head><body><x-box></x-box><script>
window.duration = 8;
let states = null;
customElements.define("x-box", class extends HTMLElement {{ constructor() {{ super(); states = this.attachInternals().states; }} }});
window.ready = Promise.resolve();
window.seek = (t) => {{ states.clear(); for (const one of {states}) states.add(one); }};
</script></body></html>"##
        )
    };
    // The middle of eight cells across, a second apart.
    let across = |media: &edit_core::Media, second: u32| {
        let out = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-ss",
                &second.to_string(),
                "-i",
                &media.path,
                "-frames:v",
                "1",
            ])
            .args(["-pix_fmt", "rgba", "-f", "rawvideo", "-"])
            .output()
            .unwrap();
        let pixels = out.stdout.as_chunks::<4>().0;
        (0..8)
            .map(|cell| pixels[180 * 640 + cell * 80 + 40])
            .collect::<Vec<_>>()
    };
    let painted = project(&client, "Painted", 640, 360, false).await;
    let lie = folder(&client, &painted, "lie");
    std::fs::write(lie.join("scene.html"), lying("[]")).unwrap();
    placed(&client, &painted, "lie", seconds).await;
    let (red, _) = render(painted.clone(), "lie").await;
    assert_eq!(names(&red)[0], names(&red)[239]);
    assert!(across(&red, 3).iter().all(|cell| near(*cell, [204, 0, 0])));
    std::fs::write(lie.join("scene.html"), lying(r#"["blue"]"#)).unwrap();
    let (blue, _) = render(painted.clone(), "lie").await;
    assert!(across(&blue, 3).iter().all(|cell| near(*cell, [0, 0, 204])));
    std::fs::write(
        lie.join("scene.html"),
        lying(r#"["blue", "w" + Math.floor(t)]"#),
    )
    .unwrap();
    let (sweeping, _) = render(painted.clone(), "lie").await;
    for second in 1..8 {
        let blue = across(&sweeping, second)
            .iter()
            .filter(|cell| near(**cell, [0, 0, 204]))
            .count();
        assert_eq!(blue, second as usize, "{second} s in");
    }
    server.stop().await;
}
