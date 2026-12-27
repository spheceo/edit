//! Subtitled videos the way Repack makes them (subtitles.ts, subtitles_tools.ts, one_line.ts): every line said in the
//! footage, in the speaker's colour (Montserrat on a 75% black box, soft shadow, glow in the text's colour, bottom
//! middle), held a second after its last word unless the next starts first, one at a time; and the house words muted
//! in the sound (cosine ramps) and starred out on screen. The rules are Repack's, ported number for number.
//!
//! The tools: `repack_subtitles` (and `POST /api/projects/{id}/repack-subtitles`), `add_subtitles` (the same lines
//! over an edit's footage after its intro), `place_subtitles` (an edit's back to the bottom middle),
//! `one_line_subtitles`, `set_segments` and `mute_house_words`; and the channel's word list as `edit words` reads it
//! (`GET /api/host/channels/{channel}/words`).
//!
//! A line never starts after its words: one squeezed by the next comes up a moment early, or joins the same person's
//! next (`readable`). A re-run keeps the person's own fixes (subtitle_fixes.rs), the styling asked for and the words
//! kept unmuted, names the lines it reworded or deleted (`lines_changed`), and is dropped when a newer run of the
//! project has started. Footage with subtitles already in its picture keeps its own (burned_subtitles.rs).
//!
//! An interrogation (`faces`): each speaker's lines sit under their face, where they sit in that camera angle (seats.rs)
//! or, on a moving camera (`moving`, the stretches given as `interrogation`), where they were followed to
//! (moving_seats.rs); cutaways and people off camera stay bottom middle.
//!
//! A word that spilled into the line of whoever spoke next is put back first (turns.rs), and each person has one colour
//! across the whole video (people.rs).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use edit_core::{
    Clip, ClipColor, ClipContent, Glow, MediaKind, Mute, Project, Rgba, TextAlign, TextAnimation,
    TextBox, TextShadow, TextStyle, TrackKind, Transform,
};
use serde_json::{json, Value};

use crate::burned_subtitles::{self, BurnedIn};
use crate::moving_seats::MovingSeats;
use crate::seats::{self, Dot, Seats};
use crate::subtitle_fixes::{self, HandFixes};
use crate::App;

/// The subtitles' track, made (on top of every video track) if there isn't one (project.ts `subtitlesTrack`).
pub fn subtitles_track(project: &mut Project) -> String {
    if let Some(existing) = project.tracks.iter().find(|track| track.subtitles) {
        return existing.id.clone();
    }
    let id = project.fresh_id("v");
    let after = project
        .tracks
        .iter()
        .rposition(|track| track.kind == TrackKind::Video)
        .map_or(0, |at| at + 1);
    project.tracks.insert(
        after,
        edit_core::Track {
            id: id.clone(),
            kind: TrackKind::Video,
            hidden: false,
            muted: false,
            locked: false,
            subtitles: true,
        },
    );
    id
}

/// The frames of [start, end) that hold anything to subtitle: all of it without segments, else those inside footage
/// segments (project.ts `subtitledSpans`).
pub fn subtitled_spans(project: &Project, start: i64, end: i64) -> Vec<(i64, i64)> {
    if project.segments.is_empty() {
        return if end > start {
            vec![(start, end)]
        } else {
            Vec::new()
        };
    }
    project
        .segments
        .iter()
        .filter(|segment| segment.kind == edit_core::SegmentKind::Footage)
        .map(|segment| (segment.start.max(start), segment.end.min(end)))
        .filter(|(from, to)| to > from)
        .collect()
}

/// The voice-overs heard in frames from–to: audio clips on heard tracks that play a voice-over.
pub(crate) fn voiceover_sound(project: &Project, from: i64, to: i64) -> Vec<&Clip> {
    project
        .clips
        .iter()
        .filter(|clip| {
            matches!(clip.content, ClipContent::Audio { .. })
                && clip.start < to
                && clip.end() > from
                && project.track(&clip.track).is_some_and(|track| !track.muted)
                && crate::mcp::tools::footage::is_voiceover(project, clip)
        })
        .collect()
}

/// The editors' word lists. Muted and starred out: "word = s**t" sets how
/// one is starred, otherwise its first letter stays ("f***").
pub const HOUSE_TERMS: [&str; 45] = [
    "fuck = f***",
    "fucking = f******",
    "bitch = b****",
    "bitches = b*****",
    "nigga = n****",
    "nigger",
    "ass = a**",
    "shit = s**t",
    "motherfucker = motherf*****",
    "motherfucking = motherf******",
    "cock",
    "choke",
    "dick",
    "neglect",
    "weed",
    "stab",
    "sex",
    "sexual",
    "grooming",
    "predator",
    "porn",
    "pornography",
    "strangulation",
    "suicide",
    "suicidal",
    "rape",
    "rapist",
    "overdose",
    "abuse",
    "crack",
    "cocaine",
    "fentanyl",
    "meth",
    "methamphetamine",
    "heroin",
    "nude",
    "nudity",
    "masturbate",
    // Repack only muted these; starred too since Nov 8 (Marc: "it doesn't star censor the subtitles").
    "kill",
    "shot",
    "shoot",
    "drug",
    "dead",
    "deadly",
    "marijuana",
];
/// The `muted-words` add-on's own words on top of the house list, wherever it's on: precise silence, first-letter
/// stars.
pub const ADDED_TERMS: [&str; 19] = [
    "robbed",
    "robbery",
    "die",
    "dying",
    "death",
    "dead",
    "kill",
    "drug",
    "drugs",
    "marijuana",
    "murder",
    "shoot",
    "shot",
    "cunt",
    "faggot",
    "torture",
    "armed",
    "gun",
    "pussy",
];
/// Muted and starred out too, only in a heavy neglect case.
pub const NEGLECT_TERMS: [&str; 15] = [
    "endangerment",
    "kick",
    "hit",
    "punch",
    "beat",
    "blood",
    "lash",
    "whoop",
    "butt",
    "slap",
    "strangle",
    // "risk of injury to a child", read in the charges (the team, on Mom Leaves 5 Kids: "mute child").
    "child",
    "children",
    "kid",
    "kids",
];

/// `written` starred word for word, every space and punctuation mark left where it is (word timings count words).
fn starred_in_place(written: &str) -> String {
    let mut out = String::new();
    let mut run = String::new();
    for c in written.chars() {
        if c.is_alphanumeric() {
            run.push(c);
        } else {
            out.push_str(&starred(&run));
            run.clear();
            out.push(c);
        }
    }
    out.push_str(&starred(&run));
    out
}

/// "word = w**d": the entry's word with its starred form.
fn starred_term(entry: &str) -> String {
    let term = entry.split('=').next().unwrap_or_default().trim();
    format!("{term} = {}", starred_in_place(term))
}

/// The `muted-words` add-on's list: the house's words and its own, each with its starred form.
pub fn listed_terms() -> Vec<String> {
    HOUSE_TERMS
        .iter()
        .chain(ADDED_TERMS.iter())
        .copied()
        .map(starred_term)
        .collect()
}

/// A list setting of the project's `muted-words` add-on.
fn add_on_words(project: &Project, key: &str) -> Vec<String> {
    crate::addons::setting(project, "muted-words", key)
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|one| one.as_str().map(str::to_owned))
        .collect()
}

/// The words muted and starred on top of the house's own, from the project's `muted-words` add-on: its list (with
/// the house list) and the channel's own `words`. None without it.
pub fn muted_words(project: &Project) -> Vec<String> {
    if !crate::addons::has(project, "muted-words") {
        return Vec::new();
    }
    let mut out = listed_terms();
    out.extend(
        add_on_words(project, "words")
            .iter()
            .map(|one| starred_term(one)),
    );
    out
}

/// Every extra word starred on screen here: the muted ones and the channel's starred-only ones.
pub fn starred_words(project: &Project) -> Vec<String> {
    let mut out = muted_words(project);
    if crate::addons::has(project, "muted-words") {
        out.extend(
            add_on_words(project, "starred")
                .iter()
                .map(|one| starred_term(one)),
        );
    }
    out
}

/// The media marker that keeps a house word unmuted where it's said (`mute_house_words` keep).
pub const NOT_MUTED: &str = "not muted";

/// Where words of `media` are kept unmuted (ms into it).
fn not_muted_at(media: &edit_core::Media) -> Vec<f64> {
    media
        .markers
        .iter()
        .filter(|marker| marker.name == NOT_MUTED)
        .map(|marker| marker.time * 1000.0)
        .collect()
}

fn kept_unmuted(not_muted: &[f64], suggestion: &Suggestion) -> bool {
    not_muted
        .iter()
        .any(|at| *at >= suggestion.start_ms - 250.0 && *at <= suggestion.end_ms + 250.0)
}

/// A word kept unmuted on the timeline (ms): its term and when it's said.
#[derive(Clone, Debug)]
pub(crate) struct Kept {
    pub term: String,
    pub at_ms: f64,
    pub timeline_ms: (f64, f64),
}
/// The listed words that are verbs: their other forms count as them too
/// ("punched", "hitting", "abusive", "fucker"; see `is_form_of`). Every
/// listed word also counts in the plural ("hits", "bitches").
const VERBS: [&str; 19] = [
    "abuse",
    "beat",
    "choke",
    "drug",
    "fuck",
    "hit",
    "kick",
    "kill",
    "lash",
    "masturbate",
    "neglect",
    "overdose",
    "punch",
    "rape",
    "shoot",
    "slap",
    "stab",
    "strangle",
    "whoop",
];

/// Whether `token` is `term` or a form of it: its plural, and for a verb its
/// past, participles and doers ("punch" → punched, punching, punchin',
/// puncher; "hit" → hitting; "choke" → choked, choking; "beat" → beaten;
/// "abuse" → abusive).
pub fn is_form_of(token: &str, term: &str) -> bool {
    if token == term {
        return true;
    }
    let Some(rest) = token.strip_prefix(term) else {
        return is_verb_form(token, term);
    };
    matches!(rest, "s" | "es") || is_verb_form(token, term)
}

fn is_verb_form(token: &str, term: &str) -> bool {
    if !VERBS.contains(&term) {
        return false;
    }
    let chars: Vec<char> = term.chars().collect();
    let vowel = |c: Option<&char>| c.is_some_and(|c| "aeiou".contains(*c));
    // hit → hitt-ing, slap → slapp-ed: a short vowel between two consonants.
    let doubled = match chars.as_slice() {
        [.., a, b, c] => {
            !vowel(Some(a)) && vowel(Some(b)) && !vowel(Some(c)) && !"wxy".contains(*c)
        }
        _ => false,
    };
    let base = term.strip_suffix('e').unwrap_or(term);
    let stems = [
        Some(base.to_owned()),
        doubled
            .then(|| chars.last().map(|last| format!("{term}{last}")))
            .flatten(),
    ];
    stems.iter().flatten().any(|stem| {
        token
            .strip_prefix(stem.as_str())
            .is_some_and(|rest| matches!(rest, "ed" | "ing" | "in" | "er" | "ers" | "en" | "ive"))
    })
}

/// A muted word is silenced from a little before it starts (ms).
const MUTE_LEAD_MS: f64 = 30.0;
/// And a little after it ends (Repack's default padding, ms).
const MUTE_PADDING_MS: f64 = 25.0;
/// A word timed as an instant was said over someone else, earlier than its
/// time: its mute reaches back to the speaker's word before, at most this far.
const COLLAPSED_REACH_MS: f64 = 1500.0;
/// How long a subtitle may stay after its last word, unless the next one starts first.
pub const DEFAULT_HOLD_MS: f64 = 1000.0;
/// Names the subtitle clips (as add_subtitles does), so either replaces the other.
const NAME: &str = "Subtitle";

/// A word of one clip's transcript, in ms of the source.
#[derive(Clone, Debug, PartialEq)]
pub struct TimedWord {
    pub text: String,
    pub start_ms: f64,
    pub end_ms: f64,
    pub speaker: Option<String>,
}

/// Whether the transcript stretched the word over the silence after it (`timed_words` cut it back).
fn stretched(word: &TimedWord) -> bool {
    word.end_ms >= word.start_ms + longest_ms(&word.text)
}

fn collapsed(word: &TimedWord) -> bool {
    word.end_ms - word.start_ms < 40.0
}

/// A subtitle: the words `words` of the clip's list.
#[derive(Clone, Debug, PartialEq)]
pub struct Cue {
    pub words: std::ops::Range<usize>,
    pub start_ms: f64,
    pub end_ms: f64,
    pub text: String,
    pub speaker: Option<String>,
}

/// Repack's `subtitleCues`: a new subtitle on a change of speaker, a pause
/// over 750 ms, past 3.5 s, or past 52 characters; and after a sentence ends.
pub fn segment(words: &[TimedWord]) -> Vec<Cue> {
    let mut cues = Vec::new();
    let mut group: std::ops::Range<usize> = 0..0;
    let flush = |group: &mut std::ops::Range<usize>, cues: &mut Vec<Cue>| {
        let Some(part) = words.get(group.clone()).filter(|part| !part.is_empty()) else {
            return;
        };
        let Some(first) = part.first() else {
            return;
        };
        cues.push(Cue {
            words: group.clone(),
            start_ms: first.start_ms.round(),
            end_ms: part
                .iter()
                .map(|word| word.end_ms)
                .fold(f64::MIN, f64::max)
                .round(),
            text: part
                .iter()
                .map(|word| word.text.as_str())
                .collect::<Vec<_>>()
                .join(" "),
            speaker: first.speaker.clone(),
        });
        *group = group.end..group.end;
    };
    for (index, word) in words.iter().enumerate() {
        let part = words.get(group.clone()).unwrap_or_default();
        if let (Some(first), Some(last)) = (part.first(), part.last()) {
            let joined = part
                .iter()
                .map(|word| word.text.chars().count() + 1)
                .sum::<usize>()
                + word.text.chars().count();
            if word.speaker != first.speaker
                // The same pause that still joins a muted phrase, so one
                // never spans two subtitles.
                || word.start_ms - last.end_ms > 750.0
                || word.end_ms - first.start_ms > 3500.0
                || joined > 52
            {
                flush(&mut group, &mut cues);
            }
        }
        if group.is_empty() {
            group = index..index;
        }
        group.end = index + 1;
        if word.text.ends_with(['.', '!', '?']) {
            flush(&mut group, &mut cues);
        }
    }
    flush(&mut group, &mut cues);
    cues
}

/// Repack's tokeniser: /[\p{L}\p{N}]+(?:['’][\p{L}]+)?/gu on lowercase text.
pub fn tokens(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.to_lowercase().chars().collect();
    let mut out = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        if !chars.get(at).is_some_and(|c| c.is_alphanumeric()) {
            at += 1;
            continue;
        }
        let start = at;
        while chars.get(at).is_some_and(|c| c.is_alphanumeric()) {
            at += 1;
        }
        if chars.get(at).is_some_and(|c| matches!(c, '\'' | '’'))
            && chars.get(at + 1).is_some_and(|c| c.is_alphabetic())
        {
            at += 1;
            while chars.get(at).is_some_and(|c| c.is_alphabetic()) {
                at += 1;
            }
        }
        out.push(chars.get(start..at).unwrap_or_default().iter().collect());
    }
    out
}

/// "shit = s**t" as the word and how it is starred; a plain word has no set form.
fn parse_term(entry: &str) -> (String, Option<String>) {
    let mut parts = entry.split('=').map(str::trim);
    let term = parts.next().unwrap_or_default().to_owned();
    let display = parts.next().filter(|display| !display.is_empty());
    (term, display.map(str::to_owned))
}

/// A word or phrase found to mute, in ms of the clip's source.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub term: String,
    /// Starred out in the subtitles as well as muted; `display` is its set form.
    pub starred: bool,
    pub display: Option<String>,
    /// The first word's index: the subtitle that has it shows it starred.
    pub word: usize,
    /// When its first word starts, unpadded.
    pub at_ms: f64,
    pub start_ms: f64,
    pub end_ms: f64,
}

