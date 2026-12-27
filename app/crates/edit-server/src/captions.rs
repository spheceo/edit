//! Subtitles over an edit's footage (captions.ts `subtitles`, the agent's `add_subtitles`) and speakers separated
//! again (`redo_speakers`). Every line said in the footage's own sound between two times (after the intro by
//! default) becomes a plain subtitle in the house look at the bottom middle: white words in a pure black box, the
//! speaker's name above in their colour. Throwaway lines ("um"), police radio and background talk are left out (a
//! source's narrator stays in a full edit, a 911 call's dispatcher in any: calls.rs), as is a line the intro's speaker captions already show. Each word ends
//! when it could have been said, crammed lines get time to be read, lines start on a cut just before them and leave
//! no hairline gaps, and crosstalk gets room. The house words (and the channel's) are muted in the footage's sound
//! and starred out on screen. A re-run replaces the subtitles in its span, keeping who's who (a relabel and its
//! colour, a line relabelled on its own) and any subtitle moved, resized, restyled or keyframed by hand, with the
//! person's own fixes (subtitle_fixes.rs: lines deleted, held longer, reworded); a subtitle across either edge is made
//! again whole. `missing_only` adds the lines that have none and changes nothing else. Footage with subtitles already
//! in its picture keeps its own (burned_subtitles.rs). `look: "in_video"` is plain white words, no box or name.
//!
//! A word that spilled into the line of whoever spoke next is put back first (turns.rs), the case's names are spelled
//! as researched (names.rs), and each person has one colour across the whole video (people.rs).
//!
//! The intro's speaker captions are speaker_captions.rs.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use edit_core::{
    Clip, ClipColor, ClipContent, Glow, Keyframe, Project, Rgba, TextAlign, TextAnimation, TextBox,
    TextLabel, TextShadow, TextStyle, Transform,
};
use serde_json::{json, Value};

use crate::burned_subtitles::{self, BurnedIn};
use crate::captions_core::{hex, subtitle_name};
use crate::mcp::registry::{text, Answer, ToolCall};
use crate::subtitle_fixes::{self, HandFixes};
use crate::subtitles::{note, some_of, Done};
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
    /// The narrator, police radio or talk behind the conversation (`calls::Calls::hides`): left out of the subtitles.
    pub hidden: bool,
    /// The word before it was stretched over the silence, so its own times are doubtful (`subtitles::uncram`).
    pub doubtful: bool,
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

/// The longest a line gets: nine words, or on a vertical video three and 16 characters.
#[derive(Clone, Copy)]
struct Room {
    words: usize,
    chars: usize,
}

impl Room {
    fn of(project: &Project) -> Self {
        if project.settings.height > project.settings.width {
            Self {
                words: 3,
                chars: 16,
            }
        } else {
            Self {
                words: 9,
                chars: usize::MAX,
            }
        }
    }

    fn holds(self, line: &[Word], word: &Word) -> bool {
        let chars: usize = line
            .iter()
            .chain([word])
            .map(|one| one.text.trim().chars().count() + 1)
            .sum();
        chars - 1 <= self.chars
    }
}

/// A clip's words as lines: split at a pause, a change of voice, the end of a sentence (once a line has a few
/// words), or when there's no more room. A one-word line said straight after its speaker's line before it joins it: on
/// its own, squeezed by the next speaker's, it would be left out.
fn lines_of(clip: &str, words: &[Word], room: Room) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    for word in words {
        let split = lines.last().is_none_or(|line| {
            let Some(last) = line.words.last() else {
                return true;
            };
            word.start - last.end >= 0.45
                || word.speaker != line.voice
                || line.words.len() >= room.words
                || !room.holds(&line.words, word)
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
                hidden: false,
                doubtful: false,
            }),
        }
    }
    let mut out: Vec<Line> = Vec::new();
    for line in lines {
        let joins = out.last().is_some_and(|before| {
            let (Some(last), [only]) = (before.words.last(), line.words.as_slice()) else {
                return false;
            };
            before.voice == line.voice
                && before.words.len() <= room.words
                && only.start - last.end < 0.75
                && room.holds(&before.words, only)
        });
        match out.last_mut() {
            Some(before) if joins => before.words.extend(line.words),
            _ => out.push(line),
        }
    }
    out
}

