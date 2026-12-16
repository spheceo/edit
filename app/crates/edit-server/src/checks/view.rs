//! What every check reads of a project: its tracks' order and visibility, a clip's media and the footage its sound came
//! from, its name, and whether it fills the frame; and the patterns clip names are known by.

use std::collections::HashMap;
use std::sync::LazyLock;

use edit_core::{Clip, ClipContent, LibraryKind, Media, MediaKind, Project, TrackKind, Transform};
use regex::Regex;

/// A clip-name pattern, made once.
pub struct Pattern(pub LazyLock<Option<Regex>>);

impl Pattern {
    pub fn is(&self, text: &str) -> bool {
        debug_assert!(self.0.is_some(), "a check's pattern doesn't compile");
        self.0.as_ref().is_some_and(|one| one.is_match(text))
    }

    /// The pattern's first group in `text`.
    pub fn group<'t>(&self, text: &'t str) -> Option<&'t str> {
        Some(self.0.as_ref()?.captures(text)?.get(1)?.as_str())
    }
}

macro_rules! pattern {
    ($name:ident, $given:expr) => {
        static $name: $crate::checks::view::Pattern =
            $crate::checks::view::Pattern(std::sync::LazyLock::new(|| {
                regex::Regex::new($given).ok()
            }));
    };
}
pub(crate) use pattern;

/// A project as the checks read it.
pub struct View<'a> {
    pub project: &'a Project,
    pub fps: f64,
    pub total: i64,
    levels: HashMap<&'a str, i64>,
}

pub fn name(clip: &Clip) -> &str {
    clip.name.as_deref().unwrap_or("")
}

/// A subtitle, by its name ("Subtitle · …").
pub fn is_subtitle(clip: &Clip) -> bool {
    matches!(clip.content, ClipContent::Text { .. }) && name(clip).starts_with("Subtitle")
}

pub fn is_video(clip: &Clip) -> bool {
    matches!(clip.content, ClipContent::Video { .. })
}

pub fn is_audio(clip: &Clip) -> bool {
    matches!(clip.content, ClipContent::Audio { .. })
}

pub fn is_text(clip: &Clip) -> bool {
    matches!(clip.content, ClipContent::Text { .. })
}

/// Edit's own narration, by the name every voice-over is laid under.
pub fn is_narration(clip: &Clip) -> bool {
    is_audio(clip) && clip.name.as_deref() == Some("Voice-over")
}

/// Where a footage or sound clip starts in its source, and how fast it plays.
pub fn source_of(clip: &Clip) -> Option<(f64, f64)> {
    match &clip.content {
        ClipContent::Video {
            source_in, speed, ..
        }
        | ClipContent::Audio {
            source_in, speed, ..
        } => Some((*source_in, *speed)),
        _ => None,
    }
}

/// The text of a text clip.
pub fn text_of(clip: &Clip) -> &str {
    match &clip.content {
        ClipContent::Text { text, .. } => text,
        _ => "",
    }
}

pub fn opacity_of(clip: &Clip) -> f32 {
    match &clip.content {
        ClipContent::Video { opacity, .. }
        | ClipContent::Text { opacity, .. }
        | ClipContent::Adjustment { opacity, .. }
        | ClipContent::Solid { opacity, .. }
        | ClipContent::Waveform { opacity, .. } => *opacity,
        ClipContent::Audio { .. } => 1.0,
    }
}

/// JavaScript's `Math.round`, which the old checks' numbers were made with.
#[allow(clippy::cast_possible_truncation)]
pub fn whole(value: f64) -> i64 {
    (value + 0.5).floor() as i64
}

/// Rounded to one place, to two.
pub fn one(value: f64) -> f64 {
    (value * 10.0 + 0.5).floor() / 10.0
}

pub fn two(value: f64) -> f64 {
    (value * 100.0 + 0.5).floor() / 100.0
}

#[allow(clippy::cast_precision_loss)]
pub fn float(value: i64) -> f64 {
    value as f64
}

/// A text's first `count` characters.
pub fn head(text: &str, count: usize) -> String {
    text.chars().take(count).collect()
}

impl<'a> View<'a> {
    pub fn new(project: &'a Project) -> Self {
        Self {
            project,
            fps: project.fps(),
            total: project.duration(),
            levels: project
                .tracks
                .iter()
                .zip(0..)
                .map(|(track, at)| (track.id.as_str(), at))
                .collect(),
        }
    }

    /// Frames of `seconds`.
    pub fn frames(&self, seconds: f64) -> i64 {
        whole(seconds * self.fps)
    }

    pub fn seconds(&self, frames: i64) -> f64 {
        float(frames) / self.fps
    }

