//! The footage's own tools (clean_tools.ts, media_tools.ts `set_loudness`, `level_footage`, `smooth_slow_motion`,
//! footage_levels.ts, library.ts `gainTo`/`footageLoudness`, broll.ts `smoothSlowMotion`/`smoothInBackground`).
//!
//! - `clean_detect` lists what the clean finds burned into the footage (logos, watermarks, subtitles), and
//!   `clean_footage` returns the result of a quick clean. When measured progress shows more than
//!   `CLEAN_QUICK_MS` left, it returns the running job early so other work can continue. Without an estimate
//!   the same deadline applies. `wait {for: ["clean"]}` follows it. The same ask joins the clean under way.
//!   Another replaces it and reuses its finished chunks.
//! - `preview_overlays` tests an isolated original excerpt, optionally narrowing the search
//!   to a missed logo or line of text. The user's explicit clock option is separate from any guide.
//! - `set_loudness` brings clips to a loudness (by default the footage's own, measured over the timeline), and
//!   `level_footage` brings each footage clip's speech (first word to last, by its transcript) to the voice-overs'.
//! - `smooth_slow_motion` renders a slowed clip's stretch with new frames between the real ones (S3a's
//!   `crate::slowed`: VideoToolbox, RIFE, FFmpeg) and swaps it in at 1×, in the background unless asked to wait.
//!
//! Confirm candidate cuts at frame precision before interpolating a slowed clip.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use edit_core::{Clip, ClipContent, Media, MediaKind, Project, ScriptBlock};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{json, Map, Value};

use super::common::{blocking, fixed, live, save, strings};
use crate::mcp::registry::{text, Answer, ToolCall};
use crate::{diag, App};

// ---------------------------------------------------------------------------
// Shared readers

/// Whether `clip` is a voice-over (voiceover.ts `isVoiceover`): one the script's narration plays, one
/// place_voiceovers laid ("Voice-over"), or a voice-over project's take ("<voice-over> - Cut-in N").
pub fn is_voiceover(project: &Project, clip: &Clip) -> bool {
    let ClipContent::Audio { media, .. } = &clip.content else {
        return false;
    };
    let narrated = project.script.as_ref().is_some_and(|script| {
        script.blocks.iter().any(|block| {
            matches!(block, ScriptBlock::Narration { voiceover: Some(id), .. } if *id == clip.id)
        })
    });
    narrated
        || clip
            .name
            .as_deref()
            .is_some_and(|name| name.starts_with("Voice-over"))
        || project
            .media(media)
            .is_some_and(|media| media.name.contains(" - Cut-in "))
}

/// The media a sound really plays (music_removed.ts `soundSource`): a cleaned file's original, or the media itself.
pub fn sound_source<'a>(project: &'a Project, media: &'a Media) -> &'a Media {
    crate::house_rules::cleaned_info(media)
        .and_then(|info| project.media(&info.of))
        .unwrap_or(media)
}

/// A clip's media id, for picture and sound.
fn clip_media(clip: &Clip) -> Option<&str> {
    match &clip.content {
        ClipContent::Audio { media, .. } | ClipContent::Video { media, .. } => Some(media),
        _ => None,
    }
}

/// The loudness of a stretch of a file and its sample peak (library.ts `levels`): integrated over more than 3 s,
/// else the loudest moment; "silent" when neither is above -70.
pub(crate) fn levels(path: &Path, from: f64, seconds: f64) -> Result<(f64, f64), String> {
    let length = seconds.max(0.05);
    let blocks = edit_engine::loudness::blocks(path)?;
    let span = blocks.span(from.max(0.0), length);
    if length > 3.0 && span.integrated > -70.0 {
        return Ok((span.integrated, span.peak));
    }
    if span.loudest > -70.0 {
        return Ok((span.loudest, span.peak));
    }
    Err("that stretch of the sound is silent".to_owned())
}

/// A clip's gain as edit-core holds it (an f32), signed.
fn signed(value: f64, places: usize) -> String {
    format!(
        "{}{}",
        if value >= 0.0 { "+" } else { "" },
        fixed(value, places)
    )
}

/// An f32 as a JavaScript number (`Math.fround`).
#[allow(clippy::cast_possible_truncation)]
fn f32_of(value: f64) -> f32 {
    value as f32
}

// ---------------------------------------------------------------------------
// set_loudness

/// The gain (dB) that brings an audio clip to `target` LUFS as heard, its peaks kept at or under -1 dBFS.
fn gain_to(project: &Project, clip: &Clip, target: f64) -> Result<f64, String> {
    let ClipContent::Audio {
        media,
        source_in,
        speed,
        ..
    } = &clip.content
    else {
        return Err(format!("{} isn't audio", clip.id));
    };
    let media = project.media(media).ok_or("missing media")?;
    #[allow(clippy::cast_precision_loss)]
    let seconds = (clip.duration as f64 / project.fps()) * speed;
    let (lufs, peak) = levels(Path::new(&media.path), *source_in, seconds)?;
    Ok((target - lufs).min(-1.0 - peak).clamp(-40.0, 36.0))
}

/// How loud the footage's own sound is across the timeline (library.ts `footageLoudness`): its clips (sound from
/// video, not effects or voice-overs, a second or longer) averaged by energy over their length as heard; an edit with
/// none answers with its voice-overs.
pub(crate) fn footage_loudness(project: &Project) -> Result<f64, String> {
    let fps = project.fps();
    // (file, from, seconds of source, seconds on the timeline, gain)
    let mut spans: Vec<(PathBuf, f64, f64, f64, f64)> = Vec::new();
    let mut voiceovers = Vec::new();
    for clip in &project.clips {
        let ClipContent::Audio {
            media,
            source_in,
            speed,
            volume_db,
            ..
        } = &clip.content
        else {
            continue;
        };
        let Some(media) = project.media(media) else {
            continue;
        };
        #[allow(clippy::cast_precision_loss)]
        let length = clip.duration as f64 / fps;
        if media.is_sound_effect() || length < 1.0 {
            continue;
        }
        let span = (
            PathBuf::from(&media.path),
            *source_in,
            length * speed,
            length,
            f64::from(*volume_db),
        );
        if media.kind == MediaKind::Video {
            spans.push(span);
        } else if is_voiceover(project, clip) {
            voiceovers.push(span);
        }
    }
    if spans.is_empty() {
        spans = voiceovers;
    }
    edit_engine::loudness::prepare(&spans.iter().map(|span| span.0.clone()).collect::<Vec<_>>());
    let (mut energy, mut seconds) = (0.0, 0.0);
    for (path, from, source_seconds, length, gain) in &spans {
        let Ok((lufs, _)) = levels(path, *from, *source_seconds) else {
            continue;
        };
        energy += length * 10f64.powf((lufs + gain) / 10.0);
        seconds += length;
    }
    if seconds == 0.0 {
        return Err("no footage sound or voice-over on the timeline to match".to_owned());
    }
    Ok(10.0 * (energy / seconds).log10())
}

pub async fn set_loudness(call: ToolCall) -> Answer {
    let ids = strings(call.args.get("clip_ids"), "")?;
    let project = live(&call.app, &call.project)?.project;
    let given = call.number("loudness");
    let (target, gains) = blocking(move || {
        let target = match given {
            Some(given) => given,
            None => footage_loudness(&project)?,
        };
        let mut gains = Vec::new();
        for id in &ids {
            let clip = project.clip(id).ok_or_else(|| format!("no clip {id}"))?;
            gains.push((id.clone(), gain_to(&project, clip, target)?));
        }
        Ok((target, gains))
    })
    .await?;
    save(&call, |project| {
        for (id, gain) in &gains {
            if let Some(clip) = project.clips.iter_mut().find(|clip| clip.id == *id) {
                if let ClipContent::Audio { volume_db, .. } = &mut clip.content {
                    *volume_db = f32_of(*gain);
                }
            }
        }
        Ok(())
    })?;
    Ok(text(format!(
        "set to {} LUFS: {}",
        fixed(target, 1),
        gains
            .iter()
            .map(|(id, gain)| format!("{id} volume {} dB", signed(*gain, 1)))
            .collect::<Vec<_>>()
            .join(", ")
    )))
}

