//! The edit against what's said in it (edit_review.ts), by the transcripts already made: nothing is heard, refined or
//! paid for here. Footage speech with nothing on screen, subtitles nobody hears or that come late, words on screen
//! after they're said, footage and narration cut inside a word or a phrase, a narration over the footage's own voice,
//! script ranges not played whole or out of order, footage shown before the video gets to it, dead air in a teaser,
//! an intro that doesn't end on the arrest.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use edit_core::{Clip, ClipContent, MediaKind, ScriptBlock};
use serde_json::{json, Value};

use super::view::{
    float, head, is_audio, is_narration, is_subtitle, is_text, is_video, joined, name, one,
    pattern, shared, source_of, text_of, two, whole, View,
};
use crate::subtitles::{role_of, tokens};
use crate::transcribe::{Transcript, Word};

/// Transcripts by media id; a cleaned sound's are its footage's.
pub type Heard = HashMap<String, Arc<Transcript>>;

/// How long before its words a subtitle comes up (ms).
const LEAD_MS: f64 = 250.0;
/// Longer than this, a word's times are the transcriber's mistake.
const LONGEST_WORD: f64 = 2.0;
/// A gap between the narrator's words that ends a phrase.
const PHRASE_PAUSE: f64 = 0.6;
/// Room between the footage's voice and the narration at a cut-in's either end.
const ROOM_SECONDS: f64 = 0.25;
/// Seconds of nothing said inside a teaser that's dead air: between two words, and at a clip's ends.
const DEAD_BETWEEN: f64 = 0.9;
const DEAD_AT_END: f64 = 0.7;
const EXTEND: &str = "extend_clip (no arguments fixes every one: the word plays to its end and the rest of the timeline moves on)";

/// Words too common to tie a quote to the moment it's spoken.
const COMMON: [&str; 68] = [
    "about",
    "after",
    "again",
    "always",
    "been",
    "because",
    "before",
    "being",
    "could",
    "didn't",
    "does",
    "doesn't",
    "doing",
    "don't",
    "even",
    "every",
    "from",
    "going",
    "gonna",
    "have",
    "here",
    "it's",
    "just",
    "know",
    "like",
    "little",
    "made",
    "make",
    "maybe",
    "much",
    "never",
    "nothing",
    "okay",
    "only",
    "really",
    "said",
    "says",
    "should",
    "some",
    "something",
    "still",
    "that",
    "that's",
    "their",
    "them",
    "then",
    "there",
    "there's",
    "these",
    "they",
    "they're",
    "thing",
    "think",
    "this",
    "those",
    "very",
    "wanna",
    "want",
    "well",
    "were",
    "what",
    "what's",
    "when",
    "where",
    "which",
    "while",
    "with",
    "would",
];
const MORE_COMMON: [&str; 3] = ["yeah", "your", "you're"];
/// Words that say nothing about which line is meant, even two together.
const SLIGHT: [&str; 12] = [
    "a", "an", "and", "the", "to", "of", "in", "on", "or", "it", "is", "at",
];
/// Words the house style leaves unsubtitled.
const FILLER: [&str; 17] = [
    "um", "uh", "umm", "uhh", "mm", "hmm", "mhm", "mmhmm", "uhhuh", "ah", "oh", "er", "so", "like",
    "huh", "hm", "uhm",
];

pattern!(SPOKEN_LINE, r"^(Caption|Subtitle)");
pattern!(FOLLOWS_SPEECH, r"^(Subtitle|Caption|Countdown|Film look)");
pattern!(SENTENCE_END, r#"[.?!…]["”’')\]]*$"#);
pattern!(
    ARREST,
    r"(?i)\b(you'?re|you are) (now )?under arrest\b|\bunder arrest\b|\bcuff (you|her|him)\b|\bhands behind your back\b"
);
pattern!(
    ARREST_FIRST,
    r"(?i)^((you'?re|you are) (now )?under arrest|under arrest|cuff (you|her|him)|hands behind your back)\b"
);

/// A word as compared: lower case, letters and digits, its ending taken off ("mopped", "mopping" → "mopp").
pub fn stem(given: &str) -> String {
    let kept: String = given
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '\'')
        .collect();
    let word = kept.trim_matches('\'');
    for ending in ["ing", "ed", "es", "s"] {
        if let Some(root) = word.strip_suffix(ending) {
            if root.chars().count() >= 3 {
                return root.to_owned();
            }
        }
    }
    word.to_owned()
}

fn common(word: &str) -> bool {
    COMMON.contains(&word) || MORE_COMMON.contains(&word)
}

/// A line's words that tie it to where it's said: four letters or more (or a number), not a common one.
fn telling(text: &str) -> Vec<String> {
    text.split_whitespace()
        .filter(|word| !word.contains('*'))
        .map(stem)
        .filter(|word| {
            let number = !word.is_empty() && word.chars().all(|c| c.is_ascii_digit());
            (word.chars().count() >= 4 || number) && !common(word)
        })
        .collect()
}

/// One word heard as another: the same stem, or one the start of the other ("sept" for "september").
fn same_word(a: &str, b: &str) -> bool {
    let (short, long) = if a.chars().count() <= b.chars().count() {
        (a, b)
    } else {
        (b, a)
    };
    a == b || (short.chars().count() >= 4 && long.starts_with(short))
}

fn middle(word: &Word) -> f64 {
    (word.start + word.end) / 2.0
}

/// The source seconds a clip plays.
fn span(view: &View, clip: &Clip) -> (f64, f64, f64) {
    let (from, speed) = source_of(clip).unwrap_or((0.0, 1.0));
    (from, from + view.seconds(clip.duration) * speed, speed)
}

/// The timeline frame a second of a clip's source plays at.
fn frame_at(view: &View, clip: &Clip, at: f64) -> i64 {
    let (from, _, speed) = span(view, clip);
    clip.start + whole((at - from) / speed * view.fps)
}

/// When a word is really over: one squeezed to a few hundredths is heard for ~0.2 s, longer by its letters.
fn ends(word: &Word) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let letters = word.text.chars().filter(|c| c.is_alphanumeric()).count() as f64;
    if word.end - word.start < 0.15 {
        word.start + (0.06 * letters).max(0.2)
    } else {
        word.end
    }
}

