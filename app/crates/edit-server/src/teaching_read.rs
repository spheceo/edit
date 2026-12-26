//! What a channel has been taught, and what a project's agent was told, read without opening anything
//! (teaching_read.ts, #42: checking that everything told to the agents on a project was taught took a headless agent
//! ~25 tool calls, and opening the project to read its chat started renders and kept its lock, #43). The server's side
//! of `edit chat`, `edit lessons` and `edit lessons check`:
//!
//!   GET  /api/host/projects/{id}/chat?since=&view=talk|user|teaching|entries
//!                                              {project, from, saved_ms, messages | calls | entries}: its chat as kept
//!   GET  /api/host/lessons/{channel}?project=  {channel, group, lessons, effects, draft}: what its lanes are taught
//!   POST /api/host/projects/{id}/lessons/check {since?} → {project, channel, from, findings}: the person's words in its
//!                                              chat, its review notes and the changes made outside the chat, against
//!                                              its channel's edit lessons (one model call), with the deterministic
//!                                              missing-effect check
//!   POST /api/host/lessons/{channel}/check     the deterministic check alone: lessons naming effects or sounds the
//!                                              channel's library can't use (#174)
//!   POST /api/host/lessons/{channel}           {text, name?, reason?, note?, for?} → {channel, name, said}: one lesson
//!                                              kept in the channel's edit lane (`edit lessons add`, #188)
//!
//! A chat is read, never loaded into the agent: the one the agent holds here when its turn runs, else the newer of
//! its file beside the project and the cloud's copy (chat_sync.rs mirrors every save); a project neither here nor in
//! the cloud is said to be on the machine that edits it. Nothing here opens a project, takes its lock or starts work.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

use axum::extract::{Path, RawQuery, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use edit_core::{ClipContent, Project};
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::agent_library::{self as library, Item};
use crate::files::now_ms;
use crate::http::error::{bad, failed, not_found, ApiError, ApiResult};
use crate::http::host::query_param;
use crate::routes::short_id;
use crate::teaching::{read_draft, Draft, TEACHING_TOOLS};
use crate::{diag, App};

/// The most of each part the check hands the model: each message, the chat, each lesson.
const MESSAGE_MOST: usize = 2_000;
const CHAT_MOST: usize = 40_000;
const LESSON_MOST: usize = 12_000;
/// The most review notes and outside changes the check hands the model (the newest).
const NOTES_MOST: usize = 120;
const OUTSIDE_MOST: usize = 150;
/// The lanes, the edit's last (as the library orders them).
const LANES: [&str; 4] = ["ideas", "thumbnails", "script", "edit"];

const SYSTEM: &str = "You check whether what a person told a video team's AI editor in one project has been kept as its channel's teaching (the lessons every video of the channel is edited by). You get the person's messages from the project's chat, oldest first (with the agent's question just before, when they answered one), what the agent kept, changed, drafted or refused from the chat, the channel's edit lessons as they are now (memories always in mind; parts read when needed), its effects and sounds (put-away ones marked), its pending teaching draft with what was asked, and (when on disk) THE PROJECT AS IT ENDED (what is actually on the edit's timeline now). You also get the project's REVIEW NOTES (a reviewer's on its review link, or the team's own left in Edit), each with what was done for it, and the CHANGES MADE OUTSIDE THE CHAT by other agents (a shell's edit tool calls, an MCP client): a note is the person's instruction as a message is, and those changes show how a note was carried out. A note asking for a default (\"make it a default\", \"always\", \"everywhere\", \"for all future projects\") holds beyond this video; a note about this video only does not. A note done outside the chat and never kept as a lesson is missing like any other. List each instruction that holds beyond this one video: said to always, never, from now on, for every video, to remember or teach; said yes to when the agent asked; or a taste the agent asked about and is still waiting on. Never a fix for this video only (this clip, this name, this moment), and never a question or a thank-you. Several messages saying one thing are one instruction. Before calling something clashes, check THE PROJECT AS IT ENDED: if the finished edit uses both looks in different parts (for example, boxed captions in the intro and a different subtitle look after the intro), they apply to different parts and are NOT a clash. For each, a status: taught (a lesson says it: name that lesson); missing (nothing taught says it, and it isn't waiting on the person); clashes (a lesson says otherwise, or a lesson still names an effect the person moved away from, or one that's put away or not in the library: name the lesson and quote its line exactly as written); awaiting (the agent asked about it, or it's in the draft, and the person hasn't said yes or no). Then check the lessons themselves against the person's words each was kept from: those words are a hard scope limit. broader (the lesson as it is now covers more moments, footage, text, sections, cases, channels, or the whole video than its quoted words permit; if they said the case intros, a lesson about the cases generally or all in-case subtitles is broader); overriding (the lesson now rewrites, contradicts or widens what an earlier version of it or another lesson said, while its own quoted words do not explicitly permit that wider replacement; several lessons changed from one quoted note are suspect unless that note plainly applies to each). Explicit breadth in the quote (all, every, always, throughout, the whole video) is never broader, and a lesson faithful to it is not flagged. A quoted settled answer that plainly confirms the exact wider wording is permission for it. Where those words are not recorded, never flag broader or overriding for their absence. For broader and overriding, instruction is the person's quoted words the lesson was kept from, lesson is the lesson now, line is the over-wide or overriding line in the lesson now, quoted exactly as written. instruction: the person's words (a message's, a note's, or the quoted reason), short; said: its date as the chat, the note or the version gives it; lesson and line: \"\" when none; why: a few words.";

const STATUSES: [&str; 6] = [
    "taught",
    "missing",
    "clashes",
    "awaiting",
    "broader",
    "overriding",
];

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "findings": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "status": { "type": "string", "enum": STATUSES },
                        "instruction": { "type": "string" },
                        "said": { "type": "string" },
                        "lesson": { "type": "string" },
                        "line": { "type": "string" },
                        "why": { "type": "string" },
                    },
                    "required": ["status", "instruction", "said", "lesson", "line", "why"],
                },
            },
        },
        "required": ["findings"],
    })
}

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/host/projects/{id}/chat", get(chat_route))
        .route(
            "/api/host/lessons/{channel}",
            get(lessons_route).post(add_lesson_route),
        )
        .route(
            "/api/host/lessons/{channel}/check",
            post(channel_check_route),
        )
        .route(
            "/api/host/projects/{id}/lessons/check",
            post(project_check_route),
        )
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn at_of(value: &Value) -> u64 {
    value
        .get("at")
        .and_then(Value::as_f64)
        .map_or(0, |at| at.max(0.0) as u64)
}

/// Text cut to `most` characters, saying how many more there were.
fn cut(text: &str, most: usize) -> String {
    let count = text.chars().count();
    if count <= most {
        return text.to_owned();
    }
    format!(
        "{}… ({} more characters)",
        text.chars().take(most).collect::<String>(),
        count - most
    )
}

/// "2026-12-15 10:04" (UTC), as the chat dates a message.
pub(crate) fn day(ms: u64) -> String {
    crate::diag::stamp(ms)
        .chars()
        .take(16)
        .collect::<String>()
        .replace('T', " ")
}

/// A tool's own name, whatever server prefix Claude gave it (`mcp__edit__remember`).
fn bare(tool: &str) -> &str {
    tool.rsplit("__").next().unwrap_or(tool)
}

// ------------------------------------------------------------------------------------------------ the conversation

/// A chat's entries from its kept text (`{entries: […], savedAt}`), each as kept; what isn't an entry left out.
pub fn entries_of(text: &str) -> Result<Vec<Value>, String> {
    let kept: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    Ok(kept
        .get("entries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|one| {
            one.get("id").is_some_and(Value::is_string)
                && one.get("kind").is_some_and(Value::is_string)
        })
        .map(|one| {
            let mut entry = Map::new();
            entry.insert("id".to_owned(), one["id"].clone());
            entry.insert("kind".to_owned(), one["kind"].clone());
            entry.insert("text".to_owned(), json!(text_of_entry(one)));
            entry.insert(
                "at".to_owned(),
                json!(one.get("at").and_then(Value::as_f64).unwrap_or(0.0)),
            );
            for key in ["tool", "status", "detail", "result", "by"] {
                if let Some(value) = one.get(key).filter(|value| value.is_string()) {
                    entry.insert(key.to_owned(), value.clone());
                }
            }
            Value::Object(entry)
        })
        .collect())
}

