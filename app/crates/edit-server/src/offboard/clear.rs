//! What of Edit's home goes when its person has left the team, and what stays.
//!
//! Runs before anything opens the home: plain files, no network, nobody signed in. What isn't named here isn't touched.
//!
//! **Goes** (Edit's own copies):
//! - `cache/` by its known names (`CACHE`, `CACHE_CLOUD`), also where the person moved it (`cache` a link to another
//!   folder or drive, only while what's there is plainly Edit's cache). The link itself stays.
//! - `media/<project>/`'s made folders (`MADE`), `media/drive/`, `library/`, `sfx/`, `research/`.
//! - Projects in the cloud, with their chats, history, changes and trash; scripts and idea/thumbnail docs in the cloud.
//! - Exports Edit named itself (`exports::managed::edits_own`), wherever they are, and `exports.json`'s rows of them.
//! - `agent/workspace`, `agent/typed.json`, `agent/turns-used.json`, reports, review pictures, logs, memory records, and
//!   the lists in `LISTS`.
//! - Last, once nothing they describe is left: `RECORDS`, `uploads/`, `cloud/`, `script/cloud/`, `hashes.json`.
//!
//! **Stays**: sign-ins and tokens, `bin/`, `certs/`, `run/`, `window/`, `systemd/`, `updates/`, `logs/running.json`,
//! `claude-*`, `agent/claude-*.json`, every setting, `signed-in.json`, `leaving.json`, `admin-asked.json`, whatever this
//! file doesn't know, and everything outside the home but the exports above: a media's `path` is never followed out.
//!
//! **Judged one by one** (what stays counts once in `kept`):
//! - A project goes when `cloud/projects.json` has it at a revision with nothing unsent, its file is no newer than that
//!   record, no version of it is in `projects/kept/`, and none of its footage here is without a cloud copy or still
//!   going up (`jobs.json`, `uploads/`). Else all of it stays: chats, footage, the cloud copies it plays, its exports.
//! - A file someone dropped into a project (`media/<project>/`, `converted/`) goes when the project plays it from the
//!   cloud, or when its SHA-256 is one a synced project's footage has there. A document (`files/`) never went up: it
//!   stays. An effect's code goes when every media drawn from it has its render in the cloud.
//! - A script goes when the ledger has exactly these words and files and its recordings are in Edit's originals.
//! - An idea or thumbnail doc goes unless changes to it wait. Research goes when `cloud.json` has its lists as they are.
//! - Voice-overs (`voice/`), `script/kept/`, unsaved lessons, unsent first and held messages, and owed review marks are
//!   nowhere else: they stay.
//!
//! When someone else has used this Edit (`signed-in.json`'s `others`, or no such file to say), only what's shown to be
//! in the cloud goes, with the cache: chats, history, exports and made files stay and count.
//!
//! Safe to cut off anywhere: footage goes before the project that shows it may, a project before the records it's
//! judged by. What couldn't be deleted holds its project back, so the next run judges it the same.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::cloud_media::{hash_folder_of_key, local_path};
use crate::exports::{managed, ExportRecord};
use crate::ledger::is_key_folder;
use crate::script::{cloud as script_cloud, storage, store as scripts};
use crate::store::valid_id;

/// The cache's own folders and files.
const CACHE: &[&str] = &[
    "ahead",
    "avatars",
    "beneath",
    "clean-chunks",
    "clean-preview",
    "clean-verify",
    "cleaned",
    "edit-fontconfig-cache",
    "edit-fonts.conf",
    "effect-frames",
    "export-chunks",
    "found-images",
    "ideas",
    "label-font",
    "map-lookups-v1.json",
    "map-tiles",
    "music-removed",
    "playback",
    "range-exports",
    "reads",
    "render-chunks",
    "reviews",
    "sharpness.json",
    "style-references",
    "summaries.json",
    "thumbnails",
    "timeline",
    "tool-pictures",
    "turns",
    "v2-fonts",
    "voices",
    "watch-cast",
    "watch-projects",
    "watermarks",
    "youtube-captions",
    "youtube-research",
    "youtube-thumbnails",
    ".drive-unavailable",
];
/// Folders the cache names as they're made: what each starts with.
const CACHE_STARTS: &[&str] = &[
    "cameras-",
    "cesium-",
    "claude-",
    "codex-",
    "compare-",
    "edit-moving-seats-",
    "edit-put-",
    "edit-seats-",
    "edit-sheets-",
    "effect-chunk-",
    "effect-frames-",
    "effect-stream-",
    "export-graphics-",
    "library-audio-save",
    "library-effect-save",
    "library-read",
    "library-sound",
];
const CACHE_CLOUD: &[&str] = &[
    "analysis",
    "excerpts",
    "exports",
    "local-originals.json",
    "making",
    "originals",
    "pieces",
    "scrub",
    "sound",
    "tmp",
    "blocks",
    "proxies",
];
/// What only Edit's cache has. A moved cache is known by any of them, so they go last there.
const CACHE_MARKS: &[&str] = &[
    "clean-chunks",
    "export-chunks",
    "map-tiles",
    "render-chunks",
    "tool-pictures",
    "v2-fonts",
    "watch-cast",
    "watch-projects",
    "cloud",
];
/// A project's media folders whose files Edit made or fetched.
const MADE: &[&str] = &[
    "chat-pictures",
    "cleaned",
    "drive",
    "effect-renders",
    "effect-sounds",
    "effect-stills",
    "fonts",
    "from-effects",
    "languages",
    "library",
    "maps",
    "music-removed",
    "smooth",
    "voice-over",
];
/// Files and folders at the top of the home that nothing is judged by.
const LISTS: &[&str] = &[
    "drive-uploads.json",
    "export-maps",
    "exports-viewed.json",
    "jobs",
    "opened.json",
    "openart-pending.json",
    "reports-inbox",
    "reports-sent",
    "reuse-cases",
    "watches.json",
];
/// What a kept project or script still needs, else gone.
const RECORDS: &[&str] = &[
    "footage-gone-without.json",
    "held-work.json",
    "narration-holds.json",
    "reviews.json",
    "reviews",
    "script-auto-edits.json",
    "script-imports.json",
];

/// How long `jobs.json` keeps an upload that failed.
const JOBS_KEPT_MS: u64 = 30 * 24 * 3600 * 1000;

const CACHE_FILES: &str = "files in Edit's cache";
const FOOTAGE: &str = "footage copies";
const SCRIPTS: &str = "scripts' files";
const EXPORTS: &str = "exports";
const PROJECTS: &str = "projects' files";
const NOTES: &str = "lists and logs";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cleared {
    /// Projects and files left because they aren't in the cloud, or can't be shown to be.
    pub kept: u32,
    /// What couldn't be removed or looked at, in words, without paths.
    pub failed: Vec<String>,
    /// A place Edit keeps copies isn't there now (a cache folder on a drive).
    pub waiting: bool,
}