/// Every word heard on the timeline, by frame: its stem. `footage`: the footage's own only; `begun`: by when each
/// starts, not its middle.
fn words_heard(view: &View, heard: &Heard, footage: bool, begun: bool) -> Vec<(i64, String)> {
    let mut out: Vec<(i64, String)> = Vec::new();
    for clip in view
        .clips()
        .filter(|clip| is_audio(clip) && view.heard(clip))
    {
        if footage
            && view
                .source(clip)
                .is_none_or(|media| media.kind != MediaKind::Video)
        {
            continue;
        }
        let Some(transcript) = clip.media_id().and_then(|id| heard.get(id)) else {
            continue;
        };
        let (from, to, _) = span(view, clip);
        for word in &transcript.words {
            let at = middle(word);
            if at >= from && at < to {
                let time = if begun { word.start.max(from) } else { at };
                out.push((frame_at(view, clip, time), stem(&word.text)));
            }
        }
    }
    out.sort_by_key(|(frame, _)| *frame);
    out
}

/// The words said in `[from, to)` frames.
fn within(words: &[(i64, String)], from: i64, to: i64) -> &[(i64, String)] {
    let first = words.partition_point(|(frame, _)| *frame < from);
    let last = words.partition_point(|(frame, _)| *frame < to);
    words.get(first..last.max(first)).unwrap_or_default()
}

/// Every check that needs only the transcripts. `teasers`: the intro's footage stretches; `intro_end`: where it ends.
pub fn issues(view: &View, heard: &Heard, teasers: &[(i64, i64)], arrest: bool) -> Vec<Value> {
    let all = words_heard(view, heard, false, false);
    let intro_end = teasers.iter().map(|teaser| teaser.1).max().unwrap_or(0);
    let mut issues = callouts_off(view, &all);
    issues.extend(off_script(view, heard));
    issues.extend(script_order(view));
    // A Short is its source cut down: its own narration plays in it.
    if !crate::addons::has(view.project, "short-form") {
        issues.extend(narration_in_footage(view, heard));
    }
    issues.extend(footage_ahead(view, intro_end));
    issues.extend(text_not_said(view, heard));
    issues.extend(text_late(view, &all));
    issues.extend(unsubtitled(view, heard));
    issues.extend(cut_mid_word(view, heard));
    issues.extend(narration_cut_off(view, heard));
    issues.extend(dead_air(view, heard, teasers));
    if arrest {
        issues.extend(no_arrest(view, heard, teasers));
    }
    issues
}

/// Quote callouts and a desktop profile's lines away from the words that point to them.
fn callouts_off(view: &View, all: &[(i64, String)]) -> Vec<Value> {
    let (near, around) = (view.frames(0.5), view.frames(10.0));
    let mut issues = Vec::new();
    for clip in view
        .clips()
        .filter(|clip| is_text(clip) && !view.on_subtitles(clip) && !SPOKEN_LINE.is(name(clip)))
    {
        let text = text_of(clip).trim();
        if !(text.starts_with(['“', '"']) && text.ends_with(['”', '"'])) {
            continue;
        }
        let telling: Vec<String> = text
            .split_whitespace()
            .filter(|word| !word.contains('*'))
            .map(stem)
            .filter(|word| word.chars().count() >= 4 && !common(word))
            .collect();
        let under = within(all, clip.start - near, clip.end() + near);
        if telling.is_empty() || under.iter().any(|(_, word)| telling.contains(word)) {
            continue;
        }
        // A narration paraphrasing it shares a few of its words.
        let words: Vec<String> = text
            .split_whitespace()
            .map(stem)
            .filter(|word| word.chars().count() >= 2 && !SLIGHT.contains(&word.as_str()))
            .collect();
        let shared: HashSet<&str> = under
            .iter()
            .filter(|(_, word)| words.contains(word))
            .map(|(_, word)| word.as_str())
            .collect();
        if shared.len() >= 2 {
            continue;
        }
        let at = within(all, clip.start - around, clip.end() + around)
            .iter()
            .filter(|(_, word)| telling.contains(word))
            .map(|(frame, _)| *frame)
            .min_by_key(|frame| (frame - clip.start).abs());
        if let Some(at) = at {
            issues.push(json!({ "kind": "callout_off_speech", "clip": clip.id, "start": clip.start, "said_at": at, "text": text }));
        }
    }
    let slack = view.frames(1.0);
    for marker in desktop_lines(view) {
        let telling = telling(&marker.note);
        let said: Vec<i64> = within(all, marker.frame - around, marker.frame + around + 1)
            .iter()
            .filter(|(_, word)| telling.iter().any(|one| same_word(one, word)))
            .map(|(frame, _)| *frame)
            .collect();
        if said.iter().any(|at| (at - marker.frame).abs() <= slack) {
            continue;
        }
        let Some(nearest) = said
            .iter()
            .copied()
            .min_by_key(|at| (at - marker.frame).abs())
        else {
            continue;
        };
        // Where its phrase starts: back to the first of its words said within 3 s before the nearest.
        let at = said
            .iter()
            .copied()
            .filter(|at| *at <= nearest && nearest - at <= view.frames(3.0))
            .min()
            .unwrap_or(nearest);
        issues.push(json!({ "kind": "profile_line_off_speech", "start": marker.frame, "said_at": at, "text": marker.note }));
    }
    issues
}

fn desktop_lines<'a>(view: &View<'a>) -> impl Iterator<Item = &'a edit_core::TimelineMarker> {
    view.project
        .markers
        .iter()
        .filter(|marker| marker.name == "desktop line")
}