fn text_of_entry(entry: &Value) -> &str {
    text(entry, "text").unwrap_or("")
}

/// Whether a person's message is Edit's own (a background event's turn, an automatic line).
fn edits(entry: &Value) -> bool {
    text(entry, "by") == Some("edit") || text_of_entry(entry).starts_with("(Edit, automatically)")
}

/// The conversation's messages since `since`, oldest first: the person's alone with `user`.
pub fn messages(entries: &[Value], user: bool, since: u64) -> Vec<Value> {
    entries
        .iter()
        .filter(|one| at_of(one) >= since && !text_of_entry(one).trim().is_empty())
        .filter_map(|one| {
            let said = text_of_entry(one).trim();
            match text(one, "kind") {
                Some("user") => {
                    let who = if edits(one) { "edit" } else { "person" };
                    (!user || who == "person")
                        .then(|| json!({ "at": at_of(one), "who": who, "text": said }))
                }
                Some("assistant") if !user => {
                    Some(json!({ "at": at_of(one), "who": "agent", "text": said }))
                }
                _ => None,
            }
        })
        .collect()
}

/// The conversation since `since`: every message, each with how many tool calls the agent made before it.
pub fn talk(entries: &[Value], since: u64) -> Vec<Value> {
    let mut out = Vec::new();
    let mut tools = 0;
    for one in entries.iter().filter(|one| at_of(one) >= since) {
        let kind = text(one, "kind").unwrap_or("");
        if kind == "tool" {
            tools += 1;
        } else if (kind == "user" || kind == "assistant") && !text_of_entry(one).trim().is_empty() {
            let who = if kind == "assistant" {
                "agent"
            } else if edits(one) {
                "edit"
            } else {
                "person"
            };
            out.push(json!({ "at": at_of(one), "who": who, "text": text_of_entry(one).trim(), "tools": tools }));
            tools = 0;
        }
    }
    out
}

fn words(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// An argument as given, else `otherwise` (an agent's arguments may be anything).
fn arg(value: Option<&Value>, otherwise: &str) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        None | Some(Value::Null) => otherwise.to_owned(),
        Some(other) => other.to_string(),
    }
}

fn names(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|one| match one {
            Value::String(name) => Some(name.clone()),
            other => text(other, "name").map(str::to_owned),
        })
        .collect()
}

/// A teaching call's name, what it did and the person's words, from its arguments.
pub fn described(tool: &str, args: &Value) -> (String, String, Option<String>) {
    let quote = |given: Vec<Option<&Value>>| {
        let parts: Vec<String> = given.into_iter().filter_map(words).collect();
        (!parts.is_empty()).then(|| parts.join(" | "))
    };
    let scope = if text(args, "for") == Some("channel") {
        " (this channel only)"
    } else {
        ""
    };
    match tool {
        "remember" | "forget" => {
            let change = args.get("change").and_then(Value::as_array);
            let what = if tool == "forget" {
                "forgotten".to_owned()
            } else if let Some(change) = change.filter(|change| !change.is_empty()) {
                format!(
                    "changed {} line{}: {}",
                    change.len(),
                    if change.len() == 1 { "" } else { "s" },
                    change
                        .iter()
                        .map(|one| format!(
                            "\"{}\" → \"{}\"",
                            arg(one.get("old"), ""),
                            arg(one.get("new"), "")
                        ))
                        .collect::<Vec<_>>()
                        .join("; ")
                )
            } else {
                words(args.get("text")).unwrap_or_default()
            };
            let settled = args
                .get("settled")
                .filter(|one| !one.is_null())
                .map(|one| json!(format!("settled: {}", arg(Some(one), ""))));
            (
                arg(args.get("skill").or_else(|| args.get("name")), ""),
                format!("{what}{scope}"),
                quote(vec![args.get("reason"), settled.as_ref()]),
            )
        }
        "save_to_library" => {
            let kept_as = words(args.get("as"));
            let name = arg(args.get("name"), "");
            let renamed = match &kept_as {
                Some(kept) if *kept != name => format!(" kept as {kept}"),
                _ => String::new(),
            };
            (
                kept_as.clone().unwrap_or_else(|| name.clone()),
                format!(
                    "{} {name}{renamed}: {}{scope}",
                    arg(args.get("kind"), "effect"),
                    words(args.get("note")).unwrap_or_default()
                ),
                quote(vec![args.get("reason")]),
            )
        }
        "archive_in_library" => (
            arg(args.get("name"), ""),
            format!(
                "{} {}",
                arg(args.get("kind"), ""),
                if args.get("archived") == Some(&Value::Bool(false)) {
                    "brought back"
                } else {
                    "put away"
                }
            ),
            None,
        ),
        "draft_teaching" => {
            let lessons = args
                .get("lessons")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let pieces = args
                .get("effects")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut parts: Vec<String> = lessons
                .iter()
                .map(|one| {
                    format!(
                        "drafted lesson {} [{}]: {}",
                        arg(one.get("name"), ""),
                        arg(one.get("lane"), "edit"),
                        words(one.get("text")).unwrap_or_default()
                    )
                })
                .collect();
            parts.extend(pieces.iter().map(|one| {
                format!(
                    "drafted {} {}: {}",
                    arg(one.get("kind"), "effect"),
                    arg(one.get("name"), ""),
                    words(one.get("note")).unwrap_or_default()
                )
            }));
            let asked = names(args.get("asked"));
            if !asked.is_empty() {
                parts.push(format!("asked about {}", asked.join(", ")));
            }
            let dropped = names(args.get("drop"));
            if !dropped.is_empty() {
                parts.push(format!("dropped {}", dropped.join(", ")));
            }
            let mut all: Vec<String> = Vec::new();
            for name in [
                names(args.get("lessons")),
                names(args.get("effects")),
                asked,
                dropped,
            ]
            .concat()
            {
                if !all.contains(&name) {
                    all.push(name);
                }
            }
            let said: Vec<Option<&Value>> = lessons
                .iter()
                .chain(pieces.iter())
                .map(|one| one.get("said"))
                .collect();
            (all.join(", "), parts.join("; "), quote(said))
        }
        "teach_drafted" => {
            let mut named = names(args.get("names"));
            let repeats = args
                .get("repeats")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|one| text(one, "name"));
            named.extend(repeats.map(str::to_owned));
            if named.is_empty() {
                (
                    "the whole draft".to_owned(),
                    "taught the whole draft".to_owned(),
                    None,
                )
            } else {
                (
                    named.join(", "),
                    format!("taught {} from the draft", named.join(", ")),
                    None,
                )
            }
        }
        _ => (String::new(), String::new(), None),
    }
}

/// A batch's answer, line `[n] tool: …` for its call `n` (1-based), up to the next call's line.
fn batch_line(result: &str, n: usize) -> Option<String> {
    static CALL: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^\[\d+\] ").ok());
    static HEAD: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^\[\d+\] [^:]*: ").ok());
    let lines: Vec<&str> = result.split('\n').collect();
    let start = lines
        .iter()
        .position(|line| line.starts_with(&format!("[{n}] ")))?;
    let end = lines
        .iter()
        .enumerate()
        .skip(start + 1)
        .find(|(_, line)| CALL.as_ref().is_some_and(|call| call.is_match(line)))
        .map_or(lines.len(), |(at, _)| at);
    let joined = lines.get(start..end)?.join("\n");
    let stripped = HEAD.as_ref().map_or(joined.clone(), |head| {
        head.replace(&joined, "").into_owned()
    });
    Some(stripped.trim().to_owned())
}

