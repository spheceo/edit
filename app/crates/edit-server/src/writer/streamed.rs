//! Footage that goes to the cloud as it's imported (script/streamed.ts): each recording's original goes to Edit's
//! originals (R2 at `edit/originals/<source>/<name>`, and the media registry, `edit:getMedia`/`edit:putMedia`), as the
//! handoff would have put it. A YouTube video is downloaded by yt-dlp into the script's `.originals/` (a dot folder the
//! script's sync, recordings and room rounds leave alone), uploaded, and kept while there's room. One the cloud has
//! already is read from there and never downloaded again. `edit-shared.json` says what's in the cloud
//! (`[{source, key, file}]`), so the handoff shares the words and never uploads the footage again.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value};

use super::sources;
use crate::cloud::Verb;
use crate::files::write_atomic;
use crate::{diag, App};

/// How long a cloud original's address works for the FFmpeg that reads it.
const READ_SECONDS: u64 = 6 * 3600;

/// A file name as Edit keeps it in a key: no slashes or control characters, at most 120 characters (a long one
/// keeps its extension).
pub fn segment(name: &str) -> String {
    let replaced: String = name
        .chars()
        .map(|char| {
            if matches!(char, '/' | '\\' | ':' | '\0') {
                '_'
            } else {
                char
            }
        })
        .collect();
    let cleaned: String = replaced
        .trim_start_matches('.')
        .chars()
        .filter(|char| !char.is_control())
        .collect::<String>()
        .trim()
        .to_owned();
    let cleaned = if cleaned.is_empty() {
        "footage.mp4".to_owned()
    } else {
        cleaned
    };
    if cleaned.chars().count() <= 120 {
        return cleaned;
    }
    let extension = cleaned
        .rsplit_once('.')
        .map(|(_, extension)| extension)
        .filter(|extension| extension.len() < 10)
        .map(|extension| format!(".{extension}"))
        .unwrap_or_default();
    format!(
        "{}{extension}",
        cleaned.chars().take(110).collect::<String>().trim()
    )
}

/// Where a recording's original is in Edit's originals.
pub fn original_key(source: &str, name: &str) -> String {
    format!(
        "edit/originals/{}/{}",
        source.replacen(':', "/", 1),
        segment(name)
    )
}

/// Notes that the script's recording `source` is in Edit's originals at `key` (`file`: its copy in the folder).
pub fn keep_shared(dir: &Path, file: Option<&Path>, source: &str, key: &str) {
    let path = dir.join("edit-shared.json");
    let mut kept: Vec<Value> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    kept.retain(|entry| entry.get("source").and_then(Value::as_str) != Some(source));
    let relative = file
        .and_then(|file| file.strip_prefix(dir).ok())
        .map(|relative| relative.to_string_lossy().replace('\\', "/"));
    kept.push(json!({"source": source, "key": key, "file": relative}));
    let _ = write_atomic(&path, super::store::pretty(&json!(kept)).as_bytes());
}

/// Where a recording's original is in the cloud, and an address FFmpeg reads it from.
#[derive(Clone, Debug)]
pub struct InCloud {
    pub source: String,
    pub key: String,
    pub name: String,
    pub size: u64,
    pub url: String,
    /// This Mac's whole copy, read in place of `url`.
    pub here: Option<PathBuf>,
}

/// A YouTube video's original in Edit's originals: the cloud's when it's there, else downloaded here and put there.
pub async fn from_youtube(
    app: &Arc<App>,
    dir: &Path,
    url: &str,
    on_percent: Option<Arc<dyn Fn(u32) + Send + Sync>>,
) -> Result<InCloud, String> {
    let id = sources::video_id(url).ok_or_else(|| format!("{url} isn't a YouTube video link."))?;
    let source = format!("youtube:{id}");
    let record = app
        .cloud
        .query("edit:getMedia", &json!({"source": source}))
        .await
        .map_err(|failure| failure.message())?;
    let known_key = record
        .get("originalKey")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if record.get("originalReady") == Some(&json!(true)) {
        if let Some(key) = &known_key {
            let url = app
                .cloud
                .presign(key, Verb::Get, Some(READ_SECONDS), false)
                .await
                .map_err(|error| error.message().to_owned())?;
            keep_shared(dir, None, &source, key);
            return Ok(InCloud {
                source,
                key: key.clone(),
                name: record
                    .get("name")
                    .and_then(Value::as_str)
                    .map_or_else(|| format!("{id}.mp4"), str::to_owned),
                size: record.get("size").and_then(Value::as_u64).unwrap_or(0),
                url,
                here: None,
            });
        }
    }
    let title = sources::title(app, url)
        .await
        .unwrap_or_else(|_| id.clone());
    let name = segment(&format!("{title} [{id}].mp4"));
    let key = known_key.unwrap_or_else(|| original_key(&source, &name));
    if record.is_null() {
        app.cloud
            .mutation(
                "edit:putMedia",
                &json!({"source": source, "name": name, "originalKey": key, "size": 0}),
            )
            .await
            .map_err(|failure| failure.message())?;
    }
    let path = dir
        .join(".originals")
        .join(format!("youtube-{id}"))
        .join(&name);
    let fail = |error: String| {
        let (app, source) = (Arc::clone(app), source.clone());
        async move {
            // Half a video is never left as the original: none is ready until this one is.
            let _ = app
                .cloud
                .mutation(
                    "edit:putMedia",
                    &json!({"source": source, "originalReady": false}),
                )
                .await;
            error
        }
    };
    if let Err(error) = sources::fetch_video(app, url, &path, on_percent, None).await {
        let _ = std::fs::remove_dir_all(path.parent().unwrap_or(&path));
        return Err(fail(error).await);
    }
    let size = std::fs::metadata(&path).map_or(0, |meta| meta.len());
    if let Err(error) = app.cloud.upload_file(&path, &key, None, None).await {
        return Err(fail(error.message().to_owned()).await);
    }
    app.cloud
        .mutation(
            "edit:putMedia",
            &json!({"source": source, "originalReady": true, "size": size}),
        )
        .await
        .map_err(|failure| failure.message())?;
    keep_shared(dir, Some(&path), &source, &key);
    let url = app
        .cloud
        .presign(&key, Verb::Get, Some(READ_SECONDS), false)
        .await
        .map_err(|error| error.message().to_owned())?;
    diag::info(
        "writer",
        &format!(
            "YouTube {id} downloaded and put in Edit's originals ({} MB); its copy on {} stays while there's room",
            size / 1_000_000,
            app.machine
        ),
    );
    Ok(InCloud {
        source,
        key,
        name,
        size,
        url,
        here: Some(path),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_kept_as_edit_keys_it() {
        assert_eq!(segment("a/b:c.mp4"), "a_b_c.mp4");
        assert_eq!(segment("..hidden.mp4"), "hidden.mp4");
        assert_eq!(segment(""), "footage.mp4");
        let long = format!("{}.mp4", "x".repeat(200));
        assert_eq!(segment(&long), format!("{}.mp4", "x".repeat(110)));
        assert_eq!(
            original_key("youtube:abc", "T [abc].mp4"),
            "edit/originals/youtube/abc/T [abc].mp4"
        );
    }
}
