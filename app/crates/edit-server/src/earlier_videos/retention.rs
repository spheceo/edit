//! Earlier-video excerpts are appended to media as they are imported. Within
//! a title and language, a later import supersedes earlier ones at any end
//! frame. The base edit, every language map and active readers can keep them.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use edit_core::{ClipContent, Media, MediaKind, Project, ScriptBlock};

use crate::App;

pub(crate) fn group(name: &str) -> Option<(&str, &str)> {
    let (title, version) = name.strip_suffix(").mp4")?.rsplit_once(" (")?;
    let (code, version) = version.split_once(", ")?;
    let (end, hash) = version.split_once(", ")?;
    (!title.is_empty()
        && !title.contains(['/', '\\'])
        && crate::in_language::known(code)
        && end.parse::<u64>().is_ok_and(|end| end > 0)
        && hash.len() == 10
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then_some((title, code))
}

/// The raw original holds the imported bytes. The registry may have kept
/// those same bytes under an earlier filename. Masters are re-encoded.
pub(crate) fn exact_original(source: &str, key: &str) -> bool {
    let Some(hash) = source
        .strip_prefix("sha256:")
        .filter(|hash| hash.len() == 64)
    else {
        return false;
    };
    key.strip_prefix(&format!("edit/originals/sha256/{hash}/"))
        .is_some_and(|file| !file.contains('/') && !file.ends_with(".master.mp4"))
        && crate::cloud::valid_key(key)
}

pub(super) fn render_path(dir: &Path, media: &Media) -> Option<PathBuf> {
    if media.kind != MediaKind::Video || media.effect.is_some() || media.library.is_some() {
        return None;
    }
    group(&media.name)?;
    let file = dir.join(&media.name);
    (Path::new(&media.path) == file
        || media
            .cloud
            .as_ref()
            .is_some_and(|cloud| exact_original(&cloud.source, &cloud.original)))
    .then_some(file)
}

fn superseded<'a>(
    project: &'a Project,
    dir: &Path,
    code: Option<&str>,
) -> Vec<(&'a Media, PathBuf)> {
    let mut used: HashSet<&str> = project
        .clips
        .iter()
        .filter_map(|clip| match &clip.content {
            ClipContent::Waveform { media, .. } => media.as_deref(),
            _ => clip.media_id(),
        })
        .collect();
    for entry in project
        .languages
        .values()
        .flat_map(|lang| lang.clips.values())
    {
        used.insert(&entry.from);
        used.extend(entry.media.as_deref());
    }
    if let Some(script) = &project.script {
        for block in &script.blocks {
            if let ScriptBlock::Footage { media, .. } = block {
                used.extend(media.as_deref());
            }
        }
    }
    for media in &project.media {
        used.extend(media.cleaned_from.as_deref());
        used.extend(media.cleans.as_ref().map(|cleans| cleans.media.as_str()));
    }
    let mut newer = HashMap::new();
    let mut older = Vec::new();
    for media in project.media.iter().rev() {
        let Some(key) =
            group(&media.name).filter(|(_, lang)| code.is_none_or(|code| code == *lang))
        else {
            continue;
        };
        let Some(file) = render_path(dir, media) else {
            continue;
        };
        let latest = newer.entry(key).or_insert(&media.name);
        if *latest != &media.name && !used.contains(media.id.as_str()) {
            older.push((media, file));
        }
    }
    older
}

/// Remove the records under the Store's write lock. Unlink only after the
/// save succeeds, so a refused cloud write never leaves the project stranded.
pub(crate) fn retire(
    app: &App,
    id: &str,
    code: Option<&str>,
    protected: impl Fn(&Media, &Path) -> bool,
) -> Vec<PathBuf> {
    let dir = app.store.uploads_dir(id).join("languages");
    if dir.symlink_metadata().is_ok_and(|meta| !meta.is_dir()) {
        return Vec::new();
    }
    let candidates = |project: &Project| -> Vec<(String, PathBuf)> {
        let Some(exports) = app.exports.projects_for_cleanup() else {
            return Vec::new();
        };
        if exports.iter().any(|one| one == id) {
            return Vec::new();
        }
        superseded(project, &dir, code)
            .into_iter()
            .filter(|(media, file)| {
                !file.symlink_metadata().is_ok_and(|meta| meta.is_dir())
                    && !crate::file_pins::pinned(file)
                    && !crate::file_pins::pinned(&media.path)
                    && !media.cloud.as_ref().is_some_and(|cloud| {
                        crate::file_pins::pinned(crate::cloud_media::local_path(
                            &app.store.cache_dir(),
                            &cloud.original,
                        ))
                    })
                    && !protected(media, file)
            })
            .map(|(media, file)| (media.id.clone(), file))
            .collect()
    };
    if app
        .store
        .get(id)
        .is_none_or(|live| candidates(&live.project).is_empty())
    {
        return Vec::new();
    }
    match app.store.update(id, "old-copies", |project| {
        let mut files = HashSet::new();
        let drop: HashSet<_> = candidates(project)
            .into_iter()
            .map(|(id, file)| {
                files.insert(file);
                id
            })
            .collect();
        if drop.is_empty() {
            return Err("the project started using the excerpts again".to_owned());
        }
        project.media.retain(|media| !drop.contains(&media.id));
        // The same path can also be named by another media record.
        files.retain(|path| {
            !project.media.iter().any(|media| {
                Path::new(&media.path) == path
                    || path
                        .file_name()
                        .is_some_and(|name| name == media.name.as_str())
            })
        });
        Ok(files.into_iter().collect())
    }) {
        Ok((_, files)) => files,
        Err(why) => {
            crate::diag::info(
                "cache",
                &format!("{id}: keeping earlier-video excerpts this pass: {why}"),
            );
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_unused_older_versions_of_the_same_title_and_language_go(
    ) -> Result<(), serde_json::Error> {
        let dir = Path::new("/edit/media/p1/languages");
        let mut project = Project::new("p1".into(), "Compilation".into(), Default::default());
        for (id, name) in [
            ("older", "A (story) (es, 30, 0123456789).mp4"),
            ("base", "A (story) (es, 30, 1234567890).mp4"),
            ("mapped", "A (story) (es, 30, 2345678901).mp4"),
            ("current", "A (story) (es, 60, 3456789012).mp4"),
            ("german", "A (story) (de, 30, 4567890123).mp4"),
            ("other", "Another story (es, 30, 0123456789).mp4"),
            ("review", "A (story) (Español).mp4"),
        ] {
            project.media.push(serde_json::from_value(json!({
                "id": id, "name": name, "kind": "video", "duration": 1, "path": dir.join(name)
            }))?);
        }
        project.clips.push(serde_json::from_value(json!({
            "id":"picture","type":"video","media":"base","track":"v1","start":0,"duration":30
        }))?);
        project.languages = serde_json::from_value(json!({
            "es":{"clips":{"picture":{"from":"base","media":"current"}}},
            "fr":{"clips":{"picture":{"from":"base","media":"mapped","own":true}}}
        }))?;
        let retired = superseded(&project, dir, None);
        assert_eq!(
            retired
                .iter()
                .map(|(media, _)| media.id.as_str())
                .collect::<Vec<_>>(),
            ["older"]
        );
        Ok(())
    }
}
