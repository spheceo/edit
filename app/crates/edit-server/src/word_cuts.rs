//! Cuts that clip a word, and `extend_clip` putting the time back (edit_review.ts `cutMidWord`, `narrationCutOff`;
//! project.ts `insertTime`; edit_tools.ts `extendClip`).
//!
//! `cut_mid_word`: footage sound whose in or out point falls inside a word that goes on past it (unless the next clip
//! carries the same moment on). `narration_cut_off`: the narrator's words just outside a voice-over's in or out point
//! that no clip plays, running on into it without a pause. `extend_clip` (no arguments fixes every one) lengthens
//! each such cut until the word is whole, latest first, putting the time into every track so the rest of the
//! timeline moves on; given clips and `seconds`, it lengthens those anyway. Only transcripts already made are read:
//! nothing is transcribed here.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use edit_core::{Clip, ClipContent, Keyframe, MediaKind, Project};
use serde_json::{json, Map, Value};

use crate::captions_core::sound_source_id;
use crate::mcp::registry::{text, Answer, ToolCall};
use crate::mcp::tools::footage::is_voiceover;
use crate::mcp::tools::project::linked_with;
use crate::transcribe::Transcript;
use crate::App;

/// Longer than this, a word's times are the transcriber's mistake.
const LONGEST_WORD: f64 = 2.0;
/// A gap between the narrator's words (s) that ends a phrase.
const PHRASE_PAUSE: f64 = 0.6;
/// The most a clipped word may add (s); a narration cut off a whole phrase may add more.
const MOST_ADDED: f64 = 1.0;
const MOST_NARRATION: f64 = 2.5;
const EXTEND: &str =
    "extend_clip (no arguments fixes every one: the word plays to its end and the rest of the timeline moves on)";

/// Every transcript already made, by media id (a music-removed copy reads its source's words).
pub fn cached_transcripts(
    app: &App,
    project: &Project,
    footage_only: bool,
) -> HashMap<String, Transcript> {
    let mut out = HashMap::new();
    for media in &project.media {
        if !media.has_audio || (footage_only && media.kind != MediaKind::Video) {
            continue;
        }
        if let Some(transcript) = crate::captions_core::cached_transcript(app, media) {
            out.insert(media.id.clone(), transcript);
        }
    }
    for media in &project.media {
        let Some(of) = crate::house_rules::cleaned_info(media).map(|info| info.of) else {
            continue;
        };
        if let Some(words) = out.get(&of).cloned() {
            out.insert(media.id.clone(), words);
        }
    }
    out
}

