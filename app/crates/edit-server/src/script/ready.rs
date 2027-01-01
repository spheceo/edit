//! Whether a written script is ready to edit. A saved draft can still be missing a case or its final review, so neither
//! `builtAt` nor a count of cut-ins says so: this does, for the script as it is now.
//!
//! - `script.brief` is what was asked for, kept before anything downloads: `[{url?, title?, left?}]`, a compilation's
//!   new cases in order. An input's number is its place in that list (from 1) and never changes, whatever fails to come
//!   in or moves on the timeline. Each recording (`parts`) says which input it is by `source`: a Drive folder is one
//!   case in several camera files, and a reused case is never one of them. An input with no `url` is a case the card
//!   names without a link; `left` is one the producer went on without.
//! - `script.check` is what the build and the final read said: `{at, pending, blockers: [{type, source, reason,
//!   seen?}]}`. `finish` and the final read must give `blockers`, `[]` when there are none; a read that ended without
//!   saying leaves a `review` blocker. `pending` while the checks still run, which is over with the job that runs them
//!   (`close`), with Edit's next start, or after `PENDING_MS` when that computer never comes back.
//! - `gaps` is Rust's own look, made fresh each time: every case in the brief has footage and narration in the script.
//!   A blocker Rust saw the same gap for (`seen`) goes once the gap is filled, by whoever fills it; the others go when a
//!   later turn says they're settled.
//! - `of` puts both together with the rewrites still to accept or decline, for the library row (`store::summary`), which
//!   Home shows here and on every other computer. Start edit never waits on it.
//!
//! A script written before this has no `check` and is left as it was: ready once written.

use crate::fields::{Fields as _, WriteFields as _};
use std::path::Path;

use serde_json::{json, Map, Value};

use super::store;
use crate::files::now_ms;
use crate::App;

/// The longest a script says it's still being checked: an interrupted job is carried on for as long (recovery.rs).
const PENDING_MS: u64 = 6 * 3_600_000;
/// Reasons a library row carries, and how long each may be.
const MOST_REASONS: usize = 6;
const MOST_REASON: usize = 240;

const TYPES: [&str; 6] = [
    "missing_transcript",
    "missing_footage",
    "missing_case",
    "missing_narration",
    "correction",
    "other",
];

/// How `blockers` is asked for, wherever it's answered.
pub const RULE: &str = "blockers: what still keeps this script from being ready to edit, each with its type, its source (the number in THE BRIEF it is about, or null for the whole script) and a reason in one short, plain sentence the team reads. The types: missing_transcript (footage came in with speech nobody transcribed), missing_footage (a case in THE BRIEF with too little of its footage in the script to tell it), missing_case (a case that never came in), missing_narration (a case or a turn of the story with no cut-in to carry it), correction (a fact or part of the story that is wrong and that you can't put right from the evidence), other. Check every case in THE BRIEF against the plan. Several camera files can be one case, and a reused case is meant to be there. Fix or look up what you can first and list only what's left. Wording, taste and spellings to check belong in your report, never here. Nothing left: [].";

pub fn schema() -> Value {
    json!({ "type": "array", "maxItems": 20, "items": {
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "type": { "type": "string", "enum": TYPES },
            "source": { "type": ["integer", "null"] },
            "reason": { "type": "string" },
        },
        "required": ["type", "source", "reason"],
    } })
}

fn blocker(kind: &str, source: Option<u64>, reason: &str) -> Value {
    json!({ "type": kind, "source": source, "reason": reason })
}

