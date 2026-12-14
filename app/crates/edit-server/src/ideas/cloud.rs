//! Ideas live in mamagi (the `ideas` module), reached through the relay's `/v1/ideas/convex` (ideas/cloud.ts): the
//! team's, so nothing of an idea is kept only on one Mac. Each is read and changed here first, a copy kept on this
//! computer and pushed behind (team_docs.rs): a change commits naming the rev it began from, and overtaken by another
//! Mac's it's made again on top, so neither is lost.

use std::sync::Arc;
use std::time::Duration;

use axum::http::Method;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::types::{summarize, Idea};
use crate::cloud::Verb;
use crate::team_docs::{now, Failure, Spec};
use crate::App;

/// A call to mamagi's ideas module through the relay: its value, or its refusal (`conflict`, `missing`) in its words.
pub async fn convex(app: &App, kind: &str, path: &str, args: Value) -> Result<Value, Failure> {
    convex_for(app, "ideas", kind, path, args).await
}

/// The same, for another of mamagi's modules behind that route (`feature`: thumbnails), named in a refusal.
pub async fn convex_for(
    app: &App,
    feature: &str,
    kind: &str,
    path: &str,
    args: Value,
) -> Result<Value, Failure> {
    let answer = app
        .relay
        .json(
            Method::POST,
            "/v1/ideas/convex",
            Some(&json!({ "kind": kind, "path": path, "args": args })),
            feature,
            Duration::from_secs(60),
        )
        .await?;
    if answer.get("status").and_then(Value::as_str) == Some("success") {
        return Ok(answer.get("value").cloned().unwrap_or(Value::Null));
    }
    let data = answer.get("errorData").filter(|data| data.is_object());
    let said = data
        .and_then(|data| data.get("message"))
        .and_then(Value::as_str)
        .or_else(|| answer.get("errorMessage").and_then(Value::as_str))
        .unwrap_or("the cloud refused")
        .to_owned();
    Err(
        match data
            .and_then(|data| data.get("code"))
            .and_then(Value::as_str)
        {
            Some("conflict") => Failure::Conflict(said),
            Some("missing") => Failure::Missing(said),
            _ => Failure::Said(said),
        },
    )
}

pub struct IdeasSpec;

impl Spec for IdeasSpec {
    type Doc = Idea;
    const KIND: &'static str = "ideas";

    async fn fetch(&self, app: &Arc<App>, id: &str) -> Result<Option<(Idea, i64)>, Failure> {
        let found = convex(app, "query", "ideas:get", json!({ "ideaId": id })).await?;
        if found.is_null() {
            return Ok(None);
        }
        let rev = found
            .get("rev")
            .and_then(crate::team_docs::number)
            .unwrap_or(0);
        let body = found.get("body").cloned().unwrap_or(Value::Null);
        let idea: Idea = serde_json::from_value(body)
            .map_err(|error| Failure::Said(format!("the cloud's idea {id}: {error}")))?;
        Ok(Some((idea, rev)))
    }

    async fn list(&self, app: &Arc<App>) -> Result<Vec<Value>, Failure> {
        let rows = convex(app, "query", "ideas:list", json!({})).await?;
        Ok(rows
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|mut row| {
                let object = row.as_object_mut()?;
                let id = object.remove("ideaId")?;
                object.insert("id".to_owned(), id);
                if object.get("workspace").is_none_or(Value::is_null) {
                    object.insert("workspace".to_owned(), json!("interrogation"));
                }
                Some(row)
            })
            .collect())
    }

    async fn commit(
        &self,
        app: &Arc<App>,
        idea: &Idea,
        base_rev: i64,
        by: &str,
    ) -> Result<i64, Failure> {
        let mut body = idea.clone();
        body.updated_at = now();
        let summary = summarize(&body);
        let answer = convex(
            app,
            "mutation",
            "ideas:commit",
            json!({
                "ideaId": idea.id, "workspace": idea.workspace, "baseRev": base_rev,
                "body": body, "summary": summary, "by": by,
            }),
        )
        .await?;
        answer
            .get("rev")
            .and_then(crate::team_docs::number)
            .ok_or_else(|| Failure::Said("ideas:commit said no rev".to_owned()))
    }

    async fn remove(&self, app: &Arc<App>, id: &str, by: &str) -> Result<(), Failure> {
        convex(
            app,
            "mutation",
            "ideas:remove",
            json!({ "ideaId": id, "by": by }),
        )
        .await
        .map(|_| ())
    }

    fn missing(&self) -> Failure {
        Failure::Missing("This idea was deleted.".to_owned())
    }

    fn row_of(&self, idea: &Idea, rev: i64, by: &str, old: Option<&Value>) -> Value {
        let mut row = json!({ "createdBy": null });
        let object = row.as_object_mut();
        if let (Some(object), Some(old)) = (object, old.and_then(Value::as_object)) {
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
            object.insert("id".to_owned(), json!(idea.id));
            object.insert("workspace".to_owned(), json!(idea.workspace));
            object.insert("rev".to_owned(), json!(rev));
            object.insert("summary".to_owned(), summarize(idea));
            object.insert("updatedAt".to_owned(), json!(idea.updated_at));
            object.insert("updatedBy".to_owned(), json!(updated_by));
        }
        row
    }
}

/// A picture put in a folder on R2 (`<prefix>/<hash>.<extension>`, named by its bytes): its key.
pub async fn put_picture(
    app: &App,
    prefix: &str,
    bytes: Vec<u8>,
    content_type: &str,
    extension: &str,
) -> Result<String, String> {
    let hash = hex::encode_sha(&bytes);
    let key = format!("{prefix}/{}.{extension}", hash.get(..24).unwrap_or(&hash));
    let url = app
        .cloud
        .presign(&key, Verb::Put, None, false)
        .await
        .map_err(|error| error.message().to_owned())?;
    let answer = app
        .relay
        .http()
        .put(url)
        .header("content-type", content_type)
        .body(bytes)
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .map_err(|error| format!("the cloud couldn't take the picture: {error}"))?;
    if !answer.status().is_success() {
        return Err(format!(
            "the cloud refused the picture ({})",
            answer.status().as_u16()
        ));
    }
    Ok(key)
}

/// A picture's bytes from R2, with its type.
pub async fn get_picture(app: &App, key: &str) -> Result<(Vec<u8>, String), String> {
    let url = app
        .cloud
        .presign(key, Verb::Get, None, false)
        .await
        .map_err(|error| error.message().to_owned())?;
    let answer = app
        .relay
        .http()
        .get(url)
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if !answer.status().is_success() {
        return Err(format!("the cloud answered {}", answer.status().as_u16()));
    }
    let kind = answer
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("image/jpeg")
        .to_owned();
    let bytes = answer.bytes().await.map_err(|error| error.to_string())?;
    Ok((bytes.to_vec(), kind))
}

pub mod hex {
    use super::{Digest, Sha256};

    /// sha256 as hex.
    pub fn encode_sha(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}
