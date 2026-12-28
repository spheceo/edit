//! Original pictures for Ideas. Document sync lives in team_docs.
pub(crate) use crate::team_pictures::put as put_picture;
use crate::App;
use std::time::Duration;

/// A picture's bytes from R2, with its type.
pub async fn get_picture(app: &App, key: &str) -> Result<(Vec<u8>, String), String> {
    let answer = crate::team_pictures::fetch(app, key, Duration::from_secs(60)).await?;
    crate::service::check_status(&answer, |code| format!("the cloud answered {code}"))?;
    let kind = answer
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("image/jpeg")
        .to_owned();
    let bytes = answer
        .bytes()
        .await
        .map_err(crate::service::request_error)?;
    Ok((bytes.to_vec(), kind))
}
