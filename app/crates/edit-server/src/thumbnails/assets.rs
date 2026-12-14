//! The overlays and pictures a thumbnail can put on (thumbnails/assets.ts): Edit's own (in the binary, from
//! assets/thumbnails/) and the team's (on R2 under edit/thumbnails/assets/, listed in mamagi). Pictures read from R2
//! are kept on this computer (`<cache>/thumbnails/`) after the first time.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::cloud;
use crate::team_docs::Failure;
use crate::App;

/// Edit's own overlay: the team's usual.
pub const REC_OVERLAY: &[u8] =
    include_bytes!("../../../../assets/thumbnails/overlays/bodycam-rec-axon.png");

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

/// Edit's own assets as the list shows them, with their bytes.
pub fn built_in() -> Vec<(Value, &'static [u8])> {
    vec![(
        json!({
            "id": "bodycam-rec",
            "name": "Bodycam REC",
            "note": "The team's usual overlay (most thumbnails have it): a body camera's viewfinder over the whole picture: corner brackets, a red REC dot top left, “AXON 1” top right, a battery bottom left, “cam 01” bottom right. Put it over the whole canvas (0, 0, 1280×720, stretch), above the picture and below any caption.",
            "kind": "overlay",
            "width": 1832,
            "height": 1015,
            "builtIn": true,
        }),
        REC_OVERLAY,
    )]
}

/// Every asset: Edit's, then the team's (read again a minute after).
pub async fn all(app: &App, fresh: bool) -> Result<Vec<Value>, Failure> {
    let kept = app.thumbnails.team_assets.lock().clone();
    let team = match kept {
        Some((at, list)) if !fresh && at.elapsed() < Duration::from_secs(60) => list,
        _ => {
            let list = cloud::team_assets(app).await?;
            *app.thumbnails.team_assets.lock() = Some((Instant::now(), list.clone()));
            list
        }
    };
    let mut out: Vec<Value> = built_in().into_iter().map(|(asset, _)| asset).collect();
    out.extend(team);
    Ok(out)
}

/// Every asset, Edit's own alone when the team's can't be read.
pub async fn all_or_built_in(app: &App) -> Vec<Value> {
    match all(app, false).await {
        Ok(list) => list,
        Err(_) => built_in().into_iter().map(|(asset, _)| asset).collect(),
    }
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
    if let Some((_, bytes)) = built_in().into_iter().find(|(asset, _)| asset["id"] == id) {
        return Ok((bytes.to_vec(), "image/png"));
    }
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