// ---------------------------------------------------------------------------
// level_footage (footage_levels.ts)

/// The most a clip is turned up (a near-silent room boosted further is only noise) and down.
const MOST_UP: f64 = 24.0;
const MOST_DOWN: f64 = -12.0;

/// A stretch of a file.
#[derive(Clone)]
pub(crate) struct Stretch {
    pub path: PathBuf,
    pub from: f64,
    pub seconds: f64,
}

/// A footage clip and the stretch of it that's speech (`None`: nothing said in it).
pub(crate) struct Footage {
    pub clip: Clip,
    pub speech: Option<Stretch>,
}

/// The words' times of a file's transcript, if it's been transcribed.
fn word_times(app: &App, path: &str) -> Option<Vec<(f64, f64)>> {
    let raw = std::fs::read(app.media.paths(path).transcript).ok()?;
    let value: Value = serde_json::from_slice(&raw).ok()?;
    let words = value.get("words")?.as_array()?;
    Some(
        words
            .iter()
            .filter_map(|word| Some((word.get("start")?.as_f64()?, word.get("end")?.as_f64()?)))
            .collect(),
    )
}

/// The footage's sound clips (sound from video, on tracks that play), in timeline order: what plays is measured (the
/// cleaned file, its music taken out); whether it's footage, and its words, are the source's.
pub(crate) fn footage(app: &App, project: &Project) -> Vec<Footage> {
    let fps = project.fps();
    let mut words: HashMap<String, Option<Vec<(f64, f64)>>> = HashMap::new();
    let mut out = Vec::new();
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
        let Some(media) = project.media(media) else {
            continue;
        };
        let source = sound_source(project, media);
        if source.kind != MediaKind::Video || !media.has_audio {
            continue;
        }
        let said = words
            .entry(source.path.clone())
            .or_insert_with(|| word_times(app, &source.path));
        let from = *source_in;
        #[allow(clippy::cast_precision_loss)]
        let to = from + (clip.duration as f64 / fps) * speed;
        let speech = match said {
            // Not transcribed: the whole clip stands for its speech.
            None => Some(Stretch {
                path: PathBuf::from(&media.path),
                from,
                seconds: to - from,
            }),
            Some(said) => {
                let inside: Vec<&(f64, f64)> = said
                    .iter()
                    .filter(|(start, end)| *end > from && *start < to)
                    .collect();
                match (inside.first(), inside.last()) {
                    (Some(first), Some(last)) => Some(Stretch {
                        path: PathBuf::from(&media.path),
                        from: first.0.max(from),
                        seconds: last.1.min(to) - first.0.max(from),
                    }),
                    _ => None,
                }
            }
        };
        out.push(Footage {
            clip: clip.clone(),
            speech: speech.filter(|speech| speech.seconds > 0.05),
        });
    }
    out.sort_by_key(|one| one.clip.start);
    out
}

/// The voice-overs as heard, in LUFS (energy-averaged over their length; `None`: none).
fn voiceover_level(project: &Project) -> Option<f64> {
    let fps = project.fps();
    let (mut energy, mut seconds) = (0.0, 0.0);
    for clip in &project.clips {
        let ClipContent::Audio {
            media,
            source_in,
            speed,
            volume_db,
            ..
        } = &clip.content
        else {
            continue;
        };
        if !is_voiceover(project, clip)
            || project.track(&clip.track).is_some_and(|track| track.muted)
        {
            continue;
        }
        let Some(media) = project
            .media(media)
            .filter(|media| !media.is_sound_effect())
        else {
            continue;
        };
        #[allow(clippy::cast_precision_loss)]
        let length = clip.duration as f64 / fps;
        if let Ok((lufs, _)) = levels(Path::new(&media.path), *source_in, length * speed) {
            energy += length * 10f64.powf((lufs + f64::from(*volume_db)) / 10.0);
            seconds += length;
        }
    }
    (seconds > 0.0).then(|| 10.0 * (energy / seconds).log10())
}

/// A footage clip's gain.
struct Levelled {
    clip: String,
    /// The speech's loudness before the gain (`None`: nothing said in it).
    speech: Option<f64>,
    volume_db: f32,
}

/// The gain for each footage clip that brings its speech to `target` (default: the voice-overs' level); `untouched`
/// keeps to clips still at 0 dB.
fn level_footage_of(
    app: &App,
    project: &Project,
    target: Option<f64>,
    untouched: bool,
) -> Result<(f64, Vec<Levelled>), String> {
    let aim = match target {
        Some(target) => target,
        None => voiceover_level(project).ok_or("no voice-overs to match: give loudness in LUFS")?,
    };
    let clips = footage(app, project);
    let paths: BTreeSet<PathBuf> = clips
        .iter()
        .filter_map(|one| one.speech.as_ref().map(|speech| speech.path.clone()))
        .collect();
    edit_engine::loudness::prepare(&paths.into_iter().collect::<Vec<_>>());
    let mut levels_of: Vec<(Option<f64>, Option<f64>)> = clips
        .iter()
        .map(|one| {
            let speech = one
                .speech
                .as_ref()
                .and_then(|speech| levels(&speech.path, speech.from, speech.seconds).ok())
                .map(|(lufs, _)| lufs);
            let gain = speech
                .map(|speech| (((aim - speech) * 10.0).round() / 10.0).clamp(MOST_DOWN, MOST_UP));
            (speech, gain)
        })
        .collect();
    // Nothing said: the nearest clip of the same file's gain, else as it was.
    let end = |clip: &Clip| clip.start + clip.duration;
    let volume = |clip: &Clip| match &clip.content {
        ClipContent::Audio { volume_db, .. } => f64::from(*volume_db),
        _ => 0.0,
    };
    let measured = levels_of.clone();
    for (slot, one) in levels_of.iter_mut().zip(&clips) {
        if slot.1.is_some() {
            continue;
        }
        let own = &one.clip;
        let mut best: Option<f64> = None;
        let mut distance = i64::MAX;
        for (other, them) in measured.iter().zip(&clips) {
            let clip = &them.clip;
            if other.0.is_none() || clip_media(clip) != clip_media(own) {
                continue;
            }
            let away = (clip.start - end(own))
                .abs()
                .min((own.start - end(clip)).abs());
            if away < distance {
                best = other.1;
                distance = away;
            }
        }
        slot.1 = Some(best.unwrap_or_else(|| volume(own)));
    }
    let levels = clips
        .iter()
        .zip(levels_of)
        .filter(|(one, _)| !untouched || volume(&one.clip) == 0.0)
        .map(|(one, (speech, gain))| Levelled {
            clip: one.clip.id.clone(),
            speech,
            volume_db: f32_of(gain.unwrap_or(0.0)),
        })
        .collect();
    Ok((aim, levels))
}

pub async fn level_footage(call: ToolCall) -> Answer {
    let project = live(&call.app, &call.project)?.project;
    let untouched = call.flag("only_untouched") == Some(true);
    let target = call.number("loudness");
    let app = Arc::clone(&call.app);
    let (target, levels) =
        blocking(move || level_footage_of(&app, &project, target, untouched)).await?;
    let gains: HashMap<String, f32> = levels
        .iter()
        .map(|level| (level.clip.clone(), level.volume_db))
        .collect();
    save(&call, |project| {
        for clip in &mut project.clips {
            if let (Some(gain), ClipContent::Audio { volume_db, .. }) =
                (gains.get(&clip.id), &mut clip.content)
            {
                *volume_db = *gain;
            }
        }
        Ok(())
    })?;
    if levels.is_empty() {
        return Ok(text(if untouched {
            "every footage clip has been levelled already (only_untouched leaves those); run it without only_untouched to level them all again"
        } else {
            "no footage sound to level"
        }));
    }
    let said: Vec<String> = levels
        .iter()
        .map(|level| match level.speech {
            None => format!(
                "{} nothing said: {} dB",
                level.clip,
                signed(f64::from(level.volume_db), 1)
            ),
            Some(speech) => format!(
                "{} {} LUFS → {} dB",
                level.clip,
                fixed(speech, 1),
                signed(f64::from(level.volume_db), 1)
            ),
        })
        .collect();
    Ok(text(format!(
        "footage speech to {} LUFS:\n{}",
        fixed(target, 1),
        said.join("\n")
    )))
}

