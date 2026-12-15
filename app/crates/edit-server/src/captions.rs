//! Subtitles over an edit's footage (captions.ts `subtitles`, the agent's `add_subtitles`) and speakers separated
//! again (`redo_speakers`). Every line said in the footage's own sound between two times (after the intro by
//! default) becomes a plain subtitle in the house look at the bottom middle: white words in a pure black box, the
//! speaker's name above in their colour. Throwaway lines ("um"), radio, dispatch and background talk are left out (a
//! source's narrator stays in a full edit), as is a line the intro's speaker captions already show. Each word ends
//! when it could have been said, crammed lines get time to be read, lines start on a cut just before them and leave
//! no hairline gaps, and crosstalk gets room. The house words (and the channel's) are muted in the footage's sound
//! and starred out on screen. A re-run replaces the subtitles in its span, keeping who's who (a relabel and its
//! colour) and any subtitle moved, resized or keyframed by hand; a subtitle across either edge is made again whole.
//!
//! The intro's speaker captions are speaker_captions.rs. Not here yet: the person's own fixes kept across a
//! re-run (deleted lines, longer holds, corrected words), the case's names spelled as researched, the in-video look,
//! and one colour per person across the video's other texts.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use edit_core::{
    Clip, ClipColor, ClipContent, Glow, Keyframe, Project, Rgba, TextAlign, TextAnimation, TextBox,
    TextLabel, TextShadow, TextStyle, Transform,
};
use serde_json::{json, Value};

use crate::captions_core::{hex, subtitle_name};
use crate::mcp::registry::{text, Answer, ToolCall};
use crate::transcribe::Word;
use crate::{diag, App};

/// How long a finished line stays up after its last word (seconds), at its clip's speed.
const HOLD: f64 = 0.35;
/// A line this close to a cut, or to the next line, meets it (seconds).
const SNAP: f64 = 0.2;
/// Words that aren't worth a subtitle on their own.
const FILLERS: [&str; 12] = [
    "like", "um", "umm", "uh", "uhh", "er", "erm", "ah", "oh", "hmm", "mm", "so",
];
/// How much of the footage the speaker captions' black box hides.
pub const CAPTION_BOX_OPACITY: f32 = 0.45;
/// The speaker label's size at 1080p.
const LABEL_SIZE: f32 = 26.0;
/// Names subtitle clips so a second run replaces the first.
const SUBTITLE: &str = "Subtitle";
/// The shortest a subtitle of a word or two can be on screen and still be read (seconds).
const MIN_SUBTITLE: f64 = 0.25;
/// Time a longer line squeezed by crosstalk is given to be read (seconds).
const READ_SUBTITLE: f64 = 0.6;

/// One spoken line in a footage clip.
#[derive(Clone, Debug)]
pub(crate) struct Line {
    /// The footage sound clip it's in.
    pub clip: String,
    pub words: Vec<Word>,
    /// The transcript's voice for the first word.
    pub voice: Option<String>,
    /// Who that voice is, when the transcript's voices are named.
    pub name: Option<String>,
    /// Their colour ("#00e5c7"), when named.
    pub color: Option<String>,
    /// Their role (officer, narrator, dispatch…; "other" when unknown).
    pub role: String,
}

impl Line {
    pub fn start(&self) -> f64 {
        self.words.first().map_or(0.0, |word| word.start)
    }
    pub fn end(&self) -> f64 {
        self.words.last().map_or(0.0, |word| word.end)
    }
    pub fn text(&self) -> String {
        self.words
            .iter()
            .map(|word| word.text.trim())
            .collect::<Vec<_>>()
            .join(" ")
    }
    pub fn who(&self) -> String {
        self.name
            .clone()
            .or_else(|| self.voice.clone())
            .unwrap_or_else(|| "Speaker".into())
    }
}

/// A line that adds nothing on screen: only fillers ("like", "um").
pub(crate) fn throwaway(line: &Line) -> bool {
    line.words.iter().all(|word| {
        let bare = word
            .text
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase();
        bare.is_empty() || FILLERS.contains(&bare.as_str())
    })
}

