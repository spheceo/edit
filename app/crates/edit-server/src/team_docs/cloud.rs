//! Ideas and Thumbnails use the same relay contract. IDs and workspaces
//! belong to each document type. Only a complete listing proves deletion.
use super::{now, number, Doc, Failure, Fetched, TeamDocs};
use crate::{
    fields::{Fields as _, OptionalFields as _},
    App,
};
use axum::http::Method;
use serde_json::{json, Value};
use std::time::Duration;

pub(crate) async fn convex_for(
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
    if answer.string("status") == Some("success") {
        return Ok(answer.value_or_null("value"));
    }
    let data = answer.get("errorData").filter(|data| data.is_object());
    let said = data
        .and_then(|data| data.string("message"))
        .or_else(|| answer.string("errorMessage"))
        .unwrap_or("the cloud refused")
        .to_owned();
    Err(match data.and_then(|data| data.string("code")) {
        Some("conflict") => Failure::Conflict(said),
        Some("missing") => Failure::Missing(said),
        _ => Failure::Said(said),
    })
}

impl<D: Doc> TeamDocs<D> {
    async fn call(app: &App, kind: &str, action: &str, args: Value) -> Result<Value, Failure> {
        convex_for(app, D::KIND, kind, &format!("{}:{action}", D::KIND), args).await
    }
    pub(super) async fn fetch(app: &App, id: &str) -> Result<Option<Fetched<D>>, Failure> {
        let mut found = Self::call(app, "query", "get", json!({(D::ID_FIELD):id})).await?;
        if found.is_null() {
            return Ok(None);
        }
        let body = found.get_mut("body").map(Value::take).unwrap_or_default();
        let doc: D = serde_json::from_value(body)
            .map_err(|e| Failure::Said(format!("the cloud's {} {id}: {e}", D::PROJECT_TYPE)))?;
        if doc.id() != id {
            return Err(Failure::Said(format!(
                "The cloud returned a different {}.",
                D::PROJECT_TYPE
            )));
        }
        Ok(Some(Fetched::new(doc.into_current(), &found)))
    }
    pub(super) async fn listing(app: &App) -> Result<(Vec<Value>, bool), Failure> {
        let result = Self::call(app, "query", "list", json!({"withCoverage":true})).await;
        let value = match result {
            // Old relays reject new arguments. Never retry a permission refusal.
            Err(Failure::Service {
                status: Some(400), ..
            }) => Self::call(app, "query", "list", json!({})).await?,
            Err(Failure::Said(e))
                if e.contains("withCoverage") || e.contains("Value does not match validator") =>
            {
                Self::call(app, "query", "list", json!({})).await?
            }
            other => other?,
        };
        Self::rows_from(value)
    }

    fn rows_from(mut result: Value) -> Result<(Vec<Value>, bool), Failure> {
        let invalid = || Failure::Said(format!("Invalid {} list", D::KIND));
        let complete = result.boolean("complete") == Some(true);
        let mut rows = match result.get_mut("rows").map(Value::take).unwrap_or(result) {
            Value::Array(rows) => rows,
            _ => return Err(invalid()),
        };
        for row in &mut rows {
            let fields = row.as_object_mut().ok_or_else(invalid)?;
            let id = fields
                .remove(D::ID_FIELD)
                .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
                .ok_or_else(invalid)?;
            fields.insert("id".into(), id);
            if fields.get("workspace").is_none_or(Value::is_null) {
                fields.put_some("workspace", D::DEFAULT_WORKSPACE);
            }
        }
        Ok((rows, complete))
    }

    pub(super) async fn push_revision(
        app: &App,
        doc: &D,
        base_rev: i64,
        by: &str,
    ) -> Result<i64, Failure> {
        let mut body = doc.clone();
        body.set_updated_at(now());
        let mut args = json!({(D::ID_FIELD):doc.id(),"baseRev":base_rev,"body":body,"summary":body.summary(),"by":by});
        if let Some(fields) = args.as_object_mut() {
            fields.put_some("workspace", doc.workspace());
        }
        let answer = Self::call(app, "mutation", "commit", args).await?;
        answer
            .get("rev")
            .and_then(number)
            .ok_or_else(|| Failure::Said(format!("{}:commit said no rev", D::KIND)))
    }

    pub(super) async fn delete(app: &App, id: &str, by: &str) -> Result<(), Failure> {
        Self::call(app, "mutation", "remove", json!({(D::ID_FIELD):id,"by":by}))
            .await
            .map(|_| ())
    }

    // The relay stamps the creator. A local change must carry it forward.
    pub(super) fn row_of(doc: &D, rev: i64, by: &str, old: Option<&Value>) -> Value {
        let mut row = old.and_then(Value::as_object).cloned().unwrap_or_default();
        row.entry("createdBy").or_insert(Value::Null);
        let updated_by = if by.is_empty() {
            row.text("updatedBy")
        } else {
            by
        };
        row.insert("updatedBy".into(), json!(updated_by));
        row.insert("id".into(), json!(doc.id()));
        row.insert("rev".into(), json!(rev));
        row.insert("summary".into(), doc.summary());
        row.insert("updatedAt".into(), json!(doc.updated_at()));
        row.put_some("workspace", doc.workspace());
        Value::Object(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ideas::types::Idea, thumbnails::types::Thumbnail};

    #[test]
    fn only_complete_and_well_formed_lists_can_prune_copies() {
        fn check<D: Doc>() {
            let rows = json!([{(D::ID_FIELD):"first"}]);
            let (listed, complete) = TeamDocs::<D>::rows_from(rows.clone()).unwrap();
            assert!(!complete);
            assert_eq!(listed[0]["id"], "first");
            assert_eq!(listed[0].string("workspace"), D::DEFAULT_WORKSPACE);
            for complete in [true, false] {
                let value = json!({"complete":complete,"rows":rows});
                assert_eq!(
                    TeamDocs::<D>::rows_from(value).unwrap(),
                    (listed.clone(), complete)
                );
            }
            for broken in [
                Value::Null,
                json!([{}]),
                json!({"rows":[{(D::ID_FIELD):null}],"complete":true}),
            ] {
                assert!(TeamDocs::<D>::rows_from(broken).is_err());
            }
        }
        check::<Idea>();
        check::<Thumbnail>();
    }
}
