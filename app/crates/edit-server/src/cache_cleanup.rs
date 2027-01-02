//! The cache kept to what's used (cache_cleanup.ts), from the ledger of every
//! file here by project and kind (ledger.rs). Storage follows each project's
//! state, with no settings:
//!
//! - In work: open here in the last 10 minutes, an export running for it,
//!   something of it not in R2 yet, or opened or saved here in the last 5
//!   days. If room is short, a closed, fully uploaded edit can give back
//!   old download blocks and render intermediates before any working copies.
//! - Idle (not worked on in 5 days): retire rebuildable cache files that
//!   are themselves at least 5 days old. Keep the project's actual playback
//!   keys and files. If space is short, work from the oldest idle edit first.
//! - Settled (archived, nine days idle or explicitly let go by
//!   hand): its copies go at each pass, room needed or not.
//! - Unreferenced cleaned videos can retire after six hours, once the
//!   original is confirmed in R2. Other unowned cloud copies wait nine
//!   days unless space is short or someone asks (`edit cache clean`).
//!
//! Wherever they are, half-written files a day old go (a writer's whose
//! process is gone), as do an export's chunks, sound minutes and review
//! pieces and a clean's chunks after 5 days (never while a clean is on
//! the table), and the cheap-to-make files (previews, thumbnails, peaks,
//! loudness, censor) of media folders no project uses. What cost money to
//! make (transcripts, analysis) stays. Nothing written in the last hours
//! goes, nor anything an upload hasn't landed, nor a file of the person's.
//!
//! Done projects give up exact-size originals confirmed by R2, including
//! confirmations from a manual backfill. Under disk pressure, unused
//! originals, completed Script recordings and resting projects' originals can
//! go too. Recently opened projects must still have a whole local proxy.
//! A local-first edit keeps its masters until it is done.
//! Unused media folders go after 30 days once their paid analysis is backed up.
//!
//! Settings > Storage frees by hand what the pass would for room, but for
//! what's in work (by_hand.rs), and says how much first by a pass that
//! deletes nothing.
//!
//! Counted 30 s after the start, cleaned 10 minutes after, then hourly; one
//! pass at a time, on the blocking pool.

use crate::fields::Fields as _;
use edit_formats::JoinText as _;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};

use crate::earlier_videos::retention as earlier;
use crate::files::now_ms;
use crate::ledger::{self, Entry, Ledger};

pub(crate) use confirm::Originals;
pub(crate) mod archived;
pub(crate) mod by_hand;
mod confirm;
mod storage;
pub(crate) mod twins;
pub(crate) use storage::{
    admit, admit_job, admit_video_batch, ask_for_room, cache_floor, import_room, prepare_import,
    room_to_go_on, usable, with_room_for, work_floor,
};

/// Working cache target on ordinary disks. Small disks use `reserve_for`.
pub const KEEP_FREE_BYTES: u64 = 15_000_000_000;
const MAX_CACHE_RESERVE: u64 = 30_000_000_000;
/// The in-flight pass owns the ledger until it finishes. A second cleaner
/// leaves the work to it without waiting behind a disk scan or a render.
const CLEAN_TURN_WAIT: Duration = Duration::ZERO;
const DONE_WAIT: Duration = Duration::from_secs(1);
const DAY: u64 = 24 * 3600 * 1000;
/// Recently touched: maybe in use right now.
const RECENT: u64 = 2 * DAY;
/// A copy this new may be uploading or playing.
const COPY_RECENT: u64 = 6 * 3600 * 1000;
/// Downloads, chunks and review copies go this long after they were written.
const DOWNLOADED: u64 = IN_WORK_MS;
pub const IN_WORK_MS: u64 = 5 * DAY;
pub const LET_GO_MS: u64 = 9 * DAY;
pub const CLEAN_CHUNKS_KEEP_MS: u64 = IN_WORK_MS;
/// Opened in the editor this lately: kept even with the disk all but full.
const OPEN_NOW: u64 = 10 * 60 * 1000;
/// When the counting and the cleaning start, and how often the cleaning comes again.
pub const COUNT_AFTER: Duration = Duration::from_secs(30);
pub const FIRST_CLEAN_AFTER: Duration = Duration::from_secs(10 * 60);
pub const CLEAN_EVERY: Duration = Duration::from_secs(3600);

