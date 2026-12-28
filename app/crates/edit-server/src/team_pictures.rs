//! Pictures in team documents use content-addressed keys. A retry reuses the
//! bytes with a fresh URL. A permanent refusal is shown immediately.
use crate::cloud::Verb;
use crate::App;
use axum::body::Bytes;
use sha2::{Digest, Sha256};
use std::time::Duration;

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
