//! One Claude Code turn's messages onto its chat as they stream in (agent.ts `onClaudeMessage`): the session's id
//! kept (so the next turn resumes it), compactions shown as they happen and how much they took off, the answer's text
//! as it's written (an entry per text block, `delta` events between), thinking shown as on or off, each tool call as
//! a row (running, then done or failed with its arguments and, for a teaching call, its answer).

use std::collections::HashMap;

use serde_json::{json, Value};

use super::chat::{self, entry_json, failed_text, summarize_args, take_chars, Chat, Entry};
use crate::claude;

/// A compaction under way or done: its chat line, and its size before and after (tokens).
#[derive(Clone, Debug)]
pub struct Compaction {
    pub id: String,
    pub pre: Option<u64>,
    pub post: Option<u64>,
    pub open: bool,
}

/// A turn's state as its messages come in.
#[derive(Debug, Default)]
pub struct ClaudeTurn {
    /// When it started (ms): its entries' ids are made from it.
    pub started: u64,
    /// The current model call's content blocks, by index: their kind and chat entry.
    pub blocks: HashMap<i64, (String, Option<String>)>,
    pub calls: u64,
    pub tools: u64,
    pub succeeded: usize,
    /// Tool calls by their tool_use id: their entry, tool and arguments.
    pub by_use_id: HashMap<String, (String, String, Value)>,
    pub compaction: Option<Compaction>,
    pub compactions: u64,
}

impl ClaudeTurn {
    pub fn new(started: u64) -> Self {
        Self {
            started,
            ..Self::default()
        }
    }
}

/// What a message did to the chat: events to send, whether to save, an answer whose pictures to place.
#[derive(Default)]
pub struct Done {
    pub events: Vec<Value>,
    pub save: bool,
    pub pictures: Option<String>,
    pub log: Option<String>,
}

/// A compaction's chat line: done, with its sizes for the line to say.
fn compact_entry(compaction: &Compaction) -> Entry {
    let mut entry = Entry::new(compaction.id.clone(), "compact", "").with_status("done");
    // `{pre, post}` in that order, as the Bun server wrote it.
    entry.detail = Some(format!(
        "{{\"pre\":{},\"post\":{}}}",
        json!(compaction.pre),
        json!(compaction.post)
    ));
    entry
}

/// Puts `given` in the chat (in place when it's there, its first time kept), and the event that says so.
pub fn upsert(chat: &mut Chat, key: &str, given: Entry, now: u64) -> Value {
    let saved = match chat.entries.iter_mut().find(|one| one.id == given.id) {
        Some(existing) => {
            let at = existing.at;
            *existing = Entry {
                at,
                updated: now,
                ..given
            };
            existing.clone()
        }
        None => {
            let saved = Entry {
                at: now,
                updated: now,
                ..given
            };
            chat.entries.push(saved.clone());
            saved
        }
    };
    agent_event(key, "entry", json!({ "entry": entry_json(&saved) }))
}