/// Every call that kept, changed, drafted or put away teaching since `since`, oldest first: those in `batch` calls too.
pub fn teaching_calls(entries: &[Value], since: u64) -> Vec<Value> {
    let parsed = |detail: Option<&str>| -> Value {
        detail
            .and_then(|detail| serde_json::from_str::<Value>(detail).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}))
    };
    let mut out = Vec::new();
    for one in entries {
        if text(one, "kind") != Some("tool") || at_of(one) < since {
            continue;
        }
        let tool = bare(text(one, "tool").unwrap_or(""));
        let status = text(one, "status").unwrap_or("done");
        let result = text(one, "result");
        let call =
            |tool: &str, status: &str, args: Value, result: Option<String>, in_batch: bool| {
                let (name, what, quote) = described(tool, &args);
                json!({
                    "entry": one.get("id"),
                    "at": at_of(one),
                    "tool": tool,
                    "status": status,
                    "name": name,
                    "what": what,
                    "quote": quote,
                    "result": result,
                    "in_batch": in_batch,
                    "args": args,
                })
            };
        if TEACHING_TOOLS.contains(&tool) {
            let failed_text = (status == "failed").then(|| text_of_entry(one).to_owned());
            out.push(call(
                tool,
                status,
                parsed(text(one, "detail")),
                result.map(str::to_owned).or(failed_text),
                false,
            ));
            continue;
        }
        if tool != "batch" {
            continue;
        }
        let calls = parsed(text(one, "detail"))
            .get("calls")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for (at, inner) in calls.iter().enumerate() {
            let name = bare(text(inner, "tool").unwrap_or(""));
            if !TEACHING_TOOLS.contains(&name) {
                continue;
            }
            let args = inner
                .get("args")
                .filter(|args| args.is_object())
                .cloned()
                .unwrap_or_else(|| json!({}));
            let said = result.and_then(|result| batch_line(result, at + 1));
            let own = match &said {
                None => status.to_owned(),
                Some(said) if said.starts_with("FAILED") => "failed".to_owned(),
                Some(_) => "done".to_owned(),
            };
            let result =
                said.or_else(|| (status == "failed").then(|| text_of_entry(one).to_owned()));
            out.push(call(name, &own, args, result, true));
        }
    }
    out
}

// ------------------------------------------------------------------------------------------------ where the chat is

/// The project as the host lists it (here or in the cloud), never opened: `{id, short, name, channel, here, locked_by}`.
async fn project_row(app: &Arc<App>, id: &str) -> ApiResult<Value> {
    if let Some(live) = app.store.get(id) {
        return Ok(json!({
            "id": id,
            "short": short_id(id),
            "name": live.project.name,
            "channel": live.project.channel,
            "here": true,
            "locked_by": null,
        }));
    }
    if app.cloud_projects.on() {
        let listed = crate::cloud_projects::list(app).await;
        if let Some(row) = listed
            .get("projects")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|row| text(row, "id") == Some(id))
        {
            let channel = row
                .get("summary")
                .and_then(|summary| summary.get("channel"))
                .filter(|channel| channel.is_string())
                .cloned()
                .unwrap_or(Value::Null);
            return Ok(json!({
                "id": id,
                "short": short_id(id),
                "name": row.get("name").filter(|name| name.is_string()).cloned().unwrap_or_else(|| json!(id)),
                "channel": channel,
                "here": false,
                "locked_by": row.get("holder").cloned().unwrap_or(Value::Null),
            }));
        }
    }
    Err(not_found("no such project"))
}

/// A small file of the cloud's as text: `None` when it isn't there. Fetched into this Edit's cache, then let go.
pub(crate) async fn cloud_text(app: &App, key: &str) -> Result<Option<String>, String> {
    let dir = app.store.cache_dir().join("reads");
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let safe: String = key
        .chars()
        .map(|char| {
            if char.is_ascii_alphanumeric() || ".-".contains(char) {
                char
            } else {
                '_'
            }
        })
        .collect();
    let temp = dir.join(format!("{safe}-{}-{}", std::process::id(), now_ms()));
    let got = app.cloud.download(key, &temp, None).await;
    let read = std::fs::read_to_string(&temp);
    let _ = std::fs::remove_file(&temp);
    match got {
        Ok(()) => read.map(Some).map_err(|error| error.to_string()),
        Err(error) if error.not_there() => Ok(None),
        Err(error) => Err(error.message().to_owned()),
    }
}

/// This machine's copy and the cloud's, the newer one by `saved_at`: `None` when neither has it.
async fn newer(
    app: &App,
    local: &std::path::Path,
    key: &str,
    saved_at: fn(&str) -> f64,
    id: &str,
) -> ApiResult<Option<(String, &'static str)>> {
    let here = std::fs::read_to_string(local).ok();
    let mut there = None;
    if app.relay.cloud_enabled() && crate::store::valid_id(id) {
        match cloud_text(app, key).await {
            Ok(text) => there = text,
            Err(error) => {
                if here.is_none() {
                    return Err(ApiError::new(
                        StatusCode::BAD_GATEWAY,
                        format!("the cloud's copy couldn't be read: {error}"),
                    ));
                }
                diag::warn(
                    "teaching",
                    &format!("reading {key} from the cloud: {error}; this machine's copy is read"),
                );
            }
        }
    }
    Ok(match (here, there) {
        (None, None) => None,
        (here, Some(there))
            if here
                .as_deref()
                .is_none_or(|here| saved_at(&there) > saved_at(here)) =>
        {
            Some((there, "cloud"))
        }
        (Some(here), _) => Some((here, "here")),
        (None, Some(there)) => Some((there, "cloud")),
    })
}

/// When a kept chat says it was saved, read off its end where the agent writes it; parsed whole only when it isn't.
pub fn chat_saved_at(text: &str) -> f64 {
    static END: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r#""savedAt":\s*(\d+)\s*\}\s*$"#).ok());
    let tail: String = {
        let chars: Vec<char> = text.chars().collect();
        chars
            .get(chars.len().saturating_sub(64)..)
            .unwrap_or_default()
            .iter()
            .collect()
    };
    END.as_ref()
        .and_then(|end| end.captures(&tail))
        .and_then(|found| found.get(1))
        .and_then(|digits| digits.as_str().parse::<f64>().ok())
        .unwrap_or_else(|| crate::chat_sync::saved_at_of(text))
}

/// A project's agent chat, read without loading it into the agent or opening the project.
pub async fn read_chat(
    app: &Arc<App>,
    id: &str,
    or_empty: bool,
) -> ApiResult<(Value, &'static str, Option<f64>, Vec<Value>)> {
    let project = project_row(app, id).await?;
    let held = app.agent.held_entries(id);
    // A turn under way here: the chat as it is now, the answer still being written included.
    if let Some((true, entries)) = &held {
        #[allow(clippy::cast_precision_loss)]
        let now = now_ms() as f64;
        return Ok((project, "here", Some(now), entries.clone()));
    }
    let found = newer(
        app,
        &app.store.chat_path(id),
        &crate::chat_sync::chat_key(id),
        chat_saved_at,
        id,
    )
    .await?;
    // The one held here only when nothing kept is newer (#97: a held chat from before a turn went on).
    if let Some((_, entries)) = held {
        let held_at = entries
            .iter()
            .map(|one| {
                one.get("updated")
                    .and_then(Value::as_f64)
                    .unwrap_or_else(|| one.get("at").and_then(Value::as_f64).unwrap_or(0.0))
            })
            .fold(0.0, f64::max);
        if found
            .as_ref()
            .is_none_or(|(text, _)| chat_saved_at(text) < held_at)
        {
            return Ok((project, "here", (held_at > 0.0).then_some(held_at), entries));
        }
    }
    let name = text(&project, "name").unwrap_or(id).to_owned();
    let Some((kept, from)) = found else {
        if project.get("here") == Some(&Value::Bool(true)) {
            if or_empty {
                return Ok((project, "here", None, Vec::new()));
            }
            return Err(not_found(format!(
                "{name}'s agent hasn't been asked anything yet"
            )));
        }
        let signed_out = if app.relay.cloud_enabled() {
            ""
        } else {
            " (this machine isn't signed in, so the cloud's copy wasn't asked for: edit login)"
        };
        let where_it_is = match text(&project, "locked_by") {
            Some(machine) => format!("it's on {machine}, which is editing it"),
            None => "it's only on the machine that made it".to_owned(),
        };
        return Err(not_found(format!(
            "{name}'s agent chat isn't in the cloud and isn't on this machine{signed_out}: {where_it_is}"
        )));
    };
    let entries = entries_of(&kept).map_err(|error| {
        failed(format!(
            "{name}'s agent chat ({}) can't be read: {error}",
            if from == "cloud" {
                "the cloud's copy"
            } else {
                "this machine's"
            }
        ))
    })?;
    let saved = chat_saved_at(&kept);
    Ok((project, from, (saved > 0.0).then_some(saved), entries))
}

