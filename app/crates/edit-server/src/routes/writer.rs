//! Script mode's HTTP API (script/routes.ts), the core of it: each route checked against what the signed-in person
//! may do (writer/can.rs), and answered as the Bun server answers, field for field. A plain failure is a 400 with its
//! words (routes.ts `answer`); a body that isn't JSON is refused as `readJson` refuses it.
//!
//!   GET    /api/writer/scripts                         every script this person may see, newest first
//!   GET    /api/writer/scripts/{id} · DELETE           one script as the page reads it · deleted everywhere
//!   POST   /api/writer/scripts/{id}/prepare            {channel?}: an older script onto a channel
//!   POST   /api/writer/scripts/{id}/open · close       {client}: the page has it open (its cloud lock) · closed it
//!   POST   /api/writer/scripts/{id}/takeover           the lock taken from another computer
//!   PUT    /api/writer/scripts/{id}/title · note       {title} · {note}
//!   POST   /api/writer/scripts/{id}/test · show · hide · promote
//!   PUT    /api/writer/scripts/{id}/clips · corrections · heading
//!   GET    /api/writer/scripts/{id}/versions · versions/{version} · POST versions/{version}/restore
//!   POST   /api/writer/scripts/{id}/proposals · reset · GET chat · DELETE chat
//!   GET    /api/writer/scripts/{id}/build · POST build/stop · POST restore (POST build: writer_agent.rs)
//!   GET    /api/writer/scripts/{id}/proxy · edit · docs · docs/comments · docs/{doc}/comments · POST docs
//!   POST   /api/writer/scripts/youtube                 a script from a YouTube video
//!   GET    /api/writer/progress · claude · trello/{list} · POST trello/card · move · remember
//!   POST   /api/scripts/preview                        {url}: a Doc's (or card's) script as it would import

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::http::error::{bad, not_found, ApiError, ApiResult};
use crate::writer::{self, archive, can, chat, cloud, docs, edits, locks, store, trello, versions};
use crate::App;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/writer/scripts", get(list))
        .route("/api/writer/scripts/youtube", post(from_youtube))
        .route("/api/writer/scripts/{id}", get(read).delete(remove))
        .route("/api/writer/scripts/{id}/prepare", post(prepare))
        .route("/api/writer/scripts/{id}/open", post(open))
        .route("/api/writer/scripts/{id}/close", post(close))
        .route("/api/writer/scripts/{id}/takeover", post(takeover))
        .route("/api/writer/scripts/{id}/title", put(title))
        .route("/api/writer/scripts/{id}/test", post(mark_test))
        .route("/api/writer/scripts/{id}/show", post(mark_show))
        .route("/api/writer/scripts/{id}/hide", post(mark_hide))
        .route("/api/writer/scripts/{id}/promote", post(mark_promote))
        .route("/api/writer/scripts/{id}/note", put(note))
        .route("/api/writer/scripts/{id}/clips", put(clips))
        .route("/api/writer/scripts/{id}/corrections", put(corrections))
        .route("/api/writer/scripts/{id}/heading", put(heading))
        .route("/api/writer/scripts/{id}/versions", get(version_list))
        .route("/api/writer/scripts/{id}/versions/{version}", get(version))
        .route(
            "/api/writer/scripts/{id}/versions/{version}/restore",
            post(restore_version),
        )
        .route("/api/writer/scripts/{id}/proposals", post(proposals))
        .route(
            "/api/writer/scripts/{id}/chat",
            get(chat_read).delete(chat_clear),
        )
        .route("/api/writer/scripts/{id}/reset", post(reset))
        .route(
            "/api/writer/scripts/{id}/build",
            get(build).post(crate::writer_agent::build_route),
        )
        .route("/api/writer/scripts/{id}/build/stop", post(build_stop))
        .route("/api/writer/scripts/{id}/restore", post(restore))
        .route("/api/writer/scripts/{id}/proxy", get(proxy))
        .route("/api/writer/scripts/{id}/edit", get(edit_project))
        .route(
            "/api/writer/scripts/{id}/docs",
            get(docs_list).post(docs_export),
        )
        .route("/api/writer/scripts/{id}/docs/comments", get(docs_comments))
        .route(
            "/api/writer/scripts/{id}/docs/{doc}/comments",
            get(doc_comments),
        )
        .route("/api/writer/progress", get(progress))
        .route("/api/writer/claude", get(claude))
        .route("/api/writer/trello/card", post(trello_card))
        .route("/api/writer/trello/move", post(trello_move))
        .route("/api/writer/trello/remember", post(trello_remember))
        .route("/api/writer/trello/{list}", get(trello_list))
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
        let data = writer::data_of(&app);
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
            let given = app.store.signed.granted();
            let rows = app
                .writer
                .lists
                .list(data, &|id| archive::state(app, data, id));
            let rows: Vec<Value> = rows
                .into_iter()
                .filter(|row| can::sees(row, given.as_deref()))
                .map(|mut row| {
                    let id = store::text(&row, "id").to_owned();
                    let building = app.writer.jobs.running(&id);
                    let written = row.get("cutInCount").and_then(Value::as_f64).unwrap_or(0.0)
                        > 0.0
                        || row.get("draftWords").and_then(Value::as_f64).unwrap_or(0.0) > 0.0
                        || row.get("builtAt").is_some_and(|at| !at.is_null());
                    let failed = row.get("runFailed").is_some_and(|failed| !failed.is_null());
                    let status = store::writing_status(
                        store::text(&row, "status"),
                        written,
                        building,
                        failed,
                    );
                    let share = app.writer.share_state(&id);
                    let refusal = app.writer.sync.refused(&id);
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
            let script = app.writer.read_for(app, data, &id)?;
            Ok(app.writer.detail(app, data, script))
        })
        .await,
    )
}

