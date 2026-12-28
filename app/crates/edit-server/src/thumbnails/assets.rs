//! The overlays and pictures a thumbnail can put on (thumbnails/assets.ts): the team's, on R2 under
//! edit/thumbnails/assets/ and listed in mamagi (`thumbnails:listAssets`), the REC overlay (`bodycam-rec`) among them
//! since Dec 16 (it was built into the binary before; saved thumbnails still name it `asset:bodycam-rec`). One is
//! added or changed with `add` (POST /api/thumbnails/assets). Pictures read from R2 are kept on this computer
//! (`<cache>/thumbnails/`) after the first time, so one used before still draws offline; the list itself needs the
//! cloud, and without it the library is empty: a layer already on a design keeps its overlay (run.rs `sources_of`)
//! and a drawing that can't fetch one says it's missing rather than failing.

use crate::fields::Fields as _;
use crate::fields::ObjectField as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::cloud;
use crate::team_docs::Failure;
use crate::{App, ResultMessage};

/// The house's fonts, by the name the page asks for.
pub const FONT_FILES: [(&str, &[u8]); 3] = [
    (
        "Montserrat.ttf",
        include_bytes!("../../../../assets/thumbnails/fonts/Montserrat.ttf"),
    ),
    (
        "Arabic-font-2013.ttf",
        include_bytes!("../../../../assets/thumbnails/fonts/Arabic-font-2013.ttf"),
    ),
    (
        "ITCAvantGardeGothic-Bold.otf",
        include_bytes!("../../../../assets/thumbnails/fonts/ITCAvantGardeGothic-Bold.otf"),
    ),
];

/// Every asset (read again a minute after).
pub async fn all(app: &App, fresh: bool) -> Result<Vec<Value>, Failure> {
    let kept = app.thumbnails.team_assets.lock().clone();
    match kept {
        Some((at, list)) if !fresh && at.elapsed() < Duration::from_secs(60) => Ok(list),
        _ => {
            let list = cloud::team_assets(app).await?;
            *app.thumbnails.team_assets.lock() = Some((Instant::now(), list.clone()));
            Ok(list)
        }
    }
}

/// Every asset, none when the cloud can't be read (the log says why).
pub async fn all_or_none(app: &App) -> Vec<Value> {
    all(app, false).await.unwrap_or_else(|error| {
        crate::diag::warn!(
            "thumbnails",
            "the library (no overlays this time): {}",
            error.message()
        );
        Vec::new()
    })
}

/// The longest note an asset keeps (the relay refuses a body past 16 KB).
const NOTE_MOST: usize = 2000;

/// One of the team's overlays or pictures as it's added: its id, name, what it is and where it goes, for Claude
/// (the note), and its kind ("overlay" | "sticker").
pub struct NewAsset<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub note: &'a str,
    pub kind: &'a str,
}

/// Adds one of the team's overlays or pictures, or changes one (`id` the same: its picture and words replaced): the
/// picture to R2 under edit/thumbnails/assets/ (named by its hash), then its row. The asset as the list shows it.
pub async fn add(
    app: &App,
    new: &NewAsset<'_>,
    bytes: Vec<u8>,
    content_type: &str,
    extension: &str,
) -> Result<Value, Failure> {
    let Some((width, height)) = super::size::size_of(&bytes) else {
        return Err(Failure::Said("That picture can't be read.".to_owned()));
    };
    let key = upload(app, "assets", bytes, content_type, extension)
        .await
        .map_err(Failure::Said)?;
    let note: String = new.note.trim().chars().take(NOTE_MOST).collect();
    let body = json!({ "key": key, "name": new.name, "note": note, "kind": new.kind, "width": width, "height": height });
    cloud::put_asset(app, new.id, &body, &crate::ideas::by(app)).await?;
    *app.thumbnails.team_assets.lock() = None;
    let mut asset = body;
    asset.put_if_object("id", json!(new.id));
    Ok(asset)
}

/// Where a picture of `key` is kept on this computer.
pub fn cache_path(cache_dir: &Path, key: &str) -> PathBuf {
    let rest = key.strip_prefix("edit/thumbnails/").unwrap_or(key);
    let name = crate::patterns::replaced(crate::re!(r"[^\w.-]+"), rest, "_");
    cache_dir.join("thumbnails").join(name)
}

/// Keep a successful upload on this computer for the chat and the agent.
pub(crate) async fn upload(
    app: &App,
    folder: &str,
    bytes: Vec<u8>,
    kind: &str,
    extension: &str,
) -> Result<String, String> {
    let data = axum::body::Bytes::from(bytes);
    let key = cloud::put(app, folder, data.clone(), kind, extension).await?;
    keep(app, &key, data).await?;
    Ok(key)
}

