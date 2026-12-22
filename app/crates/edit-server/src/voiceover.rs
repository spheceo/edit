//! A script's voice-over (voiceover.ts): its cut-ins spoken in the project's voice (ElevenLabs through the relay,
//! voice.rs), each take laid on its cut-in, or the team's own recording found where it reads each cut-in and laid the
//! same way. A cut-in takes its voice-over's length and a breath either side (`NARRATION_ROOM`), its words over it
//! with it, and everything after it moves on.
//!
//! - `generate` speaks the lines the import left unvoiced (untouched import cards: `narration_recovery`), one at a
//!   time in order so each carries on from the one before, keeps the takes in the voice-over project made for the
//!   edit (found again by its lines, so a voice-over cut short carries on), imports them and lays each on the cut-in
//!   it was spoken for. A narration hold (`project_script::held_for`) never pays for voice.
//! - `place` lays recordings (audio in the project not on the timeline) on the cut-ins they read: each cut-in's words
//!   found in a recording's transcript (a local alignment: `find`), and cut-ins read in the narrator's own words
//!   given what's said between the readings either side, shared by their length (`readings`). A cut-in the recording
//!   does not read keeps its stand-in.
//! - `revoice` speaks one cut-in again (new words, or the project's voice) at the speed that fits its cut-in;
//!   `speed_up` plays a stretch of voice-over faster; `tighten` shortens its long pauses.
//!
//! A take Edit spoke is laid by the line it was spoken for, never by hearing it again: its words are the line's.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use edit_core::{Clip, ClipContent, MediaKind, Project, ScriptBlock, TrackKind};
use serde_json::{json, Value};

use crate::mcp::tools::footage::is_voiceover;
use crate::transcribe::Word;
use crate::voice::{VoiceProject, Voices};
use crate::{diag, App};

/// The cut-in's picture before the narration starts and after it ends (seconds).
pub const NARRATION_ROOM: f64 = 0.25;
/// Lead-in kept before a recording's first word and tail after its last (seconds).
const LEAD: f64 = 0.12;
const TAIL: f64 = 0.3;
/// Share of a cut-in's words that must be heard for a stretch to count as reading it.
const LEAST_MATCH: f64 = 0.5;
/// How far a new take may be sped or slowed to fit its cut-in (`revoice`).
const REVOICE_SPEEDS: (f64, f64) = (0.85, 1.2);
/// Edit's own stand-in voice's takes ("<project> (voice-over) - Cut-in 11.mp3").
const STAND_IN: &str = "(voice-over) - Cut-in ";
/// How long a recording's words are waited for before placing says so.
pub static WORDS_WAIT: parking_lot::Mutex<Duration> =
    parking_lot::Mutex::new(Duration::from_secs(10 * 60));

fn js_round(value: f64) -> i64 {
    #[allow(clippy::cast_possible_truncation)]
    {
        (value + 0.5).floor() as i64
    }
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

// ------------------------------------------------------------------------------------------------- words

/// A word bare and lowercased.
pub fn normalize(word: &str) -> String {
    word.chars()
        .filter(|char| char.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// A narration's words, bare, split on spaces and dashes.
pub fn words_of(text: &str) -> Vec<String> {
    text.split(|char: char| char.is_whitespace() || matches!(char, '-' | '—' | '–'))
        .map(normalize)
        .filter(|word| !word.is_empty())
        .collect()
}

/// Whether a written and a heard word are the same, allowing a slip of one letter in longer words.
pub fn same(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let x: Vec<char> = a.chars().collect();
    let y: Vec<char> = b.chars().collect();
    if x.len().min(y.len()) < 4 || x.len().abs_diff(y.len()) > 1 {
        return false;
    }
    let (mut i, mut j, mut edits) = (0, 0, 0);
    while i < x.len() && j < y.len() {
        if x.get(i) == y.get(j) {
            i += 1;
            j += 1;
            continue;
        }
        edits += 1;
        if edits > 1 {
            return false;
        }
        if x.len() > y.len() {
            i += 1;
        } else if x.len() < y.len() {
            j += 1;
        } else {
            i += 1;
            j += 1;
        }
    }
    edits + (x.len() - i) + (y.len() - j) <= 1
}

/// Where in `heard` the written words are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    pub first: usize,
    pub last: usize,
    pub matched: usize,
}

/// The best local alignment of `written` in `heard` (Smith–Waterman: a word in common scores 2, a word missed or
/// added costs 1).
pub fn find(written: &[String], heard: &[String]) -> Option<Found> {
    let (rows, cols) = (written.len(), heard.len());
    if rows == 0 || cols == 0 {
        return None;
    }
    let width = cols + 1;
    let mut score = vec![0_i32; (rows + 1) * width];
    let cell = |score: &[i32], i: usize, j: usize| score.get(i * width + j).copied().unwrap_or(0);
    let mut best = (0, 0, 0);
    for i in 1..=rows {
        let said = written.get(i - 1).map_or("", String::as_str);
        for j in 1..=cols {
            let read = heard.get(j - 1).map_or("", String::as_str);
            let diagonal = cell(&score, i - 1, j - 1) + if same(said, read) { 2 } else { -1 };
            let up = cell(&score, i - 1, j) - 1;
            let left = cell(&score, i, j - 1) - 1;
            let value = diagonal.max(up).max(left).max(0);
            if let Some(slot) = score.get_mut(i * width + j) {
                *slot = value;
            }
            if value > best.0 {
                best = (value, i, j);
            }
        }
    }
    if best.0 == 0 {
        return None;
    }
    let (_, mut i, mut j) = best;
    let last = j - 1;
    let mut first = last;
    let mut matched = 0;
    while i > 0 && j > 0 && cell(&score, i, j) > 0 {
        let (Some(said), Some(read)) = (written.get(i - 1), heard.get(j - 1)) else {
            break;
        };
        let here = cell(&score, i, j);
        let hit = same(said, read);
        if here == cell(&score, i - 1, j - 1) + if hit { 2 } else { -1 } {
            if hit {
                matched += 1;
                first = j - 1;
            }
            i -= 1;
            j -= 1;
        } else if here == cell(&score, i - 1, j) - 1 {
            i -= 1;
        } else {
            j -= 1;
        }
    }
    Some(Found {
        first,
        last,
        matched,
    })
}

/// A match widened over the edge words the alignment left out when the recording says them a little differently
/// ("He's" read as "He").
fn widen(written: &[String], heard: &[String], found: Found) -> Found {
    let near = |a: Option<&String>, b: Option<&String>| match (a, b) {
        (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() => {
            a.starts_with(b.as_str()) || b.starts_with(a.as_str()) || same(a, b)
        }
        _ => false,
    };
    let mut out = found;
    let at_first = heard.get(found.first).map_or("", String::as_str);
    let at_last = heard.get(found.last).map_or("", String::as_str);
    if let Some(first_written) = written.iter().position(|word| same(word, at_first)) {
        let mut i = first_written;
        while i > 0 && out.first > 0 && near(written.get(i - 1), heard.get(out.first - 1)) {
            out.first -= 1;
            i -= 1;
        }
    }
    if let Some(last_written) = written.iter().rposition(|word| same(word, at_last)) {
        let mut i = last_written + 1;
        while i < written.len()
            && out.last + 1 < heard.len()
            && near(written.get(i), heard.get(out.last + 1))
        {
            out.last += 1;
            i += 1;
        }
    }
    out
}

/// Where each narration cut-in (by block index) is read in the recordings (`heard`: media and words): found by its
/// words, then, for cut-ins read in the narrator's own words, what's said between the readings either side, shared
/// by their length in words. The second set is those placed by order.
pub fn readings(
    blocks: &[ScriptBlock],
    heard: &[(String, Vec<Word>)],
) -> (HashMap<usize, (usize, Found)>, HashSet<usize>) {
    let said: Vec<Vec<String>> = heard
        .iter()
        .map(|(_, words)| words.iter().map(|word| normalize(&word.text)).collect())
        .collect();
    let mut matches: HashMap<usize, (usize, Found)> = HashMap::new();
    let mut by_order: HashSet<usize> = HashSet::new();
    for (index, block) in blocks.iter().enumerate() {
        let ScriptBlock::Narration {
            text,
            clip: Some(_),
            ..
        } = block
        else {
            continue;
        };
        let wanted = words_of(text);
        let mut best: Option<(usize, Found)> = None;
        for (recording, words) in said.iter().enumerate() {
            if let Some(found) = find(&wanted, words) {
                if best.is_none_or(|(_, kept)| found.matched >= kept.matched) {
                    best = Some((recording, found));
                }
            }
        }
        #[allow(clippy::cast_precision_loss)]
        if let Some((recording, found)) =
            best.filter(|(_, found)| found.matched as f64 >= wanted.len() as f64 * LEAST_MATCH)
        {
            let words = said.get(recording).map_or(&[][..], Vec::as_slice);
            matches.insert(index, (recording, widen(&wanted, words, found)));
        }
    }
    let narrated: Vec<usize> = blocks
        .iter()
        .enumerate()
        .filter(|(_, block)| matches!(block, ScriptBlock::Narration { clip: Some(_), .. }))
        .map(|(index, _)| index)
        .collect();
    let mut at = 0;
    while at < narrated.len() {
        let Some(&here) = narrated.get(at) else { break };
        if matches.contains_key(&here) {
            at += 1;
            continue;
        }
        let mut to = at;
        while narrated
            .get(to + 1)
            .is_some_and(|next| !matches.contains_key(next))
        {
            to += 1;
        }
        let run: Vec<usize> = narrated
            .get(at..=to)
            .map(<[usize]>::to_vec)
            .unwrap_or_default();
        let prev = at
            .checked_sub(1)
            .and_then(|before| narrated.get(before))
            .and_then(|index| matches.get(index))
            .copied();
        let next = narrated
            .get(to + 1)
            .and_then(|index| matches.get(index))
            .copied();
        at = to + 1;
        let Some((recording, before)) = prev else {
            continue;
        };
        if next.is_some_and(|(other, _)| other != recording) {
            continue;
        }
        let words = heard
            .get(recording)
            .map_or(&[][..], |(_, words)| words.as_slice());
        let first = before.last + 1;
        let Some(last) = next.map_or(words.len().checked_sub(1), |(_, after)| {
            after.first.checked_sub(1)
        }) else {
            continue;
        };
        if last < first || last - first + 1 < 3 * run.len() {
            continue;
        }
        let sizes: Vec<usize> = run
            .iter()
            .map(|index| match blocks.get(*index) {
                Some(ScriptBlock::Narration { text, .. }) => words_of(text).len().max(1),
                _ => 1,
            })
            .collect();
        let total: usize = sizes.iter().sum();
        let (mut from, mut seen) = (first, 0);
        for (n, index) in run.iter().enumerate() {
            seen += sizes.get(n).copied().unwrap_or(1);
            let mut until = last;
            if n + 1 < run.len() {
                let span = last - first + 1;
                #[allow(
                    clippy::cast_precision_loss,
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss
                )]
                let aim = first + ((span * seen) as f64 / total as f64).round() as usize - 1;
                #[allow(
                    clippy::cast_precision_loss,
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss
                )]
                let reach = ((span as f64 * 0.15).round() as usize).max(2);
                let gap = |k: usize| {
                    words.get(k + 1).map_or(0.0, |word| word.start)
                        - words.get(k).map_or(0.0, |word| word.end)
                };
                let mut best = aim;
                for k in (from + 2).max(aim.saturating_sub(reach))
                    ..=(last.saturating_sub(3)).min(aim + reach)
                {
                    if gap(k) > gap(best) {
                        best = k;
                    }
                }
                until = best.max(from + 2).min(last.saturating_sub(3));
            }
            matches.insert(
                *index,
                (
                    recording,
                    Found {
                        first: from,
                        last: until,
                        matched: until + 1 - from.min(until + 1),
                    },
                ),
            );
            by_order.insert(*index);
            from = until + 1;
        }
    }
    (matches, by_order)
}

