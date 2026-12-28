//! The producer's own edits to a footage script (script/edits.ts), each a saved revision and a version: the
//! timeline, a respelled word, the heading, the title, a restored version, a proposed rewrite accepted or declined,
//! and starting over. Each is refused with "This script changed. Reload it." when the script moved on since the
//! revision the page saw.

use crate::fields::Fields as _;
use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::{json, Map, Value};

use super::store::{self, is_cut_in, object as fields};
use super::versions;
use super::{chat, ScriptMode};
use crate::files::now_ms;
use crate::http::error::{bad, bad_if, ApiResult};

const CHANGED: &str = "This script changed. Reload it.";

fn has_control(text: &str) -> bool {
    text.chars().any(char::is_control)
}

/// Timeline items stay in the order given (a hook plays footage from anywhere); refused when one is malformed.
pub fn check_clips(clips: Vec<Value>, duration_ms: f64) -> ApiResult<Vec<Value>> {
    bad_if(clips.len() > 500, "Too many clips.")?;
    let mut seen = HashSet::new();
    for clip in &clips {
        let id = clip.string("id");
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
        let (start, end) = (clip.number("startMs"), clip.number("endMs"));
        let bad_range = match (start, end) {
            (Some(start), Some(end)) => {
                end <= start || (!is_cut_in(clip) && duration_ms > 0.0 && end > duration_ms)
            }
            _ => true,
        };
        bad_if(bad_id || bad_range, "A clip has invalid boundaries.")?;
        let notes = clip.items("notes");
        let bad_note = |note: &Value| {
            let text = note.string("text");
            let id = note.string("id");
            let anchor_bad = note.get("anchor").is_some_and(|anchor| {
                let start = anchor.number("start").unwrap_or(f64::NAN);
                let end = anchor.number("end").unwrap_or(f64::NAN);
                let quote = anchor.text("quote");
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
                if clip.text("narration").chars().count() > 6_000 {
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
    if proposals.is_empty() {
        return Vec::new();
    }
    let cues: HashSet<_> = clips
        .iter()
        .map(|clip| (clip.text("id"), clip.text("narration").trim()))
        .collect();
    proposals
        .iter()
        .filter(|p| cues.contains(&(p.text("cutIn"), p.text("before").trim())))
        .cloned()
        .collect()
}

/// Moves a script's revision on and stamps the change.
pub fn bump(script: &mut Value) {
    let revision = script.signed("revision").unwrap_or(0) + 1;
    let fields = fields(script);
    fields.insert("revision".to_owned(), json!(revision));
    fields.insert("updatedAt".to_owned(), json!(now_ms()));
}

/// The change returns the restored timestamp for a restore, otherwise None.
/// A save of the producer's: refused when the script moved on since `revision`; recorded as a version.
fn edit(
    mode: &ScriptMode,
    dir: &Path,
    revision: Option<f64>,
    change: impl FnOnce(&mut Value) -> ApiResult<Option<u64>>,
) -> ApiResult<Value> {
    let gate = mode.save_lock(dir);
    let _save = gate.lock();
    let mut script = store::read(dir)?;
    bad_if(
        revision.is_some_and(|seen| script.number_or_zero("revision") != seen),
        CHANGED,
    )?;
    let before = versions::snapshot_of(&script);
    let restored = change(&mut script)?;
    bump(&mut script);
    mode.write(dir, &script)?;
    versions::keep_snapshot(dir, versions::Author::You, &before, &script, restored);
    Ok(script)
}

fn duration(script: &Value) -> f64 {
    script.number_or_zero("durationMs")
}

pub fn save_clips(
    mode: &ScriptMode,
    data: &Path,
    id: &str,
    revision: f64,
    clips: Vec<Value>,
) -> ApiResult<Value> {
    let dir = store::script_dir(data, id)?;
    edit(mode, &dir, Some(revision), |script| {
        let clips = check_clips(clips, duration(script))?;
        let waiting = settle(&clips, script.items("proposals"));
        let fields = fields(script);
        fields.insert("clips".to_owned(), Value::Array(clips));
        fields.insert("proposals".to_owned(), Value::Array(waiting));
        Ok(None)
    })
}

/// Respells a transcript word, or puts it back with an empty text; its timing never changes.
pub fn correct_word(
    mode: &ScriptMode,
    data: &Path,
    id: &str,
    revision: f64,
    word: &str,
    given: &str,
) -> ApiResult<Value> {
    let dir = store::script_dir(data, id)?;
    edit(mode, &dir, Some(revision), |script| {
        let found = store::words(script)
            .iter()
            .find(|item| item.text("id") == word)
            .map(|item| item.text("text").to_owned())
            .ok_or_else(|| bad("That word is not in the transcript."))?;
        let given = given.trim();
        if given.chars().count() > 200 {
            return Err(bad("Keep the word under 200 characters."));
        }
        let mut corrections = match fields(script).get_mut("corrections").map(Value::take) {
            Some(Value::Object(corrections)) => corrections,
            _ => Map::new(),
        };
        if given.is_empty() || given == found {
            corrections.remove(word);
        } else {
            corrections.insert(word.to_owned(), json!(given));
        }
        fields(script).insert("corrections".to_owned(), Value::Object(corrections));
        Ok(None)
    })
}

/// The producer's own heading in place of the generated one; empty puts the generated one back.
pub fn set_heading(
    mode: &ScriptMode,
    data: &Path,
    id: &str,
    revision: f64,
    heading: &str,
) -> ApiResult<Value> {
    let dir = store::script_dir(data, id)?;
    edit(mode, &dir, Some(revision), |script| {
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
        Ok(None)
    })
}

pub fn rename(mode: &ScriptMode, data: &Path, id: &str, title: &str) -> ApiResult<Value> {
    let given = title.trim();
    if given.is_empty() || given.chars().count() > 180 || has_control(given) {
        return Err(bad("Give it a title of up to 180 characters."));
    }
    let dir = store::script_dir(data, id)?;
    mode.update(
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
    mode: &ScriptMode,
    data: &Path,
    id: &str,
    revision: f64,
    version: &str,
) -> ApiResult<Value> {
    let dir = store::script_dir(data, id)?;
    edit(mode, &dir, Some(revision), |script| {
        let snapshot = versions::read(&dir, version).map_err(bad)?;
        let at = versions::list(&dir)
            .iter()
            .find(|item| item.text("id") == version)
            .and_then(|item| item.unsigned("at"))
            .unwrap_or(0);

        let clips = check_clips(snapshot.items("clips").to_vec(), duration(script))?;
        let words: HashSet<&str> = store::words(script)
            .iter()
            .map(|word| word.text("id"))
            .collect();
        let corrections: Map<String, Value> = snapshot
            .object("corrections")
            .map(|all| {
                all.iter()
                    .filter(|(word, _)| words.contains(word.as_str()))
                    .map(|(word, value)| (word.clone(), value.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let waiting = settle(&clips, script.items("proposals"));
        let fields = fields(script);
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
        Ok(Some(at))
    })
}

/// Accepts or declines the chosen proposals together, against the revision reviewed.
pub fn resolve_proposals(
    mode: &ScriptMode,
    data: &Path,
    id: &str,
    revision: f64,
    chosen: &[String],
    accept: bool,
) -> ApiResult<Value> {
    let dir = store::script_dir(data, id)?;
    edit(mode, &dir, Some(revision), |script| {
        let mut waiting = match fields(script).get_mut("proposals").map(Value::take) {
            Some(Value::Array(items)) => items,
            _ => Vec::new(),
        };
        let chosen: HashSet<&str> = chosen.iter().map(String::as_str).collect();

        let available: HashSet<&str> = waiting.iter().map(|item| item.text("id")).collect();
        bad_if(
            chosen.is_empty() || !chosen.is_subset(&available),
            "These suggested changes are no longer waiting for review.",
        )?;
        if accept {
            let mut clips = match fields(script).get_mut("clips").map(Value::take) {
                Some(Value::Array(clips)) => clips,
                _ => Vec::new(),
            };
            // The first cue wins until check_clips can report duplicate ids.
            let mut cues = HashMap::new();
            for (i, cue) in clips.iter().enumerate().filter(|(_, cue)| is_cut_in(cue)) {
                cues.entry(cue.text("id").to_owned()).or_insert(i);
            }

            for proposal in waiting
                .iter()
                .filter(|item| chosen.contains(item.text("id")))
            {
                let cue = cues
                    .get(proposal.text("cutIn"))
                    .and_then(|i| clips.get_mut(*i))
                    .ok_or_else(|| bad("A proposed paragraph is no longer in the script."))?;
                if cue.text("narration") != proposal.text("before") {
                    return Err(bad(
                        "A proposed paragraph changed. Review it again before accepting.",
                    ));
                }
                let after = proposal.get("after").cloned().unwrap_or(json!(""));
                let cue = fields(cue);
                cue.insert("narration".to_owned(), after);
                // Its notes for the editor, on the words it brings, come with it.
                if let Some(notes) = proposal.array("notes").filter(|notes| !notes.is_empty()) {
                    let mut all = cue.items("notes").to_vec();
                    all.extend(notes.iter().cloned());
                    cue.insert("notes".to_owned(), Value::Array(all));
                }
            }
            let clips = check_clips(clips, duration(script))?;
            fields(script).insert("clips".to_owned(), Value::Array(clips));
        }
        waiting.retain(|item| !chosen.contains(item.text("id")));
        fields(script).insert("proposals".to_owned(), Value::Array(waiting));
        Ok(None)
    })
}

/// The producer's answer to Claude asking to start over: accepted, the built script goes (every clip and cut-in);
/// the transcript, speakers, sources and research stay, and Versions keeps the script as
/// it was.
pub fn reset_script(mode: &ScriptMode, data: &Path, id: &str, accept: bool) -> ApiResult<Value> {
    let dir = store::script_dir(data, id)?;
    chat::settle_reset(&dir, accept).map_err(bad)?;
    if !accept {
        return store::read(&dir);
    }
    edit(mode, &dir, None, |script| {
        let fields = fields(script);
        fields.insert("clips".to_owned(), json!([]));
        fields.insert("proposals".to_owned(), json!([]));
        fields.remove("check");
        Ok(None)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[allow(clippy::unwrap_used)]
    async fn a_restore_waiting_for_a_save_cannot_overwrite_the_new_revision() {
        use std::{
            sync::Arc,
            time::{Duration, Instant},
        };
        let home = tempfile::tempdir().unwrap();
        let app = crate::App::open(&crate::Config::new(home.path())).unwrap();
        let data = crate::script::data_of(&app);
        let id = "ab12";
        let dir = store::script_dir(&data, id).unwrap();
        let initial = json!({"id":id,"title":"Draft","revision":1,"clips":[],"words":[]});
        app.script.write(&dir, &initial).unwrap();
        let version = dir.join("versions/a1.json");
        crate::files::write_json(&version, &versions::snapshot_of(&initial)).unwrap();

        // Pause a restore at the gate while the current writer renames the script.
        let gate = app.script.save_lock(&dir);
        let held = gate.lock();
        let restoring = app.clone();
        let folder = data.clone();
        let task =
            std::thread::spawn(move || restore_version(&restoring.script, &folder, id, 1.0, "a1"));
        let until = Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&gate) < 2 && !task.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            Arc::strong_count(&gate) > 1,
            "restore did not reach the save lock"
        );
        rename(&app.script, &data, id, "New name").unwrap();
        drop(held);
        let result = task.join().unwrap();
        let kept = store::read(&dir).unwrap();
        assert_eq!(kept.text("title"), "New name");
        assert_eq!(kept.signed("revision"), Some(2));
        assert_eq!(result.unwrap_err().message, CHANGED);
        assert!(versions::list(&dir).is_empty());
    }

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