/// An agent event for chat `key`: `{type: "agent", project, event, …fields}`.
pub fn agent_event(key: &str, event: &str, fields: Value) -> Value {
    let mut out = match fields {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    out.insert("type".into(), json!("agent"));
    out.insert("project".into(), json!(key));
    out.insert("event".into(), json!(event));
    Value::Object(out)
}

fn number(value: Option<&Value>) -> u64 {
    value.and_then(Value::as_u64).unwrap_or(0)
}

/// One of Claude Code's messages onto `chat` (whose key is `key`), `now` in ms.
pub fn on_message(
    chat: &mut Chat,
    key: &str,
    turn: &mut ClaudeTurn,
    message: &Value,
    now: u64,
) -> Done {
    let mut done = Done::default();
    // A section's agent (sections.rs) works out of the chat: its row there is the call that started it.
    if message
        .get("parent_tool_use_id")
        .and_then(Value::as_str)
        .is_some()
    {
        return done;
    }
    let kind = message.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "system" => system(chat, key, turn, message, now, &mut done),
        "stream_event" => stream(chat, key, turn, message, now, &mut done),
        "assistant" => {
            // The finished call: each tool's whole arguments.
            let blocks = message
                .get("message")
                .and_then(|inner| inner.get("content"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for block in blocks {
                if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                    continue;
                }
                let Some(use_id) = block.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let (id, tool, _) = turn.by_use_id.get(use_id).cloned().unwrap_or_else(|| {
                    (
                        format!("claude-tool-{use_id}"),
                        claude::tool_name(
                            block.get("name").and_then(Value::as_str).unwrap_or("tool"),
                        ),
                        json!({}),
                    )
                });
                let args = block.get("input").cloned().unwrap_or_else(|| json!({}));
                turn.by_use_id
                    .insert(use_id.to_owned(), (id.clone(), tool.clone(), args.clone()));
                if chat.entries.iter().any(|one| one.id == id && one.settled()) {
                    continue;
                }
                let mut entry =
                    Entry::new(id, "tool", summarize_args(&args)).with_status("running");
                entry.tool = Some(tool);
                entry.detail = Some(chat::stable(&args, true));
                done.events.push(upsert(chat, key, entry, now));
            }
        }
        "user" => {
            // Tool results.
            let Some(blocks) = message
                .get("message")
                .and_then(|inner| inner.get("content"))
                .and_then(Value::as_array)
                .cloned()
            else {
                return done;
            };
            for block in blocks {
                if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                    continue;
                }
                let Some(use_id) = block.get("tool_use_id").and_then(Value::as_str) else {
                    continue;
                };
                let Some((id, tool, args)) = turn.by_use_id.get(use_id).cloned() else {
                    continue;
                };
                let failed = block.get("is_error").and_then(Value::as_bool) == Some(true);
                if !failed {
                    turn.succeeded += 1;
                }
                let said = claude::result_text(block.get("content").unwrap_or(&Value::Null));
                let text = if failed {
                    let why = failed_text(&tool, &said);
                    take_chars(
                        if why.is_empty() {
                            "The tool failed"
                        } else {
                            &why
                        },
                        300,
                    )
                } else {
                    summarize_args(&args)
                };
                let mut entry = Entry::new(id, "tool", text).with_status(if failed {
                    "failed"
                } else {
                    "done"
                });
                entry.tool = Some(tool.clone());
                entry.detail = Some(chat::stable(&args, true));
                // A teaching call's whole answer is kept with it.
                if keeps_answer(&tool, &args) {
                    let answer = take_chars(&said, 4000);
                    if !answer.is_empty() {
                        entry.result = Some(answer);
                    }
                }
                done.events.push(upsert(chat, key, entry, now));
            }
            done.save = true;
        }
        _ => {}
    }
    done
}

/// Whether a tool call's answer is kept with its row (teaching.ts `keepsAnswer`): the calls that keep or draft what
/// the agent is taught (whatever server prefix Claude gave them), or a batch holding one.
fn keeps_answer(tool: &str, args: &Value) -> bool {
    const TEACHING: [&str; 6] = [
        "remember",
        "save_to_library",
        "archive_in_library",
        "draft_teaching",
        "teach_drafted",
        "forget",
    ];
    let bare = |name: &str| name.rsplit("__").next().unwrap_or("").to_owned();
    if TEACHING.contains(&bare(tool).as_str()) {
        return true;
    }
    bare(tool) == "batch"
        && args
            .get("calls")
            .and_then(Value::as_array)
            .is_some_and(|calls| {
                calls.iter().any(|call| {
                    call.get("tool")
                        .and_then(Value::as_str)
                        .is_some_and(|name| TEACHING.contains(&bare(name).as_str()))
                })
            })
}