/// A project's teaching draft, the newer of this machine's and the cloud's (empty: none).
async fn read_draft_now(app: &Arc<App>, id: &str) -> Draft {
    match try_read_draft(app, id).await {
        Ok(draft) => draft,
        Err(_) => read_draft(app.store.home(), id),
    }
}

/// The same, or why the cloud's copy couldn't be read when there's none here.
pub(crate) async fn try_read_draft(app: &Arc<App>, id: &str) -> ApiResult<Draft> {
    let local = crate::teaching::draft_path(app.store.home(), id);
    let saved_at = |text: &str| {
        serde_json::from_str::<Value>(text)
            .ok()
            .and_then(|value| value.get("savedAt").and_then(Value::as_f64))
            .unwrap_or(0.0)
    };
    match newer(app, &local, &format!("edit/drafts/{id}.json"), saved_at, id).await? {
        Some((_, "here")) | None => Ok(read_draft(app.store.home(), id)),
        Some((text, _)) => {
            let dir = app.store.cache_dir().join("reads");
            let _ = std::fs::create_dir_all(dir.join("projects"));
            let _ = std::fs::write(dir.join("projects").join(format!("{id}.draft.json")), text);
            Ok(read_draft(&dir, id))
        }
    }
}

// ------------------------------------------------------------------------------------------------ what's taught

/// The channel and lane an item's own place is, and whether that place is the channel's or its group's.
fn scope_of(item: &Item, channel: &str, group: Option<&str>) -> Option<(&'static str, String)> {
    let place = library::own_place_of(&item.key)?;
    let (owner, lane) = crate::channels::lane_of(place)?;
    let scope = if owner == channel {
        "channel"
    } else if Some(owner.as_str()) == group {
        "group"
    } else {
        return None;
    };
    Some((scope, lane))
}

/// The channel's lessons, effects and sounds, its group's with them, put-away ones too: `{channel, group, lessons,
/// effects}`.
pub async fn taught_to(app: &Arc<App>, channel_key: &str) -> ApiResult<Value> {
    let channel = crate::channels::read(app, channel_key).await?;
    let _ = crate::channels::list(app, true).await;
    let key = text(&channel, "key").unwrap_or(channel_key).to_owned();
    let group_value = app.channels.group_of(&key);
    let group_key = text(&channel, "group")
        .filter(|group| !group.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            group_value
                .as_ref()
                .and_then(|group| text(group, "key"))
                .map(str::to_owned)
        });
    let lists = tokio::join!(
        library::list(app, "skill", true),
        library::list(app, "template", true),
        library::list(app, "sound", true),
    );
    let (skills, templates, sounds) = (
        lists.0.map_err(failed)?,
        lists.1.map_err(failed)?,
        lists.2.map_err(failed)?,
    );
    let mine = |item: &Item| {
        scope_of(item, &key, group_key.as_deref()).is_some()
            && !(item.kind == "skill"
                && (crate::skills::is_addon(&item.name) || item.name == library::GLOBAL))
    };
    let own: HashSet<String> = skills
        .iter()
        .chain(&templates)
        .chain(&sounds)
        .filter(|item| mine(item) && !item.archived)
        .filter_map(|item| {
            let (scope, lane) = scope_of(item, &key, group_key.as_deref())?;
            (scope == "channel").then(|| format!("{} {lane} {}", item.kind, item.name))
        })
        .collect();
    let shadowed = |item: &Item| {
        scope_of(item, &key, group_key.as_deref()).is_some_and(|(scope, lane)| {
            scope == "group" && own.contains(&format!("{} {lane} {}", item.kind, item.name))
        })
    };
    let mut lessons: Vec<Value> = Vec::new();
    for item in skills.iter().filter(|item| mine(item)) {
        let Some((scope, lane)) = scope_of(item, &key, group_key.as_deref()) else {
            continue;
        };
        let read = crate::skills::current(app, item).await.ok().flatten();
        let has_note = item.note.as_deref().is_some_and(|note| !note.is_empty());
        lessons.push(json!({
            "lane": lane,
            "name": item.name,
            "scope": scope,
            "kind": if has_note { "part" } else { "memory" },
            "note": item.note,
            "version": item.current,
            "latest": item.latest,
            "archived": item.archived,
            "shadowed": shadowed(item),
            "changed_ms": item.at,
            "changed_by": item.by.as_ref().map(|by| by.name.clone()),
            "changed_in": null,
            "reason": read.as_ref().and_then(|version| version.reason.clone()),
            "text": read.as_ref().and_then(|version| version.text.clone()),
            "key": item.key,
        }));
    }
    let effects: Vec<Value> = templates
        .iter()
        .chain(&sounds)
        .filter(|item| mine(item))
        .filter_map(|item| {
            let (scope, lane) = scope_of(item, &key, group_key.as_deref())?;
            Some(json!({
                "lane": lane,
                "kind": if item.kind == "sound" { "sound" } else { "effect" },
                "name": item.name,
                "scope": scope,
                "category": item.category,
                "note": item.note,
                "brief": item.brief,
                "version": item.current,
                "latest": item.latest,
                "archived": item.archived,
                "shadowed": shadowed(item),
                "changed_ms": item.at,
                "changed_by": item.by.as_ref().map(|by| by.name.clone()),
                "changed_in": null,
                "key": item.key,
            }))
        })
        .collect();
    let order = |a: &Value, b: &Value| {
        let lane = |one: &Value| {
            LANES
                .iter()
                .position(|lane| Some(*lane) == text(one, "lane"))
                .unwrap_or(0)
        };
        let archived = |one: &Value| one.get("archived") == Some(&Value::Bool(true));
        lane(b)
            .cmp(&lane(a))
            .then(archived(a).cmp(&archived(b)))
            .then_with(|| {
                text(a, "name")
                    .unwrap_or("")
                    .cmp(text(b, "name").unwrap_or(""))
            })
    };
    lessons.sort_by(order);
    let mut effects = effects;
    effects.sort_by(order);
    let known = app.channels.known();
    let title_of = |one: &str| {
        known
            .iter()
            .find(|channel| text(channel, "key") == Some(one))
            .and_then(|channel| text(channel, "title"))
            .unwrap_or(one)
            .to_owned()
    };
    let group = group_key.as_ref().map(|group_key| {
        let channels: Vec<Value> = app
            .channels
            .known_groups()
            .into_iter()
            .find(|group| text(group, "key") == Some(group_key.as_str()))
            .or(group_value.clone())
            .and_then(|group| group.get("channels").cloned())
            .and_then(|channels| channels.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(Value::as_str)
            .map(|one| json!({ "key": one, "title": title_of(one) }))
            .collect();
        json!({ "key": group_key, "channels": channels })
    });
    Ok(json!({
        "channel": { "key": key, "title": channel.get("title").cloned().unwrap_or(Value::Null), "handle": channel.get("handle").cloned().unwrap_or(Value::Null) },
        "group": group,
        "lessons": lessons,
        "effects": effects,
    }))
}

/// The end-of-turn question an answer asks: its last paragraph with a question in it, else its last paragraph.
fn question_in(text: &str) -> String {
    static GAP: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\n\s*\n").ok());
    let paragraphs: Vec<&str> = match GAP.as_ref() {
        Some(gap) => gap
            .split(text)
            .map(str::trim)
            .filter(|one| !one.is_empty())
            .collect(),
        None => vec![text.trim()],
    };
    paragraphs
        .iter()
        .rev()
        .find(|one| one.contains('?'))
        .or_else(|| paragraphs.last())
        .map(|one| one.chars().take(800).collect())
        .unwrap_or_default()
}

