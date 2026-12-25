//! `build_edit_stage` (edit_stage.ts): one creative stage per call. The library sounds it names are fetched first,
//! three at a time; then the passes run in order through the same dispatcher as any call (so channel, caller and
//! project rules hold): the plan (`apply_edit_plan` at `base_rev`), each source's masks, subtitles (missing only),
//! levels (untouched only), each sound, and `review_edit` or `finish_edit`; last, a contact sheet of the chosen
//! review frames. Every pass done is kept and reported even when a later one fails, the failure saying how many
//! steps finished and where it stopped. A call with only `review_frames`/`finish` reviews the latest revision even
//! if `base_rev` is behind (a render upload may have raced it). One stage at a time per edit, or one a section
//! (`section`, the frames it's for: agent/sections.rs) while they don't overlap: a section's plan stays inside it, its
//! base_rev may be behind what the others saved since, and it's reviewed for what's in it alone.
//! A stage whose operations were refused is kept whole: the next call gives `fixes` (plan.rs) and the rest runs as given.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

use serde_json::{json, Map, Value};

use super::plan::Section;
use crate::mcp::registry::{Answer, Content, Failure, ToolCall};

const FIELDS: [&str; 11] = [
    "section",
    "base_rev",
    "operations",
    "fixes",
    "masks",
    "subtitles",
    "levels",
    "sounds",
    "review_frames",
    "finish",
    "project_id",
];
const REVIEW_ONLY: [&str; 5] = [
    "project_id",
    "base_rev",
    "section",
    "review_frames",
    "finish",
];

/// The stages running: their edits, and the section each is for.
static RUNNING: Mutex<Vec<(String, Option<Section>)>> = Mutex::new(Vec::new());

/// Each edit's (or section's, `Section::key`) last stage whose operations were refused: `fixes` runs it, its other
/// passes as they were given.
static REFUSED: LazyLock<Mutex<HashMap<String, Map<String, Value>>>> =
    LazyLock::new(Mutex::default);

/// Lets the edit run another stage when its stage ends, however it ends.
struct Running(String, Option<Section>);

impl Running {
    fn begin(project: &str, section: Option<Section>) -> Result<Self, String> {
        let mut running = RUNNING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let apart = |other: Option<Section>| {
            section
                .zip(other)
                .is_some_and(|(one, other)| one.end <= other.start || other.end <= one.start)
        };
        if let Some((_, other)) = running
            .iter()
            .find(|(edit, other)| edit == project && !apart(*other))
        {
            return Err(match other.filter(|_| section.is_some()) {
                Some(other) => format!(
                    "A stage is already running on frames {} to {}, part of this section.",
                    other.start, other.end
                ),
                None => "A stage is already running on this edit.".into(),
            });
        }
        running.push((project.to_owned(), section));
        Ok(Self(project.to_owned(), section))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut running = RUNNING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(at) = running
            .iter()
            .position(|(edit, section)| (edit, section) == (&self.0, &self.1))
        {
            running.swap_remove(at);
        }
    }
}

fn object(value: &Value, label: &str) -> Result<Map<String, Value>, String> {
    match value {
        Value::Object(fields) if !fields.contains_key("project_id") => Ok(fields.clone()),
        _ => Err(format!("{label} needs an object for this project")),
    }
}

fn list(value: Option<&Value>, label: &str) -> Result<Vec<Map<String, Value>>, String> {
    match value {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(i, item)| object(item, &format!("{label}[{i}]")))
            .collect(),
        Some(_) => Err(format!("{label} must be a list")),
    }
}

