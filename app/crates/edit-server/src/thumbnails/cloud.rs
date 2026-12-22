//! Thumbnails live in mamagi (the `thumbnails` module), reached through the relay's `/v1/ideas/convex` as ideas are
//! (thumbnails/cloud.ts): the team's, so nothing of one is kept only on one Mac. Each is read and changed here first
//! and pushed behind (team_docs.rs). Pictures go to R2 under `edit/thumbnails/<id>/`, the team's overlays under
//! `edit/thumbnails/assets/`.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use super::types::{summarize, Thumbnail};
use crate::cloud::Verb;
use crate::ideas::cloud::{convex_for, hex::encode_sha};
use crate::team_docs::{now, Failure, Spec};
use crate::App;

pub(super) async fn call(app: &App, kind: &str, path: &str, args: Value) -> Result<Value, Failure> {
    convex_for(app, "thumbnails", kind, path, args).await
}

/// A thumbnail as now read: exposure was Edit's own units (50 to a stop) before it was Camera Raw's stops; a stored
/// one beyond a stop's range is an old one, divided back to the stops it meant.
pub fn with_stops(mut thumb: Thumbnail) -> Thumbnail {
    for layer in &mut thumb.design.layers {
        if layer.get("kind").and_then(Value::as_str) != Some("image") {
            continue;
        }
        let Some(adjust) = layer.get_mut("adjust").and_then(Value::as_object_mut) else {
            continue;
        };
        if let Some(exposure) = adjust.get("exposure").and_then(Value::as_f64) {
            if exposure.abs() > 5.0 {
                adjust.insert("exposure".into(), super::types::num(exposure / 50.0));
            }
        }
    }
    thumb
}

pub struct ThumbnailsSpec;

impl Spec for ThumbnailsSpec {
    type Doc = Thumbnail;
    const KIND: &'static str = "thumbnails";

    async fn fetch(
        &self,
        app: &Arc<App>,
        id: &str,
    ) -> Result<Option<crate::team_docs::Fetched<Thumbnail>>, Failure> {
        let found = call(app, "query", "thumbnails:get", json!({ "thumbId": id })).await?;
        if found.is_null() {
            return Ok(None);
        }
        let body = found.get("body").cloned().unwrap_or(Value::Null);
        let thumb: Thumbnail = serde_json::from_value(body)
            .map_err(|error| Failure::Said(format!("the cloud's thumbnail {id}: {error}")))?;
        Ok(Some(crate::team_docs::Fetched::new(
            with_stops(thumb),
            &found,
        )))
    }

