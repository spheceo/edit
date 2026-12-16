//! The turn Claude is working on in a script's job, as the chat shows it (script/live.ts): what it has said, its
//! reasoning and the tools it ran, in the order they happened. Claude's stream (`asking`) records into the job's one;
//! the page reads it with the job's status while it runs (`shown`), and the chat keeps the tools and how long it
//! worked with the answer (`worked`).

use serde_json::{json, Map, Value};

use super::store;
use crate::files::now_ms;

#[derive(Clone, Debug, Default)]
pub struct Turn {
    text: String,
    /// Tools run with no words between them, and where in the answer they happened: `{at, calls}`.
    trace: Vec<(usize, Vec<Value>)>,
    started: u64,
    thinking: String,
    /// Stays set through a redacted block that sends no text.
    thinking_on: bool,
    thoughts: Vec<(usize, String)>,
}

fn clipped(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_owned();
    }
    format!(
        "{}…",
        text.chars()
            .take(most.saturating_sub(3))
            .collect::<String>()
    )
}

/// A tool's own input in one line while it runs: the prompt or the words, not the whole argument object.
fn input_detail(input: &Value) -> Option<String> {
    let said = ["prompt", "text", "title"]
        .iter()
        .find_map(|field| input.get(*field).and_then(Value::as_str))?;
    let line = said.trim().lines().next().unwrap_or_default().trim();
    (!line.is_empty()).then(|| clipped(line, 120))
}

/// What a tool's answer says of itself, for its row: its first sentence, short; nothing for data.
fn detail_of(result: &str) -> Option<String> {
    let line = result.trim().lines().next().unwrap_or_default().trim();
    if line.is_empty() || line.starts_with(['{', '[']) {
        return None;
    }
    let end = line
        .char_indices()
        .zip(line.chars().skip(1))
        .find(|((_, char), next)| ".!?".contains(*char) && next.is_whitespace())
        .map_or(line.len(), |((at, char), _)| at + char.len_utf8());
    let first = line.get(..end).unwrap_or(line);
    Some(clipped(
        first.strip_suffix(':').unwrap_or(first).trim(),
        120,
    ))
}

impl Turn {
    pub fn begin() -> Self {
        Self {
            started: now_ms(),
            ..Self::default()
        }
    }

    fn said(&mut self, words: &str) {
        let words = words.trim();
        if words.is_empty() {
            return;
        }
        if !self.text.is_empty() {
            self.text.push_str("\n\n");
        }
        self.text.push_str(words);
    }

    fn tool(&mut self, id: &str, name: &str, detail: Option<String>) {
        let mut call = json!({ "id": id, "tool": name, "label": "", "state": "running" });
        if let Some(detail) = detail {
            store::object(&mut call).insert("detail".to_owned(), json!(detail));
        }
        let at = self.text.len();
        match self.trace.last_mut() {
            Some((last, calls)) if *last >= at => calls.push(call),
            _ => self.trace.push((at, vec![call])),
        }
    }

    fn settled(&mut self, id: &str, failed: bool, said: &str) {
        let known = self
            .trace
            .iter_mut()
            .flat_map(|(_, calls)| calls)
            .find(|call| store::text(call, "id") == id);
        if let Some(call) = known {
            let fields = store::object(call);
            fields.insert(
                "state".to_owned(),
                json!(if failed { "error" } else { "done" }),
            );
            if let Some(detail) = detail_of(said) {
                fields.insert("detail".to_owned(), json!(detail));
            }
        }
    }

    fn keep_thought(&mut self, words: &str) {
        let words = clipped(words.trim(), 4_000);
        let thought = (self.text.len(), words);
        if !thought.1.is_empty() && self.thoughts.last() != Some(&thought) {
            self.thoughts.push(thought);
        }
    }

