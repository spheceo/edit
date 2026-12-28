//! Transcription through Edit's relay, which holds the ElevenLabs key (transcribe.ts). Edit sends small mono Opus
//! audio and keeps Scribe's words, cached per source file so the same footage is never paid for twice.
//!
//! Scribe v3 hears a file once, whole, for its words, their times and who speaks. A file longer than
//! `Timing::jobs_longer_than` goes by link (a job on the relay: the audio put in R2, Scribe fetching it itself, the
//! result asked for every `poll_every`), so no connection is held open while Scribe works; the job is kept beside the
//! transcript (`.job.json`), so a run a restart cut off asks for the same job again. A file longer than Scribe hears in
//! one go (`Timing::longest`, 9½ hours) is heard in parts that long at most, joined where both heard the same word
//! (`join`); each part's voices are its own (`2:speaker_0`). Sent in one request, a file is encoded to fit the relay's
//! limit (`whole_bitrate`).
//!
//! Every way the relay can answer is its own `AskError`, and whether it's asked again is the retry policy's
//! (`Timing::busy`, `Timing::gateway`): the busy relay, the gateway and a dropped connection are asked again; the
//! day's allowance, a refusal and a request too big for the relay are not. Scribe refusing the case's names (a 400 or
//! 422 with names) is asked once without them. What's heard is kept as it comes in (`.heard.json`, `saved`), so a run
//! cut short never pays for it again; a paid request counts in `paid` from the moment it's sent until it's kept.
//!
//! Then a voice heard on two bodycams (two officers Scribe took for one) is split by the camera's burned-in ID
//! (cameras.rs), which never fails the transcript.
//!
//! Not here yet: reading a pieced cloud proxy from its original (S5's `analysisInput`).

use crate::fields::{Fields as _, ObjectField as _};
use edit_formats::JoinText as _;
pub(crate) mod joined;

use crate::patterns::PatternExt as _;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use reqwest::header::{HeaderValue, CONTENT_TYPE};
use reqwest::Method;
use serde_json::{json, Value};

use crate::service::ServiceError;
use crate::{diag, hearing_log as log, App};

/// The model every hearing is made with (the relay asks Scribe for it).
pub const MODEL: &str = "scribe_v3";

/// Seconds heard either side of a part of a very long file, so a word across its edge is heard whole by one of them.
pub const CONTEXT: f64 = 4.0;
/// Parts of a very long file heard at once.
const PARTS_AT_ONCE: usize = 2;
/// The most the relay takes in one request: its `MAX_UPLOAD_BYTES` (apps/relay/wrangler.toml).
pub const RELAY_MAX_BYTES: u64 = 45_000_000;
/// The audio sent, normally (Opus, mono, 16 kHz): ~14.4 MB an hour.
const KBPS: u32 = 32;
/// The least a file sent in one request is sent at: still clear speech for telling voices apart.
const MIN_WHOLE_KBPS: u32 = 8;
/// Room left under the limit for Opus going over its target rate and the Ogg pages around it.
const HEADROOM: f64 = 0.85;
/// How far a use may reach past what was heard (seconds) and still be taken as heard.
const HEARD_SLACK: f64 = 0.25;
/// Two heard stretches this close (seconds) are one.
const HEARD_GAP: f64 = 2.0 + HEARD_SLACK;
/// A job older than this isn't asked about again: a new one is started.
const JOB_KEPT_MS: u64 = 24 * 3_600_000;
/// Cloudflare's gateway statuses.
const GATEWAY: [u16; 6] = [502, 503, 504, 520, 522, 524];

// The relay's daily refusals: used up until midnight UTC, never asked again as "busy".
crate::re!(
    DAILY_REFUSAL,
    r"(?i)allowance|budget[^.]*used up|for today is used up|share for hearing[^.]*used up"
);
crate::re!(LETTER, r"\p{L}");
crate::re!(LATIN, r"\p{Script=Latin}");
crate::re!(NOT_WORD, r"[^\p{L}\p{N}]");
crate::re!(COULDNT_HEAR, r"(?i)couldn't hear");

/// One spoken word. Times are seconds into the source.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    pub start: f64,
    pub end: f64,
    /// Scribe's voice number, if it heard more than one person.
    pub speaker: Option<String>,
    /// How sure the transcriber was (0–1), where it says.
    pub confidence: Option<f64>,
}

/// Check ordering once per transcript. Some older transcripts contain
/// overlapping words with out-of-order ends. Those use the original scan.
#[derive(Clone, Copy)]
pub(crate) struct WordTimes<'a> {
    pub words: &'a [Word],
    pub ordered: bool,
}
impl<'a> WordTimes<'a> {
    pub fn new(words: &'a [Word]) -> Self {
        Self {
            words,
            ordered: words.is_sorted_by(|a, b| a.start <= b.start && a.end <= b.end),
        }
    }
    /// Narrow only on monotone bounds. Keep the final predicate for both paths.
    pub fn candidates(
        self,
        before: impl Fn(&Word) -> bool,
        through: impl Fn(&Word) -> bool,
    ) -> &'a [Word] {
        crate::spans::candidates(self.words, self.ordered, before, through)
    }
    /// The timeline includes a word at the instant it starts, even if a cut interrupts it.
    pub fn starting(self, from: f64, to: f64) -> impl Iterator<Item = &'a Word> {
        self.candidates(|w| w.start < from, |w| w.start < to)
            .iter()
            .filter(move |w| w.start >= from && w.start < to)
    }
    pub fn between(self, from: f64, to: f64) -> impl DoubleEndedIterator<Item = &'a Word> {
        self.candidates(|w| w.end <= from, |w| w.start < to)
            .iter()
            .filter(move |w| w.start < to && w.end > from)
    }
    /// Outer bounds of the words entirely inside a voice-over.
    pub fn inside(self, from: f64, to: f64) -> Option<(usize, usize)> {
        let (first, stop) = if self.ordered {
            (
                self.words.partition_point(|w| w.start < from),
                self.words.partition_point(|w| w.end <= to),
            )
        } else {
            (
                self.words.iter().position(|w| w.start >= from)?,
                self.words.iter().rposition(|w| w.end <= to)? + 1,
            )
        };
        (first < stop).then(|| (first, stop - 1))
    }
}

/// One non-speech sound Scribe heard. Times are seconds into the source.
#[derive(Clone, Debug, PartialEq)]
pub struct SoundEvent {
    pub start: f64,
    pub end: f64,
    /// What it was ("music", "laughter"), without Scribe's parentheses.
    pub label: String,
}

/// A transcript as it's kept (`transcript.json`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Transcript {
    pub model: String,
    pub language: Option<String>,
    pub words: Vec<Word>,
    /// Non-speech sounds Scribe tagged (music, laughter).
    pub events: Vec<SoundEvent>,
    /// Who each voice is ("speaker_0" → "Officer"), read from the conversation once the words are in.
    pub speakers: BTreeMap<String, String>,
    /// Each voice's role in Repack's colour code (officer, suspect, witness…).
    pub roles: BTreeMap<String, String>,
    /// Each voice's colour ("#00e5c7"), from its role.
    pub colors: BTreeMap<String, String>,
    /// How each voice's person looks and where they sit, as the watch saw them.
    pub looks: BTreeMap<String, String>,
    /// The bodycam each voice is heard on.
    pub cameras: BTreeMap<String, String>,
    /// The case's names Scribe was told to listen for.
    pub keyterms: Vec<String>,
    /// Whose voices these are when they aren't Scribe's ("pyannote-precision-3").
    pub voices: Option<String>,
    /// The stretches (seconds) Scribe heard, when it heard only those; None: the whole file was heard.
    pub heard: Option<Vec<[f64; 2]>>,
    /// The free model whose words fill what `heard` leaves out.
    pub rough: Option<String>,
}

/// A number as JavaScript's JSON writes it: whole numbers without a fraction.
pub fn js_json_number(value: f64) -> String {
    if !value.is_finite() {
        return "null".to_owned();
    }
    if value.fract() == 0.0 && value.abs() < 1e21 {
        // -0 is written 0, as JSON.stringify writes it.
        return format!("{:.0}", if value == 0.0 { 0.0 } else { value });
    }
    serde_json::Number::from_f64(value).map_or_else(|| "null".to_owned(), |one| one.to_string())
}

fn quoted(text: &str) -> String {
    Value::String(text.to_owned()).to_string()
}