/// A draft's items, each with what the agent asked of it (its turn's last answer after the draft_teaching that marked
/// it asked) and the person's next message after that.
pub fn draft_items(draft: &Draft, entries: &[Value]) -> Vec<Value> {
    let calls = teaching_calls(entries, 0);
    let mut items: Vec<(String, Value, bool)> = draft
        .lessons
        .iter()
        .map(|one| {
            let mut value = serde_json::to_value(one).unwrap_or_else(|_| json!({}));
            if let Some(fields) = value.as_object_mut() {
                fields.insert("type".to_owned(), json!("lesson"));
            }
            (one.name.clone(), value, one.asked == Some(true))
        })
        .chain(draft.effects.iter().map(|one| {
            let mut value = serde_json::to_value(one).unwrap_or_else(|_| json!({}));
            if let Some(fields) = value.as_object_mut() {
                fields.insert("type".to_owned(), json!("effect"));
            }
            (one.name.clone(), value, one.asked == Some(true))
        }))
        .collect();
    for (name, value, asked) in &mut items {
        let mut question = Value::Null;
        if *asked {
            let marked = calls.iter().rfind(|call| {
                text(call, "tool") == Some("draft_teaching")
                    && names(call.get("args").and_then(|args| args.get("asked"))).contains(name)
            });
            if let Some(marked) = marked {
                let from = entries
                    .iter()
                    .position(|one| one.get("id") == marked.get("entry"))
                    .map_or(entries.len(), |at| at + 1);
                let mut answer: Option<&Value> = None;
                let mut next: Option<&Value> = None;
                for one in entries.get(from..).unwrap_or_default() {
                    if text(one, "kind") == Some("user") && !edits(one) {
                        next = Some(one);
                        break;
                    }
                    if text(one, "kind") == Some("assistant")
                        && !text_of_entry(one).trim().is_empty()
                    {
                        answer = Some(one);
                    }
                }
                if let Some(answer) = answer {
                    question = json!({
                        "at": at_of(answer),
                        "text": question_in(text_of_entry(answer)),
                        "answer": next.map(|next| text_of_entry(next).trim().chars().take(600).collect::<String>()),
                    });
                }
            }
        }
        if let Some(fields) = value.as_object_mut() {
            fields.insert("question".to_owned(), question);
        }
    }
    items.into_iter().map(|(_, value, _)| value).collect()
}

// ------------------------------------------------------------------------------------------------ the check