/// What's made again cheaply in a media folder.
fn is_rebuilt(name: &str) -> bool {
    [
        "preview",
        "thumbs",
        "peaks",
        "loudness",
        "censor",
        "light",
        "clean-chunks",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
}

/// A half-written file: `.partial` (then `.`, `-` or the end), or a `.sb-<hex>-` scratch.
pub fn is_partial(name: &str) -> bool {
    let partial = name.match_indices(".partial").any(|(at, found)| {
        matches!(
            name.get(at + found.len()..at + found.len() + 1),
            None | Some(".") | Some("-")
        )
    });
    partial
        || name.match_indices(".sb-").any(|(at, found)| {
            let rest = name.get(at + found.len()..).unwrap_or("");
            let hex = rest
                .bytes()
                .take_while(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
                .count();
            hex > 0 && rest.as_bytes().get(hex) == Some(&b'-')
        })
}

/// Whether the process that wrote a file (by its pid in the name) is gone; unsure is no.
fn writer_gone(pid: u64) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        if pid <= 0 {
            return false;
        }
        // SAFETY: signal 0 only asks whether the process is there.
        let there = unsafe { libc::kill(pid, 0) } == 0;
        !there && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// A failed statvfs also reports zero. Never use an unknown reading to
/// accelerate export retention.
pub(crate) fn export_shortage(home: &Path) -> u64 {
    match disk_space(home) {
        None | Some((0, _)) => 0,
        Some((free, capacity)) => reserve(capacity).saturating_sub(free),
    }
}

/// The free bytes on the disk holding `dir` (its nearest folder that's there).
pub fn free_bytes(dir: &Path) -> u64 {
    measured_free(dir).unwrap_or(0)
}

fn measured_free(dir: &Path) -> Option<u64> {
    disk_space(dir).map(|(free, _)| free)
}

// statvfs's fields are u64 on Linux, narrower on macOS.
#[allow(clippy::useless_conversion)]
pub(crate) fn disk_space(dir: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let mut at = Some(dir);
        while let Some(path) = at {
            if path.exists() {
                let text = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
                // SAFETY: statvfs fills the struct we own from a NUL-terminated path; zeroed is a valid statvfs.
                let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
                if unsafe { libc::statvfs(text.as_ptr(), &mut stat) } == 0 {
                    let unit = u64::from(stat.f_frsize);
                    return Some((
                        u64::from(stat.f_bavail).saturating_mul(unit),
                        u64::from(stat.f_blocks).saturating_mul(unit),
                    ));
                }
                return None;
            }
            // A missing mounted data tree must never report the internal disk's free space.
            if path.is_symlink() {
                return None;
            }
            at = path.parent();
        }
        None
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        None
    }
}

/// Start reclaiming when free space falls below 10% of the cache disk,
/// bounded to 15–30 GB on ordinary drives. On small disks (<75 GB, such as a
/// 32 GB Linux box), scale down to 20% of capacity above the active cache
/// floor so Edit does not permanently treat half the drive as unusable.
pub(crate) fn retention_floor(capacity: u64) -> u64 {
    const SMALL_DISK: u64 = 75_000_000_000;
    if capacity > 0 && capacity < SMALL_DISK {
        return (capacity / 5)
            .max(storage::cache_floor())
            .min(KEEP_FREE_BYTES);
    }
    (capacity / 10).clamp(KEEP_FREE_BYTES, MAX_CACHE_RESERVE)
}

/// Use the smaller working reserve for downloads and foreground writes.
/// Only the routine retention pass aims for up to 30 GB on a large disk.
fn reserve(capacity: u64) -> u64 {
    retention_floor(capacity).min(KEEP_FREE_BYTES)
}

pub(crate) fn reserve_for(dir: &Path) -> u64 {
    disk_space(dir).map_or(KEEP_FREE_BYTES, |(_, capacity)| reserve(capacity))
}

fn retention_target(cache: &Path) -> u64 {
    disk_space(cache).map_or(KEEP_FREE_BYTES, |(_, capacity)| retention_floor(capacity))
}

use crate::files::modified_ms as mtime;

fn atime(meta: &std::fs::Metadata) -> u64 {
    meta.accessed().map_or(0, crate::files::time_ms)
}

fn names_in(dir: &Path) -> Vec<String> {
    if !std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()) {
        return Vec::new();
    }
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|read| {
            read.flatten()
                .filter_map(|entry| entry.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn age_of(path: &Path, now: u64) -> u64 {
    std::fs::metadata(path).map_or(0, |meta| now.saturating_sub(mtime(&meta)))
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Every project's last deliberate open or work here (`<home>/opened.json`).
pub fn opened_times(home: &Path) -> HashMap<String, u64> {
    let Ok(Some(Value::Object(saved))) = crate::files::read_state(&home.join("opened.json")) else {
        return HashMap::new();
    };
    saved
        .into_iter()
        .filter_map(|(id, at)| {
            Some((
                id,
                at.as_f64().filter(|at| at.is_finite() && *at >= 0.0)? as u64,
            ))
        })
        .collect()
}

/// The files uploads haven't landed yet (`jobs.json`); `None` when it won't read (any file may be the only copy).
fn pending_uploads(home: &Path) -> Option<HashSet<String>> {
    let path = home.join("jobs.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return (!path.exists()).then(HashSet::new);
    };
    let jobs: Vec<Value> = serde_json::from_str(&text).ok()?;
    let mut pending = HashSet::new();
    for job in jobs {
        if job.string("kind") != Some("upload") || job.string("state") == Some("done") {
            continue;
        }
        for field in ["local", "file", "originalKey", "proxy"] {
            if let Some(one) = job
                .get("args")
                .and_then(|args| args.get(field))
                .and_then(Value::as_str)
            {
                pending.insert(one.to_owned());
            }
        }
    }
    Some(pending)
}

/// Whether a clean is running or waiting to carry on here; unreadable is taken as one.
fn clean_on_table(home: &Path) -> bool {
    let path = home.join("jobs.json");
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<Vec<Value>>(&text).map_or(true, |jobs| {
            jobs.iter().any(|job| {
                job.string("kind") == Some("clean")
                    && matches!(job.string("state"), Some("running" | "queued" | "waiting"))
            })
        }),
        Err(_) => path.exists(),
    }
}

/// Folders under `edit/` whose keys name a source's place next.
const KEYED: [&str; 7] = [
    "originals/",
    "excerpts/",
    "proxies/",
    "sound/",
    "analysis/",
    "scrub/",
    "pieces/",
];

/// The footage an R2 key is of, as `<kind>/<id>`, or `playback:<project>` for a project's render; `None` for any other.
pub fn owner_token(key: &str) -> Option<String> {
    let mut rest = key.strip_prefix("edit/").unwrap_or(key);
    if let Some(after) = rest.strip_prefix("exports/") {
        if after.starts_with("playback/") {
            rest = after;
        }
    }
    if let Some(after) = rest.strip_prefix("exports/") {
        let mut parts = after.splitn(2, '/');
        if let (Some(project), Some(name)) = (parts.next(), parts.next()) {
            if name.starts_with("effect-") && !name.contains('/') && !project.is_empty() {
                return Some(format!("playback:{project}"));
            }
        }
    }
    if let Some(after) = rest.strip_prefix("playback/") {
        let project = after.split('/').next().unwrap_or("");
        return (!project.is_empty()).then(|| format!("playback:{project}"));
    }
    let mut stripped = true;
    while stripped {
        stripped = false;
        for folder in KEYED {
            if let Some(after) = rest.strip_prefix(folder) {
                rest = after;
                stripped = true;
            }
        }
    }
    // A pieced proxy's layout version.
    if let Some((version, after)) = rest.split_once('/') {
        if version.strip_prefix('v').is_some_and(|digits| {
            !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
        }) {
            rest = after;
        }
    }
    let (kind, after) = rest.split_once('/')?;
    if !matches!(kind, "drive" | "youtube" | "sha256") {
        return None;
    }
    let id: String = after
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    (!id.is_empty()).then(|| format!("{kind}/{id}"))
}

/// The source a Drive or YouTube download in the media is of, by its folder.
pub fn download_token(home: &Path, path: &str) -> Option<String> {
    let relative = path.strip_prefix(&format!("{}/", text(&home.join("media"))))?;
    let parts: Vec<&str> = relative.split('/').collect();
    let tail = |rest: &[&str]| -> Option<String> {
        match rest {
            ["youtube", id, file] if id.len() >= 6 && ledger::is_id(id) && !file.is_empty() => {
                Some(format!("youtube/{id}"))
            }
            [id, file] if id.len() >= 6 && ledger::is_id(id) && !file.is_empty() => {
                Some(format!("drive/{id}"))
            }
            _ => None,
        }
    };
    match parts.as_slice() {
        [project, "drive", rest @ ..] if ledger::is_id(project) => tail(rest),
        ["drive", rest @ ..] => tail(rest),
        _ => None,
    }
}

/// A registry source's place (`drive:<id>#<range>` → `drive/<id>`).
fn source_token(source: &str) -> Option<String> {
    let (kind, rest) = source.split_once(':')?;
    if !matches!(kind, "drive" | "youtube" | "sha256") {
        return None;
    }
    let id: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    (!id.is_empty()).then(|| format!("{kind}/{id}"))
}

/// An original's content folder (`originals/sha256/<hex>/`) from its key or its path under `<cache>/cloud/`.
fn hash_folder_of(key: &str) -> Option<String> {
    let rest = key.strip_prefix("edit/").unwrap_or(key);
    let after = rest.strip_prefix("originals/sha256/")?;
    let (hex, name) = after.split_once('/')?;
    (hex.len() == 64
        && hex
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        && !name.is_empty()
        && !name.contains('/'))
    .then(|| format!("originals/sha256/{hex}/"))
}

fn valid_key(key: &str) -> bool {
    key.len() <= 1024
        && key.starts_with("edit/")
        && !key.chars().any(|c| c.is_control() || c == '\\')
        && key
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

/// A project's part in what's used.
#[derive(Clone, Debug, Default)]
struct UsedProject {
    /// When its file was last written here.
    saved: u64,
    /// Its cloud footage's places in keys.
    tokens: HashSet<String>,
    /// Something of it isn't in R2 yet: in work.
    unconfirmed: bool,
    local_first: HashSet<String>,
    earlier_video: bool,
}

/// Every saved project's media and their media keys, read from the project files.
#[derive(Default)]
struct Used {
    paths: HashSet<String>,
    keys: HashSet<String>,
    missing: usize,
    projects: BTreeMap<String, UsedProject>,
    key_projects: HashMap<String, HashSet<String>>,
    path_projects: HashMap<String, HashSet<String>>,
    exact_keys: HashMap<String, HashSet<String>>,
    chunk_projects: HashMap<String, HashSet<String>>,
    named_originals: HashSet<String>,
    working_in_use: HashSet<String>,
    originals: HashMap<String, HashSet<String>>,
    proxies: HashMap<String, HashSet<String>>,
    earlier_originals: HashMap<String, (String, u64)>,
}

fn put(map: &mut HashMap<String, HashSet<String>>, key: &str, id: &str) {
    map.entry(key.to_owned()).or_default().insert(id.to_owned());
}

/// Superseded excerpts can go without a backup, but a different project
/// with the same local path or an upload still using their input keeps them.
fn earlier_protected(
    used: &Used,
    pending: Option<&HashSet<String>>,
    id: &str,
    media: &edit_core::Media,
    file: &Path,
) -> bool {
    let file = text(file);
    pending.is_none_or(|pending| pending.contains(&file) || pending.contains(&media.path))
        || used
            .path_projects
            .get(&file)
            .is_some_and(|owners| owners.iter().any(|owner| owner != id))
}

pub(crate) fn retire_earlier_after_translation(app: &crate::App, id: &str, code: &str) {
    let pending = pending_uploads(app.store.home());
    let snapshot = std::cell::OnceCell::new();
    for file in earlier::retire(app, id, Some(code), |media, file| {
        snapshot
            .get_or_init(|| used(app.store.home(), &app.store.cache_dir(), pending.as_ref()))
            .as_ref()
            .is_none_or(|used| earlier_protected(used, pending.as_ref(), id, media, file))
    }) {
        if crate::file_pins::pinned(&file) {
            continue;
        }
        if let Err(error) = std::fs::remove_file(&file) {
            if error.kind() != std::io::ErrorKind::NotFound {
                crate::diag::warn!("cache", "couldn't remove {}: {error}", file.display());
            }
        } else {
            app.media.evicted(&text(&file));
        }
    }
}

/// What every project here uses; `None` when a project file won't read (then everything counts as used).
fn used(home: &Path, cache: &Path, pending: Option<&HashSet<String>>) -> Option<Used> {
    let mut out = Used::default();
    let mut local_keys = HashMap::new();
    let dir = home.join("projects");
    let names = match crate::store::project_files(&dir) {
        Ok(read) => read.collect::<Result<Vec<_>, _>>().ok()?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(_) => return None,
    };
    let home_text = format!("{}/", text(home));
    let not_up = |one: Option<&str>| {
        one.is_some_and(|one| pending.is_none_or(|pending| pending.contains(one)))
    };
    for (id, path) in names {
        let meta = std::fs::metadata(&path).ok()?;
        if !meta.is_file() {
            continue;
        }
        let value = crate::files::optional_json::<crate::store::ProjectMedia>(&path);
        let Some(value) = value else {
            crate::diag::warn!(
                "cache",
                "{id}.json won't read, so nothing it might use is cleaned"
            );
            return None;
        };
        let mut project = UsedProject {
            saved: mtime(&meta),
            ..UsedProject::default()
        };
        let media = &value.media;
        let local = value.local_media
            || media.iter().any(|item| {
                item.child("cloud")
                    .string("proxy")
                    .is_some_and(|key| key.starts_with("edit/proxies/v720/"))
            });
        let playing = value.playing();
        let languages_dir = home.join("media").join(&id).join("languages");
        let mut latest = HashSet::new();
        for item in media.iter().rev() {
            if item.string("kind") != Some("video") {
                continue;
            }
            let Some(name) = item.string("name") else {
                continue;
            };
            let Some(group) = earlier::group(name) else {
                continue;
            };
            let path = text(&languages_dir.join(name));
            let original = earlier_original(item);
            if original.is_none() && item.string("path") != Some(&path) {
                continue;
            }
            project.earlier_video = true;
            // A clip can still use an older version, including a manual
            // language choice that can't be made again from the current edit.
            if latest.insert(group) {
                if let Some((key, bytes)) = original {
                    out.earlier_originals.insert(path, (key.to_owned(), bytes));
                }
            }
        }
        for item in media {
            let item_path = item.string("path");
            let here = item_path.map(|path| {
                local_keys
                    .entry(path.to_owned())
                    .or_insert_with(|| {
                        let file = crate::files::expand_home(path);
                        if !crate::drives::answering(&file) {
                            return (false, None);
                        }
                        // A mount can answer at its root while a particular file stalls.
                        // Use the drive's bounded check, and reuse its stat for the key.
                        let meta = crate::drives::metadata_blocking(&file).ok();
                        (
                            meta.is_some(),
                            meta.as_ref().map(|meta| {
                                edit_engine::media::key_with_metadata(&file, Some(meta))
                            }),
                        )
                    })
                    .clone()
            });
            match item.get("cloud").filter(|cloud| cloud.is_object()) {
                Some(cloud) => {
                    let original = cloud.string("original");
                    let proxy = cloud.string("proxy");
                    if let Some(proxy) = proxy.filter(|key| crate::cloud::valid_key(key)) {
                        let local = crate::cloud_media::local_path(cache, proxy);
                        let playback = crate::cloud_media::playback_path(proxy, 0);
                        for path in [local.as_path(), Path::new(&playback)] {
                            let key = edit_engine::media::media_key(path);
                            out.keys.insert(key.clone());
                            put(&mut out.key_projects, &key, &id);
                        }
                    }
                    if item.string("id").is_some_and(|id| playing.contains(id)) {
                        if let Some(key) = proxy.filter(|key| key.starts_with("edit/proxies/v720/"))
                        {
                            out.working_in_use.insert(key.to_owned());
                        }
                    }
                    for key in [original, proxy].into_iter().flatten() {
                        put(&mut out.exact_keys, key, &id);
                        if let Some(folder) = hash_folder_of(key) {
                            out.named_originals.insert(folder);
                        }
                        if let Some(token) = owner_token(key) {
                            project.tokens.insert(token);
                        }
                    }
                    if let Some(original) = original {
                        if local
                            && item.string("kind") == Some("video")
                            && proxy.is_some_and(|key| {
                                key == original || key.starts_with("edit/proxies/v720/")
                            })
                        {
                            project.local_first.insert(original.to_owned());
                        }
                        if let Some(proxy) = proxy.filter(|proxy| *proxy != original) {
                            put(&mut out.proxies, original, proxy);
                        }
                    }
                    if let Some(source) = cloud.string("source") {
                        put(
                            &mut out.chunk_projects,
                            &ledger::clean_chunks_folder(source),
                            &id,
                        );
                        if let Some(token) = source_token(source) {
                            if let Some(original) = original {
                                put(&mut out.originals, &token, original);
                            }
                            project.tokens.insert(token);
                        }
                    }
                    if original.is_none() || not_up(original) || not_up(proxy) || not_up(item_path)
                    {
                        project.unconfirmed = true;
                    }
                }
                None => {
                    if item_path.is_some_and(|path| path.starts_with(&home_text))
                        && here.as_ref().is_some_and(|(exists, _)| *exists)
                    {
                        project.unconfirmed = true;
                    }
                }
            }
            let (Some(item_path), Some((exists, key))) = (item_path, here) else {
                continue;
            };
            out.paths.insert(item_path.to_owned());
            put(&mut out.path_projects, item_path, &id);
            if !exists {
                let proxy = item.child("cloud").string("proxy");
                if !proxy.is_some_and(valid_key) {
                    out.missing += 1;
                }
                continue;
            }
            if let Some(key) = key {
                out.keys.insert(key.clone());
                put(&mut out.key_projects, &key, &id);
            }
        }
        out.projects.insert(id, project);
    }
    let mut keys: Vec<_> = out
        .key_projects
        .iter()
        .flat_map(|(key, owners)| owners.iter().map(|owner| (key.clone(), owner.clone())))
        .collect();
    let mut aliases = HashMap::new();
    while let Some((key, owner)) = keys.pop() {
        for alias in aliases
            .entry(key.clone())
            .or_insert_with(|| crate::cloud_media::watch_keys(&cache.join(&key)))
        {
            if ledger::is_key_folder(alias) {
                out.keys.insert(alias.clone());
                if out
                    .key_projects
                    .entry(alias.clone())
                    .or_default()
                    .insert(owner.clone())
                {
                    keys.push((alias.clone(), owner.clone()));
                }
            }
        }
    }
    Some(out)
}

/// Where a project stands, for what of it is kept here.
// Most protected first. A shared file takes its busiest owner's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Work,
    Idle,
    Done,
}

#[derive(Clone, Copy, Debug)]
struct Standing {
    state: State,
    last: u64,
    opened: u64,
    active: bool,
}

/// What a pass needs of the server: where, and what's busy.
#[derive(Clone, Debug, Default)]
pub struct Context {
    pub home: PathBuf,
    pub cache: PathBuf,
    /// Projects with work running (an export).
    pub busy: HashSet<String>,
    /// A render registry was being updated when the pass looked.
    pub render_activity_unknown: bool,
    /// Projects whose Done mark has had the full grace period.
    pub done: HashSet<String>,
    /// Each project's name.
    pub names: HashMap<String, String>,
    /// The free bytes to take as the disk's (tests); the disk's own when unset.
    pub free: Option<u64>,
}

fn standings(
    ctx: &Context,
    used: &Used,
    done: &HashSet<String>,
    now: u64,
    let_go_ms: Option<u64>,
) -> HashMap<String, Standing> {
    let opened = opened_times(&ctx.home);
    let archived: HashSet<String> = crate::files::optional_json::<serde_json::Map<String, Value>>(
        ctx.home.join("cloud").join("archived.json"),
    )
    .map(|map| map.keys().cloned().collect())
    .unwrap_or_default();
    used.projects
        .iter()
        .map(|(id, project)| {
            let opened_at = opened.get(id).copied().unwrap_or(0);
            let last = opened_at.max(project.saved);
            let working = ctx.busy.contains(id);
            let active =
                ctx.render_activity_unknown || working || now.saturating_sub(opened_at) < OPEN_NOW;
            let seen = opened.get(id).copied().unwrap_or(project.saved);
            let old = let_go_ms.is_some_and(|ms| now.saturating_sub(seen) >= ms);
            let state = if active || project.unconfirmed {
                State::Work
            } else if done.contains(id)
                || (ctx.done.contains(id) && now.saturating_sub(opened_at) >= LET_GO_MS)
                || archived.contains(id)
                || now.saturating_sub(last) >= LET_GO_MS
                || old
            {
                State::Done
            } else if now.saturating_sub(last) < IN_WORK_MS {
                State::Work
            } else {
                State::Idle
            };
            (
                id.clone(),
                Standing {
                    state,
                    last,
                    opened: opened_at,
                    active,
                },
            )
        })
        .collect()
}

fn done_edits(rows: &Value, now: u64) -> HashSet<String> {
    rows.as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let at = row.number("at")?;
            if !row.is_true("done") || at <= 0.0 || now.saturating_sub(at as u64) < LET_GO_MS {
                return None;
            }
            // A done script keeps its whole key (`script:<id>`), which no project's id looks like.
            let key = row.string("key")?;
            if key.starts_with("script:") {
                return Some(key.to_owned());
            }
            let id = key.strip_prefix("edit:")?;
            ledger::is_id(id).then(|| id.to_owned())
        })
        .collect()
}

/// Whose each file is, from the projects' media.
fn attribute(
    entries: &mut [Entry],
    ctx: &Context,
    used: &Used,
    downloads: &HashMap<String, String>,
) {
    let cloud_dir = format!("{}/", text(&ctx.cache.join("cloud")));
    let chunks_dir = format!("{}/", text(&ctx.cache.join("clean-chunks")));
    let media_dir = format!("{}/", text(&ctx.home.join("media")));
    let cache_text = format!("{}/", text(&ctx.cache));
    let mut by_token: HashMap<String, HashSet<String>> = HashMap::new();
    for (id, project) in &used.projects {
        for token in &project.tokens {
            put(&mut by_token, token, id);
        }
        put(&mut by_token, &format!("playback:{id}"), id);
    }
    let mut block_tokens: HashMap<String, Option<String>> = HashMap::new();
    for entry in entries.iter_mut() {
        let mut owners: Vec<String> = entry.project.iter().cloned().collect();
        let mut add = |ids: Option<&HashSet<String>>| {
            crate::extend_unique(&mut owners, ids.into_iter().flatten());
        };
        add(used.path_projects.get(&entry.path));
        if let Some(relative) = entry.path.strip_prefix(&cloud_dir) {
            if let Some(after) = relative.strip_prefix("blocks/") {
                let folder = after.split('/').next().unwrap_or("").to_owned();
                let token = block_tokens
                    .entry(folder.clone())
                    .or_insert_with(|| {
                        std::fs::read_to_string(
                            ctx.cache
                                .join("cloud/blocks")
                                .join(&folder)
                                .join("meta.json"),
                        )
                        .ok()
                        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                        .and_then(|meta| meta.get("key")?.as_str().and_then(owner_token))
                    })
                    .clone();
                if let Some(token) = token {
                    add(by_token.get(&token));
                }
            } else {
                let key = format!("edit/{relative}");
                match used.exact_keys.get(&key) {
                    Some(exact) => add(Some(exact)),
                    None => {
                        let named = hash_folder_of(relative)
                            .is_some_and(|folder| used.named_originals.contains(&folder));
                        if !named {
                            if let Some(token) = owner_token(&key) {
                                add(by_token.get(&token));
                            }
                        }
                    }
                }
            }
        } else if let Some(relative) = entry.path.strip_prefix(&chunks_dir) {
            add(used
                .chunk_projects
                .get(relative.split('/').next().unwrap_or("")));
        } else if entry.path.starts_with(&media_dir) {
            let token = match downloads.get(&entry.path) {
                Some(key) => owner_token(key),
                None => download_token(&ctx.home, &entry.path),
            };
            if let Some(token) = token {
                add(by_token.get(&token));
            }
        } else if let Some(relative) = entry.path.strip_prefix(&cache_text) {
            let folder = relative.split('/').next().unwrap_or("");
            if ledger::is_key_folder(folder) && relative.contains('/') {
                add(used.key_projects.get(folder));
            }
        }
        entry.owners = owners;
    }
}

/// A project's files of one state, as one: what's evicted together.
struct Group<'a> {
    state: Option<State>,
    last: u64,
    files: Vec<&'a Entry>,
}

