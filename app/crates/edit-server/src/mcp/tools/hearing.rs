//! The words tools (captions_tools.ts, broll.ts `mediaTranscript`, edit_tools.ts `timelineTranscript`,
//! footage_search.ts, listen.ts): a file heard by Scribe on the agent's ask (`transcribe`), what a file says between
//! two times (`media_transcript`, phrases with who says them or word by word), the words on the timeline
//! (`read_transcript`), where phrases are said across all of a project's footage (`find_in_footage`), and what's
//! heard over a stretch of a file from its loudness and transcript (`listen`).
//! A transcript hit also carries a warning when the cached picture shows the uploader's own text.

use crate::fields::{Fields as _, ObjectField as _};
use edit_formats::JoinText as _;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use edit_core::{Media, MediaKind, Project};
use serde_json::{json, Value};

use super::common::{blocking, fixed};
use crate::hearing;
use crate::hearing_log as log;
use crate::mcp::registry::{text, Answer, ToolCall};
use crate::media::Stage;
use crate::transcribe::{hears_all, Transcript, Word, WordTimes};
use crate::App;

/// serde_json's `as_f64`.
fn number(call: &ToolCall, name: &str) -> Option<f64> {
    call.args.number(name)
}

/// A number as Rust's `{}` prints an f64 (JS `display`).
pub fn display(value: f64) -> String {
    super::project::js_number(value)
}

fn media_arg<'a>(project: &'a Project, call: &ToolCall) -> Result<&'a Media, String> {
    let id = call.string("media_id").ok_or("media_id is required")?;
    project.media(id).ok_or_else(|| format!("no media {id}"))
}

/// The agent asking to transcribe has Scribe hear the file: what's asked (`start`–`end`, else all of it) is heard
/// where it hasn't been, with the case's names; a file Scribe heard whole says so.
pub async fn transcribe(call: ToolCall) -> Answer {
    let project = call.live().await?.project;
    let media = media_arg(&project, &call)?.clone();
    if media.is_sound_effect() {
        return Err(format!(
            "{} is a sound effect; there's nothing said to transcribe",
            media.name
        )
        .into());
    }
    if !media.has_audio {
        return Err(format!("{} has no audio to transcribe", media.name).into());
    }
    let from = number(&call, "start").unwrap_or(0.0).max(0.0);
    let to = number(&call, "end")
        .unwrap_or(f64::MAX)
        .min(if media.duration > 0.0 {
            media.duration
        } else {
            f64::MAX
        });
    let asked = [
        from,
        if to == f64::MAX {
            from + 24.0 * 3600.0
        } else {
            to
        },
    ];
    if asked[1] <= asked[0] {
        return Err("the requested stretch contains no audio".into());
    }
    let status = hearing::transcribe(&call.app, &media.path, true, &[], false, false);
    if status.transcript != Stage::Ready {
        return Ok(text(format!(
            "transcript for {}: {}",
            media.name,
            serde_json::to_string(&status.transcript).unwrap_or_default()
        )));
    }
    let Some(kept) = hearing::transcript_of(&call.app, &media.path) else {
        return Ok(text(format!("transcript for {}: \"ready\"", media.name)));
    };
    let whole = number(&call, "start").is_none() && number(&call, "end").is_none();
    let place = if whole {
        "all of it".to_owned()
    } else {
        format!("{}–{}s", display(from), display(asked[1]))
    };
    let again = call.flag("again") == Some(true);
    if kept.heard.is_none() && !again {
        return Ok(text(format!(
            "transcript for {}: \"ready\", Scribe heard all of it already ({}); read it with media_transcript (or ask again: true over a range to hear a bad stretch over)",
            media.name, kept.model
        )));
    }
    if !again && hears_all(kept.heard.as_deref(), &[asked]) {
        return Ok(text(format!(
            "transcript for {}: \"ready\", Scribe heard {place} already; read it with media_transcript (or ask again: true to hear it over)",
            media.name
        )));
    }
    let rough = kept.rough.clone().unwrap_or_else(|| kept.model.clone());
    let names = crate::names::case_names(&call.app, &project).await;
    if !hearing::refine(&call.app, &media.path, &[asked], &names, again).await? {
        return Ok(text(format!(
            "transcript for {}: \"ready\", nothing of {place} left for Scribe to hear",
            media.name
        )));
    }
    if let Err(error) = crate::speakers::name_now(&call.app, &media.path).await {
        crate::diag::warn!(
            "speakers",
            "{}: naming the voices Scribe heard: {error}",
            media.name
        );
    }
    Ok(text(format!(
        "transcript for {}: \"ready\", Scribe heard {place}, replacing {} there; read it with media_transcript",
        media.name,
        if rough == log::NO_WORDS {
            "no words".to_owned()
        } else {
            format!("{rough}'s rough words")
        }
    )))
}

