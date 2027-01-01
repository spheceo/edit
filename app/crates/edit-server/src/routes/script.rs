//! Script mode's HTTP API (script/routes.ts), the core of it: each route checked against what the signed-in person
//! may do (script/can.rs), and answered as the Bun server answers, field for field. A plain failure is a 400 with its
//! words (routes.ts `answer`); a body that isn't JSON is refused as `readJson` refuses it.
//!
//!   GET    /api/script/scripts                         every script this person may see, newest first
//!   GET    /api/script/scripts/{id} · DELETE           one script as the page reads it · deleted everywhere
//!   POST   /api/script/scripts/{id}/prepare            {channel?}: an older script onto a channel
//!   POST   /api/script/scripts/{id}/channel            {channel}: a script started on the wrong channel, onto another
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

use crate::fields::{Fields as _, WriteFields as _};
use crate::http::host::QueryParams as _;
use crate::http::Target;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, Method};
use axum::response::Response;
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::http::error::{bad, bad_if, not_found, ApiError, ApiResult};
use crate::script::{self, archive, can, chat, cloud, docs, edits, locks, store, trello, versions};
use crate::stop::By;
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
        .route("/api/script/scripts/{id}/channel", post(change_channel))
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

type Reply = ApiResult<Json<Value>>;

/// Scripts accept any JSON value and treat a null body as an empty object.
/// prepare checks whether a choice is needed before interpreting its body.
struct Given(Value);

impl axum::extract::FromRequest<Arc<App>> for Given {
    type Rejection = ApiError;
    async fn from_request(request: Request, _: &Arc<App>) -> Result<Self, Self::Rejection> {
        let body = crate::http::body::read_json(request).await?;
        Ok(Self(if body.is_null() { json!({}) } else { body }))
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
) -> ApiResult<T> {
    let app = Arc::clone(app);
    crate::routes::blocking(move || {
        let data = script::data_of(&app);
        work(&app, &data)
    })
    .await?
}

/// The same visibility check for asynchronous operations as for on_script.
/// Looking up a script can hit disk, including on the first request after syncing.
async fn checked(app: &Arc<App>, id: &str) -> ApiResult<PathBuf> {
    let id = id.to_owned();
    run(app, move |app, data| {
        app.script.check_for(app, data, &id)?;
        Ok(data.to_owned())
    })
    .await
}

async fn read_script(app: &Arc<App>, id: &str) -> ApiResult<Value> {
    let id = id.to_owned();
    run(app, move |app, data| app.script.read_for(app, data, &id)).await
}

fn plain<T>(result: Result<T, String>) -> ApiResult<T> {
    result.map_err(bad)
}

async fn list(State(app): State<Arc<App>>) -> Reply {
    run(&app, |app, data| {
        let who = app.store.signed.snapshot();
        let rows = app.script.lists.list(data);
        let rows: Vec<Value> = rows
            .into_iter()
            .filter(|row| can::sees(row, &who))
            .map(|mut row| {
                let id = row.text("id").to_owned();
                let building = app.script.jobs.running(&id);
                let written = row.number_or_zero("cutInCount") > 0.0
                    || row.get("builtAt").is_some_and(|at| !at.is_null());
                let failed = row.get("runFailed").is_some_and(|failed| !failed.is_null());
                let status = store::writing_status(row.text("status"), written, building, failed);
                let shared_at = row.unsigned("reviewSharedAt");
                let refusal = app.script.sync.refused(&id);
                let fields = store::object(&mut row);
                fields.put("status", json!(status));
                fields.put("building", json!(building));
                fields.extend(app.script.current_share(&id, shared_at));
                fields.put_some("cloudRefused", refusal);
                row
            })
            .collect();
        Ok(json!(rows))
    })
    .await
    .map(Json)
}

async fn read(Target(app, id): Target) -> Reply {
    run(&app, move |app, data| {
        let script = app.script.read_for(app, data, &id)?;
        Ok(app.script.detail(app, data, script))
    })
    .await
    .map(Json)
}

async fn remove(Target(app, id): Target) -> Reply {
    checked(&app, &id).await?;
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
        return Err(bad(
            "Claude is still stopping on this script. Try again in a moment.",
        ));
    }
    if !app
        .script
        .footage
        .stop_and_wait(&id, std::time::Duration::from_secs(30))
        .await
    {
        return Err(bad(
            "Its footage is still being fetched. Try again in a moment.",
        ));
    }
    run(&app, move |app, data| {
        // The cloud's delete is recorded first: a crash between the two can't bring the script back.
        cloud::deleted(app, data, &id);
        store::remove(data, &id)?;
        if let Ok(dir) = store::script_dir(data, &id) {
            app.script.lists.forget(&dir);
        }
        Ok(json!({"ok": true}))
    })
    .await
    .map(Json)
}

