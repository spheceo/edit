//! The library and teaching tools (effect_tools.ts's `library`, `use_from_library`, `save_to_library`,
//! `archive_in_library`, `remember`, `draft_teaching`, `teach_drafted`, `read_skill`), with what they rest on:
//! what of an effect's folder goes into the library (effect_kept.ts) and audio files kept there (library_sounds.ts).
//!
//! What's taught is a channel's edit style: kept at its place (`<channel>--edit`, or its group's), read by the
//! places a project's channel has (skills.rs `for_place`), the channel's own winning over its group's. A project made
//! without a channel keeps nothing. A teacher keeps; anyone reads. A lesson is checked before it's kept (teaching.rs):
//! its length, a transcript pasted in, what it contradicts, what it reaches past the person's words, and one note
//! rewriting several lessons. A lesson asked to be kept before what's taught was read is queued and kept once it is.
//!
//! An effect kept carries only what its page draws from (`needed`): the agent's references and tests stay out, and
//! footage handed to it from this project (`.given.json`) is given again wherever it's used. An audio file kept from a
//! project's media is `audio.<ext>` beside `library-sound.json` (its name, length, sha256 and the gain and start it was
//! taught with); a lesson may require such sounds in the intro with one line (`[requires-intro-sounds: …]`), and
//! reading that lesson brings them into the project.
//!
//! The teaching draft holds lessons for any of the channel's lanes, and effects: an edit lesson is kept as `remember`
//! keeps one, another lane's (script, ideas, thumbnails) as that lane's own agent does (lanes.rs).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use edit_core::{ClipContent, LibraryKind, MediaKind};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::agent_library::{self as library, Item, Version};
use crate::asked_before;
use crate::effect_tools::{settings, text, Answer, Call, Content};
use crate::effects::{self, fonts};
use crate::lanes;
use crate::skills::{self, Keeping};
use crate::teaching::{self, Draft, DraftEffect, DraftLesson};
use crate::App;

/// A sound made in code: its page (effects.ts `SOUND_ENTRY`).
pub const SOUND_ENTRY: &str = "sound.html";

fn fixed(value: f64, places: usize) -> String {
    format!("{value:.places$}")
}

fn signed(value: f64, places: usize) -> String {
    let said = fixed(value, places);
    if said.starts_with('-') {
        said
    } else {
        format!("+{said}")
    }
}

fn string<'a>(args: &'a Value, name: &str) -> Option<&'a str> {
    args.get(name).and_then(Value::as_str)
}

fn filled<'a>(args: &'a Value, name: &str) -> Option<&'a str> {
    string(args, name).filter(|value| !value.trim().is_empty())
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    crate::spawn_blocking(work)
        .await
        .map_err(|error| format!("it crashed ({error}); this is a bug in Edit"))?
}

fn project_of(app: &App, id: &str) -> Result<Arc<edit_core::Project>, String> {
    app.store
        .get(id)
        .map(|live| live.project)
        .ok_or_else(|| "no such project".to_owned())
}

fn cloud_on(app: &App) -> Result<(), String> {
    if library::enabled(app) {
        Ok(())
    } else {
        Err("The library needs this computer signed in to Edit: nothing is kept or shared signed out".to_owned())
    }
}

const NOT_TEACHER: &str = "is a teacher's to do (agent.teach; admins have it): this computer's account isn't one. Say so to the person: an admin can make them a teacher at accounts.spheceo.com.";

/// A teacher's tool: refused, in words, to anyone else, and while what's taught hasn't been read.
fn teacher_only(app: &App, what: &str) -> Result<(), String> {
    if !skills::teacher(app) {
        return Err(format!("{what} {NOT_TEACHER}"));
    }
    if !skills::known(app) {
        return Err("What's taught couldn't be read from Edit's cloud yet, so nothing is kept now. Say so to the person, and keep it in a moment, once it reads.".to_owned());
    }
    Ok(())
}

/// The project's places in the library (its channel's edit lane, then its group's; empty without a channel), what's
/// taught and the channels read fresh enough: a group made since the turn began decides where a lesson is kept.
pub async fn place_here(app: &Arc<App>, project: &str) -> Vec<String> {
    tokio::join!(skills::refresh(app), crate::channels::refresh(app));
    app.store
        .get(project)
        .map(|live| skills::places_of_project(&live.project))
        .unwrap_or_default()
}

const NO_CHANNEL: &str = "This project isn't a channel's, so nothing is kept from it: what's taught is a channel's edit style. Say so to the person: an edit made for a channel (New edit, Channel) keeps what it's taught.";

fn channel_of(app: &App, project: &str) -> Option<String> {
    app.store
        .get(project)
        .and_then(|live| live.project.channel.clone())
        .filter(|channel| !channel.is_empty())
}

/// Where what's taught here is kept: the channel's edit style, its group's unless `given` says this channel alone.
fn kept_in(app: &App, project: &str, given: Option<&Value>) -> Result<(String, String), String> {
    let channel = channel_of(app, project).ok_or(NO_CHANNEL)?;
    app.channels.kept_in(&channel, "edit", given)
}

/// A library kind as the agent names it: effect (a template), sound or font.
fn kind_arg(value: Option<&Value>) -> Result<&'static str, String> {
    match value.and_then(Value::as_str) {
        Some("effect") => Ok("template"),
        Some("sound") => Ok("sound"),
        Some("font") => Ok("font"),
        _ => Err("kind is effect, sound or font".to_owned()),
    }
}

fn key_of(kind: &str, name: &str) -> String {
    match kind {
        "template" => library::template_key(name),
        "font" => library::font_key(name),
        _ => library::sound_key(name),
    }
}

fn kind_word(kind: &str) -> &'static str {
    match kind {
        "template" => "effect",
        "font" => "font",
        "skill" => "skill",
        _ => "sound",
    }
}

/// A name the library takes: lower-case letters, digits and hyphens.
pub fn library_name(value: Option<&Value>, what: &str) -> Result<String, String> {
    let said = value.and_then(Value::as_str).unwrap_or_default();
    let mut chars = said.chars();
    let good = chars
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && said.len() <= 60
        && chars.all(|one| one.is_ascii_lowercase() || one.is_ascii_digit() || one == '-');
    if good {
        Ok(said.to_owned())
    } else {
        let shown = match value {
            Some(Value::String(said)) => said.clone(),
            Some(other) => other.to_string(),
            None => "undefined".to_owned(),
        };
        Err(format!(
            "{what} is lower-case letters, digits and hyphens: \"{shown}\" isn't"
        ))
    }
}

fn version_arg(args: &Value) -> Option<u64> {
    args.get("version").and_then(Value::as_u64)
}

// ── What of an effect's folder is kept (effect_kept.ts) ──

/// What effect_footage handed an effect: each file by its path in the folder, and what's expected there.
pub const GIVEN: &str = ".given.json";
/// What each file handed was made from here (this project's note, never kept).
pub const SOURCES: &str = ".sources.json";

/// What effect_footage handed the effect in `dir` (empty when nothing, or unreadable).
pub fn given(dir: &Path) -> serde_json::Map<String, Value> {
    std::fs::read_to_string(dir.join(GIVEN))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|read| read.as_object().cloned())
        .unwrap_or_default()
}

/// What a file handed says to another project: only what's expected there.
fn shareable(path: &str, said: &Value) -> Value {
    let kind = said
        .get("kind")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if path.ends_with(".levels.js") {
                "levels".to_owned()
            } else if path.ends_with(".wave.js") {
                "wave".to_owned()
            } else {
                "picture".to_owned()
            }
        });
    let number = |name: &str| said.get(name).and_then(Value::as_f64);
    let seconds = number("seconds")
        .or_else(|| Some(number("end")? - number("start")?))
        .unwrap_or(0.0);
    let mut out = json!({ "kind": kind, "seconds": (seconds * 100.0).round() / 100.0 });
    if kind == "picture" {
        if let (Some(width), Some(height), Some(fields)) =
            (number("width"), number("height"), out.as_object_mut())
        {
            fields.insert("width".into(), json!(width));
            fields.insert("height".into(), json!(height));
        }
    }
    out
}

fn write_json(path: &Path, value: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|error| error.to_string())?;
    crate::files::write_atomic(path, text.as_bytes()).map_err(|error| error.to_string())
}

/// Notes footage handed to the effect in `dir`: its picture, its sound's levels and wave, the seconds they hold.
pub fn note_given(
    dir: &Path,
    video: Option<&str>,
    levels: Option<&str>,
    wave: Option<&str>,
    seconds: f64,
    size: (u32, u32),
) -> Result<(), String> {
    let mut now = given(dir);
    if let Some(video) = video {
        now.insert(
            video.to_owned(),
            shareable(video, &json!({ "kind": "picture", "seconds": seconds, "width": size.0, "height": size.1 })),
        );
    }
    if let Some(levels) = levels {
        now.insert(
            levels.to_owned(),
            shareable(levels, &json!({ "kind": "levels", "seconds": seconds })),
        );
    }
    if let Some(wave) = wave {
        now.insert(
            wave.to_owned(),
            shareable(wave, &json!({ "kind": "wave", "seconds": seconds })),
        );
    }
    write_json(&dir.join(GIVEN), &Value::Object(now))
}

/// Notes that `file` of the effect in `dir` was made from `media`'s seconds `from`..`to`.
pub fn note_source(dir: &Path, file: &str, media: &str, from: f64, to: f64) -> Result<(), String> {
    let mut now = std::fs::read_to_string(dir.join(SOURCES))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|read| read.as_object().cloned())
        .unwrap_or_default();
    now.insert(
        file.to_owned(),
        json!({ "media": media, "from": from, "to": to }),
    );
    write_json(&dir.join(SOURCES), &Value::Object(now))
}

/// The note of what was handed, as it goes into the library: a project's media named nowhere.
fn for_library(dir: &Path) -> Result<(), String> {
    let now = given(dir);
    if now.is_empty() {
        return Ok(());
    }
    let shared: serde_json::Map<String, Value> = now
        .iter()
        .map(|(path, said)| (path.clone(), shareable(path, said)))
        .collect();
    write_json(&dir.join(GIVEN), &Value::Object(shared))
}

/// Notes that the folder `dir` is library item `name`.
fn note_from(dir: &Path, name: &str, version: &Version) -> Result<(), String> {
    crate::files::write_atomic(
        &dir.join(effects::FROM),
        json!({ "name": name, "key":version.key, "n":version.n })
            .to_string()
            .as_bytes(),
    )
    .map_err(|error| error.to_string())
}