// ---------------------------------------------------------------------------
// clean_detect, clean_footage (clean_tools.ts)

pub async fn clean_detect(call: ToolCall) -> Answer {
    let media = call.string("media").map(str::to_owned);
    let force = call.flag("force") == Some(true);
    let (app, project) = (Arc::clone(&call.app), call.project.clone());
    let items = blocking(move || {
        crate::clean::detect_project_media(&app, &project, media.as_deref(), force)
    })
    .await?;
    #[derive(Serialize)]
    struct Detected {
        items: Vec<crate::clean::DetectSummary>,
    }
    Ok(text(pretty(&Detected { items })?))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct OverlayPreview {
    #[serde(rename = "project_id")]
    _project: Option<String>,
    media: String,
    start: f64,
    end: f64,
    #[serde(default)]
    guides: Vec<edit_engine::clean::overlays::Guide>,
}

pub async fn preview_overlays(call: ToolCall) -> Answer {
    let ask: OverlayPreview =
        serde_json::from_value(call.args).map_err(|e| format!("Invalid overlay preview. {e}"))?;
    let options = edit_engine::clean::overlays::Options {
        guides: ask.guides,
        remove_timestamp: false,
    };
    let made = crate::clean::watermark::preview(
        call.app,
        call.project,
        ask.media,
        [ask.start, ask.end],
        false,
        Some(options),
    )
    .await?;
    let said = pretty(&made)?;
    // The clips are made: a picture that can't be drawn doesn't undo them.
    let seen = blocking(move || {
        let (sheet, caption) = crate::clean::watermark::compare(&made)?;
        super::look::picture(&sheet, caption)
    })
    .await;
    let mut answer = text(said);
    match seen {
        Ok(picture) => answer.extend(picture),
        Err(error) => diag::warn("clean", &format!("picturing an overlay preview: {error}")),
    }
    Ok(answer)
}

/// JSON as `JSON.stringify(value, null, 2)` writes it.
fn pretty<T: Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string_pretty(value).map_err(|error| error.to_string())
}

/// How long `clean_footage` waits for a clean to end before answering with its job (ms; tests shorten it).
pub static CLEAN_QUICK_MS: AtomicU64 = AtomicU64::new(60_000);

/// A clean method as the clean names it (clean.ts `parseCleanMethod`).
pub fn clean_method(raw: &str) -> Result<&'static str, String> {
    Ok(match raw.trim().to_lowercase().as_str() {
        "auto" => "auto",
        "math" => "math",
        "texture" | "tex" | "textured" => "texture",
        "smooth" | "soft-fill" | "blur" | "fill" => "smooth",
        "keep" | "off" | "none" | "skip" => "keep",
        _ => {
            return Err(format!(
                "unknown method '{raw}' (expected auto, math, texture, smooth, or keep)"
            ))
        }
    })
}

fn clean_device(raw: &str) -> Result<String, String> {
    let said = raw.trim().to_lowercase();
    if matches!(said.as_str(), "auto" | "gpu" | "cpu") {
        return Ok(said);
    }
    Err(format!(
        "unknown device '{raw}' (expected auto, gpu, or cpu)"
    ))
}

fn clean_encoder(raw: &str) -> Result<&'static str, String> {
    Ok(match raw.trim().to_lowercase().as_str() {
        "hw-videotoolbox" | "vt" | "videotoolbox" => "hw-videotoolbox",
        "hw-nvenc" | "nvenc" => "hw-nvenc",
        "sw-x264" | "x264" | "cpu" | "sw" => "sw-x264",
        _ => {
            return Err(format!(
                "unknown encoder '{raw}' (expected hw-videotoolbox, hw-nvenc, or sw-x264)"
            ))
        }
    })
}

/// Seconds, mm:ss, hh:mm:ss or "end" (infinity).
pub fn time_spec(raw: &str) -> Result<f64, String> {
    let said = raw.trim().to_lowercase();
    if said == "end" || said == "inf" {
        return Ok(f64::INFINITY);
    }
    let numbers: Vec<f64> = said
        .split(':')
        .map(|part| js_number(part).filter(|n| n.is_finite() && *n >= 0.0))
        .collect::<Option<_>>()
        .ok_or_else(|| {
            format!("invalid timestamp '{raw}' (use seconds, mm:ss, hh:mm:ss, or end)")
        })?;
    match numbers.as_slice() {
        [seconds] => Ok(*seconds),
        [minutes, seconds] => Ok(minutes * 60.0 + seconds),
        [hours, minutes, seconds] => Ok(hours * 3600.0 + minutes * 60.0 + seconds),
        _ => Err(format!("invalid timestamp '{raw}'")),
    }
}

/// `Number(text)`: blank is 0, else the whole text as a number.
fn js_number(text: &str) -> Option<f64> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Some(0.0);
    }
    trimmed
        .parse::<f64>()
        .ok()
        .filter(|_| !trimmed.eq_ignore_ascii_case("nan") && !trimmed.to_lowercase().contains("inf"))
}

/// `<selector>:<method>` or `<selector>=<method>`.
pub fn override_spec(raw: &str) -> Result<Value, String> {
    let sep = if raw.contains(':') {
        ':'
    } else if raw.contains('=') {
        '='
    } else {
        return Err(format!(
            "invalid override '{raw}' (expected <selector>:<method>, e.g. subs:smooth)"
        ));
    };
    let (selector, method) = raw.split_once(sep).unwrap_or((raw, ""));
    let selector = selector.trim();
    if selector.is_empty() {
        return Err(format!("missing selector in override '{raw}'"));
    }
    Ok(json!([selector, clean_method(method.trim())?]))
}

/// `[selector@]<start>-<end>=<method>`.
pub fn range_spec(raw: &str) -> Result<Value, String> {
    let Some((lhs, method)) = raw.rsplit_once('=') else {
        return Err(format!(
            "invalid range '{raw}' (expected [selector@]<start>-<end>=<method>)"
        ));
    };
    let lhs = lhs.trim();
    let method = clean_method(method)?;
    let (selector, span) = match lhs.split_once('@') {
        Some((selector, span)) => {
            let selector = selector.trim();
            if selector.is_empty() {
                return Err(format!("empty selector before '@' in '{raw}'"));
            }
            (Some(selector), span.trim())
        }
        None => (None, lhs),
    };
    let Some((from, to)) = span.split_once('-') else {
        return Err(format!(
            "invalid range span '{span}' in '{raw}' (expected <start>-<end>)"
        ));
    };
    let start = time_spec(from)?;
    let end = time_spec(to)?;
    if end <= start {
        return Err(format!("range end must be after start in '{raw}'"));
    }
    let mut out = Map::new();
    out.insert("start".to_owned(), json!(start));
    // Infinity is written as null, as JSON.stringify writes it.
    out.insert(
        "end".to_owned(),
        if end.is_finite() {
            json!(end)
        } else {
            Value::Null
        },
    );
    if let Some(selector) = selector {
        out.insert("selector".to_owned(), json!(selector));
    }
    out.insert("method".to_owned(), json!(method));
    Ok(Value::Object(out))
}

