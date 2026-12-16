//! Footage an export can't read (missing_media.ts `held` and `playable`, the two an export asks): a file no longer on
//! this machine with no cloud copy holds the export ("The export waits: …"), unless the person went on without it
//! (`<home>/footage-gone-without.json`), when it plays nothing, its time kept.
//!
//! The same two calls, by the same names and words, as Slice 3a's `missing_media` (the top bar's cloud, its Retry
//! and Go on without, and the job row that tries again by itself): that module takes this one's place where both are.

use std::collections::HashSet;
use std::path::Path;

use edit_core::{ClipContent, Media, Project};
use serde_json::{json, Map, Value};

use crate::files::is_file;

/// The media of project `id` the person went on without.
fn waived(home: &Path, id: &str) -> Vec<String> {
    std::fs::read(home.join("footage-gone-without.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Map<String, Value>>(&bytes).ok())
        .and_then(|found| found.get(id).and_then(Value::as_array).cloned())
        .map(|list| {
            list.iter()
                .filter_map(|one| one.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Whether `media` is something Edit makes for the edit (a coded effect, a map shot or its stand-in, smoothed
/// slow motion, a cleaned strip): Edit's to make again, never "didn't come in".
fn made_here(home: &Path, media: &Media) -> bool {
    let name = Path::new(&media.path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if media.effect.is_some()
        || media.cleans.is_some()
        || (name.starts_with("map-") && name.ends_with("-first.jpg"))
    {
        return true;
    }
    let own = format!("{}/", home.join("media").display());
    media.path.strip_prefix(&own).is_some_and(|rest| {
        let mut parts = rest.splitn(3, '/');
        let (_, kind) = (parts.next(), parts.next());
        parts.next().is_some() && matches!(kind, Some("effect-renders" | "maps" | "smooth"))
    })
}

/// The timeline's footage that isn't here, has no cloud copy, isn't Edit's own and wasn't gone on without.
fn missing<'a>(home: &Path, project: &'a Project) -> Vec<&'a Media> {
    // A clip on a sparse cleaned copy past where it's clean plays its original there (edit-core cleaned.rs).
    let used: HashSet<&str> = project
        .clips
        .iter()
        .filter_map(|clip| clip.media_id())
        .chain(
            project
                .clips
                .iter()
                .filter_map(|clip| project.clip_picture(clip).map(|media| media.id.as_str())),
        )
        .collect();
    let left: HashSet<String> = waived(home, &project.id).into_iter().collect();
    project
        .media
        .iter()
        .filter(|media| used.contains(media.id.as_str()))
        .filter(|media| media.cloud.is_none() && !is_file(Path::new(&media.path)))
        .filter(|media| !made_here(home, media) && !left.contains(&media.id))
        .collect()
}

/// Why an export of `project` waits, or `None` when its footage is all here (or gone on without).
pub fn held(home: &Path, project: &Project) -> Option<String> {
    let names: Vec<&str> = missing(home, project)
        .iter()
        .map(|media| media.name.as_str())
        .collect();
    if names.is_empty() {
        return None;
    }
    let listed = match names.as_slice() {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    Some(format!(
        "The export waits: {} {} didn't come in: {listed}. Retry it at the cloud in the top bar, or go on without it there.",
        names.len(),
        if names.len() == 1 { "file" } else { "files" }
    ))
}

/// `project` as an export reads it: footage gone on without plays nothing, each of its pictures an empty card of
/// the same length, its sound left out.
pub fn playable(home: &Path, project: &Project) -> Project {
    let without: HashSet<String> = waived(home, &project.id).into_iter().collect();
    let gone: HashSet<&str> = project
        .media
        .iter()
        .filter(|media| without.contains(&media.id) && !is_file(Path::new(&media.path)))
        .map(|media| media.id.as_str())
        .collect();
    if gone.is_empty() {
        return project.clone();
    }
    let mut out = project.clone();
    out.clips = project
        .clips
        .iter()
        .filter_map(|clip| {
            let Some(media) = clip.media_id() else {
                return Some(clip.clone());
            };
            if !gone.contains(media) {
                return Some(clip.clone());
            }
            if !matches!(clip.content, ClipContent::Video { .. }) {
                return None;
            }
            let mut card = clip.clone();
            card.keyframes.clear();
            card.content = serde_json::from_value(json!({
                "type": "solid",
                "fill": [0, 0, 0, 0],
                "opacity": 0,
            }))
            .ok()?;
            Some(card)
        })
        .collect();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn footage_not_here_holds_the_export_until_it_is_gone_on_without() {
        let home = tempfile::tempdir().unwrap();
        let project: Project = serde_json::from_value(json!({
            "version": 1, "id": "p", "name": "P", "settings": {"width": 320, "height": 180, "fps": 30},
            "tracks": [{"id": "v1", "kind": "video", "name": "V1"}],
            "media": [{"id": "m1", "name": "CH03.avi", "path": "/nowhere/CH03.avi", "kind": "video",
                       "duration": 10.0, "width": 320, "height": 180, "fps": 30.0, "has_audio": false}],
            "clips": [{"id": "c1", "track": "v1", "start": 0, "duration": 30, "type": "video",
                       "media": "m1", "source_in": 0.0}]
        }))
        .unwrap();
        assert_eq!(
            held(home.path(), &project).as_deref(),
            Some("The export waits: 1 file didn't come in: CH03.avi. Retry it at the cloud in the top bar, or go on without it there.")
        );
        std::fs::write(
            home.path().join("footage-gone-without.json"),
            r#"{"p": ["m1"]}"#,
        )
        .unwrap();
        assert_eq!(held(home.path(), &project), None);
        let read = playable(home.path(), &project);
        assert_eq!(read.clips.len(), 1);
        assert!(read.clips[0].media_id().is_none());
    }
}
