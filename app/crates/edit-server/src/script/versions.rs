//! A footage script's versions, as Repack keeps them (script/versions.ts): every save records the cut as it then
//! stood, the same author's edits within ten minutes merged into one version, each with who made it and a line
//! saying what changed. Restoring one saves it as the script again, itself a new version. Kept beside the script
//! (`versions/index.json` and `versions/<id>.json`, compact JSON), so they sync with it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::files::{now_ms, write_atomic};
use crate::transcribe::uuid;

/// Edits by one author this close together are one version.
const MERGE_MS: u64 = 10 * 60_000;
/// Versions kept; the oldest go first.
const KEPT: usize = 200;

/// A script's cut as a version keeps it: `{clips, corrections, heading}`.
pub fn snapshot_of(script: &Value) -> Value {
    json!({
        "clips": script.get("clips").cloned().unwrap_or_else(|| json!([])),
        "corrections": script.get("corrections").cloned().filter(Value::is_object).unwrap_or_else(|| json!({})),
        "heading": script.get("heading").cloned().unwrap_or(Value::Null),
    })
}

fn folder(dir: &Path) -> PathBuf {
    dir.join("versions")
}

pub fn list(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(folder(dir).join("index.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| match value {
            Value::Array(versions) => Some(versions),
            _ => None,
        })
        .unwrap_or_default()
}

fn hex_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|char| char.is_ascii_hexdigit() || char == '-')
}

/// A version's snapshot.
pub fn read(dir: &Path, id: &str) -> Result<Value, String> {
    if !hex_id(id) {
        return Err("Unknown version.".to_owned());
    }
    let text = std::fs::read_to_string(folder(dir).join(format!("{id}.json")))
        .map_err(|_| "That version is missing.".to_owned())?;
    let snapshot: Value =
        serde_json::from_str(&text).map_err(|_| "That version could not be read.".to_owned())?;
    if !snapshot.is_object() {
        return Err("That version could not be read.".to_owned());
    }
    Ok(json!({
        "clips": snapshot.get("clips").cloned().unwrap_or(Value::Null),
        "corrections": snapshot.get("corrections").cloned().filter(|one| !one.is_null()).unwrap_or_else(|| json!({})),
        "heading": snapshot.get("heading").cloned().unwrap_or(Value::Null),
    }))
}

