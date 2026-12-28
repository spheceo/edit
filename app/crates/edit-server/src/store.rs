//! Projects on disk plus the live revision every client and agent edits
//! against (apps/server/src/store.ts), with `edit_core` in-process: a save is
//! read, validated and written as the `Project` it is, never handed across a
//! JSON bridge.
//!
//! Files, shared with the Bun server so either can run on the same home:
//! - `projects/<id>.json`: the project, compact JSON as serde writes it.
//! - `projects/revs/<id>.json`: `{rev, hash}`, the revision that file is, so
//!   a page or agent plan from before a restart still matches what it read.
//!   A file that changed without its revision gets the next one. (The hash is
//!   this server's own; a file last written by the other server is one
//!   revision on when it's first read here, which only means a reload.)
//! - `projects/history/<id>/<ms>.json`: the file before a save, at most every
//!   10 minutes, the last 30 kept.
//! - `projects/deleted/<id>-<ms>.json`: a deleted project (and its chats),
//!   kept so a deletion can be undone by hand.
//! - `projects/changes/<id>.jsonl`: every change and the patch that undoes it
//!   (`changes.rs`).
//!
//! Every write of a project holds that project's write lock from reading the
//! revision it's based on to swapping in the new one, so a save can't land
//! between another's read and write; different projects save in parallel.
//! Callers run these on a blocking thread (`App::blocking`): they read and
//! write files.

use crate::fields::Fields as _;
use crate::keyed_locks::KeyedLocks;
use crate::ResultMessage;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use edit_core::{ClipContent, Creator, DriveFile, MediaKind, Project, Settings, Style};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::changes::Changes;
use crate::events::{Event, Events, ProjectChange};
use crate::files::{is_file, next_file_id, now_ms, write_atomic};

/// How often a project's previous version is kept, and how many are kept.
const HISTORY_EVERY_MS: u64 = 10 * 60 * 1000;
const HISTORY_KEEP: usize = 30;
/// The revision a project new to this machine starts at.
const FIRST_REV: u64 = 1;

/// A saved revision. Cheap to clone: the project and its text are shared.
#[derive(Clone)]
pub struct Live {
    pub rev: u64,
    pub project: Arc<Project>,
    /// The project as saved (compact JSON), answered as it is.
    pub json: Arc<str>,
}

/// Why a write didn't happen (store.ts `UpdateError`); callers word it.
#[derive(Debug)]
pub enum UpdateError {
    NotFound(String),
    /// The current revision isn't the one the change was made from.
    Conflict(String, Box<LiveRef>),
    Invalid(String),
    Refused(String),
}

/// The current revision, for a conflict's answer.
#[derive(Debug)]
pub struct LiveRef {
    pub rev: u64,
    pub json: Arc<str>,
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(why)
            | Self::Conflict(why, _)
            | Self::Invalid(why)
            | Self::Refused(why) => f.write_str(why),
        }
    }
}

/// A project's summary for Home (store.ts `summaryOf`), field for field.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    pub style: Style,
    pub modified_ms: u64,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub duration_frames: i64,
    pub clips: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub subtitles: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub footage_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drive: Option<DriveFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<Creator>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dev: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shown: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_used: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<usize>,
}

/// A project file's summary, kept by the file's size and modified time.
#[derive(Clone, Serialize, Deserialize)]
struct Cached {
    stamp: (u64, u64),
    summary: ProjectSummary,
    /// The files its clips play, and whether each is in the cloud too: whether they're here can change with the
    /// project's file as it was, so they're looked for once a run.
    media: Vec<(String, bool)>,
    #[serde(skip)]
    looked: bool,
}

/// `<home>/cache/summaries.json`: every project's summary as last read, so a start reads only the projects that changed
/// since (someone's edits are hundreds of files of a megabyte or two each).
#[derive(Serialize, Deserialize)]
struct KeptSummaries {
    /// `SUMMARY_VERSION` and the build that wrote it: another one's are read afresh.
    by: (u32, String),
    projects: HashMap<String, Cached>,
}

/// Raise when `summary_of` says something else of the same project (a release starts afresh by itself).
const SUMMARY_VERSION: u32 = 1;

/// A project's file whose summary isn't kept yet, or was of another version of it.
struct Unread {
    id: String,
    path: PathBuf,
    stamp: (u64, u64),
    modified_ms: u64,
}

/// How many project files are read at once for their summaries, on a computer with as many cores.
const READ_AT_ONCE: usize = 8;

/// What reading a project's file found.
enum Read {
    Missing,
    Problem(String),
    Found { project: Box<Project>, text: String },
}

pub struct Store {
    home: PathBuf,
    projects: Mutex<HashMap<String, Live>>,
    /// Each project's write lock (held from the revision read to the swap).
    writing: KeyedLocks<String, Mutex<()>>,
    summaries: Mutex<HashMap<String, Cached>>,
    /// Held while files are read for their summaries, so whoever asks meanwhile gets the same reading; whether the
    /// last run's were looked at.
    reading: Mutex<bool>,
    /// The project the UI opened last; agent tools default to it.
    active: Mutex<Option<String>>,
    pub events: Events,
    pub changes: Changes,
    /// Who's signed in and what they may work on (kinds.rs; accounts.rs sets it).
    pub signed: crate::kinds::Signed,
    /// Cloud projects' say over every write (cloud_projects.rs), once they're started.
    gate: std::sync::OnceLock<Arc<dyn WriteGate>>,
}

/// What a write asks of cloud projects (cloud_projects.rs): whether it may go now (asked before the project's write
/// lock: it may wait on the network, on a blocking thread), that it went, and that a project was made here. Origin
/// "cloud" is the cloud's own copy taken (`put`), which never asks.
pub trait WriteGate: Send + Sync {
    fn may_write(&self, id: &str, origin: &str) -> Result<(), String>;
    fn wrote(&self, id: &str, origin: &str);
    fn created(&self, id: &str);
}

impl Store {
    /// The store of `home` (made if it isn't there), its path made canonical.
    pub fn open(home: &Path) -> std::io::Result<Self> {
        Self::with_folders(home, true)
    }

    pub(crate) fn with_folders(home: &Path, create: bool) -> std::io::Result<Self> {
        if create {
            std::fs::create_dir_all(home.join("projects"))?;
            // A cache that can't be made isn't a server that can't start.
            if let Err(error) = std::fs::create_dir_all(home.join("cache")) {
                crate::diag::warn!("store", "the cache folder: {error}");
            }
        }
        let home = std::fs::canonicalize(home)?;
        Ok(Self {
            changes: Changes::new(&home),
            home,
            projects: Mutex::new(HashMap::new()),
            writing: Default::default(),
            summaries: Mutex::new(HashMap::new()),
            reading: Mutex::new(false),
            active: Mutex::new(None),
            events: Events::default(),
            signed: crate::kinds::Signed::default(),
            gate: std::sync::OnceLock::new(),
        })
    }