/// Repack's `muteSuggestions` with the house lists (and the neglect list
/// when `neglect`): whole words and phrases, longest first, a phrase's words
/// from one speaker with no pause over 750 ms; muted from 30 ms before the
/// first word (further back for a word timed as an instant) to 25 ms after
/// the last, within `from_ms`..`to_ms`.
pub fn suggestions(
    words: &[TimedWord],
    neglect: bool,
    from_ms: f64,
    to_ms: f64,
    extra: &[String],
) -> Vec<Suggestion> {
    let stream: Vec<(String, usize)> = words
        .iter()
        .enumerate()
        .flat_map(|(index, word)| {
            tokens(&word.text)
                .into_iter()
                .map(move |token| (token, index))
        })
        .collect();
    // A word on both lists is starred out.
    struct Listed {
        key: String,
        term: String,
        display: Option<String>,
        starred: bool,
        parts: Vec<String>,
    }
    let mut listed: Vec<Listed> = Vec::new();
    // A later entry with a set form ("word = w**d") replaces an earlier one.
    let mut add = |entry: &str, replace: bool| {
        let (term, display) = parse_term(entry);
        let parts = tokens(&term);
        let key = parts.join(" ");
        if parts.is_empty() {
            return;
        }
        let entry = Listed {
            key: key.clone(),
            term,
            display,
            starred: true,
            parts,
        };
        match listed.iter_mut().find(|known| known.key == key) {
            Some(known) if replace => *known = entry,
            Some(_) => {}
            None => listed.push(entry),
        }
    };
    for entry in HOUSE_TERMS {
        add(entry, true);
    }
    if neglect {
        for entry in NEGLECT_TERMS {
            add(entry, false);
        }
    }
    // A video's own words (a Doc's "Blur this"), muted and starred like the house's.
    for entry in extra {
        add(entry, entry.contains('='));
    }
    listed.sort_by_key(|term| std::cmp::Reverse(term.parts.len()));
    let mut out = Vec::new();
    let mut i = 0;
    while i < stream.len() {
        // Words as listed first; then another form of one ("punched").
        'found: for loose in [false, true] {
            for term in &listed {
                if loose && term.parts.len() != 1 {
                    continue;
                }
                let Some(found) = stream.get(i..i + term.parts.len()) else {
                    continue;
                };
                let fits = found.iter().enumerate().all(|(j, (token, index))| {
                    let Some(part) = term.parts.get(j) else {
                        return false;
                    };
                    if !(token == part || (loose && is_form_of(token, part))) {
                        return false;
                    }
                    let Some(previous) = j.checked_sub(1).and_then(|k| found.get(k)) else {
                        return true;
                    };
                    let (Some(word), Some(before)) = (words.get(*index), words.get(previous.1))
                    else {
                        return false;
                    };
                    word.speaker == before.speaker && word.start_ms - before.end_ms <= 750.0
                });
                if !fits {
                    continue;
                }
                let (Some((_, first_index)), Some((_, last_index))) = (found.first(), found.last())
                else {
                    continue;
                };
                let Some(first) = words.get(*first_index) else {
                    continue;
                };
                let mut said_from = first.start_ms;
                if collapsed(first) {
                    said_from = (first.start_ms - COLLAPSED_REACH_MS).max(0.0);
                    for before in words.get(..*first_index).unwrap_or_default().iter().rev() {
                        if before.end_ms <= said_from {
                            break;
                        }
                        if before.speaker == first.speaker && !collapsed(before) {
                            said_from = before.end_ms;
                            break;
                        }
                    }
                }
                let said_until = found
                    .iter()
                    .filter_map(|(_, index)| words.get(*index))
                    .map(|word| word.end_ms)
                    .fold(f64::MIN, f64::max);
                let start_ms = from_ms.max(said_from - MUTE_LEAD_MS).round();
                let end_ms = to_ms.min(said_until + MUTE_PADDING_MS).round();
                let last_end = words.get(*last_index).map_or(f64::MIN, |word| word.end_ms);
                if start_ms < end_ms && first.start_ms < to_ms && last_end > from_ms {
                    // Another form is starred as written: "punched" → "p******".
                    let (said, display) = match found.first() {
                        Some((token, _)) if loose && *token != term.key => (token.clone(), None),
                        _ => (term.term.clone(), term.display.clone()),
                    };
                    out.push(Suggestion {
                        term: said,
                        starred: term.starred,
                        display,
                        word: *first_index,
                        at_ms: first.start_ms.round(),
                        start_ms,
                        end_ms,
                    });
                }
                i += term.parts.len() - 1;
                break 'found;
            }
        }
        i += 1;
    }
    out
}

/// A word starred out, its first letter kept: "n****".
fn starred(word: &str) -> String {
    word.chars()
        .enumerate()
        .map(|(i, c)| if i == 0 { c } else { '*' })
        .collect()
}

/// A word's set form in the case it was written: "Shit" → "S**t".
fn in_case(display: &str, written: &str) -> String {
    let upper = written
        .chars()
        .next()
        .is_some_and(|c| c.to_uppercase().eq(std::iter::once(c)));
    let mut chars = display.chars();
    match chars.next() {
        Some(first) if upper => first.to_uppercase().chain(chars).collect(),
        _ => display.to_owned(),
    }
}

/// Where `term` is written in `text` as whole words with any punctuation or
/// spacing between them (Repack's `termPattern`): char ranges, in order.
fn term_spans(text: &[char], term: &str) -> Vec<std::ops::Range<usize>> {
    let parts: Vec<Vec<char>> = tokens(term)
        .iter()
        .map(|part| part.chars().collect())
        .collect();
    if parts.is_empty() {
        return Vec::new();
    }
    let lower: Vec<char> = text
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    let word = |at: usize| lower.get(at).is_some_and(|c| c.is_alphanumeric());
    let mut spans = Vec::new();
    let mut start = 0;
    'scan: while start < lower.len() {
        if start > 0 && word(start - 1) {
            start += 1;
            continue;
        }
        let mut at = start;
        for (n, part) in parts.iter().enumerate() {
            if n > 0 {
                let gap = at;
                while at < lower.len() && !word(at) {
                    at += 1;
                }
                if at == gap {
                    start += 1;
                    continue 'scan;
                }
            }
            if lower.get(at..at + part.len()) != Some(part.as_slice()) {
                start += 1;
                continue 'scan;
            }
            at += part.len();
        }
        if word(at) {
            start += 1;
            continue;
        }
        spans.push(start..at);
        start = at.max(start + 1);
    }
    spans
}

/// A subtitle's text with its starred terms starred out: their set form
/// ("f***") in the written case, else each word's first letter and stars.
pub fn star(text: &str, found: &[&Suggestion]) -> String {
    star_sparing(text, found, &[])
}

/// `star`, leaving each of `spare` as it's said: a term and which of its occurrences in the text (from 0), for a word
/// kept unmuted though the same word is muted elsewhere in the line.
fn star_sparing(text: &str, found: &[&Suggestion], spare: &[(&str, usize)]) -> String {
    let mut chars: Vec<char> = text.chars().collect();
    let mut done: Vec<&str> = Vec::new();
    for suggestion in found.iter().filter(|s| s.starred) {
        if done.contains(&suggestion.term.as_str()) {
            continue;
        }
        done.push(&suggestion.term);
        let mut out: Vec<char> = Vec::with_capacity(chars.len());
        let mut at = 0;
        for (nth, span) in term_spans(&chars, &suggestion.term).into_iter().enumerate() {
            out.extend(chars.get(at..span.start).unwrap_or_default());
            let written: String = chars.get(span.clone()).unwrap_or_default().iter().collect();
            let words = |text: &str| text.split_whitespace().count();
            let set_form = suggestion
                .display
                .as_ref()
                .map(|display| in_case(display, &written));
            let shown = if spare.contains(&(suggestion.term.as_str(), nth)) {
                written
            } else {
                // A set form that joins or drops words would part the text from its word times: starred in place.
                set_form
                    .filter(|form| words(form) == words(&written))
                    .unwrap_or_else(|| starred_in_place(&written))
            };
            out.extend(shown.chars());
            at = span.end;
        }
        out.extend(chars.get(at..).unwrap_or_default());
        chars = out;
    }
    chars.into_iter().collect()
}

/// A subtitle on the timeline (ms), whoever says it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Line {
    pub start_ms: f64,
    pub end_ms: f64,
    pub text: String,
    /// Who says it (a key into the speakers).
    pub speaker: String,
    /// Where it's said: the file (its sound's own, uncleaned) and its seconds of it.
    pub said: Option<(String, f64, f64)>,
    /// A word stretched over the silence before it: its words were likely said in that gap.
    pub doubtful: bool,
}

/// Repack's `shownCues`, one at a time: each held `hold_ms` after its last
/// word but never past the next one's start or `until_ms`; one starting while
/// another is up waits for it; one left no time is dropped. Lines of `silent`
/// speakers (radio, background talk: they talk over the conversation rather
/// than instead of it) are left out first and cut nothing short; lines of
/// `hidden` ones that aren't silent (only the narrator) still end the line
/// before them, then go.
///
/// `together` (interrogations): people talking over each other are shown at
/// once. Each person's lines go one at a time; a line ends at the next one
/// that doesn't talk over it (the same person's, or anyone's starting after
/// it is said).
pub fn shown(
    lines: &[Line],
    hold_ms: f64,
    from_ms: f64,
    until_ms: f64,
    together: bool,
    silent: impl Fn(&str) -> bool,
    hidden: impl Fn(&str) -> bool,
) -> Vec<Line> {
    let mut cues: Vec<Line> = lines
        .iter()
        .filter(|line| line.start_ms < until_ms && line.end_ms > from_ms)
        .filter(|line| !line.text.trim().is_empty() && !silent(&line.speaker))
        .map(|line| Line {
            start_ms: line.start_ms.max(from_ms),
            end_ms: line.end_ms.min(until_ms),
            ..line.clone()
        })
        .collect();
    cues.sort_by(|a, b| {
        a.start_ms
            .total_cmp(&b.start_ms)
            .then(a.end_ms.total_cmp(&b.end_ms))
    });
    readable(&mut cues, together, from_ms, &hidden);
    let mut next_start: Vec<Option<f64>> = vec![None; cues.len()];
    for i in (0..cues.len()).rev() {
        let following = match (cues.get(i), cues.get(i + 1)) {
            (Some(cue), Some(next)) if next.start_ms > cue.start_ms => Some(next.start_ms),
            _ => next_start.get(i + 1).copied().flatten(),
        };
        if let Some(slot) = next_start.get_mut(i) {
            *slot = following;
        }
    }
    let mut shown_until = 0.0f64;
    let mut speaker_until: HashMap<&str, f64> = HashMap::new();
    let mut out = Vec::new();
    for (i, cue) in cues.iter().enumerate() {
        if together {
            let tied = cues
                .iter()
                .skip(i + 1)
                .take_while(|next| next.start_ms == cue.start_ms)
                .any(|next| next.speaker == cue.speaker);
            let cut_at = cues
                .iter()
                .skip(i + 1)
                .find(|next| {
                    next.start_ms > cue.start_ms
                        && (next.speaker == cue.speaker || next.start_ms >= cue.end_ms)
                })
                .map_or(f64::INFINITY, |next| next.start_ms);
            let mut end_ms = (cue.end_ms + if tied { 0.0 } else { hold_ms })
                .min(until_ms)
                .min(cut_at);
            let start_ms = cue.start_ms.max(
                speaker_until
                    .get(cue.speaker.as_str())
                    .copied()
                    .unwrap_or(0.0),
            );
            // Readable however quick the reply after it: a line held into
            // another speaker's stacks over it (overlap mode's way). Never into
            // the same person's next line, which would then start late.
            let own = cues
                .iter()
                .skip(i + 1)
                .find(|next| next.speaker == cue.speaker)
                .map_or(f64::INFINITY, |next| next.start_ms);
            end_ms = end_ms.max((start_ms + MIN_SHOWN_MS).min(until_ms).min(own));
            speaker_until.insert(&cue.speaker, end_ms);
            out.push(Line {
                start_ms,
                end_ms,
                ..cue.clone()
            });
            continue;
        }
        let tied = cues
            .get(i + 1)
            .is_some_and(|next| next.start_ms == cue.start_ms);
        let mut end_ms = (cue.end_ms + if tied { 0.0 } else { hold_ms })
            .min(until_ms)
            .min(
                next_start
                    .get(i)
                    .copied()
                    .flatten()
                    .unwrap_or(f64::INFINITY),
            );
        let start_ms = cue.start_ms.max(shown_until);
        if end_ms < start_ms {
            end_ms = start_ms;
        }
        shown_until = shown_until.max(end_ms);
        out.push(Line {
            start_ms,
            end_ms,
            ..cue.clone()
        });
    }
    out.retain(|cue| cue.end_ms > cue.start_ms && !hidden(&cue.speaker));
    if !together {
        hold_readable(&mut out, until_ms);
    }
    out
}

/// The least time a line stays up: under this it flashes past unread (a
/// finished subtitled video had 28 lines, "No.", "Yeah.", up for a single
/// frame, squeezed in before a quick answer).
pub const MIN_SHOWN_MS: f64 = 400.0;

/// Holds every line at least MIN_SHOWN_MS (not past `until_ms`) where it can without starting the next one late:
/// `readable` has already made room where there is any, and a next line never waits (a subtitle after its words reads
/// as out of sync; 19 of a 29-minute interrogation's lines were).
fn hold_readable(cues: &mut [Line], until_ms: f64) {
    let mut next_start = f64::INFINITY;
    for cue in cues.iter_mut().rev() {
        let least = (cue.start_ms + MIN_SHOWN_MS)
            .min(until_ms)
            .min(next_start.max(cue.start_ms));
        cue.end_ms = cue.end_ms.max(least);
        next_start = cue.start_ms;
    }
}

/// How far before its first word a line may come up, to be read (ms): about six frames.
pub const LEAD_MS: f64 = 250.0;
/// A line joined with the same person's next stays this short (characters)…
const JOINED_CHARS: usize = 70;
/// …and up no longer than this (ms).
const JOINED_MS: f64 = 6000.0;

/// Makes room for every line to be read (MIN_SHOWN_MS) before the line that cuts it short (the same person's next in
/// `together`, anyone's next otherwise) without starting that one late: a line is first joined with the same person's
/// next when they follow on ("No." "I didn't."), else it comes up earlier, at most LEAD_MS before its first word and
/// never into the line before it while that one is still being said or read. What's left is shorter than MIN_SHOWN_MS
/// rather than late. Never joins two people.
pub fn readable(
    cues: &mut Vec<Line>,
    together: bool,
    from_ms: f64,
    hidden: &impl Fn(&str) -> bool,
) {
    let mut i = 0;
    while let Some(cue) = cues.get(i).cloned() {
        let cutter = cues
            .iter()
            .enumerate()
            .skip(i + 1)
            // The same person's line starting at the same moment cuts it too (a collapsed "Okay." on their next
            // line's first word).
            .filter(|(_, next)| next.start_ms > cue.start_ms || next.speaker == cue.speaker)
            .find(|(_, next)| !together || next.speaker == cue.speaker)
            .map(|(at, next)| (at, next.clone()));
        let Some((at, next)) = cutter.filter(|(_, next)| {
            !hidden(&cue.speaker) && next.start_ms - cue.start_ms < MIN_SHOWN_MS
        }) else {
            i += 1;
            continue;
        };
        let text = format!("{} {}", cue.text, next.text);
        let end_ms = cue.end_ms.max(next.end_ms);
        if next.speaker == cue.speaker
            && text.chars().count() <= JOINED_CHARS
            && end_ms - cue.start_ms <= JOINED_MS
        {
            if let Some(slot) = cues.get_mut(i) {
                slot.text = text;
                slot.end_ms = end_ms;
                if let (Some(own), Some(theirs)) = (&mut slot.said, &next.said) {
                    if own.0 == theirs.0 {
                        own.2 = own.2.max(theirs.2);
                    }
                }
            }
            cues.remove(at);
            continue;
        }
        // Up earlier, into the time the line before can spare.
        let mut earliest = (cue.start_ms - LEAD_MS).max(from_ms);
        if let Some(before) = cues
            .iter()
            .take(i)
            .rev()
            .find(|one| (!together || one.speaker == cue.speaker) && !hidden(&one.speaker))
        {
            earliest = earliest
                .max(before.end_ms)
                .max(before.start_ms + MIN_SHOWN_MS);
        }
        let wanted = next.start_ms - MIN_SHOWN_MS;
        if wanted < cue.start_ms {
            if let Some(slot) = cues.get_mut(i) {
                slot.start_ms = cue.start_ms.min(wanted.max(earliest)).max(0.0);
            }
        }
        i += 1;
    }
}