fn clips(snapshot: &Value) -> &[Value] {
    snapshot
        .get("clips")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn is_cut_in(clip: &Value) -> bool {
    clip.get("kind").and_then(Value::as_str) == Some("cut-in")
}

fn id_of(clip: &Value) -> String {
    clip.get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn ms(clip: &Value, field: &str) -> String {
    match clip.get(field) {
        Some(Value::Number(number)) => number.to_string(),
        _ => "undefined".to_owned(),
    }
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// What changed between two cuts, in a line, as Repack's version list says it.
pub fn summary(before: &Value, after: &Value) -> String {
    let footage = |snapshot: &Value| -> (Vec<String>, HashMap<String, String>) {
        let mut order = Vec::new();
        let mut ranges = HashMap::new();
        for clip in clips(snapshot).iter().filter(|clip| !is_cut_in(clip)) {
            let id = id_of(clip);
            if !ranges.contains_key(&id) {
                order.push(id.clone());
            }
            ranges.insert(id, format!("{}-{}", ms(clip, "startMs"), ms(clip, "endMs")));
        }
        (order, ranges)
    };
    let cues = |snapshot: &Value| -> (Vec<String>, HashMap<String, String>) {
        let mut order = Vec::new();
        let mut said = HashMap::new();
        for clip in clips(snapshot).iter().filter(|clip| is_cut_in(clip)) {
            let id = id_of(clip);
            if !said.contains_key(&id) {
                order.push(id.clone());
            }
            said.insert(
                id,
                clip.get("narration")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            );
        }
        (order, said)
    };
    let notes = |snapshot: &Value| -> usize {
        clips(snapshot)
            .iter()
            .map(|clip| {
                clip.get("notes")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len)
            })
            .sum()
    };
    let (was_order, was) = footage(before);
    let (now_order, now) = footage(after);
    let (said_order, said) = cues(before);
    let (says_order, says) = cues(after);
    let mut parts: Vec<String> = Vec::new();
    let kept = now_order.iter().filter(|id| was.contains_key(*id)).count();
    if !was.is_empty() && !now.is_empty() && kept == 0 {
        parts.push("Rebuilt the cut".to_owned());
    } else {
        let added = now_order.iter().filter(|id| !was.contains_key(*id)).count();
        let removed = was_order.iter().filter(|id| !now.contains_key(*id)).count();
        let trimmed = now_order
            .iter()
            .filter(|id| {
                was.get(*id)
                    .is_some_and(|range| Some(range) != now.get(*id))
            })
            .count();
        let order = |snapshot: &Value| -> Vec<String> {
            clips(snapshot)
                .iter()
                .map(id_of)
                .filter(|id| was.contains_key(id) && now.contains_key(id))
                .collect()
        };
        if added > 0 {
            parts.push(format!("{} added", plural(added, "clip", "clips")));
        }
        if removed > 0 {
            parts.push(format!("{} removed", plural(removed, "clip", "clips")));
        }
        if trimmed > 0 {
            parts.push(format!("{} trimmed", plural(trimmed, "clip", "clips")));
        }
        if order(before) != order(after) {
            parts.push("clips moved".to_owned());
        }
    }
    let written = says_order
        .iter()
        .filter(|id| {
            let text = says.get(*id).map_or("", String::as_str);
            !text.trim().is_empty() && said.get(*id).map_or("", String::as_str).trim().is_empty()
        })
        .count();
    let rewritten = says_order
        .iter()
        .filter(|id| {
            said.get(*id)
                .is_some_and(|was| !was.trim().is_empty() && Some(was) != says.get(*id))
        })
        .count();
    let cut = said_order
        .iter()
        .filter(|id| !says.contains_key(*id))
        .count();
    if written > 0 {
        parts.push(format!("wrote {}", plural(written, "cut-in", "cut-ins")));
    }
    if rewritten > 0 {
        parts.push(format!(
            "rewrote {}",
            plural(rewritten, "cut-in", "cut-ins")
        ));
    }
    if cut > 0 {
        parts.push(format!("{} removed", plural(cut, "cut-in", "cut-ins")));
    }
    let (n0, n1) = (notes(before), notes(after));
    if n1 > n0 {
        parts.push(format!("{} added", plural(n1 - n0, "comment", "comments")));
    } else if n0 > n1 {
        parts.push(format!(
            "{} deleted",
            plural(n0 - n1, "comment", "comments")
        ));
    }
    let corrections = |snapshot: &Value| -> Map<String, Value> {
        snapshot
            .get("corrections")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    };
    if corrections(before) != corrections(after) {
        parts.push("spelling fixed".to_owned());
    }
    let heading = |snapshot: &Value| snapshot.get("heading").cloned().unwrap_or(Value::Null);
    if heading(before) != heading(after) {
        parts.push("heading changed".to_owned());
    }
    if parts.is_empty() {
        return "No change to the cut".to_owned();
    }
    let line = parts.join(" · ");
    let mut chars = line.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => line,
    }
}

/// Who made a save: the producer, Claude, or the edit made from the script.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Author {
    You,
    Claude,
    Edit,
}

impl Author {
    fn name(self) -> &'static str {
        match self {
            Self::You => "you",
            Self::Claude => "claude",
            Self::Edit => "edit",
        }
    }
}

/// Records a save: `before` as the script was, `after` as it is now. Never fails a save.
pub fn keep(dir: &Path, author: Author, before: &Value, after: &Value) {
    let _ = record(
        dir,
        author.name(),
        &snapshot_of(before),
        &snapshot_of(after),
        None,
    );
}

/// Records a restore of the version made at `restored`, never merged with another.
pub fn keep_restored(dir: &Path, before: &Value, after: &Value, restored: u64) {
    let _ = record(
        dir,
        "you",
        &snapshot_of(before),
        &snapshot_of(after),
        Some(restored),
    );
}

/// Records `ours`, a Mac's version of the script the cloud overtook before it got there, as a version of its own
/// beside the cloud's: restorable from the list like any other. `line` says whose it was.
pub fn keep_overtaken(dir: &Path, ours: &Value, line: &str) -> bool {
    (|| -> std::io::Result<()> {
        let root = folder(dir);
        std::fs::create_dir_all(&root)?;
        let mut versions = list(dir);
        let id = uuid();
        write_atomic(
            &root.join(format!("{id}.json")),
            ours.to_string().as_bytes(),
        )?;
        versions.push(json!({"id": id, "at": now_ms(), "author": "kept", "summary": line}));
        trim(&root, &mut versions);
        write_atomic(
            &root.join("index.json"),
            Value::Array(versions).to_string().as_bytes(),
        )
    })()
    .is_ok()
}