    /// Puts every write through `gate` from now on (the first one set stays).
    pub fn set_gate(&self, gate: Arc<dyn WriteGate>) {
        let _ = self.gate.set(gate);
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn cache_dir(&self) -> PathBuf {
        self.home.join("cache")
    }

    /// A preview belongs to one project. Follow a relocated cache, never
    /// a preview folder redirected to another project or elsewhere.
    pub(crate) fn clean_previews(&self, project: &str) -> Result<PathBuf, String> {
        crate::reject_if(!valid_id(project), "invalid project")?;
        let mut path = self.cache_dir().canonicalize().or_message()?;
        for part in ["clean-preview", project] {
            path.push(part);
            match path.symlink_metadata() {
                Ok(meta) if !meta.is_dir() => return Err("unsafe clean preview folder".to_owned()),
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
                _ => {}
            }
        }
        Ok(path)
    }

    /// Where media made for a project is kept (uploads, renders).
    pub fn uploads_dir(&self, project: &str) -> PathBuf {
        self.home.join("media").join(project)
    }

    fn path(&self, id: &str) -> PathBuf {
        self.home.join("projects").join(format!("{id}.json"))
    }

    pub(crate) fn unchanged_since(&self, id: &str, at_ms: u64) -> bool {
        valid_id(id)
            && self
                .path(id)
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .is_some_and(|at| at.as_millis() <= u128::from(at_ms))
    }

    fn rev_path(&self, id: &str) -> PathBuf {
        self.home
            .join("projects")
            .join("revs")
            .join(format!("{id}.json"))
    }

    /// The project's agent chat, kept beside it.
    pub fn chat_path(&self, id: &str) -> PathBuf {
        self.home.join("projects").join(format!("{id}.chat.json"))
    }

    fn lock_for(&self, id: &str) -> Arc<Mutex<()>> {
        self.writing.get(id)
    }

    /// The project if it's loaded already (never reads a file).
    pub fn cached(&self, id: &str) -> Option<Live> {
        self.projects.lock().get(id).cloned()
    }

    /// Loaded footage that names this proxy. Opening a project loads its body before reading its media.
    pub(crate) fn proxy_users(&self, key: &str) -> Vec<(String, edit_core::Media)> {
        let projects = self.projects.lock();
        projects
            .iter()
            .flat_map(|(id, live)| {
                live.project.media.iter().filter_map(move |media| {
                    let cloud = media.cloud.as_ref()?;
                    (cloud.original != key && cloud.proxy.as_deref() == Some(key))
                        .then(|| (id.clone(), media.clone()))
                })
            })
            .collect()
    }

    /// A cached read stays on this thread. Cold reads may wait for a writer,
    /// read a large file, validate it and build the saved JSON.
    pub(crate) async fn read_live(self: &Arc<Self>, id: &str) -> Result<Option<Live>, String> {
        if !valid_id(id) {
            return Ok(None);
        }
        if let Some(live) = self.cached(id) {
            return Ok(Some(live));
        }
        let store = Arc::clone(self);
        let id = id.to_owned();
        crate::blocking(move || store.get(&id)).await
    }

    pub(crate) async fn load(self: &Arc<Self>, id: &str) -> Option<Live> {
        self.read_live(id).await.unwrap_or_else(|error| {
            crate::diag::warn!("store", "reading {id}: {error}");
            None
        })
    }

    pub(crate) async fn require(self: &Arc<Self>, id: &str) -> Result<Live, String> {
        self.read_live(id)
            .await?
            .ok_or_else(|| "no such project".to_owned())
    }

    pub(crate) async fn list_async(self: &Arc<Self>) -> Vec<ProjectSummary> {
        let store = Arc::clone(self);
        crate::blocking_default(move || store.list()).await
    }

    pub(crate) async fn visible_async(self: &Arc<Self>) -> Vec<ProjectSummary> {
        let store = Arc::clone(self);
        crate::blocking_default(move || store.visible()).await
    }

    pub(crate) async fn resolve_async(
        self: &Arc<Self>,
        id: Option<&str>,
    ) -> Result<String, String> {
        if let Some(id) = id.filter(|id| !id.is_empty()) {
            return self.resolve_named(id, self.read_live(id).await?);
        }
        let store = Arc::clone(self);
        crate::blocking(move || store.resolve(None)).await?
    }

    fn resolve_named(&self, id: &str, live: Option<Live>) -> Result<String, String> {
        let live = live.ok_or_else(|| format!("no project {id}"))?;
        if let Some(why) = self.unavailable_of(&live.project) {
            return Err(why);
        }
        Ok(id.to_owned())
    }

    /// The project as saved now, loaded from its file the first time.
    pub fn get(&self, id: &str) -> Option<Live> {
        if !valid_id(id) {
            return None;
        }
        if let Some(live) = self.projects.lock().get(id) {
            return Some(live.clone());
        }
        let lock = self.lock_for(id);
        let _held = lock.lock();
        self.load_locked(id).ok().flatten()
    }

    /// The project (`Ok(Some)`), none (`Ok(None)`), or what's wrong with its
    /// file (which is left as it is). The caller holds `id`'s write lock.
    fn load_locked(&self, id: &str) -> Result<Option<Live>, String> {
        if let Some(live) = self.projects.lock().get(id) {
            return Ok(Some(live.clone()));
        }
        match self.read(id) {
            Read::Missing => Ok(None),
            Read::Problem(problem) => Err(problem),
            Read::Found { project, text } => {
                let json: Arc<str> = compact(&project)
                    .map_err(|error| format!("it can't be written: {error}"))?
                    .into();
                let live = Live {
                    rev: self.rev_on_disk(id, &text),
                    project: Arc::from(project),
                    json,
                };
                self.projects.lock().insert(id.to_owned(), live.clone());
                self.summaries.lock().remove(id);
                Ok(Some(live))
            }
        }
    }

    /// Project `id`'s file, parsed and validated (not kept), or why not.
    fn read(&self, id: &str) -> Read {
        let text = match std::fs::read_to_string(self.path(id)) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Read::Missing,
            Err(error) => return Read::Problem(format!("can't read it: {error}")),
        };
        let project = match parse(&text) {
            Ok(project) => project,
            Err(error) => return Read::Problem(format!("it can't be read: {error}")),
        };
        if let Err(error) = project.validate() {
            // A file holding another project says so, even when it doesn't validate either.
            if project.id != id {
                return Read::Problem(format!("its file holds project {}", project.id));
            }
            return Read::Problem(format!("it doesn't validate: {error}"));
        }
        if project.id != id {
            return Read::Problem(format!("its file holds project {}", project.id));
        }
        Read::Found {
            project: Box::new(project),
            text,
        }
    }

    /// The revision project `id`'s file `text` is: the one kept beside it, else the next.
    fn rev_on_disk(&self, id: &str, text: &str) -> u64 {
        let hash = file_hash(text);
        let kept = crate::files::optional_json::<Value>(self.rev_path(id));
        let rev = kept
            .as_ref()
            .and_then(|kept| kept.unsigned("rev"))
            .filter(|rev| *rev > 0);
        let same = kept.as_ref().and_then(|kept| kept.string("hash")) == Some(hash.as_str());
        match rev {
            Some(rev) if same => rev,
            _ => {
                let next = rev.map_or(FIRST_REV, |rev| rev.saturating_add(1));
                self.keep_rev(id, next, &hash);
                next
            }
        }
    }

    fn kept_rev(&self, id: &str) -> u64 {
        crate::files::optional_json::<Value>(self.rev_path(id))
            .and_then(|kept| kept.unsigned("rev"))
            .unwrap_or(0)
    }

