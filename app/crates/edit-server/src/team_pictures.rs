//! Pictures in team documents use content-addressed keys. A retry reuses the
//! bytes with a fresh URL. A permanent refusal is shown immediately.
use crate::cloud::Verb;
use crate::http::body::{bounded, media_type};
use crate::http::error::{bad, bad_if, ApiResult};
use crate::App;
use axum::body::Bytes;
use axum::extract::Request;
use sha2::{Digest, Sha256};
use std::time::Duration;

/// A picture's type, as its extension.
pub(crate) fn extension_of(kind: &str) -> Option<&'static str> {
    match kind {
        "image/jpeg" => Some("jpg"),
        "image/png" => Some("png"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        _ => None,
    }
}

/// A picture's name as the images list shows it: without its extension or odd marks.
pub(crate) fn clean_name(name: &str, fallback: &str) -> String {
    let stem = crate::patterns::replaced(crate::re!(r"(?i)\.[a-z0-9]{2,5}$"), name, "");
    let words = crate::patterns::replaced(crate::re!(r"[^\p{L}\p{N} _-]+"), &stem, " ");
    let out: String = words.trim().chars().take(80).collect();
    if out.is_empty() {
        fallback.to_owned()
    } else {
        out
    }
}

/// Retain the HTTP buffer through signing, retries and local caching.
pub(crate) struct Upload {
    pub bytes: Bytes,
    pub kind: String,
    pub extension: &'static str,
}
impl Upload {
    /// Ideas also accept animated references. Preserve the outer request
    /// limit and the more specific picture size error within that limit.
    pub async fn idea(request: Request) -> ApiResult<Self> {
        let kind = media_type(request.headers()).to_owned();
        let bytes = bounded(request, 16 * 1024 * 1024).await?;
        let extension =
            extension_of(&kind).ok_or_else(|| bad("Add a JPEG, PNG, WebP or GIF picture."))?;
        bad_if(
            bytes.is_empty() || bytes.len() > 15 * 1024 * 1024,
            "A picture is at most 15 MB.",
        )?;
        Ok(Self {
            bytes,
            kind,
            extension,
        })
    }
    pub async fn thumbnail(request: Request) -> ApiResult<Self> {
        let kind = media_type(request.headers()).to_owned();
        let extension = extension_of(&kind)
            .filter(|ext| *ext != "gif")
            .ok_or_else(|| bad("Add a JPEG, PNG or WebP picture."))?;
        let bytes = bounded(request, 20 * 1024 * 1024).await?;
        Ok(Self {
            bytes,
            kind,
            extension,
        })
    }
}

pub(crate) fn encode_sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(crate) fn key_of(folder: &str, bytes: &[u8], extension: &str) -> String {
    let hash = encode_sha(bytes);
    format!("{folder}/{}.{extension}", hash.get(..24).unwrap_or(&hash))
}

/// Hash the bytes once, off the request worker. A paid picture also uses
/// this key to keep a local copy before making the first upload attempt.
pub(crate) async fn keyed(
    folder: &str,
    bytes: Bytes,
    extension: &str,
) -> Result<(String, Bytes), String> {
    let (folder, extension) = (folder.to_owned(), extension.to_owned());
    let (key, bytes) =
        crate::blocking(move || (key_of(&folder, &bytes, &extension), bytes)).await?;
    crate::reject_if(!key.starts_with("edit/"), "Not an Edit picture key.")?;
    Ok((key, bytes))
}

/// Keep the same key across attempts, including when a response was lost after a successful upload.
pub(crate) async fn put(
    app: &App,
    folder: &str,
    bytes: impl Into<Bytes>,
    content_type: &str,
    extension: &str,
) -> Result<String, String> {
    let (key, bytes) = keyed(folder, bytes.into(), extension).await?;
    app.cloud.put_document(&key, bytes, content_type).await?;
    Ok(key)
}

pub(crate) async fn fetch(
    app: &App,
    key: &str,
    timeout: Duration,
) -> Result<reqwest::Response, String> {
    let url = app.cloud.presign(key, Verb::Get, None, false).await?;
    app.cloud
        .send_r2(
            app.relay.http().get(url).timeout(timeout),
            "could not reach R2",
        )
        .await
        .map_err(|e| e.message().to_owned())
}

#[tokio::test]
async fn pictures_share_the_upload_buffer_and_keep_workspace_limits() {
    use axum::http::{header, StatusCode};
    let data = Bytes::from_static(b"frame");
    let sent = |kind: &str, n: usize| {
        Request::builder()
            .header(header::CONTENT_TYPE, kind)
            .header(header::CONTENT_LENGTH, n)
            .body(axum::body::Body::from(data.clone()))
            .unwrap()
    };
    for (kind, ext) in [
        ("image/png; metadata=1", "png"),
        ("image/jpeg", "jpg"),
        ("image/webp", "webp"),
    ] {
        let idea = Upload::idea(sent(kind, data.len())).await.unwrap();
        let thumb = Upload::thumbnail(sent(kind, data.len())).await.unwrap();
        for upload in [idea, thumb] {
            assert_eq!(upload.extension, ext);
            assert_eq!(upload.bytes, data);
            assert_eq!(upload.bytes.as_ptr(), data.as_ptr());
        }
    }
    assert_eq!(
        Upload::idea(sent("image/gif", data.len()))
            .await
            .unwrap()
            .extension,
        "gif"
    );
    assert_eq!(
        Upload::thumbnail(sent("image/gif", data.len()))
            .await
            .err()
            .unwrap()
            .status,
        StatusCode::BAD_REQUEST
    );
    // Keep the same order of size and format errors as each workspace's clients expect.
    let large = 21 * 1024 * 1024;
    assert_eq!(
        Upload::idea(sent("text/plain", large))
            .await
            .err()
            .unwrap()
            .status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        Upload::thumbnail(sent("text/plain", large))
            .await
            .err()
            .unwrap()
            .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        Upload::thumbnail(sent("image/png", large))
            .await
            .err()
            .unwrap()
            .status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let empty = Request::builder()
        .header(header::CONTENT_TYPE, "image/jpeg")
        .body(axum::body::Body::empty())
        .unwrap();
    assert_eq!(
        Upload::idea(empty).await.err().unwrap().message,
        "A picture is at most 15 MB."
    );
    assert_eq!(clean_name("🖼.png", "picture"), "picture");
    assert_eq!(clean_name(&"決".repeat(90), "picture"), "決".repeat(80));
}