/// Puts back the "Not synced" versions (`kept`, read before a pull) that the cloud's index it brought left out.
pub fn carry_kept(dir: &Path, kept: &[Value]) {
    if kept.is_empty() {
        return;
    }
    let mut versions = list(dir);
    let have: HashSet<String> = versions.iter().map(id_of).collect();
    let back: Vec<Value> = kept
        .iter()
        .filter(|version| {
            let id = id_of(version);
            !have.contains(&id) && folder(dir).join(format!("{id}.json")).is_file()
        })
        .cloned()
        .collect();
    if back.is_empty() {
        return;
    }
    versions.extend(back);
    versions.sort_by(|a, b| {
        let at = |one: &Value| one.get("at").and_then(Value::as_f64).unwrap_or(0.0);
        at(a).total_cmp(&at(b))
    });
    let _ = write_atomic(
        &folder(dir).join("index.json"),
        Value::Array(versions).to_string().as_bytes(),
    );
}

fn record(
    dir: &Path,
    author: &str,
    before: &Value,
    after: &Value,
    restored: Option<u64>,
) -> std::io::Result<()> {
    let root = folder(dir);
    std::fs::create_dir_all(&root)?;
    let put = |id: &str, snapshot: &Value| {
        write_atomic(
            &root.join(format!("{id}.json")),
            snapshot.to_string().as_bytes(),
        )
    };
    let mut versions = list(dir);
    let now = now_ms();
    // The first recorded edit keeps the script as it was before it too.
    if versions.is_empty() && !clips(before).is_empty() {
        let id = uuid();
        put(&id, before)?;
        versions.push(json!({"id": id, "at": now.saturating_sub(1), "author": "before", "summary": "Before the first recorded edit"}));
    }
    let merge = versions.last().is_some_and(|last| {
        restored.is_none()
            && last.get("author").and_then(Value::as_str) == Some(author)
            && last.get("restored").is_none()
            && last
                .get("at")
                .and_then(Value::as_f64)
                .is_some_and(|at| (now as f64) - at < MERGE_MS as f64)
    });
    let last_id = versions.last().map(id_of);
    if merge {
        let base_id = versions
            .last()
            .and_then(|last| last.get("base"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let base = base_id
            .and_then(|base| read(dir, &base).ok())
            .unwrap_or_else(|| before.clone());
        let line = summary(&base, after);
        if let Some(last) = versions.last_mut().and_then(Value::as_object_mut) {
            let id = last
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            put(&id, after)?;
            last.insert("at".to_owned(), json!(now));
            last.insert("summary".to_owned(), json!(line));
        }
    } else {
        let id = uuid();
        put(&id, after)?;
        let mut version = Map::new();
        version.insert("id".to_owned(), json!(id));
        version.insert("at".to_owned(), json!(now));
        version.insert("author".to_owned(), json!(author));
        version.insert(
            "summary".to_owned(),
            json!(if restored.is_none() {
                summary(before, after)
            } else {
                "Restored an earlier version".to_owned()
            }),
        );
        if let Some(base) = last_id {
            version.insert("base".to_owned(), json!(base));
        }
        if let Some(restored) = restored {
            version.insert("restored".to_owned(), json!(restored));
        }
        versions.push(Value::Object(version));
    }
    trim(&root, &mut versions);
    write_atomic(
        &root.join("index.json"),
        Value::Array(versions).to_string().as_bytes(),
    )
}

/// The oldest versions past KEPT go; a Mac's version kept from an overtake ("kept") never does.
fn trim(root: &Path, versions: &mut Vec<Value>) {
    let kept_kind = |version: &Value| version.get("author").and_then(Value::as_str) == Some("kept");
    let mut over = versions
        .iter()
        .filter(|version| !kept_kind(version))
        .count()
        .saturating_sub(KEPT);
    let mut at = 0;
    while over > 0 && at < versions.len() {
        if versions.get(at).is_some_and(kept_kind) {
            at += 1;
            continue;
        }
        let gone = versions.remove(at);
        let _ = std::fs::remove_file(root.join(format!("{}.json", id_of(&gone))));
        over -= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_is_said_as_repack_says_it() {
        let before = json!({"clips": [{"id": "a", "startMs": 0, "endMs": 10}, {"id": "c", "kind": "cut-in", "startMs": 0, "endMs": 3000, "narration": ""}], "corrections": {}, "heading": null});
        let after = json!({"clips": [{"id": "a", "startMs": 0, "endMs": 8}, {"id": "b", "startMs": 20, "endMs": 30}, {"id": "c", "kind": "cut-in", "startMs": 0, "endMs": 3000, "narration": "Hi"}], "corrections": {"w1": "x"}, "heading": "New"});
        assert_eq!(
            summary(&before, &after),
            "1 clip added · 1 clip trimmed · wrote 1 cut-in · spelling fixed · heading changed"
        );
        assert_eq!(summary(&before, &before), "No change to the cut");
    }
}