const READY: &str = "ready";

async fn prepare(Target(app, id): Target, headers: HeaderMap, bytes: Bytes) -> Reply {
    let ready = json!({"state": READY});
    let script = read_script(&app, &id).await?;
    let data = script::data_of(&app);
    let Ok(dir) = store::script_dir(&data, &id) else {
        return Err(not_found("Unknown script."));
    };
    let has_channel = !script.text("channel").is_empty();
    if has_channel
        || store::read_test(&dir).0
        || archive::archived(&data, &id)
        || !app.cloud.enabled()
    {
        return Ok(Json(ready));
    }
    crate::http::body::require_json(&headers)?;
    let body = crate::http::body::parse_json(&bytes)?;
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
                .load(project)
                .await
                .and_then(|live| live.project.channel.clone())
                .filter(|channel| !channel.is_empty());
            if linked.is_none() {
                linked = crate::channels::linked_channel(
                    &app,
                    "edit:getProject",
                    json!({"projectId":project}),
                )
                .await?;
            }
        }
    }
    let Some(channel) =
        crate::channels::destination(&app, choice.as_ref(), linked.as_deref()).await?
    else {
        return Ok(Json(json!({"state":"choose-channel"})));
    };
    let key = crate::channels::key_of(&channel).to_owned();
    let busy = |app: &App| app.script.working(&id) || sharing(app, &id);
    let conflict = |message: &str| Err(ApiError::conflict(message));
    if busy(&app) {
        return conflict(BUSY);
    }
    if !reserve_move(&app, &id).await? {
        return Ok(Json(ready));
    }
    let current = read_script(&app, &id).await?;
    let now = current.text("channel");
    if !now.is_empty() {
        if now != key {
            return conflict("This script already has a channel. Open it again.");
        }
        return Ok(Json(ready));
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
    locks::require_channel_lease(&app, &id)?;
    if busy(&app) {
        return conflict(BUSY);
    }
    app.script.assign_channel(&dir, &key)?;
    app.script.sync.sync_soon();
    Ok(Json(json!({"state": READY, "moved": true})))
}

const BUSY: &str = "Work is running on this script. Try again once it's finished.";

fn sharing(app: &App, id: &str) -> bool {
    app.script
        .share_state(id)
        .get("sharing")
        .is_some_and(|one| !one.is_null())
}

/// Script `id`'s cloud lock taken and its newest copy here, so its channel may change. `false`: it's archived.
async fn reserve_move(app: &Arc<App>, id: &str) -> ApiResult<bool> {
    let conflict = |message: &str| Err(ApiError::conflict(message));
    locks::reserve_channel_move(app, id, &cloud::lock_holder(app)).await?;
    // The background sync may still have a newer revision to bring down.
    let row = match cloud::convex(app, "query", "scripts:getScript", json!({"scriptId": id})).await
    {
        Ok(cloud::Answer::Ok(row)) => row,
        _ => return conflict("Couldn't check the saved script. Try again in a moment."),
    };
    if row.get("deletedAt").is_some_and(|at| !at.is_null()) {
        return Err(not_found("That script has been deleted."));
    }
    if row.get("archived").is_some_and(|one| !one.is_null()) {
        return Ok(false);
    }
    if row.signed("rev") != app.script.sync.rev_of(&script::data_of(app), id) {
        app.script.sync.sync_soon();
        return conflict("A newer copy of this script is syncing. Try again in a moment.");
    }
    Ok(true)
}