/// A clip's words as lines: split at a pause, a change of voice, the end of a sentence (once a line has a few
/// words), or nine words.
fn lines_of(clip: &str, words: &[Word]) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    for word in words {
        let split = lines.last().is_none_or(|line| {
            let Some(last) = line.words.last() else {
                return true;
            };
            word.start - last.end >= 0.45
                || word.speaker != line.voice
                || line.words.len() >= 9
                || (line.words.len() >= 4 && last.text.trim_end().ends_with(['.', '?', '!']))
        });
        match lines.last_mut() {
            Some(line) if !split => line.words.push(word.clone()),
            _ => lines.push(Line {
                clip: clip.to_owned(),
                words: vec![word.clone()],
                voice: word.speaker.clone(),
                name: None,
                color: None,
                role: "other".into(),
            }),
        }
    }
    lines
}

/// A line with its speaker's name, colour and role from the transcript.
fn named(mut line: Line, transcript: &crate::transcribe::Transcript) -> Line {
    let Some(voice) = line.voice.clone() else {
        return line;
    };
    line.name = transcript.speakers.get(&voice).cloned();
    line.color = transcript.colors.get(&voice).cloned();
    let name = line.name.clone().unwrap_or_else(|| voice.clone());
    line.role = crate::subtitles::role_of(transcript.roles.get(&voice), &name);
    line
}

/// A word ending when it could have been said (`subtitles::longest_ms`), not over the silence after it.
fn cap(word: &Word) -> Word {
    Word {
        end: word
            .end
            .min(word.start + crate::subtitles::longest_ms(&word.text) / 1000.0),
        ..word.clone()
    }
}

/// A voice that flips for a line or two inside one person's speech, with no pause either side, held to the speaker
/// around it (captions.ts `holdSpeakerFlips`): diarisation's slips, not an answer. How many lines were held.
pub(crate) fn hold_speaker_flips(lines: &mut [Line]) -> usize {
    let mut held = 0;
    let mut index = 0;
    while index < lines.len() {
        let Some(first) = lines.get(index).cloned() else {
            break;
        };
        if first.voice.is_none() {
            index += 1;
            continue;
        }
        let mut current = first.clone();
        let mut at = index + 1;
        let same_clip =
            |lines: &[Line], at: usize| lines.get(at).is_some_and(|line| line.clip == first.clip);
        while same_clip(lines, at) {
            let Some(next) = lines.get(at).cloned() else {
                break;
            };
            if next.voice.is_none() || next.voice == current.voice {
                if next.voice == current.voice {
                    current = next;
                }
                at += 1;
                continue;
            }
            let mut end = at + 1;
            while same_clip(lines, end)
                && lines.get(end).is_some_and(|line| line.voice == next.voice)
            {
                end += 1;
            }
            let last_end = lines.get(end - 1).map_or(next.end(), Line::end);
            let real_change = end - at >= 2 || last_end - next.start() >= 2.0;
            let before_gap = next.start() - current.end();
            let after_gap = match lines.get(end) {
                Some(after) if after.voice == current.voice => after.start() - last_end,
                _ => f64::INFINITY,
            };
            if real_change || before_gap > 0.5 || after_gap > 0.5 {
                current = next;
                at = end;
                continue;
            }
            for flip in lines.iter_mut().take(end).skip(at) {
                flip.voice = current.voice.clone();
                flip.name = current.name.clone();
                flip.role = current.role.clone();
                flip.color = current.color.clone();
                held += 1;
            }
            at = end;
        }
        index = (index + 1).max(at);
    }
    held
}

/// The intro (frames), when the project follows a script.
pub fn intro(project: &Project) -> Option<(i64, i64)> {
    edit_core::sections(project).intro
}

/// The lines spoken in the footage sound `clips` between `from` and `to` (timeline frames), each with its speaker's
/// name, colour and role, transcribing what hasn't been yet; each word ends when it could have been said.
pub(crate) async fn spoken_lines(
    app: &Arc<App>,
    project: &Project,
    clips: &[&Clip],
    from: i64,
    to: i64,
) -> Result<Vec<Line>, String> {
    let fps = project.fps();
    let mut lines: Vec<Line> = Vec::new();
    let mut transcripts: HashMap<String, crate::transcribe::Transcript> = HashMap::new();
    for clip in clips {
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
        let media = crate::captions_core::sound_source(project, played);
        if !transcripts.contains_key(&media.id) {
            let transcript = crate::captions_core::transcript_of(app, media, Some(project)).await?;
            transcripts.insert(media.id.clone(), transcript);
        }
        let Some(transcript) = transcripts.get(&media.id) else {
            continue;
        };
        let visible_from = source_in + ((from.max(clip.start) - clip.start) as f64 / fps) * speed;
        let visible_to = source_in + ((to.min(clip.end()) - clip.start) as f64 / fps) * speed;
        let words: Vec<Word> = transcript
            .words
            .iter()
            .filter(|word| word.start >= visible_from && word.end <= visible_to + 0.05)
            .map(cap)
            .collect();
        lines.extend(
            lines_of(&clip.id, &words)
                .into_iter()
                .map(|line| named(line, transcript)),
        );
    }
    Ok(lines)
}

