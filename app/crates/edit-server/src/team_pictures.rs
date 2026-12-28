//! Pictures in team documents use content-addressed keys. A retry reuses the
//! bytes with a fresh URL. A permanent refusal is shown immediately.
use crate::cloud::Verb;
use crate::App;
use sha2::{Digest, Sha256};
use std::time::Duration;

pub(crate) fn encode_sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(crate) fn key_of(folder: &str, bytes: &[u8], extension: &str) -> String {
    let hash = encode_sha(bytes);
    format!("{folder}/{}.{extension}", hash.get(..24).unwrap_or(&hash))
}

/// Keep the same key across attempts, including when a response was lost after a successful upload.
pub(crate) async fn put(
    app: &App,
    folder: &str,
    bytes: Vec<u8>,
    content_type: &str,
    extension: &str,
) -> Result<String, String> {
    let key = key_of(folder, &bytes, extension);
    crate::reject_if(!key.starts_with("edit/"), "Not an Edit picture key.")?;
    app.cloud
        .put_document(&key, bytes, content_type)
        .await
        .map_err(|e| e.message().to_owned())?;
    Ok(key)
}

pub(crate) async fn fetch(
    app: &App,
    key: &str,
    timeout: Duration,
) -> Result<reqwest::Response, String> {
    let url = app
        .cloud
        .presign(key, Verb::Get, None, false)
        .await
        .map_err(|error| error.message().to_owned())?;
    app.cloud
        .send_r2(
            app.relay.http().get(url).timeout(timeout),
            "could not reach R2",
        )
        .await
        .map_err(|e| e.message().to_owned())
}
