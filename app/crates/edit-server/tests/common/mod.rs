//! A server on a temporary home, asked as the page and the `edit` command ask.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

pub mod program;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use edit_server::{App, Config};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

pub const HOST: &str = "127.0.0.1:7700";

pub struct Home {
    pub dir: tempfile::TempDir,
    pub root: PathBuf,
    pub web: tempfile::TempDir,
}

impl Home {
    /// A home, and a built web UI beside it (an index.html and one hashed asset).
    pub fn new() -> Self {
        // A test's translations and waits never pop up on the desktop running it.
        edit_server::events::quiet();
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap_or_else(|_| dir.path().to_path_buf());
        let web = tempfile::tempdir().unwrap();
        std::fs::write(
            web.path().join("index.html"),
            "<!doctype html><title>Edit</title>",
        )
        .unwrap();
        std::fs::create_dir_all(web.path().join("assets")).unwrap();
        std::fs::write(
            web.path().join("assets/app-1234.js"),
            "console.log('edit');".repeat(100),
        )
        .unwrap();
        Self { dir, root, web }
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    pub fn config(&self) -> Config {
        let mut config = Config::new(&self.root);
        config.port = 0;
        config.web = Some(self.web.path().to_path_buf());
        config
    }
}

pub struct Client {
    pub app: Arc<App>,
    pub router: Router,
    pub token: String,
}

impl Drop for Client {
    fn drop(&mut self) {
        // In-process requests skip Server::stop. Join the GPU thread even if a task still holds the App.
        self.app.frames.stop();
    }
}

pub struct Answer {
    pub status: StatusCode,
    pub headers: axum::http::HeaderMap,
    pub bytes: Vec<u8>,
}

impl Answer {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes)
            .unwrap_or_else(|error| panic!("not JSON ({error}): {}", self.text()))
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }
}

impl Client {
    pub fn open(home: &Home) -> Self {
        Self::opened(&home.config())
    }

    pub fn opened(config: &Config) -> Self {
        let app = App::open(config).unwrap();
        // Tests never ask the real Claude: a test that needs an answer sets its own stand-in.
        app.asks
            .stand_in(Arc::new(|question: &edit_server::ask_claude::Question| {
                Err(format!("{}: Claude isn't asked in tests", question.label))
            }));
        let token = app.api_token.clone().unwrap();
        let router = edit_server::http::router(Arc::clone(&app));
        Self { app, router, token }
    }

    /// A request as the `edit` command sends it: the right host and the home's token.
    pub async fn ask(&self, method: Method, path: &str, body: Option<Value>) -> Answer {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header("x-edit-token", &self.token);
        let body = match body {
            Some(body) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        self.send(request.body(body).unwrap()).await
    }

    pub async fn send(&self, request: Request<Body>) -> Answer {
        let response = self.router.clone().oneshot(request).await.unwrap();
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

    pub async fn get(&self, path: &str) -> Answer {
        self.ask(Method::GET, path, None).await
    }

    pub async fn post(&self, path: &str, body: Value) -> Answer {
        self.ask(Method::POST, path, Some(body)).await
    }

    pub async fn put(&self, path: &str, body: Value) -> Answer {
        self.ask(Method::PUT, path, Some(body)).await
    }

    pub async fn delete(&self, path: &str) -> Answer {
        self.ask(Method::DELETE, path, None).await
    }

    /// A new project named `name`: its id.
    pub async fn new_project(&self, name: &str) -> String {
        let made = self
            .post("/api/projects", serde_json::json!({ "name": name }))
            .await;
        assert_eq!(made.status, StatusCode::OK, "{}", made.text());
        made.json()["project"]["id"].as_str().unwrap().to_owned()
    }
}

/// An empty request to `path` with only these headers.
pub fn bare(method: Method, path: &str, headers: &[(&str, &str)]) -> Request<Body> {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request.body(Body::empty()).unwrap()
}

/// FFmpeg, when this machine has it.
pub fn ffmpeg() -> Option<PathBuf> {
    let found = std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
        .ok()?;
    found.status.success().then(|| PathBuf::from("ffmpeg"))
}