/// One label, one colour, and no two labels alike across the files (each transcript picks its own colours) nor an
/// official in pink (`speakers::distinct`).
fn spread_colours(lines: &mut [Line]) {
    let label = |line: &Line| subtitle_name(&line.who());
    let mut labels: Vec<(String, String, String, usize)> = Vec::new();
    for line in lines.iter() {
        let name = label(line);
        match labels.iter_mut().find(|(own, ..)| *own == name) {
            Some(found) => found.3 += 1,
            None => labels.push((
                name,
                line.role.clone(),
                line.color.clone().unwrap_or_else(|| "#ffffff".into()),
                1,
            )),
        }
    }
    let people: Vec<crate::speakers::Person> = labels
        .iter()
        .map(|(name, role, color, count)| crate::speakers::Person {
            name: Some(name.clone()),
            role: role.clone(),
            lines: *count,
            color: color.clone(),
        })
        .collect();
    let colors = crate::speakers::distinct(&people);
    for line in lines.iter_mut() {
        let name = label(line);
        if let Some(index) = labels.iter().position(|(own, ..)| *own == name) {
            line.color = colors.get(index).cloned();
        }
    }
}

/// The intro's speaker-caption look at this project's size (captions.ts `captionStyle`).
pub fn caption_style(width: u32, height: u32) -> TextStyle {
    let k = height as f32 / 1080.0;
    TextStyle {
        font: "Montserrat".into(),
        weight: 600,
        size: (44.0 * k).round(),
        color: Rgba::WHITE,
        tracking: 0.0,
        line_height: 1.15,
        glow: Glow {
            enabled: true,
            color: None,
            radius: 46.0 * k,
            strength: 0.5,
        },
        max_width: Some((width as f32 * 0.42).round()),
        // See-through, so the footage shows behind the words (subtitles are opaque).
        background: Some(TextBox {
            color: Rgba::BLACK,
            opacity: CAPTION_BOX_OPACITY,
            pad_x: 12.0 * k,
            pad_y: 8.0 * k,
            border: 0.0,
            border_color: Rgba::WHITE,
        }),
        // A wide, soft shadow that spreads well past the box.
        shadow: Some(TextShadow {
            color: Rgba::BLACK,
            opacity: 0.65,
            distance: 3.0 * k,
            angle: 112.0,
            size: 9.0 * k,
            blur: 14.0 * k,
        }),
        label: None,
        leader: None,
        align: TextAlign::Center,
        uppercase: false,
    }
}

/// The subtitle look after the intro at this project's size: white words in a pure black box, no glow, as wide as
/// 80% of the frame; the speaker's name rides above in their colour (set per line).
pub fn subtitle_style(width: u32, height: u32) -> TextStyle {
    let k = height as f32 / 1080.0;
    let style = caption_style(width, height);
    let pad = style.background.map_or(0.0, |background| background.pad_x);
    TextStyle {
        size: (48.0 * k).round(),
        color: Rgba::WHITE,
        max_width: Some((width as f32 * 0.8 - pad * 2.0).round()),
        glow: Glow {
            enabled: false,
            ..style.glow
        },
        background: style.background.map(|background| TextBox {
            color: Rgba::BLACK,
            opacity: 1.0,
            ..background
        }),
        shadow: None,
        ..style
    }
}

/// A subtitle moved, resized or keyframed by hand: what a re-run keeps for the new subtitles over the same moment.
#[derive(Clone, Debug, PartialEq)]
struct Adjusted {
    start: i64,
    end: i64,
    transform: Transform,
    max_width: Option<f32>,
    size: f32,
    keyframes: BTreeMap<String, Vec<Keyframe>>,
}