/// Words on screen that come after they're said: a graphic or a desktop line whose telling words start being heard
/// before it shows (more than 4 s before is a recap).
fn text_late(view: &View, all: &[(i64, String)]) -> Vec<Value> {
    let (recap, grace, lead) = (view.frames(4.0), view.frames(0.2), view.frames(0.7));
    let (opening, room) = (view.frames(0.5), view.frames(ROOM_SECONDS) + grace);
    let narrations: Vec<i64> = view
        .clips()
        .filter(|clip| is_narration(clip))
        .map(|clip| clip.start)
        .collect();
    let late = |start: i64, until: i64, text: &str| -> Option<i64> {
        // One up with its narration's start can't come any earlier.
        if narrations
            .iter()
            .any(|from| start >= from - room && start - from <= opening)
        {
            return None;
        }
        let telling: Vec<String> = telling(text).into_iter().take(3).collect();
        let first = within(all, start - recap, until)
            .iter()
            .find(|(_, word)| telling.iter().any(|one| same_word(one, word)))?
            .0;
        (first < start - grace && start - first <= recap).then_some(first)
    };
    let mut issues = Vec::new();
    for clip in view
        .clips()
        .filter(|clip| is_text(clip) && !FOLLOWS_SPEECH.is(name(clip)) && !view.on_subtitles(clip))
    {
        if let Some(first) = late(clip.start, clip.end(), text_of(clip)) {
            issues.push(json!({ "kind": "text_late", "clip": clip.id, "start": clip.start, "said_at": first, "start_by": (first - lead).max(0), "text": text_of(clip) }));
        }
    }
    for marker in desktop_lines(view) {
        if let Some(first) = late(marker.frame, marker.frame + view.frames(3.0), &marker.note) {
            issues.push(json!({ "kind": "text_late", "desktop_line": true, "start": marker.frame, "said_at": first, "start_by": (first - lead).max(0), "text": marker.note }));
        }
    }
    issues
}

/// A run of words heard with nothing on screen.
struct Gap<'a> {
    start: f64,
    end: f64,
    clip: &'a Clip,
    speaker: String,
    words: Vec<&'a Word>,
}

struct Coverage<'a> {
    gaps: Vec<Gap<'a>>,
    checked: usize,
    unavailable: BTreeSet<String>,
}

/// Footage speech under no subtitle or caption, in runs.
fn uncaptioned<'a>(view: &View<'a>, heard: &'a Heard) -> Coverage<'a> {
    let mut unavailable = BTreeSet::new();
    let mut checked = 0;
    // Stacked lines (people talking over each other) sit on tracks of their own.
    let captioned = joined(
        view.shown()
            .filter(|clip| is_text(clip) && (view.on_subtitles(clip) || SPOKEN_LINE.is(name(clip))))
            .map(|clip| (clip.start, clip.end()))
            .collect(),
        0,
    );
    let covered = |spans: &[(i64, i64)], frame: i64| {
        let at = spans.partition_point(|(from, _)| *from <= frame);
        at.checked_sub(1)
            .and_then(|at| spans.get(at))
            .is_some_and(|(_, to)| frame < *to)
    };
    let reused = joined(view.reused(), 0);
    let mut missing: Vec<(f64, f64, &Clip, String, &Word)> = Vec::new();
    let mut calls: HashMap<&str, crate::calls::Calls> = HashMap::new();
    for clip in view.footage_sound() {
        let Some(media) = clip.media_id() else {
            continue;
        };
        let Some(transcript) = heard.get(media) else {
            unavailable.insert(media.to_owned());
            continue;
        };
        let (from, to, speed) = span(view, clip);
        let base = view.seconds(clip.start);
        let calls = calls
            .entry(media)
            .or_insert_with(|| crate::calls::Calls::of(transcript));
        for word in &transcript.words {
            let at = middle(word);
            if at < from || at >= to || tokens(&word.text).is_empty() {
                continue;
            }
            #[allow(clippy::cast_possible_truncation)]
            let frame = (float(clip.start) + (at - from) / speed * view.fps).floor() as i64;
            if view.project.segments.iter().any(|segment| {
                segment.start <= frame
                    && frame < segment.end
                    && segment.kind != edit_core::SegmentKind::Footage
            }) || frame < 0
                || covered(&reused, frame)
            {
                continue;
            }
            let voice = word.speaker.as_deref();
            let called = voice
                .and_then(|voice| transcript.speakers.get(voice))
                .map_or("Speaker", String::as_str);
            let role = voice.and_then(|voice| transcript.roles.get(voice));
            if calls.hides(&role_of(role, called), word.start) {
                continue;
            }
            checked += 1;
            if covered(&captioned, frame) {
                continue;
            }
            missing.push((
                base + (word.start - from) / speed,
                base + (word.end - from) / speed,
                clip,
                called.to_owned(),
                word,
            ));
        }
    }
    missing.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut gaps: Vec<Gap> = Vec::new();
    for (start, end, clip, speaker, word) in missing {
        match gaps.last_mut() {
            Some(last)
                if last.clip.id == clip.id
                    && last.speaker == speaker
                    && start - last.end <= 0.5
                    && last
                        .words
                        .iter()
                        .map(|word| word.text.len() + 1)
                        .sum::<usize>()
                        < 240 =>
            {
                last.end = last.end.max(end);
                last.words.push(word);
            }
            _ => gaps.push(Gap {
                start,
                end,
                clip,
                speaker,
                words: vec![word],
            }),
        }
    }
    Coverage {
        gaps,
        checked,
        unavailable,
    }
}

/// Report every uncovered word, including a one-word gap too short for an
/// audit issue. Times refer to the edit, not the original recording.
pub fn subtitle_coverage(project: &edit_core::Project, heard: &Heard) -> Value {
    let coverage = uncaptioned(&View::new(project), heard);
    let examples: Vec<_> = coverage.gaps.iter().take(20).map(|gap| json!({
        "start": gap.start,
        "end": gap.end,
        "clip": gap.clip.id,
        "media": gap.clip.media_id(),
        "speaker": gap.speaker,
        "words": gap.words.iter().map(|word| word.text.as_str()).collect::<Vec<_>>().join(" "),
    })).collect();
    json!({
        "checked_words": coverage.checked,
        "uncovered_words": coverage.gaps.iter().map(|gap| gap.words.len()).sum::<usize>(),
        "uncovered_spans": coverage.gaps.len(),
        "examples_seconds": examples,
        "missing_transcripts": coverage.unavailable,
        "scope": "Temporal coverage of cached, visible footage speech, the intro's captions included. Does not verify subtitle wording or speaker correctness."
    })
}

