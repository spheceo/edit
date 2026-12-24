//! The words tools (captions_tools.ts, broll.ts `mediaTranscript`, edit_tools.ts `timelineTranscript`,
//! footage_search.ts, listen.ts): a file heard by Scribe on the agent's ask (`transcribe`), what a file says between
//! two times (`media_transcript`, phrases with who says them or word by word), the words on the timeline
//! (`read_transcript`), where phrases are said across all of a project's footage (`find_in_footage`), and what's
//! heard over a stretch of a file from its loudness and transcript (`listen`).
//! A transcript hit also carries a warning when the cached picture shows the uploader's own text.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use edit_core::{ClipContent, Media, MediaKind, Project};
use serde_json::{json, Value};

use super::common::{blocking, fixed, live};
use crate::hearing;
use crate::hearing_log as log;
use crate::mcp::registry::{text, Answer, ToolCall};
use crate::media::Stage;
use crate::transcribe::{hears_all, Transcript, Word};
use crate::App;

/// serde_json's `as_f64`.
fn number(call: &ToolCall, name: &str) -> Option<f64> {
    call.args.get(name).and_then(Value::as_f64)
}

/// A number as Rust's `{}` prints an f64 (JS `display`).
pub fn display(value: f64) -> String {
    super::project::js_number(value)
}

fn media_arg<'a>(project: &'a Project, call: &ToolCall) -> Result<&'a Media, String> {
    let Some(id) = call.string("media_id") else {
        return Err("media_id is required".to_owned());
    };
    project.media(id).ok_or_else(|| format!("no media {id}"))
}