/// `clip`'s hand adjustments, when it's a subtitle whose transform, width or size isn't what add_subtitles gives, or
/// that has keyframes.
fn adjusted(clip: &Clip, style: &TextStyle, transform: &Transform) -> Option<Adjusted> {
    let ClipContent::Text {
        style: own,
        transform: placed,
        ..
    } = &clip.content
    else {
        return None;
    };
    let moved = (placed.x - transform.x).abs() > 1.0
        || (placed.y - transform.y).abs() > 1.0
        || placed.scale != transform.scale
        || placed.rotation != transform.rotation;
    let changed = moved
        || own.max_width != style.max_width
        || own.size != style.size
        || !clip.keyframes.is_empty();
    changed.then(|| Adjusted {
        start: clip.start,
        end: clip.end(),
        transform: *placed,
        max_width: own.max_width,
        size: own.size,
        keyframes: clip.keyframes.clone(),
    })
}

/// The adjusted old subtitle a new one from `start` to `end` (frames) takes after: the one overlapping it most.
fn carried(old: &[Adjusted], start: i64, end: i64) -> Option<&Adjusted> {
    old.iter()
        .map(|old| (old.end.min(end) - old.start.max(start), old))
        .filter(|(overlap, _)| *overlap > 0)
        .max_by_key(|(overlap, _)| *overlap)
        .map(|(_, old)| old)
}

/// Each line's words on the timeline (ms, in order of the lines), lines crammed faster than anyone talks given time
/// to be read from the gap before them (`subtitles::uncram`).
fn uncrammed(spans: &[(f64, f64)], texts: &[String]) -> Vec<(f64, f64)> {
    let mut timed: Vec<crate::subtitles::Line> = spans
        .iter()
        .zip(texts)
        .enumerate()
        .map(
            |(index, (&(start_ms, end_ms), text))| crate::subtitles::Line {
                start_ms,
                end_ms,
                text: text.clone(),
                speaker: index.to_string(),
            },
        )
        .collect();
    crate::subtitles::uncram(&mut timed);
    let mut out = spans.to_vec();
    for line in timed {
        if let Some(slot) = line
            .speaker
            .parse::<usize>()
            .ok()
            .and_then(|index| out.get_mut(index))
        {
            *slot = (line.start_ms, line.end_ms);
        }
    }
    out
}

/// A line's text with the house words said in it starred out.
pub(crate) fn starred_text(line: &Line, found: &[crate::subtitles::Found]) -> String {
    let first = (line.start() * 1000.0).round();
    let last = line
        .words
        .last()
        .map_or(first, |word| (word.start * 1000.0).round());
    let mine: Vec<&crate::subtitles::Suggestion> = found
        .iter()
        .filter(|found| {
            found.clip == line.clip
                && found.suggestion.at_ms >= first
                && found.suggestion.at_ms <= last
        })
        .map(|found| &found.suggestion)
        .collect();
    crate::subtitles::star(&line.text(), &mine)
}

/// The label and colour each transcript voice's subtitles are shown under now ("Subtitle · Mother" → "Tabitha:" in
/// red), the most used of each, so a re-run keeps who is who and their colours.
fn relabels(project: &Project) -> HashMap<String, (String, Rgba)> {
    type Shown = HashMap<(String, [u32; 4]), (usize, Rgba)>;
    let mut seen: HashMap<String, Shown> = HashMap::new();
    for clip in &project.clips {
        let (Some(who), ClipContent::Text { style, .. }) = (
            clip.name
                .as_deref()
                .and_then(|name| name.strip_prefix(SUBTITLE))
                .and_then(|rest| rest.strip_prefix(" · ")),
            &clip.content,
        ) else {
            continue;
        };
        let Some(label) = &style.label else {
            continue;
        };
        let bits = label.color.0.map(f32::to_bits);
        let entry = seen
            .entry(who.to_owned())
            .or_default()
            .entry((label.text.clone(), bits))
            .or_insert((0, label.color));
        entry.0 += 1;
    }
    seen.into_iter()
        .filter_map(|(who, labels)| {
            labels
                .into_iter()
                .max_by(|a, b| a.1 .0.cmp(&b.1 .0).then(b.0 .0.cmp(&a.0 .0)))
                .map(|((text, _), (_, colour))| (who, (text, colour)))
        })
        .collect()
}