/// Repeated audit warnings can fill the agent's context: every value kept, the fields a group shares said once and
/// the rest as columns (edit_stage.ts `compactReport`). Anything not shaped so comes back as it was.
pub fn compact_report(text: &str) -> String {
    if !text.starts_with('{') {
        return text.to_owned();
    }
    let Ok(mut report) = serde_json::from_str::<Value>(text) else {
        return text.to_owned();
    };
    let Some(issues) = report
        .pointer("/audit/issues")
        .and_then(Value::as_array)
        .filter(|issues| !issues.is_empty())
        .cloned()
    else {
        return text.to_owned();
    };
    // Groups in first-seen order, keyed by kind and field names.
    let mut groups: Vec<(String, Vec<Map<String, Value>>)> = Vec::new();
    for issue in &issues {
        let Some(fields) = issue.as_object() else {
            return text.to_owned();
        };
        let Some(kind) = fields.get("kind").and_then(Value::as_str) else {
            return text.to_owned();
        };
        let key = format!(
            "{kind}\u{0}{}",
            fields.keys().cloned().collect::<Vec<_>>().join("\u{0}")
        );
        match groups.iter_mut().find(|(seen, _)| *seen == key) {
            Some((_, rows)) => rows.push(fields.clone()),
            None => groups.push((key, vec![fields.clone()])),
        }
    }
    let tables: Vec<Value> = groups
        .iter()
        .filter_map(|(_, rows)| {
            let first = rows.first()?;
            let columns: Vec<String> = first
                .keys()
                .filter(|key| rows.iter().any(|row| row.get(*key) != first.get(*key)))
                .cloned()
                .collect();
            let common: Map<String, Value> = first
                .iter()
                .filter(|(key, _)| !columns.contains(key))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            let table: Vec<Value> = rows
                .iter()
                .map(|row| {
                    Value::Array(
                        columns
                            .iter()
                            .map(|key| row.get(key).cloned().unwrap_or(Value::Null))
                            .collect(),
                    )
                })
                .collect();
            Some(json!({ "common": common, "columns": columns, "rows": table }))
        })
        .collect();
    if let Some(audit) = report.get_mut("audit").and_then(Value::as_object_mut) {
        audit.remove("issues");
        audit.insert("issue_count".into(), json!(issues.len()));
        audit.insert("issue_tables".into(), Value::Array(tables));
    }
    let compact = serde_json::to_string(&report).unwrap_or_default();
    if !compact.is_empty() && compact.len() < text.len() {
        compact
    } else {
        text.to_owned()
    }
}

fn rev_of(call: &ToolCall) -> Option<u64> {
    call.app.store.get(&call.project).map(|live| live.rev)
}

/// The library sounds named, each fetched once, three at a time (library.ts `prepareSounds`).
async fn prepare_sounds(call: &ToolCall, ids: &[String]) -> Result<(), String> {
    let mut unique: Vec<&String> = Vec::new();
    for id in ids {
        if !unique.contains(&id) {
            unique.push(id);
        }
    }
    let mut sounds = Vec::new();
    for id in unique {
        sounds.push(crate::library::find(&call.app, id).await?);
    }
    let work = sounds
        .into_iter()
        .map(|sound| {
            let app = std::sync::Arc::clone(&call.app);
            async move { crate::library::file(&app, &sound).await }
        })
        .collect();
    for one in crate::limited::ordered(work, 3).await {
        one?;
    }
    Ok(())
}

// Stage input uses JavaScript's Number.isSafeInteger. A JSON 1.0 is a
// whole number, but an integer beyond the caller's exact range is unsafe.
fn safe_index(value: &Value) -> Option<u64> {
    let n = crate::mcp::registry::int_of(value)?;
    u64::try_from(n)
        .ok()
        .filter(|n| *n <= 9_007_199_254_740_991)
}

fn review_frames(value: Option<&Value>) -> Result<Vec<u64>, String> {
    value
        .and_then(Value::as_array)
        .filter(|frames| (1..=24).contains(&frames.len()))
        .and_then(|frames| frames.iter().map(safe_index).collect())
        .ok_or_else(|| "Choose 1–24 review_frames in the resulting timeline".to_owned())
}

