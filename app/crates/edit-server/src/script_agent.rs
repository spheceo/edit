//! What starts Claude on a script: the Build button's and the chat's routes, and what each is checked for before its
//! job runs (script/scripting.rs writes and revises; `script.jobs`: one at a time, its stage on the page, Stop heard).
//!
//! - A build: `POST /api/script/scripts/{id}/build`, `{note?, kind?, review?}` (`review: false` leaves out the last
//!   read with fresh eyes; a channel's script has no `kind` of its own to change).
//! - A revision: `POST /api/script/scripts/{id}/revise`, `{request, focus?}` (`focus`: what the producer has in front
//!   of them: `selected`, `pointed`, `picked`, `playheadMs`).
//!
//! Every write goes through `ScriptMode::update` (refused while another computer holds the script's lock), and the
//! script's lock is touched as the turn works so it stays this computer's. A turn's cost is the job's.
//!
//! Before a build starts (`start_build`: the Build button's, and the first build an import starts by itself,
//! imports.rs `start_first_build`), what holds it is asked, in one place:
//! - footage still on its way (script/missing.rs `holding`): the build is kept on the script (`firstBuild`) and
//!   starts by itself once the footage comes, is gone without, or its quick tries are over;
//! - a channel's script with nothing taught and no note (`needs_teaching`; Sphe, Nov 18: "if you haven't taught the
//!   scripting agents lessons and skills… it should just be empty"): it waits, why kept on the script (`buildWaits`,
//!   which the phone's script page shows) until a build with a note, or one after the channel is taught, starts; the
//!   web page says "Not taught yet" from the channel itself;
//! - a channel's lessons not read yet (signed out, the cloud out of reach since Edit started): the build waits, with a
//!   note or without, since a script is written from them and they're never taken for untaught. An import's first build
//!   stays on the script and is tried again by itself;
//! - a note (or a revision's message) that may ask for more of the case's footage on YouTube goes to the footage
//!   search first (script/finder.rs), which builds or revises after.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::http::error::bad;
use crate::lanes::{self, Teaching};
use crate::script::jobs::Work;
use crate::script::scripting::{self, Message, Revision};
use crate::script::{can, links, store, style_learn};
use crate::{diag, App};

/// How long a turn may run.
pub static TURN_TIME: Mutex<Duration> = Mutex::new(Duration::from_secs(40 * 60));

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/script/scripts/{id}/revise", post(revise_route))
        .route(
            "/api/script/scripts/{id}/auto-edit",
            post(crate::script_auto_edit::route),
        )
}

/// A request's JSON object (none sent: an empty one); `None` when it isn't one.
fn body_of(bytes: &Bytes) -> Option<Value> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Some(json!({}));
    }
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .filter(Value::is_object)
}

/// The upload ids of the files attached to a message (or kept with a build to start).
pub fn files_of(given: &Value) -> Vec<String> {
    let files = given.get("files").and_then(Value::as_array);
    files
        .into_iter()
        .flatten()
        .filter_map(|one| one.as_str().map(str::to_owned))
        .collect()
}

const NOT_JSON: &str = "The request's body isn't JSON.";

fn answered(done: Result<Value, String>) -> Response {
    match done {
        Ok(value) => Json(value).into_response(),
        Err(error) => bad(error).into_response(),
    }
}

/// `POST /api/script/scripts/{id}/build` (with the S7a GET of its status).
pub async fn build_route(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    bytes: Bytes,
) -> Response {
    let Some(given) = body_of(&bytes) else {
        return bad(NOT_JSON).into_response();
    };
    let asked = Message {
        kind: given.get("kind").and_then(Value::as_str).map(str::to_owned),
        review: given.get("review") != Some(&json!(false)),
        files: files_of(&given),
        ..Message::new(store::text(&given, "note"))
    };
    // What the channel was taught, read fresh: a channel's script taught nothing and told nothing waits.
    lanes::refresh(&app).await;
    answered(start_build(&app, &id, &asked).map_err(NotStarted::message))
}

async fn revise_route(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    bytes: Bytes,
) -> Response {
    let Some(given) = body_of(&bytes) else {
        return bad(NOT_JSON).into_response();
    };
    let asked = Message {
        focus: given.get("focus").cloned().unwrap_or(Value::Null),
        files: files_of(&given),
        ..Message::new(store::text(&given, "request").trim())
    };
    answered(start_revise(&app, &id, &asked))
}