    fn keep_rev(&self, id: &str, rev: u64, hash: &str) {
        let path = self.rev_path(id);
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| {
                write_atomic(
                    &path,
                    serde_json::json!({ "rev": rev, "hash": hash })
                        .to_string()
                        .as_bytes(),
                )
            });
        if let Err(error) = written {
            // The next start then gives the file a revision nobody holds: a reload, never a wrong match.
            crate::diag::warn!("store", "keeping {id}'s revision: {error}");
        }
    }

    /// Every project's summary, newest first, read without keeping the
    /// projects: an open one from memory, any other from its file, parsed
    /// once per version of the file.
    pub fn list(&self) -> Vec<ProjectSummary> {
        let dir = self.home.join("projects");
        let Ok(entries) = project_files(&dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut unread = Vec::new();
        for (id, path) in entries.flatten() {
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let modified = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .unwrap_or_default();
            let modified_ms = u64::try_from(modified.as_millis()).unwrap_or(u64::MAX);
            seen.insert(id.clone());
            let live = self.cached(&id);
            if let Some(live) = live {
                out.push(summary_of(&live.project, modified_ms).0);
                continue;
            }
            let stamp = (
                meta.len(),
                u64::try_from(modified.as_nanos()).unwrap_or(u64::MAX),
            );
            match self.kept_summary(&id, stamp) {
                Some(summary) => out.push(summary),
                None => unread.push(Unread {
                    id,
                    path,
                    stamp,
                    modified_ms,
                }),
            }
        }
        if !unread.is_empty() {
            out.extend(self.read_summaries(&unread));
        }
        self.summaries.lock().retain(|id, _| seen.contains(id));
        out.sort_by_key(|summary| std::cmp::Reverse(summary.modified_ms));
        out
    }

    fn kept_summary(&self, id: &str, stamp: (u64, u64)) -> Option<ProjectSummary> {
        self.summaries
            .lock()
            .get(id)
            .filter(|cached| cached.stamp == stamp && cached.looked)
            .map(|cached| cached.summary.clone())
    }

    fn summaries_path(&self) -> PathBuf {
        self.cache_dir().join("summaries.json")
    }

    /// Takes up the summaries the last run kept. One that can't be read is as if there were none.
    fn take_kept_summaries(&self) {
        let kept = crate::files::optional_json::<KeptSummaries>(self.summaries_path())
            .filter(|kept| kept.by == summaries_by());
        let mut summaries = self.summaries.lock();
        for (id, cached) in kept.map(|kept| kept.projects).unwrap_or_default() {
            summaries.entry(id).or_insert(cached);
        }
    }

    /// Keeps the summaries for the next run. A project that wouldn't open is tried again then.
    fn keep_summaries(&self) {
        let kept = KeptSummaries {
            by: summaries_by(),
            projects: self
                .summaries
                .lock()
                .iter()
                .filter(|(_, cached)| cached.summary.problem.is_none())
                .map(|(id, cached)| (id.clone(), cached.clone()))
                .collect(),
        };
        let written = serde_json::to_vec(&kept)
            .map_err(std::io::Error::other)
            .and_then(|bytes| write_atomic(&self.summaries_path(), &bytes));
        if let Err(error) = written {
            crate::diag::warn!("store", "keeping the summaries: {error}");
        }
    }

    /// The summaries of `unread`, read side by side. When Edit starts that's every project there is, and Home, its
    /// counts and the exports ask for them at the same moment: one after another, and once for each who asked, 200
    /// edits kept the list off the screen for most of a second.
    fn read_summaries(&self, unread: &[Unread]) -> Vec<ProjectSummary> {
        let mut taken = self.reading.lock();
        if !*taken {
            *taken = true;
            self.take_kept_summaries();
        }
        let next = AtomicUsize::new(0);
        let files_read = AtomicUsize::new(0);
        let read = Mutex::new(Vec::with_capacity(unread.len()));
        let work = || {
            while let Some(file) = unread.get(next.fetch_add(1, Ordering::Relaxed)) {
                let summary = match self.kept_summary(&file.id, file.stamp) {
                    Some(summary) => summary,
                    None => {
                        let before = self.summaries.lock().get(&file.id).cloned();
                        let cached = match before.filter(|before| before.stamp == file.stamp) {
                            Some(mut kept) => {
                                (kept.summary.missing, kept.summary.remote) = absent(&kept.media);
                                kept.looked = true;
                                kept
                            }
                            None => {
                                let Some((summary, media)) =
                                    self.read_summary(&file.id, &file.path, file.modified_ms)
                                else {
                                    continue;
                                };
                                files_read.fetch_add(1, Ordering::Relaxed);
                                Cached {
                                    stamp: file.stamp,
                                    summary,
                                    media,
                                    looked: true,
                                }
                            }
                        };
                        let summary = cached.summary.clone();
                        self.summaries.lock().insert(file.id.clone(), cached);
                        summary
                    }
                };
                read.lock().push(summary);
            }
        };
        let hands = std::thread::available_parallelism()
            .map_or(1, std::num::NonZero::get)
            .min(READ_AT_ONCE)
            .min(unread.len());
        std::thread::scope(|scope| {
            for _ in 1..hands {
                // One that can't start leaves its share to the others.
                let _ = std::thread::Builder::new().spawn_scoped(scope, work);
            }
            work();
        });
        if files_read.into_inner() > 0 {
            self.keep_summaries();
        }
        read.into_inner()
    }

    /// A project file's summary (shown, not hidden, when it won't open: it mustn't look deleted).
    fn read_summary(
        &self,
        id: &str,
        path: &Path,
        modified_ms: u64,
    ) -> Option<(ProjectSummary, Vec<(String, bool)>)> {
        match self.read(id) {
            Read::Missing => None,
            Read::Found { project, .. } => Some(summary_of(&project, modified_ms)),
            Read::Problem(problem) => {
                let name = crate::files::optional_json::<Value>(path)
                    .and_then(|value| value.owned_string("name"))
                    .unwrap_or_else(|| id.to_owned());
                let summary = ProjectSummary {
                    id: id.to_owned(),
                    name,
                    style: Style::Bodycam,
                    modified_ms,
                    width: 0,
                    height: 0,
                    fps: 0,
                    duration_frames: 0,
                    clips: 0,
                    problem: Some(problem),
                    subtitles: false,
                    footage_only: false,
                    drive: None,
                    created_by: None,
                    dev: false,
                    shown: false,
                    note: None,
                    channel: None,
                    script_source: None,
                    media_used: None,
                    missing: None,
                    remote: None,
                };
                Some((summary, Vec::new()))
            }
        }
    }

    /// The projects the signed-in person may work on (kinds.rs): what Home and the agent are shown.
    pub fn visible(&self) -> Vec<ProjectSummary> {
        let all = self.list();
        let who = self.signed.snapshot();
        if who.granted.is_none() {
            return all;
        }
        all.into_iter()
            .filter(|summary| {
                summary.problem.is_some()
                    || who.sees_edit(
                        &summary_shape(summary),
                        summary.created_by.as_ref().map(|by| by.sub.as_str()),
                    )
            })
            .collect()
    }

    /// `None` when the signed-in person may work on project `id` (or it isn't here); else why not.
    pub fn unavailable(&self, id: &str) -> Option<String> {
        self.unavailable_of(&self.get(id)?.project)
    }

    /// `unavailable` for a project already read.
    pub fn unavailable_of(&self, project: &Project) -> Option<String> {
        let who = self.signed.snapshot();
        let channel = project.channel.as_deref();
        let sub = project.created_by.as_ref().map(|by| by.sub.as_str());
        (!who.can_edit(channel, sub, || {
            crate::kinds::may_work(&shape_of(project), who.granted.as_deref())
        }))
        .then(|| crate::kinds::UNAVAILABLE.to_owned())
    }

    /// Whether someone is signed in whose grants can hide projects (not an admin, not signed out).
    pub fn restricted(&self) -> bool {
        self.signed.snapshot().granted.is_some()
    }

    /// A change the signed-in person may not make to a project (kinds.rs `refusal_of`).
    fn refusal(&self, before: &Project, after: &Project) -> Option<String> {
        let who = self.signed.snapshot();
        let given = who.granted.as_deref()?;
        let sub = before.created_by.as_ref().map(|by| by.sub.as_str());
        if !who.channel_allows(before.channel.as_deref(), "edit", sub)
            || !who.channel_allows(after.channel.as_deref(), "edit", sub)
        {
            return Some(crate::kinds::UNAVAILABLE.to_owned());
        }
        crate::kinds::refusal_of(&shape_of(before), &shape_of(after), Some(given))
    }

    /// A new project of `style`; `test`: one a person didn't start (`origin: "dev"`).
    pub fn create_as(
        &self,
        name: &str,
        style: Style,
        settings: Settings,
        test: bool,
    ) -> Result<Live, String> {
        let id = format!("p{}-{}", now_ms(), next_file_id());
        let trimmed = name.trim();
        let mut project = Project::new(
            id.clone(),
            if trimmed.is_empty() {
                "Untitled"
            } else {
                trimmed
            }
            .to_owned(),
            settings,
        );
        project.style = style;
        project.created_by = self.signed.creator();
        if test {
            project.origin = Some("dev".to_owned());
        }
        project.validate()?;
        let json = compact(&project)?;
        let lock = self.lock_for(&id);
        let held = lock.lock();
        self.write_file(&id, &json, FIRST_REV).or_message()?;
        let live = Live {
            rev: FIRST_REV,
            project: Arc::new(project),
            json: json.into(),
        };
        self.projects.lock().insert(id.clone(), live.clone());
        drop(held);
        if let Some(gate) = self.gate.get() {
            gate.created(&id);
        }
        Ok(live)
    }

    /// Moves a project (and its chats) to `projects/deleted/`, and what Edit
    /// rendered for it and can render again goes. False when there was none.
    pub fn delete(&self, id: &str) -> bool {
        if !valid_id(id) {
            return false;
        }
        let lock = self.lock_for(id);
        let _held = lock.lock();
        // A failed move must leave the chat, open project and file caches intact.
        let bin = self.home.join("projects").join("deleted");
        let stamp = now_ms();
        let dest = bin.join(format!("{id}-{stamp}.json"));
        if std::fs::create_dir_all(&bin).is_err()
            || !bin.symlink_metadata().is_ok_and(|meta| meta.is_dir())
            || dest.try_exists().unwrap_or(true)
            || !self
                .path(id)
                .symlink_metadata()
                .is_ok_and(|meta| meta.is_file())
            || std::fs::rename(self.path(id), &dest).is_err()
        {
            return false;
        }
        self.projects.lock().remove(id);
        self.summaries.lock().remove(id);
        {
            let mut active = self.active.lock();
            if active.as_deref() == Some(id) {
                *active = None;
            }
        }
        for made in ["smooth", "maps", "effect-renders"] {
            let dir = self.uploads_dir(id).join(made);
            if !crate::file_pins::pinned(&dir) {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
        // Its chat and its sub-agents' (`<id>~review.chat.json`).
        let mut chats = vec![id.to_owned()];
        if let Ok(names) = std::fs::read_dir(self.home.join("projects")) {
            for name in names.flatten() {
                let name = name.file_name().to_string_lossy().into_owned();
                if let Some(chat) = name.strip_suffix(".chat.json") {
                    if chat.starts_with(&format!("{id}~")) {
                        chats.push(chat.to_owned());
                    }
                }
            }
        }
        for chat in chats {
            let _ = std::fs::rename(
                self.chat_path(&chat),
                bin.join(format!("{chat}-{stamp}.chat.json")),
            );
        }
        true
    }

    /// Replaces the project if `base_rev` is current (`None`: whatever is
    /// current). `origin` lets clients skip their own echo.
    pub fn replace(
        &self,
        id: &str,
        base_rev: Option<u64>,
        mut project: Project,
        origin: &str,
    ) -> Result<Live, UpdateError> {
        if !valid_id(id) {
            return Err(UpdateError::NotFound("invalid project id".into()));
        }
        if let Some(gate) = self.gate.get() {
            gate.may_write(id, origin).map_err(UpdateError::Refused)?;
        }
        let lock = self.lock_for(id);
        let _held = lock.lock();
        let current = match self.load_locked(id) {
            Ok(Some(live)) => live,
            Ok(None) | Err(_) => return Err(UpdateError::NotFound(format!("no project {id}"))),
        };
        if let Some(base) = base_rev {
            if base != current.rev {
                return Err(conflict(&current));
            }
        }
        id.clone_into(&mut project.id);
        // A whole-project save cannot transfer authorship or claim an older project.
        project.created_by.clone_from(&current.project.created_by);
        // Whether it's a test project, and shown, is the server's: a whole project's save can't change it.
        keep_test_mark(&current.project, &mut project);
        // The house rules (house_rules.rs); a reserved name is read before Edit lays its own, and said after a bad save's own problem.
        let reserved =
            crate::house_rules::reserved_refusal(Some(&current.project), &project, origin);
        crate::house_rules::enforce(Some(&current.project), &mut project, &self.cache_dir());
        project.validate().map_err(UpdateError::Invalid)?;
        if let Some(reserved) = reserved {
            return Err(UpdateError::Refused(reserved));
        }
        if let Some(refused) = self.refusal(&current.project, &project) {
            return Err(UpdateError::Refused(refused));
        }
        let live = self.commit_locked(id, &current, project, origin)?;
        if let Some(gate) = self.gate.get() {
            gate.wrote(id, origin);
        }
        Ok(live)
    }

    /// Read-modify-write for the server's own edits and the agent's tools:
    /// `edit` changes a copy, all under the project's write lock, so nothing
    /// lands between the read and the write.
    pub fn update<T>(
        &self,
        id: &str,
        origin: &str,
        edit: impl FnOnce(&mut Project) -> Result<T, String>,
    ) -> Result<(Live, T), String> {
        crate::reject_if(!valid_id(id), "invalid project id")?;
        if let Some(gate) = self.gate.get() {
            gate.may_write(id, origin)?;
        }
        let lock = self.lock_for(id);
        let _held = lock.lock();
        let current = match self.load_locked(id) {
            Ok(Some(live)) => live,
            _ => return Err(format!("no project {id}")),
        };
        let mut project = (*current.project).clone();
        let value = edit(&mut project)?;
        id.clone_into(&mut project.id);
        project.created_by.clone_from(&current.project.created_by);
        if let Some(reserved) =
            crate::house_rules::reserved_refusal(Some(&current.project), &project, origin)
        {
            return Err(reserved);
        }
        crate::house_rules::enforce(Some(&current.project), &mut project, &self.cache_dir());
        project.validate().map_err(|why| {
            let hint = overlap_hint(&current.project, &project, &why).unwrap_or_default();
            format!("{why}{hint}")
        })?;
        if let Some(refused) = self.refusal(&current.project, &project) {
            return Err(refused);
        }
        match self.commit_locked(id, &current, project, origin) {
            Ok(live) => {
                if let Some(gate) = self.gate.get() {
                    gate.wrote(id, origin);
                }
                Ok((live, value))
            }
            Err(UpdateError::NotFound(_)) => Err("project was deleted while editing".to_owned()),
            Err(UpdateError::Conflict(..)) => {
                Err("project changed while editing; retry".to_owned())
            }
            Err(other) => Err(other.to_string()),
        }
    }

    /// Saves `project` as the revision after `current` (every write ends
    /// here). The caller holds `id`'s write lock and validated `project`.
    fn commit_locked(
        &self,
        id: &str,
        current: &Live,
        project: Project,
        origin: &str,
    ) -> Result<Live, UpdateError> {
        // Another writer may have landed since `current` was read (one that didn't take the lock: none do).
        match self.projects.lock().get(id) {
            None => return Err(UpdateError::NotFound(format!("no project {id}"))),
            Some(now) if now.rev != current.rev => return Err(conflict(now)),
            Some(_) => {}
        }
        let json = compact(&project).map_err(UpdateError::Invalid)?;
        let rev = current
            .rev
            .checked_add(1)
            .ok_or_else(|| UpdateError::Invalid("project revision overflow".to_owned()))?;
        self.write_file(id, &json, rev)
            .map_err(|error| UpdateError::Invalid(error.to_string()))?;
        let live = Live {
            rev,
            project: Arc::new(project),
            json: json.into(),
        };
        self.projects.lock().insert(id.to_owned(), live.clone());
        self.changes.record(id, current, &live, origin);
        self.events.emit(Event::project(ProjectChange {
            id: id.to_owned(),
            origin: origin.to_owned(),
            before: current.clone(),
            after: live.clone(),
        }));
        Ok(live)
    }

    /// Writes a project file (compact JSON), its history first and its revision after.
    fn write_file(&self, id: &str, text: &str, rev: u64) -> std::io::Result<()> {
        let path = self.path(id);
        // A bad save (a bug, an agent gone wrong) can always be walked back.
        if let Err(error) = self.keep_history(id, &path) {
            crate::diag::warn!("store", "keeping history for {id}: {error}");
        }
        write_atomic(&path, text.as_bytes())?;
        // After the file: a crash between the two leaves a hash that doesn't match, so the next start counts on past it.
        self.keep_rev(id, rev, &file_hash(text));
        Ok(())
    }

    /// Copies the saved file to `projects/history/<id>/` before it's replaced,
    /// at most every HISTORY_EVERY_MS, keeping the last HISTORY_KEEP.
    fn keep_history(&self, id: &str, path: &Path) -> std::io::Result<()> {
        if !is_file(path) {
            return Ok(());
        }
        let dir = self.home.join("projects").join("history").join(id);
        std::fs::create_dir_all(&dir)?;
        let mut kept: Vec<(u64, PathBuf)> = std::fs::read_dir(&dir)?
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                let stem = path.file_stem()?.to_str()?.parse::<u64>().ok()?;
                Some((stem, path))
            })
            .collect();
        kept.sort();
        let now = now_ms();
        if kept
            .last()
            .is_some_and(|(last, _)| now.saturating_sub(*last) < HISTORY_EVERY_MS)
        {
            return Ok(());
        }
        std::fs::copy(path, dir.join(format!("{now}.json")))?;
        let total = kept.len() + 1;
        for (_, old) in kept.iter().take(total.saturating_sub(HISTORY_KEEP)) {
            let _ = std::fs::remove_file(old);
        }
        Ok(())
    }

    /// Takes `project` as another copy has it (the cloud's, a restore): saved
    /// over this machine's copy, or as a new project.
    pub fn put(&self, project: Project, origin: &str) -> Result<Live, String> {
        let id = project.id.clone();
        if !valid_id(&id) {
            return Err(format!("not a project id: {id:?}"));
        }
        project.validate()?;
        let lock = self.lock_for(&id);
        let _held = lock.lock();
        match self.load_locked(&id) {
            Err(problem) => Err(format!("this machine's copy of {id} won't load: {problem}")),
            Ok(Some(current)) => self
                .commit_locked(&id, &current, project, origin)
                .or_message(),
            Ok(None) => {
                let json = compact(&project)?;
                // Past any revision a project of this id had here before.
                let rev = self
                    .kept_rev(&id)
                    .checked_add(1)
                    .ok_or("project revision overflow")?;
                self.write_file(&id, &json, rev).or_message()?;
                let live = Live {
                    rev,
                    project: Arc::new(project),
                    json: json.into(),
                };
                self.projects.lock().insert(id, live.clone());
                Ok(live)
            }
        }
    }

    pub fn set_active(&self, id: &str) {
        *self.active.lock() = Some(id.to_owned());
    }

    /// An explicit id, else the project the UI has open, else the most recent.
    pub fn resolve(&self, id: Option<&str>) -> Result<String, String> {
        if let Some(id) = id.filter(|id| !id.is_empty()) {
            return self.resolve_named(id, self.get(id));
        }
        let active = self.active.lock().clone();
        if let Some(active) = active.filter(|active| self.unavailable(active).is_none()) {
            return Ok(active);
        }
        self.visible()
            .into_iter()
            .next()
            .map(|summary| summary.id)
            .ok_or_else(|| "no projects yet; create one in the UI first".to_owned())
    }
}

