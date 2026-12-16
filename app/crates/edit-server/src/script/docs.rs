//! A script exported to a new Google Doc, as Repack exports one (script/docs.ts): the page lays it out as a Word file
//! with a comment on each timestamp, and the Doc is made from it in the "Writer scripts" folder of the team's Google
//! account, open to anyone with its link. Every call goes through the relay's Google gateway (`/v1/google/<url>`)
//! with the person's Edit sign-in. A full export is remembered as the script's Doc (`docExport`); a draft
//! ("(DRAFT) …") is not.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use base64::Engine;
use parking_lot::Mutex;
use reqwest::Method;
use serde_json::{json, Value};

use super::{cloud, encode, store, ScriptMode};
use crate::files::now_ms;
use crate::{diag, App};

/// The Drive folder and the Doc properties every Mac finds a script's Docs by. They keep the names Docs were first
/// exported under: Macs on older builds and the relay's Google gateway (google.ts `DOCS_FOLDER`, which lets only this
/// folder be searched for or made) look for exactly these, so they change together with those (TODO.md).
const FOLDER: &str = "Writer scripts";
pub const SCRIPT_PROPERTY: &str = "writerScript";
pub const KIND_PROPERTY: &str = "writerKind";
const DOC_MIME: &str = "application/vnd.google-apps.document";
const FOLDER_MIME: &str = "application/vnd.google-apps.folder";
const DOCX_MIME: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
const API: &str = "www.googleapis.com/drive/v3/";
const MAX_DOCX_BYTES: usize = 8_000_000;

static EXPORTING: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// One call to Google's Drive API through the relay: its JSON answer, or Google's reason.
async fn google(
    app: &App,
    method: Method,
    path: &str,
    body: Option<(String, Vec<u8>)>,
) -> Result<Value, String> {
    let rest = path
        .strip_prefix("https://")
        .map_or_else(|| format!("{API}{path}"), str::to_owned);
    let url = format!("{}/v1/google/{rest}", app.relay.url().trim_end_matches('/'));
    let mut headers = app.relay.signed_headers().await?;
    if headers.is_empty() {
        return Err("Google Docs need you signed in to Edit.".to_owned());
    }
    let bytes = body.map(|(kind, bytes)| {
        if let Ok(value) = reqwest::header::HeaderValue::from_str(&kind) {
            headers.insert(reqwest::header::CONTENT_TYPE, value);
        }
        bytes
    });
    let answer = crate::service::request(
        app.relay.http(),
        "Google Drive",
        method,
        &url,
        headers,
        bytes,
        Duration::from_secs(120),
    )
    .await
    .map_err(|error| error.message().to_owned())?;
    let value: Value = serde_json::from_slice(&answer.body).unwrap_or_else(|_| json!({}));
    if !(200..300).contains(&answer.status) {
        let reason: String = value
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(300)
            .collect();
        return Err(format!(
            "Google {}: {}",
            answer.status,
            if reason.is_empty() {
                "request failed"
            } else {
                reason.as_str()
            }
        ));
    }
    Ok(value)
}

fn json_body(value: &Value) -> Option<(String, Vec<u8>)> {
    Some((
        "application/json".to_owned(),
        value.to_string().into_bytes(),
    ))
}

fn quoted(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\'', "\\'")
}

fn doc_url(id: &str) -> String {
    format!("https://docs.google.com/document/d/{id}/edit")
}