/// Another channel for a script started on the wrong one (#329), by someone who has both: `{channel, was}`. Its import
/// carries on: the channel's lessons are read when the writing starts. While it's being written it's refused, since
/// Claude is then writing by the old channel's lessons. What's written already stays as it is.
async fn change_channel(Target(app, id): Target, Given(body): Given) -> Reply {
    checked(&app, &id).await?;
    let choice = body.get("channel").cloned().unwrap_or(Value::Null);
    let channel = crate::channels::destination(&app, Some(&choice), None)
        .await?
        .ok_or_else(|| bad("Choose a channel for this script."))?;
    let key = crate::channels::key_of(&channel).to_owned();
    let data = script::data_of(&app);
    let dir = store::script_dir(&data, &id)?;
    let put_away = "This script is archived. Open it in Edit to bring it back, then move it.";
    bad_if(archive::archived(&data, &id), put_away)?;
    let free = |app: &App| {
        if app.script.jobs.running(&id) || sharing(app, &id) {
            Err(ApiError::conflict("Work is running on this script. Stop it or let it finish, then change its channel."))
        } else {
            Ok(())
        }
    };
    free(&app)?;
    bad_if(!reserve_move(&app, &id).await?, put_away)?;
    let was = read_script(&app, &id).await?.text("channel").to_owned();
    if was != key {
        locks::require_channel_lease(&app, &id)?;
        free(&app)?;
        let onto = key.clone();
        run(&app, move |app, _| {
            app.script.update(
                &dir,
                |script| script::imports::put_channel(store::object(script), &onto),
                false,
            )
        })
        .await?;
        app.script.sync.sync_soon();
        crate::diag::info!("script", "{id}: moved from channel {was} onto {key}");
    }
    Ok(Json(json!({"channel": key, "was": was})))
}

fn client_of(body: &Value) -> String {
    body.string("client").unwrap_or("page").to_owned()
}

async fn open(Target(app, id): Target, Given(body): Given) -> Reply {
    app.script.locks.viewing(&id, &client_of(&body));
    // Footage it's missing (an archive's, or gone) comes back behind it, on the Mac working on it (script/archive.rs).
    tokio::spawn(archive::on_open(Arc::clone(&app), id.clone()));
    Ok(Json(app.script.locks.status(&id, &app.script.timing())))
}

async fn close(Target(app, id): Target, Given(body): Given) -> Reply {
    app.script.locks.closed(&id, &client_of(&body));
    Ok(Json(json!({"ok": true})))
}

async fn takeover(Target(app, id): Target) -> Reply {
    Ok(Json(
        locks::take_over(&app, &id, &cloud::lock_holder(&app)).await,
    ))
}

/// A route's work on one script, the person's right to it checked first.
async fn on_script(
    app: Arc<App>,
    id: String,
    work: impl FnOnce(&Arc<App>, &std::path::Path, &str) -> ApiResult<Value> + Send + 'static,
) -> Reply {
    run(&app, move |app, data| {
        app.script.check_for(app, data, &id)?;
        work(app, data, &id)
    })
    .await
    .map(Json)
}

async fn title(Target(app, id): Target, Given(body): Given) -> Reply {
    on_script(app, id, move |app, data, id| {
        let script = edits::rename(&app.script, data, id, &field_text(&body, "title"))?;
        Ok(app.script.detail(app, data, script))
    })
    .await
}

