//! Repeating an identical clean can keep the local master already on the
//! timeline. A receipt is private to this project and cache. Losing it simply
//! falls back to assembling chunks. It can never introduce a file or move a
//! clip, and it never bypasses the handling of stills or derived effects.
//! Shared edits play a proxy URL, which can change as a new preview lands.
//! Validate the actual imported master on disk for both kinds of project.

use super::*;
use edit_engine::media::media_key;

pub(super) struct Receipt {
    path: PathBuf,
    request: u64,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    request: u64,
    media: String,
    file: String,
    chunks: u64,
    encoder: String,
    notes: Vec<String>,
}

fn master(app: &App, copy: &Media) -> Option<PathBuf> {
    let Some(playing) = crate::media::playback_key(&copy.path) else {
        let file = PathBuf::from(&copy.path);
        return file.is_file().then_some(file);
    };
    let cloud = copy.cloud.as_ref()?;
    if !crate::cloud::valid_key(&cloud.original)
        || playing != cloud.proxy.as_deref().unwrap_or(&cloud.original)
    {
        return None;
    }
    let file = crate::cloud_media::local_path(app.media.cache(), &cloud.original);
    crate::cloud_media::complete_copy(&file, cloud.size).then_some(file)
}

impl Receipt {
    #[allow(clippy::too_many_arguments)]
    pub fn for_request(
        directory: &Path,
        project: &str,
        original: &Media,
        input: &Path,
        args: &Args,
        options: &Options,
        detections: &[Value],
        used: &[[f64; 2]],
    ) -> Option<Self> {
        let settings: engine::RemoveOptions =
            serde_json::from_value(Value::Object(options.clone())).ok()?;
        let slot = crate::wyhash::hash(&serde_json::to_vec(&(project, &original.id)).ok()?);
        let request = crate::wyhash::hash(
            &serde_json::to_vec(&(
                engine::CHUNK_VERSION,
                SCAN_VERSION,
                project,
                &original.id,
                media_key(input),
                args.get("encoder"),
                args.get("chunkSeconds"),
                settings,
                detections,
                used,
            ))
            .ok()?,
        );
        Some(Self {
            path: directory.join(format!("master-{slot:016x}.json")),
            request,
        })
    }

    pub fn current(
        &self,
        app: &App,
        project: &Project,
        original: &Media,
        ids: &HashSet<String>,
        used: &[[f64; 2]],
        detections: &[Value],
    ) -> Option<Item> {
        let saved: Saved = serde_json::from_slice(&std::fs::read(&self.path).ok()?).ok()?;
        if saved.request != self.request || saved.chunks == 0 {
            return None;
        }
        let copy = project
            .media
            .iter()
            .find(|m| m.id == saved.media && m.cleaned_from.as_deref() == Some(&original.id))?;
        let file = master(app, copy)?;
        if saved.file != media_key(&file)
            || (used.is_empty() && copy.cleaned_ranges.is_some())
            || !used.iter().all(|[a, b]| clean_through(copy, *a, *b))
            || project
                .clips
                .iter()
                .filter_map(Clip::video_id)
                .any(|id| ids.contains(id) && id != saved.media)
        {
            return None;
        }
        let mut notes = vec![format!(
            "Nothing changed: the timeline already plays this footage's cleaned copy ({}), made with these same settings.",
            saved.media
        )];
        notes.extend(saved.notes);
        Some(Item {
            original_media_id: original.id.clone(),
            cleaned_media_id: saved.media,
            name: original.name.clone(),
            clips_updated: 0,
            detections: detections.to_vec(),
            stats: zero_stats(),
            chunks_total: saved.chunks,
            chunks_reused: saved.chunks,
            chunks_cleaned: 0,
            chunks_copied: 0,
            chunks_unused: 0,
            backend: Some("cached".into()),
            encoder: Some(saved.encoder),
            notes: Some(notes),
        })
    }

    fn save(&self, media: &str, file: &Path, output: &CleanOutput, notes: &[String]) {
        let saved = Saved {
            request: self.request,
            media: media.to_owned(),
            file: media_key(file),
            chunks: output.chunks_total as u64,
            encoder: output.encoder.clone(),
            notes: notes.to_vec(),
        };
        if let Ok(data) = serde_json::to_vec(&saved) {
            let _ = crate::files::write_atomic(&self.path, &data);
        }
    }
}

/// A shared import has already verified and published its own full-resolution
/// copy. Only retire our staging file once verification and still grabs have
/// finished. Local projects continue to use that file directly.
pub(super) fn finish(
    app: &App,
    project_id: &str,
    adopted: &Adopted,
    output: &CleanOutput,
    receipt: Option<Receipt>,
    notes: &[String],
) {
    let Some(live) = app.store.get(project_id) else {
        return;
    };
    let Some(copy) = live.project.media(&adopted.imported_id) else {
        return;
    };
    let Some(file) = master(app, copy) else {
        return;
    };
    if file != output.output {
        let Some(cloud) = &copy.cloud else { return };
        let Some(hash) = cloud.source.strip_prefix("sha256:") else {
            return;
        };
        if crate::cloud_media::original_key(hash, &copy.name) != cloud.original
            || file != crate::cloud_media::local_path(app.media.cache(), &cloud.original)
            || output.output.parent() != Some(&app.store.uploads_dir(project_id).join("cleaned"))
            || cloud.size == 0
            || !crate::cloud_media::complete_copy(&output.output, cloud.size)
            || live
                .project
                .media
                .iter()
                .any(|m| Path::new(&m.path) == output.output)
        {
            return;
        }
        let _ = std::fs::remove_file(&output.output);
    }
    if let Some(receipt) = receipt.filter(|_| adopted.not_covered == 0 && adopted.stayed.is_empty())
    {
        receipt.save(&copy.id, &file, output, notes);
    }
}
