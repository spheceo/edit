//! Bringing files into a project (apps/server/src/import.ts): each probed, added as media once per path, optionally
//! laid at the end of the timeline, then its previews and loudness analysis started (media.rs). A file Edit doesn't
//! play is converted beside the project's media, or kept as one of its files (uploads.rs).
//! A headless local import can leave its video previews to the first open or final review.
//! The decision only affects this warm-up. It never changes the saved project, any other
//! viewer's ongoing work, or the handling of cloud copies and speech.
//!
//! A cloud project's first video chooses local-first storage. Build its files before writing the project,
//! then enqueue their uploads. Existing projects with legacy cloud video stay on their original path.
//!
//! A script's footage is got ready file by file as its downloads land (`Arrived`), while the rest still come: its
//! master and working copy made, its thumbnails and waveform begun, and its words heard when the script times a cut by
//! them. The import then only takes what's there. Before, every download came first, then every copy, and then each
//! file was heard once the one before it had been.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use edit_core::{MediaKind, Project, TrackKind};
use edit_engine::media::Probe;
use serde_json::json;

use crate::cloud_media::local_first;
use crate::files::now_ms;
use crate::media::{is_image_path, is_media_path};
use crate::uploads::{self, Plan, Uploaded};
use crate::App;

/// A file ready to be added: where it is, its name and what it is (seams.ts `Made`, local).
#[derive(Clone, Debug)]
pub struct Made {
    pub path: String,
    pub name: String,
    pub probe: Probe,
}

/// What an import did: the project's rev after it, the media added (or found), and what couldn't come in.
#[derive(Clone, Debug, Default)]
pub struct Imported {
    pub rev: u64,
    pub added: Vec<String>,
    /// IDs by unmodified input path, including cloud media now served through a loopback stream.
    pub by_input: HashMap<PathBuf, String>,
    pub errors: Vec<String>,
}

struct Importing<'a>(&'a std::sync::atomic::AtomicUsize);
impl<'a> Importing<'a> {
    fn new(count: &'a std::sync::atomic::AtomicUsize) -> Self {
        count.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Self(count)
    }
}
impl Drop for Importing<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// Brings `paths` into project `id` (blocking: files are probed, converted and copied). Each file that can't come in
/// is said in `errors`; the import fails only when the project can't be written.
pub fn import_paths(
    app: &App,
    id: &str,
    paths: &[String],
    place: bool,
    origin: &str,
) -> Result<Imported, String> {
    import_disk(app, id, paths, place, origin, false)
}

pub(crate) fn import_disk(
    app: &App,
    id: &str,
    paths: &[String],
    place: bool,
    origin: &str,
    defer_previews: bool,
) -> Result<Imported, String> {
    let given: Vec<(String, Option<String>)> =
        paths.iter().map(|path| (path.clone(), None)).collect();
    let placement = Placement::Files {
        place,
        defer_previews,
    };
    import_files(app, id, &given, placement, origin)
}

/// One input can be a whole recording or one of several excerpts from it.
#[derive(Clone, Copy)]
pub(crate) enum Preparation {
    Queued,
    Preparing,
    Encoding(u8),
}

pub(crate) type Progress<'a> = Option<&'a dyn Fn(Preparation)>;

/// A script's footage being got ready, by the file each was cut into.
#[derive(Default)]
pub(crate) struct Arrived(parking_lot::Mutex<HashMap<PathBuf, Coming>>);

struct Coming {
    ready: mpsc::Receiver<Ready>,
    /// The copy's percent, or `PREPARING` or `QUEUED`.
    stage: Arc<AtomicU8>,
}

struct Ready {
    item: Made,
    prepared: local_first::Prepared,
    pins: crate::file_pins::Pins,
}

const PREPARING: u8 = 254;
const QUEUED: u8 = 255;

