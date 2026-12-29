//! The one ledger of Edit's bytes on this computer, by project and kind, per
//! disk (ledger.ts). Built from what's on the disks, on the blocking pool,
//! when the server starts and at each of the cleaner's passes (`rebuild`);
//! kept up as a big file is written (`note`) and as the cleaner removes one
//! (`forget`). A file with two names (a proxy hard-linked as its preview) is
//! one file, counted once wherever it's counted. The cleaner
//! (cache_cleanup.rs) says whose each file is from the projects' media and
//! evicts by project state from it.
//!
//! Roots: the cache, `<home>/media`, and Script mode's recordings
//! (`<home>/script/scripts/*/.originals/`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use parking_lot::Mutex;
use serde::Serialize;

/// What a file is to a project.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Original,
    Proxy,
    Pieces,
    Excerpts,
    Strips,
    Effects,
    Chunks,
    Clean,
    Derived,
    LanguageRenders,
    EffectAssets,
    ProjectMedia,
    Analysis,
    CacheSupport,
    Scratch,
    Other,
}

pub const KINDS: [Kind; 16] = [
    Kind::Original,
    Kind::Proxy,
    Kind::Pieces,
    Kind::Excerpts,
    Kind::Strips,
    Kind::Effects,
    Kind::Chunks,
    Kind::Clean,
    Kind::Derived,
    Kind::LanguageRenders,
    Kind::EffectAssets,
    Kind::ProjectMedia,
    Kind::Analysis,
    Kind::CacheSupport,
    Kind::Scratch,
    Kind::Other,
];

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Proxy => "proxy",
            Self::Pieces => "pieces",
            Self::Excerpts => "excerpts",
            Self::Strips => "strips",
            Self::Effects => "effects",
            Self::Chunks => "chunks",
            Self::Clean => "clean",
            Self::Derived => "derived",
            Self::LanguageRenders => "language renders",
            Self::EffectAssets => "effect assets",
            Self::ProjectMedia => "project media",
            Self::Analysis => "analysis",
            Self::CacheSupport => "cache support",
            Self::Scratch => "scratch",
            Self::Other => "other",
        }
    }
}

/// How readily a kind leaves a project that isn't in work: 0 derived copies, 1 proxies and renders, 2 originals;
/// `None`: never by project (paid results, Edit's own state).
pub fn tier_of(kind: Kind) -> Option<u8> {
    match kind {
        Kind::Chunks | Kind::Pieces | Kind::Excerpts | Kind::Clean | Kind::Derived => Some(0),
        Kind::Proxy | Kind::Effects => Some(1),
        Kind::Original => Some(2),
        Kind::Strips
        | Kind::LanguageRenders
        | Kind::EffectAssets
        | Kind::ProjectMedia
        | Kind::Analysis
        | Kind::CacheSupport
        | Kind::Scratch
        | Kind::Other => None,
    }
}

/// A file Edit keeps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub bytes: u64,
    /// `dev:ino`: the file, whichever of its names this is.
    pub file: (u64, u64),
    /// Whose room it takes: its own, or the file's it shares its bytes with (cache_cleanup/twins.rs).
    pub room: (u64, u64),
    /// The disk it's on.
    pub disk: u64,
    pub kind: Kind,
    /// When it was last written (ms).
    pub at: u64,
    /// The project its folder names, else `None`: the cleaner works out whose it is.
    pub project: Option<String>,
    /// Whether the cleaner may take it for a project's state: only Edit's own copies.
    pub evictable: bool,
    /// The projects using it, as the cleaner last worked out.
    pub owners: Vec<String>,
}

/// What a path under a root is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Class {
    pub kind: Kind,
    pub project: Option<String>,
    pub evictable: bool,
}

