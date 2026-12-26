//! How an agent keeps what it's taught (teaching.ts, teaching_conflicts.ts, teaching_draft.ts, teaching_queue.ts):
//!
//! - **The rule** every agent is told (`keep_rule`, `DRAFT_RULE`): kept at once when the person says so plainly, asked
//!   at the end of the turn when it only might hold, never kept from a fix for this video alone.
//! - **A lesson's shape** (`lesson_refusal`): a memory is a line or two (`MEMORY_MOST`); a part, read when needed,
//!   takes a note and may be a whole guide of its lane (`part_most`), never a transcript. A change is a diff of exact
//!   words (`change_lesson`), the rest word for word.
//! - **Clashes and scope** (`review`): Claude (`app.asks`, a stand-in in tests) reads the new words against what's
//!   taught and against the person's own words; a clash or a reach past their words keeps nothing until they settle
//!   it. One note never rewrites a second lesson silently (`cross_lesson_rewrite_refusal`).
//! - **The draft** (`<home>/projects/<id>.draft.json`): what might be taught, unseen, moved word for word by
//!   teach_drafted. Clashes and scope are checked then, not as it's drafted. What comes back from other videos is kept
//!   without asking (asked_before.rs).
//! - **The queue** (`<home>/teaching-queue.json`): a lesson remembered while what's taught can't be read yet is kept
//!   here and saved once it reads, with its id as the version's source so it's never saved twice.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::skills::Skill;
use crate::{diag, App};

/// The tools that keep, change, draft or put away what a channel is taught: their answers are kept in the chat.
pub const TEACHING_TOOLS: [&str; 6] = [
    "remember",
    "save_to_library",
    "archive_in_library",
    "draft_teaching",
    "teach_drafted",
    "forget",
];

/// A memory, always in mind: a line or two.
pub const MEMORY_MOST: usize = 400;
/// Past this a part is a guide: refused when it reads as a transcript.
pub const GUIDE_FROM: usize = 2_400;

/// A part read when needed, by lane: up to a whole guide of that lane.
pub fn part_most(lane: &str) -> usize {
    match lane {
        "script" => 40_000,
        "thumbnails" => 24_000,
        "ideas" => 16_000,
        _ => 12_000,
    }
}

/// How long a changed lesson may be: its kind's most, or for one already past it, a little more than it was.
pub fn changed_most(most: usize, before: usize) -> usize {
    if before > most {
        before + 400
    } else {
        most
    }
}

/// `n` as en-US writes it (1,234).
pub fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// How many characters JavaScript counts in `text` (UTF-16 units).
pub fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

pub fn group_rule() -> &'static str {
    "This channel is in a group, so a lesson is the group's by default (for: \"group\"): every channel in it has it. It's this channel's alone (for: \"channel\") only when the feedback says it's for this one (\"for this channel\", \"just here\", \"because it's a compilation\", or names this channel)."
}

pub fn round_rule(word: &str) -> String {
    format!("A ROUND OF FEEDBACK KEPT WHOLE: when they ask you to remember feedback you've applied (\"remember all of this for the future\", \"keep these for next time\"), that's their yes to every note of it. Read it back first if it isn't all in front of you (pull_feedback with done: true, where you have it). Then go through every note: each lasting point is its own lesson (one remember each, the rule in general terms, the reviewer's words as reason); where several notes are one part of the work (how a section opens, how pictures are found and placed), keep them as one longer part with a note on when to read it, its rules whole. A note only about this {word} is kept as the rule behind it, or left when there's none. One that repeats or changes what's taught changes that lesson (the same name) only at the note's own scope: its changed lines with change, never by writing a long one out again, and never by widening another lesson past the note. End with the list of what you kept, by name, and what you left and why.")
}

/// The rule for an agent working on a `word` ("video"): `how` is the way it keeps one.
pub fn keep_rule(word: &str, how: &str, asks: bool, grouped: bool) -> String {
    let line = if grouped {
        "\"I'll remember this for the group: …\", or \"I'll remember this for this channel only: …\"".to_owned()
    } else {
        format!("\"I'll remember this for future {word}s: …\"")
    };
    let sure = format!(
        "KEEPING WHAT YOU'RE TAUGHT: when they tell you plainly to keep it (\"always…\", \"never…\", \"from now on…\", \"make this a rule\", \"we don't do that for any…\", \"remember this\", \"teach this\", \"keep that\"), {how} at once, the rule in general terms with their words, and end your reply with a line saying so ({line}). A thought, a liking or a wish said in passing is not that, even when it names every {word} (\"I like that lower third\", \"I think every {word} here should open on the loudest line\", \"maybe…\", \"it'd be nice if…\"). A fix for this {word} only (this clip, this name, this moment) is never kept. Keep the scope of their words exactly: if they say the case intros, the lesson governs the case intros alone — never the cases generally, all in-case subtitles, or the whole {word}; whatever part, section, effect, speaker or moment they name stays unmistakable in the lesson. One note changes only the lesson it is about: never rewrite another existing lesson wider from it. If the right rule would be wider or another lesson would have to change, show the person the exact wording and ask first (or draft it where you have a teaching draft); only a clear yes to that wording lets you keep it.{} {}",
        if grouped { format!(" {}", group_rule()) } else { String::new() },
        round_rule(word)
    );
    if !asks {
        return format!("{sure} Anything less sure than that, leave.");
    }
    format!(
        "{sure} When it could hold beyond this {word} but isn't told to be kept (said in passing as above, a taste that sounds general; \"throughout the entire {word}\" or \"everywhere\", which mean this {word}), don't keep it: end your reply with one short question naming it in a few words, whether to do it on every {word} from now on (several such notes: one question for all of them, never one each). Keep it only when their next words say yes (to all, or to the ones they name). If they go on without answering, it stays this {word}'s: don't keep it, and don't ask about it again."
    )
}