/// The blockers an answer gives, or what's wrong with them.
pub fn blockers_in(answer: &Value, script: &Value) -> Result<Vec<Value>, String> {
    let given = answer.array("blockers")
        .ok_or("Give blockers: what still keeps the script from being ready to edit, or [] when nothing does.")?;
    let last = brief(script).len() as u64;
    given
        .iter()
        .map(|one| {
            let kind = one.text("type");
            if !TYPES.contains(&kind) {
                return Err(format!("A blocker's type is one of {}.", TYPES.join(", ")));
            }
            let source = match one.get("source") {
                None | Some(Value::Null) => None,
                Some(source) => Some(
                    source
                        .as_u64()
                        .filter(|source| (1..=last).contains(source))
                        .ok_or("A blocker's source is a number in THE BRIEF, or null for the whole script.")?,
                ),
            };
            let reason = one.text("reason").trim();
            if reason.is_empty() {
                return Err("Give each blocker its reason, in one short sentence.".to_owned());
            }
            Ok(blocker(kind, source, &crate::diag::gist(reason, MOST_REASON)))
        })
        .collect()
}

// ------------------------------------------------------------------------------------------------- the brief

/// What a new compilation is asked to cover: its links, then the cases named without one.
pub fn asked(urls: &[String], unlinked: &[String]) -> Value {
    let linked = urls.iter().map(|url| json!({ "url": url }));
    let named = unlinked.iter().map(|title| json!({ "title": title }));
    Value::Array(linked.chain(named).collect())
}

/// The script's inputs in order: as kept, else (a script from before) its links.
fn brief(script: &Value) -> Vec<Value> {
    let kept = script.items("brief");
    if !kept.is_empty() {
        return kept.to_vec();
    }
    let links: Vec<Value> = script
        .text("sourceUrl")
        .lines()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(|url| json!({ "url": url }))
        .collect();
    if links.is_empty() {
        vec![json!({ "title": script.text("title") })]
    } else {
        links
    }
}

/// The input a recording is of: as it says, else the one with its link.
pub fn source_of(script: &Value, part: &Value) -> Option<u64> {
    if let Some(source) = part.unsigned("source") {
        return Some(source);
    }
    let inputs = brief(script);
    let key = super::links::key_of(part.text("url"));
    let known = key.and_then(|key| {
        inputs
            .iter()
            .position(|input| super::links::key_of(input.text("url")).as_deref() == Some(&key))
    });
    // One an import listed as missing: a folder's recording has its own link.
    let known = known.or_else(|| {
        let key = super::links::key_of(part.text("url"))?;
        script
            .items("missing")
            .iter()
            .find(|one| super::links::key_of(one.text("url")).as_ref() == Some(&key))
            .and_then(|one| one.unsigned("source"))
            .and_then(|source| usize::try_from(source).ok()?.checked_sub(1))
    });
    // Whatever joined a script of one source is that source's (a Drive folder's recordings).
    known
        .or_else(|| (inputs.len() == 1).then_some(0))
        .map(|at| at as u64 + 1)
}

/// The input footage added to the script later is of: its link's, else the first case with no footage here or still on
/// its way, which is what the producer adds footage for.
pub fn claim(script: &Value, parts: &[Value], part: &Value) -> Option<u64> {
    source_of(script, part).or_else(|| {
        let taken = |source: u64| {
            parts
                .iter()
                .any(|one| source_of(script, one) == Some(source))
        };
        let coming = |source: u64| {
            script
                .items("missing")
                .iter()
                .any(|one| one.unsigned("source") == Some(source))
        };
        script
            .items("brief")
            .iter()
            .zip(1_u64..)
            .find(|(input, source)| !input.is_true("left") && !taken(*source) && !coming(*source))
            .map(|(_, source)| source)
    })
}

/// Names each input by its first recording, where nothing named it.
pub fn name(script: &mut Value, named: &[(Option<u64>, String)]) {
    let Some(inputs) = store::object(script)
        .get_mut("brief")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for (input, source) in inputs.iter_mut().zip(1_u64..) {
        if input.text("title").is_empty() {
            if let Some((_, title)) = named.iter().find(|(of, _)| *of == Some(source)) {
                store::object(input).put("title", json!(title));
            }
        }
    }
}