/// How long a tool waits for a file's words before it says it's taking too long.
const WORDS_WAIT: Duration = Duration::from_secs(15 * 60);

/// A media file's words, transcribing it first if needed (broll.ts `transcript`). This wait ends when the words are
/// in, the hearing failed or waits on the plan, or after 15 minutes.
pub async fn words_of(app: &Arc<App>, media: &Media) -> Result<Transcript, String> {
    if !media.has_audio {
        return Err(format!("{} has no sound", media.name));
    }
    hearing::transcribe(app, &media.path, true, &[], false, false);
    let started = std::time::Instant::now();
    loop {
        let status = app.media.status(&media.path);
        match status.transcript {
            Stage::Ready => {
                return hearing::transcript_of(app, &media.path)
                    .ok_or_else(|| format!("{}'s transcript doesn't read", media.name));
            }
            Stage::Failed | Stage::Waiting => {
                return Err(format!(
                    "couldn't transcribe {}: {}",
                    media.name,
                    status.transcript_error.unwrap_or_default()
                ));
            }
            _ => {}
        }
        if started.elapsed() > WORDS_WAIT {
            return Err(format!("transcribing {} is taking too long", media.name));
        }
        tokio::time::sleep(app.hearing.poll()).await;
    }
}

/// Who a word's voice is: its name when the transcript names it, else Scribe's number.
fn speaker_of<'a>(transcript: &'a Transcript, word: &'a Word) -> Option<&'a str> {
    let voice = word.speaker.as_deref()?;
    Some(transcript.speakers.get(voice).map_or(voice, String::as_str))
}

struct Spoken<'a> {
    start: f64,
    end: f64,
    voice: Option<&'a str>,
    text: &'a str,
}