// ------------------------------------------------------------------------------------------------- the cut-ins

/// Each cut-in's state: voiced, missing (an untouched import card, or one `add_cut_in` placed), or for review (a
/// cut-in or voice-over changed on purpose, left alone).
pub fn narration_recovery(project: &Project) -> Vec<Value> {
    let fps = project.fps();
    let card_length = js_round(crate::script_layout::CUT_IN_SECONDS * fps);
    let locked = |track: &str| project.track(track).is_some_and(|track| track.locked);
    let mut number = 0;
    let mut out = Vec::new();
    for block in project.script.iter().flat_map(|script| &script.blocks) {
        let ScriptBlock::Narration {
            text,
            clip,
            voiceover,
            notes,
            ..
        } = block
        else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        number += 1;
        let card = clip.as_ref().and_then(|id| project.clip(id));
        if voiceover
            .as_ref()
            .and_then(|id| project.clip(id))
            .is_some_and(|clip| matches!(clip.content, ClipContent::Audio { .. }))
        {
            out.push(json!({"cut_in": number, "clip": clip, "state": "placed"}));
            continue;
        }
        let untouched = voiceover.is_none()
            && card.is_some_and(|card| {
                let ClipContent::Solid { fill, .. } = &card.content else {
                    return false;
                };
                let black = fill.0 == [0.0, 0.0, 0.0, 1.0];
                let named = card.name.as_deref().is_some_and(|name| {
                    name.strip_prefix("Cut-in ")
                        .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|char| char.is_ascii_digit()))
                });
                let Some(link) = card.link.as_ref() else {
                    return false;
                };
                named
                    && black
                    && card.duration == card_length
                    && !locked(&card.track)
                    && project.clips.iter().any(|other| {
                        other.link.as_ref() == Some(link)
                            && matches!(&other.content, ClipContent::Text { text: words, .. } if words == text)
                    })
                    && !project
                        .clips
                        .iter()
                        .any(|other| other.link.as_ref() == Some(link) && locked(&other.track))
                    && !project.clips.iter().any(|other| {
                        other.id != card.id
                            && other.link.as_ref() != Some(link)
                            && other.start < card.end()
                            && other.end() > card.start
                            && (project.track(&other.track).is_some_and(|track| track.kind == TrackKind::Video)
                                || is_voiceover(project, other)
                                || match &other.content {
                                    ClipContent::Audio { media, .. } => project.media(media).is_some_and(|media| {
                                        media.kind == MediaKind::Audio && media.library.is_none()
                                    }),
                                    _ => false,
                                })
                    })
            });
        let added = voiceover.is_none()
            && card.is_some_and(|card| matches!(card.content, ClipContent::Solid { .. }))
            && notes
                .iter()
                .any(|note| note == crate::script_layout::ADDED_CUT_IN);
        let mut line = json!({"cut_in": number, "state": if untouched || added { "missing" } else { "review" }});
        if let (Some(card), Some(fields)) = (card, line.as_object_mut()) {
            fields.insert("clip".to_owned(), json!(card.id));
        }
        if !untouched && !added {
            if let Some(fields) = line.as_object_mut() {
                fields.insert("why".to_owned(), json!("Removed or edited cut-in/voice-over: preserve it and inspect before changing."));
            }
        }
        out.push(line);
    }
    out
}

