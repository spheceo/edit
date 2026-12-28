//! Time spent working on an edit (edit_time.ts). Read only timing metadata,
//! skipping chat bodies and tool results even in very long conversations.

use edit_formats::JoinText as _;
use std::collections::HashMap;
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
struct Chat {
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    kind: Option<String>,
    tool: Option<String>,
    #[serde(default)]
    at: Value,
    #[serde(default)]
    updated: Value,
}

fn ms(value: &Value) -> u64 {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .unwrap_or(0)
}

#[derive(Default)]
struct EditTime {
    worked: u64,
    longest: u64,
    turns: usize,
    last_at: u64,
    tool_ms: u64,
    tools: Vec<(String, u64, usize)>,
}

/// A turn starts with a user message (also automatic follow-ups). Count
/// simultaneous calls once for wall time and independently for each tool.
fn edit_time(entries: &[Entry]) -> EditTime {
    let mut time = EditTime::default();
    let mut spans = Vec::new();
    let mut indexes: HashMap<&str, usize> = HashMap::new();
    for turn in entries.chunk_by(|_, next| next.kind.as_deref() != Some("user")) {
        let [first, _, ..] = turn else { continue };
        let start = ms(&first.at);
        let end = turn
            .iter()
            .map(|e| ms(&e.at).max(ms(&e.updated)))
            .max()
            .unwrap_or(0);
        if end <= start {
            continue;
        }
        time.worked = time.worked.saturating_add(end - start);
        time.longest = time.longest.max(end - start);
        time.turns += 1;
        time.last_at = time.last_at.max(start);
        for entry in turn {
            let (Some("tool"), Some(name)) = (entry.kind.as_deref(), entry.tool.as_deref()) else {
                continue;
            };
            let at = ms(&entry.at);
            let until = at.max(ms(&entry.updated));
            spans.push((at, until));
            let index = indexes.entry(name).or_insert_with(|| {
                time.tools.push((name.to_owned(), 0, 0));
                time.tools.len() - 1
            });
            if let Some((_, spent, calls)) = time.tools.get_mut(*index) {
                *spent = spent.saturating_add(until - at);
                *calls += 1;
            }
        }
    }
    spans.sort_unstable();
    let mut covered = 0;
    for (start, end) in spans {
        time.tool_ms += end.saturating_sub(start.max(covered));
        covered = covered.max(end);
    }
    time.tools
        .sort_by_key(|(_, spent, _)| std::cmp::Reverse(*spent));
    time
}

#[allow(clippy::cast_precision_loss)]
fn human(ms: u64) -> String {
    crate::diag::human(ms as f64)
}

pub(super) fn report_lines(chats: Vec<(String, String, PathBuf)>, now: u64) -> Vec<String> {
    let mut lines = Vec::new();
    for (id, name, path) in chats {
        let Ok(file) = std::fs::File::open(path) else {
            continue;
        };
        let Ok(chat) = serde_json::from_reader::<_, Chat>(std::io::BufReader::new(file)) else {
            continue;
        };
        let time = edit_time(&chat.entries);
        if time.turns == 0 || now.saturating_sub(time.last_at) > 7 * 86_400_000 {
            continue;
        }
        let tools = time
            .tools
            .iter()
            .take(4)
            .map(|(tool, spent, calls)| format!("{tool} {} ×{calls}", human(*spent)))
            .join_text(", ");
        let mut line = format!(
            "{id} \"{name}\": {} over {} turn(s), the longest {}, tools {}, the model the rest",
            human(time.worked),
            time.turns,
            human(time.longest),
            human(time.tool_ms)
        );
        if !tools.is_empty() {
            line.push_str(&format!(" ({tools})"));
        }
        lines.push((time.last_at, line));
    }
    lines.sort_by_key(|(start, _)| std::cmp::Reverse(*start));
    lines.into_iter().map(|(_, line)| line).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_time_excludes_idle_turns_and_counts_overlap_once() {
        let chat: Chat = serde_json::from_value(serde_json::json!({"entries":[
            {"kind":"user","at":0},
            {"kind":"tool","tool":"add_subtitles","at":1,"updated":4},
            {"kind":"tool","tool":"map_view","at":5,"updated":7},
            {"kind":"tool","tool":"map_view","at":5,"updated":6},
            {"kind":"assistant","at":20},
            {"kind":"user","at":"80"},
            {"kind":"tool","tool":"add_subtitles","at":81,"updated":"83"},
            {"kind":"assistant","at":90},
            {"kind":"user","at":200}
        ]}))
        .unwrap();
        let t = edit_time(&chat.entries);
        assert_eq!(
            (t.worked, t.turns, t.longest, t.tool_ms, t.last_at),
            (30, 2, 20, 7, 80)
        );
        assert_eq!(
            t.tools,
            vec![
                ("add_subtitles".to_owned(), 5, 2),
                ("map_view".to_owned(), 3, 2)
            ]
        );
    }
}
