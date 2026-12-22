//! Script mode's HTTP API (script/routes.ts), the core of it: each route checked against what the signed-in person
//! may do (script/can.rs), and answered as the Bun server answers, field for field. A plain failure is a 400 with its
//! words (routes.ts `answer`); a body that isn't JSON is refused as `readJson` refuses it.
//!
//!   GET    /api/script/scripts                         every script this person may see, newest first
//!   GET    /api/script/scripts/{id} · DELETE           one script as the page reads it · deleted everywhere
//!   POST   /api/script/scripts/{id}/prepare            {channel?}: an older script onto a channel
//!   POST   /api/script/scripts/{id}/open · close       {client}: the page has it open (its cloud lock) · closed it
//!   POST   /api/script/scripts/{id}/takeover           the lock taken from another computer
//!   PUT    /api/script/scripts/{id}/title · note       {title} · {note}
//!   POST   /api/script/scripts/{id}/test · show · hide · promote
//!   PUT    /api/script/scripts/{id}/clips · corrections · heading
//!   GET    /api/script/scripts/{id}/versions · versions/{version} · POST versions/{version}/restore
//!   POST   /api/script/scripts/{id}/proposals · reset · GET chat · DELETE chat
//!   GET    /api/script/scripts/{id}/build · POST build/stop · POST restore {leave?} (POST build: script_agent.rs)
//!   GET    /api/script/scripts/{id}/proxy · edit · docs · docs/comments · docs/{doc}/comments · POST docs
//!   POST   /api/script/scripts/youtube · drive · compilation   a script from a video, a Drive file or folder, or
//!          several videos (three import at once; more wait their turn: `{…, stage: "queued", queued: true}`)
//!   POST   /api/script/scripts/{id}/resume · complete-transcription · speakers/retry · reuses · upload
//!   POST   /api/script/scripts/{id}/stop                whatever runs on it stopped, the script kept: `{stopped}`
//!   GET    /api/script/scripts/{id}/research · POST research · GET audit
//!   POST   /api/script/scripts/{id}/share · share/cancel · GET review · DELETE review · POST review/compress
//!   PUT    /api/script/scripts/{id}/review/approval · POST review/notes · DELETE review/notes/{note}
//!   POST   /api/script/scripts/{id}/review/notes/{note}/replies · review/notes/{note}/check
//!   POST   /api/script/videos/check · unlinked · window-sources
//!   GET    /api/script/progress · claude · trello/{list} · POST trello/card · move · remember
//!   POST   /api/scripts/preview                        {url}: a Doc's (or card's) script as it would import

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, RawQuery, Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::http::error::{bad, not_found, ApiError, ApiResult};
use crate::script::{self, archive, can, chat, cloud, docs, edits, locks, store, trello, versions};
use crate::App;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/script/scripts", get(list))
        .route("/api/script/scripts/youtube", post(from_youtube))
        .route("/api/script/scripts/drive", post(from_drive))
        .route("/api/script/scripts/compilation", post(from_compilation))
        .route("/api/script/scripts/{id}/resume", post(resume))
        .route(
            "/api/script/scripts/{id}/complete-transcription",
            post(complete_transcription),
        )
        .route(
            "/api/script/scripts/{id}/speakers/retry",
            post(speakers_retry),
        )
        .route("/api/script/scripts/{id}/exact", post(exact))
        .route("/api/script/scripts/{id}/stop", post(stop))
        .route("/api/script/scripts/{id}/reuses", post(reuses))
        .route("/api/script/scripts/{id}/upload", post(upload))
        .route(
            "/api/script/scripts/{id}/research",
            get(research).post(research_again),
        )
        .route("/api/script/scripts/{id}/audit", get(audit))
        .route("/api/script/scripts/{id}/share", post(share))
        .route("/api/script/scripts/{id}/share/cancel", post(share_cancel))
        .route(
            "/api/script/scripts/{id}/review",
            get(review).delete(review_remove),
        )
        .route(
            "/api/script/scripts/{id}/review/compress",
            post(review_compress),
        )
        .route(
            "/api/script/scripts/{id}/review/approval",
            put(review_approval),
        )
        .route("/api/script/scripts/{id}/review/notes", post(review_note))
        .route(
            "/api/script/scripts/{id}/review/notes/{note}",
            delete(review_note_delete),
        )
        .route(
            "/api/script/scripts/{id}/review/notes/{note}/replies",
            post(review_reply),
        )
        .route(
            "/api/script/scripts/{id}/review/notes/{note}/check",
            post(review_check),
        )
        .route("/api/script/videos/check", post(videos_check))
        .route("/api/script/unlinked", post(unlinked))
        .route("/api/script/window-sources", post(window_sources))
        .route("/api/script/scripts/{id}", get(read).delete(remove))
        .route("/api/script/scripts/{id}/prepare", post(prepare))
        .route("/api/script/scripts/{id}/open", post(open))
        .route("/api/script/scripts/{id}/close", post(close))
        .route("/api/script/scripts/{id}/takeover", post(takeover))
        .route("/api/script/scripts/{id}/title", put(title))
        .route("/api/script/scripts/{id}/test", post(mark_test))
        .route("/api/script/scripts/{id}/show", post(mark_show))
        .route("/api/script/scripts/{id}/hide", post(mark_hide))
        .route("/api/script/scripts/{id}/promote", post(mark_promote))
        .route("/api/script/scripts/{id}/note", put(note))
        .route("/api/script/scripts/{id}/clips", put(clips))
        .route("/api/script/scripts/{id}/corrections", put(corrections))
        .route("/api/script/scripts/{id}/heading", put(heading))
        .route("/api/script/scripts/{id}/versions", get(version_list))
        .route("/api/script/scripts/{id}/versions/{version}", get(version))
        .route(
            "/api/script/scripts/{id}/versions/{version}/restore",
            post(restore_version),
        )
        .route("/api/script/scripts/{id}/proposals", post(proposals))
        .route(
            "/api/script/scripts/{id}/chat",
            get(chat_read).delete(chat_clear),
        )
        .route("/api/script/scripts/{id}/reset", post(reset))
        .route(
            "/api/script/scripts/{id}/build",
            get(build).post(crate::script_agent::build_route),
        )
        .route("/api/script/scripts/{id}/build/stop", post(build_stop))
        .route("/api/script/scripts/{id}/restore", post(restore))
        .route("/api/script/scripts/{id}/proxy", get(proxy))
        .route("/api/script/scripts/{id}/edit", get(edit_project))
        .route(
            "/api/script/scripts/{id}/docs",
            get(docs_list).post(docs_export),
        )
        .route("/api/script/scripts/{id}/docs/comments", get(docs_comments))
        .route(
            "/api/script/scripts/{id}/docs/{doc}/comments",
            get(doc_comments),
        )
        .route("/api/script/progress", get(progress))
        .route("/api/script/claude", get(claude))
        .route("/api/script/trello/card", post(trello_card))
        .route("/api/script/trello/move", post(trello_move))
        .route("/api/script/trello/remember", post(trello_remember))
        .route("/api/script/trello/{list}", get(trello_list))
        .route("/api/scripts/preview", post(preview))
}