    pub fn clips(&self) -> impl Iterator<Item = &'a Clip> {
        self.project.clips.iter()
    }

    pub fn visible(&self, clip: &Clip) -> bool {
        self.project
            .track(&clip.track)
            .is_some_and(|track| !track.hidden)
    }

    pub fn shown(&self) -> impl Iterator<Item = &'a Clip> + '_ {
        self.project
            .clips
            .iter()
            .filter(move |clip| self.visible(clip))
    }

    pub fn heard(&self, clip: &Clip) -> bool {
        self.project
            .track(&clip.track)
            .is_some_and(|track| !track.muted)
    }

    pub fn on_subtitles(&self, clip: &Clip) -> bool {
        self.project
            .track(&clip.track)
            .is_some_and(|track| track.subtitles)
    }

    pub fn level(&self, clip: &Clip) -> i64 {
        self.levels.get(clip.track.as_str()).copied().unwrap_or(-1)
    }

    /// The bottom video track: the cut itself.
    pub fn base(&self) -> Option<&'a str> {
        self.project
            .tracks
            .iter()
            .find(|track| track.kind == TrackKind::Video)
            .map(|track| track.id.as_str())
    }

    pub fn on_base(&self, clip: &Clip) -> bool {
        self.base() == Some(clip.track.as_str())
    }

    pub fn media(&self, clip: &Clip) -> Option<&'a Media> {
        self.project.media(clip.media_id()?)
    }

    /// The media a clip's sound came from: a file with its music taken out is still its footage's.
    pub fn source(&self, clip: &Clip) -> Option<&'a Media> {
        let media = self.media(clip)?;
        Some(crate::mcp::tools::footage::sound_source(
            self.project,
            media,
        ))
    }

    pub fn is_footage(&self, clip: &Clip) -> bool {
        is_video(clip)
            && self
                .media(clip)
                .is_some_and(|media| media.kind == MediaKind::Video && media.effect.is_none())
    }

    /// A clip that plays music: the team library's, or any sound file a song long that isn't narration or footage's.
    pub fn is_music(&self, clip: &Clip) -> bool {
        is_audio(clip) && !is_narration(clip) && self.source(clip).is_some_and(is_music_file)
    }

    /// A clip's value for an animated parameter at `frame` of it.
    pub fn keyed(clip: &Clip, param: &str, frame: f32, base: f32) -> f64 {
        f64::from(
            clip.keyframes
                .get(param)
                .filter(|keys| !keys.is_empty())
                .and_then(|keys| edit_core::sample(keys, frame))
                .unwrap_or(base),
        )
    }

    /// A clip's framing at `frame` of it: x, y, scale.
    #[allow(clippy::cast_precision_loss)]
    pub fn framing(clip: &Clip, frame: i64) -> (f64, f64, f64) {
        let own = clip.transform().copied().unwrap_or_default();
        let Transform { x, y, scale, .. } = own;
        let at = frame as f32;
        (
            Self::keyed(clip, "x", at, x),
            Self::keyed(clip, "y", at, y),
            Self::keyed(clip, "scale", at, scale),
        )
    }

    /// The scale that fits a media whole in the frame (what a clip's scale 1 is), and its size.
    pub fn fit(&self, media: &Media) -> (f64, f64, f64) {
        let (width, height) = self.frame();
        let w = if media.width == 0 {
            width
        } else {
            f64::from(media.width)
        };
        let h = if media.height == 0 {
            height
        } else {
            f64::from(media.height)
        };
        ((width / w).min(height / h), w, h)
    }

    pub fn frame(&self) -> (f64, f64) {
        (
            f64::from(self.project.settings.width.max(1)),
            f64::from(self.project.settings.height.max(1)),
        )
    }

    /// Where a reused finished video of ours plays (its subtitles and mutes are in it).
    pub fn reused(&self) -> Vec<(i64, i64)> {
        let reused = crate::clean::reused_media(self.project);
        self.clips()
            .filter(|clip| clip.media_id().is_some_and(|id| reused.contains(id)))
            .map(|clip| (clip.start, clip.end()))
            .collect()
    }

    /// The footage's own sound as heard, its music taken out or not.
    pub fn footage_sound(&self) -> impl Iterator<Item = &'a Clip> + '_ {
        self.project.clips.iter().filter(move |clip| {
            is_audio(clip)
                && self.heard(clip)
                && self
                    .source(clip)
                    .is_some_and(|media| media.kind == MediaKind::Video)
        })
    }

    /// The footage a media is: a cleaned copy counts as its original.
    pub fn footage_id<'b>(&self, id: &'b str) -> &'b str
    where
        'a: 'b,
    {
        self.project
            .media(id)
            .and_then(|media| media.cleaned_from.as_deref())
            .unwrap_or(id)
    }

    /// Narration cut-ins in the script.
    pub fn cut_ins(&self) -> usize {
        self.project
            .script
            .iter()
            .flat_map(|script| &script.blocks)
            .filter(|block| matches!(block, edit_core::ScriptBlock::Narration { .. }))
            .count()
    }
}

/// Music by its file: the library's, or a song long.
pub fn is_music_file(media: &Media) -> bool {
    media.kind == MediaKind::Audio
        && (media.library == Some(LibraryKind::Music)
            || media.path.contains("/library/music/")
            || media.duration >= 45.0)
}

/// How two clips share the timeline (frames), 0 or less when they don't.
pub fn shared(a: &Clip, b: &Clip) -> i64 {
    a.end().min(b.end()) - a.start.max(b.start)
}

/// Spans joined where they touch or sit within `gap` frames.
pub fn joined(mut spans: Vec<(i64, i64)>, gap: i64) -> Vec<(i64, i64)> {
    spans.sort_unstable();
    let mut out: Vec<(i64, i64)> = Vec::new();
    for (from, to) in spans {
        match out.last_mut() {
            Some(last) if from <= last.1.saturating_add(gap) => last.1 = last.1.max(to),
            _ => out.push((from, to)),
        }
    }
    out
}

/// Frames of [from, to) that `over` leaves uncovered.
pub fn uncovered(from: i64, to: i64, over: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    let mut at = from;
    let mut out = Vec::new();
    for (start, end) in joined(over, 0) {
        if end <= at || start >= to {
            continue;
        }
        if start > at {
            out.push((at, start));
        }
        at = at.max(end);
    }
    if at < to {
        out.push((at, to));
    }
    out
}