fn script_of(app: &App, id: &str) -> Result<(PathBuf, PathBuf, Value), String> {
    let data = crate::script::data_of(app);
    let script = app
        .script
        .read_for(app, &data, id)
        .map_err(|error| error.message)?;
    let dir = store::script_dir(&data, id).map_err(|error| error.message)?;
    Ok((data, dir, script))
}

/// A follow-up during the first build is usually a revision by the time it
/// starts. Never widen a targeted change if those clips have since gone away.
pub(crate) async fn follow_up(app: &Arc<App>, id: &str, asked: &Message) -> Result<(), String> {
    let owner = app.accounts.who();
    let mut loaded = script_of(app, id)?;
    let targeted = asked
        .focus
        .get("selected")
        .and_then(Value::as_array)
        .is_some_and(|ids| !ids.is_empty());
    if !targeted && !store::written(&loaded.2) {
        lanes::refresh(app).await;
        if owner != app.accounts.who() {
            return Err("Reopen the chat to continue.".into());
        }
        // A draft may have landed during the refresh.
        loaded = script_of(app, id)?;
    }
    if targeted || store::written(&loaded.2) {
        return revise_loaded(app, id, asked, loaded).map(|_| ());
    }
    if loaded
        .2
        .get("firstBuild")
        .is_some_and(|kept| !kept.is_null())
    {
        return Err("The first build is still waiting. Retry after it starts.".into());
    }
    match build_loaded(app, id, asked, loaded) {
        Ok(_) | Err(NotStarted::Saved(_)) => Ok(()),
        Err(why) => Err(why.message()),
    }
}

/// Said when a channel's script is asked to build with nothing to go on: taught nothing and told nothing.
pub const UNTAUGHT: &str =
    "This channel's scripts aren't taught yet. Tell the agent how to write this one.";
/// Said when what the channel was taught can't be read now: never taken for untaught.
pub const UNREAD: &str = "This channel's lessons couldn't be read just now. Try again in a moment.";

/// Why a channel's script can't build now, or None: it's written only from what it was taught, so with nothing taught
/// it waits for the person to say what to write (a note does), and with its lessons unread it waits for them. Reads
/// what's taught as last read (`lanes::refresh` before it, by the caller).
pub fn needs_teaching(app: &App, script: &Value, note: &str) -> Option<&'static str> {
    let channel = store::text(script, "channel");
    if channel.is_empty() {
        return None;
    }
    match lanes::teaching(app, channel, "script") {
        Teaching::Unknown => Some(UNREAD),
        Teaching::Untaught if note.trim().is_empty() => Some(UNTAUGHT),
        _ => None,
    }
}

/// Why a build didn't start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotStarted {
    /// Footage is on its way. The full request is saved for automatic delivery.
    Saved(String),
    /// Only the reason is recorded. The caller must keep the original request.
    Waits(String),
    /// It can't, as said.
    Refused(String),
}

impl NotStarted {
    pub fn message(self) -> String {
        match self {
            Self::Saved(line) | Self::Waits(line) | Self::Refused(line) => line,
        }
    }
}

/// A held build's reason (`buildWaits`) goes once anything that writes the script starts.
fn clear_waits(app: &App, dir: &Path, script: &Value) {
    if script.get("buildWaits").is_some() {
        let _ = app.script.update(
            dir,
            |script| {
                store::object(script).remove("buildWaits");
            },
            true,
        );
    }
}

/// Whether a message to this script may ask to learn a style from what it brings (script/style_learn.rs).
fn learns(script: &Value, text: &str) -> bool {
    !store::text(script, "channel").is_empty() && style_learn::may_ask(text)
}

/// Whether a message brings footage to add first (script/links.rs): a link, or an attached file.
fn brings(script: &Value, urls: &[String], asked: &Message) -> bool {
    !store::truthy(script.get("commentary")) && !(urls.is_empty() && asked.files.is_empty())
}