fn conflict(current: &Live) -> UpdateError {
    UpdateError::Conflict(
        format!("revision conflict: current {}", current.rev),
        Box::new(LiveRef {
            rev: current.rev,
            json: Arc::clone(&current.json),
        }),
    )
}

/// Chat histories and teaching drafts live beside edits. Listing can skip
/// unreadable entries. Cleanup must stop if any possible edit is unknown.
pub(crate) fn project_files(
    dir: &Path,
) -> std::io::Result<impl Iterator<Item = std::io::Result<(String, PathBuf)>>> {
    let files = std::fs::read_dir(dir)?;
    Ok(files.filter_map(|entry| {
        let path = match entry {
            Ok(file) => file.path(),
            Err(error) => return Some(Err(error)),
        };
        if path.extension()? != "json" {
            return None;
        }
        match path.file_stem().and_then(|s| s.to_str()) {
            Some(id) if valid_id(id) => Some(Ok((id.to_owned(), path))),
            Some(id) if id.ends_with(".chat") || id.ends_with(".draft") => None,
            _ => Some(Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "unrecognized project file",
            ))),
        }
    }))
}

/// Storage needs the media list and which items still play. Skip clip
/// settings and keyframes, which dominate long edits.
#[derive(Deserialize)]
pub(crate) struct ProjectMedia {
    #[serde(default)]
    pub local_media: bool,
    #[serde(default)]
    pub media: Vec<Value>,
    #[serde(default)]
    clips: Vec<ClipMedia>,
}