fn reads_as_text(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [
        ".html", ".htm", ".js", ".mjs", ".css", ".json", ".svg", ".txt",
    ]
    .iter()
    .any(|end| lower.ends_with(end))
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Whether `text` names `path` (a file of the folder), as written or as a URL would, or a folder it's in.
fn names(text: &str, path: &str) -> bool {
    let name = base_name(path);
    let encoded = name.replace(' ', "%20");
    if text.contains(name) || text.contains(&encoded) || text.contains(path) {
        return true;
    }
    match path.rsplit_once('/') {
        Some((folder, _)) => text.contains(&format!("{folder}/")),
        None => false,
    }
}

fn normal(path: &str) -> String {
    let path = path.trim_start_matches("./");
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn entry_in(dir: &Path, sound: bool) -> &'static str {
    if sound {
        SOUND_ENTRY
    } else if !dir.join(effects::ENTRY).is_file() && dir.join(effects::FAST_ENTRY).is_file() {
        effects::FAST_ENTRY
    } else {
        effects::ENTRY
    }
}

/// What of a folder is kept, and what's left out (with its size).
pub struct Needed {
    pub keep: Vec<String>,
    pub left: Vec<(String, u64)>,
}

/// The files of `dir` the page at `entry` draws from: `entry`, every file a page, script or style it reaches names,
/// and Edit's own marks (dot files). Footage given from this project is left out unless `also` names it.
pub fn needed(dir: &Path, entry: &str, also: &[String]) -> Result<Needed, String> {
    let all: Vec<(String, u64)> = effects::files_in(dir)
        .map_err(|error| error.to_string())?
        .into_iter()
        .map(|file| (file.0, file.1))
        .collect();
    let handed: HashSet<String> = given(dir).keys().cloned().collect();
    let mut keep: HashSet<String> = HashSet::from([entry.to_owned()]);
    let mut queue = std::collections::VecDeque::from([entry.to_owned()]);
    while let Some(at) = queue.pop_front() {
        if !reads_as_text(&at) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(dir.join(&at)) else {
            continue;
        };
        for (path, _) in &all {
            if keep.contains(path) || handed.contains(path) || !names(&text, path) {
                continue;
            }
            keep.insert(path.clone());
            queue.push_back(path.clone());
        }
    }
    let has_settings =
        matches!(entry, effects::ENTRY | effects::FAST_ENTRY) && settings::managed(dir);
    for (path, _) in &all {
        // Sidecars describe the instance. Their defaults may name example
        // assets that are no longer in use, so don't follow those references.
        if has_settings
            && matches!(
                path.as_str(),
                edit_effect_spec::SPEC | edit_effect_spec::VALUES
            )
        {
            keep.insert(path.clone());
        }
        if base_name(path).starts_with('.')
            && !path.contains('/')
            && path != effects::FROM
            && path != SOURCES
        {
            keep.insert(path.clone());
        }
    }
    for one in also {
        let path = normal(one);
        if !all.iter().any(|(there, _)| *there == path) {
            return Err(format!("there's no {one} in the effect's folder (also names its files as they are inside it, such as img/top.png)"));
        }
        keep.insert(path);
    }
    Ok(Needed {
        keep: all
            .iter()
            .filter(|(path, _)| keep.contains(path))
            .map(|(path, _)| path.clone())
            .collect(),
        left: all
            .into_iter()
            .filter(|(path, _)| !keep.contains(path) && path != effects::FROM && path != SOURCES)
            .collect(),
    })
}

/// Bytes, said short (14 MB, 820 KB).
pub fn size_text(bytes: u64) -> String {
    if bytes >= 1_000_000 {
        let places = if bytes >= 10_000_000 { 0 } else { 1 };
        format!("{} MB", fixed(bytes as f64 / 1_000_000.0, places))
    } else {
        format!("{} KB", ((bytes as f64 / 1000.0).round() as u64).max(1))
    }
}

// ── The library's fonts (fonts.ts `refreshCloud`) ──

/// The library's fonts read again (each version's folder fetched once into the cache), for every effect.
pub async fn refresh_cloud_fonts(app: &Arc<App>) -> Vec<fonts::Font> {
    if !library::enabled(app) {
        return app.effects.cloud_fonts.read().clone();
    }
    match library::list(app, "font", false).await {
        Ok(items) => {
            let mut next = Vec::new();
            for item in items {
                let dir = app
                    .store
                    .cache_dir()
                    .join("v2-fonts")
                    .join(format!("{}-v{}", item.name, item.current));
                if !dir.join(fonts::MANIFEST).is_file() {
                    if let Err(error) = library::fetch_into(
                        app,
                        &library::font_key(&item.name),
                        Some(item.current),
                        &dir,
                    )
                    .await
                    {
                        crate::diag::warn(
                            "effects",
                            &format!("The library's font {} wasn't read: {error}", item.name),
                        );
                        continue;
                    }
                }
                if let Some(font) = fonts::read(&dir, &item.name) {
                    next.push(font);
                }
            }
            app.effects.cloud_fonts.write().clone_from(&next);
            next
        }
        Err(error) => {
            crate::diag::warn(
                "effects",
                &format!("The library's fonts weren't read: {error}"),
            );
            app.effects.cloud_fonts.read().clone()
        }
    }
}

// ── Audio files in the library (library_sounds.ts) ──

pub const META_FILE: &str = "library-sound.json";
const META_TYPE: &str = "edit-library-sound";
const AUDIO_BASE: &str = "audio";

/// An audio file's library metadata, immutable with its version.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AudioMeta {
    #[serde(rename = "type")]
    pub kind: String,
    pub version: u32,
    pub audio: String,
    pub filename: String,
    pub extension: String,
    pub duration: f64,
    pub volume_db: f64,
    pub source_in: f64,
    pub sha256: String,
    #[serde(default)]
    pub cloud: Option<Value>,
    #[serde(default)]
    pub library: Option<String>,
    #[serde(default)]
    pub markers: Vec<Value>,
}

/// Whether a library version is an audio file rather than a coded sound.
pub fn is_audio_files(files: Option<&[library::File]>) -> bool {
    let files = files.unwrap_or_default();
    files.iter().any(|file| file.path == META_FILE)
        && files
            .iter()
            .any(|file| file.path.starts_with(&format!("{AUDIO_BASE}.")))
}

/// A file name safe as one path segment.
fn clean_filename(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|one| {
            if one == '/' || one == '\\' || one.is_control() {
                '_'
            } else {
                one
            }
        })
        .collect();
    let clean = clean.trim().to_owned();
    if clean.is_empty() || clean == "." || clean == ".." {
        "sound.wav".to_owned()
    } else {
        clean
    }
}