/// The one folder in the owner's Drive that holds every exported script.
async fn folder(app: &App) -> Result<String, String> {
    let query = format!("name = '{FOLDER}' and mimeType = '{FOLDER_MIME}' and 'root' in parents and trashed = false");
    let found = google(
        app,
        Method::GET,
        &format!("files?q={}&fields=files(id)&pageSize=1", encode(&query)),
        None,
    )
    .await?;
    if let Some(id) = found.pointer("/files/0/id").and_then(Value::as_str) {
        return Ok(id.to_owned());
    }
    let made = google(
        app,
        Method::POST,
        "files?fields=id",
        json_body(&json!({"name": FOLDER, "mimeType": FOLDER_MIME})),
    )
    .await?;
    made.get("id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "Google made no folder.".to_owned())
}

struct Exporting(String);

impl Exporting {
    fn begin(id: &str) -> Result<Self, String> {
        let mut all = EXPORTING.lock();
        if !all.get_or_insert_with(HashSet::new).insert(id.to_owned()) {
            return Err("This script is already being exported. Try again in a moment.".to_owned());
        }
        Ok(Self(id.to_owned()))
    }
}

impl Drop for Exporting {
    fn drop(&mut self) {
        if let Some(all) = EXPORTING.lock().as_mut() {
            all.remove(&self.0);
        }
    }
}

fn doc_file(id: &str, name: &str, draft: bool, created: Option<&str>, trashed: bool) -> Value {
    json!({"id": id, "url": doc_url(id), "name": name, "draft": draft, "createdAt": created, "state": if trashed { "trashed" } else { "live" }})
}

/// A new Doc each time, never synced into an old one: Docs anchors comments only when they arrive in an imported
/// file.
pub async fn export_doc(
    app: &App,
    mode: &ScriptMode,
    data: &Path,
    id: &str,
    draft: bool,
    docx: &str,
) -> Result<Value, String> {
    let dir = store::script_dir(data, id).map_err(|error| error.message)?;
    let script = store::read(&dir).map_err(|error| error.message)?;
    let title = store::text(&script, "title").to_owned();
    let docx = base64::engine::general_purpose::STANDARD
        .decode(docx.trim())
        .unwrap_or_default();
    if docx.is_empty() || docx.len() > MAX_DOCX_BYTES {
        return Err("That script is too large to export.".to_owned());
    }
    let _exporting = Exporting::begin(id)?;
    let began = now_ms();
    let made = async {
        let metadata = json!({
            "name": if draft { format!("(DRAFT) {title}") } else { title.clone() },
            "mimeType": DOC_MIME,
            "appProperties": {SCRIPT_PROPERTY: id, KIND_PROPERTY: if draft { "draft" } else { "script" }},
            "parents": [folder(app).await?],
        });
        let boundary = format!("edit-{}", crate::transcribe::uuid());
        let mut body = format!("--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{metadata}\r\n--{boundary}\r\nContent-Type: {DOCX_MIME}\r\n\r\n").into_bytes();
        body.extend_from_slice(&docx);
        body.extend_from_slice(format!("\r\n--{boundary}--").as_bytes());
        let made = google(
            app,
            Method::POST,
            "https://www.googleapis.com/upload/drive/v3/files?uploadType=multipart&fields=id,name,createdTime",
            Some((format!("multipart/related; boundary={boundary}"), body)),
        )
        .await?;
        let doc = made
            .get("id")
            .and_then(Value::as_str)
            .ok_or("Google made no Doc.")?
            .to_owned();
        // Anyone with the link can edit; nobody can find it by searching, as Repack shares.
        google(
            app,
            Method::POST,
            &format!("files/{doc}/permissions?fields=id&supportsAllDrives=true"),
            json_body(&json!({"type": "anyone", "role": "writer", "allowFileDiscovery": false})),
        )
        .await?;
        Ok::<Value, String>(doc_file(
            &doc,
            made.get("name").and_then(Value::as_str).unwrap_or(&title),
            draft,
            made.get("createdTime").and_then(Value::as_str),
            false,
        ))
    }
    .await;
    let seconds = now_ms().saturating_sub(began) / 1000;
    match made {
        Ok(doc) => {
            diag::info(
                "script",
                &format!(
                    "{}: {} Google Doc made in {seconds} s: {}",
                    cloud::named(id, &title),
                    if draft { "draft" } else { "full" },
                    store::text(&doc, "url")
                ),
            );
            if !draft {
                let (doc_id, url) = (
                    store::text(&doc, "id").to_owned(),
                    store::text(&doc, "url").to_owned(),
                );
                mode
                    .update(
                        &dir,
                        |now| {
                            let revision = now.get("revision").cloned().unwrap_or(json!(0));
                            store::object(now).insert(
                                "docExport".to_owned(),
                                json!({"id": doc_id, "url": url, "revision": revision, "exportedAt": now_ms()}),
                            );
                        },
                        false,
                    )
                    .map_err(|error| error.message)?;
            }
            Ok(doc)
        }
        Err(error) => {
            diag::error(
                "script",
                &format!(
                    "{}: Google Doc export failed after {seconds} s: {error}",
                    cloud::named(id, &title)
                ),
            );
            Err(error)
        }
    }
}

/// Every Doc exported from a script, newest first, as Drive has them now.
pub async fn list_docs(app: &App, id: &str) -> Result<Value, String> {
    let query = format!(
        "'{}' in parents and mimeType = '{DOC_MIME}' and appProperties has {{ key='{SCRIPT_PROPERTY}' and value='{}' }}",
        folder(app).await?,
        quoted(id)
    );
    let found = google(
        app,
        Method::GET,
        &format!(
            "files?q={}&fields={}&orderBy={}&pageSize=200",
            encode(&query),
            encode("files(id,name,createdTime,trashed,appProperties)"),
            encode("createdTime desc")
        ),
        None,
    )
    .await?;
    Ok(json!(found
        .get("files")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .map(|file| doc_file(
            store::text(file, "id"),
            store::text(file, "name"),
            file.pointer(&format!("/appProperties/{KIND_PROPERTY}"))
                .and_then(Value::as_str)
                == Some("draft"),
            file.get("createdTime").and_then(Value::as_str),
            file.get("trashed") == Some(&json!(true)),
        ))
        .collect::<Vec<_>>()))
}

/// The comments people left on the script's latest Doc, or on one named: only a Doc this script exported.
pub async fn doc_comments(
    app: &App,
    data: &Path,
    id: &str,
    given: Option<&str>,
) -> Result<Value, String> {
    let doc = match given {
        Some(doc) => doc.to_owned(),
        None => {
            let listed = list_docs(app, id).await?;
            let live = listed
                .as_array()
                .and_then(|all| all.iter().find(|one| store::text(one, "state") == "live"))
                .map(|one| store::text(one, "id").to_owned());
            let kept = || {
                store::script_dir(data, id)
                    .ok()
                    .and_then(|dir| store::read(&dir).ok())
                    .and_then(|script| {
                        script
                            .pointer("/docExport/id")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
            };
            live.or_else(kept)
                .ok_or("This script has no exported Doc to read comments from.")?
        }
    };
    let valid = (10..=200).contains(&doc.len())
        && doc
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || char == '_' || char == '-');
    if !valid {
        return Err("Which Doc?".to_owned());
    }
    let file = google(
        app,
        Method::GET,
        &format!("files/{doc}?fields=appProperties,parents"),
        None,
    )
    .await?;
    let home = folder(app).await?;
    let ours = file
        .pointer(&format!("/appProperties/{SCRIPT_PROPERTY}"))
        .and_then(Value::as_str)
        == Some(id)
        && file
            .get("parents")
            .and_then(Value::as_array)
            .is_some_and(|parents| {
                parents
                    .iter()
                    .any(|one| one.as_str() == Some(home.as_str()))
            });
    if !ours {
        return Err("That Doc is not one of this script's exports.".to_owned());
    }
    let mut comments: Vec<Value> = Vec::new();
    let mut page = String::new();
    loop {
        let fields = "nextPageToken,comments(id,author(displayName),content,quotedFileContent(value),resolved,deleted,createdTime,replies(author(displayName),content,deleted))";
        let mut path = format!(
            "files/{doc}/comments?fields={}&pageSize=100&includeDeleted=false",
            encode(fields)
        );
        if !page.is_empty() {
            path.push_str(&format!("&pageToken={}", encode(&page)));
        }
        let found = google(app, Method::GET, &path, None).await?;
        comments.extend(
            found
                .get("comments")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        );
        page = store::text(&found, "nextPageToken").to_owned();
        if page.is_empty() || comments.len() >= 2000 {
            break;
        }
    }
    Ok(json!({"doc": doc, "comments": comments}))
}
