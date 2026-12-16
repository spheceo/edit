//! Footage fetched again from where it came from, once the cloud's copy is gone: a project's footage the footage
//! sweep cleared, brought back when it's opened (archive.rs `bring_back`), and an archived one's on its restore.
//!
//! Where from: the media's `origin` (a Drive file, a YouTube video or a post, and an excerpt's seconds of it, kept by
//! its import), a cloud source that names its place itself (`drive:<id>`, from before imports were hashed), or a link
//! the person gave for one Edit can't fetch. First, though, what's still there: R2 (a sweep's deletion not run yet:
//! marked ready, which drops it) and this machine's own copy (the file it was imported from, a whole copy).
//!
//! Checked before it goes up: a `sha256:` source must hash to the same value. Then it's put back at its own keys
//! (`cloud_media::put_back`) and nothing in the project changes. A Drive file comes back byte for byte, and an excerpt
//! cut again from it as its import cut it (the same keyframe, the same FFmpeg) does too; a YouTube video or a post
//! downloaded again, or a link the person gave, is a new file. One like it (the same kind and sound, the same length
//! within a quarter second, the same shape of picture) is taken only when someone is bringing the footage back: it
//! goes up as a file of its own (new keys, never over the old), the media pointed at it, its analysis carried, and the
//! job says so on its row (`note`). Anything else is refused with why. Edit's own work (not `asked`) takes only the
//! same file: a different one waits for someone to bring it back.
//!
//! Downloads go where a script's import keeps them (`<home>/media/drive/`: `<file id>/`, `youtube/<id>/`,
//! `posts/<hash>/`), so a file already here is used as it is and a Drive download carries on from what it kept.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use edit_core::{Media, MediaKind};
use edit_engine::media::Probe;
use parking_lot::Mutex;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::cloud_media::{self, Record};
use crate::files::is_file;
use crate::{diag, App};

/// How far a copy's length may be from the one it stands for: a quarter second, or half a percent of a long one.
const LENGTH_SLACK: f64 = 0.25;
const LENGTH_SHARE: f64 = 0.005;
/// How far its picture's shape may be.
const SHAPE_SHARE: f64 = 0.02;

/// Fetches under way, by cloud source: one at a time a source.
static GOING: std::sync::LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    std::sync::LazyLock::new(Mutex::default);

/// Where footage can be fetched again from.
#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    Drive(String),
    YouTube(String),
    /// A post's link (a reel, a tweet's video), read by yt-dlp.
    Post(String),
}

/// A media's `origin`, read.
#[derive(Clone, Debug, PartialEq)]
pub struct Origin {
    pub place: Place,
    /// The seconds of the file an excerpt holds; `None`: all of it.
    pub cut: Option<(f64, f64)>,
}

fn place_of(base: &str) -> Option<Place> {
    if let Some(id) = base.strip_prefix("drive:") {
        return cloud_media::drive_id_ok(id).then(|| Place::Drive(id.to_owned()));
    }
    if let Some(id) = base.strip_prefix("youtube:") {
        return cloud_media::youtube_id_ok(id).then(|| Place::YouTube(id.to_owned()));
    }
    if base.starts_with("post:") {
        return crate::writer::preview::post_url(base).map(Place::Post);
    }
    None
}

/// A media's `origin` read; `None` when it names no place Edit fetches from.
pub fn parse(origin: &str) -> Option<Origin> {
    let (base, range) = match origin.split_once('#') {
        Some((base, range)) => (base, Some(range)),
        None => (origin, None),
    };
    let place = place_of(base)?;
    let cut = match range {
        None => None,
        Some(range) => {
            let (from, to) = range.split_once('-')?;
            let (from, to): (f64, f64) = (from.parse().ok()?, to.parse().ok()?);
            if !(from.is_finite() && to.is_finite() && from >= 0.0 && to > from) {
                return None;
            }
            Some((from, to))
        }
    };
    Some(Origin { place, cut })
}

/// A link the person gave, as an `origin`: a Drive file, a YouTube video or a post; `None` for anything else.
pub fn of_link(url: &str) -> Option<String> {
    let url = url.trim();
    if let Some(id) = crate::drive_import::file_id(url) {
        return cloud_media::drive_id_ok(&id).then(|| format!("drive:{id}"));
    }
    if let Some(id) = crate::writer::sources::video_id(url) {
        return Some(format!("youtube:{id}"));
    }
    crate::writer::preview::post_file(url)
}