/// Starts a build of script `id` (the note: what the person asked for), once nothing holds it: footage still on its
/// way keeps it on the script to start by itself (script/missing.rs), and a channel's script taught nothing and told
/// nothing waits (`needs_teaching`), as `NotStarted::Saved` and `NotStarted::Waits` respectively.
/// A note that brings a style to learn learns it first (script/style_learn.rs), then builds in it; a note that may ask for more footage starts
/// the footage search, which builds after (script/finder.rs). Reads and writes the script's JSON.
pub fn start_build(app: &Arc<App>, id: &str, asked: &Message) -> Result<Value, NotStarted> {
    build_loaded(
        app,
        id,
        asked,
        script_of(app, id).map_err(NotStarted::Refused)?,
    )
}

fn build_loaded(
    app: &Arc<App>,
    id: &str,
    asked: &Message,
    (_, dir, script): (PathBuf, PathBuf, Value),
) -> Result<Value, NotStarted> {
    let note = asked.text.as_str();
    if let Some(kind) = &asked.kind {
        can::require_kind(&script, kind, &app.store.signed.snapshot())
            .map_err(NotStarted::Refused)?;
    }
    if store::text(&script, "status") != "ready" {
        let detail = crate::script::imports::progress(app)
            .into_iter()
            .find(|one| store::text(one, "id") == id)
            .map(|one| store::text(&one, "detail").to_owned())
            .filter(|detail| !detail.is_empty());
        return Err(NotStarted::Refused(match detail {
            Some(detail) => format!(
                "The script's footage isn't ready yet: build it once it's imported. {detail}"
            ),
            None => "The script's footage isn't ready yet: build it once it's imported.".to_owned(),
        }));
    }
    if store::words(&script).is_empty() {
        return Err(NotStarted::Refused(
            "The footage has no words to build from.".to_owned(),
        ));
    }
    if app.script.jobs.running(id) {
        return Err(NotStarted::Refused(
            "Claude is already writing this script.".to_owned(),
        ));
    }
    links::check_attached(&dir, &asked.files).map_err(NotStarted::Refused)?;
    // Footage still on its way: kept as the build to start by itself once it's here or its quick tries are over.
    let holding = crate::script::missing::holding(&script);
    if !holding.is_empty() {
        let mut kept = json!({"note": note});
        if !asked.files.is_empty() {
            store::object(&mut kept).insert("files".to_owned(), json!(asked.files));
        }
        app.script
            .update(
                &dir,
                |script| {
                    let fields = store::object(script);
                    fields.insert("firstBuild".to_owned(), kept);
                    fields.remove("buildWaits");
                },
                true,
            )
            .map_err(|error| NotStarted::Refused(error.message))?;
        return Err(NotStarted::Saved(crate::script::missing::line(&holding)));
    }
    // Taught nothing and told nothing (or lessons unread): why, kept for whoever opens it, until a build starts.
    if let Some(why) = needs_teaching(app, &script, note) {
        let _ = app.script.update(
            &dir,
            |script| {
                store::object(script).insert("buildWaits".to_owned(), json!(why));
            },
            true,
        );
        return Err(NotStarted::Waits(why.to_owned()));
    }
    clear_waits(app, &dir, &script);
    // A note that asks to write in a style it brings (videos, a Doc, a script pasted in) learns it first.
    if learns(&script, note) {
        let started = style_learn::start(app, id, asked, true).map_err(NotStarted::Refused)?;
        first_build_taken(app, &dir, &script);
        return Ok(started);
    }
    // Footage the note links or the message carries comes in first, and the first draft is written with it.
    let urls = links::footage_links(note);
    if brings(&script, &urls, asked) {
        let started = links::start(app, id, asked, urls, true).map_err(NotStarted::Refused)?;
        first_build_taken(app, &dir, &script);
        return Ok(started);
    }
    // A note that may ask for more of the case's footage found on YouTube is read for that first.
    if !store::truthy(script.get("commentary")) && crate::script::finder::may_ask(note) {
        let started =
            crate::script::finder::start(app, id, asked, true).map_err(NotStarted::Refused)?;
        first_build_taken(app, &dir, &script);
        return Ok(started);
    }
    let started = crate::script::recovery::start(
        app,
        id,
        crate::script::recovery::Task::Build {
            asked: asked.clone(),
            say: true,
        },
    )
    .map_err(NotStarted::Refused)?;
    first_build_taken(app, &dir, &script);
    Ok(started)
}

