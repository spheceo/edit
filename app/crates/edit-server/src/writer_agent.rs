//! The Writer Agent's turns (script/build.ts, revise.ts, scripting.ts, plan.ts, turn_tools.ts, chat.ts): Claude Code
//! writing a script from its footage, and changing a written one as the person asks, each a job of the script's
//! (`writer.jobs`: one at a time, its stage on the page, Stop heard) on its own scoped MCP server.
//!
//! - A build (`POST /api/writer/scripts/{id}/build`, `{note?, kind?, review?}`) gives Claude the whole transcript, one
//!   line per sentence led by its first word's id, and the build's tools on `/mcp/writer/{token}`: the plan is put
//!   together in steps (`add_items`, `remove_items`, `read_plan`) and `finish` checks it whole (every clip a range of
//!   word ids in order, every cut-in's narration as it will be read: no editor's note in it, no em dash unless the
//!   channel's teaching uses them, at most 6,000 characters) before it's kept. The kept plan becomes the script's
//!   clips (each footage clip breathing a little either side, never into another word; a cut-in 3 s), `builtAt` set,
//!   the version before kept, and the report said in the chat.
//! - A revision (`POST /api/writer/scripts/{id}/revise`, `{request, focus?}`) gives Claude the script and the turn's
//!   tools on `/mcp/writer-turn/{token}`: `read_script`, `set_narration`, `remove_clips`, `add_cut_in`, `add_clip`,
//!   and the case's research on the web (`search_web`, `read_page`). What it changed is saved once, as Claude's
//!   version, and its answer said in the chat.
//!
//! Every write goes through `Writer::update` (refused while another computer holds the script's lock), and the
//! script's lock is touched as the turn works so it stays this computer's. A turn's cost is the job's.
//!
//! Not here (yet): learning a channel's style from a note, footage linked in a note brought in first, a hunt for more
//! footage, the second pass with fresh eyes, compilations' reused cases and commentary drafts.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::http::error::bad;
use crate::mcp::scoped::{self, Server, ToolFuture, ToolResult};
use crate::writer::jobs::{Job, Work};
use crate::writer::{chat, store, versions};
use crate::{claude, diag, App};