/// A disk error shouldn't make a team picture unreadable. Pass its buffer
/// back to the caller even if the local cache is full.
pub(super) async fn keep<T: AsRef<[u8]> + Send + 'static>(
    app: &App,
    key: &str,
    bytes: T,
) -> Result<T, String> {
    let cache = app.store.cache_dir();
    let key = key.to_owned();
    crate::blocking(move || {
        let result = std::fs::create_dir_all(cache.join("thumbnails"))
            .and_then(|()| crate::files::write_atomic(&cache_path(&cache, &key), bytes.as_ref()));
        if let Err(error) = result {
            crate::diag::warn!("thumbnails", "keeping {key} here: {error}");
        }
        bytes
    })
    .await
}

/// A picture's bytes from R2, kept on this computer after the first time.
pub async fn cached(app: &App, key: &str) -> Result<Vec<u8>, Failure> {
    let path = cache_path(&app.store.cache_dir(), key);
    if let Ok(bytes) = tokio::fs::read(&path).await {
        return Ok(bytes);
    }
    let bytes = cloud::bytes_of(app, key).await?;
    keep(app, key, bytes).await.map_err(Failure::Said)
}

/// A turn needs a file, not a second copy in memory. If the cache was
/// evicted, the downloaded bytes can still be used when its disk is full.
pub(super) async fn copy_to(app: &App, key: &str, path: PathBuf) -> Result<PathBuf, String> {
    let cached_file = cache_path(&app.store.cache_dir(), key);
    if tokio::fs::copy(cached_file, &path).await.is_err() {
        let bytes = cached(app, key).await?;
        tokio::fs::write(&path, bytes).await.or_message()?;
    }
    Ok(path)
}

/// A picture as tall as a chat's tile on a sharp screen (lib/tiles.ts), and its type: tens of KB where the picture is
/// megabytes, which on the website go up this computer's own connection. Made once and kept beside it; a picture
/// ffmpeg can't read is given whole.
pub async fn small(app: &App, key: &str) -> Result<(Vec<u8>, &'static str), Failure> {
    // Keys include a hash of the original, so a cached tile is still valid
    // after eviction of that original. Only a PNG can have an alpha tile.
    let cache = app.store.cache_dir();
    for ext in ["jpg", "png"] {
        if ext == "png" && !key.ends_with(".png") {
            continue;
        }
        let tile = format!("{key}.small.{ext}");
        if let Ok(kept) = tokio::fs::read(cache_path(&cache, &tile)).await {
            return Ok((kept, type_of(&tile)));
        }
    }
    let bytes = cached(app, key).await?;
    // A PNG that can be see-through (its colour type: grey or colour with alpha) stays one.
    let clear = key.ends_with(".png") && matches!(bytes.get(25), Some(4 | 6));
    let (extension, codec) = if clear {
        ("png", "png")
    } else {
        ("jpg", "mjpeg")
    };
    let shrunk = format!("{key}.small.{extension}");
    let mut argv = crate::process::quiet_argv(&["-i"]);
    argv.push(cache_path(&cache, key).to_string_lossy().into_owned());
    let options =
        format!("-vf scale=-2:'min(192,ih)' -frames:v 1 -q:v 3 -c:v {codec} -f image2pipe -");
    argv.extend(options.split(' ').map(str::to_owned));
    match crate::process::run_async(argv, Duration::from_secs(20)).await {
        Ok(done) if done.status.success() && !done.stdout.is_empty() => {
            let tile = keep(app, &shrunk, done.stdout)
                .await
                .map_err(Failure::Said)?;
            Ok((tile, type_of(&shrunk)))
        }
        _ => Ok((bytes, type_of(key))),
    }
}

pub fn type_of(key: &str) -> &'static str {
    if key.ends_with(".png") {
        "image/png"
    } else if key.ends_with(".webp") {
        "image/webp"
    } else {
        "image/jpeg"
    }
}

/// An asset's bytes and type.
pub async fn bytes_of(app: &App, id: &str) -> Result<(Vec<u8>, &'static str), Failure> {
    let key_in = |list: &[Value]| {
        list.iter()
            .find(|one| one["id"] == id)
            .and_then(|one| one.string("key"))
            .map(str::to_owned)
    };
    let mut key = key_in(&all(app, false).await?);
    if key.is_none() {
        key = key_in(&all(app, true).await?);
    }
    let Some(key) = key else {
        return Err(Failure::Missing(format!("There's no asset {id}.")));
    };
    Ok((cached(app, &key).await?, type_of(&key)))
}