/// The producer goes on without an input, once none of its recordings is left to come.
pub fn leave(script: &mut Value, source: u64) {
    let still = |field: &str| {
        script
            .items(field)
            .iter()
            .any(|one| one.unsigned("source") == Some(source))
    };
    if still("missing") || still("parts") {
        return;
    }
    if let Some(input) = store::object(script)
        .get_mut("brief")
        .and_then(Value::as_array_mut)
        .and_then(|all| all.get_mut((source as usize).saturating_sub(1)))
    {
        store::object(input).put("left", true);
    }
}

fn title_of(input: &Value, source: u64) -> String {
    match input.text("title") {
        "" => format!("Case {source}"),
        title => format!("“{title}”"),
    }
}

/// A folder of a script from before, which kept only its links: its recordings don't say they're its.
fn old_folder(script: &Value, input: &Value) -> bool {
    script.items("brief").is_empty()
        && matches!(super::imports::drive_of(input.text("url")), Ok((true, _)))
}

/// An input's recordings on the script's clock.
fn stretches(script: &Value, source: u64) -> Vec<(f64, f64)> {
    let parts = store::parts(script);
    if parts.is_empty() {
        // One recording, whole: the first input that has a link (or the script's only one).
        let first = brief(script)
            .iter()
            .position(|input| !input.text("url").is_empty())
            .unwrap_or(0);
        return (first as u64 + 1 == source && script.number_or_zero("durationMs") > 0.0)
            .then(|| (0.0, script.number_or_zero("durationMs")))
            .into_iter()
            .collect();
    }
    parts
        .iter()
        .filter(|part| part.get("reuse").is_none() && source_of(script, part) == Some(source))
        .map(|part| {
            let start = part.number_or_zero("startMs");
            (start, start + part.number_or_zero("durationMs"))
        })
        .collect()
}

/// The inputs with a link none of whose footage is here, the ones the producer went on without too.
pub fn absent(script: &Value) -> Vec<Value> {
    brief(script)
        .into_iter()
        .zip(1_u64..)
        .filter(|(input, source)| {
            !input.text("url").is_empty()
                && !old_folder(script, input)
                && stretches(script, *source).is_empty()
        })
        .map(|(input, _)| input)
        .collect()
}

/// The brief as a turn reads it, each input with its number and where its footage is.
pub fn told(script: &Value) -> String {
    let clock = super::blocks::stamp;
    let lines: Vec<String> = brief(script)
        .iter()
        .zip(1_u64..)
        .map(|(input, source)| {
            let title = match input.text("title") {
                "" => input.text("url"),
                title => title,
            };
            let footage: Vec<String> = stretches(script, source)
                .iter()
                .map(|(start, end)| format!("[{}–{}]", clock(*start), clock(*end)))
                .collect();
            let place = if input.is_true("left") {
                "the producer went on without it".to_owned()
            } else if footage.is_empty() && old_folder(script, input) {
                "a Drive folder".to_owned()
            } else if footage.is_empty() {
                "no footage came in".to_owned()
            } else {
                format!("footage {}", footage.join(", "))
            };
            format!("{source}. {title}: {place}")
        })
        .collect();
    let what = if script.is_true("compilation") {
        "the new cases this script was asked to cover, each by its source number"
    } else {
        "the footage this script was asked to tell, by its source number"
    };
    format!("THE BRIEF ({what})\n{}", lines.join("\n"))
}

// ------------------------------------------------------------------------------------------------- the check

