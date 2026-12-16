//! A script as blocks of text (script/blocks.ts), each with an id that stays as the script is edited: what a review
//! link shows and its notes anchor to. A footage script's blocks are its timeline items: a footage clip's words (with
//! the transcript just outside it, for "start earlier" notes, and where each word plays in the preview), a cut-in's
//! narration (with how long it takes to read at 150 words a minute). Each `edit:` note on an item is carried, on the
//! words it's about when it names them. `outline` is the review page's rail (opening, each case or recording, ending)
//! and `target_ms` the format's length. Offsets are UTF-16 units, as the review page counts them.

use serde_json::{json, Map, Value};

use super::store;

/// Narration is read at the channel's pace.
pub const WORDS_PER_MINUTE: usize = 150;
/// Words of context either side of a footage clip.
const CONTEXT_WORDS: usize = 25;

fn num(value: &Value, field: &str) -> f64 {
    value.get(field).and_then(Value::as_f64).unwrap_or(0.0)
}

pub(crate) fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// How long narration takes to read, ms.
pub fn read_ms(text: &str) -> u64 {
    (text.split_whitespace().count() * 60_000 / WORDS_PER_MINUTE) as u64
}

/// The `edit:` lines of some notes.
pub fn edit_lines<'a>(notes: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    notes
        .into_iter()
        .flat_map(|note| note.split('\n'))
        .map(str::trim)
        .filter(|line| line.to_lowercase().starts_with("edit:"))
        .map(str::to_owned)
        .collect()
}