/// The agent asking to transcribe has Scribe hear the file: what's asked (`start`–`end`, else all of it) is heard
/// where it hasn't been, with the case's names; a file Scribe heard whole says so.
pub async fn transcribe(call: ToolCall) -> Answer {
    let project = live(&call.app, &call.project)?.project;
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
        crate::diag::warn(
            "speakers",
            &format!("{}: naming the voices Scribe heard: {error}", media.name),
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
fn speaker_of(transcript: &Transcript, word: &Word) -> Option<String> {
    let voice = word.speaker.as_ref()?;
    Some(
        transcript
            .speakers
            .get(voice)
            .cloned()
            .unwrap_or_else(|| voice.clone()),
    )
}

/// What's said in a media file between `from` and `to` (its own seconds), as phrases with their times and who says
/// them, or word by word (`words`).
pub fn media_words(media: &Media, said: &Transcript, from: f64, to: f64, words: bool) -> String {
    let in_span: Vec<&Word> = said
        .words
        .iter()
        .filter(|word| word.start >= from && word.start < to)
        .collect();
    let nothing = || {
        format!(
            "nothing is said in {} between {}s and {}s",
            media.name,
            fixed(from, 1),
            fixed(to, 1)
        )
    };
    if words {
        if in_span.is_empty() {
            return nothing();
        }
        return in_span
            .iter()
            .map(|word| {
                format!(
                    "{}–{} {}",
                    fixed(word.start, 2),
                    fixed(word.end, 2),
                    word.text
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    let mut out = String::new();
    let mut phrase: Option<(f64, Option<String>, String, f64)> = None;
    let flush = |phrase: &mut Option<(f64, Option<String>, String, f64)>, out: &mut String| {
        if let Some((start, speaker, words, end)) = phrase.take() {
            let who = speaker.map_or_else(String::new, |speaker| format!(" ({speaker})"));
            out.push_str(&format!(
                "[{}–{}s]{who} {words}\n",
                fixed(start, 2),
                fixed(end, 2)
            ));
        }
    };
    for word in in_span {
        let speaker = speaker_of(said, word);
        let breaks = match &phrase {
            None => true,
            Some((_, current, _, end)) => word.start - end > 0.8 || *current != speaker,
        };
        if breaks {
            flush(&mut phrase, &mut out);
            phrase = Some((word.start, speaker, word.text.clone(), word.end));
        } else if let Some((_, _, words, end)) = phrase.as_mut() {
            words.push(' ');
            words.push_str(&word.text);
            *end = word.end;
        }
    }
    flush(&mut phrase, &mut out);
    if out.is_empty() {
        nothing()
    } else {
        out
    }
}

pub async fn media_transcript(call: ToolCall) -> Answer {
    let project = live(&call.app, &call.project)?.project;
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
    let mut words: Vec<(f64, String, Option<String>)> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    for clip in &project.clips {
        let ClipContent::Audio {
            media,
            source_in,
            speed,
            ..
        } = &clip.content
        else {
            continue;
        };
        if project.track(&clip.track).is_some_and(|track| track.muted) {
            continue;
        }
        let Some(source) = project.media(media) else {
            continue;
        };
        let Some(transcript) = hearing::transcript_of(app, &source.path) else {
            let named = hearing::unheard_name(&source.name, &app.media.status(&source.path));
            if !missing.contains(&named) {
                missing.push(named);
            }
            continue;
        };
        let from = *source_in;
        let speed = *speed;
        let to = from + (clip.duration as f64 / fps) * speed;
        for word in &transcript.words {
            if !(word.start >= from && word.start < to) {
                continue;
            }
            let at = clip.start as f64 / fps + (word.start - from) / speed;
            words.push((at, word.text.clone(), speaker_of(&transcript, word)));
        }
    }
    words.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out = String::new();
    let mut last: Option<(f64, Option<String>)> = None;
    for (at, word, speaker) in words {
        let breaks = match &last {
            None => true,
            Some((before, who)) => at - before > 0.8 || *who != speaker,
        };
        if breaks {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&format!("[{}s]", fixed(at, 2)));
            if let Some(speaker) = &speaker {
                out.push_str(&format!(" ({speaker})"));
            }
        }
        out.push(' ');
        out.push_str(&word);
        last = Some((at, speaker));
    }
    if out.is_empty() {
        out = "No transcribed speech on the timeline.".to_owned();
    }
    if !missing.is_empty() {
        out.push_str(&format!("\n\nNot transcribed yet: {}.", missing.join(", ")));
    }
    out
}

pub async fn read_transcript(call: ToolCall) -> Answer {
    let project = live(&call.app, &call.project)?.project;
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
                        if let Some(hit) = hit.as_object_mut() {
                            hit.insert("creator_text".to_owned(), Value::String(warning));
                        }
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
    let project = live(&call.app, &call.project)?.project;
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
    let unsigned = |name: &str| call.args.get(name).and_then(Value::as_u64);
    let limit = usize::try_from(unsigned("limit").unwrap_or(4).clamp(1, 12)).unwrap_or(4);
    let context = usize::try_from(unsigned("context").unwrap_or(8).min(40)).unwrap_or(8);
    let app = Arc::clone(&call.app);
    let found = blocking(move || Ok(find(&app, &project, &phrases, limit, context))).await?;
    Ok(text(crate::mcp::stable_stringify(&found)))
}

/// How serde_json names a value it didn't expect.
pub fn unexpected(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "null".to_owned(),
        Some(Value::Bool(flag)) => format!("boolean `{flag}`"),
        Some(Value::Number(number)) => {
            if number.is_i64() || number.is_u64() {
                format!("integer `{number}`")
            } else {
                format!(
                    "floating point `{}`",
                    display(number.as_f64().unwrap_or(0.0))
                )
            }
        }
        Some(Value::String(text)) => format!("string {}", Value::String(text.clone())),
        Some(Value::Array(_)) => "sequence".to_owned(),
        Some(Value::Object(_)) => "map".to_owned(),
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
    let who = |word: &Word| {
        let voice = word.speaker.clone().unwrap_or_default();
        transcript.speakers.get(&voice).cloned().unwrap_or_else(|| {
            if voice.is_empty() {
                "someone".to_owned()
            } else {
                voice.replacen("speaker_", "voice ", 1)
            }
        })
    };
    let mut out = Vec::new();
    let mut run: Vec<&Word> = Vec::new();
    let flush = |run: &mut Vec<&Word>, out: &mut Vec<(f64, f64, String, String)>| {
        if let (Some(first), Some(last)) = (run.first(), run.last()) {
            out.push((
                first.start,
                last.end,
                who(first),
                run.iter()
                    .map(|word| word.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
            ));
        }
        run.clear();
    };
    for word in transcript
        .words
        .iter()
        .filter(|word| word.end > from && word.start < to)
    {
        if let Some(last) = run.last() {
            if word.speaker.as_deref().unwrap_or("") != last.speaker.as_deref().unwrap_or("")
                || word.start - last.end > 0.8
            {
                flush(&mut run, &mut out);
            }
        }
        run.push(word);
    }
    flush(&mut run, &mut out);
    out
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
        .collect::<Vec<_>>()
        .join("\n")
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
    out.push(if quiets.is_empty() {
        "SILENT (1 s+): none".to_owned()
    } else {
        format!("SILENT (1 s+): {}", quiets.join(", "))
    });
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
        if let Some(dir) = cache.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(cache, &reply);
    }
    Ok(reply)
}

pub async fn listen(call: ToolCall) -> Answer {
    let project = call
        .app
        .store
        .get(&call.project)
        .ok_or("no such project")?
        .project;
    let media = media_arg(&project, &call)?.clone();
    let start = number(&call, "start").unwrap_or(0.0);
    let end = number(&call, "end").unwrap_or_else(|| media.duration.min(start + LISTEN_MOST));
    let app = Arc::clone(&call.app);
    Ok(text(
        blocking(move || listen_to(&app, &media, start, end)).await?,
    ))
}

/// What a stretch of the edit sounds like (`edit_engine::heard`): each sound's level against the rest, what the mutes
/// left, silences, clipping; and with `file`, whether each sound is really in an export already made or shared.
pub async fn hear_edit(call: ToolCall) -> Answer {
    let live = live(&call.app, &call.project)?;
    let project = Arc::clone(&live.project);
    let start = number(&call, "start").unwrap_or(0.0).max(0.0);
    let end = number(&call, "end").unwrap_or(start + 30.0);
    let file = match call.string("file") {
        None => None,
        Some(asked) => Some(exported(&call.app, &call.project, asked, project.fps())?),
    };
    let app = Arc::clone(&call.app);
    let said = blocking(move || {
        let project = crate::missing_media::playable(app.store.home(), &project);
        let project = crate::cloud_media::for_export_checked(&app, &project)?;
        let heard = edit_engine::media::as_background(|| {
            edit_engine::heard::check(
                &project,
                start,
                end,
                file.as_ref()
                    .map(|(path, begins)| (path.as_path(), *begins)),
                &std::sync::atomic::AtomicBool::new(false),
            )
        })?;
        Ok::<_, String>(sounds_like(
            &project,
            start,
            &heard,
            file.as_ref().map(|(path, _)| path),
        ))
    })
    .await?;
    Ok(text(said))
}

/// The export `asked` for ("review": the file behind the review link's latest version), and the second of the edit it
/// begins at.
fn exported(app: &App, project: &str, asked: &str, fps: f64) -> Result<(PathBuf, f64), String> {
    let path = if asked == "review" {
        crate::reviews::newest_version(app, project)
            .and_then(|version| Some(version.get("path")?.as_str()?.to_owned()))
            .ok_or("this edit hasn't been shared for review from this computer")?
    } else {
        asked.to_owned()
    };
    let list = app.exports.list(app.store.home(), project);
    let record = list
        .iter()
        .find(|(record, _)| record.path == path)
        .ok_or_else(|| format!("{path} isn't one of this project's exports"))?;
    if !Path::new(&path).is_file() {
        return Err(format!("{path} isn't on this computer any more"));
    }
    #[allow(clippy::cast_precision_loss)]
    Ok((
        PathBuf::from(path),
        record.0.start.unwrap_or(0) as f64 / fps,
    ))
}

/// Quieter than this against everything else at its best moment, a sound isn't noticed.
const BURIED_DB: f64 = -18.0;

fn sounds_like(
    project: &Project,
    start: f64,
    heard: &edit_engine::heard::Heard,
    file: Option<&PathBuf>,
) -> String {
    use edit_engine::heard::{SILENT_DB, STEP};
    #[allow(clippy::cast_precision_loss)]
    let end = start + heard.levels.len() as f64 * STEP;
    let mut out = vec![format!(
        "The edit's own mix, {}–{} s, before the export's loudness and limiter. Peak {} dBFS{}.",
        fixed(start, 1),
        fixed(end, 1),
        fixed(heard.peak, 1),
        match heard.clipped {
            0 => String::new(),
            n => format!(" ({n} samples past full scale: the limiter catches them)"),
        }
    )];
    if let (Some(path), Some(found)) = (file, &heard.file) {
        out.push(if found.alike < 0.5 {
            format!(
                "{} DOESN'T MATCH this stretch of the edit as it is now ({} alike): it's of an older edit, or its sound is wrong here.",
                path.display(),
                fixed(found.alike, 2)
            )
        } else {
            format!(
                "{} has the edit's sound here ({} alike, {}).",
                path.display(),
                fixed(found.alike, 2),
                if found.late.abs() < 0.02 {
                    "in time".to_owned()
                } else {
                    format!("{} s {}", fixed(found.late.abs(), 2), if found.late > 0.0 { "LATE" } else { "EARLY" })
                }
            )
        });
    }
    let matched = heard.file.as_ref().is_some_and(|found| found.alike >= 0.5);
    for clip in &heard.clips {
        let name = project
            .media(&clip.media)
            .map_or(clip.media.as_str(), |media| media.name.as_str());
        let what = match clip.heard {
            None => "SILENT: nothing of it is heard".to_owned(),
            Some((first, last)) => format!(
                "heard {}–{} s, loudest at {} s ({} dB, everything else {} dB there){}",
                fixed(first, 2),
                fixed(last, 2),
                fixed(clip.loudest_at, 2),
                fixed(clip.level, 0),
                if clip.rest <= SILENT_DB {
                    "silent".to_owned()
                } else {
                    fixed(clip.rest, 0)
                },
                if clip.over < BURIED_DB {
                    ". BURIED: never noticed under the rest"
                } else {
                    ""
                }
            ),
        };
        let there = match clip.in_file {
            Some(share) if matched && share < 0.3 => ". NOT IN THE FILE",
            Some(_) if matched => ". In the file",
            _ => "",
        };
        out.push(format!("{} \"{name}\": {what}{there}", clip.id));
    }
    if heard.clips.is_empty() {
        out.push("No sound clips here.".to_owned());
    }
    for mute in &heard.muted {
        out.push(format!(
            "muted {}–{} s in {}: {}",
            fixed(mute.start, 2),
            fixed(mute.end, 2),
            mute.clip,
            if mute.level <= SILENT_DB {
                "silent there".to_owned()
            } else {
                format!(
                    "other clips still sound there, up to {} dB (check none of them says it)",
                    fixed(mute.level, 0)
                )
            }
        ));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let quiet: Vec<String> = quiet_runs(&heard.levels, (0.5 / STEP).round() as usize, SILENT_DB)
        .into_iter()
        .map(|(first, last)| {
            #[allow(clippy::cast_precision_loss)]
            let at = |index: usize| fixed(start + index as f64 * STEP, 2);
            format!("{}–{} s", at(first), at(last))
        })
        .collect();
    if !quiet.is_empty() {
        out.push(format!(
            "Silent for half a second or more: {}",
            quiet.join(", ")
        ));
    }
    out.join("\n")
}

/// The runs of at least `least` levels at or under `most`.
fn quiet_runs(levels: &[f64], least: usize, most: f64) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut from = None;
    for (index, level) in levels.iter().chain(std::iter::once(&f64::MAX)).enumerate() {
        if *level <= most {
            from.get_or_insert(index);
        } else if let Some(first) = from.take() {
            if index - first >= least {
                runs.push((first, index));
            }
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_sound_and_a_buried_one_are_said_plainly() {
        use edit_engine::heard::{Clip, Found, Heard, Muted};
        let clip = |id: &str, heard, over, in_file| Clip {
            id: id.to_owned(),
            media: format!("{id}.wav"),
            start: 40.0,
            end: 43.0,
            heard,
            loudest_at: 41.0,
            level: -20.0,
            rest: -25.0,
            over,
            in_file,
        };
        let heard = Heard {
            levels: [vec![-20.0; 40], vec![-90.0; 20]].concat(),
            peak: -3.0,
            clipped: 0,
            clips: vec![
                clip("typing", Some((41.0, 42.0)), 5.0, Some(0.02)),
                clip("voice", Some((40.0, 43.0)), 5.0, Some(1.0)),
                clip("whoosh", Some((41.0, 41.5)), -30.0, None),
                clip("click", None, f64::NEG_INFINITY, None),
            ],
            muted: vec![Muted {
                clip: "voice".to_owned(),
                start: 41.0,
                end: 41.5,
                level: -30.0,
            }],
            file: Some(Found {
                late: 0.0,
                alike: 0.97,
            }),
        };
        let project = Project::new("p1-1".into(), "One".into(), edit_core::Settings::default());
        let said = sounds_like(&project, 40.0, &heard, Some(&PathBuf::from("/x.mp4")));
        assert!(said.contains("typing \"typing.wav\": heard 41.00–42.00 s, loudest at 41.00 s (-20 dB, everything else -25 dB there). NOT IN THE FILE"), "{said}");
        assert!(said.contains("-25 dB there). In the file"), "{said}");
        assert!(said.contains("BURIED"), "{said}");
        assert!(said.contains("SILENT: nothing of it is heard"), "{said}");
        assert!(
            said.contains("other clips still sound there, up to -30 dB"),
            "{said}"
        );
        assert!(
            said.contains("Silent for half a second or more: 42.00–43.00 s"),
            "{said}"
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