/// Compact read-only summary of what a finished project actually has on its timeline, for the check (#52).
pub fn project_summary_of(project: &Project) -> String {
    let fps = project.fps();
    let clock = |frames: i64| {
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
        let seconds = ((frames as f64 / fps).round() as i64).max(0);
        format!("{}:{:02}", seconds / 60, seconds % 60)
    };
    let end = project.duration();
    let mut lines = vec![format!(
        "Frame: {}x{} @ {}fps, length {}",
        project.settings.width,
        project.settings.height,
        crate::mcp::tools::common::fixed(fps, 3)
            .trim_end_matches('0')
            .trim_end_matches('.'),
        clock(end)
    )];
    let mut markers: Vec<(i64, String)> = project
        .markers
        .iter()
        .map(|marker| (marker.frame, marker.name.clone()))
        .collect();
    markers.sort_by_key(|(frame, _)| *frame);
    if !markers.is_empty() {
        lines.push(format!(
            "Markers: {}",
            markers
                .iter()
                .take(20)
                .map(|(frame, name)| format!("{} {name}", clock(*frame)))
                .collect::<Vec<_>>()
                .join(" | ")
        ));
    }
    let texts: Vec<(i64, String)> = project
        .clips
        .iter()
        .filter_map(|clip| match &clip.content {
            ClipContent::Text { style, .. } => {
                let boxed = style
                    .background
                    .as_ref()
                    .is_some_and(|background| background.opacity > 0.0);
                let font = if style.font.is_empty() {
                    "default"
                } else {
                    style.font.as_str()
                };
                Some((
                    clip.start,
                    format!("{} ({font})", if boxed { "boxed" } else { "unboxed" }),
                ))
            }
            _ => None,
        })
        .collect();
    if !texts.is_empty() {
        static INTRO: LazyLock<Option<Regex>> =
            LazyLock::new(|| Regex::new(r"(?i)body|case\s*1|main|part\s*1|chapter").ok());
        #[allow(clippy::cast_possible_truncation)]
        let intro_end = markers
            .iter()
            .find(|(frame, name)| {
                *frame > 0 && INTRO.as_ref().is_some_and(|intro| intro.is_match(name))
            })
            .map_or((60.0 * fps).round() as i64, |(frame, _)| *frame);
        let describe = |clips: Vec<&String>| {
            if clips.is_empty() {
                return "none".to_owned();
            }
            let mut buckets: Vec<(String, usize)> = Vec::new();
            for key in clips {
                match buckets.iter_mut().find(|(one, _)| one == key) {
                    Some((_, count)) => *count += 1,
                    None => buckets.push((key.clone(), 1)),
                }
            }
            buckets.sort_by_key(|bucket| std::cmp::Reverse(bucket.1));
            buckets
                .iter()
                .take(4)
                .map(|(key, count)| format!("{count} {key}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        lines.push(format!(
            "Text/captions before {}: {}",
            clock(intro_end),
            describe(
                texts
                    .iter()
                    .filter(|(start, _)| *start < intro_end)
                    .map(|(_, key)| key)
                    .collect()
            )
        ));
        lines.push(format!(
            "Text/captions from {} onward: {}",
            clock(intro_end),
            describe(
                texts
                    .iter()
                    .filter(|(start, _)| *start >= intro_end)
                    .map(|(_, key)| key)
                    .collect()
            )
        ));
    }
    let mut effects: Vec<&str> = Vec::new();
    for media in &project.media {
        if let Some(effect) = media.effect.as_deref().filter(|effect| !effect.is_empty()) {
            if !effects.contains(&effect) {
                effects.push(effect);
            }
        }
    }
    if !effects.is_empty() {
        let more = effects.len().saturating_sub(30);
        lines.push(format!(
            "Effects on project: {}{}",
            effects
                .iter()
                .take(30)
                .copied()
                .collect::<Vec<_>>()
                .join(", "),
            if more > 0 {
                format!(" (+{more} more)")
            } else {
                String::new()
            }
        ));
    }
    lines.join("\n")
}

/// The newest `most` of `lines`, with a line saying how many earlier were left out.
fn newest(mut lines: Vec<String>, most: usize) -> Vec<String> {
    if lines.len() <= most {
        return lines;
    }
    let left = lines.len() - most;
    let kept = lines.split_off(left);
    [vec![format!("({left} earlier left out)")], kept].concat()
}

/// The project's review notes and the team's own in Edit, from `since`, each with what was done for it (#105).
async fn notes_read(app: &Arc<App>, id: &str, since: u64) -> Vec<String> {
    let mut lines: Vec<(u64, String)> = Vec::new();
    let state = crate::reviews::read(app);
    for note in state
        .get("notes")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|notes| notes.values())
    {
        if text(note, "project") != Some(id)
            || note.get("parentId").is_some_and(|parent| !parent.is_null())
            || note.get("fromApp") == Some(&Value::Bool(true))
        {
            continue;
        }
        let created = note.get("createdAt").and_then(Value::as_u64).unwrap_or(0);
        let fixed = note
            .get("fix")
            .and_then(|fix| fix.get("at"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if created < since && fixed < since {
            continue;
        }
        let how = if let Some(summary) = note.get("fix").and_then(|fix| text(fix, "summary")) {
            format!("done: \"{}\"", cut(summary, 400))
        } else if let Some(unfixed) = text(note, "unfixed") {
            format!("left open: {}", cut(unfixed, 200))
        } else if text(note, "status") == Some("done") {
            "done on the review".to_owned()
        } else {
            "open".to_owned()
        };
        lines.push((
            created,
            format!(
                "- [{}] on the review, {}: \"{}\" — {how}",
                day(created),
                text(note, "author").unwrap_or(""),
                cut(text(note, "text").unwrap_or("").trim(), MESSAGE_MOST)
            ),
        ));
    }
    if app.relay.cloud_enabled() {
        match crate::edit_notes::list(app, id).await {
            Ok(rows) => {
                for note in rows {
                    let at = note.get("at").and_then(Value::as_u64).unwrap_or(0);
                    let updated = note.get("updatedAt").and_then(Value::as_u64).unwrap_or(0);
                    if at < since && updated < since {
                        continue;
                    }
                    let fix = note.get("fix").and_then(|fix| text(fix, "summary"));
                    let how = match (text(&note, "status"), fix) {
                        (Some("done"), Some(summary)) => format!("done: \"{}\"", cut(summary, 400)),
                        (Some("left"), _) => format!(
                            "left open: {}",
                            cut(text(&note, "reason").unwrap_or(""), 200)
                        ),
                        _ => "open".to_owned(),
                    };
                    let by = note
                        .get("by")
                        .and_then(|by| text(by, "name"))
                        .unwrap_or("the team")
                        .to_owned();
                    lines.push((
                        at,
                        format!(
                            "- [{}] in Edit, {by}: \"{}\" — {how}",
                            day(at),
                            cut(text(&note, "text").unwrap_or("").trim(), MESSAGE_MOST)
                        ),
                    ));
                }
            }
            Err(error) => diag::warn(
                "teaching",
                &format!(
                    "{id}: reading the team's notes for the check: {}",
                    error.message
                ),
            ),
        }
    }
    lines.sort_by_key(|(at, _)| *at);
    newest(
        lines.into_iter().map(|(_, line)| line).collect(),
        NOTES_MOST,
    )
}

/// What other agents changed in the project outside Edit's chat (a shell's `edit tool`, an MCP client), from `since`.
fn outside_read(app: &App, id: &str, since: u64) -> Vec<String> {
    if app.store.get(id).is_none() {
        return Vec::new();
    }
    let lines: Vec<String> = app
        .store
        .changes
        .of(id)
        .into_iter()
        .filter(|one| one.at >= since)
        .filter(|one| {
            one.by == "agent"
                && one
                    .client
                    .as_deref()
                    .is_some_and(|client| client != crate::mcp::registry::IN_APP_KEY)
        })
        .map(|one| {
            format!(
                "- [{}] {}, {}: {}",
                day(one.at),
                one.client.as_deref().unwrap_or(""),
                one.tool.as_deref().unwrap_or("a tool"),
                cut(&one.what, 200)
            )
        })
        .collect();
    newest(lines, OUTSIDE_MOST)
}

/// What the check asks the model: the person's messages (newest kept when long), the teaching calls, the review notes
/// and outside changes, the edit lessons, effects, draft, and project summary.
pub fn check_prompt(
    entries: &[Value],
    taught: &Value,
    draft: &[Value],
    since: u64,
    summary: Option<&str>,
    notes: &[String],
    outside: &[String],
) -> String {
    let mut said: Vec<String> = Vec::new();
    let mut last_answer: Option<&Value> = None;
    for one in entries {
        let kind = text(one, "kind");
        if kind == Some("assistant") && !text_of_entry(one).trim().is_empty() {
            last_answer = Some(one);
        }
        if kind != Some("user") || edits(one) || text_of_entry(one).trim().is_empty() {
            continue;
        }
        if at_of(one) >= since {
            let asked = last_answer
                .filter(|answer| text_of_entry(answer).contains('?'))
                .map(|answer| {
                    format!(
                        "  (the agent had asked: {})\n",
                        cut(&question_in(text_of_entry(answer)), 400)
                    )
                })
                .unwrap_or_default();
            said.push(format!(
                "{asked}[{}] {}",
                day(at_of(one)),
                cut(text_of_entry(one).trim(), MESSAGE_MOST)
            ));
        }
        last_answer = None;
    }
    let mut room = CHAT_MOST as i64;
    let mut kept: Vec<String> = Vec::new();
    let total = said.len();
    for one in said.into_iter().rev() {
        let length = i64::try_from(one.chars().count()).unwrap_or(i64::MAX);
        if room - length < 0 && !kept.is_empty() {
            kept.push(format!(
                "({} earlier messages left out)",
                total - kept.len()
            ));
            break;
        }
        room -= length;
        kept.push(one);
    }
    kept.reverse();
    let calls: Vec<String> = teaching_calls(entries, since)
        .iter()
        .map(|call| {
            let refused = if text(call, "status") == Some("failed") {
                text(call, "result")
                    .map(|result| format!(" — refused: {}", cut(result, 300)))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            format!(
                "- [{}] {} {} ({}{}): {}{refused}",
                day(at_of(call)),
                text(call, "tool").unwrap_or(""),
                text(call, "name").unwrap_or(""),
                text(call, "status").unwrap_or(""),
                if call.get("in_batch") == Some(&Value::Bool(true)) {
                    ", in a batch"
                } else {
                    ""
                },
                cut(text(call, "what").unwrap_or(""), 300)
            )
        })
        .collect();
    let lessons: Vec<&Value> = taught
        .get("lessons")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|one| active_edit(one))
        .collect();
    let put_away: Vec<&str> = taught
        .get("lessons")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|one| {
            text(one, "lane") == Some("edit") && one.get("archived") == Some(&Value::Bool(true))
        })
        .filter_map(|one| text(one, "name"))
        .collect();
    let pieces: Vec<String> = taught
        .get("effects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|one| text(one, "lane") == Some("edit"))
        .map(|one| {
            format!(
                "- {} {}{}: {}",
                text(one, "kind").unwrap_or(""),
                text(one, "name").unwrap_or(""),
                if one.get("archived") == Some(&Value::Bool(true)) {
                    " (PUT AWAY)"
                } else {
                    ""
                },
                text(one, "note").unwrap_or("")
            )
        })
        .collect();
    let lesson_lines: Vec<String> = lessons
        .iter()
        .map(|one| {
            let note = text(one, "note")
                .filter(|note| !note.is_empty())
                .map(|note| format!(", read when: {note}"))
                .unwrap_or_default();
            let group = if text(one, "scope") == Some("group") {
                ", the group's"
            } else {
                ""
            };
            let reason = text(one, "reason")
                .filter(|reason| !reason.trim().is_empty())
                .map_or("not recorded".to_owned(), |reason| cut(reason, 600));
            format!(
                "--- {} ({}{note}{group})\n{}\n(kept from the person's words: {reason})",
                text(one, "name").unwrap_or(""),
                text(one, "kind").unwrap_or(""),
                cut(text(one, "text").unwrap_or(""), LESSON_MOST)
            )
        })
        .collect();
    let draft_lines: Vec<String> = draft
        .iter()
        .map(|one| {
            let what = if text(one, "type") == Some("lesson") {
                text(one, "text")
            } else {
                text(one, "note")
            };
            let asked = match one.get("question").filter(|question| !question.is_null()) {
                Some(question) => format!(
                    " — asked {}: \"{}\"; the person's next message: {}",
                    day(at_of(question)),
                    cut(text(question, "text").unwrap_or(""), 300),
                    text(question, "answer").map_or("none yet".to_owned(), |answer| format!(
                        "\"{}\"",
                        cut(answer, 300)
                    ))
                ),
                None if one.get("asked") == Some(&Value::Bool(true)) => " — asked".to_owned(),
                None => " — not asked yet".to_owned(),
            };
            format!(
                "- {} {}: {} (said: {}){asked}",
                text(one, "type").unwrap_or(""),
                text(one, "name").unwrap_or(""),
                what.unwrap_or(""),
                text(one, "said").unwrap_or("")
            )
        })
        .collect();
    let or = |lines: &[String], none: &str, join: &str| {
        if lines.is_empty() {
            none.to_owned()
        } else {
            lines.join(join)
        }
    };
    let mut parts = vec![
        format!(
            "THE PERSON'S MESSAGES IN THE PROJECT'S CHAT, oldest first:\n{}",
            or(&kept, "(none)", "\n\n")
        ),
        format!(
            "WHAT THE AGENT KEPT, CHANGED, DRAFTED OR WAS REFUSED FROM THE CHAT:\n{}",
            or(&calls, "(nothing)", "\n")
        ),
        format!(
            "THE PROJECT'S REVIEW NOTES, oldest first, each with what was done for it:\n{}",
            or(notes, "(none)", "\n")
        ),
        format!(
            "CHANGES MADE OUTSIDE THE CHAT by other agents, oldest first:\n{}",
            or(outside, "(none)", "\n")
        ),
    ];
    if let Some(summary) = summary {
        parts.push(format!(
            "THE PROJECT AS IT ENDED (what is actually on the edit's timeline now):\n{summary}"
        ));
    }
    parts.push("WHAT THE ACTIVE EDIT LESSONS SAID BEFORE (older versions, newest first; use these to tell whether the version now overruled a narrower rule):\n(not read)".to_owned());
    parts.push(format!(
        "THE CHANNEL'S EDIT LESSONS NOW:\n{}{}",
        or(&lesson_lines, "(none)", "\n\n"),
        if put_away.is_empty() {
            String::new()
        } else {
            format!("\n\nLessons put away: {}", put_away.join(", "))
        }
    ));
    parts.push(format!(
        "ITS EFFECTS AND SOUNDS:\n{}",
        or(&pieces, "(none)", "\n")
    ));
    parts.push(format!(
        "ITS PENDING TEACHING DRAFT:\n{}",
        or(&draft_lines, "(empty)", "\n")
    ));
    parts.join("\n\n")
}

/// An edit lesson in use: not put away, shadowed or dormant, with words.
fn active_edit(lesson: &Value) -> bool {
    text(lesson, "lane") == Some("edit")
        && lesson.get("archived") != Some(&Value::Bool(true))
        && lesson.get("shadowed") != Some(&Value::Bool(true))
        && lesson.get("dormant") != Some(&Value::Bool(true))
}

/// The model's findings kept as said: a lesson it names that isn't taught left unnamed, a line not in its lesson as
/// written left out.
pub fn kept_findings(answer: &Value, lessons: &[&Value]) -> Vec<Value> {
    answer
        .get("findings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|one| {
            let status = text(one, "status").filter(|status| STATUSES.contains(status))?;
            let instruction = words(one.get("instruction"))?;
            let named = words(one.get("lesson"));
            let lesson = lessons.iter().find(|each| {
                named
                    .as_deref()
                    .is_some_and(|named| text(each, "name") == Some(named))
            });
            let line = match (lesson, words(one.get("line"))) {
                (Some(lesson), Some(line))
                    if crate::teaching::quotes(text(lesson, "text").unwrap_or(""), &line) =>
                {
                    line
                }
                _ => String::new(),
            };
            Some(json!({
                "status": status,
                "instruction": instruction,
                "said": words(one.get("said")).unwrap_or_default(),
                "lesson": lesson.and_then(|lesson| text(lesson, "name")).unwrap_or(""),
                "line": line,
                "why": words(one.get("why")).unwrap_or_default(),
            }))
        })
        .collect()
}

// ------------------------------------------------------------------------------------------------ references (#174)

static SLUG: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?i)`([a-z0-9][a-z0-9-]{0,59})`|(?:effect|sound|template)\s+([a-z0-9][a-z0-9-]{0,59})|([a-z0-9][a-z0-9-]{0,59})\s+(?:effect|sound)").ok()
});
static LONG_SLUG: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)(^|[^a-z0-9-])([a-z0-9]+(?:-[a-z0-9]+){2,})").ok());
static INTRO_SOUNDS: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?im)^\[requires-intro-sounds:\s*([^\]]+)\]\s*$").ok());

