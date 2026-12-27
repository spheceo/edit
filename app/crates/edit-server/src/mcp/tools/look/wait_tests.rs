#![allow(clippy::unwrap_used)]

use super::*;
use crate::mcp::registry::Caller;
use serde_json::json;

fn project(media: Value) -> Project {
    let mut project = Project::new("look".to_owned(), "Look".to_owned(), Default::default());
    project.media.push(serde_json::from_value(media).unwrap());
    project.clips.push(
        serde_json::from_value(json!({
            "id":"c1","track":"v1","start":0,"duration":30,"type":"video","media":"m1"
        }))
        .unwrap(),
    );
    project
}

#[tokio::test]
async fn a_look_stops_waiting_for_a_cloud_read_and_names_its_footage() {
    let home = tempfile::tempdir().unwrap();
    let mut config = crate::Config::new(home.path());
    config.port = 0;
    let app = App::open(&config).unwrap();
    let missing = home.path().join("source-mac/camera.mp4");
    let project = project(json!({
        "id":"m1","name":"camera.mp4","path":missing,"kind":"video","duration":1,
        "cloud":{"source":"camera","original":"edit/originals/camera.mp4","proxy":"edit/proxies/camera.mp4","size":20_000_000}
    }));
    let live = app.store.put(project, "test").unwrap();
    let local = crate::cloud_media::local_path(&app.store.cache_dir(), "edit/originals/camera.mp4");
    std::fs::create_dir_all(local.parent().unwrap()).unwrap();
    std::fs::File::create(crate::cloud::partial_path(&local))
        .unwrap()
        .set_len(2_500_000)
        .unwrap();

    let began = std::cell::Cell::new(false);
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        draw_with(
            &app,
            &live,
            vec![0],
            Instant::now() + Duration::from_millis(250),
            |live, _, _| {
                began.set(true);
                async move {
                    assert_eq!(
                        live.project
                            .media
                            .first()
                            .and_then(|media| crate::media::playback_key(&media.path))
                            .as_deref(),
                        Some("edit/proxies/camera.mp4")
                    );
                    std::future::pending::<Result<(), String>>().await
                }
            },
        ),
    )
    .await
    .unwrap();
    assert!(began.get(), "the look reached the footage read");
    assert_eq!(
        result.unwrap_err(),
        "camera.mp4 is still coming from the cloud: 2.5 of 20.0 MB"
    );
}

#[test]
fn a_look_waits_only_for_footage_in_the_picture() {
    let at = |over: Value, hidden: bool| {
        let mut project = project(json!({
            "id":"m1","name":"here.mp4","path":"here.mp4","kind":"video","duration":1,"width":1920,"height":1080
        }));
        project.media.push(
            serde_json::from_value(json!({
                "id":"m2","name":"away.mp4","path":"/Volumes/away/away.mp4","kind":"video","duration":1,
                "width":1920,"height":1080
            }))
            .unwrap(),
        );
        project.clips.push(serde_json::from_value(over).unwrap());
        for track in &mut project.tracks {
            track.hidden = hidden && track.id == "v2";
        }
        let mut seen: Vec<_> = pictured(&project, &[0]).into_iter().collect();
        seen.sort();
        seen
    };
    let above = json!({"id":"c2","track":"v2","start":0,"duration":30,"type":"video","media":"m2"});
    // On a hidden track: not drawn. Shown there, it's the picture, and what it covers isn't.
    assert_eq!(at(above.clone(), true), ["m1"]);
    assert_eq!(at(above, false), ["m2"]);
    // Small in a corner, both are in the picture.
    let inset = json!({"id":"c2","track":"v2","start":0,"duration":30,"type":"video","media":"m2",
        "transform":{"x":0.0,"y":0.0,"scale":0.3,"rotation":0.0}});
    assert_eq!(at(inset, false), ["m1", "m2"]);
}

#[tokio::test]
async fn a_look_at_a_still_here_returns_a_picture() {
    let home = tempfile::tempdir().unwrap();
    let mut config = crate::Config::new(home.path());
    config.port = 0;
    let app = App::open(&config).unwrap();
    let path = home.path().join("here.png");
    let picture = RgbaImage {
        width: 16,
        height: 16,
        pixels: [220, 30, 40, 255].repeat(16 * 16),
    };
    std::fs::write(&path, render::encode_png(&picture).unwrap()).unwrap();
    app.store
        .put(
            project(json!({
                "id":"m1","name":"here.png","path":path,"kind":"image","duration":1,"width":16,"height":16
            })),
            "test",
        )
        .unwrap();

    let result = crate::mcp::call(
        &app,
        "look_at_media",
        json!({"project_id":"look","media_id":"m1","count":1}),
        None,
        Caller::in_app(),
    )
    .await
    .unwrap();
    assert!(result
        .iter()
        .any(|one| matches!(one, Content::Image { .. })));
}

#[tokio::test]
async fn contact_sheet_brings_a_cloud_only_project_here() {
    use axum::routing::{get, post};
    use axum::{Json, Router};

    let home = tempfile::tempdir().unwrap();
    let mut config = crate::Config::new(home.path());
    config.port = 0;
    let app = App::open(&config).unwrap();
    let project = Project::new("cloud-only".into(), "Cloud only".into(), Default::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let meta = json!({"status":"success","value":{"rev":1,"bodyUrl":format!("{base}/project"),
        "summary":{"name":"Cloud only"}}});
    let relay = Router::new()
        .route(
            "/v1/cloud/convex",
            post(move |Json(request): Json<Value>| async move {
                if request["path"] == "edit:getProject" {
                    Json(meta)
                } else {
                    Json(json!({"status":"success","value":null}))
                }
            }),
        )
        .route("/project", get(move || async move { Json(project) }));
    let server = tokio::spawn(async move { axum::serve(listener, relay).await.unwrap() });
    app.accounts.configure(|settings| {
        settings.url = base.clone();
        settings.relay_token = Some("test-token".into());
        settings.open_browser = false;
        settings.desktop_notices = false;
    });
    app.relay.set_url(&base);
    app.relay.set_unchecked_wait(Duration::ZERO);
    crate::cloud_projects::start(&app);
    assert!(app.cloud_projects.on());
    assert!(app.store.get("cloud-only").is_none());

    // Request validation happens after the project is available, without requiring a GPU in this test.
    let result = crate::mcp::call(
        &app,
        "contact_sheet",
        json!({"project_id":"cloud-only"}),
        None,
        Caller::in_app(),
    )
    .await;
    let why = result.unwrap_err().message();
    assert!(why.starts_with("start is required"), "{why}");
    assert!(app.store.get("cloud-only").is_some());
    server.abort();
}