/// Phrases break on a new speaker or more than 0.8 s of silence.
/// The timeline has point timestamps, so it measures between starts.
fn phrases<'a>(
    words: &'a [Spoken<'a>],
) -> impl Iterator<Item = (f64, f64, Option<&'a str>, String)> + 'a {
    words
        .chunk_by(|a, b| a.voice == b.voice && b.start - a.end <= 0.8)
        .filter_map(|line| {
            let first = line.first()?;
            Some((
                first.start,
                line.last()?.end,
                first.voice,
                line.iter().map(|w| w.text).join_text(" "),
            ))
        })
}

fn who(voice: Option<&str>) -> String {
    voice.map_or_else(String::new, |name| format!(" ({name})"))
}

/// What's said in a media file between `from` and `to` (its own seconds), as phrases with their times and who says
/// them, or word by word (`words`).
pub fn media_words(media: &Media, said: &Transcript, from: f64, to: f64, words: bool) -> String {
    let mut in_span = said
        .words
        .iter()
        .filter(|w| w.start >= from && w.start < to)
        .peekable();
    let nothing = || {
        format!(
            "nothing is said in {} between {}s and {}s",
            media.name,
            fixed(from, 1),
            fixed(to, 1)
        )
    };
    if in_span.peek().is_none() {
        return nothing();
    }
    if words {
        return in_span
            .map(|word| {
                format!(
                    "{}–{} {}",
                    fixed(word.start, 2),
                    fixed(word.end, 2),
                    word.text
                )
            })
            .join_text("\n");
    }
    let spoken: Vec<_> = in_span
        .map(|w| Spoken {
            start: w.start,
            end: w.end,
            voice: speaker_of(said, w),
            text: &w.text,
        })
        .collect();
    let mut out = String::new();
    for (start, end, voice, text) in phrases(&spoken) {
        out.push_str(&format!(
            "[{}–{}s]{} {text}\n",
            fixed(start, 2),
            fixed(end, 2),
            who(voice)
        ));
    }
    out
}

pub async fn media_transcript(call: ToolCall) -> Answer {
    let project = call.live().await?.project;
    let media = media_arg(&project, &call)?.clone();
    let from = number(&call, "start").unwrap_or(0.0);
    let to = number(&call, "end").unwrap_or(f64::MAX);
    let words = call.flag("words").unwrap_or(false);
    let mut said = words_of(&call.app, &media).await?;
    // A file heard only where it's kept has words only there: asking for another stretch has Scribe hear it.
    let asked = [
        from.max(0.0),
        to.min(if media.duration > 0.0 {
            media.duration
        } else {
            to
        }),
    ];
    if said.rough.as_deref() == Some(log::NO_WORDS)
        && asked[1] > asked[0]
        && !hears_all(said.heard.as_deref(), &[asked])
        && hearing::refine(&call.app, &media.path, &[asked], &[], false).await?
    {
        said = words_of(&call.app, &media).await?;
    }
    Ok(text(media_words(&media, &said, from, to, words)))
}

/// Words heard on the timeline (audio clips on unmuted tracks), as phrases with timeline times; a phrase breaks on a
/// pause or a change of voice (`timelineTranscript`). Reads files: blocking.
pub fn timeline_transcript(app: &App, project: &Project) -> String {
    let fps = project.fps();
    let sources = crate::media::Sources::new(project);
    let mut by_path = HashMap::new();
    for sound in sources.playing() {
        let path = sound.media.path.as_str();
        by_path
            .entry(path)
            .or_insert_with(|| hearing::transcript_of(app, path));
    }
    let mut times = HashMap::new();
    let mut words = Vec::new();
    let mut missing = Vec::new();
    for sound in sources.playing() {
        let source = sound.media;
        let path = source.path.as_str();
        let Some(transcript) = by_path.get(path).and_then(Option::as_ref) else {
            let named = hearing::unheard_name(&source.name, &app.media.status(path));
            crate::push_unique(&mut missing, named);
            continue;
        };
        let index = times
            .entry(path)
            .or_insert_with(|| WordTimes::new(&transcript.words));
        for word in index.starting(sound.from, sound.from + sound.seconds()) {
            let at = sound.clip.start as f64 / fps + (word.start - sound.from) / sound.speed;
            words.push(Spoken {
                start: at,
                end: at,
                voice: speaker_of(transcript, word),
                text: &word.text,
            });
        }
    }
    words.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut out = phrases(&words)
        .map(|(at, _, voice, text)| format!("[{}s]{} {text}", fixed(at, 2), who(voice)))
        .join_text("\n");
    if out.is_empty() {
        out = "No transcribed speech on the timeline.".to_owned();
    }
    out.extend(edit_formats::list_note!(
        missing,
        ", ",
        "\n\nNot transcribed yet: {}."
    ));
    out
}

pub async fn read_transcript(call: ToolCall) -> Answer {
    let project = call.live().await?.project;
    let app = Arc::clone(&call.app);
    Ok(text(
        blocking(move || Ok(timeline_transcript(&app, &project))).await?,
    ))
}

// ── find_in_footage ─────────────────────────────────────────────────────────

/// A word as it's compared: lower case, letters and digits only.
pub fn norm(word: &str) -> String {
    word.chars()
        .filter(|char| char.is_alphanumeric() || *char == '\'')
        .flat_map(char::to_lowercase)
        .filter(|char| *char != '\'')
        .collect()
}

/// Words that say nothing on their own: a phrase is matched by the rest.
const SMALL: [&str; 29] = [
    "a", "an", "the", "and", "or", "of", "to", "in", "on", "at", "is", "it", "was", "i", "you",
    "he", "she", "they", "we", "that", "this", "for", "with", "be", "are", "were", "do", "did", "",
];

/// The best places in `words` for `phrase`: windows a little longer than the phrase, scored by the share of its
/// meaningful words they hold (exact runs score highest). Overlapping windows keep only their best.
pub fn search(words: &[String], phrase: &str) -> Vec<(usize, usize, f64)> {
    let wanted: Vec<String> = phrase
        .split_whitespace()
        .map(norm)
        .filter(|one| !one.is_empty())
        .collect();
    if wanted.is_empty() || words.is_empty() {
        return Vec::new();
    }
    let big: Vec<&String> = wanted
        .iter()
        .filter(|one| !SMALL.contains(&one.as_str()))
        .collect();
    let key: Vec<&String> = if big.is_empty() {
        wanted.iter().collect()
    } else {
        big
    };
    let span = (wanted.len() + 3).min(words.len());
    let matches =
        |own: &str, wanted: &str| own == wanted || (wanted.len() > 4 && own.starts_with(wanted));
    let mut found: Vec<(usize, usize, f64)> = Vec::new();
    for start in 0..=(words.len() - span) {
        let Some(window) = words.get(start..start + span) else {
            continue;
        };
        let held = key
            .iter()
            .filter(|wanted| window.iter().any(|own| matches(own, wanted)))
            .count();
        let mut score = held as f64 / key.len() as f64;
        if score < 0.6 {
            continue;
        }
        for at in 0..=(window.len().saturating_sub(wanted.len())) {
            if at + wanted.len() <= window.len()
                && wanted
                    .iter()
                    .enumerate()
                    .all(|(index, one)| window.get(at + index) == Some(one))
            {
                score += 1.0;
                break;
            }
        }
        let hit = |own: &str| key.iter().any(|wanted| matches(own, wanted));
        let Some(first_at) = window.iter().position(|own| hit(own)) else {
            continue;
        };
        let Some(last_at) = window.iter().rposition(|own| hit(own)) else {
            continue;
        };
        let (first, last) = (start + first_at, start + last_at + 1);
        match found.last_mut() {
            Some(previous) if first < previous.1 => {
                if score > previous.2 {
                    *previous = (first, last, score);
                }
            }
            _ => found.push((first, last, score)),
        }
    }
    found.sort_by(|a, b| b.2.total_cmp(&a.2));
    found
}

fn creator_warning(
    ranges: &[crate::checks::onscreen::CreatorText],
    start: f64,
    end: f64,
) -> Option<String> {
    let hit = ranges
        .iter()
        .find(|range| range.from < end && start < range.to)?;
    let quote = if hit.text.is_empty() {
        String::new()
    } else {
        format!(" (“{}”)", hit.text)
    };
    Some(format!(
        "the uploader's own text is on screen here{quote}: do not use this stretch as B-roll"
    ))
}

/// Where each phrase is said across the project's footage, from the transcripts already made (blocking).
pub fn find(
    app: &App,
    project: &Project,
    phrases: &[String],
    limit: usize,
    context: usize,
) -> Value {
    struct Source {
        id: String,
        name: String,
        transcript: Transcript,
        words: Vec<String>,
        path: PathBuf,
        creator_text: std::cell::OnceCell<Vec<crate::checks::onscreen::CreatorText>>,
    }
    let mut sources: Vec<Source> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    for media in project
        .media
        .iter()
        .filter(|media| media.kind == MediaKind::Video && media.has_audio)
    {
        let Some(transcript) = hearing::transcript_of(app, &media.path) else {
            missing.push(media.id.clone());
            continue;
        };
        let words = transcript
            .words
            .iter()
            .map(|word| norm(&word.text))
            .collect();
        sources.push(Source {
            id: media.id.clone(),
            name: media.name.clone(),
            transcript,
            words,
            path: PathBuf::from(&media.path),
            creator_text: std::cell::OnceCell::new(),
        });
    }
    let results: Vec<Value> = phrases
        .iter()
        .map(|phrase| {
            let mut hits: Vec<(usize, f64, f64, f64, usize)> = Vec::new();
            for (at, source) in sources.iter().enumerate() {
                for (from, to, score) in search(&source.words, phrase) {
                    let (Some(first), Some(last)) = (
                        source.transcript.words.get(from),
                        source.transcript.words.get(to.saturating_sub(1)),
                    ) else {
                        continue;
                    };
                    hits.push((at, first.start, last.end, score, from));
                }
            }
            hits.sort_by(|a, b| b.3.total_cmp(&a.3));
            let shown: Vec<Value> = hits
                .iter()
                .take(limit)
                .filter_map(|(at, start, end, score, index)| {
                    let source = sources.get(*at)?;
                    let words = &source.transcript.words;
                    let from = index.saturating_sub(context);
                    let to = (index + context + 6).min(words.len());
                    let word = words.get(*index)?;
                    let said: Vec<&str> = words
                        .get(from..to)?
                        .iter()
                        .map(|one| one.text.trim())
                        .collect();
                    let mut hit = json!({
                        "media": source.id,
                        "name": source.name,
                        "at": (start * 100.0).round() / 100.0,
                        "end": (end * 100.0).round() / 100.0,
                        "speaker": speaker_of(&source.transcript, word),
                        "exact": *score >= 1.0,
                        "said": said.join(" "),
                    });
                    let ranges = source.creator_text.get_or_init(|| {
                        edit_engine::screen_text::cached(&source.path)
                            .map(|text| crate::checks::onscreen::creator_text_ranges(&text))
                            .unwrap_or_default()
                    });
                    if let Some(warning) = creator_warning(ranges, *start, *end) {
                        hit.put_if_object("creator_text", Value::String(warning));
                    }
                    Some(hit)
                })
                .collect();
            json!({ "phrase": phrase, "hits": shown })
        })
        .collect();
    json!({ "results": results, "untranscribed_media": missing })
}

pub async fn find_in_footage(call: ToolCall) -> Answer {
    let project = call.live().await?.project;
    let query = call
        .string("query")
        .filter(|one| !one.trim().is_empty())
        .map(|one| json!([one]));
    let given = match call.args.get("phrases") {
        Some(phrases) if !phrases.is_null() => phrases.clone(),
        _ => query.unwrap_or(Value::Null),
    };
    let Some(list) = given.as_array() else {
        return Err(format!(
            "give phrases (a list of phrases) or query (one phrase); phrases: invalid type: {}, expected a sequence",
            unexpected(call.args.get("phrases"))
        )
        .into());
    };
    let mut phrases = Vec::new();
    for phrase in list {
        let Some(phrase) = phrase.as_str() else {
            return Err(format!(
                "phrases: invalid type: {}, expected a string",
                unexpected(Some(phrase))
            )
            .into());
        };
        phrases.push(phrase.to_owned());
    }
    if phrases.is_empty() || phrases.len() > 60 {
        return Err("give 1 to 60 phrases".into());
    }
    let unsigned = |name: &str| call.args.unsigned(name);
    let limit = usize::try_from(unsigned("limit").unwrap_or(4).clamp(1, 12)).unwrap_or(4);
    let context = usize::try_from(unsigned("context").unwrap_or(8).min(40)).unwrap_or(8);
    let app = Arc::clone(&call.app);
    let found = blocking(move || Ok(find(&app, &project, &phrases, limit, context))).await?;
    Ok(text(crate::mcp::stable_stringify(&found)))
}

/// How serde_json names a value it didn't expect.
pub fn unexpected(value: Option<&Value>) -> String {
    let value = value.unwrap_or(&Value::Null);
    match value {
        Value::Number(n) if n.is_u64() => format!("integer `{n}`"),
        Value::Number(n) if n.is_f64() => format!(
            "floating point `{}`",
            display(n.as_f64().unwrap_or_default())
        ),
        _ => crate::fields::unexpected(value),
    }
}

// ── listen ──────────────────────────────────────────────────────────────────

/// The longest stretch one call listens to (s).
pub const LISTEN_MOST: f64 = 300.0;
const STEP: f64 = 0.5;
const LOUD: f64 = 8.0;
const SILENT: f64 = -50.0;
const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
const LISTEN_VERSION: &str = "listen-v1";

/// What's heard over a stretch: levels every STEP, the speech level, loud and quiet stretches, who says what.
struct Heard {
    levels: Vec<f64>,
    speech: Option<f64>,
    loud: Vec<(f64, f64, f64)>,
    quiet: Vec<(f64, f64)>,
    lines: Vec<(f64, f64, String, String)>,
}

/// Words into lines: one voice, no gap over 0.8 s.
fn lines_of(transcript: &Transcript, from: f64, to: f64) -> Vec<(f64, f64, String, String)> {
    let words: Vec<_> = transcript
        .words
        .iter()
        .filter(|w| w.end > from && w.start < to)
        .map(|w| Spoken {
            start: w.start,
            end: w.end,
            voice: Some(w.speaker.as_deref().unwrap_or_default()),
            text: &w.text,
        })
        .collect();
    let mut lines = Vec::new();
    for (start, end, voice, text) in phrases(&words) {
        let voice = voice.unwrap_or_default();
        let who = transcript.speakers.get(voice).cloned().unwrap_or_else(|| {
            if voice.is_empty() {
                "someone".to_owned()
            } else {
                voice.replacen("speaker_", "voice ", 1)
            }
        });
        lines.push((start, end, who, text));
    }
    lines
}

fn runs(levels: &[f64], from: f64, least: usize, test: impl Fn(f64) -> bool) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for index in 0..=levels.len() {
        let on = levels.get(index).is_some_and(|level| test(*level));
        if on && start.is_none() {
            start = Some(index);
        }
        if !on {
            if let Some(begun) = start.take() {
                if index - begun >= least {
                    out.push((from + begun as f64 * STEP, from + index as f64 * STEP));
                }
            }
        }
    }
    out
}

