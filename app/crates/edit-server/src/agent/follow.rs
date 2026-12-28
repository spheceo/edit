//! One Claude Code turn's messages onto its chat as they stream in (agent.ts `onClaudeMessage`): the session's id
//! kept (so the next turn resumes it), compactions shown as they happen and how much they took off, the answer's text
//! as it's written (an entry per text block, `delta` events between), thinking shown as on or off, each tool call as
//! a row (running, then done or failed with its arguments and, for a teaching call, its answer).

use crate::fields::Fields as _;
use std::collections::HashMap;

use serde_json::{json, Value};

use super::chat::{self, failed_text, summarize_args, take_chars, Chat, Entry};
use crate::claude;

/// A compaction under way or done: its chat line, and its size before and after (tokens).
#[derive(Clone, Debug, Default)]
pub struct Compaction {
    pub id: String,
    pub pre: Option<u64>,
    pub post: Option<u64>,
    pub open: bool,
}

#[derive(Debug)]
enum Block {
    Thinking,
    Text { id: String, at: usize },
}

/// Keep the display row and the one policy decision needed for the reply.
/// Full arguments can be large, and the stream no longer needs a JSON copy.
#[derive(Debug)]
struct Tool {
    row: Entry,
    keep: bool,
}

fn tool_name(block: &Value) -> String {
    claude::tool_name(block.string("name").unwrap_or("tool"))
}

impl Tool {
    fn start(id: &str, tool: String, args: &Value) -> Self {
        let mut row = Entry::new(format!("claude-tool-{id}"), "tool", summarize_args(args))
            .with_status("running");
        row.detail = Some(chat::stable(args, true));
        let keep = keeps_answer(&tool, args);
        row.tool = Some(tool);
        Self { row, keep }
    }

    fn finish(&self, block: &Value, failed: bool) -> Entry {
        let mut entry = self
            .row
            .clone()
            .with_status(if failed { "failed" } else { "done" });
        if failed || self.keep {
            let said = claude::result_text(block.child("content"));
            if failed {
                let why = failed_text(entry.tool.as_deref().unwrap_or_default(), &said);
                let explanation = if why.is_empty() {
                    "The tool failed"
                } else {
                    why
                };
                entry.text = take_chars(explanation, 300);
            }
            if self.keep && !said.is_empty() {
                entry.result = Some(take_chars(&said, 4000));
            }
        }
        entry
    }
}

/// A turn's state as its messages come in.
#[derive(Debug, Default)]
pub struct ClaudeTurn {
    /// When it started (ms): its entries' ids are made from it.
    pub started: u64,
    /// The current model call's content blocks, by index: their kind and chat entry.
    blocks: HashMap<i64, Block>,
    pub calls: u64,
    pub tools: u64,
    pub succeeded: usize,
    by_use_id: HashMap<String, Tool>,
    pub compaction: Option<Compaction>,
    pub compactions: u64,
}

impl ClaudeTurn {
    fn compacting(&mut self) -> &mut Compaction {
        if self.compaction.as_ref().is_some_and(|one| !one.open) {
            self.compaction = None;
        }
        self.compaction.get_or_insert_with(|| {
            self.compactions += 1;
            Compaction {
                id: format!("claude-compact-{}-{}", self.started, self.compactions),
                open: true,
                ..Compaction::default()
            }
        })
    }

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
    save_entry(chat, key, given, now).0
}