fn string_map(value: Option<&Value>) -> BTreeMap<String, String> {
    value
        .and_then(Value::as_object)
        .map(|fields| {
            fields
                .iter()
                .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

impl Word {
    /// For a word squeezed to a few hundredths by the transcriber, estimate
    /// its spoken end consistently when placing, extending and checking a cut.
    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn spoken_end(&self) -> f64 {
        if self.end - self.start < 0.15 {
            let letters = self.text.chars().filter(|c| c.is_alphanumeric()).count() as f64;
            self.start + (0.06 * letters).max(0.2)
        } else {
            self.end
        }
    }

    pub fn new(text: impl Into<String>, start: f64, end: f64) -> Self {
        Self {
            text: text.into(),
            start,
            end,
            speaker: None,
            confidence: None,
        }
    }

    fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            text: value.owned_string("text")?,
            start: value.number("start")?,
            end: value.number("end")?,
            speaker: value.owned_string("speaker"),
            confidence: value.number("confidence").filter(|one| one.is_finite()),
        })
    }

    fn write(&self) -> String {
        let mut out = format!(
            "{{\"text\":{},\"start\":{},\"end\":{}",
            quoted(&self.text),
            js_json_number(self.start),
            js_json_number(self.end)
        );
        if let Some(speaker) = &self.speaker {
            out.push_str(&format!(",\"speaker\":{}", quoted(speaker)));
        }
        if let Some(confidence) = self.confidence.filter(|one| one.is_finite()) {
            out.push_str(&format!(",\"confidence\":{}", js_json_number(confidence)));
        }
        out.push('}');
        out
    }

    /// As JSON (`{text, start, end, speaker?, confidence?}`).
    pub fn to_json(&self) -> Value {
        serde_json::from_str(&self.write()).unwrap_or(Value::Null)
    }
}

impl Transcript {
    /// A transcript as JSON reads it; None when it has no word list.
    pub fn from_json(value: &Value) -> Option<Self> {
        let words = value
            .array("words")?
            .iter()
            .filter_map(Word::from_json)
            .collect();
        let events = value
            .items("events")
            .iter()
            .filter_map(|event| {
                Some(SoundEvent {
                    start: event.number("start")?,
                    end: event.number("end")?,
                    label: event.owned_string("label")?,
                })
            })
            .collect();
        let heard = value.array("heard").map(|spans| {
            spans
                .iter()
                .filter_map(|span| {
                    let span = span.as_array()?;
                    Some([span.first()?.as_f64()?, span.get(1)?.as_f64()?])
                })
                .collect()
        });
        Some(Self {
            model: value.text("model").to_owned(),
            language: value.owned_string("language"),
            words,
            events,
            speakers: string_map(value.get("speakers")),
            roles: string_map(value.get("roles")),
            colors: string_map(value.get("colors")),
            looks: string_map(value.get("looks")),
            cameras: string_map(value.get("cameras")),
            keyterms: value.strings("keyterms"),
            voices: value.nonempty("voices").map(str::to_owned),
            heard,
            rough: value.nonempty("rough").map(str::to_owned),
        })
    }

    /// The transcript kept at `path` (blocking); None without one or when it doesn't read.
    pub fn read(path: &Path) -> Option<Self> {
        let value = crate::files::read_json(path)?;
        let transcript = Self::from_json(&value)?;
        // Older Edit transcripts predate coverage. Script and ideas caches
        // also use these models and keep their own speaker annotations.
        if path
            .file_name()
            .is_some_and(|name| name == "transcript.json")
            && transcript.heard.is_none()
            && matches!(
                transcript.model.as_str(),
                "apple-speech" | "youtube-captions"
            )
        {
            return Some(transcript.into_rough());
        }
        Some(transcript)
    }

    pub(crate) fn into_rough(self) -> Self {
        Self {
            rough: Some(self.model.clone()),
            model: self.model,
            language: self.language,
            heard: Some(Vec::new()),
            words: self
                .words
                .into_iter()
                .map(|w| Word::new(w.text, w.start, w.end))
                .collect(),
            ..Self::default()
        }
    }

    /// As it's always been written: its fields in order, the maps sorted and left out when empty, each word's speaker
    /// and confidence only when it has them (`serialize`).
    pub fn serialize(&self) -> String {
        let words: Vec<String> = self.words.iter().map(Word::write).collect();
        let mut text = format!(
            "{{\"model\":{},\"language\":{},\"words\":[{}]",
            quoted(&self.model),
            self.language
                .as_deref()
                .map_or_else(|| "null".to_owned(), quoted),
            words.join(",")
        );
        if !self.events.is_empty() {
            let events: Vec<String> = self
                .events
                .iter()
                .map(|event| {
                    format!(
                        "{{\"start\":{},\"end\":{},\"label\":{}}}",
                        js_json_number(event.start),
                        js_json_number(event.end),
                        quoted(&event.label)
                    )
                })
                .collect();
            text.push_str(&format!(",\"events\":[{}]", events.join(",")));
        }
        for (field, map) in [
            ("speakers", &self.speakers),
            ("roles", &self.roles),
            ("colors", &self.colors),
            ("looks", &self.looks),
            ("cameras", &self.cameras),
        ] {
            if map.is_empty() {
                continue;
            }
            let pairs: Vec<String> = map
                .iter()
                .map(|(key, value)| format!("{}:{}", quoted(key), quoted(value)))
                .collect();
            text.push_str(&format!(",{}:{{{}}}", quoted(field), pairs.join(",")));
        }
        if !self.keyterms.is_empty() {
            let terms: Vec<String> = self.keyterms.iter().map(|one| quoted(one)).collect();
            text.push_str(&format!(",\"keyterms\":[{}]", terms.join(",")));
        }
        if let Some(voices) = self.voices.as_deref().filter(|one| !one.is_empty()) {
            text.push_str(&format!(",\"voices\":{}", quoted(voices)));
        }
        if let Some(heard) = &self.heard {
            let spans: Vec<String> = heard
                .iter()
                .map(|[a, b]| format!("[{},{}]", js_json_number(*a), js_json_number(*b)))
                .collect();
            text.push_str(&format!(",\"heard\":[{}]", spans.join(",")));
            if let Some(rough) = self.rough.as_deref().filter(|one| !one.is_empty()) {
                text.push_str(&format!(",\"rough\":{}", quoted(rough)));
            }
        }
        text.push('}');
        text
    }

    /// The voices Scribe heard (distinct speakers).
    pub fn voice_count(&self) -> usize {
        self.words
            .iter()
            .filter_map(|word| word.speaker.as_deref())
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    }
}

/// Whether `heard` (None: the whole file) has Scribe's words for every range (seconds) in `uses` (`hearsAll`).
pub fn hears_all(heard: Option<&[[f64; 2]]>, uses: &[[f64; 2]]) -> bool {
    let Some(heard) = heard else {
        return true;
    };
    let joined = crate::spans::heard(heard.to_vec(), HEARD_GAP);
    uses.iter().all(|[from, to]| {
        // Only the last span starting before this use can cover it.
        let n = joined.partition_point(|[a, _]| *from >= a - HEARD_SLACK);
        to - from <= 2. * HEARD_SLACK
            || n.checked_sub(1)
                .and_then(|i| joined.get(i))
                .is_some_and(|[_, b]| *to <= b + HEARD_SLACK)
    })
}

/// The rate a file of `seconds` is sent at so it fits in one request: 32 kbps up to ~2 h 39 min, less for longer
/// files, down to 8 kbps; None for a file too long even for that.
pub fn whole_bitrate(seconds: f64, max_bytes: u64) -> Option<u32> {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let fits = ((max_bytes as f64 * HEADROOM * 8.0) / seconds.max(1.0) / 1000.0).floor() as i64;
    if fits < i64::from(MIN_WHOLE_KBPS) {
        return None;
    }
    Some(KBPS.min(u32::try_from(fits).unwrap_or(KBPS)))
}