fn hear(path: &Path, transcript: Option<&Transcript>, from: f64, to: f64) -> Result<Heard, String> {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let steps = (((to - from) / STEP).round() as usize).max(1);
    let blocks = edit_engine::loudness::blocks(path)?;
    let measured: Vec<edit_engine::loudness::Span> = (0..steps)
        .map(|index| blocks.span(from + index as f64 * STEP, STEP))
        .collect();
    let levels: Vec<f64> = measured
        .iter()
        .map(|span| {
            if span.loudest.is_finite() {
                span.loudest.max(-70.0)
            } else {
                -70.0
            }
        })
        .collect();
    let peaks: Vec<f64> = measured
        .iter()
        .map(|span| {
            if span.peak.is_finite() {
                span.peak
            } else {
                -90.0
            }
        })
        .collect();
    let lines = transcript
        .map(|one| lines_of(one, from, to))
        .unwrap_or_default();
    let mut under: Vec<f64> = levels
        .iter()
        .enumerate()
        .filter(|(index, _)| {
            let at = from + (*index as f64 + 0.5) * STEP;
            lines
                .iter()
                .any(|(start, end, _, _)| at >= *start && at <= *end)
        })
        .map(|(_, level)| *level)
        .collect();
    under.sort_by(f64::total_cmp);
    let speech = under
        .get(under.len() / 2)
        .copied()
        .filter(|_| under.len() >= 4);
    let median = {
        let mut sorted = levels.clone();
        sorted.sort_by(f64::total_cmp);
        sorted.get(sorted.len() / 2).copied().unwrap_or(-70.0)
    };
    let loud_from = speech.unwrap_or(median) + LOUD;
    let loud = runs(&levels, from, 1, |level| level >= loud_from)
        .into_iter()
        .map(|(start, end)| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let (first, last) = (
                ((start - from) / STEP).round() as usize,
                ((end - from) / STEP).round() as usize,
            );
            let peak = peaks
                .get(first.min(peaks.len())..last.min(peaks.len()))
                .unwrap_or_default()
                .iter()
                .copied()
                .fold(f64::NEG_INFINITY, f64::max);
            (start, end, peak)
        })
        .collect();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let quiet = runs(&levels, from, (1.0 / STEP).round() as usize, |level| {
        level <= SILENT
    });
    Ok(Heard {
        levels,
        speech,
        loud,
        quiet,
        lines,
    })
}

