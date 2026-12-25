//! `batch` (edit_tools.ts `runBatch`): tool calls one after another in one call, "$N" in an argument the id of the clip
//! call N added. A run of calls that only look (`SIDE_BY_SIDE`) with no "$N" in them goes three at a time; a slow tool
//! (`SLOW`) is refused inside a batch. One refused call stops the rest unless `keep_going`, and fails the batch with
//! its whole answer kept and summed up at the end (#109).

use std::collections::{BTreeSet, VecDeque};
use std::sync::Arc;

use futures_util::stream::{self, StreamExt};
use serde_json::{Map, Value};

use crate::mcp::registry::{Answer, Content, Failure, ToolCall};
use crate::App;

/// Tools that can't go in a batch: they take long, or run batches themselves.
const SLOW: [&str; 14] = [
    "build_edit_stage",
    "batch",
    "caption_speakers",
    "add_subtitles",
    "place_subtitles",
    "place_captions",
    "repack_subtitles",
    "watch_footage",
    "place_voiceovers",
    "collect_images",
    "transcribe",
    "find_leftover_text",
    "export",
    "wait",
];

/// Tools that only look (or each touch just their own clip) and take a while.
const SIDE_BY_SIDE: [&str; 16] = [
    "render_frame",
    "contact_sheet",
    "look_at_media",
    "measure_audio",
    "media_transcript",
    "find_in_footage",
    "read_transcript",
    "still_frame",
    "track_region",
    "case_articles",
    "case_files",
    "read_page",
    "read_youtube",
    "channel_videos",
    "search_youtube",
    "list_library",
];

type Outcome = Result<Vec<Content>, String>;

/// The clip an add_clip / add_text result names ("added clip c12").
pub fn added_clip(item: &Content) -> Option<String> {
    let Content::Text(said) = item else {
        return None;
    };
    let rest = said
        .strip_prefix("added clip ")
        .or_else(|| said.strip_prefix("added text clip "))?;
    rest.split_whitespace().next().map(str::to_owned)
}

/// "$N" with N a number.
fn ref_number(said: &str) -> Option<u64> {
    let digits = said.strip_prefix('$')?;
    let bare = digits.strip_prefix('+').unwrap_or(digits);
    if bare.is_empty() || !bare.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    bare.parse::<u64>()
        .ok()
        .filter(|value| *value <= 9_007_199_254_740_991)
}

/// Whether `value` holds a "$N" reference to an earlier call's clip.
pub fn has_refs(value: &Value) -> bool {
    match value {
        Value::String(said) => ref_number(said).is_some(),
        Value::Array(list) => list.iter().any(has_refs),
        Value::Object(fields) => fields.values().any(has_refs),
        _ => false,
    }
}

/// `value` with "$N" strings replaced by the clip call N added.
pub fn resolve_refs(value: &Value, added: &[Option<String>]) -> Result<Value, String> {
    Ok(match value {
        Value::String(said) => match ref_number(said) {
            None => value.clone(),
            Some(number) => {
                let earlier = usize::try_from(number)
                    .ok()
                    .and_then(|at| at.checked_sub(1))
                    .and_then(|at| added.get(at));
                match earlier {
                    None => return Err(format!("${number}: there's no earlier call {number}")),
                    Some(Some(clip)) => Value::String(clip.clone()),
                    Some(None) => return Err(format!("${number}: call {number} added no clip")),
                }
            }
        },
        Value::Array(list) => Value::Array(
            list.iter()
                .map(|item| resolve_refs(item, added))
                .collect::<Result<_, _>>()?,
        ),
        Value::Object(fields) => {
            let mut out = Map::new();
            for (key, item) in fields {
                out.insert(key.clone(), resolve_refs(item, added)?);
            }
            Value::Object(out)
        }
        other => other.clone(),
    })
}