/// Seconds as hours and minutes ("2 h 5 min", "40 min").
pub fn hours(seconds: f64) -> String {
    #[allow(clippy::cast_possible_truncation)]
    let minutes = (seconds / 60.0).round() as i64;
    if minutes >= 60 {
        format!("{} h {} min", minutes / 60, minutes % 60)
    } else {
        format!("{minutes} min")
    }
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

fn fixed3(value: f64) -> String {
    format!("{value:.3}")
}

/// The share of words' letters outside the Latin script (a Latin-script recording heard as gibberish is mostly not).
pub fn garbled_share(words: &[Word]) -> f64 {
    let mut letters = 0_u64;
    let mut other = 0_u64;
    let mut buffer = [0_u8; 4];
    for word in words {
        for char in word.text.chars() {
            let one = char.encode_utf8(&mut buffer);
            if !LETTER.is(one) {
                continue;
            }
            letters += 1;
            if !LATIN.is(one) {
                other += 1;
            }
        }
    }
    if letters < 20 {
        0.0
    } else {
        other as f64 / letters as f64
    }
}

/// A part of a very long file: the stretch it speaks for (`core`) and what's sent (`from`–`to`, with context).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Piece {
    pub core_from: f64,
    pub core_to: f64,
    pub from: f64,
    pub to: f64,
}

/// A file of `seconds` cut into even parts of at most `size` seconds, each with `CONTEXT` either side.
pub fn plan(seconds: f64, size: f64) -> Vec<Piece> {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let count = ((seconds / size).ceil() as usize).max(1);
    (0..count)
        .map(|index| {
            let core_from = (seconds * index as f64) / count as f64;
            let core_to = (seconds * (index + 1) as f64) / count as f64;
            Piece {
                core_from,
                core_to,
                from: (core_from - CONTEXT).max(0.0),
                to: (core_to + CONTEXT).min(seconds),
            }
        })
        .collect()
}

/// A word as compared across transcripts: lower case, letters and digits only.
pub fn normal(text: &str) -> String {
    let lower = text.to_lowercase();
    match NOT_WORD.as_ref() {
        Some(pattern) => pattern.replace_all(&lower, "").into_owned(),
        None => lower,
    }
}

/// A cell of a table, 0 past its end.
fn cell<T: Copy + Default>(table: &[T], at: usize) -> T {
    table.get(at).copied().unwrap_or_default()
}

/// Sets a cell of a table (nothing past its end).
fn put<T>(table: &mut [T], at: usize, value: T) {
    if let Some(slot) = table.get_mut(at) {
        *slot = value;
    }
}

/// Whether two words are the same real word.
fn same(a: &[String], i: usize, b: &[String], j: usize) -> bool {
    match (a.get(i), b.get(j)) {
        (Some(x), Some(y)) => x == y && !x.is_empty(),
        _ => false,
    }
}

/// The longest common subsequence of two short lists: pairs of indexes in order, runs of two or more only.
fn matched(a: &[String], b: &[String]) -> Vec<(usize, usize)> {
    let width = b.len() + 1;
    let mut table = vec![0_usize; (a.len() + 1) * width];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            let value = if same(a, i, b, j) {
                cell(&table, (i + 1) * width + j + 1) + 1
            } else {
                cell(&table, (i + 1) * width + j).max(cell(&table, i * width + j + 1))
            };
            put(&mut table, i * width + j, value);
        }
    }
    let mut pairs = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if same(a, i, b, j) {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if cell(&table, (i + 1) * width + j) >= cell(&table, i * width + j + 1) {
            i += 1;
        } else {
            j += 1;
        }
    }
    let kept: Vec<(usize, usize)> = pairs
        .iter()
        .enumerate()
        .filter(|(at, (x, y))| {
            let prev = at.checked_sub(1).and_then(|before| pairs.get(before));
            let next = pairs.get(at + 1);
            prev.is_some_and(|(px, py)| px + 1 == *x && py + 1 == *y)
                || next.is_some_and(|(nx, ny)| *nx == x + 1 && *ny == y + 1)
        })
        .map(|(_, pair)| *pair)
        .collect();
    kept
}

/// The parts' words as one transcript: neighbours hand over at a word both heard at the same moment (the one nearest
/// the seam), so no word is lost or heard twice; with no such word, at the seam itself.
pub fn join(pieces: &[Piece], heard: &[Vec<Word>]) -> Vec<Word> {
    let mut first: Vec<usize> = vec![0; heard.len()];
    let mut last: Vec<usize> = heard.iter().map(Vec::len).collect();
    for (index, (left, right)) in heard.iter().zip(heard.iter().skip(1)).enumerate() {
        let Some(seam) = pieces.get(index).map(|piece| piece.core_to) else {
            continue;
        };
        let near = CONTEXT + 0.2;
        let left_at: Vec<(usize, &Word)> = left
            .iter()
            .enumerate()
            .filter(|(_, word)| word.end >= seam - near)
            .collect();
        let right_at: Vec<(usize, &Word)> = right
            .iter()
            .enumerate()
            .filter(|(_, word)| word.start <= seam + near)
            .collect();
        let pairs: Vec<(usize, &Word, usize, &Word)> = matched(
            &left_at
                .iter()
                .map(|(_, word)| normal(&word.text))
                .collect::<Vec<_>>(),
            &right_at
                .iter()
                .map(|(_, word)| normal(&word.text))
                .collect::<Vec<_>>(),
        )
        .into_iter()
        .filter_map(|(a, b)| {
            let (at_left, word_left) = left_at.get(a)?;
            let (at_right, word_right) = right_at.get(b)?;
            Some((*at_left, *word_left, *at_right, *word_right))
        })
        .filter(|(_, a, _, b)| !normal(&a.text).is_empty() && (a.start - b.start).abs() <= 0.8)
        .collect();
        let middle = |a: &Word, b: &Word| ((a.end + b.end) / 2.0 - seam).abs();
        let best = pairs.iter().copied().reduce(|best, pair| {
            if middle(pair.1, pair.3) < middle(best.1, best.3) {
                pair
            } else {
                best
            }
        });
        if let Some((a, _, b, _)) = best {
            put(&mut last, index, a + 1);
            put(&mut first, index + 1, b + 1);
        } else {
            let before = |word: &Word| (word.start + word.end) / 2.0 < seam;
            put(
                &mut last,
                index,
                left.iter().filter(|word| before(word)).count(),
            );
            put(
                &mut first,
                index + 1,
                right.iter().filter(|word| before(word)).count(),
            );
        }
    }
    let mut words = Vec::new();
    for (index, piece) in heard.iter().enumerate() {
        let from_here = cell(&first, index);
        let to = cell(&last, index).max(from_here).min(piece.len());
        let from = from_here.min(to);
        words.extend(piece.iter().take(to).skip(from).cloned());
    }
    words
}

/// The parts' sound events as one transcript: each belongs to the part whose core its middle falls in.
pub fn join_events(pieces: &[Piece], heard: &[Vec<SoundEvent>]) -> Vec<SoundEvent> {
    let mut out: Vec<SoundEvent> = pieces
        .iter()
        .enumerate()
        .flat_map(|(index, piece)| {
            heard
                .get(index)
                .into_iter()
                .flatten()
                .filter(move |event| {
                    let middle = (event.start + event.end) / 2.0;
                    middle >= piece.core_from
                        && if index + 1 == pieces.len() {
                            middle <= piece.core_to
                        } else {
                            middle < piece.core_to
                        }
                })
                .cloned()
        })
        .collect();
    out.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.end.total_cmp(&b.end)));
    out
}