/// A script marked a test one, brought forth, hidden again, or promoted.
async fn mark(app: Arc<App>, id: String, how: &'static str) -> Reply {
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

async fn mark_test(Target(app, id): Target) -> Reply {
    mark(app, id, "test").await
}

async fn mark_show(Target(app, id): Target) -> Reply {
    mark(app, id, "show").await
}

async fn mark_hide(Target(app, id): Target) -> Reply {
    mark(app, id, "hide").await
}

async fn mark_promote(Target(app, id): Target) -> Reply {
    mark(app, id, "promote").await
}

async fn note(Target(app, id): Target, Given(body): Given) -> Reply {
    on_script(app, id, move |_, data, id| {
        let given = body.text("note");
        Ok(json!({"note": store::write_note(&store::script_dir(data, id)?, given)?}))
    })
    .await
}

fn idle(app: &App, id: &str) -> ApiResult<()> {
    bad_if(app.script.importing(id), "This import is still running.")?;
    Ok(())
}

async fn clips(Target(app, id): Target, Given(body): Given) -> Reply {
    on_script(app, id, move |app, data, id| {
        idle(app, id)?;
        let given = body.items("clips").to_vec();
        let script = edits::save_clips(&app.script, data, id, revision(&body), given)?;
        Ok(app.script.detail(app, data, script))
    })
    .await
}

async fn corrections(Target(app, id): Target, Given(body): Given) -> Reply {
    on_script(app, id, move |app, data, id| {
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

async fn heading(Target(app, id): Target, Given(body): Given) -> Reply {
    on_script(app, id, move |app, data, id| {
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

async fn version_list(Target(app, id): Target) -> Reply {
    on_script(app, id, |_, data, id| {
        Ok(json!(versions::list(&store::script_dir(data, id)?)))
    })
    .await
}

async fn version(Target(app, (id, version)): Target<(String, String)>) -> Reply {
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
    Target(app, (id, version)): Target<(String, String)>,
    Given(body): Given,
) -> Reply {
    on_script(app, id, move |app, data, id| {
        not_while_claude(app, id)?;
        let script = edits::restore_version(&app.script, data, id, revision(&body), &version)?;
        Ok(app.script.detail(app, data, script))
    })
    .await
}

async fn proposals(Target(app, id): Target, Given(body): Given) -> Reply {
    on_script(app, id, move |app, data, id| {
        if app.script.working(id) {
            return Err(bad(
                "Wait for the current work to finish before reviewing changes.",
            ));
        }
        let ids = text_list(&body, "proposals");
        let accept = body.is_true("accept");
        let script =
            edits::resolve_proposals(&app.script, data, id, revision(&body), &ids, accept)?;
        Ok(app.script.detail(app, data, script))
    })
    .await
}

async fn chat_read(Target(app, id): Target) -> Reply {
    on_script(app, id, |_, data, id| {
        Ok(json!(chat::read(&store::script_dir(data, id)?)))
    })
    .await
}

async fn chat_clear(Target(app, id): Target) -> Reply {
    on_script(app, id, |app, data, id| {
        not_while_claude(app, id)?;
        chat::clear(&store::script_dir(data, id)?);
        Ok(json!({"ok": true}))
    })
    .await
}

async fn reset(Target(app, id): Target, Given(body): Given) -> Reply {
    on_script(app, id, move |app, data, id| {
        not_while_claude(app, id)?;
        let script = edits::reset_script(&app.script, data, id, body.is_true("accept"))?;
        Ok(app.script.detail(app, data, script))
    })
    .await
}

async fn build(Target(app, id): Target) -> Reply {
    on_script(app, id, |app, data, id| {
        Ok(app.script.jobs.status(data, id).unwrap_or(Value::Null))
    })
    .await
}

async fn build_stop(Target(app, id): Target, by: By) -> Reply {
    on_script(app, id, move |app, _, id| {
        plain(script::recovery::stop(app, id, &by))?;
        Ok(json!({"ok": true}))
    })
    .await
}

/// Tries a script's missing footage again now (the page's Retry), with a link to the same video for what `links` names
/// by where it starts on the footage's clock (ms).
async fn restore(Target(app, id): Target, Given(body): Given) -> Reply {
    on_script(app, id, move |app, data, id| {
        let links = body
            .object("links")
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

async fn edit_project(Target(app, id): Target) -> Reply {
    on_script(app, id, |app, _, id| {
        Ok(json!({"project": crate::script_handoff::project_for(app, id)}))
    })
    .await
}

/// The preview: the file on this Mac, a range at a time; one made on another Mac is played from the cloud.
async fn proxy(Target(app, id): Target, method: Method, headers: HeaderMap) -> ApiResult<Response> {
    let found = {
        let id = id.clone();
        run(&app, move |app, data| {
            app.script.check_for(app, data, &id)?;
            Ok(store::proxy_path(&store::script_dir(data, &id)?))
        })
        .await
    };
    let path = found?;
    if path.is_file() {
        return Ok(crate::http::files::serve_file(&method, &headers, path).await);
    }
    let range = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    let data = script::data_of(&app);
    cloud::stream(&app, &data, &id, range)
        .await
        .ok_or_else(|| not_found("No preview here."))
}

async fn docs_export(Target(app, id): Target, Given(body): Given) -> Reply {
    let data = checked(&app, &id).await?;
    docs::export_doc(
        &app,
        &app.script,
        &data,
        &id,
        body.is_true("draft"),
        &field_text(&body, "docx"),
    )
    .await
    .map(Json)
    .map_err(bad)
}

async fn docs_list(Target(app, id): Target) -> Reply {
    checked(&app, &id).await?;
    docs::list_docs(&app, &id).await.map(Json).map_err(bad)
}

async fn docs_comments(Target(app, id): Target) -> Reply {
    let data = checked(&app, &id).await?;
    docs::doc_comments(&app, &data, &id, None)
        .await
        .map(Json)
        .map_err(bad)
}

async fn doc_comments(Target(app, (id, doc)): Target<(String, String)>) -> Reply {
    let data = checked(&app, &id).await?;
    docs::doc_comments(&app, &data, &id, Some(&doc))
        .await
        .map(Json)
        .map_err(bad)
}

/// The imports running here, each as the page follows it: only scripts this person may see.
async fn progress(State(app): State<Arc<App>>) -> Reply {
    run(&app, |app, data| {
        Ok(json!(script::imports::progress(app)
            .into_iter()
            .filter(|one| app.script.sees(app, data, one.text("id")))
            .collect::<Vec<_>>()))
    })
    .await
    .map(Json)
}

/// Claude Code's state, as Script mode's page shows it.
async fn claude(State(_app): State<Arc<App>>) -> Reply {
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
        let subscription = value.nonempty("subscriptionType")
            .map(str::to_owned);
        let message = match (logged_in, &subscription) {
            (true, Some(kind)) => format!("Claude · {kind}"),
            (true, None) => "Claude is signed in.".to_owned(),
            (false, _) => "Claude Code isn't signed in. Open Terminal, run claude, and type /login.".to_owned(),
        };
        json!({"installed": true, "loggedIn": logged_in, "subscription": subscription, "message": message})
    })
    .await;
    found.map(Json)
}

/// The scripts already made, lowercased, so a Trello card with one is marked.
fn titles(app: &App, data: &std::path::Path) -> Vec<String> {
    let who = app.store.signed.snapshot();
    app.script
        .lists
        .list(data)
        .iter()
        .filter(|row| can::sees(row, &who))
        .map(|row| row.text("title").trim().to_lowercase())
        .collect()
}

async fn trello_card(State(app): State<Arc<App>>, Given(body): Given) -> Reply {
    let data = script::data_of(&app);
    let known = run(&app, |app, data| Ok(titles(app, data)))
        .await
        .unwrap_or_default();
    trello::card(&app, &data, &field_text(&body, "link"), &known)
        .await
        .map(Json)
        .map_err(bad)
}

async fn trello_move(State(app): State<Arc<App>>, Given(body): Given) -> Reply {
    trello::move_card(&app, &field_text(&body, "link"), &field_text(&body, "list"))
        .await
        .map(Json)
        .map_err(bad)
}

async fn trello_remember(State(app): State<Arc<App>>, Given(body): Given) -> Reply {
    let key = field_text(&body, "channel");
    crate::channels::get(&app, &key)
        .await?
        .ok_or_else(|| bad("no such channel"))?;
    app.script
        .trello
        .remember(&script::data_of(&app), &body, &key);
    Ok(Json(json!({"ok": true})))
}

async fn trello_list(Target(app, list): Target) -> Reply {
    let data = script::data_of(&app);
    let known = run(&app, |app, data| Ok(titles(app, data)))
        .await
        .unwrap_or_default();
    trello::cards(&app, &data, &list, &known)
        .await
        .map(Json)
        .map_err(bad)
}

/// A script from a YouTube video: made at once, its footage, preview and words following as an import.
async fn from_youtube(State(app): State<Arc<App>>, Given(body): Given) -> Reply {
    made(&app, script::imports::from_youtube(&app, &body).await).await
}

/// A Doc's (or a card's) script, read as the import would read it: its summary.
async fn preview(State(app): State<Arc<App>>, Given(body): Given) -> Reply {
    let Some(url) = body.string("url") else {
        return Err(crate::http::body::bad_shape(if body.get("url").is_some() {
            "url: invalid type: expected a string"
        } else {
            "missing field `url`"
        }));
    };
    let parsed = script::preview::read(&app, url).await.map_err(bad)?;
    Ok(Json(script::preview::summary(&parsed)))
}

/// A script made by an import route, as the page reads it.
async fn made(app: &Arc<App>, done: ApiResult<Value>) -> Reply {
    let script = done?;
    run(app, move |app, data| {
        Ok(app.script.detail(app, data, script))
    })
    .await
    .map(Json)
}

/// A script from a Drive file, or a folder of recordings joined in name order.
async fn from_drive(State(app): State<Arc<App>>, Given(body): Given) -> Reply {
    let done = script::imports::from_drive(&app, &body).await;
    made(&app, done).await
}

/// A compilation (or one Courtroom case across videos): each source once, the duplicates dropped said (#201).
async fn from_compilation(State(app): State<Arc<App>>, Given(body): Given) -> Reply {
    let done = script::imports::from_compilation(&app, &body).await;
    made(&app, done).await
}

/// Answers a paused import, or retries one that failed or was stopped.
async fn resume(Target(app, id): Target, Given(body): Given) -> Reply {
    checked(&app, &id).await?;
    let done = script::imports::resume(&app, &id, &body).await;
    made(&app, done).await
}

/// A job on one script the person may see, started on the async workers (it spawns its work).
async fn job_on(
    app: Arc<App>,
    id: String,
    start: impl FnOnce(&Arc<App>, &str) -> Result<Value, String>,
) -> Reply {
    checked(&app, &id).await?;
    start(&app, &id).map(Json).map_err(bad)
}

async fn complete_transcription(Target(app, id): Target) -> Reply {
    job_on(app, id, script::work::complete).await
}

async fn exact(Target(app, id): Target) -> Reply {
    job_on(app, id, script::exact::start).await
}

async fn speakers_retry(Target(app, id): Target) -> Reply {
    job_on(app, id, script::work::retry_speakers).await
}

/// A compilation's reused cases' videos, brought in for its opening's intro clips (all not yet in, by default).
async fn reuses(Target(app, id): Target, Given(body): Given) -> Reply {
    let urls = text_list(&body, "urls");
    read_script(&app, &id).await?;
    script::reuse::start(&app, &id, &urls)
        .map(Json)
        .map_err(bad)
}

/// Stops whatever runs on the script (its import, running or in line, and Claude) without deleting it (#202).
async fn stop(Target(app, id): Target, by: By) -> Reply {
    on_script(app, id, move |app, data, id| {
        script::imports::stop(app, data, id, &by)
    })
    .await
}

/// A file attached to a message in the script's chat, streamed here until the message adds it to the footage.
async fn upload(Target(app, id): Target, request: Request) -> Reply {
    let name = request.uri().param("name").unwrap_or_default();
    let size = request.uri().param("size");
    let transfer = request.uri().param("transfer");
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
    let (upload, name, folder, size) = prepared?;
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
        return Err(bad(format!("{name} didn't come through: {error}")));
    }
    if let Err(error) = tokio::fs::rename(&partial, folder.join(&name)).await {
        let _ = tokio::fs::remove_dir_all(&folder).await;
        return Err(bad(error.to_string()));
    }
    script::work::check_upload(&folder, &name)
        .await
        .map_err(bad)?;
    Ok(Json(json!({"upload":upload,"name":name})))
}

/// The case's research as the page shows it (`null`: none yet).
async fn research(Target(app, id): Target) -> Reply {
    on_script(app, id, |_, data, id| {
        Ok(script::research::shown(&store::script_dir(data, id)?))
    })
    .await
}

/// Looks for the case's news again.
async fn research_again(Target(app, id): Target) -> Reply {
    let data = checked(&app, &id).await?;
    script::research::again(&app, &data, &id)
        .await
        .map(Json)
        .map_err(bad)
}

/// What a reviewer would flag on the script as it is, and the Letter pages its Doc runs: shown before sharing.
async fn audit(Target(app, id): Target) -> Reply {
    run(&app, move |app, data| {
        let script = app.script.read_for(app, data, &id)?;
        Ok(json!({
            "measures": null,
            "pages": script::audit::page_count(&script),
            "flags": script::audit::audit(&script),
        }))
    })
    .await
    .map(Json)
}

/// Shares the script for review: it runs on its own; refused at once says so, else the script says it's sharing.
async fn share(Target(app, id): Target, uri: axum::http::Uri) -> Reply {
    let data = checked(&app, &id).await?;
    let when_ready = uri.param("when_ready").as_deref() == Some("true");
    let done = script::reviews::start_share(&app, &data, &id, when_ready).map_err(bad)?;
    let first = tokio::time::timeout(std::time::Duration::from_millis(300), done).await;
    let script = match first {
        Ok(Ok(Ok(script))) => Ok(script),
        Ok(Ok(Err(stopped))) => Err(bad(stopped.message())),
        _ => read_script(&app, &id).await,
    };
    made(&app, script).await
}

async fn share_cancel(Target(app, id): Target) -> Reply {
    checked(&app, &id).await?;
    Ok(Json(json!({"cancelled": app.script.reviews.cancel(&id)})))
}

/// A script's review as the page shows it: its notes, its blocks as shared, its approval.
async fn review(Target(app, id): Target) -> Reply {
    let data = checked(&app, &id).await?;
    script::reviews::review_state(&app, &data, &id)
        .await
        .map(Json)
        .map_err(bad)
}

/// Deletes the script's review link for good: reviewers lose the page and their notes.
async fn review_remove(Target(app, id): Target) -> Reply {
    let data = checked(&app, &id).await?;
    made(
        &app,
        script::reviews::remove_link(&app, &data, &id)
            .await
            .map_err(bad),
    )
    .await
}

/// Makes the script as it is now the review's only version, v1, on the same link.
async fn review_compress(Target(app, id): Target) -> Reply {
    let data = checked(&app, &id).await?;
    made(
        &app,
        script::reviews::compress(&app, &data, &id)
            .await
            .map_err(bad),
    )
    .await
}

/// `{approve}`: approves the latest shared version (`false` takes it back); the review as it stands after.
async fn review_approval(Target(app, id): Target, Given(body): Given) -> Reply {
    let data = checked(&app, &id).await?;
    let done = if body.get("approve") == Some(&json!(false)) {
        script::reviews::unapprove(&app, &data, &id).await
    } else {
        script::reviews::approve(&app, &data, &id).await.map(|_| ())
    };
    done.map_err(bad)?;
    script::reviews::review_state(&app, &data, &id)
        .await
        .map(Json)
        .map_err(bad)
}

/// A note left from Edit on the review page, as a reviewer leaves one.
async fn review_note(Target(app, id): Target, Given(body): Given) -> Reply {
    let data = checked(&app, &id).await?;
    let details = body.get("details").cloned().unwrap_or_else(|| json!({}));
    script::reviews::add_note(&app, &data, &id, &field_text(&body, "text"), &details)
        .await
        .map_err(bad)?;
    Ok(Json(json!({"ok":true})))
}

async fn review_note_delete(Target(app, (id, note)): Target<(String, String)>) -> Reply {
    let data = checked(&app, &id).await?;
    script::reviews::delete_note(&app, &data, &note)
        .await
        .map_err(bad)?;
    Ok(Json(json!({"ok":true})))
}

async fn review_reply(
    Target(app, (id, note)): Target<(String, String)>,
    Given(body): Given,
) -> Reply {
    let data = checked(&app, &id).await?;
    script::reviews::reply(&app, &data, &note, &field_text(&body, "text"))
        .await
        .map_err(bad)?;
    Ok(Json(json!({"ok":true})))
}

/// `{verdict: "confirmed" | "notFixed", text?}`: a person's word on a fix.
async fn review_check(
    Target(app, (id, note)): Target<(String, String)>,
    Given(body): Given,
) -> Reply {
    let data = checked(&app, &id).await?;
    script::reviews::check(
        &app,
        &data,
        &note,
        &field_text(&body, "verdict"),
        body.string("text"),
    )
    .await
    .map_err(bad)?;
    Ok(Json(json!({"ok":true})))
}

/// `{lines}`: each video checked before anything downloads (what it is, or why it can't be imported).
async fn videos_check(State(app): State<Arc<App>>, Given(body): Given) -> Reply {
    Ok(Json(json!(
        script::imports::check_videos(&app, &text_list(&body, "lines")).await
    )))
}

fn text_list(body: &Value, field: &str) -> Vec<String> {
    body.items(field)
        .iter()
        .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
        .collect()
}

/// `{lines}`: the cases a paste numbers and gives no link for.
async fn unlinked(Given(body): Given) -> Reply {
    Ok(Json(json!(trello::unlinked_in(&text_list(&body, "lines")))))
}

/// `{srcs}`: what Edit.app's window player reads the page's recordings from (only scripts this person may see).
async fn window_sources(State(app): State<Arc<App>>, Given(body): Given) -> Reply {
    let srcs = body
        .string_items("srcs")
        .take(200)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let data = script::data_of(&app);
    let found = script::window::sources(&app, &srcs, |id| app.script.sees(&app, &data, id)).await;
    Ok(Json(found))
}