/// A build kept on the script (`firstBuild`) goes once a build has started, never before: its start is written
/// (the job's `build.json`) first, so Edit closing in between finds it still kept and starts it again after the
/// restart (imports.rs `start_first_build`), the build cut off with Edit. Nothing is started twice.
fn first_build_taken(app: &App, dir: &Path, script: &Value) {
    if script.get("firstBuild").is_none() {
        return;
    }
    if let Err(error) = app.script.update(
        dir,
        |script| {
            store::object(script).remove("firstBuild");
        },
        true,
    ) {
        diag::warn(
            "script",
            &format!(
                "{}: its build started, but it couldn't be taken off the script: {}",
                store::text(script, "title"),
                error.message
            ),
        );
    }
}

/// Starts a revision of script `id` as `asked`.
pub fn start_revise(app: &Arc<App>, id: &str, asked: &Message) -> Result<Value, String> {
    revise_loaded(app, id, asked, script_of(app, id)?)
}

fn revise_loaded(
    app: &Arc<App>,
    id: &str,
    asked: &Message,
    (data, dir, script): (PathBuf, PathBuf, Value),
) -> Result<Value, String> {
    let request = asked.text.trim();
    if request.is_empty() {
        return Err("Say what to change.".to_owned());
    }
    let selected = asked.focus.get("selected").and_then(Value::as_array);
    let written = store::written(&script);
    if selected.into_iter().flatten().any(|clip| {
        !written
            || !store::clips(&script)
                .iter()
                .any(|now| now.get("id") == Some(clip))
    }) {
        return Err("The selected clips changed. Edit the message and select them again.".into());
    }
    links::check_attached(&dir, &asked.files)?;
    // One that asks to learn a style from the videos, Docs or script it brings (a pasted script may run long).
    if learns(&script, request) {
        if let Some(said) = style_learn::too_long(request) {
            return Err(said.to_owned());
        }
        let started = style_learn::start(app, id, asked, false)?;
        clear_waits(app, &dir, &script);
        return Ok(started);
    }
    if request.chars().count() > style_learn::MOST_ASKED {
        return Err("Keep the request under 8,000 characters.".to_owned());
    }
    // Footage linked in the message, or attached to it, comes into the script first, then the revision places it.
    let urls = links::footage_links(request);
    if brings(&script, &urls, asked) {
        let started = links::start(app, id, asked, urls, !store::written(&script))?;
        clear_waits(app, &dir, &script);
        return Ok(started);
    }
    // One that may ask for more of the case's footage found on YouTube is read for that first (script/finder.rs).
    if !store::truthy(script.get("commentary")) && crate::script::finder::may_ask(request) {
        let started = crate::script::finder::start(app, id, asked, false)?;
        clear_waits(app, &dir, &script);
        return Ok(started);
    }
    if !store::written(&script) {
        return Err(if store::run_failed(&dir).is_some() {
            "This script's build failed, so it isn't written yet. Build it again first."
        } else {
            "This script isn't written yet. Build it first."
        }
        .to_owned());
    }
    let kept = json!({
        "kind":"revise",
        "request":request,
        "focus":asked.focus,
        "revision":script.get("revision"),
        "channel":script.get("channel"),
        "clipsHash":clips_hash(&script),
        "at":crate::files::now_ms(),
        "attempts":0,
    });
    let started = run_revision(app, id, &data, &dir, &script, kept)?;
    clear_waits(app, &dir, &script);
    Ok(started)
}

// Keep build.json small even for long compilations.
fn clips_hash(script: &Value) -> String {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(&script.get("clips")).unwrap_or_default();
    format!("{:x}", Sha256::digest(bytes))
}

/// A revision is safe to reissue only against the script it was asked on.
/// A save that landed just before a crash has already changed its revision.
fn can_continue(kept: &Value, script: &Value, now: u64) -> bool {
    let at = kept.get("at").and_then(Value::as_u64);
    let revision = kept.get("revision").and_then(Value::as_u64);
    store::text(kept, "kind") == "revise"
        && !store::text(kept, "request").trim().is_empty()
        && store::text(kept, "request").chars().count() <= 8_000
        && at.is_some_and(|at| at <= now && now - at <= 6 * 3_600_000)
        && kept
            .get("attempts")
            .and_then(Value::as_u64)
            .is_some_and(|n| n <= 2) // jobs.rs IN_A_ROW
        && revision.is_some()
        && revision == script.get("revision").and_then(Value::as_u64)
        && kept.get("channel").and_then(Value::as_str)
            == script.get("channel").and_then(Value::as_str)
        && store::text(kept, "clipsHash") == clips_hash(script)
        && store::text(script, "status") == "ready"
        && !store::truthy(script.get("stoppedAt"))
        && store::written(script)
}