/// The stage kept for `fixes`, with what this call gives over it.
fn kept_with(call: &ToolCall) -> Result<Value, String> {
    let given = call.args.as_object().cloned().unwrap_or_default();
    if given.contains_key("operations") {
        return Err(
            "Give operations (a new stage) or fixes (to the one refused), not both.".into(),
        );
    }
    let mut stage = REFUSED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&Section::key(&call.project, Section::of(call)?))
        .cloned()
        .ok_or(
            "No refused stage is kept for this edit, or for this section of it. Give operations.",
        )?;
    stage.remove("operations");
    stage.extend(given);
    Ok(Value::Object(stage))
}

/// Keeps a stage whose operations never landed.
fn keep(call: &ToolCall, section: Option<Section>, operations: Option<&[Map<String, Value>]>) {
    let key = Section::key(&call.project, section);
    if let Some(operations) = operations {
        super::plan::keep(
            &key,
            operations.iter().cloned().map(Value::Object).collect(),
        );
    }
    REFUSED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key, call.args.as_object().cloned().unwrap_or_default());
}

pub async fn build_edit_stage(mut call: ToolCall) -> Answer {
    for key in call
        .args
        .as_object()
        .map(|fields| fields.keys())
        .into_iter()
        .flatten()
    {
        if !FIELDS.contains(&key.as_str()) {
            return Err(format!("Unknown stage field {key}. Nothing saved.").into());
        }
    }
    if call.arg("fixes").is_some() {
        call.args = kept_with(&call)?;
    }
    let section = Section::of(&call)?;
    let operations = list(call.args.get("operations"), "operations")?;
    let review_only = call
        .args
        .as_object()
        .is_some_and(|fields| fields.keys().all(|key| REVIEW_ONLY.contains(&key.as_str())));
    let base_rev = call.arg("base_rev").and_then(safe_index);
    let before = rev_of(&call);
    // Another section's stage may have saved since this one's agent read the edit: its plan says whether that matters.
    let read = |rev: u64| {
        section.is_some()
            && base_rev.is_some_and(|base| {
                call.app.mcp.shown(&call.project, base).is_some() && base <= rev
            })
    };
    let Some(before) = before
        .filter(|rev| base_rev.is_some() && (review_only || Some(*rev) == base_rev || read(*rev)))
    else {
        let current = before.map_or_else(|| "missing".to_owned(), |rev| rev.to_string());
        let mut why = format!(
            "Read get_edit_context again: base_rev must match the current revision ({current}). Nothing saved."
        );
        if !operations.is_empty() || call.arg("fixes").is_some() {
            keep(
                &call,
                section,
                (!operations.is_empty()).then_some(&operations),
            );
            why = format!("{why} {}.", super::plan::KEPT);
        }
        return Err(why.into());
    };
    let masks = list(call.args.get("masks"), "masks")?;
    let sounds = list(call.args.get("sounds"), "sounds")?;
    let mut ids = Vec::new();
    for sound in &sounds {
        match sound
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            Some(id) => ids.push(id.to_owned()),
            None => return Err("Every sound needs its library id".into()),
        }
    }
    if masks.iter().any(|mask| {
        !mask.get("media_id").is_some_and(Value::is_string)
            || !mask.get("masks").is_some_and(Value::is_array)
    }) {
        return Err("Each source needs media_id and its complete masks list".into());
    }
    let sources: HashSet<&str> = masks
        .iter()
        .filter_map(|mask| mask.get("media_id").and_then(Value::as_str))
        .collect();
    if sources.len() != masks.len() {
        return Err("Combine masks for each source into one list".into());
    }
    let frames = review_frames(call.arg("review_frames"))?;
    let finish = match call.args.get("finish") {
        None => false,
        Some(Value::Bool(finish)) => *finish,
        Some(_) => return Err("finish must be a boolean".into()),
    };
    if finish && section.is_some() {
        return Err("finish is the whole edit's, once every section is in it.".into());
    }
    // What a pass is told of the section, when the stage has one.
    let of_section = |mut args: Value| {
        if let (Some(section), Some(fields)) = (section, args.as_object_mut()) {
            fields.insert("section".into(), section.value());
        }
        args
    };
    let base = if section.is_some() {
        base_rev.unwrap_or(before)
    } else {
        before
    };
    let mut steps: Vec<(&str, Value)> = Vec::new();
    if !operations.is_empty() {
        steps.push((
            "apply_edit_plan",
            of_section(json!({ "base_rev": base, "operations": &operations })),
        ));
    } else if let Some(fixes) = call.arg("fixes") {
        steps.push((
            "apply_edit_plan",
            of_section(json!({ "base_rev": base, "fixes": fixes })),
        ));
    }
    for mask in masks {
        steps.push(("media_masks", Value::Object(mask)));
    }
    if let Some(subtitles) = call.args.get("subtitles") {
        let mut subtitles = object(subtitles, "subtitles")?;
        subtitles.insert("missing_only".into(), Value::Bool(true));
        steps.push(("add_subtitles", Value::Object(subtitles)));
    }
    if let Some(levels) = call.args.get("levels") {
        let mut levels = object(levels, "levels")?;
        levels.insert("only_untouched".into(), Value::Bool(true));
        steps.push(("level_footage", Value::Object(levels)));
    }
    for sound in sounds {
        steps.push(("add_from_library", Value::Object(sound)));
    }
    steps.push((
        if finish { "finish_edit" } else { "review_edit" },
        of_section(json!({})),
    ));

    let mut output: Vec<Content> = Vec::new();
    if section.is_none() && Some(before) != base_rev {
        output.push(Content::Text(format!(
            "Reviewing current revision {before} instead of requested {}. Recheck that the selected frames still cover your intended shots.",
            base_rev.unwrap_or_default()
        )));
    }
    let _running = Running::begin(&call.project, section)?;
    let mut step = 0usize;
    let ran = run(
        &call,
        section,
        &steps,
        &frames,
        before,
        &mut output,
        &mut step,
    )
    .await;
    match ran {
        Ok(sheet) => {
            output.extend(sheet);
            Ok(output)
        }
        Err(failure) => {
            let stopped = steps.get(step).map_or("visual review", |(tool, _)| *tool);
            if stopped == "apply_edit_plan" {
                keep(
                    &call,
                    section,
                    (!operations.is_empty()).then_some(&operations),
                );
            }
            let message = format!(
                "{step} of {} steps completed. Stopped at {stopped}: {}. Check the current edit before retrying only unfinished work.",
                steps.len(),
                failure.message()
            );
            let mut content = vec![Content::Text(message)];
            content.extend(output);
            if let Failure::Refused(refused) = failure {
                content.extend(refused);
            }
            Err(Failure::Refused(content))
        }
    }
}