impl Arrived {
    /// Gets `file` ready for project `id` beside the downloads still coming, its words too when `hear`. One that can't
    /// be is left for the import itself, which says why.
    pub fn get_ready(&self, app: &Arc<App>, id: &str, file: &Path, hear: bool) {
        let (made, ready) = mpsc::channel();
        let stage = Arc::new(AtomicU8::new(QUEUED));
        let coming = Coming {
            ready,
            stage: Arc::clone(&stage),
        };
        self.0.lock().insert(file.to_path_buf(), coming);
        let (app, id, file) = (Arc::clone(app), id.to_owned(), file.to_path_buf());
        crate::spawn_blocking(move || {
            let report = |now| {
                let now = match now {
                    Preparation::Queued => QUEUED,
                    Preparation::Preparing => PREPARING,
                    Preparation::Encoding(percent) => percent.min(100),
                };
                stage.store(now, Ordering::Relaxed);
            };
            let begin = |item: &Made, whole: bool| {
                app.media.ensure(&item.path, &item.probe, whole);
                if hear && item.probe.has_audio {
                    crate::hearing::transcribe(&app, &item.path, true, &[], false, true);
                }
            };
            let Some(item) = arrived_video(app.store.home(), &file) else {
                return;
            };
            // A project only this computer has plays the file where it is.
            if !crate::cloud_media::cloud_project(&app, &id) {
                return begin(&item, false);
            }
            if let Some(ready) = ready_one(&app, &id, item, &report) {
                begin(&ready.item, true);
                let _ = made.send(ready);
            }
        });
    }

    fn has(&self, file: &Path) -> bool {
        self.0.lock().contains_key(file)
    }