/// Where a medium is fetched again from: a link given for it, its `origin`, else a cloud source that names its place
/// (whole: an excerpt of one from before imports were hashed isn't cut here).
pub fn origin_of(media: &Media, link: Option<&str>) -> Option<Origin> {
    if let Some(link) = link {
        return parse(link);
    }
    if let Some(origin) = media.origin.as_deref().and_then(parse) {
        return Some(origin);
    }
    let source = media.cloud.as_ref()?.source.as_str();
    (!source.contains('#'))
        .then(|| place_of(source))
        .flatten()
        .map(|place| Origin { place, cut: None })
}

/// Whether a medium can be fetched again as it is (no link needed).
pub fn fetchable(media: &Media) -> bool {
    origin_of(media, None).is_some()
}

fn short_hash(text: &str) -> String {
    let hex = crate::tunnel::hex(&Sha256::digest(text.as_bytes()));
    hex.get(..16).unwrap_or_default().to_owned()
}

/// Downloads `place` whole (what's here already used as it is); its path.
async fn download(app: &Arc<App>, place: &Place, job: &str) -> Result<PathBuf, String> {
    let root = app.store.home().join("media").join("drive");
    match place {
        Place::Drive(file) => {
            let name = crate::drive_import::name_of(app, file).await?;
            crate::drive_import::download(app, &root.join(file), file, &name, job).await
        }
        Place::YouTube(video) => {
            let dest = root
                .join("youtube")
                .join(video)
                .join(format!("{video}.mp4"));
            let url = format!("https://www.youtube.com/watch?v={video}");
            crate::writer::sources::fetch_video(app, &url, &dest, None, None).await?;
            Ok(dest)
        }
        Place::Post(url) => {
            let dest = root.join("posts").join(short_hash(url)).join("post.mp4");
            crate::writer::sources::fetch_with_ytdlp(app, url, &dest, None, None).await?;
            Ok(dest)
        }
    }
}

/// What came back for a medium.
#[derive(Clone, Debug, PartialEq)]
pub enum Back {
    /// Its own file, at its own keys (or it was still in the cloud): the project is as it was.
    Same,
    /// A copy like it, a file of its own: the media now plays it. What's said of it.
    New(String),
}

/// How a file fetched again compares with the media it stands for.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    Same,
    Like,
    Unlike(String),
}

/// `got` (its hash and what it holds) against `media`: the same file by its hash (or, for a source that names no
/// hash, its size), else like it or not.
pub fn verdict(
    media: &Media,
    hex: &str,
    size: u64,
    probe: &Probe,
    record: Option<&Record>,
) -> Verdict {
    let source = media
        .cloud
        .as_ref()
        .map_or("", |cloud| cloud.source.as_str());
    match source.strip_prefix("sha256:") {
        Some(want) if want == hex => return Verdict::Same,
        None if record.is_some_and(|record| record.bytes() == size && size > 0) => {
            return Verdict::Same
        }
        _ => {}
    }
    if probe.kind != media.kind {
        return Verdict::Unlike(format!(
            "it came back as {}, not {}",
            kind_word(probe.kind),
            kind_word(media.kind)
        ));
    }
    let slack = LENGTH_SLACK.max(media.duration * LENGTH_SHARE);
    if (probe.duration - media.duration).abs() > slack {
        return Verdict::Unlike(format!(
            "it came back {:.1} s long, not {:.1} s",
            probe.duration, media.duration
        ));
    }
    if probe.has_audio != media.has_audio {
        return Verdict::Unlike(
            if media.has_audio {
                "it came back without its sound"
            } else {
                "it came back with sound it didn't have"
            }
            .to_owned(),
        );
    }
    if media.kind == MediaKind::Video && media.width > 0 && media.height > 0 {
        let want = f64::from(media.width) / f64::from(media.height);
        let got = f64::from(probe.width) / f64::from(probe.height.max(1));
        if (got - want).abs() > want * SHAPE_SHARE {
            return Verdict::Unlike(format!(
                "its picture came back {}×{}, not the shape of {}×{}",
                probe.width, probe.height, media.width, media.height
            ));
        }
    }
    Verdict::Like
}