/// Clears `home`. The same again after being cut off finishes it, with the same `kept`.
pub fn clear(home: &Path) -> Cleared {
    let Some(real) = own_home(home) else {
        return Cleared {
            failed: vec!["this isn't a folder Edit keeps its files in".to_owned()],
            ..Cleared::default()
        };
    };
    let mut work = Clearing::judge(home, real);
    work.clear_cache();
    work.clear_media();
    work.clear_research();
    work.clear_scripts();
    work.clear_docs();
    work.clear_exports();
    work.clear_projects();
    work.clear_words();
    work.clear_lists();
    work.clear_records();
    let done = work.done();
    crate::diag::info(
        "offboard",
        &format!(
            "the team's files cleared: {} kept, {} kinds of file not removed, a place missing: {}",
            done.kept,
            done.failed.len(),
            done.waiting
        ),
    );
    done
}

/// `home` as it really is, when it's a folder of its own with Edit's marks in it.
fn own_home(home: &Path) -> Option<PathBuf> {
    if !is_dir(home) {
        return None;
    }
    let real = home.canonicalize().ok()?;
    let person = crate::files::user_home().canonicalize().ok();
    let marked = is_dir(&real.join("projects"))
        && [
            "holder-id",
            ".api-token",
            "server.lock",
            "signed-in.json",
            "cloud/projects.json",
        ]
        .iter()
        .any(|name| is_file(&real.join(name)));
    (marked && real.parent().is_some() && Some(&real) != person.as_ref()).then_some(real)
}

fn is_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

fn is_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
}

fn there(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// A record's JSON: `Ok(None)` when there's no such file, `Err` when it can't be read (what it describes stays).
fn read(path: &Path) -> Result<Option<Value>, ()> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|_| ()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    }
}

/// The names in `dir` (but the Finder's own file), none when it isn't a folder of its own.
fn names(dir: &Path) -> Vec<String> {
    if !is_dir(dir) {
        return Vec::new();
    }
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| entry.file_name().into_string().ok())
                .filter(|name| name != ".DS_Store")
                .collect()
        })
        .unwrap_or_default()
}

fn str_of<'a>(value: &'a Value, field: &str) -> &'a str {
    value.get(field).and_then(Value::as_str).unwrap_or("")
}

/// `<file>.<pid>-<n>.tmp`, what a write cut short leaves beside `file`.
fn is_scrap(name: &str) -> bool {
    name.strip_suffix(".tmp")
        .and_then(|rest| rest.rsplit_once('.'))
        .is_some_and(|(_, tail)| {
            tail.contains('-')
                && tail
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b'-')
        })
}

/// An upload that hasn't landed: the files it's of and the keys it goes to.
struct Upload {
    files: Vec<String>,
    keys: Vec<String>,
}

/// Every upload not known to have landed; `None` when that can't be read.
fn uploads(home: &Path) -> Option<Vec<Upload>> {
    // A list that didn't read is set aside by the next start and begun again: what it said is still not known.
    let since = crate::files::now_ms().saturating_sub(JOBS_KEPT_MS);
    let lost = names(home).iter().any(|name| {
        name.strip_prefix("jobs.json.broken-")
            .is_some_and(|at| at.parse::<u64>().map_or(true, |at| at > since))
    });
    if lost {
        return None;
    }
    let mut out = Vec::new();
    let rows = match read(&home.join("jobs.json")).ok()? {
        Some(Value::Array(rows)) => rows,
        Some(_) => return None,
        None => Vec::new(),
    };
    for row in rows {
        if str_of(&row, "kind") != "upload" || str_of(&row, "state") == "done" {
            continue;
        }
        let args = row.get("args").cloned().unwrap_or(Value::Null);
        let given = |fields: [&str; 2]| -> Vec<String> {
            fields
                .iter()
                .map(|field| str_of(&args, field).to_owned())
                .filter(|text| !text.is_empty())
                .collect()
        };
        out.push(Upload {
            files: given(["file", "local"]),
            keys: given(["originalKey", "proxy"]),
        });
    }
    let folder = home.join("uploads");
    if there(&folder) && !is_dir(&folder) {
        return None;
    }
    for name in names(&folder) {
        if !name.ends_with(".json") {
            continue;
        }
        let journal = read(&folder.join(&name)).ok()?.unwrap_or(Value::Null);
        let key = str_of(&journal, "key");
        if key.is_empty() {
            return None;
        }
        out.push(Upload {
            files: Vec::new(),
            keys: vec![key.to_owned()],
        });
    }
    Some(out)
}

/// A project's footage as its file lists it.
struct Media {
    path: String,
    original: Option<String>,
    proxy: Option<String>,
    source: String,
    size: u64,
    effect: Option<String>,
    drawn: bool,
}