fn ok(value: Value) -> Response {
    Json(value).into_response()
}

/// A route's refusal, answered as it is (boxed: a `Response` is large).
type Refused = Box<Response>;

fn reply(result: Result<Value, Refused>) -> Response {
    result.map_or_else(|response| *response, ok)
}

/// A route's work, its plain errors answered as 400s.
fn said(message: String) -> Response {
    bad(message).into_response()
}

fn refused(error: ApiError) -> Response {
    error.into_response()
}

/// A JSON body as `body()` reads it: null is `{}`.
fn given(headers: &HeaderMap, bytes: &Bytes) -> Result<Value, Refused> {
    match crate::mcp::read_json(headers, bytes) {
        Ok(Value::Null) => Ok(json!({})),
        Ok(value) => Ok(value),
        Err(response) => Err(response),
    }
}

fn field_text(body: &Value, field: &str) -> String {
    match body.get(field) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

/// `Number(given.revision)`: absent or not a number is NaN, which no script's revision is.
fn revision(body: &Value) -> f64 {
    match body.get("revision") {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(text)) if text.trim().is_empty() => 0.0,
        Some(Value::String(text)) => text.trim().parse().unwrap_or(f64::NAN),
        Some(Value::Null) => 0.0,
        Some(Value::Bool(on)) => f64::from(u8::from(*on)),
        _ => f64::NAN,
    }
}

/// Work on the scripts' folder, off the async workers.
async fn run<T: Send + 'static>(
    app: &Arc<App>,
    work: impl FnOnce(&Arc<App>, &std::path::Path) -> ApiResult<T> + Send + 'static,
) -> Result<T, Refused> {
    let app = Arc::clone(app);
    crate::routes::blocking(move || {
        let data = script::data_of(&app);
        work(&app, &data)
    })
    .await
    .and_then(|done| done)
    .map_err(|error| Box::new(refused(error)))
}

fn plain<T>(result: Result<T, String>) -> ApiResult<T> {
    result.map_err(bad)
}

async fn list(State(app): State<Arc<App>>) -> Response {
    reply(
        run(&app, |app, data| {
            let who = app.store.signed.snapshot();
            let rows = app.script.lists.list(data);
            let rows: Vec<Value> = rows
                .into_iter()
                .filter(|row| can::sees(row, &who))
                .map(|mut row| {
                    let id = store::text(&row, "id").to_owned();
                    let building = app.script.jobs.running(&id);
                    let written = row.get("cutInCount").and_then(Value::as_f64).unwrap_or(0.0)
                        > 0.0
                        || row.get("builtAt").is_some_and(|at| !at.is_null());
                    let failed = row.get("runFailed").is_some_and(|failed| !failed.is_null());
                    let status = store::writing_status(
                        store::text(&row, "status"),
                        written,
                        building,
                        failed,
                    );
                    let share = app.script.share_state(&id);
                    let refusal = app.script.sync.refused(&id);
                    let fields = store::object(&mut row);
                    fields.insert("status".to_owned(), json!(status));
                    fields.insert("building".to_owned(), json!(building));
                    if let Some(share) = share.as_object() {
                        for (name, value) in share {
                            fields.insert(name.clone(), value.clone());
                        }
                    }
                    if let Some(refusal) = refusal {
                        fields.insert("cloudRefused".to_owned(), json!(refusal));
                    }
                    row
                })
                .collect();
            Ok(json!(rows))
        })
        .await,
    )
}

