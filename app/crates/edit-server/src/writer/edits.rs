//! The producer's own edits to a footage script (script/edits.ts), each a saved revision and a version: the
//! timeline, a respelled word, the heading, the title, a restored version, a proposed rewrite accepted or declined,
//! and starting over. Each is refused with "This script changed. Reload it." when the script moved on since the
//! revision the page saw.

use std::collections::HashSet;
use std::path::Path;

use serde_json::{json, Map, Value};

use super::store::{self, is_cut_in, text};
use super::versions::{self, Author};
use super::{chat, Writer};
use crate::files::now_ms;
use crate::http::error::{bad, ApiResult};

const CHANGED: &str = "This script changed. Reload it.";

fn has_control(text: &str) -> bool {
    text.chars().any(char::is_control)
}

fn number(value: &Value, field: &str) -> Option<f64> {
    value.get(field).and_then(Value::as_f64)
}

/// Timeline items stay in the order given (a hook plays footage from anywhere); refused when one is malformed.
pub fn check_clips(clips: Vec<Value>, duration_ms: f64) -> ApiResult<Vec<Value>> {
    if clips.len() > 500 {
        return Err(bad("Too many clips."));
    }
    let mut seen = HashSet::new();
    for clip in &clips {
        let id = clip.get("id").and_then(Value::as_str);
        let bad_id = id.is_none_or(|id| {
            id.is_empty()
                || id.encode_utf16().count() > 80
                || id
                    .chars()
                    .any(|char| char.is_whitespace() || char.is_control())
                || seen.contains(id)
        });
        if let Some(id) = id {
            seen.insert(id.to_owned());
        }
        let (start, end) = (number(clip, "startMs"), number(clip, "endMs"));
        let bad_range = match (start, end) {
            (Some(start), Some(end)) => {
                end <= start || (!is_cut_in(clip) && duration_ms > 0.0 && end > duration_ms)
            }
            _ => true,
        };
        if bad_id || bad_range {
            return Err(bad("A clip has invalid boundaries."));
        }
        let notes = clip
            .get("notes")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let bad_note = |note: &Value| {
            let text = note.get("text").and_then(Value::as_str);
            let id = note.get("id").and_then(Value::as_str);
            let anchor_bad = note.get("anchor").is_some_and(|anchor| {
                let start = number(anchor, "start").unwrap_or(f64::NAN);
                let end = number(anchor, "end").unwrap_or(f64::NAN);
                let quote = anchor.get("quote").and_then(Value::as_str).unwrap_or("");
                start >= end
                    || end > 200_000.0
                    || start.is_nan()
                    || end.is_nan()
                    || quote.is_empty()
                    || quote.chars().count() > 6_000
            });
            text.is_none_or(|text| text.trim().is_empty() || text.chars().count() > 2_000)
                || id.is_none_or(|id| id.is_empty() || id.encode_utf16().count() > 80)
                || anchor_bad
        };
        if notes.len() > 50 || notes.iter().any(bad_note) {
            return Err(bad(
                "A timestamp holds up to 50 comments of up to 2,000 characters.",
            ));
        }
        match clip.get("kind") {
            None => {
                if clip.get("narration").is_some()
                    || clip.get("narrationRole").is_some()
                    || clip.get("reuse").is_some()
                {
                    return Err(bad("Only a cut-in holds narration."));
                }
            }
            Some(Value::String(kind)) if kind == "cut-in" => {
                if text(clip, "narration").chars().count() > 6_000 {
                    return Err(bad("A cut-in holds at most 6,000 characters."));
                }
                if let Some(role) = clip.get("narrationRole") {
                    if !matches!(role.as_str(), Some("intro" | "bridge" | "conclusion")) {
                        return Err(bad("Unknown narration role."));
                    }
                }
            }
            Some(_) => return Err(bad("Unknown timeline item.")),
        }
    }
    Ok(clips)
}

/// The proposals still waiting: those whose cut-in still says what they'd rewrite (revise.ts `settle`).
pub fn settle(clips: &[Value], proposals: &[Value]) -> Vec<Value> {
    proposals
        .iter()
        .filter(|proposal| {
            clips.iter().any(|clip| {
                text(clip, "id") == text(proposal, "cutIn")
                    && text(clip, "narration").trim() == text(proposal, "before").trim()
            })
        })
        .cloned()
        .collect()
}