#[derive(Deserialize)]
struct ClipMedia {
    media: Option<String>,
}

impl ProjectMedia {
    pub(crate) fn playing(&self) -> HashSet<&str> {
        self.clips
            .iter()
            .filter_map(|c| c.media.as_deref())
            .collect()
    }
}

/// Check all media, even off the timeline, without opening every project
/// in the editor. Reuse only the paths during one export cleanup pass.
#[derive(Default)]
pub(crate) struct SavedMedia(HashMap<String, MediaPaths>);

struct MediaPaths {
    stamp: (u64, std::time::SystemTime),
    paths: Vec<String>,
}

impl SavedMedia {
    pub(crate) fn unused(&mut self, store: &Store, owner: &str, file: &str) -> Option<bool> {
        let mut found = false;
        for entry in project_files(&store.home.join("projects")).ok()? {
            let (id, path) = entry.ok()?;
            found |= id == owner;
            let meta = std::fs::symlink_metadata(path).ok()?;
            if !meta.is_file() {
                return None;
            }
            let stamp = (meta.len(), meta.modified().ok()?);
            if self.0.get(&id).is_none_or(|saved| saved.stamp != stamp) {
                let Read::Found { project, .. } = store.read(&id) else {
                    return None;
                };
                let paths = project.media.into_iter().map(|m| m.path).collect();
                self.0.insert(id.clone(), MediaPaths { stamp, paths });
            }
            if self
                .0
                .get(&id)?
                .paths
                .iter()
                .any(|p| p.eq_ignore_ascii_case(file))
                || store.cached(&id).is_some_and(|p| {
                    p.project
                        .media
                        .iter()
                        .any(|m| m.path.eq_ignore_ascii_case(file))
                })
            {
                return Some(false);
            }
        }
        Some(found)
    }
}