async fn read(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    reply(
        run(&app, move |app, data| {
            let script = app.script.read_for(app, data, &id)?;
            Ok(app.script.detail(app, data, script))
        })
        .await,
    )
}

async fn remove(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    let checked = {
        let id = id.clone();
        run(&app, move |app, data| app.script.check_for(app, data, &id)).await
    };
    if let Err(response) = checked {
        return *response;
    }
    // Whatever runs on it, its import (running or in line) or Claude, is stopped first, its row crossed off.
    if app.script.imports_stop(&id) || app.jobs.get(&script::imports::key_of(&id)).is_some() {
        app.jobs.cancelled(&script::imports::key_of(&id));
        app.jobs.end(&script::imports::key_of(&id));
    }
    if !app
        .script
        .jobs
        .stop_and_wait(&id, std::time::Duration::from_secs(30))
        .await
    {
        return said("Claude is still stopping on this script. Try again in a moment.".to_owned());
    }
    if !app
        .script
        .footage
        .stop_and_wait(&id, std::time::Duration::from_secs(30))
        .await
    {
        return said("Its footage is still being fetched. Try again in a moment.".to_owned());
    }
    reply(
        run(&app, move |app, data| {
            // The cloud's delete is recorded first: a crash between the two can't bring the script back.
            cloud::deleted(app, data, &id);
            store::remove(data, &id)?;
            if let Ok(dir) = store::script_dir(data, &id) {
                app.script.lists.forget(&dir);
            }
            Ok(json!({"ok": true}))
        })
        .await,
    )
}

const READY: &str = "ready";

async fn prepare(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let ready = json!({"state": READY});
    let script = {
        let id = id.clone();
        match run(&app, move |app, data| app.script.read_for(app, data, &id)).await {
            Ok(script) => script,
            Err(response) => return *response,
        }
    };
    let data = script::data_of(&app);
    let Ok(dir) = store::script_dir(&data, &id) else {
        return refused(not_found("Unknown script."));
    };
    let has_channel = !store::text(&script, "channel").is_empty();
    if has_channel
        || store::read_test(&dir).0
        || archive::archived(&data, &id)
        || !app.cloud.enabled()
    {
        return ok(ready);
    }
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let choice = body.get("channel").cloned();
    let project = script
        .pointer("/edit/project")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let mut linked: Option<String> = None;
    if choice.is_none() {
        if let Some(project) = project
            .as_deref()
            .filter(|project| crate::store::valid_id(project))
        {
            linked = app
                .store
                .get(project)
                .and_then(|live| live.project.channel.clone())
                .filter(|channel| !channel.is_empty());
            if linked.is_none() {
                match crate::channels::linked_channel(
                    &app,
                    "edit:getProject",
                    json!({"projectId": project}),
                )
                .await
                {
                    Ok(found) => linked = found,
                    Err(error) => return refused(error),
                }
            }
        }
    }
    let channel = match crate::channels::destination(&app, choice.as_ref(), linked.as_deref()).await
    {
        Ok(Some(channel)) => channel,
        Ok(None) => return ok(json!({"state": "choose-channel"})),
        Err(error) => return refused(error),
    };
    let key = crate::channels::key_of(&channel).to_owned();
    let busy = |app: &App| {
        app.script.working(&id)
            || app
                .script
                .share_state(&id)
                .get("sharing")
                .is_some_and(|one| !one.is_null())
    };
    let conflict = |message: &str| refused(ApiError::new(StatusCode::CONFLICT, message));
    if busy(&app) {
        return conflict("Work is running on this script. Try again once it's finished.");
    }
    if let Err(error) = locks::reserve_channel_move(&app, &id, &cloud::lock_holder(&app)).await {
        return refused(error);
    }
    // The background sync may still have a newer revision to bring down.
    let row = match cloud::convex(&app, "query", "scripts:getScript", json!({"scriptId": id})).await
    {
        Ok(cloud::Answer::Ok(row)) => row,
        _ => return conflict("Couldn't check the saved script. Try again in a moment."),
    };
    if row.get("deletedAt").is_some_and(|at| !at.is_null()) {
        return refused(not_found("That script has been deleted."));
    }
    if row.get("archived").is_some_and(|one| !one.is_null()) {
        return ok(ready);
    }
    let remote = row.get("rev").and_then(Value::as_i64);
    if remote != app.script.sync.rev_of(&data, &id) {
        app.script.sync.sync_soon();
        return conflict("A newer copy of this script is syncing. Try again in a moment.");
    }
    let current = {
        let id = id.clone();
        match run(&app, move |app, data| app.script.read_for(app, data, &id)).await {
            Ok(script) => script,
            Err(response) => return *response,
        }
    };
    let now = store::text(&current, "channel");
    if !now.is_empty() {
        if now != key {
            return conflict("This script already has a channel. Open it again.");
        }
        return ok(ready);
    }
    if choice.is_none()
        && current
            .pointer("/edit/project")
            .and_then(Value::as_str)
            .map(str::to_owned)
            != project
    {
        return conflict("This script's linked edit changed. Try again.");
    }
    if let Err(error) = locks::require_channel_lease(&app, &id) {
        return refused(error);
    }
    if busy(&app) {
        return conflict("Work is running on this script. Try again once it's finished.");
    }
    if let Err(error) = app.script.assign_channel(&dir, &key) {
        return refused(error);
    }
    app.script.sync.sync_soon();
    ok(json!({"state": READY, "moved": true}))
}

