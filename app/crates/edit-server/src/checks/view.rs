//! What every check reads of a project: its tracks' order and visibility, a clip's media and the footage its sound came
//! from, its name, and whether it fills the frame; and the patterns clip names are known by.

use std::collections::HashMap;

use edit_core::{Clip, ClipContent, LibraryKind, Media, MediaKind, Project, Track, TrackKind};

pub(crate) use crate::{patterns::Pattern, re as pattern};

/// A project as the checks read it.
pub struct View<'a> {
    pub project: &'a Project,
    pub fps: f64,
    pub total: i64,
    tracks: HashMap<&'a str, (&'a Track, i64)>,
    files: HashMap<&'a str, &'a Media>,
    base: Option<&'a str>,
}

pub fn name(clip: &Clip) -> &str {
    clip.name.as_deref().unwrap_or("")
}

/// A subtitle, by its name ("Subtitle · …").
pub fn is_subtitle(clip: &Clip) -> bool {
    clip.is_text() && name(clip).starts_with("Subtitle")
}

/// Edit's own narration, by the name every voice-over is laid under.
pub fn is_narration(clip: &Clip) -> bool {
    clip.is_audio() && clip.name.as_deref() == Some("Voice-over")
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
        let mut tracks = HashMap::with_capacity(project.tracks.len());
        for (track, level) in project.tracks.iter().zip(0..) {
            // A plan can still have duplicate ids: use the first track, as
            // Project::track does, and the last drawing level as before.
            tracks.entry(track.id.as_str()).or_insert((track, level)).1 = level;
        }
        Self {
            project,
            fps: project.fps(),
            total: project.duration(),
            tracks,
            // On a small project looking directly is faster than hashing each id.
            files: if project.media.len() <= 8 {
                HashMap::new()
            } else {
                crate::media::by_id(&project.media)
            },
            base: project
                .tracks
                .iter()
                .find(|t| t.kind == TrackKind::Video)
                .map(|t| t.id.as_str()),
        }
    }

    fn track(&self, clip: &Clip) -> Option<&'a Track> {
        if self.tracks.len() <= 8 {
            return self.project.track(&clip.track);
        }
        self.tracks
            .get(clip.track.as_str())
            .map(|(track, _)| *track)
    }
    pub fn file(&self, id: &str) -> Option<&'a Media> {
        if self.files.is_empty() {
            self.project.media(id)
        } else {
            self.files.get(id).copied()
        }
    }

    /// Frames of `seconds`.
    pub fn frames(&self, seconds: f64) -> i64 {
        whole(seconds * self.fps)
    }

    pub fn seconds(&self, frames: i64) -> f64 {
        float(frames) / self.fps
    }

    /// Source seconds from the clip's first frame to its end, and playback speed.
    pub fn played(&self, clip: &Clip) -> (f64, f64, f64) {
        let (from, speed) = clip.source_timing().unwrap_or((0.0, 1.0));
        (from, from + self.seconds(clip.duration) * speed, speed)
    }

    pub fn clips(&self) -> impl Iterator<Item = &'a Clip> {
        self.project.clips.iter()
    }

    pub fn visible(&self, clip: &Clip) -> bool {
        self.track(clip).is_some_and(|track| !track.hidden)
    }

    pub fn shown(&self) -> impl Iterator<Item = &'a Clip> + '_ {
        self.project
            .clips
            .iter()
            .filter(move |clip| self.visible(clip))
    }

    pub fn heard(&self, clip: &Clip) -> bool {
        self.track(clip).is_some_and(|track| !track.muted)
    }

    pub fn on_subtitles(&self, clip: &Clip) -> bool {
        self.track(clip).is_some_and(|track| track.subtitles)
    }

    pub fn level(&self, clip: &Clip) -> i64 {
        self.tracks
            .get(clip.track.as_str())
            .map_or(-1, |(_, level)| *level)
    }

    /// The bottom video track: the cut itself.
    pub fn base(&self) -> Option<&'a str> {
        self.base
    }

    pub fn on_base(&self, clip: &Clip) -> bool {
        self.base() == Some(clip.track.as_str())
    }

    pub fn media(&self, clip: &Clip) -> Option<&'a Media> {
        self.file(clip.media_id()?)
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
        clip.is_video()
            && self
                .media(clip)
                .is_some_and(|media| media.kind == MediaKind::Video && media.effect.is_none())
    }

    /// A clip that plays music: the team library's, or any sound file a song long that isn't narration or footage's.
    pub fn is_music(&self, clip: &Clip) -> bool {
        clip.is_audio() && !is_narration(clip) && self.source(clip).is_some_and(is_music_file)
    }

    /// A clip's value for an animated parameter at `frame` of it.
    pub fn keyed(clip: &Clip, param: &str, frame: f32, base: f32) -> f64 {
        f64::from(edit_core::animated(clip, param, frame, base))
    }

    /// A clip's framing at `frame` of it: x, y, scale.
    #[allow(clippy::cast_precision_loss)]
    pub fn framing(clip: &Clip, frame: i64) -> (f64, f64, f64) {
        let own = clip.transform().copied().unwrap_or_default();
        crate::house_rules::framing_at(clip, &own, frame as f32)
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
            clip.is_audio()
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
        self.file(id)
            .and_then(|media| media.cleaned_from.as_deref())
            .unwrap_or(id)
    }

    /// Narration cut-ins in the script.
    pub fn cut_ins(&self) -> usize {
        self.project
            .script_blocks()
            .iter()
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