/// A project id from a folder or file name.
pub fn is_id(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// A media key's folder name: 16 lowercase hex.
pub fn is_key_folder(text: &str) -> bool {
    text.len() == 16
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn own(kind: Kind, project: Option<&str>) -> Class {
    Class {
        kind,
        project: project.filter(|id| is_id(id)).map(str::to_owned),
        evictable: true,
    }
}

fn keep(kind: Kind) -> Class {
    Class {
        kind,
        project: None,
        evictable: false,
    }
}

/// `manifest-v<n>.json` or `plan-v<n>.json`.
fn is_chunk_note(name: &str) -> bool {
    ["manifest-v", "plan-v"].iter().any(|prefix| {
        name.strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(".json"))
            .is_some_and(|digits| {
                !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
            })
    })
}

/// An export chunk folder's project (`<id>_playback`, `<id>_youtube`, `<id>_part-<from>-<to>`).
pub(crate) fn chunk_project(folder: &str) -> &str {
    let folder = ["_playback", "_youtube"]
        .iter()
        .find_map(|kind| folder.strip_suffix(kind))
        .unwrap_or(folder);
    if let Some(at) = folder.rfind("_part-") {
        let rest = folder.get(at + "_part-".len()..).unwrap_or("");
        let mut numbers = rest.split('-');
        let digits = |text: Option<&str>| {
            text.is_some_and(|text| {
                !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
            })
        };
        if digits(numbers.next()) && digits(numbers.next()) && numbers.next().is_none() {
            return folder.get(..at).unwrap_or(folder);
        }
    }
    folder
}

/// What a file at `relative` under the cache is.
pub fn classify_cache(relative: &str) -> Class {
    let parts: Vec<&str> = relative.split('/').collect();
    let top = parts.first().copied().unwrap_or("");
    let second = parts.get(1).copied();
    let third = parts.get(2).copied();
    if top == "cloud" {
        return match second {
            Some("originals") => own(Kind::Original, None),
            Some("proxies" | "blocks") => own(Kind::Proxy, None),
            Some("pieces") => own(Kind::Pieces, None),
            Some("excerpts") => own(Kind::Excerpts, None),
            Some("sound" | "scrub") => own(Kind::Derived, None),
            Some("analysis") => keep(Kind::Analysis),
            Some("tmp") => keep(Kind::Scratch),
            Some("local-originals.json") => keep(Kind::CacheSupport),
            Some("exports") => {
                if third == Some("playback") {
                    own(Kind::Derived, parts.get(3).copied())
                } else if parts.len() >= 4
                    && parts.get(3).is_some_and(|name| name.starts_with("effect-"))
                {
                    own(Kind::Effects, third)
                } else {
                    own(Kind::Derived, third)
                }
            }
            _ => keep(Kind::Other),
        };
    }
    if top == "export-chunks" && parts.len() >= 3 {
        if let Some(second) = second {
            if parts.len() == 3 && third.is_some_and(is_chunk_note) {
                return keep(Kind::CacheSupport);
            }
            return own(Kind::Chunks, Some(chunk_project(second)));
        }
    }
    if top == "timeline" {
        return own(Kind::Derived, None);
    }
    if top == "playback" {
        if let Some(second) = second {
            return own(
                Kind::Derived,
                Some(second.strip_suffix(".mp4").unwrap_or(second)),
            );
        }
    }
    if top == "ahead" {
        if let Some(second) = second {
            let project = second.split('.').next().unwrap_or(second);
            return own(Kind::Derived, Some(project));
        }
    }
    if (top == "reviews" || top == "range-exports") && parts.len() >= 3 {
        return own(Kind::Derived, second);
    }
    // clean/watermark.rs publishes the finished pair by renaming the scratch
    // directory. Never claim a work in progress or a file placed beside it.
    if let ["clean-preview", project, run, "before.mp4" | "after.mp4"] = parts.as_slice() {
        if is_id(project) && uuid::Uuid::parse_str(run).is_ok() {
            return own(Kind::Derived, second);
        }
    }
    if top == "cleaned" || top == "watermarks" {
        return keep(Kind::Strips);
    }
    if top == "clean-chunks" && parts.len() >= 3 {
        return own(Kind::Clean, None);
    }
    if is_key_folder(top) {
        if second == Some("clean-chunks") && parts.len() >= 3 {
            return own(Kind::Clean, None);
        }
        if parts.len() == 2 && second.is_some_and(|name| name.starts_with("preview")) {
            return own(Kind::Proxy, None);
        }
        return keep(Kind::Analysis);
    }
    if top.starts_with("export-graphics-") || top == "effect-frames" {
        return keep(Kind::Scratch);
    }
    if matches!(
        top,
        "avatars"
            | "beneath"
            | "label-font"
            | "map-tiles"
            | "reads"
            | "thumbnails"
            | "tool-pictures"
            | "turns"
            | "v2-fonts"
            | "watch-cast"
            | "watch-projects"
            | "youtube-captions"
            | "youtube-thumbnails"
    ) || top.starts_with("cesium-")
    {
        return keep(Kind::CacheSupport);
    }
    keep(Kind::Other)
}

/// `[youtube/]<id of 6 or more>/<file>`: a Drive or YouTube download's tail.
fn drive_tail(rest: &[&str]) -> bool {
    let tail = |id: &str, file: &str| id.len() >= 6 && is_id(id) && !file.is_empty();
    match rest {
        [id, file] => tail(id, file),
        ["youtube", id, file] => tail(id, file),
        _ => false,
    }
}

/// What a file at `relative` under `<home>/media` is: Edit's own downloads and cleaned copies, else a project's own media.
pub fn classify_media(relative: &str) -> Class {
    let parts: Vec<&str> = relative.split('/').collect();
    // `[<project>/]drive/[youtube/]<id>/<file>`: the project form is tried first, as the regex does.
    match parts.as_slice() {
        [project, "drive", rest @ ..] if is_id(project) && drive_tail(rest) => {
            if *project != "drive" {
                return own(Kind::Original, Some(project));
            }
        }
        ["drive", rest @ ..] if drive_tail(rest) => return own(Kind::Original, None),
        _ => {}
    }
    // Script imports keep cut excerpts beside the Drive or YouTube download.
    // These are separate from the disposable R2 excerpt cache.
    let download = match parts.as_slice() {
        ["drive", rest @ ..] | [_, "drive", rest @ ..] => rest,
        _ => &[],
    };
    if matches!(
        download,
        ["youtube", id, "excerpts", file] | [id, "excerpts", file]
            if id.len() >= 6 && is_id(id) && file.ends_with(".mp4")
    ) {
        return keep(Kind::Excerpts);
    }
    let project = parts.first().copied().filter(|id| is_id(id));
    let folder = parts.get(1).copied();
    let rest = parts.get(2..).unwrap_or(&[]);
    let class = |kind: Kind, evictable: bool| Class {
        kind,
        project: project.map(str::to_owned),
        evictable,
    };
    if folder == Some("cleaned") && project.is_some() && rest.len() == 1 {
        return Class {
            kind: Kind::Original,
            project: None,
            evictable: true,
        };
    }
    if folder == Some("effect-renders") {
        return class(Kind::Effects, false);
    }
    if folder == Some("effects")
        && project.is_some()
        && rest.len() == 2
        && rest.get(1) == Some(&"beneath.mp4")
    {
        return class(Kind::Derived, true);
    }
    if folder == Some("smooth") {
        return class(Kind::Derived, false);
    }
    if folder == Some("languages")
        && project.is_some()
        && rest.len() == 1
        && rest
            .first()
            .is_some_and(|name| crate::earlier_videos::retention::group(name).is_some())
    {
        return class(Kind::Original, true);
    }
    // Effect assets
    // include source images, fonts and code loaded by the renderer.
    class(
        match folder {
            Some("languages") => Kind::LanguageRenders,
            Some("effects" | "effect-stills" | "fonts") => Kind::EffectAssets,
            _ => Kind::ProjectMedia,
        },
        false,
    )
}

/// What a file at `relative` under Script mode's scripts is.
pub fn classify_scripts(relative: &str) -> Class {
    let parts: Vec<&str> = relative.split('/').collect();
    let originals = parts.get(1) == Some(&".originals");
    if parts.len() == 4 && originals && parts.get(2) != Some(&"read-here") {
        return Class {
            kind: Kind::Original,
            project: None,
            evictable: true,
        };
    }
    Class {
        kind: if originals && parts.get(2) == Some(&"read-here") {
            Kind::Original
        } else {
            Kind::CacheSupport
        },
        project: None,
        evictable: false,
    }
}

/// Only a script's `.originals/` is walked.
fn in_scripts_originals(relative: &str, folder: bool) -> bool {
    let parts: Vec<&str> = relative.split('/').collect();
    if folder {
        parts.len() == 1 || parts.get(1) == Some(&".originals")
    } else {
        parts.len() >= 3 && parts.get(1) == Some(&".originals")
    }
}

/// A root the ledger keeps, and how its files are told apart.
#[derive(Clone, Debug)]
pub struct Root {
    pub dir: PathBuf,
    pub classify: fn(&str) -> Class,
    /// Which folders are walked and which files kept; all when unset.
    pub enter: Option<fn(&str, bool) -> bool>,
}

/// Script mode's scripts in a data folder.
pub fn scripts_of(home: &Path) -> PathBuf {
    home.join("script").join("scripts")
}

/// The roots of a data folder: its cache, its media, and the recordings Script mode keeps.
pub fn roots_of(home: &Path, cache: &Path) -> Vec<Root> {
    vec![
        Root {
            dir: cache.to_path_buf(),
            classify: classify_cache,
            enter: None,
        },
        Root {
            dir: home.join("media"),
            classify: classify_media,
            enter: None,
        },
        Root {
            dir: scripts_of(home),
            classify: classify_scripts,
            enter: Some(in_scripts_originals),
        },
    ]
}

/// A cloud source's chunk folder under `<cache>/clean-chunks/`: 16 hex of its id's SHA-256.
pub fn clean_chunks_folder(source: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(source.as_bytes());
    crate::ids::hex_prefix(&digest, 8)
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Where a file here is, in a word a person reads.
pub fn area_of(cache: &Path, home: &Path, path: &str) -> String {
    let cache = text(cache);
    if let Some(relative) = path.strip_prefix(&format!("{cache}/")) {
        let mut parts = relative.split('/');
        let top = parts.next().unwrap_or("");
        let second = parts.next();
        if top == "cloud" {
            if let Some(second) = second {
                if relative
                    .get("cloud/".len()..)
                    .is_some_and(|rest| rest.contains('/'))
                {
                    return format!("cloud/{second}");
                }
            }
        }
        if is_key_folder(top) {
            return if second == Some("clean-chunks") {
                "clean-chunks".to_owned()
            } else {
                "previews".to_owned()
            };
        }
        return if top.is_empty() {
            "cache".to_owned()
        } else {
            top.to_owned()
        };
    }
    if path.starts_with(&format!("{}/", text(&scripts_of(home)))) {
        return "script copies".to_owned();
    }
    if let Some(relative) = path.strip_prefix(&format!("{}/", text(&home.join("media")))) {
        return match relative.split('/').nth(1) {
            Some("languages") => "language renders",
            Some("effects" | "effect-stills" | "fonts") => "effect assets",
            _ => "media",
        }
        .to_owned();
    }
    "other".to_owned()
}

/// Bytes by area of `entries`, each file once, the biggest first.
pub fn by_area<'a>(
    entries: impl IntoIterator<Item = &'a Entry>,
    cache: &Path,
    home: &Path,
) -> Vec<(String, u64)> {
    let mut areas: HashMap<String, u64> = HashMap::new();
    let mut seen = HashSet::new();
    for entry in entries {
        if !seen.insert(entry.room) {
            continue;
        }
        *areas.entry(area_of(cache, home, &entry.path)).or_default() += entry.bytes;
    }
    let mut out: Vec<(String, u64)> = areas.into_iter().collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

fn mtime_ms(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// A file's `(dev, ino)` and its disk.
pub fn file_id(meta: &std::fs::Metadata) -> ((u64, u64), u64) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ((meta.dev(), meta.ino()), meta.dev())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        ((0, 0), 0)
    }
}

fn entry_of(root: &Root, path: &Path, meta: &std::fs::Metadata) -> Entry {
    let path = text(path);
    let relative = path
        .get(text(&root.dir).len() + 1..)
        .unwrap_or("")
        .to_owned();
    let class = (root.classify)(&relative);
    let (file, disk) = file_id(meta);
    Entry {
        bytes: meta.len(),
        file,
        room: file,
        disk,
        kind: class.kind,
        at: mtime_ms(meta),
        owners: class.project.iter().cloned().collect(),
        project: class.project,
        evictable: class.evictable,
        path,
    }
}

/// Every file under `roots` (blocking: the blocking pool's), in a stable order.
pub fn walk(roots: &[Root]) -> Vec<Entry> {
    let mut out = Vec::new();
    for root in roots {
        let root_text = text(&root.dir);
        let mut stack = vec![root.dir.clone()];
        while let Some(at) = stack.pop() {
            let Ok(read) = std::fs::read_dir(&at) else {
                continue;
            };
            let mut names: Vec<std::ffi::OsString> =
                read.flatten().map(|entry| entry.file_name()).collect();
            names.sort();
            for name in names {
                let path = at.join(&name);
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                let relative = text(&path);
                let relative = relative.get(root_text.len() + 1..).unwrap_or("");
                if let Some(enter) = root.enter {
                    if !enter(relative, meta.is_dir()) {
                        continue;
                    }
                }
                if meta.is_dir() {
                    stack.push(path);
                } else if meta.is_file() {
                    out.push(entry_of(root, &path, &meta));
                }
            }
        }
    }
    out
}

/// Bytes by kind, each file once.
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct Totals {
    pub bytes: u64,
    pub files: u64,
    pub kinds: BTreeMap<Kind, u64>,
}

impl Totals {
    fn add(&mut self, entry: &Entry) {
        self.bytes += entry.bytes;
        self.files += 1;
        *self.kinds.entry(entry.kind).or_default() += entry.bytes;
    }
}

#[derive(Default)]
struct Inner {
    entries: HashMap<String, Entry>,
    /// Their order as walked (the cleaner takes files of equal age in this order).
    order: Vec<String>,
    roots: Vec<Root>,
    built_roots: Vec<PathBuf>,
    built_at: u64,
    twins: Twins,
}

/// Files that share their bytes with others (cache_cleanup/twins.rs).
#[derive(Clone, Debug, Default)]
pub struct Twins {
    /// Each file, and the one whose room it takes.
    pub of: HashMap<(u64, u64), (u64, u64)>,
    /// How many share that room.
    pub sharing: HashMap<(u64, u64), u64>,
}

impl Twins {
    pub fn new(of: HashMap<(u64, u64), (u64, u64)>) -> Self {
        let mut sharing = HashMap::new();
        for room in of.values() {
            *sharing.entry(*room).or_default() += 1;
        }
        Self { of, sharing }
    }

    /// Puts each of `entries` in the room it takes.
    pub fn place(&self, entries: &mut [Entry]) {
        for entry in entries {
            if let Some(room) = self.of.get(&entry.file) {
                entry.room = *room;
            }
        }
    }

    /// `file` removed: whether another still holds its bytes.
    pub fn let_go(&mut self, file: (u64, u64)) -> bool {
        let Some(room) = self.of.remove(&file) else {
            return false;
        };
        self.sharing.get_mut(&room).is_some_and(|left| {
            *left = left.saturating_sub(1);
            *left > 0
        })
    }
}

/// The ledger itself: one per server.
#[derive(Default)]
pub struct Ledger {
    inner: Mutex<Inner>,
}

impl Ledger {
    /// The roots it keeps.
    pub fn use_roots(&self, roots: Vec<Root>) {
        self.inner.lock().roots = roots;
    }

    pub fn roots(&self) -> Vec<Root> {
        self.inner.lock().roots.clone()
    }

    /// Every file, as last built and kept up since.
    pub fn replace(&self, entries: Vec<Entry>, at: u64) {
        let mut inner = self.inner.lock();
        inner.order = entries.iter().map(|entry| entry.path.clone()).collect();
        inner.entries = entries
            .into_iter()
            .map(|entry| (entry.path.clone(), entry))
            .collect();
        inner.built_roots = inner.roots.iter().map(|root| root.dir.clone()).collect();
        inner.built_at = at;
    }

    /// Built again from the disks (blocking).
    pub fn rebuild(&self) -> Vec<Entry> {
        let roots = self.roots();
        let mut entries = walk(&roots);
        {
            let inner = self.inner.lock();
            inner.twins.place(&mut entries);
            // Whose each file is, as the last pass worked out, stays until it's worked out again.
            for entry in &mut entries {
                if let Some(was) = inner.entries.get(&entry.path) {
                    if was.file == entry.file && entry.project.is_none() {
                        entry.owners.clone_from(&was.owners);
                    }
                }
            }
        }
        self.replace(entries.clone(), crate::files::now_ms());
        entries
    }

    /// Whether it keeps the files under `dir` for exactly its roots.
    pub fn covers(&self, dir: &Path) -> bool {
        let inner = self.inner.lock();
        let same = inner.roots.len() == inner.built_roots.len()
            && inner
                .roots
                .iter()
                .zip(&inner.built_roots)
                .all(|(root, built)| &root.dir == built);
        inner.built_at > 0 && same && inner.roots.iter().any(|root| root.dir == dir)
    }

    pub fn built_at(&self) -> u64 {
        self.inner.lock().built_at
    }

    /// Every file, in the order walked.
    pub fn all(&self) -> Vec<Entry> {
        let inner = self.inner.lock();
        inner
            .order
            .iter()
            .filter_map(|path| inner.entries.get(path).cloned())
            .collect()
    }

    pub(super) fn contains(&self, path: &str) -> bool {
        self.inner.lock().entries.contains_key(path)
    }

    pub fn get(&self, path: &str) -> Option<Entry> {
        self.inner.lock().entries.get(path).cloned()
    }

    pub fn twins(&self) -> Twins {
        self.inner.lock().twins.clone()
    }

    /// The files that share their bytes, as last found.
    pub fn set_twins(&self, twins: Twins) {
        let mut inner = self.inner.lock();
        for entry in inner.entries.values_mut() {
            entry.room = twins.of.get(&entry.file).copied().unwrap_or(entry.file);
        }
        inner.twins = twins;
    }

    /// Whose files are whose, as a pass worked out.
    pub fn set_owners(&self, files: &[Entry]) {
        let mut inner = self.inner.lock();
        for file in files {
            if let Some(entry) = inner.entries.get_mut(&file.path) {
                entry.owners.clone_from(&file.owners);
            }
        }
    }

    /// A file just written: counted now (blocking: a stat).
    pub fn note(&self, path: &Path) {
        let roots = self.roots();
        let shown = text(path);
        let Some(root) = roots
            .iter()
            .find(|root| shown.starts_with(&format!("{}/", text(&root.dir))))
        else {
            return;
        };
        let mut inner = self.inner.lock();
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => {
                let mut entry = entry_of(root, path, &meta);
                inner.twins.place(std::slice::from_mut(&mut entry));
                if let Some(was) = inner.entries.get(&shown) {
                    if was.file == entry.file && entry.project.is_none() {
                        entry.owners.clone_from(&was.owners);
                    }
                }
                if !inner.entries.contains_key(&shown) {
                    inner.order.push(shown.clone());
                }
                inner.entries.insert(shown, entry);
            }
            Ok(_) => {}
            Err(_) => {
                inner.entries.remove(&shown);
            }
        }
    }

    /// A file or a folder removed: it and everything under it.
    pub fn forget(&self, path: &str) {
        self.forget_many(std::iter::once(path), std::iter::empty());
    }

    pub(crate) fn forget_many<'a>(
        &self,
        paths: impl IntoIterator<Item = &'a str>,
        directories: impl IntoIterator<Item = &'a str>,
    ) {
        let mut inner = self.inner.lock();
        let mut prefixes: HashSet<String> = directories.into_iter().map(str::to_owned).collect();
        for path in paths {
            if inner.entries.remove(path).is_none()
                && (inner.roots.is_empty()
                    || inner.roots.iter().any(|root| {
                        let path = Path::new(path);
                        path.starts_with(&root.dir) || root.dir.starts_with(path)
                    }))
            {
                prefixes.insert(path.to_owned());
            }
        }
        if !prefixes.is_empty() {
            inner.entries.retain(|key, _| {
                !Path::new(key)
                    .ancestors()
                    .any(|at| at.to_str().is_some_and(|at| prefixes.contains(at)))
            });
        }
        let Inner { order, entries, .. } = &mut *inner;
        order.retain(|key| entries.contains_key(key));
    }

    /// The most the cleaner could free on `disk`; `None` when nothing is known of it.
    pub fn may_go(&self, disk: u64) -> Option<u64> {
        let inner = self.inner.lock();
        if inner.built_at == 0 {
            return None;
        }
        let ours = inner
            .roots
            .iter()
            .any(|root| std::fs::metadata(&root.dir).is_ok_and(|meta| file_id(&meta).1 == disk));
        if !ours {
            return None;
        }
        let mut seen = HashSet::new();
        Some(
            inner
                .entries
                .values()
                .filter(|entry| entry.evictable && entry.disk == disk && seen.insert(entry.room))
                .map(|entry| entry.bytes)
                .sum(),
        )
    }

    /// Each disk's bytes, each file once.
    pub fn disks(&self) -> BTreeMap<u64, Totals> {
        let inner = self.inner.lock();
        let mut out: BTreeMap<u64, Totals> = BTreeMap::new();
        let mut seen = HashSet::new();
        for entry in inner.entries.values() {
            if seen.insert(entry.room) {
                out.entry(entry.disk).or_default().add(entry);
            }
        }
        out
    }

    /// Each project's bytes ("" for files no project here uses).
    pub fn projects(&self) -> BTreeMap<String, Totals> {
        let inner = self.inner.lock();
        let mut out: BTreeMap<String, Totals> = BTreeMap::new();
        let mut seen = HashSet::new();
        for entry in inner.entries.values() {
            let owners: Vec<&str> = if entry.owners.is_empty() {
                vec![""]
            } else {
                entry.owners.iter().map(String::as_str).collect()
            };
            for owner in owners {
                if seen.insert((owner.to_owned(), entry.room)) {
                    out.entry(owner.to_owned()).or_default().add(entry);
                }
            }
        }
        out
    }

    /// "28.1 GB in 1200 files: original 2.2, proxy 4.9" for the log.
    pub fn summary(&self) -> String {
        let mut totals = Totals::default();
        for one in self.disks().values() {
            totals.bytes += one.bytes;
            totals.files += one.files;
            for (kind, bytes) in &one.kinds {
                *totals.kinds.entry(*kind).or_default() += bytes;
            }
        }
        let gb = |bytes: u64| format!("{:.1}", bytes as f64 / 1e9);
        let kinds: Vec<String> = KINDS
            .iter()
            .filter_map(|kind| {
                let bytes = totals.kinds.get(kind).copied().unwrap_or(0);
                (bytes >= 50_000_000).then(|| format!("{} {}", kind.name(), gb(bytes)))
            })
            .collect();
        format!(
            "{} GB in {} files{}",
            gb(totals.bytes),
            totals.files,
            edit_formats::list_note!(kinds, ", ", ": {}").unwrap_or_default()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_files_are_told_apart_as_ledger_ts_tells_them() {
        let class = |path: &str| {
            let class = classify_cache(path);
            (class.kind, class.project, class.evictable)
        };
        assert_eq!(
            class("cloud/originals/sha256/ab/x.mp4"),
            (Kind::Original, None, true)
        );
        assert_eq!(class("cloud/blocks/abc/0"), (Kind::Proxy, None, true));
        assert_eq!(class("cloud/tmp/x"), (Kind::Scratch, None, false));
        for path in [
            "clean-preview/p/watermark-temp/before.mp4",
            "clean-preview/p/8b6e0ac6-1abb-4cfc-bbb9-2ccd045acc3c/input.mp4",
        ] {
            assert_eq!(class(path), (Kind::Other, None, false));
        }
        assert_eq!(
            class("cloud/exports/p1/effect-a.mp4"),
            (Kind::Effects, Some("p1".into()), true)
        );
        assert_eq!(
            class("cloud/exports/playback/p2/x.mp4"),
            (Kind::Derived, Some("p2".into()), true)
        );
        assert_eq!(
            class("export-chunks/p3_part-10-20/0001.mp4"),
            (Kind::Chunks, Some("p3".into()), true)
        );
        assert_eq!(
            class("export-chunks/p3_playback/sound/1.m4a"),
            (Kind::Chunks, Some("p3".into()), true)
        );
        assert_eq!(
            class("export-chunks/p3/manifest-v2.json"),
            (Kind::CacheSupport, None, false)
        );
        assert_eq!(
            class("playback/p4.mp4"),
            (Kind::Derived, Some("p4".into()), true)
        );
        assert_eq!(
            class("ahead/p4.copy.mp4"),
            (Kind::Derived, Some("p4".into()), true)
        );
        assert_eq!(
            class("export-chunks/p4_youtube/a.mp4"),
            (Kind::Chunks, Some("p4".into()), true)
        );
        assert_eq!(
            class("0123456789abcdef/preview.mp4"),
            (Kind::Proxy, None, true)
        );
        assert_eq!(
            class("0123456789abcdef/transcript.json"),
            (Kind::Analysis, None, false)
        );
        assert_eq!(
            class("0123456789abcdef/clean-chunks/0.mp4"),
            (Kind::Clean, None, true)
        );
        assert_eq!(class("cleaned/x.mp4"), (Kind::Strips, None, false));
    }

    #[test]
    fn media_files_are_told_apart() {
        let class = |path: &str| {
            let class = classify_media(path);
            (class.kind, class.project, class.evictable)
        };
        assert_eq!(
            class("p1/drive/1AbCdEf/clip.mp4"),
            (Kind::Original, Some("p1".into()), true)
        );
        assert_eq!(
            class("drive/youtube/abcdef/clip.mp4"),
            (Kind::Original, None, true)
        );
        assert_eq!(
            class("p1/drive/abc/clip.mp4"),
            (Kind::ProjectMedia, Some("p1".into()), false)
        );
        assert_eq!(
            class("p1/cleaned/x (cleaned 1).mp4"),
            (Kind::Original, None, true)
        );
        assert_eq!(
            class("p1/effects/map/beneath.mp4"),
            (Kind::Derived, Some("p1".into()), true)
        );
        assert_eq!(
            class("p1/effect-renders/a.mov"),
            (Kind::Effects, Some("p1".into()), false)
        );
        assert_eq!(
            class("p1/upload.mp4"),
            (Kind::ProjectMedia, Some("p1".into()), false)
        );
        assert_eq!(
            classify_scripts("s1/.originals/abc/take.mov").kind,
            Kind::Original
        );
        assert!(!classify_scripts("s1/.originals/read-here/take.mov").evictable);
    }

    #[test]
    fn areas_and_the_ledger_count_each_file_once() {
        let home = tempfile::tempdir().unwrap();
        let cache = home.path().join("cache");
        std::fs::create_dir_all(cache.join("0123456789abcdef")).unwrap();
        std::fs::create_dir_all(cache.join("cloud/proxies")).unwrap();
        std::fs::write(cache.join("0123456789abcdef/preview.mp4"), vec![0u8; 100]).unwrap();
        std::fs::hard_link(
            cache.join("0123456789abcdef/preview.mp4"),
            cache.join("cloud/proxies/x.mp4"),
        )
        .unwrap();
        std::fs::create_dir_all(home.path().join("script/scripts/s1/words")).unwrap();
        std::fs::write(home.path().join("script/scripts/s1/words/a.json"), b"{}").unwrap();
        let ledger = Ledger::default();
        ledger.use_roots(roots_of(home.path(), &cache));
        assert!(!ledger.covers(&cache));
        let entries = ledger.rebuild();
        assert_eq!(entries.len(), 2, "the script's own words aren't walked");
        assert!(ledger.covers(&cache));
        assert_eq!(
            ledger.disks().values().map(|one| one.bytes).sum::<u64>(),
            100
        );
        let areas = by_area(&entries, &cache, home.path());
        assert_eq!(areas.len(), 1);
        assert!(ledger.summary().starts_with("0.0 GB in 1 files"));
        ledger.forget(&text(&cache.join("cloud")));
        assert_eq!(ledger.all().len(), 1);
        assert_eq!(
            area_of(
                &cache,
                home.path(),
                &text(&cache.join("cloud/proxies/x.mp4"))
            ),
            "cloud/proxies"
        );
        assert_eq!(clean_chunks_folder("drive:abc").len(), 16);
    }
}