    async fn list(&self, app: &Arc<App>) -> Result<Vec<Value>, Failure> {
        let rows = call(app, "query", "thumbnails:list", json!({})).await?;
        Ok(rows
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|mut row| {
                let object = row.as_object_mut()?;
                let id = object.remove("thumbId")?;
                object.insert("id".to_owned(), id);
                Some(row)
            })
            .collect())
    }

    async fn commit(
        &self,
        app: &Arc<App>,
        thumb: &Thumbnail,
        base_rev: i64,
        by: &str,
    ) -> Result<i64, Failure> {
        let mut body = thumb.clone();
        body.updated_at = now();
        let summary = summarize(&body);
        let mut args = json!({ "thumbId": thumb.id, "baseRev": base_rev, "body": body, "summary": summary, "by": by });
        // Its workspace when it has one (the cloud keeps what it had otherwise; none is Interrogation's).
        if let (Some(workspace), Some(object)) = (&thumb.workspace, args.as_object_mut()) {
            object.insert("workspace".to_owned(), json!(workspace));
        }
        let answer = call(app, "mutation", "thumbnails:commit", args).await?;
        answer
            .get("rev")
            .and_then(crate::team_docs::number)
            .ok_or_else(|| Failure::Said("thumbnails:commit said no rev".to_owned()))
    }

    async fn remove(&self, app: &Arc<App>, id: &str, by: &str) -> Result<(), Failure> {
        call(
            app,
            "mutation",
            "thumbnails:remove",
            json!({ "thumbId": id, "by": by }),
        )
        .await
        .map(|_| ())
    }

    fn missing(&self) -> Failure {
        Failure::Missing("This thumbnail was deleted.".to_owned())
    }

    fn row_of(&self, thumb: &Thumbnail, rev: i64, by: &str, old: Option<&Value>) -> Value {
        let mut row = json!({ "createdBy": null });
        if let (Some(object), Some(old)) = (row.as_object_mut(), old.and_then(Value::as_object)) {
            for (key, value) in old {
                object.insert(key.clone(), value.clone());
            }
        }
        let updated_by = if by.is_empty() {
            old.and_then(|old| old.get("updatedBy"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        } else {
            by.to_owned()
        };
        if let Some(object) = row.as_object_mut() {
            object.insert("id".to_owned(), json!(thumb.id));
            object.insert("rev".to_owned(), json!(rev));
            object.insert("summary".to_owned(), summarize(thumb));
            object.insert("updatedAt".to_owned(), json!(thumb.updated_at));
            object.insert("updatedBy".to_owned(), json!(updated_by));
            if let Some(workspace) = &thumb.workspace {
                object.insert("workspace".to_owned(), json!(workspace));
            }
        }
        row
    }
}

/// Where bytes go on R2 under `folder`: named by their hash.
pub fn key_of(folder: &str, bytes: &[u8], extension: &str) -> String {
    let hash = encode_sha(bytes);
    format!(
        "edit/thumbnails/{folder}/{}.{extension}",
        hash.get(..24).unwrap_or(&hash)
    )
}

/// Bytes put on R2 under `folder` (named by their hash): the key. Each try is bounded and a failed one (a dropped
/// connection, R2 busy) is tried again a few times, a fresh address each time: a picture OpenArt was paid for went
/// up in one PUT, with no time limit, and was lost when it failed (Nov 16 audit).
pub async fn put(
    app: &App,
    folder: &str,
    bytes: Vec<u8>,
    content_type: &str,
    extension: &str,
) -> Result<String, String> {
    let key = key_of(folder, &bytes, extension);
    let (timeout, waits) = {
        let putting = app.thumbnails.putting.lock();
        (putting.0, putting.1.clone())
    };
    let mut attempt = 0;
    loop {
        let failure = match app.cloud.presign(&key, Verb::Put, None, false).await {
            Err(error) => error.message().to_owned(),
            Ok(url) => {
                let sent = app
                    .relay
                    .http()
                    .put(url)
                    .header("content-type", content_type)
                    .body(bytes.clone())
                    .timeout(timeout)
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
            "thumbnails",
            &format!(
                "putting {key} up: {failure}; trying again in {} s",
                (wait + 500) / 1000
            ),
        );
        tokio::time::sleep(Duration::from_millis(wait)).await;
        attempt += 1;
    }
}

/// A picture's bytes from R2 (`Missing` when it isn't there).
pub async fn bytes_of(app: &App, key: &str) -> Result<Vec<u8>, Failure> {
    let url = app
        .cloud
        .presign(key, Verb::Get, None, false)
        .await
        .map_err(|error| Failure::Said(error.message().to_owned()))?;
    let answer = app
        .relay
        .http()
        .get(url)
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .map_err(|error| Failure::Said(error.to_string()))?;
    if !answer.status().is_success() {
        return Err(Failure::Missing(
            "That picture isn't in the cloud.".to_owned(),
        ));
    }
    answer
        .bytes()
        .await
        .map(|bytes| bytes.to_vec())
        .map_err(|error| Failure::Said(error.to_string()))
}

/// Adds or changes one of the team's overlays and pictures (its body: key, name, note, kind, width, height).
pub async fn put_asset(app: &App, id: &str, body: &Value, by: &str) -> Result<(), Failure> {
    call(
        app,
        "mutation",
        "thumbnails:putAsset",
        json!({ "assetId": id, "body": body, "by": by }),
    )
    .await
    .map(|_| ())
}

/// The team's own overlays and pictures.
pub async fn team_assets(app: &App) -> Result<Vec<Value>, Failure> {
    let rows = call(app, "query", "thumbnails:listAssets", json!({})).await?;
    Ok(rows
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|row| {
            let mut body = row.get("body")?.as_object()?.clone();
            body.insert("id".to_owned(), row.get("assetId")?.clone());
            Some(Value::Object(body))
        })
        .collect())
}