fn system(
    chat: &mut Chat,
    key: &str,
    turn: &mut ClaudeTurn,
    message: &Value,
    now: u64,
    done: &mut Done,
) {
    let subtype = message.get("subtype").and_then(Value::as_str).unwrap_or("");
    let compaction_id = |turn: &mut ClaudeTurn| {
        turn.compactions += 1;
        format!("claude-compact-{}-{}", turn.started, turn.compactions)
    };
    match subtype {
        "init" => {
            if let Some(session) = message.get("session_id").and_then(Value::as_str) {
                if chat.thread.as_deref() != Some(session) {
                    chat.thread = Some(session.to_owned());
                    done.save = true;
                }
            }
        }
        "status" if message.get("status").and_then(Value::as_str) == Some("compacting") => {
            // Shown as it happens, then how much it took off.
            if !turn.compaction.as_ref().is_some_and(|one| one.open) {
                let id = compaction_id(turn);
                turn.compaction = Some(Compaction {
                    id,
                    pre: None,
                    post: None,
                    open: true,
                });
            }
            if let Some(compaction) = &turn.compaction {
                let entry = Entry::new(compaction.id.clone(), "compact", "").with_status("running");
                done.events.push(upsert(chat, key, entry, now));
            }
        }
        "status"
            if turn.compaction.as_ref().is_some_and(|one| one.open)
                && message.get("compact_result").and_then(Value::as_str) == Some("failed") =>
        {
            if let Some(compaction) = turn.compaction.take() {
                let said = message
                    .get("compact_error")
                    .and_then(Value::as_str)
                    .map(|error| take_chars(error, 300))
                    .unwrap_or_default();
                let entry = Entry::new(compaction.id, "compact", said).with_status("failed");
                done.events.push(upsert(chat, key, entry, now));
            }
        }
        "compact_boundary" => {
            let meta = message.get("compact_metadata");
            let pre = meta
                .and_then(|meta| meta.get("pre_tokens"))
                .and_then(Value::as_u64);
            let post = meta
                .and_then(|meta| meta.get("post_tokens"))
                .and_then(Value::as_u64);
            done.log = Some(format!(
                "{key}: Claude Code compacted the conversation ({} → {} tokens)",
                pre.map_or_else(|| "?".to_owned(), |one| one.to_string()),
                post.map_or_else(|| "?".to_owned(), |one| one.to_string())
            ));
            if !turn.compaction.as_ref().is_some_and(|one| one.open) {
                let id = compaction_id(turn);
                turn.compaction = Some(Compaction {
                    id,
                    pre: None,
                    post: None,
                    open: true,
                });
            }
            if let Some(compaction) = turn.compaction.as_mut() {
                compaction.open = false;
                compaction.pre = pre;
                compaction.post = post;
                let entry = compact_entry(compaction);
                done.events.push(upsert(chat, key, entry, now));
            }
            done.save = true;
        }
        "api_retry" => {
            let said = message
                .get("error")
                .or_else(|| message.get("error_status"))
                .cloned()
                .unwrap_or(Value::Null);
            done.log = Some(format!("{key}: Claude's API asked for a retry: {said}"));
        }
        _ => {}
    }
}