fn proposals(script: &Value) -> Vec<Value> {
    script
        .get("proposals")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn fields(script: &mut Value) -> &mut Map<String, Value> {
    store::object(script)
}

fn revision_of(script: &Value) -> f64 {
    number(script, "revision").unwrap_or(0.0)
}

/// Moves a script's revision on and stamps the change.
pub fn bump(script: &mut Value) {
    let revision = script.get("revision").and_then(Value::as_i64).unwrap_or(0) + 1;
    let fields = fields(script);
    fields.insert("revision".to_owned(), json!(revision));
    fields.insert("updatedAt".to_owned(), json!(now_ms()));
}

/// A save of the producer's: refused when the script moved on since `revision`; recorded as a version.
fn edit(
    writer: &Writer,
    data: &Path,
    id: &str,
    revision: Option<f64>,
    change: impl FnOnce(&mut Value) -> ApiResult<()>,
    author: Author,
) -> ApiResult<Value> {
    let dir = store::script_dir(data, id)?;
    let mut script = store::read(&dir)?;
    if revision.is_some_and(|revision| revision_of(&script) != revision) {
        return Err(bad(CHANGED));
    }
    let before = script.clone();
    change(&mut script)?;
    bump(&mut script);
    writer.write(&dir, &script)?;
    versions::keep(&dir, author, &before, &script);
    Ok(script)
}

fn duration(script: &Value) -> f64 {
    number(script, "durationMs").unwrap_or(0.0)
}

pub fn save_clips(
    writer: &Writer,
    data: &Path,
    id: &str,
    revision: f64,
    clips: Vec<Value>,
) -> ApiResult<Value> {
    edit(
        writer,
        data,
        id,
        Some(revision),
        |script| {
            let clips = check_clips(clips, duration(script))?;
            let waiting = settle(&clips, &proposals(script));
            let fields = fields(script);
            fields.insert("clips".to_owned(), Value::Array(clips));
            fields.insert("proposals".to_owned(), Value::Array(waiting));
            Ok(())
        },
        Author::You,
    )
}

/// Respells a transcript word, or puts it back with an empty text; its timing never changes.
pub fn correct_word(
    writer: &Writer,
    data: &Path,
    id: &str,
    revision: f64,
    word: &str,
    given: &str,
) -> ApiResult<Value> {
    edit(
        writer,
        data,
        id,
        Some(revision),
        |script| {
            let found = store::words(script)
                .iter()
                .find(|item| text(item, "id") == word)
                .map(|item| text(item, "text").to_owned())
                .ok_or_else(|| bad("That word is not in the transcript."))?;
            let given = given.trim();
            if given.chars().count() > 200 {
                return Err(bad("Keep the word under 200 characters."));
            }
            let mut corrections = script
                .get("corrections")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            if given.is_empty() || given == found {
                corrections.remove(word);
            } else {
                corrections.insert(word.to_owned(), json!(given));
            }
            fields(script).insert("corrections".to_owned(), Value::Object(corrections));
            Ok(())
        },
        Author::You,
    )
}

/// The producer's own heading in place of the generated one; empty puts the generated one back.
pub fn set_heading(
    writer: &Writer,
    data: &Path,
    id: &str,
    revision: f64,
    heading: &str,
) -> ApiResult<Value> {
    edit(
        writer,
        data,
        id,
        Some(revision),
        |script| {
            let given = heading.trim();
            if given.chars().count() > 300 || has_control(given) {
                return Err(bad("Keep the heading to one line of up to 300 characters."));
            }
            let fields = fields(script);
            if given.is_empty() {
                fields.remove("heading");
            } else {
                fields.insert("heading".to_owned(), json!(given));
            }
            Ok(())
        },
        Author::You,
    )
}

pub fn rename(writer: &Writer, data: &Path, id: &str, title: &str) -> ApiResult<Value> {
    let given = title.trim();
    if given.is_empty() || given.chars().count() > 180 || has_control(given) {
        return Err(bad("Give it a title of up to 180 characters."));
    }
    let dir = store::script_dir(data, id)?;
    writer.update(
        &dir,
        |script| {
            fields(script).insert("title".to_owned(), json!(given));
        },
        false,
    )
}

/// Makes an earlier version the script again; the restore is a version too. Respellings of words no longer there
/// are left out.
pub fn restore_version(
    writer: &Writer,
    data: &Path,
    id: &str,
    revision: f64,
    version: &str,
) -> ApiResult<Value> {
    let dir = store::script_dir(data, id)?;
    let mut script = store::read(&dir)?;
    if revision_of(&script) != revision {
        return Err(bad(CHANGED));
    }
    let snapshot = versions::read(&dir, version).map_err(bad)?;
    let at = versions::list(&dir)
        .iter()
        .find(|item| text(item, "id") == version)
        .and_then(|item| item.get("at").and_then(Value::as_u64))
        .unwrap_or(0);
    let before = script.clone();
    let clips = snapshot
        .get("clips")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let clips = check_clips(clips, duration(&script))?;
    let words: HashSet<String> = store::words(&script)
        .iter()
        .map(|word| text(word, "id").to_owned())
        .collect();
    let corrections: Map<String, Value> = snapshot
        .get("corrections")
        .and_then(Value::as_object)
        .map(|all| {
            all.iter()
                .filter(|(word, _)| words.contains(*word))
                .map(|(word, value)| (word.clone(), value.clone()))
                .collect()
        })
        .unwrap_or_default();
    let waiting = settle(&clips, &proposals(&script));
    {
        let fields = fields(&mut script);
        fields.insert("clips".to_owned(), Value::Array(clips));
        fields.insert("corrections".to_owned(), Value::Object(corrections));
        match snapshot.get("heading") {
            Some(Value::String(heading)) if !heading.is_empty() => {
                fields.insert("heading".to_owned(), json!(heading));
            }
            _ => {
                fields.remove("heading");
            }
        }
        fields.insert("proposals".to_owned(), Value::Array(waiting));
    }
    bump(&mut script);
    writer.write(&dir, &script)?;
    versions::keep_restored(&dir, &before, &script, at);
    Ok(script)
}

/// Accepts or declines the chosen proposals together, against the revision reviewed.
pub fn resolve_proposals(
    writer: &Writer,
    data: &Path,
    id: &str,
    revision: f64,
    chosen: &[String],
    accept: bool,
) -> ApiResult<Value> {
    edit(
        writer,
        data,
        id,
        Some(revision),
        |script| {
            let waiting = proposals(script);
            if chosen.is_empty()
                || chosen
                    .iter()
                    .any(|one| !waiting.iter().any(|item| text(item, "id") == one))
            {
                return Err(bad(
                    "These suggested changes are no longer waiting for review.",
                ));
            }
            if accept {
                let mut clips = store::clips(script).to_vec();
                for proposal in waiting
                    .iter()
                    .filter(|item| chosen.iter().any(|one| one == text(item, "id")))
                {
                    let cue = clips
                        .iter_mut()
                        .find(|clip| text(clip, "id") == text(proposal, "cutIn") && is_cut_in(clip))
                        .ok_or_else(|| bad("A proposed paragraph is no longer in the script."))?;
                    if text(cue, "narration") != text(proposal, "before") {
                        return Err(bad(
                            "A proposed paragraph changed. Review it again before accepting.",
                        ));
                    }
                    let after = proposal.get("after").cloned().unwrap_or(json!(""));
                    let cue = fields(cue);
                    cue.insert("narration".to_owned(), after);
                    // Its notes for the editor, on the words it brings, come with it.
                    if let Some(notes) = proposal
                        .get("notes")
                        .and_then(Value::as_array)
                        .filter(|notes| !notes.is_empty())
                    {
                        let mut all = cue
                            .get("notes")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        all.extend(notes.iter().cloned());
                        cue.insert("notes".to_owned(), Value::Array(all));
                    }
                }
                let clips = check_clips(clips, duration(script))?;
                fields(script).insert("clips".to_owned(), Value::Array(clips));
            }
            let left: Vec<Value> = waiting
                .into_iter()
                .filter(|item| !chosen.iter().any(|one| one == text(item, "id")))
                .collect();
            fields(script).insert("proposals".to_owned(), Value::Array(left));
            Ok(())
        },
        Author::You,
    )
}

/// The producer's answer to Claude asking to start over: accepted, the built script goes (every clip and cut-in,
/// or a commentary's draft); the transcript, speakers, sources and research stay, and Versions keeps the script as
/// it was.
pub fn reset_script(writer: &Writer, data: &Path, id: &str, accept: bool) -> ApiResult<Value> {
    let dir = store::script_dir(data, id)?;
    chat::settle_reset(&dir, accept).map_err(bad)?;
    if !accept {
        return store::read(&dir);
    }
    edit(
        writer,
        data,
        id,
        None,
        |script| {
            let commentary = store::truthy(script.get("commentary"));
            let fields = fields(script);
            if commentary {
                if let Some(commentary) =
                    fields.get_mut("commentary").and_then(Value::as_object_mut)
                {
                    commentary.remove("draft");
                }
            } else {
                fields.insert("clips".to_owned(), json!([]));
                fields.insert("proposals".to_owned(), json!([]));
            }
            Ok(())
        },
        Author::You,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_clips_are_refused_as_the_bun_server_words_it() {
        let clips = vec![json!({"id": "a", "startMs": 10, "endMs": 5})];
        assert_eq!(
            check_clips(clips, 0.0).err().map(|error| error.message),
            Some("A clip has invalid boundaries.".to_owned())
        );
        let narrated = vec![json!({"id": "a", "startMs": 0, "endMs": 5, "narration": "x"})];
        assert_eq!(
            check_clips(narrated, 0.0).err().map(|error| error.message),
            Some("Only a cut-in holds narration.".to_owned())
        );
        let odd = vec![json!({"id": "a", "startMs": 0, "endMs": 5, "kind": "title"})];
        assert_eq!(
            check_clips(odd, 0.0).err().map(|error| error.message),
            Some("Unknown timeline item.".to_owned())
        );
        let past = vec![json!({"id": "a", "startMs": 0, "endMs": 5000})];
        assert!(check_clips(past, 1000.0).is_err());
        let cue = vec![
            json!({"id": "c", "kind": "cut-in", "startMs": 0, "endMs": 3000, "narration": "Hi"}),
        ];
        assert!(check_clips(cue, 1000.0).is_ok());
    }
}