/// Whether a role's lines are hidden: the narrator, radio traffic and
/// background talk (a second conversation behind the one followed). A
/// dispatcher on a 911 call isn't radio: `calls::Calls::hides` says so.
pub(crate) fn hidden_role(role: &str) -> bool {
    matches!(role, "narrator" | "dispatch" | crate::speakers::BACKGROUND)
}

/// Whether a hidden role's lines also cut nothing short: every hidden one
/// but the narrator, since they talk over the conversation rather than
/// instead of it (Repack's silentRadio).
pub(crate) fn silent_role(role: &str) -> bool {
    hidden_role(role) && role != "narrator"
}

/// A voice's role: the one the transcript gives, else read from its name
/// (only what decides whether it shows: narrator or radio).
pub(crate) fn role_of(role: Option<&String>, name: &str) -> String {
    if let Some(role) = role {
        return role.clone();
    }
    let words: Vec<String> = tokens(name);
    let has = |list: &[&str]| words.iter().any(|word| list.contains(&word.as_str()));
    if has(&["narrator"]) {
        "narrator".into()
    } else if has(&["dispatch", "dispatcher", "radio", "scanner"]) {
        "dispatch".into()
    } else {
        "other".into()
    }
}

/// The role of a transcript's `voice` ([`role_of`]).
fn voice_role(transcript: &crate::transcribe::Transcript, voice: &str) -> String {
    let name = transcript.speakers.get(voice).map_or(voice, String::as_str);
    role_of(transcript.roles.get(voice), name)
}

/// Repack's house style at this project's size, in `color`: Montserrat
/// SemiBold 48 on a 75% black box (padding 12 × 8), drop shadow 0.65 at 3 px
/// and 112°, size 6, blur 8, a glow in the text's own colour (0.5, radius
/// 46), as wide as 80% of the frame, bottom middle (y 90%).
pub fn house_style(width: u32, height: u32, color: Rgba) -> TextStyle {
    let k = height as f32 / 1080.0;
    TextStyle {
        font: "Montserrat".into(),
        weight: 600,
        size: (48.0 * k).round(),
        color,
        tracking: 0.0,
        line_height: 1.15,
        glow: Glow {
            enabled: true,
            color: None,
            radius: 46.0 * k,
            strength: 0.5,
        },
        max_width: Some((width as f32 * 0.8 - 24.0 * k).round()),
        background: Some(TextBox {
            color: Rgba::BLACK,
            opacity: 0.75,
            pad_x: 12.0 * k,
            pad_y: 8.0 * k,
            ..TextBox::default()
        }),
        shadow: Some(TextShadow {
            color: Rgba::BLACK,
            opacity: 0.65,
            distance: 3.0 * k,
            angle: 112.0,
            size: 6.0 * k,
            blur: 8.0 * k,
        }),
        label: None,
        leader: None,
        align: TextAlign::Center,
        uppercase: false,
    }
}

/// Whether each speaker's lines sit under their face (else every line is bottom middle).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnderFaces {
    No,
    /// A fixed camera: where each sits in its angles (seats.rs).
    Seated,
    /// A moving camera: where each is, frame by frame (moving_seats.rs).
    Moving,
}

impl UnderFaces {
    pub fn when(wanted: bool) -> Self {
        if wanted {
            Self::Seated
        } else {
            Self::No
        }
    }
}

#[derive(Clone, Debug)]
pub struct Options {
    /// Timeline frames.
    pub from: i64,
    pub to: i64,
    pub neglect: bool,
    pub hold_ms: f64,
    /// People talking over each other shown together, stacked (interrogations).
    pub overlap: bool,
    pub faces: UnderFaces,
    /// Where the footage has subtitles burned in: ours left off, or theirs covered.
    pub burned_in: BurnedIn,
}

/// Whether `project` is a subtitled video: subtitles over its footage and
/// nothing else (an edit's subtitles carry the same name, among cut-ins,
/// B-roll and sound).
pub fn is_subtitled(project: &Project) -> bool {
    let prefix = format!("{NAME} · ");
    let subtitle = |clip: &Clip| {
        clip.name
            .as_deref()
            .is_some_and(|name| name.starts_with(&prefix))
    };
    let footage = |clip: &Clip| match &clip.content {
        ClipContent::Video { media, .. } | ClipContent::Audio { media, .. } => project
            .media(media)
            .is_some_and(|media| media.kind == MediaKind::Video),
        _ => false,
    };
    project.clips.iter().any(subtitle)
        && project
            .clips
            .iter()
            .all(|clip| subtitle(clip) || footage(clip))
}

/// Segments covering `[0, duration)`: the gaps between `given` (sorted) as
/// footage, overlaps trimmed, and neighbours of one kind (and note) joined.
pub fn fill_segments(given: Vec<edit_core::Segment>, duration: i64) -> Vec<edit_core::Segment> {
    use edit_core::{Segment, SegmentKind};
    let mut out: Vec<Segment> = Vec::new();
    let mut at = 0;
    let push = |out: &mut Vec<Segment>, segment: Segment| {
        if segment.end <= segment.start {
            return;
        }
        match out.last_mut() {
            Some(last) if last.kind == segment.kind && last.note == segment.note => {
                last.end = segment.end;
            }
            _ => out.push(segment),
        }
    };
    for segment in given {
        let start = segment.start.max(at);
        let end = segment.end.min(duration);
        if end <= start {
            continue;
        }
        push(
            &mut out,
            Segment {
                start: at,
                end: start,
                kind: SegmentKind::Footage,
                note: String::new(),
            },
        );
        push(
            &mut out,
            Segment {
                start,
                end,
                ..segment
            },
        );
        at = end;
    }
    push(
        &mut out,
        Segment {
            start: at,
            end: duration,
            kind: SegmentKind::Footage,
            note: String::new(),
        },
    );
    out
}

/// Faster than anyone talks (characters a second): the words' times are wrong.
const CRAMMED_CPS: f64 = 36.0;
/// How long a line needs to be read at least: this many ms a character…
const READ_MS_PER_CHAR: f64 = 60.0;
/// …and never less than this.
const READ_MS: f64 = 800.0;

/// Lines whose words are crammed faster than anyone talks ("Anything in your
/// pocket?" in 0.4 s, after a word stretched over the silence where it was
/// really said) get the time they need to be read: taken from the gap
/// before them, where the words most likely were, else held longer (`shown`
/// never starts the next late for them).
pub fn uncram(lines: &mut [Line]) {
    lines.sort_by(|a, b| a.start_ms.total_cmp(&b.start_ms));
    let mut before = f64::NEG_INFINITY;
    for line in lines.iter_mut() {
        let chars = line.text.chars().filter(|c| !c.is_whitespace()).count() as f64;
        let span = line.end_ms - line.start_ms;
        if chars >= 8.0 && span < chars / CRAMMED_CPS * 1000.0 {
            let needed = (chars * READ_MS_PER_CHAR).max(READ_MS);
            // Back into the gap only when the word before was stretched over it
            // (the words were said there); else at most LEAD_MS before them, and
            // held longer instead.
            let reach = if line.doubtful {
                f64::INFINITY
            } else {
                LEAD_MS
            };
            line.start_ms = line
                .start_ms
                .min(
                    (line.end_ms - needed)
                        .max(before)
                        .max(line.start_ms - reach),
                )
                .max(0.0);
            if line.end_ms - line.start_ms < needed {
                line.end_ms = line.start_ms + needed;
            }
        }
        before = before.max(line.end_ms);
    }
}

/// The longest anyone takes to say `word` (ms): transcription sometimes
/// stretches a word's end over the silence after it ("right." for 9 s), which
/// would hold its subtitle up and rush the next. About a second for a short
/// word, more for a long one; numbers ("$8,320") are said in many words, so
/// they keep their time.
pub fn longest_ms(word: &str) -> f64 {
    if word.chars().any(|c| c.is_ascii_digit()) {
        return f64::INFINITY;
    }
    let letters = word.chars().filter(|c| c.is_alphabetic()).count() as f64;
    (120.0 * letters + 500.0).max(1000.0)
}

/// Between two subtitles stacked because their people talk at once, in 1080p pixels.
const STACK_GAP: f32 = 12.0;

/// About how big a house-style subtitle's box is (project pixels) with its
/// text wrapped at `text_width`: Montserrat SemiBold averages ~0.58 em.
pub(crate) fn box_size(text: &str, text_width: f32, k: f32) -> (f32, f32) {
    let size = 48.0 * k;
    let text_width = text_width.max(size);
    let mut lines = 0.0_f32;
    let mut widest = 0.0_f32;
    for line in text.lines() {
        let natural = line.chars().count() as f32 * 0.58 * size;
        lines += (natural / text_width).ceil().max(1.0);
        widest = widest.max(natural.min(text_width));
    }
    (widest + 24.0 * k, lines.max(1.0) * size * 1.15 + 16.0 * k)
}

/// A line under its speaker's face, the way Repack lays it out
/// (subtitleLayout): 80 px under the face (more for a big face), at most
/// 40% of the frame wide (less near an edge, never under 28%), beside the
/// face, towards the middle, when under it would leave the frame; none for
/// a face in a bottom corner (those stay bottom middle). Returns the box's
/// centre from the frame's centre, the text's wrap width and the box's size.
fn under_face(
    dot: Dot,
    text: &str,
    width: u32,
    height: u32,
    k: f32,
) -> Option<(f32, f32, f32, f32, f32)> {
    let (x, y) = (dot.x as f32, dot.y as f32);
    if y >= 60.0 && (x <= 33.0 || x >= 67.0) {
        return None;
    }
    let (fw, fh) = (width as f32, height as f32);
    let share = 80.0_f32.min(28.0_f32.max(40.0_f32.min(2.0 * x.min(100.0 - x))));
    let text_width = fw * share / 100.0 - 24.0 * k;
    let (w, h) = box_size(text, text_width, k);
    let (face_x, face_y) = (fw * x / 100.0, fh * y / 100.0);
    let gap = (80.0 * k).max(0.9 * fh * dot.h as f32 / 100.0);
    let beside = face_y + gap + h > fh - 50.0 * k;
    let cy = (if beside {
        face_y
    } else {
        face_y + gap + h / 2.0
    })
    .clamp(h / 2.0, (fh - h / 2.0).max(h / 2.0));
    let cx = if beside {
        if face_x > fw / 2.0 {
            face_x - 110.0 * k - w / 2.0
        } else {
            face_x + 110.0 * k + w / 2.0
        }
    } else {
        face_x
    }
    .clamp(w / 2.0, (fw - w / 2.0).max(w / 2.0));
    Some((cx - fw / 2.0, cy - fh / 2.0, text_width, w, h))
}

/// Where a face in a footage clip is on the project's frame (both in %), through the clip's fit and `transform`.
fn on_project(dot: Dot, media: (u32, u32), transform: &Transform, frame: (u32, u32)) -> Dot {
    let size = |(w, h): (u32, u32)| (f64::from(w.max(1)), f64::from(h.max(1)));
    let ((mw, mh), (fw, fh)) = (size(media), size(frame));
    let fit = (fw / mw).min(fh / mh) * f64::from(transform.scale);
    let x = fw / 2.0 + f64::from(transform.x) + (dot.x / 100.0 - 0.5) * mw * fit;
    let y = fh / 2.0 + f64::from(transform.y) + (dot.y / 100.0 - 0.5) * mh * fit;
    Dot {
        x: x / fw * 100.0,
        y: y / fh * 100.0,
        h: dot.h * mh * fit / fh,
    }
}

/// Where the speakers are in one file.
enum Seated {
    Fixed(Seats),
    Moving(MovingSeats),
}

impl Seated {
    /// Where `name` is at `at` seconds into the file; someone named twice ("Sergeant", "Mike (Sergeant)") by either.
    fn dot(&self, name: &str, at: f64) -> Option<Dot> {
        let (dot, names): (_, Vec<&String>) = match self {
            Self::Fixed(seats) => (
                seats.dot(name, at),
                seats.angles.iter().flat_map(BTreeMap::keys).collect(),
            ),
            Self::Moving(seats) => (seats.dot(name, at), seats.names().collect()),
        };
        dot.or_else(|| {
            let same = names
                .into_iter()
                .filter(|own| *own != name && same_person(own, name));
            same.filter_map(|own| match self {
                Self::Fixed(seats) => seats.dot(own, at),
                Self::Moving(seats) => seats.dot(own, at),
            })
            .next()
        })
    }
}

/// Files whose seats are found at once: each is a frame scan and questions to Claude (one after another, an
/// interrogation compilation's 70 excerpts took 40 minutes).
const SEAT_FILES_AT_ONCE: usize = 3;

/// Where the speakers are in each file heard (`spans`, source seconds), by media id; a file whose faces can't be found
/// is logged and left out (its lines go bottom middle).
async fn seated_in(
    app: &Arc<App>,
    project: &Project,
    faces: UnderFaces,
    spans: &BTreeMap<String, Vec<(f64, f64)>>,
    transcripts: &HashMap<String, crate::transcribe::Transcript>,
) -> HashMap<String, Seated> {
    if faces == UnderFaces::No {
        return HashMap::new();
    }
    let mut work = Vec::new();
    for (id, spans) in spans {
        let (Some(media), Some(transcript)) = (project.media(id), transcripts.get(id)) else {
            continue;
        };
        work.push(async move {
            // Lines go by faces only where two or more speakers are on camera: with one (the person questioned facing
            // it, the detectives behind it) their lines jumped up beside the face while everyone else's sat at the
            // bottom. A moving camera's wearer is never seen: there, one is enough.
            let found = if faces == UnderFaces::Moving {
                crate::moving_seats::find(app, media, transcript, spans)
                    .await
                    .map(|found| (found.seen() >= 1).then_some(Seated::Moving(found)))
            } else {
                seats::seats(app, &media.path, transcript)
                    .await
                    .map(|found| (found.seen() >= 2).then_some(Seated::Fixed(found)))
            };
            if let Err(error) = &found {
                let said = format!(
                    "no face positions for {}: {error}; bottom middle",
                    media.name
                );
                crate::diag::warn("subtitles", &said);
            }
            Some((id.clone(), found.ok()??))
        });
    }
    let found = seats::at_once(work, SEAT_FILES_AT_ONCE).await;
    found.into_iter().flatten().collect()
}

/// The footage on the timeline whose speakers' places are known, to find where someone is when a line starts.
struct OnCamera<'a> {
    footage: Vec<(Clip, (u32, u32), &'a Seated)>,
    frame: (u32, u32),
    fps: f64,
}

