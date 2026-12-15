//! An edit queued to be made from a Writer script once its first build is written (writer_auto_edit.ts: `edit new
//! <trello card>`): the CLI starts the script and queues its handoff here (`POST /api/writer/scripts/{id}/auto-edit`,
//! `{start, prompt?, card?, hold?}`), and the server makes the edit when the build job ends. Kept on disk
//! (`<home>/writer-auto-edits.json`), so a restart carries the queue on; with `start`, its first message goes once the
//! edit's own import is in (agent/first_prompt.rs); with `hold`, its narration is held for approval first.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::response::{IntoResponse, Response};
use axum::Json;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};

use crate::files::{now_ms, write_atomic};
use crate::http::error::bad;
use crate::writer::store;
use crate::{diag, App};

fn file_of(home: &Path) -> PathBuf {
    home.join("writer-auto-edits.json")
}

fn read(home: &Path) -> Map<String, Value> {
    std::fs::read_to_string(file_of(home))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

fn write(home: &Path, waiting: &Map<String, Value>) {
    if let Err(error) = write_atomic(
        &file_of(home),
        Value::Object(waiting.clone()).to_string().as_bytes(),
    ) {
        diag::warn("writer", &format!("keeping the queued edits: {error}"));
    }
}

/// The queued handoff for script `id`, if this home has one.
pub fn waiting(home: &Path, id: &str) -> Option<Value> {
    read(home).get(id).cloned()
}

fn forget(home: &Path, id: &str) {
    let mut waiting = read(home);
    if waiting.remove(id).is_some() {
        write(home, &waiting);
    }
}

/// Queues script `id`'s edit; `prompt`, when given, is the edit's first message.
pub fn queue(app: &Arc<App>, id: &str, given: &Value) {
    let home = app.store.home();
    let mut entry = Map::new();
    entry.insert(
        "start".to_owned(),
        json!(given.get("start") == Some(&Value::Bool(true))),
    );
    if given.get("hold") == Some(&Value::Bool(true)) {
        entry.insert("hold".to_owned(), json!(true));
    }
    for key in ["prompt", "card"] {
        if let Some(text) = given.get(key).and_then(Value::as_str) {
            entry.insert(key.to_owned(), json!(text));
        }
    }
    entry.insert("at".to_owned(), json!(now_ms()));
    let mut waiting = read(home);
    waiting.insert(id.to_owned(), Value::Object(entry));
    write(home, &waiting);
    settle(app, id);
}

static SETTLING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

/// Makes the edit of script `id` if it's queued and written.
pub fn settle(app: &Arc<App>, id: &str) {
    let key = format!("{}:{id}", app.store.home().display());
    if !SETTLING.lock().insert(key.clone()) {
        return;
    }
    let (app, id) = (Arc::clone(app), id.to_owned());
    tokio::spawn(async move {
        settle_one(&app, &id).await;
        SETTLING.lock().remove(&key);
    });
}

async fn settle_one(app: &Arc<App>, id: &str) {
    let home = app.store.home().to_path_buf();
    let Some(queued) = waiting(&home, id) else {
        return;
    };
    let data = crate::writer::data_of(app);
    let Ok(dir) = store::script_dir(&data, id) else {
        forget(&home, id);
        return;
    };
    let Ok(script) = store::read(&dir) else {
        forget(&home, id);
        return;
    };
    if crate::writer_handoff::project_for(app, id).is_some()
        || script.get("edit").is_some_and(|edit| !edit.is_null())
    {
        forget(&home, id);
        return;
    }
    if app.writer.jobs.running(id) {
        return;
    }
    // Not written yet (still importing, or the build failed and waits for a retry): kept queued.
    if store::text(&script, "status") != "ready" || script.get("builtAt").is_none_or(Value::is_null)
    {
        return;
    }
    let title = store::text(&script, "title").to_owned();
    match crate::writer_handoff::import_script(app, id, &json!({})).await {
        Ok(project) => {
            if queued.get("hold") == Some(&Value::Bool(true)) {
                if let Err(error) = crate::project_script::hold(&home, &project) {
                    diag::warn(
                        "writer",
                        &format!("{title}: holding its narration: {error}"),
                    );
                }
            }
            forget(&home, id);
            diag::info(
                "writer",
                &format!("{title}: its script is written, so its edit was made ({project})"),
            );
            if queued.get("start") == Some(&Value::Bool(true)) {
                if let Some(prompt) = queued.get("prompt").and_then(Value::as_str) {
                    if let Err(error) = crate::local::give_first_prompt(&home, &project, prompt) {
                        diag::warn(
                            "writer",
                            &format!("{title}: keeping its first message: {error}"),
                        );
                    }
                }
            }
        }
        // Kept queued and tried again at the next start or job end.
        Err(error) => diag::warn(
            "writer",
            &format!("{title}: making its edit after writing: {error}"),
        ),
    }
}

/// Watches Writer job endings for queued handoffs; one written while Edit was off is made now.
pub fn start(app: &Arc<App>) {
    for id in read(app.store.home()).keys() {
        settle(app, id);
    }
    let weak = Arc::downgrade(app);
    app.writer.jobs.on_ended(move |id| {
        if let Some(app) = weak.upgrade() {
            settle(&app, id);
        }
    });
}

/// `POST /api/writer/scripts/{id}/auto-edit`.
pub async fn route(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    bytes: Bytes,
) -> Response {
    let given: Value = if bytes.iter().all(u8::is_ascii_whitespace) {
        json!({})
    } else {
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(value) if value.is_object() => value,
            _ => return bad("The request's body isn't JSON.").into_response(),
        }
    };
    let data = crate::writer::data_of(&app);
    if let Err(error) = app.writer.check_for(&app, &data, &id) {
        return error.into_response();
    }
    queue(&app, &id, &given);
    Json(json!({"ok": true})).into_response()
}