fn run_revision(
    app: &Arc<App>,
    id: &str,
    data: &Path,
    dir: &Path,
    script: &Value,
    kept: Value,
) -> Result<Value, String> {
    let title = store::text(script, "title");
    let request = store::text(&kept, "request").to_owned();
    let resumed = kept
        .get("attempts")
        .and_then(Value::as_u64)
        .is_some_and(|n| n > 0);
    let revision = Revision {
        request: request.clone(),
        focus: kept.get("focus").cloned().unwrap_or(Value::Null),
        said: (!resumed).then_some(request),
        own: false,
    };
    let (doing, id_run, dir_run) = (Arc::clone(app), id.to_owned(), dir.to_owned());
    app.script.jobs.start_with_recovery(
        data,
        id,
        title,
        Work {
            kind: "revise",
            what: if resumed {
                "continuing the interrupted revision"
            } else {
                "changing the script"
            }
            .to_owned(),
        },
        Some(kept.clone()),
        move |job| async move {
            if resumed {
                job.stage("Continuing the interrupted revision");
                if doing.relay.cloud_enabled()
                    && !crate::script::locks::may_push(
                        &doing,
                        &id_run,
                        &crate::script::cloud::lock_holder(&doing),
                    )
                    .await
                {
                    return Err("The script is open elsewhere. Finish the revision there.".into());
                }
                job.check()?;
                let (_, _, current) = script_of(&doing, &id_run)?;
                if !can_continue(&kept, &current, crate::files::now_ms()) {
                    return Err(
                        "The script changed before the revision could continue. Ask again.".into(),
                    );
                }
                crate::script::chat::asked(&dir_run, &revision.request, true, &[]);
            }
            scripting::revise(&doing, &job, &id_run, &dir_run, &revision).await
        },
    )
}

/// Called at startup before marking a stale running status interrupted.
pub(crate) fn resume_revision(app: &Arc<App>, data: &Path, id: &str) -> bool {
    let Ok(dir) = store::script_dir(data, id) else {
        return false;
    };
    let Some(mut status) = std::fs::read(dir.join("build.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    else {
        return false;
    };
    if status.get("running") != Some(&Value::Bool(true)) {
        return false;
    }
    if app.script.jobs.running(id) {
        return true;
    }
    let Some(mut kept) = store::object(&mut status).remove("resume") else {
        return false;
    };
    let Some(attempts) = kept.get("attempts").and_then(Value::as_u64) else {
        return false;
    };
    store::object(&mut kept).insert("attempts".into(), json!(attempts.saturating_add(1)));
    let Ok((_, _, script)) = script_of(app, id) else {
        return false;
    };
    can_continue(&kept, &script, crate::files::now_ms())
        && run_revision(app, id, data, &dir, &script, kept).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_revision_only_resumes_on_unchanged_ready_work() {
        let mut script =
            json!({"status":"ready","revision":7,"clips":[],"builtAt":50,"channel":"a"});
        let saved = json!({"kind":"revise","request":"Shorten this","focus":{"selected":["c1"]},"at":100,"attempts":1,"revision":7,"channel":"a","clipsHash":clips_hash(&script)});
        assert!(can_continue(&saved, &script, 101));
        assert!(!can_continue(&saved, &script, 100 + 7 * 3_600_000));
        for (key, value) in [
            ("revision", json!(8)),
            ("clips", json!([{}])),
            ("channel", json!("b")),
            ("status", json!("importing")),
            ("stoppedAt", json!(101)),
        ] {
            let original = script[key].clone();
            script[key] = value;
            assert!(!can_continue(&saved, &script, 101));
            script[key] = original;
        }
        let mut exhausted = saved;
        exhausted["attempts"] = json!(3);
        assert!(!can_continue(&exhausted, &script, 101));
    }
}