impl<'a> OnCamera<'a> {
    fn of(project: &Project, seated: &'a HashMap<String, Seated>) -> Self {
        let footage = project.clips.iter().filter_map(|clip| {
            let ClipContent::Video { media, .. } = &clip.content else {
                return None;
            };
            let file = project.media(media)?;
            Some((clip.clone(), (file.width, file.height), seated.get(media)?))
        });
        Self {
            footage: footage.collect(),
            frame: (project.settings.width, project.settings.height),
            fps: project.fps(),
        }
    }

    /// Where `name`'s face is (% of the project's frame) at `frame`: None where the footage has no places known,
    /// Some(None) where it has but they aren't seen.
    fn at(&self, name: &str, frame: i64) -> Option<Option<Dot>> {
        let (clip, size, seated) = self
            .footage
            .iter()
            .find(|(clip, ..)| clip.contains(frame))?;
        let ClipContent::Video {
            source_in,
            speed,
            transform,
            ..
        } = &clip.content
        else {
            return None;
        };
        let at = source_in + (frame - clip.start) as f64 / self.fps * speed;
        let framing = crate::speaker_captions::footage_framing(clip, transform, frame);
        Some(
            seated
                .dot(name, at)
                .map(|dot| on_project(dot, *size, &framing, self.frame)),
        )
    }
}

/// One voice in the footage, for the summary and the subtitles' colour.
struct Voice {
    name: String,
    role: String,
    color: String,
}

/// The narrator only speaks in narration: a "narrator" line inside a footage
/// segment is someone in the room whose voice diarisation lumped in with the
/// narrator's (an interrogator's 475 words were hidden that way). Such lines
/// go to the shown voice sharing a name with it ("JT Palmer (Narrator)" →
/// "Palmer (Undersheriff)"), else to the same voice shown, as "Other".
fn narrators_in_footage(
    project: &Project,
    voices: &mut BTreeMap<String, Voice>,
    lines: &mut [Line],
) {
    let fps = project.fps();
    let footage: Vec<(f64, f64)> = project
        .segments
        .iter()
        .filter(|segment| segment.kind == edit_core::SegmentKind::Footage)
        .map(|segment| {
            (
                segment.start as f64 / fps * 1000.0,
                segment.end as f64 / fps * 1000.0,
            )
        })
        .collect();
    if footage.is_empty() {
        return;
    }
    let generic = [
        "the",
        "officer",
        "detective",
        "deputy",
        "sergeant",
        "narrator",
        "police",
        "speaker",
        "unknown",
    ];
    let names = |name: &str| -> Vec<String> {
        person(name)
            .0
            .into_iter()
            .filter(|word| word.len() > 1 && !generic.contains(&word.as_str()))
            .collect()
    };
    for line in lines.iter_mut() {
        let Some(voice) = voices.get(&line.speaker) else {
            continue;
        };
        // Mostly inside the footage: a narration line that only touches a
        // footage stretch's edge (its last frame) stays the narrator's, hidden.
        let inside: f64 = footage
            .iter()
            .map(|(start, end)| (end.min(line.end_ms) - start.max(line.start_ms)).max(0.0))
            .sum();
        if voice.role != "narrator" || inside * 2.0 < (line.end_ms - line.start_ms).max(1.0) {
            continue;
        }
        let words = names(&voice.name);
        let media = line
            .speaker
            .split('/')
            .next()
            .unwrap_or_default()
            .to_owned();
        let match_key = voices
            .iter()
            .filter(|(key, other)| {
                key.starts_with(&format!("{media}/")) && !hidden_role(&other.role)
            })
            .find(|(_, other)| names(&other.name).iter().any(|word| words.contains(word)))
            .map(|(key, _)| key.clone());
        let key = match match_key {
            Some(key) => key,
            None => {
                let key = format!("{}#footage", line.speaker);
                let shown = Voice {
                    name: "Other".into(),
                    role: "other".into(),
                    color: voice.color.clone(),
                };
                voices.entry(key.clone()).or_insert(shown);
                key
            }
        };
        line.speaker = key;
    }
}

/// A speaker's name as compared: its words (lower case) and the role in its
/// brackets, "Romania Hunter (Mother)" → (["romania", "hunter"], "mother").
fn person(name: &str) -> (Vec<String>, String) {
    let (name, role) = match name.split_once('(') {
        Some((name, role)) => (name, role.trim_end_matches(')').trim().to_lowercase()),
        None => (name, String::new()),
    };
    (tokens(name), role)
}

/// Whether two speaker names are one person: the same name, or (with the
/// same role in brackets) one name the start of the other ("Romania
/// (Mother)" and "Romania Hunter (Mother)"). Bare labels ("Deputy 2",
/// "Deputy 3") only match exactly.
fn same_person(a: &str, b: &str) -> bool {
    let ((a_words, a_role), (b_words, b_role)) = (person(a), person(b));
    if a_words.is_empty() || b_words.is_empty() {
        return false;
    }
    if a_words == b_words && a_role == b_role {
        return true;
    }
    let shorter = a_words.len().min(b_words.len());
    !a_role.is_empty() && a_role == b_role && a_words.get(..shorter) == b_words.get(..shorter)
}

/// One person, one colour: the watcher can name several of the
/// transcript's voices as the same person, each with its own colour (a boy
/// in three colours). Merges them into the voice with the most lines (its
/// colour), under the fullest name.
fn same_person_same_colour(voices: &mut BTreeMap<String, Voice>, lines: &mut [Line]) {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for line in lines.iter() {
        *counts.entry(line.speaker.clone()).or_default() += 1;
    }
    let mut keys: Vec<String> = voices.keys().cloned().collect();
    keys.sort_by_key(|key| std::cmp::Reverse(counts.get(key).copied().unwrap_or(0)));
    let mut into: HashMap<String, String> = HashMap::new();
    for (index, key) in keys.iter().enumerate() {
        if into.contains_key(key) {
            continue;
        }
        let Some(name) = voices.get(key).map(|voice| voice.name.clone()) else {
            continue;
        };
        for other in keys.iter().skip(index + 1) {
            if into.contains_key(other) {
                continue;
            }
            if voices
                .get(other)
                .is_some_and(|voice| same_person(&name, &voice.name))
            {
                into.insert(other.clone(), key.clone());
            }
        }
    }
    for (merged, kept) in &into {
        let Some(gone) = voices.remove(merged) else {
            continue;
        };
        if let Some(voice) = voices.get_mut(kept) {
            if gone.name.len() > voice.name.len() {
                voice.name = gone.name;
            }
        }
    }
    for line in lines.iter_mut() {
        if let Some(kept) = into.get(&line.speaker) {
            line.speaker = kept.clone();
        }
    }
}

/// No two people alike across the files (each transcript picks its colours
/// on its own), and no official in pink (`speakers::distinct`).
fn spread_colours(voices: &mut BTreeMap<String, Voice>, lines: &[Line]) {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for line in lines {
        *counts.entry(line.speaker.as_str()).or_default() += 1;
    }
    let keys: Vec<String> = voices.keys().cloned().collect();
    let colors = {
        let people: Vec<crate::speakers::Person> = keys
            .iter()
            .filter_map(|key| {
                let voice = voices.get(key)?;
                Some(crate::speakers::Person {
                    name: Some(voice.name.clone()),
                    role: voice.role.clone(),
                    lines: counts.get(key.as_str()).copied().unwrap_or(0),
                    color: voice.color.clone(),
                })
            })
            .collect();
        crate::speakers::distinct(&people)
    };
    for (key, color) in keys.iter().zip(colors) {
        if let Some(voice) = voices.get_mut(key) {
            voice.color = color;
        }
    }
}

/// Run this inside the store's write lock. Audio may have moved since
/// the transcripts were read. Changes to text alone still go through
/// HandFixes, so an editor's corrections survive a rebuild.
pub(crate) fn check_inputs(
    id: &str,
    run: u64,
    before: &Project,
    now: &Project,
) -> Result<(), String> {
    if !latest_run(id, run) {
        return Err("A newer subtitle run started. The earlier run saved nothing.".into());
    }
    if before.settings != now.settings
        || before.segments != now.segments
        || crate::watch::timeline_of(before) != crate::watch::timeline_of(now)
    {
        return Err("The footage changed while the subtitles were being prepared. Run subtitles again on the current timeline.".into());
    }
    Ok(())
}