/// What `edit cache clean` asks.
#[derive(Clone, Debug, Default)]
pub struct Limits {
    pub free_bytes: u64,
    /// Projects let go by hand now: as done ones, their newest copies too.
    pub evict: HashSet<String>,
    /// A project not opened here this long is let go as a done one.
    pub let_go_ms: Option<u64>,
    /// Nobody's copies go now, not nine days after they were last written.
    pub unused: bool,
    /// Asked for in Settings (by_hand.rs): nothing in work goes, nor anything just written, and someone waits on it.
    pub by_hand: bool,
    /// Nothing is deleted or noted: the report says what would be.
    pub dry: bool,
}

/// What a pass did.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Report {
    pub folders: u64,
    pub files: u64,
    pub bytes: u64,
    pub removed: Vec<String>,
    pub kinds: BTreeMap<String, u64>,
    pub held: Vec<HeldFiles>,
}

/// Files of a let-go project that stayed for one reason.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct HeldFiles {
    pub why: String,
    pub files: u64,
    pub bytes: u64,
    pub examples: Vec<String>,
}

const NOT_SAID: &str = "kept by the pass for a reason it didn't say (see edit log grep=cache)";
const ORIGINALS_KEPT: &str = "an original: R2 has not confirmed a whole copy";

fn is_copy(entry: &Entry) -> bool {
    entry.evictable && ledger::tier_of(entry.kind).is_some()
}

/// A cache miss here can be served from the recording or fetched by range.
/// A proxy can itself live under pieces/, and a project can use a cache file
/// by path alone. Never treat either as an intermediate.
fn intermediate(entry: &Entry, cache: &Path, used: &Used, recent_project: bool) -> bool {
    use ledger::Kind;
    let Ok(relative) = Path::new(&entry.path).strip_prefix(cache) else {
        return false;
    };
    let Some(name) = relative.to_str() else {
        return false;
    };
    if used.paths.contains(&entry.path)
        || name
            .strip_prefix("cloud/")
            .is_some_and(|key| used.exact_keys.contains_key(&format!("edit/{key}")))
    {
        return false;
    }
    match entry.kind {
        Kind::Clean | Kind::Chunks => true,
        Kind::Proxy if name.starts_with("cloud/blocks/") => name
            .rsplit('/')
            .next()
            .is_some_and(|n| n.parse::<u64>().is_ok()),
        // A recently edited project keeps its prepared stretches and previews.
        _ if recent_project => false,
        Kind::Pieces | Kind::Excerpts => true,
        Kind::Derived => [
            "clean-preview/",
            "cloud/sound/",
            "cloud/scrub/",
            "cloud/exports/playback/",
            "playback/",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix)),
        Kind::Proxy => name.split_once('/').is_some_and(|(folder, file)| {
            ledger::is_key_folder(folder)
                && matches!(
                    file,
                    "preview.mp4" | "preview.m4a" | "preview.done" | "preview-light.mp4"
                )
        }),
        _ => false,
    }
}

/// A preview can be a second name for a working copy. Only the last
/// unlink frees its bytes. Count links together for a single directory
/// deletion, since they are still all present while we walk the directory.
/// The same goes for files that share their bytes (`twins`).
fn released_bytes(
    path: &Path,
    meta: &std::fs::Metadata,
    links: &mut HashMap<(u64, u64), u64>,
    twins: &mut ledger::Twins,
) -> u64 {
    if meta.is_dir() {
        return names_in(path)
            .iter()
            .map(|name| path.join(name))
            .filter_map(|child| {
                let meta = std::fs::symlink_metadata(&child).ok()?;
                Some(released_bytes(&child, &meta, links, twins))
            })
            .sum();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() > 1 {
            let count = links.entry(ledger::file_id(meta).0).or_default();
            *count += 1;
            if *count < meta.nlink() {
                return 0;
            }
        }
    }
    if twins.let_go(ledger::file_id(meta).0) {
        0
    } else {
        meta.len()
    }
}

fn old_folder(path: &Path, cutoff: u64) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if mtime(&meta) >= cutoff || meta.is_symlink() {
        return false;
    }
    !meta.is_dir()
        || std::fs::read_dir(path).is_ok_and(|mut children| {
            children.all(|child| child.is_ok_and(|child| old_folder(&child.path(), cutoff)))
        })
}

fn downloads(ctx: &Context, entries: &mut [Entry], used: &Used) -> HashMap<String, String> {
    let known = crate::cloud_media::read_local_originals(&ctx.cache);
    let media = ctx.home.join("media");
    // A cut next to a download is normally private source footage. Only a
    // matching import makes it an original eligible for the same R2 checks.
    let paths = entries
        .iter()
        .filter(|entry| match entry.kind {
            ledger::Kind::Original => download_token(&ctx.home, &entry.path).is_some(),
            ledger::Kind::Excerpts => {
                !entry.evictable && Path::new(&entry.path).starts_with(&media)
            }
            _ => false,
        })
        .map(|entry| entry.path.as_str())
        .filter(|path| !used.paths.contains(*path));
    let mut downloads = crate::cloud_media::imported_downloads(&ctx.home, &known, paths);
    for entry in entries {
        if entry.kind == ledger::Kind::Excerpts && downloads.contains_key(&entry.path) {
            entry.kind = ledger::Kind::Original;
            entry.evictable = true;
        }
    }
    for (key, entry) in known {
        downloads.entry(entry.path).or_insert(key);
    }
    downloads
}

/// Match the name made by clean.rs, only inside a content-addressed cache
/// folder. The project may still keep an earlier cut for clips or undo.
fn clean_token(cloud: &Path, path: &str) -> Option<String> {
    let relative = Path::new(path).strip_prefix(cloud).ok()?.to_str()?;
    hash_folder_of(relative)?;
    let (_, stamp) = relative.strip_suffix(").mp4")?.rsplit_once(" (cleaned ")?;
    if stamp.is_empty()
        || !stamp
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        return None;
    }
    owner_token(relative)
}

struct OriginalCandidates<'a> {
    groups: &'a [Group<'a>],
    standing: &'a HashMap<String, Standing>,
    used: &'a Used,
    downloads: &'a HashMap<String, String>,
    superseded: &'a HashMap<&'a str, String>,
    now: u64,
}

fn whole_copy(expected: u64, remote: Option<u64>) -> bool {
    expected > 0 && remote == Some(expected)
}

fn earlier_original(item: &Value) -> Option<(&str, u64)> {
    let cloud = item.get("cloud")?;
    let source = cloud.string("source")?;
    let key = cloud.string("original")?;
    let bytes = cloud.unsigned("size")?;
    earlier::exact_original(source, key).then_some((key, bytes))
}

fn original_key(
    ctx: &Context,
    candidates: &OriginalCandidates<'_>,
    entry: &Entry,
) -> Option<String> {
    let path = &entry.path;
    if let Some((key, bytes)) = candidates.used.earlier_originals.get(path) {
        // This named excerpt and the cached original came from the same import.
        // A local path another project uses directly still has to stay here.
        if *bytes == entry.bytes
            && !candidates
                .used
                .path_projects
                .get(path)
                .is_some_and(|owners| owners.iter().any(|id| entry.project.as_ref() != Some(id)))
        {
            return Some(key.clone());
        }
        return None;
    }
    let relative = Path::new(path).strip_prefix(ctx.cache.join("cloud")).ok();
    if let Some(relative) = relative.and_then(Path::to_str) {
        return relative
            .starts_with("originals/")
            .then(|| format!("edit/{relative}"));
    }
    if let Some(key) = candidates.downloads.get(path) {
        return Some(key.clone());
    }
    let token = download_token(&ctx.home, path)?;
    let keys = candidates.used.originals.get(&token)?;
    if keys.len() != 1 {
        return None;
    }
    keys.iter().next().cloned()
}

fn projects_current(home: &Path, used: &Used) -> bool {
    let projects = home.join("projects");
    let mut count = 0;
    let Ok(files) = crate::store::project_files(&projects) else {
        return used.projects.is_empty() && !projects.exists();
    };
    for file in files {
        let Ok((id, path)) = file else { return false };
        let Ok(meta) = std::fs::metadata(path) else {
            return false;
        };
        if meta.is_file() {
            count += 1;
            if used
                .projects
                .get(&id)
                .is_none_or(|project| project.saved != mtime(&meta))
            {
                return false;
            }
        }
    }
    count == used.projects.len()
}

fn proxy_here(cache: &Path, used: &Used, key: &str) -> bool {
    used.proxies.get(key).into_iter().flatten().any(|proxy| {
        crate::cloud::valid_key(proxy)
            && std::fs::symlink_metadata(crate::cloud_media::local_path(cache, proxy))
                .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
    })
}

fn read_rows(path: &Path) -> Vec<Value> {
    crate::files::optional_json(path).unwrap_or_default()
}

fn script_candidate(dir: &Path, relative: &str, now: u64) -> Option<(String, Option<u64>)> {
    let shared = read_rows(&dir.join("edit-shared.json"));
    if let Some(row) = shared
        .iter()
        .find(|row| row.string("file") == Some(relative))
    {
        if row.get("pending").is_some_and(|pending| pending != false) {
            return None;
        }
        return Some((row.owned_string("key")?, None));
    }
    read_rows(&dir.join(".originals/held.json"))
        .into_iter()
        .find_map(|row| {
            let used = row.unsigned("usedAt");
            if row.string("path") == Some(relative)
                && row.is_true("landed")
                && row.is_true("up")
                && row.is_true("piece")
                && used.is_none_or(|at| now.saturating_sub(at) > 3_600_000)
            {
                Some((row.owned_string("key")?, used))
            } else {
                None
            }
        })
}

/// One pass at a time, with what it read.
struct Pass<'a> {
    ctx: &'a Context,
    app: Option<&'a crate::App>,
    checks_left: usize,
    confirm_elapsed: Duration,
    scripts_using: std::cell::OnceCell<HashSet<String>>,
    ledger: &'a Ledger,
    limits: &'a Limits,
    report: Report,
    gone: HashSet<String>,
    gone_dirs: HashSet<String>,
    /// The names of each file with several counted so far, when nothing is deleted.
    links: HashMap<(u64, u64), u64>,
    twins: ledger::Twins,
    why: HashMap<String, String>,
}

