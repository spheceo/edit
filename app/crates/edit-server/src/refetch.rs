//! Footage fetched again from where it came from, once the cloud's copy is gone: a project's footage the footage
//! sweep cleared, brought back when it's opened (archive.rs `bring_back`, an archived one's restore), and a live
//! project's footage that's missing on R2, fetched back by itself (`heal`).
//!
//! Where from: the media's `origin` (a Drive file, a YouTube video or a post, and an excerpt's seconds of it, kept by
//! its import), a cloud source that names its place itself (`drive:<id>`, from before imports were hashed), or a link
//! the person gave for one Edit can't fetch. First, though, what's still there: R2 (a sweep's deletion not run yet:
//! marked ready, which drops it) and this machine's own copy (the file it was imported from, a whole copy).
//!
//! Checked before it goes up: a `sha256:` source must hash to the same value. Then it's put back at its own original
//! key (`cloud_media::put_back`); a proxy made as part of restoring the original goes to a key of its own
//! (`proxy_again`: blocks of the old one are
//! kept on Macs and at the relay's edge by its key), and the project's media are pointed at it. When R2 still has the
//! original and only its proxy is gone, the original is read from R2, never fetched from where it came from. A Drive
//! file comes back byte for byte, and an excerpt
//! cut again from it as its import cut it (the same keyframe, the same FFmpeg) does too; a YouTube video or a post
//! downloaded again, or a link the person gave, is a new file. One like it (the same kind and sound, the same length
//! within a quarter second, the same shape of picture) is taken only when someone is bringing the footage back: it
//! goes up as a file of its own (new keys, never over the old), the media pointed at it, its analysis carried, and the
//! job says so on its row (`note`). Anything else is refused with why. Edit's own work (not `asked`) takes only the
//! same file, with one exception: an excerpt cut again from the same Drive file (its size the registry's for the
//! whole file, when it has one). A cut off a keyframe is encoded, and FFmpeg's bytes change between versions, so it
//! rarely comes back byte for byte; it's the same footage, taken as a file of its own. Dec 21: five Drive files of a
//! live project left out of a bring-back (Edit couldn't read their millisecond cuts then) were refused this way on
//! every open, their clips 404ing with nobody left to bring them back. A copy taken keeps where it came from
//! (`origin`, in seconds), so it can be fetched again later.
//!
//! `heal`: a 404 from R2 on a stream or an export's read (`lost`), a registry row not ready long after its upload
//! should have landed (uploads keep theirs fresh while they run), or a proxy made again elsewhere (`look`, as a cloud
//! project opens), starts a durable job (kind `heal`, one per project and source; jobs.rs). Only on the Mac editing
//! the project (its lease held, worked on here: `holds_here`), so one Mac does it and a teammate who only looks at
//! the project never downloads anything; and only for footage that can come back the same: its original still in R2,
//! this Mac's own copy, or a Drive file (a YouTube video or a post is never downloaded again byte for byte, so it waits
//! for someone to bring it back). One fetch per source at a time across the server, a passing failure tried again by
//! failure.rs's schedule (a row still to do is never started over), a failure for good not tried for a day, a
//! person's cancel kept for 30 days (`<home>/cloud/heal-stopped.json`), carried on after a restart. Whether the
//! project's footage was cleared or archived is asked of the cloud as each fetch starts and again just before it marks
//! anything ready: a project the sweep cleared comes back as a person opens it (archive.rs `bring_back`), an
//! archived one by its restore. One that can't come back is said at the top bar's cloud (missing_media.rs), and so is
//! one whose fetch stopped because the project was closed here: Dec 21, 27 files of a live project were half fetched
//! when it was closed, nothing said so, and every export after that rendered into a 404.
//!
//! A proxy read's 404 also starts a smaller repair, once an hour per key on the Mac holding the edit lease.
//! It rebuilds the proxy at the saved key from a local or cloud original or the recorded source. The proxy's ETag
//! keeps the replacement's byte ranges apart from previously cached ranges.
//!
//! Downloads go where a script's import keeps them (`<home>/media/drive/`: `<file id>/`, `youtube/<id>/`,
//! `posts/<hash>/`), so a file already here is used as it is and a Drive download carries on from what it kept.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

mod proxy;

use edit_core::{Media, MediaKind};
use edit_engine::media::Probe;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::cloud_media::{self, Record};
use crate::failure::{self, Failure};
use crate::files::{is_file, now_ms, write_atomic};
use crate::jobs::{self, Job, Resume, Resumers, State};
use crate::{diag, App};

/// The durable job a live project's missing footage is fetched back in.
pub const HEAL: &str = "heal";
/// A registry row not ready this long after it last changed isn't an upload still under way.
pub const STALE_MS: u64 = 6 * 3_600_000;
/// A key R2 said it hasn't isn't looked into again for this long.
const LOST_AGAIN_MS: u64 = 10 * 60_000;
/// A fetch back that failed for good (not a passing failure) isn't started by itself again for this long.
const HEAL_AGAIN_MS: u64 = 24 * 3_600_000;
/// A fetch back a person cancelled isn't started by itself again for this long.
const STOPPED_MS: u64 = 30 * 24 * 3_600_000;

/// How far a copy's length may be from the one it stands for: a quarter second, or half a percent of a long one.
pub(crate) const LENGTH_SLACK: f64 = 0.25;
pub(crate) const LENGTH_SHARE: f64 = 0.005;
/// How far its picture's shape may be.
const SHAPE_SHARE: f64 = 0.02;

/// Fetches under way, by cloud source: one at a time a source.
static GOING: std::sync::LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    std::sync::LazyLock::new(Mutex::default);