pub const DRAFT_RULE: &str = "YOUR TEACHING DRAFT: what could become this channel's teaching but isn't said to hold (a taste that sounds general, an effect or a sound they liked, a fix that might hold for every video, a thought or liking said in passing however general) goes into your draft as you work, quietly, with draft_teaching: each lesson in the words it will be kept in, with its lane; each effect by its folder. Every drafted lesson keeps the scope of the person's words exactly, never wider (the case intros are never the cases or all in-case subtitles). The person never sees it; you're shown it with each of their messages. Still ask at the end of your turn as above, and mark what you asked (asked). A yes: teach_drafted with its names. A no: drop it. Unanswered, it stays in the draft and isn't asked again on this video. ASKED FOR ON OTHER VIDEOS TOO: draft_teaching answers with what the channel's other videos asked for and never kept. When one is really the same ask (not only some of the same words) and no lesson says it, that it came back is their yes: don't ask. Keep it at once with teach_drafted's repeats, and end your reply with a line for it, counting this video: \"You've asked for this on 3 videos, so I'll do it from now on: a riser into every cut-in.\" It's the only thing kept without their word, so never for what is this case's alone (its people, places, moments). A no to it: put it away (archive_in_library) and keep it to this video. Refused because it goes against what's taught: leave it, and say in that line which lesson it goes against and that you haven't changed it. \"Teach everything we talked about\" (\"teach this\", \"keep all of that\") is their yes to the whole draft: teach_drafted, then name what was kept and what wasn't, and why. They can ask what's in it, or tell you to drop one. Only what they plainly tell you to keep is kept at once, as above, never drafted. DRAFT EVERY NOTE ON HOW THINGS ARE DONE, before your reply, in every turn that has one, even one said as a fix for this video or that you only answer: where something sits, how it looks, sounds, moves or cuts, which music, how often (\"put the date on top of the map\", \"a riser before the cut-ins\", \"not this song\"). The draft is the only way the next video knows it was asked for here. Only what is this case's alone is neither drafted nor kept: a name, a typo, a wrong clip, one moment cut or moved.";

/// How a refusal says a lesson goes against one that's taught (`refusal`, `scope_clash_refusal`).
pub const CONTRADICTS: &str = "contradicts what's taught already:\n";

/// The lines a refusal quotes as contradicted, without what it tells the agent to do about them.
pub fn contradicted(refusal: &str) -> Option<String> {
    let (_, after) = refusal.split_once(CONTRADICTS)?;
    let lines: Vec<&str> = after
        .lines()
        .take_while(|line| line.starts_with("- "))
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// A lesson changed in place, as a diff: each change's `old` words, found exactly once, become its `new`, in order.
/// The whole new text, and the words put in (what a clash is checked on).
pub fn change_lesson(
    name: &str,
    text: &str,
    given: Option<&Value>,
) -> Result<(String, String), String> {
    let changes = match given.and_then(Value::as_array) {
        Some(changes) if !changes.is_empty() && changes.len() <= 20 => changes,
        _ => {
            return Err(format!(
                "change is a list of 1 to 20 {{old, new}}: the exact words in {name} as it is now, and what they become"
            ))
        }
    };
    let mut out = text.to_owned();
    let mut added = Vec::new();
    for (at, one) in changes.iter().enumerate() {
        let old = one
            .get("old")
            .and_then(Value::as_str)
            .filter(|old| !old.is_empty());
        let next = one.get("new").and_then(Value::as_str);
        let (Some(old), Some(next)) = (old, next) else {
            return Err(format!(
                "change {} is {{old: words in {name}, new: what they become (\"\" takes them out)}}",
                at + 1
            ));
        };
        let found = out.matches(old).count();
        if found != 1 {
            return Err(format!(
                "change {}: {}: copy them exactly from your instructions{}. Nothing was changed.",
                at + 1,
                if found == 0 {
                    format!("{name} doesn't have those words as written")
                } else {
                    format!("those words are in {name} {found} times")
                },
                if found > 1 {
                    ", with enough around them to be found once"
                } else {
                    ""
                }
            ));
        }
        out = out.replacen(old, next, 1);
        if !next.trim().is_empty() {
            added.push(next.trim().to_owned());
        }
    }
    if out.trim().is_empty() {
        return Err(format!(
            "that would leave {name} empty: put it away instead"
        ));
    }
    Ok((out.trim().to_owned(), added.join("\n")))
}

fn stamp() -> Option<&'static regex::Regex> {
    static STAMP: OnceLock<Option<regex::Regex>> = OnceLock::new();
    STAMP
        .get_or_init(|| {
            regex::Regex::new(r"^\s*[\[(]?\d{1,2}:\d{2}(:\d{2})?([.,]\d+)?[\])]?(\s|-->|$)").ok()
        })
        .as_ref()
}

fn speaker() -> Option<&'static regex::Regex> {
    static SPEAKER: OnceLock<Option<regex::Regex>> = OnceLock::new();
    SPEAKER
        .get_or_init(|| regex::Regex::new(r"^\s*[A-Z][A-Za-z .'-]{0,30}:\s+\S").ok())
        .as_ref()
}

/// Why `text` can't be kept as a lesson of `lane` (None when it can): too long for its kind, or a guide-length text
/// that reads as a transcript rather than rules.
pub fn lesson_refusal(
    text: &str,
    lane: &str,
    part: bool,
    most: usize,
    before: Option<usize>,
) -> Option<String> {
    let length = js_len(text);
    if length > most {
        let over = length - most;
        let counted = match before {
            None => format!("this is {}, over by {}", grouped(length), grouped(over)),
            Some(before) => format!(
                "the whole lesson after a change counts: {} there now {} {} from this change = {}, over by {}",
                grouped(before),
                if length >= before { "+" } else { "−" },
                grouped(length.abs_diff(before)),
                grouped(length),
                grouped(over)
            ),
        };
        let how = if part {
            "keep the part to its rules, not their history"
        } else if before.is_none() {
            "a line or two, in the person's words (a longer part, read when needed, takes a note)"
        } else {
            "shorten the new words, or take out ones the lesson no longer needs in the same change"
        };
        let shown = if part || before.is_none() {
            String::new()
        } else {
            format!(". As changed it would read:\n{text}")
        };
        return Some(format!(
            "at most {} characters ({counted}): {how}{shown}",
            grouped(most)
        ));
    }
    if !part || length <= GUIDE_FROM {
        return None;
    }
    let lines: Vec<&str> = text
        .split('\n')
        .filter(|line| !line.trim().is_empty())
        .collect();
    let stamped = lines
        .iter()
        .filter(|line| stamp().is_some_and(|stamp| stamp.is_match(line)))
        .count();
    let spoken = lines
        .iter()
        .filter(|line| speaker().is_some_and(|speaker| speaker.is_match(line)))
        .count();
    #[allow(clippy::cast_precision_loss)]
    let (total, stamped, spoken) = (lines.len() as f64, stamped as f64, spoken as f64);
    if total >= 20.0 && (stamped >= total / 4.0 || spoken >= total * 2.0 / 5.0) {
        return Some(format!(
            "that reads as a transcript, not a {}: keep the rules it teaches, in a few lines each, never the words said in a video",
            if lane == "edit" { "part of the edit" } else { "guide" }
        ));
    }
    None
}