/// A note for the video editor: one line or two, each starting "edit:" (the only lines the editor is shown).
pub fn edit_note(text: &str) -> Result<String, String> {
    let lines: Vec<&str> = text
        .split('\n')
        .map(str::trim)
        .map(|line| {
            let led = line
                .get(..5)
                .is_some_and(|head| head.eq_ignore_ascii_case("edit:"));
            if led {
                line.get(5..).unwrap_or_default().trim()
            } else {
                line
            }
        })
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return Err("Say what the editor should do in the note.".to_owned());
    }
    if lines.join(" ").chars().count() > 600 {
        return Err("Keep an edit note under 600 characters.".to_owned());
    }
    Ok(lines
        .iter()
        .map(|line| format!("edit: {line}"))
        .collect::<Vec<_>>()
        .join("\n"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Text,
    Before,
    After,
}

/// A word as the script prints it: its correction, else what was heard.
pub(crate) fn word_text<'a>(script: &'a Value, word: &'a Value) -> &'a str {
    let id = store::text(word, "id");
    script
        .get("corrections")
        .and_then(|all| all.get(id))
        .and_then(Value::as_str)
        .unwrap_or_else(|| store::text(word, "text"))
}

/// A footage clip's words as its block shows them: each word's index.
fn word_indexes(script: &Value, clip: &Value, side: Side) -> Vec<usize> {
    let words = store::words(script);
    let (from, to) = (num(clip, "startMs"), num(clip, "endMs"));
    match side {
        Side::Text => words
            .iter()
            .enumerate()
            .filter(|(_, word)| num(word, "startMs") < to && num(word, "endMs") > from)
            .map(|(at, _)| at)
            .collect(),
        Side::Before => {
            let all: Vec<usize> = words
                .iter()
                .enumerate()
                .filter(|(_, word)| num(word, "endMs") <= from)
                .map(|(at, _)| at)
                .collect();
            all.iter()
                .skip(all.len().saturating_sub(CONTEXT_WORDS))
                .copied()
                .collect()
        }
        Side::After => words
            .iter()
            .enumerate()
            .filter(|(_, word)| num(word, "startMs") >= to)
            .map(|(at, _)| at)
            .take(CONTEXT_WORDS)
            .collect(),
    }
}

fn spoken(script: &Value, indexes: &[usize]) -> String {
    let words = store::words(script);
    indexes
        .iter()
        .filter_map(|at| words.get(*at))
        .map(|word| word_text(script, word))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Where `needle` first is in `hay`, in UTF-16 units, from `from` on.
fn find_units(hay: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.is_empty() || needle.len() > hay.len() {
        return None;
    }
    (from..=hay.len() - needle.len()).find(|at| hay.get(*at..*at + needle.len()) == Some(needle))
}

/// Where a note's words are in its item: at `near` when they're there, else their first place (any case).
pub(crate) fn note_anchor(
    script: &Value,
    clip: &Value,
    on: &str,
    near: Option<usize>,
) -> Option<Value> {
    let said = if store::is_cut_in(clip) {
        store::text(clip, "narration").to_owned()
    } else {
        spoken(script, &word_indexes(script, clip, Side::Text))
    };
    let quote = on.trim();
    if quote.is_empty() {
        return None;
    }
    let hay: Vec<u16> = said.encode_utf16().collect();
    let needle: Vec<u16> = quote.encode_utf16().collect();
    let at_near =
        near.filter(|near| hay.get(*near..*near + needle.len()) == Some(needle.as_slice()));
    let start = at_near
        .or_else(|| find_units(&hay, &needle, 0))
        .or_else(|| {
            let lower_hay: Vec<u16> = said.to_lowercase().encode_utf16().collect();
            let lower_needle: Vec<u16> = quote.to_lowercase().encode_utf16().collect();
            find_units(&lower_hay, &lower_needle, 0)
        })?;
    let end = start + needle.len();
    let found = String::from_utf16_lossy(hay.get(start..end.min(hay.len()))?);
    Some(json!({"start": start, "end": end, "quote": found}))
}

/// A moment as the Doc prints it: whole seconds, rounded down.
pub fn stamp(ms: f64) -> String {
    let seconds = (ms.max(0.0) / 1000.0).floor() as u64;
    let minutes = seconds / 60;
    if minutes >= 60 {
        format!("{}:{:02}:{:02}", minutes / 60, minutes % 60, seconds % 60)
    } else {
        format!("{minutes}:{:02}", seconds % 60)
    }
}

/// A clip's range as the Doc prints it: on its own recording's clock in a joined case, marked when that recording is
/// sound only.
pub fn range(start: f64, end: f64, parts: &[Value]) -> String {
    let part = (parts.len() > 1).then(|| {
        parts
            .iter()
            .position(|one| start < num(one, "startMs") + num(one, "durationMs"))
            .and_then(|at| parts.get(at))
            .or_else(|| parts.last())
    });
    let part = part.flatten();
    let offset = part.map_or(0.0, |one| num(one, "startMs"));
    let audio = if part.is_some_and(|one| one.get("audio") == Some(&json!(true))) {
        "Audio "
    } else {
        ""
    };
    format!(
        "{audio}{}–{}",
        stamp((start - offset).max(0.0)),
        stamp((end - offset).max(0.0))
    )
}

/// The script's blocks: each timeline item, in order.
pub fn blocks_of(script: &Value) -> Vec<Value> {
    store::clips(script)
        .iter()
        .map(|clip| {
            let mut notes = Map::new();
            let mut edit_notes: Vec<String> = Vec::new();
            let mut marks: Vec<Value> = Vec::new();
            for note in clip
                .get("notes")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default()
            {
                let on = note.get("anchor").and_then(|anchor| {
                    note_anchor(
                        script,
                        clip,
                        store::text(anchor, "quote"),
                        anchor
                            .get("start")
                            .and_then(Value::as_u64)
                            .map(|at| at as usize),
                    )
                });
                for line in edit_lines([store::text(note, "text")]) {
                    if let Some(on) = &on {
                        let mut mark = json!({"note": edit_notes.len()});
                        if let (Some(fields), Some(on)) = (mark.as_object_mut(), on.as_object()) {
                            fields.extend(on.clone());
                        }
                        marks.push(mark);
                    }
                    edit_notes.push(line);
                }
            }
            if !edit_notes.is_empty() {
                notes.insert("editNotes".to_owned(), json!(edit_notes));
            }
            if !marks.is_empty() {
                notes.insert("editMarks".to_owned(), json!(marks));
            }
            let id = store::text(clip, "id");
            let mut block = if store::is_cut_in(clip) {
                let text = store::text(clip, "narration");
                let read = read_ms(text);
                json!({"id": id, "kind": "narration", "text": text, "readMs": read, "durationMs": read})
            } else {
                let inside = word_indexes(script, clip, Side::Text);
                let (start, end) = (num(clip, "startMs"), num(clip, "endMs"));
                let mut block = json!({
                    "id": id,
                    "kind": "footage",
                    "label": range(start, end, store::parts(script)),
                    "text": spoken(script, &inside),
                });
                let fields = store::object(&mut block);
                for (side, name) in [(Side::Before, "before"), (Side::After, "after")] {
                    let found = word_indexes(script, clip, side);
                    if !found.is_empty() {
                        fields.insert(name.to_owned(), json!(spoken(script, &found)));
                    }
                }
                fields.insert("previewMs".to_owned(), json!([start, end]));
                if !inside.is_empty() {
                    let words = store::words(script);
                    let times: Vec<Value> = inside
                        .iter()
                        .filter_map(|at| words.get(*at))
                        .map(|word| json!([word.get("startMs").cloned().unwrap_or(json!(0)), word.get("endMs").cloned().unwrap_or(json!(0))]))
                        .collect();
                    fields.insert("words".to_owned(), json!(times));
                }
                fields.insert("durationMs".to_owned(), json!((end - start).max(0.0)));
                block
            };
            store::object(&mut block).extend(notes);
            block
        })
        .collect()
}

/// The compilation's own videos, its cases: every part but a reused case's footage.
pub fn case_count(parts: &[Value]) -> usize {
    parts
        .iter()
        .filter(|part| part.get("reuse").is_none())
        .count()
}

/// The format's length, as its guide sets it: [low, aim, high] ms; `None` where it sets no runtime (a channel's
/// script runs as long as it was taught).
pub fn target_ms(script: &Value) -> Option<[f64; 3]> {
    let minutes = |low: f64, aim: f64, high: f64| [low * 60_000.0, aim * 60_000.0, high * 60_000.0];
    if !store::text(script, "channel").is_empty() {
        return None;
    }
    let kind = match store::text(script, "kind") {
        "" => "interrogation",
        kind => kind,
    };
    if script.get("compilation") == Some(&json!(true)) {
        let cases = case_count(store::parts(script)).max(1) as f64;
        return (kind == "courtroom").then(|| minutes(8.0 * cases, 10.0 * cases, 12.0 * cases));
    }
    Some(match kind {
        "foia" => minutes(20.0, 25.0, 30.0),
        "courtroom" => minutes(18.0, 21.5, 25.0),
        _ => minutes(30.0, 40.0, 50.0),
    })
}

/// Where the script's parts begin, for the review page's outline rail: opening, each case or recording, ending; in
/// play order.
pub fn outline(script: &Value, blocks: &[Value]) -> Vec<Value> {
    let mark = |block: &str, title: String, kind: &str| json!({"blockId": block, "title": title, "kind": kind});
    let clips = store::clips(script);
    let mut out: Vec<Value> = Vec::new();
    if let Some(first) = clips.first() {
        out.push(mark(
            store::text(first, "id"),
            "Opening".to_owned(),
            "section",
        ));
    }
    let parts = store::parts(script);
    let has = |out: &[Value], id: &str| out.iter().any(|kept| store::text(kept, "blockId") == id);
    if parts.len() > 1 {
        let compilation = script.get("compilation") == Some(&json!(true));
        let combined = store::text(script, "kind") == "courtroom"
            && !compilation
            && store::text(script, "channel").is_empty();
        let opening = if combined {
            clips.iter().position(store::is_cut_in)
        } else {
            clips.iter().position(|clip| {
                store::is_cut_in(clip)
                    && !matches!(store::text(clip, "narrationRole"), "intro" | "conclusion")
            })
        };
        let body: &[Value] = match opening {
            Some(at) => clips.get(at + 1..).unwrap_or_default(),
            None => clips,
        };
        let part_at = |ms: f64| {
            parts.iter().position(|part| {
                ms >= num(part, "startMs") && ms < num(part, "startMs") + num(part, "durationMs")
            })
        };
        if compilation {
            let (mut cases, mut expect_new, mut previous_cut_in) = (0, true, false);
            let mut seen: Vec<usize> = Vec::new();
            for clip in body {
                if store::is_cut_in(clip) {
                    if previous_cut_in && clip.get("reuse").is_none() && cases > 0 {
                        expect_new = true;
                    }
                    previous_cut_in = true;
                    continue;
                }
                previous_cut_in = false;
                let Some(index) = part_at(num(clip, "startMs")) else {
                    continue;
                };
                if seen.contains(&index) {
                    continue;
                }
                seen.push(index);
                let Some(part) = parts.get(index) else {
                    continue;
                };
                let title = store::text(part, "title");
                let (named, kind) = if part.get("reuse").is_some() {
                    (format!("Reused: {title}"), "case")
                } else if expect_new {
                    cases += 1;
                    expect_new = false;
                    (format!("Case {cases}: {title}"), "case")
                } else {
                    (
                        format!("Case {cases}, cont. — Video {}: {title}", index + 1),
                        "recording",
                    )
                };
                let id = store::text(clip, "id");
                if !has(&out, id) {
                    out.push(mark(id, named, kind));
                }
            }
        } else {
            for (index, part) in parts.iter().enumerate() {
                let (start, end) = (
                    num(part, "startMs"),
                    num(part, "startMs") + num(part, "durationMs"),
                );
                let Some(clip) = body.iter().find(|one| {
                    !store::is_cut_in(one)
                        && num(one, "startMs") >= start
                        && num(one, "startMs") < end
                }) else {
                    continue;
                };
                let title = store::text(part, "title");
                let (named, kind) = if part.get("reuse").is_some() {
                    (format!("Reused: {title}"), "case")
                } else {
                    (format!("Recording {}: {title}", index + 1), "recording")
                };
                let id = store::text(clip, "id");
                if !has(&out, id) {
                    out.push(mark(id, named, kind));
                }
            }
        }
    }
    if let Some(ending) = clips
        .iter()
        .rev()
        .find(|clip| store::text(clip, "narrationRole") == "conclusion")
    {
        out.push(mark(
            store::text(ending, "id"),
            "Ending".to_owned(),
            "section",
        ));
    }
    let order = |id: &str| {
        blocks
            .iter()
            .position(|block| store::text(block, "id") == id)
            .unwrap_or(usize::MAX)
    };
    out.sort_by_key(|one| order(store::text(one, "blockId")));
    out
}

/// A block's text as it was shared, by id (`review-text.json`).
pub fn texts(blocks: &[Value]) -> Map<String, Value> {
    blocks
        .iter()
        .map(|block| {
            (
                store::text(block, "id").to_owned(),
                json!(store::text(block, "text")),
            )
        })
        .collect()
}

/// UTF-16 length, as the review page counts.
pub fn length(text: &str) -> usize {
    units(text)
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn a_footage_script_as_its_review_blocks() {
        let script = json!({
            "words": [
                {"id": "w0", "text": "before", "startMs": 0, "endMs": 400},
                {"id": "w1", "text": "hello", "startMs": 1000, "endMs": 1400},
                {"id": "w2", "text": "there", "startMs": 1500, "endMs": 1900},
                {"id": "w3", "text": "after", "startMs": 3000, "endMs": 3400},
            ],
            "corrections": {"w2": "friend"},
            "clips": [
                {"id": "c1", "startMs": 900, "endMs": 2000, "notes": [{"id": "n", "text": "edit: zoom here", "anchor": {"quote": "friend", "start": 6}}]},
                {"id": "c2", "kind": "cut-in", "startMs": 0, "endMs": 3000, "narration": "One two three four five six", "narrationRole": "conclusion"},
            ],
            "parts": [],
        });
        let blocks = blocks_of(&script);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["text"], "hello friend");
        assert_eq!(blocks[0]["label"], "0:00–0:02");
        assert_eq!(blocks[0]["before"], "before");
        assert_eq!(blocks[0]["after"], "after");
        assert_eq!(blocks[0]["editNotes"], json!(["edit: zoom here"]));
        assert_eq!(blocks[0]["editMarks"][0]["start"], 6);
        assert_eq!(blocks[1]["kind"], "narration");
        assert_eq!(blocks[1]["readMs"], 2400);
        let rail = outline(&script, &blocks);
        assert_eq!(rail[0]["title"], "Opening");
        assert_eq!(rail[1]["title"], "Ending");
        assert_eq!(
            target_ms(&script),
            Some([1_800_000.0, 2_400_000.0, 3_000_000.0])
        );
        assert_eq!(stamp(3_723_000.0), "1:02:03");
    }
}