/// One pass, through the dispatcher as the agent's own call would go.
async fn in_tool(call: &ToolCall, tool: &str, args: Value) -> Answer {
    Box::pin(crate::mcp::call(
        &call.app,
        tool,
        args,
        Some(call.project.clone()),
        call.caller.clone(),
    ))
    .await
}

/// Whether the edit is still as it was at `rev`: all of it, or a section's stage's own part.
fn still(call: &ToolCall, section: Option<Section>, rev: u64) -> bool {
    let Some(now) = call.app.store.get(&call.project) else {
        return false;
    };
    now.rev == rev
        || section.is_some_and(|section| {
            call.app
                .mcp
                .shown(&call.project, rev)
                .is_some_and(|then| !section.changed(&then.project, &now.project))
        })
}

#[allow(clippy::too_many_arguments)]
async fn run(
    call: &ToolCall,
    section: Option<Section>,
    steps: &[(&str, Value)],
    frames: &[u64],
    before: u64,
    output: &mut Vec<Content>,
    step: &mut usize,
) -> Answer {
    let ids: Vec<String> = steps
        .iter()
        .filter(|(tool, _)| *tool == "add_from_library")
        .filter_map(|(_, args)| args.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    if !ids.is_empty() {
        prepare_sounds(call, &ids).await?;
    }
    // A section's plan is held to what changed since it was read as it's applied.
    if section.is_none() && rev_of(call) != Some(before) {
        return Err("Project changed while preparing sounds. Read get_edit_context again.".into());
    }
    for (tool, args) in steps {
        let response = in_tool(call, tool, args.clone()).await?;
        if matches!(*tool, "review_edit" | "finish_edit") {
            let reported = match response.first() {
                Some(Content::Text(report)) => serde_json::from_str::<Value>(report)
                    .ok()
                    .and_then(|report| report.get("rev").and_then(Value::as_u64)),
                _ => None,
            };
            if !reported.is_some_and(|rev| still(call, section, rev)) {
                return Err(
                    "The edit changed during the audit. Review the latest revision.".into(),
                );
            }
        }
        for item in response {
            output.push(match item {
                Content::Text(said) => {
                    Content::Text(format!("[{}] {tool}: {}", *step + 1, compact_report(&said)))
                }
                image => image,
            });
        }
        *step += 1;
    }
    let live = super::common::live(&call.app, &call.project)?;
    if section.is_some() {
        call.app.mcp.show_agent(&live, true);
    }
    let duration = u64::try_from(live.project.duration()).unwrap_or(0);
    if frames.iter().any(|frame| *frame >= duration) {
        return Err("A review frame is past the resulting timeline. Review the saved changes at valid frames.".into());
    }
    let fps = live.project.fps();
    #[allow(clippy::cast_precision_loss)]
    let times: Vec<f64> = frames
        .iter()
        .map(|frame| (*frame as f64 + 0.5) / fps)
        .collect();
    let sheet = in_tool(call, "contact_sheet", json!({ "times": times })).await?;
    if !sheet
        .iter()
        .any(|item| matches!(item, Content::Image { .. }))
    {
        return Err("No review image returned. Inspect the saved changes again.".into());
    }
    if !still(call, section, live.rev) {
        return Err("Timeline changed during review. Recheck the current revision.".into());
    }
    Ok(sheet)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_stage_inputs_are_refused_before_running_any_pass() {
        assert!(list(None, "operations").unwrap().is_empty());
        assert!(list(Some(&Value::Null), "operations").is_err());
        assert!(list(Some(&json!([{"project_id": "other"}])), "masks").is_err());
        assert_eq!(review_frames(Some(&json!([0, 1.0, 2]))), Ok(vec![0, 1, 2]));
        for invalid in [
            json!([]),
            json!([-1]),
            json!([0.5]),
            json!([9007199254740992_u64]),
            json!(vec![1; 25]),
        ] {
            assert!(review_frames(Some(&invalid)).is_err());
        }
    }

    #[test]
    fn repeated_audit_issues_are_said_once_per_group() {
        let report = json!({
            "rev": 4,
            "audit": { "issues": [
                { "kind": "gap", "track": "V1", "at": 10, "note": "a long gap between two clips on the main track" },
                { "kind": "gap", "track": "V1", "at": 20, "note": "a long gap between two clips on the main track" },
                { "kind": "gap", "track": "V1", "at": 30, "note": "a long gap between two clips on the main track" },
            ] }
        })
        .to_string();
        let compact: Value = serde_json::from_str(&compact_report(&report)).unwrap_or_default();
        assert_eq!(compact.pointer("/audit/issue_count"), Some(&json!(3)));
        assert_eq!(
            compact.pointer("/audit/issue_tables/0/columns"),
            Some(&json!(["at"]))
        );
        assert_eq!(
            compact.pointer("/audit/issue_tables/0/rows"),
            Some(&json!([[10], [20], [30]]))
        );
        assert_eq!(
            compact.pointer("/audit/issue_tables/0/common/track"),
            Some(&json!("V1"))
        );
        assert_eq!(compact_report("added clip c1"), "added clip c1");
    }
}