/// What the script lacks as anyone can see from it: a case of the brief with no footage, or none of its narration.
pub fn gaps(script: &Value) -> Vec<Value> {
    let clips = store::clips(script);
    if !script.is_true("compilation") {
        return if clips.iter().any(|clip| !store::is_cut_in(clip)) {
            Vec::new()
        } else {
            vec![blocker(
                "missing_footage",
                None,
                "The script has no footage.",
            )]
        };
    }
    let mut out = Vec::new();
    for (input, source) in brief(script).iter().zip(1_u64..) {
        if input.is_true("left") || old_folder(script, input) {
            continue;
        }
        let title = title_of(input, source);
        let here = stretches(script, source);
        if here.is_empty() {
            out.push(if input.text("url").is_empty() {
                blocker(
                    "missing_case",
                    Some(source),
                    &format!("{title} has no footage: add its link."),
                )
            } else {
                blocker(
                    "missing_case",
                    Some(source),
                    &format!("{title} didn't come in."),
                )
            });
            continue;
        }
        let within = |at: f64| here.iter().any(|(start, end)| at >= *start && at < *end);
        let of_it = |clip: &Value| {
            !store::is_cut_in(clip)
                && within((clip.number_or_zero("startMs") + clip.number_or_zero("endMs")) / 2.0)
        };
        if !clips.iter().any(of_it) {
            let heard = store::truthy(script.get("noSpeech"))
                || store::words(script)
                    .iter()
                    .any(|word| within(word.number_or_zero("startMs")));
            out.push(if heard {
                blocker(
                    "missing_footage",
                    Some(source),
                    &format!("None of {title} is in the script."),
                )
            } else {
                blocker(
                    "missing_transcript",
                    Some(source),
                    &format!("{title} has no transcript, so none of it is in the script."),
                )
            });
        } else if !clips.windows(2).any(
            |pair| matches!(pair, [a, b] if (of_it(a) && told_by(b)) || (told_by(a) && of_it(b))),
        ) {
            out.push(blocker(
                "missing_narration",
                Some(source),
                &format!("{title} has no narration."),
            ));
        }
    }
    out
}

fn told_by(clip: &Value) -> bool {
    store::is_cut_in(clip) && !clip.text("narration").trim().is_empty()
}

/// Whether Claude can fill a gap from what's here: the footage and its words are in, only the script lacks them.
pub fn fillable(gap: &Value) -> bool {
    matches!(gap.text("type"), "missing_footage" | "missing_narration")
        && gap.get("source").is_some_and(Value::is_u64)
}

/// Whether a blocker says a case is missing something, as a gap does. A wrong fact in a case with no footage is another
/// matter: filling the footage doesn't settle it, and it doesn't stand for the footage.
fn lacking(one: &Value) -> bool {
    one.text("type").starts_with("missing_")
}

/// What the script lacks now: what Rust sees, and what the last check left.
pub fn standing(script: &Value) -> Vec<Value> {
    let gaps = gaps(script);
    let same = |one: &Value, field: &str, value: &Value| one.get(field) == Some(value);
    let kept: Vec<&Value> = script
        .get("check")
        .map_or(&[][..], |check| check.items("blockers"))
        .iter()
        .filter(|one| match one.get("seen") {
            None => true,
            Some(seen) => gaps
                .iter()
                .any(|gap| same(gap, "type", seen) && gap.get("source") == one.get("source")),
        })
        .collect();
    let mut out: Vec<Value> = gaps
        .iter()
        // Said once: the check's own reason for a case tells more than Rust's.
        .filter(|gap| {
            gap.child("source").is_null()
                || !kept
                    .iter()
                    .any(|one| lacking(one) && one.get("source") == gap.get("source"))
        })
        .cloned()
        .collect();
    out.extend(kept.into_iter().cloned());
    out
}

/// Everything keeping the script from being ready now: what it lacks, and rewrites waiting on the producer.
fn open(script: &Value) -> Vec<Value> {
    let mut out = standing(script);
    match script.items("proposals").len() {
        0 => {}
        1 => out.push(blocker(
            "correction",
            None,
            "1 rewrite to accept or decline.",
        )),
        many => out.push(blocker(
            "correction",
            None,
            &format!("{many} rewrites to accept or decline."),
        )),
    }
    out
}

/// What a turn is told of the brief and what's open, and how to answer.
pub fn asks(script: &Value) -> String {
    let left: Vec<String> = standing(script)
        .iter()
        .map(|one| {
            let source = one
                .unsigned("source")
                .map_or_else(String::new, |source| format!(" (source {source})"));
            format!("- {}{source}: {}", one.text("type"), one.text("reason"))
        })
        .collect();
    let left = edit_formats::list_note!(left, "\n", "\n\nSTILL OPEN FROM THE LAST CHECK (give back in blockers only those your edits don't settle)\n{}").unwrap_or_default();
    format!("{}{left}\n\nWith your answer give {RULE}", told(script))
}

