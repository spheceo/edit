//! The house rules the store keeps on every save (store.ts `update` and
//! `commit`), whoever made the change, a tool, the agent or a click:
//! - no subtitle takes two lines (one_line.ts): one that's new or changed and
//!   would wrap is split into one-line cues at the most natural break, timed
//!   by its words' own times, else by length, measured exactly as the
//!   renderer wraps it;
//! - what points at someone ends with their shot (pointers.ts): a callout or
//!   its spotlight ends at the first cut beneath it;
//! - nothing of ours is under a blur (project.ts `enforceAboveBlurs`);
//! - footage with cleaned strips shows them wherever it's cut in
//!   (clean_strips.ts), and the agent's clips never take a name kept for them
//!   (`reserved_refusal`);
//! - a sound trimmed past what's had its music removed plays its original
//!   (music_removed.ts);
//! - every footage sound's crossfade room comes from its file's words
//!   (sound_room.ts), read from the transcript in the media's cache folder.
//!
//! Each is a port of the TypeScript rule, number for number, so a project
//! saved by either server is laid out the same.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use edit_core::{
    BlurShape, CleanKind, Clip, ClipContent, Crop, Ease, Keyframe, Media, MediaKind, Project,
    SoundRoom, Track, TrackKind, Transform,
};
use edit_render::text::FontBook;
use parking_lot::Mutex;
use serde_json::Value;

/// Who saves as the agent (store.ts `AGENT_ORIGIN`).
pub const AGENT_ORIGIN: &str = "agent";

/// Why the agent's save may not stand (a name kept for the cleaned strips, a subtitle of ours over the footage's own),
/// for saves made as the agent; read before the rules lay their own.
pub fn reserved_refusal(before: Option<&Project>, after: &Project, origin: &str) -> Option<String> {
    if origin != AGENT_ORIGIN {
        return None;
    }
    reserved_name_refusal(before, after)
        .or_else(|| crate::burned_subtitles::refusal(before?, after))
}

/// Every rule, in store.ts's order, on `after` (in place). `cache`: the
/// home's cache folder, where a media's words are read from.
pub fn enforce(before: Option<&Project>, after: &mut Project, cache: &Path) {
    enforce_one_line(before, after);
    enforce_pointers(before, after);
    enforce_above_blurs(before, after);
    enforce_clean_strips(after);
    enforce_cleaned_sound(after);
    let mut read = |media: &Media| transcripts().words(&transcript_path(cache, media));
    enforce_sound_room(before, after, &mut read);
}

fn name_of(clip: &Clip) -> &str {
    clip.name.as_deref().unwrap_or("")
}

fn overlaps(a: &Clip, b: &Clip) -> bool {
    a.start < b.end() && b.start < a.end()
}

/// Where track `id` is in the stack (0: the bottom), -1 when it isn't there.
fn track_level(project: &Project, id: &str) -> i64 {
    project
        .tracks
        .iter()
        .position(|track| track.id == id)
        .and_then(|at| i64::try_from(at).ok())
        .unwrap_or(-1)
}

/// JavaScript's `Math.round`: halves go up.
fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

/// A string's length as JavaScript counts it (UTF-16 units).
fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn new_track(id: String) -> Track {
    Track {
        id,
        kind: TrackKind::Video,
        hidden: false,
        muted: false,
        locked: false,
        subtitles: false,
    }
}

pub(crate) fn hidden(project: &Project, track: &str) -> bool {
    project.track(track).is_some_and(|track| track.hidden)
}

// ---------------------------------------------------------------------------
// One line (one_line.ts)

/// How every subtitle's clip name starts (store.ts SUBTITLE_NAME).
const SUBTITLE_PREFIX: &str = "Subtitle · ";
/// The shortest a piece of a split subtitle is on screen (frames: ~0.5 s at 30 fps).
const MIN_PIECE_FRAMES: i64 = 15;

pub fn is_subtitle(clip: &Clip) -> bool {
    matches!(clip.content, ClipContent::Text { .. }) && name_of(clip).starts_with(SUBTITLE_PREFIX)
}

/// The fonts Edit draws with, as the renderer has them.
pub fn font_book() -> &'static FontBook {
    static BOOK: OnceLock<FontBook> = OnceLock::new();
    BOOK.get_or_init(|| {
        let mut book = FontBook::default();
        for (family, weight, file) in edit_render::text::BUNDLED_FONTS {
            if let Some(bytes) = edit_render::text::bundled_font_bytes(file) {
                let _ = book.add(family, *weight, bytes);
            }
        }
        book
    })
}

/// In capitals, letter for letter (edit-core eval.rs `capitals`).
fn capitals(text: &str) -> String {
    text.chars()
        .map(|c| {
            let mut upper = c.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(one), None) => one,
                _ => c,
            }
        })
        .collect()
}

/// What makes a subtitle's look on screen: a change to any is a change to check.
#[derive(Clone, PartialEq)]
struct Look {
    font: String,
    weight: u16,
    size: f32,
    tracking: f32,
    max_width: Option<f32>,
    uppercase: bool,
}

impl Look {
    fn of(clip: &Clip) -> Option<(Self, &str)> {
        let ClipContent::Text { text, style, .. } = &clip.content else {
            return None;
        };
        Some((
            Self {
                font: style.font.clone(),
                weight: style.weight,
                size: style.size,
                tracking: style.tracking,
                max_width: style.max_width,
                uppercase: style.uppercase,
            },
            text.as_str(),
        ))
    }

    /// The lines `text` takes on screen in this look (`textLines`).
    fn lines(&self, text: &str) -> Vec<String> {
        let shown = if self.uppercase {
            capitals(text)
        } else {
            text.to_owned()
        };
        edit_render::text::wrap_lines(
            font_book(),
            &self.font,
            self.weight,
            self.size,
            self.tracking,
            self.max_width,
            &shown,
        )
        .unwrap_or_else(|| vec![shown])
    }

    fn fits(&self, text: &str) -> bool {
        self.lines(text).len() <= 1
    }
}

/// The lines a text clip takes on screen (none for any other clip).
pub fn lines_of(clip: &Clip) -> Vec<String> {
    Look::of(clip).map_or_else(Vec::new, |(look, text)| look.lines(text))
}

/// How natural a break after `word` is: a sentence end, then a clause, then any.
fn break_score(word: &str) -> u8 {
    let bare = word.trim_end_matches(['"', '”', '’', ')']);
    match bare.chars().last() {
        Some('.' | '?' | '!' | '…') => 3,
        Some(',' | ';' | ':' | '—' | '–' | '-') => 2,
        _ => 1,
    }
}

/// The longest run from each word that fits on one line, and the fewest
/// pieces the rest needs from there (`None`: a word that fits nowhere).
struct Runs<'a> {
    look: &'a Look,
    words: &'a [&'a str],
    runs: HashMap<usize, usize>,
    counts: HashMap<usize, Option<usize>>,
}

impl Runs<'_> {
    fn run(&mut self, from: usize) -> usize {
        if let Some(end) = self.runs.get(&from) {
            return *end;
        }
        let mut end = from;
        while end < self.words.len()
            && self
                .look
                .fits(&self.words.get(from..=end).unwrap_or_default().join(" "))
        {
            end += 1;
        }
        self.runs.insert(from, end);
        end
    }

    fn fewest(&mut self, from: usize) -> Option<usize> {
        if from >= self.words.len() {
            return Some(0);
        }
        if let Some(count) = self.counts.get(&from) {
            return *count;
        }
        let end = self.run(from);
        let count = if end == from {
            None
        } else {
            self.fewest(end).map(|rest| rest + 1)
        };
        self.counts.insert(from, count);
        count
    }
}

