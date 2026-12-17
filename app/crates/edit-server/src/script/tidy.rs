//! The mechanical clean-up of a cut (script/tidy.ts): breathing room at clip edges, the clip-edge review and its safe
//! fixes (a clip that runs past its thought, stops mid-sentence or starts on a filler), Courtroom's relaxed joins, and
//! silence tightening read from word timings and the sound itself (the footage's 20 ms peaks, kept beside the script as
//! `peaks.bin`). A clip's notes stay on the words they're about as it's split, joined or its edges move. Offsets into
//! what a clip says are UTF-16 units, as the page counts them.

use std::collections::HashSet;
use std::path::Path;

use serde_json::{json, Map, Value};

use super::store;

/// A word of the transcript: as heard (`text`) and as the script prints it (`said`, its correction when it has one).
#[derive(Clone, Debug)]
pub struct Word {
    pub id: String,
    pub text: String,
    pub said: String,
    pub start: f64,
    pub end: f64,
    pub speaker: Option<String>,
}

impl Word {
    fn mid(&self) -> f64 {
        ((self.start + self.end) / 2.0).floor()
    }
}

/// One timeline item: its range, whether it's a cut-in, and everything else it carries as the script keeps it.
#[derive(Clone, Debug)]
pub struct Clip {
    pub start: f64,
    pub end: f64,
    pub cut_in: bool,
    pub body: Map<String, Value>,
}

impl Clip {
    pub fn of(value: &Value) -> Self {
        Self {
            start: num(value, "startMs"),
            end: num(value, "endMs"),
            cut_in: store::is_cut_in(value),
            body: value.as_object().cloned().unwrap_or_default(),
        }
    }

    /// A new footage clip of this range.
    pub fn footage(start: f64, end: f64) -> Self {
        let mut body = Map::new();
        body.insert("id".to_owned(), json!(new_id()));
        Self {
            start,
            end,
            cut_in: false,
            body,
        }
    }

    pub fn value(&self) -> Value {
        let mut body = self.body.clone();
        body.insert("startMs".to_owned(), whole(self.start));
        body.insert("endMs".to_owned(), whole(self.end));
        Value::Object(body)
    }

