//! The team's sound library (apps/server/src/library.ts): a Google Drive folder ("Music & SFX Library", a folder per
//! category under "Music" and "Sound effects") is the source of truth. Edit lists it through the relay's Google
//! gateway with the person's sign-in, and downloads a sound the first time it's used into
//! `<home>/library/<music|sfx>/<checksum>/`. Beside the sounds sit an index (a .txt with a note per file) and a usage
//! guide (a Doc), both read with the listing. The listing answers at once once read; two minutes on, Drive is read
//! again behind the answer.
//!
//!   GET  /api/library?refresh=          {sounds: [{id, name, kind, category, note?, bytes}], guide}; 503 on failure
//!   POST /api/projects/{id}/library     {sound, origin} → {media, project, rev}
//!
//! Not here: this machine's own Google sign-in (a developer's GOOGLE_DRIVE_* keys; the relay's gateway is used), and
//! the loudness arithmetic the agent's tools use (S6a).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use edit_core::LibraryKind;
use parking_lot::Mutex;
use regex::Regex;
use serde::Serialize;
use serde_json::Value;

use crate::channel_marks::drive_error;
use crate::App;

/// "Music & SFX Library" in the team's Drive.
const DEFAULT_FOLDER: &str = "1GngDWLQUNOYEnI068QsEkoAfHPAuZAyM";
const API: &str = "https://www.googleapis.com/drive/v3";
const FOLDER: &str = "application/vnd.google-apps.folder";
const DOC: &str = "application/vnd.google-apps.document";
/// Drive is read again after this, so a sound added there shows up without a restart.
const FRESH: Duration = Duration::from_secs(120);
const AUDIO: &[&str] = &["wav", "mp3", "m4a", "aif", "aiff", "flac", "ogg", "aac"];
/// Longer sound effects are beds (drones, heartbeats): no hit to line up.
const HIT_SECONDS: f64 = 15.0;
/// A sound effect's hits are looked for in its first this many seconds.
const HITS_WITHIN: f64 = 12.0;
const HIT_STEP: f64 = 0.02;
/// sfx.ts's marker names and the hit's play length.
pub const HIT: &str = "hit";
pub const OTHER_HIT: &str = "another hit";
const HIT_PLAY: f64 = 1.8;
/// A one-moment sound, whatever its length (sfx.ts `MOMENT`).
static MOMENT: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?i)whoosh|swoosh|swish|impact|\bhit\b|boom|click|riser|stinger|slam|thud|transition|shutter")
        .ok()
});
/// A download that takes longer than this is given up.
const DOWNLOAD_TIME: Duration = Duration::from_secs(600);
/// The most a library file may be.
const MOST_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// A sound as listed (`file` and `md5` kept to the listing).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Sound {
    pub id: String,
    pub name: String,
    pub kind: LibraryKind,
    pub category: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub bytes: u64,
    #[serde(skip)]
    pub file: String,
    #[serde(skip)]
    pub md5: String,
}

impl Sound {
    /// The folder its download is kept in: its checksum's start.
    fn folder(&self) -> &str {
        self.md5.get(..12).unwrap_or(&self.md5)
    }
}

/// What the library holds.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Listing {
    pub sounds: Vec<Sound>,
    /// The usage guide, as plain text.
    pub guide: String,
}

/// The library's listing and downloads (one per App).
#[derive(Default)]
pub struct Library {
    listing: Mutex<Option<(Instant, Arc<Listing>)>>,
    refreshing: AtomicBool,
    /// One download per file at a time.
    downloads: Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>,
    /// Each downloaded sound's folder → its category, from the last listing read.
    folders: Mutex<HashMap<String, String>>,
}

impl Library {
    /// A library file's category ("Music / Dark ambient drones") from its path, once the library has been listed.
    pub fn category_of(&self, path: &str) -> Option<String> {
        let parts: Vec<&str> = path.split(['/', '\\']).collect();
        let at = parts.iter().rposition(|part| *part == "library")?;
        let folder = parts.get(at + 2)?;
        self.folders.lock().get(*folder).cloned()
    }
}

