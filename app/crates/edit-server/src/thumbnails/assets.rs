//! The overlays and pictures a thumbnail can put on (thumbnails/assets.ts): the team's, on R2 under
//! edit/thumbnails/assets/ and listed in mamagi (`thumbnails:listAssets`), the REC overlay (`bodycam-rec`) among them
//! since Dec 16 (it was built into the binary before; saved thumbnails still name it `asset:bodycam-rec`). One is
//! added or changed with `add` (POST /api/thumbnails/assets). Pictures read from R2 are kept on this computer
//! (`<cache>/thumbnails/`) after the first time, so one used before still draws offline; the list itself needs the
//! cloud, and without it the library is empty: a layer already on a design keeps its overlay (run.rs `sources_of`)
//! and a drawing that can't fetch one says it's missing rather than failing.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::cloud;
use crate::team_docs::Failure;
use crate::App;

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
        crate::diag::warn(
            "thumbnails",
            &format!("the library (no overlays this time): {}", error.message()),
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
    let key = cloud::put(app, "assets", bytes.clone(), content_type, extension)
        .await
        .map_err(Failure::Said)?;
    if let Err(error) = keep(&app.store.cache_dir(), &key, &bytes) {
        crate::diag::warn("thumbnails", &format!("keeping {key} here: {error}"));
    }
    let note: String = new.note.trim().chars().take(NOTE_MOST).collect();
    let body = json!({ "key": key, "name": new.name, "note": note, "kind": new.kind, "width": width, "height": height });
    cloud::put_asset(app, new.id, &body, &crate::ideas::by(app)).await?;
    *app.thumbnails.team_assets.lock() = None;
    let mut asset = body;
    if let Some(object) = asset.as_object_mut() {
        object.insert("id".to_owned(), json!(new.id));
    }
    Ok(asset)
}

/// Where a picture of `key` is kept on this computer.
pub fn cache_path(cache_dir: &Path, key: &str) -> PathBuf {
    let rest = key.strip_prefix("edit/thumbnails/").unwrap_or(key);
    let name = crate::team_docs::replaced(crate::re!(r"[^\w.-]+"), rest, "_");
    cache_dir.join("thumbnails").join(name)
}

/// Keeps `bytes` on this computer as `key`'s copy (a picture just made, before it goes up).
pub fn keep(cache_dir: &Path, key: &str, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(cache_dir.join("thumbnails"))?;
    crate::files::write_atomic(&cache_path(cache_dir, key), bytes)
}

/// A picture's bytes from R2, kept on this computer after the first time.
pub async fn cached(app: &App, key: &str) -> Result<Vec<u8>, Failure> {
    let path = cache_path(&app.store.cache_dir(), key);
    if let Ok(bytes) = tokio::fs::read(&path).await {
        return Ok(bytes);
    }
    let bytes = cloud::bytes_of(app, key).await?;
    if let Err(error) = keep(&app.store.cache_dir(), key, &bytes) {
        crate::diag::warn("thumbnails", &format!("keeping {key} here: {error}"));
    }
    Ok(bytes)
}

/// Where a picture is on this computer (fetched once), for Claude to read.
pub async fn local_path(app: &App, key: &str) -> Result<PathBuf, Failure> {
    cached(app, key).await?;
    Ok(cache_path(&app.store.cache_dir(), key))
}

/// A picture as tall as a chat's tile on a sharp screen (lib/tiles.ts), and its type: tens of KB where the picture is
/// megabytes, which on the website go up this computer's own connection. Made once and kept beside it; a picture
/// ffmpeg can't read is given whole.
pub async fn small(app: &App, key: &str) -> Result<(Vec<u8>, &'static str), Failure> {
    let bytes = cached(app, key).await?;
    // A PNG that can be see-through (its colour type: grey or colour with alpha) stays one.
    let clear = key.ends_with(".png") && matches!(bytes.get(25), Some(4 | 6));
    let (extension, codec) = if clear {
        ("png", "png")
    } else {
        ("jpg", "mjpeg")
    };
    let shrunk = format!("{key}.small.{extension}");
    let cache = app.store.cache_dir();
    if let Ok(kept) = tokio::fs::read(cache_path(&cache, &shrunk)).await {
        return Ok((kept, type_of(&shrunk)));
    }
    let mut argv = vec![crate::config::tool("ffmpeg").to_string_lossy().into_owned()];
    argv.extend(["-hide_banner", "-loglevel", "error", "-i"].map(str::to_owned));
    argv.push(cache_path(&cache, key).to_string_lossy().into_owned());
    let options =
        format!("-vf scale=-2:'min(192,ih)' -frames:v 1 -q:v 3 -c:v {codec} -f image2pipe -");
    argv.extend(options.split(' ').map(str::to_owned));
    match crate::process::run_async(argv, Duration::from_secs(20)).await {
        Ok(done) if done.status.success() && !done.stdout.is_empty() => {
            if let Err(error) = keep(&cache, &shrunk, &done.stdout) {
                crate::diag::warn("thumbnails", &format!("keeping {shrunk} here: {error}"));
            }
            Ok((done.stdout, type_of(&shrunk)))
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
            .and_then(|one| one.get("key"))
            .and_then(Value::as_str)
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