/// Subtitles and mutes the Repack way for everything said in the footage
/// between `from` and `to`: replaces subtitles made before in that span (by
/// this or add_subtitles) and the mutes on the footage's sound there.
pub async fn repack_subtitles(
    app: &Arc<App>,
    project_id: &str,
    options: Options,
) -> Result<Value, String> {
    let project = app.store.get(project_id).ok_or("no such project")?.project;
    let run = begin_run(project_id);
    let project_ref: &Project = &project;
    let fps = project.fps();
    let extra = muted_words(project_ref);
    let starred_extra = starred_words(project_ref);
    let Options {
        from,
        to,
        neglect,
        hold_ms,
        overlap,
        faces,
        burned_in,
    } = options;
    if to <= from {
        return Err("the span is empty".into());
    }
    let mut sound: Vec<&Clip> = footage_sound(&project, from, to);
    sound.sort_by_key(|clip| clip.start);
    let mut transcripts: HashMap<String, crate::transcribe::Transcript> = HashMap::new();
    let mut voices: BTreeMap<String, Voice> = BTreeMap::new();
    let mut lines: Vec<Line> = Vec::new();
    let mut mutes: HashMap<String, (f64, f64, Vec<Mute>)> = HashMap::new();
    let mut muted: Vec<Value> = Vec::new();
    // Words kept unmuted (mute_house_words' keep): left heard, and left readable on screen.
    let mut spared: Vec<Kept> = Vec::new();
    // The stretches of each file heard (source seconds).
    let mut spans: BTreeMap<String, Vec<(f64, f64)>> = BTreeMap::new();
    let mut heard = Vec::new();
    for clip in sound {
        let ClipContent::Audio {
            media,
            source_in,
            speed,
            ..
        } = &clip.content
        else {
            continue;
        };
        let Some(played) = project.media(media) else {
            continue;
        };
        // Cleaned sound is its footage's: its words, faces and speakers are the video's.
        let media = crate::captions_core::sound_source(project_ref, played);
        if !transcripts.contains_key(&media.id) {
            let transcript =
                crate::captions_core::transcript_of(app, media, Some(project_ref)).await?;
            transcripts.insert(media.id.clone(), transcript);
        }
        let Some(transcript) = transcripts.get(&media.id) else {
            continue;
        };
        let visible_from = source_in + ((from.max(clip.start) - clip.start) as f64 / fps) * speed;
        let visible_to = source_in + ((to.min(clip.end()) - clip.start) as f64 / fps) * speed;
        spans
            .entry(media.id.clone())
            .or_default()
            .push((visible_from, visible_to));
        let words = timed_words(&transcript.words, visible_from, visible_to);
        heard.push((clip, media, words, (visible_from, visible_to)));
    }
    // Words that spilled across a change of speaker go back to who said them, every clip's at once.
    let kept_turns = app.store.cache_dir().join("turns");
    let mut work = Vec::new();
    for (_, media, words, _) in &mut heard {
        let Some(transcript) = transcripts.get(&media.id) else {
            continue;
        };
        work.push(crate::turns::fix(
            app,
            words,
            &transcript.speakers,
            &project.name,
            &kept_turns,
        ));
    }
    futures_util::future::join_all(work).await;
    for (clip, media, words, (visible_from, visible_to)) in heard {
        let ClipContent::Audio {
            source_in, speed, ..
        } = &clip.content
        else {
            continue;
        };
        let Some(transcript) = transcripts.get(&media.id) else {
            continue;
        };
        let calls = crate::calls::Calls::of(transcript);
        let on_timeline = |source_ms: f64| {
            (clip.start as f64 / fps + (source_ms / 1000.0 - source_in) / speed) * 1000.0
        };
        let every = suggestions(
            &words,
            neglect,
            visible_from * 1000.0,
            visible_to * 1000.0,
            &extra,
        );
        let not_muted = not_muted_at(media);
        let (kept, found): (Vec<&Suggestion>, Vec<&Suggestion>) = every
            .iter()
            .partition(|suggestion| kept_unmuted(&not_muted, suggestion));
        spared.extend(kept.iter().map(|suggestion| Kept {
            term: suggestion.term.clone(),
            at_ms: on_timeline(suggestion.at_ms),
            timeline_ms: (
                on_timeline(suggestion.start_ms),
                on_timeline(suggestion.end_ms),
            ),
        }));
        for cue in segment(&words) {
            let in_cue = |suggestion: &&&Suggestion| cue.words.contains(&suggestion.word);
            let mine: Vec<&Suggestion> = found.iter().filter(in_cue).copied().collect();
            // A kept word stays written out though the same word is starred elsewhere in the line.
            let left: Vec<(&str, usize)> = kept
                .iter()
                .filter(in_cue)
                .map(|one| {
                    let before = every.iter().filter(|other| {
                        in_cue(&other) && other.term == one.term && other.word < one.word
                    });
                    (one.term.as_str(), before.count())
                })
                .collect();
            let voice = cue.speaker.clone().unwrap_or_else(|| "unknown".into());
            // A dispatcher on a 911 call is shown, as a voice of its own beside the same one on the radio.
            let on_call =
                voice_role(transcript, &voice) == "dispatch" && calls.at(cue.start_ms / 1000.0);
            let call = if on_call { "#call" } else { "" };
            let key = format!("{}/{voice}{call}", media.id);
            voices.entry(key.clone()).or_insert_with(|| {
                let name = transcript
                    .speakers
                    .get(&voice)
                    .cloned()
                    .unwrap_or_else(|| voice.clone());
                Voice {
                    role: if on_call {
                        "other".into()
                    } else {
                        role_of(transcript.roles.get(&voice), &name)
                    },
                    color: transcript
                        .colors
                        .get(&voice)
                        .cloned()
                        .unwrap_or_else(|| "#ffffff".into()),
                    name,
                }
            });
            // A cue of only a transcriber's mark ("...") says nothing: no subtitle.
            if !cue.text.chars().any(char::is_alphanumeric) {
                continue;
            }
            lines.push(Line {
                start_ms: on_timeline(cue.start_ms),
                end_ms: on_timeline(cue.end_ms),
                text: star_sparing(&cue.text, &mine, &left),
                speaker: key,
                said: Some((media.id.clone(), cue.start_ms / 1000.0, cue.end_ms / 1000.0)),
                doubtful: cue
                    .words
                    .start
                    .checked_sub(1)
                    .and_then(|before| words.get(before))
                    .is_some_and(stretched),
            });
        }
        let entry = mutes
            .entry(clip.id.clone())
            .or_insert((visible_from, visible_to, Vec::new()));
        for suggestion in &found {
            entry.2.push(Mute {
                from: suggestion.start_ms / 1000.0,
                to: suggestion.end_ms / 1000.0,
            });
            muted.push(json!({
                "term": suggestion.term,
                "time": (on_timeline(suggestion.at_ms) / 10.0).round() / 100.0,
                "starred": suggestion.starred,
                "clip": clip.id,
            }));
        }
    }
    narrators_in_footage(&project, &mut voices, &mut lines);
    same_person_same_colour(&mut voices, &mut lines);
    spread_colours(&mut voices, &lines);
    uncram(&mut lines);
    let role = |key: &str| voices.get(key).map_or("other", |voice| voice.role.as_str());
    // A full edit (its own narration) shows a source's narrator heard in its footage, under their own label; a
    // subtitle video leaves the narrator out, as Repack does.
    let edited = full_edit(&project);
    let hides = |role: &str| hidden_role(role) && !(edited && role == "narrator");
    let shown = shown(
        &lines,
        hold_ms,
        from as f64 / fps * 1000.0,
        to as f64 / fps * 1000.0,
        overlap,
        |key| silent_role(role(key)),
        |key| hides(role(key)),
    );
    let (width, height) = (project.settings.width, project.settings.height);
    let frame = |ms: f64| (ms / 1000.0 * fps).round() as i64;
    let seated = seated_in(app, project_ref, faces, &spans, &transcripts).await;
    // Footage with its own subtitles burned in is read first (a minute at most): ours stay off theirs.
    let unread =
        burned_subtitles::prepare(app, project_ref, from, to, burned_subtitles::WAIT).await;
    // Words kept unmuted anywhere in the video stay readable wherever the starring below reaches, not only here.
    let everywhere = listen(app, project_ref, (0, i64::MAX), neglect, &[], true).await?;
    spared.extend(everywhere.kept);
    if !latest_run(project_id, run) {
        return Ok(superseded());
    }
    let (live, done) = app.store.update(project_id, "agent", |project| {
        check_inputs(project_id, run, project_ref, project)?;
        let mut done = Done::default();
        let before = subtitle_fixes::snapshots(project, 0, i64::MAX);
        let fixes = HandFixes::of(&app.store.changes, project_id, project);
        // Styling asked for on a subtitle (a font, weight, box or shadow) wins over the rebuild's default over the
        // same moment. The new line keeps its own speaker colour, width and placement; these are the look.
        let styled: Vec<(i64, i64, TextStyle)> = project
            .clips
            .iter()
            .filter(|clip| {
                clip.name
                    .as_deref()
                    .is_some_and(|name| name.starts_with(NAME))
                    && clip.start < to
                    && clip.end() > from
            })
            .filter_map(|clip| match &clip.content {
                ClipContent::Text { style, .. } => Some((clip.start, clip.end(), style.clone())),
                _ => None,
            })
            .collect();
        // Stacked lines (overlap) go on tracks of their own under the
        // subtitles' track, made as needed; a re-run removes them by name.
        let mut tracks: Vec<String> = Vec::new();
        let stacked: Vec<String> = project
            .tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Video && !track.subtitles)
            .filter(|track| {
                let mine = project.clips.iter().filter(|clip| clip.track == track.id);
                let mut mine = mine.peekable();
                mine.peek().is_some()
                    && mine.all(|clip| {
                        clip.name
                            .as_deref()
                            .is_some_and(|name| name.starts_with(NAME))
                    })
            })
            .map(|track| track.id.clone())
            .rev()
            .collect();
        project.clips.retain(|clip| {
            !(clip
                .name
                .as_deref()
                .is_some_and(|name| name.starts_with(NAME))
                && clip.start < to
                && clip.end() > from)
        });
        write_mutes(project, &mutes);
        tracks.push(subtitles_track(project));
        tracks.extend(stacked);
        #[allow(clippy::cast_possible_truncation)]
        let base_y = crate::captions_core::subtitle_row((width as f32, height as f32)).round();
        let k = height as f32 / 1080.0;
        let on_camera = OnCamera::of(project, &seated);
        // Lines up now: when each ends (frames), its centre (x, y) and box size.
        let mut open: Vec<(i64, f32, f32, f32, f32)> = Vec::new();
        // Only inside footage segments: a line across a segment's edge shows
        // only inside it (narration and already-subtitled stretches get none).
        let pieces: Vec<(&Line, i64, i64)> = shown
            .iter()
            .flat_map(|line| {
                let (start, end) = (frame(line.start_ms).max(from), frame(line.end_ms).min(to));
                subtitled_spans(project, start, end)
                    .into_iter()
                    .map(move |(start, end)| (line, start, end))
            })
            .collect();
        let counted: std::collections::HashSet<*const Line> = pieces
            .iter()
            .map(|(line, ..)| std::ptr::from_ref(*line))
            .collect();
        done.outside = shown.len() - counted.len();
        // The person's fixes: their corrected words, and the lines they deleted left out.
        let mut lines: Vec<(Line, i64, i64)> = Vec::new();
        for (line, start, end) in pieces {
            if end <= start {
                done.skipped += 1;
                continue;
            }
            let mut line = line.clone();
            let said = line.said.clone().unwrap_or_default();
            let corrected = fixes.corrected(&line.text, (start, end), &said.0, (said.1, said.2));
            if let Some(corrected) = corrected {
                line.text = corrected.to_owned();
                done.corrected += 1;
            }
            if fixes.deleted(&line.text, start, end) {
                done.deleted += 1;
                continue;
            }
            lines.push((line, start, end));
        }
        // Each held as long as the person made it, never into the next line shown.
        let mut next = to;
        let mut at = i64::MAX;
        for (line, start, end) in lines.iter_mut().rev() {
            if *start < at {
                next = at.min(to);
                at = *start;
            }
            let held = fixes.held_to(&line.text, *start, *end, next);
            done.held += usize::from(held > *end);
            *end = held;
        }
        let spans: Vec<(i64, i64)> = lines.iter().map(|line| (line.1, line.2)).collect();
        let (theirs, covered) = burned_subtitles::make_way(project, &spans, burned_in);
        done.covered = covered;
        for (line, start, end) in &lines {
            let (start, end) = (*start, *end);
            if burned_subtitles::over(&theirs, start, end) {
                done.left_off += 1;
                continue;
            }
            let free = |project: &Project, track: &str| {
                !project
                    .clips
                    .iter()
                    .any(|clip| clip.track == track && clip.start < end && start < clip.end())
            };
            let track = match tracks.iter().find(|track| free(project, track)) {
                Some(track) => track.clone(),
                None if overlap => {
                    let id = project.add_track(TrackKind::Video);
                    tracks.push(id.clone());
                    id
                }
                None => {
                    done.skipped += 1;
                    continue;
                }
            };
            let voice = voices.get(&line.speaker);
            let seat = voice.and_then(|voice| on_camera.at(&voice.name, start));
            if let Some(face) = seat {
                let tally = done.under.entry(line.speaker.clone()).or_default();
                if face.is_some() {
                    tally.0 += 1;
                } else {
                    tally.1 += 1;
                }
            }
            let face: Option<Dot> = seat.flatten();
            let (x, mut y, text_width, box_width, box_height) =
                match face.and_then(|dot| under_face(dot, &line.text, width, height, k)) {
                    Some(placed) => placed,
                    None => {
                        let text_width = width as f32 * 0.8 - 24.0 * k;
                        let (box_width, box_height) = box_size(&line.text, text_width, k);
                        (0.0, base_y, text_width, box_width, box_height)
                    }
                };
            // Stacked: a line whose box would cover one already up goes
            // above it (below when there's no room above).
            open.retain(|(until, ..)| *until > start);
            for _ in 0..=open.len() {
                let Some(&(_, _, _, over_y, over_height)) =
                    open.iter()
                        .find(|(_, other_x, other_width, other_y, other_height)| {
                            (x - other_x).abs() < (box_width + other_width) / 2.0
                                && (y - other_y).abs()
                                    < (box_height + other_height) / 2.0 + STACK_GAP * k / 2.0
                        })
                else {
                    break;
                };
                let above = over_y - over_height / 2.0 - STACK_GAP * k - box_height / 2.0;
                y = if above - box_height / 2.0 >= -(height as f32) / 2.0 {
                    above
                } else {
                    over_y + over_height / 2.0 + STACK_GAP * k + box_height / 2.0
                };
            }
            open.push((end, x, box_width, y, box_height));
            let color = voice
                .and_then(|voice| crate::captions_core::hex(&voice.color))
                .unwrap_or(Rgba::WHITE);
            let who = voice.map_or("Speaker", |voice| voice.name.as_str());
            let asked = styled
                .iter()
                .map(|one| (one.1.min(end) - one.0.max(start), &one.2))
                .filter(|(overlap, _)| *overlap > 0)
                .max_by_key(|(overlap, _)| *overlap)
                .map(|(_, style)| style);
            let mut style = TextStyle {
                max_width: Some(text_width.round()),
                ..house_style(width, height, color)
            };
            if let Some(asked) = asked {
                style = with_look(style, asked);
            }
            let id = project.fresh_id("c");
            project.clips.push(Clip {
                id,
                track: track.clone(),
                start,
                duration: end - start,
                color: ClipColor::Cyan,
                name: Some(format!("{NAME} · {who}")),
                link: None,
                fade_in: 0,
                fade_out: 0,
                keyframes: Default::default(),
                person: None,
                parent: None,
                track_lost: None,
                content: ClipContent::Text {
                    text: line.text.clone(),
                    style,
                    transform: Transform {
                        x,
                        y,
                        ..Transform::default()
                    },
                    animation: TextAnimation::default(),
                    opacity: 1.0,
                    word_times: Vec::new(),
                },
            });
            done.placed += 1;
        }
        // Every other text on screen too (captions, callouts, charges), all of the video.
        done.texts = star_on_screen(project, 0, i64::MAX, neglect, &starred_extra, &spared);
        // One colour per person, the same rule as add_subtitles'; each person and their lines named by id.
        crate::people::one_colour_per_person(project);
        let after = subtitle_fixes::snapshots(project, 0, i64::MAX);
        done.changed = subtitle_fixes::changed_lines(&before, &after, true);
        Ok(done)
    })?;
    // The colours as given (a voice's person's).
    for voice in voices.values_mut() {
        let name = voice.name.trim().to_lowercase();
        let person = live.project.people.iter().find(|person| {
            let mut names = person.names.iter();
            names.any(|own| own.trim().to_lowercase() == name)
        });
        if let Some(person) = person {
            voice.color.clone_from(&person.color);
        }
    }
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for line in &shown {
        *counts.entry(line.speaker.as_str()).or_default() += 1;
    }
    let speakers: Vec<Value> = voices
        .iter()
        .map(|(key, voice)| {
            let mut said = json!({
                "voice": key,
                "name": voice.name,
                "role": voice.role,
                "color": voice.color,
                "lines": counts.get(key.as_str()).copied().unwrap_or(0),
                "shown": !hides(&voice.role),
            });
            // On camera with others placed under their faces, this one's lines sat bottom middle: no seat under this
            // name, or off camera.
            let (under, bottom) = done.under.get(key).copied().unwrap_or_default();
            if bottom > 0 && bottom >= under {
                note(&mut said, "not_under_face", some_of(bottom));
            }
            said
        })
        .collect();
    let mut summary = json!({
        "rev": live.rev,
        "subtitles": done.placed,
        "skipped": done.skipped,
        "outside_segments": done.outside,
        "texts_starred": done.texts,
        "speakers": speakers,
        "mutes": muted,
    });
    done.say(&mut summary);
    burned_subtitles::say(&mut summary, done.left_off, done.covered, &unread);
    Ok(summary)
}

/// What a subtitle run did, for its summary.
#[derive(Default)]
pub(crate) struct Done {
    pub placed: usize,
    pub skipped: usize,
    pub outside: usize,
    pub texts: usize,
    /// Ours left off where the footage has its own burned in, and theirs covered.
    pub left_off: usize,
    pub covered: usize,
    /// The person's fixes kept: lines deleted, held longer, reworded.
    pub deleted: usize,
    pub held: usize,
    pub corrected: usize,
    /// The lines whose words it changed.
    pub changed: Option<Value>,
    /// Everyone heard, each with their one colour.
    pub people: Option<Value>,
    /// Per voice, its lines in footage whose faces are known: under their face, and bottom middle.
    pub under: HashMap<String, (usize, usize)>,
}

impl Done {
    /// Adds the person's fixes kept and the lines changed to the summary.
    pub fn say(&self, summary: &mut Value) {
        note(summary, "deleted_by_hand_left_out", some_of(self.deleted));
        note(summary, "holds_lengthened_by_hand_kept", some_of(self.held));
        note(summary, "text_corrections_kept", some_of(self.corrected));
        note(summary, "lines_changed", self.changed.clone());
    }
}

/// `style` in the look of `asked`: its font, weight, spacing, glow, box and shadow.
pub(crate) fn with_look(style: TextStyle, asked: &TextStyle) -> TextStyle {
    TextStyle {
        font: asked.font.clone(),
        weight: asked.weight,
        tracking: asked.tracking,
        line_height: asked.line_height,
        glow: asked.glow,
        background: asked.background,
        shadow: asked.shadow,
        ..style
    }
}

/// A full edit, with narration of its own (a narrated script, a voice-over), not a subtitle video.
pub(crate) fn full_edit(project: &Project) -> bool {
    project.script.as_ref().is_some_and(|script| {
        script
            .blocks
            .iter()
            .any(|block| matches!(block, edit_core::ScriptBlock::Narration { .. }))
    }) || project
        .clips
        .iter()
        .any(|clip| clip.name.as_deref() == Some("Voice-over"))
}

/// The footage's own sound in the span: audio clips of video files (not
/// music or sound effects) on tracks that are heard. Sound with its music
/// removed is still the footage's; a finished video of ours played again has
/// its own subtitles and mutes already, so its sound isn't here.
pub(crate) fn footage_sound(project: &Project, from: i64, to: i64) -> Vec<&Clip> {
    let reused = crate::clean::reused_media(project);
    project
        .clips
        .iter()
        .filter(|clip| {
            project
                .track(&clip.track)
                .is_some_and(|track| track.kind == TrackKind::Audio && !track.muted)
                && clip.start < to
                && clip.end() > from
                && matches!(&clip.content, ClipContent::Audio { media, .. }
                if project.media(media).is_some_and(|played| {
                    let source = crate::captions_core::sound_source(project, played);
                    !reused.contains(media)
                        && !reused.contains(&source.id)
                        && source.kind == MediaKind::Video
                        && source.has_audio
                }))
        })
        .collect()
}

/// Mutes for footage sound clips: per clip, the stretch of its source looked
/// at (seconds) and the mutes found in it.
pub(crate) type ClipMutes = HashMap<String, (f64, f64, Vec<Mute>)>;

/// Writes `mutes` onto their audio clips: each clip's mutes inside the
/// stretch looked at are replaced, the rest kept. A finished video of ours
/// played again has its mutes in its sound: none go on it.
pub(crate) fn write_mutes(project: &mut Project, mutes: &ClipMutes) {
    let reused = crate::clean::reused_media(project);
    for clip in &mut project.clips {
        if let ClipContent::Audio { media, mutes, .. } = &mut clip.content {
            if reused.contains(media) {
                mutes.clear();
            }
        }
        let Some((visible_from, visible_to, new)) = mutes.get(&clip.id) else {
            continue;
        };
        if let ClipContent::Audio { mutes, .. } = &mut clip.content {
            mutes.retain(|mute| mute.to <= *visible_from || mute.from >= *visible_to);
            mutes.extend(new.iter().copied());
            mutes.sort_by(|a, b| a.from.total_cmp(&b.from));
        }
    }
}

/// A house word found in the footage's sound.
pub(crate) struct Found {
    /// The footage sound clip it's in.
    pub clip: String,
    /// In ms of that clip's source.
    pub suggestion: Suggestion,
    /// When it's said on the timeline (ms), first word's start to the mute's end.
    pub timeline_ms: (f64, f64),
}

/// The house words said in the footage's sound between `from` and `to`
/// (timeline frames), as repack_subtitles finds them.
pub(crate) struct HouseWords {
    pub mutes: ClipMutes,
    pub found: Vec<Found>,
    /// Each one for the agent: term, timeline seconds, clip.
    pub listed: Vec<Value>,
    /// Words kept unmuted where they're said.
    pub kept: Vec<Kept>,
}

/// A clip's transcript words between `from` and `to` (source seconds), each
/// ending when it could have been said (`longest_ms`). One crossing either
/// edge counts: dropping it parts the words on screen from the sound.
pub(crate) fn timed_words(words: &[crate::transcribe::Word], from: f64, to: f64) -> Vec<TimedWord> {
    words
        .iter()
        .filter(|word| word.end > from && word.start < to)
        .map(|word| TimedWord {
            text: word.text.trim().to_owned(),
            start_ms: word.start * 1000.0,
            end_ms: (word.end * 1000.0).min(word.start * 1000.0 + longest_ms(&word.text)),
            speaker: word.speaker.clone(),
        })
        .filter(|word| !word.text.is_empty())
        .collect()
}