/// `None` when the file doesn't read as a project.
fn media_of(path: &Path) -> Option<Vec<Media>> {
    let value = read(path).ok()??;
    let list = value.get("media")?.as_array()?;
    let text = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    Some(
        list.iter()
            .map(|one| {
                let cloud = one.get("cloud");
                let of = |field: &str| text(cloud.and_then(|cloud| cloud.get(field)));
                Media {
                    path: str_of(one, "path").to_owned(),
                    original: of("original").filter(|key| crate::cloud::valid_key(key)),
                    proxy: of("proxy").filter(|key| crate::cloud::valid_key(key)),
                    source: of("source").unwrap_or_default(),
                    size: cloud
                        .and_then(|cloud| cloud.get("size"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    effect: text(one.get("effect")),
                    drawn: text(one.get("effect_key")).is_some(),
                }
            })
            .collect(),
    )
}

/// Where the cache is.
enum Cache {
    /// There's none.
    None,
    At {
        root: PathBuf,
        moved: bool,
    },
    /// On a drive or folder that isn't there now.
    Away,
    /// A link to something that can't be told to be Edit's.
    Strange,
}

fn find_cache(home: &Path) -> Cache {
    let own = home.join("cache");
    let Ok(meta) = std::fs::symlink_metadata(&own) else {
        return Cache::None;
    };
    if meta.is_dir() {
        return Cache::At {
            root: own,
            moved: false,
        };
    }
    let Some(target) = std::fs::read_link(&own)
        .ok()
        .filter(|_| meta.file_type().is_symlink())
    else {
        return Cache::Strange;
    };
    let target = home.join(target);
    if crate::drives::require_blocking(&target).is_err() {
        return Cache::Away;
    }
    let Ok(root) = target.canonicalize() else {
        return Cache::Away;
    };
    if !is_dir(&root) || home.starts_with(&root) {
        return Cache::Strange;
    }
    let held = names(&root);
    let cloud = names(&root.join("cloud"));
    let marked = held
        .iter()
        .any(|name| name != "cloud" && CACHE_MARKS.contains(&name.as_str()))
        || cloud
            .iter()
            .any(|name| name == "blocks" || name == "proxies");
    if marked {
        Cache::At { root, moved: true }
    } else if held.iter().any(|name| in_cache(name)) {
        Cache::Strange
    } else {
        Cache::None
    }
}

fn in_cache(name: &str) -> bool {
    name == "cloud"
        || CACHE.contains(&name)
        || CACHE_STARTS.iter().any(|start| name.starts_with(start))
        || is_key_folder(name)
}

struct Clearing {
    /// The home as it was named, and as it really is.
    given: PathBuf,
    home: PathBuf,
    cache: Cache,
    /// Someone else has used this Edit.
    careful: bool,
    waiting: bool,
    /// Projects that stay whole.
    kept: BTreeSet<String>,
    /// Those whose file is newer than the record of what went up.
    newer: BTreeSet<String>,
    /// Projects that would go, held back by something of theirs that couldn't.
    held: BTreeSet<String>,
    /// Everything that counts in `kept`, each once.
    units: BTreeSet<String>,
    /// Files and folders that stay for a kept project or an upload.
    needed: HashSet<PathBuf>,
    uploading: HashSet<String>,
    uploads_known: bool,
    /// Files here a synced project plays from the cloud, by its id.
    copies: HashMap<PathBuf, String>,
    /// The footage synced projects have in the cloud: its SHA-256, by the project, and its sizes.
    hashes: HashMap<String, String>,
    sizes: HashSet<u64>,
    /// `hashes.json`.
    known: Map<String, Value>,
    /// Effects of synced projects whose every render is in the cloud (`<project>/<name>`).
    effects: HashSet<String>,
    stuck: BTreeMap<&'static str, HashSet<PathBuf>>,
    odd: BTreeSet<String>,
}

impl Clearing {
    fn judge(given: &Path, home: PathBuf) -> Self {
        let cache = find_cache(&home);
        let mut out = Self {
            given: given.to_path_buf(),
            careful: crate::accounts::who::read(&home).is_none_or(|who| !who.others.is_empty()),
            waiting: matches!(cache, Cache::Away),
            kept: BTreeSet::new(),
            newer: BTreeSet::new(),
            held: BTreeSet::new(),
            units: BTreeSet::new(),
            needed: HashSet::new(),
            uploading: HashSet::new(),
            uploads_known: true,
            copies: HashMap::new(),
            hashes: HashMap::new(),
            sizes: HashSet::new(),
            known: match read(&home.join("hashes.json")) {
                Ok(Some(Value::Object(known))) => known,
                _ => Map::new(),
            },
            effects: HashSet::new(),
            stuck: BTreeMap::new(),
            odd: BTreeSet::new(),
            cache,
            home,
        };
        if matches!(out.cache, Cache::Strange) {
            out.odd.insert(
                "the cache is somewhere that couldn't be told to be Edit's: left as it is"
                    .to_owned(),
            );
        }
        let pending = uploads(&out.home);
        out.uploads_known = pending.is_some();
        if pending.is_none() {
            out.units.insert("uploads".to_owned());
        }
        let pending = pending.unwrap_or_default();
        for upload in &pending {
            out.uploading.extend(upload.keys.iter().cloned());
            for file in &upload.files {
                out.uploading.insert(file.clone());
                out.uploading
                    .extend(out.here(file).iter().map(|at| text(at)));
            }
        }
        out.judge_projects();
        out.keep_uploads(&pending);
        out
    }

    fn cache_root(&self) -> Option<&Path> {
        match &self.cache {
            Cache::At { root, .. } => Some(root),
            _ => None,
        }
    }

    /// The names a path of the home's has here (its own, and what it really is); none when it's elsewhere or gone.
    fn here(&self, path: &str) -> Vec<PathBuf> {
        let path = Path::new(path);
        let mut out = Vec::new();
        let under = path
            .strip_prefix(&self.given)
            .or_else(|_| path.strip_prefix(&self.home));
        if let Ok(inside) = under {
            // Script mode's folder had another name once.
            let inside = inside.strip_prefix("writer").map_or_else(
                |_| inside.to_path_buf(),
                |rest| Path::new("script").join(rest),
            );
            if let (Ok(rest), Some(root)) = (inside.strip_prefix("cache"), self.cache_root()) {
                out.push(root.join(rest));
            }
            out.push(self.home.join(inside));
        } else if self
            .cache_root()
            .is_some_and(|root| path.strip_prefix(root).is_ok())
        {
            out.push(path.to_path_buf());
        }
        out.retain(|at| there(at));
        let real: Vec<PathBuf> = out.iter().filter_map(|at| at.canonicalize().ok()).collect();
        out.extend(real);
        out.sort();
        out.dedup();
        out
    }

    /// In a cache that isn't there now: whether the file is can't be told.
    fn away(&self, path: &str) -> bool {
        self.waiting
            && [&self.given, &self.home]
                .iter()
                .any(|home| Path::new(path).starts_with(home.join("cache")))
    }

    fn judge_projects(&mut self) {
        let folder = self.home.join("projects");
        let record = self.home.join("cloud").join("projects.json");
        let saved = match read(&record) {
            Ok(Some(Value::Object(saved))) => saved,
            _ => Map::new(),
        };
        let saved_at = std::fs::metadata(&record)
            .and_then(|meta| meta.modified())
            .ok();
        let mut clean = Vec::new();
        for name in names(&folder) {
            let Some(id) = name.strip_suffix(".json").filter(|id| valid_id(id)) else {
                continue;
            };
            let path = folder.join(&name);
            let state = saved.get(id);
            let up = state.is_some_and(|state| {
                state.get("rev").and_then(Value::as_u64).unwrap_or(0) > 0
                    && matches!(
                        state.get("dirty"),
                        None | Some(Value::Null | Value::Bool(false))
                    )
                    && state.get("attempt").is_none_or(Value::is_null)
            });
            let written = std::fs::symlink_metadata(&path)
                .ok()
                .filter(|meta| meta.is_file())
                .and_then(|meta| meta.modified().ok());
            let newer = written > saved_at;
            let media = media_of(&path);
            if up && newer {
                self.newer.insert(id.to_owned());
            }
            match media {
                Some(media)
                    if up
                        && !newer
                        && written.is_some()
                        && self.uploads_known
                        && names(&folder.join("kept").join(id)).is_empty()
                        && self.landed(&media) =>
                {
                    clean.push((id.to_owned(), media));
                }
                media => {
                    self.kept.insert(id.to_owned());
                    self.need(&media.unwrap_or_default());
                }
            }
        }
        // A version kept aside, whether or not its project is still here.
        for id in names(&folder.join("kept")) {
            let versions = names(&folder.join("kept").join(&id));
            if versions.is_empty() {
                continue;
            }
            for name in versions {
                let media = media_of(&folder.join("kept").join(&id).join(name));
                self.need(&media.unwrap_or_default());
            }
            self.kept.insert(id);
        }
        for id in &self.kept {
            self.units.insert(format!("project:{id}"));
        }
        for (id, media) in clean {
            self.prove(&id, &media);
        }
    }

    /// Whether all of a project's footage here has a cloud copy that isn't still going up.
    fn landed(&self, media: &[Media]) -> bool {
        media.iter().all(|one| {
            let here = self.here(&one.path);
            let going = self.uploading.contains(&one.path)
                || here.iter().any(|at| self.uploading.contains(&text(at)))
                || [&one.original, &one.proxy]
                    .into_iter()
                    .flatten()
                    .any(|key| self.uploading.contains(key));
            !going && (one.original.is_some() || (here.is_empty() && !self.away(&one.path)))
        })
    }

    /// Keeps the files a kept project plays: its own, its copies from the cloud, and what was read from them.
    fn need(&mut self, media: &[Media]) {
        for one in media {
            let found = self.here(&one.path);
            self.needed.extend(found);
            let Some(root) = self.cache_root().map(Path::to_path_buf) else {
                continue;
            };
            for key in [&one.original, &one.proxy].into_iter().flatten() {
                self.needed.insert(local_path(&root, key));
            }
            if Path::new(&one.path).is_absolute() {
                let read = crate::media::source_key(Path::new(&one.path));
                if is_key_folder(&read) {
                    self.needed.insert(root.join(read));
                }
            }
        }
    }

    /// Notes what a synced project shows to be in the cloud.
    fn prove(&mut self, id: &str, media: &[Media]) {
        let mut drawn: HashMap<&str, bool> = HashMap::new();
        for one in media {
            if let Some(effect) = &one.effect {
                let all = drawn.entry(effect).or_insert(true);
                *all &= one.original.is_some() && one.drawn;
            }
            let Some(original) = &one.original else {
                continue;
            };
            for at in self.here(&one.path) {
                self.copies.insert(at, id.to_owned());
            }
            let hash = one
                .source
                .strip_prefix("sha256:")
                .map(str::to_lowercase)
                .or_else(|| hash_folder_of_key(original));
            if let Some(hash) = hash.filter(|hash| hash.len() == 64) {
                self.hashes.insert(hash, id.to_owned());
                self.sizes.insert(one.size);
            }
        }
        for (effect, all) in drawn {
            if all {
                self.effects.insert(format!("{id}/{effect}"));
            }
        }
    }

    /// Keeps what an upload is of. One no kept project has counts by itself.
    fn keep_uploads(&mut self, pending: &[Upload]) {
        for upload in pending {
            let mut here: Vec<PathBuf> = upload
                .files
                .iter()
                .flat_map(|file| self.here(file))
                .collect();
            if let Some(root) = self.cache_root() {
                here.extend(
                    upload
                        .keys
                        .iter()
                        .map(|key| local_path(root, key))
                        .filter(|at| there(at)),
                );
            }
            let new = here
                .iter()
                .find(|at| !self.needed.contains(*at) && !self.in_kept(at));
            if let Some(at) = new {
                let unit = self.unit_of(at).unwrap_or_else(|| {
                    format!(
                        "upload:{}",
                        upload.keys.first().cloned().unwrap_or_else(|| text(at))
                    )
                });
                self.units.insert(unit);
            }
            self.needed.extend(here);
        }
    }

    /// The project or script whose folder `at` is in.
    fn unit_of(&self, at: &Path) -> Option<String> {
        let inside = at.strip_prefix(&self.home).ok()?;
        let parts: Vec<&str> = inside.iter().filter_map(|part| part.to_str()).collect();
        match parts.as_slice() {
            ["media", id, _, ..] if *id != "drive" => Some(format!("project:{id}")),
            ["script", "scripts", id, _, ..] => Some(format!("script:{id}")),
            _ => None,
        }
    }

    fn in_kept(&self, at: &Path) -> bool {
        at.strip_prefix(self.home.join("media"))
            .ok()
            .and_then(|inside| inside.iter().next()?.to_str())
            .is_some_and(|id| self.kept.contains(id))
    }

    // ── Deleting ──

    fn stick(&mut self, what: &'static str, path: &Path) {
        self.stuck
            .entry(what)
            .or_default()
            .insert(path.to_path_buf());
        // Its project's own file says what this was: it stays with it for the next run.
        let owner = self
            .copies
            .get(path)
            .cloned()
            .or_else(|| {
                let inside = path.strip_prefix(self.home.join("media")).ok()?;
                Some(inside.iter().next()?.to_str()?.to_owned())
            })
            .filter(|id| valid_id(id));
        self.held.extend(owner);
    }

    /// Deletes one file, link or empty folder under `root` (a real path). A link goes, never what it leads to; nothing
    /// reached through one goes at all.
    fn unlink(&mut self, root: &Path, path: &Path, what: &'static str) -> bool {
        if self.needed.contains(path) {
            return false;
        }
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == ErrorKind::NotFound => return true,
            Err(_) => {
                self.stick(what, path);
                return false;
            }
        };
        step();
        let gone = within(root, path)
            && !crate::file_pins::pinned(path)
            && if meta.is_dir() {
                std::fs::remove_dir(path)
            } else {
                std::fs::remove_file(path)
            }
            .or_else(|error| match error.kind() {
                ErrorKind::NotFound => Ok(()),
                _ => Err(error),
            })
            .is_ok();
        if !gone {
            self.stick(what, path);
        }
        gone
    }

    /// Deletes everything under `path` that `goes` says may and nothing needs, then the folders left empty. Whether all
    /// of it went.
    fn sweep(
        &mut self,
        root: &Path,
        path: &Path,
        what: &'static str,
        goes: &mut dyn FnMut(&mut Self, &Path) -> bool,
    ) -> bool {
        if self.needed.contains(path) {
            return false;
        }
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return goes(self, path) && self.unlink(root, path, what),
            Err(error) if error.kind() == ErrorKind::NotFound => return true,
            Err(_) => {
                self.stick(what, path);
                return false;
            }
        }
        if !within(root, path) {
            self.stick(what, path);
            return false;
        }
        // A folder's listing may skip some as others go (macOS): read again until nothing more does.
        let mut seen: HashSet<PathBuf> = HashSet::new();
        loop {
            let entries = match std::fs::read_dir(path) {
                Ok(entries) => entries,
                Err(_) => {
                    self.stick(what, path);
                    return false;
                }
            };
            let mut went = false;
            for entry in entries {
                let Ok(entry) = entry else {
                    self.stick(what, path);
                    return false;
                };
                let at = entry.path();
                if seen.contains(&at) {
                    continue;
                }
                if self.sweep(root, &at, what, goes) {
                    went = true;
                } else {
                    seen.insert(at);
                }
            }
            if !went {
                break;
            }
        }
        seen.is_empty() && self.unlink(root, path, what)
    }

    /// `sweep`, everything.
    fn remove(&mut self, path: &Path, what: &'static str) -> bool {
        let root = self.home.clone();
        self.sweep(&root, path, what, &mut |_, _| true)
    }

    /// `sweep`, only what's shown to be in the cloud; whether anything else is left goes in `kept` as `unit`.
    fn remove_proven(&mut self, path: &Path, what: &'static str, unit: &str) -> bool {
        let root = self.home.clone();
        let mut left = false;
        let gone = self.sweep(&root, path, what, &mut |work, at| {
            let proven = work.proven(at);
            left |= !proven;
            proven
        });
        if left {
            self.units.insert(unit.to_owned());
        }
        gone
    }

    /// Whether the cloud has this file: a synced project plays it from there, or it's the footage one was made from.
    fn proven(&mut self, path: &Path) -> bool {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return false;
        };
        if self.copies.contains_key(path) {
            return true;
        }
        if !meta.is_file() || meta.len() == 0 || !self.sizes.contains(&meta.len()) {
            return false;
        }
        let hash = self.hash_kept(path, &meta).or_else(|| hash_of(path));
        let Some(id) = hash.and_then(|hash| self.hashes.get(&hash)).cloned() else {
            return false;
        };
        // So a file that can't be deleted holds the project that shows this.
        self.copies.insert(path.to_path_buf(), id);
        true
    }

    /// `hashes.json`'s hash of a file, while it's still the same one.
    #[cfg(unix)]
    fn hash_kept(&self, path: &Path, meta: &std::fs::Metadata) -> Option<String> {
        use std::os::unix::fs::MetadataExt;
        let inside = path.strip_prefix(&self.home).ok()?;
        let one = self
            .known
            .get(&text(path))
            .or_else(|| self.known.get(&text(&self.given.join(inside))))?;
        let same = |field: &str, seconds: i64, nanos: i64| {
            let now = seconds as f64 * 1000.0 + nanos as f64 / 1e6;
            one.get(field)
                .and_then(Value::as_f64)
                .is_some_and(|was| (was - now).abs() < 0.01)
        };
        (one.get("size").and_then(Value::as_u64) == Some(meta.len())
            && one.get("ino").and_then(Value::as_u64) == Some(meta.ino())
            && same("mtimeMs", meta.mtime(), meta.mtime_nsec())
            && same("ctimeMs", meta.ctime(), meta.ctime_nsec()))
        .then(|| str_of(one, "hex").to_lowercase())
    }

    #[cfg(not(unix))]
    fn hash_kept(&self, _: &Path, _: &std::fs::Metadata) -> Option<String> {
        None
    }

    // ── Each place ──

    fn clear_cache(&mut self) {
        let Cache::At { root, moved } = &self.cache else {
            return;
        };
        let (root, moved) = (root.clone(), *moved);
        // A thumbnail not sent yet shows pictures from here.
        let drafts = self.docs_waiting("thumbnails");
        let mut all: Vec<String> = names(&root)
            .into_iter()
            .filter(|name| in_cache(name) && !(drafts && name == "thumbnails"))
            .collect();
        all.sort_by_key(|name| moved && CACHE_MARKS.contains(&name.as_str()));
        for name in all {
            let at = root.join(&name);
            if self.linked(&at) {
                continue;
            }
            if name != "cloud" {
                self.sweep(&root, &at, CACHE_FILES, &mut |_, _| true);
                continue;
            }
            // With no telling what's still going up, these may be the only copies.
            if !self.uploads_known {
                continue;
            }
            for name in CACHE_CLOUD.iter().copied() {
                let at = at.join(name);
                if !self.linked(&at) {
                    self.sweep(&root, &at, CACHE_FILES, &mut |_, _| true);
                }
            }
            if names(&at).is_empty() {
                self.sweep(&root, &at, CACHE_FILES, &mut |_, _| true);
            }
        }
    }

    /// Whether one of Edit's folders is a link elsewhere: said, and left.
    fn linked(&mut self, at: &Path) -> bool {
        let linked = std::fs::symlink_metadata(at).is_ok_and(|meta| meta.file_type().is_symlink());
        if linked {
            self.odd.insert(
                "one of Edit's folders is a link to somewhere else: left as it is".to_owned(),
            );
        }
        linked
    }

    fn clear_media(&mut self) {
        let folder = self.home.join("media");
        if self.linked(&folder) {
            return;
        }
        for id in names(&folder) {
            let at = folder.join(&id);
            if self.kept.contains(&id) || self.linked(&at) || !is_dir(&at) {
                continue;
            }
            if id == "drive" {
                if self.careful {
                    self.remove_proven(&at, FOOTAGE, "drive");
                } else {
                    self.remove(&at, FOOTAGE);
                }
            } else if valid_id(&id) {
                self.clear_project_media(&id, &at);
            }
        }
        for (name, copies) in [("library", true), ("sfx", false)] {
            let at = self.home.join(name);
            if self.linked(&at) {
                continue;
            }
            if copies || !self.careful {
                self.remove(&at, FOOTAGE);
            } else {
                self.remove_proven(&at, FOOTAGE, name);
            }
        }
    }

    fn clear_project_media(&mut self, id: &str, folder: &Path) {
        let unit = format!("project:{id}");
        for name in names(folder) {
            let at = folder.join(&name);
            let folder = MADE.contains(&name.as_str())
                || ["converted", "effects", "files"].contains(&name.as_str());
            if name == "uploads.json" || (folder && self.linked(&at)) {
                continue;
            }
            if !is_dir(&at) {
                // Half of a file being dropped in: the person still has it.
                if name.ends_with(".uploading") || is_scrap(&name) {
                    self.remove(&at, FOOTAGE);
                } else {
                    self.remove_proven(&at, FOOTAGE, &unit);
                }
                continue;
            }
            match name.as_str() {
                "effects" => {
                    for effect in names(&at) {
                        if !self.careful && self.effects.contains(&format!("{id}/{effect}")) {
                            self.remove(&at.join(&effect), FOOTAGE);
                        } else {
                            self.units.insert(unit.clone());
                        }
                    }
                    if names(&at).is_empty() {
                        self.remove(&at, FOOTAGE);
                    }
                }
                made if !self.careful && MADE.contains(&made) => {
                    self.remove(&at, FOOTAGE);
                }
                _ => {
                    self.remove_proven(&at, FOOTAGE, &unit);
                }
            }
        }
        // What was dropped in here, named: gone with the last of it.
        if names(folder).iter().all(|name| name == "uploads.json") {
            self.remove(folder, FOOTAGE);
        }
    }

    fn clear_research(&mut self) {
        let root = self.home.join("research");
        if self.linked(&root) {
            return;
        }
        for id in names(&root) {
            let at = root.join(&id);
            if id == ".images" {
                // The found pictures' other names: a kept project has its own.
                if !self.linked(&at) {
                    self.remove(&at, NOTES);
                }
                continue;
            }
            if !valid_id(&id) || self.kept.contains(&id) || self.linked(&at) || !is_dir(&at) {
                continue;
            }
            let sent = read(&at.join("cloud.json")).ok().flatten();
            let lists = ["index.json", "articles.json", "names.json"];
            let up = lists.iter().all(|name| {
                let Ok(meta) = std::fs::symlink_metadata(at.join(name)) else {
                    return true;
                };
                let when = meta
                    .modified()
                    .ok()
                    .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|since| since.as_secs_f64() * 1000.0);
                when.is_some()
                    && when
                        == sent
                            .as_ref()
                            .and_then(|sent| sent.get("lists")?.get(name)?.as_f64())
            });
            if !up {
                self.units.insert(format!("project:{id}"));
                continue;
            }
            let pictures: HashSet<String> = sent
                .as_ref()
                .and_then(|sent| sent.get("images")?.as_array())
                .into_iter()
                .flatten()
                .filter_map(|name| name.as_str().map(str::to_owned))
                .collect();
            let mut left = false;
            for name in names(&at) {
                if name == "cloud.json" {
                    continue;
                }
                if self.careful && !lists.contains(&name.as_str()) && !pictures.contains(&name) {
                    self.units.insert(format!("project:{id}"));
                    left = true;
                } else {
                    left |= !self.remove(&at.join(&name), NOTES);
                }
            }
            if !left {
                self.remove(&at, NOTES);
            }
        }
        if names(&root).is_empty() {
            self.remove(&root, NOTES);
        }
    }

    fn clear_scripts(&mut self) {
        let data = self.home.join("script");
        if self.linked(&data) || !is_dir(&data) {
            return;
        }
        for name in names(&data.join("kept")) {
            self.units.insert(format!("script-kept:{name}"));
        }
        let ledger = match read(&data.join("cloud").join("ledger.json")) {
            Ok(value) => Some(value.unwrap_or(Value::Null)),
            Err(()) => None,
        };
        let root = scripts::scripts_root(&data);
        if self.linked(&root) {
            return;
        }
        for id in names(&root) {
            let dir = root.join(&id);
            if !scripts::id_ok(&id) || self.linked(&dir) || !is_dir(&dir) {
                continue;
            }
            let up = ledger
                .as_ref()
                .is_some_and(|ledger| self.script_up(ledger, &id, &dir));
            if !up && !names(&dir).is_empty() {
                self.units.insert(format!("script:{id}"));
                continue;
            }
            // A kept project's footage is in it.
            if self.needed.iter().any(|at| at.starts_with(&dir)) {
                continue;
            }
            self.remove_script(&dir);
        }
        let marks = data.join("reviews");
        let owed = match read(&marks.join("notes.json")) {
            Ok(Some(notes)) => notes
                .get("owed")
                .and_then(Value::as_object)
                .is_some_and(|owed| !owed.is_empty()),
            Ok(None) => false,
            Err(()) => true,
        };
        if owed {
            self.units.insert("script-marks".to_owned());
        }
        if !self.careful {
            if !owed && !self.linked(&marks) {
                self.remove(&marks, SCRIPTS);
            }
            for name in ["claude", "trello-channels.json", "scripts-index.json"] {
                self.remove(&data.join(name), SCRIPTS);
            }
        }
        if let Some(ledger) = ledger {
            self.forget_scripts(&data, ledger);
        }
    }

    /// Whether the cloud has a script exactly as it is here.
    fn script_up(&self, ledger: &Value, id: &str, dir: &Path) -> bool {
        let Some(known) = ledger.get("scripts").and_then(|all| all.get(id)) else {
            return false;
        };
        let trying = ledger.get("attempts").and_then(|all| all.get(id)).is_some();
        let body = dir.join("script.json");
        if trying
            || !self.uploads_known
            || !is_file(&body)
            || known.get("rev").and_then(Value::as_f64).unwrap_or(0.0) < 1.0
        {
            return false;
        }
        let Ok(bytes) = std::fs::read(&body) else {
            return false;
        };
        let Ok(script) = serde_json::from_slice::<Value>(&bytes) else {
            return false;
        };
        if hex(&Sha256::digest(&bytes)) != str_of(known, "body")
            || str_of(&script, "status") == "processing"
        {
            return false;
        }
        let files = script_cloud::local_files(dir, str_of(&script, "originalPath"));
        let sent = files.iter().all(|(name, file)| {
            known
                .get("files")
                .and_then(|all| all.get(name))
                .is_some_and(|had| {
                    let number = |field: &str| had.get(field).and_then(Value::as_f64);
                    let key = str_of(had, "key");
                    !key.is_empty()
                        && !self.uploading.contains(key)
                        && number("size") == Some(file.size as f64)
                        && number("mtime") == Some(file.mtime as f64)
                })
        });
        if !sent {
            return false;
        }
        let shared = storage::shared(dir);
        let held: HashSet<String> = match read(&dir.join(".originals").join("held.json")) {
            Ok(Some(Value::Array(rows))) => rows
                .iter()
                .filter(|row| {
                    ["landed", "up"]
                        .iter()
                        .all(|field| row.get(field) == Some(&Value::Bool(true)))
                        && !str_of(row, "key").is_empty()
                        && !self.uploading.contains(str_of(row, "key"))
                })
                .map(|row| str_of(row, "path").to_owned())
                .collect(),
            _ => HashSet::new(),
        };
        let known = |name: &String| {
            files.contains_key(name)
                || held.contains(name)
                || storage::made_from_preview(name)
                || name.starts_with("footage/")
                || shared
                    .get(name)
                    .is_some_and(|key| !key.is_empty() && !self.uploading.contains(key))
        };
        // The sync leaves out a case's recordings, whatever kind of file they are.
        let recordings = ["drive", "compilation"].iter().flat_map(|folder| {
            names(&dir.join(folder))
                .into_iter()
                .filter(|name| !name.ends_with(".json") && !scripts::in_the_making(name))
                .map(move |name| format!("{folder}/{name}"))
        });
        storage::footage_files(dir, true).iter().all(known)
            && recordings
                .filter(|name| is_file(&dir.join(name)))
                .all(|name| known(&name))
    }

    /// Its words, and what says where its recordings are, go last.
    fn remove_script(&mut self, dir: &Path) {
        let originals = dir.join(".originals");
        let last = [
            originals.join("held.json"),
            dir.join("edit-shared.json"),
            dir.join("script.json"),
        ];
        let mut gone = true;
        for name in names(&originals) {
            let at = originals.join(name);
            gone &= last.contains(&at) || self.remove(&at, SCRIPTS);
        }
        for name in names(dir) {
            let at = dir.join(name);
            gone &= at == originals || last.contains(&at) || self.remove(&at, SCRIPTS);
        }
        for at in last {
            gone = gone && self.remove(&at, SCRIPTS);
        }
        if gone {
            self.remove(dir, SCRIPTS);
        }
    }

    /// Drops the scripts no longer here from what this computer knows of the cloud, or all of it with the last one.
    fn forget_scripts(&mut self, data: &Path, mut ledger: Value) {
        let cloud = data.join("cloud");
        let root = scripts::scripts_root(data);
        if self.linked(&cloud) {
            return;
        }
        let left = names(&root).iter().any(|id| scripts::id_ok(id));
        if !left && !self.careful {
            for name in names(&cloud) {
                let own = name.split('.').next().is_some_and(|stem| {
                    [
                        "ledger",
                        "locks",
                        "footage",
                        "storage",
                        "archive",
                        "archive-local",
                        "deleted",
                    ]
                    .contains(&stem)
                });
                if own && (name.ends_with(".json") || is_scrap(&name)) {
                    self.remove(&cloud.join(&name), SCRIPTS);
                }
            }
            return;
        }
        let mut changed = false;
        for part in ["scripts", "attempts", "copied"] {
            if let Some(all) = ledger.get_mut(part).and_then(Value::as_object_mut) {
                let before = all.len();
                all.retain(|id, _| there(&root.join(id)));
                changed |= all.len() != before;
            }
        }
        if changed {
            step();
            let at = cloud.join("ledger.json");
            if crate::files::write_atomic(&at, ledger.to_string().as_bytes()).is_err() {
                self.stick(SCRIPTS, &at);
            }
        }
    }

    fn docs_waiting(&self, kind: &str) -> bool {
        let folder = self.home.join("team-docs").join(kind);
        names(&folder)
            .iter()
            .any(|name| doc_name(name) && doc_waits(&folder.join(name)))
    }

    fn clear_docs(&mut self) {
        let docs = self.home.join("team-docs");
        if self.linked(&docs) {
            return;
        }
        for kind in ["ideas", "thumbnails"] {
            let folder = docs.join(kind);
            if self.linked(&folder) {
                continue;
            }
            for name in names(&folder) {
                let at = folder.join(&name);
                if name == "_list.json" || is_scrap(&name) {
                    self.remove(&at, NOTES);
                } else if doc_name(&name) {
                    if doc_waits(&at) {
                        self.units.insert(format!("{kind}:{name}"));
                    } else {
                        self.remove(&at, NOTES);
                    }
                }
            }
        }
    }

    fn clear_exports(&mut self) {
        let list = self.home.join("exports.json");
        let mut theirs: HashSet<String> = HashSet::new();
        if let Ok(Some(Value::Object(mut all))) = read(&list) {
            let mut claims: HashMap<String, usize> = HashMap::new();
            for row in all.values().filter_map(Value::as_array).flatten() {
                *claims.entry(str_of(row, "path").to_owned()).or_default() += 1;
            }
            for (id, rows) in &mut all {
                let Some(rows) = rows.as_array_mut() else {
                    continue;
                };
                if self.kept.contains(id) {
                    theirs.extend(rows.iter().map(|row| str_of(row, "path").to_owned()));
                    continue;
                }
                rows.retain(|row| self.careful || self.export_stays(row, &claims));
                if self.careful {
                    for row in rows.iter() {
                        if self.edits_export(row) {
                            let named = str_of(row, "path");
                            let at = self
                                .here(named)
                                .first()
                                .map_or(named.to_owned(), |at| text(at));
                            self.units.insert(format!("export:{at}"));
                        }
                    }
                }
            }
            if !self.careful {
                all.retain(|_, rows| !rows.as_array().is_some_and(Vec::is_empty));
                step();
                if all.is_empty() {
                    self.remove(&list, EXPORTS);
                } else if crate::files::write_atomic(
                    &list,
                    Value::Object(all).to_string().as_bytes(),
                )
                .is_err()
                {
                    self.stick(EXPORTS, &list);
                }
            }
        }
        // Anything else in Edit's own exports folder was saved by someone, or can't be told not to have been.
        let folder = self.home.join("exports");
        let theirs: HashSet<PathBuf> = theirs.iter().flat_map(|path| self.here(path)).collect();
        for name in names(&folder) {
            let at = folder.join(&name);
            let stuck = self
                .stuck
                .get(EXPORTS)
                .is_some_and(|stuck| stuck.contains(&at));
            if name.starts_with('.') || theirs.contains(&at) || stuck {
                continue;
            }
            self.units.insert(format!("export:{}", text(&at)));
        }
    }

    fn edits_export(&self, row: &Value) -> bool {
        serde_json::from_value::<ExportRecord>(row.clone())
            .is_ok_and(|record| managed::edits_own(&self.home, &record))
    }

    /// Deletes a listed export that's Edit's own; whether its row stays (it couldn't be, or its drive isn't there).
    fn export_stays(&mut self, row: &Value, claims: &HashMap<String, usize>) -> bool {
        let named = str_of(row, "path");
        let path = Path::new(named);
        if row.get("managed").is_some() && crate::drives::require_blocking(path).is_err() {
            self.waiting = true;
            return true;
        }
        if claims.get(named) != Some(&1) || !self.edits_export(row) {
            return false;
        }
        let real = path.parent().and_then(|folder| folder.canonicalize().ok());
        let (Some(folder), Some(name)) = (real, path.file_name()) else {
            return false;
        };
        let at = folder.join(name);
        is_file(&at) && !self.unlink(&folder, &at, EXPORTS)
    }

    /// Projects, once everything they show to be in the cloud has gone.
    fn clear_projects(&mut self) {
        let folder = self.home.join("projects");
        let all = names(&folder);
        // Its chats and notes first, its own file after them.
        let (own, beside): (Vec<String>, Vec<String>) = all
            .into_iter()
            .partition(|name| name.strip_suffix(".json").is_some_and(valid_id));
        let stays = |work: &Self, id: &str| work.kept.contains(id) || work.held.contains(id);
        for name in &beside {
            let at = folder.join(name);
            let Some(id) = name
                .split(['.', '~'])
                .next()
                .filter(|id| valid_id(id) && name.contains('.'))
                .map(str::to_owned)
            else {
                continue;
            };
            if stays(self, &id) || !is_file(&at) {
                continue;
            }
            let known = name.ends_with(".chat.json") || name.ends_with(".draft.json");
            if is_scrap(name) || (known && !self.careful) {
                self.remove(&at, PROJECTS);
            } else {
                self.units.insert(format!("project:{id}"));
            }
        }
        for (inner, copy) in [
            ("history", false),
            ("changes", false),
            ("subtitle-fixes", false),
            ("deleted", false),
            ("revs", true),
        ] {
            let inner = folder.join(inner);
            if self.linked(&inner) {
                continue;
            }
            for name in names(&inner) {
                let stem = name.split('.').next().unwrap_or("").to_owned();
                let id = if inner.ends_with("deleted") {
                    stem.rsplit_once('-')
                        .map_or(stem.clone(), |(id, _)| id.to_owned())
                } else {
                    stem
                };
                if !valid_id(&id) || stays(self, &id) {
                    continue;
                }
                if copy || !self.careful {
                    self.remove(&inner.join(&name), PROJECTS);
                } else {
                    self.units.insert(format!("project:{id}"));
                }
            }
        }
        for name in own {
            let id = name.trim_end_matches(".json").to_owned();
            if !stays(self, &id) {
                self.remove(&folder.join(&name), PROJECTS);
            }
        }
        self.forget_projects(&folder);
    }

    /// Drops the projects no longer here from `cloud/projects.json`; the file goes with the last.
    fn forget_projects(&mut self, folder: &Path) {
        let at = self.home.join("cloud").join("projects.json");
        if self.linked(&self.home.join("cloud")) {
            return;
        }
        let Ok(Some(Value::Object(mut saved))) = read(&at) else {
            return;
        };
        let before = saved.len();
        saved.retain(|id, _| there(&folder.join(format!("{id}.json"))));
        if saved.is_empty() {
            self.remove(&at, PROJECTS);
            return;
        }
        if saved.len() == before {
            return;
        }
        // This write is newer than any project: one kept for being newer than the last says so itself from here.
        for id in &self.newer {
            if let Some(state) = saved.get_mut(id).and_then(Value::as_object_mut) {
                state.insert("dirty".to_owned(), Value::Bool(true));
            }
        }
        step();
        let text = Value::Object(saved).to_string();
        if crate::cloud_projects::write_private(&at, &text).is_err() {
            self.stick(PROJECTS, &at);
        }
    }

    /// What the person said that never went anywhere, and voice-overs, which only this computer has.
    fn clear_words(&mut self) {
        let first = self.home.join("first-prompts.json");
        let held = self.home.join("agent").join("claude-pending.json");
        let lessons = self.home.join("teaching-queue.json");
        for at in [first, held, lessons] {
            let name = at
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let said: Vec<String> = match read(&at) {
                Ok(None) => continue,
                Ok(Some(Value::Object(all))) => {
                    all.keys().map(|id| format!("project:{id}")).collect()
                }
                Ok(Some(Value::Array(all))) => all
                    .iter()
                    .enumerate()
                    .map(|(at, one)| match one.get(0).and_then(Value::as_str) {
                        Some(chat) => format!("project:{}", crate::agent::project_of(chat)),
                        None => format!("{name}:{at}"),
                    })
                    .collect(),
                _ => vec![name.clone()],
            };
            if said.is_empty() && !self.careful {
                self.remove(&at, NOTES);
            }
            self.units.extend(said);
        }
        let voice = self.home.join("voice");
        if self.linked(&voice) {
            return;
        }
        for id in names(&voice) {
            let at = voice.join(&id);
            if !is_dir(&at) {
                continue;
            }
            if names(&at).is_empty() || (id == "deleted" && !self.careful) {
                self.remove(&at, NOTES);
            } else {
                self.units.insert(format!("voice:{id}"));
            }
        }
    }

    fn clear_lists(&mut self) {
        if self.careful {
            return;
        }
        for name in LISTS.iter().copied() {
            let at = self.home.join(name);
            if !self.linked(&at) {
                self.remove(&at, NOTES);
            }
        }
        let agent = self.home.join("agent");
        if !self.linked(&agent) {
            for name in ["workspace", "typed.json", "turns-used.json"] {
                let at = agent.join(name);
                if !self.linked(&at) {
                    self.remove(&at, NOTES);
                }
            }
        }
        for (folder, starts) in [
            (
                "logs",
                &["edit.log", "serve.log", "shipped.json", "timings"][..],
            ),
            ("memory", &["record", "tight-"][..]),
        ] {
            let folder = self.home.join(folder);
            if self.linked(&folder) {
                continue;
            }
            for name in names(&folder) {
                let at = folder.join(&name);
                if starts.iter().any(|start| name.starts_with(start)) && is_file(&at) {
                    self.remove(&at, NOTES);
                }
            }
        }
    }

    /// What everything above was judged by, once there's nothing left to judge.
    fn clear_records(&mut self) {
        if self.careful {
            return;
        }
        let whole = self.kept.is_empty() && self.held.is_empty();
        let scripts = self.units.iter().any(|unit| unit.starts_with("script:"));
        let stuck = !self.stuck.is_empty();
        if whole && !scripts && !stuck {
            for name in RECORDS.iter().copied() {
                let at = self.home.join(name);
                if !self.linked(&at) {
                    self.remove(&at, NOTES);
                }
            }
        }
        if self.held.is_empty() && !stuck {
            self.remove(&self.home.join("hashes.json"), NOTES);
        }
        let cloud = self.home.join("cloud");
        if whole && !stuck && !self.linked(&cloud) {
            for name in [
                "archived.json",
                "backfill-asks",
                "effect-renders.json",
                "footage-lost.json",
                "heal-stopped.json",
                "no-footage.json",
            ] {
                let at = cloud.join(name);
                if !self.linked(&at) {
                    self.remove(&at, NOTES);
                }
            }
            for name in names(&cloud) {
                if is_scrap(&name) {
                    self.remove(&cloud.join(name), NOTES);
                }
            }
        }
        // An upload may be of something in a cache that isn't there now.
        let going = !self.uploading.is_empty() && self.uploads_left();
        let uploads = self.home.join("uploads");
        if whole && !scripts && !stuck && self.uploads_known && !going && !self.waiting {
            if !self.linked(&uploads) {
                self.remove(&uploads, NOTES);
            }
            self.remove(&self.home.join("jobs.json"), NOTES);
        }
        for name in names(&self.home) {
            let own = ["jobs", "exports", "hashes", "reviews", "opened", "watches"]
                .iter()
                .any(|stem| name.starts_with(&format!("{stem}.json.")));
            if own && is_scrap(&name) {
                self.remove(&self.home.join(&name), NOTES);
            }
        }
    }

    /// Whether any file an upload is of is still here.
    fn uploads_left(&self) -> bool {
        self.needed.iter().any(|at| there(at))
    }

    fn done(self) -> Cleared {
        let mut failed: Vec<String> = self
            .stuck
            .iter()
            .map(|(what, paths)| format!("{} {what} couldn't be removed", paths.len()))
            .collect();
        failed.extend(self.odd);
        Cleared {
            kept: u32::try_from(self.units.len()).unwrap_or(u32::MAX),
            failed,
            waiting: self.waiting,
        }
    }
}