/// A library item name from a media file's name (its stem), lower-case as library names are.
pub fn slugify(name: &str) -> String {
    let stem = match name.rsplit_once('.') {
        Some((stem, ext)) if !ext.is_empty() && !ext.contains(' ') => stem,
        _ => name,
    };
    let mut out = String::new();
    for one in stem.to_lowercase().chars() {
        if one.is_ascii_lowercase() || one.is_ascii_digit() {
            out.push(one);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out: String = out.trim_matches('-').chars().take(60).collect();
    out.trim_end_matches('-').to_owned()
}

fn extension_in(filename: &str) -> Option<String> {
    let (_, ext) = filename.rsplit_once('.')?;
    (!ext.is_empty() && ext.len() <= 8 && ext.chars().all(|one| one.is_ascii_alphanumeric()))
        .then(|| ext.to_ascii_lowercase())
}

/// The media's file name, its extension found in its cloud original or local path when its display name drops it.
fn filename_of(media: &edit_core::Media) -> Result<(String, String), String> {
    let filename = clean_filename(&media.name);
    if let Some(ext) = extension_in(&filename) {
        return Ok((filename, ext));
    }
    let original = media
        .cloud
        .as_ref()
        .map(|cloud| cloud.original.clone())
        .unwrap_or_else(|| {
            media
                .path
                .split(['?', '#'])
                .next()
                .unwrap_or_default()
                .to_owned()
        });
    let ext = extension_in(base_name(&original))
        .ok_or_else(|| format!("{} has no audio file extension", media.name))?;
    Ok((format!("{filename}.{ext}"), ext))
}

async fn copy_media_bytes(
    app: &Arc<App>,
    media: &edit_core::Media,
    target: &Path,
) -> Result<(), String> {
    let path = PathBuf::from(&media.path);
    if crate::drives::present(&path)
        .await
        .map_err(|why| why.to_string())?
    {
        let target = target.to_path_buf();
        return blocking(move || {
            std::fs::copy(&path, &target)
                .map(|_| ())
                .map_err(|error| error.to_string())
        })
        .await;
    }
    if let Some(original) = media.cloud.as_ref().map(|cloud| cloud.original.clone()) {
        if crate::cloud::valid_key(&original) {
            let cache = app.store.cache_dir();
            let key = original.clone();
            let local =
                blocking(move || crate::cloud_media::local_original_checked(&cache, &key, true))
                    .await?;
            if let Some(local) = local {
                let target = target.to_path_buf();
                return blocking(move || {
                    std::fs::copy(&local, &target)
                        .map(|_| ())
                        .map_err(|error| error.to_string())
                })
                .await;
            }
            return crate::cloud_media::fetch_key(app, &original, target).await;
        }
    }
    Err(format!(
        "{}'s bytes aren't on this computer or in Edit's cloud",
        media.name
    ))
}

async fn sha256_of(app: &Arc<App>, path: &Path) -> Result<String, String> {
    let (app, path) = (Arc::clone(app), path.to_path_buf());
    blocking(move || crate::cloud_media::sha256_file(&app, &path)).await
}

/// Stages `media` as a library-audio version in `dir` (one audio file plus its metadata).
async fn stage_from_media(
    app: &Arc<App>,
    media: &edit_core::Media,
    dir: &Path,
    volume_db: f64,
    source_in: f64,
) -> Result<AudioMeta, String> {
    let (filename, extension) = filename_of(media)?;
    let audio = format!("{AUDIO_BASE}.{extension}");
    let target = dir.join(&audio);
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    copy_media_bytes(app, media, &target).await?;
    let sha256 = sha256_of(app, &target).await?;
    let meta = AudioMeta {
        kind: META_TYPE.to_owned(),
        version: 1,
        audio,
        filename,
        extension,
        duration: media.duration,
        volume_db: f64::from(volume_db as f32),
        source_in,
        sha256,
        cloud: media
            .cloud
            .as_ref()
            .and_then(|cloud| serde_json::to_value(cloud).ok()),
        library: Some(match media.library {
            Some(LibraryKind::Music) => "music".to_owned(),
            _ => "sfx".to_owned(),
        }),
        markers: media
            .markers
            .iter()
            .filter_map(|marker| serde_json::to_value(marker).ok())
            .collect(),
    };
    let text = serde_json::to_string_pretty(&meta).map_err(|error| error.to_string())?;
    std::fs::write(dir.join(META_FILE), format!("{text}\n")).map_err(|error| error.to_string())?;
    Ok(meta)
}

fn parse_meta(value: Value) -> Option<AudioMeta> {
    let meta: AudioMeta = serde_json::from_value(value).ok()?;
    let hex = meta.sha256.len() == 64
        && meta
            .sha256
            .chars()
            .all(|one| one.is_ascii_hexdigit() && !one.is_ascii_uppercase());
    (meta.kind == META_TYPE
        && meta.version == 1
        && meta.duration.is_finite()
        && meta.volume_db.is_finite()
        && meta.source_in.is_finite()
        && hex)
        .then_some(meta)
}

/// A library sound's metadata (version `n`, or the item's current one): None for a coded sound.
pub async fn read_meta(
    app: &Arc<App>,
    item: &Item,
    n: Option<u64>,
) -> Result<Option<(Version, AudioMeta)>, String> {
    let version = match n {
        None => skills::current(app, item).await?,
        Some(n) => skills::numbered(app, &item.key, n).await?,
    };
    let Some(version) = version else {
        return Ok(None);
    };
    if !is_audio_files(version.files.as_deref()) {
        return Ok(None);
    }
    let Some(entry) = version
        .files
        .as_deref()
        .unwrap_or_default()
        .iter()
        .find(|file| file.path == META_FILE)
        .cloned()
    else {
        return Ok(None);
    };
    if let Some(meta) = app.skills.audio_meta.lock().get(&entry.sha256).cloned() {
        return Ok(Some((version, meta)));
    }
    let scratch = effects::Scratch::new(&app.store.cache_dir(), "library-sound-meta")
        .map_err(|error| error.to_string())?;
    let target = scratch.path().join(META_FILE);
    app.cloud
        .download(&library::file_key(&entry.sha256), &target, None)
        .await
        .map_err(|error| error.message().to_owned())?;
    let read = std::fs::read_to_string(&target).map_err(|error| error.to_string())?;
    let meta = serde_json::from_str::<Value>(&read)
        .ok()
        .and_then(parse_meta);
    if let Some(value) = &meta {
        let mut known = app.skills.audio_meta.lock();
        if known.len() >= 5000 {
            known.clear();
        }
        known.insert(entry.sha256, value.clone());
    }
    Ok(meta.map(|meta| (version, meta)))
}

const REQUIRES: &str = "[requires-intro-sounds:";

fn requirement_of(line: &str) -> Option<&str> {
    let line = line.trim();
    let lower = line.to_ascii_lowercase();
    if !lower.starts_with(REQUIRES) || !line.ends_with(']') {
        return None;
    }
    let inner = line
        .get(REQUIRES.len()..line.len().saturating_sub(1))?
        .trim();
    (!inner.is_empty() && !inner.contains(']')).then_some(inner)
}

/// Library sound names a lesson requires in the intro, in order, duplicates removed.
pub fn required_in_lesson(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let Some(inner) = requirement_of(line) else {
            continue;
        };
        for one in inner.split(',') {
            let name = one.trim();
            if !name.is_empty() && !out.iter().any(|there| there == name) {
                out.push(name.to_owned());
            }
        }
    }
    out
}

/// `text` with its required-intro-sounds line replaced (or removed with an empty list).
pub fn with_required(text: &str, names: &[String]) -> String {
    let clean = text
        .split('\n')
        .filter(|line| requirement_of(line).is_none())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned();
    if names.is_empty() {
        clean
    } else {
        format!("{clean}\n\n[requires-intro-sounds: {}]", names.join(", "))
    }
}

/// An audio library item brought into a project's media.
pub struct Brought {
    pub media: String,
    pub version: Version,
    pub meta: AudioMeta,
    pub already: bool,
}

/// The project's audio media already holding `sha256` (its cloud identity, else its bytes hashed).
async fn media_with(app: &Arc<App>, project: &edit_core::Project, sha256: &str) -> Option<String> {
    let source = format!("sha256:{sha256}");
    if let Some(found) = project.media.iter().find(|media| {
        media
            .cloud
            .as_ref()
            .is_some_and(|cloud| cloud.source == source)
    }) {
        return Some(found.id.clone());
    }
    for media in &project.media {
        let path = PathBuf::from(&media.path);
        if media.kind != MediaKind::Audio || !crate::drives::present(&path).await.unwrap_or(false) {
            continue;
        }
        if sha256_of(app, &path).await.is_ok_and(|sha| sha == sha256) {
            return Some(media.id.clone());
        }
    }
    None
}

/// Marks media as the library sound it is (music or sfx), with its markers when it has none.
fn note_in_project(app: &App, project: &str, media: &str, meta: &AudioMeta) {
    let kind = if meta.library.as_deref() == Some("music") {
        LibraryKind::Music
    } else {
        LibraryKind::Sfx
    };
    let markers: Vec<edit_core::Marker> = meta
        .markers
        .iter()
        .filter_map(|marker| serde_json::from_value(marker.clone()).ok())
        .collect();
    let Some(live) = app.store.get(project) else {
        return;
    };
    let Some(there) = live.project.media.iter().find(|one| one.id == media) else {
        return;
    };
    if there.library.is_some() && (markers.is_empty() || !there.markers.is_empty()) {
        return;
    }
    let _ = app.store.update(project, "agent", |edited| {
        if let Some(one) = edited.media.iter_mut().find(|one| one.id == media) {
            if one.library.is_none() {
                one.library = Some(kind);
            }
            if !markers.is_empty() && one.markers.is_empty() {
                one.markers.clone_from(&markers);
            }
        }
        Ok(())
    });
}

/// Brings an audio library item into a project's media (once, by content hash): kept beside the project's uploads.
pub async fn ensure_in_project(
    app: &Arc<App>,
    project: &str,
    item: &Item,
    n: Option<u64>,
) -> Result<Brought, String> {
    let (version, meta) = read_meta(app, item, n)
        .await?
        .ok_or_else(|| format!("{} isn't an audio file in the library", item.name))?;
    let now = project_of(app, project)?;
    if let Some(media) = media_with(app, &now, &meta.sha256).await {
        note_in_project(app, project, &media, &meta);
        return Ok(Brought {
            media,
            version,
            meta,
            already: true,
        });
    }
    let held = {
        let key = format!("{project}:{}", meta.sha256);
        let mut bringing = BRINGING.lock();
        Arc::clone(bringing.entry(key).or_default())
    };
    let _one_at_a_time = held.lock().await;
    let again = project_of(app, project)?;
    if let Some(media) = media_with(app, &again, &meta.sha256).await {
        note_in_project(app, project, &media, &meta);
        return Ok(Brought {
            media,
            version,
            meta,
            already: true,
        });
    }
    let short: String = meta.sha256.chars().take(16).collect();
    let dir = app.store.uploads_dir(project).join("library").join(short);
    let scratch = effects::Scratch::new(&app.store.cache_dir(), "library-sound")
        .map_err(|error| error.to_string())?;
    let files = version.files.clone().unwrap_or_default();
    library::get_files(app, &files, &scratch.path().join("item")).await?;
    let audio = scratch.path().join("item").join(&meta.audio);
    if sha256_of(app, &audio).await? != meta.sha256 {
        return Err(format!(
            "{}'s audio file doesn't match its library metadata",
            item.name
        ));
    }
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let named = dir.join(clean_filename(&meta.filename));
    std::fs::copy(&audio, &named).map_err(|error| error.to_string())?;
    let (app2, id, path) = (
        Arc::clone(app),
        project.to_owned(),
        named.to_string_lossy().into_owned(),
    );
    let imported =
        blocking(move || crate::import::import_paths(&app2, &id, &[path], false, "agent")).await?;
    let media = imported.added.first().cloned().ok_or_else(|| {
        format!(
            "couldn't import {}: {}",
            meta.filename,
            if imported.errors.is_empty() {
                "import failed".to_owned()
            } else {
                imported.errors.join("; ")
            }
        )
    })?;
    note_in_project(app, project, &media, &meta);
    Ok(Brought {
        media,
        version,
        meta,
        already: false,
    })
}

/// Imports under way, by project and content hash: two agents asking together add the sound once.
static BRINGING: std::sync::LazyLock<
    parking_lot::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
> = std::sync::LazyLock::new(Default::default);

/// Brings every intro sound required by `text` into the project; the lines read_skill adds.
pub async fn ensure_required(
    app: &Arc<App>,
    project: &str,
    text: &str,
) -> Result<Vec<String>, String> {
    let names = required_in_lesson(text);
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let now = project_of(app, project)?;
    let places = skills::places_of_project(&now);
    let items = skills::for_place(&library::list(app, "sound", false).await?, &places);
    let mut lines = Vec::new();
    for name in names {
        let Some(item) = items.iter().find(|one| one.name == name) else {
            lines.push(format!("{name}: not in this channel/group library"));
            continue;
        };
        match ensure_in_project(app, project, item, None).await {
            Ok(brought) => lines.push(format!(
                "{name}: media {}{}, {}, {} s, default source_in {} s and volume_db {} dB",
                brought.media,
                if brought.already {
                    " (already here)"
                } else {
                    ""
                },
                brought.meta.filename,
                fixed(brought.meta.duration, 2),
                fixed(brought.meta.source_in, 2),
                signed(brought.meta.volume_db, 1)
            )),
            Err(error) => lines.push(format!("{name}: couldn't be brought in ({error})")),
        }
    }
    Ok(lines)
}

// ── library ──

pub async fn library_tool(call: Call) -> Answer {
    let (app, project, args) = (&call.app, call.project.as_str(), &call.args);
    project_of(app, project)?;
    cloud_on(app)?;
    let kind = kind_arg(args.get("kind"))?;
    let words: Vec<String> = string(args, "query")
        .map(|query| {
            query
                .to_lowercase()
                .split_whitespace()
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let here = place_here(app, project).await;
    if args.get("name").is_some_and(Value::is_string) && kind != "font" {
        return read_one(&call, kind, &library_name(args.get("name"), "name")?, &here).await;
    }
    let all = library::list(app, kind, args.get("archived") == Some(&Value::Bool(true))).await?;
    let listed: Vec<Item> = if kind == "font" {
        all
    } else {
        skills::for_place(&all, &here)
    }
    .into_iter()
    .filter(|one| {
        let said = format!(
            "{} {} {}",
            one.name,
            one.category.as_deref().unwrap_or_default(),
            one.note.as_deref().unwrap_or_default()
        )
        .to_lowercase();
        words.iter().all(|word| said.contains(word.as_str()))
    })
    .collect();
    let query = string(args, "query").unwrap_or_default();
    if kind == "font" {
        let kept = refresh_cloud_fonts(app).await;
        if listed.is_empty() {
            return Ok(text(if words.is_empty() {
                "No fonts in Edit's library yet: fetch_font one, and it's kept (save_to_library kind font) when the person says to.".to_owned()
            } else {
                format!("No fonts match \"{query}\".")
            }));
        }
        let lines: Vec<String> = listed
            .iter()
            .map(|one| {
                let font = kept.iter().find(|mine| mine.slug == one.name);
                let faces = font.map_or_else(
                    || "?".to_owned(),
                    |font| {
                        font.faces
                            .iter()
                            .map(|face| {
                                format!(
                                    "{}{}",
                                    face.weight,
                                    if face.style == "italic" {
                                        " italic"
                                    } else {
                                        ""
                                    }
                                )
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    },
                );
                format!(
                    "- {}{}: \"{}\" ({faces}) [{}]: {}",
                    one.name,
                    if one.archived { " (put away)" } else { "" },
                    font.map_or(one.name.as_str(), |font| font.family.as_str()),
                    one.category.as_deref().unwrap_or("no category"),
                    one.note.as_deref().unwrap_or_default()
                )
            })
            .collect();
        return Ok(text(format!(
            "{}\nEach is there in every effect by its family name, as Edit's own faces are.",
            lines.join("\n")
        )));
    }
    let elsewhere = if kind == "sound" && !words.is_empty() {
        sounds_elsewhere(app, project, &words).await
    } else {
        String::new()
    };
    let what = if kind == "template" {
        "effects"
    } else {
        "sounds"
    };
    if listed.is_empty() {
        let none = if words.is_empty() {
            format!("No {what} in Edit's library yet: write one, and it's kept when the person says to.")
        } else {
            format!(
                "No {}{what} match \"{query}\".",
                if kind == "sound" { "coded " } else { "" }
            )
        };
        return Ok(text(format!("{none}{elsewhere}")));
    }
    let lines: Vec<String> = listed
        .iter()
        .map(|one| {
            format!(
                "- {}{} [{}; {}]: {}{}",
                one.name,
                if one.archived { " (put away)" } else { "" },
                one.category.as_deref().unwrap_or("no category"),
                skills::origin_of(&one.key, &here),
                one.note.as_deref().unwrap_or_default(),
                one.brief
                    .as_deref()
                    .map(|brief| format!(" To change it: {brief}"))
                    .unwrap_or_default()
            )
        })
        .collect();
    Ok(text(format!("{}{elsewhere}", lines.join("\n"))))
}

/// Read only settings sources by default. No media or renderer source in the
/// conversation unless the agent explicitly asks for the implementation.
async fn read_one(call: &Call, kind: &str, name: &str, here: &[String]) -> Answer {
    let app = &call.app;
    let found = skills::for_place(&library::list(app, kind, false).await?, here)
        .into_iter()
        .find(|one| one.name == name)
        .ok_or_else(|| {
            format!(
                "no {} {name} in the library this project can use (library lists them)",
                kind_word(kind)
            )
        })?;
    let listed = skills::current(app, &found).await?;
    if is_audio_files(listed.as_ref().and_then(|one| one.files.as_deref())) {
        let (version, meta) = read_meta(app, &found, None)
            .await?
            .ok_or_else(|| format!("{name}'s library audio metadata can't be read"))?;
        return Ok(text(format!(
            "{} (version {}; {}) [{}]: {}\nAudio file: {}, {} s, sha256 {}, default source_in {} s and volume_db {} dB. use_from_library brings it into this project's media; place it as an audio clip.",
            found.name,
            version.n,
            skills::origin_of(&found.key, here),
            found.category.as_deref().unwrap_or("no category"),
            found.note.as_deref().unwrap_or_default(),
            meta.filename,
            fixed(meta.duration, 2),
            meta.sha256,
            fixed(meta.source_in, 2),
            signed(meta.volume_db, 1)
        )));
    }
    let scratch = effects::Scratch::new(&app.store.cache_dir(), "library-read")
        .map_err(|error| error.to_string())?;
    let into = scratch.path().join("item");
    let version = listed.as_ref().ok_or("Missing library version")?;
    let files = version.files.as_ref().ok_or("Missing library files")?;
    if kind == "template" && string(&call.args, "detail") != Some("source") {
        let inputs = files
            .iter()
            .filter(|f| edit_effect_spec::INPUTS.contains(&f.path.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        library::get_files(app, &inputs, &into).await?;
        let view = settings::inspect(call, &into, files).await?;
        return Ok(text(format!(
            "{} (version {}, latest {}, {}): {}\n{}\n{}",
            found.name,
            version.n,
            found.latest,
            skills::origin_of(&found.key, here),
            found.note.as_deref().unwrap_or_default(),
            found.brief.as_deref().unwrap_or_default(),
            view
        )));
    }
    let entry = if kind == "sound" {
        SOUND_ENTRY
    } else {
        effects::ENTRY
    };
    let page = files
        .iter()
        .find(|f| f.path == entry)
        .or_else(|| {
            files
                .iter()
                .find(|f| kind == "template" && f.path == effects::FAST_ENTRY)
        })
        .ok_or_else(|| format!("{name} has no {entry}"))?;
    library::get_files(app, std::slice::from_ref(page), &into).await?;
    let code = tokio::fs::read_to_string(into.join(&page.path))
        .await
        .map_err(|e| e.to_string())?;
    let files: Vec<String> = files
        .iter()
        .filter(|file| file.path != page.path)
        .map(|file| file.path.clone())
        .collect();
    let most = 60_000;
    let beside = if files.is_empty() {
        String::new()
    } else {
        format!(
            "\nBeside its page: {}{}",
            files
                .iter()
                .take(40)
                .cloned()
                .collect::<Vec<_>>()
                .join(", "),
            if files.len() > 40 { ", …" } else { "" }
        )
    };
    let length = teaching::js_len(&code);
    let shown = if length > most {
        let cut: String = code.chars().take(most).collect();
        format!(
            "{cut}\n… ({} more characters: use_from_library brings it in whole)",
            length - most
        )
    } else {
        code
    };
    Ok(text(format!(
        "{} (version {}; {}) [{}]: {}{}{beside}\n\n{shown}",
        found.name,
        version.n,
        skills::origin_of(&found.key, here),
        found.category.as_deref().unwrap_or("no category"),
        found.note.as_deref().unwrap_or_default(),
        found
            .brief
            .as_deref()
            .map(|brief| format!("\nTo change it: {brief}"))
            .unwrap_or_default()
    )))
}

/// The sound files named like `words` in the team's sound library and in this channel's other edits: "" when none.
async fn sounds_elsewhere(app: &Arc<App>, project: &str, words: &[String]) -> String {
    let has = |said: &str| {
        let lower = said.to_lowercase();
        words.iter().all(|word| lower.contains(word.as_str()))
    };
    let mut parts = Vec::new();
    if let Ok(listing) = crate::library::list(app, false).await {
        let drive: Vec<String> = listing
            .sounds
            .iter()
            .filter(|sound| {
                has(&format!(
                    "{} {} {}",
                    sound.name,
                    sound.category,
                    sound.note.as_deref().unwrap_or_default()
                ))
            })
            .take(12)
            .map(|sound| {
                format!(
                    "- {} | {} ({}){}",
                    sound.id,
                    sound.name,
                    sound.category,
                    sound
                        .note
                        .as_deref()
                        .map(|note| format!(" — {note}"))
                        .unwrap_or_default()
                )
            })
            .collect();
        if !drive.is_empty() {
            parts.push(format!(
                "In the team's sound library (add_from_library {{id}}):\n{}",
                drive.join("\n")
            ));
        }
    }
    if let Ok(edits) = crate::channel_uses::channel_edits(app, project).await {
        let mut counts: BTreeMap<String, (String, usize, Vec<String>)> = BTreeMap::new();
        for edit in &edits.edits {
            for (media, _) in crate::channel_uses::uses_in(edit, |media| {
                media.kind == MediaKind::Audio && has(&media.name)
            }) {
                let known = counts
                    .entry(media.name.to_lowercase())
                    .or_insert_with(|| (media.name.clone(), 0, Vec::new()));
                known.1 += 1;
                if !known.2.contains(&edit.name) {
                    known.2.push(edit.name.clone());
                }
            }
        }
        let mut found: Vec<_> = counts.into_values().collect();
        found.sort_by_key(|one| std::cmp::Reverse(one.1));
        let lines: Vec<String> = found
            .iter()
            .take(12)
            .map(|(name, uses, edits)| {
                format!(
                    "- {name}: {uses} use{} in {}{}",
                    if *uses == 1 { "" } else { "s" },
                    edits.iter().take(4).cloned().collect::<Vec<_>>().join(", "),
                    if edits.len() > 4 { ", …" } else { "" }
                )
            })
            .collect();
        if !lines.is_empty() {
            parts.push(format!(
                "In this channel's other edits (channel_uses {{query}} shows how each is placed; its bring puts one here):\n{}",
                lines.join("\n")
            ));
        }
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("\n\n{}", parts.join("\n\n"))
    }
}

// ── use_from_library ──

// Every copy of a template gets a fresh folder and its own settings. Consecutive copies
// in one batch can share one verified download, never another copy's edited files.
struct TemplateSource {
    project: String,
    places: Vec<String>,
    requested: Option<u64>,
    item: Item,
    version: Version,
    original: effects::Scratch,
}

tokio::task_local! {
    static TEMPLATE: Arc<parking_lot::Mutex<Option<TemplateSource>>>;
}

/// The MCP dispatcher spawns each handler on its own task. Pass the slot only from
/// a batch to its imports. Any intervening tool could change the library.
pub(crate) fn with_template_source<F: std::future::Future>(
    tool: &str,
    handle: F,
) -> impl std::future::Future<Output = F::Output> {
    let slot = match tool {
        "batch" => Some(Arc::default()),
        "use_from_library" => TEMPLATE.try_with(Arc::clone).ok(),
        _ => {
            let _ = TEMPLATE.try_with(|slot| slot.lock().take());
            None
        }
    };
    async move {
        match slot {
            Some(slot) => TEMPLATE.scope(slot, handle).await,
            None => handle.await,
        }
    }
}

pub async fn use_from_library(call: Call) -> Answer {
    let (app, project, args) = (&call.app, call.project.as_str(), &call.args);
    project_of(app, project)?;
    cloud_on(app)?;
    let kind = kind_arg(args.get("kind"))?;
    if kind != "template" && args.get("values").is_some_and(|v| !v.is_null()) {
        return Err("values is for video effects".into());
    }
    if kind == "font" {
        return Err("a font in the library is there in every effect already, by its family name (library kind font lists them): nothing to bring in".to_owned());
    }
    let name = library_name(args.get("name"), "name")?;
    let n = version_arg(args);
    let here = place_here(app, project).await;
    let slot = TEMPLATE.try_with(Arc::clone).ok();
    let previous = slot
        .as_ref()
        .and_then(|slot| slot.lock().take())
        .filter(|saved| {
            kind == "template"
                && saved.project == project
                && saved.places == here
                && saved.item.name == name
                && saved.requested == n
        });
    let (found, listed, original) = if let Some(saved) = previous {
        (saved.item, Some(saved.version), Some(saved.original))
    } else {
        let found = skills::for_place(&library::list(app, kind, false).await?, &here)
            .into_iter()
            .find(|one| one.name == name)
            .ok_or_else(|| {
                format!(
                    "no {} {name} in this channel's edit style (library lists them)",
                    kind_word(kind)
                )
            })?;
        let listed = match n {
            None => skills::current(app, &found).await?,
            Some(n) => library::version(app, &found.key, Some(n))
                .await?
                .map(|one| one.version),
        };
        (found, listed, None)
    };
    let missing = || {
        format!(
            "no {} {name}{} in the library",
            kind_word(kind),
            n.map(|n| format!(" version {n}")).unwrap_or_default()
        )
    };
    let listed = listed.ok_or_else(missing)?;
    if is_audio_files(listed.files.as_deref()) {
        let brought = ensure_in_project(app, project, &found, n).await?;
        return Ok(text(format!(
            "{name} (version {}) is media {}{}: {}, {} s. Place it as an audio clip; its taught defaults are source_in {} s and volume_db {} dB.",
            brought.version.n,
            brought.media,
            if brought.already { ", already here as the same file" } else { "" },
            brought.meta.filename,
            fixed(brought.meta.duration, 2),
            fixed(brought.meta.source_in, 2),
            signed(brought.meta.volume_db, 1)
        )));
    }
    let as_name = if args.get("as").is_some_and(|one| !one.is_null()) {
        library_name(args.get("as"), "as")?
    } else {
        name.clone()
    };
    let into = effects::folder(&app.store, project, &as_name)?;
    if into.exists() {
        return Err(format!(
            "there's a folder called {as_name} already: give another with as"
        ));
    }
    let from = listed;
    let parent = into.parent().ok_or("Missing effects directory")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let stage = tempfile::Builder::new()
        .prefix(".import-")
        .tempdir_in(parent)
        .map_err(|e| e.to_string())?;
    let fresh = stage.path().join("item");
    let files = from.files.as_deref().ok_or_else(missing)?;
    if let Some(slot) = slot.filter(|_| kind == "template") {
        let original = if let Some(original) = original {
            original
        } else {
            let original = effects::Scratch::new(&app.store.cache_dir(), "library-template")
                .map_err(|e| e.to_string())?;
            library::get_files(app, files, &original.path().join("item")).await?;
            original
        };
        library::get_files_from(app, files, &fresh, &original.path().join("item"), || true).await?;
        *slot.lock() = Some(TemplateSource {
            project: project.to_owned(),
            places: here,
            requested: n,
            item: found,
            version: from.clone(),
            original,
        });
    } else {
        library::get_files(app, files, &fresh).await?;
    }
    note_from(&fresh, &name, &from)?;
    let view = if kind == "template" {
        settings::prepare(&call, &as_name, &fresh, true).await?
    } else {
        String::new()
    };
    {
        let gate = library::save_gate(app.store.home(), &library::effect_key(project, &as_name));
        let _lock = gate.lock().await;
        if into.try_exists().map_err(|e| e.to_string())? {
            return Err(format!(
                "{as_name} already exists. Pick another name with as."
            ));
        }
        std::fs::rename(&fresh, &into).map_err(|e| e.to_string())?;
    }
    let expected = given(&into);
    let footage: Vec<(&String, &Value)> = expected
        .iter()
        .filter(|(path, _)| path.ends_with(".mp4") && !into.join(path.as_str()).exists())
        .collect();
    let give = if footage.is_empty() {
        String::new()
    } else {
        let shapes: Vec<String> = footage
            .iter()
            .map(|(path, one)| {
                let seconds = one.get("seconds").and_then(Value::as_f64).unwrap_or(0.0);
                let size = match (
                    one.get("width").and_then(Value::as_f64),
                    one.get("height").and_then(Value::as_f64),
                ) {
                    (Some(width), Some(height)) => format!(" {width}x{height}"),
                    _ => String::new(),
                };
                format!(
                    "{path}: {}footage{size} where it was made",
                    if seconds > 0.0 {
                        format!("{} s of ", fixed(seconds, 1))
                    } else {
                        String::new()
                    }
                )
            })
            .collect();
        let names: Vec<String> = footage
            .iter()
            .map(|(path, _)| json!(path.trim_end_matches(".mp4")).to_string())
            .collect();
        format!(
            " Its page plays footage it isn't kept with ({}): give it this project's now with effect_footage, as: {}, the footage on this timeline it's for; ask the person which only when that isn't plain, and never leave the tool to them.",
            shapes.join("; "),
            names.join(", ")
        )
    };
    let summary = format!(
        "effects/{as_name}/ is {name} (version {}, {} files): yours to change.{give}{}",
        from.n,
        from.files.as_ref().map_or(0, Vec::len),
        if kind == "sound" {
            " make_sound renders it."
        } else {
            " Look at it, then add_effect."
        }
    ) + if kind == "template"
        && types_unsaid(&std::fs::read_to_string(into.join(effects::ENTRY)).unwrap_or_default())
    {
        " It types text and doesn't say when: define window.typing in its page as you fill in its lines, so the typing sounds over it are cut to them."
    } else {
        ""
    };
    if kind == "template" {
        return settings::with_preview(&call, &as_name, format!("{summary}\n{view}")).await;
    }
    Ok(text(summary))
}

/// Whether an effect's code types text on without saying when (`window.typing`): an older library effect, whose
/// typing sounds then ran off their text (#218).
fn types_unsaid(code: &str) -> bool {
    let code = code.to_ascii_lowercase();
    !code.contains("window.typing")
        && ["typewriter", "typeat", "type_rate", "typerate", "typing"]
            .iter()
            .any(|word| code.contains(word))
}

// ── save_to_library ──

fn line(args: &Value, field: &str, most: usize) -> Result<String, String> {
    let value = filled(args, field).ok_or_else(|| format!("{field} is required"))?;
    if teaching::js_len(value) > most {
        return Err(format!(
            "{field} is at most {most} characters: keep it short"
        ));
    }
    Ok(value.trim().to_owned())
}

fn reason_of(args: &Value) -> Option<String> {
    string(args, "reason")
        .filter(|reason| !reason.is_empty())
        .map(str::to_owned)
}

/// A group save also affects the channels inheriting it. Two unrelated
/// channels can intentionally use the same slug. An existing item in the
/// destination is a new version only with the exact version being replaced.
fn template_publication(
    all: &[Item],
    place: &str,
    related: &[String],
    name: &str,
    args: &Value,
) -> Result<u64, String> {
    let named = all
        .iter()
        .filter(|item| item.kind == "template" && item.name == name);
    let own = named
        .clone()
        .find(|item| library::own_place_of(&item.key) == Some(place));
    let expected = own.map_or(0, |item| item.latest);
    let base = args
        .get("base_version")
        .filter(|v| !v.is_null())
        .map(|v| v.as_u64().ok_or("base_version must be a version number"))
        .transpose()?
        .unwrap_or(0);
    if expected != base {
        return Err(if expected == 0 {
            format!("{name} has no version here. Check the destination and name before saving.")
        } else {
            format!("{name} already exists here (latest version {expected}). Use another name with as, or base_version {expected} only to deliberately publish the next version of this design.")
        });
    }
    let intentional_variation = string(args, "for") == Some("channel")
        && args.get("allow_override") == Some(&Value::Bool(true));
    if own.is_none_or(|item| item.archived) && !intentional_variation {
        if let Some(item) = named.filter(|item| !item.archived).find(|item| {
            library::own_place_of(&item.key)
                .is_some_and(|p| p != place && related.iter().any(|r| r == p))
        }) {
            return Err(format!("{name} is already used in this channel or its group (version {}). Use a distinct name with as. For an intentional channel variation, specify for channel and allow_override true.",item.current));
        }
    }
    Ok(expected)
}

async fn template_base(
    app: &App,
    project: &str,
    place: &str,
    name: &str,
    args: &Value,
) -> Result<u64, String> {
    let channel = channel_of(app, project).ok_or(NO_CHANNEL)?;
    let mut related = skills::places_of(&channel, "edit");
    if let Some(group) = app.channels.group_of(&channel) {
        let parent = crate::channels::lane_key(crate::channels::key_of(&group), "edit");
        if place == parent {
            if let Some(channels) = group.get("channels").and_then(Value::as_array) {
                related.extend(
                    channels
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|c| crate::channels::lane_key(c, "edit")),
                );
            }
        }
        related.push(parent);
    }
    template_publication(
        &library::list(app, "template", true).await?,
        place,
        &related,
        name,
        args,
    )
}

/// The files of effect `name` to keep, copied aside while no settings change can touch it: a change publishes its
/// pictures, sidecars and page one by one, and sending them up takes longer than that, so a version read straight from
/// the folder could hold an old picture beside the page that names the new one.
async fn snapshot(
    app: &Arc<App>,
    project: &str,
    name: &str,
    dir: &Path,
    entry: &'static str,
    also: Vec<String>,
) -> Result<(effects::Scratch, Needed), String> {
    let gate = library::save_gate(app.store.home(), &library::effect_key(project, name));
    let guard = gate.lock_owned().await;
    let kept = effects::Scratch::new(&app.store.cache_dir(), "library-effect-save")
        .map_err(|error| error.to_string())?;
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        let files = needed(&dir, entry, &also)?;
        for path in &files.keep {
            let to = kept.path().join(path);
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            std::fs::copy(dir.join(path), to).map_err(|error| format!("{path}: {error}"))?;
        }
        Ok((kept, files))
    })
    .await
    .map_err(|error| error.to_string())?
}

pub async fn save_to_library(call: Call) -> Answer {
    let (app, project, args) = (&call.app, call.project.as_str(), &call.args);
    project_of(app, project)?;
    cloud_on(app)?;
    if !skills::known(app) {
        skills::refresh(app).await;
    }
    teacher_only(app, "Keeping it in the library")?;
    let kind = kind_arg(args.get("kind"))?;
    let name = if args.get("name").is_some_and(Value::is_string) {
        library_name(args.get("name"), "name")?
    } else {
        String::new()
    };
    let as_name = if args.get("as").is_some_and(|one| !one.is_null()) {
        library_name(args.get("as"), "as")?
    } else {
        name.clone()
    };
    if kind == "font" {
        if name.is_empty() {
            return Err("name is required: the font's folder from fetch_font".to_owned());
        }
        let theirs = fonts::project_fonts(&app.store, project);
        let font = theirs.iter().find(|one| one.slug == name).ok_or_else(|| {
            let slugs: Vec<&str> = theirs.iter().map(|one| one.slug.as_str()).collect();
            format!(
                "no font {name} in this project: fetch_font it first (the project's are {})",
                if slugs.is_empty() {
                    "none".to_owned()
                } else {
                    slugs.join(", ")
                }
            )
        })?;
        let saving = library::Saving {
            category: Some(line(args, "category", 40)?),
            note: Some(line(args, "note", 160)?),
            reason: reason_of(args),
            ..library::Saving::default()
        };
        let (n, made) = library::save(
            app,
            &key_of(kind, &as_name),
            &as_name,
            &font.dir,
            saving,
            None,
        )
        .await?;
        refresh_cloud_fonts(app).await;
        return Ok(text(if made {
            format!("{as_name} (\"{}\") is version {n} in the library: every edit's effects, in every channel, have it by that name now. If the person said when to use it (\"on evidence boards from now on\"), remember that too.", font.family)
        } else {
            format!("{as_name} is already exactly this (version {n}).")
        }));
    }
    if kind == "sound" {
        if let Some(media_id) = string(args, "media_id") {
            return save_audio(app, project, args, media_id).await;
        }
    }
    if name.is_empty() {
        return Err("name is required: the effect's folder under effects/ (or give media_id for an audio file)".to_owned());
    }
    let dir = effects::folder(&app.store, project, &name)?;
    let entry = entry_in(&dir, kind == "sound");
    if !dir.join(entry).is_file() {
        return Err(format!("effects/{name}/ has no {entry}"));
    }
    if filled(args, "brief").is_none() {
        return Err(format!(
            "brief is required for {}: how to change it without making it again, in a line or two",
            if kind == "sound" {
                "a sound"
            } else {
                "an effect"
            }
        ));
    }
    let also: Vec<String> =
        match args.get("also") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(given)) if given.iter().all(Value::is_string) => given
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            Some(_) => return Err(
                "also is a list of the folder's files to keep as well, by their paths inside it"
                    .to_owned(),
            ),
        };
    place_here(app, project).await;
    let (place, words) = kept_in(app, project, args.get("for"))?;
    let latest = if kind == "template" {
        let base = template_base(app, project, &place, &as_name, args).await?;
        settings::ensure(&call, &name, &dir).await?;
        Some(base)
    } else {
        None
    };
    for_library(&dir)?;
    let (kept, files) = snapshot(app, project, &name, &dir, entry, also).await?;
    let saving = library::Saving {
        latest,
        category: Some(line(args, "category", 40)?),
        note: Some(line(args, "note", 160)?),
        brief: Some(line(args, "brief", 240)?),
        reason: reason_of(args),
        ..library::Saving::default()
    };
    let key = library::own_key(kind, &place, &as_name);
    let (n, made) =
        library::save(app, &key, &as_name, kept.path(), saving, Some(&files.keep)).await?;
    skills::forget(app);
    let handed = given(&dir);
    let left = if files.left.is_empty() {
        String::new()
    } else {
        let said: Vec<String> = files
            .left
            .iter()
            .map(|(path, size)| {
                format!(
                    "{path} ({}{})",
                    size_text(*size),
                    if handed.contains_key(path) {
                        ", this video's footage: a project using it gives its own with effect_footage"
                    } else {
                        ""
                    }
                )
            })
            .collect();
        format!(" Left out, as its page doesn't load them: {}. If the page does need one (a name its code builds), keep it again with also naming it.", said.join(", "))
    };
    Ok(text(format!(
        "{}{left}",
        if made {
            format!(
                "{as_name} is version {n} in the library, in this channel's edit style{}: what its projects start from.",
                if words.is_empty() { String::new() } else { format!(" {words}") }
            )
        } else {
            format!("{as_name} is already exactly this (version {n}).")
        }
    )))
}

/// An audio file saved straight from this project's media.
async fn save_audio(app: &Arc<App>, project: &str, args: &Value, media_id: &str) -> Answer {
    let now = project_of(app, project)?;
    let media = now
        .media
        .iter()
        .find(|one| one.id == media_id)
        .ok_or_else(|| format!("no media {media_id} in this project"))?;
    if media.kind != MediaKind::Audio {
        let kind = serde_json::to_value(media.kind)
            .ok()
            .and_then(|one| one.as_str().map(str::to_owned))
            .unwrap_or_default();
        return Err(format!(
            "{} is {kind}, not audio: save_to_library's media_id is an audio media id",
            media.id
        ));
    }
    let placed = now.clips.iter().find_map(|clip| match &clip.content {
        ClipContent::Audio {
            media: id,
            source_in,
            volume_db,
            ..
        } if id == media_id => Some((*source_in, f64::from(*volume_db))),
        _ => None,
    });
    let number = |field: &str, fallback: f64, least: Option<f64>| -> Result<f64, String> {
        match args.get(field) {
            None | Some(Value::Null) => Ok(fallback),
            Some(value) => {
                let value = value
                    .as_f64()
                    .filter(|one| one.is_finite())
                    .ok_or_else(|| format!("{field} is a number"))?;
                if let Some(least) = least.filter(|least| value < *least) {
                    return Err(format!("{field} is at least {least}"));
                }
                Ok(value)
            }
        }
    };
    let volume_db = number("volume_db", placed.map_or(0.0, |one| one.1), None)?;
    let source_in = number("source_in", placed.map_or(0.0, |one| one.0), Some(0.0))?;
    if source_in >= media.duration && media.duration > 0.0 {
        return Err(format!(
            "source_in {} s is outside {}'s {} s",
            fixed(source_in, 2),
            media.name,
            fixed(media.duration, 2)
        ));
    }
    let target = if args.get("as").is_some_and(|one| !one.is_null()) {
        library_name(args.get("as"), "as")?
    } else {
        slugify(&media.name)
    };
    if target.is_empty() {
        return Err(format!(
            "{} has no letters or digits for a library name: give one with as",
            media.name
        ));
    }
    let category = line(args, "category", 40)?;
    let note = line(args, "note", 160)?;
    let brief = if filled(args, "brief").is_some() {
        Some(line(args, "brief", 240)?)
    } else {
        None
    };
    place_here(app, project).await;
    let (place, words) = kept_in(app, project, args.get("for"))?;
    let scratch = effects::Scratch::new(&app.store.cache_dir(), "library-audio-save")
        .map_err(|error| error.to_string())?;
    let meta = stage_from_media(app, media, scratch.path(), volume_db, source_in).await?;
    let saving = library::Saving {
        category: Some(category),
        note: Some(note),
        brief,
        reason: reason_of(args),
        ..library::Saving::default()
    };
    let (n, made) = library::save(
        app,
        &library::own_key("sound", &place, &target),
        &target,
        scratch.path(),
        saving,
        None,
    )
    .await?;
    skills::forget(app);
    let short: String = meta.sha256.chars().take(12).collect();
    Ok(text(if made {
        format!(
            "{target} is version {n} in the library, in this channel's edit style{}: {}, {} s, sha256 {short}…, default source_in {} s and volume_db {} dB. use_from_library brings it into any project here as media; a lesson can require it in the intro with remember's intro_sounds.",
            if words.is_empty() { String::new() } else { format!(" {words}") },
            meta.filename,
            fixed(meta.duration, 2),
            fixed(meta.source_in, 2),
            signed(meta.volume_db, 1)
        )
    } else {
        format!("{target} is already exactly this audio file and metadata (version {n}).")
    }))
}

// ── archive_in_library ──

pub async fn archive_in_library(call: Call) -> Answer {
    let (app, project, args) = (&call.app, call.project.as_str(), &call.args);
    project_of(app, project)?;
    cloud_on(app)?;
    if !skills::known(app) {
        skills::refresh(app).await;
    }
    teacher_only(app, "Putting it away")?;
    let name = library_name(args.get("name"), "name")?;
    let is_skill = string(args, "kind") == Some("skill");
    if is_skill && name == library::GLOBAL {
        return Err("the global skill stays: it's Edit's own".to_owned());
    }
    if is_skill && skills::is_addon(&name) {
        return Err(format!("{name} is one of this channel's add-ons, not a lesson: switch it off with set_addon (on: false), never put it away."));
    }
    let kind = if is_skill {
        "skill"
    } else {
        kind_arg(args.get("kind"))?
    };
    let mut key = key_of("font", &name);
    if kind != "font" {
        kept_in(app, project, None)?;
        let places = place_here(app, project).await;
        let seen = skills::for_place(&library::list(app, kind, true).await?, &places)
            .into_iter()
            .find(|one| one.name == name)
            .filter(|one| {
                library::own_place_of(&one.key)
                    .is_some_and(|own| places.iter().any(|place| place == own))
            })
            .ok_or_else(|| format!("no {} {name} in this channel's edit style", kind_word(kind)))?;
        key = seen.key;
    }
    let archived = args.get("archived") != Some(&Value::Bool(false));
    if is_skill {
        skills::archive(app, &key, archived).await?;
    } else {
        library::archive(app, &key, archived).await?;
        skills::forget(app);
    }
    if kind == "font" {
        refresh_cloud_fonts(app).await;
    }
    Ok(text(if archived {
        format!("{name} is put away: out of every list, its versions kept (archived: false brings it back).")
    } else {
        format!("{name} is back.")
    }))
}

// ── remember ──

pub async fn remember(call: Call) -> Answer {
    let channel = channel_of(&call.app, &call.project);
    remember_edit_lesson(&call.app, &call.project, call.args, channel.as_deref())
        .await
        .map(text)
}

/// Keeps a lesson in the channel's edit style (a project's call, or a channel's own with `project` ""). The words the
/// agent is told.
pub async fn remember_edit_lesson(
    app: &Arc<App>,
    project: &str,
    args: Value,
    channel: Option<&str>,
) -> Result<String, String> {
    if !project.is_empty() {
        project_of(app, project)?;
    }
    cloud_on(app)?;
    if !skills::teacher(app) {
        return Err(format!(
            "Remembering it for this channel's agents {NOT_TEACHER}"
        ));
    }
    let channel = channel
        .filter(|channel| !channel.is_empty())
        .map(str::to_owned)
        .or_else(|| channel_of(app, project))
        .ok_or(NO_CHANNEL)?;
    let skill = library_name(args.get("skill"), "skill")?;
    if skill == library::GLOBAL {
        return Err("the global skill is Edit's own: give your own a name".to_owned());
    }
    if let Some(reserved) = skills::reserved_name(&skill) {
        return Err(reserved);
    }
    let given_text = string(&args, "text").map(str::to_owned);
    let changing = args.get("change").is_some_and(|one| !one.is_null());
    let intro_given = args.get("intro_sounds").is_some_and(|one| !one.is_null());
    if !changing
        && !intro_given
        && given_text
            .as_deref()
            .is_none_or(|text| text.trim().is_empty())
    {
        return Err("text is required (or change, for part of a skill that's there)".to_owned());
    }
    let reason_said = filled(&args, "reason")
        .ok_or("reason is required: what the person said")?
        .to_owned();
    let note = filled(&args, "note").map(|note| note.trim().to_owned());
    if note
        .as_deref()
        .is_some_and(|note| teaching::js_len(note) > 160)
    {
        return Err("note is at most 160 characters: when to read it".to_owned());
    }
    let queued = string(&args, "queued_source").map(str::to_owned);
    let dry = args.get("dry_run") == Some(&Value::Bool(true));
    if !skills::known(app) && queued.is_none() {
        skills::refresh(app).await;
    }
    if !skills::known(app) && queued.is_none() && !dry {
        return Ok(teaching::enqueue(app, project, &args, Some(&channel)));
    }
    teacher_only(app, "Remembering it for this channel's agents")?;
    tokio::join!(skills::refresh(app), crate::channels::refresh(app));
    let places = skills::places_of(&channel, "edit");
    let (place, words) = app.channels.kept_in(&channel, "edit", args.get("for"))?;
    let before = skills::skill(app, &skill, &places);
    if changing && before.is_none() {
        return Err(format!(
            "there's no {skill} to change: give its text to keep it as a new skill"
        ));
    }
    if !changing && given_text.is_none() && before.is_none() {
        return Err(format!(
            "there's no {skill} to attach sounds to: give its text to keep it as a new skill"
        ));
    }
    let before_text = before
        .as_ref()
        .map(|one| one.text.clone())
        .unwrap_or_default();
    let (changed_text, added) = if changing {
        teaching::change_lesson(&skill, &before_text, args.get("change"))?
    } else if let Some(given) = &given_text {
        (given.trim().to_owned(), given.trim().to_owned())
    } else {
        (before_text.clone(), String::new())
    };
    let mut intro_names: Option<Vec<String>> = None;
    if intro_given {
        let given = args
            .get("intro_sounds")
            .and_then(Value::as_array)
            .filter(|all| all.iter().all(Value::is_string))
            .ok_or("intro_sounds is a list of library sound names")?;
        let mut names: Vec<String> = Vec::new();
        for one in given {
            let name = library_name(Some(one), "an intro sound's name")?;
            if !names.contains(&name) {
                names.push(name);
            }
        }
        let sounds = skills::for_place(&library::list(app, "sound", false).await?, &places);
        let mut bad = Vec::new();
        for one in &names {
            match sounds.iter().find(|sound| sound.name == *one) {
                None => bad.push(format!("{one} isn't in this channel/group library")),
                Some(item) => {
                    let listed = skills::current(app, item).await?;
                    if !is_audio_files(listed.as_ref().and_then(|one| one.files.as_deref())) {
                        bad.push(format!("{one} is a coded sound, not an audio file"));
                    }
                }
            }
        }
        if !bad.is_empty() {
            return Err(format!("intro_sounds: {}", bad.join("; ")));
        }
        intro_names = Some(names);
    }
    let kept_intro =
        if intro_names.is_none() && changing && required_in_lesson(&changed_text).is_empty() {
            required_in_lesson(&before_text)
        } else {
            Vec::new()
        };
    let final_text = match &intro_names {
        Some(names) => with_required(&changed_text, names),
        None if !kept_intro.is_empty() => with_required(&changed_text, &kept_intro),
        None => changed_text.clone(),
    };
    let before_len = teaching::js_len(&before_text);
    let part = note.is_some()
        || before.as_ref().is_some_and(|one| one.note.is_some())
        || before_len > teaching::MEMORY_MOST;
    let ceiling = if part {
        teaching::part_most("edit")
    } else {
        teaching::MEMORY_MOST
    };
    let most = if changing {
        teaching::changed_most(ceiling, before_len)
    } else {
        ceiling
    };
    let refused = teaching::lesson_refusal(
        &final_text,
        "edit",
        part,
        most,
        changing.then_some(before_len),
    );
    if let Some(refused) = refused.as_ref().filter(|_| !dry) {
        return Err(refused.clone());
    }
    let settled = filled(&args, "settled").map(|said| said.trim().to_owned());
    let rewriting = before
        .as_ref()
        .is_some_and(|one| final_text.trim() != one.text.trim());
    let note_scope = if project.is_empty() {
        format!("channel:{channel}")
    } else {
        project.to_owned()
    };
    let cross = if settled.is_some() {
        None
    } else {
        teaching::cross_lesson_rewrite_refusal(&note_scope, &reason_said, &skill, rewriting)
    };
    let mut clashes: Option<Vec<teaching::Problem>> = Some(Vec::new());
    let mut scope: Vec<teaching::Problem> = Vec::new();
    if settled.is_none() && !added.is_empty() {
        let checked = teaching::review(
            app,
            &skill,
            &added,
            &skills::memories(app, &places),
            changing.then_some(final_text.as_str()),
            Some(&reason_said),
        )
        .await;
        clashes = checked.as_ref().and_then(|found| found.conflicts.clone());
        scope = checked.map(|found| found.scope).unwrap_or_default();
    }
    if dry {
        return Ok(teaching::dry_run(
            &skill,
            &final_text,
            most,
            before.as_ref().map(|one| one.text.as_str()),
            refused.as_deref(),
            &teaching::dry_line(clashes.as_deref()),
            &teaching::scope_dry_line(&scope),
            cross.as_deref(),
        ));
    }
    if let Some(cross) = cross {
        return Err(cross);
    }
    teaching::note_lesson_used(&note_scope, &reason_said, &skill);
    let put_away = format!("archive_in_library kind skill name {skill}");
    if let Some(found) = clashes.as_ref().filter(|found| !found.is_empty()) {
        if !scope.is_empty() {
            return Err(teaching::scope_clash_refusal(&scope, found, &put_away));
        }
    }
    if !scope.is_empty() {
        return Err(teaching::scope_refusal(&scope));
    }
    if let Some(found) = clashes.as_ref().filter(|found| !found.is_empty()) {
        return Err(teaching::refusal(found, &put_away));
    }
    let key = library::own_key("skill", &place, &skill);
    let reason = match &settled {
        Some(settled) => format!(
            "{} (settled against what was taught: {settled})",
            reason_said.trim()
        ),
        None => reason_said.trim().to_owned(),
    };
    let source =
        queued.unwrap_or_else(|| format!("teaching-queue:{}", teaching::queue_id(project, &args)));
    let latest = before
        .as_ref()
        .filter(|one| one.key.as_deref() == Some(key.as_str()))
        .and_then(|one| one.latest);
    let keeping = Keeping {
        key: Some(key.clone()),
        latest,
        source: Some(source),
    };
    let kept_note = note
        .clone()
        .or_else(|| before.as_ref().and_then(|one| one.note.clone()));
    let n = match skills::save_skill(
        app,
        &skill,
        &final_text,
        &reason,
        kept_note.as_deref(),
        keeping,
    )
    .await
    {
        Ok(n) => n,
        Err(failure) if teaching::cloud_unanswered(&failure) => {
            return Ok(teaching::enqueue(app, project, &args, Some(&channel)));
        }
        Err(failure) => {
            let said = failure.message();
            if said.contains("newer") || said.contains("latest") {
                return Err(skills::changed_since(app, &skill, &key).await);
            }
            return Err(said);
        }
    };
    let shadowed = places.first().is_some_and(|first| {
        *first != place
            && before
                .as_ref()
                .and_then(|one| one.key.as_deref())
                .and_then(library::own_place_of)
                == Some(first.as_str())
    });
    skills::forget(app);
    let changed_existing = changing || (given_text.is_none() && intro_names.is_some());
    let sounds_said = match &intro_names {
        None => String::new(),
        Some(names) if names.is_empty() => " Required intro sounds removed.".to_owned(),
        Some(names) => format!(" Required intro sounds attached: {}.", names.join(", ")),
    };
    Ok(format!(
        "{} {skill} (version {n}) in this channel's edit style{}: its agents have it from their next turn.{sounds_said}{}{}",
        if changed_existing { "Changed" } else { "Remembered as" },
        if words.is_empty() { String::new() } else { format!(" {words}") },
        if shadowed {
            format!(" This channel's own {skill} still wins here: change that one (for: \"channel\") to change it for this channel.")
        } else {
            String::new()
        },
        if clashes.is_none() { teaching::UNCHECKED } else { "" }
    ))
}

// ── The teaching draft ──

fn for_of(value: Option<&Value>) -> Result<Option<String>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(said)) if said == "group" || said == "channel" => Ok(Some(said.clone())),
        Some(_) => Err("for is \"group\" or \"channel\"".to_owned()),
    }
}

