//! Read a single clip directly. For a whole pass, reuse the file list, the
//! script's voice-over ids and the link from cleaned audio back to its source.
//! A pass borrows its project, so a later edit can never see an old index.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use edit_core::{Clip, Media, Project};

pub(crate) fn by_id(items: &[Media]) -> HashMap<&str, &Media> {
    // Project::media returns the first match, even before validation.
    items
        .iter()
        .rev()
        .map(|item| (item.id.as_str(), item))
        .collect()
}

/// Whether `clip` is a voice-over (voiceover.ts `isVoiceover`): one the script's narration plays, one
/// place_voiceovers laid ("Voice-over"), or a voice-over project's take ("<voice-over> - Cut-in N").
pub fn is_voiceover(project: &Project, clip: &Clip) -> bool {
    voiceover(
        clip,
        || crate::voiceover::narration_ids(project).any(|id| id == clip.id),
        |id| project.media(id),
    )
}

fn voiceover<'a>(
    clip: &Clip,
    listed: impl FnOnce() -> bool,
    file: impl FnOnce(&str) -> Option<&'a Media>,
) -> bool {
    clip.audio_id().is_some_and(|id| {
        listed()
            || clip
                .name
                .as_deref()
                .is_some_and(|name| name.starts_with("Voice-over"))
            || file(id).is_some_and(|m| m.name.contains(" - Cut-in "))
    })
}

/// The media a sound really plays (music_removed.ts `soundSource`): a cleaned file's original, or the media itself.
pub fn sound_source<'a>(project: &'a Project, media: &'a Media) -> &'a Media {
    crate::house_rules::cleaned_info(media)
        .and_then(|info| project.media(&info.of))
        .unwrap_or(media)
}

/// Source seconds and timeline seconds differ for stretched audio.
pub(crate) struct Sound<'a> {
    pub clip: &'a Clip,
    pub media: &'a Media,
    pub from: f64,
    pub speed: f64,
    pub length: f64,
}

impl Sound<'_> {
    pub fn seconds(&self) -> f64 {
        self.length * self.speed
    }
}

pub(crate) struct Sources<'a> {
    pub project: &'a Project,
    files: HashMap<&'a str, &'a Media>,
    voices: HashSet<&'a str>,
    originals: OnceLock<HashMap<String, Option<String>>>,
}

impl<'a> Sources<'a> {
    pub fn new(project: &'a Project) -> Self {
        Self {
            project,
            // On a small project looking directly is faster than hashing each id.
            files: if project.media.len() <= 8 {
                HashMap::new()
            } else {
                by_id(&project.media)
            },
            voices: crate::voiceover::narration_ids(project).collect(),
            originals: OnceLock::new(),
        }
    }

    pub fn file(&self, id: &str) -> Option<&'a Media> {
        if self.files.is_empty() {
            self.project.media(id)
        } else {
            self.files.get(id).copied()
        }
    }

    /// All sound with a known source, in project order. Some tools also
    /// measure muted tracks, so only the playing iterator excludes them.
    #[allow(clippy::cast_precision_loss)]
    pub fn sounds(&self) -> impl Iterator<Item = Sound<'a>> + '_ {
        let fps = self.project.fps();
        self.project.clips.iter().filter_map(move |clip| {
            let (id, from, speed) = clip.audio_source()?;
            Some(Sound {
                clip,
                media: self.file(id)?,
                from,
                speed,
                length: clip.duration as f64 / fps,
            })
        })
    }

    pub fn playing(&self) -> impl Iterator<Item = Sound<'a>> + '_ {
        self.sounds()
            .filter(|s| !self.project.track(&s.clip.track).is_some_and(|t| t.muted))
    }

    pub fn is_voiceover(&self, clip: &Clip) -> bool {
        voiceover(
            clip,
            || self.voices.contains(clip.id.as_str()),
            |id| self.file(id),
        )
    }

    /// Music removal still needs the original id when the file is missing.
    pub fn original<'b>(&'b self, media: &'b Media) -> &'b str {
        if media.markers.is_empty() {
            return &media.id;
        }
        let originals = self.originals.get_or_init(|| {
            self.project
                .media
                .iter()
                .rev()
                .map(|m| {
                    (
                        m.id.clone(),
                        crate::house_rules::cleaned_info(m).map(|info| info.of),
                    )
                })
                .collect()
        });
        originals
            .get(media.id.as_str())
            .and_then(Option::as_deref)
            .unwrap_or(&media.id)
    }

    pub fn source(&self, media: &'a Media) -> &'a Media {
        let id = self.original(media);
        if id == media.id {
            media
        } else {
            self.file(id).unwrap_or(media)
        }
    }
}