/// A line with its speaker's name, colour and role from the transcript.
fn named(
    mut line: Line,
    transcript: &crate::transcribe::Transcript,
    calls: &crate::calls::Calls,
) -> Line {
    let Some(voice) = line.voice.clone() else {
        return line;
    };
    line.name = transcript.speakers.get(&voice).cloned();
    line.color = transcript.colors.get(&voice).cloned();
    let name = line.name.clone().unwrap_or_else(|| voice.clone());
    line.role = crate::subtitles::role_of(transcript.roles.get(&voice), &name);
    line.hidden = calls.hides(&line.role, line.start());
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
                flip.hidden = current.hidden;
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
    let mut spoken = Vec::new();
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
        let heard: Vec<Word> = transcript
            .words
            .iter()
            .filter(|word| word.start >= visible_from && word.end <= visible_to + 0.05)
            .cloned()
            .collect();
        let turns: Vec<crate::subtitles::TimedWord> = heard
            .iter()
            .map(|word| crate::subtitles::TimedWord {
                text: word.text.clone(),
                start_ms: word.start * 1000.0,
                end_ms: cap(word).end * 1000.0,
                speaker: word.speaker.clone(),
            })
            .collect();
        spoken.push((*clip, media.id.clone(), heard, turns));
    }
    // Words that spilled across a change of speaker go back to who said them, every clip's at once.
    let kept = app.store.cache_dir().join("turns");
    let mut work = Vec::new();
    for (_, media, _, turns) in &mut spoken {
        if let Some(transcript) = transcripts.get(media) {
            work.push(crate::turns::fix(
                app,
                turns,
                &transcript.speakers,
                &project.name,
                &kept,
            ));
        }
    }
    futures_util::future::join_all(work).await;
    let calls: HashMap<&String, crate::calls::Calls> = transcripts
        .iter()
        .map(|(media, transcript)| (media, crate::calls::Calls::of(transcript)))
        .collect();
    let mut lines: Vec<Line> = Vec::new();
    for (clip, media, heard, turns) in spoken {
        let (Some(transcript), Some(calls)) = (transcripts.get(&media), calls.get(&media)) else {
            continue;
        };
        let words: Vec<Word> = heard
            .iter()
            .zip(turns)
            .map(|(word, turn)| Word {
                speaker: turn.speaker,
                ..cap(word)
            })
            .collect();
        let mut at = 0;
        for line in lines_of(&clip.id, &words, Room::of(project)) {
            let stretched = |before: usize| {
                heard.get(before).map(|word| word.end) > words.get(before).map(|word| word.end)
            };
            let doubtful = at > 0 && stretched(at - 1);
            at += line.words.len();
            lines.push(Line {
                doubtful,
                ..named(line, transcript, calls)
            });
        }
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

/// A project's look for its subtitles and intro captions (`Project::subtitle_look`): white Gabarito, no box or label.
pub const IN_VIDEO: &str = "in_video";

/// The in-video look at this project's size, white: Gabarito Bold (56 at 1080p), no box, label or glow, a thin dark
/// edge and a dense soft shadow falling down, as wide as 80% of the frame. The intro's captions take each speaker's
/// colour; the subtitles after it stay white.
fn in_video_style(width: u32, height: u32) -> TextStyle {
    let k = height as f32 / 1080.0;
    TextStyle {
        font: "Gabarito".into(),
        weight: 700,
        size: (56.0 * k).round(),
        color: Rgba::WHITE,
        tracking: 0.0,
        line_height: 1.15,
        glow: Glow {
            enabled: false,
            color: None,
            radius: 0.0,
            strength: 0.0,
        },
        max_width: Some((width as f32 * 0.8).round()),
        background: None,
        shadow: Some(TextShadow {
            color: Rgba::BLACK,
            opacity: 0.85,
            distance: 5.0 * k,
            angle: 180.0,
            size: 2.0 * k,
            blur: 9.0 * k,
        }),
        label: None,
        leader: None,
        align: TextAlign::Center,
        uppercase: false,
    }
}

/// Keeps the look a tool's `look` asks for on the project, when given: what its later subtitle and caption runs
/// follow.
pub(crate) fn keep_look(call: &ToolCall) -> Result<(), String> {
    let Some(given) = call.arg("look") else {
        return Ok(());
    };
    let look = match given.as_str() {
        Some("house") => None,
        Some(IN_VIDEO) => Some(IN_VIDEO.to_owned()),
        _ => return Err(format!("look is \"house\" (words in a box, the speaker's label above) or \"{IN_VIDEO}\" (white Gabarito, no box or label; the intro's captions in each speaker's colour), as the channel's teaching says")),
    };
    let now = crate::mcp::tools::common::live(&call.app, &call.project)?.project;
    if now.subtitle_look != look {
        crate::mcp::tools::common::save(call, |project| {
            project.subtitle_look = look;
            Ok(())
        })?;
    }
    Ok(())
}

/// The intro's speaker-caption look at this project's size (captions.ts `captionStyle`), the project's own (`look`)
/// when it has one.
pub fn caption_style(width: u32, height: u32, look: Option<&str>) -> TextStyle {
    if look == Some(IN_VIDEO) {
        return in_video_style(width, height);
    }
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
pub fn subtitle_style(width: u32, height: u32, look: Option<&str>) -> TextStyle {
    let style = caption_style(width, height, look);
    if look == Some(IN_VIDEO) {
        return style;
    }
    let k = height as f32 / 1080.0;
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

/// A subtitle moved, resized, restyled or keyframed by hand: what a re-run keeps for the new subtitles over the same
/// moment.
#[derive(Clone, Debug, PartialEq)]
struct Adjusted {
    start: i64,
    end: i64,
    transform: Transform,
    style: TextStyle,
    keyframes: BTreeMap<String, Vec<Keyframe>>,
}

/// `clip`'s hand adjustments, when it's a subtitle whose transform, width, size or look (a font asked for, a box)
/// isn't what add_subtitles gives, or that has keyframes.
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
        || crate::subtitles::with_look(style.clone(), own) != *style
        || !clip.keyframes.is_empty();
    changed.then(|| Adjusted {
        start: clip.start,
        end: clip.end(),
        transform: *placed,
        style: own.clone(),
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
fn uncrammed(spans: &[(f64, f64)], texts: &[String], doubtful: &[bool]) -> Vec<(f64, f64)> {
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
                said: None,
                doubtful: doubtful.get(index) == Some(&true),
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

/// A line slotted on the timeline (frames).
struct Slot<'a> {
    line: &'a Line,
    /// The file it's said in (its sound's own, uncleaned).
    media: String,
    /// Where its footage starts.
    clip_start: i64,
    start: i64,
    end: i64,
    /// Where it would end on its own.
    natural: i64,
    text: String,
}

/// Plain subtitles for everything said in the footage between `from` and `to` (timeline frames). `missing_only`:
/// only lines no subtitle shows yet, every subtitle there kept as it is.
pub async fn subtitles(
    app: &Arc<App>,
    project_id: &str,
    from: i64,
    to: i64,
    neglect: bool,
    missing_only: bool,
    burned_in: BurnedIn,
) -> Result<Value, String> {
    let project = app.store.get(project_id).ok_or("no such project")?.project;
    let run = crate::subtitles::begin_run(project_id);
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
    let edited = crate::subtitles::full_edit(&project);
    // Who was left out, by name: somebody who belongs on screen is seen missing (#277).
    let mut hidden: BTreeMap<String, usize> = BTreeMap::new();
    lines.retain(|line| {
        let shown = !line.hidden || (edited && line.role == "narrator");
        if !shown {
            *hidden.entry(line.who()).or_default() += 1;
        }
        shown
    });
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
    let names = crate::names::known(app, &project.id);
    let texts: Vec<String> = lines
        .iter()
        .map(|line| crate::names::spelled_as_the_case(&starred_text(line, &house.found), &names))
        .collect();
    let timed: Vec<(f64, f64)> = lines
        .iter()
        .map(|line| {
            let at =
                |seconds: f64| on_timeline(line, seconds).map_or(0.0, |frame| frame / fps * 1000.0);
            (at(line.start()), at(line.end()))
        })
        .collect();
    let doubtful: Vec<bool> = lines.iter().map(|line| line.doubtful).collect();
    let spans: Vec<(f64, f64)> = uncrammed(&timed, &texts, &doubtful)
        .into_iter()
        .map(|(start, end)| (start / 1000.0 * fps, end / 1000.0 * fps))
        .collect();
    let (width, height) = (project.settings.width, project.settings.height);
    let look = project.subtitle_look.as_deref();
    let in_video = look == Some(IN_VIDEO);
    let style = subtitle_style(width, height, look);
    let transform = Transform {
        x: 0.0,
        y: crate::captions_core::subtitle_row((width as f32, height as f32)).round(),
        ..Transform::default()
    };
    let starred_extra = crate::subtitles::starred_words(&project);
    // Footage with its own subtitles burned in is read first (a minute at most): ours stay off theirs.
    let unread = burned_subtitles::prepare(app, &project, from, to, burned_subtitles::WAIT).await;
    if !crate::subtitles::latest_run(project_id, run) {
        return Ok(crate::subtitles::superseded());
    }
    let original = &project;
    let (live, (done, kept, locked)) =
        app.store
            .update(project_id, crate::mcp::ORIGIN, |project| {
                crate::subtitles::check_inputs(project_id,run,original,project)?;
                let mut done = Done::default();
                let before = subtitle_fixes::snapshots(project, 0, i64::MAX);
                let fixes = HandFixes::of(&app.store.changes, project_id, project);
                let relabelled = relabels(project);
                let old: HashSet<String> = project
                    .clips
                    .iter()
                    .filter(|clip| {
                        !missing_only && is_subtitle(clip) && clip.start < to && clip.end() > from
                    })
                    .map(|clip| clip.id.clone())
                    .collect();
                let replaced: Vec<Clip> = project
                    .clips
                    .iter()
                    .filter(|clip| old.contains(&clip.id))
                    .cloned()
                    .collect();
                let moved: Vec<Adjusted> = replaced
                    .iter()
                    .filter_map(|clip| adjusted(clip, &style, &transform))
                    .collect();
                // Lines relabelled one by one (two lines of the officer's voice that are a second officer's): a
                // re-run over them keeps them.
                let one_offs: Vec<(&Clip, &TextLabel)> = replaced
                    .iter()
                    .filter_map(|clip| match &clip.content {
                        ClipContent::Text { style, .. } => Some((clip, style.label.as_ref()?)),
                        _ => None,
                    })
                    .filter(|(clip, label)| {
                        voice_of(clip)
                            .and_then(|who| relabelled.get(who))
                            .is_none_or(|(most, _)| *most != label.text)
                    })
                    .collect();
                project.clips.retain(|clip| !old.contains(&clip.id));
                let preserved = if missing_only { looks(project) } else { Vec::new() };
                if !missing_only {
                    crate::subtitles::write_mutes(project, &house.mutes);
                }
                let snap = (SNAP * fps).round() as i64;
                let least = (MIN_SUBTITLE * fps).round() as i64;
                let lead = (crate::subtitles::LEAD_MS / 1000.0 * fps).floor() as i64;
                // Last line first, so each knows where the next one it must give way to starts.
                let mut slots: Vec<Slot> = Vec::new();
                let mut next_start: HashMap<String, i64> = HashMap::new();
                for (index, line) in lines.iter().enumerate().rev() {
                    let Some(clip) = project.clip(&line.clip).cloned() else {
                        continue;
                    };
                    let ClipContent::Audio { speed, media, .. } = &clip.content else {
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
                    // A short line squeezed by the next starts a little before its words when there's quiet there;
                    // someone's "okay" over the next line, with no room to read it, is left out.
                    if end - start < least && line.words.len() <= 2 {
                        let quiet = index
                            .checked_sub(1)
                            .and_then(|before| spans.get(before))
                            .map_or(0, |before| before.1.ceil() as i64);
                        let earliest = (start - lead).max(clip.start).max(from).max(quiet);
                        if end - earliest < least {
                            continue;
                        }
                        start = earliest;
                    }
                    next_start.insert(line.clip.clone(), start);
                    let text = texts.get(index).cloned().unwrap_or_else(|| line.text());
                    slots.push(Slot {
                        line,
                        media: crate::captions_core::sound_source_id(project, media),
                        clip_start: clip.start,
                        start,
                        end,
                        natural,
                        text,
                    });
                }
                slots.reverse();
                // The person's corrected words win over the transcript's.
                for slot in &mut slots {
                    let seconds = (slot.line.start(), slot.line.end());
                    let frames = (slot.start, slot.end);
                    if let Some(corrected) =
                        fixes.corrected(&slot.text, frames, &slot.media, seconds)
                    {
                        slot.text = corrected.to_owned();
                        done.corrected += 1;
                    }
                }
                // Crosstalk: a line squeezed by the next one gets time to be read from before its first word, never
                // across the cut or into the line before, and never by starting the next one late: a subtitle after
                // its words reads as out of sync.
                let read = (READ_SUBTITLE * fps).round() as i64;
                let mut before_ends = i64::MIN;
                for index in 0..slots.len() {
                    let next = slots
                        .get(index + 1)
                        .map(|next| (next.line.clip.as_str(), next.start));
                    let Some((next_clip, next_start)) = next else {
                        break;
                    };
                    let next_clip = next_clip.to_owned();
                    let Some(slot) = slots.get_mut(index) else {
                        break;
                    };
                    let need = (slot.start + read).min(slot.natural.max(slot.start + least));
                    if slot.end < need && next_clip == slot.line.clip && next_start < need {
                        let earliest = (slot.start - lead)
                            .max(before_ends)
                            .max(from)
                            .max(slot.clip_start);
                        slot.start = slot.start.min(slot.start - (need - slot.end)).max(earliest);
                    }
                    before_ends = slot.end;
                }
                slots.retain(|slot| slot.end > slot.start);
                let all = slots.len();
                slots.retain(|slot| !fixes.deleted(&slot.text, slot.start, slot.end));
                done.deleted = all - slots.len();
                let shown: Vec<(i64, i64)> =
                    slots.iter().map(|slot| (slot.start, slot.end)).collect();
                let (theirs, covered) = burned_subtitles::make_way(project, &shown, burned_in);
                done.covered = covered;
                // Every subtitle on the subtitles' own track, one after another.
                let track = crate::subtitles::subtitles_track(project);
                let footage = crate::subtitles::subtitled_spans(project, from, to);
                let mut kept = 0;
                let mut free_from = 0;
                let mut slots = slots.into_iter().peekable();
                while let Some(slot) = slots.next() {
                    let start = slot.start.max(free_from);
                    let mut end = slot.end;
                    if burned_subtitles::over(&theirs, start, end) {
                        done.left_off += 1;
                        continue;
                    }
                    if missing_only {
                        // Recovery never replaces, trims, shifts or talks over text already there, even on another
                        // or a hidden subtitle track.
                        let inside = footage.iter().any(|(a, b)| *a <= start && end <= *b);
                        let talks_over = project.clips.iter().any(|clip| {
                            clip.start < end && start < clip.end() && is_spoken_text(project, clip)
                        });
                        if !inside || talks_over {
                            continue;
                        }
                    } else {
                        // Held as long as the person made it, never into the next line shown.
                        let limit = slots.peek().map_or(to, |next| next.start.min(to));
                        end = fixes.held_to(&slot.text, start, end, limit);
                        done.held += usize::from(end > slot.end);
                    }
                    let busy = project
                        .clips
                        .iter()
                        .filter(|clip| {
                            clip.track == track && clip.start < end && start < clip.end()
                        })
                        .map(Clip::end)
                        .max();
                    let start = busy.map_or(start, |taken| start.max(taken));
                    if end <= start {
                        continue;
                    }
                    free_from = end;
                    let who = slot.line.who();
                    let one_off = one_offs.iter().find(|(clip, _)| {
                        voice_of(clip) == Some(who.as_str())
                            && 2 * (clip.end().min(end) - clip.start.max(start))
                                >= clip.duration.min(end - start)
                    });
                    let (label, color) = one_off
                        .map(|(_, label)| (label.text.clone(), label.color))
                        .or_else(|| relabelled.get(&who).cloned())
                        .unwrap_or_else(|| {
                            let color = slot.line.color.as_deref().and_then(hex);
                            (
                                format!("{}:", subtitle_name(&who)),
                                color.unwrap_or(Rgba::WHITE),
                            )
                        });
                    // The in-video look has no label: who said it stays in the clip's name.
                    let mut line_style = TextStyle {
                        label: (!in_video).then(|| TextLabel {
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
                        line_style.max_width = old.style.max_width;
                        line_style.size = old.style.size;
                        line_style = crate::subtitles::with_look(line_style, &old.style);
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
                            text: slot.text,
                            style: line_style,
                            transform: line_transform,
                            animation: TextAnimation::default(),
                            opacity: 1.0,
                            word_times: Vec::new(),
                        },
                    });
                    done.placed += 1;
                }
                // One colour per person across the video (their captions and quotes too).
                done.people = Some(crate::people::one_colour_per_person(project));
                let now = looks(project);
                if !preserved.iter().all(|one| now.contains(one)) {
                    return Err("Subtitle recovery would change an existing person's styling. Existing work was preserved; inspect the speaker labels/roles before adding these lines.".into());
                }
                let mut locked = 0;
                if !missing_only {
                    // Every other text on screen too (captions, callouts, charges), all of the video.
                    done.texts = crate::subtitles::star_on_screen(
                        project,
                        0,
                        i64::MAX,
                        neglect,
                        &starred_extra,
                        &house.kept,
                    );
                    crate::house_rules::lift_text_over_blurs(project);
                    // All at the bottom middle, none moved to a face or a corner, a hand-moved one put back too.
                    locked = crate::subtitles_tools::lock_subtitles(project, from, to);
                }
                let after = subtitle_fixes::snapshots(project, 0, i64::MAX);
                done.changed = subtitle_fixes::changed_lines(&before, &after, true);
                Ok((done, kept, locked))
            })?;
    let off_faces = if missing_only {
        json!({"existing_placement_preserved": true})
    } else {
        json!({"kept_bottom_middle": true, "moved_back": locked})
    };
    let mut summary = json!({
        "rev": live.rev,
        "off_faces": off_faces,
        "lines": said,
        "hidden": hidden.values().sum::<usize>(),
        "placed": done.placed,
        "kept_hand_adjustments": kept,
        "texts_starred": done.texts,
        "mutes": if missing_only { &[][..] } else { house.listed.as_slice() },
    });
    note(
        &mut summary,
        "hidden_speakers",
        (!hidden.is_empty()).then(|| json!(hidden)),
    );
    note(
        &mut summary,
        "left_to_the_intro_captions",
        some_of(captioned),
    );
    if missing_only {
        note(&mut summary, "missing_only", Some(json!(true)));
        note(&mut summary, "pending_mutes", Some(json!(house.listed)));
        note(&mut summary, "note", Some(json!("Existing subtitles and audio mutes preserved. Run mute_house_words after the final text changes.")));
    }
    note(&mut summary, "people", done.people.clone());
    done.say(&mut summary);
    burned_subtitles::say(&mut summary, done.left_off, done.covered, &unread);
    Ok(summary)
}

/// The text clips as they look, whose they are aside.
fn looks(project: &Project) -> Vec<Clip> {
    let texts = project
        .clips
        .iter()
        .filter(|clip| matches!(clip.content, ClipContent::Text { .. }));
    texts
        .map(|clip| Clip {
            person: None,
            ..clip.clone()
        })
        .collect()
}

fn is_subtitle(clip: &Clip) -> bool {
    clip.name
        .as_deref()
        .is_some_and(|name| name.starts_with(SUBTITLE))
}

/// The transcript voice a subtitle is of ("Subtitle · Mother" → "Mother").
fn voice_of(clip: &Clip) -> Option<&str> {
    clip.name
        .as_deref()?
        .strip_prefix(SUBTITLE)?
        .strip_prefix(" · ")
}

/// A subtitle or a caption, or any text on the subtitles' track.
fn is_spoken_text(project: &Project, clip: &Clip) -> bool {
    let named = clip
        .name
        .as_deref()
        .is_some_and(|name| name.starts_with(SUBTITLE) || name.starts_with("Caption"));
    matches!(clip.content, ClipContent::Text { .. })
        && (named
            || project
                .track(&clip.track)
                .is_some_and(|track| track.subtitles))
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
    let burned_in = BurnedIn::of(call.arg("burned_in"))?;
    keep_look(&call)?;
    let neglect = call.flag("neglect") == Some(true);
    let missing_only = call.flag("missing_only") == Some(true);
    let summary = subtitles(
        &call.app,
        &call.project,
        from,
        to,
        neglect,
        missing_only,
        burned_in,
    )
    .await?;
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

#[cfg(test)]
mod tests {
    use super::*;

    const WIDE: Room = Room {
        words: 9,
        chars: usize::MAX,
    };
    const TALL: Room = Room {
        words: 3,
        chars: 16,
    };

    fn word(text: &str, start: f64, end: f64, voice: &str) -> Word {
        Word {
            speaker: Some(voice.into()),
            ..Word::new(text, start, end)
        }
    }

    fn said(words: &[Word], room: Room) -> Vec<String> {
        lines_of("c1", words, room).iter().map(Line::text).collect()
    }

    #[test]
    fn splits_lines_at_pauses_voices_sentences_and_a_vertical_videos_width() {
        let words = [
            word("A", 1.0, 1.1, "s0"),
            word("little", 1.15, 1.4, "s0"),
            word("accident,", 1.45, 1.9, "s0"),
            word("perhaps?", 2.0, 2.5, "s0"),
            word("I", 3.2, 3.3, "s1"),
            word("have", 3.35, 3.5, "s1"),
            word("no", 3.55, 3.7, "s1"),
            word("idea.", 3.75, 4.1, "s1"),
        ];
        assert_eq!(
            said(&words, WIDE),
            ["A little accident, perhaps?", "I have no idea."]
        );
        for line in said(&words, TALL) {
            assert!(line.chars().count() <= 16, "{line}");
        }
    }

    #[test]
    fn a_lone_word_said_straight_after_its_speakers_line_joins_it() {
        // Nine words then "down", then the reporter: on its own, squeezed by her line, "down" was left out.
        let mut words: Vec<Word> = ["I", "can", "see", "is", "his", "arm", "coming", "up", "and"]
            .iter()
            .enumerate()
            .map(|(i, text)| {
                let at = 8.0 + i as f64 * 0.2;
                word(text, at, at + 0.15, "s1")
            })
            .collect();
        let later = word("down", 10.6, 10.8, "s1");
        assert_eq!(said(&[words.clone(), vec![later]].concat(), WIDE).len(), 2);
        words.push(word("down", 9.8, 9.95, "s1"));
        words.push(word("that's", 10.1, 10.3, "s0"));
        words.push(word("it", 10.3, 10.4, "s0"));
        assert_eq!(
            said(&words, WIDE),
            ["I can see is his arm coming up and down", "that's it"]
        );
    }

    #[test]
    fn the_in_video_look_is_white_gabarito_with_a_soft_shadow_and_no_box_label_or_glow() {
        let style = subtitle_style(1920, 1080, Some(IN_VIDEO));
        assert_eq!(
            (style.font.as_str(), style.weight, style.size),
            ("Gabarito", 700, 56.0)
        );
        assert_eq!(style.max_width, Some(1536.0));
        assert!(style.background.is_none() && style.label.is_none() && !style.glow.enabled);
        let shadow = style.shadow.as_ref().unwrap();
        assert_eq!(
            (shadow.angle, shadow.distance, shadow.blur),
            (180.0, 5.0, 9.0)
        );
        assert_eq!(subtitle_style(3840, 2160, Some(IN_VIDEO)).size, 112.0);
        assert_eq!(
            subtitle_style(1920, 1080, Some("house")),
            subtitle_style(1920, 1080, None)
        );
    }

    #[test]
    fn crammed_lines_get_time_to_be_read() {
        let spans = [(234_750.0, 236_000.0), (244_380.0, 244_790.0)];
        let texts = [
            "All right.".to_owned(),
            "Anything in your pocket?".to_owned(),
        ];
        // After a word stretched over the gap it takes its time from the gap; else it's up a moment early.
        let out = uncrammed(&spans, &texts, &[false, true]);
        assert_eq!((out[0], out[1].1), (spans[0], 244_790.0));
        assert!((out[1].0 - (244_790.0 - 21.0 * 60.0)).abs() < 1e-6);
        let out = uncrammed(&spans, &texts, &[]);
        assert_eq!(out[1].0, 244_380.0 - crate::subtitles::LEAD_MS);
    }
}