fn kind_word(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Video => "a video",
        MediaKind::Audio => "a sound",
        MediaKind::Image => "a picture",
    }
}

/// Fetches `media` of project `id` back into the cloud (one fetch a source at a time): what's still in R2 marked
/// ready, else this machine's own copy, else fetched from `link` (an `origin` the person gave) or where it came from,
/// checked, and put back. `asked`: someone is bringing it back (a copy like it may stand in, the project written as
/// theirs); else Edit's own work, which takes only the same file. `job` is beaten while a download runs.
pub async fn bring(
    app: &Arc<App>,
    id: &str,
    media: &Media,
    link: Option<&str>,
    job: &str,
    asked: bool,
) -> Result<Back, String> {
    let cloud = media
        .cloud
        .clone()
        .ok_or_else(|| "it isn't in the cloud".to_owned())?;
    let gate = Arc::clone(GOING.lock().entry(cloud.source.clone()).or_default());
    let held = gate.lock().await;
    let result = bring_now(app, id, media, link, job, asked).await;
    drop(held);
    GOING.lock().remove(&cloud.source);
    result
}

async fn bring_now(
    app: &Arc<App>,
    id: &str,
    media: &Media,
    link: Option<&str>,
    job: &str,
    asked: bool,
) -> Result<Back, String> {
    let cloud = media
        .cloud
        .clone()
        .ok_or_else(|| "it isn't in the cloud".to_owned())?;
    let record = cloud_media::get_record(app, &cloud.source).await?;
    // Still in R2 (its deletion not run yet, or never cleared): marked ready, which drops a deletion still waiting.
    if link.is_none() && still_there(app, &cloud, record.as_ref()).await? {
        mark_ready(app, &cloud).await?;
        if still_there(app, &cloud, record.as_ref()).await? {
            return Ok(Back::Same);
        }
    }
    let want = cloud.source.strip_prefix("sha256:").map(str::to_owned);
    // This machine's own copy: the file it was imported from, or a whole copy of its original.
    let here = if link.is_none() {
        own_copy(app, &cloud.original, want.as_deref()).await
    } else {
        None
    };
    let file = match here {
        Some(file) => file,
        None => {
            let origin = origin_of(media, link).ok_or_else(|| {
                if cloud.source.starts_with("sha256:") {
                    "It came from someone's disk, so it can't be downloaded again.".to_owned()
                } else {
                    "Edit doesn't know where it came from.".to_owned()
                }
            })?;
            if !asked && !app.jobs.get(job).is_some_and(|row| row.live()) {
                return Err("stopped".to_owned());
            }
            let whole = download(app, &origin.place, job).await?;
            match origin.cut {
                Some((from, to)) => crate::script_import::excerpt_again(&whole, from, to).await?,
                None => whole,
            }
        }
    };
    let (probe, hex, size) = {
        let (worker, path) = (Arc::clone(app), file.clone());
        tokio::task::spawn_blocking(move || -> Result<(Probe, String, u64), String> {
            let probe = edit_engine::media::probe(&path)?;
            let hex = cloud_media::sha256_file(&worker, &path)?;
            let size = std::fs::metadata(&path).map_or(0, |meta| meta.len());
            Ok((probe, hex, size))
        })
        .await
        .map_err(|error| error.to_string())??
    };
    match verdict(media, &hex, size, &probe, record.as_ref()) {
        Verdict::Same => {
            cloud_media::put_back(app, &file, &probe, &cloud, &media.name).await?;
            diag::info(
                "cloud",
                &format!("{id}: {} is back in the cloud", media.name),
            );
            Ok(Back::Same)
        }
        Verdict::Unlike(why) => Err(format!(
            "It came back as a different file ({why}), so it wasn't put in its place."
        )),
        Verdict::Like if !asked => Err(
            "It came back as another file like it, not the same one: it waits for someone to bring it back."
                .to_owned(),
        ),
        Verdict::Like => {
            let made = cloud_media::put_hashed(app, &file, &probe, &media.name, false).await?;
            let origin = link.map(str::to_owned);
            repoint(app, id, media, made, origin).await?;
            let note = "It came back as a new copy: the same footage and length, not the same file.";
            diag::info(
                "cloud",
                &format!(
                    "{id}: {} came back as a new copy of it (sha256:{hex}, was {})",
                    media.name, cloud.source
                ),
            );
            Ok(Back::New(note.to_owned()))
        }
    }
}