/// Fetches back people cancelled, by Edit's home: each job's key and when.
static STOPPED: std::sync::LazyLock<Mutex<HashMap<PathBuf, HashMap<String, u64>>>> =
    std::sync::LazyLock::new(Mutex::default);

/// Keys R2 said it hasn't, and when that was looked into.
static LOST: std::sync::LazyLock<Mutex<HashMap<String, u64>>> =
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
        return crate::script::preview::post_url(base).map(Place::Post);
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
    if let Some(id) = crate::script::sources::video_id(url) {
        return Some(format!("youtube:{id}"));
    }
    crate::script::preview::post_file(url)
}

/// Where a medium is fetched again from: a link given for it, its `origin` in seconds, or its registry source.
/// Drive and YouTube excerpts from older projects store their cut in milliseconds on the registry source.
pub fn origin_of(media: &Media, link: Option<&str>) -> Option<Origin> {
    if let Some(link) = link {
        // A link is to the whole video, as the one it replaces was: an excerpt is the same seconds of it.
        let cut = own_origin(media).and_then(|origin| origin.cut);
        return parse(link).map(|given| Origin {
            cut: given.cut.or(cut),
            ..given
        });
    }
    own_origin(media)
}

fn own_origin(media: &Media) -> Option<Origin> {
    if let Some(origin) = media.origin.as_deref().and_then(parse) {
        return Some(origin);
    }
    let source = &media.cloud.as_ref()?.source;
    let Some((base, range)) = source.split_once('#') else {
        return parse(source);
    };
    let (from, to) = range.split_once('-')?;
    let from = Duration::from_millis(from.parse().ok()?).as_secs_f64();
    let to = Duration::from_millis(to.parse().ok()?).as_secs_f64();
    (to > from).then_some(Origin {
        place: place_of(base)?,
        cut: Some((from, to)),
    })
}

/// Whether a medium can be fetched again as it is (no link needed).
pub fn fetchable(media: &Media) -> bool {
    origin_of(media, None).is_some()
}

/// Why footage gone from the cloud isn't fetched back by itself.
fn waits_because(media: &Media) -> String {
    match origin_of(media, None).map(|origin| origin.place) {
        Some(Place::Drive(_)) => "Its copy in the cloud is gone.",
        Some(_) => "Its copy in the cloud is gone, and downloaded again it's a new file.",
        None if media
            .cloud
            .as_ref()
            .is_some_and(|cloud| cloud.source.starts_with("sha256:")) =>
        {
            "It came from someone's disk, so it can't be downloaded again."
        }
        None => "Edit doesn't know where it came from.",
    }
    .to_owned()
}

fn short_hash(text: &str) -> String {
    let hex = crate::tunnel::hex(&Sha256::digest(text.as_bytes()));
    hex.get(..16).unwrap_or_default().to_owned()
}

/// Downloads `place` whole (what's here already used as it is); its path.
async fn download(app: &Arc<App>, place: &Place, job: &str) -> Result<PathBuf, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let fetch = fetch_from(app, place, job, Arc::clone(&stop));
    tokio::pin!(fetch);
    tokio::select! {
        got = &mut fetch => got,
        () = cancelled(app, job, &stop) => match place {
            // Its stream let go at once; what it kept carries on next time.
            Place::Drive(_) => Err("stopped".to_owned()),
            // yt-dlp's told to stop, and ends as it kills it.
            _ => fetch.await,
        },
    }
}

/// Resolves once `job` isn't under way any more (cancelled, or ended elsewhere), `stop` set; never for no job. Looked
/// at every 2 s; the download it races ending drops it.
async fn cancelled(app: &App, job: &str, stop: &AtomicBool) {
    if job.is_empty() {
        return std::future::pending().await;
    }
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        if !app.jobs.get(job).is_some_and(|row| row.live()) {
            stop.store(true, Ordering::Release);
            return;
        }
    }
}