/// The strip: one bar per step, 20 s a row with its time first.
fn strip(levels: &[f64], from: f64) -> String {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let per_row = (20.0 / STEP).round() as usize;
    levels
        .chunks(per_row)
        .enumerate()
        .map(|(row, chunk)| {
            let bars: String = chunk
                .iter()
                .map(|level| {
                    #[allow(clippy::cast_possible_truncation)]
                    let index = (((level + 60.0) / 50.0) * BARS.len() as f64).floor() as i64;
                    BARS.get(usize::try_from(index.clamp(0, BARS.len() as i64 - 1)).unwrap_or(0))
                        .copied()
                        .unwrap_or(' ')
                })
                .collect();
            format!(
                "{:>7}s {bars}",
                fixed(from + (row * per_row) as f64 * STEP, 1)
            )
        })
        .join_text("\n")
}

fn listened(media: &Media, from: f64, to: f64, heard: &Heard, transcribed: bool) -> String {
    let mut out = vec![
        format!(
            "{} \"{}\" {}–{}s, loudness every {} s (▁ under -60 LUFS … █ over -10{}):",
            media.id,
            media.name,
            fixed(from, 1),
            fixed(to, 1),
            display(STEP),
            heard.speech.map_or_else(String::new, |speech| format!(
                "; its speech here sits at {} LUFS",
                fixed(speech, 0)
            ))
        ),
        strip(&heard.levels, from),
    ];
    let louds = heard
        .loud
        .iter()
        .map(|(start, end, peak)| {
            format!(
                "{}–{}s (peak {} dBFS)",
                fixed(*start, 1),
                fixed(*end, 1),
                fixed(*peak, 0)
            )
        })
        .collect::<Vec<_>>();
    out.push(format!(
        "LOUD ({} LU over its speech: shouting, a bang, a siren): {}",
        format_args!("{}+", display(LOUD)),
        if louds.is_empty() {
            "none".to_owned()
        } else {
            louds.join(", ")
        }
    ));
    let quiets = heard
        .quiet
        .iter()
        .map(|(start, end)| format!("{}–{}s", fixed(*start, 1), fixed(*end, 1)))
        .collect::<Vec<_>>();
    out.push(
        edit_formats::list_note!(quiets, ", ", "SILENT (1 s+): {}")
            .unwrap_or_else(|| "SILENT (1 s+): none".to_owned()),
    );
    if !transcribed {
        out.push("SAID: no transcript of this file yet (media_transcript makes one)".to_owned());
    } else if heard.lines.is_empty() {
        out.push("SAID: nothing (no words in its transcript here)".to_owned());
    } else {
        out.push("SAID (its transcript's voices):".to_owned());
        for (start, end, who, words) in &heard.lines {
            out.push(format!(
                "{}–{}s {who}: \"{words}\"",
                fixed(*start, 1),
                fixed(*end, 1)
            ));
        }
    }
    out.push("What plays under the speech (music, a siren's kind, a crowd) isn't told apart here: look at the picture, or the loud marks' times.".to_owned());
    out.join("\n")
}

