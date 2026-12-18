//! What Edit.app's native preview decodes each picture and sound from (apps/server/src/native_preview.ts): a made
//! preview, else the footage itself; a cloud preview's whole copy here, else the footage when that's here, else this
//! server's loopback stream of it. With the media cache, where the waveforms' levels are.
//!
//! `GET /api/projects/{id}/native-sources` → `{cache, sources, sounds, excerpts, of, coming}`. Streamed sources in use are
//! fetched in playhead order. The window asks again as their whole copies land.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use edit_core::{ClipContent, MediaKind, Project};
use serde_json::{json, Map, Value};

use crate::files::is_file;
use crate::http::host::PLAYBACK_ROUTE;
use crate::media::{cloud_local_path, stream_key};
use crate::App;

fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn present(path: &Path) -> bool {
    crate::drives::metadata_blocking(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

/// The audio extracted for an export can be orders of magnitude smaller
/// than the movie. Never request it until an audio clip actually needs it.
pub(crate) fn sound_key(original: &str) -> Option<String> {
    if !crate::cloud::valid_key(original) || !crate::cloud_media::previewable(original) {
        return None;
    }
    let rest = original.strip_prefix("edit/")?;
    let sound = format!("edit/sound/{rest}.mov");
    crate::cloud::valid_key(&sound).then_some(sound)
}

fn fetch_sound(app: &App, key: String) {
    let Some(app) = app.cloud_media.owner.upgrade() else {
        return;
    };
    let Some(runtime) = tokio::runtime::Handle::try_current()
        .ok()
        .or_else(|| app.effects.runtime())
    else {
        return;
    };
    {
        let mut checked = app.cloud_media.sounds.lock();
        let now = crate::files::now_ms();
        checked.retain(|_, until| *until > now);
        if checked.contains_key(&key) {
            return;
        }
        checked.insert(key.clone(), now + 600_000);
    }
    runtime.spawn(async move {
        match app.cloud.head(&key).await {
            Ok(Some(head)) if head.size > 0 => {
                app.cloud_media.sounds.lock().remove(&key);
                crate::cloud_media::queue_sound(&app, key);
            }
            Err(_) => {
                app.cloud_media.sounds.lock().remove(&key);
            }
            _ => {}
        }
    });
}

/// The window's sources for `project` (blocking: files are looked at).
pub fn native_sources(app: &App, project: &Project) -> Value {
    let cache = app.store.cache_dir();
    let mut sources = Map::new();
    let mut streamed = HashSet::new();
    let mut requested = HashSet::new();
    let heard: HashSet<_> = project
        .clips
        .iter()
        .filter_map(|c| match &c.content {
            ClipContent::Audio { media, .. } => Some(media.as_str()),
            _ => None,
        })
        .collect();
    let mut sounds = Map::new();
    let mut unavailable = Map::new();
    let mut of = Map::new();
    let mut first_use: HashMap<&str, i64> = HashMap::new();
    for clip in &project.clips {
        let media = match &clip.content {
            ClipContent::Video { media, .. } | ClipContent::Audio { media, .. } => media.as_str(),
            _ => continue,
        };
        let at = first_use.entry(media).or_insert(i64::MAX);
        *at = (*at).min(clip.start);
    }
    let mut in_playhead_order: Vec<&edit_core::Media> = project.media.iter().collect();
    in_playhead_order.sort_by_key(|media| {
        first_use
            .get(media.id.as_str())
            .copied()
            .unwrap_or(i64::MAX)
    });
    for media in in_playhead_order {
        let sound =
            media.kind == MediaKind::Audio || (media.kind == MediaKind::Video && media.has_audio);
        if media.kind != MediaKind::Video && media.kind != MediaKind::Image && !sound {
            continue;
        }
        let kind = match media.kind {
            MediaKind::Video => "video",
            MediaKind::Audio => "audio",
            MediaKind::Image => "image",
        };
        of.insert(media.id.clone(), json!(format!("{kind}:{}", media.path)));
        let path = Path::new(&media.path);
        if crate::drives::drive_of(path).is_some() {
            let present = crate::drives::present_blocking(path).and_then(|here| {
                if here {
                    crate::drives::file_blocking(path, |path| std::fs::File::open(path).map(drop))?;
                }
                Ok(here)
            });
            if let Err(why) = present {
                unavailable.insert(media.id.clone(), json!(why.to_string()));
                // The window falls back to the project's path when no override is given.
                let waiting = json!(cache.join(".drive-unavailable"));
                sources.insert(media.id.clone(), waiting.clone());
                sounds.insert(media.id.clone(), waiting);
                continue;
            }
        }
        if let Some(key) = stream_key(media.cloud.as_ref(), "proxy") {
            let local = cloud_local_path(&cache, &key);
            let source = if present(&local) {
                local.to_string_lossy().into_owned()
            } else if present(Path::new(&media.path)) {
                media.path.clone()
            } else {
                if first_use.contains_key(media.id.as_str())
                    && app.cloud.enabled()
                    && !crate::cloud_media::preview_stopped(app, &key)
                {
                    streamed.insert(key.clone());
                }
                format!(
                    "http://127.0.0.1:{}{PLAYBACK_ROUTE}?key={}",
                    app.port(),
                    encode(&key)
                )
            };
            if media.kind != MediaKind::Audio {
                sources.insert(media.id.clone(), json!(source));
            }
            if sound {
                let here = if source.starts_with("http") {
                    media.cloud.as_ref().and_then(|cloud| {
                        let key = sound_key(&cloud.original)?;
                        if let Some(file) =
                            crate::cloud_media::local_original(&cache, &cloud.original, false)
                        {
                            return Some(file);
                        }
                        let stored = cloud_local_path(&cache, &key);
                        if present(&stored) {
                            return Some(stored);
                        }
                        if heard.contains(media.id.as_str())
                            && app.cloud.enabled()
                            && !crate::cloud_media::preview_stopped(app, &key)
                        {
                            requested.insert(key);
                        }
                        None
                    })
                } else {
                    None
                };
                sounds.insert(
                    media.id.clone(),
                    here.map_or_else(|| json!(source), |file| json!(file)),
                );
            }
            continue;
        }
        let paths = app.media.paths(&media.path);
        let made = is_file(&paths.proxy_done);
        if media.kind != MediaKind::Audio {
            let picture = if media.kind == MediaKind::Video && made && is_file(&paths.proxy) {
                paths.proxy.to_string_lossy().into_owned()
            } else {
                media.path.clone()
            };
            sources.insert(media.id.clone(), json!(picture));
        }
        if sound {
            let heard = if made && is_file(&paths.audio) {
                paths.audio.to_string_lossy().into_owned()
            } else {
                media.path.clone()
            };
            sounds.insert(media.id.clone(), json!(heard));
        }
    }
    let files: HashSet<String> = sources
        .values()
        .chain(sounds.values())
        .filter_map(Value::as_str)
        .filter(|source| !source.starts_with("http"))
        .map(str::to_owned)
        .collect();
    app.media.hand(&project.id, files);
    let coming = !streamed.is_empty();
    streamed.extend(requested.iter().cloned());
    app.media.mark_native(&project.id, streamed.clone());
    for key in requested {
        fetch_sound(app, key);
    }
    // Close the race with another project finishing the same download during source selection.
    for key in streamed {
        if present(&cloud_local_path(&cache, &key)) {
            app.media.preview_landed(&key);
        }
    }
    let mut answer = json!({
        "cache": cache.to_string_lossy(),
        "sources": sources,
        "sounds": sounds,
        "excerpts": {},
        "of": of,
        "coming": coming,
    });
    if let Some(fields) = answer.as_object_mut().filter(|_| !unavailable.is_empty()) {
        fields.insert("unavailable".to_owned(), Value::Object(unavailable));
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sound_copies_are_only_named_for_media_and_empty_files_do_not_play() {
        assert_eq!(
            sound_key("edit/originals/drive/id/movie.mp4").as_deref(),
            Some("edit/sound/originals/drive/id/movie.mp4.mov")
        );
        assert_eq!(sound_key("edit/reviews/private/video.mp4"), None);
        assert_eq!(sound_key("edit/originals/../private"), None);
        let file = tempfile::NamedTempFile::new().unwrap();
        assert!(!present(file.path()));
        std::fs::write(file.path(), b"media").unwrap();
        assert!(present(file.path()));
    }
}
