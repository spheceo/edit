//! The web UI (apps/web/dist, http/assets.ts): the file a path names, else
//! the SPA's shell. Hashed assets are kept for good, the shell never (WebKit
//! once reused a stale index.html whose scripts were gone), anything else is
//! checked each time. The web build compresses large UI assets so a cold
//! preview never waits for Brotli. Edit's own page gets a session cookie with the shell.
//!
//! Nightlies load the signed UI once (package.rs). Stable releases embed it (build.rs). Both serve
//! from memory unless given a folder (`--web`, tests). Source builds use the checkout's apps/web/dist.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use axum::body::{Body, Bytes};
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

/// The UI built into this binary (build.rs): each file's served path and bytes, sorted by path. Empty without
/// `embed-web`.
static EMBEDDED: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/web.rs"));

/// Whether the UI is available in memory.
pub fn embedded() -> bool {
    !EMBEDDED.is_empty() || crate::package::build().is_some()
}

/// The built-in file `path` names (relative, from a URL), or `None`.
fn embedded_file(path: &str) -> Option<&'static [u8]> {
    let mut parts = Vec::new();
    for part in Path::new(path).components() {
        match part {
            Component::Normal(name) => parts.push(name.to_str()?),
            Component::CurDir => {}
            _ => return None,
        }
    }
    let wanted = parts.join("/");
    if EMBEDDED.is_empty() {
        return crate::package::file(&wanted);
    }
    let at = EMBEDDED
        .binary_search_by(|(served, _)| (*served).cmp(wanted.as_str()))
        .ok()?;
    EMBEDDED.get(at).map(|(_, bytes)| *bytes)
}

/// The file `path` names or the shell, with its original name and whether it was compressed by the build.
fn read(root: Option<&Path>, path: String, brotli: bool) -> Option<(String, Bytes, bool)> {
    let file = |name: &str| match root {
        Some(root) => std::fs::read(file_in(root, name)?).ok().map(Bytes::from),
        None => embedded_file(name).map(Bytes::from_static),
    };
    if brotli && path.starts_with("assets/") && super::compressible(mime_of(&path)) {
        if let Some(bytes) = file(&format!("{path}.br")) {
            return Some((path, bytes, true));
        }
    }
    if !path.is_empty() {
        if let Some(bytes) = file(&path) {
            return Some((path, bytes, false));
        }
    }
    Some(("index.html".to_owned(), file("index.html")?, false))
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
    let file = full.canonicalize().ok()?;
    (file.starts_with(root.canonicalize().ok()?) && file.is_file()).then_some(file)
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
    let accepts = super::immutable::encoding(request.headers());
    let brotli = method == Method::GET && accepts == Some("br");
    let found = match app.web.clone() {
        None => read(None, path, brotli),
        Some(root) => tokio::task::spawn_blocking(move || read(Some(&root), path, brotli))
            .await
            .ok()
            .flatten(),
    };
    let Some((served, body, precompressed)) = found else {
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
    let keep = served.starts_with("assets/")
        && super::compressible(kind)
        && (precompressed || body.len() >= usize::from(super::SMALLEST));
    let (body, encoding) = if precompressed {
        (body, Some("br"))
    } else if let (true, Some(codec)) = (keep && method == Method::GET, accepts) {
        let plain = body.clone();
        let compressed =
            tokio::task::spawn_blocking(move || super::immutable::compressed(&plain, codec))
                .await
                .ok()
                .flatten();
        compressed.map_or((body, None), |bytes| (bytes, Some(codec)))
    } else {
        (body, None)
    };
    let length = body.len();
    let mut response = Response::new(if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(body)
    });
    let headers = response.headers_mut();
    if keep {
        headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    if let Some(codec) = encoding {
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static(codec));
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    }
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
        #[cfg(unix)]
        {
            let elsewhere = tempfile::tempdir().unwrap();
            let secret = elsewhere.path().join("secret");
            std::fs::write(&secret, "private").unwrap();
            std::os::unix::fs::symlink(secret, root.path().join("link.js")).unwrap();
            assert!(file_in(root.path(), "link.js").is_none());
            let (name, body, _) = read(Some(root.path()), "link.js".to_owned(), false).unwrap();
            assert_eq!(name, "index.html");
            assert_eq!(body, "x");
        }
        assert_eq!(mime_of("assets/app-1.js"), "text/javascript");
        assert_eq!(percent_decode("a%20b"), "a b");
        assert!(embedded_file("../index.html").is_none());
        assert!(embedded_file("/etc/passwd").is_none());
    }

    #[test]
    fn a_brotli_asset_keeps_the_original_name_and_mime_type() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("assets")).unwrap();
        std::fs::write(root.path().join("assets/app.js"), "source").unwrap();
        std::fs::write(root.path().join("assets/app.js.br"), "compressed").unwrap();
        let asset = "assets/app.js";
        let (served, bytes, encoded) = read(Some(root.path()), asset.to_owned(), true).unwrap();
        assert_eq!(served, asset);
        assert_eq!(mime_of(&served), "text/javascript");
        assert!(encoded);
        assert_eq!(bytes, "compressed");
        let (_, bytes, encoded) = read(Some(root.path()), asset.to_owned(), false).unwrap();
        assert!(!encoded);
        assert_eq!(bytes, "source");
    }

    /// A build with the UI inside serves it from memory: the shell, a hashed asset, and the shell for any page.
    #[cfg(feature = "embed-web")]
    #[test]
    fn the_built_in_ui_is_served() {
        assert!(embedded());
        assert!(embedded_file("index.html").is_some());
        assert!(embedded_file("./index.html").is_some());
        let (served, _, _) = read(None, "p/some-project".to_owned(), false).unwrap();
        assert_eq!(served, "index.html");
        let asset = EMBEDDED
            .iter()
            .find(|(served, _)| served.starts_with("assets/"))
            .map(|(served, _)| (*served).to_owned())
            .unwrap();
        assert_eq!(read(None, asset.clone(), false).unwrap().0, asset);
    }
}