/// Footage speech heard with nothing on screen: runs of at least two real words.
fn unsubtitled(view: &View, heard: &Heard) -> Vec<Value> {
    let mut issues = Vec::new();
    for gap in uncaptioned(view, heard).gaps {
        let real = gap
            .words
            .iter()
            .flat_map(|word| word.text.split_whitespace())
            .filter(|word| {
                let bare: String = word
                    .to_lowercase()
                    .chars()
                    .filter(char::is_ascii_lowercase)
                    .collect();
                !FILLER.contains(&bare.as_str())
            })
            .count();
        if real < 2 {
            continue;
        }
        let (source, _, speed) = span(view, gap.clip);
        let at = |seconds: f64| source + (seconds - view.seconds(gap.clip.start)) * speed;
        let (from, to) = (at(gap.start), at(gap.end));
        let low = gap
            .words
            .iter()
            .filter(|word| word.confidence.unwrap_or(1.0) < 0.5)
            .count();
        // Scribe's non-speech tags say when its "words" are likely music or noise heard as speech.
        let events: Vec<&crate::transcribe::SoundEvent> = gap
            .clip
            .media_id()
            .and_then(|id| heard.get(id))
            .map(|transcript| {
                transcript
                    .events
                    .iter()
                    .filter(|event| event.start < to && event.end > from)
                    .collect()
            })
            .unwrap_or_default();
        let spans: Vec<(f64, f64)> = events
            .iter()
            .map(|event| (event.start.max(from), event.end.min(to)))
            .collect();
        let covered: f64 = crate::house_rules::merged(&spans)
            .iter()
            .map(|(a, b)| b - a)
            .sum();
        let share = if to > from {
            covered / (to - from)
        } else {
            0.0
        };
        let mut labels: Vec<&str> = Vec::new();
        for event in &events {
            if !labels.contains(&event.label.as_str()) {
                labels.push(&event.label);
            }
        }
        let mostly_sound = share >= 0.5 && !labels.is_empty();
        // Every word unsure under a sound event isn't speech at all.
        if mostly_sound && low == gap.words.len() {
            continue;
        }
        let unsure = low > 0 && low * 2 >= gap.words.len();
        let fix = if mostly_sound {
            format!("mostly {} rather than speech: listen to this range; caption it only if the words are real", labels.join(" or "))
        } else if unsure {
            "heard unsure and with nothing on screen: transcribe this range again (transcribe with start/end and again: true), then caption it".to_owned()
        } else {
            "heard with nothing on screen: caption it as the clips around it are (caption_speakers in the intro, add_subtitles after) over this span".to_owned()
        };
        #[allow(clippy::cast_possible_truncation)]
        let mut issue = json!({
            "kind": "unsubtitled_speech",
            "clip": gap.clip.id,
            "start": (gap.start * view.fps).floor() as i64,
            "end": (gap.end * view.fps).ceil() as i64,
            "speaker": gap.speaker,
            "words": gap.words.iter().map(|word| word.text.as_str()).collect::<Vec<_>>().join(" "),
            "fix": fix,
        });
        if let Some(fields) = issue.as_object_mut() {
            if low > 0 {
                fields.insert("low_confidence_words".to_owned(), json!(low));
            }
            if mostly_sound {
                fields.insert("sound_event".to_owned(), json!(labels.join(", ")));
                fields.insert("sound_event_coverage".to_owned(), json!(two(share)));
            }
        }
        issues.push(issue);
    }
    issues
}

/// Captions and subtitles whose words aren't what's said while they're up, that nobody hears, or that come late.
fn text_not_said(view: &View, heard: &Heard) -> Vec<Value> {
    let said = words_heard(view, heard, true, false);
    let begun = words_heard(view, heard, true, true);
    // A subtitle up this long after its first word is said reads as late; their own lead is shorter.
    let late = view.frames(0.3);
    #[allow(clippy::cast_possible_truncation)]
    let lead = (LEAD_MS / 1000.0 * view.fps).floor() as i64;
    let (second, edge) = (view.frames(1.0), view.frames(0.15));
    let playing = joined(
        view.footage_sound()
            .map(|clip| (clip.start, clip.end()))
            .chain(view.reused())
            .collect(),
        0,
    );
    let mut lines: Vec<&Clip> = view
        .clips()
        .filter(|clip| is_text(clip) && SPOKEN_LINE.is(name(clip)))
        .collect();
    lines.sort_by_key(|clip| clip.start);
    let longest = lines.iter().map(|clip| clip.duration).max().unwrap_or(0);
    let mut issues = Vec::new();
    for clip in &lines {
        let at = clip.start + clip.duration / 2;
        let text = text_of(clip);
        if !playing.iter().any(|(from, to)| *from <= at && at < *to) {
            issues.push(json!({ "kind": "subtitle_unheard", "clip": clip.id, "start": clip.start, "text": text, "fix": "delete it: no footage sound plays under it (B-roll under a narration is silent; subtitles are for what's heard)" }));
            continue;
        }
        if said.is_empty() {
            continue;
        }
        let shown: Vec<String> = text
            .split_whitespace()
            .filter(|word| !word.contains('*'))
            .map(stem)
            .filter(|word| !word.is_empty())
            .collect();
        if let (true, [first, next, ..]) = (is_subtitle(clip), shown.as_slice()) {
            // The saying of its words nearest where it comes up.
            let from = begun.partition_point(|(frame, _)| *frame < clip.start - second);
            let started = begun
                .get(from..)
                .unwrap_or_default()
                .windows(2)
                .filter_map(|pair| match pair {
                    [(frame, word), (_, after)] => Some((*frame, word, after)),
                    _ => None,
                })
                .take_while(|(frame, _, _)| *frame <= clip.start + second)
                .filter(|(_, word, after)| *word == first && *after == next)
                .map(|(frame, _, _)| frame)
                .min_by_key(|frame| (frame - clip.start).abs());
            if let Some(started) = started.filter(|started| clip.start - started > late) {
                issues.push(json!({ "kind": "subtitle_late", "clip": clip.id, "start": clip.start, "said_at": started, "start_by": (started - lead).max(0), "text": text, "fix": "bring it up at start_by (a few frames before its first word), and the lines after it with it when they're late too (they moved with the footage, or the transcript was off: add_subtitles again over the span)" }));
            }
        }
        if shown.len() < 3 {
            continue;
        }
        let near = within(&said, clip.start - second, clip.end() + second);
        if near.is_empty() {
            continue;
        }
        let unheard = shown
            .iter()
            .filter(|word| !near.iter().any(|(_, one)| one == *word))
            .count();
        // People talking over each other: the other's words are on the line stacked with this one.
        let first = lines.partition_point(|line| line.start < clip.start - longest);
        let alongside: HashSet<String> = lines
            .iter()
            .skip(first)
            .take_while(|line| line.start < clip.end())
            .filter(|line| line.id != clip.id && shared(line, clip) > 0)
            .flat_map(|line| text_of(line).split_whitespace().map(stem))
            .collect();
        let unshown = within(&said, clip.start + edge, clip.end() - edge)
            .iter()
            .filter(|(_, word)| !shown.contains(word) && !alongside.contains(word))
            .count();
        let off = unheard + unshown;
        #[allow(clippy::cast_precision_loss)]
        if off >= 2 && off as f64 / (shown.len() + unshown) as f64 >= 0.4 {
            issues.push(json!({ "kind": "text_not_said", "clip": clip.id, "start": clip.start, "text": text }));
        }
    }
    issues
}