fn client_of(body: &Value) -> String {
    body.get("client")
        .and_then(Value::as_str)
        .unwrap_or("page")
        .to_owned()
}

async fn open(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    app.script.locks.viewing(&id, &client_of(&body));
    // Footage it's missing (an archive's, or gone) comes back behind it, on the Mac working on it (script/archive.rs).
    tokio::spawn(archive::on_open(Arc::clone(&app), id.clone()));
    ok(app.script.locks.status(&id, &app.script.timing()))
}

async fn close(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    app.script.locks.closed(&id, &client_of(&body));
    ok(json!({"ok": true}))
}

async fn takeover(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    ok(locks::take_over(&app, &id, &cloud::lock_holder(&app)).await)
}

/// A body-taking route's work on one script, the person's right to it checked first.
async fn with_body(
    app: Arc<App>,
    id: String,
    headers: HeaderMap,
    bytes: Bytes,
    work: impl FnOnce(&Arc<App>, &std::path::Path, &str, Value) -> ApiResult<Value> + Send + 'static,
) -> Response {
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    reply(
        run(&app, move |app, data| {
            app.script.check_for(app, data, &id)?;
            work(app, data, &id, body)
        })
        .await,
    )
}

/// A route's work on one script with no body, the person's right to it checked first.
async fn on_script(
    app: Arc<App>,
    id: String,
    work: impl FnOnce(&Arc<App>, &std::path::Path, &str) -> ApiResult<Value> + Send + 'static,
) -> Response {
    reply(
        run(&app, move |app, data| {
            app.script.check_for(app, data, &id)?;
            work(app, data, &id)
        })
        .await,
    )
}

async fn title(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    with_body(app, id, headers, bytes, |app, data, id, body| {
        let script = edits::rename(&app.script, data, id, &field_text(&body, "title"))?;
        Ok(app.script.detail(app, data, script))
    })
    .await
}

/// A script marked a test one, brought forth, hidden again, or promoted.
async fn mark(app: Arc<App>, id: String, how: &'static str) -> Response {
    on_script(app, id, move |_, data, id| {
        let dir = store::script_dir(data, id)?;
        if (how == "show" || how == "hide") && !store::read_test(&dir).0 {
            return Err(bad("Not a test script: it's on Home already."));
        }
        store::write_test(&dir, how != "promote", how == "show")?;
        Ok(json!({"ok": true}))
    })
    .await
}

async fn mark_test(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    mark(app, id, "test").await
}

async fn mark_show(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    mark(app, id, "show").await
}

async fn mark_hide(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    mark(app, id, "hide").await
}

async fn mark_promote(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    mark(app, id, "promote").await
}

async fn note(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    with_body(app, id, headers, bytes, |_, data, id, body| {
        let given = body.get("note").and_then(Value::as_str).unwrap_or("");
        Ok(json!({"note": store::write_note(&store::script_dir(data, id)?, given)?}))
    })
    .await
}

fn idle(app: &App, id: &str) -> ApiResult<()> {
    if app.script.importing(id) {
        return Err(bad("This import is still running."));
    }
    Ok(())
}

async fn clips(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    with_body(app, id, headers, bytes, |app, data, id, body| {
        idle(app, id)?;
        let given = body
            .get("clips")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let script = edits::save_clips(&app.script, data, id, revision(&body), given)?;
        Ok(app.script.detail(app, data, script))
    })
    .await
}

async fn corrections(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    with_body(app, id, headers, bytes, |app, data, id, body| {
        let script = edits::correct_word(
            &app.script,
            data,
            id,
            revision(&body),
            &field_text(&body, "word"),
            &field_text(&body, "text"),
        )?;
        Ok(app.script.detail(app, data, script))
    })
    .await
}

async fn heading(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    with_body(app, id, headers, bytes, |app, data, id, body| {
        let script = edits::set_heading(
            &app.script,
            data,
            id,
            revision(&body),
            &field_text(&body, "heading"),
        )?;
        Ok(app.script.detail(app, data, script))
    })
    .await
}

async fn version_list(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    on_script(app, id, |_, data, id| {
        Ok(json!(versions::list(&store::script_dir(data, id)?)))
    })
    .await
}

async fn version(
    State(app): State<Arc<App>>,
    UrlPath((id, version)): UrlPath<(String, String)>,
) -> Response {
    on_script(app, id, move |_, data, id| {
        plain(versions::read(&store::script_dir(data, id)?, &version))
    })
    .await
}

fn not_while_claude(app: &App, id: &str) -> ApiResult<()> {
    if app.script.jobs.running(id) {
        return Err(bad("Claude is still working on this script."));
    }
    Ok(())
}

async fn restore_version(
    State(app): State<Arc<App>>,
    UrlPath((id, version)): UrlPath<(String, String)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    with_body(app, id, headers, bytes, move |app, data, id, body| {
        not_while_claude(app, id)?;
        let script = edits::restore_version(&app.script, data, id, revision(&body), &version)?;
        Ok(app.script.detail(app, data, script))
    })
    .await
}