fn spec_of(calls: &[Value], index: usize) -> Map<String, Value> {
    calls
        .get(index)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn tool_of(calls: &[Value], index: usize) -> String {
    let name = spec_of(calls, index)
        .get("tool")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    name.strip_prefix("mcp__edit__")
        .map_or(name.clone(), str::to_owned)
}

async fn run_one(
    app: Arc<App>,
    call: &ToolCall,
    name: String,
    args: Option<Value>,
    refs: Vec<Option<String>>,
) -> Outcome {
    if SLOW.contains(&name.as_str()) {
        return Err(format!("{name} can't run in a batch; call it on its own"));
    }
    let given = args.unwrap_or_else(|| Value::Object(Map::new()));
    let resolved = resolve_refs(&given, &refs)?;
    let args = match resolved {
        Value::Object(_) => resolved,
        _ => Value::Object(Map::new()),
    };
    crate::mcp::call(&app, &name, args, call.scope.clone(), call.caller.clone())
        .await
        .map_err(|failure| failure.message())
}

fn texts(content: &[Content]) -> Vec<String> {
    content
        .iter()
        .filter_map(|item| match item {
            Content::Text(text) => Some(text.clone()),
            Content::Image { .. } => None,
        })
        .collect()
}

pub async fn batch(call: ToolCall) -> Answer {
    let Some(calls) = call.args.get("calls").and_then(Value::as_array).cloned() else {
        return Err("calls must be a list".into());
    };
    let keep_going = call.flag("keep_going").unwrap_or(false);
    let mut added: Vec<Option<String>> = Vec::new();
    let mut content: Vec<Content> = Vec::new();
    let mut failures = 0usize;
    let mut ran: BTreeSet<usize> = BTreeSet::new();
    let independent = |index: usize| {
        SIDE_BY_SIDE.contains(&tool_of(&calls, index).as_str())
            && !spec_of(&calls, index).get("args").is_some_and(has_refs)
    };
    let mut ready: VecDeque<(usize, Outcome)> = VecDeque::new();
    let mut index = 0;
    while index < calls.len() {
        let name = tool_of(&calls, index);
        let result = if let Some((_, waiting)) = ready.pop_front() {
            waiting
        } else if independent(index) {
            // This call and the independent ones right after it, three at a time.
            let mut end = index;
            while end < calls.len() && independent(end) {
                end += 1;
            }
            let snapshot = added.clone();
            let results: Vec<Outcome> = stream::iter((index..end).map(|at| {
                run_one(
                    Arc::clone(&call.app),
                    &call,
                    tool_of(&calls, at),
                    spec_of(&calls, at).get("args").cloned(),
                    snapshot.clone(),
                )
            }))
            .buffered(3)
            .collect()
            .await;
            for (offset, outcome) in results.into_iter().enumerate() {
                ready.push_back((index + offset, outcome));
            }
            ready
                .pop_front()
                .map_or_else(|| Err("lost".to_owned()), |(_, outcome)| outcome)
        } else {
            run_one(
                Arc::clone(&call.app),
                &call,
                name.clone(),
                spec_of(&calls, index).get("args").cloned(),
                added.clone(),
            )
            .await
        };
        let label = format!("[{}] {name}: ", index + 1);
        ran.insert(index);
        index += 1;
        match result {
            Ok(answer) => {
                added.push(answer.iter().find_map(added_clip));
                for item in answer {
                    content.push(match item {
                        Content::Text(text) => Content::Text(format!("{label}{text}")),
                        image => image,
                    });
                }
            }
            Err(error) => {
                added.push(None);
                failures += 1;
                content.push(Content::Text(format!("{label}FAILED: {error}")));
                if !keep_going {
                    // Calls that already ran beside this one still report.
                    while let Some((at, outcome)) = ready.pop_front() {
                        ran.insert(at);
                        let said = match outcome {
                            Ok(answer) => texts(&answer).join(" "),
                            Err(error) => format!("FAILED: {error}"),
                        };
                        content.push(Content::Text(format!(
                            "[{}] {}: {said}",
                            at + 1,
                            tool_of(&calls, at)
                        )));
                        index = at + 1;
                    }
                    if index < calls.len() {
                        content.push(Content::Text(format!(
                            "stopped; calls {} to {} didn't run",
                            index + 1,
                            calls.len()
                        )));
                    }
                    break;
                }
            }
        }
    }
    if failures == 0 {
        return Ok(content);
    }
    let lines = texts(&content);
    let refusals: Vec<String> = lines
        .iter()
        .filter(|line| is_refusal(line))
        .map(|line| line.replacen(": FAILED: ", ": ", 1))
        .collect();
    let skipped = calls.len() - ran.len();
    let summary = format!(
        "{} applied, {} refused{}: {}",
        ran.len() - refusals.len(),
        refusals.len(),
        if skipped > 0 {
            format!(", {skipped} didn't run")
        } else {
            String::new()
        },
        refusals.join("; ")
    );
    // The whole answer goes back marked as an error, the summary last (registry.ts `Refused`).
    content.push(Content::Text(summary));
    Err(Failure::Refused(content))
}

/// "[N] tool: FAILED: …".
fn is_refusal(line: &str) -> bool {
    let Some(rest) = line.strip_prefix('[') else {
        return false;
    };
    let Some((number, after)) = rest.split_once("] ") else {
        return false;
    };
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    after
        .split_once(": FAILED: ")
        .is_some_and(|(tool, _)| !tool.contains(':'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn refs_resolve_to_the_clips_added() {
        let added = vec![Some("c4".to_owned()), None];
        assert_eq!(
            resolve_refs(&json!({"clip_id": "$1", "x": ["$+1", "$x"]}), &added),
            Ok(json!({"clip_id": "c4", "x": ["c4", "$x"]}))
        );
        assert_eq!(
            resolve_refs(&json!("$2"), &added),
            Err("$2: call 2 added no clip".to_owned())
        );
        assert_eq!(
            resolve_refs(&json!("$3"), &added),
            Err("$3: there's no earlier call 3".to_owned())
        );
        assert!(has_refs(&json!({"a": [1, "$12"]})));
        assert!(!has_refs(&json!({"a": "$"})));
        assert_eq!(
            added_clip(&Content::Text("added clip c9 on V2".into())),
            Some("c9".into())
        );
        assert!(is_refusal("[2] add_clip: FAILED: no such media"));
        assert!(!is_refusal("[2] add_clip: done"));
    }
}