    /// `file` once it's ready; `None` when it isn't one of these or couldn't be. Ends with that file's own work, which
    /// lets go of its side however it ends.
    fn take(&self, file: &Path, report: &dyn Fn(Preparation)) -> Option<Ready> {
        let coming = self.0.lock().remove(file)?;
        let mut last = None;
        loop {
            match coming.ready.recv_timeout(Duration::from_millis(250)) {
                Ok(ready) => return Some(ready),
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            let now = coming.stage.load(Ordering::Relaxed);
            if last.replace(now) != Some(now) {
                report(match now {
                    QUEUED => Preparation::Queued,
                    PREPARING => Preparation::Preparing,
                    percent => Preparation::Encoding(percent),
                });
            }
        }
    }
}

/// The video at `file`, as an import finds it.
fn arrived_video(home: &Path, file: &Path) -> Option<Made> {
    let path = crate::drives::file_blocking(file, |path| path.canonicalize()).ok()?;
    let path = crate::storage::stable(home, path);
    let probe = is_media_path(&path)
        .then(|| edit_engine::media::probe(&path).ok())
        .flatten()
        .filter(|probe| probe.kind == MediaKind::Video)?;
    Some(Made {
        name: file_name(&path),
        path: path.to_string_lossy().into_owned(),
        probe,
    })
}

fn ready_one(app: &App, id: &str, mut item: Made, report: &dyn Fn(Preparation)) -> Option<Ready> {
    if !local_first::eligible(&app.store.get(id)?.project) {
        return None;
    }
    let _active = Importing::new(&app.cloud_media.importing);
    local_first::admit_videos(app, true, std::iter::once(&item)).ok()?;
    let prepared = local_first::prepare(app, &mut item, "script", Some(report)).ok()?;
    let pins = prepared.pin_uploads();
    Some(Ready {
        item,
        prepared,
        pins,
    })
}

#[derive(Clone, Copy)]
enum Placement<'a> {
    Files {
        place: bool,
        defer_previews: bool,
    },
    Script(&'a dyn Fn(usize, usize, Preparation), &'a Arrived),
    Earlier(Option<&'a str>),
    /// The clear picture standing in for the effect of this name until its render lands.
    Effect(&'a str),
}

/// Script imports keep their downloads separate from the local copies about to be made.
pub(crate) fn script_media(
    app: &App,
    id: &str,
    paths: &[(String, Option<String>)],
    arrived: &Arrived,
    report: &dyn Fn(usize, usize, Preparation),
) -> Result<Imported, String> {
    let placement = Placement::Script(report, arrived);
    import_files(app, id, paths, placement, "script")
}

/// A regenerated earlier-video excerpt keeps its media ID so every clip
/// already using that version picks up its repaired path and original key.
pub(crate) fn import_earlier(
    app: &App,
    id: &str,
    path: String,
    replace: Option<&str>,
) -> Result<Imported, String> {
    import_files(
        app,
        id,
        &[(path, None)],
        Placement::Earlier(replace),
        "agent",
    )
}

/// Effect `name`'s media: the one it has, else a new one on its clear picture. Every effect's clear picture has the same
/// bytes, so it's never told from another's by its contents (one media then took every effect of a cloud project in
/// turn, and its clips showed the last one added), and it's the effect's from the write that makes it.
pub(crate) fn import_effect(
    app: &App,
    id: &str,
    name: &str,
    still: String,
) -> Result<Imported, String> {
    import_files(app, id, &[(still, None)], Placement::Effect(name), "agent")
}

/// `import_paths`, each file with where it was fetched from (a Drive file, a YouTube video: `Media::origin`), kept on
/// its media so it can be fetched again once the cloud's copy is cleared.
pub fn import_from(
    app: &App,
    id: &str,
    paths: &[(String, Option<String>)],
    place: bool,
    origin: &str,
) -> Result<Imported, String> {
    import_files(
        app,
        id,
        paths,
        Placement::Files {
            place,
            defer_previews: false,
        },
        origin,
    )
}

fn import_files(
    app: &App,
    id: &str,
    paths: &[(String, Option<String>)],
    placement: Placement<'_>,
    origin: &str,
) -> Result<Imported, String> {
    let _active = Importing::new(&app.cloud_media.importing);
    let mut errors = Vec::new();
    let mut probed: Vec<(PathBuf, Probe)> = Vec::new();
    let mut inputs = Vec::new();
    // Named as each came (a converted file's media folder says what it became).
    let mut names: HashMap<PathBuf, String> = HashMap::new();
    // Where each came from, by the file it became.
    let mut fetched: HashMap<String, String> = HashMap::new();
    for (given, from) in paths {
        let source = Path::new(given);
        let file = match crate::drives::present_blocking(source) {
            Ok(file) => file,
            Err(why) => {
                errors.push(why.to_string());
                continue;
            }
        };
        let mut path = match crate::drives::file_blocking(source, |path| path.canonicalize()) {
            Ok(path) => crate::storage::stable(app.store.home(), path),
            Err(why) if why.kind() == std::io::ErrorKind::TimedOut => {
                errors.push(why.to_string());
                continue;
            }
            Err(_) => {
                errors.push(format!("{given} is not a supported local media file"));
                continue;
            }
        };
        if file && (is_media_path(&path) || is_image_path(&path)) {
            // Footage, sound or a picture: as it is.
        } else if file {
            // Any other file: a picture, video or sound converted beside the project's media; anything else kept.
            let dir = app.store.uploads_dir(id);
            match uploads::plan(&path, &dir.join("converted")) {
                Plan::File => {
                    let name = file_name(&path);
                    match uploads::keep_file(&dir, &path, &name, false) {
                        Ok(kept) => uploads::note(
                            &dir,
                            Uploaded::new(now_ms(), &name, None, Some(&kept), None),
                        ),
                        Err(error) => errors.push(format!("{name} couldn't be kept: {error}")),
                    }
                    continue;
                }
                Plan::Media { path: made, from } => {
                    if from.is_some() {
                        names.insert(made.clone(), file_name(&path));
                    }
                    path = made;
                }
            }
        } else {
            errors.push(format!(
                "{} is not a supported local media file",
                path.display()
            ));
            continue;
        }
        // Catch a drive that still answers stat but stalls on opening the file.
        if crate::drives::drive_of(&path).is_some() {
            let opened =
                crate::drives::file_blocking(&path, |file| std::fs::File::open(file).map(drop));
            if let Err(why) = opened {
                errors.push(format!("{}: {why}", path.display()));
                continue;
            }
        }
        match edit_engine::media::probe(&path) {
            Ok(probe) => {
                if let Some(from) = from {
                    fetched.insert(path.to_string_lossy().into_owned(), from.clone());
                }
                inputs.push(Some(PathBuf::from(given)));
                probed.push((path, probe));
            }
            Err(error) => errors.push(error),
        }
    }
    let mut items: Vec<Made> = probed
        .into_iter()
        .map(|(path, probe)| Made {
            name: names.remove(&path).unwrap_or_else(|| file_name(&path)),
            path: path.to_string_lossy().into_owned(),
            probe,
        })
        .collect();
    let mut prepared = HashMap::new();
    // The input can itself be a cached download. Keep the entire batch
    // through room-making, preparation and the upload journal write.
    let _inputs = crate::file_pins::pin(items.iter().map(|item| &item.path));
    let mut staged = Vec::new();
    if crate::cloud_media::cloud_project(app, id) {
        let arrived = match placement {
            Placement::Script(_, arrived) => Some(arrived),
            _ => None,
        };
        // What arrived already has its room.
        let videos = items
            .iter()
            .zip(&inputs)
            .filter(|(item, _)| item.probe.kind == MediaKind::Video)
            .filter(|(_, input)| {
                !arrived
                    .zip(input.as_ref())
                    .is_some_and(|(arrived, input)| arrived.has(input))
            })
            .map(|(item, _)| item);
        let local = app
            .store
            .get(id)
            .is_some_and(|live| local_first::eligible(&live.project));
        local_first::admit_videos(app, local, videos)?;
        let mut waited = false;
        let mut paths = inputs.iter_mut();
        let total = items.len();
        let mut current = 0;
        items.retain_mut(|item| {
            current += 1;
            let report = |stage| {
                if let Placement::Script(report, _) = placement {
                    report(current, total, stage);
                }
            };
            let progress: Progress = arrived.is_some().then_some(&report);
            let input = paths.next();
            let source = item.path.clone();
            let video = local && item.probe.kind == MediaKind::Video;
            let there = arrived
                .zip(input.as_ref().and_then(|input| input.as_ref()))
                .and_then(|(arrived, input)| arrived.take(input, &report))
                .filter(|ready| ready.prepared.local_video == video);
            let incoming = if let Some(ready) = there {
                *item = ready.item;
                staged.push(ready.pins);
                Ok(ready.prepared)
            } else if video {
                local_first::prepare(app, item, origin, progress)
            } else {
                local_first::shared(
                    app,
                    item,
                    origin,
                    &mut waited,
                    matches!(placement, Placement::Earlier(Some(_))),
                    progress,
                )
            };
            match incoming {
                Ok(one) => {
                    // An earlier item can have reused an old cache file.
                    // The next item's space check must not take it back.
                    staged.push(one.pin_uploads());
                    if let Some(from) = fetched.get(&source).cloned() {
                        fetched.insert(item.path.clone(), from);
                    }
                    prepared.insert(item.path.clone(), one);
                    true
                }
                Err(error) => {
                    if let Some(input) = input {
                        *input = None;
                    }
                    errors.push(format!("{} couldn't be imported: {error}", item.name));
                    false
                }
            }
        });
    }
    // A disk-space retry with no completed media must not save an empty revision every five minutes.
    if items.is_empty() && matches!(placement, Placement::Script(..)) {
        return Ok(Imported {
            rev: app.store.get(id).ok_or("the project is gone")?.rev,
            errors,
            ..Imported::default()
        });
    }
    // Journal the uploads before any saved revision can name their keys.
    for one in prepared.values() {
        one.clone().queue(app);
    }
    drop(staged);
    let (rev, added) = add_prepared(app, id, &items, placement, origin, &fetched, &prepared)?;
    let by_input = inputs
        .into_iter()
        .flatten()
        .zip(added.iter().cloned())
        .collect();
    Ok(Imported {
        rev,
        added,
        by_input,
        errors,
    })
}

/// Media of `item` under `id` (import.ts `mediaFrom`).
pub fn media_from(id: &str, item: &Made) -> Result<edit_core::Media, String> {
    serde_json::from_value(json!({
        "id": id,
        "name": item.name,
        "path": item.path,
        "kind": item.probe.kind,
        "duration": item.probe.duration,
        "width": item.probe.width,
        "height": item.probe.height,
        "fps": item.probe.fps,
        "has_audio": item.probe.has_audio,
    }))
    .map_err(|error| format!("{}: {error}", item.name))
}

fn add_prepared(
    app: &App,
    id: &str,
    items: &[Made],
    placement: Placement<'_>,
    origin: &str,
    fetched: &HashMap<String, String>,
    prepared: &HashMap<String, local_first::Prepared>,
) -> Result<(u64, Vec<String>), String> {
    let place = matches!(placement, Placement::Files { place: true, .. });
    let earlier = matches!(placement, Placement::Earlier(_));
    let replace = match placement {
        Placement::Earlier(replace) => replace,
        _ => None,
    };
    let effect = match placement {
        Placement::Effect(name) => Some(name),
        _ => None,
    };
    let (live, added) = app.store.update(id, origin, |project| {
        if prepared.values().any(|p| p.local_video) {
            if !local_first::eligible(project) {
                return Err("the project's media changed while importing, try again".to_owned());
            }
            project.local_media = true;
        }
        if project.local_media
            && items.iter().any(|m| {
                m.probe.kind == MediaKind::Video
                    && prepared
                        .get(&m.path)
                        .is_some_and(|record| !record.local_video)
            })
        {
            return Err("the project switched to local media, try importing again".into());
        }
        let mut added = Vec::new();
        // A subtitled video in the making (footage into an empty project with no script): the project takes the
        // footage's own rate where it can, so its export shows every frame once.
        let first = items
            .iter()
            .find(|item| item.probe.kind == MediaKind::Video);
        if let Some(first) = first {
            if place
                && project.clips.is_empty()
                && project.script.is_none()
                && origin != "voice"
                && origin != "script"
            {
                let (fps, ntsc) = footage_rate(first.probe.fps);
                project.settings.fps = fps;
                project.settings.ntsc = ntsc;
            }
        }
        for item in items {
            let from = fetched.get(&item.path);
            let cloud = prepared
                .get(&item.path)
                .map(|one| one.cloud.clone())
                .map(|mut cloud| {
                    // An upload queued before this write can already have adopted
                    // a different machine's master at this key.
                    if crate::cloud::import_master_key(&cloud.original) {
                        let path =
                            crate::cloud_media::local_path(&app.store.cache_dir(), &cloud.original);
                        if let Ok(meta) = path.metadata() {
                            cloud.size = meta.len();
                        }
                    }
                    cloud
                });
            let cloud = cloud.as_ref();
            let replacement = replace.and_then(|id| {
                project
                    .media
                    .iter()
                    .position(|media| media.id == id && media.name == item.name)
            });
            if let Some(existing) = replacement.and_then(|index| project.media.get_mut(index)) {
                existing.path.clone_from(&item.path);
                existing.cloud = cloud.cloned();
                existing.duration = item.probe.duration;
                existing.width = item.probe.width;
                existing.height = item.probe.height;
                existing.fps = item.probe.fps;
                existing.has_audio = item.probe.has_audio;
                added.push(existing.id.clone());
                continue;
            }
            let media_id = match project.media.iter_mut().find(|other| {
                // An effect's media is its page's, not the picture's it stands on.
                if effect.is_some() || other.effect.is_some() {
                    return effect.is_some() && other.effect.as_deref() == effect;
                }
                (!earlier || other.name == item.name)
                    && (other.path == item.path
                        || cloud
                            .zip(other.cloud.as_ref())
                            .is_some_and(|(a, b)| a.source == b.source))
            }) {
                Some(existing) => {
                    if existing.origin.is_none() {
                        existing.origin = from.cloned();
                    }
                    existing.id.clone()
                }
                None => {
                    let media_id = project.fresh_id("m");
                    let mut media = media_from(&media_id, item)?;
                    media.origin = from.cloned();
                    media.cloud = cloud.cloned();
                    media.effect = effect.map(str::to_owned);
                    project.media.push(media);
                    media_id
                }
            };
            if place {
                place_at_end(project, &media_id)?;
            }
            added.push(media_id);
        }
        Ok(added)
    })?;
    let on_open = matches!(
        placement,
        Placement::Files {
            defer_previews: true,
            ..
        }
    ) && app.platform.window.can_defer_previews();
    for item in items {
        if item.probe.has_audio {
            app.media.warm_loudness(&item.path);
        }
        let whole = prepared.contains_key(&item.path);
        if !on_open || whole || item.probe.kind != MediaKind::Video {
            app.media.ensure(&item.path, &item.probe, whole);
        }
    }
    for media in live
        .project
        .media
        .iter()
        .filter(|media| added.contains(&media.id))
    {
        crate::gunfire_pass::warm(media);
    }
    if let Some(owner) = app.cloud_media.owner.upgrade() {
        crate::hearing::after_import(&owner, id, &added, origin);
    }
    Ok((live.rev, added))
}

/// The project rate for footage at `fps` (import.ts `footageRate`): one it divides into evenly, never more than 30;
/// NTSC rates kept as NTSC.
pub fn footage_rate(fps: f64) -> (u32, bool) {
    if !fps.is_finite() || fps <= 0.0 {
        return (30, false);
    }
    let ntsc = |rate: f64| (fps - rate * 1000.0 / 1001.0).abs() < 0.005;
    let near = |rate: f64| (fps - rate).abs() < 0.05 || (fps - rate * 1000.0 / 1001.0).abs() < 0.05;
    if near(24.0) {
        (24, ntsc(24.0))
    } else if near(25.0) || near(50.0) {
        (25, false)
    } else if near(30.0) {
        (30, ntsc(30.0))
    } else if near(60.0) {
        (30, ntsc(60.0))
    } else {
        (30, false)
    }
}

const COLORS: [&str; 6] = ["blue", "purple", "cyan", "green", "orange", "pink"];

/// Appends a media item after the last clip, picture and sound linked (import.ts `placeAtEnd`).
pub fn place_at_end(project: &mut Project, media_id: &str) -> Result<(), String> {
    let Some(item) = project.media(media_id).cloned() else {
        return Ok(());
    };
    let start = project.duration();
    let length = ((item.duration * project.fps()).floor() as i64).max(1);
    let color = COLORS
        .get((project.clips.len() / 2) % COLORS.len())
        .copied()
        .unwrap_or("blue");
    let video_track = project
        .tracks
        .iter()
        .find(|track| track.kind == TrackKind::Video)
        .map(|track| track.id.clone());
    let audio_track = project
        .tracks
        .iter()
        .find(|track| track.kind == TrackKind::Audio)
        .map(|track| track.id.clone());
    let link = (item.kind == MediaKind::Video && item.has_audio).then(|| project.fresh_id("l"));
    let clip = |value: serde_json::Value| {
        serde_json::from_value::<edit_core::Clip>(value).map_err(|error| error.to_string())
    };
    if let (true, Some(track)) = (item.kind != MediaKind::Audio, video_track) {
        let mut value = json!({
            "id": project.fresh_id("c"),
            "track": track,
            "start": start,
            "duration": length,
            "color": color,
            "fade_in": 0,
            "fade_out": 0,
            "type": "video",
            "media": item.id,
            "source_in": 0,
            "speed": 1,
            "transform": {"x": 0, "y": 0, "scale": 1, "rotation": 0},
            "opacity": 1,
        });
        if let (Some(link), Some(fields)) = (&link, value.as_object_mut()) {
            fields.insert("link".to_owned(), json!(link));
        }
        project.clips.push(clip(value)?);
    }
    if let (true, Some(track)) = (item.has_audio, audio_track) {
        let mut value = json!({
            "id": project.fresh_id("c"),
            "track": track,
            "start": start,
            "duration": length,
            "color": if item.kind == MediaKind::Audio { "green" } else { color },
            "fade_in": 0,
            "fade_out": 0,
            "type": "audio",
            "media": item.id,
            "source_in": 0,
            "speed": 1,
            "volume_db": 0,
        });
        if let (Some(link), Some(fields)) = (&link, value.as_object_mut()) {
            fields.insert("link".to_owned(), json!(link));
        }
        project.clips.push(clip(value)?);
    }
    Ok(())
}

/// What the person added, for the agent's context (routes.ts `importMedia`).
pub fn remember_added(app: &App, id: &str, added: &[String]) {
    let dir = app.store.uploads_dir(id);
    let project = app.store.get(id).map(|live| Arc::clone(&live.project));
    for media in added {
        let name = project
            .as_ref()
            .and_then(|project| project.media(media))
            .map_or_else(|| media.clone(), |one| one.name.clone());
        uploads::note(
            &dir,
            Uploaded::new(now_ms(), &name, Some(media), None, None),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_headless_import_can_place_footage_and_make_its_previews_on_open() {
        let home = tempfile::tempdir().unwrap();
        let mut config = crate::Config::new(home.path());
        config.port = 0;
        let app = App::open(&config).unwrap();
        let id = "disk";
        let project = Project::new(id.into(), "Local".into(), Default::default());
        app.store.put(project, "test").unwrap();
        let path = home.path().join("camera.mp4");
        assert!(edit_engine::util::quiet_ffmpeg()
            .args([
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=128x72:rate=30:duration=1",
                "-threads",
                "1",
                "-c:v",
                "libx264"
            ])
            .arg(&path)
            .status()
            .unwrap()
            .success());
        let paths = [path.to_string_lossy().into_owned()];
        let imported = import_disk(&app, id, &paths, true, "test", true).unwrap();
        assert!(imported.errors.is_empty());
        assert_eq!(imported.added.len(), 1);
        let live = app.store.get(id).unwrap();
        assert_eq!(live.project.clips.len(), 1);
        let source = &live.project.media[0].path;
        let files = app.media.paths(source);
        // ensure() creates this directory before queuing any work.
        assert!(!files.proxy.parent().unwrap().exists());
        app.media.ensure_for_review(&live.project, true);
        assert!(!files.proxy.parent().unwrap().exists());
        app.media.ensure_project(&live.project);
        assert!(files.proxy.parent().unwrap().is_dir());
        tokio::time::timeout(Duration::from_secs(30), async {
            while !files.proxy_done.is_file() || !files.light.is_file() {
                if let Some(error) = app.media.status(source).error {
                    panic!("opening the project failed to warm the previews: {error}");
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .unwrap();
        assert!(files.proxy.is_file());
        assert_eq!(app.store.get(id).unwrap().rev, live.rev);
        app.media.stop();
    }

    #[test]
    fn footage_sets_a_rate_it_divides_into() {
        assert_eq!(footage_rate(23.976), (24, true));
        assert_eq!(footage_rate(24.0), (24, false));
        assert_eq!(footage_rate(50.0), (25, false));
        assert_eq!(footage_rate(29.97), (30, true));
        assert_eq!(footage_rate(59.94), (30, true));
        assert_eq!(footage_rate(60.0), (30, false));
        assert_eq!(footage_rate(12.0), (30, false));
        assert_eq!(footage_rate(f64::NAN), (30, false));
    }

    #[test]
    fn media_is_laid_at_the_end_linked() {
        let mut project = Project::new(
            "p1".to_owned(),
            "t".to_owned(),
            edit_core::Settings::default(),
        );
        let made = Made {
            path: "/a.mp4".to_owned(),
            name: "a.mp4".to_owned(),
            probe: Probe {
                kind: MediaKind::Video,
                duration: 2.0,
                width: 1920,
                height: 1080,
                fps: 30.0,
                has_audio: true,
            },
        };
        let id = project.fresh_id("m");
        project.media.push(media_from(&id, &made).unwrap());
        place_at_end(&mut project, &id).unwrap();
        place_at_end(&mut project, &id).unwrap();
        assert_eq!(project.clips.len(), 4);
        assert_eq!(project.clips[2].start, 60);
        assert_eq!(project.clips[0].link, project.clips[1].link);
        assert!(project.clips[0].link.is_some());
        assert_eq!(project.clips[2].color, edit_core::ClipColor::Purple);
    }
}
