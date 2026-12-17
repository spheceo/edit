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

/// The window's sources for `project` (blocking: files are looked at).
pub fn native_sources(app: &App, project: &Project) -> Value {
    let cache = app.store.cache_dir();
    let mut sources = Map::new();
    let mut streamed = HashSet::new();
    let mut sounds = Map::new();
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
        if let Some(key) = stream_key(media.cloud.as_ref(), "proxy") {
            let local = cloud_local_path(&cache, &key);
            let source = if is_file(&local) {
                local.to_string_lossy().into_owned()
            } else if is_file(Path::new(&media.path)) {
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
                sounds.insert(media.id.clone(), json!(source));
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
    app.media.mark_native(&project.id, streamed.clone());
    // Close the race with another project finishing the same download during source selection.
    for key in streamed {
        if is_file(&cloud_local_path(&cache, &key)) {
            app.media.preview_landed(&key);
        }
    }
    json!({
        "cache": cache.to_string_lossy(),
        "sources": sources,
        "sounds": sounds,
        "excerpts": {},
        "of": of,
        "coming": coming,
    })
}