/// What's in the library: once read it answers at once, and a listing two minutes old is read again behind it.
pub async fn list(app: &Arc<App>, refresh: bool) -> Result<Arc<Listing>, String> {
    if !refresh {
        let kept = app.library.listing.lock().clone();
        if let Some((at, listing)) = kept {
            if at.elapsed() >= FRESH && !app.library.refreshing.swap(true, Ordering::AcqRel) {
                let app = Arc::clone(app);
                tokio::spawn(async move {
                    if let Err(error) = reread(&app).await {
                        crate::diag::warn("library", &format!("rereading the library: {error}"));
                    }
                    app.library.refreshing.store(false, Ordering::Release);
                });
            }
            return Ok(listing);
        }
    }
    reread(app).await
}

async fn reread(app: &App) -> Result<Arc<Listing>, String> {
    let listing = Arc::new(read(app).await?);
    *app.library.listing.lock() = Some((Instant::now(), Arc::clone(&listing)));
    let mut folders = app.library.folders.lock();
    for sound in &listing.sounds {
        folders.insert(sound.folder().to_owned(), sound.category.clone());
    }
    Ok(listing)
}

fn root_folder() -> String {
    std::env::var("EDIT_LIBRARY_FOLDER").unwrap_or_else(|_| DEFAULT_FOLDER.to_owned())
}