fn volume(clip: &Clip) -> f32 {
    match &clip.content {
        ClipContent::Audio { volume_db, .. } => *volume_db,
        _ => 0.0,
    }
}

/// Footage cut inside a word that goes on past the cut, unless the next clip carries the same moment on.
fn cut_mid_word(view: &View, heard: &Heard) -> Vec<Value> {
    const MARGIN: f64 = 0.06;
    let sounds: Vec<&Clip> = view
        .footage_sound()
        .filter(|clip| volume(clip) > -40.0)
        .collect();
    let narrations: Vec<&Clip> = view.clips().filter(|clip| is_narration(clip)).collect();
    let second = view.frames(1.0);
    let mut issues = Vec::new();
    for clip in &sounds {
        let Some(transcript) = clip.media_id().and_then(|id| heard.get(id)) else {
            continue;
        };
        let own = view.source(clip).map(|media| &media.id);
        let (from, to, _) = span(view, clip);
        let carried = |at: f64, frame: i64, into: bool| {
            sounds.iter().any(|other| {
                let (starts, stops, _) = span(view, other);
                let (meets, picks) = if into {
                    (other.end(), stops)
                } else {
                    (other.start, starts)
                };
                other.id != clip.id
                    && view.source(other).map(|media| &media.id) == own
                    && (meets - frame).abs() <= 1
                    && (picks - at).abs() <= 0.1
            })
        };
        // Beside a cut-in, even the start of a word at the cut is heard in the narration's room.
        let out_margin = if narrations
            .iter()
            .any(|voice| (0..=second).contains(&(voice.start - clip.end())))
        {
            0.0
        } else {
            MARGIN
        };
        let in_margin = if narrations
            .iter()
            .any(|voice| (0..=second).contains(&(clip.start - voice.end())))
        {
            0.0
        } else {
            MARGIN
        };
        for word in &transcript.words {
            // Most of a long transcript belongs to other clips. Reject those
            // before measuring the letters of a squeezed word at a cut.
            if word.end <= from || word.start >= to || word.end - word.start > LONGEST_WORD {
                continue;
            }
            let over = ends(word);
            let text = word.text.trim();
            if word.start < to - out_margin
                && over > to + MARGIN
                && word.end > from
                && !carried(to, clip.end(), false)
            {
                issues.push(json!({ "kind": "cut_mid_word", "clip": clip.id, "at": clip.end(), "side": "out", "word": text, "word_ends": two(over), "fix": EXTEND }));
            }
            if word.start < from - MARGIN
                && word.end > from + in_margin
                && word.start < to
                && !carried(from, clip.start, true)
            {
                // Right after a narration, the end of the sentence before is trimmed away; any other word is the
                // line's own, extended over.
                let fix = if in_margin == 0.0 && SENTENCE_END.is(text) {
                    format!("trim its start to after the word (to {} s in the source): it ends the sentence before, and an earlier start would run into the narration's room", two(word.end + 0.1))
                } else {
                    EXTEND.to_owned()
                };
                issues.push(json!({ "kind": "cut_mid_word", "clip": clip.id, "at": clip.start, "side": "in", "word": text, "word_starts": two(word.start), "fix": fix }));
            }
        }
    }
    issues
}

/// Words of a narrator's recording just before a voice-over's in point or after its out point that no clip plays,
/// running on into it without a pause.
fn narration_cut_off(view: &View, heard: &Heard) -> Vec<Value> {
    struct Lost {
        phrase: (usize, usize),
        pause: f64,
        clip: String,
        into: bool,
        issue: Value,
    }
    let voices: Vec<&Clip> = view
        .clips()
        .filter(|clip| {
            view.media(clip)
                .is_some_and(|media| media.kind == MediaKind::Audio)
                && crate::mcp::tools::footage::is_voiceover(view.project, clip)
        })
        .collect();
    let mut found: Vec<Lost> = Vec::new();
    for clip in &voices {
        let Some(transcript) = clip.media_id().and_then(|id| heard.get(id)) else {
            continue;
        };
        let words = &transcript.words;
        let (from, to, _) = span(view, clip);
        let played = |word: &Word| {
            voices.iter().any(|other| {
                let (a, b, _) = span(view, other);
                other.media_id() == clip.media_id()
                    && a <= word.start + 0.02
                    && b >= word.end - 0.02
            })
        };
        let (Some(first), Some(last)) = (
            words.iter().position(|word| word.start >= from - 0.02),
            words.iter().rposition(|word| word.end <= to + 0.02),
        ) else {
            continue;
        };
        if last < first {
            continue;
        }
        let gap = |before: usize, after: usize| match (words.get(before), words.get(after)) {
            (Some(before), Some(after)) => after.start - before.end,
            _ => f64::MAX,
        };
        let said = |from: usize, to: usize| -> String {
            words
                .get(from..=to)
                .unwrap_or_default()
                .iter()
                .map(|word| word.text.trim())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut start = first;
        while start > 0
            && first - start < 12
            && gap(start - 1, start) < PHRASE_PAUSE
            && words
                .get(start - 1)
                .is_some_and(|word| !played(word) && word.end <= from + 0.02)
        {
            start -= 1;
        }
        if start < first {
            found.push(Lost {
                phrase: (start, first - 1),
                pause: gap(first - 1, first),
                clip: clip.id.clone(),
                into: true,
                issue: json!({ "kind": "narration_cut_off", "clip": clip.id, "at": clip.start, "side": "in", "words": said(start, first - 1), "word_starts": words.get(start).map(|word| two(word.start)), "fix": "extend_clip (no arguments) starts the voice-over before them, moving what follows" }),
            });
        }
        let mut end = last;
        while end - last < 12
            && gap(end, end + 1) < PHRASE_PAUSE
            && words
                .get(end + 1)
                .is_some_and(|word| !played(word) && word.start >= to - 0.02)
        {
            end += 1;
        }
        if end > last {
            found.push(Lost {
                phrase: (last + 1, end),
                pause: gap(last, last + 1),
                clip: clip.id.clone(),
                into: false,
                issue: json!({ "kind": "narration_cut_off", "clip": clip.id, "at": clip.end(), "side": "out", "words": said(last + 1, end), "word_ends": words.get(end).map(|word| two(word.end)), "fix": "extend_clip (no arguments) plays the voice-over on through them, moving what follows" }),
            });
        }
    }
    // A phrase lost between two lines belongs to the one it runs into with the shorter pause, never both.
    let keeps = |lost: &Lost| {
        found
            .iter()
            .find(|other| {
                other.clip != lost.clip
                    && other.phrase.0 <= lost.phrase.1
                    && lost.phrase.0 <= other.phrase.1
            })
            .is_none_or(|rival| {
                lost.pause < rival.pause || (lost.pause == rival.pause && lost.into)
            })
    };
    found
        .iter()
        .filter(|lost| keeps(lost))
        .map(|lost| lost.issue.clone())
        .collect()
}

/// A script range as it's in its media: label, media, seconds from and to, its clip.
struct Range<'a> {
    label: &'a str,
    media: &'a str,
    from: f64,
    to: f64,
    clip: Option<&'a str>,
    words: Option<&'a [String; 2]>,
    written: (f64, f64),
}