/// What a remember with `dry_run` answers, nothing kept.
#[allow(clippy::too_many_arguments)]
pub fn dry_run(
    name: &str,
    text: &str,
    most: usize,
    before: Option<&str>,
    refused: Option<&str>,
    clashes: &str,
    scope: &str,
    rewrite: Option<&str>,
) -> String {
    let length = format!(
        "{} of at most {} characters{}",
        grouped(js_len(text)),
        grouped(most),
        before
            .map(|before| format!("; {} now", grouped(js_len(before))))
            .unwrap_or_default()
    );
    let first = |said: &str| said.split('\n').next().unwrap_or_default().to_owned();
    [
        format!("Dry run, nothing kept. {name} would read ({length}):"),
        text.to_owned(),
        String::new(),
        format!(
            "Length: {}",
            refused.map_or_else(
                || "fits".to_owned(),
                |refused| format!("refused: {}", first(refused))
            )
        ),
        format!("Scope against the person's words: {scope}"),
        format!(
            "Same-note rewrite: {}",
            rewrite.map_or_else(
                || "none".to_owned(),
                |rewrite| format!("refused: {}", first(rewrite))
            )
        ),
        format!("Clashes with what's taught: {clashes}"),
    ]
    .join("\n")
}

// ── One note never rewrites a second lesson silently ──

const NOTE_REWRITE_WINDOW_MS: u64 = 2 * 60 * 60_000;

/// Each note's lessons saved lately: the lesson and when.
type NoteSaves = Mutex<HashMap<String, Vec<(String, u64)>>>;

fn note_saves() -> &'static NoteSaves {
    static SAVES: OnceLock<NoteSaves> = OnceLock::new();
    SAVES.get_or_init(Mutex::default)
}

fn note_key(project: &str, reason: &str) -> Option<String> {
    let plain = reason
        .trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let without_speaker = regex::Regex::new(r"^[a-z][a-z .'-]{0,40}:\s+")
        .map(|pattern| pattern.replace(&plain, "").into_owned())
        .unwrap_or_else(|_| plain.clone());
    let key = if js_len(&without_speaker) >= 12 {
        without_speaker
    } else {
        plain
    };
    let words = key
        .split(' ')
        .filter(|one| {
            one.chars()
                .any(|char| char.is_ascii_lowercase() || char.is_ascii_digit())
        })
        .count();
    if js_len(&key) < 12 || words < 3 {
        return None;
    }
    Some(format!(
        "{project}\n{}",
        key.chars().take(500).collect::<String>()
    ))
}

fn prune_notes(saves: &mut HashMap<String, Vec<(String, u64)>>) {
    let now = crate::files::now_ms();
    saves.retain(|_, kept| {
        kept.retain(|(_, at)| now.saturating_sub(*at) < NOTE_REWRITE_WINDOW_MS);
        let extra = kept.len().saturating_sub(10);
        kept.drain(..extra);
        !kept.is_empty()
    });
}

/// Why `skill` may not be rewritten from `reason` yet: the same note already kept or changed another lesson here.
pub fn cross_lesson_rewrite_refusal(
    project: &str,
    reason: &str,
    skill: &str,
    rewriting: bool,
) -> Option<String> {
    if !rewriting {
        return None;
    }
    let key = note_key(project, reason)?;
    let mut saves = note_saves().lock();
    prune_notes(&mut saves);
    let prior = saves
        .get(&key)?
        .iter()
        .find(|(one, _)| one != skill)?
        .0
        .clone();
    let quote = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    let short = if js_len(&quote) > 140 {
        format!("{}…", quote.chars().take(139).collect::<String>())
    } else {
        quote
    };
    Some(format!(
        "Not changed yet: the same note{} was already used for {prior} here. One person's note never rewrites another lesson silently. Show the person the exact wording you would put in {skill} and ask whether this note may change that lesson; only once they say yes, remember it again with settled (their yes). Otherwise leave {skill} as it is, or draft the wording first.",
        if short.is_empty() { String::new() } else { format!(" (\"{short}\")") }
    ))
}

/// Notes a lesson kept or tried from `reason`.
pub fn note_lesson_used(project: &str, reason: &str, skill: &str) {
    let Some(key) = note_key(project, reason) else {
        return;
    };
    let mut saves = note_saves().lock();
    prune_notes(&mut saves);
    let kept = saves.entry(key).or_default();
    kept.push((skill.to_owned(), crate::files::now_ms()));
    let extra = kept.len().saturating_sub(10);
    kept.drain(..extra);
}

// ── Clashes and scope (teaching_conflicts.ts) ──

/// A rule taught already that the new lesson can't stand beside, or a line that reaches past the person's words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// "conflict", "broader-than-reason" or "override-beyond-reason".
    pub kind: String,
    pub skill: String,
    pub line: String,
    pub why: String,
    pub subject: Option<String>,
}

/// The model's answer: what it contradicts (None: couldn't be checked) and where it reaches past its quote.
#[derive(Clone, Debug, Default)]
pub struct Review {
    pub conflicts: Option<Vec<Problem>>,
    pub scope: Vec<Problem>,
}