/// A full edit (a narrated script, or a voice-over on the timeline): its footage's narrator is subtitled.
fn full_edit(project: &Project) -> bool {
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

/// A line slotted on the timeline: its index, start, end, and where it would end on its own (frames).
type Slot = (usize, i64, i64, i64);

/// Plain subtitles for everything said in the footage between `from` and `to` (timeline frames). `missing_only`:
/// only lines no subtitle shows yet, every subtitle there kept as it is.
pub async fn subtitles(
    app: &Arc<App>,
    project_id: &str,
    from: i64,
    to: i64,
    neglect: bool,
    missing_only: bool,
) -> Result<Value, String> {
    let project = app.store.get(project_id).ok_or("no such project")?.project;
    let fps = project.fps();
    let (mut from, mut to) = (from, to);
    // A subtitle across either edge of the span is made again whole.
    if !missing_only {
        for clip in &project.clips {
            if !clip
                .name
                .as_deref()
                .is_some_and(|name| name.starts_with(SUBTITLE))
            {
                continue;
            }
            if clip.start < from && clip.end() > from {
                from = clip.start;
            }
            if clip.start < to && clip.end() > to {
                to = clip.end();
            }
        }
    }
    let mut sound = crate::subtitles::footage_sound(&project, from, to);
    sound.sort_by_key(|clip| clip.start);
    let mut lines = spoken_lines(app, &project, &sound, from, to).await?;
    let said = lines.len();
    lines.retain(|line| !throwaway(line));
    let before = lines.len();
    let edited = full_edit(&project);
    lines.retain(|line| {
        !crate::subtitles::hidden_role(&line.role) || (edited && line.role == "narrator")
    });
    let hidden = before - lines.len();
    // A line the intro's speaker captions already show gets no subtitle under it as well.
    let captions: Vec<&Clip> = project
        .clips
        .iter()
        .filter(|clip| {
            matches!(clip.content, ClipContent::Text { .. })
                && clip
                    .name
                    .as_deref()
                    .is_some_and(|name| name.starts_with("Caption ·"))
        })
        .collect();
    let on_timeline = |line: &Line, seconds: f64| -> Option<f64> {
        let clip = project.clip(&line.clip)?;
        let ClipContent::Audio {
            source_in, speed, ..
        } = &clip.content
        else {
            return None;
        };
        Some(clip.start as f64 + (seconds - source_in) / speed * fps)
    };
    let before_captions = lines.len();
    lines.retain(|line| {
        let (Some(start), Some(end)) = (
            on_timeline(line, line.start()),
            on_timeline(line, line.end()),
        ) else {
            return true;
        };
        let covered: f64 = captions
            .iter()
            .map(|caption| {
                (end.min(caption.end() as f64) - start.max(caption.start as f64)).max(0.0)
            })
            .sum();
        captions.is_empty() || covered < 0.5 * (end - start).max(1.0)
    });
    let captioned = before_captions - lines.len();
    spread_colours(&mut lines);
    let house = crate::subtitles::house_words(app, &project, from, to, neglect, &[]).await?;
    let texts: Vec<String> = lines
        .iter()
        .map(|line| starred_text(line, &house.found))
        .collect();
    let timed: Vec<(f64, f64)> = lines
        .iter()
        .map(|line| {
            let at =
                |seconds: f64| on_timeline(line, seconds).map_or(0.0, |frame| frame / fps * 1000.0);
            (at(line.start()), at(line.end()))
        })
        .collect();
    let spans: Vec<(f64, f64)> = uncrammed(&timed, &texts)
        .into_iter()
        .map(|(start, end)| (start / 1000.0 * fps, end / 1000.0 * fps))
        .collect();
    let (width, height) = (project.settings.width, project.settings.height);
    let style = subtitle_style(width, height);
    let transform = Transform {
        x: 0.0,
        y: crate::captions_core::subtitle_row((width as f32, height as f32)).round(),
        ..Transform::default()
    };
    let starred_extra = crate::subtitles::starred_words(&project);
    let (live, (placed, kept, starred)) =
        app.store
            .update(project_id, crate::mcp::ORIGIN, |project| {
                let relabelled = relabels(project);
                let old: HashSet<String> = project
                    .clips
                    .iter()
                    .filter(|clip| {
                        clip.name
                            .as_deref()
                            .is_some_and(|name| name.starts_with(SUBTITLE))
                            && clip.start < to
                            && clip.end() > from
                    })
                    .map(|clip| clip.id.clone())
                    .collect();
                let moved: Vec<Adjusted> = project
                    .clips
                    .iter()
                    .filter(|clip| old.contains(&clip.id))
                    .filter_map(|clip| adjusted(clip, &style, &transform))
                    .collect();
                if !missing_only {
                    project.clips.retain(|clip| !old.contains(&clip.id));
                }
                crate::subtitles::write_mutes(project, &house.mutes);
                let snap = (SNAP * fps).round() as i64;
                let least = (MIN_SUBTITLE * fps).round() as i64;
                // Last line first, so each knows where the next one it must give way to starts.
                let mut slots: Vec<Slot> = Vec::new();
                let mut next_start: HashMap<String, i64> = HashMap::new();
                for (index, line) in lines.iter().enumerate().rev() {
                    let Some(clip) = project.clip(&line.clip).cloned() else {
                        continue;
                    };
                    let ClipContent::Audio { speed, .. } = clip.content else {
                        continue;
                    };
                    let Some(&(said_from, said_to)) = spans.get(index) else {
                        continue;
                    };
                    let mut start = (said_from.floor() as i64).max(clip.start).max(from);
                    if start - clip.start <= snap {
                        start = clip.start.max(from);
                    }
                    let until = next_start
                        .get(&line.clip)
                        .copied()
                        .unwrap_or(i64::MAX)
                        .min(clip.end())
                        .min(to);
                    let natural = (said_to + HOLD / speed * fps).ceil() as i64;
                    let mut end = natural.min(until).max(start);
                    if until - end <= snap {
                        end = until.max(start);
                    }
                    // Someone's "okay" over the next line: no room to read it, so it's left out.
                    if end - start < least && line.words.len() <= 2 {
                        continue;
                    }
                    next_start.insert(line.clip.clone(), start);
                    slots.push((index, start, end, natural));
                }
                slots.reverse();
                // Crosstalk: a line squeezed by the next one gets time to be read, and the next starts a moment later.
                let read = (READ_SUBTITLE * fps).round() as i64;
                for index in 0..slots.len().saturating_sub(1) {
                    let Some([current, next, ..]) = slots.get_mut(index..) else {
                        continue;
                    };
                    let (line_index, start, end, natural) = *current;
                    let need = (start + read).min(natural.max(start + least));
                    let (next_index, next_start, next_end, _) = *next;
                    let same_clip = match (lines.get(line_index), lines.get(next_index)) {
                        (Some(line), Some(next_line)) => line.clip == next_line.clip,
                        _ => false,
                    };
                    if end < need && same_clip && next_start < need && need <= next_end - least {
                        current.2 = need;
                        next.1 = need;
                    }
                }
                slots.retain(|(_, start, end, _)| end > start);
                let (mut placed, mut kept) = (0, 0);
                // Every subtitle on the subtitles' own track, one after another.
                let track = crate::subtitles::subtitles_track(project);
                let mut free_from = 0;
                for (index, start, end, _) in slots {
                    let Some(line) = lines.get(index) else {
                        continue;
                    };
                    let start = start.max(free_from);
                    let busy = project
                        .clips
                        .iter()
                        .filter(|clip| {
                            clip.track == track && clip.start < end && start < clip.end()
                        })
                        .map(Clip::end)
                        .max();
                    if missing_only && busy.is_some() {
                        continue;
                    }
                    let start = busy.map_or(start, |taken| start.max(taken));
                    if end <= start {
                        continue;
                    }
                    free_from = end;
                    let who = line.who();
                    let (label, color) = relabelled.get(&who).cloned().unwrap_or_else(|| {
                        (
                            format!("{}:", subtitle_name(&who)),
                            line.color.as_deref().and_then(hex).unwrap_or(Rgba::WHITE),
                        )
                    });
                    let mut line_style = TextStyle {
                        label: Some(TextLabel {
                            text: label,
                            color,
                            size: (LABEL_SIZE * height as f32 / 1080.0).round(),
                        }),
                        ..style.clone()
                    };
                    let mut line_transform = transform;
                    let mut keyframes = BTreeMap::new();
                    if let Some(old) = carried(&moved, start, end) {
                        line_transform = old.transform;
                        line_style.max_width = old.max_width;
                        line_style.size = old.size;
                        // Keyframes are frames into the clip: shifted to the new start.
                        let shift = (old.start - start) as f32;
                        keyframes = old.keyframes.clone();
                        for key in keyframes.values_mut().flatten() {
                            key.frame += shift;
                        }
                        kept += 1;
                    }
                    let id = project.fresh_id("c");
                    project.clips.push(Clip {
                        id,
                        track: track.clone(),
                        start,
                        duration: end - start,
                        color: ClipColor::Cyan,
                        name: Some(format!("{SUBTITLE} · {who}")),
                        link: None,
                        fade_in: 0,
                        fade_out: 0,
                        keyframes,
                        person: None,
                        parent: None,
                        track_lost: None,
                        content: ClipContent::Text {
                            text: texts.get(index).cloned().unwrap_or_else(|| line.text()),
                            style: line_style,
                            transform: line_transform,
                            animation: TextAnimation::default(),
                            opacity: 1.0,
                            word_times: Vec::new(),
                        },
                    });
                    placed += 1;
                }
                // Every other text on screen too (captions, callouts, charges), all of the video.
                let starred = crate::subtitles::star_on_screen(
                    project,
                    0,
                    i64::MAX,
                    neglect,
                    &starred_extra,
                    &house.kept,
                );
                Ok((placed, kept, starred))
            })?;
    Ok(json!({
        "rev": live.rev,
        "lines": said,
        "hidden": hidden,
        "shown_by_captions": captioned,
        "placed": placed,
        "kept_hand_adjustments": kept,
        "texts_starred": starred,
        "mutes": house.listed,
    }))
}

/// Seconds on the timeline as a frame.
fn frame_of(seconds: f64, fps: f64) -> i64 {
    (seconds * fps).round() as i64
}

/// The agent's `add_subtitles`: after the intro to the end by default.
pub async fn add_subtitles(call: ToolCall) -> Answer {
    let project = crate::mcp::tools::common::live(&call.app, &call.project)?.project;
    let fps = project.fps();
    let intro_end = intro(&project).map_or(0, |(_, end)| end);
    let from = call
        .number("start")
        .map_or(intro_end, |at| frame_of(at, fps));
    let to = call
        .number("end")
        .map_or(project.duration(), |at| frame_of(at, fps));
    let burned = call.arg("burned_in");
    if burned.is_some_and(|given| given != "leave_off" && given != "cover") {
        return Err(
            "burned_in is \"leave_off\" or \"cover\" (prefer clean_footage to remove burned-in subtitles)"
                .into(),
        );
    }
    let neglect = call.flag("neglect") == Some(true);
    let missing_only = call.flag("missing_only") == Some(true);
    let summary = subtitles(&call.app, &call.project, from, to, neglect, missing_only).await?;
    Ok(text(format!(
        "subtitled {:.2}–{:.2}s: {}",
        from as f64 / fps,
        to as f64 / fps,
        crate::mcp::stable_stringify(&summary)
    )))
}

/// The agent's `redo_speakers`: every footage file's voices separated again by pyannote and named again.
pub async fn redo_speakers(call: ToolCall) -> Answer {
    let app = &call.app;
    if !crate::voices::on(app).await {
        return Ok(text("pyannote's voices aren't on for this relay (DIARIZE): the speakers stay as they are; watch_footage {force: true} then add_subtitles redo them from the current voices"));
    }
    let project = app
        .store
        .get(&call.project)
        .ok_or("no such project")?
        .project;
    let footage: Vec<&edit_core::Media> = project
        .media
        .iter()
        .filter(|media| {
            media.kind == edit_core::MediaKind::Video
                && media.has_audio
                && project
                    .clips
                    .iter()
                    .any(|clip| clip.media_id() == Some(media.id.as_str()))
        })
        .collect();
    let mut done: Vec<String> = Vec::new();
    let mut kept: Vec<String> = Vec::new();
    for media in &footage {
        let target = app.media.paths(&media.path).transcript;
        if !target.exists() {
            kept.push(format!(
                "{} (no transcript yet: transcribe first)",
                media.name
            ));
            continue;
        }
        let cloud = media.cloud.as_ref().map(|cloud| cloud.source.clone());
        if !crate::voices::revoice(app, &media.path, &target, cloud.as_deref(), true).await {
            kept.push(media.name.clone());
            continue;
        }
        if let Err(error) = crate::speakers::name_now(app, &media.path).await {
            diag::warn(
                "speakers",
                &format!("{}: naming its voices: {error}", media.name),
            );
        }
        done.push(media.name.clone());
    }
    let left = if kept.is_empty() {
        String::new()
    } else {
        format!("; kept as they were: {}", kept.join("; "))
    };
    Ok(text(format!(
        "speakers separated again by pyannote for {} of {} footage files{left}. Now watch_footage {{force: true}} (who is who, per case), then add_subtitles over the whole timeline (start 0), then check the speakers.",
        done.len(),
        footage.len()
    )))
}
