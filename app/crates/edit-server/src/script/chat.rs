//! The conversation with the editor on a footage script (script/chat.ts): what the producer asked and what Claude
//! answered, kept beside the script (`chat.json`, pretty-printed, the last 80 turns) so it survives a reload, syncs
//! with the script and goes back to Claude as context on the next request. A turn's live work (the tools Claude ran,
//! how long it worked) is added by the job that writes it (Slice 7b).

use std::path::Path;

use serde_json::{json, Map, Value};

use crate::files::{now_ms, write_atomic};

/// Turns kept, and how many recent ones go back to Claude.
const KEPT: usize = 80;
pub const SENT: usize = 20;

/// What the chat shows for a build's own last read: Edit's request, not the producer's.
pub const FRESH_EYES: &str = "Fresh eyes: the final read.";

/// What the chat shows for a review's notes being fixed: Edit's request, not the producer's.
pub const REVIEW_FIX: &str = "Apply the review's feedback.";

/// Whether an answer's tools read the review's notes (what it says may be the reviewers' words).
pub fn pulled_feedback(turn: &Value) -> bool {
    turn.get("trace")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|group| group.get("calls").and_then(Value::as_array))
        .flatten()
        .any(|call| call.get("tool").and_then(Value::as_str) == Some("pull_feedback"))
}

pub fn read(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(dir.join("chat.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| match value {
            Value::Array(mut turns) => {
                // Nightly 143 used user/assistant. Both the chat UI and the
                // next revision must recognize who made each request.
                for turn in &mut turns {
                    match role_of(turn) {
                        "user" => turn["role"] = json!("producer"),
                        "assistant" => turn["role"] = json!("editor"),
                        _ => {}
                    }
                }
                Some(turns)
            }
            _ => None,
        })
        .unwrap_or_default()
}

fn write(dir: &Path, turns: &[Value]) -> std::io::Result<()> {
    let kept = turns
        .get(turns.len().saturating_sub(KEPT)..)
        .unwrap_or(turns);
    let text = serde_json::to_string_pretty(kept).map_err(std::io::Error::other)?;
    write_atomic(&dir.join("chat.json"), text.as_bytes())
}

/// A turn, as `add` makes it; `extra` (the job's trace, its time) goes in beside it.
pub fn turn(
    role: &str,
    text: &str,
    cost_usd: Option<f64>,
    failed: bool,
    files: &[String],
) -> Value {
    let mut turn = Map::new();
    turn.insert("role".to_owned(), json!(role));
    turn.insert("text".to_owned(), json!(text.trim()));
    turn.insert("at".to_owned(), json!(now_ms()));
    if let Some(cost) = cost_usd {
        turn.insert("costUsd".to_owned(), json!(cost));
    }
    if failed {
        turn.insert("failed".to_owned(), json!(true));
    }
    if !files.is_empty() {
        turn.insert("files".to_owned(), json!(files));
    }
    Value::Object(turn)
}

/// Adds a turn; a failed write never fails the work (the conversation is a record).
pub fn add(dir: &Path, turn: Value) {
    let mut turns = read(dir);
    turns.push(turn);
    let _ = write(dir, &turns);
}

fn role_of(turn: &Value) -> &str {
    turn.get("role").and_then(Value::as_str).unwrap_or("")
}

fn failed(turn: &Value) -> bool {
    turn.get("failed").and_then(Value::as_bool) == Some(true)
}

/// The producer's request, said once: a job carried on after a restart (`resumed`) said it already when it was cut
/// off, so it isn't said again when it's still the last thing in the chat (or only failures came after it).
pub fn asked(dir: &Path, text: &str, resumed: bool, files: &[String]) {
    let turns = if resumed { read(dir) } else { Vec::new() };
    if let Some(at) = turns.iter().rposition(|turn| role_of(turn) == "producer") {
        let same = turns
            .get(at)
            .and_then(|turn| turn.get("text"))
            .and_then(Value::as_str)
            == Some(text.trim());
        if same && turns.iter().skip(at + 1).all(failed) {
            return;
        }
    }
    add(dir, turn("producer", text, None, false, files));
}

/// Claude's answer asking to start the script over, waiting for the producer; an earlier ask still waiting is
/// declined.
pub fn ask_reset(dir: &Path, text: &str, cost_usd: Option<f64>) -> std::io::Result<()> {
    let mut turns: Vec<Value> = read(dir)
        .into_iter()
        .map(|mut turn| {
            if turn.get("reset").and_then(Value::as_str) == Some("pending") {
                if let Some(fields) = turn.as_object_mut() {
                    fields.insert("reset".to_owned(), json!("declined"));
                }
            }
            turn
        })
        .collect();
    let mut asking = turn("editor", text, cost_usd, false, &[]);
    if let Some(fields) = asking.as_object_mut() {
        fields.insert("reset".to_owned(), json!("pending"));
    }
    turns.push(asking);
    write(dir, &turns)
}

/// The producer's answer to the waiting ask.
pub fn settle_reset(dir: &Path, accepted: bool) -> Result<(), String> {
    let mut turns = read(dir);
    let Some(turn) = turns
        .iter_mut()
        .rev()
        .find(|turn| turn.get("reset").and_then(Value::as_str) == Some("pending"))
    else {
        return Err("Claude hasn't asked to start over.".to_owned());
    };
    if let Some(fields) = turn.as_object_mut() {
        fields.insert(
            "reset".to_owned(),
            json!(if accepted { "accepted" } else { "declined" }),
        );
    }
    write(dir, &turns).map_err(|error| error.to_string())
}

/// Starts the conversation again; the script's edits stay.
pub fn clear(dir: &Path) {
    let _ = std::fs::remove_file(dir.join("chat.json"));
}

/// The recent conversation, as context for Claude.
pub fn recent(dir: &Path) -> String {
    recent_from(&read(dir))
}

pub(super) fn recent_from(turns: &[Value]) -> String {
    turns
        .get(turns.len().saturating_sub(SENT)..)
        .unwrap_or(&[])
        .iter()
        .map(|turn| {
            format!(
                "{}: {}",
                if role_of(turn) == "producer" {
                    "Producer"
                } else {
                    "Editor"
                },
                turn.get("text").and_then(Value::as_str).unwrap_or("")
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}