/// `listen` for a media of the project: kept per stretch beside the media's other analysis (blocking).
pub fn listen_to(app: &App, media: &Media, start: f64, end: f64) -> Result<String, String> {
    if media.kind == MediaKind::Image {
        return Err(format!("{} is a picture: nothing to hear", media.id));
    }
    if media.kind == MediaKind::Video && !media.has_audio {
        return Err(format!("{} has no sound", media.id));
    }
    let from = start.max(0.0);
    let to = end.min(if media.duration > 0.0 {
        media.duration
    } else {
        end
    });
    if to.partial_cmp(&from) != Some(std::cmp::Ordering::Greater) {
        return Err("end must be after start (seconds of the file)".to_owned());
    }
    if to - from > LISTEN_MOST {
        return Err(format!(
            "listen to at most {} s at a time",
            display(LISTEN_MOST)
        ));
    }
    let paths = app.media.paths(&media.path);
    let transcript = Transcript::read(&paths.transcript);
    let stamp = std::fs::metadata(&paths.transcript)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or_else(|| "none".to_owned(), |at| at.as_millis().to_string());
    let cache: Option<PathBuf> = paths.transcript.parent().map(|dir| {
        dir.join(format!(
            "{LISTEN_VERSION}-{}-{}-{stamp}.txt",
            fixed(from, 2),
            fixed(to, 2)
        ))
    });
    if let Some(kept) = cache
        .as_ref()
        .and_then(|cache| std::fs::read_to_string(cache).ok())
    {
        return Ok(kept);
    }
    let heard = hear(Path::new(&media.path), transcript.as_ref(), from, to)?;
    let reply = listened(media, from, to, &heard, transcript.is_some());
    if let Some(cache) = cache {
        let _ = crate::files::ensure_parent(&cache);
        let _ = std::fs::write(cache, &reply);
    }
    Ok(reply)
}