fn ranges<'a>(view: &View<'a>) -> Vec<Range<'a>> {
    view.project
        .script
        .iter()
        .flat_map(|script| &script.blocks)
        .filter_map(|block| match block {
            ScriptBlock::Footage {
                label,
                media: Some(media),
                media_start,
                start,
                end,
                cut,
                clip,
                words,
                ..
            } => {
                let offset = media_start.unwrap_or(0.0);
                let [from, to] = cut.unwrap_or([*start, *end]);
                Some(Range {
                    label,
                    media,
                    from: from - offset,
                    to: to - offset,
                    clip: clip.as_deref(),
                    words: words.as_ref(),
                    written: (start - offset, end - offset),
                })
            }
            _ => None,
        })
        .collect()
}

/// Footage that doesn't play its script range whole: more than 0.4 s of its words played by no clip carrying it on.
fn off_script(view: &View, heard: &Heard) -> Vec<Value> {
    let mut issues = Vec::new();
    for range in ranges(view) {
        let empty = Vec::new();
        let transcript = heard.get(range.media).map_or(&empty, |one| &one.words);
        // Found again by its first and last words when the Doc names them, else its own times.
        let found = match range.words {
            Some(cue) if !transcript.is_empty() => crate::script_import::align(
                transcript,
                cue,
                range.written.0,
                range.written.1,
                crate::script_import::pads_of(&[], 0),
            ),
            _ => (None, None),
        };
        let (from, to) = match found {
            (Some(from), Some(to)) => (from, to),
            _ => (range.from, range.to),
        };
        if to <= from {
            continue;
        }
        // A recording without picture (a 911 call) plays as sound on any track.
        let call = view
            .project
            .media(range.media)
            .is_some_and(|media| media.kind == MediaKind::Audio);
        let own = view.footage_id(range.media);
        let footage: Vec<&Clip> = view
            .clips()
            .filter(|clip| {
                if call {
                    is_audio(clip)
                        && view
                            .source(clip)
                            .is_some_and(|media| media.id == range.media)
                } else {
                    is_video(clip)
                        && view.on_base(clip)
                        && clip.media_id().is_some_and(|id| view.footage_id(id) == own)
                }
            })
            .collect();
        // A pause cut out of the range skips only silence.
        let words: Vec<&Word> = transcript
            .iter()
            .filter(|word| {
                word.end > from + 0.02 && word.start < to - 0.02 && !word.text.trim().is_empty()
            })
            .collect();
        let silent = |a: f64, b: f64| {
            !words
                .iter()
                .any(|word| word.end > a + 0.05 && word.start < b - 0.05)
        };
        let mut current = range
            .clip
            .and_then(|id| footage.iter().copied().find(|clip| clip.id == id));
        let gone = current.is_none();
        let mut played: Vec<(f64, f64)> = Vec::new();
        if gone {
            played.extend(
                footage
                    .iter()
                    .map(|clip| span(view, clip))
                    .filter(|(a, b, _)| *b > from && *a < to)
                    .map(|(a, b, _)| (a, b)),
            );
        }
        while let Some(clip) = current {
            let (a, ends, _) = span(view, clip);
            played.push((a, ends));
            current = footage.iter().copied().find(|next| {
                let picks = span(view, next).0;
                next.start == clip.end()
                    && next.id != clip.id
                    && ((picks - ends).abs() < 1.0
                        || (picks > ends && picks - ends < 15.0 && silent(ends, picks)))
            });
        }
        played.sort_by(|a, b| a.0.total_cmp(&b.0));
        let missing: f64 = if words.is_empty() {
            let mut at = from;
            let mut missing = 0.0;
            for (a, b) in played.iter().filter(|(a, b)| *b > from && *a < to) {
                missing += (a.min(to) - at).max(0.0);
                at = at.max(b.min(to));
            }
            missing + (to - at).max(0.0)
        } else {
            words
                .iter()
                .map(|word| {
                    let (a, b) = (word.start.max(from), word.end.min(to));
                    let covered: f64 = played
                        .iter()
                        .map(|(x, y)| (y.min(b) - x.max(a)).max(0.0))
                        .sum();
                    (b - a - covered).max(0.0)
                })
                .sum()
        };
        if missing <= 0.4 {
            continue;
        }
        let mut issue = json!({
            "kind": "off_script",
            "range": range.label,
            "script_seconds": [two(from), two(to)],
            "seconds_not_played": one(missing),
            "fix": if gone { "its clip is gone: put the range back where the script has it, from its own recording, its first word to its last" } else { "realign_script, or put the range back whole" },
        });
        if let Some(fields) = issue.as_object_mut() {
            if gone {
                fields.insert("clip_gone".to_owned(), json!(true));
            } else {
                fields.insert("clip".to_owned(), json!(range.clip));
                let start = range
                    .clip
                    .and_then(|id| view.project.clip(id))
                    .map(|clip| clip.start);
                fields.insert("start".to_owned(), json!(start));
            }
        }
        issues.push(issue);
    }
    issues
}