/// Two long word lists lined up: the longest common subsequence within a band around the diagonal. Pairs of indexes,
/// in order (`aligned`).
pub fn aligned(a: &[String], b: &[String]) -> Vec<(usize, usize)> {
    let n = a.len();
    let m = b.len();
    if n == 0 || m == 0 {
        return Vec::new();
    }
    let band = 400_usize.max(n.abs_diff(m) + 200);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let centre = |i: usize| ((i as f64 * m as f64) / n as f64).round() as usize;
    let lo = |i: usize| centre(i).saturating_sub(band);
    let hi = |i: usize| m.min(centre(i) + band);
    let width = 2 * band + 2;
    let mut moves = vec![0_u8; (n + 1) * width];
    let mut previous = vec![0_i64; width];
    let mut current = vec![0_i64; width];
    let at = |row: &[i64], i: usize, j: usize| -> i64 {
        if j < lo(i) || j > hi(i) {
            -1
        } else {
            row.get(j - lo(i)).copied().unwrap_or(-1)
        }
    };
    for i in 1..=n {
        current.fill(0);
        for j in lo(i)..=hi(i) {
            let mut best = -1_i64;
            let mut step = 0_u8;
            if j > 0 && same(a, i - 1, b, j - 1) {
                let diagonal = at(&previous, i - 1, j - 1);
                if diagonal >= 0 {
                    best = diagonal + 1;
                    step = 1;
                }
            }
            let up = at(&previous, i - 1, j);
            if up > best {
                best = up;
                step = 2;
            }
            let left = if j > lo(i) {
                current.get(j - 1 - lo(i)).copied().unwrap_or(-1)
            } else {
                -1
            };
            if left > best {
                best = left;
                step = 3;
            }
            put(&mut current, j - lo(i), best.max(0));
            put(&mut moves, i * width + (j - lo(i)), step);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    let mut pairs = Vec::new();
    let mut i = n;
    let mut j = m.min(hi(n));
    while i > 0 && j >= lo(i) {
        let step = cell(&moves, i * width + (j - lo(i)));
        if step == 1 {
            pairs.push((i - 1, j - 1));
            i -= 1;
            j -= 1;
        } else if step == 3 {
            if j == 0 {
                break;
            }
            j -= 1;
        } else {
            i -= 1;
        }
    }
    pairs.reverse();
    pairs
}

/// Scribe's answer: spoken words, and the non-speech sounds it tagged (`parseScribe`).
pub fn parse_scribe(value: &Value) -> Result<Transcript, String> {
    let items = value
        .array("words")
        .ok_or("the transcription service returned no words")?;
    let mut words = Vec::new();
    let mut events = Vec::new();
    for item in items {
        let (Some(start), Some(end)) = (item.number("start"), item.number("end")) else {
            continue;
        };
        let Some(text) = item.string("text") else {
            continue;
        };
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let (word_start, word_end) = (start.max(0.0), end.max(start));
        let kind = item.text("type");
        if kind == "audio_event" {
            let label = text
                .strip_prefix('(')
                .and_then(|rest| rest.strip_suffix(')'))
                .unwrap_or(text)
                .trim();
            if !label.is_empty() {
                events.push(SoundEvent {
                    start: word_start,
                    end: word_end,
                    label: label.to_owned(),
                });
            }
            continue;
        }
        if kind != "word" {
            continue;
        }
        let confidence = item
            .number("confidence")
            .or_else(|| item.number("logprob").map(f64::exp))
            .filter(|one| one.is_finite())
            .map(|one| one.clamp(0.0, 1.0));
        words.push(Word {
            text: text.to_owned(),
            start: word_start,
            end: word_end,
            speaker: item.owned_string("speaker_id"),
            confidence,
        });
    }
    Ok(Transcript {
        model: MODEL.to_owned(),
        language: value.owned_string("language_code"),
        words,
        events,
        ..Transcript::default()
    })
}

// ── How the relay can answer ────────────────────────────────────────────────

/// Every way hearing a file can fail, each with its words.
#[derive(Clone, Debug, PartialEq)]
pub enum AskError {
    /// The relay or Scribe is busy (a 429 that isn't the day's allowance): asked again.
    Busy(String),
    /// Cloudflare's gateway answered instead of the relay: asked again.
    Gateway { status: u16, message: String },
    /// The relay couldn't be reached: asked again, as the gateway is.
    Unreachable(String),
    /// The relay didn't answer in time: asked again, as the gateway is.
    TimedOut(String),
    /// The day's transcription allowance is used up.
    Allowance(String),
    /// More audio than the relay takes in one request.
    TooLong { bytes: u64, message: String },
    /// Scribe refused the case's names: asked once without them.
    NamesRefused { status: u16, message: String },
    /// Any other answer that isn't words.
    Refused { status: u16, message: String },
    /// The relay answered 200 with something that isn't Scribe's words.
    Unreadable(String),
    /// FFmpeg couldn't make the audio to send.
    Audio(String),
    /// The transcript couldn't be written.
    Unwritable(String),
    /// The relay can't hear a recording by link: sent in one request instead.
    JobsUnavailable(String),
    /// Scribe said a recording heard by link failed.
    JobFailed(String),
}

impl AskError {
    pub fn message(&self) -> &str {
        match self {
            Self::Busy(message)
            | Self::Unreachable(message)
            | Self::TimedOut(message)
            | Self::Allowance(message)
            | Self::Unreadable(message)
            | Self::Audio(message)
            | Self::Unwritable(message)
            | Self::JobsUnavailable(message)
            | Self::JobFailed(message)
            | Self::Gateway { message, .. }
            | Self::TooLong { message, .. }
            | Self::NamesRefused { message, .. }
            | Self::Refused { message, .. } => message,
        }
    }

    /// Whether asking again later could answer differently.
    pub fn temporary(&self) -> bool {
        match self {
            Self::Busy(_)
            | Self::Gateway { .. }
            | Self::Unreachable(_)
            | Self::TimedOut(_)
            | Self::JobFailed(_) => true,
            Self::Refused { status, .. } => {
                crate::service::kind_of_status(*status) == crate::service::Kind::Temporary
            }
            _ => false,
        }
    }

    fn gateway_like(&self) -> bool {
        matches!(
            self,
            Self::Gateway { .. } | Self::Unreachable(_) | Self::TimedOut(_)
        )
    }
}

impl std::fmt::Display for AskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

/// How transcription waits and how much it sends at once; tests make them short.
#[derive(Clone, Debug)]
pub struct Timing {
    /// The longest Scribe hears in one hearing; a longer file is heard in parts this long at most.
    pub longest: f64,
    /// The relay's limit for one request.
    pub relay_max_bytes: u64,
    /// How long one request may take before it's abandoned and asked again.
    pub request_timeout: Duration,
    /// Waits before each new try of a busy relay (429): 15, 30, then 60 s, six times in all.
    pub busy: Vec<Duration>,
    /// Waits before each new try past the gateway or a dropped connection: 20 and 60 s.
    pub gateway: Vec<Duration>,
    /// Files longer than this (seconds) are heard by link.
    pub jobs_longer_than: f64,
    /// How often a job's result is asked for.
    pub poll_every: Duration,
    /// How long a job may take before it's given up.
    pub deadline: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        let secs = Duration::from_secs;
        Self {
            longest: 9.5 * 3600.0,
            relay_max_bytes: RELAY_MAX_BYTES,
            request_timeout: secs(30 * 60),
            busy: vec![secs(15), secs(30), secs(60), secs(60), secs(60), secs(60)],
            gateway: vec![secs(20), secs(60)],
            jobs_longer_than: 20.0 * 60.0,
            poll_every: secs(15),
            deadline: secs(4 * 3600),
        }
    }
}

impl Timing {
    /// The same number of tries, without the waits.
    pub fn instant() -> Self {
        Self {
            busy: vec![Duration::ZERO; 6],
            gateway: vec![Duration::ZERO; 2],
            ..Self::default()
        }
    }
}

/// What the relay said went wrong: its `error`, Scribe's `detail.message`, else the body.
fn said(body: &str) -> String {
    let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    if let Some(error) = value.string("error") {
        return error.to_owned();
    }
    if let Some(message) = value.pointer("/detail/message").and_then(Value::as_str) {
        return message.to_owned();
    }
    body.trim().to_owned()
}

/// What a status that isn't an answer means.
fn refusal_of(status: u16, body: &str, bytes: u64, with_names: bool) -> AskError {
    let message = format!("transcription failed ({status}): {}", said(body));
    if (status == 400 || status == 422) && with_names {
        let gist: String = body.trim().chars().take(200).collect();
        return AskError::NamesRefused {
            status,
            message: format!("{status}: {gist}"),
        };
    }
    if GATEWAY.contains(&status) {
        return AskError::Gateway { status, message };
    }
    if status == 429 {
        return if DAILY_REFUSAL.is(body) {
            AskError::Allowance(message)
        } else {
            AskError::Busy(message)
        };
    }
    if status == 413 {
        return AskError::TooLong { bytes, message };
    }
    AskError::Refused { status, message }
}

fn reached(error: ServiceError) -> AskError {
    match error {
        ServiceError::TimedOut { message, .. } => AskError::TimedOut(message),
        other => AskError::Unreachable(other.message().to_owned()),
    }
}

const SERVICE: &str = "the transcription relay";

/// One request to the relay with this Edit's sign-in.
async fn relay_request(
    app: &App,
    method: Method,
    route: &str,
    content_type: Option<&'static str>,
    body: Option<Vec<u8>>,
    timeout: Duration,
) -> Result<crate::service::Answer, AskError> {
    let mut headers = app
        .relay
        .signed_headers()
        .await
        .map_err(AskError::Unreachable)?;
    if let Some(kind) = content_type {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static(kind));
    }
    let asked = crate::service::request(
        &app.relay.http(),
        SERVICE,
        method,
        &format!("{}{route}", app.relay.url()),
        headers,
        body,
        timeout,
    )
    .await;
    match asked {
        Ok(answer) => {
            app.relay.note_answered();
            Ok(answer)
        }
        Err(error) => {
            app.relay.note_unreachable(error.message());
            Err(reached(error))
        }
    }
}

