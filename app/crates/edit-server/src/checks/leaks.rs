//! A light leak gets Swoosh Transition 28 at normal speed and -35 LUFS. New plan operations place it in
//! the same save. Inspect old cuts too, including the short slowed swoosh outside a named transition (#293).

use std::collections::HashMap;
use std::path::Path;

use edit_core::{Clip, ClipContent, LibraryKind, Media, MediaKind, Project};
use serde_json::{json, Value};

use super::{
    sounds, transitions,
    view::{name, pattern, View},
};
use crate::patterns::PatternExt as _;

pub(crate) const NAME: &str = "Swoosh Transition 28";
/// The team's file of it in Drive (Factory 2.0), for a library without one.
pub(crate) const FILE: &str = "10iKHh0c95Vhg3isH8tCCErtfwXRsjoBS";
pub(crate) const TARGET: f64 = -35.0;
pattern!(
    RIGHT,
    r"(?i)^swoosh[ _-]+transition[ _-]+28(?:\.[a-z0-9]+)*$"
);
pattern!(
    SHORT,
    r"(?i)\b(swoosh[ _-]*0?4[ _-]*0?2|short[ _-]+swoosh)\b"
);

pub(crate) fn right(name: &str) -> bool {
    RIGHT.is(name.trim())
}

pub(crate) fn swoosh(media: &Media) -> bool {
    media.kind == MediaKind::Audio
        && media.library != Some(LibraryKind::Music)
        && right(&media.name)
}

fn slowed(clip: &Clip, media: &Media) -> bool {
    media.library != Some(LibraryKind::Music)
        && clip.source_timing().is_some_and(|(_, speed)| speed < 0.999)
        && (SHORT.is(&media.name)
            || SHORT.is(name(clip))
            || (media.duration < 0.3 && media.name.to_ascii_lowercase().contains("swoosh")))
}

struct Leak<'a> {
    visual: &'a Clip,
    at: i64,
    sound: Option<(&'a Clip, &'a Media)>,
}

fn leaks<'a>(view: &'a View<'a>) -> Vec<Leak<'a>> {
    let mut sounds: Vec<_> = sounds::placed(view).filter(|(_, m)| swoosh(m)).collect();
    let mut cuts: Vec<_> = view
        .shown()
        .filter(|c| transitions::is_leak(view, c))
        .collect();
    cuts.sort_unstable_by_key(|c| c.start);
    cuts.into_iter()
        .map(|visual| {
            let at = visual.start + visual.duration / 2;
            // One effect cannot account for two adjacent cuts.
            let sound = sounds
                .iter()
                .enumerate()
                .filter(|(_, (c, _))| c.start < visual.end() && c.end() > visual.start)
                .min_by_key(|(_, (c, _))| (c.start + c.duration / 2).abs_diff(at))
                .map(|(index, _)| index)
                .map(|index| sounds.swap_remove(index));
            Leak { visual, at, sound }
        })
        .collect()
}

pub(crate) fn new_cuts(project: &Project, before: &Project) -> Vec<f64> {
    let view = View::new(project);
    leaks(&view)
        .into_iter()
        .filter(|cut| cut.sound.is_none() && before.clip(&cut.visual.id).is_none())
        .map(|cut| view.seconds(cut.at))
        .collect()
}

/// Use the same short-effect measurement as add_from_library. Never assume the gain from another recording.
pub(crate) fn gain(path: &Path, duration: f64) -> Result<f64, String> {
    let (own, _) = crate::mcp::tools::footage::levels(path, 0., duration)?;
    Ok(TARGET - own)
}

fn correct(view: &View, clip: &Clip, media: &Media, gain: Option<f64>) -> bool {
    let ClipContent::Audio {
        source_in,
        speed,
        mutes,
        lowered,
        ..
    } = &clip.content
    else {
        return false;
    };
    (speed - 1.).abs() < 0.001
        && *source_in < 0.1
        && view.seconds(clip.duration) + source_in >= media.duration - view.seconds(2)
        && mutes.is_empty()
        && lowered.is_empty()
        && !clip.keyframes.contains_key("volume_db")
        && gain.is_some_and(|wanted| (f64::from(clip.volume_db()) - wanted).abs() <= 0.5)
}

/// Read each file once, off the async worker. An unreadable file is never certified by name.
pub(crate) fn issues(view: &View) -> Vec<Value> {
    let mut levels = HashMap::new();
    let mut issues = Vec::new();
    for cut in leaks(view) {
        let valid = cut.sound.is_some_and(|(clip, media)| {
            let db = levels
                .entry(&media.id)
                .or_insert_with(|| gain(Path::new(&media.path), media.duration).ok());
            correct(view, clip, media, *db)
        });
        if !valid {
            issues.push(json!({"kind":"light_leak_sound","clip":cut.visual.id,"at":cut.at,
                "fix":format!("Use the full {NAME} at normal speed and {TARGET} LUFS on this light leak. Check that its file is available.")}));
        }
    }
    for (clip, media) in sounds::placed(view).filter(|(c, m)| slowed(c, m)) {
        issues.push(json!({"kind":"slowed_swoosh","clip":clip.id,"start":clip.start,
           "fix":format!("Replace the slowed {} with {NAME} at normal speed and {TARGET} LUFS.",media.name)}));
    }
    issues
}

pub(crate) fn warning(project: &Project) -> Option<String> {
    let view = View::new(project);
    let problems = issues(&view);
    let at = problems.iter().filter_map(super::place_of).min()?;
    let when = crate::watch::clock(view.seconds(at).floor());
    Some(format!("Check transition audio from {when}. Use {NAME} at normal speed and {TARGET} LUFS for light leaks. Replace any slowed short swooshes."))
}