/// Effect and sound references in active edit lessons that the channel's library can't honour: names still in the
/// library wherever they appear; a name never saved where it's marked as one (in backticks, or beside the word
/// effect/sound/template); intro sounds a lesson requires.
pub fn missing_effect_findings(taught: &Value) -> Vec<Value> {
    let pieces: Vec<&Value> = taught
        .get("effects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|one| text(one, "lane") == Some("edit"))
        .collect();
    let mut out: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for lesson in taught
        .get("lessons")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(body) = text(lesson, "text").filter(|_| active_edit(lesson)) else {
            continue;
        };
        let mut named: Vec<String> = Vec::new();
        let mut add = |name: String| {
            if !name.is_empty() && !named.contains(&name) {
                named.push(name);
            }
        };
        if let Some(slug) = SLUG.as_ref() {
            for found in slug.captures_iter(body) {
                let name = found
                    .get(1)
                    .or_else(|| found.get(2))
                    .or_else(|| found.get(3))
                    .map_or("", |one| one.as_str());
                add(name.to_lowercase());
            }
        }
        if let Some(long) = LONG_SLUG.as_ref() {
            for found in long.captures_iter(body) {
                let name = found.get(2).map_or("", |one| one.as_str());
                // Not followed by more of a name (`(?![a-z0-9-])`, which the regex crate lacks).
                let after = found.get(2).map_or(0, |one| one.end());
                if body
                    .get(after..)
                    .and_then(|rest| rest.chars().next())
                    .is_some_and(|next| next.is_ascii_alphanumeric() || next == '-')
                {
                    continue;
                }
                add(name.to_lowercase());
            }
        }
        let lower = body.to_lowercase();
        for piece in &pieces {
            let name = text(piece, "name").unwrap_or("");
            if name.is_empty() {
                continue;
            }
            let pattern = format!(
                r"(^|[^a-z0-9-]){}([^a-z0-9-]|$)",
                regex::escape(&name.to_lowercase())
            );
            if Regex::new(&pattern).is_ok_and(|found| found.is_match(&lower)) {
                add(name.to_owned());
            }
        }
        if let Some(intro) = INTRO_SOUNDS.as_ref() {
            for found in intro.captures_iter(body) {
                for one in found.get(1).map_or("", |one| one.as_str()).split(',') {
                    add(one.trim().to_lowercase());
                }
            }
        }
        let lesson_name = text(lesson, "name").unwrap_or("");
        for name in named {
            let found: Vec<&&Value> = pieces
                .iter()
                .filter(|one| text(one, "name") == Some(name.as_str()))
                .collect();
            let usable = found.iter().any(|one| {
                one.get("archived") != Some(&Value::Bool(true))
                    && one.get("shadowed") != Some(&Value::Bool(true))
            });
            if usable {
                continue;
            }
            let line = body
                .split('\n')
                .find(|one| one.to_lowercase().contains(&name))
                .map_or_else(|| body.trim().to_owned(), |one| one.trim().to_owned());
            let key = format!("{lesson_name}\u{0}{name}\u{0}{line}");
            if !seen.insert(key) {
                continue;
            }
            let archived = found
                .iter()
                .any(|one| one.get("archived") == Some(&Value::Bool(true)));
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let changed = lesson
                .get("changed_ms")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                .max(0.0) as u64;
            out.push(json!({
                "status": "clashes",
                "instruction": line,
                "said": day(changed),
                "lesson": lesson_name,
                "line": line,
                "why": if archived {
                    format!("{name} is put away in this channel's library")
                } else {
                    format!("{name} isn't in this channel's effects or sounds")
                },
            }));
        }
    }
    out
}

/// The lesson name `edit lessons add` gives a lesson when none is asked for: its first few words as a slug.
pub fn lesson_name_of(text: &str) -> Result<String, String> {
    static PUNCTUATION: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r#"[`*_#\[\](){}.,;:!?"'’/\\]+"#).ok());
    let lower = text.to_lowercase();
    let spaced = PUNCTUATION.as_ref().map_or(lower.clone(), |punctuation| {
        punctuation.replace_all(&lower, " ").into_owned()
    });
    let words: Vec<&str> = spaced
        .split_whitespace()
        .filter(|one| {
            one.chars()
                .all(|char| char.is_ascii_lowercase() || char.is_ascii_digit() || char == '-')
        })
        .collect();
    let mut name = words.iter().take(5).copied().collect::<Vec<_>>().join("-");
    while name.contains("--") {
        name = name.replace("--", "-");
    }
    let name: String = name.trim_matches('-').chars().take(40).collect();
    let name = name.trim_end_matches('-').to_owned();
    if name.is_empty() {
        return Err("a lesson's name couldn't be made from its text: give name".to_owned());
    }
    Ok(name)
}

// ------------------------------------------------------------------------------------------------ routes