fn scribe_of(body: &[u8]) -> Result<Transcript, AskError> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|error| AskError::Unreadable(format!("Scribe's answer: {error}")))?;
    let Some(items) = value.array("words") else {
        return Err(AskError::Unreadable(
            "Scribe's answer: it has no words list".to_owned(),
        ));
    };
    if items.iter().any(|item| item.string("type").is_none()) {
        return Err(AskError::Unreadable(
            "Scribe's answer: a word without its type".to_owned(),
        ));
    }
    parse_scribe(&value).map_err(AskError::Unreadable)
}

/// One request: `audio` with the names to listen for.
async fn ask_once(
    app: &App,
    timing: &Timing,
    audio: &Path,
    names: &[String],
    again: bool,
) -> Result<Transcript, AskError> {
    let mut query: Vec<String> = names
        .iter()
        .map(|name| format!("keyterm={}", crate::cloud_media::encode_component(name)))
        .collect();
    if again {
        query.push("again=1".to_owned());
    }
    let route = if query.is_empty() {
        "/v1/transcribe".to_owned()
    } else {
        format!("/v1/transcribe?{}", query.join("&"))
    };
    let body = {
        let audio = audio.to_path_buf();
        crate::spawn_blocking(move || std::fs::read(audio))
            .await
            .map_err(|error| AskError::Audio(error.to_string()))?
            .map_err(|error| AskError::Audio(format!("reading the audio to send: {error}")))?
    };
    let bytes = u64::try_from(body.len()).unwrap_or(u64::MAX);
    let answer = relay_request(
        app,
        Method::POST,
        &route,
        Some("audio/ogg"),
        Some(body),
        timing.request_timeout,
    )
    .await?;
    if answer.status == 200 {
        return scribe_of(&answer.body);
    }
    Err(refusal_of(
        answer.status,
        &answer.text(),
        bytes,
        !names.is_empty(),
    ))
}

/// `ask_once` asked again as the retry policy says: busy up to `busy`'s tries, the gateway up to `gateway`'s.
async fn hear_with(
    app: &App,
    timing: &Timing,
    audio: &Path,
    names: &[String],
    again: bool,
) -> Result<Transcript, AskError> {
    let mut gateway_tries = 0;
    loop {
        let mut busy_tries = 0;
        let answer = loop {
            match ask_once(app, timing, audio, names, again).await {
                Err(AskError::Busy(message)) if busy_tries < timing.busy.len() => {
                    let wait = timing.busy.get(busy_tries).copied().unwrap_or_default();
                    busy_tries += 1;
                    diag::warn!(
                        "media",
                        "transcription busy (429): asking again in {} s",
                        wait.as_secs_f64().round()
                    );
                    let _ = message;
                    tokio::time::sleep(wait).await;
                }
                other => break other,
            }
        };
        match answer {
            Err(error) if error.gateway_like() && gateway_tries < timing.gateway.len() => {
                let wait = timing
                    .gateway
                    .get(gateway_tries)
                    .copied()
                    .unwrap_or_default();
                gateway_tries += 1;
                let said = match &error {
                    AskError::Gateway { status, .. } => format!(
                        "transcription answered {status} at the gateway: asking again in {} s",
                        wait.as_secs_f64().round()
                    ),
                    other => format!(
                        "{}: asking again in {} s",
                        other.message(),
                        wait.as_secs_f64().round()
                    ),
                };
                diag::warn("media", &said);
                tokio::time::sleep(wait).await;
            }
            other => return other,
        }
    }
}

/// `audio` heard with the case's names; names Scribe refuses are dropped and it's asked once without them.
async fn ask(
    app: &App,
    timing: &Timing,
    audio: &Path,
    keyterms: &[String],
    again: bool,
) -> Result<Transcript, AskError> {
    match hear_with(app, timing, audio, keyterms, again).await {
        Err(AskError::NamesRefused { message, .. }) => {
            diag::warn!(
                "media",
                "transcription refused the case's names ({message}); asking without them"
            );
            match hear_with(app, timing, audio, &[], again).await {
                Err(AskError::NamesRefused { status, message }) => Err(AskError::Refused {
                    status,
                    message: format!("transcription failed ({message})"),
                }),
                other => other,
            }
        }
        other => other,
    }
}