/// Whether `path` is really under `root` (a real path), reached through no link: the same test as
/// cache_cleanup/archived.rs `inside`, for a file, a link or a folder about to go.
fn within(root: &Path, path: &Path) -> bool {
    let Some(folder) = path.parent() else {
        return false;
    };
    path != root
        && path.components().all(|part| part != Component::ParentDir)
        && folder.starts_with(root)
        && folder.canonicalize().is_ok_and(|real| real == folder)
}

fn doc_name(name: &str) -> bool {
    name != "_list.json" && name.ends_with(".json")
}

/// Whether a doc has anything the cloud hasn't, or can't be shown not to.
fn doc_waits(path: &Path) -> bool {
    match read(path) {
        Ok(Some(doc)) => {
            doc.get("waiting") != Some(&Value::Bool(false))
                || doc.get("rev").and_then(Value::as_i64).unwrap_or(0) < 1
        }
        Ok(None) => false,
        Err(()) => true,
    }
}

fn hash_of(path: &Path) -> Option<String> {
    let mut hasher = Sha256::new();
    std::io::copy(&mut std::fs::File::open(path).ok()?, &mut hasher).ok()?;
    Some(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Before each change to the disk: where a test cuts the run off.
fn step() {
    #[cfg(all(test, unix))]
    tests::step();
}

#[cfg(all(test, unix))]
mod tests;