/// Whether R2 still holds the medium's original (at its size, when known) and its proxy.
async fn still_there(
    app: &App,
    cloud: &edit_core::CloudMedia,
    record: Option<&Record>,
) -> Result<bool, String> {
    let size = if cloud.size > 0 {
        cloud.size
    } else {
        record.map_or(0, Record::bytes)
    };
    let head = |key: String| async move {
        app.cloud
            .head(&key)
            .await
            .map_err(|error| error.message().to_owned())
    };
    let original = head(cloud.original.clone()).await?;
    if !original.is_some_and(|there| size == 0 || there.size == size) {
        return Ok(false);
    }
    match cloud.proxy.clone().filter(|proxy| *proxy != cloud.original) {
        Some(proxy) => Ok(head(proxy).await?.is_some()),
        None => Ok(true),
    }
}

async fn mark_ready(app: &App, cloud: &edit_core::CloudMedia) -> Result<(), String> {
    let mut fields = json!({ "source": cloud.source, "originalReady": true });
    if let (Some(proxy), Some(map)) = (cloud.proxy.as_deref(), fields.as_object_mut()) {
        map.insert("proxyKey".to_owned(), json!(proxy));
        map.insert("proxyReady".to_owned(), json!(true));
    }
    cloud_media::put_record(app, fields).await
}

/// This machine's own file of `original` (the one it was imported from, unchanged, or a whole copy), when it hashes to
/// `want` (any, for a source that names no hash).
async fn own_copy(app: &Arc<App>, original: &str, want: Option<&str>) -> Option<PathBuf> {
    let cache = app.store.cache_dir();
    let (worker, key, want) = (
        Arc::clone(app),
        original.to_owned(),
        want.map(str::to_owned),
    );
    tokio::task::spawn_blocking(move || {
        let found = cloud_media::local_original(&cache, &key, false)
            .or_else(|| Some(cloud_media::local_path(&cache, &key)).filter(|path| is_file(path)))?;
        match want {
            Some(want) => {
                (cloud_media::sha256_file(&worker, &found).ok()? == want).then_some(found)
            }
            None => Some(found),
        }
    })
    .await
    .ok()
    .flatten()
}