fn said(value: Option<&Value>, what: &str, most: usize) -> Result<String, String> {
    let value = value
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("{what} is required"))?;
    if teaching::js_len(value.trim()) > most {
        return Err(format!("{what} is at most {most} characters"));
    }
    Ok(value.trim().to_owned())
}

/// What's taught now in `lane` of the channel, by name (the channel's own winning over its group's).
fn taught_in(app: &App, channel: &str, lane: &str) -> Vec<skills::Skill> {
    skills::memories(app, &skills::places_of(channel, lane))
}

pub async fn draft_teaching(call: Call) -> Answer {
    let (app, project, args) = (&call.app, call.project.as_str(), &call.args);
    project_of(app, project)?;
    let channel = channel_of(app, project)
        .ok_or("This project isn't a channel's, so nothing is drafted or kept from it.")?;
    let home = app.store.home().to_path_buf();
    let mut now = teaching::read_draft(&home, project);
    let list = |value: Option<&Value>, what: &str| -> Result<Vec<Value>, String> {
        match value {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(all)) if all.iter().all(Value::is_object) => Ok(all.clone()),
            Some(_) => Err(format!("{what} is a list of objects")),
        }
    };
    let names = |value: Option<&Value>, what: &str| -> Result<Vec<String>, String> {
        match value {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(all)) if all.iter().all(Value::is_string) => Ok(all
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()),
            Some(_) => Err(format!("{what} is a list of names in the draft")),
        }
    };
    let mut done: Vec<String> = Vec::new();
    let mut drafted: Vec<DraftLesson> = Vec::new();
    place_here(app, project).await;
    // Read behind the drafting.
    let before = args
        .get("lessons")
        .and_then(Value::as_array)
        .filter(|all| !all.is_empty())
        .map(|_| asked_before::begin(app, &channel));
    let now_ms = crate::files::now_ms();
    for given in list(args.get("lessons"), "lessons")? {
        let name = library_name(given.get("name"), "a lesson's name")?;
        let lane = match given.get("lane") {
            None | Some(Value::Null) => "edit".to_owned(),
            Some(Value::String(lane)) if teaching::DRAFT_LANES.contains(&lane.as_str()) => {
                lane.clone()
            }
            Some(_) => {
                return Err(format!(
                    "{name}: lane is {}",
                    teaching::DRAFT_LANES.join(", ")
                ))
            }
        };
        if let Some(reserved) = skills::reserved_name(&name) {
            return Err(reserved);
        }
        let lesson_text = said(
            given.get("text"),
            &format!("{name}: text"),
            teaching::part_most(&lane),
        )?;
        let note = match given.get("note") {
            None | Some(Value::Null) => None,
            Some(Value::String(note)) if note.is_empty() => None,
            other => Some(said(other, &format!("{name}: note"), 160)?),
        };
        let quoted = said(given.get("said"), &format!("{name}: said"), 600)?;
        let taught = taught_in(app, &channel, &lane);
        let before = taught.iter().find(|one| one.name == name);
        let part = note.is_some()
            || before.is_some_and(|one| one.note.is_some())
            || before.is_some_and(|one| teaching::js_len(&one.text) > teaching::MEMORY_MOST);
        let most = if part {
            teaching::part_most(&lane)
        } else {
            teaching::MEMORY_MOST
        };
        if let Some(refused) = teaching::lesson_refusal(&lesson_text, &lane, part, most, None) {
            return Err(format!(
                "{name}: {}",
                refused.replace(
                    "(a longer part, read when needed, takes a note)",
                    "(a longer part takes a note: when to read it)"
                )
            ));
        }
        if taught
            .iter()
            .any(|one| one.name == name && one.text.trim() == lesson_text)
        {
            done.push(format!(
                "{name} is taught already, word for word: not drafted"
            ));
            continue;
        }
        // How far it reaches is checked when it's kept, not here: refused drafts lost 38 of the team's asks in a month,
        // so nobody knew the next video had asked for the same (Dec 26).
        let lesson = DraftLesson {
            name: name.clone(),
            lane: lane.clone(),
            text: lesson_text,
            said: quoted,
            at: now_ms,
            note,
            for_: for_of(given.get("for"))?,
            asked: None,
            against: None,
        };
        drafted.push(lesson.clone());
        let at = now
            .lessons
            .iter()
            .position(|one| one.name == name && one.lane == lane);
        match at {
            Some(at) => {
                if let Some(slot) = now.lessons.get_mut(at) {
                    *slot = lesson;
                }
            }
            None if now.lessons.len() >= teaching::LESSONS_MOST => {
                return Err(format!(
                    "the draft holds {} lessons at most: teach or drop some first",
                    teaching::LESSONS_MOST
                ));
            }
            None => now.lessons.push(lesson),
        }
        done.push(format!(
            "{} lesson {name} [{lane}]",
            if at.is_some() { "changed" } else { "drafted" }
        ));
    }
    for given in list(args.get("effects"), "effects")? {
        let name = library_name(given.get("name"), "an effect's name")?;
        let kind = if given.get("kind").and_then(Value::as_str) == Some("sound") {
            "sound"
        } else {
            "effect"
        };
        let dir = effects::folder(&app.store, project, &name)?;
        let entry = entry_in(&dir, kind == "sound");
        if !dir.join(entry).is_file() {
            return Err(format!(
                "effects/{name}/ has no {entry}: draft an effect built in this project"
            ));
        }
        let as_name = match given.get("as") {
            None | Some(Value::Null) => None,
            Some(Value::String(said)) if said.is_empty() => None,
            other => Some(library_name(other, &format!("{name}: as"))?),
        };
        let effect = DraftEffect {
            name: name.clone(),
            kind: kind.to_owned(),
            category: said(given.get("category"), &format!("{name}: category"), 40)?,
            note: said(given.get("note"), &format!("{name}: note"), 160)?,
            brief: said(given.get("brief"), &format!("{name}: brief"), 240)?,
            said: said(given.get("said"), &format!("{name}: said"), 600)?,
            at: now_ms,
            as_: as_name,
            for_: for_of(given.get("for"))?,
            base_version: given.get("base_version").and_then(Value::as_u64),
            allow_override: given.get("allow_override").and_then(Value::as_bool),
            asked: None,
        };
        let at = now.effects.iter().position(|one| one.name == name);
        match at {
            Some(at) => {
                if let Some(slot) = now.effects.get_mut(at) {
                    *slot = effect;
                }
            }
            None if now.effects.len() >= teaching::EFFECTS_MOST => {
                return Err(format!(
                    "the draft holds {} effects at most: teach or drop some first",
                    teaching::EFFECTS_MOST
                ));
            }
            None => now.effects.push(effect),
        }
        done.push(format!(
            "{} {kind} {name}",
            if at.is_some() { "changed" } else { "drafted" }
        ));
    }
    let asked = names(args.get("asked"), "asked")?;
    let known = |draft: &Draft, name: &str| {
        draft.lessons.iter().any(|one| one.name == name)
            || draft.effects.iter().any(|one| one.name == name)
    };
    for name in &asked {
        if !known(&now, name) {
            return Err(format!("asked: there's no {name} in the draft"));
        }
        for one in now.lessons.iter_mut().filter(|one| one.name == *name) {
            one.asked = Some(true);
        }
        for one in now.effects.iter_mut().filter(|one| one.name == *name) {
            one.asked = Some(true);
        }
    }
    for name in names(args.get("drop"), "drop")? {
        if !known(&now, &name) {
            return Err(format!("drop: there's no {name} in the draft"));
        }
        now.lessons.retain(|one| one.name != name);
        now.effects.retain(|one| one.name != name);
        done.push(format!("dropped {name}"));
    }
    if done.is_empty() && asked.is_empty() {
        return Err("give lessons or effects to draft, asked, or drop".to_owned());
    }
    teaching::save_draft(app, project, &now)?;
    let lessons = now.lessons.len();
    let effects_held = now.effects.len();
    let before = match before {
        Some(reading) => asked_before::note(reading, project, &channel, &drafted).await,
        None => String::new(),
    };
    Ok(text(format!(
        "{}. The draft holds {lessons} lesson{} and {effects_held} effect{}, unseen by the person.{before}",
        if done.is_empty() {
            "marked as asked".to_owned()
        } else {
            done.join("; ")
        },
        if lessons == 1 { "" } else { "s" },
        if effects_held == 1 { "" } else { "s" }
    )))
}