impl Pass<'_> {
    fn confirm(&mut self, candidates: &[(&Entry, String)], now: u64) {
        let (Some(app), Ok(runtime)) = (self.app, tokio::runtime::Handle::try_current()) else {
            return;
        };
        let most = if self.limits.by_hand {
            confirm::BY_HAND_WAIT
        } else {
            confirm::WAIT
        };
        let wait = most.saturating_sub(self.confirm_elapsed);
        if !app.cloud.enabled() || self.checks_left == 0 || wait.is_zero() || candidates.is_empty()
        {
            return;
        }
        let originals = &app.cloud.original_checks;
        let keys = originals.select(
            candidates,
            &self.limits.evict,
            self.limits.unused || !self.limits.evict.is_empty(),
            now,
            self.checks_left,
        );
        if keys.is_empty() {
            return;
        }
        self.checks_left -= keys.len();
        let started = std::time::Instant::now();
        // Admission can call this on a runtime thread. Poll the batch off
        // that thread until R2 answers or the remaining HEAD time elapses.
        std::thread::scope(|scope| {
            let _ = scope
                .spawn(|| {
                    runtime.block_on(originals.check(&keys, now, wait, |key| async move {
                        let _ = app.cloud.head(key).await;
                    }));
                })
                .join();
        });
        self.confirm_elapsed += started.elapsed();
    }

    fn original_confirmed(&self, key: &str, bytes: u64) -> bool {
        self.app
            .is_some_and(|app| app.cloud.original_checks.knows(key, bytes))
    }

    fn remove_original(&mut self, entry: &Entry, key: &str) {
        let Some(app) = self.app else { return };
        let in_use = self
            .scripts_using
            .get_or_init(|| crate::script::store::originals(&crate::script::data_of(app)));
        if in_use.contains(&entry.path) {
            return;
        }
        if pending_uploads(&self.ctx.home)
            .is_some_and(|pending| !pending.contains(&entry.path) && !pending.contains(key))
            && !app
                .cloud_media
                .uploads_now()
                .iter()
                .any(|(file, original, _, _)| file == &entry.path || original == key)
        {
            self.remove_copy(entry);
        }
    }

    fn originals(
        &mut self,
        candidates: &OriginalCandidates<'_>,
        pressure: bool,
        state: Option<State>,
    ) {
        let OriginalCandidates {
            groups,
            standing,
            used,
            now,
            ..
        } = candidates;
        if pressure && !self.short() {
            return;
        }
        if self.app.is_none_or(|app| !app.cloud.enabled()) {
            return;
        }
        let pending = pending_uploads(&self.ctx.home);
        let mut asks = Vec::new();
        for group in groups
            .iter()
            .filter(|group| group.state == state || (!pressure && group.state.is_none()))
        {
            for entry in group
                .files
                .iter()
                .copied()
                .filter(|entry| entry.kind == ledger::Kind::Original)
            {
                if self.gone.contains(&entry.path) {
                    continue;
                }
                let Some(key) = original_key(self.ctx, candidates, entry).filter(|key| {
                    key.starts_with("edit/originals/") && crate::cloud::valid_key(key)
                }) else {
                    self.why
                        .insert(entry.path.clone(), ORIGINALS_KEPT.to_owned());
                    continue;
                };
                let eligible = match group.state {
                    Some(State::Done) => !pressure,
                    None => {
                        pressure
                            || self.limits.unused
                            || candidates.superseded.contains_key(entry.path.as_str())
                            || (candidates.downloads.contains_key(&entry.path)
                                && Path::new(&entry.path)
                                    .starts_with(self.ctx.home.join("media/drive")))
                            || (Path::new(&entry.path).starts_with(self.ctx.cache.join("cloud"))
                                && now.saturating_sub(entry.at) >= LET_GO_MS)
                            || download_token(&self.ctx.home, &entry.path).is_some()
                    }
                    Some(State::Idle | State::Work) => {
                        pressure
                            && (group.state == Some(State::Work)
                                || (Path::new(&entry.path)
                                    .starts_with(self.ctx.cache.join("cloud/originals"))
                                    && used.exact_keys.contains_key(&key)))
                            && entry.owners.iter().all(|id| {
                                standing.get(id).is_some_and(|state| {
                                    !state.active
                                        && used.projects.get(id).is_some_and(|project| {
                                            // Local-first playback also needs its used stretches available.
                                            !project.unconfirmed
                                                && !project.local_first.contains(&key)
                                        })
                                        && (now.saturating_sub(state.opened) >= IN_WORK_MS
                                            || proxy_here(&self.ctx.cache, used, &key))
                                })
                            })
                    }
                };
                if eligible
                    && pending
                        .as_ref()
                        .is_some_and(|pending| !pending.contains(&key))
                    && !crate::file_pins::pinned(&entry.path)
                {
                    asks.push((entry, key));
                }
            }
        }
        self.confirm(&asks, *now);
        if !asks
            .iter()
            .any(|(entry, key)| self.original_confirmed(key, entry.bytes))
        {
            return;
        }
        if !projects_current(&self.ctx.home, used) {
            return;
        }
        let opened = opened_times(&self.ctx.home);
        let Some((busy, false)) = self.app.map(crate::platform::cache_activity) else {
            return;
        };
        for (entry, key) in asks {
            if pressure && !self.short() {
                break;
            }
            if self.original_confirmed(&key, entry.bytes) {
                if candidates.superseded.contains_key(entry.path.as_str())
                    && (!busy.is_empty() || clean_on_table(&self.ctx.home))
                {
                    continue;
                }
                if state == Some(State::Work)
                    && entry.owners.iter().any(|id| {
                        standing
                            .get(id)
                            .is_some_and(|state| now.saturating_sub(state.opened) < IN_WORK_MS)
                    })
                    && !proxy_here(&self.ctx.cache, used, &key)
                {
                    continue;
                }
                if entry.owners.iter().any(|id| {
                    busy.contains(id)
                        || opened
                            .get(id)
                            .is_some_and(|at| now_ms().saturating_sub(*at) < OPEN_NOW)
                }) {
                    continue;
                }
                self.remove_original(entry, &key);
            } else {
                self.why
                    .insert(entry.path.clone(), ORIGINALS_KEPT.to_owned());
            }
        }
    }

    fn script_copies(&mut self, entries: &[Entry], used: Option<&Used>, now: u64) {
        let Some(app) = self.app.filter(|app| app.cloud.enabled() && self.short()) else {
            return;
        };
        let root = ledger::scripts_of(&self.ctx.home);
        let mut candidates = Vec::new();
        for entry in entries
            .iter()
            .filter(|entry| entry.evictable && entry.kind == ledger::Kind::Original)
        {
            let Ok(relative) = Path::new(&entry.path).strip_prefix(&root) else {
                continue;
            };
            let Some((id, relative)) = relative.to_str().and_then(|path| path.split_once('/'))
            else {
                continue;
            };
            let busy = app.script.imports.importing(id)
                || app.script.jobs.running(id)
                || app.script.footage.running(id);
            let named = used.is_none_or(|used| used.paths.contains(&entry.path));
            if busy
                || named
                || now.saturating_sub(entry.at) <= 3_600_000
                || crate::file_pins::pinned(&entry.path)
            {
                continue;
            }
            if let Some((key, used_at)) = script_candidate(&root.join(id), relative, now) {
                if key.starts_with("edit/originals/") && crate::cloud::valid_key(&key) {
                    candidates.push((entry, key, used_at.unwrap_or(entry.at), id, relative));
                }
            }
        }
        candidates.sort_by_key(|candidate| candidate.2);
        let asks: Vec<_> = candidates
            .iter()
            .map(|(entry, key, ..)| (*entry, key.clone()))
            .collect();
        self.confirm(&asks, now);
        if used.is_none_or(|used| !projects_current(&self.ctx.home, used)) {
            return;
        }
        let before = self.free();
        let counted = self.report.bytes;
        for (entry, key, _, id, relative) in candidates {
            if self.free().max(before + self.report.bytes - counted) >= self.limits.free_bytes {
                break;
            }
            if self.original_confirmed(&key, entry.bytes)
                && !app.script.imports.importing(id)
                && !app.script.jobs.running(id)
                && !app.script.footage.running(id)
                && script_candidate(&root.join(id), relative, now)
                    .is_some_and(|(current, _)| current == key)
            {
                self.remove_original(entry, &key);
            }
        }
    }

    fn remove(&mut self, path: &Path) {
        let entry = self.ledger.get(&text(path));
        self.unlink(path, entry.as_ref());
    }

    // Compare against the file selected in this pass. A concurrent fill
    // may have replaced it and updated the live ledger in the meantime.
    fn remove_copy(&mut self, entry: &Entry) {
        self.unlink(Path::new(&entry.path), Some(entry));
    }

    fn unlink(&mut self, path: &Path, entry: Option<&Entry>) {
        let shown = text(path);
        if crate::file_pins::pinned(path) {
            self.why.insert(shown, "in use".to_owned());
            return;
        }
        if self.gone.contains(&shown) {
            return;
        }
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.gone.insert(shown);
                return;
            }
            Err(_) => return,
        };
        if entry.is_some_and(|old| {
            !meta.is_file()
                || old.file != ledger::file_id(&meta).0
                || old.at != mtime(&meta)
                || old.bytes != meta.len()
        }) {
            self.why.insert(shown, "changed during cleanup".to_owned());
            return;
        }
        // Already counted with the folder it's in.
        if self.limits.dry
            && path
                .ancestors()
                .any(|dir| self.gone_dirs.contains(&text(dir)))
        {
            return;
        }
        let bytes = if self.limits.dry {
            released_bytes(path, &meta, &mut self.links, &mut self.twins)
        } else {
            released_bytes(path, &meta, &mut HashMap::new(), &mut self.twins)
        };
        let kind = entry.map_or("other", |entry| entry.kind.name()).to_owned();
        let removed = if self.limits.dry {
            Ok(())
        } else if meta.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        };
        if let Err(error) = removed {
            crate::diag::warn!("cache", "couldn't remove {shown}: {error}");
            self.why
                .insert(shown, format!("couldn't be removed: {error}"));
            return;
        }
        if meta.is_dir() {
            self.gone_dirs.insert(shown.clone());
        }
        self.gone.insert(shown.clone());
        self.report.files += 1;
        self.report.bytes += bytes;
        if bytes > 0 {
            *self.report.kinds.entry(kind).or_default() += bytes;
        }
        if self.report.removed.len() < 50 {
            self.report.removed.push(shown);
        }
    }

    fn free(&self) -> u64 {
        match self.ctx.free {
            Some(free) => free + self.report.bytes,
            None if self.limits.dry => free_bytes(&self.ctx.cache) + self.report.bytes,
            None => free_bytes(&self.ctx.cache),
        }
    }

    fn short(&self) -> bool {
        self.ctx
            .free
            .map(|free| free + self.report.bytes)
            .or_else(|| {
                let counted = if self.limits.dry {
                    self.report.bytes
                } else {
                    0
                };
                measured_free(&self.ctx.cache).map(|free| free + counted)
            })
            .is_some_and(|free| free < self.limits.free_bytes)
    }

    /// Half-written and abandoned files, old chunks and review copies, wherever they are.
    fn leftovers(&mut self, entries: &[Entry], names: &[String], used: Option<&Used>, now: u64) {
        let cache = self.ctx.cache.clone();
        // The engine normally drops these links itself. A crash can leave the whole directory.
        for name in names {
            if name
                .strip_prefix(crate::exports::GRAPHICS_PREFIX)
                .and_then(|rest| rest.split_once('-'))
                .and_then(|(pid, _)| pid.parse().ok())
                .is_some_and(writer_gone)
            {
                self.remove(&cache.join(name));
            }
        }
        // Smooth playback's partial renders whose writer is gone.
        let playback = cache.join("playback");
        for name in names_in(&playback) {
            let Some((id, pid, rest)) = playback_partial(&name) else {
                continue;
            };
            let sanitized: String = rest
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            if sanitized != id {
                continue;
            }
            let path = playback.join(&name);
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_file()
                && now.saturating_sub(mtime(&meta).max(atime(&meta))) >= DAY
                && writer_gone(pid)
            {
                self.remove(&path);
            }
        }
        // Reuse the ledger's cloud walk. Stat only old scratch candidates
        // again so a file a writer has touched since the count stays put.
        let cloud = cache.join("cloud");
        let tmp = cloud.join("tmp");
        let blocks = cloud.join("blocks");
        for entry in entries
            .iter()
            .filter(|entry| now.saturating_sub(entry.at) >= DAY)
        {
            let path = Path::new(&entry.path);
            if !path.starts_with(&cloud) || path.starts_with(&blocks) {
                continue;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let writer = (path.parent() == Some(tmp.as_path()))
                .then(|| tmp_cell(name))
                .flatten();
            if writer.is_none() && !is_partial(name) {
                continue;
            }
            let old = std::fs::symlink_metadata(path).is_ok_and(|meta| {
                meta.is_file()
                    && now.saturating_sub(mtime(&meta)) >= DAY
                    && writer.is_none_or(|pid| {
                        now.saturating_sub(atime(&meta)) >= DAY && writer_gone(pid)
                    })
            });
            if old {
                self.remove(path);
            }
        }
        // A recently reopened project still benefits from old export and clean
        // chunks. Resolve shared folders against every owner before pruning.
        let opened = opened_times(&self.ctx.home);
        let ctx = self.ctx;
        let working = |id: &str| {
            ctx.render_activity_unknown
                || ctx.busy.contains(id)
                || opened
                    .get(id)
                    .is_some_and(|at| now.saturating_sub(*at) < IN_WORK_MS)
                || used.is_none_or(|u| {
                    u.projects
                        .get(id)
                        .is_some_and(|p| p.unconfirmed || now.saturating_sub(p.saved) < IN_WORK_MS)
                })
        };
        // Chunks an export left, its sound minutes and a share's review pieces.
        let chunks = cache.join("export-chunks");
        for project in names_in(&chunks) {
            if working(ledger::chunk_project(&project)) {
                continue;
            }
            let dir = chunks.join(&project);
            for entry in names_in(&dir)
                .into_iter()
                .filter(|name| name.ends_with(".mp4"))
            {
                let path = dir.join(entry);
                if age_of(&path, now) >= DOWNLOADED {
                    self.remove(&path);
                }
            }
            for sub in ["sound", "review"] {
                for entry in names_in(&dir.join(sub)) {
                    let path = dir.join(sub).join(entry);
                    if age_of(&path, now) >= DOWNLOADED {
                        self.remove(&path);
                    }
                }
            }
        }
        // Never clear a clean in progress or chunks shared with work in progress.
        let cleaning = clean_on_table(&self.ctx.home);
        if let Some(known) =
            used.filter(|u| !cleaning && u.missing == 0 && !ctx.render_activity_unknown)
        {
            let clean_chunks = cache.join("clean-chunks");
            for name in names_in(&clean_chunks) {
                if known
                    .chunk_projects
                    .get(&name)
                    .is_some_and(|owners| owners.iter().any(|id| working(id)))
                {
                    continue;
                }
                let path = clean_chunks.join(name);
                if age_of(&path, now) >= CLEAN_CHUNKS_KEEP_MS {
                    self.remove(&path);
                }
            }
        }
        // Media folders: half-written files, and what's made again cheaply of media no project uses.
        let pending = pending_uploads(&self.ctx.home);
        for name in names.iter().filter(|name| ledger::is_key_folder(name)) {
            let dir = cache.join(name);
            let unused = used.is_some_and(|used| used.missing == 0 && !used.keys.contains(name));
            if let Some(used) = used.filter(|used| !used.keys.contains(name)) {
                if pending.as_ref().is_some_and(|pending| {
                    !pending.iter().any(|path| Path::new(path).starts_with(&dir))
                }) && dir.is_dir()
                    && (!cleaning || !dir.join("clean-chunks").exists())
                    && old_folder(&dir, now.saturating_sub(30 * DAY))
                {
                    let (files, held) = crate::cloud_media::analysis_held(&dir);
                    if held && (used.missing == 0 || files > 0) {
                        let before = self.report.files;
                        self.remove(&dir);
                        self.report.folders += u64::from(before != self.report.files);
                        continue;
                    }
                }
            }
            let mut touched = false;
            for entry in names_in(&dir) {
                let path = dir.join(&entry);
                let age = age_of(&path, now);
                if age < if is_partial(&entry) { DAY } else { RECENT } {
                    continue;
                }
                let old_chunks = entry == "clean-chunks"
                    && age >= CLEAN_CHUNKS_KEEP_MS
                    && !cleaning
                    && used.is_some_and(|u| {
                        u.missing == 0
                            && !ctx.render_activity_unknown
                            && u.key_projects
                                .get(name)
                                .is_none_or(|owners| owners.iter().all(|id| !working(id)))
                    });
                if is_partial(&entry)
                    || (unused && is_rebuilt(&entry) && (entry != "clean-chunks" || !cleaning))
                    || old_chunks
                {
                    self.remove(&path);
                    touched = true;
                }
            }
            if touched {
                self.report.folders += 1;
            }
        }
        // An edit made ahead that nobody shared or exported (exports/ahead.rs).
        let ahead = cache.join("ahead");
        for name in names_in(&ahead) {
            let path = ahead.join(&name);
            if !working(name.split('.').next().unwrap_or(&name)) && age_of(&path, now) >= DOWNLOADED
            {
                self.remove(&path);
            }
        }
        // A review copy a share that failed left.
        let reviews = cache.join("reviews");
        for project in names_in(&reviews) {
            if working(&project) {
                continue;
            }
            for entry in names_in(&reviews.join(&project))
                .into_iter()
                .filter(|name| name.ends_with(".mp4"))
            {
                let path = reviews.join(&project).join(entry);
                if age_of(&path, now) >= DOWNLOADED {
                    self.remove(&path);
                }
            }
        }
    }

    /// By project state: done projects' copies at each pass, then for room nobody's and idle projects' copies.
    fn by_state(&mut self, entries: &mut [Entry], used: &Used, now: u64) {
        let downloads = downloads(self.ctx, entries, used);
        attribute(entries, self.ctx, used, &downloads);
        if !self.limits.dry {
            self.ledger.set_owners(entries);
        }
        let standing = standings(
            self.ctx,
            used,
            &self.limits.evict,
            now,
            self.limits.let_go_ms,
        );
        let pending = pending_uploads(&self.ctx.home);
        let exporting = !self.ctx.busy.is_empty();
        let cleaning = clean_on_table(&self.ctx.home);
        let cloud_root = self.ctx.cache.join("cloud");
        let previews = self.ctx.cache.join("clean-preview");
        let scripts = format!("{}/", text(&ledger::scripts_of(&self.ctx.home)));
        let mut groups: Vec<Group> = Vec::new();
        let mut group_index = HashMap::new();
        for entry in entries.iter() {
            if !is_copy(entry)
                || (!self.limits.evict.is_empty()
                    && !entry.owners.iter().any(|id| self.limits.evict.contains(id)))
            {
                continue;
            }
            // A render can outlive its saved project file, and an incomplete
            // snapshot needs to protect owner names absent from standings too.
            if (self.ctx.render_activity_unknown && !entry.owners.is_empty())
                || entry.owners.iter().any(|id| self.ctx.busy.contains(id))
            {
                self.why.insert(entry.path.clone(), "in use".to_owned());
                continue;
            }
            let let_go_all = !entry.owners.is_empty()
                && entry.owners.iter().all(|id| {
                    self.limits.evict.contains(id)
                        || standing.get(id).is_none_or(|one| one.state == State::Done)
                });
            let stays = |why: &mut HashMap<String, String>, reason: &str| {
                if let_go_all {
                    why.insert(entry.path.clone(), reason.to_owned());
                }
            };
            if entry.path.starts_with(&scripts) {
                stays(
                    &mut self.why,
                    "Script mode's copy of a recording: goes for room once R2 holds it",
                );
                continue;
            }
            let name = entry.path.rsplit('/').next().unwrap_or("");
            if is_partial(name) || (name == "meta.json" && entry.path.contains("/cloud/blocks/")) {
                continue;
            }
            let let_go = !entry.owners.is_empty()
                && entry.owners.iter().all(|id| self.limits.evict.contains(id));
            let fresh_for = if exporting && entry.owners.is_empty() {
                RECENT
            } else {
                COPY_RECENT
            };
            if now.saturating_sub(entry.at) < fresh_for
                && !let_go
                && !(self.limits.unused && !self.limits.by_hand && entry.owners.is_empty())
            {
                stays(&mut self.why, "written in the last hours (it may be uploading or playing): goes at a later pass");
                continue;
            }
            let preview = entry.kind == ledger::Kind::Derived
                && Path::new(&entry.path).starts_with(&previews);
            if preview && used.paths.contains(&entry.path) {
                stays(&mut self.why, "a project uses this file directly");
                continue;
            }
            if cleaning && (entry.kind == ledger::Kind::Clean || preview) {
                stays(
                    &mut self.why,
                    "a clean is running or waiting to carry on here",
                );
                continue;
            }
            if pending.as_ref().is_none_or(|pending| {
                pending.contains(&entry.path)
                    || (!pending.is_empty()
                        && Path::new(&entry.path)
                            .strip_prefix(&cloud_root)
                            .ok()
                            .and_then(Path::to_str)
                            .is_some_and(|key| pending.contains(&format!("edit/{key}"))))
            }) {
                stays(
                    &mut self.why,
                    if pending.is_none() {
                        "the upload table (jobs.json) won't read, so any file may be the only copy"
                    } else {
                        "its upload hasn't landed in R2 yet"
                    },
                );
                continue;
            }
            if entry.kind == ledger::Kind::Original {
                stays(&mut self.why, ORIGINALS_KEPT);
            }
            let owners = entry
                .owners
                .iter()
                .map(|id| (id.as_str(), standing.get(id)));
            let state = owners
                .clone()
                .map(|(_, owner)| owner.map_or(State::Done, |one| one.state))
                .min();
            // Name the owner keeping the file. Even an explicit request
            // must wait for the edit's own unconfirmed upload.
            if matches!(state, Some(State::Idle | State::Work))
                && owners.clone().any(|(id, one)| {
                    self.limits.evict.contains(id) || one.is_some_and(|o| o.state == State::Done)
                })
            {
                if let Some((id, one)) = owners
                    .clone()
                    .find_map(|(id, one)| one.filter(|o| Some(o.state) == state).map(|o| (id, o)))
                {
                    let why = if self.limits.evict.contains(id) {
                        why_of(one, used.projects.get(id), now)
                    } else {
                        let state = if one.state == State::Work {
                            "in work"
                        } else {
                            "idle"
                        };
                        format!("another project not let go uses it too ({id}, {state})")
                    };
                    self.why.insert(entry.path.clone(), why);
                }
            }
            let (id, last) = owners
                .map(|(id, one)| (id, one.map_or(0, |o| o.last)))
                .max_by_key(|&(_, last)| last)
                .unwrap_or_default();
            let index = *group_index.entry((id, state)).or_insert_with(|| {
                let index = groups.len();
                groups.push(Group {
                    state,
                    last,
                    files: Vec::new(),
                });
                index
            });
            if let Some(group) = groups.get_mut(index) {
                group.files.push(entry);
            }
        }
        // Only files past the write grace period, absent from every project
        // and through the upload guards above can enter this group.
        let mut superseded = HashMap::new();
        if !cleaning && !exporting && !self.ctx.render_activity_unknown && used.missing == 0 {
            for entry in groups
                .iter()
                .filter(|g| g.state.is_none())
                .flat_map(|g| &g.files)
            {
                if entry.kind == ledger::Kind::Original {
                    if let Some(token) = clean_token(&cloud_root, &entry.path) {
                        superseded.insert(entry.path.as_str(), token);
                    }
                }
            }
        }
        let original_candidates = OriginalCandidates {
            groups: &groups,
            standing: &standing,
            used,
            downloads: &downloads,
            superseded: &superseded,
            now,
        };
        self.originals(&original_candidates, false, Some(State::Done));
        // Keep the working copy too if the master was pinned, the project
        // changed, the cloud check failed, or removal itself failed.
        let retired: HashSet<_> = superseded
            .iter()
            .filter(|(path, _)| self.gone.contains(**path))
            .map(|(_, token)| token.as_str())
            .collect();
        // Don't let old intermediates fill the disk while waiting for the
        // free-space alarm. Shared files have the most active owner's state.
        for group in &groups {
            for &entry in &group.files {
                if entry.kind == ledger::Kind::Original {
                    continue;
                }
                let expired = match group.state {
                    Some(State::Done) => true,
                    Some(State::Idle) => {
                        self.limits.evict.is_empty()
                            && now.saturating_sub(entry.at) >= DOWNLOADED
                            && intermediate(entry, &self.ctx.cache, used, false)
                    }
                    None => {
                        self.limits.unused
                            || (entry.kind == ledger::Kind::Proxy
                                && !retired.is_empty()
                                && Path::new(&entry.path)
                                    .strip_prefix(&cloud_root)
                                    .ok()
                                    .and_then(Path::to_str)
                                    .and_then(owner_token)
                                    .is_some_and(|token| retired.contains(token.as_str())))
                            || (Path::new(&entry.path).starts_with(&cloud_root)
                                && now.saturating_sub(entry.at) >= LET_GO_MS)
                    }
                    Some(State::Work) => false,
                };
                if expired {
                    self.remove_copy(entry);
                }
            }
        }
        if !self.limits.evict.is_empty() || !self.short() {
            return;
        }
        // A saved edit can be "in work" for five days without anyone using
        // it here. Shed old blocks and chunks, oldest first, before paying
        // for another download of a full proxy or original. The recent-write,
        // pending-upload, running-clean and busy-project guards above apply.
        let mut spare: Vec<_> = groups
            .iter()
            .filter(|group| group.state == Some(State::Work) && !self.limits.by_hand)
            .flat_map(|group| group.files.iter().copied())
            .filter(|entry| {
                entry.owners.iter().all(|id| {
                    standing.get(id).is_some_and(|one| !one.active)
                        && used.projects.get(id).is_some_and(|p| !p.unconfirmed)
                }) && intermediate(entry, &self.ctx.cache, used, true)
            })
            .collect();
        spare.sort_by_key(|entry| entry.at);
        for entry in spare {
            if !self.short() {
                return;
            }
            self.remove_copy(entry);
        }
        // For room: nobody's copies, then idle projects', oldest first.
        let mut order: Vec<&Group> = groups
            .iter()
            .filter(|group| matches!(group.state, None | Some(State::Idle)))
            .collect();
        order.sort_by_key(|group| (group.state.is_some(), group.last));
        let mut script_pending = true;
        for group in order {
            if group.state.is_some() && script_pending {
                self.originals(&original_candidates, true, None);
                self.script_copies(entries, Some(used), now);
                script_pending = false;
            }
            // Spare working files used on any timeline until the unused
            // copies are gone. Hold exact stretches and sound until last.
            let priority = |entry: &Entry| {
                let key = Path::new(&entry.path)
                    .strip_prefix(&cloud_root)
                    .ok()
                    .and_then(Path::to_str);
                match key {
                    Some(key) if key.starts_with("proxies/v720/") => {
                        if used.working_in_use.contains(&format!("edit/{key}")) {
                            Some(2)
                        } else {
                            Some(1)
                        }
                    }
                    Some(key) if key.starts_with("sound/") || key.starts_with("excerpts/") => {
                        Some(3)
                    }
                    _ => ledger::tier_of(entry.kind),
                }
            };
            for tier in [0u8, 1, 2, 3] {
                for entry in group.files.iter().copied().filter(|entry| {
                    entry.kind != ledger::Kind::Original && priority(entry) == Some(tier)
                }) {
                    if !self.short() {
                        return;
                    }
                    self.remove_copy(entry);
                }
            }
        }
        if script_pending {
            self.originals(&original_candidates, true, None);
            self.script_copies(entries, Some(used), now);
        }
        self.originals(&original_candidates, true, Some(State::Idle));
        if !self.limits.by_hand {
            self.originals(&original_candidates, true, Some(State::Work));
        }
    }
}