const SYSTEM: &str = "A teacher is keeping a new lesson for a video team's AI editor, beside the lessons it has already. List each existing lesson line the new one contradicts: where doing both is impossible or they tell the editor opposite things about the same thing (e.g. \"white words in a black box, with speaker labels\" against \"all white, no box, no labels\"; \"music under the footage\" against \"no music under the footage\"). Not a contradiction: a lesson that adds to another, narrows it with a clear scope (\"only in the intro\", \"for this channel\"), or covers something else; a lesson about one part of the edit (the intro and its teasers, the outro, a title card, a 911 call, one effect) governs that part, so a general rule it departs from there is its exception, not a clash. Flag only what an editor couldn't follow both of in the same place. Read each line for its subject, the thing it governs, from the lesson it's in: two lines clash only when they govern the same thing. Lines that share words but not a subject never clash (a title card's level against a date title's; \"one song at a time, never two overlapping\" against a crossfade from one bed into the next, which is a change of song, not two playing on). When the new lesson changes words in one that's there, read the words it puts in as part of that lesson, about what it's about. Quote the clashing line exactly as the existing lesson has it, name that lesson, name the subject both govern in a few words, and say why in a few words. None: an empty list. SCOPE IS A HARD LIMIT: when the person's words are given, the lesson may rephrase them as a rule but may cover no more moments, footage, text, sections, cases or channels than they named. If they said \"the case intros\", the lesson governs the case intros alone — never the cases generally, in-case footage, all in-case subtitles, or the whole video; if they named one section, effect, speaker or moment, that limit must remain unmistakable in the lesson. When the words open with \"Asked for on N videos\" and quote each, asking again is their yes to it on every video of the channel: that breadth is theirs, and wherever one quote is wider than another the wider holds; a part, section or effect all of them name still limits it. Do not flag a lesson merely because the quote is terse or an attribution alone, and do not flag breadth the quote itself plainly asks for (all, every, always, throughout, the whole video). In scope_problems, list broader-than-reason when the new or changed lesson itself drops a narrowing qualifier or otherwise covers more than the quote; list override-beyond-reason when it rewrites, contradicts or overrules an existing lesson over a wider scope than the quote permits. A clearly narrow exception inside its own part is neither. For each scope problem, skill is the lesson the offending line is in (the new one's name or the existing lesson's), line quotes that lesson exactly, subject is what it governs, and why says in a few words how it passes the quote. None: an empty list.";

fn schema() -> Value {
    let item = json!({
        "type": "object",
        "properties": { "skill": { "type": "string" }, "line": { "type": "string" }, "subject": { "type": "string" }, "why": { "type": "string" } },
        "required": ["skill", "line", "subject", "why"],
    });
    json!({
        "type": "object",
        "properties": {
            "conflicts": { "type": "array", "items": item },
            "scope_problems": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["broader-than-reason", "override-beyond-reason"] },
                        "skill": { "type": "string" }, "line": { "type": "string" }, "subject": { "type": "string" }, "why": { "type": "string" },
                    },
                    "required": ["kind", "skill", "line", "subject", "why"],
                },
            },
        },
        "required": ["conflicts", "scope_problems"],
    })
}

/// Whether `line` is in `text` as it's written, give or take case, spacing, quote marks and markdown, and an elision.
pub fn quotes(text: &str, line: &str) -> bool {
    let plain = |words: &str| {
        words
            .to_lowercase()
            .chars()
            .filter(|char| {
                !matches!(
                    char,
                    '*' | '_'
                        | '`'
                        | '"'
                        | '\''
                        | '\u{2018}'
                        | '\u{2019}'
                        | '\u{201c}'
                        | '\u{201d}'
                )
            })
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let whole = plain(text);
    let parts: Vec<String> = line
        .split("...")
        .flat_map(|part| part.split('\u{2026}'))
        .map(plain)
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return false;
    }
    let mut from = 0;
    for part in parts {
        let Some(at) = whole.get(from..).and_then(|rest| rest.find(&part)) else {
            return false;
        };
        from += at + part.len();
    }
    true
}