/// Whether a laid-out script still has cut-ins the import never voiced.
pub fn unvoiced(project: &Project) -> bool {
    crate::project_script::laid_out(project)
        && narration_recovery(project)
            .iter()
            .any(|line| line.get("state").and_then(Value::as_str) == Some("missing"))
}

/// Media the script's narration already plays as voice-overs.
fn placed_voiceovers(project: &Project) -> Vec<String> {
    project
        .script
        .iter()
        .flat_map(|script| &script.blocks)
        .filter_map(|block| match block {
            ScriptBlock::Narration {
                voiceover: Some(id),
                ..
            } => project.clip(id).and_then(Clip::media_id).map(str::to_owned),
            _ => None,
        })
        .collect()
}

/// The audio track voice-overs go on: where they are already, else a new one.
fn voiceover_track(project: &mut Project) -> String {
    let before = project
        .script
        .iter()
        .flat_map(|script| &script.blocks)
        .find_map(|block| match block {
            ScriptBlock::Narration {
                voiceover: Some(id),
                ..
            } => project.clip(id).map(|clip| clip.track.clone()),
            _ => None,
        })
        .filter(|track| project.track(track).is_some());
    before.unwrap_or_else(|| project.add_track(TrackKind::Audio))
}

/// Lays `length` frames of `media` from `from` seconds on the cut-in card `card` (block `index`): the card and what's
/// linked to it take the voice-over's length and a breath either side, everything after moves on, the old
/// voice-over goes. The new clip's id and how many frames longer the cut-in got.
fn lay(
    project: &mut Project,
    index: usize,
    card: &str,
    media: &str,
    from: f64,
    length: i64,
    track: &str,
) -> Option<(String, i64)> {
    let found = project.clip(card)?.clone();
    let fps = project.fps();
    let room = js_round(NARRATION_ROOM * fps);
    let spans = length + 2 * room;
    let delta = spans - found.duration;
    let old_end = found.end();
    let old = project
        .script
        .as_ref()
        .and_then(|script| script.blocks.get(index))
        .and_then(|block| match block {
            ScriptBlock::Narration { voiceover, .. } => voiceover.clone(),
            ScriptBlock::Footage { .. } => None,
        });
    if let Some(old) = &old {
        project.clips.retain(|clip| &clip.id != old);
    }
    for other in &mut project.clips {
        let partner = other.id == found.id || (found.link.is_some() && other.link == found.link);
        if partner {
            other.duration = spans;
        } else if other.start >= old_end
            || (other.start > found.start && crate::script_layout::marks_cut(other, old_end))
        {
            other.start += delta;
        }
    }
    for segment in &mut project.segments {
        if segment.start >= old_end {
            segment.start += delta;
        }
        if segment.end >= old_end {
            segment.end += delta;
        }
    }
    for marker in &mut project.markers {
        if marker.frame >= old_end {
            marker.frame += delta;
        }
    }
    if let Some(mark) = project.mark_out.as_mut().filter(|mark| **mark >= old_end) {
        *mark += delta;
    }
    // A voice polished in this edit stays polished in the takes placed after it.
    let voice = project.clips.iter().find_map(|clip| match &clip.content {
        ClipContent::Audio {
            voice: Some(voice), ..
        } if is_voiceover(project, clip) => Some(*voice),
        _ => None,
    });
    let id = project.fresh_id("c");
    let mut placed = crate::script_layout::clip(
        json!({"id": id, "track": track, "start": found.start + room, "duration": length, "color": "green", "name": "Voice-over", "type": "audio", "media": media, "source_in": from, "speed": 1, "volume_db": 0}),
    )?;
    if let ClipContent::Audio { voice: own, .. } = &mut placed.content {
        *own = voice;
    }
    project.clips.push(placed);
    if let Some(ScriptBlock::Narration { voiceover, .. }) = project
        .script
        .as_mut()
        .and_then(|script| script.blocks.get_mut(index))
    {
        *voiceover = Some(id.clone());
    }
    Some((id, delta))
}

/// The block index and card of each cut-in by its number (from 1).
fn cut_ins(project: &Project) -> Vec<(usize, Option<String>, String)> {
    project
        .script
        .iter()
        .flat_map(|script| &script.blocks)
        .enumerate()
        .filter_map(|(index, block)| match block {
            ScriptBlock::Narration { text, clip, .. } if !text.trim().is_empty() => {
                Some((index, clip.clone(), text.clone()))
            }
            _ => None,
        })
        .collect()
}

fn preview(text: &str) -> String {
    text.split_whitespace()
        .take(8)
        .collect::<Vec<_>>()
        .join(" ")
}

// ------------------------------------------------------------------------------------------------- recordings

pub(crate) fn is_stand_in(media: &edit_core::Media) -> bool {
    media.name.contains(STAND_IN)
}