/// A project id as files are named by it.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// The project as the store writes it: compact, serde's order.
pub fn compact(project: &Project) -> Result<String, String> {
    serde_json::to_string(project).or_message()
}

/// A project's text as serde reads it. The Bun server writes JS's negative
/// zero as `-0`, which serde reads as a float an integer field refuses: then
/// every such `-0` is read as `0` (as the addon's `project.rs` does).
pub fn parse(text: &str) -> Result<Project, String> {
    match serde_json::from_str(text) {
        Ok(project) => Ok(project),
        Err(error) => match zero_negative_zeros(text) {
            Some(zeroed) => serde_json::from_str(&zeroed).map_err(|_| error.to_string()),
            None => Err(error.to_string()),
        },
    }
}

/// `json` with each `-0` number (outside strings) written as `0`, if it has any.
fn zero_negative_zeros(json: &str) -> Option<String> {
    let bytes = json.as_bytes();
    let mut out = String::with_capacity(json.len());
    let (mut last, mut at, mut changed) = (0, 0, false);
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'"' => {
                at += 1;
                while let Some(&inner) = bytes.get(at) {
                    if inner == b'"' {
                        break;
                    }
                    at += if inner == b'\\' { 2 } else { 1 };
                }
                at += 1;
            }
            b'-' if bytes.get(at + 1) == Some(&b'0')
                && !matches!(bytes.get(at + 2), Some(b'0'..=b'9' | b'.' | b'e' | b'E')) =>
            {
                out.push_str(json.get(last..at)?);
                out.push('0');
                at += 2;
                last = at;
                changed = true;
            }
            _ => at += 1,
        }
    }
    if !changed {
        return None;
    }
    out.push_str(json.get(last..)?);
    Some(out)
}

/// A project file's hash, for the revision kept beside it (not a secret).
fn file_hash(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let mut value: u64 = 0;
    for byte in digest.iter().take(8) {
        value = (value << 8) | u64::from(*byte);
    }
    format!("s{}", to_base36(value))
}