fn stream(
    chat: &mut Chat,
    key: &str,
    turn: &mut ClaudeTurn,
    message: &Value,
    now: u64,
    done: &mut Done,
) {
    let empty = json!({});
    let event = message.get("event").unwrap_or(&empty);
    let index = event.get("index").and_then(Value::as_i64).unwrap_or(-1);
    match event.get("type").and_then(Value::as_str).unwrap_or("") {
        "message_start" => {
            turn.calls += 1;
            turn.blocks.clear();
            // A compaction that didn't say its size after: the first call after it reads that much.
            if let Some(compaction) = turn.compaction.as_mut() {
                if !compaction.open && compaction.post.is_none() {
                    let usage = event.get("message").and_then(|inner| inner.get("usage"));
                    let read: u64 = [
                        "input_tokens",
                        "cache_creation_input_tokens",
                        "cache_read_input_tokens",
                    ]
                    .iter()
                    .map(|name| number(usage.and_then(|usage| usage.get(*name))))
                    .sum();
                    if read > 0 {
                        compaction.post = Some(read);
                        let entry = compact_entry(compaction);
                        done.events.push(upsert(chat, key, entry, now));
                    }
                }
            }
        }
        "content_block_start" => {
            let block = event.get("content_block").unwrap_or(&empty);
            match block.get("type").and_then(Value::as_str).unwrap_or("") {
                "text" => {
                    let id = format!("claude-{}-{}-{index}", turn.started, turn.calls);
                    turn.blocks.insert(index, ("text".into(), Some(id.clone())));
                    let text = block.get("text").and_then(Value::as_str).unwrap_or("");
                    done.events
                        .push(upsert(chat, key, Entry::new(id, "assistant", text), now));
                }
                "thinking" | "redacted_thinking" => {
                    turn.blocks.insert(index, ("thinking".into(), None));
                    done.events
                        .push(agent_event(key, "thinking", json!({ "active": true })));
                }
                "tool_use" => {
                    let Some(use_id) = block.get("id").and_then(Value::as_str) else {
                        return;
                    };
                    let id = format!("claude-tool-{use_id}");
                    let tool = claude::tool_name(
                        block.get("name").and_then(Value::as_str).unwrap_or("tool"),
                    );
                    turn.blocks.insert(index, ("tool".into(), Some(id.clone())));
                    turn.tools += 1;
                    turn.by_use_id
                        .insert(use_id.to_owned(), (id.clone(), tool.clone(), json!({})));
                    let mut entry = Entry::new(id, "tool", "").with_status("running");
                    entry.tool = Some(tool);
                    entry.detail = Some("{}".to_owned());
                    done.events.push(upsert(chat, key, entry, now));
                }
                _ => {}
            }
        }
        "content_block_delta" => {
            let delta = event.get("delta").unwrap_or(&empty);
            let Some((kind, Some(id))) = turn.blocks.get(&index) else {
                return;
            };
            if kind != "text" || delta.get("type").and_then(Value::as_str) != Some("text_delta") {
                return;
            }
            let Some(text) = delta.get("text").and_then(Value::as_str) else {
                return;
            };
            if let Some(found) = chat.entries.iter_mut().find(|one| one.id == *id) {
                found.text.push_str(text);
            }
            done.events
                .push(agent_event(key, "delta", json!({ "id": id, "text": text })));
        }
        "content_block_stop" => match turn.blocks.get(&index) {
            Some((kind, _)) if kind == "thinking" => {
                done.events
                    .push(agent_event(key, "thinking", json!({ "active": false })));
            }
            Some((kind, Some(id))) if kind == "text" => {
                let id = id.clone();
                if let Some(found) = chat.entries.iter().find(|one| one.id == id).cloned() {
                    if found.text.contains("![") {
                        done.pictures = Some(id.clone());
                    }
                    done.events.push(upsert(chat, key, found, now));
                }
                done.save = true;
            }
            _ => {}
        },
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(value: Value) -> Value {
        value
    }

    #[test]
    fn a_turn_streams_onto_the_chat() {
        let mut chat = Chat::default();
        let mut turn = ClaudeTurn::new(100);
        let messages = [
            line(json!({ "type": "system", "subtype": "init", "session_id": "s-1" })),
            line(
                json!({ "type": "stream_event", "event": { "type": "message_start", "message": {} } }),
            ),
            line(
                json!({ "type": "stream_event", "event": { "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } } }),
            ),
            line(
                json!({ "type": "stream_event", "event": { "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "Hel" } } }),
            ),
            line(
                json!({ "type": "stream_event", "event": { "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "lo" } } }),
            ),
            line(
                json!({ "type": "stream_event", "event": { "type": "content_block_stop", "index": 0 } }),
            ),
            line(
                json!({ "type": "stream_event", "event": { "type": "content_block_start", "index": 1, "content_block": { "type": "tool_use", "id": "tu1", "name": "mcp__edit__get_project" } } }),
            ),
            line(
                json!({ "type": "assistant", "message": { "content": [{ "type": "tool_use", "id": "tu1", "name": "mcp__edit__get_project", "input": { "project_id": "p", "detail": "full" } }] } }),
            ),
            line(
                json!({ "type": "user", "message": { "content": [{ "type": "tool_result", "tool_use_id": "tu1", "content": [{ "type": "text", "text": "ok" }] }] } }),
            ),
        ];
        for message in &messages {
            on_message(&mut chat, "p", &mut turn, message, 5);
        }
        assert_eq!(chat.thread.as_deref(), Some("s-1"));
        assert_eq!(chat.entries.len(), 2);
        assert_eq!(chat.entries[0].text, "Hello");
        assert_eq!(chat.entries[1].tool.as_deref(), Some("get_project"));
        assert_eq!(chat.entries[1].status.as_deref(), Some("done"));
        assert_eq!(chat.entries[1].text, "detail: full");
        assert_eq!(turn.tools, 1);
        assert_eq!(turn.succeeded, 1);
    }

    #[test]
    fn a_compaction_is_shown_with_its_sizes() {
        let mut chat = Chat::default();
        let mut turn = ClaudeTurn::new(7);
        on_message(
            &mut chat,
            "p",
            &mut turn,
            &json!({ "type": "system", "subtype": "status", "status": "compacting" }),
            1,
        );
        assert_eq!(chat.entries[0].status.as_deref(), Some("running"));
        on_message(
            &mut chat,
            "p",
            &mut turn,
            &json!({ "type": "system", "subtype": "compact_boundary", "compact_metadata": { "pre_tokens": 190_000 } }),
            2,
        );
        on_message(
            &mut chat,
            "p",
            &mut turn,
            &json!({ "type": "stream_event", "event": { "type": "message_start", "message": { "usage": { "input_tokens": 10, "cache_read_input_tokens": 30_000 } } } }),
            3,
        );
        assert_eq!(chat.entries.len(), 1);
        assert_eq!(
            chat.entries[0].detail.as_deref(),
            Some(r#"{"pre":190000,"post":30010}"#)
        );
    }
}
