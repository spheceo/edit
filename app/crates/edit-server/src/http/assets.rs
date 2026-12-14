//! The web UI (apps/web/dist, http/assets.ts): the file a path names, else
//! the SPA's shell. Hashed assets are kept for good, the shell never (WebKit
//! once reused a stale index.html whose scripts were gone), anything else is
//! checked each time. Edit's own page gets the session cookie with the shell.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::http::error::text;
use crate::http::host::session_cookie;
use crate::App;

/// A file's content type by its extension (the kinds the UI ships).
pub fn mime_of(path: &str) -> &'static str {
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => "text/html",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "json" | "map" => "application/json",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "avif" => "image/avif",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "txt" => "text/plain",
        "webmanifest" => "application/manifest+json",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        _ => "application/octet-stream",
    }
}

/// `path` (relative, from a URL) inside `root`, or `None` when it would leave it or isn't a file.
fn file_in(root: &Path, path: &str) -> Option<PathBuf> {
    let mut full = root.to_path_buf();
    for part in Path::new(path).components() {
        match part {
            Component::Normal(name) => full.push(name),
            Component::CurDir => {}
            _ => return None,
        }
    }
    full.is_file().then_some(full)
}

/// Every path no route has: a UI file, else the shell; 405 for anything but GET and HEAD.
pub async fn fallback(State(app): State<Arc<App>>, request: Request) -> Response {
    let method = request.method().clone();
    if method != Method::GET && method != Method::HEAD {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET,HEAD")],
        )
            .into_response();
    }
    let path = percent_decode(request.uri().path().trim_start_matches('/'));
    let root = app.web.clone();
    let found = tokio::task::spawn_blocking(move || {
        let named = (!path.is_empty()).then(|| file_in(&root, &path)).flatten();
        let (served, file) = match named {
            Some(file) => (path, file),
            None => ("index.html".to_owned(), file_in(&root, "index.html")?),
        };
        let bytes = std::fs::read(&file).ok()?;
        Some((served, bytes))
    })
    .await
    .ok()
    .flatten();
    let Some((served, bytes)) = found else {
        return text(
            StatusCode::SERVICE_UNAVAILABLE,
            "Edit's web UI is not built. Run `just web` (or `bun run --cwd apps/web build`) and restart.",
        );
    };
    let cache = if served.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else if served == "index.html" {
        "no-store"
    } else {
        "no-cache"
    };
    let kind = mime_of(&served);
    let mut response = Response::new(if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(bytes)
    });
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    if kind == "text/html" {
        if let Some(token) = app.api_token.as_deref() {
            headers.append(header::SET_COOKIE, session_cookie(token));
        }
    }
    response
}

fn percent_decode(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let hex = (byte == b'%')
            .then(|| bytes.get(at + 1..at + 3))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match hex {
            Some(value) => {
                out.push(value);
                at += 3;
            }
            None => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_inside_the_ui() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("index.html"), "x").unwrap();
        assert!(file_in(root.path(), "index.html").is_some());
        assert!(file_in(root.path(), "../index.html").is_none());
        assert!(file_in(root.path(), "/etc/passwd").is_none());
        assert_eq!(mime_of("assets/app-1.js"), "text/javascript");
        assert_eq!(percent_decode("a%20b"), "a b");
    }
}