/// Adds `key` to a run's summary when there's something to say.
pub(crate) fn note(summary: &mut Value, key: &str, value: Option<Value>) {
    if let (Some(fields), Some(value)) = (summary.as_object_mut(), value) {
        fields.insert(key.into(), value);
    }
}

/// A count for `note`: none when nothing.
pub(crate) fn some_of(count: usize) -> Option<Value> {
    (count > 0).then(|| json!(count))
}

/// Each project's latest subtitle run (repack_subtitles, add_subtitles): a run saves only while it's the latest, so
/// one whose caller gave up waiting (an agent's tool call timed out) and that finishes after a newer run never writes
/// its older subtitles over the newer ones.
static RUNS: parking_lot::Mutex<(u64, BTreeMap<String, u64>)> =
    parking_lot::Mutex::new((0, BTreeMap::new()));

/// Starts a subtitle run of project `id`: its number, for `latest_run`.
pub(crate) fn begin_run(id: &str) -> u64 {
    let mut runs = RUNS.lock();
    runs.0 += 1;
    let run = runs.0;
    runs.1.insert(id.to_owned(), run);
    run
}

/// Whether run `run` of project `id` is still its latest.
pub(crate) fn latest_run(id: &str, run: u64) -> bool {
    RUNS.lock().1.get(id) == Some(&run)
}

/// What a run a newer one overtook answers.
pub(crate) fn superseded() -> Value {
    json!({"saved": false, "note": "a newer subtitle run started while this one was working; it saved nothing (the newer run's subtitles stand)"})
}

/// Finds the house words (and the neglect list's when `neglect`, the channel's `muted-words` and `extra`) said in
/// the footage and the voice-overs between `from` and `to` (timeline frames), and the mutes for them. Only the
/// footage's go in `found` (they star subtitles); a word kept unmuted where it's said (a `NOT_MUTED` marker on its
/// file) goes in `kept`.
pub(crate) async fn house_words(
    app: &Arc<App>,
    project: &Project,
    from: i64,
    to: i64,
    neglect: bool,
    extra: &[String],
) -> Result<HouseWords, String> {
    listen(app, project, (from, to), neglect, extra, false).await
}

/// `house_words`; with `cached_only`, from the transcripts already made: a file not heard yet is skipped, its words
/// kept unmuted known by their markers.
async fn listen(
    app: &Arc<App>,
    project: &Project,
    (from, to): (i64, i64),
    neglect: bool,
    extra: &[String],
    cached_only: bool,
) -> Result<HouseWords, String> {
    let fps = project.fps();
    let mut extra_words = muted_words(project);
    extra_words.extend(extra.iter().cloned());
    let mut sound: Vec<(&Clip, bool)> = footage_sound(project, from, to)
        .into_iter()
        .map(|clip| (clip, false))
        .chain(
            voiceover_sound(project, from, to)
                .into_iter()
                .map(|clip| (clip, true)),
        )
        .collect();
    sound.sort_by_key(|(clip, _)| clip.start);
    let mut transcripts: HashMap<String, crate::transcribe::Transcript> = HashMap::new();
    let mut out = HouseWords {
        mutes: HashMap::new(),
        found: Vec::new(),
        listed: Vec::new(),
        kept: Vec::new(),
    };
    for (clip, voice_over) in sound {
        let ClipContent::Audio {
            media,
            source_in,
            speed,
            ..
        } = &clip.content
        else {
            continue;
        };
        let Some(played) = project.media(media) else {
            continue;
        };
        // Cleaned sound is its footage's: the words, and the ones kept unmuted, are the source's.
        let media = crate::captions_core::sound_source(project, played);
        if !transcripts.contains_key(&media.id) {
            let transcript = if cached_only {
                crate::captions_core::cached_transcript(app, media)
            } else {
                Some(crate::captions_core::transcript_of(app, media, Some(project)).await?)
            };
            if let Some(transcript) = transcript {
                transcripts.insert(media.id.clone(), transcript);
            }
        }
        let visible_from = source_in + ((from.max(clip.start) - clip.start) as f64 / fps) * speed;
        let visible_to = source_in + ((to.min(clip.end()) - clip.start) as f64 / fps) * speed;
        let on_timeline = |source_ms: f64| {
            (clip.start as f64 / fps + (source_ms / 1000.0 - source_in) / speed) * 1000.0
        };
        let Some(transcript) = transcripts.get(&media.id) else {
            for marker in &media.markers {
                let at = marker.time * 1000.0;
                if marker.name == NOT_MUTED && (visible_from..=visible_to).contains(&marker.time) {
                    out.kept.push(Kept {
                        term: marker.note.clone(),
                        at_ms: on_timeline(at),
                        timeline_ms: (on_timeline(at - 250.0), on_timeline(at + 250.0)),
                    });
                }
            }
            continue;
        };
        let words = timed_words(&transcript.words, visible_from, visible_to);
        let not_muted = not_muted_at(media);
        let entry =
            out.mutes
                .entry(clip.id.clone())
                .or_insert((visible_from, visible_to, Vec::new()));
        for suggestion in suggestions(
            &words,
            neglect,
            visible_from * 1000.0,
            visible_to * 1000.0,
            &extra_words,
        ) {
            if kept_unmuted(&not_muted, &suggestion) {
                out.kept.push(Kept {
                    term: suggestion.term.clone(),
                    at_ms: on_timeline(suggestion.at_ms),
                    timeline_ms: (
                        on_timeline(suggestion.start_ms),
                        on_timeline(suggestion.end_ms),
                    ),
                });
                continue;
            }
            entry.2.push(mute_of(&suggestion, &words, voice_over));
            let mut listed = json!({
                "term": suggestion.term,
                "time": (on_timeline(suggestion.at_ms) / 10.0).round() / 100.0,
                "clip": clip.id,
            });
            if voice_over {
                if let Some(fields) = listed.as_object_mut() {
                    fields.insert("voice_over".into(), json!(true));
                }
                out.listed.push(listed);
                continue;
            }
            out.listed.push(listed);
            out.found.push(Found {
                clip: clip.id.clone(),
                timeline_ms: (
                    on_timeline(suggestion.at_ms),
                    on_timeline(suggestion.end_ms),
                ),
                suggestion,
            });
        }
    }
    Ok(out)
}

/// A muted word in the narration keeps its first sound ("bl-"), at most this long (ms) or this share of the word.
const VOICEOVER_ONSET_MS: f64 = 120.0;
const VOICEOVER_ONSET_SHARE: f64 = 0.4;

/// The mute for a word found: a voice-over's keeps the word's first sound.
pub(crate) fn mute_of(suggestion: &Suggestion, words: &[TimedWord], voice_over: bool) -> Mute {
    let mut from_ms = suggestion.start_ms;
    if voice_over {
        let said = words
            .get(suggestion.word)
            .map_or(0.0, |word| word.end_ms - word.start_ms);
        from_ms =
            from_ms.max(suggestion.at_ms + VOICEOVER_ONSET_MS.min(said * VOICEOVER_ONSET_SHARE));
    }
    Mute {
        from: from_ms.round() / 1000.0,
        to: suggestion.end_ms / 1000.0,
    }
}

/// The starred words of `found` said while a subtitle from `start` to `end`
/// (timeline frames) is up, give or take half a second.
fn said_during(found: &[Found], start: i64, end: i64, fps: f64) -> Vec<&Suggestion> {
    let (from_ms, to_ms) = (
        start as f64 / fps * 1000.0 - 500.0,
        end as f64 / fps * 1000.0 + 500.0,
    );
    found
        .iter()
        .filter(|found| found.timeline_ms.0 < to_ms && found.timeline_ms.1 > from_ms)
        .map(|found| &found.suggestion)
        .collect()
}

/// Mutes the house words (and `extra`, a video's own) in the footage's sound and the voice-overs between `from` and
/// `to` (timeline frames) and stars them out in the subtitles already there, moving nothing: for subtitles finished
/// by hand. Replaces the mutes made before in that span. Each of `keep` (timeline seconds) leaves the muted word
/// nearest it (within a second) heard: a `NOT_MUTED` marker on its file, so every later run leaves it too.
pub async fn mute_house_words(
    app: &Arc<App>,
    project_id: &str,
    from: i64,
    to: i64,
    neglect: bool,
    extra: &[String],
    keep: &[f64],
) -> Result<Value, String> {
    if to <= from {
        return Err("the span is empty".into());
    }
    let project = app.store.get(project_id).ok_or("no such project")?.project;
    let fps = project.fps();
    let mut star_extras = starred_words(&project);
    star_extras.extend(extra.iter().cloned());
    let mut house = house_words(app, &project, from, to, neglect, extra).await?;
    let mut marks: Vec<(String, f64, String)> = Vec::new();
    for seconds in keep {
        let best = house
            .listed
            .iter()
            .filter_map(|listed| {
                let time = listed.get("time").and_then(Value::as_f64)?;
                let off = (time - seconds).abs();
                (off <= 1.0).then_some((off, listed))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, listed)| listed.clone());
        let Some(best) = best else {
            return Err(format!("no house word is muted near {seconds:.2}s"));
        };
        let clip_id = best.get("clip").and_then(Value::as_str).unwrap_or_default();
        let Some(clip) = project.clips.iter().find(|clip| clip.id == clip_id) else {
            continue;
        };
        let ClipContent::Audio {
            media,
            source_in,
            speed,
            ..
        } = &clip.content
        else {
            continue;
        };
        let time = best.get("time").and_then(Value::as_f64).unwrap_or_default();
        let source = source_in + ((time * fps - clip.start as f64) / fps) * speed;
        let term = best.get("term").and_then(Value::as_str).unwrap_or_default();
        marks.push((
            crate::captions_core::sound_source_id(&project, media),
            (source * 1000.0).round() / 1000.0,
            term.to_owned(),
        ));
    }
    if !marks.is_empty() {
        let (marked, ()) = app
            .store
            .update(project_id, crate::mcp::ORIGIN, |project| {
                for (media_id, seconds, term) in &marks {
                    if let Some(media) =
                        project.media.iter_mut().find(|media| &media.id == media_id)
                    {
                        media.markers.push(edit_core::Marker {
                            time: *seconds,
                            name: NOT_MUTED.into(),
                            note: term.clone(),
                        });
                        media.markers.sort_by(|a, b| a.time.total_cmp(&b.time));
                    }
                }
                Ok(())
            })?;
        house = house_words(app, &marked.project, from, to, neglect, extra).await?;
    }
    let (live, (starred, on_screen, changed)) =
        app.store
            .update(project_id, crate::mcp::ORIGIN, |project| {
                let before = subtitle_fixes::snapshots(project, from, to);
                write_mutes(project, &house.mutes);
                let starred = star_subtitles(project, &house.found, from, to, fps);
                let on_screen =
                    star_on_screen(project, from, to, neglect, &star_extras, &house.kept);
                let after = subtitle_fixes::snapshots(project, from, to);
                let changed = subtitle_fixes::changed_lines(&before, &after, false);
                Ok((starred, on_screen, changed))
            })?;
    let mut summary = json!({
        "rev": live.rev,
        "subtitles_starred": starred,
        "texts_starred": on_screen,
        "mutes": house.listed,
    });
    note(&mut summary, "lines_changed", changed);
    if !house.kept.is_empty() {
        if let Some(fields) = summary.as_object_mut() {
            let kept: Vec<Value> = house
                .kept
                .iter()
                .map(|one| json!({"term": one.term, "time": (one.at_ms / 10.0).round() / 100.0}))
                .collect();
            fields.insert("not_muted".into(), json!(kept));
        }
    }
    Ok(summary)
}

/// Stars out `found` in the subtitles between `from` and `to` (timeline
/// frames) that are up while each is said; how many changed. Words keep
/// their places, so per-word timing (`word_times`) still fits.
fn star_subtitles(project: &mut Project, found: &[Found], from: i64, to: i64, fps: f64) -> usize {
    let mut changed = 0;
    for clip in &mut project.clips {
        let subtitle = clip
            .name
            .as_deref()
            .is_some_and(|name| name.starts_with(NAME));
        if !subtitle || clip.start >= to || clip.end() <= from {
            continue;
        }
        let mine = said_during(found, clip.start, clip.end(), fps);
        if let ClipContent::Text { text, .. } = &mut clip.content {
            let starred = star(text, &mine);
            if starred != *text {
                *text = starred;
                changed += 1;
            }
        }
    }
    changed
}

/// `text` with the starred house words in it (and the neglect list's when
/// `neglect`) starred out, whatever is said: for any text on screen. Words
/// keep their places and lengths, so word timings still fit.
pub fn star_text(text: &str, neglect: bool, extra: &[String]) -> String {
    let words: Vec<TimedWord> = text
        .split_whitespace()
        .enumerate()
        .map(|(index, word)| TimedWord {
            text: word.to_owned(),
            start_ms: index as f64 * 100.0,
            end_ms: index as f64 * 100.0 + 50.0,
            speaker: None,
        })
        .collect();
    let found = suggestions(&words, neglect, f64::MIN, f64::MAX, extra);
    star(text, &found.iter().collect::<Vec<_>>())
}

/// `star_text` leaving the terms in `left` (lower case) as they're written.
fn star_text_leaving(text: &str, neglect: bool, extra: &[String], left: &[String]) -> String {
    let words: Vec<TimedWord> = text
        .split_whitespace()
        .enumerate()
        .map(|(index, word)| TimedWord {
            text: word.to_owned(),
            start_ms: index as f64 * 100.0,
            end_ms: index as f64 * 100.0 + 50.0,
            speaker: None,
        })
        .collect();
    let found: Vec<Suggestion> = suggestions(&words, neglect, f64::MIN, f64::MAX, extra)
        .into_iter()
        .filter(|one| !left.contains(&one.term.to_lowercase()))
        .collect();
    star(text, &found.iter().collect::<Vec<_>>())
}

/// Whether `text` is the video's own title (`title`, the project's name) as a title card shows it: all of it, or most
/// of it (a card can leave a word off). Never starred: the title is what the video is called on YouTube, not something
/// said in it. A subtitle that only shares a few words with the title is starred as ever.
pub fn is_video_title(title: &str, text: &str) -> bool {
    let bare = |text: &str| -> String {
        text.to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric())
            .collect()
    };
    let (whole, shown) = (bare(title), bare(text));
    let (long, short) = (whole.chars().count(), shown.chars().count());
    long >= 12
        && short > 0
        && (shown.contains(&whole) || (whole.contains(&shown) && short * 10 >= long * 7))
}