async fn proposals(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    with_body(app, id, headers, bytes, |app, data, id, body| {
        if app.script.working(id) {
            return Err(bad(
                "Wait for the current work to finish before reviewing changes.",
            ));
        }
        let ids: Vec<String> = body
            .get("proposals")
            .and_then(Value::as_array)
            .map(|all| {
                all.iter()
                    .map(|one| one.as_str().map_or_else(|| one.to_string(), str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let accept = body.get("accept") == Some(&json!(true));
        let script =
            edits::resolve_proposals(&app.script, data, id, revision(&body), &ids, accept)?;
        Ok(app.script.detail(app, data, script))
    })
    .await
}

async fn chat_read(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    on_script(app, id, |_, data, id| {
        Ok(json!(chat::read(&store::script_dir(data, id)?)))
    })
    .await
}

async fn chat_clear(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    on_script(app, id, |app, data, id| {
        not_while_claude(app, id)?;
        chat::clear(&store::script_dir(data, id)?);
        Ok(json!({"ok": true}))
    })
    .await
}

async fn reset(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    with_body(app, id, headers, bytes, |app, data, id, body| {
        not_while_claude(app, id)?;
        let script = edits::reset_script(
            &app.script,
            data,
            id,
            body.get("accept") == Some(&json!(true)),
        )?;
        Ok(app.script.detail(app, data, script))
    })
    .await
}

async fn build(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    on_script(app, id, |app, data, id| {
        Ok(app.script.jobs.status(data, id).unwrap_or(Value::Null))
    })
    .await
}

async fn build_stop(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    on_script(app, id, |app, _, id| {
        plain(script::recovery::stop(app, id))?;
        Ok(json!({"ok": true}))
    })
    .await
}

/// Tries a script's missing footage again now (the page's Retry), with a link to the same video for what `links` names
/// by where it starts on the footage's clock (ms).
async fn restore(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    with_body(app, id, headers, bytes, |app, data, id, body| {
        let links = body
            .get("links")
            .and_then(serde_json::Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(start, url)| Some((start.clone(), url.as_str()?.trim().to_owned())))
            .collect();
        app.script.locks.may_write(id, &app.script.timing())?;
        plain(archive::ask(app, data, id, links))?;
        Ok(json!({"ok": true}))
    })
    .await
}

async fn edit_project(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    on_script(app, id, |app, _, id| {
        Ok(json!({"project": app.script.edit_project(app, id)}))
    })
    .await
}

/// The preview: the file on this Mac, a range at a time; one made on another Mac is played from the cloud.
async fn proxy(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let found = {
        let id = id.clone();
        run(&app, move |app, data| {
            app.script.check_for(app, data, &id)?;
            Ok(store::proxy_path(&store::script_dir(data, &id)?))
        })
        .await
    };
    let path: PathBuf = match found {
        Ok(path) => path,
        Err(response) => return *response,
    };
    if path.is_file() {
        return crate::http::files::serve_file(&method, &headers, path).await;
    }
    let range = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    let data = script::data_of(&app);
    match cloud::stream(&app, &data, &id, range).await {
        Some(response) => response,
        None => refused(not_found("No preview here.")),
    }
}

async fn docs_export(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let data = script::data_of(&app);
    if let Err(error) = app.script.check_for(&app, &data, &id) {
        return refused(error);
    }
    match docs::export_doc(
        &app,
        &app.script,
        &data,
        &id,
        body.get("draft") == Some(&json!(true)),
        &field_text(&body, "docx"),
    )
    .await
    {
        Ok(doc) => ok(doc),
        Err(message) => said(message),
    }
}

async fn docs_list(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    let data = script::data_of(&app);
    if let Err(error) = app.script.check_for(&app, &data, &id) {
        return refused(error);
    }
    docs::list_docs(&app, &id).await.map_or_else(said, ok)
}

async fn docs_comments(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    let data = script::data_of(&app);
    if let Err(error) = app.script.check_for(&app, &data, &id) {
        return refused(error);
    }
    docs::doc_comments(&app, &data, &id, None)
        .await
        .map_or_else(said, ok)
}

async fn doc_comments(
    State(app): State<Arc<App>>,
    UrlPath((id, doc)): UrlPath<(String, String)>,
) -> Response {
    let data = script::data_of(&app);
    if let Err(error) = app.script.check_for(&app, &data, &id) {
        return refused(error);
    }
    docs::doc_comments(&app, &data, &id, Some(&doc))
        .await
        .map_or_else(said, ok)
}

/// The imports running here, each as the page follows it: only scripts this person may see.
async fn progress(State(app): State<Arc<App>>) -> Response {
    reply(
        run(&app, |app, data| {
            Ok(json!(script::imports::progress(app)
                .into_iter()
                .filter(|one| app.script.sees(app, data, store::text(one, "id")))
                .collect::<Vec<_>>()))
        })
        .await,
    )
}

/// Claude Code's state, as Script mode's page shows it.
async fn claude(State(_app): State<Arc<App>>) -> Response {
    let found = crate::routes::blocking(|| {
        let Some(binary) = crate::claude::find(None) else {
            return json!({"installed": false, "loggedIn": false, "subscription": null, "message": "Install Claude Code and sign in. Edit uses that login, not an API key."});
        };
        let (code, said) = crate::claude::run_check(&binary, &["auth", "status"], std::time::Duration::from_secs(20));
        let Some(value) = (code == Some(0))
            .then(|| serde_json::from_str::<Value>(said.trim()).ok())
            .flatten()
        else {
            return json!({"installed": true, "loggedIn": true, "subscription": null, "message": format!("Claude Code didn't answer: {}", said.trim())});
        };
        let logged_in = value.get("loggedIn") != Some(&json!(false));
        let subscription = value
            .get("subscriptionType")
            .and_then(Value::as_str)
            .filter(|kind| !kind.is_empty())
            .map(str::to_owned);
        let message = match (logged_in, &subscription) {
            (true, Some(kind)) => format!("Claude · {kind}"),
            (true, None) => "Claude is signed in.".to_owned(),
            (false, _) => "Claude Code isn't signed in. Open Terminal, run claude, and type /login.".to_owned(),
        };
        json!({"installed": true, "loggedIn": logged_in, "subscription": subscription, "message": message})
    })
    .await;
    match found {
        Ok(value) => ok(value),
        Err(error) => refused(error),
    }
}

/// The scripts already made, lowercased, so a Trello card with one is marked.
fn titles(app: &App, data: &std::path::Path) -> Vec<String> {
    let who = app.store.signed.snapshot();
    app.script
        .lists
        .list(data)
        .iter()
        .filter(|row| can::sees(row, &who))
        .map(|row| store::text(row, "title").trim().to_lowercase())
        .collect()
}

async fn trello_card(State(app): State<Arc<App>>, headers: HeaderMap, bytes: Bytes) -> Response {
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let data = script::data_of(&app);
    let known = {
        let (app, data) = (Arc::clone(&app), data.clone());
        crate::routes::blocking(move || titles(&app, &data))
            .await
            .unwrap_or_default()
    };
    trello::card(&app, &data, &field_text(&body, "link"), &known)
        .await
        .map_or_else(said, ok)
}

async fn trello_move(State(app): State<Arc<App>>, headers: HeaderMap, bytes: Bytes) -> Response {
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    trello::move_card(&app, &field_text(&body, "link"), &field_text(&body, "list"))
        .await
        .map_or_else(said, ok)
}

async fn trello_remember(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let key = field_text(&body, "channel");
    match crate::channels::get(&app, &key).await {
        Ok(Some(_)) => {}
        Ok(None) => return said("no such channel".to_owned()),
        Err(error) => return refused(error),
    }
    app.script
        .trello
        .remember(&script::data_of(&app), &body, &key);
    ok(json!({"ok": true}))
}

async fn trello_list(State(app): State<Arc<App>>, UrlPath(list): UrlPath<String>) -> Response {
    let data = script::data_of(&app);
    let known = {
        let (app, data) = (Arc::clone(&app), data.clone());
        crate::routes::blocking(move || titles(&app, &data))
            .await
            .unwrap_or_default()
    };
    trello::cards(&app, &data, &list, &known)
        .await
        .map_or_else(said, ok)
}

/// A script from a YouTube video: made at once, its footage, preview and words following as an import.
async fn from_youtube(State(app): State<Arc<App>>, headers: HeaderMap, bytes: Bytes) -> Response {
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    match script::imports::from_youtube(&app, &body).await {
        Ok(script) => {
            let data = script::data_of(&app);
            ok(app.script.detail(&app, &data, script))
        }
        Err(error) => refused(error),
    }
}

/// A Doc's (or a card's) script, read as the import would read it: its summary.
async fn preview(State(app): State<Arc<App>>, headers: HeaderMap, bytes: Bytes) -> Response {
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let Some(url) = body.get("url").and_then(Value::as_str) else {
        return refused(crate::http::body::bad_shape(if body.get("url").is_some() {
            "url: invalid type: expected a string"
        } else {
            "missing field `url`"
        }));
    };
    match script::preview::read(&app, url).await {
        Ok(parsed) => ok(script::preview::summary(&parsed)),
        Err(message) => said(message),
    }
}

/// A script made by an import route, as the page reads it.
async fn made(app: &Arc<App>, done: ApiResult<Value>) -> Response {
    match done {
        Ok(script) => {
            let app = Arc::clone(app);
            reply(
                run(&app, move |app, data| {
                    Ok(app.script.detail(app, data, script))
                })
                .await,
            )
        }
        Err(error) => refused(error),
    }
}

/// A script from a Drive file, or a folder of recordings joined in name order.
async fn from_drive(State(app): State<Arc<App>>, headers: HeaderMap, bytes: Bytes) -> Response {
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let done = script::imports::from_drive(&app, &body).await;
    made(&app, done).await
}

/// A compilation (or one Courtroom case across videos): each source once, the duplicates dropped said (#201).
async fn from_compilation(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let done = script::imports::from_compilation(&app, &body).await;
    made(&app, done).await
}

/// Answers a paused import, or retries one that failed or was stopped.
async fn resume(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let checked = {
        let id = id.clone();
        run(&app, move |app, data| app.script.check_for(app, data, &id)).await
    };
    if let Err(response) = checked {
        return *response;
    }
    let done = script::imports::resume(&app, &id, &body).await;
    made(&app, done).await
}

/// A job on one script the person may see, started on the async workers (it spawns its work).
async fn job_on(
    app: Arc<App>,
    id: String,
    start: impl FnOnce(&Arc<App>, &str) -> Result<Value, String>,
) -> Response {
    let checked = {
        let id = id.clone();
        run(&app, move |app, data| app.script.check_for(app, data, &id)).await
    };
    if let Err(response) = checked {
        return *response;
    }
    start(&app, &id).map_or_else(said, ok)
}

async fn complete_transcription(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
) -> Response {
    job_on(app, id, script::work::complete).await
}

async fn exact(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    job_on(app, id, script::exact::start).await
}

async fn speakers_retry(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    job_on(app, id, script::work::retry_speakers).await
}

/// A compilation's reused cases' videos, brought in for its opening's intro clips (all not yet in, by default).
async fn reuses(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let urls: Vec<String> = body
        .get("urls")
        .and_then(Value::as_array)
        .map(|all| {
            all.iter()
                .map(|one| one.as_str().map_or_else(|| one.to_string(), str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let read = {
        let id = id.clone();
        run(&app, move |app, data| app.script.read_for(app, data, &id)).await
    };
    if let Err(response) = read {
        return *response;
    }
    script::reuse::start(&app, &id, &urls).map_or_else(said, ok)
}

/// Stops whatever runs on the script (its import, running or in line, and Claude) without deleting it (#202).
async fn stop(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    on_script(app, id, |app, data, id| {
        script::imports::stop(app, data, id, "stopped from the script")
    })
    .await
}

/// A file attached to a message in the script's chat, streamed here until the message adds it to the footage.
async fn upload(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    RawQuery(query): RawQuery,
    request: Request,
) -> Response {
    let query = query.unwrap_or_default();
    let name = crate::http::host::query_param(&query, "name").unwrap_or_default();
    let size = crate::http::host::query_param(&query, "size");
    let transfer = crate::http::host::query_param(&query, "transfer");
    let staged = transfer.is_some();
    let prepared = {
        let id = id.clone();
        run(&app, move |app, data| {
            // Read for the person: refused when they may not see it.
            app.script.read_for(app, data, &id)?;
            let size = match size {
                Some(size)
                    if !size.is_empty() && size.bytes().all(|byte| byte.is_ascii_digit()) =>
                {
                    Some(
                        size.parse::<u64>()
                            .map_err(|_| bad("That upload's size isn't a number."))?,
                    )
                }
                Some(_) => return Err(bad("That upload's size isn't a number.")),
                None => None,
            };
            let dir = store::script_dir(data, &id)?;
            let (upload, name, folder) =
                // A staged file already occupies its space on this volume.
                script::work::prepare_upload(&dir, &name, if staged { None } else { size }).map_err(bad)?;
            Ok((upload, name, folder, size))
        })
        .await
    };
    let (upload, name, folder, size) = match prepared {
        Ok(prepared) => prepared,
        Err(response) => return *response,
    };
    let partial = folder.join(format!("{name}.uploading"));
    let pieces = {
        use futures_util::StreamExt;
        request
            .into_body()
            .into_data_stream()
            .map(|piece| piece.map_err(|error| error.to_string()))
    };
    let received = if let Some(key) = transfer {
        let path = partial.clone();
        super::blocking(move || {
            app.transfers
                .finish(super::transfers::Lane::Script, &id, &key, size, &path)
        })
        .await
        .and_then(|answer| answer)
        .map_err(|error| error.message)
    } else {
        crate::uploads::stream_to_file(pieces, &partial, size, u64::MAX)
            .await
            .map(|_| ())
    };
    if let Err(error) = received {
        let _ = tokio::fs::remove_dir_all(&folder).await;
        return said(format!("{name} didn't come through: {error}"));
    }
    if let Err(error) = tokio::fs::rename(&partial, folder.join(&name)).await {
        let _ = tokio::fs::remove_dir_all(&folder).await;
        return said(error.to_string());
    }
    match script::work::check_upload(&folder, &name).await {
        Ok(()) => ok(json!({"upload": upload, "name": name})),
        Err(message) => said(message),
    }
}

/// The case's research as the page shows it (`null`: none yet).
async fn research(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    on_script(app, id, |_, data, id| {
        Ok(script::research::shown(&store::script_dir(data, id)?))
    })
    .await
}

/// Looks for the case's news again.
async fn research_again(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    let data = script::data_of(&app);
    if let Err(error) = app.script.check_for(&app, &data, &id) {
        return refused(error);
    }
    script::research::again(&app, &data, &id)
        .await
        .map_or_else(said, ok)
}

/// What a reviewer would flag on the script as it is, and the Letter pages its Doc runs: shown before sharing.
async fn audit(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    reply(
        run(&app, move |app, data| {
            let script = app.script.read_for(app, data, &id)?;
            Ok(json!({
                "measures": null,
                "pages": script::audit::page_count(&script),
                "flags": script::audit::audit(&script),
            }))
        })
        .await,
    )
}

/// Shares the script for review: it runs on its own; refused at once says so, else the script says it's sharing.
async fn share(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    let data = script::data_of(&app);
    if let Err(error) = app.script.check_for(&app, &data, &id) {
        return refused(error);
    }
    let done = match script::reviews::start_share(&app, &data, &id) {
        Ok(done) => done,
        Err(message) => return said(message),
    };
    let first = tokio::time::timeout(std::time::Duration::from_millis(300), done).await;
    let script = match first {
        Ok(Ok(Ok(script))) => script,
        Ok(Ok(Err(stopped))) => return said(stopped.message()),
        _ => {
            let id = id.clone();
            match run(&app, move |app, data| app.script.read_for(app, data, &id)).await {
                Ok(script) => script,
                Err(response) => return *response,
            }
        }
    };
    reply(
        run(&app, move |app, data| {
            Ok(app.script.detail(app, data, script))
        })
        .await,
    )
}

async fn share_cancel(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    ok(json!({"cancelled": app.script.reviews.cancel(&id)}))
}

/// A script's review as the page shows it: its notes, its blocks as shared, its approval.
async fn review(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    let data = script::data_of(&app);
    if let Err(error) = app.script.check_for(&app, &data, &id) {
        return refused(error);
    }
    script::reviews::review_state(&app, &data, &id)
        .await
        .map_or_else(said, ok)
}

/// Deletes the script's review link for good: reviewers lose the page and their notes.
async fn review_remove(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    let data = script::data_of(&app);
    if let Err(error) = app.script.check_for(&app, &data, &id) {
        return refused(error);
    }
    match script::reviews::remove_link(&app, &data, &id).await {
        Ok(script) => ok(app.script.detail(&app, &data, script)),
        Err(message) => said(message),
    }
}

/// Makes the script as it is now the review's only version, v1, on the same link.
async fn review_compress(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    let data = script::data_of(&app);
    if let Err(error) = app.script.check_for(&app, &data, &id) {
        return refused(error);
    }
    match script::reviews::compress(&app, &data, &id).await {
        Ok(script) => ok(app.script.detail(&app, &data, script)),
        Err(message) => said(message),
    }
}

/// `{approve}`: approves the latest shared version (`false` takes it back); the review as it stands after.
async fn review_approval(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let data = script::data_of(&app);
    if let Err(error) = app.script.check_for(&app, &data, &id) {
        return refused(error);
    }
    let done = if body.get("approve") == Some(&json!(false)) {
        script::reviews::unapprove(&app, &data, &id).await
    } else {
        script::reviews::approve(&app, &data, &id).await.map(|_| ())
    };
    if let Err(message) = done {
        return said(message);
    }
    script::reviews::review_state(&app, &data, &id)
        .await
        .map_or_else(said, ok)
}

/// A note left from Edit on the review page, as a reviewer leaves one.
async fn review_note(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let data = script::data_of(&app);
    if let Err(error) = app.script.check_for(&app, &data, &id) {
        return refused(error);
    }
    let details = body.get("details").cloned().unwrap_or_else(|| json!({}));
    script::reviews::add_note(&app, &data, &id, &field_text(&body, "text"), &details)
        .await
        .map_or_else(said, |()| ok(json!({"ok": true})))
}

async fn review_note_delete(
    State(app): State<Arc<App>>,
    UrlPath((id, note)): UrlPath<(String, String)>,
) -> Response {
    let data = script::data_of(&app);
    if let Err(error) = app.script.check_for(&app, &data, &id) {
        return refused(error);
    }
    script::reviews::delete_note(&app, &data, &note)
        .await
        .map_or_else(said, |()| ok(json!({"ok": true})))
}

async fn review_reply(
    State(app): State<Arc<App>>,
    UrlPath((id, note)): UrlPath<(String, String)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let data = script::data_of(&app);
    if let Err(error) = app.script.check_for(&app, &data, &id) {
        return refused(error);
    }
    script::reviews::reply(&app, &data, &note, &field_text(&body, "text"))
        .await
        .map_or_else(said, |()| ok(json!({"ok": true})))
}

/// `{verdict: "confirmed" | "notFixed", text?}`: a person's word on a fix.
async fn review_check(
    State(app): State<Arc<App>>,
    UrlPath((id, note)): UrlPath<(String, String)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let data = script::data_of(&app);
    if let Err(error) = app.script.check_for(&app, &data, &id) {
        return refused(error);
    }
    script::reviews::check(
        &app,
        &data,
        &note,
        &field_text(&body, "verdict"),
        body.get("text").and_then(Value::as_str),
    )
    .await
    .map_or_else(said, |()| ok(json!({"ok": true})))
}

/// `{lines}`: each video checked before anything downloads (what it is, or why it can't be imported).
async fn videos_check(State(app): State<Arc<App>>, headers: HeaderMap, bytes: Bytes) -> Response {
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    script::imports::check_videos(&app, &lines_of(&body))
        .await
        .map_or_else(said, |checks| ok(json!(checks)))
}

fn lines_of(body: &Value) -> Vec<String> {
    body.get("lines")
        .and_then(Value::as_array)
        .map(|all| {
            all.iter()
                .map(|one| one.as_str().map_or_else(|| one.to_string(), str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// `{lines}`: the cases a paste numbers and gives no link for.
async fn unlinked(headers: HeaderMap, bytes: Bytes) -> Response {
    match given(&headers, &bytes) {
        Ok(body) => ok(json!(trello::unlinked_in(&lines_of(&body)))),
        Err(response) => *response,
    }
}

/// `{srcs}`: what Edit.app's window player reads the page's recordings from (only scripts this person may see).
async fn window_sources(State(app): State<Arc<App>>, headers: HeaderMap, bytes: Bytes) -> Response {
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let srcs: Vec<String> = body
        .get("srcs")
        .and_then(Value::as_array)
        .map(|all| {
            all.iter()
                .filter_map(|one| one.as_str().map(str::to_owned))
                .take(200)
                .collect()
        })
        .unwrap_or_default();
    let data = script::data_of(&app);
    let found = script::window::sources(&app, &srcs, |id| app.script.sees(&app, &data, id)).await;
    ok(found)
}