pub async fn listen(call: ToolCall) -> Answer {
    let project = call.app.store.require(&call.project).await?.project;
    let media = media_arg(&project, &call)?.clone();
    let start = number(&call, "start").unwrap_or(0.0);
    let end = number(&call, "end").unwrap_or_else(|| media.duration.min(start + LISTEN_MOST));
    let app = Arc::clone(&call.app);
    Ok(text(
        blocking(move || listen_to(&app, &media, start, end)).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spoken_phrases_split_at_a_voice_change_or_a_gap_longer_than_eight_tenths() {
        let word = |start, voice| Spoken {
            start,
            end: start,
            voice,
            text: "word",
        };
        let lines = [
            word(0., Some("Sam")),
            word(0.8, Some("Sam")),
            word(0.9, None),
            word(0.9, None),
            word(1.71, None),
            word(1.72, Some("Sam")),
        ];
        assert_eq!(
            phrases(&lines).collect::<Vec<_>>(),
            [
                (0., 0.8, Some("Sam"), "word word".into()),
                (0.9, 0.9, None, "word word".into()),
                (1.71, 1.71, None, "word".into()),
                (1.72, 1.72, Some("Sam"), "word".into()),
            ]
        );
    }

    #[test]
    fn creator_warnings_only_cover_hits_overlapping_the_caption() {
        use edit_engine::screen_text::{Seen, Texts};
        let samples = Texts::from([(
            3,
            vec![Seen {
                b: [0.1, 0.4, 0.9, 0.6],
                t: "Subscribe".into(),
            }],
        )]);
        let ranges = crate::checks::onscreen::creator_text_ranges(&samples);
        assert!(creator_warning(&ranges, 2., 3.).is_none());
        assert!(creator_warning(&ranges, 4., 5.).is_none());
        assert_eq!(creator_warning(&ranges, 2.9, 3.1).as_deref(),
            Some("the uploader's own text is on screen here (“Subscribe”): do not use this stretch as B-roll"));
    }

    #[test]
    fn phrases_are_found_in_words() {
        let words: Vec<String> = "he said the car was red and fast"
            .split(' ')
            .map(norm)
            .collect();
        let found = search(&words, "the car was red");
        assert!(!found.is_empty());
        assert!(found[0].2 >= 1.0);
        assert_eq!(norm("Don't!"), "dont");
    }
}