/// A Drive API answer as text.
async fn text(app: &App, url: &str) -> Result<String, String> {
    let body = crate::channel_marks::drive_get(app, url, Duration::from_secs(60)).await?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

async fn children(app: &App, folder: &str) -> Result<Vec<Value>, String> {
    let mut files = Vec::new();
    let mut page = String::new();
    loop {
        let query = format!("'{folder}' in parents and trashed = false");
        let mut url = format!(
            "{API}/files?q={}&pageSize=1000&supportsAllDrives=true&includeItemsFromAllDrives=true&fields=nextPageToken,files(id,name,mimeType,size,md5Checksum)",
            encode(&query)
        );
        if !page.is_empty() {
            url.push_str(&format!("&pageToken={}", encode(&page)));
        }
        let value: Value =
            serde_json::from_str(&text(app, &url).await?).map_err(|error| error.to_string())?;
        if let Some(listed) = value.get("files").and_then(Value::as_array) {
            files.extend(listed.iter().cloned());
        }
        match value.get("nextPageToken").and_then(Value::as_str) {
            Some(next) => next.clone_into(&mut page),
            None => return Ok(files),
        }
    }
}

async fn read(app: &App) -> Result<Listing, String> {
    let mut sounds = Vec::new();
    let mut index = String::new();
    let mut guide = String::new();
    let mut level: Vec<(String, Vec<String>)> = vec![(root_folder(), Vec::new())];
    while !level.is_empty() {
        // Each folder is a request: a level of them read at once.
        let read =
            futures_util::future::join_all(level.iter().map(|(folder, _)| children(app, folder)))
                .await;
        let mut next = Vec::new();
        for ((_, path), result) in level.iter().zip(read) {
            for entry in result? {
                let field = |name: &str| {
                    entry
                        .get(name)
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned()
                };
                let (id, name, mime) = (field("id"), field("name"), field("mimeType"));
                if mime == FOLDER {
                    let mut deeper = path.clone();
                    deeper.push(name);
                    next.push((id, deeper));
                } else if path.is_empty() && mime == DOC {
                    guide =
                        text(app, &format!("{API}/files/{id}/export?mimeType=text/plain")).await?;
                } else if path.is_empty() && name.ends_with(".txt") {
                    index = text(app, &format!("{API}/files/{id}?alt=media")).await?;
                } else {
                    let Some((stem, ext)) = name.rsplit_once('.') else {
                        continue;
                    };
                    let Some((top, rest)) = path.split_first() else {
                        continue;
                    };
                    if !AUDIO.contains(&ext.to_lowercase().as_str()) {
                        continue;
                    }
                    let size = field("size");
                    let bytes = size
                        .strip_prefix('+')
                        .unwrap_or(&size)
                        .parse::<u64>()
                        .unwrap_or(0);
                    let md5 = field("md5Checksum");
                    sounds.push(Sound {
                        // Every Epidemic download ends in its name; it says nothing.
                        name: trim_end_matches(stem, " - Epidemic Sound").to_owned(),
                        kind: if top.to_lowercase() == "music" {
                            LibraryKind::Music
                        } else {
                            LibraryKind::Sfx
                        },
                        category: rest.join(" / "),
                        note: None,
                        bytes,
                        md5: if md5.is_empty() { id.clone() } else { md5 },
                        file: name.clone(),
                        id,
                    });
                }
            }
        }
        level = next;
    }
    let found = notes(&index);
    for sound in &mut sounds {
        sound.note = found
            .get(&sound.id)
            .or_else(|| found.get(&sound.file))
            .cloned();
    }
    let kind = |sound: &Sound| match sound.kind {
        LibraryKind::Music => "music",
        LibraryKind::Sfx => "sfx",
    };
    sounds.sort_by(|a, b| {
        kind(a)
            .cmp(kind(b))
            .then_with(|| a.category.cmp(&b.category))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(Listing {
        sounds,
        guide: guide.trim_start_matches('\u{feff}').trim().to_owned(),
    })
}

fn trim_end_matches<'a>(text: &'a str, suffix: &str) -> &'a str {
    text.trim_end_matches(suffix)
}

/// The index's note for each file, by Drive id and by file name (library.ts `notes`).
pub fn notes(index: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for entry in index.replace("\r\n", "\n").split("\n\n") {
        let lines: Vec<&str> = entry.lines().map(str::trim).collect();
        if !lines.first().is_some_and(|line| line.starts_with('[')) {
            continue;
        }
        let Some(note) = lines
            .iter()
            .find_map(|line| line.strip_prefix("Source note:"))
            .map(clean_note)
        else {
            continue;
        };
        let Some(note) = note else {
            continue;
        };
        if let Some(file) = lines.get(1) {
            out.insert((*file).to_owned(), note.clone());
        }
        let id = lines
            .iter()
            .find_map(|line| line.strip_prefix("Drive file:"))
            .and_then(|rest| rest.split("/d/").nth(1))
            .map(|rest| rest.split('/').next().unwrap_or("").to_owned());
        if let Some(id) = id {
            out.insert(id, note);
        }
    }
    out
}

/// "Whoosh 1, very low volume: Epidemic Sound" → "very low volume" (library.ts `cleanNote`).
pub fn clean_note(given: &str) -> Option<String> {
    let mut note = given.trim();
    if let Some((before, _)) = note.rsplit_once(": ") {
        note = before;
    }
    let label = |part: &str| {
        part.rsplit_once(' ').is_some_and(|(word, number)| {
            !word.is_empty() && number.chars().all(|char| char.is_ascii_digit())
        })
    };
    let mut parts: Vec<&str> = note.split(", ").collect();
    if parts.first().is_some_and(|first| label(first)) {
        parts.remove(0);
    }
    let joined = parts.join(", ");
    (!joined.is_empty()).then_some(joined)
}

/// URL-encodes a query value (every byte but unreserved ones as %XX).
pub fn encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// A file name as a library folder takes it.
pub fn safe_name(name: &str) -> String {
    let replaced: String = name
        .chars()
        .map(|char| {
            if matches!(char, '/' | '\\' | ':' | '\0') {
                '_'
            } else {
                char
            }
        })
        .collect();
    let cleaned = replaced.trim().trim_start_matches('.');
    if cleaned.is_empty() {
        "sound.wav".to_owned()
    } else {
        cleaned.to_owned()
    }
}

/// The sound's file on disk, downloaded if it isn't there. Its folder is named after the file's checksum, so a sound
/// replaced in Drive is a new file and projects using the old one keep it.
pub async fn file(app: &App, sound: &Sound) -> Result<PathBuf, String> {
    let kind = match sound.kind {
        LibraryKind::Music => "music",
        LibraryKind::Sfx => "sfx",
    };
    let dir = app
        .store
        .home()
        .join("library")
        .join(kind)
        .join(sound.folder());
    let path = dir.join(safe_name(&sound.file));
    let here = |path: PathBuf| async move {
        tokio::task::spawn_blocking(move || crate::files::is_file(&path))
            .await
            .unwrap_or(false)
    };
    if here(path.clone()).await {
        return Ok(path);
    }
    // One download per file at a time (two sounds in Drive can be the same file): a second ask waits, then finds it.
    let lock = Arc::clone(
        app.library
            .downloads
            .lock()
            .entry(path.clone())
            .or_default(),
    );
    let _held = lock.lock().await;
    if here(path.clone()).await {
        return Ok(path);
    }
    let part = dir.join(format!(".{}.download", safe_name(&sound.file)));
    {
        let (dir, part) = (dir.clone(), part.clone());
        tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&dir)?;
            match std::fs::remove_file(&part) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            }
        })
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())?;
    }
    let started = Instant::now();
    let fetched = download(app, &sound.id, &part).await;
    let failed = fetched.as_ref().err().map(String::as_str);
    crate::diag::record(
        "library",
        "library: download",
        started.elapsed().as_secs_f64() * 1000.0,
        failed.map(|_| "refused"),
    );
    let finished = {
        let (part, path) = (part.clone(), path.clone());
        let fetched = fetched.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(error) = fetched {
                let _ = std::fs::remove_file(&part);
                return Err(error);
            }
            std::fs::rename(&part, &path).map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| error.to_string())?
    };
    finished.map(|()| path)
}