/// A playback partial's project and writer, accepting both legacy names and
/// names with an attempt serial after the PID.
fn playback_partial(name: &str) -> Option<(&str, u64, &str)> {
    let base = name.strip_suffix(".sound.m4a").unwrap_or(name);
    let base = base.strip_suffix(".playback.partial.mp4")?;
    let (id, after) = base.split_once(".mp4.")?;
    if !ledger::is_id(id) {
        return None;
    }
    let (owner, rest) = after.split_once('-')?;
    let pid = if let Some((pid, serial)) = owner.split_once('.') {
        serial.parse::<u64>().ok()?;
        pid
    } else {
        owner
    };
    if pid.is_empty() || !pid.bytes().all(|byte| byte.is_ascii_digit()) || rest.is_empty() {
        return None;
    }
    Some((id, pid.parse().ok()?, rest))
}

/// `cell-<pid>-<8 hex>.mp4|mov` under `cloud/tmp`: its writer.
fn tmp_cell(name: &str) -> Option<u64> {
    let rest = name.strip_prefix("cell-")?;
    let base = rest
        .strip_suffix(".mp4")
        .or_else(|| rest.strip_suffix(".mov"))?;
    let (pid, hex) = base.split_once('-')?;
    (hex.len() == 8
        && hex
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        && !pid.is_empty()
        && pid.bytes().all(|byte| byte.is_ascii_digit()))
    .then(|| pid.parse().ok())
    .flatten()
}