/// Script ranges played out of the script's order. The longest run of ranges that plays in order is kept, so one
/// range matched late (its tape reused further on) doesn't make every range after it read as out of order.
fn script_order(view: &View) -> Vec<Value> {
    let placed: Vec<(&str, Vec<i64>)> = ranges(view)
        .into_iter()
        .filter_map(|range| {
            let mut starts: Vec<i64> = playing(view, &range).map(|clip| clip.start).collect();
            starts.sort_unstable();
            (!starts.is_empty()).then_some((range.label, starts))
        })
        .collect();
    let second = view.frames(1.0);
    // Each range's best run ending on each of its starts: its length, and the range and start before it.
    type Run = (usize, Option<(usize, usize)>);
    let mut best: Vec<Vec<Run>> = Vec::with_capacity(placed.len());
    for (index, (_, starts)) in placed.iter().enumerate() {
        let runs = starts
            .iter()
            .map(|start| {
                let mut own: Run = (1, None);
                for (before, earlier) in best.iter().enumerate().skip(index.saturating_sub(400)) {
                    let theirs = placed.get(before).map_or(&[][..], |(_, starts)| starts);
                    for (at, ((length, _), began)) in earlier.iter().zip(theirs).enumerate() {
                        if *began <= start + second && length + 1 > own.0 {
                            own = (length + 1, Some((before, at)));
                        }
                    }
                }
                own
            })
            .collect();
        best.push(runs);
    }
    let mut at: Option<(usize, usize)> = None;
    let mut longest = 0;
    for (range, runs) in best.iter().enumerate() {
        for (start, (length, _)) in runs.iter().enumerate() {
            if *length > longest {
                longest = *length;
                at = Some((range, start));
            }
        }
    }
    let mut kept: BTreeSet<usize> = BTreeSet::new();
    while let Some((range, start)) = at {
        kept.insert(range);
        at = best
            .get(range)
            .and_then(|runs| runs.get(start))
            .and_then(|run| run.1);
    }
    let mut before: Option<&str> = None;
    let mut issues = Vec::new();
    for (index, (label, starts)) in placed.iter().enumerate() {
        if kept.contains(&index) {
            before = Some(label);
            continue;
        }
        let start = starts.first().copied().unwrap_or(0);
        issues.push(json!({ "kind": "script_order", "range": label, "start": start, "plays_at_seconds": one(view.seconds(start)), "script_has_it_after": before, "fix": "move it to where the script has it: after the range before it" }));
    }
    issues
}

/// The footage clips on the main track that show a moment of `range`.
fn playing<'a, 'v>(
    view: &'v View<'a>,
    range: &'v Range<'a>,
) -> impl Iterator<Item = &'a Clip> + 'v {
    let own = view.footage_id(range.media);
    view.clips().filter(move |clip| {
        let (from, to, _) = span(view, clip);
        is_video(clip)
            && view.on_base(clip)
            && clip.media_id().is_some_and(|id| view.footage_id(id) == own)
            && from < range.to - 0.1
            && to > range.from + 0.1
    })
}

/// A voice-over that starts while the footage still talks, or the footage's voice coming back while it talks.
fn narration_in_footage(view: &View, heard: &Heard) -> Vec<Value> {
    let near = view.frames(0.2);
    let room = view.frames(ROOM_SECONDS);
    let (one_second, three) = (view.frames(1.0), view.frames(3.0));
    let footage: Vec<&Clip> = view
        .footage_sound()
        .filter(|clip| volume(clip) > -30.0)
        .collect();
    let narrations: Vec<&Clip> = view
        .clips()
        .filter(|clip| {
            is_audio(clip)
                && volume(clip) > -30.0
                && view.heard(clip)
                && crate::mcp::tools::footage::is_voiceover(view.project, clip)
        })
        .collect();
    if narrations.is_empty() {
        return Vec::new();
    }
    let mut spoken: Vec<(i64, i64)> = Vec::new();
    for sound in &footage {
        let (from, to, _) = span(view, sound);
        let Some(transcript) = sound.media_id().and_then(|id| heard.get(id)) else {
            continue;
        };
        spoken.extend(
            transcript
                .words
                .iter()
                .filter(|word| word.end > from && word.start < to)
                .map(|word| {
                    (
                        frame_at(view, sound, word.start.max(from)),
                        frame_at(view, sound, word.end.min(to)),
                    )
                }),
        );
    }
    let seconds = |frames: i64| two(view.seconds(frames.abs()));
    let mut issues = Vec::new();
    for said in &narrations {
        let last = spoken
            .iter()
            .map(|(_, until)| *until)
            .filter(|until| *until <= said.start + one_second && *until > said.start - three)
            .max();
        if let Some(last) = last.filter(|last| said.start - last < room) {
            let when = if said.start < last {
                format!(
                    "{} s before the footage's last word ends",
                    seconds(last - said.start)
                )
            } else {
                format!(
                    "only {} s after the footage's last word",
                    seconds(said.start - last)
                )
            };
            issues.push(json!({ "kind": "voiceover_in_footage", "at": said.start, "clip": said.id, "speech_until": last, "fix": format!("the narration starts {when}: leave {ROOM_SECONDS} s or more (the footage plays a little longer into its room tone, or the narration comes in later)") }));
            continue;
        }
        let end = said.end();
        let next = spoken
            .iter()
            .map(|(from, _)| *from)
            .filter(|from| *from >= end - one_second && *from < end + three)
            .min();
        if let Some(next) = next.filter(|next| next - end < room) {
            let when = if next < end {
                format!("{} s before the narration ends", seconds(end - next))
            } else {
                format!("only {} s after the narration ends", seconds(next - end))
            };
            issues.push(json!({ "kind": "voiceover_in_footage", "at": end, "clip": said.id, "speech_from": next, "fix": format!("the footage's voice comes back {when}: leave {ROOM_SECONDS} s or more (the footage comes back earlier in its room tone, or the narration ends sooner)") }));
        }
    }
    for said in &narrations {
        for sound in &footage {
            if sound.start < said.start - near && sound.end() - sound.fade_out > said.start + near {
                issues.push(json!({ "kind": "voiceover_in_footage", "at": said.start, "clip": said.id, "footage": sound.id, "footage_until": sound.end(), "fix": "start the narration once the footage and its sound are out (after the transition), or end the footage there" }));
                break;
            }
            if sound.start > said.start + near && sound.start + sound.fade_in < said.end() - near {
                issues.push(json!({ "kind": "voiceover_in_footage", "at": sound.start, "clip": said.id, "footage": sound.id, "narration_until": said.end(), "fix": "bring the footage (picture and sound) back once the narration has ended, or end the narration first" }));
                break;
            }
        }
    }
    issues
}

