//! The turn Claude is working on in a script's job, as the chat shows it (script/live.ts): what it has said, its
//! reasoning and the tools it ran, in the order they happened. Claude's stream (`asking`) records into the job's one;
//! the page reads it with the job's status while it runs (`shown`), and the chat keeps the tools and how long it
//! worked with the answer (`worked`).

use crate::fields::{Fields as _, WriteFields as _};
use serde_json::{json, Map, Value};

use super::store;
use crate::team_turn::{Call, Live};

#[derive(Clone, Debug, Default)]
pub struct Turn {
    live: Live,
    thinking: String,
    /// Stays set through a redacted block that sends no text.
    thinking_on: bool,
    thoughts: Vec<(usize, String)>,
}

/// Scripts show calls in the text, while Ideas and Thumbnails keep a flat
/// list. The live state and the tool summaries are the same.
fn script_call(call: &Call, finished: Option<bool>) -> Value {
    let state = match (call.state, finished) {
        ("running", Some(true)) => "error",
        ("running", Some(false)) => "done",
        (state, _) => state,
    };
    let mut row = json!({"id":call.id,"tool":call.tool,"label":"","state":state});
    store::object(&mut row).put_some("detail", call.detail.as_ref());
    row
}

impl Turn {
    pub fn begin() -> Self {
        Self {
            live: Live::new(),
            ..Self::default()
        }
    }

    fn keep_thought(&mut self, words: &str) {
        let words = edit_formats::ellipsize(words.trim(), 4000, 3997);
        let thought = (self.live.text.len(), words);
        if !thought.1.is_empty() && self.thoughts.last() != Some(&thought) {
            self.thoughts.push(thought);
        }
    }

    /// One message of Claude Code's stream.
    pub fn hear(&mut self, message: &Value) {
        let blocks = message.child("message").items("content");
        match message.text("type") {
            "stream_event" if message.child("parent_tool_use_id").is_null() => {
                let event = message.child("event");
                let kind = event
                    .pointer("/content_block/type")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if matches!(kind, "thinking" | "redacted_thinking") {
                    self.thinking_on = true;
                }
                if let Some(more) = event.pointer("/delta/thinking").and_then(Value::as_str) {
                    self.thinking_on = true;
                    self.thinking.push_str(more);
                    let over = self.thinking.chars().count().saturating_sub(8_000);
                    if over > 0 {
                        self.thinking = self.thinking.chars().skip(over).collect();
                    }
                }
            }
            "assistant" => {
                // The reply has the reasoning's text: the stream's copy is dropped and each block kept where it
                // happened. Without it (redacted), what the stream sent is kept, ahead of this reply's words.
                let streamed = std::mem::take(&mut self.thinking);
                self.thinking_on = false;
                let carried = blocks
                    .iter()
                    .any(|block| !block.text("thinking").trim().is_empty());
                if !carried {
                    self.keep_thought(&streamed);
                }
                for block in blocks {
                    if block.text("type") == "thinking" {
                        self.keep_thought(block.text("thinking"));
                    } else {
                        self.live.assistant(block);
                    }
                }
            }
            "user" => self.live.results(blocks, false),
            _ => {}
        }
    }

    /// The turn for the page while it runs: `{text, trace, parts}`, `parts` its words, reasoning and tools in order (a
    /// reasoning block still being written last).
    pub fn shown(&self) -> Value {
        let mut marks: Vec<(usize, usize, Value)> = Vec::new();
        for (index, (at, text)) in self.thoughts.iter().enumerate() {
            let part = json!({ "kind": "thinking", "text": text, "active": false });
            marks.push((*at, index * 2, part));
        }
        let mut trace = Vec::new();
        for (index, group) in self.live.calls.chunk_by(|a, b| a.at == b.at).enumerate() {
            let Some(first) = group.first() else { continue };
            let calls: Vec<_> = group.iter().map(|call| script_call(call, None)).collect();
            let part = json!({"kind":"tools","calls":calls});
            marks.push((first.at, index * 2 + 1, part));
            trace.push(json!({"at":first.at,"calls":calls}));
        }
        marks.sort_by_key(|(at, order, _)| (*at, *order));
        let mut parts: Vec<Value> = Vec::new();
        let mut from = 0;
        let words = |from: usize, to: usize, parts: &mut Vec<Value>| {
            let said = self.live.text.get(from..to).unwrap_or_default().trim();
            if !said.is_empty() {
                parts.push(json!({ "kind": "text", "text": said }));
            }
        };
        for (at, _, part) in marks {
            let at = at.clamp(from, self.live.text.len());
            words(from, at, &mut parts);
            parts.push(part);
            from = at;
        }
        words(from, self.live.text.len(), &mut parts);
        let pending = self.thinking.trim();
        if self.thinking_on || !pending.is_empty() {
            parts.push(json!({ "kind": "thinking", "text": pending, "active": true }));
        }
        json!({ "text": self.live.text, "trace": trace, "parts": parts })
    }