fn save_entry(chat: &mut Chat, key: &str, mut given: Entry, now: u64) -> (Value, usize) {
    let at = chat
        .entries
        .iter()
        .position(|one| one.id == given.id)
        .unwrap_or(chat.entries.len());
    let old = chat.entries.get_mut(at);
    given.at = old.as_deref().map_or(now, |one| one.at);
    given.updated = now;
    let event = agent_event(key, "entry", json!({"entry":given}));
    if let Some(old) = old {
        *old = given;
    } else {
        chat.entries.push(given);
    }
    (event, at)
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
    if message.string("parent_tool_use_id").is_some() {
        return done;
    }
    let kind = message.text("type");
    match kind {
        "system" => system(chat, key, turn, message, now, &mut done),
        "stream_event" => stream(chat, key, turn, message, now, &mut done),
        "assistant" => {
            for block in message
                .child("message")
                .items("content")
                .iter()
                .filter(|block| block.text("type") == "tool_use")
            {
                let Some(id) = block.string("id") else {
                    continue;
                };
                let name = turn
                    .by_use_id
                    .get(id)
                    .and_then(|known| known.row.tool.clone())
                    .unwrap_or_else(|| tool_name(block));
                let call = Tool::start(id, name, block.get("input").unwrap_or(&json!({})));
                if !chat
                    .entries
                    .iter()
                    .any(|one| one.id == call.row.id && one.settled())
                {
                    done.events.push(upsert(chat, key, call.row.clone(), now));
                }
                turn.by_use_id.insert(id.to_owned(), call);
            }
        }
        "user" => {
            let Some(blocks) = message.child("message").array("content") else {
                return done;
            };
            for block in blocks
                .iter()
                .filter(|one| one.text("type") == "tool_result")
            {
                let Some(tool) = block
                    .string("tool_use_id")
                    .and_then(|id| turn.by_use_id.get(id))
                else {
                    continue;
                };
                let failed = block.is_true("is_error");
                if !failed {
                    turn.succeeded += 1;
                }
                done.events
                    .push(upsert(chat, key, tool.finish(block, failed), now));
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
    fn bare(name: &str) -> &str {
        name.rsplit("__").next().unwrap_or_default()
    }
    let known = |name: &str| TEACHING.contains(&bare(name));
    known(tool)
        || (bare(tool) == "batch"
            && args
                .items("calls")
                .iter()
                .any(|call| call.string("tool").is_some_and(known)))
}

fn system(
    chat: &mut Chat,
    key: &str,
    turn: &mut ClaudeTurn,
    message: &Value,
    now: u64,
    done: &mut Done,
) {
    let subtype = message.text("subtype");
    match subtype {
        "init" => {
            if let Some(session) = message.string("session_id") {
                if chat.thread.as_deref() != Some(session) {
                    chat.thread = Some(session.to_owned());
                    done.save = true;
                }
            }
        }
        "status" if message.string("status") == Some("compacting") => {
            // Shown as it happens, then how much it took off.
            let id = turn.compacting().id.clone();
            let entry = Entry::new(id, "compact", "").with_status("running");
            done.events.push(upsert(chat, key, entry, now));
        }
        "status"
            if turn.compaction.as_ref().is_some_and(|one| one.open)
                && message.string("compact_result") == Some("failed") =>
        {
            if let Some(compaction) = turn.compaction.take() {
                let said = take_chars(message.text("compact_error"), 300);
                let entry = Entry::new(compaction.id, "compact", said).with_status("failed");
                done.events.push(upsert(chat, key, entry, now));
            }
        }
        "compact_boundary" => {
            let meta = message.child("compact_metadata");
            let pre = meta.unsigned("pre_tokens");
            let post = meta.unsigned("post_tokens");
            done.log = Some(format!(
                "{key}: Claude Code compacted the conversation ({} → {} tokens)",
                pre.map_or_else(|| "?".to_owned(), |one| one.to_string()),
                post.map_or_else(|| "?".to_owned(), |one| one.to_string())
            ));
            let compaction = turn.compacting();
            compaction.open = false;
            compaction.pre = pre;
            compaction.post = post;
            done.events
                .push(upsert(chat, key, compact_entry(compaction), now));
            done.save = true;
        }
        "api_retry" => {
            let said = message
                .get("error")
                .unwrap_or_else(|| message.child("error_status"));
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
    let event = message.child("event");
    let index = event.signed("index").unwrap_or(-1);
    match event.text("type") {
        "message_start" => {
            turn.calls += 1;
            turn.blocks.clear();
            // A compaction that didn't say its size after: the first call after it reads that much.
            if let Some(compaction) = turn.compaction.as_mut() {
                if !compaction.open && compaction.post.is_none() {
                    let usage = event.child("message").child("usage");
                    let read: u64 = [
                        "input_tokens",
                        "cache_creation_input_tokens",
                        "cache_read_input_tokens",
                    ]
                    .iter()
                    .map(|name| usage.unsigned(name).unwrap_or(0))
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
            let block = event.child("content_block");
            match block.text("type") {
                "text" => {
                    let id = format!("claude-{}-{}-{index}", turn.started, turn.calls);
                    let (event, at) = save_entry(
                        chat,
                        key,
                        Entry::new(id.clone(), "assistant", block.text("text")),
                        now,
                    );
                    turn.blocks.insert(index, Block::Text { id, at });
                    done.events.push(event);
                }
                "thinking" | "redacted_thinking" => {
                    turn.blocks.insert(index, Block::Thinking);
                    done.events
                        .push(agent_event(key, "thinking", json!({"active":true})));
                }
                "tool_use" => {
                    let Some(id) = block.string("id") else { return };
                    let tool = Tool::start(id, tool_name(block), &json!({}));
                    turn.blocks.remove(&index);
                    turn.tools += 1;
                    done.events.push(upsert(chat, key, tool.row.clone(), now));
                    turn.by_use_id.insert(id.to_owned(), tool);
                }
                _ => {}
            }
        }
        "content_block_delta" => {
            let delta = event.child("delta");
            let Some(Block::Text { id, at }) = turn.blocks.get(&index) else {
                return;
            };
            if delta.text("type") != "text_delta" {
                return;
            }
            let Some(text) = delta.string("text") else {
                return;
            };
            // Most tokens belong to the same row. A chat can be reloaded
            // during a turn, so trust its position only while the id matches.
            if let Some(found) = chat.entries.get_mut(*at).filter(|one| one.id == *id) {
                found.text.push_str(text);
            } else if let Some(found) = chat.entries.iter_mut().find(|one| one.id == *id) {
                found.text.push_str(text);
            }
            done.events
                .push(agent_event(key, "delta", json!({ "id": id, "text": text })));
        }
        "content_block_stop" => match turn.blocks.get(&index) {
            Some(Block::Thinking) => {
                done.events
                    .push(agent_event(key, "thinking", json!({ "active": false })));
            }
            Some(Block::Text { id, .. }) => {
                if let Some(found) = chat.entries.iter_mut().find(|one| one.id == *id) {
                    if found.text.contains("![") {
                        done.pictures = Some(id.clone());
                    }
                    found.updated = now;
                    done.events
                        .push(agent_event(key, "entry", json!({"entry":found})));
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
    fn streaming_finds_its_entry_again_after_a_reload_and_keeps_teaching_replies() {
        let mut chat = Chat::default();
        let mut turn = ClaudeTurn::new(5);
        let stream = |event: Value| json!({"type":"stream_event","event":event});
        let start = stream(
            json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":"one"}}),
        );
        on_message(&mut chat, "p", &mut turn, &start, 10);
        chat.entries
            .insert(0, Entry::new("other".to_owned(), "user", "Another message"));
        let delta = stream(
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":" two"}}),
        );
        on_message(&mut chat, "p", &mut turn, &delta, 11);
        let stop = stream(json!({"type":"content_block_stop","index":1}));
        assert!(on_message(&mut chat, "p", &mut turn, &stop, 12).save);
        assert_eq!(chat.entries[0].text, "Another message");
        assert_eq!(chat.entries[1].text, "one two");
        assert_eq!((chat.entries[1].at, chat.entries[1].updated), (10, 12));
        let batch = json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"b","name":"mcp__edit__batch","input":{"calls":[{"tool":"remember"}]}}]}});
        let answer = json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b","is_error":true,"content":"First saved.\nSecond failed."}]}});
        on_message(&mut chat, "p", &mut turn, &batch, 13);
        on_message(&mut chat, "p", &mut turn, &answer, 14);
        assert!(on_message(&mut chat, "p", &mut turn, &batch, 15)
            .events
            .is_empty());
        let entry = &chat.entries[2];
        assert_eq!(entry.text, "Second failed.");
        assert_eq!(
            entry.result.as_deref(),
            Some("First saved.\nSecond failed.")
        );
        assert_eq!(entry.status.as_deref(), Some("failed"));
        assert_eq!((entry.at, entry.updated), (13, 14));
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
