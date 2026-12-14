//! The photos of who started each project (`Project::created_by`, the cloud's `createdBy`): Google's, by address,
//! fetched here once and kept in the cache, so Home's cards don't each ask Google (which limits those addresses) and
//! the photos stay when offline. Only Google's photo hosts are fetched; anything else, or a photo that won't come, is
//! a 404 and the UI shows initials (avatars.ts).
//!
//!   GET /api/avatar?url=   the photo, `private, max-age=86400`; 404 with no body otherwise

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use axum::extract::{RawQuery, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use tokio::sync::OnceCell;

use crate::http::host::query_param;
use crate::{diag, App};

/// The size asked of Google: twice the largest avatar shown.
const SIZE: u32 = 96;
const MAX_BYTES: usize = 512 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);
/// A photo that wouldn't come isn't asked for again for this long.
const MISS: Duration = Duration::from_secs(10 * 60);

/// The address to fetch for `given`, sized; None when it isn't a Google photo.
pub fn source(given: &str) -> Option<String> {
    let url = reqwest::Url::parse(given).ok()?;
    let host = url.host_str()?;
    let google = host
        .strip_prefix("lh")
        .and_then(|rest| rest.strip_suffix(".googleusercontent.com"))
        .is_some_and(|digits| {
            !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
        });
    if url.scheme() != "https"
        || !google
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let path = url.path();
    // A size already asked (`=s64-c`) is replaced, else one is added.
    let sized = match path.rfind('=') {
        Some(at)
            if path.get(at + 1..).is_some_and(|tail| {
                !tail.is_empty()
                    && tail
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            }) =>
        {
            format!("{}=s{SIZE}-c", path.get(..at).unwrap_or_default())
        }
        _ => format!("{path}=s{SIZE}-c"),
    };
    Some(format!("https://{host}{sized}"))
}

/// The image's type from its first bytes; None when it isn't one shown.
pub fn type_of(bytes: &[u8]) -> Option<&'static str> {
    let starts = |prefix: &[u8]| bytes.starts_with(prefix);
    if starts(&[0xff, 0xd8]) {
        Some("image/jpeg")
    } else if starts(&[0x89, b'P', b'N', b'G']) {
        Some("image/png")
    } else if starts(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()) {
        Some("image/webp")
    } else if starts(b"GIF8") {
        Some("image/gif")
    } else {
        None
    }
}

#[derive(Default)]
struct Asked {
    missed: HashMap<String, Instant>,
    fetching: HashMap<String, Arc<OnceCell<bool>>>,
}

static ASKED: LazyLock<Mutex<Asked>> = LazyLock::new(Mutex::default);

/// No redirects (a photo host that sends one elsewhere isn't followed), no referrer, no cookies.
static HTTP: LazyLock<Option<reqwest::Client>> = LazyLock::new(|| {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(TIMEOUT)
        .build()
        .ok()
});

fn file_of(cache: &Path, url: &str) -> PathBuf {
    let digest = Sha256::digest(url.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    cache.join("avatars").join(hex.get(..32).unwrap_or(&hex))
}

async fn fetch_to(url: &str, out: &Path) -> Result<bool, String> {
    let Some(http) = HTTP.as_ref() else {
        return Err("no HTTP client".to_owned());
    };
    let response = http
        .get(url)
        .header(header::ACCEPT, "image/*")
        .send()
        .await
        .map_err(|error| error.without_url().to_string())?;
    if !response.status().is_success() {
        return Ok(false);
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| error.without_url().to_string())?;
    if bytes.is_empty() || bytes.len() > MAX_BYTES || type_of(&bytes).is_none() {
        return Ok(false);
    }
    let out = out.to_path_buf();
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        if let Some(dir) = out.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = out.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&tmp, &bytes)?;
        std::fs::rename(&tmp, &out)
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.to_string())?;
    Ok(true)
}

fn none() -> Response {
    StatusCode::NOT_FOUND.into_response()
}

/// The photo kept for `url`, fetched first when it isn't (once at a time per address).
async fn photo(app: &App, url: &str) -> Option<Vec<u8>> {
    let out = file_of(&app.store.cache_dir(), url);
    let reading = out.clone();
    let kept = tokio::task::spawn_blocking(move || std::fs::read(&reading).ok())
        .await
        .ok()
        .flatten();
    if kept.is_some() {
        return kept;
    }
    let cell = {
        let mut asked = ASKED.lock();
        if asked.missed.get(url).is_some_and(|at| at.elapsed() < MISS) {
            return None;
        }
        Arc::clone(asked.fetching.entry(url.to_owned()).or_default())
    };
    let came = *cell
        .get_or_init(|| async {
            fetch_to(url, &out).await.unwrap_or_else(|error| {
                diag::warn("avatars", &format!("a photo: {error}"));
                false
            })
        })
        .await;
    {
        let mut asked = ASKED.lock();
        if asked
            .fetching
            .get(url)
            .is_some_and(|kept| Arc::ptr_eq(kept, &cell))
        {
            asked.fetching.remove(url);
        }
        if !came {
            asked.missed.insert(url.to_owned(), Instant::now());
            asked.missed.retain(|_, at| at.elapsed() < MISS);
        }
    }
    if !came {
        return None;
    }
    tokio::task::spawn_blocking(move || std::fs::read(&out).ok())
        .await
        .ok()
        .flatten()
}

async fn avatar(State(app): State<Arc<App>>, RawQuery(raw): RawQuery) -> Response {
    let given = raw
        .as_deref()
        .and_then(|query| query_param(query, "url"))
        .unwrap_or_default();
    let Some(url) = source(&given) else {
        return none();
    };
    let Some(bytes) = photo(&app, &url).await else {
        return none();
    };
    let kind = type_of(&bytes).unwrap_or("application/octet-stream");
    (
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "private, max-age=86400"),
        ],
        bytes,
    )
        .into_response()
}

pub fn routes() -> Router<Arc<App>> {
    Router::new().route("/api/avatar", get(avatar))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_google_photos_are_fetched_and_sized() {
        assert_eq!(
            source("https://lh3.googleusercontent.com/a/abc=s64-c?x=1#y").as_deref(),
            Some("https://lh3.googleusercontent.com/a/abc=s96-c")
        );
        assert_eq!(
            source("https://lh5.googleusercontent.com/a/abc").as_deref(),
            Some("https://lh5.googleusercontent.com/a/abc=s96-c")
        );
        assert_eq!(source("http://lh3.googleusercontent.com/a/abc"), None);
        assert_eq!(source("https://lh.googleusercontent.com/a/abc"), None);
        assert_eq!(source("https://evil.com/lh3.googleusercontent.com"), None);
        assert_eq!(source("https://lh3.googleusercontent.com:8443/a"), None);
        assert_eq!(source("https://me@lh3.googleusercontent.com/a"), None);
        assert_eq!(source("not a url"), None);
    }

    #[test]
    fn images_are_sniffed() {
        assert_eq!(type_of(&[0xff, 0xd8, 0xff]), Some("image/jpeg"));
        assert_eq!(type_of(b"\x89PNG\r\n"), Some("image/png"));
        assert_eq!(type_of(b"RIFF\0\0\0\0WEBPVP8"), Some("image/webp"));
        assert_eq!(type_of(b"GIF89a"), Some("image/gif"));
        assert_eq!(type_of(b"<html>"), None);
    }
}