/// Downloads Drive file `id` to `to` through the relay's Google gateway, streamed to disk.
async fn download(app: &App, id: &str, to: &Path) -> Result<(), String> {
    use futures_util::StreamExt;
    let headers = app.relay.signed_headers().await?;
    if headers.is_empty() {
        if app.accounts.has_session() {
            return Err(format!(
                "{}: {}",
                crate::relay::UNREACHABLE,
                app.accounts.renewal_words()
            ));
        }
        return Err("The sound library and Google Drive need you signed in to Edit.".to_owned());
    }
    let url = format!("{API}/files/{id}?alt=media&supportsAllDrives=true");
    let rest = url.strip_prefix("https://").unwrap_or(&url);
    let through = format!("{}/v1/google/{rest}", app.relay.url());
    let answer = app
        .relay
        .http()
        .get(&through)
        .headers(headers)
        .timeout(DOWNLOAD_TIME)
        .send()
        .await
        .map_err(|error| format!("couldn't reach Google Drive: {error}"))?;
    let status = answer.status().as_u16();
    if status != 200 {
        let body = answer.text().await.unwrap_or_default();
        return Err(drive_error(status, &body));
    }
    let pieces = answer
        .bytes_stream()
        .map(|piece| piece.map_err(|error| format!("couldn't reach Google Drive: {error}")));
    crate::uploads::stream_to_file(Box::pin(pieces), to, None, MOST_BYTES)
        .await
        .map(|_| ())
}

/// The sound `id` in the listing, read again once when it isn't there (just added in Drive).
pub async fn find(app: &Arc<App>, id: &str) -> Result<Sound, String> {
    let listing = list(app, false).await?;
    if let Some(sound) = listing.sounds.iter().find(|sound| sound.id == id) {
        return Ok(sound.clone());
    }
    list(app, true)
        .await?
        .sounds
        .iter()
        .find(|sound| sound.id == id)
        .cloned()
        .ok_or_else(|| format!("no sound {id} in the library; list_library shows what's there"))
}

/// A sound effect's separate hits, each `[start, end]` s: bursts within 30 dB of its loudest (blocking).
fn hits_of(path: &Path, duration: f64) -> Result<Vec<[f64; 2]>, String> {
    let steps = (duration.min(HITS_WITHIN) / HIT_STEP).ceil() as usize;
    if steps <= 1 {
        return Ok(Vec::new());
    }
    let blocks = edit_engine::loudness::blocks(path)?;
    let peaks: Vec<f64> = (0..steps)
        .map(|at| blocks.span(at as f64 * HIT_STEP, HIT_STEP).peak)
        .collect();
    Ok(bursts_of(&peaks, HIT_STEP))
}

/// The bursts in a run of peaks (dBFS, one a `step`): loud is within 30 dB of the loudest and above -50; a gap under
/// 80 ms joins two.
pub fn bursts_of(peaks: &[f64], step: f64) -> Vec<[f64; 2]> {
    let top = peaks
        .iter()
        .copied()
        .filter(|peak| peak.is_finite())
        .fold(f64::NEG_INFINITY, f64::max);
    if !top.is_finite() {
        return Vec::new();
    }
    let loud = (top - 30.0).max(-50.0);
    let mut out: Vec<[f64; 2]> = Vec::new();
    for (at, peak) in peaks.iter().enumerate() {
        if peak.is_nan() || *peak <= loud {
            continue;
        }
        let (from, to) = (at as f64 * step, (at + 1) as f64 * step);
        match out.last_mut() {
            Some(last) if from - last[1] < 0.08 => last[1] = to,
            _ => out.push([from, to]),
        }
    }
    out
}