/// Footage after the intro taken from a script range that only plays later (more than ~45 s on).
pub(crate) fn footage_ahead(view: &View, intro_end: i64) -> Vec<Value> {
    let ranges = ranges(view);
    let sounds: Vec<&Clip> = view
        .clips()
        .filter(|clip| is_audio(clip) && volume(clip) > -30.0)
        .collect();
    // Where each range first plays, with its sound.
    let placed: Vec<(&Range, &str, i64)> = ranges
        .iter()
        .filter_map(|range| {
            let own = view.footage_id(range.media);
            let at = playing(view, range)
                .filter(|clip| {
                    sounds.iter().any(|sound| {
                        shared(sound, clip) > 0
                            && view
                                .source(sound)
                                .is_some_and(|media| view.footage_id(&media.id) == own)
                    })
                })
                .map(|clip| clip.start)
                .min()?;
            Some((range, own, at))
        })
        .collect();
    let mut issues = Vec::new();
    for clip in view
        .clips()
        .filter(|clip| is_video(clip) && clip.start >= intro_end)
    {
        let Some(own) = clip.media_id().map(|id| view.footage_id(id)) else {
            continue;
        };
        let (from, to, _) = span(view, clip);
        // Every range that has this moment: the first to play decides.
        let later = placed
            .iter()
            .filter(|(range, media, _)| {
                *media == own && range.to.min(to) - range.from.max(from) > 0.5
            })
            .min_by_key(|(_, _, at)| *at);
        let Some((range, _, at)) = later.filter(|(_, _, at)| *at > clip.end() + view.frames(45.0))
        else {
            continue;
        };
        issues.push(json!({ "kind": "footage_ahead", "clip": clip.id, "at": clip.start, "shows": range.label, "which_plays_at_seconds": one(view.seconds(*at)), "fix": "show what the video has reached instead (an earlier moment, a photo, a graphic): this footage only plays later" }));
    }
    issues
}

/// Pauses inside a teaser where nothing is said: the timeline frames to cut out.
fn dead_air(view: &View, heard: &Heard, teasers: &[(i64, i64)]) -> Vec<Value> {
    let mut issues = Vec::new();
    for clip in view.footage_sound().filter(|clip| {
        volume(clip) > -40.0
            && teasers
                .iter()
                .any(|(start, end)| clip.start >= *start && clip.end() <= *end)
    }) {
        let Some(transcript) = clip.media_id().and_then(|id| heard.get(id)) else {
            continue;
        };
        let (from, to, _) = span(view, clip);
        let words: Vec<&Word> = transcript
            .words
            .iter()
            .filter(|word| word.end > from && word.start < to && !word.text.trim().is_empty())
            .collect();
        let (Some(first), Some(last)) = (words.first(), words.last()) else {
            continue;
        };
        let mut gaps: Vec<(f64, f64, f64)> = Vec::new();
        if first.start - from >= DEAD_AT_END {
            gaps.push((from, first.start - 0.1, first.start - from));
        }
        for pair in words.windows(2) {
            if let [before, after] = pair {
                if after.start - before.end >= DEAD_BETWEEN {
                    gaps.push((
                        before.end + 0.12,
                        after.start - 0.12,
                        after.start - before.end,
                    ));
                }
            }
        }
        if to - last.end >= DEAD_AT_END {
            gaps.push((last.end + 0.15, to, to - last.end));
        }
        for (start, end, seconds) in gaps {
            let start = frame_at(view, clip, start);
            issues.push(json!({
                "kind": "dead_air",
                "clip": clip.id,
                "start": start,
                "from": start,
                "to": frame_at(view, clip, end),
                "seconds": one(seconds),
                "fix": "remove_time over it (a jump cut inside the teaser: change the punch-in on it so it reads as a cut)",
            }));
        }
    }
    issues
}

/// Whether a script's footage ranges decide the teasers.
pub fn scripted(view: &View) -> bool {
    view.project
        .script
        .iter()
        .flat_map(|script| &script.blocks)
        .any(|block| matches!(block, ScriptBlock::Footage { .. }))
}

/// A bodycam intro that doesn't end on the arrest when the footage has one: the line to end it on.
fn no_arrest(view: &View, heard: &Heard, teasers: &[(i64, i64)]) -> Vec<Value> {
    let Some(end) = teasers.iter().map(|teaser| teaser.1).max() else {
        return Vec::new();
    };
    if scripted(view) {
        return Vec::new();
    }
    let window = end - view.frames(10.0);
    let mut said = String::new();
    for clip in view
        .clips()
        .filter(|clip| is_audio(clip) && clip.end() > window && clip.start < end)
    {
        let (source, _, speed) = span(view, clip);
        let at = |frame: i64| source + view.seconds(frame - clip.start) * speed;
        let (from, to) = (at(window.max(clip.start)), at(end.min(clip.end())));
        if let Some(transcript) = clip.media_id().and_then(|id| heard.get(id)) {
            for word in &transcript.words {
                if word.start >= from && word.end <= to {
                    said.push(' ');
                    said.push_str(&word.text);
                }
            }
        }
    }
    if ARREST.is(&said) {
        return Vec::new();
    }
    for media in view
        .project
        .media
        .iter()
        .filter(|media| media.kind == MediaKind::Video)
    {
        let Some(transcript) = heard.get(&media.id) else {
            continue;
        };
        for (index, word) in transcript.words.iter().enumerate() {
            let line = transcript
                .words
                .iter()
                .skip(index)
                .take(8)
                .map(|word| word.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            if ARREST_FIRST.is(&line) {
                return vec![json!({
                    "kind": "intro_no_arrest",
                    "start": window.max(0),
                    "end": end,
                    "arrest": { "media": media.id, "at_seconds": one(word.start), "said": head(&line, 80) },
                    "fix": "end the intro on the arrest: a teaser of that line (the cuffing) as its last",
                })];
            }
        }
    }
    Vec::new()
}