/// `words` cut into the fewest pieces that each fit on one line, each cut at
/// the most natural break that still lets the rest fit; `None` when even one
/// word doesn't fit.
fn pieces<'a>(look: &Look, words: &[&'a str]) -> Option<Vec<Vec<&'a str>>> {
    let mut runs = Runs {
        look,
        words,
        runs: HashMap::new(),
        counts: HashMap::new(),
    };
    runs.fewest(0)?;
    let mut out = Vec::new();
    let mut at = 0;
    while at < words.len() {
        let end = runs.run(at);
        // Among the cuts that keep the fewest pieces, the most natural, the latest of equals.
        let mut cut = end;
        let mut best = 0;
        if end < words.len() {
            let target = runs.fewest(end);
            let mut index = end;
            while index > at {
                if runs.fewest(index) == target {
                    let score = break_score(words.get(index - 1).copied().unwrap_or(""));
                    if score > best {
                        best = score;
                        cut = index;
                    }
                }
                index -= 1;
            }
        }
        if cut <= at {
            return None;
        }
        out.push(words.get(at..cut).unwrap_or_default().to_vec());
        at = cut;
    }
    Some(out)
}

/// The two-line subtitle at `index` split into one-line cues (in place): the
/// first keeps its id, the rest follow it on its track. False when it fits,
/// or can't be split (a word wider than the box, or too short to share).
pub fn split_to_one_line(project: &mut Project, index: usize) -> bool {
    let Some(clip) = project.clips.get(index).cloned() else {
        return false;
    };
    let Some((look, text)) = Look::of(&clip) else {
        return false;
    };
    if look.lines(text).len() <= 1 {
        return false;
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    let Some(parts) = pieces(&look, &words) else {
        return false;
    };
    let count = i64::try_from(parts.len()).unwrap_or(i64::MAX);
    if parts.len() < 2 || clip.duration < count.saturating_mul(MIN_PIECE_FRAMES) {
        return false;
    }
    // When each piece starts: the words' own times, else by length.
    let times: Option<Vec<f32>> = match &clip.content {
        ClipContent::Text { word_times, .. } if word_times.len() == words.len() => {
            Some(word_times.clone())
        }
        _ => None,
    };
    let total = parts
        .iter()
        .map(|part| js_len(&part.join(" ")))
        .sum::<usize>()
        .max(1);
    let mut starts: Vec<i64> = Vec::with_capacity(parts.len());
    let mut index_of_word = 0;
    let mut chars = 0;
    for part in &parts {
        let start = match &times {
            Some(times) => {
                js_round(f64::from(times.get(index_of_word).copied().unwrap_or(0.0))) as i64
            }
            None => js_round(clip.duration as f64 * chars as f64 / total as f64) as i64,
        };
        starts.push(start);
        index_of_word += part.len();
        chars += js_len(&part.join(" "));
    }
    // Each piece at least MIN_PIECE_FRAMES, in order, inside the clip.
    let mut previous = 0;
    for (at, start) in starts.iter_mut().enumerate() {
        if at > 0 {
            *start = (*start).max(previous + MIN_PIECE_FRAMES);
        }
        previous = *start;
    }
    for (at, start) in starts.iter_mut().enumerate().skip(1) {
        let left = count - i64::try_from(at).unwrap_or(0);
        *start = (*start).min(clip.duration - left * MIN_PIECE_FRAMES);
    }
    if let Some(first) = starts.first_mut() {
        *first = 0;
    }
    let mut made = Vec::with_capacity(parts.len());
    let mut words_before = 0;
    for (at, part) in parts.iter().enumerate() {
        let offset = starts.get(at).copied().unwrap_or(0);
        let next = starts.get(at + 1).copied().unwrap_or(clip.duration);
        let mut piece = clip.clone();
        piece.start = clip.start + offset;
        piece.duration = next - offset;
        if let ClipContent::Text {
            text, word_times, ..
        } = &mut piece.content
        {
            *text = part.join(" ");
            match &times {
                Some(times) => {
                    *word_times = times
                        .iter()
                        .skip(words_before)
                        .take(part.len())
                        .map(|time| (time - offset as f32).max(0.0))
                        .collect();
                }
                None => word_times.clear(),
            }
        }
        if at > 0 {
            piece.id = project.fresh_id("c");
            piece.fade_in = 0;
        }
        if at + 1 < parts.len() {
            piece.fade_out = 0;
        }
        words_before += part.len();
        made.push(piece);
    }
    let _split: Vec<Clip> = project.clips.splice(index..=index, made).collect();
    true
}

/// Subtitles in `after` new or changed since `before` (`None`: all) that
/// would take two lines are split (in place). How many were split.
pub fn enforce_one_line(before: Option<&Project>, after: &mut Project) -> usize {
    let was: HashMap<&str, (Look, &str)> = before
        .map(|before| {
            before
                .clips
                .iter()
                .filter(|clip| is_subtitle(clip))
                .filter_map(|clip| Some((clip.id.as_str(), Look::of(clip)?)))
                .collect()
        })
        .unwrap_or_default();
    let ids: Vec<String> = after
        .clips
        .iter()
        .filter(|clip| is_subtitle(clip))
        .map(|clip| clip.id.clone())
        .collect();
    let mut split = 0;
    for id in ids {
        let Some(index) = after.clips.iter().position(|clip| clip.id == id) else {
            continue;
        };
        let same = after
            .clips
            .get(index)
            .and_then(Look::of)
            .is_some_and(|now| {
                before.is_some() && was.get(id.as_str()).is_some_and(|old| *old == now)
            });
        if same {
            continue;
        }
        if split_to_one_line(after, index) {
            split += 1;
        }
    }
    split
}

// ---------------------------------------------------------------------------
// Pointers (pointers.ts, frames_fill.ts)

/// A shot shorter than this (frames, ~0.5 s) is a dissolve's frames or a flash, not a shot.
const MIN_SHOT: i64 = 15;

/// A callout (text with a leader line, or named one) or its spotlight.
pub fn is_pointer(clip: &Clip) -> bool {
    match &clip.content {
        ClipContent::Text { style, .. } => {
            style.leader.is_some()
                || name_of(clip).strip_prefix("Callout").is_some_and(|rest| {
                    rest.chars()
                        .next()
                        .is_none_or(|next| !(next.is_ascii_alphanumeric() || next == '_'))
                })
        }
        ClipContent::Adjustment { .. } => name_of(clip).starts_with("Spotlight "),
        _ => false,
    }
}

/// A picture clip's framing (x, y, scale) at a frame of it, its keyframes applied.
pub(crate) fn framing_at(clip: &Clip, transform: &Transform, frame: f32) -> (f64, f64, f64) {
    let at = |param: &str, base: f32| {
        clip.keyframes
            .get(param)
            .filter(|keys| !keys.is_empty())
            .and_then(|keys| edit_core::sample(keys, frame))
            .unwrap_or(base)
    };
    (
        f64::from(at("x", transform.x)),
        f64::from(at("y", transform.y)),
        f64::from(at("scale", transform.scale)),
    )
}

/// Whether a picture clip covers the whole frame (footage or a photo filled, a solid).
pub fn fills_frame(project: &Project, clip: &Clip) -> bool {
    let (media, transform, crop) = match &clip.content {
        ClipContent::Solid { .. } => return true,
        ClipContent::Video {
            media,
            transform,
            crop,
            ..
        } => (media, transform, crop),
        _ => return false,
    };
    let Some(media) = project.media(media) else {
        return false;
    };
    if !matches!(media.kind, MediaKind::Video | MediaKind::Image)
        || media.stacked_alpha
        || media.effect.is_some()
    {
        return false;
    }
    let width = f64::from(project.settings.width);
    let height = f64::from(project.settings.height);
    let mw = if media.width == 0 {
        width
    } else {
        f64::from(media.width)
    };
    let mh = if media.height == 0 {
        height
    } else {
        f64::from(media.height)
    };
    let (x, y, scale) = framing_at(clip, transform, 0.0);
    let fit = (width / mw).min(height / mh) * scale;
    let left = x - mw * fit * (0.5 - f64::from(crop.left));
    let right = x + mw * fit * (0.5 - f64::from(crop.right));
    let top = y - mh * fit * (0.5 - f64::from(crop.top));
    let bottom = y + mh * fit * (0.5 - f64::from(crop.bottom));
    left <= -width / 2.0 + 2.0
        && right >= width / 2.0 - 2.0
        && top <= -height / 2.0 + 2.0
        && bottom >= height / 2.0 - 2.0
}

/// The first frame (after `clip`'s start) where the picture filling the frame
/// under it becomes another shot that lasts; `None` when it stays on one.
pub fn first_cut(project: &Project, clip: &Clip) -> Option<i64> {
    let mine = track_level(project, &clip.track);
    let fps = f64::from(project.settings.fps);
    let under: Vec<&Clip> = project
        .clips
        .iter()
        .filter(|other| {
            track_level(project, &other.track) < mine
                && !hidden(project, &other.track)
                && other.start < clip.end()
                && clip.start < other.end()
                && fills_frame(project, other)
        })
        .collect();
    // Which shot each picture belongs to: a piece continuing the one before it is the same.
    let mut sorted = under.clone();
    sorted.sort_by_key(|other| other.start);
    let mut shot: HashMap<&str, String> = HashMap::new();
    for other in &sorted {
        let before = sorted.iter().find(|one| {
            if std::ptr::eq(**one, *other) || one.end() != other.start {
                return false;
            }
            let (
                ClipContent::Video {
                    media: one_media,
                    source_in: one_in,
                    speed,
                    ..
                },
                ClipContent::Video {
                    media: other_media,
                    source_in: other_in,
                    ..
                },
            ) = (&one.content, &other.content)
            else {
                return false;
            };
            if one_media != other_media {
                return false;
            }
            let runs_on = one_in + (one.duration as f64 / fps) * speed;
            (runs_on - other_in).abs() * fps <= 2.0
        });
        let id = match before {
            Some(before) => shot
                .get(before.id.as_str())
                .cloned()
                .unwrap_or_else(|| before.id.clone()),
            None => other.id.clone(),
        };
        shot.insert(other.id.as_str(), id);
    }
    let mut current: Option<String> = None;
    let mut since = clip.start;
    let mut candidate: Option<(String, i64)> = None;
    for frame in clip.start..clip.end() {
        let mut showing: Option<(&Clip, i64)> = None;
        for other in &under {
            if other.start <= frame && frame < other.end() {
                let level = track_level(project, &other.track);
                if showing.is_none_or(|(_, best)| level > best) {
                    showing = Some((*other, level));
                }
            }
        }
        let now = showing.map(|(one, _)| {
            shot.get(one.id.as_str())
                .cloned()
                .unwrap_or_else(|| one.id.clone())
        });
        let Some(on) = &current else {
            current = now;
            since = frame;
            continue;
        };
        let Some(now) = now.filter(|now| now != on) else {
            candidate = None;
            continue;
        };
        // Another shot: a cut once it lasts.
        let began = match &candidate {
            Some((id, began)) if *id == now => Some(*began),
            _ => None,
        };
        let began = began.unwrap_or_else(|| {
            candidate = Some((now, frame));
            frame
        });
        if frame - began + 1 >= MIN_SHOT && began - since >= 1 {
            return Some(began);
        }
    }
    None
}

/// A pointer new or changed since `before` (`None`: all), or whose first cut
/// moved, ends at that cut when at least MIN_SHOT frames are left. How many.
pub fn enforce_pointers(before: Option<&Project>, after: &mut Project) -> usize {
    let was: HashMap<&str, ((i64, i64), Option<i64>)> = before
        .map(|before| {
            before
                .clips
                .iter()
                .filter(|clip| is_pointer(clip))
                .map(|clip| {
                    (
                        clip.id.as_str(),
                        ((clip.start, clip.duration), first_cut(before, clip)),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let mut ended = 0;
    for index in 0..after.clips.len() {
        let Some(clip) = after.clips.get(index) else {
            continue;
        };
        if !is_pointer(clip) {
            continue;
        }
        let Some(cut) = first_cut(after, clip) else {
            continue;
        };
        if before.is_some()
            && was.get(clip.id.as_str()).is_some_and(|(span, old)| {
                *span == (clip.start, clip.duration) && *old == Some(cut)
            })
        {
            continue;
        }
        if cut - clip.start < MIN_SHOT {
            continue;
        }
        let Some(clip) = after.clips.get_mut(index) else {
            continue;
        };
        clip.duration = cut - clip.start;
        clip.fade_out = clip.fade_out.min(clip.duration);
        if clip.fade_in + clip.fade_out > clip.duration {
            clip.fade_in = (clip.duration - clip.fade_out).max(0);
        }
        ended += 1;
    }
    ended
}

// ---------------------------------------------------------------------------
// Above blurs (project.ts)

fn blur_of(clip: &Clip) -> Option<&edit_core::Blur> {
    match &clip.content {
        ClipContent::Adjustment { blur, .. } => Some(blur),
        _ => None,
    }
}

fn opacity_of(clip: &Clip) -> Option<f32> {
    match &clip.content {
        ClipContent::Video { opacity, .. }
        | ClipContent::Text { opacity, .. }
        | ClipContent::Adjustment { opacity, .. }
        | ClipContent::Solid { opacity, .. }
        | ClipContent::Waveform { opacity, .. } => Some(*opacity),
        ClipContent::Audio { .. } => None,
    }
}

fn is_blur(clip: &Clip) -> bool {
    blur_of(clip).is_some_and(|blur| blur.radius > 0.0)
}

/// Words are never under a blur, nor a graphic of the agent's under a box
/// blur: each moves onto a track just above the highest such blur (a
/// subtitles track moves up whole). How many clips moved.
pub fn lift_text_over_blurs(project: &mut Project) -> usize {
    let blurs: Vec<(String, i64, i64, bool)> = project
        .clips
        .iter()
        .filter(|clip| is_blur(clip) && opacity_of(clip).unwrap_or(1.0) > 0.0)
        .filter(|clip| !hidden(project, &clip.track))
        .map(|clip| {
            let rect = blur_of(clip).is_some_and(|blur| blur.shape == BlurShape::Rect);
            (clip.track.clone(), clip.start, clip.end(), rect)
        })
        .collect();
    if blurs.is_empty() {
        return 0;
    }
    let graphic = |project: &Project, clip: &Clip| match &clip.content {
        ClipContent::Video { media, .. } => project
            .media(media)
            .is_some_and(|media| media.effect.is_some()),
        _ => false,
    };
    let mut moved = 0;
    for index in 0..project.clips.len() {
        let Some(clip) = project.clips.get(index) else {
            continue;
        };
        let is_text = matches!(clip.content, ClipContent::Text { .. });
        if (!is_text && !graphic(project, clip)) || hidden(project, &clip.track) {
            continue;
        }
        let level = track_level(project, &clip.track);
        // A graphic with footage over it is a backdrop: it stays under.
        if !is_text
            && project.clips.iter().any(|other| {
                matches!(other.content, ClipContent::Video { .. })
                    && !graphic(project, other)
                    && track_level(project, &other.track) > level
                    && overlaps(other, clip)
            })
        {
            continue;
        }
        let Some(top) = blurs
            .iter()
            .filter(|(track, start, end, rect)| {
                track_level(project, track) > level
                    && *start < clip.end()
                    && clip.start < *end
                    && (is_text || *rect)
            })
            .map(|(track, ..)| track_level(project, track))
            .max()
        else {
            continue;
        };
        let Ok(top) = usize::try_from(top) else {
            continue;
        };
        let Some(own) = usize::try_from(level)
            .ok()
            .and_then(|at| project.tracks.get(at))
        else {
            continue;
        };
        if own.subtitles {
            // The subtitles stay on their track, which goes above the blur.
            if let Ok(at) = usize::try_from(level) {
                let own = project.tracks.remove(at);
                let to = top.min(project.tracks.len());
                project.tracks.insert(to, own);
            }
            moved += 1;
            continue;
        }
        let (start, end) = (clip.start, clip.end());
        let fits = |project: &Project, track: &Track| {
            track.kind == TrackKind::Video
                && !track.subtitles
                && project.clips.iter().all(|other| {
                    other.track != track.id
                        || if is_text {
                            matches!(other.content, ClipContent::Text { .. })
                                && !(other.start < end && start < other.end())
                        } else {
                            !(other.start < end && start < other.end())
                        }
                })
        };
        // Words take the first track of words free above it; a graphic only the one right above.
        let free = if is_text {
            project
                .tracks
                .iter()
                .skip(top + 1)
                .find(|track| fits(project, track))
        } else {
            project
                .tracks
                .get(top + 1)
                .filter(|track| fits(project, track))
        }
        .map(|track| track.id.clone());
        let target = match free {
            Some(target) => target,
            None => {
                let id = project.fresh_id("v");
                let at = (top + 1).min(project.tracks.len());
                project.tracks.insert(at, new_track(id.clone()));
                id
            }
        };
        if let Some(clip) = project.clips.get_mut(index) {
            clip.track = target;
        }
        moved += 1;
    }
    moved
}

/// Whether a clip sits where it did (track, time, blur, opacity).
fn same_span(was: Option<&Clip>, now: &Clip) -> bool {
    let Some(was) = was else {
        return false;
    };
    was.track == now.track
        && was.start == now.start
        && was.duration == now.duration
        && blur_of(was) == blur_of(now)
        && opacity_of(was) == opacity_of(now)
}

/// Nothing of ours under a blur, only when a blur, a text or a graphic is new
/// or changed since `before` (`None`: always). How many clips moved.
pub fn enforce_above_blurs(before: Option<&Project>, after: &mut Project) -> usize {
    if !after.clips.iter().any(is_blur) {
        return 0;
    }
    if let Some(before) = before {
        let was: HashMap<&str, &Clip> = before
            .clips
            .iter()
            .map(|clip| (clip.id.as_str(), clip))
            .collect();
        let tracks = |project: &Project| -> Vec<(String, bool)> {
            project
                .tracks
                .iter()
                .map(|track| (track.id.clone(), track.hidden))
                .collect()
        };
        let relevant = |clip: &Clip| {
            matches!(
                clip.content,
                ClipContent::Text { .. }
                    | ClipContent::Adjustment { .. }
                    | ClipContent::Video { .. }
            )
        };
        let changed = tracks(before) != tracks(after)
            || after
                .clips
                .iter()
                .any(|clip| relevant(clip) && !same_span(was.get(clip.id.as_str()).copied(), clip))
            || before.clips.len() != after.clips.len();
        if !changed {
            return 0;
        }
    }
    lift_text_over_blurs(after)
}

// ---------------------------------------------------------------------------
// Cleaned strips (clean_strips.ts)

/// Every overlay laid here is named so, its footage clip's id after it.
pub const NAME: &str = "Subtitles removed";
pub const WATERMARK_NAME: &str = "Watermark removed";
/// The old removal's tracked blurs over their text.
pub const TRACKED: &str = "Text blur";
/// burned_subtitles.ts's covers.
pub(crate) const COVER: &str = "Burned-in cover";
/// A still blur over their band that stood in while removal ran.
const STAND_IN: &str = "Burned-in cover · until removed";

fn text_prefix() -> String {
    format!("{NAME} · ")
}

fn watermark_prefix() -> String {
    format!("{WATERMARK_NAME} · ")
}

fn is_stand_in(clip: &Clip) -> bool {
    matches!(clip.content, ClipContent::Adjustment { .. }) && name_of(clip).starts_with(STAND_IN)
}

pub fn is_overlay(clip: &Clip) -> bool {
    matches!(clip.content, ClipContent::Video { .. })
        && (name_of(clip).starts_with(&text_prefix())
            || name_of(clip).starts_with(&watermark_prefix()))
}

fn is_watermark_overlay(clip: &Clip) -> bool {
    name_of(clip).starts_with(&watermark_prefix())
}

fn owner_of(name: &str) -> Option<&str> {
    name.rsplit_once(" · ").map(|(_, owner)| owner)
}

fn linear(frame: f32, value: f32) -> Keyframe {
    Keyframe {
        frame,
        value,
        ease: Ease::Linear,
        handle_in: None,
        handle_out: None,
    }
}

/// Keys (frames into a clip) cut to [cut, cut + length) of it, a key at each new end.
fn trimmed(keys: &[Keyframe], cut: i64, length: i64) -> Vec<Keyframe> {
    let Some(first) = keys.first() else {
        return Vec::new();
    };
    let value = |frame: i64| edit_core::sample(keys, frame as f32).unwrap_or(first.value);
    let (from, last) = (cut as f32, (cut + length - 1) as f32);
    let mut out = vec![linear(0.0, value(cut))];
    out.extend(
        keys.iter()
            .filter(|key| key.frame > from && key.frame < last)
            .map(|key| Keyframe {
                frame: key.frame - from,
                ..*key
            }),
    );
    if length > 1 {
        out.push(linear((length - 1) as f32, value(cut + length - 1)));
    }
    out
}

/// Frames [a, b) less `holes`.
pub(crate) fn minus(spans: &[(i64, i64)], holes: &[(i64, i64)]) -> Vec<(i64, i64)> {
    let mut out = spans.to_vec();
    for &(a, b) in holes {
        out = out
            .into_iter()
            .flat_map(|(x, y)| {
                if b <= x || a >= y {
                    vec![(x, y)]
                } else {
                    [(x, y.min(a)), (x.max(b), y)]
                        .into_iter()
                        .filter(|(p, q)| q > p)
                        .collect()
                }
            })
            .collect();
    }
    out
}

/// A video clip's picture fields.
struct Picture<'a> {
    media: &'a str,
    source_in: f64,
    speed: f64,
    transform: Transform,
    opacity: f32,
    crop: Crop,
    blend: edit_core::BlendMode,
}

fn picture(clip: &Clip) -> Option<Picture<'_>> {
    match &clip.content {
        ClipContent::Video {
            media,
            source_in,
            speed,
            transform,
            opacity,
            crop,
            blend,
            ..
        } => Some(Picture {
            media,
            source_in: *source_in,
            speed: *speed,
            transform: *transform,
            opacity: *opacity,
            crop: *crop,
            blend: *blend,
        }),
        _ => None,
    }
}

/// The frames of `clip` (timeline, [a, b)) whose source second is inside the strip.
fn covered(
    project: &Project,
    clip: &Clip,
    shown: &Picture,
    cleans: &edit_core::Cleans,
) -> Option<(i64, i64)> {
    let fps = project.fps();
    let speed = shown.speed;
    if speed.is_nan() || speed <= 0.0 {
        return None;
    }
    let a = clip.start + (((cleans.from - shown.source_in) * fps) / speed - 1e-6).ceil() as i64;
    let b = clip.start + (((cleans.to - shown.source_in) * fps) / speed - 1e-6).ceil() as i64;
    let from = a.max(clip.start);
    let to = b.min(clip.end());
    (to - from >= 1).then_some((from, to))
}

/// The strip's transform as it sits over `clip` at rest.
fn placed(
    project: &Project,
    shown: &Picture,
    footage: &Media,
    strip: &Media,
    cleans: &edit_core::Cleans,
) -> Transform {
    let width = f64::from(project.settings.width);
    let height = f64::from(project.settings.height);
    let or = |value: u32, fallback: f64| {
        if value == 0 {
            fallback
        } else {
            f64::from(value)
        }
    };
    let (mw, mh) = (or(footage.width, width), or(footage.height, height));
    let own = shown.transform;
    let fit = (width / mw).min(height / mh) * f64::from(own.scale);
    let [x0, y0, x1, y1] = cleans.region.map(f64::from);
    let dx = ((x0 + x1) / 2.0 - 0.5) * mw * fit;
    let dy = ((y0 + y1) / 2.0 - 0.5) * mh * fit;
    let turn = f64::from(own.rotation) * std::f64::consts::PI / 180.0;
    let (sw, sh) = (or(strip.width, 1.0), or(strip.height, 1.0));
    let strip_fit = (width / sw).min(height / sh);
    let r = |value: f64| js_round(value * 1000.0) / 1000.0;
    Transform {
        x: r(f64::from(own.x) + dx * turn.cos() - dy * turn.sin()) as f32,
        y: r(f64::from(own.y) + dx * turn.sin() + dy * turn.cos()) as f32,
        scale: (js_round(((x1 - x0) * mw * fit) / (sw * strip_fit) * 1e5) / 1e5) as f32,
        rotation: own.rotation,
        shake: 0.0,
    }
}

/// The footage clip's crop as the strip's own (shares of the strip's picture).
fn crop_for(crop: &Crop, region: [f32; 4]) -> Crop {
    if crop.is_none() {
        return Crop::default();
    }
    let [x0, y0, x1, y1] = region.map(f64::from);
    let share = |value: f64| (js_round(value.clamp(0.0, 1.0) * 1e4) / 1e4) as f32;
    Crop {
        left: share((f64::from(crop.left) - x0) / (x1 - x0)),
        right: share((x1 - (1.0 - f64::from(crop.right))) / (x1 - x0)),
        top: share((f64::from(crop.top) - y0) / (y1 - y0)),
        bottom: share((y1 - (1.0 - f64::from(crop.bottom))) / (y1 - y0)),
    }
}

/// Every overlay the strips want (id and lane left empty).
fn wanted(project: &Project) -> Vec<Clip> {
    let mut strips: HashMap<&str, Vec<&Media>> = HashMap::new();
    for media in &project.media {
        if let Some(cleans) = &media.cleans {
            strips.entry(cleans.media.as_str()).or_default().push(media);
        }
    }
    if strips.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    // Their text's strips first, then their watermark's.
    for watermark in [false, true] {
        for clip in &project.clips {
            let Some(shown) = picture(clip) else {
                continue;
            };
            if is_overlay(clip) || hidden(project, &clip.track) {
                continue;
            }
            let mut mine: Vec<(&Media, &edit_core::Cleans)> = strips
                .get(shown.media)
                .map(|all| {
                    all.iter()
                        .filter_map(|strip| Some((*strip, strip.cleans.as_ref()?)))
                        .filter(|(_, cleans)| (cleans.what == CleanKind::Watermark) == watermark)
                        .collect()
                })
                .unwrap_or_default();
            let Some(footage) = project.media(shown.media) else {
                continue;
            };
            if mine.is_empty() {
                continue;
            }
            mine.sort_by(|(_, a), (_, b)| {
                a.from
                    .partial_cmp(&b.from)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| b.to.partial_cmp(&a.to).unwrap_or(std::cmp::Ordering::Equal))
            });
            let mut taken: Vec<(i64, i64)> = Vec::new();
            for (strip, cleans) in mine {
                let Some(span) = covered(project, clip, &shown, cleans) else {
                    continue;
                };
                for (a, b) in minus(&[span], &taken) {
                    if b - a < 1 {
                        continue;
                    }
                    taken.push((a, b));
                    let fps = project.fps();
                    let into = a - clip.start;
                    let mut keyframes = std::collections::BTreeMap::new();
                    if let Some(opacity) = clip
                        .keyframes
                        .get("opacity")
                        .filter(|keys| !keys.is_empty())
                    {
                        keyframes.insert("opacity".to_owned(), trimmed(opacity, into, b - a));
                    }
                    let source_in = js_round(
                        (shown.source_in + (into as f64 / fps) * shown.speed - cleans.from) * 1e6,
                    ) / 1e6;
                    out.push(Clip {
                        id: String::new(),
                        track: String::new(),
                        start: a,
                        duration: b - a,
                        color: clip.color,
                        name: Some(format!(
                            "{} · {}",
                            if watermark { WATERMARK_NAME } else { NAME },
                            clip.id
                        )),
                        link: None,
                        fade_in: if a == clip.start { clip.fade_in } else { 0 },
                        fade_out: if b == clip.end() { clip.fade_out } else { 0 },
                        keyframes,
                        person: None,
                        parent: Some(clip.id.clone()),
                        track_lost: None,
                        content: ClipContent::Video {
                            media: strip.id.clone(),
                            source_in,
                            speed: shown.speed,
                            transform: placed(project, &shown, footage, strip, cleans),
                            opacity: shown.opacity,
                            crop: crop_for(&shown.crop, cleans.region),
                            frame: None,
                            blend: shown.blend,
                        },
                    });
                }
            }
        }
    }
    out
}

/// Numbers to 1e-4: saving keeps the engine's f32s.
fn rounded(value: Value) -> Value {
    match value {
        Value::Number(number) => number
            .as_f64()
            .map_or(Value::Null, |one| Value::from(js_round(one * 1e4) / 1e4)),
        Value::Array(items) => Value::Array(items.into_iter().map(rounded).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(name, one)| (name, rounded(one)))
                .collect(),
        ),
        other => other,
    }
}

/// What an overlay is, less its id and lane.
fn key_of(clip: &Clip) -> String {
    let Some(shown) = picture(clip) else {
        return String::new();
    };
    let keys = if clip.keyframes.is_empty() {
        Value::Null
    } else {
        serde_json::to_value(&clip.keyframes).unwrap_or(Value::Null)
    };
    let crop = if shown.crop.is_none() {
        Value::Null
    } else {
        serde_json::to_value(shown.crop).unwrap_or(Value::Null)
    };
    let transform = &shown.transform;
    let key = serde_json::json!([
        clip.start,
        clip.duration,
        clip.parent,
        shown.media,
        shown.source_in,
        shown.speed,
        [
            transform.x,
            transform.y,
            transform.scale,
            transform.rotation
        ],
        shown.opacity,
        crop,
        serde_json::to_value(shown.blend).unwrap_or(Value::Null),
        clip.fade_in,
        clip.fade_out,
        keys,
    ]);
    rounded(key).to_string()
}

/// A visible, non-subtitle video lane holding only overlays (at least one).
fn is_overlay_lane(project: &Project, track: &Track) -> bool {
    if track.kind != TrackKind::Video || track.subtitles || track.hidden {
        return false;
    }
    let mut on = project
        .clips
        .iter()
        .filter(|clip| clip.track == track.id)
        .peekable();
    on.peek().is_some() && on.all(is_overlay)
}

/// Whether `lane` sits in the stack of overlay lanes directly above `owner`'s track.
fn lane_above(project: &Project, owner: &str, lane: &str) -> bool {
    let at = track_level(project, owner);
    let there = track_level(project, lane);
    if at < 0 || there <= at {
        return false;
    }
    let (Ok(from), Ok(to)) = (usize::try_from(at + 1), usize::try_from(there)) else {
        return false;
    };
    project
        .tracks
        .get(from..=to)
        .is_some_and(|lanes| lanes.iter().all(|track| is_overlay_lane(project, track)))
}

/// A lane for an overlay of `track`'s footage over [start, end): a free one
/// of the overlay lanes just above it, else a new one there.
fn lane_for(project: &mut Project, track: &str, watermark: bool, start: i64, end: i64) -> String {
    let at = track_level(project, track);
    let above = usize::try_from(at + 1).unwrap_or(0);
    let stack: Vec<&Track> = project
        .tracks
        .iter()
        .skip(above)
        .take_while(|lane| is_overlay_lane(project, lane))
        .collect();
    let on_lane = |lane: &Track| -> Vec<&Clip> {
        project
            .clips
            .iter()
            .filter(|clip| clip.track == lane.id)
            .collect()
    };
    let meets = |lane: &Track| -> bool {
        on_lane(lane)
            .iter()
            .any(|clip| clip.start < end && start < clip.end())
    };
    let size = i64::try_from(stack.len()).unwrap_or(0);
    let mut lo: i64 = 0;
    let mut hi: i64 = size - 1;
    let mut last_watermark: i64 = -1;
    let mut first_text: i64 = size;
    for (index, lane) in stack.iter().enumerate() {
        let index = i64::try_from(index).unwrap_or(0);
        let clips = on_lane(lane);
        if clips.iter().any(|clip| is_watermark_overlay(clip)) {
            last_watermark = last_watermark.max(index);
        }
        if clips.iter().any(|clip| !is_watermark_overlay(clip)) {
            first_text = first_text.min(index);
        }
        for clip in clips
            .iter()
            .filter(|clip| clip.start < end && start < clip.end())
        {
            if watermark && !is_watermark_overlay(clip) {
                hi = hi.min(index - 1);
            }
            if !watermark && is_watermark_overlay(clip) {
                lo = lo.max(index + 1);
            }
        }
    }
    let same_kind = |lane: &Track| {
        on_lane(lane)
            .iter()
            .all(|clip| is_watermark_overlay(clip) == watermark)
    };
    let free = |from: i64, to: i64| -> Option<String> {
        (from..=to).find_map(|index| {
            let lane = stack.get(usize::try_from(index).ok()?)?;
            (same_kind(lane) && !meets(lane)).then(|| lane.id.clone())
        })
    };
    let pref_lo = if watermark {
        lo
    } else {
        lo.max(last_watermark + 1)
    };
    let pref_hi = if watermark {
        hi.min(first_text - 1)
    } else {
        hi
    };
    if let Some(id) = free(pref_lo, pref_hi).or_else(|| free(lo, hi)) {
        return id;
    }
    let offset = if watermark {
        0
    } else {
        lo.max(last_watermark + 1)
    };
    let id = project.fresh_id("v");
    let place = usize::try_from(at + 1 + offset)
        .unwrap_or(0)
        .min(project.tracks.len());
    project.tracks.insert(place, new_track(id.clone()));
    id
}

/// The frames each footage clip's tracked blurs (`TRACKED`) cover, by clip id.
fn tracked_frames(project: &Project) -> HashMap<String, Vec<(i64, i64)>> {
    let prefix = format!("{TRACKED} · ");
    let mut out: HashMap<String, Vec<(i64, i64)>> = HashMap::new();
    for clip in &project.clips {
        if !matches!(clip.content, ClipContent::Adjustment { .. })
            || !name_of(clip).starts_with(&prefix)
        {
            continue;
        }
        if let Some(owner) = owner_of(name_of(clip)) {
            out.entry(owner.to_owned())
                .or_default()
                .push((clip.start, clip.end()));
        }
    }
    out
}

/// Adds the frames `strips` take their text out of, by the clip they cover.
fn add_stripped(frames: &mut HashMap<String, Vec<(i64, i64)>>, strips: &[Clip]) {
    let prefix = text_prefix();
    for one in strips {
        if let Some(parent) = one
            .parent
            .as_ref()
            .filter(|_| name_of(one).starts_with(&prefix))
        {
            frames
                .entry(parent.clone())
                .or_default()
                .push((one.start, one.end()));
        }
    }
}

/// The frames of each footage clip whose burned-in text is taken out (strips) or blurred (tracked), by clip id.
pub(crate) fn stripped_frames(project: &Project) -> HashMap<String, Vec<(i64, i64)>> {
    let mut out = tracked_frames(project);
    add_stripped(&mut out, &wanted(project));
    out
}

/// Blurs over the band (burned_subtitles' covers) cut where a strip now covers their clip.
fn trim_covers(project: &mut Project, stripped: &HashMap<String, Vec<(i64, i64)>>) {
    if stripped.is_empty() {
        return;
    }
    let old = project.clips.clone();
    let mut next = Vec::with_capacity(old.len());
    for clip in old {
        let holes = if matches!(clip.content, ClipContent::Adjustment { .. })
            && name_of(&clip).starts_with(COVER)
        {
            owner_of(name_of(&clip)).and_then(|owner| stripped.get(owner))
        } else {
            None
        };
        let Some(holes) = holes else {
            next.push(clip);
            continue;
        };
        let left = minus(&[(clip.start, clip.end())], holes);
        if left == [(clip.start, clip.end())] {
            next.push(clip);
            continue;
        }
        for (index, (a, b)) in left.into_iter().enumerate() {
            if b - a < 2 {
                continue;
            }
            let mut piece = clip.clone();
            piece.keyframes = clip
                .keyframes
                .iter()
                .filter(|(_, keys)| !keys.is_empty())
                .map(|(param, keys)| (param.clone(), trimmed(keys, a - clip.start, b - a)))
                .collect();
            piece.start = a;
            piece.duration = b - a;
            if index > 0 {
                piece.id = project.fresh_id("c");
            }
            next.push(piece);
        }
    }
    project.clips = next;
}

/// The names of the clips laid here, on the clips they're laid as.
const RESERVED: [(&str, bool); 4] = [
    ("Subtitles removed · ", true),
    ("Watermark removed · ", true),
    ("Text blur · ", false),
    (STAND_IN, false),
];

/// Why the agent's save may not stand: it brings a clip under a name kept for
/// the strips laid here that wasn't in the project before (`None`: none).
pub fn reserved_name_refusal(before: Option<&Project>, after: &Project) -> Option<String> {
    let had: HashSet<&str> = before
        .map(|before| before.clips.iter().map(name_of).collect())
        .unwrap_or_default();
    let taken = after.clips.iter().find(|clip| {
        let name = name_of(clip);
        RESERVED.iter().any(|(prefix, video)| {
            let kind = if *video {
                matches!(clip.content, ClipContent::Video { .. })
            } else {
                matches!(clip.content, ClipContent::Adjustment { .. })
            };
            kind && name.starts_with(prefix)
        }) && !had.contains(name)
    })?;
    let names: Vec<String> = RESERVED
        .iter()
        .map(|(prefix, _)| format!("\"{}\"", prefix.trim()))
        .collect();
    Some(format!(
        "\"{}\" is a name Edit keeps for the cleaned strips and blurs it laid, and a clip under it is taken away or counted as theirs: name it something else (e.g. \"Logo blur · …\"; names starting {} are Edit's).",
        name_of(taken),
        names.join(", ")
    ))
}

/// Each clip of footage that has cleaned strips shows them, and nothing else
/// is touched: an overlay still wanted, on a lane still right for it, stays
/// as it is (its id, its lane).
pub fn enforce_clean_strips(project: &mut Project) {
    if project.clips.iter().any(is_stand_in) {
        project.clips.retain(|clip| !is_stand_in(clip));
    }
    let old: Vec<Clip> = project
        .clips
        .iter()
        .filter(|clip| is_overlay(clip))
        .cloned()
        .collect();
    let mut tracked = tracked_frames(project);
    if old.is_empty() && !project.media.iter().any(|media| media.cleans.is_some()) {
        // No strips: only a tracked blur's frames end the blur over their band.
        if !tracked.is_empty() {
            trim_covers(project, &tracked);
        }
        return;
    }
    let want = wanted(project);
    let owners: HashMap<String, String> = project
        .clips
        .iter()
        .map(|clip| (clip.id.clone(), clip.track.clone()))
        .collect();
    // Each overlay that's as it should be, on a lane above its footage's, by what it is.
    let mut standing: HashMap<String, VecDeque<&Clip>> = HashMap::new();
    for one in &old {
        let Some(owner) = one.parent.as_ref().and_then(|parent| owners.get(parent)) else {
            continue;
        };
        if !lane_above(project, owner, &one.track) {
            continue;
        }
        standing.entry(key_of(one)).or_default().push_back(one);
    }
    let mut kept: HashSet<String> = HashSet::new();
    let mut kept_entries: Vec<(&Clip, &Clip, String)> = Vec::new();
    let mut missing: Vec<Clip> = Vec::new();
    for one in &want {
        match standing.get_mut(&key_of(one)).and_then(VecDeque::pop_front) {
            Some(found) => {
                kept.insert(found.id.clone());
                let owner = found
                    .parent
                    .as_ref()
                    .and_then(|parent| owners.get(parent))
                    .cloned()
                    .unwrap_or_default();
                kept_entries.push((found, one, owner));
            }
            None => missing.push(one.clone()),
        }
    }
    // Never a watermark overlay kept at or above an overlapping text overlay of the same footage.
    let level = |id: &str| track_level(project, id);
    for (clip, want_one, owner_track) in &kept_entries {
        if !is_watermark_overlay(clip) {
            continue;
        }
        let at = level(&clip.track);
        let above_text = kept_entries.iter().any(|(text, _, text_owner)| {
            !is_watermark_overlay(text)
                && (text.parent == clip.parent || text_owner == owner_track)
                && overlaps(clip, text)
                && at >= level(&text.track)
        });
        if above_text {
            kept.remove(&clip.id);
            missing.push((*want_one).clone());
        }
    }
    let gone: HashSet<String> = old
        .iter()
        .filter(|clip| !kept.contains(&clip.id))
        .map(|clip| clip.id.clone())
        .collect();
    if !gone.is_empty() || !missing.is_empty() {
        let lanes: HashSet<String> = old
            .iter()
            .filter(|clip| gone.contains(&clip.id))
            .map(|clip| clip.track.clone())
            .collect();
        project.clips.retain(|clip| !gone.contains(&clip.id));
        let clips = &project.clips;
        project.tracks.retain(|track| {
            !lanes.contains(&track.id) || clips.iter().any(|clip| clip.track == track.id)
        });
        for mut one in missing {
            let Some(owner) = one.parent.as_ref().and_then(|parent| owners.get(parent)) else {
                continue;
            };
            one.id = project.fresh_id("c");
            one.track = lane_for(
                project,
                owner,
                is_watermark_overlay(&one),
                one.start,
                one.end(),
            );
            project.clips.push(one);
        }
    }
    // Only their text's strips (and tracked blurs) end the blur over their subtitles.
    add_stripped(&mut tracked, &want);
    if !tracked.is_empty() {
        trim_covers(project, &tracked);
    }
}

// ---------------------------------------------------------------------------
// Music removed (music_removed.ts)

/// The marker on a cleaned file.
pub const MUSIC_REMOVED: &str = "music removed";

/// What a cleaned file's marker says: the media it was cleaned from, and the
/// stretches of it (seconds) that are cleaned.
pub struct Cleaned {
    pub of: String,
    pub stretches: Vec<(f64, f64)>,
}

pub fn cleaned_info(media: &Media) -> Option<Cleaned> {
    let note = &media
        .markers
        .iter()
        .find(|marker| marker.name == MUSIC_REMOVED)?
        .note;
    let parsed: Value = serde_json::from_str(note).ok()?;
    let of = parsed.get("of")?.as_str()?.to_owned();
    let stretches = parsed
        .get("stretches")?
        .as_array()?
        .iter()
        .map(|stretch| {
            let pair = stretch.as_array().filter(|pair| pair.len() == 2)?;
            let from = pair.first()?.as_f64().filter(|one| one.is_finite())?;
            let to = pair.get(1)?.as_f64().filter(|one| one.is_finite())?;
            (from < to).then_some((from, to))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Cleaned { of, stretches })
}

/// Stretches joined where they touch or overlap, in order.
pub fn merged(stretches: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut sorted = stretches.to_vec();
    sorted.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut out: Vec<(f64, f64)> = Vec::new();
    for (from, to) in sorted {
        match out.last_mut() {
            Some(last) if from <= last.1 + 0.001 => last.1 = last.1.max(to),
            _ => out.push((from, to)),
        }
    }
    out
}

/// What of `wanted` isn't in `have`, however short.
pub fn gaps(wanted: &[(f64, f64)], have: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let held = merged(have);
    let mut out = Vec::new();
    for (from, to) in merged(wanted) {
        let mut at = from;
        for &(start, end) in &held {
            if end <= at {
                continue;
            }
            if start >= to {
                break;
            }
            if start > at {
                out.push((at, start));
            }
            at = at.max(end);
        }
        if at < to {
            out.push((at, to));
        }
    }
    out
}

/// Whether `have` holds all of from–to.
pub fn covers(have: &[(f64, f64)], from: f64, to: f64) -> bool {
    gaps(&[(from, to)], have)
        .iter()
        .all(|(start, end)| end - start <= 0.001)
}

/// A sound trimmed or extended past what's cleaned goes back to its
/// original: the worst case is the music again, never silence. How many.
pub fn enforce_cleaned_sound(project: &mut Project) -> usize {
    let cleaned: HashMap<String, Cleaned> = project
        .media
        .iter()
        .filter_map(|media| {
            let info = cleaned_info(media)?;
            project
                .media
                .iter()
                .any(|one| one.id == info.of)
                .then(|| (media.id.clone(), info))
        })
        .collect();
    if cleaned.is_empty() {
        return 0;
    }
    let fps = project.fps();
    let mut changed = 0;
    for clip in &mut project.clips {
        let duration = clip.duration as f64;
        let ClipContent::Audio {
            media,
            source_in,
            speed,
            ..
        } = &mut clip.content
        else {
            continue;
        };
        let Some(info) = cleaned.get(media.as_str()) else {
            continue;
        };
        let (from, to) = (*source_in, *source_in + (duration / fps) * *speed);
        if covers(&info.stretches, from + 0.005, to - 0.005) {
            continue;
        }
        media.clone_from(&info.of);
        changed += 1;
    }
    changed
}

// ---------------------------------------------------------------------------
// Sound room (sound_room.ts)

/// How far from a clip's edges wordless source is looked for (seconds).
const LOOK: f64 = 1.0;
/// A word overlapping an edge by less than this (seconds) isn't one cut into.
const SLACK: f64 = 0.01;
/// Each word taken as this much longer at each end (seconds).
const GUARD: f64 = 0.05;
/// Transcripts' words kept read.
const WORDS_KEPT: usize = 48;

/// A file's words, by start: each word's start and end in seconds.
#[derive(Debug, Default)]
pub struct Words {
    pub starts: Vec<f64>,
    pub ends: Vec<f64>,
}

/// A transcript's words (`{start, end, text}`), sorted by start.
pub fn words_of(words: &[Value]) -> Words {
    let mut sorted: Vec<(f64, f64)> = words
        .iter()
        .filter_map(|word| {
            let start = word.get("start")?.as_f64().filter(|one| one.is_finite())?;
            let end = word.get("end")?.as_f64().filter(|one| one.is_finite())?;
            let text = word.get("text")?.as_str()?;
            (!text.trim().is_empty()).then_some((start, end))
        })
        .collect();
    sorted.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    Words {
        starts: sorted.iter().map(|(start, _)| *start).collect(),
        ends: sorted.iter().map(|(_, end)| *end).collect(),
    }
}

/// The room of a clip playing `[from, to)` of a file `length` long.
pub fn room_around(words: &Words, from: f64, to: f64, length: f64) -> SoundRoom {
    let mut before = (from - LOOK).max(0.0);
    let mut words_from = to.min(from + LOOK);
    let mut words_to = from.max(to - LOOK);
    let mut after = length.min(to + LOOK);
    let mut index = words
        .starts
        .partition_point(|start| *start < from - LOOK - 30.0);
    while let (Some(start), Some(end)) = (words.starts.get(index), words.ends.get(index)) {
        let start = start - GUARD;
        if start >= after {
            break;
        }
        let end = end + GUARD;
        if start < from - SLACK {
            before = before.max(end.min(from));
        }
        if end > from + SLACK && start < to - SLACK {
            words_from = words_from.min(start.max(from));
            words_to = words_to.max(end.min(to));
        }
        if end > to + SLACK {
            after = after.min(start.max(to));
        }
        index += 1;
    }
    // Rounded to the millisecond towards the words.
    let ms = |value: f64, up: bool| {
        if up {
            (value * 1000.0 - 1e-6).ceil() / 1000.0
        } else {
            (value * 1000.0 + 1e-6).floor() / 1000.0
        }
    };
    SoundRoom {
        from: from.min(ms(before, true)).max(0.0),
        to: to.max(ms(after, false)),
        words_from: from.max(to.min(ms(words_from, false))),
        words_to: to.min(from.max(ms(words_to, true))),
    }
}

/// Footage's sound: a file with sound that isn't from the team's library.
fn is_footage(media: &Media) -> bool {
    media.has_audio && media.library.is_none()
}

/// Every footage sound's `room` in `after` from its file's words (`read`:
/// `None` when they aren't known here). How many clips changed.
pub fn enforce_sound_room(
    before: Option<&Project>,
    after: &mut Project,
    read: &mut dyn FnMut(&Media) -> Option<Arc<Words>>,
) -> usize {
    let fps = after.fps();
    let media: HashMap<&str, &Media> = after
        .media
        .iter()
        .map(|one| (one.id.as_str(), one))
        .collect();
    let was: HashMap<&str, &Clip> = before
        .map(|before| {
            before
                .clips
                .iter()
                .map(|clip| (clip.id.as_str(), clip))
                .collect()
        })
        .unwrap_or_default();
    let mut words: HashMap<String, Option<Arc<Words>>> = HashMap::new();
    let mut changed = 0;
    for clip in &mut after.clips {
        let duration = clip.duration;
        let old = was.get(clip.id.as_str()).copied();
        let ClipContent::Audio {
            media: id,
            source_in,
            speed,
            room,
            ..
        } = &mut clip.content
        else {
            continue;
        };
        let Some(file) = media.get(id.as_str()).filter(|file| is_footage(file)) else {
            if room.is_some() {
                *room = None;
                changed += 1;
            }
            continue;
        };
        let known = words
            .entry(file.id.clone())
            .or_insert_with(|| read(file))
            .clone();
        let next = match known {
            Some(known) => {
                let from = *source_in;
                Some(room_around(
                    &known,
                    from,
                    from + (duration as f64 / fps) * *speed,
                    file.duration,
                ))
            }
            None => {
                let same_edges = old.is_some_and(|old| match &old.content {
                    ClipContent::Audio {
                        media: old_media,
                        source_in: old_in,
                        speed: old_speed,
                        ..
                    } => {
                        old_media.as_str() == id.as_str()
                            && *old_in == *source_in
                            && old.duration == duration
                            && *old_speed == *speed
                    }
                    _ => false,
                });
                if same_edges {
                    *room
                } else {
                    None
                }
            }
        };
        if next == *room {
            continue;
        }
        *room = next;
        changed += 1;
    }
    changed
}

/// A transcript read: its path, its size and time, and its words.
type Read = (
    PathBuf,
    (u64, Option<std::time::SystemTime>),
    Option<Arc<Words>>,
);

/// Transcripts' words, read again only when a file changes (by size and time).
#[derive(Default)]
pub struct Transcripts {
    kept: Mutex<Vec<Read>>,
}

impl Transcripts {
    /// The words of the transcript at `path`, `None` without one. Reads a file: blocking.
    pub fn words(&self, path: &Path) -> Option<Arc<Words>> {
        let meta = std::fs::metadata(path).ok()?;
        let stamp = (meta.len(), meta.modified().ok());
        {
            let kept = self.kept.lock();
            if let Some((_, _, words)) =
                kept.iter().find(|(one, at, _)| one == path && *at == stamp)
            {
                return words.clone();
            }
        }
        let words = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|parsed| {
                parsed
                    .get("words")
                    .and_then(Value::as_array)
                    .map(|words| Arc::new(words_of(words)))
            });
        let mut kept = self.kept.lock();
        kept.retain(|(one, _, _)| one != path);
        kept.push((path.to_path_buf(), stamp, words.clone()));
        while kept.len() > WORDS_KEPT {
            kept.remove(0);
        }
        words
    }
}

fn transcripts() -> &'static Transcripts {
    static ONE: OnceLock<Transcripts> = OnceLock::new();
    ONE.get_or_init(Transcripts::default)
}

/// Where a media's transcript is kept: its cache folder's `transcript.json`.
pub fn transcript_path(cache: &Path, media: &Media) -> PathBuf {
    cache
        .join(edit_engine::media::media_key(Path::new(&media.path)))
        .join("transcript.json")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn breaks_score_sentences_then_clauses() {
        assert_eq!(break_score("done."), 3);
        assert_eq!(break_score("done?”"), 3);
        assert_eq!(break_score("then,"), 2);
        assert_eq!(break_score("word"), 1);
    }

    #[test]
    fn minus_cuts_holes() {
        assert_eq!(minus(&[(0, 100)], &[(10, 20)]), vec![(0, 10), (20, 100)]);
        assert_eq!(minus(&[(0, 100)], &[(0, 100)]), Vec::<(i64, i64)>::new());
        assert_eq!(minus(&[(0, 10)], &[(20, 30)]), vec![(0, 10)]);
    }

    #[test]
    fn stretches_merge_and_cover() {
        assert_eq!(
            merged(&[(2.0, 3.0), (0.0, 1.0), (1.0005, 2.0)]),
            vec![(0.0, 3.0)]
        );
        assert_eq!(
            gaps(&[(0.0, 10.0)], &[(2.0, 4.0)]),
            vec![(0.0, 2.0), (4.0, 10.0)]
        );
        assert!(covers(&[(0.0, 5.0), (5.0, 9.0)], 1.0, 8.0));
        assert!(!covers(&[(0.0, 5.0)], 1.0, 8.0));
    }

    #[test]
    fn room_ends_at_the_words_either_side() {
        let words = words_of(&[
            serde_json::json!({"start": 1.0, "end": 1.5, "text": "one"}),
            serde_json::json!({"start": 3.0, "end": 3.5, "text": "two"}),
            serde_json::json!({"start": 5.2, "end": 5.6, "text": "three"}),
            serde_json::json!({"start": 9.0, "end": 9.5, "text": " "}),
        ]);
        assert_eq!(words.starts.len(), 3);
        let room = room_around(&words, 2.0, 4.0, 10.0);
        assert_eq!(room.from, 1.55);
        assert_eq!(room.to, 5.0);
        assert_eq!(room.words_from, 2.95);
        assert_eq!(room.words_to, 3.55);
    }

    #[test]
    fn capitals_keep_letters_that_grow() {
        assert_eq!(capitals("Straße ok"), "STRAßE OK");
    }

    #[test]
    fn callouts_are_named_on_a_word_boundary() {
        let clip = |name: &str| -> Clip {
            serde_json::from_value(serde_json::json!({
                "id": "c1", "track": "v1", "start": 0, "duration": 30,
                "name": name, "type": "text", "text": "Tim"
            }))
            .unwrap()
        };
        assert!(is_pointer(&clip("Callout · Tim")));
        assert!(is_pointer(&clip("Callout")));
        assert!(!is_pointer(&clip("Callouts")));
    }
}