#[derive(Default)]
struct Sweep {
    report: Report,
    entries: Vec<Entry>,
    why: HashMap<String, String>,
    used: Option<Used>,
}

/// The cleaner: the ledger, and one pass at a time.
#[derive(Default)]
pub struct Cleaner {
    room_asked: parking_lot::Mutex<Option<u64>>,
    worked: parking_lot::Mutex<HashMap<String, u64>>,
    pub ledger: Ledger,
    pub(crate) owner: std::sync::OnceLock<std::sync::Weak<crate::App>>,
    lane: parking_lot::Mutex<()>,
}

impl Cleaner {
    pub(crate) async fn done_on_home(app: &crate::App) -> HashSet<String> {
        if !app.cloud.enabled() {
            return HashSet::new();
        }
        // Use the team's Done list if it answers within a second. Cache
        // cleanup can still use local activity and archives if it does not.
        let Ok(Ok(rows)) =
            tokio::time::timeout(DONE_WAIT, app.cloud.query("edit:listLater", &json!({}))).await
        else {
            return HashSet::new();
        };
        done_edits(&rows, now_ms())
    }

    /// Editor heartbeats and tool calls give this project priority in the
    /// render queue, even during a gap between two calls.
    pub(crate) fn worked_on(&self, id: &str, now: u64) {
        if !id.is_empty() {
            self.worked.lock().insert(id.to_owned(), now);
        }
    }

    pub(crate) fn recent(&self, now: u64) -> Vec<String> {
        let mut worked = self.worked.lock();
        worked.retain(|_, at| now.saturating_sub(*at) < 120_000);
        worked.keys().cloned().collect()
    }

    fn entries(&self, ctx: &Context) -> Vec<Entry> {
        self.ledger
            .use_roots(ledger::roots_of(&ctx.home, &ctx.cache));
        self.ledger.rebuild()
    }

    /// Counts what's here (blocking): the log's line.
    pub fn count(&self, ctx: &Context) -> String {
        let _lane = self.lane.lock();
        self.entries(ctx);
        twins::remembered(&self.ledger, &ctx.cache);
        self.ledger.summary()
    }

    /// One pass (blocking).
    pub fn pass(
        &self,
        ctx: &Context,
        limits: &Limits,
        now: u64,
    ) -> (Report, Vec<Entry>, HashMap<String, String>) {
        let Some(_lane) = self.lane.try_lock_for(CLEAN_TURN_WAIT) else {
            return (Report::default(), Vec::new(), HashMap::new());
        };
        let sweep = self.pass_unlocked(ctx, limits, now);
        (sweep.report, sweep.entries, sweep.why)
    }

    fn pass_unlocked(&self, ctx: &Context, limits: &Limits, now: u64) -> Sweep {
        let home = text(&ctx.home);
        if home.trim().is_empty() || home == "/" {
            return Sweep::default();
        }
        let app = self.owner.get().and_then(std::sync::Weak::upgrade);
        let started = std::time::Instant::now();
        let mut entries = if limits.dry {
            let mut entries = ledger::walk(&ledger::roots_of(&ctx.home, &ctx.cache));
            self.ledger.twins().place(&mut entries);
            entries
        } else {
            self.entries(ctx)
        };
        let indexed = started.elapsed();
        if let Some(app) = &app {
            app.cloud.original_checks.prune(now);
        }
        let mut pass = Pass {
            ctx,
            app: app.as_deref(),
            checks_left: if limits.by_hand {
                confirm::BY_HAND_MOST
            } else {
                confirm::MOST
            },
            confirm_elapsed: Duration::ZERO,
            scripts_using: std::cell::OnceCell::new(),
            ledger: &self.ledger,
            limits,
            report: Report::default(),
            gone: HashSet::new(),
            gone_dirs: HashSet::new(),
            links: HashMap::new(),
            twins: self.ledger.twins(),
            why: HashMap::new(),
        };
        let pending = pending_uploads(&ctx.home);
        let used = used(&ctx.home, &ctx.cache, pending.as_ref());
        let surveyed = started.elapsed();
        // Asking for one edit must not run unrelated housekeeping.
        let all = limits.evict.is_empty();
        if all {
            pass.leftovers(&entries, &names_in(&ctx.cache), used.as_ref(), now);
        }
        #[cfg(unix)]
        if all && !limits.dry {
            let freed = crate::research::prune_pool(&ctx.home, now);
            if freed > 0 {
                pass.report.files += 1;
                pass.report.bytes += freed;
                *pass.report.kinds.entry("research".to_owned()).or_default() += freed;
                if pass.report.removed.len() < 50 {
                    pass.report
                        .removed
                        .push(text(&ctx.home.join("research/.images")));
                }
            }
        }
        let swept = started.elapsed();
        if let Some(used) = used.as_ref() {
            pass.by_state(&mut entries, used, now);
            if let Some(app) = app
                .as_ref()
                .filter(|_| !ctx.render_activity_unknown && !limits.dry)
            {
                for (id, _) in used.projects.iter().filter(|(id, project)| {
                    project.earlier_video
                        && (all || limits.evict.contains(*id))
                        && !ctx.busy.contains(*id)
                        && !crate::languages::translating(id)
                }) {
                    for file in earlier::retire(app, id, None, |media, file| {
                        crate::languages::translating(id)
                            || earlier_protected(used, pending.as_ref(), id, media, file)
                    }) {
                        pass.remove(&file);
                    }
                }
            }
        }
        let Pass {
            report,
            why,
            gone,
            gone_dirs,
            confirm_elapsed,
            ..
        } = pass;
        let snapshot = Sweep {
            report,
            entries,
            why,
            used,
        };
        if limits.dry {
            return snapshot;
        }
        self.ledger.forget_many(
            gone.iter().map(String::as_str),
            gone_dirs.iter().map(String::as_str),
        );
        if let Some(app) = self.owner.get().and_then(std::sync::Weak::upgrade) {
            for path in gone {
                app.media.evicted(&path);
            }
        }
        if started.elapsed() >= Duration::from_secs(1) {
            crate::diag::info!(
                "cache",
            "counted in {} ms, read projects in {} ms, swept leftovers in {} ms, evicted and updated the ledger in {} ms ({} ms asking R2)",
            indexed.as_millis(),
            (surveyed - indexed).as_millis(),
            (swept - surveyed).as_millis(),
            (started.elapsed() - swept).as_millis(),
            confirm_elapsed.as_millis(),
        );
        }
        snapshot
    }

    /// The hourly pass, with its line for the log (blocking).
    pub fn clean(&self, ctx: &Context) -> String {
        let started = std::time::Instant::now();
        let target = retention_target(&ctx.cache);
        let (report, _, _) = self.pass(
            ctx,
            &Limits {
                free_bytes: target,
                ..Limits::default()
            },
            now_ms(),
        );
        let freed = if report.files > 0 {
            format!(
                "; freed {:.2} GB in {} files (no project uses them, half-written, of projects let go, or of projects not in work to keep {} GB free)",
                report.bytes as f64 / 1e9,
                report.files,
                target / 1_000_000_000
            )
        } else {
            String::new()
        };
        format!(
            "this computer holds {} of Edit's{freed}; the pass took {} ms",
            self.ledger.summary(),
            started.elapsed().as_millis()
        )
    }

    /// The cache by area and by project, each with its state and why its copies are here (blocking).
    pub fn view(&self, ctx: &Context, now: u64) -> Value {
        let _lane = self.lane.lock();
        self.view_unlocked(ctx, now)
    }

    fn view_unlocked(&self, ctx: &Context, now: u64) -> Value {
        self.ledger
            .use_roots(ledger::roots_of(&ctx.home, &ctx.cache));
        let mut entries = if self.ledger.covers(&ctx.cache) {
            self.ledger.all()
        } else {
            self.ledger.rebuild()
        };
        let used = used(&ctx.home, &ctx.cache, pending_uploads(&ctx.home).as_ref());
        if let Some(used) = used.as_ref() {
            let downloads = downloads(ctx, &mut entries, used);
            attribute(&mut entries, ctx, used, &downloads);
        }
        Self::view_of(ctx, now, &entries, used.as_ref())
    }

    // A dry pass already attributed these files. Give the bot the same
    // snapshot that produced its estimate without walking the disk again.
    fn view_of(ctx: &Context, now: u64, entries: &[Entry], used: Option<&Used>) -> Value {
        let standing = used
            .map(|used| standings(ctx, used, &HashSet::new(), now, None))
            .unwrap_or_default();
        let mut seen = HashSet::new();
        let mut owned_seen = HashSet::new();
        let mut bytes = 0;
        let mut owned: BTreeMap<String, (u64, u64)> = BTreeMap::new();
        for entry in entries {
            if seen.insert(entry.room) {
                bytes += entry.bytes;
            }
            let owners: Vec<&str> = if entry.owners.is_empty() {
                vec![""]
            } else {
                entry.owners.iter().map(String::as_str).collect()
            };
            for owner in owners {
                if !owned_seen.insert((owner.to_owned(), entry.room)) {
                    continue;
                }
                let one = owned.entry(owner.to_owned()).or_default();
                one.0 += entry.bytes;
                if is_copy(entry) {
                    one.1 += entry.bytes;
                }
            }
        }
        let areas: Vec<Value> = ledger::by_area(entries, &ctx.cache, &ctx.home)
            .into_iter()
            .map(|(area, bytes)| json!({ "area": area, "bytes": bytes }))
            .collect();
        let mut projects: Vec<(u64, Value)> = owned
            .into_iter()
            .map(|(id, (held, copies))| {
                let at = standing.get(&id);
                let state = match (id.is_empty(), at) {
                    (true, _) => "nobody's",
                    (false, Some(one)) => match one.state {
                        State::Work => "work",
                        State::Idle => "idle",
                        State::Done => "done",
                    },
                    (false, None) => "done",
                };
                let why = if id.is_empty() {
                    if copies == 0 {
                        "no project here uses these, but none are copies Edit takes (its own state, or files brought in): kept".to_owned()
                    } else {
                        format!(
                            "no project here uses it: confirmed cleaned copies can go after six hours, other cloud copies after nine days, sooner for room or with edit cache clean{}",
                            if copies < held {
                                " (the rest isn't Edit's to take: its own state, or files brought in)"
                            } else {
                                ""
                            }
                        )
                    }
                } else {
                    match at {
                        None => "a project no longer here: goes at the next pass".to_owned(),
                        Some(one) => why_of(one, used.and_then(|used| used.projects.get(&id)), now),
                    }
                };
                (
                    held,
                    json!({
                        "id": id,
                        "name": if id.is_empty() { None } else { ctx.names.get(&id).cloned() },
                        "bytes": held,
                        "copies": copies,
                        "state": state,
                        "last": at.map_or(0, |one| one.last),
                        "opened": at.map_or(0, |one| one.opened),
                        "why": why,
                    }),
                )
            })
            .collect();
        projects.sort_by_key(|one| std::cmp::Reverse(one.0));
        json!({
            "dir": text(&ctx.cache),
            "free": ctx.free.unwrap_or_else(|| free_bytes(&ctx.cache)),
            "keepFree": retention_target(&ctx.cache),
            "bytes": bytes,
            "areas": areas,
            "projects": projects.into_iter().map(|(_, one)| one).collect::<Vec<_>>(),
        })
    }

