//! Coupled text and timing inputs in the existing renderers. A single-field
//! change can otherwise leave the picture blank or hide half the new copy.
//! Match the renderer's actual input format, not a channel or a folder name.
use super::{Field, Files, Level, PAGE};
use serde_json::Value;

const INTRO: &str = "kind, wordAt] of window.LINES";
const SUBS: &str = "[s, d, text] of window.SUBS";
const WORDS: &str = "list.length !== WORDS_AT.length";
const RED: &str = "rest.toUpperCase().indexOf(want.toUpperCase())";

pub(super) fn refine(files: &Files, values: &Value, name: &str, field: &mut Field) {
    let Some(page) = files.get(PAGE) else { return };
    let hint = match name {
        "marks" if post(values) => {
            field.level = Level::Content;
            "Each mark is [exact phrase, start, end] in seconds. Use [] to clear."
        }
        "style" if post(values) && field.choices.is_empty() => {
            field.choices = ["red", "yellow", "underline"].into_iter().map(Value::from).collect();
            return;
        }
        "red" if page.contains(RED) => {
            field.level = Level::Content;
            "Emphasized phrases in text order. Update with the text or use [] to clear."
        }
        "post" if page.contains("POST.highlight.filter(") => "Change post.text and post.highlight (phrases in the text) together. Use [] to clear highlights.",
        "wordsAt" if page.contains(WORDS) => {
            field.level = Level::Content;
            "One frame per word in words, in ascending order."
        }
        "lines" if page.contains(INTRO) => "[start frame, end frame, text, colour, x, y, motion, optional word frames]. For words motion give a frame per word.",
        "subs" if page.contains(SUBS) => "Each subtitle is [timeline frame, duration in frames, text]. Use windows to select timeline ranges.",
        "icon" if page.contains("ICONS.includes(SETTINGS.icon)") && field.choices.is_empty() => {
            if let Some((list, _)) = page.split_once("const ICONS = ").and_then(|(_, code)| code.split_once(';')) {
                if let Ok(names) = serde_json::from_str::<Vec<String>>(list) {
                    field.choices=names.into_iter().map(Value::from).collect();
                }
            }
            return;
        }
        _ => return,
    };
    field.hint.get_or_insert_with(|| hint.to_owned());
}

pub(super) fn check(files: &Files, values: &Value) -> Result<(), String> {
    let Some(page) = files.get(PAGE) else {
        return Ok(());
    };
    if post(values) {
        check_post(values)?;
    }
    if page.contains("POST.highlight.filter(") {
        phrases(&values["post"], "highlight", "post.", false)?;
    }
    if page.contains(RED) {
        phrases(values, "red", "", true)?;
    }
    if page.contains(WORDS) {
        if let Some(words) = values["words"].as_str() {
            word_frames(
                "wordsAt",
                words.split_whitespace().count(),
                &values["wordsAt"],
                values["start"].as_u64().unwrap_or(0),
                values["end"].as_u64().unwrap_or(u64::MAX),
            )?;
        }
    }
    if page.contains(INTRO) {
        let end = values["clipFrames"].as_u64().unwrap_or(u64::MAX);
        for (i, row) in rows(&values["lines"]) {
            let (Some(a), Some(b), Some(text)) =
                (row[0].as_u64(), row[1].as_u64(), row[2].as_str())
            else {
                return Err(format!("lines.{i} needs start frame, end frame and text."));
            };
            if b <= a
                || b > end
                || text.trim().is_empty()
                || !row[3].is_string()
                || !row[4].is_number()
                || !row[5].is_number()
                || !matches!(
                    row[6].as_str(),
                    Some("left" | "right" | "cut" | "rise" | "words")
                )
            {
                return Err(format!("Invalid lines.{i}. Use [start, end, text, colour, x, y, motion] within clipFrames. Motion is left, right, cut, rise or words."));
            }
            if row[6] == "words" {
                word_frames(
                    &format!("lines.{i}.7"),
                    text.split(' ').count(),
                    &row[7],
                    a,
                    b,
                )?;
            }
        }
    }
    if page.contains(SUBS) {
        for (i, row) in rows(&values["subs"]) {
            if row[0].as_u64().is_none()
                || row[1].as_u64().is_none_or(|n| n == 0)
                || !row[2].as_str().is_some_and(|s| !s.trim().is_empty())
            {
                return Err(format!(
                    "subs.{i} needs [timeline frame, positive duration in frames, text]."
                ));
            }
        }
    }
    Ok(())
}

fn rows(value: &Value) -> impl Iterator<Item = (usize, &Value)> {
    value.as_array().into_iter().flatten().enumerate()
}

fn word_frames(
    path: &str,
    count: usize,
    value: &Value,
    first: u64,
    end: u64,
) -> Result<(), String> {
    let mut previous = first;
    let valid = value.as_array().is_some_and(|list| {
        list.len() == count
            && list.iter().all(|f| {
                let Some(frame) = f.as_u64().filter(|f| *f >= previous && *f < end) else {
                    return false;
                };
                previous = frame;
                true
            })
    });
    if !valid {
        return Err(format!("Set {path} to {count} frames, one per word in order from {first} up to but excluding {end}. Send text and timing together."));
    }
    Ok(())
}

fn phrases(data: &Value, key: &str, prefix: &str, ordered: bool) -> Result<(), String> {
    let Some(text) = data["text"].as_str() else {
        return Ok(());
    };
    let full = text.to_uppercase();
    let mut rest = full.as_str();
    for (i, value) in rows(&data[key]) {
        let Some(want) = value.as_str() else {
            return Err(format!("{prefix}{key}.{i} must be text."));
        };
        let want = want.trim().to_uppercase();
        if want.is_empty() {
            continue;
        }
        let Some((_, tail)) = rest.split_once(&want) else {
            let excerpt: String = want.chars().take(70).collect();
            return Err(format!("{prefix}{key}.{i} {excerpt:?} does not match {prefix}text. Update the phrases in text order in the same edit or set {prefix}{key} to []."));
        };
        if ordered {
            rest = tail;
        }
    }
    Ok(())
}

fn post(values: &Value) -> bool {
    values["text"].is_string()
        && values["marks"].is_array()
        && values["handle"].is_string()
        && values["stats"].is_array()
}

// The post renderer throws (and draws a blank frame) if a text replacement
// leaves a highlight pointing at the previous post.
fn check_post(values: &Value) -> Result<(), String> {
    let text = values["text"].as_str().unwrap_or_default().to_lowercase();
    let seconds = values["seconds"].as_f64();
    for (i, mark) in values["marks"].as_array().into_iter().flatten().enumerate() {
        let [phrase, start, end] = mark.as_array().map(Vec::as_slice).unwrap_or_default() else {
            return Err(format!("marks.{i} needs [phrase,start,end] in seconds."));
        };
        let phrase = phrase
            .as_str()
            .ok_or_else(|| format!("marks.{i}.0 must be text"))?;
        if phrase.trim().is_empty() || !text.contains(&phrase.to_lowercase()) {
            let excerpt: String = phrase.chars().take(70).collect();
            return Err(format!("marks.{i}.0 {excerpt:?} is missing from text. Set it to a phrase in the new post in the same edit or clear marks with []."));
        }
        if !matches!((start.as_f64(),end.as_f64()),(Some(a),Some(b)) if 0.<=a && a<b && seconds.is_none_or(|s|b<=s))
        {
            return Err(format!(
                "marks.{i} needs a start and a later end within the post, in seconds."
            ));
        }
    }
    Ok(())
}
