//! The cache kept to what's used (cache_cleanup.ts), from the ledger of every
//! file here by project and kind (ledger.rs). Storage follows each project's
//! state, with no settings:
//!
//! - In work: open here in the last 10 minutes, an export running for it,
//!   something of it not in R2 yet, or opened or saved here in the last 3
//!   days. Everything of it stays.
//! - Idle (not worked on in 3 days): its derived copies go first when room is
//!   needed (export chunks, pieces, excerpts, sound and scrub copies, smooth
//!   playback renders), then its proxies, the one worked on longest ago first.
//! - Done (archived, or not worked on in 7 days, or let go by hand): its
//!   copies go at each pass, room needed or not.
//! - Nobody's copies (no project here uses them): for room first; under
//!   `<cache>/cloud/` a week after they were last written; at once when
//!   asked by hand (`edit cache clean`).
//!
//! Wherever they are, half-written files a day old go (a writer's whose
//! process is gone), as do an export's chunks, sound minutes and review
//! pieces 3 days on, a clean's chunks a week on (never while a clean is on
//! the table), and the cheap-to-make files (previews, thumbnails, peaks,
//! loudness, censor) of media folders no project uses. What cost money to
//! make (transcripts, analysis) stays. Nothing written in the last hours
//! goes, nor anything an upload hasn't landed, nor a file of the person's.
//!
//! Dec 18: the Rust port stopped asking R2 about originals. Done projects
//! give up confirmed originals at each pass. Under disk pressure, unused
//! originals, completed Script recordings and resting projects' originals can
//! go too. Recently opened projects must still have a whole local proxy.
//! Unused media folders go after 30 days once their paid analysis is backed up.
//!
//! Counted 30 s after the start, cleaned 10 minutes after, then hourly; one
//! pass at a time, on the blocking pool.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{json, Value};

use crate::files::now_ms;
use crate::ledger::{self, Entry, Ledger};

mod storage;
pub(crate) use storage::{admit, ask_for_room, cache_floor, room_to_go_on, work_floor};

/// What Edit keeps free on the cache's disk.
pub const KEEP_FREE_BYTES: u64 = 15_000_000_000;
const CONFIRM_MOST: usize = 200;
const CONFIRM_WAIT: Duration = Duration::from_secs(30);
const DAY: u64 = 24 * 3600 * 1000;
/// Recently touched: maybe in use right now.
const RECENT: u64 = 2 * DAY;
/// A copy this new may be uploading or playing.
const COPY_RECENT: u64 = 6 * 3600 * 1000;
/// Downloads, chunks and review copies go this long after they were written.
const DOWNLOADED: u64 = 3 * DAY;
pub const IN_WORK_MS: u64 = 3 * DAY;
pub const LET_GO_MS: u64 = 7 * DAY;
pub const CLEAN_CHUNKS_KEEP_MS: u64 = 7 * DAY;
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
    match free_bytes(home) {
        0 => 0,
        free => KEEP_FREE_BYTES.saturating_sub(free),
    }
}

/// The free bytes on the disk holding `dir` (its nearest folder that's there).
pub fn free_bytes(dir: &Path) -> u64 {
    measured_free(dir).unwrap_or(0)
}