    /// The CLI asks for the cache as it stands after cleanup. A remote
    /// request for one edit only needs what changed and what stayed.
    pub fn clean_now(&self, ctx: &Context, ask: &CleanAsk, now: u64) -> Value {
        self.run_request(ctx, ask, now, true)
    }

    pub(crate) fn evict(&self, ctx: &Context, id: &str, now: u64) -> Value {
        let ask = CleanAsk {
            project: Some(id.to_owned()),
            ..CleanAsk::default()
        };
        self.run_request(ctx, &ask, now, false)
    }

    fn run_request(&self, ctx: &Context, ask: &CleanAsk, now: u64, view: bool) -> Value {
        let target = retention_target(&ctx.cache);
        let lane = self.lane.try_lock_for(CLEAN_TURN_WAIT);
        let id = ask.project.as_deref();
        let free = || ctx.free.unwrap_or_else(|| free_bytes(&ctx.cache));
        let mut result = Release::default();
        if lane.is_none() {
            result.kept =
                Some("another cache pass is already running; try again when it finishes".into());
        } else if id.is_some_and(|id| {
            ctx.render_activity_unknown
                || ctx.busy.contains(id)
                || now.saturating_sub(opened_times(&ctx.home).get(id).copied().unwrap_or(0))
                    < OPEN_NOW
        }) {
            result.kept = Some("it's open here or has work running; close it, or let the work finish, then try again".into());
        } else if id.is_some() || ask.need_bytes.is_none_or(|need| free() < need) {
            let limits = match &ask.project {
                Some(project) => Limits {
                    free_bytes: target,
                    evict: HashSet::from([project.clone()]),
                    ..Limits::default()
                },
                None => Limits {
                    free_bytes: ask.need_bytes.unwrap_or(target),
                    let_go_ms: ask.older_than_ms,
                    unused: true,
                    ..Limits::default()
                },
            };
            result = self
                .pass_unlocked(ctx, &limits, now)
                .release(&self.ledger, id);
        }
        let Release {
            files,
            bytes,
            kept,
            held,
        } = result;
        crate::diag::info!(
            "cache",
            "cleaned by hand{}{}: {:.2} GB in {files} files",
            id.map(|id| format!(" ({id})")).unwrap_or_default(),
            ask.older_than_ms
                .map(|ms| format!(" (not opened in {} h)", (ms as f64 / 3_600_000.0).round()))
                .unwrap_or_default(),
            bytes as f64 / 1e9
        );
        if !view {
            return json!({ "files": files, "freed": bytes, "kept": kept, "held": held });
        }
        let view = if lane.is_some() {
            self.view_unlocked(ctx, now)
        } else {
            json!({"dir": text(&ctx.cache), "free": free(), "keepFree":target})
        };
        json!({"files": files, "bytes": bytes, "kept": kept, "held": held, "view": view})
    }
}

#[derive(Default)]
struct Release {
    files: u64,
    bytes: u64,
    kept: Option<String>,
    held: Vec<HeldFiles>,
}

impl Sweep {
    /// Count only the requested project's copies against the live ledger.
    /// A file shared by several paths frees its bytes just once.
    fn release(&self, ledger: &Ledger, id: Option<&str>) -> Release {
        let mut result = Release::default();
        let mut seen = HashSet::new();
        let mut held = BTreeMap::new();
        for entry in &self.entries {
            if !is_copy(entry) || entry.owners.is_empty() {
                continue;
            }
            if let Some(id) = id {
                if !entry.owners.iter().any(|owner| owner == id) {
                    continue;
                }
            } else if !self.why.contains_key(&entry.path) {
                continue;
            }
            if !ledger.contains(&entry.path) {
                if id.is_some() {
                    result.files += 1;
                    if seen.insert(entry.room) {
                        result.bytes += entry.bytes;
                    }
                }
                continue;
            }
            let reason = self.why.get(&entry.path).map_or(NOT_SAID, String::as_str);
            let one = held.entry(reason).or_insert_with(|| HeldFiles {
                why: reason.to_owned(),
                files: 0,
                bytes: 0,
                examples: Vec::new(),
            });
            one.files += 1;
            one.bytes += entry.bytes;
            if one.examples.len() < 2 {
                one.examples.push(entry.path.clone());
            }
        }
        result.held = held.into_values().collect();
        result
            .held
            .sort_by_key(|one| std::cmp::Reverse((one.bytes, one.files)));
        if id.is_none() {
            result.files = self.report.files;
            result.bytes = self.report.bytes;
        } else {
            result.bytes = result.bytes.min(self.report.bytes);
            let left: u64 = result.held.iter().map(|one| one.files).sum();
            if self.used.is_none() {
                result.kept =
                    Some("Edit could not read every project, so its copies were kept.".into());
            } else if left > 0 {
                result.kept = Some(format!(
                    "{left} of its files stay: {}",
                    held_line(&result.held)
                ));
            } else if result.files == 0 {
                result.kept = Some("No cached copies were found for this edit here.".into());
            }
        }
        result
    }
}

/// `held` in a line.
pub fn held_line(held: &[HeldFiles]) -> String {
    held.iter()
        .map(|one| format!("{} {}", one.files, one.why))
        .join_text("; ")
}

/// What keeps a project's copies here, or when they go.
fn why_of(standing: &Standing, project: Option<&UsedProject>, now: u64) -> String {
    if standing.active {
        return "open here now, or work running for it: kept".to_owned();
    }
    match standing.state {
        State::Done => "settled after 9 days or archived. Cached copies go on the next pass once R2 holds the originals".to_owned(),
        State::Idle => "idle for 5 days, so old previews and temporary files go first. Low disk space can also release working copies and verified cloud recordings".to_owned(),
        State::Work if project.is_some_and(|project| project.unconfirmed) => {
            "some of its footage isn't in the cloud yet: kept until it is".to_owned()
        }
        State::Work if now.saturating_sub(standing.opened) < IN_WORK_MS => {
            "opened here in the last 5 days: kept until the disk is all but full (what its exports left goes when room is short)".to_owned()
        }
        State::Work => "saved here in the last 5 days (an agent's turn or the farm's), not opened: goes when room is short, after idle projects (its originals once R2 has them)".to_owned(),
    }
}

/// What `edit cache clean` asks.
#[derive(Clone, Debug, Default)]
pub struct CleanAsk {
    pub project: Option<String>,
    pub older_than_ms: Option<u64>,
    pub need_bytes: Option<u64>,
}

#[cfg(test)]
mod tests {
    fn fake_cache() -> (tempfile::TempDir, Context) {
        let home = tempfile::tempdir().unwrap();
        let ctx = Context {
            home: home.path().to_owned(),
            cache: home.path().join("cache"),
            free: Some(0),
            ..Context::default()
        };
        (home, ctx)
    }