    /// An answer's work for the chat: the tools Claude ran in one block (what it said between them isn't kept), how long
    /// it worked, and that it stopped before finishing when it `failed`.
    pub fn worked(&self, failed: bool) -> Map<String, Value> {
        let calls: Vec<Value> = self
            .live
            .calls
            .iter()
            .map(|call| script_call(call, Some(failed)))
            .collect();
        let mut out = Map::new();
        if !calls.is_empty() {
            out.put("trace", json!([{ "at": 0, "calls": calls }]));
        }
        out.put(
            "workedMs",
            json!(crate::team_docs::now()
                .saturating_sub(self.live.started_at)
                .max(0)),
        );
        if failed {
            out.put("partial", true);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_and_tool_statuses_match_the_other_chats_even_with_replays_and_late_replies() {
        let mut script = Turn::begin();
        let mut team = Live::new();
        let call = json!({"type":"tool_use","id":"a","name":"mcp__script__open","input":{"title":"First"}});
        let messages = [
            json!({"type":"assistant","message":{"content":[{"type":"text","text":"🎞️"},call]}}),
            json!({"type":"assistant","message":{"content":[call,{"type":"tool_use","id":"b","name":"mcp__script__list"}]}}),
            json!({"type":"assistant","message":{"content":[{"type":"text","text":"After."},{"type":"tool_use","id":"c","name":"mcp__script__pending"}]}}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b","is_error":true,"content":"Couldn't open. Try later."},{"type":"tool_result","tool_use_id":"a","content":"[1, 2]"}]}}),
        ];
        for message in messages {
            team.note(&message);
            script.hear(&message);
        }
        let shown = script.shown();
        assert_eq!(shown["text"], team.text);
        assert_eq!(shown["trace"][0]["at"], "🎞️".len());
        let tools = team.tools();
        assert_eq!(tools.len(), 3);
        let kept = script.worked(true);
        for (row, tool) in kept["trace"][0]["calls"]
            .as_array()
            .unwrap()
            .iter()
            .zip(&tools)
        {
            assert_eq!(row["tool"], tool["name"]);
            assert_eq!(row.get("detail"), tool.get("detail"));
        }
        assert_eq!(tools[0]["detail"], "First");
        assert_eq!(tools[1]["detail"], "Couldn't open.");
        assert_eq!(tools[1]["state"], "error");
        assert_eq!(shown["trace"][1]["calls"][0]["state"], "running");
        assert_eq!(kept["trace"][0]["calls"][2]["state"], "error");
        assert_eq!(
            script.worked(false)["trace"][0]["calls"][2]["state"],
            "done"
        );
    }

    #[test]
    fn a_turn_shows_its_words_reasoning_and_tools_in_order_and_keeps_its_tools() {
        let mut turn = Turn::begin();
        turn.hear(&json!({ "type": "assistant", "message": { "content": [
            { "type": "thinking", "thinking": "Where does it open?" },
            { "type": "text", "text": "Reading it." },
            { "type": "tool_use", "id": "t1", "name": "mcp__script__set_outline", "input": { "title": "Open" } },
        ] } }));
        assert_eq!(turn.shown()["parts"][2]["calls"][0]["state"], "running");
        turn.hear(&json!({ "type": "user", "message": { "content": [
            { "type": "tool_result", "tool_use_id": "t1", "content": [{ "type": "text", "text": "Outline set: 6 sections. End your turn now." }] },
        ] } }));
        turn.hear(&json!({ "type": "stream_event", "event": { "type": "content_block_delta", "delta": { "type": "thinking_delta", "thinking": "Now the end" } } }));
        let shown = turn.shown();
        let kinds: Vec<&str> = shown["parts"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|part| part.text("kind"))
            .collect();
        assert_eq!(kinds, ["thinking", "text", "tools", "thinking"]);
        assert_eq!(
            shown["parts"][2]["calls"][0]["detail"],
            "Outline set: 6 sections."
        );
        assert_eq!(shown["parts"][3]["active"], true);
        let kept = turn.worked(false);
        assert_eq!(kept["trace"][0]["calls"][0]["tool"], "set_outline");
        assert!(kept.get("partial").is_none());
    }
}