    pub fn id(&self) -> &str {
        self.body
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    pub fn length(&self) -> f64 {
        self.end - self.start
    }

    fn notes(&self) -> Vec<Value> {
        self.body
            .get("notes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    /// The same clip over another range, under a new id and without its notes (a second piece is a new timestamp).
    fn piece(&self, start: f64, end: f64) -> Self {
        let mut next = self.clone();
        next.start = start;
        next.end = end;
        next.body.insert("id".to_owned(), json!(new_id()));
        next.body.insert("notes".to_owned(), json!([]));
        next
    }
}

fn new_id() -> String {
    crate::transcribe::uuid()
}

pub(crate) fn num(value: &Value, field: &str) -> f64 {
    value.get(field).and_then(Value::as_f64).unwrap_or(0.0)
}

/// A time as the script keeps it: whole milliseconds written whole.
#[allow(clippy::cast_possible_truncation)]
pub fn whole(ms: f64) -> Value {
    if ms.fract() == 0.0 && ms.abs() < 9e15 {
        json!(ms as i64)
    } else {
        json!(ms)
    }
}

/// The script's words, each with its correction.
pub fn words_of(script: &Value) -> Vec<Word> {
    let corrections = script.get("corrections");
    store::words(script)
        .iter()
        .map(|word| {
            let id = store::text(word, "id");
            let text = store::text(word, "text");
            Word {
                id: id.to_owned(),
                text: text.to_owned(),
                said: corrections
                    .and_then(|all| all.get(id))
                    .and_then(Value::as_str)
                    .unwrap_or(text)
                    .to_owned(),
                start: num(word, "startMs"),
                end: num(word, "endMs"),
                speaker: word
                    .get("speaker")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            }
        })
        .collect()
}

pub fn clips_of(clips: &[Value]) -> Vec<Clip> {
    clips.iter().map(Clip::of).collect()
}

pub fn values_of(clips: &[Clip]) -> Vec<Value> {
    clips.iter().map(Clip::value).collect()
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

// ── Notes follow their words ──

/// Each word a stretch of footage says (its index), with where it starts in that text.
fn spans_of(words: &[Word], start: f64, end: f64) -> Vec<(usize, usize)> {
    let mut at = 0;
    words
        .iter()
        .enumerate()
        .filter(|(_, word)| word.start < end && word.end > start)
        .map(|(index, word)| {
            let span = (index, at);
            at += units(&word.said) + 1;
            span
        })
        .collect()
}

/// A note's anchor as it stands in what its clip says now: its offsets where they still hold its words, else the
/// occurrence of its words nearest them (any case); None when unanchored or gone.
fn located(anchor: Option<&Value>, text: &[u16]) -> Option<(usize, usize, String)> {
    let anchor = anchor?;
    let quote = store::text(anchor, "quote");
    if quote.is_empty() {
        return None;
    }
    let needle: Vec<u16> = quote.encode_utf16().collect();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let start = num(anchor, "start").max(0.0) as usize;
    let found = |hay: &[u16], needle: &[u16]| -> Option<usize> {
        if needle.is_empty() || hay.len() < needle.len() {
            return None;
        }
        hay.windows(needle.len())
            .enumerate()
            .filter(|(_, window)| *window == needle)
            .map(|(at, _)| at)
            .min_by_key(|at| at.abs_diff(start))
    };
    let at = found(text, &needle).or_else(|| {
        let hay: Vec<u16> = String::from_utf16_lossy(text)
            .to_lowercase()
            .encode_utf16()
            .collect();
        let needle: Vec<u16> = quote.to_lowercase().encode_utf16().collect();
        found(&hay, &needle)
    })?;
    let end = (at + needle.len()).min(text.len());
    Some((at, end, String::from_utf16_lossy(text.get(at..end)?)))
}

/// Exact hearing can insert words before a producer's note. Move both
/// endpoints by word ID, using the corrected text and the UI's UTF-16 offsets.
/// Keep a detached note on the clip instead of guessing between repeated quotes.
pub(super) fn retime_notes(source: &Clip, clip: &mut Clip, old: &[Word], new: &[Word]) {
    let Some(notes) = clip.body.get_mut("notes").and_then(Value::as_array_mut) else {
        return;
    };
    if notes.is_empty() {
        return;
    }
    let from = spans_of(old, source.start, source.end);
    let to = spans_of(new, clip.start, clip.end);
    let text = |spans: &[(usize, usize)], words: &[Word]| {
        spans
            .iter()
            .filter_map(|(i, _)| words.get(*i))
            .map(|w| w.said.as_str())
            .collect::<Vec<_>>()
            .join(" ")
            .encode_utf16()
            .collect::<Vec<_>>()
    };
    let before = text(&from, old);
    let after = text(&to, new);
    let offset = |at: usize, end: bool| {
        let &(i, base) = from.iter().rev().find(|(_, pos)| *pos <= at)?;
        let word = old.get(i)?;
        let &(j, now) = to
            .iter()
            .find(|(j, _)| new.get(*j).is_some_and(|w| w.id == word.id))?;
        let replacement = new.get(j)?;
        let local = at - base;
        if local == 0 {
            Some(now)
        } else if end && local == units(&word.said) {
            Some(now + units(&replacement.said))
        } else if word.said == replacement.said {
            Some(now + local)
        } else {
            None
        }
    };
    for note in notes {
        let Some(anchor) = note.get("anchor") else {
            continue;
        };
        let moved = (|| {
            let quote = store::text(anchor, "quote")
                .encode_utf16()
                .collect::<Vec<_>>();
            if quote.is_empty() {
                return None;
            }
            let at = usize::try_from(anchor.get("start")?.as_u64()?).ok()?;
            let at = if before.get(at..at.checked_add(quote.len())?) == Some(&quote[..]) {
                at
            } else {
                let mut hits = before
                    .windows(quote.len())
                    .enumerate()
                    .filter(|(_, w)| *w == quote);
                let (first, _) = hits.next()?;
                if hits.next().is_some() {
                    return None;
                }
                first
            };
            let start = offset(at, false)?;
            let end = offset(at + quote.len(), true)?;
            let quote = String::from_utf16(after.get(start..end)?).ok()?;
            if quote.is_empty() || quote.chars().count() > 6000 || end > 200_000 {
                return None;
            }
            Some(json!({"start":start,"end":end,"quote":quote}))
        })();
        let fields = store::object(note);
        if let Some(anchor) = moved {
            fields.insert("anchor".into(), anchor);
        } else {
            fields.remove("anchor");
        }
    }
}

/// A split clip's notes, each with the piece that says the word its anchor starts on, its offsets moved into that
/// piece's text. An unanchored note, or one whose first word was cut, stays on the first piece.
#[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]
pub fn share_notes(source: &Clip, mut pieces: Vec<Clip>, words: &[Word]) -> Vec<Clip> {
    let notes = source.notes();
    if pieces.is_empty() || notes.is_empty() {
        return pieces;
    }
    let mut kept: Vec<Vec<Value>> = pieces.iter().map(|_| Vec::new()).collect();
    let from = spans_of(words, source.start, source.end);
    let text: Vec<u16> = from
        .iter()
        .filter_map(|(index, _)| words.get(*index))
        .map(|word| word.said.as_str())
        .collect::<Vec<_>>()
        .join(" ")
        .encode_utf16()
        .collect();
    for note in notes {
        let placed = located(note.get("anchor"), &text).and_then(|(start, end, quote)| {
            let (index, at) = from.iter().rev().find(|(_, at)| *at <= start)?;
            let word = words.get(*index)?;
            let piece = pieces
                .iter()
                .position(|one| word.start < one.end && word.end > one.start)?;
            let held = pieces.get(piece)?;
            let (_, to) = spans_of(words, held.start, held.end)
                .into_iter()
                .find(|(one, _)| one == index)?;
            let shift = to as i64 - *at as i64;
            let mut anchor = note.get("anchor").cloned().unwrap_or(json!({}));
            let fields = store::object(&mut anchor);
            fields.insert("start".to_owned(), json!(start as i64 + shift));
            fields.insert("end".to_owned(), json!(end as i64 + shift));
            fields.insert("quote".to_owned(), json!(quote));
            let mut moved = note.clone();
            store::object(&mut moved).insert("anchor".to_owned(), anchor);
            Some((piece, moved))
        });
        let (piece, note) = placed.unwrap_or((0, note));
        if let Some(list) = kept.get_mut(piece) {
            list.push(note);
        }
    }
    for (piece, notes) in pieces.iter_mut().zip(kept) {
        piece.body.insert("notes".to_owned(), json!(notes));
    }
    pieces
}

/// A clip joined onto the one before it brings its notes, on the same words.
fn join_notes(last: &mut Clip, clip: &Clip, words: &[Word]) {
    let notes = clip.notes();
    if notes.is_empty() {
        return;
    }
    let first = words
        .iter()
        .position(|word| word.start < clip.end && word.end > clip.start);
    let shift = first
        .and_then(|first| {
            spans_of(words, last.start, last.end)
                .into_iter()
                .find(|(index, _)| *index == first)
        })
        .map_or(0, |(_, at)| at);
    let mut all = last.notes();
    all.extend(notes.into_iter().map(|mut note| {
        if let Some(anchor) = note.get_mut("anchor").filter(|one| one.is_object()) {
            #[allow(clippy::cast_precision_loss)]
            let (start, end) = (
                num(anchor, "start") + shift as f64,
                num(anchor, "end") + shift as f64,
            );
            let fields = store::object(anchor);
            fields.insert("start".to_owned(), whole(start));
            fields.insert("end".to_owned(), whole(end));
        }
        note
    }));
    last.body.insert("notes".to_owned(), json!(all));
}

// ── Breathing room ──

/// Breathing room kept before a clip's first word and after its last.
pub const LEAD_MS: f64 = 150.0;
pub const TAIL_MS: f64 = 400.0;
/// Breathing room never comes closer than this to a neighbouring word.
const CLEAR_MS: f64 = 60.0;
/// Peaks are sampled every 20 ms of source audio.
pub const PEAK_MS: f64 = 20.0;
/// The beat a tightened pause keeps, and the hesitation before an answer.
pub const PAUSE_BEAT_MS: f64 = 1_000.0;
pub const ANSWER_BEAT_MS: f64 = 2_000.0;
/// Courtroom, later on: pauses shorter than this stay, and a block's clips less than the second apart play as one.
pub const RELAXED_PAUSE_MS: f64 = 5_000.0;
const RELAXED_JOIN_MS: f64 = 10_000.0;
/// A FOIA video never runs shorter than this.
pub const FOIA_FLOOR_MS: f64 = 600_000.0;

/// A word-anchored range with breathing room: up to `lead` before the first word and `tail` after the last, short of
/// the words either side.
pub fn breathe_with(
    words: &[Word],
    start: f64,
    end: f64,
    duration: f64,
    lead: f64,
    tail: f64,
) -> (f64, f64) {
    let next = words
        .iter()
        .position(|word| word.start >= end)
        .unwrap_or(words.len());
    let floor = words
        .iter()
        .take(next)
        .rev()
        .find(|word| word.end <= start)
        .map_or(0.0, |word| word.end + CLEAR_MS);
    let ceiling = words
        .get(next)
        .map_or(duration.max(end), |word| (word.start - CLEAR_MS).max(0.0));
    (
        start.min((start - lead).max(0.0).max(floor)),
        end.max((end + tail).min(ceiling)),
    )
}

pub fn breathe(words: &[Word], start: f64, end: f64, duration: f64) -> (f64, f64) {
    breathe_with(words, start, end, duration, LEAD_MS, TAIL_MS)
}

// ── Clip edges ──

/// A word that ends a sentence.
pub fn finished(text: &str) -> bool {
    text.trim_end_matches(['"', '”', '’', '\'', ')', ']'])
        .ends_with(['.', '?', '!', '…'])
}

/// "um", "ummm", "uh", "uhm", "hmm", "mm", "mhm" and their kin.
fn noise(word: &str, mm: bool, mhm: bool) -> bool {
    let run = |first: &str, of: char, least: usize| {
        word.strip_prefix(first)
            .is_some_and(|rest| rest.len() >= least && rest.chars().all(|char| char == of))
    };
    run("u", 'm', 1)
        || run("u", 'h', 1)
        || word == "uhm"
        || run("h", 'm', 1)
        || (mm && run("", 'm', 2))
        || (mhm && word == "mhm")
}

/// A word bare of the punctuation after it, lowercased.
fn core(text: &str) -> String {
    text.trim_end_matches([',', '.', '!', '?', '…'])
        .to_lowercase()
}

/// Words that trail a finished thought, or lead into the next one.
fn trailing(text: &str) -> bool {
    let word = core(text);
    noise(&word, true, true)
        || [
            "yeah", "yes", "yep", "okay", "ok", "right", "so", "and", "but", "well", "like",
            "alright", "anyway", "or", "now",
        ]
        .contains(&word.as_str())
}

/// Hesitations that leave a line hanging wherever they fall.
fn hanging(text: &str) -> bool {
    let word = core(text);
    noise(&word, false, false)
        || ["so", "and", "but", "well", "like", "or", "now"].contains(&word.as_str())
}

pub fn hesitant(text: &str) -> bool {
    let word = core(text);
    noise(&word, true, false)
        || [
            "so", "and", "but", "well", "like", "okay", "ok", "yeah", "or", "now",
        ]
        .contains(&word.as_str())
}

/// Where a clip edge would move to: the word, and how many words that cuts or (`adds`) brings in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fix {
    pub word: usize,
    pub dropped: usize,
    pub adds: bool,
}

/// A clip edge that probably doesn't land where the thought does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub id: String,
    pub end: bool,
    pub issue: String,
    pub fix: Option<Fix>,
}

/// The clip-edge review: trailing past a finished thought into fillers ("no. Yeah, so"), stopping mid-sentence, ending
/// on the other speaker's brief reaction, starting on a filler, or starting mid-sentence.
#[allow(clippy::too_many_lines)]
pub fn boundary_issues(clips: &[Clip], words: &[Word]) -> Vec<Issue> {
    let text = |at: usize| words.get(at).map_or("", |word| word.said.as_str());
    let speaker = |at: usize| words.get(at).and_then(|word| word.speaker.as_deref());
    let gap = |before: usize, after: usize| match (words.get(before), words.get(after)) {
        (Some(before), Some(after)) => (after.start - before.end).max(0.0),
        _ => f64::MAX,
    };
    let span = |from: usize, to: usize| {
        (from..to.min(words.len()).max(from))
            .map(text)
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut issues = Vec::new();
    for clip in clips.iter().filter(|clip| !clip.cut_in) {
        let inside: Vec<usize> = words
            .iter()
            .enumerate()
            .skip_while(|(_, word)| word.mid() < clip.start)
            .take_while(|(_, word)| word.start < clip.end)
            .filter(|(_, word)| word.mid() >= clip.start && word.mid() < clip.end)
            .map(|(at, _)| at)
            .collect();
        let (Some(&a), Some(&b)) = (inside.first(), inside.last()) else {
            continue;
        };
        let last_finished = |from: usize| {
            (a.max(from.saturating_sub(12))..=from)
                .rev()
                .find(|at| finished(text(*at)))
        };
        let cut = |word: Option<usize>, dropped: usize| {
            word.filter(|word| *word >= a).map(|word| Fix {
                word,
                dropped,
                adds: false,
            })
        };
        let mut issue = |end: bool, issue: String, fix: Option<Fix>| {
            issues.push(Issue {
                id: clip.id().to_owned(),
                end,
                issue,
                fix,
            });
        };
        // End: trailing fillers after a finished thought, or fillers left hanging.
        let mut k = 0;
        while k < 4 && b >= a + k && trailing(text(b - k)) {
            k += 1;
        }
        let who = speaker(b);
        let reply = who.is_some()
            && b > a
            && who != speaker(b - 1)
            && !text(b - 1)
                .trim_end_matches(['"', '”', '’', '\'', ')'])
                .ends_with('?')
            && inside
                .iter()
                .filter(|at| speaker(**at) == who && **at + 4 > b)
                .count()
                <= 3;
        if k > 0 && b >= a + k && finished(text(b - k)) {
            issue(
                true,
                format!(
                    "runs on past the end of the thought into \"{}\"",
                    span(b - k + 1, b + 1)
                ),
                cut(Some(b - k), k),
            );
        } else if hanging(text(b)) {
            let mut n = 1;
            while n < 4 && b >= a + n && hanging(text(b - n)) {
                n += 1;
            }
            let at = (b >= a + n).then(|| last_finished(b - n)).flatten();
            issue(
                true,
                format!("ends on a filler, \"{}\"", span(b - n + 1, b + 1)),
                at.and_then(|at| cut(Some(at), b - at)),
            );
        } else if reply {
            let mut r = b;
            while r > a && speaker(r - 1) == who {
                r -= 1;
            }
            issue(
                true,
                "ends on the other speaker's brief reaction".to_owned(),
                cut(r.checked_sub(1), b + 1 - r),
            );
        } else if !finished(text(b)) && gap(b, b + 1) < 600.0 {
            // Finishing the sentence beats cutting it back, when it ends within a few words.
            let near = |at: usize| at < words.len() && at - b <= 8 && speaker(at) == who;
            let mut ahead = b + 1;
            while near(ahead) && !finished(text(ahead)) {
                ahead += 1;
            }
            let fix = if near(ahead) {
                Some(Fix {
                    word: ahead,
                    dropped: ahead - b,
                    adds: true,
                })
            } else {
                last_finished(b).and_then(|back| cut(Some(back), b - back))
            };
            issue(true, "stops mid-sentence".to_owned(), fix);
        }
        // Start: mid-sentence, straight on from the same speaker's unfinished words.
        if a > 0
            && !finished(text(a - 1))
            && speaker(a - 1) == speaker(a)
            && gap(a - 1, a) < 1_500.0
        {
            let mut from = a - 1;
            while from > a.saturating_sub(15) && !finished(text(from - 1)) {
                from -= 1;
            }
            let found = from > 0 && finished(text(from - 1));
            // The sentence's first real word: fillers dropped from its front leave a clean start.
            let mut opens = from;
            while opens < a && hesitant(text(opens)) {
                opens += 1;
            }
            if found && opens >= a {
                continue;
            }
            issue(
                false,
                format!(
                    "starts mid-sentence, cutting off \"{}\"",
                    span(opens.max(a.saturating_sub(8)), a)
                ),
                found.then_some(Fix {
                    word: opens,
                    dropped: a - opens,
                    adds: true,
                }),
            );
            continue;
        }
        // Start: a filler or connector opening the clip.
        let mut h = 0;
        while h < 4 && a + h <= b && hesitant(text(a + h)) {
            h += 1;
        }
        if h > 0 && a + h <= b {
            issue(
                false,
                format!("starts on a filler, \"{}\"", span(a, a + h)),
                Some(Fix {
                    word: a + h,
                    dropped: h,
                    adds: false,
                }),
            );
        }
    }
    issues
}

/// Every safe edge fix (at most 4 words cut, or 8 brought in to finish a thought) and breathing room around every
/// clip's words. The clips, and how many edges it fixed.
pub fn polish(clips: &[Clip], words: &[Word], duration: f64) -> (Vec<Clip>, usize) {
    let fixes: Vec<(String, bool, Fix)> = boundary_issues(clips, words)
        .into_iter()
        .filter_map(|issue| issue.fix.map(|fix| (issue.id, issue.end, fix)))
        .filter(|(_, _, fix)| fix.dropped <= if fix.adds { 8 } else { 4 })
        .collect();
    let polished = clips
        .iter()
        .map(|clip| {
            if clip.cut_in {
                return clip.clone();
            }
            let (mut start, mut end) = (clip.start, clip.end);
            for (_, at_end, fix) in fixes.iter().filter(|(id, _, _)| id == clip.id()) {
                let Some(word) = words.get(fix.word) else {
                    continue;
                };
                if *at_end {
                    end = word.end;
                } else {
                    start = word.start;
                }
            }
            // Fixes at both ends of a short clip can cross: then it keeps its edges.
            if end < start + 200.0 {
                (start, end) = (clip.start, clip.end);
            }
            let mut next = clip.clone();
            let first = words.iter().find(|word| word.mid() >= start);
            let last = words.iter().rev().find(|word| word.mid() < end);
            (next.start, next.end) = match (first, last) {
                (Some(first), Some(last)) if last.end > first.start => {
                    let room = breathe(words, first.start, last.end, duration);
                    // As far as an edge may go without touching a neighbouring word.
                    let reach = breathe_with(
                        words,
                        first.start,
                        last.end,
                        duration,
                        f64::INFINITY,
                        f64::INFINITY,
                    );
                    // An edge cutting into a neighbour comes back to the breathing room; otherwise it keeps
                    // whichever gives the words more room.
                    (
                        if start < reach.0 {
                            room.0
                        } else {
                            start.min(room.0)
                        },
                        if end > reach.1 {
                            room.1
                        } else {
                            end.max(room.1)
                        },
                    )
                }
                _ => (start, end),
            };
            if (next.start - clip.start).abs() < f64::EPSILON {
                return next;
            }
            share_notes(clip, vec![next.clone()], words)
                .pop()
                .unwrap_or(next)
        })
        .collect();
    (polished, fixes.len())
}

/// Which recording a moment is in; 0 for one recording.
pub fn part_at(parts: &[Value], ms: f64) -> usize {
    parts
        .iter()
        .position(|part| ms < num(part, "startMs") + num(part, "durationMs"))
        .unwrap_or(parts.len().saturating_sub(1))
}

/// Where a moment of footage first plays in the cut, on the edited clock.
fn source_position(clips: &[Clip], source: f64) -> Option<f64> {
    let mut cursor = 0.0;
    for clip in clips {
        if !clip.cut_in && source >= clip.start && source < clip.end {
            return Some(cursor + source - clip.start);
        }
        cursor += clip.length();
    }
    None
}

/// Where Courtroom's relaxed pacing begins: a compilation's second transition, a single case's halfway point.
fn relaxed_from(clips: &[Clip], compilation: bool) -> f64 {
    if compilation {
        let (mut at, mut transitions, mut footage) = (0.0, 0, false);
        for clip in clips {
            if clip.cut_in {
                if !footage {
                    transitions += 1;
                    if transitions == 2 {
                        return at;
                    }
                }
                footage = false;
            } else {
                footage = true;
            }
            at += clip.length();
        }
    }
    (clips.iter().map(Clip::length).sum::<f64>() / 2.0).floor()
}

/// Where the pacing is relaxed, two clips of a block from one recording less than 10 s apart play as one range; never
/// across a narrator.
pub fn join_late(
    clips: &[Clip],
    words: &[Word],
    speakers: Option<&Value>,
    parts: &[Value],
    compilation: bool,
) -> Vec<Clip> {
    let from = relaxed_from(clips, compilation);
    let narrators: HashSet<&str> = speakers
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, name)| {
            name.as_str()
                .is_some_and(|name| name.to_lowercase().starts_with("narrator"))
        })
        .map(|(speaker, _)| speaker.as_str())
        .collect();
    let narrated = |a: f64, b: f64| {
        words.iter().any(|word| {
            word.start < b
                && word.end > a
                && word
                    .speaker
                    .as_deref()
                    .is_some_and(|speaker| narrators.contains(speaker))
        })
    };
    let mut joined: Vec<Clip> = Vec::new();
    for clip in clips {
        if let Some(last) = joined.last_mut() {
            if !last.cut_in
                && !clip.cut_in
                && clip.start > last.end
                && clip.start - last.end < RELAXED_JOIN_MS
                && part_at(parts, last.start) == part_at(parts, clip.start)
                && source_position(clips, last.start).unwrap_or(0.0) >= from
                && !narrated(last.end, clip.start)
            {
                last.end = clip.end;
                join_notes(last, clip, words);
                continue;
            }
        }
        joined.push(clip.clone());
    }
    joined
}

// ── Quiet ──

/// A stretch with no speech: where a cut would take it from, how long the wait was, and how much of it is as loud as
/// speech (0 to 1).
#[derive(Clone, Copy, Debug)]
pub struct Silence {
    pub start: f64,
    pub end: f64,
    pub gap: f64,
    pub sound: f64,
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn peak_at(ms: f64) -> usize {
    (ms / PEAK_MS).floor().max(0.0) as usize
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn peak_after(ms: f64) -> usize {
    (ms / PEAK_MS).ceil().max(0.0) as usize
}

/// Every gap of `least` ms or more between words, less the beat it keeps (the longer `answer_keep` after a question),
/// rated by how much of what a cut removes is as loud as the recording's typical speech.
#[allow(clippy::cast_precision_loss)]
pub fn silences(
    words: &[Word],
    peaks: &[f32],
    duration: f64,
    least: f64,
    keep: f64,
    answer_keep: f64,
) -> Vec<Silence> {
    let mut speech: Vec<f32> = Vec::new();
    for word in words {
        let end = peak_after(word.end).min(peaks.len());
        speech.extend(peaks.get(peak_at(word.start).min(end)..end).unwrap_or(&[]));
    }
    speech.sort_by(f32::total_cmp);
    let typical = speech.get(speech.len() / 2).copied().unwrap_or(0.0);
    let mut found = Vec::new();
    let mut add = |from: f64, to: f64, previous: Option<&Word>| {
        let gap = (to - from).max(0.0);
        if gap < least {
            return;
        }
        let question = previous.is_some_and(|word| {
            word.text
                .trim_end_matches(['"', '”', '’', '\''])
                .ends_with('?')
        });
        let keep = if question && gap < 60_000.0 {
            answer_keep
        } else {
            keep
        };
        let half = (keep / 2.0).floor();
        let start = if from > 0.0 { from + half } else { 0.0 };
        let end = if to < duration {
            (to - half).max(0.0)
        } else {
            duration
        };
        if end < start + 100.0 {
            return;
        }
        let a = peak_at(start).min(peaks.len());
        let b = peak_after(end).min(peaks.len()).max(a);
        let heard = peaks.get(a..b).unwrap_or(&[]);
        let loud = if typical > 0.0 {
            heard.iter().filter(|peak| **peak >= typical).count()
        } else {
            0
        };
        found.push(Silence {
            start,
            end,
            gap,
            sound: if heard.is_empty() {
                0.0
            } else {
                loud as f64 / heard.len() as f64
            },
        });
    };
    let mut spoken = 0.0_f64;
    let mut previous: Option<&Word> = None;
    for word in words {
        add(spoken, word.start, previous);
        if word.end >= spoken {
            previous = Some(word);
        }
        spoken = spoken.max(word.end);
    }
    add(spoken, duration, previous);
    found
}

/// Stretches of over a second inside a range far quieter than its own speech, read from the sound alone; each keeps
/// 150 ms at both ends.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub fn quiet_runs(peaks: &[f32], start: f64, end: f64) -> Vec<(f64, f64)> {
    const LEAST_MS: f64 = 1_000.0;
    const KEEP_MS: f64 = 150.0;
    let from = peak_after(start);
    let to = peak_at(end).min(peaks.len());
    let Some(levels) = peaks
        .get(from..to)
        .filter(|levels| levels.len() as f64 * PEAK_MS >= LEAST_MS)
    else {
        return Vec::new();
    };
    let mut sorted = levels.to_vec();
    sorted.sort_by(f32::total_cmp);
    let quiet = sorted
        .get((sorted.len() as f64 * 0.9).floor() as usize)
        .copied()
        .unwrap_or(0.0)
        * 0.2;
    let mut runs = Vec::new();
    let mut run: Option<usize> = None;
    for at in 0..=levels.len() {
        let still = levels.get(at).is_some_and(|level| *level <= quiet);
        match run {
            None if still => run = Some(at),
            Some(began) if !still => {
                if (at - began) as f64 * PEAK_MS >= LEAST_MS {
                    runs.push((
                        (from + began) as f64 * PEAK_MS + KEEP_MS,
                        (from + at) as f64 * PEAK_MS - KEEP_MS,
                    ));
                }
                run = None;
            }
            _ => {}
        }
    }
    runs
}

/// Removes a source interval from every footage clip, keeping what sits outside it.
pub fn remove_range(clips: &[Clip], start: f64, end: f64, words: &[Word]) -> Vec<Clip> {
    if end <= start {
        return clips.to_vec();
    }
    clips
        .iter()
        .flat_map(|clip| {
            if clip.cut_in || clip.end <= start || clip.start >= end {
                return vec![clip.clone()];
            }
            let mut pieces = Vec::new();
            if clip.start < start {
                let mut first = clip.clone();
                first.end = start;
                pieces.push(first);
            }
            if clip.end > end {
                if pieces.is_empty() {
                    let mut rest = clip.clone();
                    rest.start = end;
                    pieces.push(rest);
                } else {
                    pieces.push(clip.piece(end, clip.end));
                }
            }
            share_notes(clip, pieces, words)
        })
        .collect()
}

/// The longest spill of a clip into the next recording that is left out.
const SPILL_MS: f64 = 1_000.0;

/// Splits a footage clip running across two recordings, so each clip is cut from one. A piece under 100 ms is left out,
/// and so is a spill under a second beside a longer piece.
pub fn fit_to_parts(clips: &[Clip], parts: &[Value], words: &[Word]) -> Vec<Clip> {
    if parts.len() < 2 {
        return clips.to_vec();
    }
    clips
        .iter()
        .flat_map(|clip| {
            if clip.cut_in {
                return vec![clip.clone()];
            }
            let spans: Vec<(f64, f64)> = parts
                .iter()
                .map(|part| {
                    let from = num(part, "startMs");
                    (
                        clip.start.max(from),
                        clip.end.min(from + num(part, "durationMs")),
                    )
                })
                .filter(|(start, end)| *end >= start + 100.0)
                .collect();
            let longest = spans
                .iter()
                .map(|(start, end)| end - start)
                .fold(0.0, f64::max);
            let mut pieces: Vec<Clip> = Vec::new();
            for (start, end) in spans {
                if end - start < SPILL_MS && end - start < longest {
                    continue;
                }
                if pieces.is_empty() {
                    let mut first = clip.clone();
                    (first.start, first.end) = (start, end);
                    pieces.push(first);
                } else {
                    pieces.push(clip.piece(start, end));
                }
            }
            let same = matches!(pieces.as_slice(), [only] if (only.start - clip.start).abs() < f64::EPSILON && (only.end - clip.end).abs() < f64::EPSILON);
            if same {
                pieces
            } else {
                share_notes(clip, pieces, words)
            }
        })
        .collect()
}

/// The shortest beat, from `beat` up, whose tightened cut still runs the floor; None when even an untightened cut
/// falls short.
pub fn beat_for_floor(
    runtime_at: impl Fn(f64) -> f64,
    beat: f64,
    floor: f64,
    untightened: f64,
) -> Option<f64> {
    if runtime_at(beat) >= floor {
        return Some(beat);
    }
    if runtime_at(untightened) < floor {
        return None;
    }
    let (mut low, mut high) = (beat, untightened);
    while high - low > 100.0 {
        let middle = ((low + high) / 2.0).floor();
        if runtime_at(middle) >= floor {
            high = middle;
        } else {
            low = middle;
        }
    }
    Some(high)
}

/// How a cut was tightened: the clips, and how many quiet pauses and stalls inside intro clips it cut.
pub struct Tightened {
    pub clips: Vec<Clip>,
    pub pauses: usize,
    pub stalls: usize,
}

/// What tightening needs to know of the script.
pub struct Footage<'a> {
    pub words: &'a [Word],
    pub peaks: &'a [f32],
    pub parts: &'a [Value],
    pub duration: f64,
    pub compilation: bool,
    /// Courtroom: the second half (or second case on) is let breathe.
    pub relaxed: bool,
}

/// Silence tightening at one beat: quiet gaps in the kept footage cut to the beat (two before an answer), relaxed
/// Courtroom pauses under 5 s kept, gaps with sound under them kept, then pauses over a second inside intro clips cut
/// from the sound. `intro` says which footage blocks are intro.
pub fn tighten(
    footage: &Footage,
    clips: &[Clip],
    beat: f64,
    intro: impl Fn(usize) -> bool,
) -> Tightened {
    let words = footage.words;
    let relaxed_at = relaxed_from(clips, footage.compilation);
    let quiet: Vec<Silence> = silences(
        words,
        footage.peaks,
        footage.duration,
        2_000.0,
        beat,
        ANSWER_BEAT_MS.max(beat),
    )
    .into_iter()
    .filter(|gap| {
        gap.sound < 0.1
            && clips
                .iter()
                .any(|clip| !clip.cut_in && gap.start < clip.end && gap.end > clip.start)
            && !(footage.relaxed
                && gap.gap < RELAXED_PAUSE_MS
                && source_position(clips, gap.start).unwrap_or(-1.0) >= relaxed_at)
    })
    .collect();
    let mut cut = fit_to_parts(clips, footage.parts, words);
    for gap in &quiet {
        cut = remove_range(&cut, gap.start, gap.end, words);
    }
    // Intro clips are quick proof: a pause over a second inside one stalls the opening, so it's read from the sound.
    let (mut block, mut stalls) = (0, 0);
    let mut out: Vec<Clip> = Vec::new();
    for clip in cut {
        if clip.cut_in {
            block += 1;
            out.push(clip);
            continue;
        }
        let runs = if intro(block) {
            quiet_runs(footage.peaks, clip.start, clip.end)
        } else {
            Vec::new()
        };
        if runs.is_empty() {
            out.push(clip);
            continue;
        }
        let mut from = clip.start;
        let mut spans = Vec::new();
        for (start, end) in runs {
            spans.push((from, start));
            from = end;
            stalls += 1;
        }
        spans.push((from, clip.end));
        let mut pieces: Vec<Clip> = spans
            .into_iter()
            .filter(|(start, end)| *end >= start + 100.0)
            .map(|(start, end)| clip.piece(start, end))
            .collect();
        // The timestamp keeps its id on its first piece.
        if let Some(first) = pieces.first_mut() {
            first.body.insert("id".to_owned(), json!(clip.id()));
        }
        out.extend(share_notes(&clip, pieces, words));
    }
    Tightened {
        clips: join_slivers(&out, footage.parts, words),
        pauses: quiet.len(),
        stalls,
    }
}

/// A piece this short, left by cutting a pause, plays as a blip (a lone "The", then a jump): the pause stays.
const SLIVER_MS: f64 = 1_200.0;
/// Only across a pause the tightening cut, never between clips the plan chose apart.
const SLIVER_GAP_MS: f64 = 3_000.0;

pub fn join_slivers(clips: &[Clip], parts: &[Value], words: &[Word]) -> Vec<Clip> {
    let mut out: Vec<Clip> = Vec::new();
    for clip in clips {
        if let Some(last) = out.last_mut() {
            let beside = !clip.cut_in
                && !last.cut_in
                && clip.start >= last.end
                && clip.start - last.end <= SLIVER_GAP_MS
                && part_at(parts, clip.start) == part_at(parts, last.start);
            if beside && (last.length() < SLIVER_MS || clip.length() < SLIVER_MS) {
                last.end = clip.end;
                join_notes(last, clip, words);
                continue;
            }
        }
        out.push(clip.clone());
    }
    out
}

// ── The footage's peaks ──

/// The footage's 20 ms peaks kept beside the script (`peaks.bin`, u16 little-endian), or None.
pub fn read_peaks(dir: &Path) -> Option<Vec<f32>> {
    let bytes = std::fs::read(dir.join("peaks.bin")).ok()?;
    Some(
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| f32::from(u16::from_le_bytes(*pair)) / 65_535.0)
            .collect(),
    )
}

/// The waveform the timeline shows: the loudest of the peaks in each of `buckets` even stretches.
pub fn overview(peaks: &[f32], buckets: usize) -> Vec<f32> {
    if peaks.is_empty() || buckets == 0 {
        return Vec::new();
    }
    let mut out = vec![0.0_f32; buckets];
    for (at, peak) in peaks.iter().enumerate() {
        if let Some(most) = out.get_mut((at * buckets / peaks.len()).min(buckets - 1)) {
            *most = most.max(*peak);
        }
    }
    out
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn keep_peaks(dir: &Path, peaks: &[f32]) -> std::io::Result<()> {
    let bytes: Vec<u8> = peaks
        .iter()
        .flat_map(|peak| ((peak.clamp(0.0, 1.0) * 65_535.0).round() as u16).to_le_bytes())
        .collect();
    crate::files::write_atomic(&dir.join("peaks.bin"), &bytes)
}