/// A recording's words: its transcript, heard first when it has none (waited for up to `WORDS_WAIT`).
async fn words_of_media(app: &Arc<App>, media: &edit_core::Media) -> Result<Vec<Word>, String> {
    if let Some(found) = crate::hearing::transcript_of(app, &media.path) {
        return Ok(found.words);
    }
    crate::hearing::transcribe(
        app,
        &media.path,
        media.has_audio || media.kind == MediaKind::Audio,
        &[],
        false,
        true,
    );
    let began = Instant::now();
    let most = *WORDS_WAIT.lock();
    loop {
        if let Some(found) = crate::hearing::transcript_of(app, &media.path) {
            return Ok(found.words);
        }
        let status = app.media.status(&media.path);
        if status.transcript == crate::media::Stage::Failed {
            return Err(format!(
                "{} couldn't be heard: {}",
                media.name,
                status.transcript_error.unwrap_or_default()
            ));
        }
        if began.elapsed() >= most {
            return Err(format!(
                "{}'s words aren't in yet: place it again in a minute",
                media.name
            ));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Places recordings on the cut-ins they read: `given` media, or the audio that isn't on the timeline yet (and the
/// recordings placed before, to place again). Placing again replaces what it placed.
pub async fn place(app: &Arc<App>, id: &str, given: Option<Vec<String>>) -> Result<Value, String> {
    place_recordings(app, id, given, false).await
}

fn can_place_chat_recording(project: &Project) -> bool {
    let has_cut_ins = project
        .script
        .iter()
        .flat_map(|script| &script.blocks)
        .any(|block| matches!(block, ScriptBlock::Narration { clip: Some(id), .. } if project.clip(id).is_some()));
    has_cut_ins
        && placed_voiceovers(project)
            .iter()
            .all(|id| project.media(id).is_some_and(is_stand_in))
}

/// A recording dropped in the editor chat fills its cut-ins as soon as the audio lands.
pub(crate) async fn place_chat_recording(
    app: &Arc<App>,
    id: &str,
    media: String,
) -> Result<(), String> {
    let Some(live) = app.store.get(id) else {
        return Ok(());
    };
    if crate::script_import::narration_of(app, &live.project) != "recording"
        || !can_place_chat_recording(&live.project)
        || !live
            .project
            .media(&media)
            .is_some_and(|item| item.kind == MediaKind::Audio)
    {
        return Ok(());
    }
    place_recordings(app, id, Some(vec![media]), true).await?;
    Ok(())
}

async fn place_recordings(
    app: &Arc<App>,
    id: &str,
    given: Option<Vec<String>>,
    from_chat: bool,
) -> Result<Value, String> {
    let live = app.store.get(id).ok_or("no such project")?;
    let project = &live.project;
    let mut recordings: Vec<edit_core::Media> = match &given {
        Some(ids) => ids
            .iter()
            .map(|media| {
                project
                    .media(media)
                    .cloned()
                    .ok_or_else(|| format!("no media {media}"))
            })
            .collect::<Result<_, _>>()?,
        None => {
            let placed = placed_voiceovers(project);
            let all: Vec<edit_core::Media> = project
                .media
                .iter()
                .filter(|media| {
                    media.kind == MediaKind::Audio
                        && media.library.is_none()
                        && (placed.contains(&media.id)
                            || !project
                                .clips
                                .iter()
                                .any(|clip| clip.media_id() == Some(media.id.as_str())))
                })
                .cloned()
                .collect();
            // Edit's own stand-in takes read the script word for word: with the team's recording there, they stand aside.
            let real: Vec<edit_core::Media> = all
                .iter()
                .filter(|media| !is_stand_in(media))
                .cloned()
                .collect();
            if real.is_empty() {
                all
            } else {
                real
            }
        }
    };
    recordings.dedup_by(|a, b| a.id == b.id);
    if recordings.is_empty() {
        return Err("no voice-over recordings: import the audio first".to_owned());
    }
    let mut heard: Vec<(String, Vec<Word>)> = Vec::new();
    for media in &recordings {
        heard.push((media.id.clone(), words_of_media(app, media).await?));
    }
    let given_by_hand = given.is_some();
    let (_, report) = app.store.update(id, "agent", move |project| {
        // The transcript can take a while. Another upload or an edit may have
        // supplied a real voice-over by the time this recording can be placed.
        if from_chat && !can_place_chat_recording(project) {
            return Ok(Vec::new());
        }
        let fps = project.fps();
        let blocks = project.script.as_ref().map(|script| script.blocks.clone()).unwrap_or_default();
        let (matches, by_order) = readings(&blocks, &heard);
        if from_chat && matches.is_empty() {
            return Ok(Vec::new());
        }
        let track = voiceover_track(project);
        let mut report = Vec::new();
        for (index, block) in blocks.iter().enumerate() {
            let ScriptBlock::Narration { text, clip: Some(card), voiceover: prior, .. } = block else {
                continue;
            };
            if project.clip(card).is_none() {
                continue;
            }
            let shown = preview(text);
            let prior_media = prior.as_ref().and_then(|id| project.clip(id)).and_then(Clip::media_id).and_then(|media| project.media(media));
            let stand_in = prior_media.is_some_and(is_stand_in);
            let unread = |project: &mut Project, report: &mut Vec<Value>| {
                let keep = (given_by_hand || stand_in) && prior.as_ref().is_some_and(|id| project.clip(id).is_some());
                if keep {
                    report.push(json!({"cut_in": shown, "kept": prior, "why": if stand_in { "the recording doesn't read it: it stays on the stand-in voice" } else { "the recordings given don't read it: its voice-over stays" }}));
                } else {
                    if let Some(old) = prior {
                        project.clips.retain(|clip| &clip.id != old);
                    }
                    if let Some(ScriptBlock::Narration { voiceover, .. }) = project.script.as_mut().and_then(|script| script.blocks.get_mut(index)) {
                        *voiceover = None;
                    }
                    report.push(json!({"cut_in": shown, "placed": false, "why": "its words weren't found in the recordings"}));
                }
            };
            let Some((recording, found)) = matches.get(&index).copied() else {
                unread(project, &mut report);
                continue;
            };
            let Some((media_id, words)) = heard.get(recording) else { continue };
            let (Some(first), Some(last)) = (words.get(found.first), words.get(found.last)) else {
                unread(project, &mut report);
                continue;
            };
            let ending = found.first.checked_sub(1).and_then(|at| words.get(at)).map(|word| word.end);
            let starting = words.get(found.last + 1).map(|word| word.start);
            let from = (first.start - LEAD).max(ending.map_or(0.0, |end| (end + first.start) / 2.0)).max(0.0);
            let duration = recordings.iter().find(|media| &media.id == media_id).map_or(0.0, |media| media.duration);
            let to = (last.end + TAIL).min(duration).min(starting.map_or(f64::MAX, |start| (last.end + start) / 2.0));
            #[allow(clippy::cast_possible_truncation)]
            let available = ((duration - from) * fps + 1e-7).floor() as i64;
            if available < 1 {
                unread(project, &mut report);
                continue;
            }
            let length = available.min(js_round((to - from) * fps).max(1));
            let Some((clip, delta)) = lay(project, index, card, media_id, from, length, &track) else {
                continue;
            };
            let at = project.clip(card).map_or(0, |card| card.start);
            #[allow(clippy::cast_precision_loss)]
            report.push(json!({
                "at_seconds": at as f64 / fps,
                "clip": clip,
                "cut_in": shown,
                "cut_in_frames_longer": delta,
                "heard": format!("{} … {}", first.text, last.text),
                "media": media_id,
                "placed": true,
                "seconds": round2(length as f64 / fps),
                "words_matched": if by_order.contains(&index) { "by order: the recording between the readings either side".to_owned() } else { format!("{}/{}", found.matched, words_of(text).len()) },
            }));
        }
        Ok(report)
    })?;
    Ok(json!(report))
}

// ------------------------------------------------------------------------------------------------- Edit's own voice

/// The voice-over project of `lines` for video project `project` (found again by its lines, else made in the
/// project's voice: its channel's narrator, else its style's).
async fn for_project(
    app: &Arc<App>,
    project: &Project,
    name: &str,
    lines: &[(String, Option<String>)],
    case: Option<&str>,
) -> Result<VoiceProject, String> {
    let voices = Voices::of(app);
    let wanted = crate::channels::voice_of(app, project).await;
    let found = voices.list().into_iter().find(|own| {
        own.source.as_deref() == Some(project.id.as_str())
            && case.map_or_else(
                || {
                    !own.lines
                        .first()
                        .is_some_and(|line| line.label.as_deref() == Some("Added case line 1"))
                },
                |case| own.name.ends_with(case),
            )
            && own.lines.len() == lines.len()
            && own
                .lines
                .iter()
                .zip(lines)
                .all(|(line, (text, _))| &line.text == text)
    });
    let mut voice = match found {
        Some(found) => found,
        None => voices.create(name, Some(&project.id), lines, wanted.as_deref())?,
    };
    // A channel's narrator speaks its edits from now on.
    if project.channel.is_some() {
        if let Some(wanted) = wanted.as_deref() {
            if crate::voice::speak_in(&mut voice, wanted) {
                voices.save(&mut voice)?;
            }
        }
    }
    if voice.voice.voice_id.is_none() {
        voice.voice.voice_id = Some(crate::voice::HOUSE_VOICE.to_owned());
        voices.save(&mut voice)?;
    }
    Ok(voice)
}

/// Speaks the script's cut-ins the import left unvoiced (all of them, unless `missing_only`) and lays each take on
/// its cut-in. Held narration pays for nothing.
pub async fn generate(app: &Arc<App>, id: &str, missing_only: bool) -> Result<Value, String> {
    generate_for(app, id, missing_only, None).await
}

// A take can arrive after another edit. Never swap it onto a different
// narration, a moved clip, or a project reassigned to another channel.
fn unchanged_cut(project: &Project, expected: &Project) -> Result<(), String> {
    if project.script != expected.script
        || project.channel != expected.channel
        || project.clips != expected.clips
    {
        return Err(
            "The edit changed while preparing the narration. Its cut was left alone.".into(),
        );
    }
    Ok(())
}

// Recheck after each await in a batch before authorizing another take.
fn can_speak(app: &App, id: &str, expected: &Project) -> Result<(), String> {
    if let Some(reason) = app.store.unavailable(id) {
        return Err(reason);
    }
    let live = app.store.get(id).ok_or("no such project")?;
    unchanged_cut(&live.project, expected)?;
    if crate::project_script::held_for(app.store.home(), &live.project).is_some() {
        return Err("Narration is held for approval.".into());
    }
    Ok(())
}

fn lines_to_speak(
    state: &[Value],
    missing_only: bool,
    selected: Option<&HashSet<String>>,
) -> HashSet<usize> {
    state
        .iter()
        .filter(|line| {
            selected.is_none_or(|cards| {
                line.get("clip")
                    .and_then(Value::as_str)
                    .is_some_and(|id| cards.contains(id))
            })
        })
        .filter(|line| {
            !missing_only || line.get("state").and_then(Value::as_str) == Some("missing")
        })
        .filter_map(|line| line.get("cut_in").and_then(Value::as_u64))
        .filter_map(|number| usize::try_from(number).ok())
        .collect()
}

pub(crate) async fn generate_for(
    app: &Arc<App>,
    id: &str,
    missing_only: bool,
    selected: Option<(&Project, &HashSet<String>)>,
) -> Result<Value, String> {
    generate_selected(app, id, missing_only, selected, None).await
}

// Dec 18: inserting a case voiced unvoiced cut-ins from the rest of the compilation.
pub async fn generate_case(app: &Arc<App>, id: &str, request: &str) -> Result<Value, String> {
    generate_selected(app, id, true, None, Some(request)).await
}

fn case_cut_ins(project: &Project, request: &str) -> Result<Vec<usize>, String> {
    let tag = format!("{}{request}", crate::script_layout::CASE);
    let blocks = project
        .script
        .iter()
        .flat_map(|script| &script.blocks)
        .collect::<Vec<_>>();
    cut_ins(project)
        .iter()
        .enumerate()
        .filter_map(|(number, (index, card, _))| {
            let ScriptBlock::Narration {
                notes, voiceover, ..
            } = blocks.get(*index)?
            else {
                return None;
            };
            notes.contains(&tag).then(|| {
                if !card
                    .iter()
                    .chain(voiceover)
                    .any(|id| project.clip(id).is_some())
                {
                    return Err("Lay out the new case's cut-ins before voicing them.".into());
                }
                Ok(number + 1)
            })
        })
        .collect()
}

async fn generate_selected(
    app: &Arc<App>,
    id: &str,
    missing_only: bool,
    selected: Option<(&Project, &HashSet<String>)>,
    case: Option<&str>,
) -> Result<Value, String> {
    let live = app.store.get(id).ok_or("no such project")?;
    if let Some((expected, _)) = selected {
        unchanged_cut(&live.project, expected)?;
    }
    if crate::project_script::held_for(app.store.home(), &live.project).is_some() {
        return Ok(json!({"media": [], "narration_held": true}));
    }
    let mut lines = crate::script_layout::narration_lines(&live.project);
    let targets = if let Some(case) = case {
        let targets = case_cut_ins(&live.project, case)?;
        lines = targets
            .iter()
            .filter_map(|number| lines.get(number - 1))
            .enumerate()
            .map(|(index, (text, _))| {
                (text.clone(), Some(format!("Added case line {}", index + 1)))
            })
            .collect();
        targets
    } else {
        (1..=lines.len()).collect()
    };
    if lines.is_empty() {
        return Ok(json!({"media": []}));
    }
    let state = narration_recovery(&live.project);
    let numbers = lines_to_speak(&state, missing_only, selected.map(|(_, cards)| cards));
    if !targets.iter().any(|number| numbers.contains(number)) {
        return Ok(json!({"media": [], "narration": state}));
    }
    can_speak(app, id, &live.project)?;
    let suffix = case.map(|request| format!("(case {request})"));
    let name = format!(
        "{} {}",
        live.project.name,
        suffix.as_deref().unwrap_or("(voice-over)")
    );
    let voice = for_project(app, &live.project, &name, &lines, suffix.as_deref()).await?;
    let voices = Voices::of(app);
    // One at a time, in order: each line carries on from the one before.
    for (index, line) in voice.lines.iter().enumerate() {
        if targets
            .get(index)
            .is_some_and(|number| numbers.contains(number))
            && line.chosen.is_none()
        {
            can_speak(app, id, &live.project)?;
            voices.generate(app, &voice.id, &line.id).await?;
        }
    }
    can_speak(app, id, &live.project)?;
    let report = send(app, &voice.id, id, &numbers, &targets, &live.project).await?;
    let now = app
        .store
        .get(id)
        .map(|live| narration_recovery(&live.project))
        .unwrap_or_default();
    Ok(json!({"result": report, "narration": now}))
}

/// Puts a voice-over's chosen takes for cut-ins `numbers` into project `id` and lays each on its cut-in.
async fn send(
    app: &Arc<App>,
    voice_id: &str,
    id: &str,
    numbers: &HashSet<usize>,
    targets: &[usize],
    expected: &Project,
) -> Result<Value, String> {
    let voices = Voices::of(app);
    let voice = voices.get(voice_id)?;
    let dir = app.store.uploads_dir(id).join("voice-over");
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let stand_in = crate::script_import::narration_of(app, expected) == "recording";
    let mut takes: Vec<(usize, String)> = Vec::new();
    for (index, line) in voice.lines.iter().enumerate() {
        let Some(&number) = targets.get(index) else {
            continue;
        };
        let Some(chosen) = line.chosen.as_ref().filter(|_| numbers.contains(&number)) else {
            continue;
        };
        let Ok(path) = voices.take_path(voice_id, chosen) else {
            continue;
        };
        if !path.is_file() {
            continue;
        }
        let name = if stand_in {
            format!("{} {STAND_IN}{number}", expected.name)
        } else {
            let label = line
                .label
                .clone()
                .unwrap_or_else(|| format!("Line {}", index + 1));
            format!("{} - {label}", voice.name)
        };
        let file = dir.join(format!("{} ({chosen}).mp3", name.replace(['/', '\\'], "-")));
        std::fs::copy(&path, &file).map_err(|error| error.to_string())?;
        takes.push((number, file.to_string_lossy().into_owned()));
    }
    if takes.is_empty() {
        return Err("No lines have a chosen take yet.".to_owned());
    }
    let paths: Vec<String> = takes.iter().map(|(_, path)| path.clone()).collect();
    let imported = {
        let (app, id) = (Arc::clone(app), id.to_owned());
        tokio::task::spawn_blocking(move || {
            crate::import::import_paths(&app, &id, &paths, false, "voice")
        })
        .await
        .map_err(|error| error.to_string())??
    };
    if imported.added.is_empty() {
        return Err(format!(
            "Couldn't import the takes: {}",
            imported.errors.join("; ")
        ));
    }
    // Each take by the file it came from.
    let by_path: HashMap<String, usize> = takes
        .iter()
        .map(|(number, path)| (path.clone(), *number))
        .collect();
    let added = imported.added.clone();
    let (_, report) = app.store.update(id, "voice", move |project| {
        unchanged_cut(project, expected)?;
        let fps = project.fps();
        let cut_ins = cut_ins(project);
        let track = voiceover_track(project);
        let mut report = Vec::new();
        for media_id in &added {
            let Some(media) = project.media(media_id).cloned() else { continue };
            let number = std::fs::canonicalize(&media.path)
                .ok()
                .and_then(|path| by_path.iter().find(|(given, _)| std::fs::canonicalize(given).ok().as_ref() == Some(&path)).map(|(_, number)| *number))
                .or_else(|| by_path.iter().find(|(given, _)| given.ends_with(&media.name)).map(|(_, number)| *number));
            let Some(number) = number else { continue };
            let Some((index, Some(card), text)) = cut_ins.get(number - 1).cloned() else { continue };
            let length = js_round(media.duration * fps).max(1);
            if let Some((clip, delta)) = lay(project, index, &card, &media.id, 0.0, length, &track) {
                #[allow(clippy::cast_precision_loss)]
                report.push(json!({"cut_in": number, "clip": clip, "media": media.id, "placed": true, "seconds": round2(length as f64 / fps), "cut_in_frames_longer": delta, "words": preview(&text)}));
            }
        }
        Ok(report)
    })?;
    if app
        .store
        .get(id)
        .is_some_and(|live| !unvoiced(&live.project))
    {
        voiced(app, id);
    }
    diag::info(
        "voice",
        &format!(
            "{id}: {} voice-over takes laid on their cut-ins",
            imported.added.len()
        ),
    );
    Ok(json!({"media": imported.added, "report": report, "errors": imported.errors}))
}

/// Every take came in and was placed: a voice-over line the import kept as failed or waiting is said done.
pub fn voiced(app: &App, id: &str) {
    let Some(mut job) = app.project_scripts.get(id) else {
        return;
    };
    let Some(after) = job.get_mut("after").and_then(Value::as_array_mut) else {
        return;
    };
    let mut changed = false;
    for line in after.iter_mut() {
        if line.get("step").and_then(Value::as_str) == Some("voiceover")
            && matches!(
                line.get("state").and_then(Value::as_str),
                Some("failed" | "waiting")
            )
        {
            *line = json!({"step": "voiceover", "state": "done"});
            changed = true;
        }
    }
    if changed {
        app.project_scripts.set(id, job);
    }
}

/// Speaks cut-in `cut_in` (from 1) again, with `text` when given, and puts the new take in place of its voice-over,
/// played at the speed that fits the cut-in as it is (nothing else moves); `stretch` lets a take too far from it
/// play as it is, the time at the cut-in's end opening or closing to it.
pub async fn revoice(
    app: &Arc<App>,
    id: &str,
    cut_in: usize,
    text: Option<&str>,
    stretch: bool,
) -> Result<Value, String> {
    revoice_for(app, id, cut_in, text, stretch, None).await
}

pub(crate) async fn revoice_for(
    app: &Arc<App>,
    id: &str,
    cut_in: usize,
    text: Option<&str>,
    stretch: bool,
    expected: Option<&Project>,
) -> Result<Value, String> {
    let live = app.store.get(id).ok_or("no such project")?;
    if let Some(expected) = expected {
        unchanged_cut(&live.project, expected)?;
    }
    if crate::project_script::held_for(app.store.home(), &live.project).is_some() {
        return Err("Narration is held for approval.".into());
    }
    let all = cut_ins(&live.project);
    let (_, _, written) = all
        .get(cut_in.wrapping_sub(1))
        .cloned()
        .ok_or_else(|| format!("there's no cut-in {cut_in} (the script has {})", all.len()))?;
    let placed = live
        .project
        .script
        .iter()
        .flat_map(|script| &script.blocks)
        .filter(
            |block| matches!(block, ScriptBlock::Narration { text, .. } if !text.trim().is_empty()),
        )
        .nth(cut_in - 1)
        .and_then(|block| match block {
            ScriptBlock::Narration {
                voiceover: Some(clip),
                ..
            } => live.project.clip(clip).cloned(),
            _ => None,
        })
        .filter(|clip| matches!(clip.content, ClipContent::Audio { .. }))
        .ok_or_else(|| {
            format!("cut-in {cut_in} has no voice-over placed yet: place_voiceovers first")
        })?;
    let words = text.unwrap_or(&written).trim().to_owned();
    if words.is_empty() {
        return Err("text is empty".to_owned());
    }
    let label = format!("Cut-in {cut_in}");
    let voices = Voices::of(app);
    let lines = crate::script_layout::narration_lines(&live.project);
    let mut voice = match voices
        .list()
        .into_iter()
        .filter(|own| {
            own.source.as_deref() == Some(id)
                && own
                    .lines
                    .iter()
                    .any(|line| line.label.as_deref() == Some(label.as_str()))
        })
        .max_by_key(|own| own.modified_ms)
    {
        Some(found) => found,
        None => {
            for_project(
                app,
                &live.project,
                &format!("{} (voice-over)", live.project.name),
                &lines,
                None,
            )
            .await?
        }
    };
    let line_id = {
        let line = voice
            .lines
            .iter_mut()
            .find(|line| line.label.as_deref() == Some(label.as_str()))
            .ok_or_else(|| format!("the voice-over has no line for {label}"))?;
        line.text.clone_from(&words);
        line.id.clone()
    };
    voices.save(&mut voice)?;
    can_speak(app, id, &live.project)?;
    let spoken = voices.generate(app, &voice.id, &line_id).await?;
    can_speak(app, id, &live.project)?;
    let take = spoken
        .lines
        .iter()
        .find(|line| line.id == line_id)
        .and_then(|line| line.chosen.clone())
        .ok_or("the line wasn't spoken")?;
    let dir = app.store.uploads_dir(id).join("voice-over");
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let file = dir.join(format!(
        "{} - {label} ({take}).mp3",
        voice.name.replace(['/', '\\'], "-")
    ));
    std::fs::copy(voices.take_path(&voice.id, &take)?, &file).map_err(|error| error.to_string())?;
    let imported = {
        let (app, id, path) = (
            Arc::clone(app),
            id.to_owned(),
            file.to_string_lossy().into_owned(),
        );
        tokio::task::spawn_blocking(move || {
            crate::import::import_paths(&app, &id, &[path], false, "voice")
        })
        .await
        .map_err(|error| error.to_string())??
    };
    let media_id = imported
        .added
        .first()
        .cloned()
        .ok_or_else(|| format!("Couldn't import the take: {}", imported.errors.join("; ")))?;
    let placed_id = placed.id.clone();
    let (saved, report) = app.store.update(id, "agent", move |project| {
        unchanged_cut(project, &live.project)?;
        let fps = project.fps();
        let media = project.media(&media_id).cloned().ok_or("the voice-over changed while the take was spoken")?;
        let clip = project.clip(&placed_id).cloned().ok_or("the voice-over changed while the take was spoken")?;
        #[allow(clippy::cast_precision_loss)]
        let seconds = clip.duration as f64 / fps;
        let mut speed = media.duration / seconds;
        if speed < REVOICE_SPEEDS.0 || speed > REVOICE_SPEEDS.1 {
            if !stretch {
                return Err(format!("the new take is {:.1} s and the cut-in {seconds:.1} s: too far apart to fit by speed; reword it nearer the old length (the take is media {media_id})", media.duration));
            }
            let frames = js_round(media.duration * fps).max(1);
            let end = clip.end();
            if frames > clip.duration {
                crate::script_layout::insert_time(project, end, frames - clip.duration);
                // What ends with the cut-in plays on with it.
                for other in &mut project.clips {
                    if other.start >= clip.start && other.end() == end && other.id != clip.id {
                        other.duration += frames - clip.duration;
                    }
                }
                if let Some(own) = project.clips.iter_mut().find(|own| own.id == clip.id) {
                    own.duration = frames;
                }
            } else {
                edit_core::remove_time(project, end - (clip.duration - frames), end);
            }
            speed = 1.0;
        }
        let own = project.clips.iter_mut().find(|own| own.id == placed_id).ok_or("the voice-over changed while the take was spoken")?;
        if let ClipContent::Audio { media: played, source_in, speed: own_speed, mutes, lowered, .. } = &mut own.content {
            played.clone_from(&media_id);
            *source_in = 0.0;
            #[allow(clippy::cast_possible_truncation)]
            {
                *own_speed = f64::from(speed as f32);
            }
            mutes.clear();
            lowered.clear();
        }
        if let Some(ScriptBlock::Narration { text: written, .. }) = project
            .script
            .as_mut()
            .and_then(|script| script.blocks.iter_mut().filter(|block| matches!(block, ScriptBlock::Narration { text, .. } if !text.trim().is_empty())).nth(cut_in - 1))
        {
            written.clone_from(&words);
        }
        Ok(json!({"cut_in": cut_in, "clip": placed_id, "media": media_id, "take_seconds": round2(media.duration), "speed": (speed * 1000.0).round() / 1000.0, "text": words}))
    })?;
    let mut report = report;
    if let Some(fields) = report.as_object_mut() {
        fields.insert("rev".to_owned(), json!(saved.rev));
        fields.insert(
            "then".to_owned(),
            json!("run mute_house_words over the whole timeline (its mutes were cleared)"),
        );
    }
    Ok(report)
}

// ------------------------------------------------------------------------------------------------- pace

/// The voice-over clips playing in frames `[from, to)`, in order.
fn voiceovers_in(project: &Project, from: i64, to: i64) -> Vec<Clip> {
    let mut out: Vec<Clip> = project
        .clips
        .iter()
        .filter(|clip| clip.start < to && clip.end() > from && is_voiceover(project, clip))
        .cloned()
        .collect();
    out.sort_by_key(|clip| clip.start);
    out
}

/// The script's footage excerpts' sound playing in frames `[from, to)`, in order.
fn excerpts_in(project: &Project, from: i64, to: i64) -> Vec<Clip> {
    let placed: HashSet<&String> = project
        .script
        .iter()
        .flat_map(|script| &script.blocks)
        .filter_map(|block| match block {
            ScriptBlock::Footage {
                clip: Some(clip), ..
            } => Some(clip),
            _ => None,
        })
        .collect();
    let links: HashSet<&String> = project
        .clips
        .iter()
        .filter(|clip| placed.contains(&clip.id))
        .filter_map(|clip| clip.link.as_ref())
        .collect();
    let mut out: Vec<Clip> = project
        .clips
        .iter()
        .filter(|clip| {
            matches!(clip.content, ClipContent::Audio { .. })
                && clip.start < to
                && clip.end() > from
                && (placed.contains(&clip.id)
                    || clip.link.as_ref().is_some_and(|link| links.contains(link)))
        })
        .cloned()
        .collect();
    out.sort_by_key(|clip| clip.start);
    out
}

/// Plays the voice-overs between frames `from` and `to` `speed` times faster, everything over them squeezed to
/// match and the rest rippled: (the span sped, frames saved). Refuses a span with the footage's own sound in it.
pub fn speed_up(
    project: &mut Project,
    from: i64,
    to: i64,
    speed: f64,
) -> Result<(i64, i64, i64), String> {
    if !(1.01..=1.25).contains(&speed) {
        return Err("speed must be between 1.01 and 1.25 (1.04–1.08 is usual)".to_owned());
    }
    let clips = voiceovers_in(project, from, to);
    let (Some(first), Some(last)) = (
        clips.iter().map(|clip| clip.start).min(),
        clips.iter().map(Clip::end).max(),
    ) else {
        return Err("no voice-over plays in that span".to_owned());
    };
    let (start, end) = (from.max(first), to.min(last));
    let footage: Vec<String> = crate::subtitles::footage_sound(project, start, end)
        .iter()
        .map(|clip| clip.id.clone())
        .collect();
    if !footage.is_empty() {
        return Err(format!(
            "the footage's own sound plays in that span ({}); speed only a stretch that's voice-over",
            footage.join(", ")
        ));
    }
    let narration: HashSet<String> = voiceovers_in(project, start, end)
        .into_iter()
        .map(|clip| clip.id)
        .collect();
    let hold: HashSet<String> = project
        .clips
        .iter()
        .filter(|clip| {
            matches!(clip.content, ClipContent::Audio { .. }) && !narration.contains(&clip.id)
        })
        .map(|clip| clip.id.clone())
        .collect();
    let done = edit_core::speed_span_holding(project, start, end, speed, &hold);
    Ok((start, end, done.frames))
}

/// A silence between two words of a clip and the frames shortening it takes out (`[from, to)`).
#[derive(Clone, Debug)]
struct Pause {
    clip: String,
    between: (String, String),
    seconds: f64,
    from: i64,
    to: i64,
}

fn pauses(project: &Project, clip: &Clip, words: &[Word], max_pause: f64, keep: f64) -> Vec<Pause> {
    let ClipContent::Audio {
        source_in, speed, ..
    } = &clip.content
    else {
        return Vec::new();
    };
    let fps = project.fps();
    #[allow(clippy::cast_precision_loss)]
    let source_out = source_in + clip.duration as f64 / fps * speed;
    let mut heard: Vec<&Word> = words
        .iter()
        .filter(|word| {
            !word.text.trim().is_empty()
                && word.start >= source_in - 1e-6
                && word.end <= source_out + 1e-6
        })
        .collect();
    heard.sort_by(|a, b| a.start.total_cmp(&b.start));
    #[allow(clippy::cast_precision_loss)]
    let at = |seconds: f64| clip.start as f64 + (seconds - source_in) / speed * fps;
    let mut out = Vec::new();
    for pair in heard.windows(2) {
        let [before, after] = pair else { continue };
        let seconds = (after.start - before.end) / speed;
        if seconds <= max_pause {
            continue;
        }
        let half = keep / 2.0 * fps;
        #[allow(clippy::cast_possible_truncation)]
        let (from, to) = (
            (at(before.end) + half).ceil() as i64,
            (at(after.start) - half).floor() as i64,
        );
        if to > from {
            out.push(Pause {
                clip: clip.id.clone(),
                between: (before.text.trim().to_owned(), after.text.trim().to_owned()),
                seconds,
                from,
                to,
            });
        }
    }
    out
}

fn tighten_plan(
    project: &Project,
    words: &HashMap<String, Vec<Word>>,
    (from, to): (i64, i64),
    max_pause: f64,
    keep: f64,
    footage: bool,
) -> (Vec<Pause>, Vec<Pause>) {
    let (mut cut, mut left) = (Vec::new(), Vec::new());
    let clips = if footage {
        excerpts_in(project, from, to)
    } else {
        voiceovers_in(project, from, to)
    };
    for clip in clips {
        let Some(heard) = clip.media_id().and_then(|media| words.get(media)) else {
            continue;
        };
        for pause in pauses(project, &clip, heard, max_pause, keep) {
            if pause.from < from || pause.to > to {
                continue;
            }
            if footage || crate::subtitles::footage_sound(project, pause.from, pause.to).is_empty()
            {
                cut.push(pause);
            } else {
                left.push(pause);
            }
        }
    }
    (cut, left)
}

/// Shortens the long pauses in the voice-overs (or `footage`'s excerpts) between frames `span` to `keep` seconds,
/// rippling the timeline; `dry_run` only lists them.
pub async fn tighten(
    app: &Arc<App>,
    id: &str,
    span: (i64, i64),
    max_pause: f64,
    keep: f64,
    dry_run: bool,
    footage: bool,
) -> Result<Value, String> {
    let live = app.store.get(id).ok_or("no such project")?;
    let project = &live.project;
    let fps = project.fps();
    let clips = if footage {
        excerpts_in(project, span.0, span.1)
    } else {
        voiceovers_in(project, span.0, span.1)
    };
    if clips.is_empty() {
        return Err(if footage {
            "no source excerpt plays in that span"
        } else {
            "no voice-over plays in that span"
        }
        .to_owned());
    }
    let mut words: HashMap<String, Vec<Word>> = HashMap::new();
    for clip in &clips {
        let Some(media) = clip.media_id().and_then(|media| project.media(media)) else {
            continue;
        };
        if words.contains_key(&media.id) {
            continue;
        }
        words.insert(media.id.clone(), words_of_media(app, media).await?);
    }
    #[allow(clippy::cast_precision_loss)]
    let seconds = move |frames: i64| round2(frames as f64 / fps);
    let describe = move |pause: &Pause| json!({"at": seconds(pause.from), "between": format!("{} … {}", pause.between.0, pause.between.1), "clip": pause.clip, "pause": round2(pause.seconds), "removed": seconds(pause.to - pause.from)});
    let (cut, left, removed) = if dry_run {
        let (cut, left) = tighten_plan(project, &words, span, max_pause, keep, footage);
        let removed = cut.iter().map(|pause| pause.to - pause.from).sum();
        (cut, left, removed)
    } else {
        app.store
            .update(id, "agent", |project| {
                let (cut, left) = tighten_plan(project, &words, span, max_pause, keep, footage);
                let mut spans: Vec<(i64, i64)> =
                    cut.iter().map(|pause| (pause.from, pause.to)).collect();
                spans.sort_unstable();
                spans.dedup();
                let mut removed = 0;
                for (from, to) in spans.into_iter().rev() {
                    removed += edit_core::remove_time(project, from, to).frames;
                }
                Ok((cut, left, removed))
            })?
            .1
    };
    Ok(json!({
        "dry_run": dry_run,
        "left_alone": left.iter().map(describe).collect::<Vec<_>>(),
        "note": "times are where each pause was before any was taken out",
        "pauses": cut.iter().map(describe).collect::<Vec<_>>(),
        "removed_seconds": seconds(removed),
    }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn heard(text: &str) -> Vec<String> {
        words_of(text)
    }

    #[test]
    fn chat_recording_leaves_existing_narrator_takes_alone() {
        let mut project = Project::new("p".into(), "Test".into(), Default::default());
        project.script = Some(edit_core::Script {
            source: None,
            blocks: vec![],
        });
        assert!(!can_place_chat_recording(&project));
        let card = crate::script_layout::add_cut_in(&mut project, "A line to read.", 0).unwrap();
        assert!(can_place_chat_recording(&project));
        project.media.push(serde_json::from_value(json!({
            "id": "take", "name": "Test (voice-over) - Cut-in 1.mp3", "path": "/take.mp3",
            "kind": "audio", "duration": 2.0, "width": 0, "height": 0, "fps": 0, "has_audio": true,
        })).unwrap());
        let track = voiceover_track(&mut project);
        lay(&mut project, 0, &card, "take", 0.0, 15, &track).unwrap();
        assert!(can_place_chat_recording(&project));
        project.media.first_mut().unwrap().name = "narrator.mp3".to_owned();
        assert!(!can_place_chat_recording(&project));
    }

    #[test]
    fn new_cards_do_not_authorize_unrelated_missing_lines_or_stale_takes() {
        let mut p = Project::new(
            "p1".into(),
            "Test".into(),
            serde_json::from_value(json!({"width":1920,"height":1080,"fps":30,"ntsc":false}))
                .unwrap(),
        );
        p.script = Some(edit_core::Script {
            source: None,
            blocks: vec![],
        });
        crate::script_layout::add_cut_in(&mut p, "Old line.", 0).unwrap();
        let card = crate::script_layout::add_cut_in(&mut p, "New line.", 0).unwrap();
        let state = narration_recovery(&p);
        assert_eq!(lines_to_speak(&state, true, None), HashSet::from([1, 2]));
        assert_eq!(
            lines_to_speak(&state, true, Some(&HashSet::from([card]))),
            HashSet::from([1])
        );
        let mut newer = p.clone();
        newer.name = "Renamed".into();
        unchanged_cut(&newer, &p).unwrap();
        newer.clips.first_mut().unwrap().start += 1;
        assert!(unchanged_cut(&newer, &p).is_err());
        let mut newer = p.clone();
        newer.script.as_mut().unwrap().blocks.swap(0, 1);
        assert!(unchanged_cut(&newer, &p).is_err());
        let mut newer = p.clone();
        newer.channel = Some("other".into());
        assert!(unchanged_cut(&newer, &p).is_err());
    }

    #[test]
    fn compilation_case_selects_only_its_laid_out_lines() {
        let mut project = Project::new("p".into(), "Test".into(), Default::default());
        project.script = Some(edit_core::Script {
            source: None,
            blocks: vec![],
        });
        crate::script_layout::add_cut_in(&mut project, "Old line.", 0).unwrap();
        crate::script_layout::add_cut_in(&mut project, "Case line.", 0).unwrap();
        let block = project.script.as_mut().unwrap().blocks.first_mut().unwrap();
        if let ScriptBlock::Narration { notes, .. } = block {
            notes.push(format!("{}case-2", crate::script_layout::CASE));
        }
        assert_eq!(case_cut_ins(&project, "case-2").unwrap(), vec![1]);
        assert!(case_cut_ins(&project, "case-1").unwrap().is_empty());
        project.clips.clear();
        assert!(case_cut_ins(&project, "case-2").is_err());
    }

    #[test]
    fn a_reading_is_found_with_its_slips() {
        assert!(same("detectives", "detective"));
        assert!(!same("he", "she"));
        let found = find(
            &heard("Two weeks later the detectives came back"),
            &heard("so um two weeks later the detective came back and then"),
        )
        .unwrap();
        assert_eq!((found.first, found.last, found.matched), (2, 8, 7));
        assert_eq!(
            words_of("On-scene — he's here"),
            vec!["on", "scene", "hes", "here"]
        );
    }
}