/// `x0,y0,x1,y1[@start-end][=method|=subs|=track]`.
pub fn region_spec(raw: &str) -> Result<Value, String> {
    let mut lhs = raw.trim().to_owned();
    let mut method = None;
    let (mut subs, mut track) = (false, false);
    if let Some((before, suffix)) = lhs.clone().rsplit_once('=') {
        match suffix.trim().to_lowercase().as_str() {
            "subs" => subs = true,
            "track" => track = true,
            _ => method = Some(clean_method(suffix)?),
        }
        lhs = before.trim().to_owned();
    }
    let (mut start, mut end) = (None, None);
    if let Some((before, span)) = lhs.clone().split_once('@') {
        let span = span.trim().to_owned();
        lhs = before.trim().to_owned();
        match span.split_once('-') {
            None => {
                if !track {
                    return Err(format!(
                        "invalid time span '{span}' in custom region '{raw}'"
                    ));
                }
                start = Some(time_spec(&span)?);
            }
            Some((from, to)) => {
                let from = time_spec(from)?;
                let to = time_spec(to)?;
                if to <= from {
                    return Err(format!("custom region end must be after start in '{raw}'"));
                }
                (start, end) = (Some(from), Some(to));
            }
        }
    }
    let numbers: Option<Vec<f64>> = lhs
        .split(',')
        .map(|part| js_number(part).filter(|n| n.is_finite()))
        .collect();
    let bbox = match numbers.as_deref() {
        Some(&[x0, y0, x1, y1]) if x1 > x0 && y1 > y0 => vec![x0, y0, x1, y1],
        _ => {
            return Err(format!(
                "invalid box '{raw}' (expected x0,y0,x1,y1[@start-end][=method|=subs|=track])"
            ))
        }
    };
    let mut out = Map::new();
    out.insert("bbox".to_owned(), json!(bbox));
    let mut put = |key: &str, value: Option<f64>| {
        if let Some(value) = value {
            out.insert(
                key.to_owned(),
                if value.is_finite() {
                    json!(value)
                } else {
                    Value::Null
                },
            );
        }
    };
    put("start", start);
    put("end", end);
    if let Some(method) = method {
        out.insert("method".to_owned(), json!(method));
    }
    if subs {
        out.insert("subs".to_owned(), json!(true));
    }
    if track {
        out.insert("track".to_owned(), json!(true));
    }
    Ok(Value::Object(out))
}

fn listed(
    value: Option<&Value>,
    each: impl Fn(&Value) -> Result<Option<Value>, String>,
) -> Result<Option<Value>, String> {
    let Some(Value::Array(items)) = value else {
        return Ok(None);
    };
    let mut out = Vec::new();
    for item in items {
        if let Some(one) = each(item)? {
            out.push(one);
        }
    }
    Ok(Some(Value::Array(out)))
}

/// The tool's arguments as the clean reads them (clean.ts `CleanProjectArgs`).
pub fn clean_args(args: &Value) -> Result<crate::clean::Args, String> {
    let mut out = Map::new();
    let string = |name: &str| args.get(name).and_then(Value::as_str);
    let number = |name: &str| args.get(name).and_then(Value::as_f64);
    if let Some(media) = string("media") {
        out.insert("media".to_owned(), json!(media));
    }
    for key in ["only", "keep"] {
        if let Some(Value::Array(items)) = args.get(key) {
            let kept: Vec<&str> = items
                .iter()
                .filter_map(Value::as_str)
                .filter(|one| !one.trim().is_empty())
                .collect();
            out.insert(key.to_owned(), json!(kept));
        }
    }
    if let Some(method) = string("method") {
        out.insert("method".to_owned(), json!(clean_method(method)?));
    }
    if let Some(overrides) = listed(args.get("overrides"), |item| match item {
        Value::String(spec) => override_spec(spec).map(Some),
        Value::Object(rec) => match (
            rec.get("selector").and_then(Value::as_str),
            rec.get("method").and_then(Value::as_str),
        ) {
            (Some(selector), Some(method)) => Ok(Some(json!([selector, clean_method(method)?]))),
            _ => Ok(None),
        },
        _ => Ok(None),
    })? {
        out.insert("overrides".to_owned(), overrides);
    }
    if let Some(ranges) = listed(args.get("ranges"), |item| match item {
        Value::String(spec) => range_spec(spec).map(Some),
        Value::Object(rec) => {
            let (Some(start), Some(method)) = (
                rec.get("start").and_then(Value::as_f64),
                rec.get("method").and_then(Value::as_str),
            ) else {
                return Ok(None);
            };
            let mut one = Map::new();
            one.insert("start".to_owned(), json!(start));
            one.insert(
                "end".to_owned(),
                rec.get("end")
                    .and_then(Value::as_f64)
                    .map_or(Value::Null, |end| json!(end)),
            );
            if let Some(selector) = rec.get("selector").and_then(Value::as_str) {
                one.insert("selector".to_owned(), json!(selector));
            }
            one.insert("method".to_owned(), json!(clean_method(method)?));
            Ok(Some(Value::Object(one)))
        }
        _ => Ok(None),
    })? {
        out.insert("ranges".to_owned(), ranges);
    }
    if let Some(add) = listed(args.get("add"), |item| match item {
        Value::String(spec) => region_spec(spec).map(Some),
        Value::Object(rec) => {
            let bbox = rec
                .get("box")
                .and_then(Value::as_array)
                .or_else(|| rec.get("bbox").and_then(Value::as_array))
                .filter(|bbox| bbox.len() == 4)
                .and_then(|bbox| {
                    bbox.iter()
                        .map(|n| n.as_f64().filter(|n| n.is_finite()))
                        .collect::<Option<Vec<f64>>>()
                })
                .ok_or("each add entry needs box: [x0, y0, x1, y1]")?;
            let time = |a: &str, b: &str| {
                rec.get(a)
                    .and_then(Value::as_f64)
                    .or_else(|| rec.get(b).and_then(Value::as_f64))
            };
            let method = rec.get("method").and_then(Value::as_str);
            let subs = rec.get("kind").and_then(Value::as_str) == Some("subs")
                || rec.get("subs") == Some(&Value::Bool(true))
                || method.is_some_and(|method| method.eq_ignore_ascii_case("subs"));
            let mut one = Map::new();
            one.insert("bbox".to_owned(), json!(bbox));
            if let Some(start) = time("from", "start") {
                one.insert("start".to_owned(), json!(start));
            }
            if let Some(end) = time("to", "end") {
                one.insert("end".to_owned(), json!(end));
            }
            if let Some(method) = method.filter(|method| !method.eq_ignore_ascii_case("subs")) {
                one.insert("method".to_owned(), json!(clean_method(method)?));
            }
            if let Some(id) = rec.get("id").and_then(Value::as_str) {
                one.insert("id".to_owned(), json!(id));
            }
            if subs {
                one.insert("subs".to_owned(), json!(true));
            }
            Ok(Some(Value::Object(one)))
        }
        _ => Ok(None),
    })? {
        out.insert("add".to_owned(), add);
    }
    if let Some(Value::Object(rec)) = args.get("smooth") {
        let smooth: Map<String, Value> = [
            "expand",
            "feather",
            "border_blur",
            "temporal_radius",
            "texture_radius",
            "texture_strength",
        ]
        .iter()
        .filter_map(|key| {
            rec.get(*key)
                .filter(|value| value.is_number())
                .map(|value| ((*key).to_owned(), value.clone()))
        })
        .collect();
        if !smooth.is_empty() {
            out.insert("smooth".to_owned(), Value::Object(smooth));
        }
    }
    if let Some(expand) = number("subs_expand").filter(|n| n.is_finite() && *n >= 0.0) {
        out.insert("subsExpand".to_owned(), json!(js_round(expand)));
    }
    if args.get("model").is_some() {
        return Err("Footage cleaning is local. Omit the retired model option.".into());
    }
    if args.get("guides").is_some() || args.get("removeTimestamp").is_some() {
        let options: edit_engine::clean::overlays::Options = serde_json::from_value(json!({
            "guides":args.get("guides").cloned().unwrap_or_else(||json!([])),
            "removeTimestamp":args.get("removeTimestamp").cloned().unwrap_or(json!(false))
        }))
        .map_err(|e| format!("Invalid overlay settings. {e}"))?;
        options.validate_source(f64::MAX)?;
        if !options.guides.is_empty() || args.get("removeTimestamp").is_some() {
            string("media")
                .filter(|s| !s.trim().is_empty())
                .ok_or("Name one media item for guides or a camera clock change")?;
        }
        if !options.guides.is_empty() {
            out.insert("guides".into(), json!(options.guides));
        }
        if args.get("removeTimestamp").is_some() {
            out.insert("removeTimestamp".into(), json!(options.remove_timestamp));
        }
    }
    if let Some(threads) = args.get("threads").filter(|value| value.is_number()) {
        out.insert("threads".to_owned(), threads.clone());
    }
    if let Some(device) = string("device") {
        out.insert("device".to_owned(), json!(clean_device(device)?));
    }
    if let Some(encoder) = string("encoder") {
        out.insert("encoder".to_owned(), json!(clean_encoder(encoder)?));
    }
    if args.get("reset") == Some(&Value::Bool(true)) {
        out.insert("reset".to_owned(), json!(true));
    }
    if let Some(chunk) = args.get("chunk_seconds").filter(|value| value.is_number()) {
        out.insert("chunkSeconds".to_owned(), chunk.clone());
    }
    Ok(out)
}