/// A cut that clips a word: the audio clip, its side, and the source second the word ends (out) or starts (in).
#[derive(Clone, Debug)]
pub struct WordCut {
    pub kind: &'static str,
    pub clip: String,
    pub side: Side,
    pub reach: f64,
    pub report: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Side {
    In,
    Out,
}

impl Side {
    fn word(self) -> &'static str {
        match self {
            Side::In => "in",
            Side::Out => "out",
        }
    }
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn audio(clip: &Clip) -> Option<(&str, f64, f64, f32)> {
    match &clip.content {
        ClipContent::Audio {
            media,
            source_in,
            speed,
            volume_db,
            ..
        } => Some((media, *source_in, *speed, *volume_db)),
        _ => None,
    }
}

/// Footage cut inside a word (edit_review.ts `cutMidWord`).
pub fn cut_mid_word(project: &Project, transcripts: &HashMap<String, Transcript>) -> Vec<WordCut> {
    let fps = project.fps();
    let margin = 0.06;
    let mut issues = Vec::new();
    let voice_overs: Vec<&Clip> = project
        .clips
        .iter()
        .filter(|clip| audio(clip).is_some() && clip.name.as_deref() == Some("Voice-over"))
        .collect();
    let sounds: Vec<&Clip> = project
        .clips
        .iter()
        .filter(|clip| {
            audio(clip).is_some_and(|(media, _, _, volume)| {
                volume > -40.0
                    && !project.track(&clip.track).is_some_and(|track| track.muted)
                    && project
                        .media(&sound_source_id(project, media))
                        .is_some_and(|media| media.kind == MediaKind::Video)
            })
        })
        .collect();
    let narration_near = |frame: i64, after: bool| {
        voice_overs.iter().any(|other| {
            if after {
                other.start >= frame && (other.start - frame) as f64 <= fps
            } else {
                other.end() <= frame && (frame - other.end()) as f64 <= fps
            }
        })
    };
    for clip in &sounds {
        let Some((media, source_in, speed, _)) = audio(clip) else {
            continue;
        };
        let Some(transcript) = transcripts.get(media) else {
            continue;
        };
        let from = source_in;
        let to = source_in + (clip.duration as f64 / fps) * speed;
        let source = sound_source_id(project, media);
        let carried = |at: f64, frame: i64| {
            sounds.iter().any(|other| {
                let Some((other_media, other_in, other_speed, _)) = audio(other) else {
                    return false;
                };
                other.id != clip.id
                    && sound_source_id(project, other_media) == source
                    && (if frame == clip.start {
                        other.end()
                    } else {
                        other.start
                    } - frame)
                        .abs()
                        <= 1
                    && ((if frame == clip.start {
                        other_in + (other.duration as f64 / fps) * other_speed
                    } else {
                        other_in
                    }) - at)
                        .abs()
                        <= 0.1
            })
        };
        let out_margin = if narration_near(clip.end(), true) {
            0.0
        } else {
            margin
        };
        let in_margin = if narration_near(clip.start, false) {
            0.0
        } else {
            margin
        };
        for word in &transcript.words {
            if word.start >= to - out_margin && word.start >= from - margin {
                continue;
            }
            if word.end + LONGEST_WORD < from && word.start + LONGEST_WORD < from {
                continue;
            }
            if word.start > from + in_margin && word.end + LONGEST_WORD < to {
                continue;
            }
            if word.end - word.start > LONGEST_WORD {
                continue;
            }
            let mut ends = word.end;
            if word.end - word.start < 0.15 {
                let letters = word.text.chars().filter(|c| c.is_alphanumeric()).count() as f64;
                ends = word.start + (0.06 * letters).max(0.2);
            }
            let said = word.text.trim();
            if word.start < to - out_margin && ends > to + margin && !carried(to, clip.end()) {
                issues.push(WordCut {
                    kind: "cut_mid_word",
                    clip: clip.id.clone(),
                    side: Side::Out,
                    reach: round2(ends),
                    report: json!({ "kind": "cut_mid_word", "clip": clip.id, "at": clip.end(), "side": "out", "word": said, "word_ends": round2(ends), "fix": EXTEND }),
                });
            }
            if word.start < from - margin
                && word.end > from + in_margin
                && !carried(from, clip.start)
            {
                let tail = in_margin == 0.0
                    && said
                        .trim_end_matches(['"', '”', '’', '\'', ')', ']'])
                        .ends_with(['.', '?', '!', '…']);
                let fix = if tail {
                    format!(
                        "trim its start to after the word (to {} s in the source): it ends the sentence before, and an earlier start would run into the narration's room",
                        round2(word.end + 0.1)
                    )
                } else {
                    EXTEND.to_owned()
                };
                issues.push(WordCut {
                    kind: "cut_mid_word",
                    clip: clip.id.clone(),
                    side: Side::In,
                    reach: round2(word.start),
                    report: json!({ "kind": "cut_mid_word", "clip": clip.id, "at": clip.start, "side": "in", "word": said, "word_starts": round2(word.start), "fix": fix }),
                });
            }
        }
    }
    issues
}

/// The narrator's words cut off a voice-over (edit_review.ts `narrationCutOff`).
pub fn narration_cut_off(
    project: &Project,
    transcripts: &HashMap<String, Transcript>,
) -> Vec<WordCut> {
    let fps = project.fps();
    let voices: Vec<&Clip> = project
        .clips
        .iter()
        .filter(|clip| {
            audio(clip).is_some_and(|(media, ..)| {
                project
                    .media(media)
                    .is_some_and(|media| media.kind == MediaKind::Audio)
            }) && is_voiceover(project, clip)
        })
        .collect();
    let span = |clip: &Clip| -> (f64, f64) {
        let (_, source_in, speed, _) = audio(clip).unwrap_or(("", 0.0, 1.0, 0.0));
        (source_in, source_in + (clip.duration as f64 / fps) * speed)
    };
    struct Found {
        phrase: (usize, usize),
        pause: f64,
        issue: WordCut,
    }
    let mut found: Vec<Found> = Vec::new();
    for clip in &voices {
        let Some((media, ..)) = audio(clip) else {
            continue;
        };
        let words = transcripts
            .get(media)
            .map_or(&[][..], |transcript| &transcript.words[..]);
        if words.is_empty() {
            continue;
        }
        let (from, to) = span(clip);
        let played = |start: f64, end: f64| {
            voices.iter().any(|other| {
                audio(other).is_some_and(|(other_media, ..)| other_media == media) && {
                    let (a, b) = span(other);
                    a <= start + 0.02 && b >= end - 0.02
                }
            })
        };
        let Some(first_in) = words.iter().position(|word| word.start >= from - 0.02) else {
            continue;
        };
        let Some(last_in) = words.iter().rposition(|word| word.end <= to + 0.02) else {
            continue;
        };
        if last_in < first_in {
            continue;
        }
        let at = |index: usize| words.get(index);
        let mut before: Vec<String> = Vec::new();
        let mut start = first_in;
        while start > 0 && before.len() < 12 {
            let (Some(here), Some(prior)) = (at(start), at(start - 1)) else {
                break;
            };
            if here.start - prior.end >= PHRASE_PAUSE
                || played(prior.start, prior.end)
                || prior.end > from + 0.02
            {
                break;
            }
            start -= 1;
            before.insert(0, prior.text.trim().to_owned());
        }
        if !before.is_empty() {
            let (Some(first), Some(prior), Some(began)) =
                (at(first_in), at(first_in.wrapping_sub(1)), at(start))
            else {
                continue;
            };
            found.push(Found {
                phrase: (start, first_in - 1),
                pause: first.start - prior.end,
                issue: WordCut {
                    kind: "narration_cut_off",
                    clip: clip.id.clone(),
                    side: Side::In,
                    reach: round2(began.start),
                    report: json!({ "kind": "narration_cut_off", "clip": clip.id, "at": clip.start, "side": "in", "words": before.join(" "), "word_starts": round2(began.start), "fix": "extend_clip (no arguments) starts the voice-over before them, moving what follows" }),
                },
            });
        }
        let mut after: Vec<String> = Vec::new();
        let mut end = last_in;
        while end + 1 < words.len() && after.len() < 12 {
            let (Some(here), Some(next)) = (at(end), at(end + 1)) else {
                break;
            };
            if next.start - here.end >= PHRASE_PAUSE
                || played(next.start, next.end)
                || next.start < to - 0.02
            {
                break;
            }
            end += 1;
            after.push(next.text.trim().to_owned());
        }
        if !after.is_empty() {
            let (Some(last), Some(next), Some(ended)) = (at(last_in), at(last_in + 1), at(end))
            else {
                continue;
            };
            found.push(Found {
                phrase: (last_in + 1, end),
                pause: next.start - last.end,
                issue: WordCut {
                    kind: "narration_cut_off",
                    clip: clip.id.clone(),
                    side: Side::Out,
                    reach: round2(ended.end),
                    report: json!({ "kind": "narration_cut_off", "clip": clip.id, "at": clip.end(), "side": "out", "words": after.join(" "), "word_ends": round2(ended.end), "fix": "extend_clip (no arguments) plays the voice-over on through them, moving what follows" }),
                },
            });
        }
    }
    // A phrase lost between two lines belongs to the one it runs into with the shorter pause, never both.
    found
        .iter()
        .filter(|one| {
            let rival = found.iter().find(|other| {
                !std::ptr::eq(*other, *one)
                    && other.issue.clip != one.issue.clip
                    && other.phrase.0 <= one.phrase.1
                    && one.phrase.0 <= other.phrase.1
            });
            rival.is_none_or(|rival| {
                one.pause < rival.pause || (one.pause == rival.pause && one.issue.side == Side::In)
            })
        })
        .map(|one| one.issue.clone())
        .collect()
}

/// What `insert_time` did.
#[derive(Clone, Copy, Debug, Default)]
pub struct Inserted {
    pub moved: usize,
    pub lengthened: usize,
}

/// Puts `frames` more frames into the timeline at `at` on every track (project.ts `insertTime`): what starts at or
/// after it moves right, what plays across it plays on longer. The clips in `lengthen` end at `at` and play on (the
/// cut moves to `at + frames`, with the subtitles, captions and cut marks ending on it); the clips in `early` start
/// at `at` and start that much sooner in their source (the cut stays). A bed or shot whose source runs out ends
/// where it did.
pub fn insert_time(
    project: &mut Project,
    at: i64,
    frames: i64,
    lengthen: &HashSet<String>,
    early: &HashSet<String>,
) -> Inserted {
    let mut done = Inserted::default();
    if frames <= 0 {
        return done;
    }
    let fps = project.fps();
    let cut_moves = !lengthen.is_empty();
    let cut_stays = !early.is_empty();
    let subtitles: HashSet<String> = project
        .tracks
        .iter()
        .filter(|track| track.subtitles)
        .map(|track| track.id.clone())
        .collect();
    let short = (2.0 * fps).round() as i64;
    let shift = |keys: &mut BTreeMap<String, Vec<Keyframe>>, from: f32| {
        for key in keys.values_mut().flatten() {
            if key.frame >= from {
                key.frame += frames as f32;
            }
        }
    };
    let shift_words = |clip: &mut Clip, from: f32| {
        if let ClipContent::Text { word_times, .. } = &mut clip.content {
            for time in word_times.iter_mut() {
                if *time >= from {
                    *time += frames as f32;
                }
            }
        }
    };
    let media_info: HashMap<String, (MediaKind, f64, bool, bool)> = project
        .media
        .iter()
        .map(|media| {
            (
                media.id.clone(),
                (
                    media.kind,
                    media.duration,
                    media.effect.is_some(),
                    media.is_sound_effect(),
                ),
            )
        })
        .collect();
    let footage_kind: HashMap<String, MediaKind> = project
        .media
        .iter()
        .filter_map(|media| {
            let source = sound_source_id(project, &media.id);
            project
                .media(&source)
                .map(|found| (media.id.clone(), found.kind))
        })
        .collect();
    let source_left = |clip: &Clip| -> f64 {
        let (media, source_in, speed) = match &clip.content {
            ClipContent::Video {
                media,
                source_in,
                speed,
                ..
            }
            | ClipContent::Audio {
                media,
                source_in,
                speed,
                ..
            } => (media, *source_in, *speed),
            _ => return f64::INFINITY,
        };
        match media_info.get(media) {
            Some((kind, duration, ..)) if *kind != MediaKind::Image && *duration > 0.0 => {
                duration - (source_in + (clip.duration as f64 / fps) * speed)
            }
            _ => f64::INFINITY,
        }
    };
    let mark = |clip: &Clip| -> bool {
        if subtitles.contains(&clip.track) || clip.duration > short {
            return false;
        }
        match &clip.content {
            ClipContent::Solid { .. } | ClipContent::Adjustment { .. } => true,
            ClipContent::Video { media, .. } => media_info.get(media).is_some_and(|info| info.2),
            ClipContent::Audio { media, .. } => footage_kind.get(media) == Some(&MediaKind::Audio),
            _ => false,
        }
    };
    let leads_in = |clip: &Clip| -> bool {
        if !mark(clip) {
            return false;
        }
        match &clip.content {
            ClipContent::Audio { media, .. } => media_info.get(media).is_some_and(|info| info.3),
            _ => true,
        }
    };
    for clip in &mut project.clips {
        let end = clip.end();
        let (speed, is_text) = match &clip.content {
            ClipContent::Video { speed, .. } | ClipContent::Audio { speed, .. } => (*speed, false),
            ClipContent::Text { .. } => (1.0, true),
            _ => (1.0, false),
        };
        let on_subtitles = subtitles.contains(&clip.track);
        if lengthen.contains(&clip.id) && end == at {
            clip.duration += frames;
            done.lengthened += 1;
        } else if early.contains(&clip.id) && clip.start == at {
            if let ClipContent::Video { source_in, .. } | ClipContent::Audio { source_in, .. } =
                &mut clip.content
            {
                *source_in = (*source_in - (frames as f64 / fps) * speed).max(0.0);
            }
            clip.duration += frames;
            shift(&mut clip.keyframes, 0.0);
            done.lengthened += 1;
        } else if (on_subtitles || is_text) && cut_moves && clip.start < at && (end - at).abs() <= 1
        {
            clip.duration += frames;
            done.lengthened += 1;
        } else if cut_moves && clip.start < at && (end - at).abs() <= 1 && leads_in(clip) {
            clip.start += frames;
            done.moved += 1;
        } else if (on_subtitles || (cut_stays && is_text))
            && !cut_moves
            && (clip.start - at).abs() <= 1
        {
            clip.start = clip.start.min(at);
            clip.duration += frames;
            shift_words(clip, 1.0);
            done.lengthened += 1;
        } else if cut_stays && !cut_moves && (clip.start - at).abs() <= 1 && mark(clip) {
            // A flash or whoosh on an in point that stays: it stays with it.
        } else if clip.start >= at {
            clip.start += frames;
            done.moved += 1;
        } else if end > at {
            let own = (at - clip.start) as f32;
            let short_text =
                is_text && !on_subtitles && clip.duration <= short && !cut_moves && !cut_stays;
            if mark(clip) || short_text {
                if cut_moves {
                    clip.start += frames;
                    done.moved += 1;
                }
            } else if source_left(clip) >= (frames as f64 / fps) * speed {
                clip.duration += frames;
                shift(&mut clip.keyframes, own);
                shift_words(clip, own);
                done.lengthened += 1;
            }
        }
    }
    for mark in [&mut project.mark_in, &mut project.mark_out]
        .into_iter()
        .flatten()
    {
        if *mark >= at {
            *mark += frames;
        }
    }
    for segment in &mut project.segments {
        if segment.start >= at {
            segment.start += frames;
        }
        if segment.end > at {
            segment.end += frames;
        }
    }
    for marker in &mut project.markers {
        if marker.frame >= at {
            marker.frame += frames;
        }
    }
    for range in &mut project.ranges {
        if range.start >= at {
            range.start += frames;
        }
        if range.end > at {
            range.end += frames;
        }
    }
    done
}

fn word_cuts(project: &Project, heard: &HashMap<String, Transcript>) -> Vec<WordCut> {
    let mut all = cut_mid_word(project, heard);
    all.extend(narration_cut_off(project, heard));
    all
}

/// The agent's `extend_clip`.
pub async fn extend_clip(call: ToolCall) -> Answer {
    let app: &Arc<App> = &call.app;
    let found = crate::mcp::tools::common::live(app, &call.project)?;
    let fps = found.project.fps();
    let given: Option<Vec<String>> = match call.args.get("clips").and_then(Value::as_array) {
        Some(list) => Some(
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        ),
        None => call.string("clip").map(|one| vec![one.to_owned()]),
    };
    let side = match call.string("side") {
        None => None,
        Some("in") => Some(Side::In),
        Some("out") => Some(Side::Out),
        Some(_) => return Err("side is in or out".into()),
    };
    let seconds = call.number("seconds");
    if seconds.is_some_and(|seconds| !(seconds > 0.0 && seconds <= MOST_ADDED)) {
        return Err(format!("seconds: more than 0, at most {MOST_ADDED}").into());
    }
    let heard = cached_transcripts(app, &found.project, false);
    let flagged = word_cuts(&found.project, &heard);
    let narration: HashSet<(String, Side)> = flagged
        .iter()
        .filter(|issue| issue.kind == "narration_cut_off")
        .map(|issue| (issue.clip.clone(), issue.side))
        .collect();
    let mut wanted: BTreeMap<(String, Side), Option<f64>> = BTreeMap::new();
    for issue in &flagged {
        if let Some(given) = &given {
            let linked = given
                .iter()
                .any(|id| linked_with(&found.project, id).contains(&issue.clip));
            if !given.contains(&issue.clip) && !linked {
                continue;
            }
        }
        if side.is_some_and(|side| side != issue.side) {
            continue;
        }
        let key = (issue.clip.clone(), issue.side);
        let was = wanted.get(&key).copied().flatten();
        let reach = match (issue.side, was) {
            (Side::Out, Some(was)) => issue.reach.max(was),
            (Side::In, Some(was)) => issue.reach.min(was),
            (_, None) => issue.reach,
        };
        wanted.insert(key, Some(reach));
    }
    for id in given.iter().flatten() {
        let clip = found
            .project
            .clip(id)
            .ok_or_else(|| format!("no clip {id}"))?;
        let sound = if audio(clip).is_some() {
            Some(clip.id.clone())
        } else {
            linked_with(&found.project, id).into_iter().find(|other| {
                found
                    .project
                    .clip(other)
                    .is_some_and(|other| audio(other).is_some())
            })
        };
        let own = side.unwrap_or(Side::Out);
        if let (Some(sound), Some(_)) = (sound, seconds) {
            wanted.entry((sound, own)).or_insert(None);
        }
    }
    if wanted.is_empty() {
        return Ok(text(if given.is_none() {
            "no cut clips a word"
        } else {
            "no cut of those clips clips a word (give seconds to lengthen one anyway)"
        }));
    }
    let (_, report) = app.store.update(&call.project, crate::mcp::ORIGIN, |project| {
        let mut done: Vec<Map<String, Value>> = Vec::new();
        let mut cuts: Vec<(String, Side, Option<f64>, i64)> = wanted
            .iter()
            .filter_map(|((clip, side), reach)| {
                let own = project.clip(clip).filter(|own| audio(own).is_some())?;
                let at = if *side == Side::Out { own.end() } else { own.start };
                Some((clip.clone(), *side, *reach, at))
            })
            .collect();
        // Latest first: putting time in later never moves an earlier cut.
        cuts.sort_by_key(|one| std::cmp::Reverse(one.3));
        for (id, side, first_reach, _) in cuts {
            let Some(clip) = project.clip(&id).cloned() else {
                continue;
            };
            let at = if side == Side::Out { clip.end() } else { clip.start };
            let mut pair: HashSet<String> = linked_with(project, &id).into_iter().collect();
            pair.insert(id.clone());
            let (mut added, mut moved, mut lengthened) = (0.0, 0, 0);
            let mut skipped: Option<String> = None;
            let mut reach = first_reach;
            let most = if narration.contains(&(id.clone(), side)) { MOST_NARRATION } else { MOST_ADDED };
            for pass in 0..4 {
                let Some(now) = project.clip(&id).cloned() else {
                    break;
                };
                let Some((media, source_in, speed, _)) = audio(&now) else {
                    break;
                };
                let duration = project.media(media).map_or(f64::INFINITY, |media| media.duration);
                let source_end = source_in + (now.duration as f64 / fps) * speed;
                let needed = match (pass, seconds, reach) {
                    (0, Some(seconds), _) => seconds,
                    (_, _, None) => 0.0,
                    (_, _, Some(reach)) if side == Side::Out => reach + 0.05 - source_end,
                    (_, _, Some(reach)) => source_in - (reach - 0.05),
                };
                let room = if side == Side::Out { duration - source_end } else { source_in };
                if added + needed > most {
                    skipped = (added == 0.0)
                        .then(|| format!("the word runs {needed:.2}s past the cut: its times are off, not the cut"));
                    break;
                }
                let frames = ((needed.min(room) / speed) * fps).ceil() as i64;
                if frames <= 0 {
                    if added == 0.0 {
                        skipped = Some("no source left past the cut".to_owned());
                    }
                    break;
                }
                let empty = HashSet::new();
                let result = if side == Side::Out {
                    insert_time(project, now.end(), frames, &pair, &empty)
                } else {
                    insert_time(project, now.start, frames, &empty, &pair)
                };
                added += frames as f64 / fps;
                moved = moved.max(result.moved);
                lengthened = lengthened.max(result.lengthened);
                let still: Vec<f64> = word_cuts(project, &heard)
                    .into_iter()
                    .filter(|issue| issue.clip == id && issue.side == side)
                    .map(|issue| issue.reach)
                    .collect();
                if still.is_empty() {
                    break;
                }
                reach = if side == Side::Out {
                    still.iter().copied().reduce(f64::max)
                } else {
                    still.iter().copied().reduce(f64::min)
                };
            }
            let mut one = Map::new();
            one.insert("clip".into(), json!(id));
            one.insert("side".into(), json!(side.word()));
            if let Some(why) = skipped {
                one.insert("skipped".into(), json!(why));
                done.push(one);
            } else if added > 0.0 {
                one.insert("at".into(), json!(format!("{:.2}", at as f64 / fps)));
                one.insert("added_seconds".into(), json!(format!("{added:.2}")));
                one.insert("moved".into(), json!(moved));
                one.insert("lengthened".into(), json!(lengthened));
                done.push(one);
            }
        }
        Ok(done)
    })?;
    let number = |one: &Map<String, Value>, key: &str| {
        one.get(key)
            .and_then(Value::as_str)
            .and_then(|said| said.parse::<f64>().ok())
    };
    let made: Vec<(f64, f64)> = report
        .iter()
        .filter_map(|one| Some((number(one, "at")?, number(one, "added_seconds")?)))
        .collect();
    let added: f64 = made.iter().map(|(_, more)| more).sum();
    let mut spans: Vec<(f64, f64)> = made
        .iter()
        .map(|(at, more)| {
            let before: f64 = made
                .iter()
                .filter(|(other, _)| other < at)
                .map(|(_, longer)| longer)
                .sum();
            (at + before, *more)
        })
        .collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let spans: Vec<String> = spans
        .iter()
        .map(|(at, more)| format!("{:.2}–{:.2}s", (at - 3.0).max(0.0), at + more + 3.0))
        .collect();
    let mut out = json!({
        "cuts": report,
        "timeline_longer_by_seconds": format!("{added:.2}"),
    });
    if !spans.is_empty() {
        if let Some(fields) = out.as_object_mut() {
            fields.insert(
                "then".into(),
                json!(format!(
                    "add_subtitles over each span ({}), then mute_house_words over the whole timeline",
                    spans.join(", ")
                )),
            );
        }
    }
    Ok(text(crate::mcp::stable_stringify(&out)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserted_time_moves_what_follows_and_lengthens_the_cut() {
        let mut project = Project::new("p".into(), "P".into(), edit_core::Settings::default());
        let clip = |id: &str, start: i64, source_in: f64| -> Clip {
            serde_json::from_value(json!({
                "id": id, "track": "a1", "start": start, "duration": 30,
                "type": "audio", "media": "m", "source_in": source_in,
            }))
            .expect("an audio clip")
        };
        project.clips = vec![clip("a", 0, 0.0), clip("b", 30, 5.0)];
        let lengthen: HashSet<String> = ["a".to_owned()].into();
        let done = insert_time(&mut project, 30, 6, &lengthen, &HashSet::new());
        assert_eq!(done.lengthened, 1);
        assert_eq!(done.moved, 1);
        assert_eq!(project.clip("a").map(|clip| clip.duration), Some(36));
        assert_eq!(project.clip("b").map(|clip| clip.start), Some(36));
    }
}