fn field(one: &Value, name: &str) -> String {
    one.get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

/// The lessons taught already that `text`, kept as `name` for `reason`, contradicts, and where it reaches past the
/// person's words. None when it couldn't be checked (no model now): the lesson is kept, and the agent says it wasn't.
pub async fn review(
    app: &App,
    name: &str,
    text: &str,
    known: &[Skill],
    whole: Option<&str>,
    reason: Option<&str>,
) -> Option<Review> {
    let others: Vec<&Skill> = known
        .iter()
        .filter(|one| one.name != name && !one.text.trim().is_empty())
        .collect();
    let quoted = reason.map(str::trim).unwrap_or_default();
    let quote = if js_len(quoted) > 2_000 {
        format!("{}…", quoted.chars().take(2_000).collect::<String>())
    } else {
        quoted.to_owned()
    };
    if others.is_empty() && quote.is_empty() {
        return Some(Review {
            conflicts: Some(Vec::new()),
            scope: Vec::new(),
        });
    }
    let given = match whole {
        Some(whole) if whole.trim() != text.trim() => format!(
            "The new lesson, \"{name}\", as it will read whole after a change:\n{whole}\n\nThe words the change puts in it (check these):\n{text}"
        ),
        _ => format!("The new lesson, \"{name}\":\n{text}"),
    };
    let joined = others
        .iter()
        .map(|one| {
            format!(
                "--- {}{}\n{}",
                one.name,
                one.note
                    .as_deref()
                    .map(|note| format!(" ({note})"))
                    .unwrap_or_default(),
                one.text
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut parts = vec![given];
    if !quote.is_empty() {
        parts.push(format!(
            "THE PERSON'S WORDS THIS IS KEPT FROM (its outer scope):\n{quote}"
        ));
    }
    parts.push(format!(
        "The lessons it joins:\n{}",
        if joined.is_empty() {
            "(none)".to_owned()
        } else {
            joined
        }
    ));
    let question = crate::ask_claude::Question::new(
        crate::ask_claude::SONNET,
        SYSTEM,
        parts.join("\n\n"),
        "Claude sonnet checking a lesson against what's taught",
    )
    .with_schema(schema());
    let answer = match crate::ask_claude::ask_json(app, question).await {
        Ok(answer) => answer,
        Err(error) => {
            diag::warn(
                "teaching",
                &format!("checking {name} against what's taught: {error}"),
            );
            return None;
        }
    };
    let by_name: HashMap<&str, &str> = others
        .iter()
        .map(|one| (one.name.as_str(), one.text.as_str()))
        .collect();
    let listed = answer
        .get("conflicts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let found: Vec<Problem> = listed
        .iter()
        .filter_map(|one| {
            let skill = one.get("skill").and_then(Value::as_str)?;
            let line = field(one, "line");
            (by_name.contains_key(skill) && !line.is_empty()).then(|| Problem {
                kind: "conflict".to_owned(),
                skill: skill.to_owned(),
                line,
                why: field(one, "why"),
                subject: Some(field(one, "subject")).filter(|subject| !subject.is_empty()),
            })
        })
        .collect();
    let quoted_ones: Vec<Problem> = found
        .iter()
        .filter(|one| {
            quotes(
                by_name.get(one.skill.as_str()).copied().unwrap_or_default(),
                &one.line,
            )
        })
        .cloned()
        .collect();
    if quoted_ones.len() < found.len() {
        diag::warn(
            "teaching",
            &format!(
                "checking {name}: {} clash(es) quoted a line its lesson doesn't have",
                found.len() - quoted_ones.len()
            ),
        );
    }
    let conflicts = if !found.is_empty() && quoted_ones.is_empty() {
        None
    } else {
        Some(quoted_ones)
    };
    let changed_whole = whole.unwrap_or(text);
    let scope: Vec<Problem> = answer
        .get("scope_problems")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|one| {
            let kind = one.get("kind").and_then(Value::as_str)?;
            if kind != "broader-than-reason" && kind != "override-beyond-reason" {
                return None;
            }
            let (skill, line) = (field(one, "skill"), field(one, "line"));
            if skill.is_empty() || line.is_empty() {
                return None;
            }
            let there = if skill == name {
                changed_whole
            } else {
                by_name.get(skill.as_str()).copied().unwrap_or_default()
            };
            quotes(there, &line).then(|| Problem {
                kind: kind.to_owned(),
                skill,
                line,
                why: field(one, "why"),
                subject: Some(field(one, "subject")).filter(|subject| !subject.is_empty()),
            })
        })
        .collect();
    Some(Review { conflicts, scope })
}

fn why(one: &Problem) -> String {
    let said: Vec<String> = [
        one.subject
            .as_ref()
            .map(|subject| format!("on {subject}"))
            .unwrap_or_default(),
        one.why.clone(),
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect();
    if said.is_empty() {
        String::new()
    } else {
        format!(" ({})", said.join(": "))
    }
}

fn clash_lines(found: &[Problem]) -> String {
    found
        .iter()
        .map(|one| format!("- {}: \"{}\"{}", one.skill, one.line, why(one)))
        .collect::<Vec<_>>()
        .join("\n")
}

fn scope_lines(found: &[Problem]) -> String {
    found
        .iter()
        .map(|one| {
            format!(
                "- {}, {}: \"{}\"{}",
                one.skill,
                if one.kind == "broader-than-reason" {
                    "wider than the quote"
                } else {
                    "overrides another lesson beyond the quote"
                },
                one.line,
                why(one)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// What the agent is told when the lesson isn't kept for its conflicts.
pub fn refusal(found: &[Problem], put_away: &str) -> String {
    format!(
        "Not kept yet: it contradicts what's taught already:\n{}\nTell the person, quoting both in a line each, and ask which holds, in one short question. Keep it only once they answer: remember it again with settled (their words), then change the other to match (remember it with change on just that line, or {put_away} if it all goes), so the two never stand together. If they say the old one holds, don't keep the new one.",
        clash_lines(found)
    )
}

/// What the agent is told when a lesson reaches past the person's words.
pub fn scope_refusal(found: &[Problem]) -> String {
    format!(
        "Not kept yet: it reaches past the person's words:\n{}\nKeep the quote's limits exactly (if they said \"the case intros\", the lesson says the case intros — never the cases generally or all in-case subtitles). Show the person the exact wording before any wider rule or change to another lesson; only once they say yes to that wording, remember it again with settled (their yes). Otherwise rewrite it inside the quote (a drafted one too: draft it again narrower, then keep it).",
        scope_lines(found)
    )
}

/// Both a reach past the person's words and a clash: one question settles both.
pub fn scope_clash_refusal(scope: &[Problem], clashes: &[Problem], put_away: &str) -> String {
    format!(
        "Not kept yet: it reaches past the person's words:\n{}\nIt also contradicts what's taught already:\n{}\nKeep the quote's limits exactly. Ask the person one short question that settles both: whether they mean the exact wider wording, and which lesson holds where they conflict. Only once they answer both, remember it again with settled (their words), then change the other lesson to match (remember it with change on just that line, or {put_away} if it all goes).",
        scope_lines(scope),
        clash_lines(clashes)
    )
}

/// A dry run's word on scope.
pub fn scope_dry_line(found: &[Problem]) -> String {
    if found.is_empty() {
        return "inside the person's words".to_owned();
    }
    format!("would not be kept as it stands:\n{}", scope_lines(found))
}

/// A dry run's word on clashes.
pub fn dry_line(found: Option<&[Problem]>) -> String {
    match found {
        None => "couldn't be checked just now".to_owned(),
        Some([]) => "none".to_owned(),
        Some(found) => format!(
            "would not be kept as it stands:\n{}\n(keeping it anyway needs settled: the person's answer on which holds)",
            clash_lines(found)
        ),
    }
}

/// The line a kept lesson's answer ends with when it couldn't be checked.
pub const UNCHECKED: &str = " It couldn't be checked against what's taught just now: if it might clash with a lesson there, say so to the person.";

// ── The draft (teaching_draft.ts) ──

/// The lanes a lesson can be drafted for.
pub const DRAFT_LANES: [&str; 4] = ["edit", "script", "ideas", "thumbnails"];
pub const LESSONS_MOST: usize = 40;
pub const EFFECTS_MOST: usize = 20;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DraftLesson {
    pub name: String,
    pub lane: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, rename = "for", skip_serializing_if = "Option::is_none")]
    pub for_: Option<String>,
    pub said: String,
    #[serde(default)]
    pub at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<bool>,
    /// Asked for again on another video and not kept: what's taught that it goes against (asked_before.rs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub against: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DraftEffect {
    pub name: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_override: Option<bool>,
    #[serde(default, rename = "as", skip_serializing_if = "Option::is_none")]
    pub as_: Option<String>,
    pub category: String,
    pub note: String,
    pub brief: String,
    #[serde(default, rename = "for", skip_serializing_if = "Option::is_none")]
    pub for_: Option<String>,
    pub said: String,
    #[serde(default)]
    pub at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Draft {
    #[serde(default)]
    pub saved_at: u64,
    #[serde(default)]
    pub lessons: Vec<DraftLesson>,
    #[serde(default)]
    pub effects: Vec<DraftEffect>,
}

pub fn draft_path(home: &Path, project: &str) -> PathBuf {
    home.join("projects").join(format!("{project}.draft.json"))
}

/// The project's draft (empty when it has none, or it can't be read).
pub fn read_draft(home: &Path, project: &str) -> Draft {
    std::fs::read_to_string(draft_path(home, project))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .map(|value| Draft {
            saved_at: value.get("savedAt").and_then(Value::as_u64).unwrap_or(0),
            lessons: value
                .get("lessons")
                .and_then(Value::as_array)
                .map(|all| {
                    all.iter()
                        .filter_map(|one| serde_json::from_value(one.clone()).ok())
                        .collect()
                })
                .unwrap_or_default(),
            effects: value
                .get("effects")
                .and_then(Value::as_array)
                .map(|all| {
                    all.iter()
                        .filter_map(|one| serde_json::from_value(one.clone()).ok())
                        .collect()
                })
                .unwrap_or_default(),
        })
        .unwrap_or_default()
}

fn draft_key(project: &str) -> String {
    format!("edit/drafts/{project}.json")
}

// A pull and a local save both compare the timestamp under this lock.
// A concurrent change must never be silently replaced by a stale copy.
static DRAFT_DISK: Mutex<()> = Mutex::new(());

/// Save a local draft without scheduling a cloud upload.
pub fn write_draft(home: &Path, project: &str, draft: &Draft) -> Result<(), String> {
    commit_draft(home, project, draft).map(|_| ())
}

fn commit_draft(home: &Path, project: &str, draft: &Draft) -> Result<u64, String> {
    let _writing = DRAFT_DISK.lock();
    if read_draft(home, project).saved_at != draft.saved_at {
        return Err("The teaching draft changed. Read it again before saving.".into());
    }
    let mut kept = draft.clone();
    kept.saved_at = crate::files::now_ms().max(
        draft
            .saved_at
            .checked_add(1)
            .ok_or("Invalid draft timestamp")?,
    );
    let text = serde_json::to_string_pretty(&kept).map_err(|error| error.to_string())?;
    crate::files::write_atomic(&draft_path(home, project), text.as_bytes())
        .map_err(|error| error.to_string())?;
    Ok(kept.saved_at)
}

/// A settled draft goes to the team's cloud, including an empty one
/// after its last lesson is adopted or dismissed.
pub fn save_draft(app: &Arc<App>, project: &str, draft: &Draft) -> Result<(), String> {
    let saved = commit_draft(app.store.home(), project, draft)?;
    if app.cloud.enabled() && crate::store::valid_id(project) {
        let (app, project) = (Arc::clone(app), project.to_owned());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            // Serialize uploads so an old, slow upload cannot win a race with a newer one.
            static UPLOADING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
            let _order = UPLOADING.lock().await;
            let Ok(bytes) = tokio::fs::read(draft_path(app.store.home(), &project)).await else {
                return;
            };
            if serde_json::from_slice::<Draft>(&bytes).is_ok_and(|draft| draft.saved_at == saved) {
                if let Err(error) = app.cloud.upload_bytes(bytes, &draft_key(&project)).await {
                    diag::warn(
                        "teaching",
                        &format!("{project}: saving the teaching draft to the cloud: {error}"),
                    );
                }
            }
        });
    }
    Ok(())
}

fn take_draft(home: &Path, project: &str, text: &str) -> Result<bool, String> {
    let theirs: Draft = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let _writing = DRAFT_DISK.lock();
    if theirs.saved_at <= read_draft(home, project).saved_at {
        return Ok(false);
    }
    crate::files::write_atomic(&draft_path(home, project), text.as_bytes())
        .map_err(|error| error.to_string())?;
    Ok(true)
}

/// A project brought to this computer carries the newest draft with it.
pub(crate) async fn pull_draft(app: &Arc<App>, project: &str) -> Result<(), String> {
    if !app.cloud.enabled() || !crate::store::valid_id(project) {
        return Ok(());
    }
    if let Some(text) = crate::teaching_read::cloud_text(app, &draft_key(project)).await? {
        let (home, project) = (app.store.home().to_path_buf(), project.to_owned());
        tokio::task::spawn_blocking(move || take_draft(&home, &project, &text))
            .await
            .map_err(|error| error.to_string())??;
    }
    Ok(())
}

fn short(text: &str, most: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if js_len(&line) <= most {
        line
    } else {
        format!(
            "{}… ({} characters)",
            line.chars().take(most).collect::<String>(),
            js_len(text)
        )
    }
}

/// The draft as the agent is shown it with each of the person's messages; "" when it's empty.
pub fn draft_context(draft: &Draft) -> String {
    if draft.lessons.is_empty() && draft.effects.is_empty() {
        return String::new();
    }
    let mut lines: Vec<String> = draft
        .lessons
        .iter()
        .map(|one| {
            format!(
                "- lesson {} [{}{}{}]: {}",
                one.name,
                one.lane,
                if one.for_.as_deref() == Some("channel") {
                    ", this channel only"
                } else {
                    ""
                },
                if one.asked == Some(true) {
                    "; asked"
                } else {
                    ""
                },
                short(&one.text, 140)
            )
        })
        .collect();
    lines.extend(draft.effects.iter().map(|one| {
        format!(
            "- {} {}{} [{}{}]: {}",
            one.kind,
            one.name,
            one.as_
                .as_deref()
                .filter(|as_| *as_ != one.name)
                .map(|as_| format!(" (kept as {as_})"))
                .unwrap_or_default(),
            one.category,
            if one.asked == Some(true) {
                "; asked"
            } else {
                ""
            },
            short(&one.note, 100)
        )
    }));
    format!(
        "(Edit, automatically) YOUR TEACHING DRAFT, unseen by the person (draft_teaching changes it, teach_drafted keeps it):\n{}",
        lines.join("\n")
    )
}

// ── The queue (teaching_queue.ts) ──

const QUEUE: &str = "teaching-queue.json";
const TRIED_MOST: u64 = 3;
const RETRY_MS: [u64; 3] = [0, 5_000, 30_000];
/// What the person hears for a lesson held here until the cloud answers.
pub const QUEUED_LINE: &str = "kept; it will reach the cloud when it answers";

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Queued {
    id: String,
    at: u64,
    project: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    channel: Option<String>,
    args: Value,
    state: String,
    tries: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    not_before: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn read_queue(home: &Path) -> Vec<Queued> {
    std::fs::read_to_string(home.join(QUEUE))
        .ok()
        .and_then(|text| serde_json::from_str::<Vec<Value>>(&text).ok())
        .map(|all| {
            all.into_iter()
                .filter_map(|one| serde_json::from_value(one).ok())
                .collect()
        })
        .unwrap_or_default()
}

fn write_queue(home: &Path, entries: &[Queued]) {
    if let Ok(text) = serde_json::to_string_pretty(entries) {
        let _ = crate::files::write_atomic(&home.join(QUEUE), format!("{text}\n").as_bytes());
    }
}

fn stable(value: &Value) -> String {
    match value {
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(stable).collect::<Vec<_>>().join(",")
        ),
        Value::Object(fields) => {
            let mut keys: Vec<&String> = fields.keys().collect();
            keys.sort();
            format!(
                "{{{}}}",
                keys.iter()
                    .map(|key| format!(
                        "{}:{}",
                        Value::String((*key).clone()),
                        stable(fields.get(*key).unwrap_or(&Value::Null))
                    ))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }
        other => other.to_string(),
    }
}

/// A call's stable id: the hash of its project and arguments.
pub fn queue_id(project: &str, args: &Value) -> String {
    let digest = Sha256::digest(stable(&json!({ "project": project, "args": args })).as_bytes());
    crate::effects::hex(&digest).chars().take(24).collect()
}

/// Whether a cloud mutation's answer never usefully came back (offline, the relay down or its 5xx).
pub fn cloud_unanswered(failure: &crate::cloud::ConvexFailure) -> bool {
    use crate::cloud::ConvexKind;
    match failure.kind {
        ConvexKind::Unreachable => true,
        ConvexKind::Relay => failure
            .status
            .is_some_and(|status| status == 408 || status == 429 || status >= 500),
        ConvexKind::Function => false,
    }
}

/// Keeps a `remember` call until what's taught has been read.
pub fn enqueue(app: &Arc<App>, project: &str, args: &Value, channel: Option<&str>) -> String {
    let home = app.store.home().to_path_buf();
    let mut entries = read_queue(&home);
    let id = queue_id(project, args);
    if !entries
        .iter()
        .any(|one| one.id == id && one.state != "failed")
    {
        entries.push(Queued {
            id,
            at: crate::files::now_ms(),
            project: project.to_owned(),
            channel: channel.map(str::to_owned),
            args: args.clone(),
            state: "waiting".to_owned(),
            tries: 0,
            not_before: None,
            error: None,
        });
        write_queue(&home, &entries);
    }
    start_queue(app);
    QUEUED_LINE.to_owned()
}

/// One server's queue loop: whether it runs now, and whether its server stopped (nothing starts it again).
struct Queue {
    /// Held weakly: the server's allocation stays reserved while this is kept, so a new server is never taken for it.
    app: std::sync::Weak<App>,
    stop: Arc<tokio::sync::Notify>,
    running: bool,
    stopped: bool,
}

/// By the app's address, which its `Weak` keeps from being reused while the entry stands.
static QUEUES: std::sync::LazyLock<Mutex<HashMap<usize, Queue>>> =
    std::sync::LazyLock::new(Mutex::default);

fn queue_of<'a>(queues: &'a mut HashMap<usize, Queue>, app: &Arc<App>) -> &'a mut Queue {
    queues.retain(|_, one| one.app.strong_count() > 0);
    queues
        .entry(Arc::as_ptr(app) as usize)
        .or_insert_with(|| Queue {
            app: Arc::downgrade(app),
            stop: Arc::new(tokio::sync::Notify::new()),
            running: false,
            stopped: false,
        })
}

/// Tries the queue every two seconds while it holds anything due (once per server): at the server's start, for what a
/// restart left waiting, and whenever a lesson is queued. A stopped server's queue isn't started again.
pub fn start_queue(app: &Arc<App>) {
    let stop = {
        let mut queues = QUEUES.lock();
        let queue = queue_of(&mut queues, app);
        if queue.running || queue.stopped {
            return;
        }
        queue.running = true;
        Arc::clone(&queue.stop)
    };
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        loop {
            let Some(app) = weak.upgrade() else {
                break;
            };
            let more = flush_queue(&app).await;
            drop(app);
            if !more {
                break;
            }
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(2)) => {}
                () = stop.notified() => break,
            }
        }
        if let Some(app) = weak.upgrade() {
            queue_of(&mut QUEUES.lock(), &app).running = false;
        }
    });
}

/// Stops the server's queue loop (its server is stopping); what's queued stays in the file for the next start.
pub fn stop_queue(app: &Arc<App>) {
    let mut queues = QUEUES.lock();
    let queue = queue_of(&mut queues, app);
    queue.stopped = true;
    queue.stop.notify_one();
}

/// Whether the server's queue loop is running now.
pub fn queue_running(app: &Arc<App>) -> bool {
    queue_of(&mut QUEUES.lock(), app).running
}

/// One try at what's due; whether anything is left waiting.
pub async fn flush_queue(app: &Arc<App>) -> bool {
    let home = app.store.home().to_path_buf();
    let waiting = |entries: &[Queued]| {
        entries
            .iter()
            .any(|one| one.state == "waiting" || one.state == "saving")
    };
    if !crate::agent_library::enabled(app) {
        return waiting(&read_queue(&home));
    }
    crate::skills::forget(app);
    crate::skills::refresh(app).await;
    if !crate::skills::known(app) {
        return waiting(&read_queue(&home));
    }
    let mut entries = read_queue(&home);
    let now = crate::files::now_ms();
    let Some(due) = entries.iter_mut().find(|one| {
        (one.state == "waiting" || one.state == "saving") && one.not_before.unwrap_or(0) <= now
    }) else {
        return waiting(&entries);
    };
    due.state = "saving".to_owned();
    let due = due.clone();
    write_queue(&home, &entries);
    let mut args = due.args.clone();
    if let Some(fields) = args.as_object_mut() {
        fields.insert(
            "queued_source".into(),
            json!(format!("teaching-queue:{}", due.id)),
        );
    }
    let kept =
        crate::library_tools::remember_edit_lesson(app, &due.project, args, due.channel.as_deref())
            .await;
    let mut after = read_queue(&home);
    if let Some(entry) = after.iter_mut().find(|one| one.id == due.id) {
        match &kept {
            Ok(_) => {
                entry.state = "done".to_owned();
                entry.error = None;
                diag::info(
                    "teaching",
                    &format!(
                        "queued lesson {} reached the cloud",
                        due.args.get("skill").and_then(Value::as_str).unwrap_or("?")
                    ),
                );
            }
            Err(error) => {
                entry.tries += 1;
                entry.error = Some(error.clone());
                if entry.tries >= TRIED_MOST {
                    entry.state = "failed".to_owned();
                } else {
                    entry.state = "waiting".to_owned();
                    let wait = RETRY_MS
                        .get(usize::try_from(entry.tries).unwrap_or(0))
                        .copied()
                        .unwrap_or(30_000);
                    entry.not_before = Some(crate::files::now_ms() + wait);
                }
                diag::warn(
                    "teaching",
                    &format!("a queued lesson couldn't be kept yet: {error}"),
                );
            }
        }
    }
    write_queue(&home, &after);
    waiting(&after)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_draft_wins_even_after_its_last_lesson_is_dropped() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("projects")).unwrap();
        let draft = Draft {
            lessons: vec![DraftLesson {
                name: "pins".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let saved = commit_draft(home.path(), "p", &draft).unwrap();
        let empty = json!({"savedAt":saved + 1, "lessons":[], "effects":[]}).to_string();
        assert!(take_draft(home.path(), "p", &empty).unwrap());
        assert!(!take_draft(home.path(), "p", &empty).unwrap());
        assert!(take_draft(home.path(), "p", "malformed").is_err());
        assert!(write_draft(home.path(), "p", &draft).is_err());
        let here = read_draft(home.path(), "p");
        assert!(here.lessons.is_empty());
        assert_eq!(here.saved_at, saved + 1);
        assert!(commit_draft(home.path(), "p", &here).unwrap() > here.saved_at);
    }

    #[test]
    fn a_change_is_a_diff_of_exact_words() {
        let (text, added) = change_lesson(
            "music",
            "One song at a time.\nNo music under the intro.",
            Some(&json!([{ "old": "No music", "new": "Soft music" }])),
        )
        .unwrap_or_default();
        assert_eq!(text, "One song at a time.\nSoft music under the intro.");
        assert_eq!(added, "Soft music");
        let twice = change_lesson("music", "a a", Some(&json!([{ "old": "a", "new": "b" }])));
        assert!(twice.is_err_and(|said| said.contains("those words are in music 2 times")));
        assert!(change_lesson("music", "x", Some(&json!([]))).is_err());
    }

    #[test]
    fn a_lesson_too_long_or_a_transcript_is_refused() {
        let long = "x".repeat(437);
        let said = lesson_refusal(&long, "edit", false, MEMORY_MOST, None).unwrap_or_default();
        assert_eq!(said, "at most 400 characters (this is 437, over by 37): a line or two, in the person's words (a longer part, read when needed, takes a note)");
        let changed =
            lesson_refusal(&long, "edit", false, MEMORY_MOST, Some(380)).unwrap_or_default();
        assert!(changed.starts_with("at most 400 characters (the whole lesson after a change counts: 380 there now + 57 from this change = 437, over by 37)"));
        let transcript = (0..30)
            .map(|n| format!("00:{n:02} Officer: get out of the car now please"))
            .collect::<Vec<_>>()
            .join("\n");
        let padded = format!("{transcript}\n{}", "rule ".repeat(400));
        assert!(lesson_refusal(&padded, "edit", true, 12_000, None)
            .is_some_and(|said| said.starts_with("that reads as a transcript")));
        assert_eq!(grouped(12_000), "12,000");
        assert!(quotes(
            "White words in a **black** box.",
            "white words … black box"
        ));
        assert!(!quotes("White words", "red words"));
    }

    #[test]
    fn one_note_rewrites_one_lesson() {
        let note = "Sphe: make the case intros open on the loudest line";
        assert!(cross_lesson_rewrite_refusal("p-note", note, "intros", true).is_none());
        note_lesson_used("p-note", note, "intros");
        assert!(cross_lesson_rewrite_refusal("p-note", note, "intros", true).is_none());
        assert!(
            cross_lesson_rewrite_refusal("p-note", note, "subtitles", true)
                .is_some_and(|said| said.contains("was already used for intros here"))
        );
        assert!(cross_lesson_rewrite_refusal("p-note", note, "subtitles", false).is_none());
    }
}