fn text_of(content: &[Content]) -> String {
    content
        .iter()
        .filter_map(|one| match one {
            Content::Text(said) => Some(said.as_str()),
            Content::Image { .. } => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_owned()
}

#[derive(serde::Deserialize)]
struct Repeat {
    name: String,
    videos: Vec<String>,
}

pub async fn teach_drafted(call: Call) -> Answer {
    let (app, project, args) = (&call.app, call.project.clone(), call.args.clone());
    project_of(app, &project)?;
    cloud_on(app)?;
    if !skills::known(app) {
        skills::refresh(app).await;
    }
    teacher_only(app, "Teaching the draft")?;
    let channel = channel_of(app, &project)
        .ok_or("This project isn't a channel's, so nothing is drafted or kept from it.")?;
    let home = app.store.home().to_path_buf();
    let now = teaching::read_draft(&home, &project);
    // Asked for on other videos too: each lesson's name, and those videos (asked_before.rs).
    let repeats: HashMap<String, Vec<String>> = match args.get("repeats") {
        None | Some(Value::Null) => HashMap::new(),
        given => serde_json::from_value::<Vec<Repeat>>(given.cloned().unwrap_or_default())
            .map_err(|_| "repeats is a list of {name, videos}: a drafted lesson, and the ids of the other videos it was asked for on")?
            .into_iter()
            .map(|one| (one.name, one.videos))
            .collect(),
    };
    let mut wanted: Option<HashSet<String>> = match args.get("names") {
        None | Some(Value::Null) => None,
        Some(Value::Array(all)) if all.iter().all(Value::is_string) => Some(
            all.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        ),
        Some(_) => {
            return Err(
                "names is a list of the draft's names (leave it out for all of it)".to_owned(),
            )
        }
    };
    if !repeats.is_empty() {
        if let Some(missing) = repeats
            .keys()
            .find(|name| !now.lessons.iter().any(|one| one.name == **name))
        {
            return Err(format!("repeats: there's no lesson {missing} in the draft"));
        }
        // Only what's named is kept: repeats never take the rest of the draft with them.
        wanted
            .get_or_insert_default()
            .extend(repeats.keys().cloned());
    }
    if let Some(wanted) = &wanted {
        for name in wanted {
            if !now.lessons.iter().any(|one| one.name == *name)
                && !now.effects.iter().any(|one| one.name == *name)
            {
                return Err(format!("there's no {name} in the draft"));
            }
        }
    }
    if now.lessons.is_empty() && now.effects.is_empty() {
        return Ok(text("The draft is empty: nothing to teach."));
    }
    let chosen = |name: &str| wanted.as_ref().is_none_or(|wanted| wanted.contains(name));
    let mut kept: Vec<String> = Vec::new();
    let mut left: Vec<String> = Vec::new();
    let mut kept_lessons: Vec<DraftLesson> = Vec::new();
    let mut against: HashMap<String, String> = HashMap::new();
    let mut kept_effects: Vec<DraftEffect> = Vec::new();
    for one in now.lessons.iter().filter(|one| chosen(&one.name)) {
        if taught_in(app, &channel, &one.lane)
            .iter()
            .any(|taught| taught.name == one.name && taught.text.trim() == one.text.trim())
        {
            kept.push(format!("{} (taught already, word for word)", one.name));
            kept_lessons.push(one.clone());
            continue;
        }
        let mut reason = one.said.clone();
        if let Some(videos) = repeats.get(&one.name) {
            // Nobody said yes to this one, so it never replaces what's taught.
            if let Some(there) = taught_in(app, &channel, &one.lane)
                .iter()
                .find(|there| there.name == one.name)
            {
                let why = format!(
                    "- {} is taught already, and says: {}",
                    there.name, there.text
                );
                left.push(format!(
                    "{}: a lesson of that name is there, so nothing is changed. Say so in its line, and ask nothing:\n{why}",
                    one.name
                ));
                against.insert(one.name.clone(), why);
                continue;
            }
            match asked_before::said_on(app, &project, &channel, one, videos).await {
                Ok(said) => reason = said,
                Err(error) => {
                    left.push(format!("{}: {error}", one.name));
                    continue;
                }
            }
        }
        let mut given = json!({ "skill": one.name, "text": one.text, "reason": reason });
        if let Some(fields) = given.as_object_mut() {
            if let Some(note) = &one.note {
                fields.insert("note".into(), json!(note));
            }
            if let Some(scope) = &one.for_ {
                fields.insert("for".into(), json!(scope));
            }
        }
        let saved = match one.lane.as_str() {
            "edit" => remember_edit_lesson(app, &project, given, None).await,
            lane => match lanes::Place::named(&channel, lane, &project) {
                Some(place) => lanes::remember(app, &place, &given).await,
                None => Err(format!("there's no {lane} lane")),
            },
        };
        match saved {
            Ok(said) => {
                kept.push(said);
                kept_lessons.push(one.clone());
            }
            Err(error) => {
                let clash = repeats
                    .contains_key(&one.name)
                    .then(|| teaching::contradicted(&error))
                    .flatten();
                match clash {
                    Some(clash) => {
                        left.push(format!(
                            "{}: it goes against what's taught, so it isn't kept and nothing is changed. Say so in its line, naming the lesson, and ask nothing:\n{clash}",
                            one.name
                        ));
                        against.insert(one.name.clone(), clash);
                    }
                    None => left.push(format!("{}: {error}", one.name)),
                }
            }
        }
    }
    for one in now.effects.iter().filter(|one| chosen(&one.name)) {
        let mut given = json!({
            "kind": one.kind,
            "name": one.name,
            "category": one.category,
            "note": one.note,
            "brief": one.brief,
            "base_version": one.base_version,
            "allow_override":one.allow_override,
            "reason": one.said,
        });
        if let Some(fields) = given.as_object_mut() {
            if let Some(as_name) = &one.as_ {
                fields.insert("as".into(), json!(as_name));
            }
            if let Some(scope) = &one.for_ {
                fields.insert("for".into(), json!(scope));
            }
        }
        let saved = save_to_library(Call {
            app: Arc::clone(app),
            project: project.clone(),
            args: given,
        })
        .await;
        match saved {
            Ok(said) => {
                kept.push(text_of(&said));
                kept_effects.push(one.clone());
            }
            Err(error) => left.push(format!("{}: {error}", one.name)),
        }
    }
    let mut after = teaching::read_draft(&home, &project);
    after.lessons.retain(|one| {
        !kept_lessons
            .iter()
            .any(|gone| gone.name == one.name && gone.lane == one.lane && gone.text == one.text)
    });
    for one in &mut after.lessons {
        if let Some(why) = against.remove(&one.name) {
            one.against = Some(why);
        }
    }
    after.effects.retain(|one| {
        !kept_effects
            .iter()
            .any(|gone| gone.name == one.name && gone.at == one.at)
    });
    teaching::save_draft(app, &project, &after)?;
    let mut parts = vec![if kept.is_empty() {
        "Nothing was kept.".to_owned()
    } else {
        format!(
            "Kept:\n{}",
            kept.iter()
                .map(|one| format!("- {one}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    }];
    if !left.is_empty() {
        parts.push(format!(
            "Left in the draft:\n{}",
            left.iter()
                .map(|one| format!("- {one}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    Ok(text(parts.join("\n")))
}

// ── read_skill ──

pub async fn read_skill(call: Call) -> Answer {
    let (app, project, args) = (&call.app, call.project.as_str(), &call.args);
    project_of(app, project)?;
    let name = library_name(args.get("name"), "name")?;
    let places = place_here(app, project).await;
    let found = skills::skill(app, &name, &places).ok_or_else(|| {
        format!("no skill {name}: the ones there are listed in your instructions")
    })?;
    let sounds = match ensure_required(app, project, &found.text).await {
        Ok(lines) => lines,
        Err(error) => vec![format!(
            "the required intro sounds couldn't be brought in yet ({error})"
        )],
    };
    Ok(text(if sounds.is_empty() {
        found.text
    } else {
        format!(
            "{}\n\nRequired intro sounds for this project:\n{}",
            found.text,
            sounds
                .iter()
                .map(|one| format!("- {one}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    }))
}

// Resolve lessons without importing or modifying the edit. A failed lookup must
// never turn a network outage into a missing-sound finding.
pub async fn intro_sounds(app: &Arc<App>, project: &edit_core::Project) -> Vec<Value> {
    async fn resolve(app: &Arc<App>, project: &edit_core::Project) -> Result<Vec<Value>, String> {
        let places = skills::places_of_project(project);
        let mut wanted = Vec::new();
        let mut seen = HashSet::new();
        for lesson in skills::memories(app, &places) {
            for name in required_in_lesson(&lesson.text) {
                if seen.insert(name.clone()) {
                    wanted.push((lesson.name.clone(), name));
                }
            }
        }
        if wanted.is_empty() {
            return Ok(vec![]);
        }
        let listed = match skills::sounds(app) {
            Some(items) => items,
            None => library::list(app, "sound", false).await?,
        };
        let items = skills::for_place(&listed, &places);
        let mut out = vec![];
        for (lesson, name) in wanted {
            let Some(item) = items.iter().find(|item| item.name == name) else {
                out.push(json!({"lesson":lesson,"name":name,"error":"not in the library"}));
                continue;
            };
            let Some((version, meta)) = read_meta(app, item, None).await? else {
                out.push(
                    json!({"lesson":lesson,"name":name,"error":"a coded sound, not an audio file"}),
                );
                continue;
            };
            let media = media_with(app, project, &meta.sha256).await;
            out.push(json!({"lesson":lesson,"name":name,"key":item.key,"version":version.n,"filename":meta.filename,"duration":meta.duration,"volume_db":meta.volume_db,"source_in":meta.source_in,"sha256":meta.sha256,"media_id":media}));
        }
        Ok(out)
    }
    tokio::time::timeout(std::time::Duration::from_secs(8), resolve(app, project))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_library_version_is_one_moment_of_the_effect() {
        let home = tempfile::tempdir().unwrap();
        let app = crate::App::open(&crate::Config::new(home.path())).unwrap();
        let dir = home.path().join("date");
        std::fs::create_dir_all(&dir).unwrap();
        let publish = |picture: &str| {
            std::fs::write(dir.join("a.png"), picture).unwrap();
            std::fs::write(
                dir.join(effects::ENTRY),
                format!("<img src=\"a.png\" alt=\"{picture}\">"),
            )
            .unwrap();
        };
        publish("old");
        // A settings change under way: its picture is in, its page not yet.
        let gate = library::save_gate(app.store.home(), &library::effect_key("p1", "date"));
        let changing = gate.lock_owned().await;
        std::fs::write(dir.join("a.png"), "new").unwrap();
        let saving = tokio::spawn({
            let (app, dir) = (Arc::clone(&app), dir.clone());
            async move { snapshot(&app, "p1", "date", &dir, effects::ENTRY, Vec::new()).await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!saving.is_finished(), "read half a change");
        publish("new");
        drop(changing);
        let (kept, files) = saving.await.unwrap().unwrap();
        // The next change, while the version is still being sent up, isn't in it.
        publish("later");
        assert_eq!(files.keep.len(), 2);
        let read = |name: &str| std::fs::read_to_string(kept.path().join(name)).unwrap();
        assert_eq!(read("a.png"), "new");
        assert!(read(effects::ENTRY).contains("alt=\"new\""));
    }

    #[test]
    fn a_library_effect_that_types_without_saying_when_is_told_apart() {
        assert!(types_unsaid("const TYPE_RATE = 20; seek = (t) => {}"));
        assert!(!types_unsaid(
            "const TYPE_RATE = 20; window.typing = [[0, 1]];"
        ));
        assert!(!types_unsaid("map.fly(place)"));
    }

    #[test]
    fn effect_names_are_unique_across_the_visible_edit_style() {
        let one = |place: &str| {
            serde_json::from_value::<Item>(json!({
                "key":library::own_key("template", place, "date"),
                "kind":"template", "name":"date", "current":2, "latest":3
            }))
            .unwrap()
        };
        let related = ["channel".to_owned(), "group".to_owned()];
        let save = |all: &[Item], place: &str, args: Value| {
            template_publication(all, place, &related, "date", &args)
        };
        assert_eq!(save(&[one("other")], "channel", json!({})), Ok(0));
        let inherited = [one("group")];
        assert!(save(&inherited, "channel", json!({"for":"channel"})).is_err());
        assert!(save(&inherited, "channel", json!({"base_version":3})).is_err());
        assert_eq!(
            save(
                &inherited,
                "channel",
                json!({"for":"channel","allow_override":true})
            ),
            Ok(0)
        );
        let existing = [one("channel")];
        assert!(save(&existing, "group", json!({})).is_err());
        assert!(save(&existing, "group", json!({"allow_override":true})).is_err());
        assert!(save(
            &existing,
            "channel",
            json!({"for":"channel","allow_override":true})
        )
        .is_err());
        assert!(save(&existing, "channel", json!({"base_version":2})).is_err());
        assert_eq!(save(&existing, "channel", json!({"base_version":3})), Ok(3));
    }

    #[test]
    fn a_folder_keeps_what_its_page_names() {
        let dir = std::env::temp_dir().join(format!("edit-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("img")).unwrap_or_default();
        let write =
            |path: &str, body: &str| std::fs::write(dir.join(path), body).unwrap_or_default();
        write("scene.html", "<script src=\"draw.js\"></script>");
        write("draw.js", "const frames = n => `img/${n}.png`;");
        write("img/1.png", "x");
        write("reference.png", "big");
        write("footage.mp4", "video");
        write(
            ".given.json",
            "{\"footage.mp4\": {\"kind\": \"picture\", \"seconds\": 2.004, \"media\": \"m8\"}}",
        );
        let kept = needed(&dir, "scene.html", &[]).unwrap_or(Needed {
            keep: Vec::new(),
            left: Vec::new(),
        });
        assert_eq!(
            kept.keep,
            vec![".given.json", "draw.js", "img/1.png", "scene.html"]
        );
        let left: Vec<&str> = kept.left.iter().map(|one| one.0.as_str()).collect();
        assert_eq!(left, vec!["footage.mp4", "reference.png"]);
        assert!(for_library(&dir).is_ok());
        assert_eq!(
            given(&dir).get("footage.mp4"),
            Some(&json!({ "kind": "picture", "seconds": 2.0 }))
        );
        assert!(needed(&dir, "scene.html", &["nothing.png".to_owned()]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn intro_sounds_are_one_line_of_the_lesson() {
        let text = "Open on the loudest line.\n\n[requires-intro-sounds: riser-1, boom]";
        assert_eq!(required_in_lesson(text), vec!["riser-1", "boom"]);
        assert_eq!(with_required(text, &[]), "Open on the loudest line.");
        assert_eq!(
            with_required("Open.", &["whoosh".to_owned()]),
            "Open.\n\n[requires-intro-sounds: whoosh]"
        );
        assert_eq!(slugify("Riser_1sec (Final).WAV"), "riser-1sec-final");
        assert_eq!(slugify("___.wav"), "");
        assert!(library_name(Some(&json!("good-name-2")), "name").is_ok());
        assert!(library_name(Some(&json!("Bad")), "name").is_err_and(
            |said| said == "name is lower-case letters, digits and hyphens: \"Bad\" isn't"
        ));
        assert_eq!(size_text(14_200_000), "14 MB");
        assert_eq!(size_text(820_400), "820 KB");
    }
}