    /// One message of Claude Code's stream.
    pub fn hear(&mut self, message: &Value) {
        let blocks = || {
            message
                .pointer("/message/content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        };
        match store::text(message, "type") {
            "stream_event" if message.get("parent_tool_use_id").is_none_or(Value::is_null) => {
                let event = message.get("event").unwrap_or(&Value::Null);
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
                let carried =
                    blocks().any(|block| !store::text(block, "thinking").trim().is_empty());
                if !carried {
                    self.keep_thought(&streamed);
                }
                for block in blocks() {
                    match store::text(block, "type") {
                        "thinking" => self.keep_thought(store::text(block, "thinking")),
                        "text" => self.said(store::text(block, "text")),
                        "tool_use" => {
                            let name = store::text(block, "name");
                            self.tool(
                                store::text(block, "id"),
                                name.strip_prefix("mcp__script__").unwrap_or(name),
                                block.get("input").and_then(input_detail),
                            );
                        }
                        _ => {}
                    }
                }
            }
            "user" => {
                for block in blocks().filter(|one| store::text(one, "type") == "tool_result") {
                    let said =
                        crate::claude::result_text(block.get("content").unwrap_or(&Value::Null));
                    let failed = block.get("is_error") == Some(&json!(true));
                    self.settled(store::text(block, "tool_use_id"), failed, &said);
                }
            }
            _ => {}
        }
    }

    fn groups(&self) -> Vec<Value> {
        self.trace
            .iter()
            .map(|(at, calls)| json!({ "at": at, "calls": calls }))
            .collect()
    }

    /// The turn for the page while it runs: `{text, trace, parts}`, `parts` its words, reasoning and tools in order (a
    /// reasoning block still being written last).
    pub fn shown(&self) -> Value {
        let mut marks: Vec<(usize, usize, Value)> = Vec::new();
        for (index, (at, text)) in self.thoughts.iter().enumerate() {
            let part = json!({ "kind": "thinking", "text": text, "active": false });
            marks.push((*at, index * 2, part));
        }
        for (index, (at, calls)) in self.trace.iter().enumerate() {
            let part = json!({ "kind": "tools", "calls": calls });
            marks.push((*at, index * 2 + 1, part));
        }
        marks.sort_by_key(|(at, order, _)| (*at, *order));
        let mut parts: Vec<Value> = Vec::new();
        let mut from = 0;
        let words = |from: usize, to: usize, parts: &mut Vec<Value>| {
            let said = self.text.get(from..to).unwrap_or_default().trim();
            if !said.is_empty() {
                parts.push(json!({ "kind": "text", "text": said }));
            }
        };
        for (at, _, part) in marks {
            let at = at.clamp(from, self.text.len());
            words(from, at, &mut parts);
            parts.push(part);
            from = at;
        }
        words(from, self.text.len(), &mut parts);
        let pending = self.thinking.trim();
        if self.thinking_on || !pending.is_empty() {
            parts.push(json!({ "kind": "thinking", "text": pending, "active": true }));
        }
        json!({ "text": self.text, "trace": self.groups(), "parts": parts })
    }

    /// An answer's work for the chat: the tools Claude ran in one block (what it said between them isn't kept), how long
    /// it worked, and that it stopped before finishing when it `failed`.
    pub fn worked(&self, failed: bool) -> Map<String, Value> {
        let mut calls: Vec<Value> = self
            .trace
            .iter()
            .flat_map(|(_, calls)| calls)
            .cloned()
            .collect();
        for call in &mut calls {
            if store::text(call, "state") == "running" {
                let state = if failed { "error" } else { "done" };
                store::object(call).insert("state".to_owned(), json!(state));
            }
        }
        let mut out = Map::new();
        if !calls.is_empty() {
            out.insert("trace".to_owned(), json!([{ "at": 0, "calls": calls }]));
        }
        out.insert(
            "workedMs".to_owned(),
            json!(now_ms().saturating_sub(self.started)),
        );
        if failed {
            out.insert("partial".to_owned(), json!(true));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            .map(|part| store::text(part, "kind"))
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