fn to_base36(mut value: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    loop {
        out.push(
            DIGITS
                .get(usize::try_from(value % 36).unwrap_or(0))
                .copied()
                .unwrap_or(b'0'),
        );
        value /= 36;
        if value == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// `next` marked a test project (and shown) as `current` is, and its footage's place as chosen.
fn keep_test_mark(current: &Project, next: &mut Project) {
    next.origin.clone_from(&current.origin);
    next.shown = current.shown;
    if current.local_media {
        next.local_media = true;
    }
}

/// The media a clip plays, by id.
fn clip_media(clip: &edit_core::Clip) -> Option<&str> {
    match &clip.content {
        ClipContent::Waveform { media, .. } => media.as_deref(),
        _ => clip.media_id(),
    }
}

/// Classify summaries, permissions and subtitle work identically. Only
/// media clips from a video count as footage. A waveform can refer to
/// that file without itself being footage.
pub fn shape_of(project: &Project) -> crate::kinds::Shape {
    let video: HashSet<_> = project
        .media
        .iter()
        .filter(|m| m.kind == MediaKind::Video)
        .map(|m| m.id.as_str())
        .collect();
    let mut subtitles = false;
    for clip in &project.clips {
        if clip
            .name
            .as_deref()
            .is_some_and(|name| name.starts_with(crate::people::SUBTITLE_PREFIX))
        {
            subtitles = true;
        } else if !clip.media_id().is_some_and(|id| video.contains(id)) {
            return crate::kinds::Shape {
                style: project.style,
                subtitles: false,
                footage_only: false,
                channel: project.channel.clone(),
            };
        }
    }
    crate::kinds::Shape {
        style: project.style,
        subtitles,
        footage_only: !subtitles,
        channel: project.channel.clone(),
    }
}

/// A summary's shape.
pub fn summary_shape(summary: &ProjectSummary) -> crate::kinds::Shape {
    crate::kinds::Shape {
        style: summary.style,
        subtitles: summary.subtitles,
        footage_only: summary.footage_only,
        channel: summary.channel.clone(),
    }
}

fn summaries_by() -> (u32, String) {
    (SUMMARY_VERSION, crate::config::current_build().to_owned())
}

/// How many of `media` aren't on this computer: nowhere else, and in the cloud.
fn absent(media: &[(String, bool)]) -> (Option<usize>, Option<usize>) {
    let (mut missing, mut remote) = (0, 0);
    for (path, cloud) in media {
        if !crate::drives::present_blocking(Path::new(path)).is_ok_and(|here| !here) {
            continue;
        }
        if *cloud {
            remote += 1;
        } else {
            missing += 1;
        }
    }
    (
        (missing > 0).then_some(missing),
        (remote > 0).then_some(remote),
    )
}

/// A project's summary, and the files its clips play (`Cached::media`).
fn summary_of(project: &Project, modified_ms: u64) -> (ProjectSummary, Vec<(String, bool)>) {
    let crate::kinds::Shape {
        subtitles,
        footage_only,
        ..
    } = shape_of(project);
    let used: HashSet<&str> = project.clips.iter().filter_map(clip_media).collect();
    let media: Vec<(String, bool)> = project
        .media
        .iter()
        .filter(|media| used.contains(media.id.as_str()))
        .map(|media| (media.path.clone(), media.cloud.is_some()))
        .collect();
    let (missing, remote) = absent(&media);
    let dev = project.origin.as_deref() == Some("dev");
    let summary = ProjectSummary {
        id: project.id.clone(),
        name: project.name.clone(),
        style: project.style,
        modified_ms,
        width: project.settings.width,
        height: project.settings.height,
        fps: project.settings.fps,
        duration_frames: project.duration(),
        clips: project.clips.len(),
        problem: None,
        subtitles,
        footage_only,
        drive: project.drive.clone(),
        created_by: project.created_by.clone(),
        dev,
        shown: dev && project.shown,
        note: project.note.clone().filter(|note| !note.is_empty()),
        channel: project
            .channel
            .clone()
            .filter(|channel| !channel.is_empty()),
        script_source: project
            .script
            .as_ref()
            .and_then(|script| script.source.clone())
            .filter(|source| !source.is_empty()),
        media_used: (!media.is_empty()).then_some(media.len()),
        missing,
        remote,
    };
    (summary, media)
}

/// Point an overlapping edit at a free lane, excluding the main picture,
/// subtitles and locked lanes. Suggest moving the changed clip.
fn overlap_hint(before: &Project, after: &Project, why: &str) -> Option<String> {
    let (ids, _) = why
        .strip_prefix("clips ")?
        .split_once(" overlap on track ")?;
    let (a, b) = ids.split_once(" and ")?;
    let (a, b) = (after.clip(a)?, after.clip(b)?);
    let moved = |clip: &edit_core::Clip| {
        before.clip(&clip.id).is_none_or(|prev| {
            prev.track != clip.track || prev.start != clip.start || prev.duration != clip.duration
        })
    };
    let clip = if moved(a) && !moved(b) { a } else { b };
    let kind = after.track(&clip.track)?.kind;
    let video = kind == edit_core::TrackKind::Video;
    let free = after
        .tracks
        .iter()
        .filter(|t| t.kind == kind && !t.subtitles && !t.locked)
        .skip(usize::from(video))
        .find(|t| {
            !after.clips.iter().any(|other| {
                other.id != clip.id
                    && other.track == t.id
                    && other.start < clip.end()
                    && clip.start < other.end()
            })
        });
    Some(match free {
        Some(t) => format!(
            r#" (track {}, {}, is free there: {{"track": "{}"}} on {})"#,
            t.id,
            after.track_label(&t.id)?,
            t.id,
            clip.id
        ),
        None => format!(
            r#" (no {} track is free there: update_clip {} {{"track": "new"}} puts it on one of its own)"#,
            if video { "video" } else { "audio" },
            clip.id
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn permissions_and_subtitle_work_use_the_same_project_shape() {
        let mut project = Project::new("p".into(), "Review".into(), Settings::default());
        let check = |project: &Project, subtitles, footage| {
            let shape = shape_of(project);
            let (summary, _) = summary_of(project, 1);
            assert_eq!((shape.subtitles, shape.footage_only), (subtitles, footage));
            assert_eq!(
                (summary.subtitles, summary.footage_only),
                (subtitles, footage)
            );
            assert_eq!(crate::subtitles::is_subtitled(project), subtitles);
        };
        check(&project, false, true);
        project.media.push(
            serde_json::from_value(
                json!({"id":"m","name":"Clip","kind":"video","path":"clip.mp4","duration":5}),
            )
            .unwrap(),
        );
        for kind in ["video", "audio"] {
            project.clips.push(serde_json::from_value(json!({"id":kind,"track":"v1","type":kind,"start":0,"duration":50,"media":"m","source_in":0})).unwrap());
        }
        check(&project, false, true);
        let mut caption: edit_core::Clip = serde_json::from_value(
            json!({"id":"c","track":"v2","type":"text","text":"Hello","start":0,"duration":50}),
        )
        .unwrap();
        caption.name = Some("Subtitle · Officer".into());
        project.clips.push(caption);
        check(&project, true, false);
        project.clip_mut("c").unwrap().name = Some("Title".into());
        check(&project, false, false);
        project.clips.pop();
        project.media_mut("m").unwrap().kind = MediaKind::Audio;
        check(&project, false, false);
    }

    #[tokio::test]
    async fn a_cold_project_waits_for_its_writer_without_blocking_other_requests() {
        let home = tempfile::tempdir().unwrap();
        let project = Project::new("cold".into(), "Test".into(), Settings::default());
        Store::open(home.path())
            .unwrap()
            .put(project, "test")
            .unwrap();
        let store = Arc::new(Store::open(home.path()).unwrap());
        let lock = store.lock_for("cold");
        let (ready, held) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            let _held = lock.lock();
            ready.send(()).unwrap();
            // Break a deadlock if the first read blocks this single-thread runtime.
            wait.recv_timeout(std::time::Duration::from_secs(3)).is_ok()
        });
        held.await.unwrap();
        let (opened, _) = tokio::join!(
            biased;
            store.load("cold"),
            async { let _ = release.send(()); }
        );
        assert!(
            writer.join().unwrap(),
            "a cold read blocked the request thread"
        );
        let first = opened.expect("cold project");
        let second = store.load("cold").await.expect("cached project");
        assert!(Arc::ptr_eq(&first.project, &second.project));
        assert!(store.load("../cold").await.is_none());
        assert!(store.load("absent").await.is_none());
    }

    #[test]
    fn everyone_asking_at_once_gets_every_project_from_one_reading() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::open(home.path()).unwrap();
        for n in 0..40 {
            let project = Project::new(format!("p-{n}"), format!("Cut {n}"), Settings::default());
            store.put(project, "test").unwrap();
        }
        drop(store);

        let store = Store::open(home.path()).unwrap();
        std::fs::write(home.path().join("projects/p-7.json"), "not a project").unwrap();
        let ids = |list: &[ProjectSummary]| {
            let mut ids: Vec<String> = list.iter().map(|one| one.id.clone()).collect();
            ids.sort();
            ids
        };
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let list = store.list();
                    assert_eq!(ids(&list).len(), 40);
                    assert!(list
                        .windows(2)
                        .all(|two| two[0].modified_ms >= two[1].modified_ms));
                    let broken = list.iter().find(|one| one.id == "p-7").unwrap();
                    assert!(broken.problem.is_some());
                });
            }
        });
        // What changed since is read again, and what's gone isn't listed.
        std::fs::remove_file(home.path().join("projects/p-3.json")).unwrap();
        let mut saved = (*store.get("p-5").unwrap().project).clone();
        saved.name = "A longer name than it had".into();
        store.replace("p-5", None, saved, "test").unwrap();
        let list = store.list();
        assert_eq!(ids(&list).len(), 39);
        assert!(list
            .iter()
            .any(|one| one.name == "A longer name than it had"));
    }

    #[test]
    fn the_next_start_reads_only_what_changed_and_looks_for_the_footage_again() {
        let home = tempfile::tempdir().unwrap();
        let projects = home.path().join("projects");
        let footage = home.path().join("clip.mp4");
        std::fs::create_dir_all(&projects).unwrap();
        for id in ["same", "changed", "broken"] {
            let mut project = json!({"version":1,"id":id,"name":"Before","settings":{"width":1280,"height":720,"fps":30},"next_id":9,
                "tracks":[{"id":"v1","kind":"video"}],
                "media":[{"id":"m","name":"clip","path":footage,"kind":"video","duration":120,"width":1280,"height":720,"fps":30,"has_audio":false}],
                "clips":[{"id":"c","type":"video","media":"m","track":"v1","start":0,"duration":30,"source_in":0,"color":"blue","fade_in":0,"fade_out":0,"keyframes":{}}]});
            if id == "broken" {
                project = json!({"id": id});
            }
            std::fs::write(projects.join(format!("{id}.json")), project.to_string()).unwrap();
        }
        let listed = || {
            let list = Store::open(home.path()).unwrap().list();
            move |id: &str| list.iter().find(|one| one.id == id).unwrap().clone()
        };
        let first = listed();
        assert_eq!((first("same").missing, first("same").clips), (Some(1), 1));
        assert!(first("broken").problem.is_some());

        // The same size and date: taken for the file it was, without opening it.
        let same = projects.join("same.json");
        let was = std::fs::metadata(&same).unwrap();
        std::fs::write(&same, "x".repeat(usize::try_from(was.len()).unwrap())).unwrap();
        std::fs::File::options()
            .append(true)
            .open(&same)
            .unwrap()
            .set_modified(was.modified().unwrap())
            .unwrap();
        let changed = projects.join("changed.json");
        let text = std::fs::read_to_string(&changed).unwrap();
        std::fs::write(&changed, text.replace("Before", "Afterwards")).unwrap();
        std::fs::write(&footage, "here now").unwrap();
        let second = listed();
        assert_eq!(second("same").name, "Before");
        assert_eq!(
            (second("same").missing, second("same").media_used),
            (None, Some(1))
        );
        assert_eq!(second("changed").name, "Afterwards");
        assert!(second("broken").problem.is_some());

        // Kept summaries that can't be read are as if there were none.
        std::fs::write(home.path().join("cache/summaries.json"), "{").unwrap();
        let third = listed();
        assert!(third("same").problem.is_some());
        assert_eq!(third("changed").name, "Afterwards");
    }

    #[tokio::test]
    async fn visibility_applies_to_cached_edits_and_survives_another_person_saving() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::open(home.path()).unwrap();
        let person = |sub: &str| Creator {
            sub: sub.into(),
            name: "Same name".into(),
            picture: None,
        };
        for id in ["mine", "other", "old"] {
            let mut project = Project::new(id.into(), "Cut".into(), Settings::default());
            project.channel = Some("ted".into());
            project.created_by = (id != "old").then(|| person(id));
            store.put(project, "test").unwrap();
        }
        let mut saved = (*store.get("other").unwrap().project).clone();
        saved.created_by = Some(person("mine"));
        store.replace("other", None, saved, "test").unwrap();
        drop(store);

        let store = Arc::new(Store::open(home.path()).unwrap());
        let perms = ["channel.ted", "own.ted.edit"].map(String::from);
        store.signed.set(Some(perms.into()), Some(person("mine")));
        assert_eq!(
            store
                .visible()
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            ["mine"]
        );
        assert!(store.unavailable("mine").is_none());
        assert_eq!(
            store.resolve_async(Some("mine")).await.as_deref(),
            Ok("mine")
        );
        assert_eq!(store.visible_async().await.len(), 1);
        store.set_active("other");
        assert_eq!(store.resolve_async(None).await.as_deref(), Ok("mine"));
        for hidden in ["other", "old"] {
            assert!(store.unavailable(hidden).is_some());
            assert_eq!(
                store.resolve_async(Some(hidden)).await,
                Err(crate::kinds::UNAVAILABLE.to_owned())
            );
            assert!(store.update(hidden, "test", |_| Ok(())).is_err());
        }
        store.signed.set(
            Some(["channel.ted".to_owned()].into()),
            Some(person("mine")),
        );
        assert_eq!(store.visible().len(), 3);
        assert_eq!(
            store.resolve_async(Some("other")).await.as_deref(),
            Ok("other")
        );
        store.signed.set(None, None);
        assert_eq!(store.visible_async().await.len(), 3);
    }

    #[test]
    fn failed_delete_keeps_the_open_project_chat_and_renders() {
        let house = tempfile::tempdir().unwrap();
        let store = Store::open(house.path()).unwrap();
        let live = store
            .put(
                Project::new("p".into(), "cut".into(), Settings::default()),
                "test",
            )
            .unwrap();
        let made = store.uploads_dir("p").join("smooth");
        std::fs::create_dir_all(&made).unwrap();
        std::fs::write(store.chat_path("p"), "chat").unwrap();
        std::fs::write(house.path().join("projects/deleted"), "not a directory").unwrap();
        assert!(!store.delete("p"));
        assert_eq!(store.cached("p").unwrap().rev, live.rev);
        assert!(store.path("p").is_file() && store.chat_path("p").is_file() && made.is_dir());
    }

    #[test]
    fn recovery_after_project_write_before_revision_never_accepts_a_stale_editor() {
        let house = tempfile::tempdir().unwrap();
        let project = Project::new("p".into(), "cut".into(), Settings::default());
        let store = Store::open(house.path()).unwrap();
        let live = store.put(project.clone(), "test").unwrap();
        let mut newer = project.clone();
        newer.name = "changed".into();
        write_atomic(&store.path("p"), compact(&newer).unwrap().as_bytes()).unwrap();
        drop(store);
        let reopened = Store::open(house.path()).unwrap();
        assert!(matches!(
            reopened.replace("p", Some(live.rev), project, "test"),
            Err(UpdateError::Conflict(..))
        ));
        let saved = reopened.get("p").unwrap();
        assert_eq!(saved.rev, live.rev + 1);
        assert_eq!(saved.project.name, "changed");
        assert_eq!(
            Store::open(house.path()).unwrap().get("p").unwrap().rev,
            saved.rev
        );
    }

    #[test]
    fn overlap_suggests_only_a_free_lane_for_the_changed_clip() {
        let mut before = Project::new("p".into(), "case".into(), Settings::default());
        for (id, start) in [("left", 0), ("right", 30)] {
            before.clips.push(
                crate::script_layout::clip(serde_json::json!({
                    "type":"solid","id":id,"start":start,"duration":30,"track":"v1"
                }))
                .unwrap(),
            );
        }
        let mut after = before.clone();
        after.clips[0].duration += 1;
        after.tracks[1].locked = true;
        let why = after.validate().unwrap_err();
        let hint = overlap_hint(&before, &after, &why).unwrap();
        assert!(hint.contains("V3") && hint.contains("on left"));
        after.tracks[2].subtitles = true;
        assert!(overlap_hint(&before, &after, &why)
            .unwrap()
            .contains("update_clip left"));
    }

    #[test]
    fn negative_zeros_read_as_zero_outside_strings() {
        assert_eq!(
            zero_negative_zeros(r#"{"a":-0,"b":"-0","c":-0.5}"#).unwrap(),
            r#"{"a":0,"b":"-0","c":-0.5}"#
        );
        assert_eq!(zero_negative_zeros(r#"{"a":1}"#), None);
    }

    #[test]
    fn ids_are_what_file_names_can_be() {
        assert!(valid_id("p1794436996566-38"));
        assert!(!valid_id("../x"));
        assert!(!valid_id(""));
        assert!(!valid_id(&"a".repeat(65)));
    }
}