/// `path` with its extension replaced by `extension` (paths.ts `withExtension`).
pub fn with_extension(path: &Path, extension: &str) -> PathBuf {
    let stem = path
        .file_stem()
        .map(|one| one.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = if extension.is_empty() {
        stem
    } else {
        format!("{stem}.{extension}")
    };
    path.with_file_name(name)
}

/// What a hearing answers, kept in `file` once heard with `tag` (what it must match to be used again), so a later run
/// reads it rather than paying for it again (`saved`).
async fn saved<F>(file: &Path, tag: &str, hear: F) -> Result<Transcript, AskError>
where
    F: std::future::Future<Output = Result<Transcript, AskError>>,
{
    let kept = crate::files::optional_json::<Value>(file)
        .filter(|found| found.string("tag") == Some(tag))
        .and_then(|found| found.get("transcript").and_then(Transcript::from_json));
    if let Some(kept) = kept {
        return Ok(kept);
    }
    let _paid = crate::paid::enter().await;
    let transcript = hear.await?;
    let written: Value = json!({
        "tag": tag,
        "transcript": serde_json::from_str::<Value>(&transcript.serialize()).unwrap_or(Value::Null),
    });
    let _ = crate::files::ensure_parent(file);
    if let Err(error) = crate::files::write_atomic(file, written.to_string().as_bytes()) {
        diag::warn!(
            "media",
            "keeping what was heard in {}: {error}",
            file.display()
        );
    }
    Ok(transcript)
}

pub(crate) fn speech_input(source: &str) -> Vec<String> {
    let mut input = crate::process::input_options(Path::new(source));
    input.extend(["-i", source, "-map", "0:a:0"].map(str::to_owned));
    input
}

/// Mono 16 kHz Opus for both transcription and speaker recognition.
fn opus(kbps: u32) -> [String; 10] {
    [
        "-ac",
        "1",
        "-ar",
        "16000",
        "-c:a",
        "libopus",
        "-b:a",
        &format!("{kbps}k"),
        "-application",
        "voip",
    ]
    .map(str::to_owned)
}

pub(crate) fn speech_command(input: Vec<String>, out: &Path, kbps: u32) -> Vec<String> {
    let mut argv = crate::process::ffmpeg_argv(&["-hide_banner", "-loglevel", "error", "-y"]);
    argv.extend(input);
    argv.extend(opus(kbps));
    argv.push(out.to_string_lossy().into_owned());
    argv
}

/// Remove an incomplete recording on failure.
fn encode(input: Vec<String>, out: &Path, failure: &str, kbps: u32) -> Result<(), AskError> {
    let argv = speech_command(input, out, kbps);
    let done = crate::process::run(&argv, Duration::from_secs(6 * 3600));
    let failed = match done {
        Ok(done) if done.status.success() => return Ok(()),
        Ok(done) => crate::process::last_line(&done.stderr_text(), "FFmpeg failed"),
        Err(error) => error.to_string(),
    };
    let _ = std::fs::remove_file(out);
    Err(AskError::Audio(format!(
        "{failure}: {}",
        diag::gist(&failed, 300)
    )))
}

async fn encode_async(
    input: Vec<String>,
    out: PathBuf,
    failure: &'static str,
    kbps: u32,
) -> Result<(), AskError> {
    crate::spawn_blocking(move || encode(input, &out, failure, kbps))
        .await
        .map_err(|error| AskError::Audio(error.to_string()))?
}

/// How long a file is, in seconds (0 when it can't be read).
pub fn seconds_of(path: &Path) -> f64 {
    edit_engine::media::probe(path)
        .map(|probe| probe.duration)
        .ok()
        .filter(|seconds| seconds.is_finite())
        .unwrap_or(0.0)
}

/// `seconds_of` off the async workers.
pub async fn seconds(path: &Path) -> f64 {
    let path = path.to_path_buf();
    crate::blocking_default(move || seconds_of(&path)).await
}

pub use crate::ids::uuid;

fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

/// A file removed when it goes out of scope, whatever happened.
struct Temporary(PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// ── Heard by link ───────────────────────────────────────────────────────────

/// Whether the relay hears recordings by link (its /health says `jobs`).
async fn jobs_available(app: &App) -> bool {
    let Ok(answer) = relay_request(
        app,
        Method::GET,
        "/health",
        None,
        None,
        Duration::from_secs(20),
    )
    .await
    else {
        return false;
    };
    answer.status == 200
        && serde_json::from_slice::<Value>(&answer.body)
            .ok()
            .and_then(|health| health.boolean("jobs"))
            == Some(true)
}

async fn start_job(
    app: &App,
    key: &str,
    keyterms: &[String],
    again: bool,
) -> Result<(String, String), AskError> {
    let mut body = json!({ "key": key, "again": again });
    if !keyterms.is_empty() {
        body.put_if_object("keyterms", json!(keyterms));
    }
    let answer = relay_request(
        app,
        Method::POST,
        "/v1/transcribe/jobs",
        Some("application/json"),
        Some(body.to_string().into_bytes()),
        Duration::from_secs(120),
    )
    .await?;
    if answer.status == 200 || answer.status == 202 {
        let value: Value = serde_json::from_slice(&answer.body)
            .map_err(|error| AskError::Unreadable(format!("{SERVICE}'s answer: {error}")))?;
        let id = value.string("id");
        let request = value.string("request");
        return match (id, request) {
            (Some(id), Some(request)) => Ok((id.to_owned(), request.to_owned())),
            _ => Err(AskError::Unreadable(format!(
                "{SERVICE}'s answer: no id or request"
            ))),
        };
    }
    let text = answer.text();
    if answer.status == 429 || GATEWAY.contains(&answer.status) {
        return Err(refusal_of(answer.status, &text, 0, false));
    }
    Err(AskError::JobsUnavailable(format!(
        "{}: {}",
        answer.status,
        said(&text)
    )))
}

/// The job's transcript once Scribe has it; None while it's still hearing.
async fn poll_job(app: &App, job: &Value) -> Result<Option<Transcript>, AskError> {
    let field = |name: &str| job.text(name);
    let route = format!(
        "/v1/transcribe/jobs/{}?request={}&key={}",
        crate::cloud_media::encode_component(field("id")),
        crate::cloud_media::encode_component(field("request")),
        crate::cloud_media::encode_component(field("key")),
    );
    let answer = relay_request(
        app,
        Method::GET,
        &route,
        None,
        None,
        Duration::from_secs(120),
    )
    .await?;
    let text = answer.text();
    if answer.status == 202 {
        return Ok(None);
    }
    if answer.status == 502 && COULDNT_HEAR.is(&text) {
        return Err(AskError::JobFailed(said(&text)));
    }
    if answer.status != 200 {
        return Err(refusal_of(answer.status, &text, 0, false));
    }
    scribe_of(&answer.body).map(Some)
}

/// `audio` (`seconds` long) heard by link, kept as `file`; `JobsUnavailable` when the relay can't.
#[allow(clippy::too_many_arguments)]
async fn job_hearing(
    app: &App,
    timing: &Timing,
    source: &str,
    audio: &Path,
    seconds: f64,
    file: &Path,
    keyterms: &[String],
    again: bool,
) -> Result<Transcript, AskError> {
    #[allow(clippy::cast_possible_truncation)]
    let tag = std::iter::once((seconds.round() as i64).to_string())
        .chain(keyterms.iter().cloned())
        .join_text("|");
    let now = crate::files::now_ms();
    let kept = crate::files::optional_json::<Value>(file).filter(|job| {
        ["id", "request", "key", "tag"]
            .iter()
            .all(|field| job.get(*field).and_then(Value::as_str).is_some())
            && job.number("at").is_some()
    });
    let job = match kept {
        Some(job)
            if job.string("tag") == Some(tag.as_str())
                && now.saturating_sub(job.number_or_zero("at") as u64) < JOB_KEPT_MS =>
        {
            diag::info!(
                "media",
                "{source}: carrying on its hearing by link (job {})",
                job.text("id")
            );
            job
        }
        _ => {
            if !jobs_available(app).await {
                return Err(AskError::JobsUnavailable(
                    "its /health has no jobs".to_owned(),
                ));
            }
            let key = format!("edit/transcribe/{}.ogg", uuid());
            app.cloud
                .upload_file(audio, &key, None, None)
                .await
                .map_err(|error| {
                    AskError::Unreachable(format!(
                        "putting the recording in the cloud: {}",
                        error.message()
                    ))
                })?;
            let (id, request) = start_job(app, &key, keyterms, again).await?;
            let job = json!({ "id": id, "request": request, "key": key, "tag": tag, "at": now });
            if let Err(error) = crate::files::write_atomic(file, job.to_string().as_bytes()) {
                diag::warn!("media", "keeping its job in {}: {error}", file.display());
            }
            diag::info!(
                "media",
                "{source}: heard by link ({}, job {id})",
                hours(seconds)
            );
            job
        }
    };
    let began = Instant::now();
    let forget = || {
        let _ = std::fs::remove_file(file);
    };
    loop {
        if began.elapsed() > timing.deadline {
            forget();
            return Err(AskError::TimedOut(format!(
                "its hearing by link didn't finish within {} min",
                (timing.deadline.as_secs_f64() / 60.0).round()
            )));
        }
        match poll_job(app, &job).await {
            Ok(Some(heard)) => {
                forget();
                return Ok(heard);
            }
            Ok(None) => {}
            Err(failed @ AskError::JobFailed(_)) => {
                forget();
                return Err(failed);
            }
            Err(failed) if failed.temporary() => {
                diag::warn!(
                    "media",
                    "{source}: asking for its hearing by link: {}; asking again",
                    failed.message()
                );
            }
            Err(failed) => {
                forget();
                return Err(failed);
            }
        }
        tokio::time::sleep(timing.poll_every).await;
    }
}

/// `audio` (`seconds` long) in one hearing: by link when it's long, else in one request at the rate that fits.
#[allow(clippy::too_many_arguments)]
async fn hear_once(
    app: &App,
    timing: &Timing,
    source: &str,
    audio: &Path,
    seconds: f64,
    target: &Path,
    keyterms: &[String],
    again: bool,
) -> Result<Transcript, AskError> {
    if seconds > timing.jobs_longer_than {
        match job_hearing(
            app,
            timing,
            source,
            audio,
            seconds,
            &with_extension(target, "job.json"),
            keyterms,
            again,
        )
        .await
        {
            Ok(heard) => return Ok(heard),
            Err(AskError::JobsUnavailable(why)) => diag::info!(
                "media",
                "{source}: the relay can't hear it by link ({why}); sending it in one request"
            ),
            Err(other) => return Err(other),
        }
    }
    let max_bytes = timing.relay_max_bytes;
    if file_size(audio) <= max_bytes {
        return ask(app, timing, audio, keyterms, again).await;
    }
    let Some(kbps) = whole_bitrate(seconds, max_bytes) else {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        return Err(AskError::TooLong {
            bytes: ((seconds * f64::from(KBPS) * 1000.0) / 8.0).round() as u64,
            message: format!("{} is too long to hear in one request", hours(seconds)),
        });
    };
    let smaller = with_extension(target, "smaller.ogg");
    let _gone = Temporary(smaller.clone());
    let mut rate = kbps;
    let mut bytes = 0;
    for _ in 0..2 {
        encode_async(
            vec!["-i".to_owned(), audio.to_string_lossy().into_owned()],
            smaller.clone(),
            "could not make the audio smaller",
            rate,
        )
        .await?;
        bytes = file_size(&smaller);
        if bytes <= max_bytes {
            break;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            rate = ((f64::from(rate) * max_bytes as f64 * 0.95) / bytes as f64).floor() as u32;
        }
        if rate < MIN_WHOLE_KBPS {
            break;
        }
    }
    if bytes > max_bytes {
        return Err(AskError::TooLong {
            bytes,
            message: format!(
                "{} is {bytes} bytes even at {kbps} kbps, more than the relay's {max_bytes}",
                hours(seconds)
            ),
        });
    }
    diag::info!(
        "media",
        "{source}: sent at {rate} kbps ({}: at {KBPS} kbps it's more than one request takes)",
        hours(seconds)
    );
    ask(app, timing, &smaller, keyterms, again).await
}

/// `hear_once`, and heard again without the case's names when it came back as gibberish with them.
#[allow(clippy::too_many_arguments)]
async fn hear_clear(
    app: &App,
    timing: &Timing,
    source: &str,
    audio: &Path,
    seconds: f64,
    target: &Path,
    keyterms: &[String],
    again: bool,
) -> Result<Transcript, AskError> {
    let heard = hear_once(app, timing, source, audio, seconds, target, keyterms, again).await?;
    if keyterms.is_empty() || garbled_share(&heard.words) < 0.2 {
        return Ok(heard);
    }
    let plain = hear_once(app, timing, source, audio, seconds, target, &[], false).await?;
    let clear = garbled_share(&plain.words) < garbled_share(&heard.words);
    diag::warn!(
        "media",
        "{source}: came back garbled with the case's names; heard again without them{}",
        if clear {
            ""
        } else {
            ", still garbled: kept as first heard"
        }
    );
    Ok(if clear { plain } else { heard })
}

/// A part's words on the file's clock; with more than one part, each part's voices are its own (`2:speaker_0`).
fn shifted(words: &[Word], by: f64, part: Option<&str>) -> Vec<Word> {
    words
        .iter()
        .map(|word| Word {
            text: word.text.clone(),
            start: round3(word.start + by),
            end: round3(word.end + by),
            speaker: word.speaker.as_ref().map(|speaker| match part {
                Some(part) => format!("{part}:{speaker}"),
                None => speaker.clone(),
            }),
            confidence: word.confidence,
        })
        .collect()
}

/// `audio` heard whole, or in parts no longer than Scribe hears at once, joined where both heard the same word.
#[allow(clippy::too_many_arguments)]
async fn hear_file(
    app: &App,
    timing: &Timing,
    source: &str,
    audio: &Path,
    seconds: f64,
    target: &Path,
    keyterms: &[String],
    again: bool,
) -> Result<Transcript, AskError> {
    let tag = |length: f64| format!("{} {} {again}", fixed3(length), keyterms.join("|"));
    if seconds <= timing.longest {
        return saved(
            &with_extension(target, "heard.json"),
            &tag(seconds),
            hear_clear(app, timing, source, audio, seconds, target, keyterms, again),
        )
        .await;
    }
    let parts = plan(seconds, timing.longest);
    diag::info!(
        "media",
        "{source}: {} is longer than Scribe hears at once: heard in {} parts",
        hours(seconds),
        parts.len()
    );
    let mut heard: Vec<Option<Transcript>> = vec![None; parts.len()];
    for batch in (0..parts.len()).collect::<Vec<_>>().chunks(PARTS_AT_ONCE) {
        let runs = batch
            .iter()
            .filter_map(|index| parts.get(*index).map(|part| (index, *part)))
            .map(|(index, part)| {
                let own = with_extension(target, &format!("part-{index}.json"));
                let tag = format!("{} {}", tag(part.to - part.from), fixed3(part.from));
                async move {
                    let file = with_extension(&own, "ogg");
                    let heard = saved(&with_extension(&own, "heard.json"), &tag, async {
                        let _gone = Temporary(file.clone());
                        encode_async(
                            vec![
                                "-ss".to_owned(),
                                fixed3(part.from),
                                "-t".to_owned(),
                                fixed3(part.to - part.from),
                                "-i".to_owned(),
                                audio.to_string_lossy().into_owned(),
                            ],
                            file.clone(),
                            "could not cut the audio",
                            KBPS,
                        )
                        .await?;
                        hear_clear(
                            app,
                            timing,
                            source,
                            &file,
                            part.to - part.from,
                            &own,
                            keyterms,
                            again,
                        )
                        .await
                    })
                    .await;
                    (*index, heard)
                }
            });
        for (index, one) in futures_util::future::join_all(runs).await {
            put(&mut heard, index, Some(one?));
        }
    }
    let heard: Vec<Transcript> = heard.into_iter().flatten().collect();
    let words = join(
        &parts,
        &heard
            .iter()
            .enumerate()
            .zip(&parts)
            .map(|((index, part), piece)| {
                shifted(&part.words, piece.from, Some(&(index + 1).to_string()))
            })
            .collect::<Vec<_>>(),
    );
    let events = join_events(
        &parts,
        &heard
            .iter()
            .zip(&parts)
            .map(|(part, piece)| {
                part.events
                    .iter()
                    .map(|event| SoundEvent {
                        start: round3(event.start + piece.from),
                        end: round3(event.end + piece.from),
                        label: event.label.clone(),
                    })
                    .collect()
            })
            .collect::<Vec<_>>(),
    );
    let first = heard.first();
    Ok(Transcript {
        model: first.map_or_else(|| MODEL.to_owned(), |one| one.model.clone()),
        language: first.and_then(|one| one.language.clone()),
        words,
        events,
        ..Transcript::default()
    })
}

/// What `hear_file` kept as it heard: no longer needed once the transcript is written.
fn forget_heard(target: &Path) {
    let Some(dir) = target.parent() else {
        return;
    };
    let stem = with_extension(target, "")
        .file_name()
        .map(|one| one.to_string_lossy().into_owned())
        .unwrap_or_default();
    let Ok(names) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in names.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == format!("{stem}.heard.json")
            || (name.starts_with(&format!("{stem}.part-")) && name.ends_with(".heard.json"))
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Extracts audio, sends it to the relay with the case's names to listen for (`keyterms`), writes `target`
/// (transcript JSON). `again`: a finished file heard again for the case's names; heard again, it never comes out much
/// shorter than the transcript it replaces (`transcribeFile`).
pub async fn transcribe_file(
    app: &App,
    source: &str,
    target: &Path,
    keyterms: &[String],
    again: bool,
) -> Result<(), AskError> {
    let timing = app.hearing.timing();
    let _ = crate::files::ensure_parent(target);
    let began = Instant::now();
    let audio = with_extension(target, "ogg");
    let transcript = {
        let _gone = Temporary(audio.clone());
        let input = speech_input(source);
        encode_async(input, audio.clone(), "could not extract audio", KBPS).await?;
        let seconds = seconds(&audio).await;
        let heard = hear_file(
            app, &timing, source, &audio, seconds, target, keyterms, again,
        )
        .await?;
        let how = if seconds > timing.longest {
            format!("in {} parts", plan(seconds, timing.longest).len())
        } else if seconds > timing.jobs_longer_than {
            "by link".to_owned()
        } else {
            "in one request".to_owned()
        };
        #[allow(clippy::cast_possible_truncation)]
        let took = began.elapsed().as_millis() as u64;
        log::line(&format!(
            "{} heard {} ({}) {how}{}{}: {} words, {} voices, in {}",
            log::said(Some(&heard.model)),
            log::label_of(source),
            log::clock(seconds),
            if again { ", again" } else { "" },
            if keyterms.is_empty() {
                String::new()
            } else {
                format!(", listening for {} names", keyterms.len())
            },
            log::count(heard.words.len()),
            heard.voice_count(),
            log::took(took),
        ));
        heard
    };
    if again {
        let before = Transcript::read(target)
            .and_then(|kept| kept.words.last().map(|word| word.end))
            .unwrap_or(0.0);
        let now = transcript.words.last().map_or(0.0, |word| word.end);
        if before > 60.0 && now < before * 0.6 {
            return Err(AskError::Audio(format!(
                "heard again it reached only {} s of the {} s it had (the audio cut short?)",
                now.round(),
                before.round()
            )));
        }
    }
    let mut transcript = transcript;
    if !keyterms.is_empty() {
        transcript.keyterms = keyterms.to_vec();
    }
    crate::cameras::split(app, source, &mut transcript).await;
    crate::files::write_atomic(target, transcript.serialize().as_bytes())
        .map_err(|error| AskError::Unwritable(error.to_string()))?;
    forget_heard(target);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, start: f64, end: f64) -> Word {
        Word::new(text, start, end)
    }

    #[test]
    fn timed_searches_match_a_scan_across_gaps_and_overlapping_words() {
        let mut words = vec![
            word("one", 0., 0.25),
            word("two", 0.3, 0.5),
            word("three", 0.5, 1.2),
            word("four", 1., 1.4),
        ];
        for pass in 0..3 {
            if pass == 1 {
                words[2].end = 2.;
            }
            if pass == 2 {
                words.swap(1, 2);
            }
            let times = WordTimes::new(&words);
            assert_eq!(times.ordered, pass == 0);
            for a in -2..=25 {
                for b in -2..=25 {
                    let (from, to) = (f64::from(a) / 10., f64::from(b) / 10.);
                    let expected = words.iter().filter(|w| w.end > from && w.start < to);
                    assert!(times.between(from, to).eq(expected));
                    assert!(times
                        .starting(from, to)
                        .eq(words.iter().filter(|w| w.start >= from && w.start < to)));
                    let bounds = words
                        .iter()
                        .position(|w| w.start >= from)
                        .zip(words.iter().rposition(|w| w.end <= to))
                        .filter(|(first, last)| first <= last);
                    assert_eq!(times.inside(from, to), bounds);
                }
            }
        }
    }

    #[test]
    fn serializes_as_bun_writes_it() {
        let mut transcript = Transcript {
            model: MODEL.to_owned(),
            words: vec![
                Word {
                    speaker: Some("speaker_0".to_owned()),
                    confidence: Some(0.5),
                    ..word("Hi", 0.0, 1.5)
                },
                word("there", 2.0, 3.0),
            ],
            ..Transcript::default()
        };
        transcript
            .speakers
            .insert("speaker_0".to_owned(), "Officer".to_owned());
        transcript.heard = Some(vec![[0.0, 3.0]]);
        transcript.rough = Some("apple-speech".to_owned());
        assert_eq!(
            transcript.serialize(),
            r#"{"model":"scribe_v3","language":null,"words":[{"text":"Hi","start":0,"end":1.5,"speaker":"speaker_0","confidence":0.5},{"text":"there","start":2,"end":3}],"speakers":{"speaker_0":"Officer"},"heard":[[0,3]],"rough":"apple-speech"}"#
        );
        let back =
            Transcript::from_json(&serde_json::from_str(&transcript.serialize()).unwrap()).unwrap();
        assert_eq!(back, transcript);
    }

    #[test]
    fn speech_inputs_keep_network_options_scoped_to_the_requested_source() {
        let url = "https://example.test/part.mp4?key=mock";
        let net = speech_input(url);
        assert!(net.starts_with(&[
            "-protocol_whitelist".to_owned(),
            "file,pipe,http,https,tcp,tls,crypto".to_owned()
        ]));
        assert!(net.windows(2).any(|pair| pair == ["-reconnect", "1"]));
        assert!(net
            .windows(2)
            .any(|pair| pair == ["-rw_timeout", "30000000"]));
        assert!(net.ends_with(&["-i", url, "-map", "0:a:0"].map(str::to_owned)));
        let file = "a clip 🎞.mp4";
        let input = speech_input(file);
        assert_eq!(
            input,
            [
                "-protocol_whitelist",
                "file,pipe",
                "-i",
                file,
                "-map",
                "0:a:0"
            ]
        );
        assert!(crate::process::remote_options(Path::new(file)).is_empty());
        for rate in [17, 32] {
            let argv = speech_command(input.clone(), Path::new("out.ogg"), rate);
            assert!(argv.ends_with(
                &[
                    "-ac",
                    "1",
                    "-ar",
                    "16000",
                    "-c:a",
                    "libopus",
                    "-b:a",
                    &format!("{rate}k"),
                    "-application",
                    "voip",
                    "out.ogg"
                ]
                .map(str::to_owned)
            ));
        }
    }

    #[test]
    fn bitrates_fit_the_relay() {
        assert_eq!(whole_bitrate(3600.0, RELAY_MAX_BYTES), Some(32));
        assert_eq!(whole_bitrate(5.0 * 3600.0, RELAY_MAX_BYTES), Some(17));
        assert_eq!(whole_bitrate(12.0 * 3600.0, RELAY_MAX_BYTES), None);
    }

    #[test]
    fn parts_join_at_a_shared_word() {
        let pieces = plan(20.0, 10.0);
        assert_eq!(pieces.len(), 2);
        assert_eq!(pieces[0].to, 14.0);
        assert_eq!(pieces[1].from, 6.0);
        let left = vec![
            word("one", 7.0, 7.5),
            word("two", 8.0, 8.5),
            word("three", 9.8, 10.2),
            word("four", 11.0, 11.5),
        ];
        let right = vec![
            word("two", 8.05, 8.5),
            word("three", 9.85, 10.2),
            word("four", 11.0, 11.4),
            word("five", 12.0, 12.5),
        ];
        let joined: Vec<String> = join(&pieces, &[left, right])
            .into_iter()
            .map(|one| one.text)
            .collect();
        assert_eq!(joined, ["one", "two", "three", "four", "five"]);
    }

    #[test]
    fn scribe_answers_read_as_words_and_sounds() {
        let answer = json!({
            "language_code": "en",
            "words": [
                {"type": "word", "text": " Hello ", "start": 0.1, "end": 0.4, "speaker_id": "speaker_1", "logprob": 0.0},
                {"type": "spacing", "text": " ", "start": 0.4, "end": 0.5},
                {"type": "audio_event", "text": "(music)", "start": 1.0, "end": 3.0},
                {"type": "word", "text": "", "start": 3.0, "end": 3.1},
            ]
        });
        let transcript = parse_scribe(&answer).unwrap();
        assert_eq!(transcript.words.len(), 1);
        assert_eq!(transcript.words[0].text, "Hello");
        assert_eq!(transcript.words[0].confidence, Some(1.0));
        assert_eq!(transcript.events[0].label, "music");
        assert_eq!(transcript.language.as_deref(), Some("en"));
    }

    #[test]
    fn garbled_words_are_told() {
        let latin = vec![word("hello there my friend how are you", 0.0, 1.0)];
        assert_eq!(garbled_share(&latin), 0.0);
        let other = vec![word("привет как дела мой друг сегодня", 0.0, 1.0)];
        assert!(garbled_share(&other) > 0.9);
    }

    #[test]
    fn heard_stretches_cover_uses() {
        assert!(hears_all(None, &[[0.0, 100.0]]));
        let out_of_order = [[50., 65.], [3., 5.], [1., 10.], [12.25, 22.]];
        assert!(hears_all(
            Some(&out_of_order),
            &[[49.75, 65.25], [0.75, 22.25]]
        ));
        assert!(!hears_all(Some(&out_of_order), &[[1., 22.26]]));
        assert!(!hears_all(Some(&out_of_order), &[[21., 52.]]));
        assert!(!hears_all(Some(&[]), &[[0., 1.]]));
        let heard = [[10.0, 20.0], [21.0, 30.0]];
        assert!(hears_all(Some(&heard), &[[12.0, 28.0]]));
        assert!(!hears_all(Some(&heard), &[[0.0, 15.0]]));
        assert!(hears_all(Some(&heard), &[[0.0, 0.4]]));
    }

    #[test]
    fn refusals_are_told_apart() {
        assert!(matches!(
            refusal_of(429, r#"{"error":"Today's allowance is used up"}"#, 0, false),
            AskError::Allowance(_)
        ));
        assert!(matches!(
            refusal_of(429, "slow down", 0, false),
            AskError::Busy(_)
        ));
        assert!(matches!(
            refusal_of(524, "", 0, false),
            AskError::Gateway { status: 524, .. }
        ));
        assert!(matches!(
            refusal_of(422, "bad keyterm", 0, true),
            AskError::NamesRefused { .. }
        ));
        assert!(matches!(
            refusal_of(413, "", 9, false),
            AskError::TooLong { bytes: 9, .. }
        ));
        assert_eq!(
            refusal_of(400, r#"{"detail":{"message":"nope"}}"#, 0, false).message(),
            "transcription failed (400): nope"
        );
    }

    #[test]
    fn long_lists_line_up() {
        let a: Vec<String> = ["a", "b", "c", "d"]
            .iter()
            .map(|one| (*one).to_owned())
            .collect();
        let b: Vec<String> = ["a", "x", "c", "d"]
            .iter()
            .map(|one| (*one).to_owned())
            .collect();
        assert_eq!(aligned(&a, &b), vec![(0, 0), (2, 2), (3, 3)]);
    }
}