    fn fake_file(root: &Path, name: &str) -> PathBuf {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"bytes").unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(8 * 86_400);
        let file = std::fs::File::open(&path).unwrap();
        file.set_times(
            std::fs::FileTimes::new()
                .set_modified(old)
                .set_accessed(old),
        )
        .unwrap();
        path
    }

    fn age(path: &Path, days: u64) {
        std::fs::File::open(path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_millis(days * DAY))
            .unwrap();
    }

    #[test]
    fn idle_cache_shrinks_before_the_disk_is_full_and_keeps_timeline_sources() {
        let (_home, ctx) = fake_cache();
        let project = fake_file(&ctx.home, "projects/edit1.json");
        let original = fake_file(&ctx.cache, "cloud/originals/youtube/clip/movie.mp4");
        let proxy = fake_file(&ctx.cache, "cloud/pieces/v3/youtube/clip/proxy.mp4");
        let direct = fake_file(&ctx.cache, "cloud/excerpts/youtube/clip/used.mp4");
        let key = edit_engine::media::media_key(&original);
        let transcript = fake_file(&ctx.cache, &format!("{key}/transcript.json"));
        let preview = fake_file(&ctx.cache, &format!("{key}/preview.mp4"));
        let piece = fake_file(&ctx.cache, "cloud/pieces/v3/youtube/clip/joined/01.mp4");
        let excerpt = fake_file(&ctx.cache, "cloud/excerpts/youtube/clip/old.mp4");
        let recent = fake_file(&ctx.cache, "cloud/excerpts/youtube/clip/new.mp4");
        age(&recent, 1);
        let pinned = fake_file(&ctx.cache, "cloud/sound/youtube/clip/pinned.m4a");
        let _pin = crate::file_pins::pin([&pinned]);
        let uploading = fake_file(&ctx.cache, "cloud/sound/youtube/clip/upload.m4a");
        std::fs::write(ctx.home.join("jobs.json"), json!([{
            "kind":"upload", "state":"waiting", "args":{"proxy":"edit/sound/youtube/clip/upload.m4a"}
        }]).to_string()).unwrap();
        let media = json!({"media":[
            {"id":"video","path":original,"cloud":{"original":"edit/originals/youtube/clip/movie.mp4",
                "proxy":"edit/pieces/v3/youtube/clip/proxy.mp4"}},
            {"id":"direct","path":direct,"cloud":{"original":"edit/originals/youtube/clip/movie.mp4"}}
        ]});
        std::fs::write(&project, media.to_string()).unwrap();
        age(&project, 6);
        let cleaner = Cleaner::default();
        let (report, _, _) = cleaner.pass(&ctx, &Limits::default(), now_ms());
        assert_eq!(report.bytes, 15);
        for file in [preview, piece, excerpt] {
            assert!(!file.exists(), "left {}", file.display());
        }
        for file in [
            original, proxy, direct, recent, pinned, uploading, transcript,
        ] {
            assert!(file.exists(), "lost {}", file.display());
        }
        assert_eq!(cleaner.pass(&ctx, &Limits::default(), now_ms()).0.files, 0);
    }

    #[test]
    fn a_short_disk_can_use_closed_edits_old_blocks_and_chunks_but_stops_at_the_goal() {
        let (_home, mut ctx) = fake_cache();
        let project = fake_file(&ctx.home, "projects/current.json");
        let body = json!({"media":[{"id":"video","cloud":{
            "original":"edit/originals/youtube/clip/movie.mp4","proxy":"edit/proxies/youtube/clip/movie.mp4"
        }}]});
        std::fs::write(&project, body.to_string()).unwrap();
        let block = fake_file(&ctx.cache, "cloud/blocks/abcdef/4");
        let meta = fake_file(&ctx.cache, "cloud/blocks/abcdef/meta.json");
        std::fs::write(&meta, r#"{"key":"edit/proxies/youtube/clip/movie.mp4"}"#).unwrap();
        let proxy = fake_file(&ctx.cache, "cloud/proxies/youtube/clip/movie.mp4");
        let chunk = fake_file(&ctx.cache, "export-chunks/current/old.mp4");
        age(&chunk, 1);
        let new = fake_file(&ctx.cache, "export-chunks/current/new.mp4");
        age(&new, 0);
        let manifest = fake_file(&ctx.cache, "export-chunks/current/manifest-v2.json");
        let cleaner = Cleaner::default();
        let limits = Limits {
            free_bytes: 5,
            ..Limits::default()
        };
        assert_eq!(cleaner.pass(&ctx, &Limits::default(), now_ms()).0.files, 0);
        ctx.busy.insert("current".to_owned());
        assert_eq!(cleaner.pass(&ctx, &limits, now_ms()).0.files, 0);
        ctx.busy.clear();
        let opened = ctx.home.join("opened.json");
        std::fs::write(&opened, json!({"current":now_ms()}).to_string()).unwrap();
        assert_eq!(cleaner.pass(&ctx, &limits, now_ms()).0.files, 0);
        std::fs::remove_file(opened).unwrap();
        let (report, _, _) = cleaner.pass(&ctx, &limits, now_ms());
        assert_eq!(report.bytes, 5);
        assert!(!block.exists());
        assert!(chunk.exists());
        assert_eq!(cleaner.pass(&ctx, &limits, now_ms()).0.bytes, 5);
        assert!(!chunk.exists());
        for file in [meta, proxy, new, manifest] {
            assert!(file.exists());
        }
    }

    #[test]
    fn a_shared_piece_stays_for_the_recent_edit_and_an_unfinished_clean_keeps_its_chunks() {
        let (_home, ctx) = fake_cache();
        let body = json!({"media":[{"cloud":{"original":"edit/originals/youtube/clip/x.mp4",
            "source":"youtube:clip"}}]});
        let old = fake_file(&ctx.home, "projects/idle.json");
        std::fs::write(&old, body.to_string()).unwrap();
        age(&old, 6);
        let recent = ctx.home.join("projects/current.json");
        std::fs::write(&recent, body.to_string()).unwrap();
        let file = fake_file(&ctx.cache, "cloud/pieces/v3/youtube/clip/joined/00.mp4");
        let chunk = fake_file(
            &ctx.cache,
            &format!(
                "clean-chunks/{}/chunk-v1-x.mp4",
                ledger::clean_chunks_folder("youtube:clip")
            ),
        );
        age(&chunk, 6);
        let jobs = ctx.home.join("jobs.json");
        std::fs::write(&jobs, r#"[{"kind":"clean","state":"waiting"}]"#).unwrap();
        let cleaner = Cleaner::default();
        assert_eq!(cleaner.pass(&ctx, &Limits::default(), now_ms()).0.files, 0);
        assert!(file.exists());
        age(&recent, 6);
        assert_eq!(cleaner.pass(&ctx, &Limits::default(), now_ms()).0.files, 1);
        assert!(chunk.exists());
        std::fs::write(&jobs, "[]").unwrap();
        assert_eq!(cleaner.pass(&ctx, &Limits::default(), now_ms()).0.files, 1);
        assert!(!chunk.exists());
    }

    #[cfg(unix)]
    #[test]
    fn deleting_a_preview_link_does_not_report_the_bytes_of_a_surviving_original() {
        let (_home, ctx) = fake_cache();
        let source = fake_file(&ctx.home, "media/p1/local.mp4");
        let preview = ctx.cache.join("0123456789abcdef/preview.mp4");
        std::fs::create_dir_all(preview.parent().unwrap()).unwrap();
        std::fs::hard_link(&source, &preview).unwrap();
        let report = Cleaner::default()
            .pass(&ctx, &Limits::default(), now_ms())
            .0;
        assert!(source.exists());
        assert!(!preview.exists());
        assert_eq!(report.bytes, 0);
    }

    #[test]
    fn known_project_media_and_cache_support_are_counted_under_their_own_names() {
        let (_home, ctx) = fake_cache();
        let files = [
            (
                fake_file(&ctx.home, "media/p1/languages/old.mp4"),
                ledger::Kind::LanguageRenders,
            ),
            (
                fake_file(&ctx.home, "media/p1/effects/map/layer.png"),
                ledger::Kind::EffectAssets,
            ),
            (
                fake_file(&ctx.home, "media/p1/voice-over/line.wav"),
                ledger::Kind::ProjectMedia,
            ),
            (
                fake_file(&ctx.home, "media/drive/youtube/clip-id/excerpts/take.mp4"),
                ledger::Kind::Excerpts,
            ),
            (
                fake_file(&ctx.cache, "0123456789abcdef/watch/answers.json"),
                ledger::Kind::Analysis,
            ),
            (
                fake_file(&ctx.cache, "map-tiles/0/1.png"),
                ledger::Kind::CacheSupport,
            ),
            (
                fake_file(&ctx.cache, "effect-frames/frame.png"),
                ledger::Kind::Scratch,
            ),
            (fake_file(&ctx.cache, "unknown/asset"), ledger::Kind::Other),
        ];
        let (report, entries, _) = Cleaner::default().pass(
            &ctx,
            &Limits {
                free_bytes: KEEP_FREE_BYTES,
                unused: true,
                ..Limits::default()
            },
            now_ms(),
        );
        assert_eq!(report.files, 0);
        for (path, kind) in files {
            assert!(path.exists());
            assert!(entries
                .iter()
                .any(|entry| entry.path == text(&path) && entry.kind == kind));
        }
    }

    #[test]
    fn crashed_scratch_goes_and_a_live_writer_or_pin_keeps_its_file() {
        let (_home, ctx) = fake_cache();
        let dead = i32::MAX;
        let live = std::process::id();
        let scratch = fake_file(&ctx.cache, &format!("cloud/tmp/cell-{dead}-0a1b2c3d.mov"));
        let writing = fake_file(&ctx.cache, &format!("cloud/tmp/cell-{live}-0a1b2c3d.mov"));
        let pinned = fake_file(&ctx.cache, &format!("cloud/tmp/cell-{dead}-0a1b2c3e.mov"));
        let _pin = crate::file_pins::pin([&pinned]);
        let cleaner = Cleaner::default();
        let (report, _, _) = cleaner.pass(&ctx, &Limits::default(), now_ms());
        assert_eq!(report.kinds.get("scratch"), Some(&5));
        assert!(!scratch.exists());
        assert!(cleaner.ledger.get(&text(&scratch)).is_none());
        assert!(writing.exists());
        assert!(pinned.exists());
    }

    #[test]
    fn busy_renders_keep_their_chunks_and_the_sweep_continues() {
        let (_home, mut ctx) = fake_cache();
        ctx.busy.insert("p1".to_owned());
        let live = fake_file(&ctx.cache, "export-chunks/p1_part-10-20/0001.mp4");
        let done = fake_file(&ctx.cache, "export-chunks/p2/0001.mp4");
        let cleaner = Cleaner::default();
        let (report, _, _) = cleaner.pass(&ctx, &Limits::default(), now_ms());
        assert_eq!(report.files, 1);
        assert!(live.exists());
        assert!(!done.exists());
    }

    #[test]
    fn freeing_one_edit_never_sweeps_other_edits_or_work_still_uploading() {
        let (_home, ctx) = fake_cache();
        let cleaner = Cleaner::default();
        let source = |id: &str| {
            let path = fake_file(&ctx.cache, &format!("cloud/proxies/legacy/{id}.mp4"));
            let file = fake_file(&ctx.home, &format!("projects/{id}.json"));
            let body = json!({"media":[{"path":path,"cloud":{
                "original":format!("edit/originals/{id}.mp4"),
                "proxy":format!("edit/proxies/legacy/{id}.mp4")
            }}]});
            std::fs::write(&file, body.to_string()).unwrap();
            age(&file, 20);
            path
        };
        let first = source("one");
        let second = source("two");
        let clean = || {
            cleaner.clean_now(
                &ctx,
                &CleanAsk {
                    project: Some("one".into()),
                    ..Default::default()
                },
                now_ms(),
            )
        };
        let jobs = ctx.home.join("jobs.json");
        std::fs::write(&jobs, r#"[{"kind":"upload","state":"running","args":{"originalKey":"edit/originals/one.mp4"}}]"#).unwrap();
        let kept = clean();
        assert!(first.exists() && second.exists(), "{kept}");
        assert!(kept.text("kept").contains("cloud"), "{kept}");
        std::fs::remove_file(jobs).unwrap();
        {
            let _pin = crate::file_pins::pin([&first]);
            let held = clean();
            assert!(held.text("kept").contains("in use"), "{held}");
            assert!(first.exists() && second.exists());
        }
        let freed = clean();
        assert_eq!(freed.unsigned("files"), Some(1), "{freed}");
        assert_eq!(freed.unsigned("bytes"), Some(5));
        assert!(!first.exists() && second.exists());
        assert!(clean().text("kept").contains("No cached copies"));
    }

    #[test]
    fn a_project_can_keep_a_cloud_cache_file_by_its_path_alone() {
        let (_home, ctx) = fake_cache();
        let source = fake_file(&ctx.cache, "cloud/proxies/legacy/footage.mp4");
        let project = fake_file(&ctx.home, "projects/p1.json");
        std::fs::write(project, json!({"media": [{"path": source}]}).to_string()).unwrap();
        let cleaner = Cleaner::default();
        cleaner.pass(
            &ctx,
            &Limits {
                unused: true,
                ..Limits::default()
            },
            now_ms(),
        );
        assert!(source.exists());
        assert_eq!(cleaner.ledger.get(&text(&source)).unwrap().owners, ["p1"]);
    }

    #[test]
    fn a_live_project_keeps_a_preview_found_through_a_media_key_alias() {
        let (_home, mut ctx) = fake_cache();
        let source = fake_file(&ctx.home, "media/p1/footage.mp4");
        let project = fake_file(&ctx.home, "projects/p1.json");
        std::fs::write(project, json!({"media": [{"path": source}]}).to_string()).unwrap();
        ctx.busy.insert("p1".to_owned());
        let media = edit_engine::media::media_key(&source);
        let alias = "0123456789abcdef";
        let aliases = fake_file(&ctx.cache, &format!("{media}/watch/keys.json"));
        std::fs::write(aliases, json!({"keys": [alias]}).to_string()).unwrap();
        let preview = fake_file(&ctx.cache, &format!("{alias}/preview.mp4"));
        let cleaner = Cleaner::default();
        cleaner.pass(
            &ctx,
            &Limits {
                unused: true,
                ..Limits::default()
            },
            now_ms(),
        );
        assert!(preview.exists());
        assert_eq!(cleaner.ledger.get(&text(&preview)).unwrap().owners, ["p1"]);
    }

    #[test]
    fn cleaning_by_hand_returns_while_another_pass_owns_the_lane() {
        let (_home, ctx) = fake_cache();
        let cleaner = Cleaner::default();
        let _in_flight = cleaner.lane.lock();
        let result = cleaner.clean_now(&ctx, &CleanAsk::default(), now_ms());
        assert_eq!(result["bytes"], 0);
        assert!(result["kept"].as_str().unwrap().contains("already running"));
    }

    #[test]
    fn an_original_requires_a_nonempty_exact_size_from_r2() {
        assert!(whole_copy(42, Some(42)));
        assert!(!whole_copy(42, None));
        assert!(!whole_copy(42, Some(41)));
        assert!(!whole_copy(42, Some(43)));
        assert!(!whole_copy(0, Some(0)));
    }

    #[test]
    fn editor_heartbeats_refresh_activity_between_disk_writes() {
        let cleaner = super::Cleaner::default();
        cleaner.worked_on("first", 0);
        cleaner.worked_on("first", 30_000);
        cleaner.worked_on("second", 0);
        cleaner.worked_on("", 40_000);
        assert_eq!(cleaner.recent(120_000), ["first"]);
        assert!(cleaner.recent(150_000).is_empty());
    }

    use super::*;

    #[test]
    fn cleanup_tracks_every_project_but_never_its_chat_or_teaching_draft() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("projects");
        std::fs::create_dir(&dir).unwrap();
        let scan = || used(home.path(), &home.path().join("cache"), None);
        std::fs::write(dir.join("a.json"), r#"{"media":[]}"#).unwrap();
        let before = scan().unwrap();
        for name in ["a.chat.json", "a~review.chat.json", "a.draft.json"] {
            std::fs::write(dir.join(name), "incomplete chat").unwrap();
            assert!(projects_current(home.path(), &before));
            assert_eq!(scan().unwrap().projects.len(), 1);
        }
        for name in ["unknown.thing.json", "b.json"] {
            std::fs::write(dir.join(name), "broken project").unwrap();
            assert!(!projects_current(home.path(), &before));
            assert!(scan().is_none());
            std::fs::remove_file(dir.join(name)).unwrap();
        }
        std::fs::write(dir.join("b.json"), r#"{"media":[]}"#).unwrap();
        assert!(!projects_current(home.path(), &before));
        assert_eq!(scan().unwrap().projects.len(), 2);
    }

    #[test]
    fn a_working_copy_used_by_any_timeline_is_held_after_unused_footage() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("projects");
        std::fs::create_dir_all(&dir).unwrap();
        for id in ["first", "second"] {
            let clips = if id == "first" {
                json!([])
            } else {
                json!([{"type":"audio","media":"used"}])
            };
            let body = json!({"media":[
                {"id":"used","cloud":{"proxy":"edit/proxies/v720/drive/x.mp4"}},
                {"id":"unused","cloud":{"proxy":"edit/proxies/v720/drive/y.mp4"}}
            ],"clips":clips});
            std::fs::write(dir.join(format!("{id}.json")), body.to_string()).unwrap();
        }
        let state = used(
            home.path(),
            &home.path().join("cache"),
            Some(&HashSet::new()),
        )
        .unwrap();
        assert!(state
            .working_in_use
            .contains("edit/proxies/v720/drive/x.mp4"));
        assert!(!state
            .working_in_use
            .contains("edit/proxies/v720/drive/y.mp4"));
    }

    #[test]
    fn partials_and_rebuilt_files_are_told() {
        assert!(is_partial("preview.mp4.partial"));
        assert!(is_partial("x.partial.mov"));
        assert!(is_partial("x.partial-3"));
        assert!(is_partial("clip.sb-1f2e-0.mp4"));
        assert!(!is_partial("partially.mp4"));
        assert!(!is_partial("x.partialy"));
        assert!(is_rebuilt("thumbs.jpg") && is_rebuilt("preview-light.mp4"));
        assert!(!is_rebuilt("transcript.json"));
    }

    #[test]
    fn owner_tokens_name_the_footage() {
        assert_eq!(
            owner_token("edit/originals/drive/1AbC/x.mp4").as_deref(),
            Some("drive/1AbC")
        );
        assert_eq!(
            owner_token("edit/proxies/v2/sha256/abc/p.mp4").as_deref(),
            Some("sha256/abc")
        );
        assert_eq!(
            owner_token("edit/exports/playback/p1/x.mp4").as_deref(),
            Some("playback:p1")
        );
        assert_eq!(
            owner_token("edit/exports/p2/effect-map.mov").as_deref(),
            Some("playback:p2")
        );
        assert_eq!(owner_token("edit/other/x"), None);
        assert_eq!(
            source_token("drive:1AbC#0-5").as_deref(),
            Some("drive/1AbC")
        );
        assert_eq!(
            playback_partial("p1.mp4.123-p1.playback.partial.mp4"),
            Some(("p1", 123, "p1"))
        );
        assert_eq!(
            playback_partial("p1.mp4.123.4-p1.playback.partial.mp4.sound.m4a"),
            Some(("p1", 123, "p1"))
        );
        assert_eq!(tmp_cell("cell-99-0a1b2c3d.mov"), Some(99));
        assert!(
            hash_folder_of(&format!("edit/originals/sha256/{}/a.mp4", "a".repeat(64))).is_some()
        );
    }
}