async fn chat_route(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> ApiResult<Response> {
    let query = query.unwrap_or_default();
    let (project, from, saved, entries) = read_chat(&app, &id, false).await?;
    let since = query_param(&query, "since")
        .and_then(|since| since.parse::<f64>().ok())
        .filter(|since| since.is_finite() && *since > 0.0)
        .map_or(0, |since| since as u64);
    let views: HashSet<String> = query_param(&query, "view")
        .unwrap_or_else(|| "talk".to_owned())
        .split(',')
        .map(str::to_owned)
        .collect();
    let mut answer = json!({
        "project": {
            "id": project.get("id"),
            "short": project.get("short"),
            "name": project.get("name"),
            "channel": project.get("channel"),
        },
        "from": from,
        "saved_ms": saved,
    });
    let fields = answer
        .as_object_mut()
        .ok_or_else(|| failed("the answer isn't an object"))?;
    if views.contains("talk") {
        fields.insert("messages".to_owned(), json!(talk(&entries, since)));
    } else if views.contains("user") {
        fields.insert(
            "messages".to_owned(),
            json!(messages(&entries, true, since)),
        );
    }
    if views.contains("teaching") {
        fields.insert("calls".to_owned(), json!(teaching_calls(&entries, since)));
    }
    if views.contains("entries") {
        fields.insert(
            "entries".to_owned(),
            json!(entries
                .iter()
                .filter(|one| at_of(one) >= since)
                .collect::<Vec<_>>()),
        );
    }
    Ok(Json(answer).into_response())
}

async fn lessons_route(
    State(app): State<Arc<App>>,
    Path(channel): Path<String>,
    RawQuery(query): RawQuery,
) -> ApiResult<Response> {
    let mut taught = taught_to(&app, &channel).await?;
    let project = query_param(query.as_deref().unwrap_or(""), "project")
        .filter(|project| !project.is_empty());
    let draft = match project {
        None => Value::Null,
        Some(project) => {
            let given = read_draft_now(&app, &project).await;
            let entries = read_chat(&app, &project, false)
                .await
                .map(|chat| chat.3)
                .unwrap_or_default();
            json!({ "saved_ms": given.saved_at, "items": draft_items(&given, &entries) })
        }
    };
    if let Some(fields) = taught.as_object_mut() {
        fields.insert("draft".to_owned(), draft);
    }
    Ok(Json(taught).into_response())
}

/// A JSON body read loosely: none, `null` or one that isn't JSON is no fields.
pub(crate) async fn loose(request: Request) -> Value {
    let bytes = axum::body::to_bytes(request.into_body(), crate::http::body::BODY_LIMIT)
        .await
        .unwrap_or_default();
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

async fn project_check_route(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let given = loose(request).await;
    let since = given
        .get("since")
        .and_then(Value::as_f64)
        .filter(|since| *since > 0.0)
        .map_or(0, |since| since as u64);
    let (project, from, _, entries) = read_chat(&app, &id, true).await?;
    let project_id = text(&project, "id").unwrap_or(&id).to_owned();
    let name = text(&project, "name").unwrap_or(&id).to_owned();
    let Some(channel) = text(&project, "channel")
        .filter(|channel| !channel.is_empty())
        .map(str::to_owned)
    else {
        return Err(bad(format!(
            "{name} isn't a channel's project, so nothing it was told is kept as teaching"
        )));
    };
    let taught = taught_to(&app, &channel).await?;
    let draft = read_draft_now(&app, &project_id).await;
    let notes = notes_read(&app, &project_id, since).await;
    let outside = outside_read(&app, &project_id, since);
    let items = draft_items(&draft, &entries);
    let summary = app
        .store
        .get(&project_id)
        .map(|live| project_summary_of(&live.project));
    let prompt = check_prompt(
        &entries,
        &taught,
        &items,
        since,
        summary.as_deref(),
        &notes,
        &outside,
    );
    let question = crate::ask_claude::Question::new(
        crate::ask_claude::SONNET,
        SYSTEM,
        prompt,
        "Claude sonnet checking a project's instructions against what its channel is taught",
    )
    .with_schema(schema());
    let answer = crate::ask_claude::ask_json(&app, question)
        .await
        .map_err(failed)?;
    let references = missing_effect_findings(&taught);
    let lessons: Vec<&Value> = taught
        .get("lessons")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|one| text(one, "lane") == Some("edit"))
        .collect();
    let model: Vec<Value> = kept_findings(&answer, &lessons)
        .into_iter()
        .filter(|one| {
            !references.iter().any(|found| {
                found.get("lesson") == one.get("lesson") && found.get("line") == one.get("line")
            })
        })
        .collect();
    let findings = [references, model].concat();
    Ok(Json(json!({
        "project": { "id": project_id, "short": short_id(&project_id), "name": name },
        "channel": taught.get("channel"),
        "from": from,
        "findings": findings,
    }))
    .into_response())
}

async fn channel_check_route(
    State(app): State<Arc<App>>,
    Path(channel): Path<String>,
) -> ApiResult<Response> {
    let taught = taught_to(&app, &channel).await?;
    Ok(Json(json!({
        "project": null,
        "channel": taught.get("channel"),
        "from": "here",
        "findings": missing_effect_findings(&taught),
    }))
    .into_response())
}

async fn add_lesson_route(
    State(app): State<Arc<App>>,
    Path(channel): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let given = loose(request).await;
    let lesson = text(&given, "text").unwrap_or("").trim().to_owned();
    if lesson.is_empty() {
        return Err(bad("text is required: the lesson"));
    }
    let explicit = text(&given, "name")
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let name = match explicit {
        Some(name) => name.to_owned(),
        None => lesson_name_of(&lesson).map_err(bad)?,
    };
    if explicit.is_none() {
        let taught = taught_to(&app, &channel).await?;
        let taken = taught
            .get("lessons")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .any(|one| {
                text(one, "name") == Some(name.as_str())
                    && one.get("archived") != Some(&Value::Bool(true))
            });
        if taken {
            return Err(bad(format!(
                "{name} is already a lesson of this channel: give name to choose another, or change that one"
            )));
        }
    }
    let reason = text(&given, "reason")
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .unwrap_or(&lesson)
        .to_owned();
    let mut args = json!({ "skill": name, "text": lesson, "reason": reason });
    if let Some(fields) = args.as_object_mut() {
        if let Some(note) = text(&given, "note")
            .map(str::trim)
            .filter(|note| !note.is_empty())
        {
            fields.insert("note".to_owned(), json!(note));
        }
        if let Some(scope) = given.get("for") {
            fields.insert("for".to_owned(), scope.clone());
        }
    }
    let said = crate::library_tools::remember_edit_lesson(&app, "", args, Some(&channel))
        .await
        .map_err(bad)?;
    Ok(Json(json!({ "channel": channel, "name": name, "said": said.trim() })).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lesson_names_are_their_first_words() {
        assert_eq!(
            lesson_name_of("Always box the captions, in the intro!").unwrap(),
            "always-box-the-captions-in"
        );
        assert!(lesson_name_of("¿¿").is_err());
    }

    #[test]
    fn teaching_calls_are_read_from_batches_too() {
        let entries = vec![
            json!({ "id": "u1", "kind": "user", "text": "Always zoom slowly", "at": 1 }),
            json!({ "id": "t1", "kind": "tool", "tool": "mcp__edit__remember", "text": "", "status": "done", "detail": "{\"skill\":\"zooms\",\"text\":\"Zoom slowly.\",\"reason\":\"Always zoom slowly\"}", "at": 2 }),
            json!({ "id": "t2", "kind": "tool", "tool": "batch", "text": "", "status": "done", "detail": "{\"calls\":[{\"tool\":\"add_clip\",\"args\":{}},{\"tool\":\"remember\",\"args\":{\"skill\":\"cards\",\"text\":\"Black cards.\"}}]}", "result": "[1] add_clip: ok\n[2] remember: FAILED it clashes", "at": 3 }),
            json!({ "id": "a1", "kind": "assistant", "text": "Kept.", "at": 4 }),
        ];
        let calls = teaching_calls(&entries, 0);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["name"], "zooms");
        assert_eq!(calls[0]["quote"], "Always zoom slowly");
        assert_eq!(calls[1]["in_batch"], true);
        assert_eq!(calls[1]["status"], "failed");
        assert_eq!(calls[1]["result"], "FAILED it clashes");
        let said = talk(&entries, 0);
        assert_eq!(said.len(), 2);
        assert_eq!(said[1]["tools"], 2);
    }

    #[test]
    fn a_missing_effect_is_a_clash() {
        let taught = json!({
            "lessons": [{ "lane": "edit", "name": "pop-ups", "text": "People pop-ups: v1-file-viewer.\nUse the `red-quote` effect.", "archived": false, "shadowed": false, "changed_ms": 0 }],
            "effects": [{ "lane": "edit", "name": "v1-file-viewer", "archived": true, "shadowed": false }],
        });
        let found = missing_effect_findings(&taught);
        let whys: Vec<&str> = found.iter().filter_map(|one| one["why"].as_str()).collect();
        assert!(
            whys.contains(&"v1-file-viewer is put away in this channel's library"),
            "{whys:?}"
        );
        assert!(
            whys.contains(&"red-quote isn't in this channel's effects or sounds"),
            "{whys:?}"
        );
    }
}
