//! Slice 10: the server as what ships. The UI served from disk when it isn't built in (`just dev`, these tests) and
//! from inside the binary when it is (`--features embed-web`); a GPU frame drawn and the server stopped in place
//! (the window's Quit) with its renderer let go before the process ends (Linux's NVIDIA driver crashed at exit when
//! it wasn't); and the slim `edit` command (crates/edit-cli) talking to a live server: its status, a project found
//! by name, `edit do`'s route, and `edit stop` stopping it.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use common::{Client, Home};
use edit_cli::obj;

#[tokio::test]
async fn the_ui_is_served_from_disk_unless_it_is_built_in() {
    let home = Home::new();
    let client = Client::open(&home);
    let page = client.get("/").await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.text().starts_with("<!doctype html>"),
        "{}",
        page.text()
    );
    // A page of the app's own (a project, a script) is the app.
    let deep = client.get("/p/some-project").await;
    assert_eq!(deep.status, StatusCode::OK);
    assert_eq!(deep.text(), page.text());
    let asset = client.get("/assets/app-1234.js").await;
    assert_eq!(asset.status, StatusCode::OK);
    assert!(asset.text().starts_with("console.log"));
    // Never a file outside the UI's folder.
    let outside = client.get("/assets/%2e%2e/%2e%2e/etc/passwd").await;
    assert!(!outside.text().contains("root:"), "{}", outside.text());

    // No folder given: the checkout's apps/web/dist, unless the UI is inside this binary.
    let mut config = edit_server::Config::new(home.path().join("second"));
    config.port = 0;
    config.web = None;
    let app = edit_server::App::open(&config).unwrap();
    if edit_server::http::assets::embedded() {
        assert_eq!(app.web, None);
    } else {
        assert_eq!(app.web, Some(config.web_dir()));
    }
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

/// Serve, one frame drawn on the GPU, stop: the renderer's thread has let its device go by the time `stop` returns,
/// so nothing of it is torn down as the process ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_that_drew_a_frame_stops_with_its_gpu_let_go() {
    if !gpu() {
        return;
    }
    let home = Home::new();
    let server = edit_server::serve(home.config()).await.unwrap();
    let base = format!("http://{}", server.addr);
    let token = server.app.api_token.clone().unwrap();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let made = http
        .post(format!("{base}/api/projects"))
        .header("x-edit-token", &token)
        .header("content-type", "application/json")
        .body(r#"{"name":"One frame"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(made.status(), 200);
    let made: serde_json::Value = serde_json::from_slice(&made.bytes().await.unwrap()).unwrap();
    let id = made["project"]["id"].as_str().unwrap().to_owned();
    let frame = http
        .get(format!("{base}/api/projects/{id}/frame/0"))
        .header("x-edit-token", &token)
        .send()
        .await
        .unwrap();
    assert_eq!(frame.status(), 200);
    let png = frame.bytes().await.unwrap();
    assert!(png.starts_with(b"\x89PNG"), "a PNG, {} bytes", png.len());
    tokio::time::timeout(Duration::from_secs(20), server.stop())
        .await
        .expect("stopped within 20 s");
}

/// `edit` as the team runs it, against a server of its own on a temporary home.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_edit_command_talks_to_a_live_server_and_stops_it() {
    let home = Home::new();
    let server = edit_server::serve(home.config()).await.unwrap();
    let port = server.addr.port();
    // As `edit-server serve` and the window do: stopped in place once asked (`edit stop`).
    let app = Arc::clone(&server.app);
    let serving = tokio::spawn(async move {
        app.platform.stop_asked().await;
        server.stop().await;
    });
    let at = home.path().to_string_lossy().into_owned();
    let words = |command: &[&str]| -> Vec<String> {
        command
            .iter()
            .map(|one| (*one).to_owned())
            .chain([
                "--port".to_owned(),
                port.to_string(),
                "--home".to_owned(),
                at.clone(),
            ])
            .collect()
    };

    edit_cli::dispatch::main(&words(&["status"])).await.unwrap();
    edit_cli::dispatch::main(&words(&["projects", "--json"]))
        .await
        .unwrap();

    // The command's own client: a project made, then found by its short id as `edit project <short>` finds it.
    let client = edit_cli::client::Client::new(port, at.clone(), Some(false));
    let made = client
        .api(
            "POST",
            "/api/projects",
            Some(&obj! { "name" => "From the command" }),
        )
        .await
        .unwrap();
    let id = made.get("project").get("id").text().to_owned();
    assert!(!id.is_empty(), "{}", made.compact());
    let found = client
        .resolve_project(&edit_cli::short_id::short_id(&id))
        .await
        .unwrap();
    assert_eq!(found.id, id);
    assert_eq!(found.name, "From the command");

    // `edit do <project> …` posts its turn here: an empty one is refused by the route, which is there.
    let refused = client
        .api("POST", &format!("/api/projects/{id}/agent"), Some(&obj! {}))
        .await
        .unwrap_err();
    assert!(
        refused
            .status
            .is_some_and(|status| status != 404 && status != 405),
        "{refused:?}"
    );

    edit_cli::dispatch::main(&words(&["stop"])).await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), serving)
        .await
        .expect("stopped within 30 s")
        .unwrap();
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
}