/// `Math.round`.
#[allow(clippy::cast_possible_truncation)]
fn js_round(value: f64) -> i64 {
    (value + 0.5).floor() as i64
}

type Ended = Option<Result<Vec<crate::clean::Item>, String>>;

/// An agent's clean under way: what it was asked, and its end.
struct AgentRun {
    request: String,
    ended: tokio::sync::watch::Receiver<Ended>,
    remaining: tokio::sync::watch::Receiver<Option<Duration>>,
}

/// A finished result wins a race with the estimate. If the progress stream ends first,
/// the worker still gets to send its final result before the original deadline.
async fn initial_clean(
    mut ended: tokio::sync::watch::Receiver<Ended>,
    mut remaining: tokio::sync::watch::Receiver<Option<Duration>>,
    quick: Duration,
) -> Ended {
    tokio::select! {
        biased;
        done = ended.wait_for(Option::is_some) => done.ok()?.clone(),
        Ok(_) = remaining.wait_for(|left| left.is_some_and(|time| time > quick)) => None,
        () = tokio::time::sleep(quick) => None,
    }
}

/// The agents' cleans under way, by server home and job key.
static AGENT_RUNS: LazyLock<Mutex<HashMap<String, AgentRun>>> = LazyLock::new(Mutex::default);

/// A running clean in a line: its share done, chunks and time left (jobs.ts `chunkProgress`).
fn running_line(app: &App, key: &str) -> String {
    let job = app.jobs.get(key);
    let now = job
        .as_ref()
        .and_then(|job| crate::jobs::chunk_progress(job, crate::files::now_ms()));
    let chunks = now
        .as_ref()
        .and_then(|now| now.chunks)
        .map(|(done, total)| format!(", {done} of {total} chunks cleaned"))
        .unwrap_or_default();
    let left = now
        .as_ref()
        .and_then(|now| now.eta_s)
        .map(|eta| format!(", {} left", crate::waits::about(eta * 1000)))
        .unwrap_or_default();
    let percent = job
        .as_ref()
        .and_then(|job| job.args.get("percent").and_then(Value::as_f64))
        .map_or_else(
            || js_round(now.as_ref().map_or(0.0, |now| now.fraction) * 100.0),
            js_round,
        );
    let step = job
        .and_then(|job| job.step)
        .unwrap_or_else(|| "cleaning".to_owned());
    format!("{step}: {percent}%{chunks}{left}")
}

