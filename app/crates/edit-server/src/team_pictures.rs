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

/// Keep the same key across attempts, including when a response was lost after a successful upload.
pub(crate) async fn put(
    app: &App,
    folder: &str,
    bytes: Vec<u8>,
    content_type: &str,
    extension: &str,
) -> Result<String, String> {
    let key = key_of(folder, &bytes, extension);
    // Bytes shares the upload buffer across retries, even for a full-size picture.
    let bytes = Bytes::from(bytes);
    let waits = [2, 8, 30];
    let unit = app.cloud.timing().retry_unit;
    let owner = app.accounts.who();
    let mut attempt = 0;
    loop {
        if owner != app.accounts.who() {
            return Err("Reopen the project to upload this picture.".to_owned());
        }
        let failure = match app.cloud.presign(&key, Verb::Put, None, false).await {
            Err(error) if !error.temporary() => return Err(error.message().to_owned()),
            Err(error) => error.message().to_owned(),
            Ok(url) => {
                if owner != app.accounts.who() {
                    return Err("Reopen the project to upload this picture.".to_owned());
                }
                let sent = app
                    .relay
                    .http()
                    .put(url)
                    .header("content-type", content_type)
                    .body(bytes.clone())
                    .timeout(Duration::from_secs(120))
                    .send()
                    .await;
                match sent {
                    Ok(answer) if answer.status().is_success() => return Ok(key),
                    Ok(answer) => {
                        let status = answer.status().as_u16();
                        let said = format!("the cloud refused the picture ({status})");
                        // A refusal that isn't passing (a bad address, no access) won't change on asking again.
                        if status < 500 && status != 408 && status != 429 {
                            return Err(said);
                        }
                        said
                    }
                    Err(error) => error.to_string(),
                }
            }
        };
        let Some(wait) = waits.get(attempt).copied() else {
            return Err(format!("{failure}; tried {} times", attempt + 1));
        };
        crate::diag::warn(
            "pictures",
            &format!(
                "putting {key} up: {failure}; trying again in {} s",
                (unit * wait).as_secs()
            ),
        );
        tokio::time::sleep(unit * wait).await;
        attempt += 1;
    }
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
    app.relay
        .http()
        .get(url)
        .timeout(timeout)
        .send()
        .await
        .map_err(|error| error.to_string())
}
