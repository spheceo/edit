//! Repeating an identical clean can keep the local master already on the
//! timeline. A receipt is private to this project and cache. Losing it simply
//! falls back to assembling chunks. It can never introduce a file or move a
//! clip, and it never bypasses the handling of stills or derived effects.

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
        let file = Path::new(&copy.path);
        if !file.is_file()
            || saved.file != media_key(file)
            || (used.is_empty() && copy.cleaned_ranges.is_some())
            || !used.iter().all(|[a, b]| clean_through(copy, *a, *b))
            || project
                .clips
                .iter()
                .filter_map(video_media)
                .any(|id| ids.contains(id) && id != saved.media)
        {
            return None;
        }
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
            notes: (!saved.notes.is_empty()).then_some(saved.notes),
        })
    }

    pub fn save(&self, media: &str, output: &CleanOutput, notes: &[String]) {
        let saved = Saved {
            request: self.request,
            media: media.to_owned(),
            file: media_key(&output.output),
            chunks: output.chunks_total as u64,
            encoder: output.encoder.clone(),
            notes: notes.to_vec(),
        };
        if let Ok(data) = serde_json::to_vec(&saved) {
            let _ = crate::files::write_atomic(&self.path, &data);
        }
    }
}