/// A cut-in card's length on the script's clock.
const CUT_IN_MS: f64 = 3_000.0;
/// Room before a clip's first word and after its last, never reaching another word.
const LEAD_MS: f64 = 120.0;
const TAIL_MS: f64 = 300.0;
const MOST_NARRATION: usize = 6_000;
/// How long a turn may run.
pub static TURN_TIME: Mutex<Duration> = Mutex::new(Duration::from_secs(40 * 60));

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/writer/scripts/{id}/revise", post(revise_route))
        .route(
            "/api/writer/scripts/{id}/auto-edit",
            post(crate::writer_auto_edit::route),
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

const NOT_JSON: &str = "The request's body isn't JSON.";

fn answered(done: Result<Value, String>) -> Response {
    match done {
        Ok(value) => Json(value).into_response(),
        Err(error) => bad(error).into_response(),
    }
}

/// `POST /api/writer/scripts/{id}/build` (with the S7a GET of its status).
pub async fn build_route(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    bytes: Bytes,
) -> Response {
    let Some(given) = body_of(&bytes) else {
        return bad(NOT_JSON).into_response();
    };
    let note = given
        .get("note")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let kind = given.get("kind").and_then(Value::as_str).map(str::to_owned);
    answered(start_build(&app, &id, &note, kind.as_deref()))
}

async fn revise_route(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    bytes: Bytes,
) -> Response {
    let Some(given) = body_of(&bytes) else {
        return bad(NOT_JSON).into_response();
    };
    let request = given
        .get("request")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    answered(start_revise(&app, &id, &request))
}

fn script_of(app: &App, id: &str) -> Result<(PathBuf, PathBuf, Value), String> {
    let data = crate::writer::data_of(app);
    let script = app
        .writer
        .read_for(app, &data, id)
        .map_err(|error| error.message)?;
    let dir = store::script_dir(&data, id).map_err(|error| error.message)?;
    Ok((data, dir, script))
}

// ------------------------------------------------------------------------------------------------- the plan

fn word_index(words: &[Value], id: &str) -> Option<usize> {
    words
        .iter()
        .position(|word| store::text(word, "id") == id)
        .or_else(|| {
            id.strip_prefix('w')
                .and_then(|digits| digits.parse::<usize>().ok())
                .filter(|at| *at < words.len())
        })
}

fn ms(word: &Value, key: &str) -> f64 {
    word.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

/// A clip's bounds with room either side, never into the word before or after.
fn breathe(words: &[Value], first: usize, last: usize, duration: f64) -> (f64, f64) {
    let start = words.get(first).map_or(0.0, |word| ms(word, "startMs"));
    let end = words.get(last).map_or(0.0, |word| ms(word, "endMs"));
    let before = first
        .checked_sub(1)
        .and_then(|at| words.get(at))
        .map(|word| ms(word, "endMs"));
    let after = words.get(last + 1).map(|word| ms(word, "startMs"));
    let from = (start - LEAD_MS)
        .max(before.map_or(0.0, |before| before.min(start)))
        .max(0.0);
    let mut to = (end + TAIL_MS).min(after.map_or(f64::MAX, |after| after.max(end)));
    if duration > 0.0 {
        to = to.min(duration.max(end));
    }
    (from.round(), to.round())
}

fn notes_of(item: &Value) -> Vec<Value> {
    item.get("notes")
        .and_then(Value::as_array)
        .map(|notes| {
            notes
                .iter()
                .filter_map(|note| {
                    let text = note.get("text").and_then(Value::as_str)?.trim();
                    if text.is_empty() {
                        return None;
                    }
                    let mut kept = json!({"id": crate::transcribe::uuid(), "text": text});
                    if let (Some(on), Some(fields)) = (
                        note.get("on")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|on| !on.is_empty()),
                        kept.as_object_mut(),
                    ) {
                        fields.insert("anchor".to_owned(), json!({"quote": on}));
                    }
                    Some(kept)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn note_in_text(narration: &str) -> bool {
    regex::Regex::new(r"(?i)[\[(]\s*edit\s*:").is_ok_and(|re| re.is_match(narration))
}

/// A cut-in's narration as it will be read, or why it can't be.
fn narration_ok(narration: &str, taught: bool) -> Result<String, String> {
    let narration = narration.trim();
    if narration.is_empty() {
        return Err("Write every cut-in's narration in the plan.".to_owned());
    }
    if !taught && narration.contains('—') {
        return Err(
            "Narration never uses an em dash. Rewrite it before saving the plan.".to_owned(),
        );
    }
    if narration.chars().count() > MOST_NARRATION {
        return Err("A cut-in holds at most 6,000 characters.".to_owned());
    }
    if note_in_text(narration) {
        return Err("A note for the editor is written into this cut-in's narration. Put it in the item's notes (on: the words it's about, text: what to do there) and leave the narration as it will be read.".to_owned());
    }
    Ok(narration.to_owned())
}

/// One plan item as a script clip.
fn item_clip(script: &Value, item: &Value) -> Result<Value, String> {
    let words = list(script, "words");
    let taught = !store::text(script, "channel").is_empty();
    match item.get("kind").and_then(Value::as_str).unwrap_or_default() {
        "cut-in" => {
            let narration = narration_ok(
                item.get("narration")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                taught,
            )?;
            let mut clip = json!({"id": crate::transcribe::uuid(), "startMs": 0, "endMs": CUT_IN_MS, "kind": "cut-in", "narration": narration});
            let notes = notes_of(item);
            if let (false, Some(fields)) = (notes.is_empty(), clip.as_object_mut()) {
                fields.insert("notes".to_owned(), json!(notes));
            }
            Ok(clip)
        }
        "clip" => {
            let first_id = item
                .get("firstWordId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let last_id = item
                .get("lastWordId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let (Some(first), Some(last)) =
                (word_index(words, first_id), word_index(words, last_id))
            else {
                return Err(format!(
                    "Invalid clip range {first_id:?} to {last_id:?}. Use source word IDs in order."
                ));
            };
            if last < first {
                return Err(format!(
                    "Invalid clip range {first_id} to {last_id}. Use source word IDs in order."
                ));
            }
            let duration = script
                .get("durationMs")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let (start, end) = breathe(words, first, last, duration);
            let mut clip = json!({"id": crate::transcribe::uuid(), "startMs": start, "endMs": end});
            let notes = notes_of(item);
            if let (false, Some(fields)) = (notes.is_empty(), clip.as_object_mut()) {
                fields.insert("notes".to_owned(), json!(notes));
            }
            Ok(clip)
        }
        other => Err(format!("Unknown item kind {other:?}.")),
    }
}

/// A whole plan as the script's clips, or what to fix (each item's problem, by its number).
pub fn compile(script: &Value, items: &[Value]) -> Result<Vec<Value>, String> {
    let mut clips = Vec::new();
    let mut problems = Vec::new();
    for (index, item) in items.iter().enumerate() {
        match item_clip(script, item) {
            Ok(clip) => clips.push(clip),
            Err(error) => problems.push(format!("item {}: {error}", index + 1)),
        }
    }
    if !problems.is_empty() {
        return Err(problems.join("\n"));
    }
    if !clips.iter().any(|clip| !store::is_cut_in(clip)) {
        return Err(
            "The plan has no footage clips: a script is built from the footage.".to_owned(),
        );
    }
    Ok(clips)
}

fn clock(ms: f64) -> String {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let seconds = (ms / 1000.0).max(0.0).round() as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// The transcript as Claude reads it: one line per sentence, led by its time, speaker and first word's id.
pub fn transcript_lines(words: &[Value]) -> String {
    let mut lines = Vec::new();
    let mut line: Vec<String> = Vec::new();
    let mut head = String::new();
    for (index, word) in words.iter().enumerate() {
        let text = store::text(word, "text");
        if line.is_empty() {
            let speaker = word.get("speaker").and_then(Value::as_str).unwrap_or("");
            head = format!(
                "[{}] {speaker}{}{}",
                clock(ms(word, "startMs")),
                if speaker.is_empty() { "" } else { ": " },
                {
                    let id = store::text(word, "id");
                    if id.is_empty() {
                        format!("w{index}")
                    } else {
                        id.to_owned()
                    }
                }
            );
        }
        line.push(text.to_owned());
        let ends = text.ends_with(['.', '?', '!']) || line.len() >= 30;
        let speaker_changes = words
            .get(index + 1)
            .is_some_and(|next| next.get("speaker") != word.get("speaker"));
        if ends || speaker_changes || index + 1 == words.len() {
            lines.push(format!("{head} {}", line.join(" ")));
            line.clear();
        }
    }
    lines.join("\n")
}

// ------------------------------------------------------------------------------------------------- a turn

/// One turn of Claude Code on `server`'s tools at `token`: its last words and cost. Stopped with the job.
async fn turn(
    app: &Arc<App>,
    job: &Job,
    server: Server,
    token: &str,
    system: String,
    prompt: String,
    label: &str,
) -> Result<(String, f64), String> {
    let binary = crate::agent::binary(app)
        .await
        .ok_or(claude::NOT_INSTALLED)?;
    let cwd = app.store.home().join("writer").join("claude");
    let _ = std::fs::create_dir_all(&cwd);
    let choice = app.agent.choice();
    let mut options = claude::base(&binary, &cwd);
    options.model = Some(crate::agent::models::OPUS.id.to_owned());
    options.system_prompt = Some(system);
    options.persist_session = false;
    options.max_turns = Some(80);
    if claude::EFFORTS.contains(&choice.effort.as_str()) {
        options.effort = Some(choice.effort.clone());
    }
    options.tools = Some(Vec::new());
    options.allowed_tools = vec!["mcp__writer".to_owned()];
    options.permission_mode = Some("dontAsk".to_owned());
    options.mcp_servers.insert(
        "writer".to_owned(),
        json!({"type": "http", "url": format!("http://127.0.0.1:{}/mcp/{}/{token}", app.port(), server.path())}),
    );
    let message = claude::user_message(&prompt, &[]);
    let said = Arc::new(Mutex::new(String::new()));
    let heard = Arc::clone(&said);
    let id = job.id.clone();
    let locks = Arc::clone(app);
    let time = *TURN_TIME.lock();
    let ran = tokio::select! {
        ran = claude::run_turn(&options, &message, time, move |message| {
            locks.writer.locks.touch(&id);
            if message.get("type").and_then(Value::as_str) == Some("assistant") {
                for part in message.pointer("/message/content").and_then(Value::as_array).into_iter().flatten() {
                    if part.get("type").and_then(Value::as_str) == Some("text") {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            *heard.lock() = text.to_owned();
                        }
                    }
                }
            }
        }) => ran,
        () = async {
            while !job.is_stopped() {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        } => return Err(crate::writer::jobs::STOPPED.to_owned()),
    };
    if let Some(error) = ran.error {
        diag::warn(
            "writer",
            &format!("{label}: Claude stopped: {}", diag::gist(&error, 300)),
        );
        return Err(format!("Claude stopped: {}", diag::gist(&error, 300)));
    }
    let result = ran.result.unwrap_or(Value::Null);
    let cost = result
        .get("total_cost_usd")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let text = result
        .get("result")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|text| !text.trim().is_empty())
        .unwrap_or_else(|| said.lock().clone());
    Ok((text, cost))
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {"type": "object", "properties": properties, "required": required},
    })
}

fn item_schema() -> Value {
    json!({
        "type": "array",
        "items": {
            "type": "object",
            "properties": {
                "kind": {"type": "string", "enum": ["clip", "cut-in"]},
                "firstWordId": {"type": "string"},
                "lastWordId": {"type": "string"},
                "narration": {"type": "string"},
                "notes": {"type": "array", "items": {"type": "object", "properties": {"on": {"type": "string"}, "text": {"type": "string"}}, "required": ["text"]}},
            },
            "required": ["kind"],
        },
    })
}

// ------------------------------------------------------------------------------------------------- the build

/// The plan put together in a build.
#[derive(Default)]
struct Draft {
    items: Vec<Value>,
    report: Option<String>,
    clips: Option<Vec<Value>>,
}

struct BuildTools {
    script: Value,
    draft: Arc<Mutex<Draft>>,
}

impl BuildTools {
    fn listed(&self) -> String {
        let draft = self.draft.lock();
        if draft.items.is_empty() {
            return "The plan is empty.".to_owned();
        }
        draft
            .items
            .iter()
            .enumerate()
            .map(
                |(index, item)| match item.get("kind").and_then(Value::as_str) {
                    Some("cut-in") => format!(
                        "{}. cut-in: {}",
                        index + 1,
                        item.get("narration")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                    ),
                    _ => format!(
                        "{}. clip {} to {}",
                        index + 1,
                        item.get("firstWordId")
                            .and_then(Value::as_str)
                            .unwrap_or("?"),
                        item.get("lastWordId")
                            .and_then(Value::as_str)
                            .unwrap_or("?")
                    ),
                },
            )
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn run(&self, name: &str, args: &Value) -> Result<String, String> {
        match name {
            "add_items" => {
                let items = args
                    .get("items")
                    .and_then(Value::as_array)
                    .cloned()
                    .ok_or("items is required")?;
                for (index, item) in items.iter().enumerate() {
                    item_clip(&self.script, item)
                        .map_err(|error| format!("item {} wasn't added: {error}", index + 1))?;
                }
                let mut draft = self.draft.lock();
                let at = args
                    .get("at")
                    .and_then(Value::as_u64)
                    .and_then(|at| usize::try_from(at).ok())
                    .map_or(draft.items.len(), |at| {
                        at.saturating_sub(1).min(draft.items.len())
                    });
                let count = items.len();
                for (offset, item) in items.into_iter().enumerate() {
                    draft.items.insert(at + offset, item);
                }
                Ok(format!(
                    "Added {count} items; the plan has {}.",
                    draft.items.len()
                ))
            }
            "remove_items" => {
                let from = args
                    .get("from")
                    .and_then(Value::as_u64)
                    .and_then(|at| usize::try_from(at).ok())
                    .ok_or("from is required (the first item's number, from 1)")?;
                let count = args
                    .get("count")
                    .and_then(Value::as_u64)
                    .and_then(|count| usize::try_from(count).ok())
                    .unwrap_or(1);
                let mut draft = self.draft.lock();
                if from < 1 || from > draft.items.len() {
                    return Err(format!(
                        "There's no item {from} (the plan has {}).",
                        draft.items.len()
                    ));
                }
                let end = (from - 1 + count).min(draft.items.len());
                draft.items.drain(from - 1..end);
                Ok(format!("Removed; the plan has {}.", draft.items.len()))
            }
            "read_plan" => Ok(self.listed()),
            "finish" => {
                let items = self.draft.lock().items.clone();
                let clips = compile(&self.script, &items)?;
                let mut draft = self.draft.lock();
                draft.report = args
                    .get("report")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                draft.clips = Some(clips);
                Ok("The plan is kept. End your turn with the report.".to_owned())
            }
            other => Err(format!("unknown tool {other}")),
        }
    }
}

impl scoped::Session for BuildTools {
    fn tools(&self) -> Vec<Value> {
        vec![
            tool("add_items", "Adds items to the plan, in timeline order (at: the number the first takes, from 1; else at the end). A clip is {kind:\"clip\", firstWordId, lastWordId}: an inclusive range of the transcript's word ids. A cut-in is {kind:\"cut-in\", narration}. Notes for the video editor go in an item's notes as {on, text}.", json!({"items": item_schema(), "at": {"type": "integer"}}), &["items"]),
            tool("remove_items", "Removes count items (default 1) from item number from.", json!({"from": {"type": "integer"}, "count": {"type": "integer"}}), &["from"]),
            tool("read_plan", "The plan as it is, numbered.", json!({}), &[]),
            tool("finish", "Checks the whole plan and keeps it as the script. report: a few sentences for the producer.", json!({"report": {"type": "string"}}), &["report"]),
        ]
    }

    fn call(&self, name: &str, args: Value) -> ToolFuture {
        let done = self.run(name, &args);
        Box::pin(async move {
            match done {
                Ok(text) => ToolResult::text(text, false),
                Err(error) => ToolResult::text(error, true),
            }
        })
    }
}

const BUILD_SYSTEM: &str = "You write video scripts from footage for a YouTube channel's editors. The script is a plan: footage clips (inclusive ranges of the transcript's word ids, in the order they play) and cut-ins (a narrator's paragraph between clips, read aloud as written). Tell the story in the footage's own words where they carry it, and narrate only what the footage can't: who, where, when, what happened between clips. Never invent facts; say in the report what you couldn't find. Narration never holds notes for the editor (put them in the item's notes). Build the plan with add_items (and remove_items, read_plan to check it), then call finish with a short report for the producer. Never show word ids or milliseconds in the report: give moments as [m:ss].";

/// Starts a build of script `id` (the note: what the person asked for).
pub fn start_build(
    app: &Arc<App>,
    id: &str,
    note: &str,
    kind: Option<&str>,
) -> Result<Value, String> {
    let (data, dir, script) = script_of(app, id)?;
    if store::text(&script, "status") != "ready" {
        return Err(
            "The script's footage isn't ready yet: build it once it's imported.".to_owned(),
        );
    }
    if list(&script, "words").is_empty() {
        return Err("The footage has no words to build from.".to_owned());
    }
    let title = store::text(&script, "title").to_owned();
    let work = Work {
        kind: "build",
        what: "writing the script".to_owned(),
    };
    let (app_run, note, kind, id_run) = (
        Arc::clone(app),
        note.to_owned(),
        kind.map(str::to_owned),
        id.to_owned(),
    );
    if !note.trim().is_empty() {
        chat::add(&dir, chat::turn("user", &note, None, false, &[]));
    }
    app.writer
        .jobs
        .start(&data, id, &title, work, move |job| async move {
            build(&app_run, job, &id_run, &dir, &note, kind.as_deref()).await
        })
}

async fn build(
    app: &Arc<App>,
    job: Job,
    id: &str,
    dir: &Path,
    note: &str,
    kind: Option<&str>,
) -> Result<(String, f64), String> {
    let script = store::read(dir).map_err(|error| error.message)?;
    let draft = Arc::new(Mutex::new(Draft::default()));
    let token = crate::ideas::types::hex_token(16);
    app.mcp.scoped.open(
        Server::Writer,
        &token,
        Arc::new(BuildTools {
            script: script.clone(),
            draft: Arc::clone(&draft),
        }),
    );
    job.stage("Reading the footage");
    let words = list(&script, "words");
    let mut prompt = format!(
        "Script: {}\nKind of video: {}\n\nFull transcript (one line per sentence: its time, speaker and first word's id; a sentence ends on the word before the next id):\n{}",
        store::text(&script, "title"),
        kind.unwrap_or_else(|| store::text(&script, "kind")),
        transcript_lines(words)
    );
    if !note.trim().is_empty() {
        prompt.push_str(&format!("\n\nThe producer asks: {}", note.trim()));
    }
    job.stage("Writing the script");
    let ran = turn(
        app,
        &job,
        Server::Writer,
        &token,
        BUILD_SYSTEM.to_owned(),
        prompt,
        &format!("Writer {id} build"),
    )
    .await;
    app.mcp.scoped.close(Server::Writer, &token);
    let (said, cost) = match ran {
        Ok(done) => done,
        Err(error) => {
            chat::add(dir, chat::turn("assistant", &error, None, true, &[]));
            return Err(error);
        }
    };
    let (clips, report) = {
        let kept = draft.lock();
        (kept.clips.clone(), kept.report.clone())
    };
    let Some(clips) = clips else {
        let error =
            "Claude ended without keeping a plan (finish was never called): nothing was changed."
                .to_owned();
        chat::add(dir, chat::turn("assistant", &error, Some(cost), true, &[]));
        return Err(error);
    };
    job.check()?;
    job.stage("Saving");
    let before = store::read(dir).map_err(|error| error.message)?;
    let after = app
        .writer
        .update(
            dir,
            |script| {
                let fields = store::object(script);
                fields.insert("clips".to_owned(), json!(clips));
                fields.insert("builtAt".to_owned(), json!(crate::files::now_ms()));
                fields.remove("runFailed");
            },
            false,
        )
        .map_err(|error| error.message)?;
    versions::keep(dir, versions::Author::Claude, &before, &after);
    let report = report
        .filter(|report| !report.trim().is_empty())
        .unwrap_or(said);
    chat::add(
        dir,
        chat::turn("assistant", &report, Some(cost), false, &[]),
    );
    Ok((report, cost))
}

// ------------------------------------------------------------------------------------------------- a revision

struct TurnTools {
    app: Weak<App>,
    script: Arc<Mutex<Value>>,
    changed: Arc<Mutex<usize>>,
}

/// A script's list `key` (its clips, its words), empty when it has none.
fn list<'a>(script: &'a Value, key: &str) -> &'a [Value] {
    script
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn position_after(clips: &[Value], after: Option<&str>) -> Result<usize, String> {
    match after {
        None | Some("") => Ok(clips.len()),
        Some("start") => Ok(0),
        Some(id) => clips
            .iter()
            .position(|clip| store::text(clip, "id") == id)
            .map(|at| at + 1)
            .ok_or_else(|| format!("no clip {id}")),
    }
}

impl TurnTools {
    fn read_script(&self) -> String {
        let script = self.script.lock();
        let words = list(&script, "words");
        let clips = list(&script, "clips");
        let said = |clip: &Value| -> String {
            let (from, to) = (ms(clip, "startMs"), ms(clip, "endMs"));
            words
                .iter()
                .filter(|word| ms(word, "startMs") >= from - 1.0 && ms(word, "endMs") <= to + 1.0)
                .map(|word| store::text(word, "text"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut out = vec![format!(
            "{} ({} clips)",
            store::text(&script, "title"),
            clips.len()
        )];
        for (index, clip) in clips.iter().enumerate() {
            if store::is_cut_in(clip) {
                out.push(format!(
                    "{}. cut-in {}: {}",
                    index + 1,
                    store::text(clip, "id"),
                    store::text(clip, "narration")
                ));
            } else {
                out.push(format!(
                    "{}. clip {} [{}–{}]: {}",
                    index + 1,
                    store::text(clip, "id"),
                    clock(ms(clip, "startMs")),
                    clock(ms(clip, "endMs")),
                    said(clip)
                ));
            }
        }
        out.push(String::new());
        out.push("Transcript:".to_owned());
        out.push(transcript_lines(words));
        out.join("\n")
    }

    fn edit(&self, name: &str, args: &Value) -> Result<String, String> {
        let mut script = self.script.lock();
        let taught = !store::text(&script, "channel").is_empty();
        let words = list(&script, "words").to_vec();
        let duration = script
            .get("durationMs")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let mut clips: Vec<Value> = list(&script, "clips").to_vec();
        let done = match name {
            "set_narration" => {
                let id = args
                    .get("clip_id")
                    .and_then(Value::as_str)
                    .ok_or("clip_id is required")?;
                let narration = narration_ok(
                    args.get("narration")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                    taught,
                )?;
                let clip = clips
                    .iter_mut()
                    .find(|clip| store::text(clip, "id") == id && store::is_cut_in(clip))
                    .ok_or_else(|| format!("no cut-in {id}"))?;
                store::object(clip).insert("narration".to_owned(), json!(narration));
                format!("Cut-in {id} rewritten.")
            }
            "remove_clips" => {
                let ids: Vec<String> =
                    serde_json::from_value(args.get("clip_ids").cloned().unwrap_or(Value::Null))
                        .map_err(|_| "clip_ids is a list of clip ids".to_owned())?;
                let before = clips.len();
                clips.retain(|clip| !ids.iter().any(|id| id == store::text(clip, "id")));
                format!("Removed {} clips.", before - clips.len())
            }
            "add_cut_in" => {
                let narration = narration_ok(
                    args.get("narration")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                    taught,
                )?;
                let at = position_after(&clips, args.get("after_clip_id").and_then(Value::as_str))?;
                let id = crate::transcribe::uuid();
                clips.insert(at, json!({"id": id, "startMs": 0, "endMs": CUT_IN_MS, "kind": "cut-in", "narration": narration}));
                format!("Added cut-in {id}.")
            }
            "add_clip" => {
                let first = args
                    .get("first_word_id")
                    .and_then(Value::as_str)
                    .and_then(|id| word_index(&words, id));
                let last = args
                    .get("last_word_id")
                    .and_then(Value::as_str)
                    .and_then(|id| word_index(&words, id));
                let (Some(first), Some(last)) = (first, last) else {
                    return Err(
                        "first_word_id and last_word_id must be the transcript's word ids"
                            .to_owned(),
                    );
                };
                if last < first {
                    return Err("The clip's last word comes before its first.".to_owned());
                }
                let at = position_after(&clips, args.get("after_clip_id").and_then(Value::as_str))?;
                let (start, end) = breathe(&words, first, last, duration);
                let id = crate::transcribe::uuid();
                clips.insert(at, json!({"id": id, "startMs": start, "endMs": end}));
                format!("Added clip {id}.")
            }
            other => return Err(format!("unknown tool {other}")),
        };
        store::object(&mut script).insert("clips".to_owned(), json!(clips));
        *self.changed.lock() += 1;
        Ok(done)
    }
}

impl scoped::Session for TurnTools {
    fn tools(&self) -> Vec<Value> {
        vec![
            tool("read_script", "The script as it is now (its clips numbered, each cut-in's narration, each clip's words) and the whole transcript with word ids.", json!({}), &[]),
            tool("set_narration", "Rewrites a cut-in's narration (as it will be read aloud).", json!({"clip_id": {"type": "string"}, "narration": {"type": "string"}}), &["clip_id", "narration"]),
            tool("remove_clips", "Removes clips or cut-ins by id.", json!({"clip_ids": {"type": "array", "items": {"type": "string"}}}), &["clip_ids"]),
            tool("add_cut_in", "Adds a cut-in after clip after_clip_id (\"start\": first; none: last).", json!({"after_clip_id": {"type": "string"}, "narration": {"type": "string"}}), &["narration"]),
            tool("add_clip", "Adds a footage clip (an inclusive range of the transcript's word ids) after clip after_clip_id (\"start\": first; none: last).", json!({"after_clip_id": {"type": "string"}, "first_word_id": {"type": "string"}, "last_word_id": {"type": "string"}}), &["first_word_id", "last_word_id"]),
            tool("search_web", "Searches the web (for the case's facts).", json!({"query": {"type": "string"}}), &["query"]),
            tool("read_page", "Reads a web page's words.", json!({"url": {"type": "string"}}), &["url"]),
        ]
    }

    fn call(&self, name: &str, args: Value) -> ToolFuture {
        let name = name.to_owned();
        let alive = self.app.upgrade().is_some();
        let local = match name.as_str() {
            "read_script" => Some(Ok(self.read_script())),
            "set_narration" | "remove_clips" | "add_cut_in" | "add_clip" => {
                Some(self.edit(&name, &args))
            }
            _ => None,
        };
        Box::pin(async move {
            if !alive {
                return ToolResult::text(Server::WriterTurn.ended(), true);
            }
            let done = match local {
                Some(done) => done,
                None => match name.as_str() {
                    "search_web" => {
                        let query = args
                            .get("query")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        crate::research_web::search_web(query).await.map(|found| {
                            if found.is_empty() {
                                "nothing found".to_owned()
                            } else {
                                found
                                    .iter()
                                    .enumerate()
                                    .map(|(index, hit)| {
                                        format!(
                                            "{}. {}\n   {}\n   {}",
                                            index + 1,
                                            hit.title,
                                            hit.url,
                                            hit.snippet
                                        )
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            }
                        })
                    }
                    "read_page" => {
                        let url = args.get("url").and_then(Value::as_str).unwrap_or_default();
                        crate::research_web::read_page(url, 12_000).await
                    }
                    other => Err(format!("unknown tool {other}")),
                },
            };
            match done {
                Ok(text) => ToolResult::text(text, false),
                Err(error) => ToolResult::text(error, true),
            }
        })
    }
}

const REVISE_SYSTEM: &str = "You change a video script as its producer asks. Read it first (read_script), make exactly the change asked with the tools (set_narration, add_cut_in, add_clip, remove_clips), checking facts on the web when the change needs them (search_web, read_page). Narration is read aloud as written: no notes for the editor in it. Leave everything not asked about as it is. End with one or two sentences saying what you changed.";

/// Starts a revision of script `id` as `request` asks.
pub fn start_revise(app: &Arc<App>, id: &str, request: &str) -> Result<Value, String> {
    if request.is_empty() {
        return Err("Say what to change.".to_owned());
    }
    if request.chars().count() > 8_000 {
        return Err("Keep the request under 8,000 characters.".to_owned());
    }
    let (data, dir, script) = script_of(app, id)?;
    if !store::written(&script) {
        return Err(if store::run_failed(&dir).is_some() {
            "This script's build failed, so it isn't written yet. Build it again first."
        } else {
            "This script isn't written yet. Build it first."
        }
        .to_owned());
    }
    let title = store::text(&script, "title").to_owned();
    chat::add(&dir, chat::turn("user", request, None, false, &[]));
    let (app_run, request, id_run) = (Arc::clone(app), request.to_owned(), id.to_owned());
    app.writer.jobs.start(
        &data,
        id,
        &title,
        Work {
            kind: "revise",
            what: "changing the script".to_owned(),
        },
        move |job| async move { revise(&app_run, job, &id_run, &dir, &request).await },
    )
}

async fn revise(
    app: &Arc<App>,
    job: Job,
    id: &str,
    dir: &Path,
    request: &str,
) -> Result<(String, f64), String> {
    let before = store::read(dir).map_err(|error| error.message)?;
    let working = Arc::new(Mutex::new(before.clone()));
    let changed = Arc::new(Mutex::new(0));
    let token = crate::ideas::types::hex_token(16);
    app.mcp.scoped.open(
        Server::WriterTurn,
        &token,
        Arc::new(TurnTools {
            app: Arc::downgrade(app),
            script: Arc::clone(&working),
            changed: Arc::clone(&changed),
        }),
    );
    let prompt = format!("The producer asks: {request}");
    let ran = turn(
        app,
        &job,
        Server::WriterTurn,
        &token,
        REVISE_SYSTEM.to_owned(),
        prompt,
        &format!("Writer {id} revision"),
    )
    .await;
    app.mcp.scoped.close(Server::WriterTurn, &token);
    let (said, cost) = match ran {
        Ok(done) => done,
        Err(error) => {
            chat::add(dir, chat::turn("assistant", &error, None, true, &[]));
            return Err(error);
        }
    };
    job.check()?;
    if *changed.lock() > 0 {
        job.stage("Saving");
        let clips = working
            .lock()
            .get("clips")
            .cloned()
            .unwrap_or_else(|| json!([]));
        let after = app
            .writer
            .update(
                dir,
                |script| {
                    store::object(script).insert("clips".to_owned(), clips);
                },
                false,
            )
            .map_err(|error| error.message)?;
        versions::keep(dir, versions::Author::Claude, &before, &after);
    }
    let said = if said.trim().is_empty() {
        "Done.".to_owned()
    } else {
        said
    };
    chat::add(dir, chat::turn("assistant", &said, Some(cost), false, &[]));
    Ok((said, cost))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn script() -> Value {
        json!({
            "id": "s1", "title": "T", "durationMs": 10_000,
            "words": [
                {"id": "w00000", "text": "Hello.", "startMs": 1000, "endMs": 1400, "speaker": "A"},
                {"id": "w00001", "text": "Officers", "startMs": 2000, "endMs": 2400, "speaker": "B"},
                {"id": "w00002", "text": "arrived.", "startMs": 2450, "endMs": 2900, "speaker": "B"},
            ],
        })
    }

    #[test]
    fn a_plan_becomes_clips_with_room_around_their_words() {
        let clips = compile(&script(), &[
            json!({"kind": "cut-in", "narration": "It began at night.", "notes": [{"on": "night", "text": "a map"}]}),
            json!({"kind": "clip", "firstWordId": "w00001", "lastWordId": "w00002"}),
        ])
        .unwrap();
        assert_eq!(clips.len(), 2);
        assert_eq!(clips[0]["kind"], "cut-in");
        assert_eq!(clips[0]["notes"][0]["anchor"]["quote"], "night");
        assert_eq!(
            (clips[1]["startMs"].as_f64(), clips[1]["endMs"].as_f64()),
            (Some(1880.0), Some(3200.0))
        );
        let wrong = compile(
            &script(),
            &[json!({"kind": "cut-in", "narration": "Then — [Edit: map] here."})],
        )
        .unwrap_err();
        assert!(wrong.contains("em dash"), "{wrong}");
        assert!(compile(
            &script(),
            &[json!({"kind": "cut-in", "narration": "Only words."})]
        )
        .is_err());
        assert!(transcript_lines(list(&script(), "words")).starts_with("[0:01] A: w00000 Hello."));
    }
}