/// Writes what a check said into the script: the blockers, each marked where Rust sees the same gap.
pub fn set(script: &mut Value, blockers: Vec<Value>, pending: bool) {
    let gaps = gaps(script);
    let blockers: Vec<Value> = blockers
        .into_iter()
        .map(|mut one| {
            let gap = gaps.iter().find(|gap| {
                lacking(&one)
                    && gap.get("source").is_some_and(Value::is_u64)
                    && gap.get("source") == one.get("source")
            });
            let fields = store::object(&mut one);
            fields.remove("seen");
            if let Some(gap) = gap {
                fields.insert("seen".to_owned(), gap.value_or_null("type"));
            }
            one
        })
        .collect();
    store::object(script).put(
        "check",
        json!({ "at": now_ms(), "pending": pending, "blockers": blockers }),
    );
}

/// A final read that didn't end, or didn't say.
pub fn unread(why: &str) -> Value {
    blocker("review", None, &crate::diag::gist(why, MOST_REASON))
}

const CUT_OFF: &str = "The final read was cut off.";

fn pending(script: &Value) -> bool {
    script.pointer("/check/pending") == Some(&json!(true))
}

/// The script's blockers as the last check left them.
pub fn left(script: &Value) -> Vec<Value> {
    script
        .get("check")
        .map_or(&[][..], |check| check.items("blockers"))
        .to_vec()
}

/// Ends a check its job left running (stopped, failed, or cut off by a restart nothing carried on from): what it found
/// stays, with the read that didn't finish.
pub fn close(app: &App, dir: &Path) {
    if !store::read(dir).is_ok_and(|script| pending(&script)) {
        return;
    }
    let ended = app.script.update(
        dir,
        |script| {
            if pending(script) {
                let mut blockers = left(script);
                blockers.push(unread(CUT_OFF));
                set(script, blockers, false);
            }
        },
        true,
    );
    if let Err(error) = ended {
        crate::diag::warn!("script", "a script's check wasn't ended: {}", error.message);
    }
}

/// The script's readiness for its library row: `writing` while its checks run, `attention` with why, or `ready`. None
/// for one not written yet, or written before there were checks.
pub fn of(script: &Value) -> Option<Value> {
    let check = script.get("check").filter(|check| check.is_object())?;
    if !store::written(script) {
        return None;
    }
    let why = |open: &[Value]| -> Vec<String> {
        open.iter()
            .take(MOST_REASONS)
            .map(|one| crate::diag::gist(one.text("reason"), MOST_REASON))
            .collect()
    };
    let open = open(script);
    let mut row = Map::new();
    let state = if pending(script) {
        "writing"
    } else if open.is_empty() {
        "ready"
    } else {
        "attention"
    };
    row.put("state", json!(state));
    row.insert("at".to_owned(), check.value_or_null("at"));
    row.put("reasons", json!(why(&open)));
    Some(Value::Object(row))
}