/// Stars out the house words in every text clip on screen between `from`
/// and `to` (timeline frames): subtitles, speaker captions, callouts,
/// quotes, charges, labels; never the video's own title (`is_video_title`).
/// How many changed.
pub(crate) fn star_on_screen(
    project: &mut Project,
    from: i64,
    to: i64,
    neglect: bool,
    extra: &[String],
    kept: &[Kept],
) -> usize {
    let fps = project.fps();
    let mut changed = 0;
    for clip in &mut project.clips {
        if clip.start >= to || clip.end() <= from {
            continue;
        }
        // A word kept unmuted while this text is up stays readable here too.
        let (shown_from, shown_to) = (
            clip.start as f64 / fps * 1000.0 - 500.0,
            clip.end() as f64 / fps * 1000.0 + 500.0,
        );
        let left: Vec<String> = kept
            .iter()
            .filter(|one| one.timeline_ms.0 < shown_to && one.timeline_ms.1 > shown_from)
            .map(|one| one.term.to_lowercase())
            .collect();
        if let ClipContent::Text { text, .. } = &mut clip.content {
            if is_video_title(&project.name, text) {
                continue;
            }
            let starred = if left.is_empty() {
                star_text(text, neglect, extra)
            } else {
                star_text_leaving(text, neglect, extra, &left)
            };
            if starred != *text {
                *text = starred;
                changed += 1;
            }
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    #[test]
    fn lines_sit_under_faces_the_repack_way() {
        use Dot;
        // A face upper left: under it, narrowed near the edge.
        let (x, y, text_width, _, h) = super::under_face(
            Dot {
                x: 25.0,
                y: 30.0,
                h: 10.0,
            },
            "Yes, sir.",
            1920,
            1080,
            1.0,
        )
        .unwrap();
        assert!((x - (480.0 - 960.0)).abs() < 1.0, "{x}");
        assert!((y - (324.0 + 97.2 + h / 2.0 - 540.0)).abs() < 1.0, "{y}");
        assert!((text_width - (1920.0 * 0.4 - 24.0)).abs() < 0.5);
        // A face low down: beside it, towards the middle.
        let (x, ..) = super::under_face(
            Dot {
                x: 40.0,
                y: 70.0,
                h: 30.0,
            },
            "Okay.",
            1920,
            1080,
            1.0,
        )
        .unwrap();
        assert!(x > 768.0 - 960.0, "{x}");
        // A face in a bottom corner: bottom middle instead.
        assert!(super::under_face(
            Dot {
                x: 10.0,
                y: 80.0,
                h: 10.0
            },
            "Okay.",
            1920,
            1080,
            1.0
        )
        .is_none());
    }

    #[test]
    fn overlapping_lines_stay_up_long_enough_to_read() {
        let line = |start_ms: f64, end_ms: f64, speaker: &str| super::Line {
            start_ms,
            end_ms,
            text: "Okay.".into(),
            speaker: speaker.into(),
            ..Default::default()
        };
        let lines = [
            line(0.0, 100.0, "a"),
            line(120.0, 1_000.0, "b"),
            line(1_300.0, 1_400.0, "a"),
        ];
        let shown = super::shown(&lines, 1_000.0, 0.0, 10_000.0, true, |_| false, |_| false);
        assert!(
            shown
                .iter()
                .all(|cue| cue.end_ms - cue.start_ms >= super::MIN_SHOWN_MS - 1e-6),
            "{shown:?}"
        );
    }

    #[test]
    fn a_narrator_in_the_footage_is_someone_in_the_room() {
        use super::{narrators_in_footage, Line, Voice};
        let mut project =
            edit_core::Project::new("p".into(), "t".into(), edit_core::Settings::default());
        project.segments = serde_json::from_value(serde_json::json!([
            {"start": 0, "end": 300, "kind": "narration"},
            {"start": 300, "end": 900, "kind": "footage"},
        ]))
        .unwrap();
        let voice = |name: &str, role: &str| Voice {
            name: name.into(),
            role: role.into(),
            color: "#ffffff".into(),
        };
        let mut voices = std::collections::BTreeMap::from([
            ("m/0".to_owned(), voice("JT Palmer (Narrator)", "narrator")),
            ("m/2".to_owned(), voice("Palmer (Undersheriff)", "leader")),
        ]);
        let line = |start_ms: f64| Line {
            start_ms,
            end_ms: start_ms + 500.0,
            text: "so".into(),
            speaker: "m/0".into(),
            ..Default::default()
        };
        // One in the narration (stays the narrator's), one in the footage.
        let mut lines = vec![line(2_000.0), line(20_000.0)];
        narrators_in_footage(&project, &mut voices, &mut lines);
        assert_eq!(lines[0].speaker, "m/0");
        assert_eq!(lines[1].speaker, "m/2");
    }

    #[test]
    fn one_person_gets_one_colour() {
        use super::{same_person, same_person_same_colour, Line, Voice};
        assert!(same_person("Haven (Boy)", "haven (boy)"));
        assert!(same_person("Romania (Mother)", "Romania Hunter (Mother)"));
        assert!(!same_person("Deputy 2", "Deputy 3"));
        assert!(!same_person("Deputy", "Deputy 2"));
        assert!(!same_person("Romania (Mother)", "Romania (Neighbor)"));
        let voice = |name: &str, color: &str| Voice {
            name: name.into(),
            role: "other".into(),
            color: color.into(),
        };
        let mut voices = std::collections::BTreeMap::from([
            ("m/a".to_owned(), voice("Haven (Boy)", "#111111")),
            ("m/b".to_owned(), voice("Haven (Boy)", "#222222")),
            ("m/c".to_owned(), voice("Romania (Mother)", "#333333")),
            (
                "m/d".to_owned(),
                voice("Romania Hunter (Mother)", "#444444"),
            ),
            ("m/e".to_owned(), voice("Deputy 2", "#555555")),
        ]);
        let line = |speaker: &str| Line {
            start_ms: 0.0,
            end_ms: 1.0,
            text: String::new(),
            speaker: speaker.into(),
            ..Default::default()
        };
        let mut lines: Vec<Line> = ["m/a", "m/b", "m/b", "m/c", "m/c", "m/d", "m/e"]
            .into_iter()
            .map(line)
            .collect();
        same_person_same_colour(&mut voices, &mut lines);
        assert_eq!(voices.len(), 3);
        // Haven keeps the colour of the voice with more lines (b).
        assert_eq!(
            voices.get("m/b").map(|voice| voice.color.as_str()),
            Some("#222222")
        );
        assert_eq!(
            voices.get("m/c").map(|voice| voice.name.as_str()),
            Some("Romania Hunter (Mother)")
        );
        assert!(lines.iter().all(|line| voices.contains_key(&line.speaker)));
    }

    use super::*;

    fn word(text: &str, start_ms: f64, end_ms: f64, speaker: &str) -> TimedWord {
        TimedWord {
            text: text.into(),
            start_ms,
            end_ms,
            speaker: Some(speaker.into()),
        }
    }

    fn texts(cues: &[Cue]) -> Vec<&str> {
        cues.iter().map(|cue| cue.text.as_str()).collect()
    }

    #[test]
    fn segments_at_speakers_pauses_length_and_sentences() {
        // A change of speaker.
        let cues = segment(&[
            word("Hi", 0.0, 200.0, "a"),
            word("there", 250.0, 400.0, "b"),
        ]);
        assert_eq!(texts(&cues), ["Hi", "there"]);
        // A pause of 750 ms joins; over it splits.
        let cues = segment(&[
            word("one", 0.0, 100.0, "a"),
            word("two", 850.0, 900.0, "a"),
            word("three", 1651.0, 1700.0, "a"),
        ]);
        assert_eq!(texts(&cues), ["one two", "three"]);
        // Past 3.5 s from the first word's start.
        let cues = segment(&[
            word("one", 0.0, 100.0, "a"),
            word("two", 700.0, 3500.0, "a"),
            word("three", 3600.0, 3501.0 + 100.0, "a"),
        ]);
        assert_eq!(texts(&cues), ["one two", "three"]);
        // Past 52 characters with the word.
        let long: Vec<TimedWord> = (0..12)
            .map(|i| {
                word(
                    "abcd",
                    f64::from(i) * 100.0,
                    f64::from(i) * 100.0 + 50.0,
                    "a",
                )
            })
            .collect();
        let cues = segment(&long);
        // Ten words are 49 characters, eleven 54.
        assert_eq!(
            cues.iter().map(|cue| cue.words.len()).collect::<Vec<_>>(),
            [10, 2]
        );
        // After a sentence ends.
        let cues = segment(&[
            word("Stop.", 0.0, 100.0, "a"),
            word("Now!", 150.0, 200.0, "a"),
            word("Why?", 250.0, 300.0, "a"),
            word("ok", 350.0, 400.0, "a"),
        ]);
        assert_eq!(texts(&cues), ["Stop.", "Now!", "Why?", "ok"]);
        assert_eq!((cues[1].start_ms, cues[1].end_ms), (150.0, 200.0));
    }

    fn line(start_ms: f64, end_ms: f64, speaker: &str) -> Line {
        Line {
            start_ms,
            end_ms,
            text: speaker.into(),
            speaker: speaker.into(),
            ..Default::default()
        }
    }

    fn times(lines: &[Line]) -> Vec<(f64, f64, &str)> {
        lines
            .iter()
            .map(|line| (line.start_ms, line.end_ms, line.speaker.as_str()))
            .collect()
    }

    #[test]
    fn a_line_squeezed_by_a_quick_answer_comes_up_early_and_never_delays_the_answer() {
        let none = |_: &str| false;
        let of = |lines: &[Line]| shown(lines, 1000.0, 0.0, 9000.0, false, none, none);
        // "No." said 40 ms before someone else's line: up LEAD_MS early, the answer still on its first word.
        let out = of(&[
            line(0.0, 500.0, "c"),
            line(2000.0, 2030.0, "a"),
            line(2040.0, 3500.0, "b"),
        ]);
        assert_eq!(
            times(&out),
            [
                (0.0, 1500.0, "c"),
                (2000.0 - LEAD_MS, 2040.0, "a"),
                (2040.0, 4500.0, "b")
            ]
        );
        // No time before it: short rather than the answer late.
        let out = of(&[line(0.0, 30.0, "a"), line(40.0, 1500.0, "b")]);
        assert_eq!(times(&out), [(0.0, 40.0, "a"), (40.0, 2500.0, "b")]);
    }

    #[test]
    fn a_short_line_joins_the_same_persons_next_instead_of_delaying_it() {
        let none = |_: &str| false;
        let said = |start_ms, end_ms, text: &str, speaker: &str| Line {
            start_ms,
            end_ms,
            text: text.into(),
            speaker: speaker.into(),
            ..Line::default()
        };
        for together in [false, true] {
            let out = shown(
                &[
                    said(0.0, 200.0, "No.", "a"),
                    said(250.0, 900.0, "I didn't.", "a"),
                ],
                1000.0,
                0.0,
                9000.0,
                together,
                none,
                none,
            );
            assert_eq!(times(&out), [(0.0, 1900.0, "a")]);
            assert_eq!(out[0].text, "No. I didn't.");
        }
        // Two people are never joined.
        let out = shown(
            &[
                said(0.0, 200.0, "No.", "a"),
                said(250.0, 900.0, "Yes.", "b"),
            ],
            1000.0,
            0.0,
            9000.0,
            true,
            none,
            none,
        );
        assert_eq!(out.len(), 2);
        assert_eq!((out[1].start_ms, out[1].text.as_str()), (250.0, "Yes."));
    }

    #[test]
    fn holds_a_second_one_at_a_time() {
        let none = |_: &str| false;
        // Held 1 s, unless the next starts first.
        let out = shown(
            &[
                line(0.0, 500.0, "a"),
                line(1000.0, 1500.0, "b"),
                line(5000.0, 5500.0, "a"),
            ],
            1000.0,
            0.0,
            6000.0,
            false,
            none,
            none,
        );
        assert_eq!(
            times(&out),
            [
                (0.0, 1000.0, "a"),
                (1000.0, 2500.0, "b"),
                (5000.0, 6000.0, "a")
            ]
        );
        // Two that start together: shown one after the other.
        let out = shown(
            &[line(0.0, 500.0, "a"), line(0.0, 800.0, "b")],
            1000.0,
            0.0,
            9000.0,
            false,
            none,
            none,
        );
        assert_eq!(times(&out), [(0.0, 500.0, "a"), (500.0, 1800.0, "b")]);
        // The narrator is hidden but still ends the line before; radio cuts nothing.
        let out = shown(
            &[
                line(0.0, 500.0, "a"),
                line(700.0, 900.0, "narrator"),
                line(800.0, 900.0, "radio"),
            ],
            1000.0,
            0.0,
            9000.0,
            false,
            |speaker| speaker == "radio",
            |speaker| speaker == "radio" || speaker == "narrator",
        );
        assert_eq!(times(&out), [(0.0, 700.0, "a")]);
        // Background talk is hidden and, like radio, cuts nothing short;
        // only the narrator does.
        let role = |speaker: &str| match speaker {
            "narrator" => "narrator",
            "behind" => crate::speakers::BACKGROUND,
            _ => "officer",
        };
        let out = shown(
            &[
                line(0.0, 500.0, "a"),
                line(600.0, 1200.0, "behind"),
                line(2000.0, 2300.0, "b"),
                line(2500.0, 2600.0, "narrator"),
            ],
            1000.0,
            0.0,
            9000.0,
            false,
            |speaker| silent_role(role(speaker)),
            |speaker| hidden_role(role(speaker)),
        );
        assert_eq!(times(&out), [(0.0, 1500.0, "a"), (2000.0, 2500.0, "b")]);
        assert!(hidden_role("dispatch") && silent_role("dispatch"));
        assert!(hidden_role("narrator") && !silent_role("narrator"));
        assert!(!hidden_role("officer") && !silent_role("officer"));
    }

    #[test]
    fn shows_people_talking_over_each_other_together() {
        let none = |_: &str| false;
        // b starts while a is still talking: both up; a's held until b's
        // next line that starts after a is said, b's own next line cuts b.
        let out = shown(
            &[
                line(0.0, 2000.0, "a"),
                line(1000.0, 1500.0, "b"),
                line(1800.0, 2600.0, "b"),
                line(4000.0, 4500.0, "a"),
            ],
            1000.0,
            0.0,
            9000.0,
            true,
            none,
            none,
        );
        assert_eq!(
            times(&out),
            [
                (0.0, 3000.0, "a"),
                (1000.0, 1800.0, "b"),
                (1800.0, 3600.0, "b"),
                (4000.0, 5500.0, "a")
            ]
        );
    }

    #[test]
    fn segments_fill_gaps_with_footage_and_join_neighbours() {
        use edit_core::{Segment, SegmentKind};
        let seg = |start, end, kind| Segment {
            start,
            end,
            kind,
            note: String::new(),
        };
        let out = fill_segments(
            vec![
                seg(0, 100, SegmentKind::Captioned),
                seg(100, 150, SegmentKind::Captioned),
                seg(140, 200, SegmentKind::Narration),
                seg(300, 900, SegmentKind::Narration),
            ],
            500,
        );
        let kinds: Vec<(i64, i64, SegmentKind)> =
            out.iter().map(|s| (s.start, s.end, s.kind)).collect();
        assert_eq!(
            kinds,
            [
                (0, 150, SegmentKind::Captioned),
                (150, 200, SegmentKind::Narration),
                (200, 300, SegmentKind::Footage),
                (300, 500, SegmentKind::Narration)
            ]
        );
    }

    #[test]
    fn crammed_lines_get_time_to_be_read() {
        let line = |start_ms, end_ms, text: &str| Line {
            start_ms,
            end_ms,
            text: text.into(),
            speaker: "a".into(),
            ..Default::default()
        };
        // 24 characters said in 0.4 s after a word stretched over the gap: they were said in the gap, so it starts
        // there.
        let mut lines = vec![
            line(234_750.0, 236_000.0, "All right."),
            Line {
                doubtful: true,
                ..line(244_380.0, 244_790.0, "Anything in your pocket?")
            },
            line(244_790.0, 246_000.0, "Hair is ..."),
        ];
        uncram(&mut lines);
        assert_eq!(lines[1].end_ms, 244_790.0);
        assert!((lines[1].start_ms - (244_790.0 - 21.0 * 60.0)).abs() < 1e-6);
        // Nothing stretched before them: up at most LEAD_MS early, held longer instead.
        let mut lines = vec![
            line(234_750.0, 236_000.0, "All right."),
            line(244_380.0, 244_790.0, "Anything in your pocket?"),
        ];
        uncram(&mut lines);
        assert_eq!(lines[1].start_ms, 244_380.0 - LEAD_MS);
        assert!((lines[1].end_ms - (244_380.0 - LEAD_MS + 21.0 * 60.0)).abs() < 1e-6);
        // Quick talk timed right isn't crammed.
        let mut lines = vec![line(65_060.0, 65_800.0, "Now, you stay right here.")];
        uncram(&mut lines);
        assert_eq!((lines[0].start_ms, lines[0].end_ms), (65_060.0, 65_800.0));
        // No gap before it: it runs on (`shown` never starts the next late for it).
        let mut lines = vec![
            line(0.0, 1000.0, "One two three."),
            line(1000.0, 1300.0, "Four five six seven."),
        ];
        uncram(&mut lines);
        assert_eq!(lines[1].start_ms, 1000.0);
        assert!((lines[1].end_ms - (1000.0 + 17.0 * 60.0)).abs() < 1e-6);
        // Quick short answers are left alone.
        let mut lines = vec![line(0.0, 200.0, "Yes."), line(200.0, 500.0, "No.")];
        uncram(&mut lines);
        assert_eq!(lines[0].end_ms, 200.0);
        assert_eq!(lines[1].start_ms, 200.0);
    }

    #[test]
    fn stretched_words_end_when_they_could_be_said() {
        // "right." stretched over 9.4 s of silence ends within ~1.2 s.
        assert!((longest_ms("right.") - 1100.0).abs() < 1e-9);
        assert_eq!(longest_ms("too."), 1000.0);
        assert!(longest_ms("$8,320").is_infinite());
        assert!(longest_ms("methamphetamine") > 2000.0);
    }

    #[test]
    fn box_heights_grow_with_wrapped_lines() {
        let (_, one) = super::box_size("Short line", 1920.0 * 0.8 - 24.0, 1.0);
        let (_, two) = super::box_size(&"word ".repeat(20), 1920.0 * 0.8 - 24.0, 1.0);
        assert!((one - (48.0 * 1.15 + 16.0)).abs() < 0.01);
        assert!(two > one * 1.5);
    }

    #[test]
    fn listed_words_count_in_their_other_forms() {
        for (token, term) in [
            ("hits", "hit"),
            ("hitting", "hit"),
            ("punched", "punch"),
            ("punching", "punch"),
            ("punches", "punch"),
            ("kicked", "kick"),
            ("kickin", "kick"),
            ("slapped", "slap"),
            ("beaten", "beat"),
            ("beating", "beat"),
            ("choked", "choke"),
            ("choking", "choke"),
            ("abused", "abuse"),
            ("abusive", "abuse"),
            ("abuser", "abuse"),
            ("stabbed", "stab"),
            ("strangled", "strangle"),
            ("whooping", "whoop"),
            ("fucker", "fuck"),
            ("bitches", "bitch"),
            ("drugs", "drug"),
        ] {
            assert!(is_form_of(token, term), "{token} is a form of {term}");
        }
        for (token, term) in [
            ("hitch", "hit"),
            ("butter", "butt"),
            ("cracked", "crack"),
            ("assault", "ass"),
            ("cocky", "cock"),
            ("shots", "shoot"),
        ] {
            assert!(!is_form_of(token, term), "{token} is not a form of {term}");
        }
    }

    #[test]
    fn other_forms_are_muted_and_starred_as_said() {
        // "punched" at 9:29 of a neglect case wasn't muted.
        let words = [
            word("He", 0.0, 200.0, "a"),
            word("punched", 250.0, 600.0, "a"),
            word("her", 650.0, 800.0, "a"),
            word("and", 850.0, 900.0, "a"),
            word("kept", 950.0, 1100.0, "a"),
            word("hitting", 1150.0, 1500.0, "a"),
            word("fucking", 1550.0, 1900.0, "a"),
            word("shooting", 1950.0, 2300.0, "a"),
        ];
        let found = suggestions(&words, true, 0.0, 10_000.0, &[]);
        let terms: Vec<(&str, bool)> = found.iter().map(|s| (s.term.as_str(), s.starred)).collect();
        assert_eq!(
            terms,
            [
                ("punched", true),
                ("hitting", true),
                ("fucking", true),
                ("shooting", true)
            ]
        );
        assert_eq!((found[0].start_ms, found[0].end_ms), (220.0, 625.0));
        let mine: Vec<&Suggestion> = found.iter().collect();
        assert_eq!(
            star("He punched her and kept hitting, fucking", &mine),
            "He p****** her and kept h******, f******"
        );
        // Outside a neglect case only the house words count.
        let found = suggestions(&words, false, 0.0, 10_000.0, &[]);
        assert!(found.iter().all(|s| s.term != "punched"));
    }

    #[test]
    fn every_text_on_screen_gets_house_words_starred() {
        assert_eq!(
            star_text("Charges:\nChild Abuse\nAggravated child abuse", false, &[]),
            "Charges:\nChild A****\nAggravated child a****"
        );
        assert_eq!(
            star_text("\"He choked me\"", false, &[]),
            "\"He c***** me\""
        );
        assert_eq!(
            star_text("Shit, he punched him", false, &[]),
            "S**t, he punched him"
        );
        assert_eq!(
            star_text("Shit, he punched him", true, &[]),
            "S**t, he p****** him"
        );
        // Every house word is starred as well as muted (since Nov 8); words are never removed.
        assert_eq!(
            star_text("Shots fired, he's dead", false, &[]),
            "S**** fired, he's d***"
        );
        let mut project = project_with(json!([
            { "id": "caption", "track": "v2", "start": 0, "duration": 30,
              "name": "Caption · Officer", "type": "text", "text": "Stop fucking moving",
              "word_times": [0.0, 5.0, 10.0] },
            { "id": "callout", "track": "v2", "start": 60, "duration": 30,
              "name": "Callout", "type": "text", "text": "Suspected of child abuse" },
            { "id": "later", "track": "v2", "start": 900, "duration": 30,
              "name": "Title", "type": "text", "text": "fuck" }
        ]));
        assert_eq!(star_on_screen(&mut project, 0, 300, false, &[], &[]), 2);
        let text_of = |id: &str| match &project.clip(id).unwrap().content {
            ClipContent::Text { text, .. } => text.clone(),
            _ => String::new(),
        };
        assert_eq!(text_of("caption"), "Stop f****** moving");
        assert_eq!(text_of("callout"), "Suspected of child a****");
        assert_eq!(text_of("later"), "fuck");
        // Starred already: nothing changes on a second run.
        assert_eq!(star_on_screen(&mut project, 0, 300, false, &[], &[]), 0);
    }

    #[test]
    fn mutes_house_words_and_stars_them() {
        let words = [
            word("What", 0.0, 200.0, "a"),
            word("the", 250.0, 400.0, "a"),
            word("Fuck,", 450.0, 700.0, "a"),
            word("he's", 750.0, 900.0, "a"),
            word("dead.", 950.0, 1200.0, "a"),
            word("Motherfucker", 1300.0, 1800.0, "a"),
            word("neglect", 1900.0, 2300.0, "a"),
            word("hit", 2400.0, 2600.0, "a"),
        ];
        let found = suggestions(&words, false, 0.0, 10_000.0, &[]);
        let terms: Vec<(&str, bool)> = found.iter().map(|s| (s.term.as_str(), s.starred)).collect();
        assert_eq!(
            terms,
            [
                ("fuck", true),
                ("dead", true),
                ("motherfucker", true),
                ("neglect", true)
            ]
        );
        // 30 ms before, 25 ms after.
        assert_eq!((found[0].start_ms, found[0].end_ms), (420.0, 725.0));
        let mine: Vec<&Suggestion> = found.iter().collect();
        assert_eq!(
            star("What the Fuck, he's dead.", &mine),
            "What the F***, he's d***."
        );
        assert_eq!(star("Motherfucker neglect", &mine), "Motherf***** n******");
        // "fuck" inside another word is left alone.
        assert_eq!(star("fuckers", &mine), "fuckers");
        // The neglect list adds "hit", starred.
        let found = suggestions(&words, true, 0.0, 10_000.0, &[]);
        let hit = found.iter().find(|s| s.term == "hit").map(|s| s.starred);
        assert_eq!(hit, Some(true));
        // "kill" is starred too, in a neglect case or not.
        let kill = [word("kill", 0.0, 300.0, "a")];
        assert!(suggestions(&kill, false, 0.0, 1000.0, &[])[0].starred);
        assert!(suggestions(&kill, true, 0.0, 1000.0, &[])[0].starred);
    }

    #[test]
    fn muted_words_at_a_clips_edge_are_never_dropped_or_retimed() {
        let said = |text: &str, start, end| crate::transcribe::Word::new(text, start, end);
        let heard = timed_words(
            &[
                said("well-rent", 0.9, 1.2),
                said("lot", 1.25, 1.55),
                said("next", 1.95, 2.2),
                said("after", 2.3, 2.5),
            ],
            1.0,
            2.0,
        );
        let heard: Vec<(&str, f64, f64)> = heard
            .iter()
            .map(|one| (one.text.as_str(), one.start_ms, one.end_ms))
            .collect();
        assert_eq!(
            heard,
            [
                ("well-rent", 900.0, 1200.0),
                ("lot", 1250.0, 1550.0),
                ("next", 1950.0, 2200.0)
            ]
        );
    }

    #[test]
    fn a_starred_phrase_keeps_every_word_in_place_and_a_spared_one_stays_written() {
        let found = |term: &str, display: &str| Suggestion {
            term: term.into(),
            starred: true,
            display: Some(display.into()),
            word: 1,
            at_ms: 0.0,
            start_ms: 0.0,
            end_ms: 1.0,
        };
        let phrase = found("well-rent lot", "w************");
        assert_eq!(
            star("the well-rent lot next door", &[&phrase]),
            "the w***-r*** l** next door"
        );
        // One occurrence kept unmuted (mute_house_words' keep) stays written out; the other is still starred.
        let twice = found("fucking", "f******");
        let spared =
            |nth| star_sparing("fucking stop, fucking now", &[&twice], &[("fucking", nth)]);
        assert_eq!(spared(0), "fucking stop, f****** now");
        assert_eq!(spared(1), "f****** stop, fucking now");
    }

    #[test]
    fn an_older_subtitle_run_never_saves_over_a_newer_one() {
        let first = begin_run("runs-p1");
        assert!(latest_run("runs-p1", first));
        // The agent gave up waiting and asked again: the first run's result is dropped.
        let second = begin_run("runs-p1");
        assert!(!latest_run("runs-p1", first) && latest_run("runs-p1", second));
        begin_run("runs-p2");
        assert!(latest_run("runs-p1", second));
    }

    #[test]
    fn a_word_timed_as_an_instant_reaches_back() {
        let words = [
            word("you", 1000.0, 1200.0, "a"),
            word("um", 1300.0, 1500.0, "b"),
            word("bitch", 2000.0, 2010.0, "a"),
        ];
        let found = suggestions(&words, false, 0.0, 10_000.0, &[]);
        // Back to the end of the speaker's word before, less the lead.
        assert_eq!((found[0].start_ms, found[0].end_ms), (1170.0, 2035.0));
        // No word of theirs in reach: 1.5 s back.
        let alone = [word("bitch", 2000.0, 2010.0, "a")];
        assert_eq!(
            suggestions(&alone, false, 0.0, 10_000.0, &[])[0].start_ms,
            470.0
        );
        // Clamped to the range.
        assert_eq!(
            suggestions(&alone, false, 1000.0, 2020.0, &[])[0].start_ms,
            1000.0
        );
        assert_eq!(
            suggestions(&alone, false, 1000.0, 2020.0, &[])[0].end_ms,
            2020.0
        );
    }

    #[test]
    fn tokens_like_repack() {
        assert_eq!(
            tokens("He's DEAD, rock'n'roll 42!"),
            ["he's", "dead", "rock'n", "roll", "42"]
        );
        assert_eq!(
            parse_term("shit = s**t"),
            ("shit".into(), Some("s**t".into()))
        );
        assert_eq!(parse_term("nigger"), ("nigger".into(), None));
    }

    fn project_with(clips: Value) -> Project {
        let mut project = Project::new("p".into(), "t".into(), Default::default());
        project.media = serde_json::from_value(json!([
            { "id": "m", "name": "bodycam", "path": "/tmp/bodycam.mp4", "kind": "video", "duration": 600.0, "has_audio": true }
        ]))
        .unwrap();
        project.tracks = serde_json::from_value(json!([
            { "id": "v1", "kind": "video" },
            { "id": "v2", "kind": "video", "subtitles": true },
            { "id": "a1", "kind": "audio" }
        ]))
        .unwrap();
        project.clips = serde_json::from_value(clips).unwrap();
        project
    }

    #[test]
    fn mutes_go_on_their_clip_in_source_seconds() {
        // Two cuts of one file: the second plays its source from 120 s.
        let mut project = project_with(json!([
            { "id": "a", "track": "a1", "start": 0, "duration": 300, "color": "blue",
              "type": "audio", "media": "m", "source_in": 10.0,
              "mutes": [{ "from": 11.0, "to": 11.5 }, { "from": 50.0, "to": 50.5 }] },
            { "id": "b", "track": "a1", "start": 300, "duration": 300, "color": "blue",
              "type": "audio", "media": "m", "source_in": 120.0,
              "mutes": [{ "from": 121.0, "to": 121.2 }] }
        ]));
        let mut mutes: ClipMutes = HashMap::new();
        // Clip a was looked at from 10 s to 20 s of its source.
        mutes.insert(
            "a".into(),
            (
                10.0,
                20.0,
                vec![Mute {
                    from: 12.0,
                    to: 12.4,
                }],
            ),
        );
        write_mutes(&mut project, &mutes);
        let of = |id: &str| match project.clip(id).map(|clip| &clip.content) {
            Some(ClipContent::Audio { mutes, .. }) => mutes.clone(),
            _ => Vec::new(),
        };
        // The old one inside the span replaced, the one after kept; b untouched.
        assert_eq!(
            of("a"),
            [
                Mute {
                    from: 12.0,
                    to: 12.4
                },
                Mute {
                    from: 50.0,
                    to: 50.5
                }
            ]
        );
        assert_eq!(
            of("b"),
            [Mute {
                from: 121.0,
                to: 121.2
            }]
        );
    }

    #[test]
    fn stars_subtitles_in_place_keeping_their_words() {
        let mut project = project_with(json!([
            { "id": "s1", "track": "v2", "start": 30, "duration": 60, "color": "cyan",
              "name": "Subtitle · Officer", "type": "text", "text": "What the fuck, man",
              "transform": { "x": 0, "y": -300, "scale": 1, "rotation": 0 },
              "word_times": [0, 5, 10, 20] },
            { "id": "s2", "track": "v2", "start": 300, "duration": 60, "color": "cyan",
              "name": "Subtitle · Officer", "type": "text", "text": "fuck off" },
            { "id": "t", "track": "v1", "start": 30, "duration": 60, "color": "cyan",
              "name": "Title", "type": "text", "text": "fuck" }
        ]));
        let words = [word("fuck,", 1500.0, 1800.0, "a")];
        let found: Vec<Found> = suggestions(&words, false, 0.0, 10_000.0, &[])
            .into_iter()
            .map(|suggestion| Found {
                clip: "a".into(),
                timeline_ms: (suggestion.at_ms, suggestion.end_ms),
                suggestion,
            })
            .collect();
        assert_eq!(star_subtitles(&mut project, &found, 0, 900, 30.0), 1);
        let text = |id: &str| match project.clip(id).map(|clip| &clip.content) {
            Some(ClipContent::Text {
                text,
                transform,
                word_times,
                ..
            }) => (text.clone(), transform.y, word_times.len()),
            _ => (String::new(), 0.0, 0),
        };
        // Starred where it's said, kept where it was put, one word per time.
        assert_eq!(text("s1"), ("What the f***, man".into(), -300.0, 4));
        // Not up while it's said, or not a subtitle: left alone.
        assert_eq!(text("s2").0, "fuck off");
        assert_eq!(text("t").0, "fuck");
    }
}