/// Downloads a library sound and adds it to project `id`'s media (once); a short sound effect comes with a "hit"
/// marker on its loudest moment. The media's id.
pub async fn import_sound(
    app: &Arc<App>,
    id: &str,
    sound_id: &str,
    origin: &str,
) -> Result<String, String> {
    let sound = find(app, sound_id).await?;
    let path = file(app, &sound).await?;
    let app = Arc::clone(app);
    let (id, origin) = (id.to_owned(), origin.to_owned());
    tokio::task::spawn_blocking(move || place_sound(&app, &id, &sound, &path, &origin))
        .await
        .map_err(|error| format!("adding the sound crashed ({error}); this is a bug in Edit"))?
}

/// The import and markers of `import_sound` (blocking: the sound is probed and measured).
fn place_sound(
    app: &App,
    id: &str,
    sound: &Sound,
    path: &Path,
    origin: &str,
) -> Result<String, String> {
    let imported = crate::import::import_paths(
        app,
        id,
        &[path.to_string_lossy().into_owned()],
        false,
        origin,
    )?;
    let Some(media_id) = imported.added.first().cloned() else {
        return Err(format!(
            "couldn't import {}: {:?}",
            sound.name, imported.errors
        ));
    };
    let live = app.store.get(id);
    let media = live
        .as_ref()
        .and_then(|live| live.project.media(&media_id).cloned());
    let Some(media) = media else {
        return Ok(media_id);
    };
    let one_moment = sound.kind == LibraryKind::Sfx
        && (media.duration <= HIT_SECONDS
            || MOMENT
                .as_ref()
                .is_some_and(|moment| moment.is_match(&sound.name)));
    let hit = if one_moment && media.markers.is_empty() {
        Some(edit_engine::loudness::blocks(path)?.loudest_moment())
    } else {
        None
    };
    let marked = media.markers.iter().any(|marker| marker.name == OTHER_HIT);
    let others = if one_moment && !marked {
        hits_of(path, media.duration).unwrap_or_default()
    } else {
        Vec::new()
    };
    if media.library != Some(sound.kind) || hit.is_some() || others.len() > 1 {
        app.store.update(id, origin, |edited| {
            let Some(target) = edited.media.iter_mut().find(|item| item.id == media_id) else {
                return Ok(());
            };
            target.library = Some(sound.kind);
            if let (Some(hit), true) = (hit, target.markers.is_empty()) {
                target.markers = vec![edit_core::Marker {
                    time: hit,
                    name: HIT.to_owned(),
                    note: String::new(),
                }];
            }
            let at = target
                .markers
                .iter()
                .find(|marker| marker.name == HIT)
                .map(|marker| marker.time);
            if let (true, Some(at), false) = (
                others.len() > 1,
                at,
                target.markers.iter().any(|marker| marker.name == OTHER_HIT),
            ) {
                let own = others
                    .iter()
                    .enumerate()
                    .find(|(_, [from, to])| at >= from - HIT_STEP && at <= to + HIT_STEP)
                    .map(|(index, span)| (index, *span));
                if let Some((own, [from, to])) = own {
                    if to - from <= HIT_PLAY {
                        for (index, [from, _]) in others.iter().enumerate() {
                            if index != own {
                                target.markers.push(edit_core::Marker {
                                    time: *from,
                                    name: OTHER_HIT.to_owned(),
                                    note: String::new(),
                                });
                            }
                        }
                    }
                }
            }
            Ok(())
        })?;
    }
    Ok(media_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_are_read_by_id_and_file() {
        let index = "[Music / Investigative]\nOut There.wav\nSource note: Whoosh 1, very low volume: Epidemic Sound\nDrive file: https://drive.google.com/file/d/abc123/view?usp=drivesdk\n\n[Sfx]\nHit.wav\nSource note: Hit 2: Epidemic";
        let found = notes(index);
        assert_eq!(found.get("Out There.wav").unwrap(), "very low volume");
        assert_eq!(found.get("abc123").unwrap(), "very low volume");
        assert!(!found.contains_key("Hit.wav"));
    }

    #[test]
    fn names_are_made_safe_for_a_folder() {
        assert_eq!(safe_name("a/b:c.wav"), "a_b_c.wav");
        assert_eq!(safe_name("..."), "sound.wav");
        assert_eq!(safe_name(" .hidden.wav"), "hidden.wav");
    }

    #[test]
    fn bursts_join_across_short_gaps() {
        let peaks = [
            -80.0, -10.0, -10.0, -80.0, -80.0, -80.0, -80.0, -80.0, -12.0,
        ];
        assert_eq!(bursts_of(&peaks, 0.02).len(), 2);
        assert!(bursts_of(&[f64::NEG_INFINITY], 0.02).is_empty());
    }
}