/// Points `media` of `id` at the copy that came back in its place (as the person's work), its analysis carried over.
async fn repoint(
    app: &Arc<App>,
    id: &str,
    media: &Media,
    made: cloud_media::Made,
    origin: Option<String>,
) -> Result<(), String> {
    let (worker, id, media_id, old) = (
        Arc::clone(app),
        id.to_owned(),
        media.id.clone(),
        media.cloud.as_ref().map(|cloud| cloud.source.clone()),
    );
    let cache = app.store.cache_dir();
    let path = made.path.clone();
    let saved = tokio::task::spawn_blocking(move || -> Result<Option<Media>, String> {
        if worker.cloud_projects.is_cloud(&id) {
            worker
                .cloud_projects
                .may_write_blocking(&id, false, false)?;
        }
        let (_, changed) = worker.store.update(&id, "cloud", move |project| {
            let Some(one) = project.media.iter_mut().find(|one| {
                one.id == media_id && one.cloud.as_ref().map(|cloud| cloud.source.clone()) == old
            }) else {
                return Ok(None);
            };
            cloud_media::carry_analysis(&cache, &one.path, &made.path);
            one.path = made.path;
            one.cloud = made.cloud;
            if origin.is_some() {
                one.origin = origin;
            }
            Ok(Some(one.clone()))
        })?;
        if changed.is_some() {
            worker.cloud_projects.wrote(&id, true);
        }
        Ok(changed)
    })
    .await
    .map_err(|error| error.to_string())??;
    let media = saved.ok_or_else(|| "it changed meanwhile".to_owned())?;
    app.media
        .ensure(&path, &crate::media::probe_of(&media), false);
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::Value;

    fn media(value: Value) -> Media {
        serde_json::from_value(value).unwrap()
    }

    fn probe(kind: MediaKind, duration: f64, size: (u32, u32), has_audio: bool) -> Probe {
        Probe {
            kind,
            duration,
            width: size.0,
            height: size.1,
            fps: 30.0,
            has_audio,
        }
    }

    #[test]
    fn origins_and_links_name_where_footage_comes_from() {
        assert_eq!(
            parse("drive:1AbCdEfGhIjKlMn#61.061333-120.5"),
            Some(Origin {
                place: Place::Drive("1AbCdEfGhIjKlMn".into()),
                cut: Some((61.061_333, 120.5)),
            })
        );
        assert_eq!(
            parse("youtube:dQw4w9WgXcQ").map(|one| one.place),
            Some(Place::YouTube("dQw4w9WgXcQ".into()))
        );
        assert_eq!(parse("youtube:short"), None);
        assert_eq!(parse("drive:abc#5-2"), None);
        assert_eq!(parse(&format!("sha256:{}", "a".repeat(64))), None);
        let post = of_link("https://www.instagram.com/reel/DU6q9WeEjRX/?igsh=x").unwrap();
        assert_eq!(
            parse(&post).map(|one| one.place),
            Some(Place::Post(
                "https://www.instagram.com/reel/DU6q9WeEjRX/".into()
            ))
        );
        assert_eq!(
            of_link("https://drive.google.com/file/d/1AbCdEfGhIjKlMn/view?usp=sharing").as_deref(),
            Some("drive:1AbCdEfGhIjKlMn")
        );
        assert_eq!(
            of_link(" https://youtu.be/dQw4w9WgXcQ ").as_deref(),
            Some("youtube:dQw4w9WgXcQ")
        );
        assert_eq!(
            of_link("https://drive.google.com/drive/folders/1AbCdEfGhIjKlMn"),
            None
        );
        assert_eq!(of_link("https://example.com/a.mp4"), None);

        // A source from before imports were hashed names its place; an excerpt of one isn't cut here.
        let legacy = media(json!({
            "id": "m1", "name": "a.mp4", "path": "/x", "kind": "video", "duration": 1.0,
            "cloud": { "source": "drive:1AbCdEfGhIjKlMn", "original": "edit/originals/drive/1AbCdEfGhIjKlMn/a.mp4" },
        }));
        assert!(fetchable(&legacy));
        let mut excerpt = legacy.clone();
        excerpt.cloud.as_mut().unwrap().source = "drive:1AbCdEfGhIjKlMn#1000-2000".into();
        assert!(!fetchable(&excerpt));
        excerpt.origin = Some("youtube:dQw4w9WgXcQ#1-2".into());
        assert!(fetchable(&excerpt));
    }

    #[test]
    fn a_file_back_is_the_same_by_its_hash_and_like_it_by_what_it_holds() {
        let hex = "a".repeat(64);
        let was = media(json!({
            "id": "m1", "name": "a.mp4", "path": "/x", "kind": "video", "duration": 60.0,
            "width": 1920, "height": 1080, "has_audio": true,
            "cloud": { "source": format!("sha256:{hex}"), "original": "edit/originals/sha256/x/a.mp4" },
        }));
        let like = probe(MediaKind::Video, 60.1, (1280, 720), true);
        assert_eq!(verdict(&was, &hex, 10, &like, None), Verdict::Same);
        assert_eq!(verdict(&was, "b", 10, &like, None), Verdict::Like);
        assert!(matches!(
            verdict(&was, "b", 10, &probe(MediaKind::Video, 61.0, (1920, 1080), true), None),
            Verdict::Unlike(why) if why.contains("61.0 s long")
        ));
        assert!(matches!(
            verdict(&was, "b", 10, &probe(MediaKind::Video, 60.0, (1080, 1920), true), None),
            Verdict::Unlike(why) if why.contains("shape")
        ));
        assert!(matches!(
            verdict(&was, "b", 10, &probe(MediaKind::Video, 60.0, (1920, 1080), false), None),
            Verdict::Unlike(why) if why.contains("without its sound")
        ));
        // A source that names no hash: the same by its size.
        let mut legacy = was.clone();
        legacy.cloud.as_mut().unwrap().source = "drive:1AbCdEfGhIjKlMn".into();
        let record = Record {
            size: 10.0,
            ..Record::default()
        };
        assert_eq!(
            verdict(&legacy, "b", 10, &like, Some(&record)),
            Verdict::Same
        );
        assert_eq!(
            verdict(&legacy, "b", 11, &like, Some(&record)),
            Verdict::Like
        );
    }
}