async fn fetch_from(
    app: &Arc<App>,
    place: &Place,
    job: &str,
    stop: Arc<AtomicBool>,
) -> Result<PathBuf, String> {
    let root = app.store.home().join("media").join("drive");
    let beat: Option<Arc<dyn Fn(u32) + Send + Sync>> = (!job.is_empty()).then(|| {
        let (app, job) = (Arc::clone(app), job.to_owned());
        Arc::new(move |_| app.jobs.beat(&job)) as Arc<dyn Fn(u32) + Send + Sync>
    });
    match place {
        Place::Drive(file) => {
            let name = crate::drive_import::name_of(app, file).await?;
            crate::drive_import::download(app, &root.join(file), file, &name, job, Some(&stop))
                .await
        }
        Place::YouTube(video) => {
            let dest = root
                .join("youtube")
                .join(video)
                .join(format!("{video}.mp4"));
            let url = format!("https://www.youtube.com/watch?v={video}");
            crate::script::sources::fetch_video(app, &url, &dest, beat, Some(stop)).await?;
            Ok(dest)
        }
        Place::Post(url) => {
            let dest = root.join("posts").join(short_hash(url)).join("post.mp4");
            crate::script::sources::fetch_with_ytdlp(app, url, &dest, beat, Some(stop)).await?;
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
            return Verdict::Same;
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

/// An excerpt of a Drive file: cut again from the same file, it's the same footage even when its bytes differ.
fn drive_excerpt(origin: &Origin) -> bool {
    matches!(origin.place, Place::Drive(_)) && origin.cut.is_some()
}

/// `origin` written as a media's `origin` (its cut in seconds); `None` for a post whose link Edit can't name.
pub(crate) fn origin_text(origin: &Origin) -> Option<String> {
    let base = match &origin.place {
        Place::Drive(id) => format!("drive:{id}"),
        Place::YouTube(id) => format!("youtube:{id}"),
        Place::Post(url) => crate::script::preview::post_file(url)?,
    };
    Some(match origin.cut {
        Some((from, to)) => format!("{base}#{from}-{to}"),
        None => base,
    })
}

/// Whether `whole`, an excerpt's Drive file downloaded again, is the file the registry knows for it (its size), when
/// it knows one.
async fn same_drive_file(app: &App, source: &str, whole: &Path) -> Result<bool, String> {
    let base = source.split_once('#').map_or(source, |(base, _)| base);
    if !base.starts_with("drive:") {
        return Ok(true);
    }
    // A master (a smaller encoding of the file) says nothing of the Drive file's own size.
    let Some(want) = cloud_media::get_record(app, base)
        .await?
        .filter(|record| !record.original_key.ends_with(".master.mp4"))
        .map(|record| record.bytes())
        .filter(|bytes| *bytes > 0)
    else {
        return Ok(true);
    };
    let got = tokio::fs::metadata(whole)
        .await
        .map_err(|why| why.to_string())?
        .len();
    Ok(got == want)
}

fn kind_word(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Video => "a video",
        MediaKind::Audio => "a sound",
        MediaKind::Image => "a picture",
    }
}

/// Fetches `media` of project `id` back into the cloud (one fetch a source at a time): what's still in R2 (its proxy,
/// or one made again elsewhere) marked ready, else its original read from R2 or this machine's own copy, else fetched
/// from `link` (an `origin` the person gave) or where it came from, checked, and put back. `asked`: someone is
/// bringing it back (a copy like it may stand in, the project written as theirs); else Edit's own work, which takes
/// only the same file, fetches only from Drive, and asks the cloud before it marks anything ready. `job` is beaten
/// while a download runs.
pub async fn bring(
    app: &Arc<App>,
    id: &str,
    media: &Media,
    link: Option<&str>,
    job: &str,
    asked: bool,
) -> Result<Back, String> {
    let path = Path::new(&media.path);
    if crate::drives::drive_of(path).is_some() {
        crate::drives::present(path)
            .await
            .map_err(|why| why.to_string())?;
    }
    let cloud = media
        .cloud
        .clone()
        .ok_or_else(|| "it isn't in the cloud".to_owned())?;
    let (cache, key) = (app.store.cache_dir(), cloud.original.clone());
    tokio::task::spawn_blocking(move || cloud_media::local_original_checked(&cache, &key, false))
        .await
        .map_err(|why| why.to_string())??;
    one_at_a_time(&cloud.source, bring_now(app, id, media, link, job, asked)).await
}

/// `work` for `source`, once every other for it here has ended.
async fn one_at_a_time<T>(source: &str, work: impl std::future::Future<Output = T>) -> T {
    let gate = Arc::clone(GOING.lock().entry(source.to_owned()).or_default());
    let result = {
        let _held = gate.lock().await;
        work.await
    };
    let mut going = GOING.lock();
    // Held only by the table and this one: nobody else waits on it (each takes its clone under the table's lock).
    if Arc::strong_count(&gate) == 2 {
        going.remove(source);
    }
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
    let size = if cloud.size > 0 {
        cloud.size
    } else {
        record.as_ref().map_or(0, Record::bytes)
    };
    let original_there = link.is_none() && head_at(app, &cloud.original, size).await?;
    let wants_proxy = cloud
        .proxy
        .as_ref()
        .is_some_and(|proxy| *proxy != cloud.original);
    if original_there {
        // Still in R2 (its deletion not run yet, or its proxy made again elsewhere): marked ready, which drops a
        // deletion still waiting, and the media pointed at the proxy there.
        let proxy = if wants_proxy {
            proxy_in_r2(app, &cloud, record.as_ref()).await?
        } else {
            cloud.proxy.clone()
        };
        if !wants_proxy || proxy.is_some() {
            confirm(app, id, asked).await?;
            let now = edit_core::CloudMedia {
                proxy: proxy.or_else(|| cloud.proxy.clone()),
                ..cloud.clone()
            };
            mark_ready(app, &now).await?;
            if still_there(app, &now, record.as_ref()).await? {
                repoint_proxy(app, id, &cloud, &now, asked).await?;
                return Ok(Back::Same);
            }
        }
    }
    let want = cloud.source.strip_prefix("sha256:").map(str::to_owned);
    // Where it was fetched from, when it was (not R2's, nor a copy here).
    let mut fetched: Option<Origin> = None;
    // The original itself (R2's, or a copy here checked by its hash): no need to look at what it holds.
    let (file, own) = if original_there {
        // Only its proxy is gone: the original read from R2, never fetched again from where it came from.
        match own_copy(app, &cloud.original, want.as_deref()).await? {
            Some(file) => (file, true),
            None => {
                let local = cloud_media::local_path(&app.store.cache_dir(), &cloud.original);
                cloud_media::fetch_key(app, &cloud.original, &local).await?;
                (local, true)
            }
        }
    } else {
        // This machine's own copy: the file it was imported from, or a whole copy of its original.
        let here = if link.is_none() {
            own_copy(app, &cloud.original, want.as_deref()).await?
        } else {
            None
        };
        match here {
            Some(file) => (file, true),
            None => {
                let origin = origin_of(media, link).ok_or_else(|| waits_because(media))?;
                if !asked && !matches!(origin.place, Place::Drive(_)) {
                    return Err(
                        "A YouTube video or a post downloaded again is never the same file, so it waits for someone to bring it back."
                            .to_owned(),
                    );
                }
                if !asked && !app.jobs.get(job).is_some_and(|row| row.live()) {
                    return Err("stopped".to_owned());
                }
                let whole = download(app, &origin.place, job).await?;
                let file = match origin.cut {
                    Some((from, to)) => {
                        if !asked && !same_drive_file(app, &cloud.source, &whole).await? {
                            return Err(
                                "Its Drive file changed since it was imported, so it waits for someone to bring it back."
                                    .to_owned(),
                            );
                        }
                        crate::script_import::excerpt_again(&whole, from, to).await?
                    }
                    None => whole,
                };
                fetched = Some(origin);
                (file, false)
            }
        }
    };
    let (probe, hex, size) = {
        let (worker, path) = (Arc::clone(app), file.clone());
        let known = want.clone().filter(|_| own);
        tokio::task::spawn_blocking(move || -> Result<(Probe, String, u64), String> {
            let probe = edit_engine::media::probe(&path)?;
            let hex = match known {
                Some(hex) => hex,
                None => cloud_media::sha256_file(&worker, &path)?,
            };
            let size = crate::drives::metadata_blocking(&path)
                .map_err(|why| why.to_string())?
                .len();
            Ok((probe, hex, size))
        })
        .await
        .map_err(|error| error.to_string())??
    };
    let verdict = if own {
        Verdict::Same
    } else {
        verdict(media, &hex, size, &probe, record.as_ref())
    };
    match verdict {
        Verdict::Same => {
            confirm(app, id, asked).await?;
            let now = cloud_media::put_back(app, &file, &probe, &cloud, &media.name).await?;
            repoint_proxy(app, id, &cloud, &now, asked).await?;
            diag::info(
                "cloud",
                &format!("{id}: {} is back in the cloud", media.name),
            );
            Ok(Back::Same)
        }
        Verdict::Unlike(why) => Err(format!(
            "It came back as a different file ({why}), so it wasn't put in its place."
        )),
        Verdict::Like if !asked && !fetched.as_ref().is_some_and(drive_excerpt) => Err(
            "It came back as another file like it, not the same one: it waits for someone to bring it back."
                .to_owned(),
        ),
        Verdict::Like => {
            // Only the Mac that may write the project sends a copy up: one that couldn't point the media at it would
            // leave it in R2 for nothing.
            confirm(app, id, asked).await?;
            claim(app, id, asked).await?;
            let made = cloud_media::put_hashed(app, &file, &probe, &media.name, false).await?;
            let origin = fetched
                .as_ref()
                .and_then(origin_text)
                .or_else(|| link.map(str::to_owned));
            repoint(app, id, media, made, origin, asked).await?;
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

/// Whether R2 holds `key` (at `size`, when known).
async fn head_at(app: &App, key: &str, size: u64) -> Result<bool, String> {
    Ok(app
        .cloud
        .head(key)
        .await
        .map_err(|error| error.message().to_owned())?
        .is_some_and(|there| size == 0 || there.size == size))
}

/// The medium's proxy R2 has: its own, else one made again for it elsewhere (the registry's, beside the old key).
async fn proxy_in_r2(
    app: &App,
    cloud: &edit_core::CloudMedia,
    record: Option<&Record>,
) -> Result<Option<String>, String> {
    let Some(own) = cloud.proxy.clone() else {
        return Ok(None);
    };
    if head_at(app, &own, 0).await? {
        return Ok(Some(own));
    }
    let again = record
        .and_then(|record| record.proxy_key.clone())
        .filter(|key| cloud_media::is_proxy_again(&own, key));
    match again {
        Some(key) if head_at(app, &key, 0).await? => Ok(Some(key)),
        _ => Ok(None),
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
    if !head_at(app, &cloud.original, size).await? {
        return Ok(false);
    }
    match cloud.proxy.clone().filter(|proxy| *proxy != cloud.original) {
        Some(proxy) => head_at(app, &proxy, 0).await,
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
async fn own_copy(
    app: &Arc<App>,
    original: &str,
    want: Option<&str>,
) -> Result<Option<PathBuf>, String> {
    let cache = app.store.cache_dir();
    let (worker, key, want) = (
        Arc::clone(app),
        original.to_owned(),
        want.map(str::to_owned),
    );
    tokio::task::spawn_blocking(move || {
        let found = cloud_media::local_original_checked(&cache, &key, false)?
            .or_else(|| Some(cloud_media::local_path(&cache, &key)).filter(|path| is_file(path)));
        let Some(found) = found else { return Ok(None) };
        if let Some(want) = want {
            match cloud_media::sha256_file(&worker, &found) {
                Ok(hash) if hash == want => {}
                Err(why) if crate::drives::drive_of(&found).is_some() => return Err(why),
                _ => return Ok(None),
            }
        }
        Ok(Some(found))
    })
    .await
    .map_err(|why| why.to_string())?
}

/// Whether this Mac may write project `id` now: a person's work claims it (`asked`), Edit's own only while it's the
/// one editing it. Blocking work kept off the thread.
async fn claim(app: &Arc<App>, id: &str, asked: bool) -> Result<(), String> {
    let (worker, id) = (Arc::clone(app), id.to_owned());
    tokio::task::spawn_blocking(move || {
        if worker.cloud_projects.is_cloud(&id) {
            worker
                .cloud_projects
                .may_write_blocking(&id, !asked, false)?;
        }
        Ok(())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Points every medium of `id` on `was`'s proxy at `now`'s, when it's another key (made again); nothing otherwise.
async fn repoint_proxy(
    app: &Arc<App>,
    id: &str,
    was: &edit_core::CloudMedia,
    now: &edit_core::CloudMedia,
    asked: bool,
) -> Result<(), String> {
    let Some(new) = now
        .proxy
        .clone()
        .filter(|new| Some(new) != was.proxy.as_ref())
    else {
        return Ok(());
    };
    claim(app, id, asked).await?;
    let (worker, id, source, old) = (
        Arc::clone(app),
        id.to_owned(),
        was.source.clone(),
        was.proxy.clone(),
    );
    let (cache, port) = (app.store.cache_dir(), app.port());
    let changed = tokio::task::spawn_blocking(move || -> Result<Vec<Media>, String> {
        let (_, changed) = worker.store.update(&id, "cloud", move |project| {
            let mut changed = Vec::new();
            let old_path = old
                .as_deref()
                .map(|old| cloud_media::playback_path(old, port));
            for one in &mut project.media {
                let Some(cloud) = one.cloud.as_mut() else {
                    continue;
                };
                if cloud.source != source || cloud.proxy != old {
                    continue;
                }
                cloud.proxy = Some(new.clone());
                if old_path.as_deref() == Some(one.path.as_str()) {
                    let path = cloud_media::playback_path(&new, port);
                    cloud_media::carry_analysis(&cache, &one.path, &path);
                    one.path = path;
                }
                changed.push(one.clone());
            }
            Ok(changed)
        })?;
        if !changed.is_empty() {
            worker.cloud_projects.wrote(&id, asked);
        }
        Ok(changed)
    })
    .await
    .map_err(|error| error.to_string())??;
    for media in changed {
        app.media
            .ensure(&media.path, &crate::media::probe_of(&media), false);
    }
    Ok(())
}

/// Points `media` of `id` at the copy that came back in its place (the person's work when `asked`, else Edit's own),
/// its analysis carried over.
async fn repoint(
    app: &Arc<App>,
    id: &str,
    media: &Media,
    made: cloud_media::Made,
    origin: Option<String>,
    asked: bool,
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
                .may_write_blocking(&id, !asked, false)?;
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
            worker.cloud_projects.wrote(&id, asked);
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

// ---------------------------------------------------------------------------
// A live project's footage missing in the cloud, fetched back by itself.

/// Whether `id`'s footage may be fetched back by itself here, as far as this Mac knows without asking: a cloud project
/// this Mac is editing (`holds_here`), not cleared as last heard.
fn may_heal_here(app: &App, id: &str) -> bool {
    cloud_media::cloud_project(app, id)
        && app.cloud_projects.holds_here(id)
        && crate::archive::cleared_of(app, id).is_none()
}

/// Why `id`'s footage may not be fetched back by itself now (`None`: it may), the cloud asked afresh; `Err` when it
/// can't be asked (then nothing is fetched).
async fn may_heal_now(app: &Arc<App>, id: &str) -> Result<Option<String>, String> {
    if !cloud_media::cloud_project(app, id) {
        return Ok(Some("it isn't a cloud project".to_owned()));
    }
    if let Some(why) = app.cloud_projects.background_refusal(id, false) {
        return Ok(Some(why));
    }
    let archived_here = {
        let (worker, id) = (Arc::clone(app), id.to_owned());
        tokio::task::spawn_blocking(move || {
            cloud_media::no_footage(worker.store.home()).contains(&id)
        })
        .await
        .map_err(|error| error.to_string())?
    };
    if archived_here {
        return Ok(Some("it's archived here".to_owned()));
    }
    crate::archive::footage_state(app, id).await
}

/// Edit's own work (not `asked`) goes on only while the cloud, asked now, says the footage is still the project's.
async fn confirm(app: &Arc<App>, id: &str, asked: bool) -> Result<(), String> {
    if asked {
        return Ok(());
    }
    match may_heal_now(app, id).await? {
        None => Ok(()),
        Some(why) => Err(format!("Not fetched back by itself: {why}.")),
    }
}

/// Whether `media` can come back the same by itself: its original still in R2, this machine's own copy, or a Drive
/// file to download again.
async fn may_come_back(app: &Arc<App>, media: &Media) -> bool {
    let Some(cloud) = media.cloud.clone() else {
        return false;
    };
    let here = {
        let (cache, media, original) =
            (app.store.cache_dir(), media.clone(), cloud.original.clone());
        tokio::task::spawn_blocking(move || {
            origin_of(&media, None).is_some_and(|origin| matches!(origin.place, Place::Drive(_)))
                || cloud_media::local_original(&cache, &original, false).is_some()
                || is_file(&cloud_media::local_path(&cache, &original))
        })
        .await
        .unwrap_or(false)
    };
    here || head_at(app, &cloud.original, cloud.size)
        .await
        .unwrap_or(false)
}

fn stopped_file(home: &Path) -> PathBuf {
    home.join("cloud").join("heal-stopped.json")
}

/// The fetches people cancelled here lately, read once as Edit starts.
fn load_stopped(home: &Path) {
    let now = now_ms();
    let kept: HashMap<String, u64> = std::fs::read_to_string(stopped_file(home))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let kept = kept
        .into_iter()
        .filter(|(_, at)| now.saturating_sub(*at) < STOPPED_MS)
        .collect();
    STOPPED.lock().insert(home.to_path_buf(), kept);
}

/// A person cancelled `key`: kept, and written down (blocking: the cancel's own work, off the thread).
fn note_stopped(home: &Path, key: &str) {
    let now = now_ms();
    let kept = {
        let mut all = STOPPED.lock();
        let kept = all.entry(home.to_path_buf()).or_default();
        kept.retain(|_, at| now.saturating_sub(*at) < STOPPED_MS);
        kept.insert(key.to_owned(), now);
        kept.clone()
    };
    let path = stopped_file(home);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(why) = write_atomic(&path, json!(kept).to_string().as_bytes()) {
        diag::warn("cloud", &format!("keeping {key}'s cancel: {why}"));
    }
}

fn stopped_lately(home: &Path, key: &str) -> bool {
    let now = now_ms();
    STOPPED
        .lock()
        .get(home)
        .and_then(|kept| kept.get(key))
        .is_some_and(|at| now.saturating_sub(*at) < STOPPED_MS)
}

/// Fetches `media_id` of project `id` back into the cloud in the background (a job of its own, once a source): not
/// while one is still to do (running, or waiting to be tried again), for a day after one failed for good, or for 30
/// days after a person cancelled one.
pub fn heal(app: &Arc<App>, id: &str, media_id: &str, source: &str) {
    if !may_heal_here(app, id) {
        return;
    }
    let key = heal_key(id, source);
    if stopped_lately(app.store.home(), &key) {
        return;
    }
    if let Some(job) = app.jobs.get(&key) {
        if job.live() {
            return;
        }
        if job.state == State::Failed && now_ms().saturating_sub(job.updated_ms) < HEAL_AGAIN_MS {
            return;
        }
    }
    let mut args = Map::new();
    args.insert("media".to_owned(), json!(media_id));
    args.insert("source".to_owned(), json!(source));
    app.jobs
        .begin(HEAL, id, args, &short_hash(source), Some("fetching again"));
    diag::info(
        "cloud",
        &format!(
            "{id}: {media_id} is missing in the cloud: fetching it again from where it came from"
        ),
    );
    let (app, id, media_id) = (Arc::clone(app), id.to_owned(), media_id.to_owned());
    tokio::spawn(async move { run_heal(&app, &id, &media_id, &key).await });
}

async fn run_heal(app: &Arc<App>, id: &str, media_id: &str, key: &str) {
    let media = {
        let (app, id, media_id) = (Arc::clone(app), id.to_owned(), media_id.to_owned());
        tokio::task::spawn_blocking(move || {
            app.store
                .get(&id)
                .and_then(|live| live.project.media(&media_id).cloned())
        })
        .await
        .ok()
        .flatten()
    };
    let Some(media) = media.filter(|media| media.cloud.is_some()) else {
        app.jobs.end(key);
        return;
    };
    match may_heal_now(app, id).await {
        Ok(None) => {}
        Ok(Some(why)) => {
            diag::info(
                "cloud",
                &format!("{id}: {} isn't fetched back by itself: {why}", media.name),
            );
            app.jobs.end(key);
            left_off(app, id, media).await;
            return;
        }
        Err(why) => {
            app.jobs
                .wait(key, &Failure::new(why), Some("fetching again"));
            return;
        }
    }
    match bring(app, id, &media, None, key, false).await {
        Ok(_) => {
            app.jobs.end(key);
            crate::missing_media::came_back(app, id, vec![(media, None)]).await;
        }
        Err(why) if !app.jobs.get(key).is_some_and(|job| job.live()) => {
            diag::info(
                "cloud",
                &format!("{id}: fetching {} again stopped ({why})", media.name),
            );
        }
        Err(why) => {
            // The project changed meanwhile (cleared, archived, opened elsewhere): nothing to try again.
            if let Ok(Some(now)) = may_heal_now(app, id).await {
                diag::info(
                    "cloud",
                    &format!("{id}: fetching {} again stopped: {now}", media.name),
                );
                app.jobs.end(key);
                left_off(app, id, media).await;
                return;
            }
            let failure = Failure::new(why.clone());
            if failure::waits_by_itself(failure::kind_of(&failure)) {
                app.jobs.wait(key, &failure, Some("fetching again"));
            } else {
                diag::warn(
                    "cloud",
                    &format!(
                        "{id}: {} can't be fetched again by itself: {why}",
                        media.name
                    ),
                );
                app.jobs.settle(key, State::Failed, Some(&why), None);
            }
            crate::missing_media::came_back(app, id, vec![(media, Some(why))]).await;
        }
    }
}

/// A fetch back stopped as project `id` isn't this Mac's to work on now (closed, or opened elsewhere) with `media` still
/// gone: noted, so an export here waits for it and it's looked at again. A cleared or archived one comes back its own way.
async fn left_off(app: &Arc<App>, id: &str, media: Media) {
    if app.cloud_projects.background_refusal(id, false).is_some() {
        let why = "Its copy in the cloud is gone.".to_owned();
        crate::missing_media::came_back(app, id, vec![(media, Some(why))]).await;
    }
}

/// `media` of project `id` is gone from the cloud: fetched back by itself when it can come back the same, else said at
/// the top bar's cloud, for a person to answer (missing_media.rs).
async fn gone(app: &Arc<App>, id: &str, media: Media) {
    if may_come_back(app, &media).await {
        if let Some(cloud) = &media.cloud {
            heal(app, id, &media.id, &cloud.source);
        }
    } else if footage(&media) {
        let why = waits_because(&media);
        crate::missing_media::came_back(app, id, vec![(media, Some(why))]).await;
    }
}

/// Whether `media` is footage in the cloud (with a proxy of its own), which a link can stand in for.
pub(crate) fn footage(media: &Media) -> bool {
    media.library.is_none()
        && media.effect.is_none()
        && matches!(media.kind, MediaKind::Video | MediaKind::Audio)
        && media.cloud.as_ref().is_some_and(|cloud| {
            cloud
                .proxy
                .as_ref()
                .is_some_and(|proxy| *proxy != cloud.original)
        })
}

/// Footage noted as lost, looked at again: fetched back if it can come back the same now (another Mac may have put it
/// back, its owner shared it again).
pub(crate) async fn again(app: &Arc<App>, id: &str, media: &Media) {
    if may_come_back(app, media).await {
        if let Some(cloud) = &media.cloud {
            heal(app, id, &media.id, &cloud.source);
        }
    }
}

/// R2 has no `key` (a stream's or an export's read answered 404): the footage that uses it in the projects this Mac
/// is editing, fetched back once it's sure it's gone (looked into once in a while a key).
pub fn lost(app: &Arc<App>, key: &str) {
    if cloud_media::is_footage_proxy(key) {
        cloud_media::repair_proxy(app, key);
        return;
    }
    // An excerpt's original lives under `edit/excerpts/` (an export's cells of an original there match no media).
    if !key.starts_with("edit/originals/") && !key.starts_with("edit/excerpts/") {
        return;
    }
    let now = now_ms();
    {
        let mut lost = LOST.lock();
        lost.retain(|_, at| now.saturating_sub(*at) < LOST_AGAIN_MS);
        if lost.contains_key(key) {
            return;
        }
        lost.insert(key.to_owned(), now);
    }
    let (app, key) = (Arc::clone(app), key.to_owned());
    tokio::spawn(async move {
        let users = {
            let (app, key) = (Arc::clone(&app), key.clone());
            tokio::task::spawn_blocking(move || {
                let mut out = Vec::new();
                for summary in app.store.list() {
                    if !may_heal_here(&app, &summary.id) {
                        continue;
                    }
                    let Some(live) = app.store.cached(&summary.id) else {
                        continue;
                    };
                    for media in &live.project.media {
                        let Some(cloud) = &media.cloud else {
                            continue;
                        };
                        if cloud.original == key || cloud.proxy.as_deref() == Some(key.as_str()) {
                            out.push((summary.id.clone(), media.clone()));
                        }
                    }
                }
                out
            })
            .await
            .unwrap_or_default()
        };
        for (id, media) in users {
            let Some(cloud) = media.cloud.clone() else {
                continue;
            };
            let record = cloud_media::get_record(&app, &cloud.source)
                .await
                .ok()
                .flatten();
            // A file not marked ready that changed lately may be another machine's upload still under way.
            let settled = record.as_ref().is_none_or(|record| {
                (record.original_ready && record.proxy_ready) || stale(record)
            });
            if settled
                && !still_there(&app, &cloud, record.as_ref())
                    .await
                    .unwrap_or(true)
            {
                gone(&app, &id, media).await;
            }
        }
    });
}

pub(crate) async fn restore_proxy(app: &Arc<App>, id: &str, media: &Media, key: &str) {
    let Some(cloud) = &media.cloud else {
        return;
    };
    let result = one_at_a_time(&cloud.source, proxy::restore(app, id, media, key)).await;
    if let Err(why) = result {
        diag::warn(
            "cloud",
            &format!("{id}: couldn't restore proxy {key}: {why}"),
        );
    }
}

pub(crate) fn proxy_writer(app: &App, id: &str) -> bool {
    may_heal_here(app, id)
        && app
            .cloud_projects
            .with(id, |entry| entry.lock == crate::cloud_projects::Lock::Held)
            == Some(true)
}

/// Which of `footage` an export can't read: its original's registry row not ready long after it last changed, R2 without
/// it, and no copy of it on this Mac. One question for all of them, then R2 asked only about the doubtful ones; what
/// can't be asked counts as there.
pub(crate) async fn originals_gone(app: &Arc<App>, footage: Vec<Media>) -> Vec<Media> {
    use futures_util::StreamExt;
    let sources: Vec<String> = footage
        .iter()
        .filter_map(|media| media.cloud.as_ref().map(|cloud| cloud.source.clone()))
        .collect();
    if sources.is_empty() {
        return Vec::new();
    }
    let Ok(records) = cloud_media::list_records(app, &sources).await else {
        return Vec::new();
    };
    let doubtful = footage.into_iter().filter(|media| {
        media.cloud.as_ref().is_some_and(|cloud| {
            records.iter().any(|record| {
                record.source == cloud.source && !record.original_ready && stale(record)
            })
        })
    });
    futures_util::stream::iter(doubtful.map(|media| async move {
        let cloud = media.cloud.clone()?;
        let (cache, key) = (app.store.cache_dir(), cloud.original.clone());
        let here = tokio::task::spawn_blocking(move || {
            cloud_media::local_original(&cache, &key, false).is_some()
                || is_file(&cloud_media::local_path(&cache, &key))
        })
        .await
        .unwrap_or(true);
        let there = here
            || head_at(app, &cloud.original, cloud.size)
                .await
                .unwrap_or(true);
        (!there).then_some(media)
    }))
    .buffered(8)
    .filter_map(|media| async move { media })
    .collect()
    .await
}

/// Whether R2 has `media`'s copy again (another Mac put it back).
pub(crate) async fn is_back(app: &App, media: &Media) -> bool {
    match &media.cloud {
        Some(cloud) => still_there(app, cloud, None).await.unwrap_or(false),
        None => false,
    }
}

fn stale(record: &Record) -> bool {
    record.updated_at > 0.0 && (now_ms() as f64 - record.updated_at) > STALE_MS as f64
}

/// As cloud project `id` opens on the Mac editing it: footage whose registry row isn't ready long after it last
/// changed (uploads keep theirs fresh) and that R2 hasn't, and footage whose proxy was made again elsewhere, fetched
/// back or pointed at it.
pub async fn look(app: &Arc<App>, id: &str) {
    if !may_heal_here(app, id) {
        return;
    }
    let project = {
        let (app, id) = (Arc::clone(app), id.to_owned());
        tokio::task::spawn_blocking(move || app.store.get(&id).map(|live| live.project))
            .await
            .ok()
            .flatten()
    };
    let Some(project) = project else {
        return;
    };
    let footage: Vec<Media> = cloud_media::footage_by_source(&project)
        .into_values()
        .flatten()
        .collect();
    let sources: Vec<String> = footage
        .iter()
        .filter_map(|media| media.cloud.as_ref().map(|cloud| cloud.source.clone()))
        .collect();
    if sources.is_empty() {
        return;
    }
    let Ok(records) = cloud_media::list_records(app, &sources).await else {
        return;
    };
    for media in footage {
        let Some(cloud) = media.cloud.clone() else {
            continue;
        };
        let Some(record) = records.iter().find(|record| record.source == cloud.source) else {
            continue;
        };
        let moved = record.proxy_ready
            && cloud.proxy.as_deref().is_some_and(|own| {
                record
                    .proxy_key
                    .as_deref()
                    .is_some_and(|key| cloud_media::is_proxy_again(own, key))
            });
        let stuck = !(record.original_ready && record.proxy_ready) && stale(record);
        if !moved && !stuck {
            continue;
        }
        if moved || !still_there(app, &cloud, Some(record)).await.unwrap_or(true) {
            gone(app, id, media).await;
        }
    }
}

/// Keeps a person's cancel of a fetch back (as Edit starts: the ones kept read once).
pub fn attach(app: &Arc<App>) {
    let home = app.store.home().to_path_buf();
    load_stopped(&home);
    app.jobs.on_ended(move |ended| {
        if ended.cancelled && ended.key.starts_with(&format!("{HEAL}:")) {
            note_stopped(&home, &ended.key);
        }
    });
}

/// The job a fetch back of `source` in project `id` runs as.
pub fn heal_key(id: &str, source: &str) -> String {
    jobs::key_of(HEAL, id, &short_hash(source))
}

/// A live project's fetch a restart cut short (or one waiting to be tried again), carried on.
pub fn resumers(app: &Arc<App>) -> Resumers {
    let mut out: Resumers = HashMap::new();
    let weak = Arc::downgrade(app);
    out.insert(
        HEAL.to_owned(),
        Arc::new(move |job: Job| {
            let weak = weak.clone();
            Box::pin(async move {
                let Some(app) = weak.upgrade() else {
                    return Err(Resume::Gone("Edit is stopping".to_owned()));
                };
                let Some(media) = job
                    .args
                    .get("media")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                else {
                    return Err(Resume::Gone("no media kept".to_owned()));
                };
                if !may_heal_here(&app, &job.project) {
                    let (app, id) = (Arc::clone(&app), job.project.clone());
                    tokio::spawn(async move {
                        let (worker, own) = (Arc::clone(&app), id.clone());
                        let found = tokio::task::spawn_blocking(move || {
                            let live = worker.store.get(&own)?;
                            live.project.media(&media).cloned()
                        });
                        if let Ok(Some(media)) = found.await {
                            left_off(&app, &id, media).await;
                        }
                    });
                    return Err(Resume::Gone(
                        "its footage isn't Edit's to fetch by itself here now".to_owned(),
                    ));
                }
                app.jobs.step(&job.key, "fetching again", Map::new());
                let (app, id, key) = (Arc::clone(&app), job.project.clone(), job.key.clone());
                tokio::spawn(async move { run_heal(&app, &id, &media, &key).await });
                Ok(())
            })
        }),
    );
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_source_is_fetched_once_at_a_time_however_many_wait() {
        use std::sync::atomic::AtomicUsize;
        let (now, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        // Each comes a while after the last, so one arrives just as an earlier one ends while another still waits.
        let tasks: Vec<_> = (0..5u64)
            .map(|nth| {
                let (now, most) = (Arc::clone(&now), Arc::clone(&most));
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(nth * 12)).await;
                    one_at_a_time("sha256:once", async {
                        let at = now.fetch_add(1, Ordering::SeqCst) + 1;
                        most.fetch_max(at, Ordering::SeqCst);
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                        now.fetch_sub(1, Ordering::SeqCst);
                    })
                    .await;
                })
            })
            .collect();
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(most.load(Ordering::SeqCst), 1);
        assert!(!GOING.lock().contains_key("sha256:once"));
    }

    fn media(value: Value) -> Media {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn an_origin_written_reads_back_the_same() {
        for text in [
            "drive:LEFTfile00000001#1.5-3",
            "drive:LEFTfile00000001",
            "youtube:dQw4w9WgXcQ#0-12.25",
        ] {
            let origin = parse(text).unwrap();
            assert_eq!(origin_text(&origin).as_deref(), Some(text));
        }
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

        // A source from before imports were hashed names its place; an excerpt of one keeps its cut in milliseconds.
        let legacy = media(json!({
            "id": "m1", "name": "a.mp4", "path": "/x", "kind": "video", "duration": 1.0,
            "cloud": { "source": "drive:1AbCdEfGhIjKlMn", "original": "edit/originals/drive/1AbCdEfGhIjKlMn/a.mp4" },
        }));
        assert!(fetchable(&legacy));
        let mut excerpt = legacy.clone();
        excerpt.cloud.as_mut().unwrap().source = "drive:1AbCdEfGhIjKlMn#1000-2000".into();
        assert_eq!(
            origin_of(&excerpt, None).and_then(|origin| origin.cut),
            Some((1.0, 2.0))
        );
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