/// A row's readiness as it's shown now: one still being checked long after its computer went quiet isn't any more.
pub fn shown(row: &Value, now: u64) -> Value {
    let Some(state) = row.get("readiness").filter(|one| one.is_object()) else {
        return Value::Null;
    };
    let mut state = state.clone();
    let at = state.unsigned("at").unwrap_or(0);
    if state.text("state") == "writing" && now.saturating_sub(at) > PENDING_MS {
        let mut why = state.items("reasons").to_vec();
        why.push(json!(CUT_OFF));
        let fields = store::object(&mut state);
        fields.put("state", "attention");
        fields.put("reasons", json!(why));
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: f64 = 60_000.0;

    /// A compilation of `cases` one-minute recordings, each with its narration and one clip of its footage, checked
    /// with nothing left.
    fn compilation(cases: usize) -> Value {
        let urls: Vec<String> = (0..cases)
            .map(|at| format!("https://youtu.be/aaaaaaaaaa{at}"))
            .collect();
        let mut clips = Vec::new();
        for at in 0..cases {
            let start = at as f64 * MIN;
            clips.push(json!({"id": format!("n{at}"), "kind": "cut-in", "narration": "He walked in.", "startMs": start, "endMs": start}));
            clips.push(json!({"id": format!("f{at}"), "startMs": start + 1_000.0, "endMs": start + 9_000.0}));
        }
        let mut script = json!({
            "title": "Ultra Psycho",
            "sourceKind": "compilation",
            "compilation": true,
            "brief": asked(&urls, &[]),
            "durationMs": cases as f64 * MIN,
            "parts": urls.iter().enumerate().map(|(at, url)| json!({
                "title": format!("Video {}", at + 1), "url": url, "source": at + 1, "startMs": at as f64 * MIN, "durationMs": MIN,
            })).collect::<Vec<_>>(),
            "words": (0..cases).map(|at| json!({"id": format!("w{at}"), "text": "hello", "startMs": at as f64 * MIN + 2_000.0, "endMs": at as f64 * MIN + 2_500.0})).collect::<Vec<_>>(),
            "clips": clips,
            "builtAt": 1,
        });
        let named: Vec<_> = (0..cases)
            .map(|at| (Some(at as u64 + 1), format!("Video {}", at + 1)))
            .collect();
        name(&mut script, &named);
        set(&mut script, Vec::new(), false);
        script
    }

    fn state(script: &Value) -> (String, Vec<String>) {
        let row = store::summary(script, None);
        let readiness = shown(&row, now_ms());
        (
            readiness.text("state").to_owned(),
            readiness.strings("reasons"),
        )
    }

    fn without_case(script: &mut Value, at: usize) {
        let gone = [format!("n{at}"), format!("f{at}")];
        store::object(script)
            .get_mut("clips")
            .and_then(Value::as_array_mut)
            .unwrap_or_else(|| panic!("clips"))
            .retain(|clip| !gone.iter().any(|id| id == clip.text("id")));
    }

    #[test]
    fn a_case_with_no_clips_is_never_ready_whatever_the_agent_said() {
        // JJ's "Ultra Psycho": nothing from case 2 of 6, and an empty list of blockers.
        let mut script = compilation(6);
        assert_eq!(state(&script), ("ready".to_owned(), vec![]));
        without_case(&mut script, 1);
        set(&mut script, Vec::new(), false);
        assert_eq!(
            state(&script),
            (
                "attention".to_owned(),
                vec!["None of “Video 2” is in the script.".to_owned()]
            )
        );
        assert!(gaps(&script).iter().all(fillable));
        // Footage without a word from the narrator is a gap too.
        let clips = store::object(&mut script)
            .get_mut("clips")
            .and_then(Value::as_array_mut)
            .unwrap_or_else(|| panic!("clips"));
        clips.remove(0);
        clips.insert(
            0,
            json!({"id": "f1", "startMs": MIN + 1_000.0, "endMs": MIN + 5_000.0}),
        );
        clips.insert(0, json!({"id": "f0b", "startMs": 0.0, "endMs": 500.0}));
        assert_eq!(state(&script).1, ["“Video 2” has no narration."]);
    }

    #[test]
    fn a_case_the_brief_names_is_missed_even_when_nothing_of_it_came_in() {
        // "Cops Thought No One Was Watching": the park case had no link, and seven rewrites waited.
        let mut script = compilation(3);
        let urls: Vec<String> = (0..3)
            .map(|at| format!("https://youtu.be/aaaaaaaaaa{at}"))
            .collect();
        store::object(&mut script).insert(
            "brief".to_owned(),
            asked(&urls, &["Case 4: the park".to_owned()]),
        );
        store::object(&mut script).insert(
            "proposals".to_owned(),
            json!((0..7).map(|at| json!({"id": at})).collect::<Vec<_>>()),
        );
        assert_eq!(
            state(&script),
            (
                "attention".to_owned(),
                vec![
                    "“Case 4: the park” has no footage: add its link.".to_owned(),
                    "7 rewrites to accept or decline.".to_owned(),
                ]
            )
        );
        // The rewrites are the producer's: a turn is never asked to give them back as its own.
        assert!(!asks(&script).contains("rewrites"));
        assert!(asks(&script).contains("4. Case 4: the park: no footage came in"));

        // The footage the producer then adds is that case's, and the script is whole once it's written in.
        let parts = store::parts(&script).to_vec();
        let mut part = json!({"title": "Park", "url": "https://youtu.be/ppppppppppp", "startMs": 3.0 * MIN, "durationMs": MIN});
        assert_eq!(claim(&script, &parts, &part), Some(4));
        store::object(&mut part).insert("source".to_owned(), json!(4));
        let fields = store::object(&mut script);
        fields.insert("proposals".to_owned(), json!([]));
        fields["parts"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("parts"))
            .push(part);
        fields["clips"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("clips"))
            .extend([
                json!({"id": "n3", "kind": "cut-in", "narration": "Then the park.", "startMs": 0, "endMs": 0}),
                json!({"id": "f3", "startMs": 3.0 * MIN, "endMs": 3.0 * MIN + 5_000.0}),
            ]);
        assert_eq!(state(&script), ("ready".to_owned(), vec![]));
    }

    #[test]
    fn a_blocker_rust_sees_too_goes_once_the_gap_is_filled_and_the_others_stay() {
        let mut script = compilation(3);
        let whole = script.clone();
        without_case(&mut script, 1);
        set(
            &mut script,
            vec![
                blocker("missing_footage", Some(2), "The arrest never made the cut."),
                blocker("correction", Some(3), "The sentence is wrong."),
            ],
            false,
        );
        // Said once for case 2, in the check's own words.
        assert_eq!(
            state(&script).1,
            ["The arrest never made the cut.", "The sentence is wrong."]
        );
        store::object(&mut script).insert("clips".to_owned(), whole["clips"].clone());
        assert_eq!(state(&script).1, ["The sentence is wrong."]);
        set(&mut script, Vec::new(), false);
        assert_eq!(state(&script).0, "ready");
    }

    #[test]
    fn a_case_nobody_transcribed_is_heard_before_it_is_written() {
        let mut script = compilation(3);
        without_case(&mut script, 1);
        let heard = script["words"].clone();
        store::object(&mut script)["words"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("words"))
            .remove(1);
        set(
            &mut script,
            vec![blocker(
                "missing_transcript",
                Some(2),
                "No transcribed speech was available.",
            )],
            false,
        );
        assert_eq!(standing(&script)[0].text("type"), "missing_transcript");
        assert!(!gaps(&script).iter().any(fillable));
        // Transcribed: what's left is writing it in, which Claude can do.
        store::object(&mut script).insert("words".to_owned(), heard);
        assert_eq!(standing(&script)[0].text("type"), "missing_footage");
        assert!(gaps(&script).iter().any(fillable));
    }

    #[test]
    fn camera_files_of_one_case_and_reused_cases_are_not_cases_of_their_own() {
        let mut script = compilation(3);
        // Case 2's folder held two camera files, only one of them used; a reused case plays beside them.
        store::object(&mut script)["parts"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("parts"))
            .extend([
                json!({"title": "Dash", "url": "https://youtu.be/ddddddddddd", "source": 2, "startMs": 3.0 * MIN, "durationMs": MIN}),
                json!({"title": "Old", "url": "https://youtu.be/ooooooooooo", "reuse": "https://youtu.be/ooooooooooo", "startMs": 4.0 * MIN, "durationMs": MIN}),
            ]);
        assert_eq!(state(&script).0, "ready");
        // One the producer went on without isn't asked for again.
        let mut fewer = compilation(3);
        without_case(&mut fewer, 2);
        store::object(&mut fewer)["parts"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("parts"))
            .pop();
        assert_eq!(state(&fewer).1, ["“Video 3” didn't come in."]);
        leave(&mut fewer, 3);
        assert_eq!(state(&fewer).0, "ready");
    }

    #[test]
    fn a_wrong_fact_outlasts_its_cases_missing_footage() {
        let mut script = compilation(2);
        let whole = script["clips"].clone();
        script["clips"].as_array_mut().unwrap().truncate(2);
        let wrong = blocker("correction", Some(2), "The date is wrong.");
        set(&mut script, vec![wrong.clone()], false);
        // Both are said, and the footage is still Edit's to fill.
        assert!(standing(&script).iter().any(fillable));
        assert!(standing(&script).contains(&wrong));
        script["clips"] = whole;
        assert_eq!(standing(&script), [wrong]);
        assert_eq!(state(&script).0, "attention");
    }

    #[test]
    fn a_check_still_running_says_writing_until_its_computer_is_long_gone() {
        let mut script = compilation(2);
        set(&mut script, Vec::new(), true);
        let row = store::summary(&script, None);
        assert_eq!(shown(&row, now_ms()).text("state"), "writing");
        let later = shown(&row, now_ms() + PENDING_MS + 1);
        assert_eq!(later["reasons"], json!([CUT_OFF]), "{later}");
        assert_eq!(later["state"], "attention");
        // A copy of it on another computer is listed the same way, whatever it was saved as.
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let data = super::super::data_of(&app);
        let mut listed = |id: &str, at: u64| {
            store::object(&mut script).insert("id".to_owned(), json!(id));
            script["check"]["at"] = json!(at);
            let dir = store::script_dir(&data, id).unwrap();
            app.script.write(&dir, &script).unwrap();
            let rows = app.script.lists.list(&data);
            let row = rows.iter().find(|row| row["id"] == id).unwrap();
            row["readiness"]["state"].clone()
        };
        assert_eq!(listed("aa11", now_ms()), "writing");
        assert_eq!(listed("aa12", now_ms() - PENDING_MS - 1), "attention");
        // A script from before there were checks says nothing, and so stays as it was.
        store::object(&mut script).remove("check");
        assert!(shown(&store::summary(&script, None), now_ms()).is_null());
    }

    #[test]
    fn blockers_are_read_strictly() {
        let script = compilation(2);
        let read = |value: Value| blockers_in(&value, &script);
        assert_eq!(read(json!({"blockers": []})), Ok(vec![]));
        assert!(read(json!({"report": "All in."})).is_err());
        assert!(read(json!({"blockers": "none"})).is_err());
        let one = |kind: &str, source: Value, reason: &str| {
            read(json!({"blockers": [{"type": kind, "source": source, "reason": reason}]}))
        };
        assert!(one("missing_case", json!(2), "It never came in.").is_ok());
        assert!(one("other", Value::Null, "The ending is cut off.").is_ok());
        assert!(one("missing_case", json!(3), "There is no third.").is_err());
        assert!(one("spelling", json!(1), "Check the name.").is_err());
        assert!(one("other", json!(1), " ").is_err());
    }

    #[test]
    fn a_script_of_one_source_needs_only_its_footage() {
        let mut script = json!({
            "title": "One case", "sourceKind": "drive", "sourceUrl": "https://drive.google.com/drive/folders/1AbCdEfGhIjKlMnOp",
            "parts": [{"title": "A", "url": "https://drive.google.com/file/d/1abcdefghijkl/view", "startMs": 0, "durationMs": MIN}],
            "durationMs": MIN, "builtAt": 1,
            "clips": [{"id": "a", "startMs": 0, "endMs": 4_000}],
        });
        set(&mut script, Vec::new(), false);
        assert_eq!(state(&script).0, "ready");
        assert!(
            told(&script).contains("footage [0:00–1:00]"),
            "{}",
            told(&script)
        );
        store::object(&mut script).insert("clips".to_owned(), json!([]));
        assert_eq!(state(&script).1, ["The script has no footage."]);
    }
}