// statvfs's fields are u64 on Linux, narrower on macOS.
#[allow(clippy::useless_conversion)]
fn measured_free(dir: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let mut at = Some(dir);
        while let Some(path) = at {
            if path.exists() {
                let Ok(text) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
                    return None;
                };
                // SAFETY: statvfs fills the struct we own from a NUL-terminated path; zeroed is a valid statvfs.
                let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
                if unsafe { libc::statvfs(text.as_ptr(), &mut stat) } == 0 {
                    return Some(u64::from(stat.f_bavail).saturating_mul(u64::from(stat.f_frsize)));
                }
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

fn mtime(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

fn atime(meta: &std::fs::Metadata) -> u64 {
    meta.accessed()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

fn names_in(dir: &Path) -> Vec<String> {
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

/// Every project's last open here (`<home>/opened.json`).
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
        if job.get("kind").and_then(Value::as_str) != Some("upload")
            || job.get("state").and_then(Value::as_str) == Some("done")
        {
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
                job.get("kind").and_then(Value::as_str) == Some("clean")
                    && matches!(
                        job.get("state").and_then(Value::as_str),
                        Some("running" | "queued" | "waiting")
                    )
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
}

fn put(map: &mut HashMap<String, HashSet<String>>, key: &str, id: &str) {
    map.entry(key.to_owned()).or_default().insert(id.to_owned());
}

/// What every project here uses; `None` when a project file won't read (then everything counts as used).
fn used(home: &Path, cache: &Path, pending: Option<&HashSet<String>>) -> Option<Used> {
    let mut out = Used::default();
    let dir = home.join("projects");
    let names = match std::fs::read_dir(&dir) {
        Ok(read) => read.collect::<Result<Vec<_>, _>>().ok()?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(_) => return None,
    };
    let home_text = format!("{}/", text(home));
    let not_up = |one: Option<&str>| {
        one.is_some_and(|one| pending.is_none_or(|pending| pending.contains(one)))
    };
    for file in names {
        let Ok(name) = file.file_name().into_string() else {
            continue;
        };
        if !name.ends_with(".json") {
            continue;
        }
        let path = file.path();
        let meta = std::fs::metadata(&path).ok()?;
        if !meta.is_file() {
            continue;
        }
        let value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .filter(|value| !value.is_null());
        let Some(value) = value else {
            crate::diag::warn(
                "cache",
                &format!("{name} won't read, so nothing it might use is cleaned"),
            );
            return None;
        };
        let id = name.trim_end_matches(".json").to_owned();
        let mut project = UsedProject {
            saved: mtime(&meta),
            ..UsedProject::default()
        };
        let media = value
            .get("media")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let local = value.get("local_media").and_then(Value::as_bool) == Some(true)
            || media.iter().any(|item| {
                item.get("cloud")
                    .and_then(|cloud| cloud.get("proxy"))
                    .and_then(Value::as_str)
                    .is_some_and(|key| key.starts_with("edit/proxies/v720/"))
            });
        let playing: HashSet<_> = value
            .get("clips")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|clip| clip.get("media")?.as_str())
            .collect();
        for item in &media {
            let item_path = item.get("path").and_then(Value::as_str);
            let here = item_path.map(|path| {
                let file = crate::files::expand_home(path);
                let exists = crate::drives::answering(&file) && file.exists();
                (exists, exists.then(|| edit_engine::media::media_key(&file)))
            });
            match item.get("cloud").filter(|cloud| cloud.is_object()) {
                Some(cloud) => {
                    let original = cloud.get("original").and_then(Value::as_str);
                    let proxy = cloud.get("proxy").and_then(Value::as_str);
                    if let Some(proxy) = proxy.filter(|key| crate::cloud::valid_key(key)) {
                        let local = crate::cloud_media::local_path(cache, proxy);
                        let playback = crate::cloud_media::playback_path(proxy, 0);
                        for path in [local.as_path(), Path::new(&playback)] {
                            let key = edit_engine::media::media_key(path);
                            out.keys.insert(key.clone());
                            put(&mut out.key_projects, &key, &id);
                        }
                    }
                    if item
                        .get("id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| playing.contains(id))
                    {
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
                            && item.get("kind").and_then(Value::as_str) == Some("video")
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
                    if let Some(source) = cloud.get("source").and_then(Value::as_str) {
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
                let proxy = item
                    .get("cloud")
                    .and_then(|cloud| cloud.get("proxy"))
                    .and_then(Value::as_str);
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
    let mut keys: Vec<_> = out.keys.iter().cloned().collect();
    while let Some(key) = keys.pop() {
        for alias in crate::cloud_media::watch_keys(&cache.join(key)) {
            if ledger::is_key_folder(&alias) && out.keys.insert(alias.clone()) {
                keys.push(alias);
            }
        }
    }
    Some(out)
}

/// Where a project stands, for what of it is kept here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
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
    let archived: HashSet<String> =
        std::fs::read_to_string(ctx.home.join("cloud").join("archived.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Map<String, Value>>(&text).ok())
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default();
    used.projects
        .iter()
        .map(|(id, project)| {
            let opened_at = opened.get(id).copied().unwrap_or(0);
            let last = opened_at.max(project.saved);
            let working = ctx.busy.contains(id);
            let active = working || now.saturating_sub(opened_at) < OPEN_NOW;
            let seen = opened.get(id).copied().unwrap_or(project.saved);
            let old = let_go_ms.is_some_and(|ms| now.saturating_sub(seen) >= ms);
            let state = if active || project.unconfirmed {
                State::Work
            } else if done.contains(id)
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
            for id in ids.into_iter().flatten() {
                if !owners.contains(id) {
                    owners.push(id.clone());
                }
            }
        };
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
            add(used.path_projects.get(&entry.path));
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
struct Group {
    id: String,
    state: Option<State>,
    last: u64,
    files: Vec<Entry>,
}

/// What `edit cache clean` asks.
#[derive(Clone, Debug, Default)]
pub struct Limits {
    pub free_bytes: u64,
    /// Projects let go by hand now: as done ones, their newest copies too.
    pub evict: HashSet<String>,
    /// A project not opened here this long is let go as a done one.
    pub let_go_ms: Option<u64>,
    /// Nobody's copies go now, not a week after they were last written.
    pub unused: bool,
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

/// Bytes under `path`, each file once however many names it has.
fn size_of(path: &Path, seen: &mut HashSet<(u64, u64)>) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        let (file, _) = ledger::file_id(&meta);
        return if seen.insert(file) { meta.len() } else { 0 };
    }
    names_in(path)
        .iter()
        .map(|name| size_of(&path.join(name), seen))
        .sum()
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

fn downloads(cache: &Path) -> HashMap<String, String> {
    crate::cloud_media::read_local_originals(cache)
        .into_iter()
        .map(|(key, entry)| (entry.path, key))
        .collect()
}

struct OriginalCandidates<'a> {
    groups: &'a [Group],
    standing: &'a HashMap<String, Standing>,
    used: &'a Used,
    downloads: &'a HashMap<String, String>,
    now: u64,
}

fn whole_copy(expected: u64, remote: Option<u64>) -> bool {
    expected > 0 && remote == Some(expected)
}

fn original_key(ctx: &Context, candidates: &OriginalCandidates<'_>, path: &str) -> Option<String> {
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
    let Ok(files) = std::fs::read_dir(&projects) else {
        return used.projects.is_empty() && !projects.exists();
    };
    for file in files {
        let Ok(file) = file else { return false };
        let name = file.file_name();
        let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(file.path()) else {
            return false;
        };
        if meta.is_file() {
            count += 1;
            if used
                .projects
                .get(id)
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
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn script_candidate(dir: &Path, relative: &str, now: u64) -> Option<(String, Option<u64>)> {
    let shared = read_rows(&dir.join("edit-shared.json"));
    if let Some(row) = shared
        .iter()
        .find(|row| row.get("file").and_then(Value::as_str) == Some(relative))
    {
        if row.get("pending").is_some_and(|pending| pending != false) {
            return None;
        }
        return Some((row.get("key")?.as_str()?.to_owned(), None));
    }
    read_rows(&dir.join(".originals/held.json"))
        .into_iter()
        .find_map(|row| {
            let used = row.get("usedAt").and_then(Value::as_u64);
            if row.get("path").and_then(Value::as_str) == Some(relative)
                && row.get("landed").and_then(Value::as_bool) == Some(true)
                && row.get("up").and_then(Value::as_bool) == Some(true)
                && row.get("piece").and_then(Value::as_bool) == Some(true)
                && used.is_none_or(|at| now.saturating_sub(at) > 3_600_000)
            {
                Some((row.get("key")?.as_str()?.to_owned(), used))
            } else {
                None
            }
        })
}

/// One pass at a time, with what it read.
struct Pass<'a> {
    ctx: &'a Context,
    app: Option<&'a crate::App>,
    asked: &'a parking_lot::Mutex<HashMap<String, u64>>,
    checks_left: usize,
    confirm_by: Option<tokio::time::Instant>,
    scripts_using: std::cell::OnceCell<HashSet<String>>,
    ledger: &'a Ledger,
    limits: &'a Limits,
    report: Report,
    gone: HashSet<String>,
    seen: HashSet<(u64, u64)>,
    why: HashMap<String, String>,
}

impl Pass<'_> {
    fn confirm(&mut self, asks: &[(&Entry, String)]) -> HashSet<String> {
        use futures_util::{stream, StreamExt};
        let (Some(app), Ok(runtime)) = (self.app, tokio::runtime::Handle::try_current()) else {
            return HashSet::new();
        };
        if !app.cloud.enabled() || asks.is_empty() {
            return HashSet::new();
        }
        self.checks_left -= asks.len();
        let cloud = &app.cloud;
        let deadline = *self
            .confirm_by
            .get_or_insert_with(|| tokio::time::Instant::now() + CONFIRM_WAIT);
        // On a thread of its own: a pass may be started from a runtime's thread (an import's `admit`), where
        // `block_on` panics.
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    runtime.block_on(async {
                        let mut answers =
                            stream::iter(asks.iter().map(|(entry, key)| async move {
                                let size =
                                    cloud.head(key).await.ok().flatten().map(|head| head.size);
                                whole_copy(entry.bytes, size).then(|| entry.path.clone())
                            }))
                            .buffer_unordered(3)
                            .filter_map(std::future::ready);
                        let mut confirmed = HashSet::new();
                        // Stop when the relay answers or the pass has spent its time on HEADs.
                        let _ = tokio::time::timeout_at(deadline, async {
                            while let Some(path) = answers.next().await {
                                confirmed.insert(path);
                            }
                        })
                        .await;
                        confirmed
                    })
                })
                .join()
                .unwrap_or_default()
        })
    }

    fn remove_original(&mut self, entry: &Entry, key: &str) {
        let Some(app) = self.app else { return };
        let in_use = self
            .scripts_using
            .get_or_init(|| crate::script::store::originals(&crate::script::data_of(app)));
        if in_use.contains(&entry.path) {
            return;
        }
        let path = Path::new(&entry.path);
        let unchanged = std::fs::symlink_metadata(path).is_ok_and(|meta| {
            meta.is_file()
                && meta.len() == entry.bytes
                && mtime(&meta) == entry.at
                && ledger::file_id(&meta).0 == entry.file
        });
        if unchanged
            && pending_uploads(&self.ctx.home)
                .is_some_and(|pending| !pending.contains(&entry.path) && !pending.contains(key))
            && !app
                .cloud_media
                .uploads_now()
                .iter()
                .any(|(file, original, _, _)| file == &entry.path || original == key)
        {
            self.remove(path);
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
        if self.checks_left == 0
            || self
                .confirm_by
                .is_some_and(|by| by <= tokio::time::Instant::now())
            || (pressure && !self.short())
        {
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
                .filter(|entry| entry.kind == ledger::Kind::Original)
            {
                if self.gone.contains(&entry.path) {
                    continue;
                }
                let Some(key) = original_key(self.ctx, candidates, &entry.path).filter(|key| {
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
                            || (Path::new(&entry.path).starts_with(self.ctx.cache.join("cloud"))
                                && now.saturating_sub(entry.at) >= LET_GO_MS)
                            || download_token(&self.ctx.home, &entry.path).is_some()
                    }
                    Some(State::Work) => {
                        pressure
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
                    Some(State::Idle) => false,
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
        {
            let mut asked = self.asked.lock();
            asked.retain(|_, at| now.saturating_sub(*at) <= LET_GO_MS);
            if !self.limits.unused && self.limits.evict.is_empty() {
                asks.retain(|(entry, _)| {
                    asked
                        .get(&entry.path)
                        .is_none_or(|at| now.saturating_sub(*at) >= DAY)
                });
            }
            asks.sort_by_key(|(entry, _)| {
                let manual = entry
                    .owners
                    .iter()
                    .any(|owner| self.limits.evict.contains(owner));
                (
                    !manual,
                    asked.get(&entry.path).copied().unwrap_or(0),
                    entry.at,
                )
            });
            asks.truncate(self.checks_left);
            for (entry, _) in &asks {
                asked.insert(entry.path.clone(), *now);
            }
        }
        let confirmed = self.confirm(&asks);
        if confirmed.is_empty() {
            for (entry, _) in asks {
                self.why
                    .insert(entry.path.clone(), ORIGINALS_KEPT.to_owned());
            }
            return;
        }
        if !projects_current(&self.ctx.home, used) {
            return;
        }
        let opened = opened_times(&self.ctx.home);
        let busy = self.app.map(|app| crate::platform::cache_context(app).busy);
        for (entry, key) in asks {
            if pressure && !self.short() {
                break;
            }
            if confirmed.contains(&entry.path) {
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
                    busy.as_ref().is_some_and(|busy| busy.contains(id))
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
        if self.checks_left == 0
            || self
                .confirm_by
                .is_some_and(|by| by <= tokio::time::Instant::now())
        {
            return;
        }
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
            let busy = app.script.imports.importing(id) || app.script.jobs.running(id);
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
        {
            let asked = self.asked.lock();
            candidates.retain(|candidate| {
                asked
                    .get(&candidate.0.path)
                    .is_none_or(|at| now.saturating_sub(*at) >= DAY)
            });
        }
        candidates.sort_by_key(|candidate| candidate.2);
        let asks: Vec<_> = candidates
            .iter()
            .take(self.checks_left)
            .map(|(entry, key, ..)| (*entry, key.clone()))
            .collect();
        {
            let mut asked = self.asked.lock();
            for (entry, _) in &asks {
                asked.insert(entry.path.clone(), now);
            }
        }
        let confirmed = self.confirm(&asks);
        if used.is_none_or(|used| !projects_current(&self.ctx.home, used)) {
            return;
        }
        let before = self.free();
        let counted = self.report.bytes;
        for (entry, key, _, id, relative) in candidates {
            if self.free().max(before + self.report.bytes - counted) >= self.limits.free_bytes {
                break;
            }
            if confirmed.contains(&entry.path)
                && !app.script.imports.importing(id)
                && !app.script.jobs.running(id)
                && script_candidate(&root.join(id), relative, now)
                    .is_some_and(|(current, _)| current == key)
            {
                self.remove_original(entry, &key);
            }
        }
    }

    fn remove(&mut self, path: &Path) {
        let shown = text(path);
        if crate::file_pins::pinned(path) {
            self.why.insert(shown, "in use".to_owned());
            return;
        }
        if self.gone.contains(&shown) {
            return;
        }
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            self.ledger.forget(&shown);
            return;
        };
        let bytes = size_of(path, &mut self.seen);
        let kind = self
            .ledger
            .get(&shown)
            .map_or("other", |entry| entry.kind.name())
            .to_owned();
        let removed = if meta.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        };
        if let Err(error) = removed {
            crate::diag::warn("cache", &format!("couldn't remove {shown}: {error}"));
            self.why
                .insert(shown, format!("couldn't be removed: {error}"));
            return;
        }
        self.ledger.forget(&shown);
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
            None => free_bytes(&self.ctx.cache),
        }
    }

    fn short(&self) -> bool {
        self.ctx
            .free
            .map(|free| free + self.report.bytes)
            .or_else(|| measured_free(&self.ctx.cache))
            .is_some_and(|free| free < self.limits.free_bytes)
    }

    /// Half-written and abandoned files, old chunks and review copies, wherever they are.
    fn leftovers(&mut self, names: &[String], used: Option<&Used>, now: u64) {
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
        // Half-written cloud copies (blocks aren't looked through).
        let cloud = cache.join("cloud");
        let mut stack = vec![cloud.clone()];
        while let Some(at) = stack.pop() {
            for name in names_in(&at) {
                let path = at.join(&name);
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if meta.is_dir() {
                    if !(at == cloud && name == "blocks") {
                        stack.push(path);
                    }
                    continue;
                }
                if !meta.is_file() || now.saturating_sub(mtime(&meta)) < DAY {
                    continue;
                }
                let cell = (at == cloud.join("tmp")).then(|| tmp_cell(&name)).flatten();
                match cell {
                    Some(pid) => {
                        if now.saturating_sub(atime(&meta)) >= DAY && writer_gone(pid) {
                            self.remove(&path);
                        }
                    }
                    None if is_partial(&name) => self.remove(&path),
                    None => {}
                }
            }
        }
        // Chunks an export left, its sound minutes and a share's review pieces: a few days on.
        let chunks = cache.join("export-chunks");
        for project in names_in(&chunks) {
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
        // A clean's chunks: a week after a clean last wrote there, never while one is on the table.
        let cleaning = clean_on_table(&self.ctx.home);
        if !cleaning {
            let clean_chunks = cache.join("clean-chunks");
            for name in names_in(&clean_chunks) {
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
                let old_chunks =
                    entry == "clean-chunks" && age >= CLEAN_CHUNKS_KEEP_MS && !cleaning;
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
        // A review copy a share that failed left.
        let reviews = cache.join("reviews");
        for project in names_in(&reviews) {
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
        let done: HashSet<String> = self.limits.evict.clone();
        let downloads = downloads(&self.ctx.cache);
        attribute(entries, self.ctx, used, &downloads);
        let owners: Vec<(String, Vec<String>)> = entries
            .iter()
            .map(|entry| (entry.path.clone(), entry.owners.clone()))
            .collect();
        self.ledger.set_owners(&owners);
        let standing = standings(self.ctx, used, &done, now, self.limits.let_go_ms);
        let pending = pending_uploads(&self.ctx.home);
        let exporting = !self.ctx.busy.is_empty();
        let cleaning = clean_on_table(&self.ctx.home);
        let scripts = format!("{}/", text(&ledger::scripts_of(&self.ctx.home)));
        let mut groups: Vec<Group> = Vec::new();
        for entry in entries.iter() {
            if !is_copy(entry) {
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
                && !(self.limits.unused && entry.owners.is_empty())
            {
                stays(&mut self.why, "written in the last hours (it may be uploading or playing): goes at a later pass");
                continue;
            }
            if entry.kind == ledger::Kind::Clean && cleaning {
                stays(&mut self.why, "a clean's chunk, and a clean is running or waiting to carry on here: goes once it's done");
                continue;
            }
            if pending
                .as_ref()
                .is_none_or(|pending| pending.contains(&entry.path))
            {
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
            let (id, state, last) = if entry.owners.is_empty() {
                (String::new(), None, 0)
            } else {
                let of: Vec<(String, Standing)> = entry
                    .owners
                    .iter()
                    .map(|id| {
                        let standing = standing.get(id).copied().unwrap_or(Standing {
                            state: State::Done,
                            last: 0,
                            opened: 0,
                            active: false,
                        });
                        (id.clone(), standing)
                    })
                    .collect();
                let state = if of.iter().any(|(_, one)| one.state == State::Work) {
                    State::Work
                } else if of.iter().all(|(_, one)| one.state == State::Done) {
                    State::Done
                } else {
                    State::Idle
                };
                let newest = of
                    .iter()
                    .max_by_key(|(_, one)| one.last)
                    .map(|(id, one)| (id.clone(), one.last))
                    .unwrap_or_default();
                (newest.0, Some(state), newest.1)
            };
            match groups
                .iter_mut()
                .find(|group| group.id == id && group.state == state)
            {
                Some(group) => group.files.push(entry.clone()),
                None => groups.push(Group {
                    id,
                    state,
                    last,
                    files: vec![entry.clone()],
                }),
            }
        }
        // What a let-go project shares with one not let go stays with that one.
        for group in &groups {
            if matches!(group.state, Some(State::Work | State::Idle)) {
                for entry in &group.files {
                    if entry.owners.iter().any(|id| {
                        self.limits.evict.contains(id)
                            || standing.get(id).is_some_and(|one| one.state == State::Done)
                    }) {
                        let state = if group.state == Some(State::Work) {
                            "in work"
                        } else {
                            "idle"
                        };
                        self.why.insert(
                            entry.path.clone(),
                            format!(
                                "another project not let go uses it too ({}, {state})",
                                group.id
                            ),
                        );
                    }
                }
            }
        }
        let original_candidates = OriginalCandidates {
            groups: &groups,
            standing: &standing,
            used,
            downloads: &downloads,
            now,
        };
        self.originals(&original_candidates, false, Some(State::Done));
        // Done projects' copies go at each pass; nobody's under `cloud/` a week on (or now, by hand).
        let cloud = format!("{}/", text(&self.ctx.cache.join("cloud")));
        for group in &groups {
            let files: Vec<PathBuf> = group
                .files
                .iter()
                .filter(|entry| entry.kind != ledger::Kind::Original)
                .filter(|entry| match group.state {
                    Some(State::Done) => true,
                    None => {
                        self.limits.unused
                            || (entry.path.starts_with(&cloud)
                                && now.saturating_sub(entry.at) >= LET_GO_MS)
                    }
                    _ => false,
                })
                .map(|entry| PathBuf::from(&entry.path))
                .collect();
            for path in files {
                self.remove(&path);
            }
        }
        // For room: nobody's copies, then idle projects', the one worked on longest ago first, derived before proxies.
        if !self.short() {
            return;
        }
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
            let cloud_root = self.ctx.cache.join("cloud");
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
                let files: Vec<PathBuf> = group
                    .files
                    .iter()
                    .filter(|entry| {
                        entry.kind != ledger::Kind::Original && priority(entry) == Some(tier)
                    })
                    .map(|entry| PathBuf::from(&entry.path))
                    .collect();
                for path in files {
                    if !self.short() {
                        return;
                    }
                    self.remove(&path);
                }
            }
        }
        if script_pending {
            self.originals(&original_candidates, true, None);
            self.script_copies(entries, Some(used), now);
        }
        self.originals(&original_candidates, true, Some(State::Work));
    }

    /// The copies `owns` that stayed (still in the ledger), by why, the most bytes first.
    fn held(&self, entries: &[Entry], owns: impl Fn(&Entry) -> bool) -> Vec<HeldFiles> {
        let mut out: Vec<HeldFiles> = Vec::new();
        for entry in entries {
            if !is_copy(entry) || !owns(entry) || self.ledger.get(&entry.path).is_none() {
                continue;
            }
            let reason = self.why.get(&entry.path).map_or(NOT_SAID, String::as_str);
            let one = match out.iter_mut().position(|one| one.why == reason) {
                Some(at) => out.get_mut(at),
                None => {
                    out.push(HeldFiles {
                        why: reason.to_owned(),
                        files: 0,
                        bytes: 0,
                        examples: Vec::new(),
                    });
                    out.last_mut()
                }
            };
            if let Some(one) = one {
                one.files += 1;
                one.bytes += entry.bytes;
                if one.examples.len() < 2 {
                    one.examples.push(entry.path.clone());
                }
            }
        }
        out.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(b.files.cmp(&a.files)));
        out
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

/// The cleaner: the ledger, and one pass at a time.
#[derive(Default)]
pub struct Cleaner {
    room_asked: parking_lot::Mutex<Option<u64>>,
    worked: parking_lot::Mutex<HashMap<String, u64>>,
    pub ledger: Ledger,
    pub(crate) owner: std::sync::OnceLock<std::sync::Weak<crate::App>>,
    lane: parking_lot::Mutex<()>,
    asked: parking_lot::Mutex<HashMap<String, u64>>,
}

impl Cleaner {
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
        self.ledger.summary()
    }

    /// One pass (blocking).
    pub fn pass(
        &self,
        ctx: &Context,
        limits: &Limits,
        now: u64,
    ) -> (Report, Vec<Entry>, HashMap<String, String>) {
        let _lane = self.lane.lock();
        self.pass_unlocked(ctx, limits, now)
    }

    fn pass_unlocked(
        &self,
        ctx: &Context,
        limits: &Limits,
        now: u64,
    ) -> (Report, Vec<Entry>, HashMap<String, String>) {
        let home = text(&ctx.home);
        if home.trim().is_empty() || home == "/" {
            return (Report::default(), Vec::new(), HashMap::new());
        }
        let app = self.owner.get().and_then(std::sync::Weak::upgrade);
        let mut entries = self.entries(ctx);
        let mut pass = Pass {
            ctx,
            app: app.as_deref(),
            asked: &self.asked,
            checks_left: CONFIRM_MOST,
            confirm_by: None,
            scripts_using: std::cell::OnceCell::new(),
            ledger: &self.ledger,
            limits,
            report: Report::default(),
            gone: HashSet::new(),
            seen: HashSet::new(),
            why: HashMap::new(),
        };
        let names = names_in(&ctx.cache);
        let pending = pending_uploads(&ctx.home);
        let used = used(&ctx.home, &ctx.cache, pending.as_ref());
        pass.leftovers(&names, used.as_ref(), now);
        #[cfg(unix)]
        {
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
        if let Some(used) = used.as_ref() {
            pass.by_state(&mut entries, used, now);
        }
        let Pass {
            report, why, gone, ..
        } = pass;
        if let Some(app) = self.owner.get().and_then(std::sync::Weak::upgrade) {
            for path in gone {
                app.media.evicted(&path);
            }
        }
        (report, entries, why)
    }

    /// The hourly pass, with its line for the log (blocking).
    pub fn clean(&self, ctx: &Context) -> String {
        let started = std::time::Instant::now();
        let (report, _, _) = self.pass(
            ctx,
            &Limits {
                free_bytes: KEEP_FREE_BYTES,
                ..Limits::default()
            },
            now_ms(),
        );
        let freed = if report.files > 0 {
            format!(
                "; freed {:.2} GB in {} files (no project uses them, half-written, of projects let go, or of projects not in work to keep {} GB free)",
                report.bytes as f64 / 1e9,
                report.files,
                KEEP_FREE_BYTES / 1_000_000_000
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
        let standing = match used.as_ref() {
            Some(used) => {
                attribute(&mut entries, ctx, used, &downloads(&ctx.cache));
                standings(ctx, used, &HashSet::new(), now, None)
            }
            None => HashMap::new(),
        };
        let mut seen = HashSet::new();
        let mut owned_seen = HashSet::new();
        let mut bytes = 0;
        let mut owned: BTreeMap<String, (u64, u64)> = BTreeMap::new();
        for entry in &entries {
            if seen.insert(entry.file) {
                bytes += entry.bytes;
            }
            let owners: Vec<&str> = if entry.owners.is_empty() {
                vec![""]
            } else {
                entry.owners.iter().map(String::as_str).collect()
            };
            for owner in owners {
                if !owned_seen.insert((owner.to_owned(), entry.file)) {
                    continue;
                }
                let one = owned.entry(owner.to_owned()).or_default();
                one.0 += entry.bytes;
                if is_copy(entry) {
                    one.1 += entry.bytes;
                }
            }
        }
        let areas: Vec<Value> = ledger::by_area(&entries, &ctx.cache, &ctx.home)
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
                            "no project here uses it: goes when room is short, a week after it was last written, or now with edit cache clean{}",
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
                        Some(one) => why_of(one, used.as_ref().and_then(|used| used.projects.get(&id)), now),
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
            "keepFree": KEEP_FREE_BYTES,
            "bytes": bytes,
            "areas": areas,
            "projects": projects.into_iter().map(|(_, one)| one).collect::<Vec<_>>(),
        })
    }

    /// `edit cache clean`: the pass (or one project let go), and the cache as it's left (blocking).
    pub fn clean_now(&self, ctx: &Context, ask: &CleanAsk, now: u64) -> Value {
        let _lane = self.lane.lock();
        let mut files = 0;
        let mut bytes = 0;
        let mut kept: Option<String> = None;
        let mut held: Vec<HeldFiles> = Vec::new();
        if let Some(id) = ask.project.as_deref() {
            let opened = opened_times(&ctx.home).get(id).copied().unwrap_or(0);
            if ctx.busy.contains(id) || now.saturating_sub(opened) < OPEN_NOW {
                kept = Some("it's open here or has work running; close it, or let the work finish, then try again".to_owned());
            } else {
                let limits = Limits {
                    free_bytes: KEEP_FREE_BYTES,
                    evict: HashSet::from([id.to_owned()]),
                    ..Limits::default()
                };
                let (_, entries, why) = self.pass_unlocked(ctx, &limits, now);
                for entry in &entries {
                    if entry.owners.iter().any(|owner| owner == id)
                        && is_copy(entry)
                        && self.ledger.get(&entry.path).is_none()
                    {
                        bytes += entry.bytes;
                        files += 1;
                    }
                }
                let pass = Pass {
                    ctx,
                    app: None,
                    asked: &self.asked,
                    checks_left: CONFIRM_MOST,
                    confirm_by: None,
                    scripts_using: std::cell::OnceCell::new(),
                    ledger: &self.ledger,
                    limits: &limits,
                    report: Report::default(),
                    gone: HashSet::new(),
                    seen: HashSet::new(),
                    why,
                };
                held = pass.held(&entries, |entry| {
                    entry.owners.iter().any(|owner| owner == id)
                });
                let left: u64 = held.iter().map(|one| one.files).sum();
                if left > 0 {
                    kept = Some(format!("{left} of its files stay: {}", held_line(&held)));
                }
            }
        } else {
            let wanted = ask.need_bytes;
            let free = ctx.free.unwrap_or_else(|| free_bytes(&ctx.cache));
            if wanted.is_none_or(|need| free < need) {
                let limits = Limits {
                    free_bytes: wanted.unwrap_or(KEEP_FREE_BYTES),
                    let_go_ms: ask.older_than_ms,
                    unused: true,
                    ..Limits::default()
                };
                let (report, entries, why) = self.pass_unlocked(ctx, &limits, now);
                files = report.files;
                bytes = report.bytes;
                let pass = Pass {
                    ctx,
                    app: None,
                    asked: &self.asked,
                    checks_left: CONFIRM_MOST,
                    confirm_by: None,
                    scripts_using: std::cell::OnceCell::new(),
                    ledger: &self.ledger,
                    limits: &limits,
                    report: Report::default(),
                    gone: HashSet::new(),
                    seen: HashSet::new(),
                    why,
                };
                held = pass.held(&entries, |entry| {
                    !entry.owners.is_empty() && pass.why.contains_key(&entry.path)
                });
            }
        }
        crate::diag::info(
            "cache",
            &format!(
                "cleaned by hand{}{}: {:.2} GB in {files} files",
                ask.project
                    .as_deref()
                    .map(|id| format!(" ({id})"))
                    .unwrap_or_default(),
                ask.older_than_ms
                    .map(|ms| format!(" (not opened in {} h)", (ms as f64 / 3_600_000.0).round()))
                    .unwrap_or_default(),
                bytes as f64 / 1e9
            ),
        );
        json!({
            "files": files,
            "bytes": bytes,
            "kept": kept,
            "held": held,
            "view": self.view_unlocked(ctx, now),
        })
    }
}

/// `held` in a line.
pub fn held_line(held: &[HeldFiles]) -> String {
    held.iter()
        .map(|one| format!("{} {}", one.files, one.why))
        .collect::<Vec<_>>()
        .join("; ")
}

/// What keeps a project's copies here, or when they go.
fn why_of(standing: &Standing, project: Option<&UsedProject>, now: u64) -> String {
    if standing.active {
        return "open here now, or work running for it: kept".to_owned();
    }
    match standing.state {
        State::Done => "done, or not worked on in a week: goes at the next pass (its originals once R2 holds them)".to_owned(),
        State::Idle => "not worked on in 3 days: its copies go when room is short (its originals once it's let go)".to_owned(),
        State::Work if project.is_some_and(|project| project.unconfirmed) => {
            "some of its footage isn't in the cloud yet: kept until it is".to_owned()
        }
        State::Work if now.saturating_sub(standing.opened) < IN_WORK_MS => {
            "opened here in the last 3 days: kept until the disk is all but full (what its exports left goes when room is short)".to_owned()
        }
        State::Work => "saved here in the last 3 days (an agent's turn or the farm's), not opened: goes when room is short, after idle projects (its originals once R2 has them)".to_owned(),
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
