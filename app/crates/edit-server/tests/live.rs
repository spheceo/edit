//! A real server on a real socket: the event streams the page and the `edit`
//! command follow, a frame drawn by the engine in-process, and an export
//! from start to file.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice
)]

mod common;

use std::time::Duration;

use common::Home;
use edit_server::events::Severity;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

/// What a test waits for at most.
const PATIENCE: Duration = Duration::from_secs(60);

struct Live {
    server: edit_server::Server,
    http: reqwest::Client,
    base: String,
    token: String,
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

    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> (u16, Vec<u8>) {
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
        (status, response.bytes().await.unwrap().to_vec())
    }

    async fn json(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> Value {
        let (status, bytes) = self.send(method, path, body).await;
        assert!(
            status < 400,
            "{status}: {}",
            String::from_utf8_lossy(&bytes)
        );
        serde_json::from_slice(&bytes).unwrap()
    }

    /// A project with a red solid on its first video track for `frames`: its id.
    async fn red_project(&self, frames: i64) -> String {
        let made = self
            .json(
                reqwest::Method::POST,
                "/api/projects",
                Some(json!({ "name": "Red", "width": 320, "height": 180 })),
            )
            .await;
        let id = made["project"]["id"].as_str().unwrap().to_owned();
        let track = made["project"]["tracks"][0]["id"].clone();
        let clip = json!({ "id": "red", "track": track, "type": "solid", "fill": [1.0, 0.0, 0.0, 1.0], "start": 0, "duration": frames });
        let patch = json!({ "base_rev": 1, "patch": { "lists": { "clips": { "put": [clip] } } } });
        self.json(
            reqwest::Method::PUT,
            &format!("/api/projects/{id}"),
            Some(patch),
        )
        .await;
        id
    }

    async fn socket(
        &self,
        query: &str,
    ) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>
    {
        let mut request = format!("ws://{}/api/ws{query}", self.server.addr)
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("x-edit-token", self.token.parse().unwrap());
        tokio_tungstenite::connect_async(request).await.unwrap().0
    }
}

/// The next text message that isn't a ping.
async fn next_event(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> Value {
    loop {
        let message = tokio::time::timeout(PATIENCE, socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Message::Text(text) = message {
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["type"] != "ping" {
                return value;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_command_finds_the_server_and_its_feed() {
    let home = Home::new();
    let live = Live::start(&home).await;
    // `edit` reaches it by what it noted.
    let running: Value = serde_json::from_str(
        &std::fs::read_to_string(home.path().join("logs/running.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(running["port"], live.server.addr.port());
    assert_eq!(running["token"], live.token.as_str());
    assert_eq!(running["pid"], std::process::id());

    live.server
        .app
        .feed
        .publish("server", "kept from before", None, Severity::Info, None);
    // Without follow: hello, what's kept, the end.
    let (status, bytes) = live.send(reqwest::Method::GET, "/api/events", None).await;
    assert_eq!(status, 200);
    let lines: Vec<Value> = String::from_utf8(bytes)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        lines[0]["hello"]["build"],
        edit_server::config::current_build()
    );
    assert_eq!(lines[1]["event"]["text"], "kept from before");
    assert_eq!(lines.len(), 2);

    // Following: each new event as it happens, filtered to the project asked about (and the machine's own).
    let response = live
        .http
        .get(format!(
            "{}/api/events?follow=1&project=p-wanted",
            live.base
        ))
        .header("x-edit-token", &live.token)
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.headers()["content-type"],
        "application/x-ndjson; charset=utf-8"
    );
    let mut stream = response.bytes_stream();
    let mut text = String::new();
    let mut lines = Vec::new();
    let named = |id: &str| {
        Some(edit_server::events::Named {
            id: id.to_owned(),
            name: id.to_owned(),
        })
    };
    let mut published = false;
    while lines.len() < 3 {
        let chunk = tokio::time::timeout(PATIENCE, stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        text.push_str(std::str::from_utf8(&chunk).unwrap());
        while let Some(end) = text.find('\n') {
            lines.push(serde_json::from_str::<Value>(&text[..end]).unwrap());
            text.drain(..=end);
        }
        if !published && !lines.is_empty() {
            published = true;
            let feed = &live.server.app.feed;
            feed.publish(
                "export",
                "someone else's",
                named("p-other"),
                Severity::Info,
                None,
            );
            feed.publish(
                "export",
                "exporting",
                named("p-wanted"),
                Severity::Info,
                None,
            );
        }
    }
    assert!(lines[0].get("hello").is_some());
    assert_eq!(lines[1]["event"]["text"], "kept from before");
    assert_eq!(lines[2]["event"]["text"], "exporting");
    assert_eq!(lines[2]["event"]["project"]["id"], "p-wanted");
    drop(stream);
    live.server.stop().await;
    assert!(!home.path().join("logs/running.json").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_page_hears_every_save() {
    let home = Home::new();
    let live = Live::start(&home).await;
    let made = live
        .json(
            reqwest::Method::POST,
            "/api/projects",
            Some(json!({ "name": "Heard" })),
        )
        .await;
    let id = made["project"]["id"].as_str().unwrap().to_owned();
    let mut whole = live.socket("").await;
    let mut patches = live.socket("?patches=1").await;
    // Both connected before the save (the upgrade answers once the handler has subscribed).
    tokio::time::sleep(Duration::from_millis(100)).await;
    let patch =
        json!({ "base_rev": 1, "patch": { "set": { "name": "Heard twice" } }, "origin": "ui-abc" });
    live.json(
        reqwest::Method::PUT,
        &format!("/api/projects/{id}"),
        Some(patch),
    )
    .await;

    let event = next_event(&mut whole).await;
    assert_eq!(event["type"], "project");
    assert_eq!(event["id"], id.as_str());
    assert_eq!(event["rev"], 2);
    assert_eq!(event["origin"], "ui-abc");
    assert_eq!(event["project"]["name"], "Heard twice");
    let event = next_event(&mut patches).await;
    assert_eq!(event["type"], "project");
    assert_eq!(event["rev"], 2);
    assert_eq!(event["base_rev"], 1);
    assert_eq!(event["patch"]["set"]["name"], "Heard twice");
    assert!(event.get("project").is_none());

    // Without the token: refused before the upgrade.
    let request = format!("ws://{}/api/ws", live.server.addr)
        .into_client_request()
        .unwrap();
    assert!(tokio_tungstenite::connect_async(request).await.is_err());
    whole.close(None).await.unwrap();
    patches
        .send(Message::Text("{\"where\":\"/p/x\"}".into()))
        .await
        .unwrap();
    live.server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn frames_are_drawn_by_the_engine() {
    let home = Home::new();
    let live = Live::start(&home).await;
    let id = live.red_project(30).await;
    let (status, png) = live
        .send(
            reqwest::Method::GET,
            &format!("/api/projects/{id}/frame/5.png?max=64"),
            None,
        )
        .await;
    if status == 500 && String::from_utf8_lossy(&png).contains("no GPU") {
        eprintln!("no GPU here: the frame isn't drawn");
        return;
    }
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&png));
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let width = u32::from_be_bytes(png[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(png[20..24].try_into().unwrap());
    assert_eq!((width, height), (64, 36));
    let (status, said) = live
        .send(
            reqwest::Method::GET,
            &format!("/api/projects/{id}/frame/five"),
            None,
        )
        .await;
    assert_eq!(status, 400);
    assert_eq!(
        serde_json::from_slice::<Value>(&said).unwrap(),
        json!({ "error": "frame must be a number" })
    );
    let (status, said) = live
        .send(
            reqwest::Method::GET,
            &format!("/api/projects/{id}/frame/1?max=-1"),
            None,
        )
        .await;
    assert_eq!(status, 400);
    assert_eq!(
        String::from_utf8_lossy(&said),
        "Failed to deserialize query string: invalid digit found in string"
    );
    live.server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_export_is_rendered_listed_and_heard() {
    if common::ffmpeg().is_none() {
        eprintln!("no FFmpeg here: nothing is exported");
        return;
    }
    let home = Home::new();
    let live = Live::start(&home).await;
    let id = live.red_project(15).await;
    let mut socket = live.socket("").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let output = home.path().join("out").join("Red");
    let (status, started) = live
        .send(
            reqwest::Method::POST,
            &format!("/api/projects/{id}/export"),
            Some(json!({ "path": output, "options": { "format": "h264" } })),
        )
        .await;
    let said = String::from_utf8_lossy(&started).into_owned();
    if status == 400 && said.contains("no GPU") {
        eprintln!("no GPU here: nothing is exported");
        return;
    }
    assert_eq!(status, 200, "{said}");
    let path = serde_json::from_slice::<Value>(&started).unwrap()["path"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(path.ends_with("out/Red.mp4"), "{path}");

    // Heard as it goes, to the end.
    let mut states = Vec::new();
    let end = loop {
        let event = next_event(&mut socket).await;
        if event["type"] != "export" {
            continue;
        }
        let state = event["state"].as_str().unwrap().to_owned();
        states.push(state.clone());
        if state != "running" {
            break event;
        }
    };
    assert_eq!(end["state"], "done", "{end}");
    assert_eq!(states.first().map(String::as_str), Some("running"));
    assert!(std::path::Path::new(&path).is_file());

    // Listed, current, on disk; its job crossed off; the dialog's state done.
    let listed = live
        .json(
            reqwest::Method::GET,
            &format!("/api/projects/{id}/exports"),
            None,
        )
        .await;
    let record = &listed[0];
    assert_eq!(record["path"], path.as_str());
    assert_eq!(record["frames"], 15);
    assert_eq!(record["whole"], true);
    assert_eq!(record["format"], "h264");
    assert_eq!(record["on_disk"], true);
    assert_eq!(record["place"], "local");
    assert_eq!(record["stale"], false);
    assert_eq!(record["revision"], 2);
    assert_eq!(record["upload"], "not uploaded");
    assert!(record["file_url"]
        .as_str()
        .unwrap()
        .starts_with(&format!("/api/projects/{id}/exports/file?path=")));
    let now = live
        .json(
            reqwest::Method::GET,
            &format!("/api/projects/{id}/export"),
            None,
        )
        .await;
    assert_eq!(now["export"]["state"], "done");
    // Crossed off just after "done" is heard, as the Bun server did: the record and its clip map are written and synced
    // between the two, which on a Mac (F_FULLFSYNC) outlasted the calls above, so asked at once it was always still
    // listed there (Dec 15). Waited for until it's gone, or 5 s.
    let mut jobs = Value::Null;
    for _ in 0..100 {
        jobs = live
            .json(reqwest::Method::GET, "/api/host/jobs", None)
            .await;
        if jobs["jobs"].as_array().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(jobs["jobs"].as_array().unwrap().is_empty(), "{jobs}");
    let records: Value =
        serde_json::from_str(&std::fs::read_to_string(home.path().join("exports.json")).unwrap())
            .unwrap();
    assert_eq!(records[&id][0]["path"], path.as_str());

    // An edit since: the export is stale.
    live.json(
        reqwest::Method::PUT,
        &format!("/api/projects/{id}"),
        Some(json!({ "patch": { "set": { "name": "Red, changed" } } })),
    )
    .await;
    let listed = live
        .json(
            reqwest::Method::GET,
            &format!("/api/projects/{id}/exports"),
            None,
        )
        .await;
    assert_eq!(listed[0]["stale"], true);
    let cancelled = live
        .json(
            reqwest::Method::POST,
            &format!("/api/projects/{id}/export/cancel"),
            None,
        )
        .await;
    assert_eq!(cancelled, json!({ "cancelled": false }));
    live.server.stop().await;
}