async fn remove(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    let checked = {
        let id = id.clone();
        run(&app, move |app, data| app.writer.check_for(app, data, &id)).await
    };
    if let Err(response) = checked {
        return *response;
    }
    // Whatever runs on it, its import or Claude, is stopped first: deleting is how a script no one wants stops.
    app.writer.imports_stop(&id);
    if !app
        .writer
        .jobs
        .stop_and_wait(&id, std::time::Duration::from_secs(30))
        .await
    {
        return said("Claude is still stopping on this script. Try again in a moment.".to_owned());
    }
    reply(
        run(&app, move |app, data| {
            // The cloud's delete is recorded first: a crash between the two can't bring the script back.
            cloud::deleted(app, data, &id);
            store::remove(data, &id)?;
            if let Ok(dir) = store::script_dir(data, &id) {
                app.writer.lists.forget(&dir);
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
        match run(&app, move |app, data| app.writer.read_for(app, data, &id)).await {
            Ok(script) => script,
            Err(response) => return *response,
        }
    };
    let data = writer::data_of(&app);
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
        app.writer.working(&id)
            || app
                .writer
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
    let row = match cloud::convex(&app, "query", "writer:getScript", json!({"scriptId": id})).await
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
    if remote != app.writer.sync.rev_of(&data, &id) {
        app.writer.sync.sync_soon();
        return conflict("A newer copy of this script is syncing. Try again in a moment.");
    }
    let current = {
        let id = id.clone();
        match run(&app, move |app, data| app.writer.read_for(app, data, &id)).await {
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
    if let Err(error) = app.writer.assign_channel(&dir, &key) {
        return refused(error);
    }
    app.writer.sync.sync_soon();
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
    app.writer.locks.viewing(&id, &client_of(&body));
    ok(app.writer.locks.status(&id, &app.writer.timing()))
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
    app.writer.locks.closed(&id, &client_of(&body));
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
            app.writer.check_for(app, data, &id)?;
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
            app.writer.check_for(app, data, &id)?;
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
        let script = edits::rename(&app.writer, data, id, &field_text(&body, "title"))?;
        Ok(app.writer.detail(app, data, script))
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
    if app.writer.importing(id) {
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
        let script = edits::save_clips(&app.writer, data, id, revision(&body), given)?;
        Ok(app.writer.detail(app, data, script))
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
            &app.writer,
            data,
            id,
            revision(&body),
            &field_text(&body, "word"),
            &field_text(&body, "text"),
        )?;
        Ok(app.writer.detail(app, data, script))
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
            &app.writer,
            data,
            id,
            revision(&body),
            &field_text(&body, "heading"),
        )?;
        Ok(app.writer.detail(app, data, script))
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
    if app.writer.jobs.running(id) {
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
        let script = edits::restore_version(&app.writer, data, id, revision(&body), &version)?;
        Ok(app.writer.detail(app, data, script))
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
        if app.writer.working(id) {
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
            edits::resolve_proposals(&app.writer, data, id, revision(&body), &ids, accept)?;
        Ok(app.writer.detail(app, data, script))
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
            &app.writer,
            data,
            id,
            body.get("accept") == Some(&json!(true)),
        )?;
        Ok(app.writer.detail(app, data, script))
    })
    .await
}

async fn build(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    on_script(app, id, |app, data, id| {
        Ok(app.writer.jobs.status(data, id).unwrap_or(Value::Null))
    })
    .await
}

async fn build_stop(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    on_script(app, id, |app, _, id| {
        plain(app.writer.jobs.stop(id))?;
        Ok(json!({"ok": true}))
    })
    .await
}

async fn restore(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    on_script(app, id, |app, data, id| {
        plain(archive::start_restore(app, data, id))
    })
    .await
}

async fn edit_project(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    on_script(app, id, |app, _, id| {
        Ok(json!({"project": app.writer.edit_project(app, id)}))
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
            app.writer.check_for(app, data, &id)?;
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
    let data = writer::data_of(&app);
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
    let data = writer::data_of(&app);
    if let Err(error) = app.writer.check_for(&app, &data, &id) {
        return refused(error);
    }
    match docs::export_doc(
        &app,
        &app.writer,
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
    let data = writer::data_of(&app);
    if let Err(error) = app.writer.check_for(&app, &data, &id) {
        return refused(error);
    }
    docs::list_docs(&app, &id).await.map_or_else(said, ok)
}

async fn docs_comments(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>) -> Response {
    let data = writer::data_of(&app);
    if let Err(error) = app.writer.check_for(&app, &data, &id) {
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
    let data = writer::data_of(&app);
    if let Err(error) = app.writer.check_for(&app, &data, &id) {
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
            Ok(json!(app
                .writer
                .progress()
                .into_iter()
                .filter(|one| app.writer.sees(app, data, store::text(one, "id")))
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
    app.writer
        .lists
        .list(data, &|_| None)
        .iter()
        .map(|row| store::text(row, "title").trim().to_lowercase())
        .collect()
}

async fn trello_card(State(app): State<Arc<App>>, headers: HeaderMap, bytes: Bytes) -> Response {
    let body = match given(&headers, &bytes) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let data = writer::data_of(&app);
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
    app.writer
        .trello
        .remember(&writer::data_of(&app), &body, &key);
    ok(json!({"ok": true}))
}

async fn trello_list(State(app): State<Arc<App>>, UrlPath(list): UrlPath<String>) -> Response {
    let data = writer::data_of(&app);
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
    match writer::imports::from_youtube(&app, &body).await {
        Ok(script) => {
            let data = writer::data_of(&app);
            ok(app.writer.detail(&app, &data, script))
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
    match writer::preview::read(&app, url).await {
        Ok(parsed) => ok(writer::preview::summary(&parsed)),
        Err(message) => said(message),
    }
}