pub async fn clean_footage(call: ToolCall) -> Answer {
    let args = clean_args(&call.args)?;
    let app = Arc::clone(&call.app);
    let project = call.project.clone();
    let key = crate::jobs::key_of("clean", &project, "");
    let slot = format!("{}|{key}", app.store.home().display());
    let failed_before = super::work::clean_failed(&app, &project);
    let request = crate::mcp::stable_stringify(&Value::Object(args.clone()));
    let joined_run = {
        let runs = AGENT_RUNS.lock();
        runs.get(&slot)
            .filter(|run| run.request == request && run.ended.borrow().is_none())
            .map(|run| (run.ended.clone(), run.remaining.clone()))
    };
    let (ended, remaining, said) = match joined_run {
        Some((ended, remaining)) => (
            ended,
            remaining,
            Some("the same clean was already running: joined it"),
        ),
        None => {
            let mut replaced = false;
            if app.jobs.owned(&key) || app.cleans.running(&key) > 0 {
                if app.cleans.running(&key) == 0 {
                    return Err("a clean of this project is running on another machine: wait {for: [\"clean\"]} for it, or stop it in Edit first".into());
                }
                app.cleans.cancel_because(
                    &key,
                    "replaced by a newer clean_footage call (its finished chunks kept)",
                );
                // Ends as each of those runs ends: its engine stops at the next frame and its workers exit.
                while app.cleans.running(&key) > 0 {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                replaced = true;
            }
            // One waiting for room on the disk gives its row up too.
            replaced |= app.jobs.get(&key).is_some_and(|job| job.asleep());
            let (tell, ended) = tokio::sync::watch::channel(None);
            let (progress, remaining) = tokio::sync::watch::channel(None);
            AGENT_RUNS.lock().insert(
                slot.clone(),
                AgentRun {
                    request: request.clone(),
                    ended: ended.clone(),
                    remaining: remaining.clone(),
                },
            );
            let (run_app, run_project) = (Arc::clone(&app), project.clone());
            let ticket = crate::transcribe::uuid();
            let spawned = std::thread::Builder::new()
                .name(format!("clean-{project}"))
                .spawn(move || {
                    let result = crate::clean::clean_project_media(
                        &run_app,
                        &run_project,
                        &args,
                        crate::clean::RunAsk {
                            ticket: Some(ticket),
                            remaining: Some(progress),
                            ..crate::clean::RunAsk::default()
                        },
                    );
                    if let Err(error) = &result {
                        diag::warn("clean", &format!("{run_project}: {error}"));
                    }
                    let _ = tell.send(Some(result));
                });
            if let Err(error) = spawned {
                AGENT_RUNS.lock().remove(&slot);
                return Err(format!("starting the clean: {error}").into());
            }
            (
                ended,
                remaining,
                replaced.then_some(
                    "replaced the clean that was running (its finished chunks are reused)",
                ),
            )
        }
    };
    let quick = Duration::from_millis(CLEAN_QUICK_MS.load(Ordering::Relaxed));
    let outcome =
        crate::agent::while_waiting(&app, &project, initial_clean(ended, remaining, quick)).await;
    {
        let mut runs = AGENT_RUNS.lock();
        if runs
            .get(&slot)
            .is_some_and(|run| run.ended.borrow().is_some())
        {
            runs.remove(&slot);
        }
    }
    #[derive(Serialize)]
    struct Done {
        #[serde(skip_serializing_if = "Option::is_none")]
        last_time: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<&'static str>,
        items: Vec<crate::clean::Item>,
    }
    #[derive(Serialize)]
    struct Running {
        running: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<&'static str>,
        now: String,
        next: &'static str,
    }
    match outcome {
        Some(Err(error)) => Err(error.into()),
        Some(Ok(items)) => Ok(text(pretty(&Done {
            last_time: failed_before,
            note: said,
            items,
        })?)),
        None => Ok(text(pretty(&Running {
            now: running_line(&app, &key),
            running: key,
            note: said,
            next: "It runs in the background, carried on through a restart. Go on with other work; wait {for: [\"clean\"]} says how it ended: what changed on the timeline, what wasn't removed, or why it failed.",
        })?)),
    }
}

// ---------------------------------------------------------------------------
// smooth_slow_motion (broll.ts)

/// Why a smoothing didn't land.
enum Unsmoothed {
    /// The edit moved on (the clip cut or changed): nothing to smooth, not a failure.
    Superseded(String),
    CrossesCut(String),
    Failed(String),
}

impl From<String> for Unsmoothed {
    fn from(said: String) -> Self {
        Self::Failed(said)
    }
}

impl Unsmoothed {
    fn message(&self) -> &str {
        match self {
            Self::Superseded(said) | Self::CrossesCut(said) | Self::Failed(said) => said,
        }
    }
}

/// What a smoothing render was made from: media, in point and speed.
fn source_of(clip: &Clip) -> Option<String> {
    match &clip.content {
        ClipContent::Video {
            media,
            source_in,
            speed,
            ..
        } => Some(format!("{media}|{source_in}|{speed}")),
        _ => None,
    }
}

/// One smoothing render at a time, in a lane of its own.
static SMOOTHING_SLOT: LazyLock<tokio::sync::Semaphore> =
    LazyLock::new(|| tokio::sync::Semaphore::new(1));

/// Clips being smoothed in the background, by server home and project.
static SMOOTHING: LazyLock<Mutex<HashMap<String, HashSet<String>>>> = LazyLock::new(Mutex::default);

/// Remember a cut refusal only for that exact source stretch. Moving a
/// clip on the timeline doesn't change it, trimming either edge does.
struct RefusedSmooth {
    shape: String,
    why: String,
}
type RefusedByProject = HashMap<String, HashMap<String, RefusedSmooth>>;
static REFUSED_SMOOTH: LazyLock<Mutex<RefusedByProject>> = LazyLock::new(Mutex::default);

fn smooth_shape(clip: &Clip) -> Option<String> {
    source_of(clip).map(|source| format!("{source}|{}", clip.duration))
}

/// The longest one stage of a smoothing may take.
const SMOOTH_LIMIT: Duration = Duration::from_secs(120);

fn display(value: f64) -> String {
    crate::transcribe::js_json_number(value)
}

// Refine a two-frame-per-second candidate with FFmpeg. On failure we still
// have the coarse estimate. A successful scan with no strong cut clears it.
pub(super) async fn exact_cut(source: &str, rough: f64) -> Option<f64> {
    let from = (rough - 0.6).max(0.);
    let path = Path::new(source);
    let mut argv = vec![
        edit_engine::util::ffmpeg().to_string_lossy().into_owned(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "info".into(),
    ];
    if edit_engine::util::is_url(path) {
        argv.extend([
            "-protocol_whitelist".into(),
            edit_engine::util::protocols(path).into(),
        ]);
        argv.extend(
            edit_engine::util::url_args(path)
                .iter()
                .map(|s| (*s).to_owned()),
        );
    }
    argv.extend(
        [
            "-ss",
            &fixed(from, 3),
            "-t",
            "1.2",
            "-i",
            source,
            "-an",
            "-vf",
            "scale=160:-2,select='gte(scene,0.25)',metadata=print",
            "-f",
            "null",
            "-",
        ]
        .map(str::to_owned),
    );
    let Ok(output) = crate::process::run_async(argv, Duration::from_secs(30)).await else {
        return Some(rough);
    };
    let mut best = 0.;
    let mut found = None;
    let mut at = None;
    for line in output.stderr_text().lines() {
        let read = |key: &str| {
            line.split_once(key)?
                .1
                .split_whitespace()
                .next()?
                .parse::<f64>()
                .ok()
        };
        if let Some(t) = read("pts_time:") {
            at = Some(t);
        }
        if let (Some(t), Some(score)) = (at, read("lavfi.scene_score=")) {
            if score > best {
                best = score;
                found = Some(from + t);
            }
        }
    }
    found.or_else(|| (!output.status.success()).then_some(rough))
}

/// Prepare an input only for a remote file or a cut inside the interpolation
/// padding. Hold the final frame before that cut, keeping the full duration
/// required by the smoother without feeding it any of the following shot.
fn smooth_stretch(
    path: &str,
    source_in: f64,
    length: f64,
    stop: f64,
    local: &Path,
) -> Option<Vec<String>> {
    let input = Path::new(path);
    if stop >= length && !edit_engine::util::is_url(input) {
        return None;
    }
    let mut argv = vec![edit_engine::util::ffmpeg().to_string_lossy().into_owned()];
    argv.extend(
        [
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-protocol_whitelist",
            edit_engine::util::protocols(input),
        ]
        .map(str::to_owned),
    );
    argv.extend(
        edit_engine::util::url_args(input)
            .iter()
            .map(|s| (*s).to_owned()),
    );
    argv.extend([
        "-ss".to_owned(),
        fixed(source_in, 4),
        "-t".into(),
        fixed(stop, 4),
        "-i".into(),
        path.to_owned(),
    ]);
    if stop < length {
        argv.extend([
            "-vf".to_owned(),
            format!(
                "tpad=stop_mode=clone:stop_duration={}",
                fixed(length - stop + 0.1, 3)
            ),
        ]);
    }
    argv.extend(
        [
            "-an",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-crf",
            "12",
            "-threads",
            "2",
        ]
        .map(str::to_owned),
    );
    argv.push(local.to_string_lossy().into_owned());
    Some(argv)
}

/// Smooths one slowed clip and swaps the render in at 1× (broll.ts `smoothSlowMotion`).
async fn smooth_one(app: &Arc<App>, project_id: &str, clip_id: &str) -> Result<Value, Unsmoothed> {
    let live = app
        .store
        .get(project_id)
        .ok_or("no such project".to_owned())?;
    let project = live.project;
    let clip = project
        .clip(clip_id)
        .ok_or_else(|| format!("no clip {clip_id}"))?
        .clone();
    let ClipContent::Video {
        media,
        source_in,
        speed,
        ..
    } = &clip.content
    else {
        return Err("only video clips can be slowed smoothly".to_owned().into());
    };
    let (source_in, speed) = (*source_in, *speed);
    let source = project
        .media(media)
        .ok_or("the clip's media is missing".to_owned())?
        .clone();
    if let Some(baked) = crate::slowed::smoothed_info(&source) {
        let original = baked.of.as_ref().map_or_else(
            || "its original media".to_owned(),
            |of| format!("{of}, the original it was rendered from"),
        );
        return Err(format!(
            "{} already has {}× slow motion baked into it; slowing it again compounds it. Use {original} instead",
            source.name,
            display(baked.speed)
        )
        .into());
    }
    if speed >= 0.999 {
        return Err(format!(
            "{clip_id} plays at {}×; slow it first (speed below 1, e.g. 0.5)",
            display(speed)
        )
        .into());
    }
    let fps = project.fps();
    // Interpolation loses a few frames at the ends: a little more than the clip plays, so it covers it at 1×.
    #[allow(clippy::cast_precision_loss)]
    let length = (clip.duration as f64 / fps + 0.25) * speed;
    let played = source_in + length - 0.25 * speed;
    let cuts = crate::seats::cuts_of(app, &source.path)
        .await
        .unwrap_or_default();
    let mut stop = length;
    for rough in crate::seats::lone(&cuts)
        .into_iter()
        .filter(|t| *t > source_in - 0.6 && *t < source_in + length + 0.6)
    {
        if let Some(cut) = exact_cut(&source.path, rough).await {
            if cut > source_in + 0.02 && cut < played - 0.02 {
                return Err(Unsmoothed::CrossesCut(format!("{clip_id} plays across a cut in its footage {:.2} s in: split it at the cut (or trim it to one side) before smoothing",cut-source_in)));
            }
            if cut >= played - 0.02 && cut < source_in + length {
                stop = stop.min((cut - source_in - 0.04).max(0.1));
            }
        }
    }
    let dir = app.store.uploads_dir(project_id).join("smooth");
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let stem = Path::new(&source.name).file_stem().map_or_else(
        || "clip".to_owned(),
        |stem| stem.to_string_lossy().into_owned(),
    );
    let smoother = crate::slowed::current_smoother();
    let (width, height) = (project.settings.width, project.settings.height);
    let mut parts = vec![
        smoother.to_owned(),
        edit_engine::media::media_key(Path::new(&source.path)),
        format!("{width}x{height}"),
        source.path.clone(),
        fixed(source_in, 4),
        fixed(length, 4),
        fixed(speed, 4),
        display(fps),
    ];
    if stop < length {
        parts.push(format!("held-at-{}", fixed(stop, 4)));
    }
    let key = crate::effects::fingerprint(&parts);
    let out = dir.join(format!("{stem}-{}x-{key}.mp4", fixed(speed, 2)));
    if !crate::files::is_file(&out) {
        let _turn = SMOOTHING_SLOT
            .acquire()
            .await
            .map_err(|error| error.to_string())?;
        let job = crate::jobs::key_of("smooth", project_id, clip_id);
        app.jobs.beat(&job);
        if !crate::files::is_file(&out) {
            // Only an actively encoding local export takes priority. A queued
            // export may itself be waiting for this clip to finish.
            while app.exports.local_running() {
                app.jobs.beat(&job);
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            // A queued request may already be obsolete: never minutes on it.
            let now = app
                .store
                .get(project_id)
                .ok_or("project vanished".to_owned())?;
            let current = now.project.clip(clip_id).ok_or_else(|| {
                Unsmoothed::Superseded("clip was removed before smoothing".to_owned())
            })?;
            if source_of(current) != source_of(&clip) || current.duration > clip.duration {
                return Err(Unsmoothed::Superseded(format!(
                    "{clip_id} changed before smoothing started; skipped"
                )));
            }
            let (out, dir, path) = (out.clone(), dir.clone(), source.path.clone());
            let stem_key = format!("{stem}-{key}");
            blocking(move || {
                let local = dir.join(format!("{stem_key}.source.mp4"));
                let stretch = smooth_stretch(&path, source_in, length, stop, &local);
                let (input, start) = if let Some(argv) = &stretch {
                    match crate::process::run(argv, SMOOTH_LIMIT) {
                        Ok(done) if done.status.success() => {}
                        Ok(done) => {
                            let _ = std::fs::remove_file(&local);
                            return Err(format!(
                                "couldn't read the stretch to smooth: {}; kept the original slowed clip",
                                crate::process::last_line(&done.stderr_text(), "it failed")
                            ))
                        }
                        Err(error) => {
                            let _ = std::fs::remove_file(&local);
                            return Err(format!(
                                "couldn't read the stretch to smooth: {error}; kept the original slowed clip"
                            ))
                        }
                    }
                    (local.to_string_lossy().into_owned(), 0.0)
                } else {
                    (path, source_in)
                };
                let made = crate::slowed::render(&crate::slowed::Ask {
                    input,
                    start,
                    length,
                    speed,
                    fps,
                    width,
                    height,
                    out,
                    limit: SMOOTH_LIMIT,
                });
                if stretch.is_some() {
                    let _ = std::fs::remove_file(&local);
                }
                made.map(|_| ())
            })
            .await?;
        }
    }
    swap_in_smooth(app, project_id, &clip, &out, fps).await
}

/// Puts a smoothed render in place of the slowed clip it was made from, at 1×.
async fn swap_in_smooth(
    app: &Arc<App>,
    project_id: &str,
    rendered: &Clip,
    out: &Path,
    fps: f64,
) -> Result<Value, Unsmoothed> {
    let changed = || {
        Unsmoothed::Superseded(format!(
            "{} changed while smoothing; kept the current clip",
            rendered.id
        ))
    };
    let before = app
        .store
        .get(project_id)
        .ok_or("project vanished".to_owned())?;
    let now = before
        .project
        .clip(&rendered.id)
        .ok_or_else(|| Unsmoothed::Superseded("the clip went away".to_owned()))?;
    if source_of(now) != source_of(rendered) || now.duration > rendered.duration {
        return Err(changed());
    }
    let path = out.to_path_buf();
    let probe = blocking(move || edit_engine::media::probe(&path)).await?;
    let ClipContent::Video {
        media: from_media,
        source_in: from_in,
        speed: from_speed,
        ..
    } = &rendered.content
    else {
        return Err("only video clips can be slowed smoothly".to_owned().into());
    };
    let made_from = crate::slowed::Smoothed {
        of: Some(from_media.clone()),
        source_in: *from_in,
        speed: *from_speed,
    };
    let out_text = out.to_string_lossy().into_owned();
    let mut gone = false;
    let saved = crate::changes::as_call("smooth_slow_motion", "edit", || {
        app.store.update(project_id, crate::mcp::ORIGIN, |project| {
            let Some(clip) = project.clip(&rendered.id) else {
                gone = true;
                return Err("the clip went away".to_owned());
            };
            if source_of(clip) != source_of(rendered) || clip.duration > rendered.duration {
                gone = true;
                return Err(format!("{} changed while smoothing; kept the current clip", rendered.id));
            }
            let smooth = match project.media.iter().find(|media| media.path == out_text) {
                Some(media) => media.id.clone(),
                None => {
                    let id = project.fresh_id("m");
                    let made: Media = serde_json::from_value(json!({
                        "id": id,
                        "name": out.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(),
                        "path": out_text,
                        "kind": probe.kind,
                        "duration": probe.duration,
                        "width": probe.width,
                        "height": probe.height,
                        "fps": probe.fps,
                        "has_audio": probe.has_audio,
                    }))
                    .map_err(|error| error.to_string())?;
                    project.media.push(made);
                    id
                }
            };
            if let Some(made) = project.media.iter_mut().find(|media| media.id == smooth) {
                crate::slowed::mark_smoothed(made, &made_from);
            }
            let clip = project
                .clips
                .iter_mut()
                .find(|clip| clip.id == rendered.id)
                .ok_or("the clip went away")?;
            #[allow(clippy::cast_precision_loss)]
            let seconds = clip.duration as f64 / fps;
            if let ClipContent::Video {
                media,
                source_in,
                speed,
                ..
            } = &mut clip.content
            {
                media.clone_from(&smooth);
                *source_in = 0.0;
                *speed = 1.0;
            }
            Ok(json!({"clip": rendered.id, "media": smooth, "seconds": seconds}))
        })
    });
    let (_, done) = saved.map_err(|said| {
        if gone {
            Unsmoothed::Superseded(said)
        } else {
            Unsmoothed::Failed(said)
        }
    })?;
    app.media.ensure(&out.to_string_lossy(), &probe, false);
    // A cloud project's copy of it goes up in the background.
    crate::cloud_media::backfill_soon(app, project_id);
    Ok(done)
}

/// Smooths slowed clips without waiting: each swaps in when its render is done. A clip already being smoothed is
/// left to it. The clips started.
pub(crate) fn smooth_in_background(
    app: &Arc<App>,
    project_id: &str,
    clips: &[String],
) -> Vec<String> {
    let slot = format!("{}|{project_id}", app.store.home().display());
    let mut started = Vec::new();
    let live = app.store.get(project_id);
    for clip in clips {
        let shape = live
            .as_ref()
            .and_then(|one| one.project.clip(clip))
            .and_then(smooth_shape);
        if let Some(refused) = REFUSED_SMOOTH.lock().get_mut(&slot) {
            if refused
                .get(clip)
                .is_some_and(|before| Some(&before.shape) == shape.as_ref())
            {
                continue;
            }
            refused.remove(clip);
        }
        if !SMOOTHING
            .lock()
            .entry(slot.clone())
            .or_default()
            .insert(clip.clone())
        {
            continue;
        }
        started.push(clip.clone());
        let mut args = Map::new();
        args.insert("clip".to_owned(), json!(clip));
        let job = app.jobs.begin("smooth", project_id, args, clip, None);
        let (app, project, clip, slot) = (
            Arc::clone(app),
            project_id.to_owned(),
            clip.clone(),
            slot.clone(),
        );
        let mut timer = app.pace.smooth(&job);
        tokio::spawn(async move {
            match smooth_one(&app, &project, &clip).await {
                Ok(_) => timer.finished(),
                Err(Unsmoothed::Superseded(why)) => {
                    diag::info(
                        "agent",
                        &format!("not smoothing {clip} in {project}: {why}"),
                    );
                }
                Err(Unsmoothed::CrossesCut(why)) => {
                    if let Some(shape) = shape {
                        let why = why
                            .strip_prefix(&format!("{clip} "))
                            .unwrap_or(&why)
                            .to_owned();
                        REFUSED_SMOOTH
                            .lock()
                            .entry(slot.clone())
                            .or_default()
                            .insert(clip.clone(), RefusedSmooth { shape, why });
                    }
                }
                Err(Unsmoothed::Failed(why)) => {
                    diag::warn("agent", &format!("smoothing {clip} in {project}: {why}"));
                }
            }
            app.jobs.end(&job);
            let mut all = SMOOTHING.lock();
            if let Some(pending) = all.get_mut(&slot) {
                pending.remove(&clip);
                if pending.is_empty() {
                    all.remove(&slot);
                }
            }
        });
    }
    started
}

/// Clip ids the agent should expect to change as their smooth renders land.
pub(super) fn smoothing_pending(app: &App, project: &str) -> Vec<String> {
    let slot = format!("{}|{project}", app.store.home().display());
    let mut ids: Vec<_> = SMOOTHING
        .lock()
        .get(&slot)
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    let current = app.store.get(project);
    let mut refusals = REFUSED_SMOOTH.lock();
    if let Some(items) = refusals.get_mut(&slot) {
        items.retain(|clip, before| {
            let shape = current
                .as_ref()
                .and_then(|one| one.project.clip(clip))
                .and_then(smooth_shape);
            if shape.as_ref() != Some(&before.shape) {
                return false;
            }
            ids.push(format!("{clip} (not smoothed: {})", before.why));
            true
        });
        if items.is_empty() {
            refusals.remove(&slot);
        }
    }
    ids.sort();
    ids
}

/// How many clips of a project are smoothing in the background.
pub fn smoothing_count(app: &App, project_id: &str) -> usize {
    SMOOTHING
        .lock()
        .get(&format!("{}|{project_id}", app.store.home().display()))
        .map_or(0, HashSet::len)
}

pub async fn smooth_slow_motion(call: ToolCall) -> Answer {
    let mut clips = match call.arg("clip_ids") {
        None => Vec::new(),
        Some(value) => strings(Some(value), "")?,
    };
    if let Some(clip) = call.string("clip_id") {
        clips.push(clip.to_owned());
    }
    if clips.is_empty() {
        return Err("give clip_id or clip_ids".into());
    }
    if call.flag("wait") != Some(true) {
        let started = smooth_in_background(&call.app, &call.project, &clips);
        let count = smoothing_count(&call.app, &call.project);
        let still = match count {
            0 => String::new(),
            1 => " Still running: a clip smoothing. Go on with other work.".to_owned(),
            many => format!(" Still running: {many} clips smoothing. Go on with other work."),
        };
        return Ok(text(format!(
            "smoothing {} clip(s) in the background ({}); each swaps in when done.{still}",
            started.len(),
            started.join(", ")
        )));
    }
    let mut out = Vec::new();
    let mut failed = Vec::new();
    for clip in &clips {
        match smooth_one(&call.app, &call.project, clip).await {
            Ok(value) => out.push(crate::mcp::stable_stringify(&value)),
            Err(why) => failed.push(format!("{clip}: {}", why.message())),
        }
    }
    if out.is_empty() {
        return Err(failed.join("\n").into());
    }
    out.extend(failed.iter().map(|failure| format!("failed {failure}")));
    Ok(text(out.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_a_measured_long_clean_returns_before_its_deadline() {
        use futures_util::FutureExt;
        let quick = Duration::from_secs(60);
        let (finish, ended) = tokio::sync::watch::channel(None);
        let (pace, left) = tokio::sync::watch::channel(None);
        let first = initial_clean(ended.clone(), left.clone(), quick);
        tokio::pin!(first);
        assert!(first.as_mut().now_or_never().is_none());
        pace.send(Some(quick)).unwrap();
        assert!(first.as_mut().now_or_never().is_none());
        pace.send(Some(Duration::from_secs(90))).unwrap();
        assert!(matches!(first.as_mut().now_or_never(), Some(None)));
        // A caller joining the same clean sees its estimate immediately.
        assert!(matches!(
            initial_clean(ended.clone(), left.clone(), quick).now_or_never(),
            Some(None)
        ));
        finish.send(Some(Err("stopped".to_owned()))).unwrap();
        assert!(
            matches!(initial_clean(ended, left, quick).await, Some(Err(why)) if why == "stopped")
        );
    }

    #[tokio::test]
    async fn a_clean_can_finish_without_a_time_estimate() {
        use futures_util::FutureExt;
        let (finish, ended) = tokio::sync::watch::channel(None);
        let (pace, left) = tokio::sync::watch::channel(None);
        drop(pace);
        let answer = initial_clean(ended, left, Duration::from_secs(60));
        tokio::pin!(answer);
        assert!(answer.as_mut().now_or_never().is_none());
        finish.send(Some(Ok(Vec::new()))).unwrap();
        assert!(matches!(answer.await, Some(Ok(items)) if items.is_empty()));
    }

    #[test]
    fn an_overlay_preview_accepts_timed_guides_but_never_a_clock_override_or_a_file() {
        let mut request = json!({
            "media":"m1","start": 62.,"end":72.,
            "guides":[{"kind":"logo","bounds":[0.05,0.72,0.19,0.9],"start":0.,"end":4.}]
        });
        let preview = serde_json::from_value::<OverlayPreview>(request.clone()).unwrap();
        assert_eq!(preview.guides.len(), 1);
        for key in ["removeTimestamp", "file", "astra"] {
            request[key] = json!(true);
            assert!(serde_json::from_value::<OverlayPreview>(request.clone()).is_err());
            request.as_object_mut().unwrap().remove(key);
        }
        request["guides"][0]["kind"] = json!("timestamp");
        assert!(serde_json::from_value::<OverlayPreview>(request).is_err());
    }

    #[test]
    fn a_cut_refusal_follows_the_source_until_the_clip_is_trimmed() {
        let mut clip:Clip=serde_json::from_value(json!({"id":"c1","track":"v1","start":0,"duration":60,"type":"video","media":"m1","source_in":3.5,"speed":0.5})).unwrap();
        let shape = smooth_shape(&clip);
        assert!(shape.is_some());
        clip.start = 40;
        assert_eq!(smooth_shape(&clip), shape);
        clip.duration = 30;
        assert_ne!(smooth_shape(&clip), shape);
    }

    #[test]
    fn smoothing_holds_the_last_frame_instead_of_shortening_a_clip_at_a_cut() {
        let local = Path::new("held.mp4");
        assert!(smooth_stretch("source.mp4", 2., 3.125, 3.125, local).is_none());
        let args = smooth_stretch("source.mp4", 2., 3.125, 2.96, local).unwrap();
        assert!(args.windows(2).any(|pair| pair == ["-t", "2.9600"]));
        assert!(args
            .windows(2)
            .any(|pair| pair == ["-vf", "tpad=stop_mode=clone:stop_duration=0.265"]));
        let remote =
            smooth_stretch("https://example.invalid/clip", 2., 3.125, 3.125, local).unwrap();
        assert!(!remote.iter().any(|arg| arg == "-vf"));
    }

    #[test]
    fn clean_specs_read_as_the_bun_server_reads_them() {
        assert_eq!(time_spec("1:02").unwrap(), 62.0);
        assert_eq!(time_spec("1:00:01").unwrap(), 3601.0);
        assert!(time_spec("end").unwrap().is_infinite());
        assert!(time_spec("x").is_err());
        assert_eq!(
            override_spec("subs:smooth").unwrap(),
            json!(["subs", "smooth"])
        );
        assert_eq!(
            override_spec("logo1=off").unwrap(),
            json!(["logo1", "keep"])
        );
        assert_eq!(
            range_spec("subs1@0:48-0:55=smooth").unwrap(),
            json!({"start": 48.0, "end": 55.0, "selector": "subs1", "method": "smooth"})
        );
        assert_eq!(
            range_spec("10-end=keep").unwrap(),
            json!({"start": 10.0, "end": null, "method": "keep"})
        );
        assert!(range_spec("5-2=keep").is_err());
        assert_eq!(
            region_spec("0,0,100,50@1-3=subs").unwrap(),
            json!({"bbox": [0.0, 0.0, 100.0, 50.0], "start": 1.0, "end": 3.0, "subs": true})
        );
        assert!(region_spec("0,0,100").is_err());
        let args = clean_args(&json!({
            "method": "blur", "subs_expand": 2.4, "chunk_seconds": 15, "encoder": "x264",
            "add": [{"box": [1, 2, 3, 4], "from": 1, "kind": "subs"}],
        }))
        .unwrap();
        assert_eq!(args.get("method"), Some(&json!("smooth")));
        assert_eq!(args.get("subsExpand"), Some(&json!(2)));
        assert_eq!(args.get("encoder"), Some(&json!("sw-x264")));
        assert_eq!(
            args.get("add"),
            Some(&json!([{"bbox": [1.0, 2.0, 3.0, 4.0], "start": 1.0, "subs": true}]))
        );
        assert!(clean_args(&json!({"method": "sparkle"})).is_err());
    }
}
