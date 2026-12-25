//! A script's footage is kept in the cloud, and on this Mac only as much as its room allows (script/storage.ts): the
//! same rule as Edit's own footage. Footage goes only while the disk holding Edit's cache has less free than Edit keeps
//! (cloud_media's `keep_free`, 15 GB), the scripts left alone longest first. A script that goes has every footage file
//! the cloud holds deleted here: one the script's own sync keeps on R2 at the same size and time (its ledger), or one
//! in Edit's originals (`edit-shared.json`). The preview then plays from the cloud (cloud.rs `stream`); work that
//! needs it brings it back first (`preview_here`), from the cloud, else made again from where it came from: a YouTube link, or
//! for a Drive case's recording (`drive/NN.ext`) the Drive file its import listed (`drive/manifest.json`), taken only
//! when it's the file the script was made from (the size listed then or the sync kept, or the hash Edit's originals
//! name; with none of them it isn't fetched), stopped with the job. What only this Mac has stays.
//!
//! A preview made of the recordings themselves (a compilation's videos, a Drive case's several recordings, reused
//! cases after them, or a YouTube video read from Edit's originals: `originalPath` is the preview) is made again from
//! them as the import made it (`rebuild`): each part fetched by its link (`stretches`: the copy the import kept here,
//! else Edit's originals, else YouTube through yt-dlp or Drive, a case's recording by what its import kept), made its
//! piece, and joined. Each piece must be as long as the part the words were heard on, and end where it did, within
//! refetch.rs's slack (a quarter second, or half a percent): a compilation's Drive video has no size or hash kept, so
//! its length is how it's told; anything else is refused. Footage an archive or the cloud lost comes back the same way
//! (`come_back`, for archive.rs), but one recording that can't doesn't cost the script its preview: it plays black for as
//! long as it was, until it comes or a link to the same video takes its place.
//!
//! A Drive recording goes to Edit's originals beside the import, so each round first asks which of them the cloud has
//! whole by now and notes those (streamed.rs `note_drive`).
//!
//! `edit cache` lists each script's footage here and why it stays (`held_here`), and `edit cache clean` lets it go by the
//! same rule (`clean`, and `clean_one` for a script named by hand): both ask `weigh`, so what's said is what's done.
//!
//! The rounds run a couple of minutes after Edit starts, then every ten. Folders in the scripts' root with no
//! script.json aren't scripts: one is cleared once nothing can need it (untouched a day, not a script the cloud has,
//! nothing at work on it, no project's media inside it), and the rest are said once.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::{archive, cloud, jobs, media, scripting, sources, store};
use crate::files::now_ms;
use crate::{diag, App};

/// A script untouched this long, and footage this old, may be left to the cloud when room is short.
pub const IDLE_MS: u64 = 30 * 60_000;
const EVERY: Duration = Duration::from_secs(10 * 60);
const FIRST: Duration = Duration::from_secs(2 * 60);
/// How long a folder with no script is left untouched before it's cleared.
const STRAY_QUIET_MS: u64 = 24 * 60 * 60_000;

/// What counts as footage in a script's folder: video and sound, the big files.
pub fn is_footage(name: &str) -> bool {
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_lowercase())
        .unwrap_or_default();
    edit_engine::media::VIDEO_EXTENSIONS.contains(&extension.as_str())
        || edit_engine::media::AUDIO_EXTENSIONS.contains(&extension.as_str())
        || extension == "ts"
        || extension == "part"
}

/// Every footage file in a script's folder, by its path inside it; `all` takes in the hidden folders and `footage/`.
pub fn footage_files(dir: &Path, all: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(at) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&at) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = at.join(&name);
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                if all || (!name.starts_with('.') && path != dir.join("footage")) {
                    stack.push(path);
                }
            } else if is_footage(&name) && !store::in_the_making(&name) {
                if let Ok(relative) = path.strip_prefix(dir) {
                    out.push(relative.to_string_lossy().replace('\\', "/"));
                }
            }
        }
    }
    out
}

/// Footage made from the preview itself (a transcription's sound, a stretch's exact cut, a joined preview's pieces, a
/// download left partway): made again when it's needed, never fetched back.
pub fn made_from_preview(name: &str) -> bool {
    ["exact/", "pieces/", "transcript/"]
        .iter()
        .any(|folder| name.starts_with(folder))
        || name.ends_with(".part")
        || name.contains(".partial.")
}

/// Deletes the footage the cloud named at the script's own keys (`names`, the footage sweep's archive took those from
/// R2), and nothing else: a recording only this Mac has stays, as the sweep didn't take it. The bytes freed.
pub fn purge_named(dir: &Path, names: &[String]) -> u64 {
    let mut freed = 0;
    for name in names {
        let Some(path) = cloud::inside(dir, name) else {
            continue;
        };
        if !is_footage(name) || !path.is_file() {
            continue;
        }
        freed += std::fs::metadata(&path).map_or(0, |meta| meta.len());
        let _ = std::fs::remove_file(&path);
    }
    freed
}

/// Deletes the footage in a script's folder (an archive), keeping everything else: the bytes freed.
pub fn purge(dir: &Path) -> u64 {
    let mut freed = 0;
    for name in footage_files(dir, true) {
        let path = dir.join(&name);
        freed += std::fs::metadata(&path).map_or(0, |meta| meta.len());
        let _ = std::fs::remove_file(&path);
    }
    freed
}

/// What of the script is in Edit's originals: its file (by its path in the folder) and key.
pub fn shared(dir: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(dir.join("edit-shared.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_array().cloned())
        .map(|entries| {
            entries
                .iter()
                .filter(|entry| !store::truthy(entry.get("pending")))
                .filter_map(|entry| {
                    Some((
                        entry.get("file")?.as_str()?.to_owned(),
                        entry.get("key")?.as_str()?.to_owned(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Work running on it here, or its page open here: the file must not go from under it.
fn busy(app: &App, id: &str) -> bool {
    app.script.working(id)
        || app.script.footage.running(id)
        || app.script.locks.open_here(id, &app.cloud_projects.timing())
}

const IN_USE: &str = "open here now, or work running on it: kept";

/// A script's footage here, and what of it may be left to the cloud now.
#[derive(Default)]
struct Weighed {
    title: String,
    updated: u64,
    /// All of its footage here, and what of it the cloud holds and nothing here needs.
    bytes: u64,
    leaving_bytes: u64,
    leaving: Vec<String>,
    /// What of `leaving` is in Edit's originals, not at the script's own keys.
    in_edit: HashMap<String, String>,
    /// Why what stays stays, or when it all goes.
    why: String,
}

/// Weighs script `id`'s footage here: `free` and `edit cache` go by the same answer.
fn weigh(app: &App, data: &Path, id: &str, now: u64, idle: u64) -> Result<Weighed, String> {
    let dir = store::script_dir(data, id).map_err(|error| error.message)?;
    let names = footage_files(&dir, false);
    if names.is_empty() {
        return Ok(Weighed::default());
    }
    let row = match app.script.lists.row_of(&dir) {
        Some(row) => row,
        None => store::read(&dir).map_err(|error| error.message)?,
    };
    let updated = row.get("updatedAt").and_then(Value::as_f64).unwrap_or(0.0) as u64;
    let mut out = Weighed {
        title: store::text(&row, "title").to_owned(),
        updated,
        in_edit: shared(&dir),
        ..Weighed::default()
    };
    let recent = "changed here in the last half hour: kept";
    let (mut only_here, mut fresh) = (0, 0);
    for name in names {
        let path = dir.join(&name);
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        out.bytes += meta.len();
        let kept = app.script.sync.file_key(data, id, &name);
        let held = kept.is_some_and(|kept| {
            !kept.key.is_empty() && kept.size == meta.len() && kept.mtime == cloud::mtime(&path)
        });
        if !out.in_edit.contains_key(&name) && !held {
            only_here += meta.len();
        } else if now.saturating_sub(cloud::mtime(&path)) < idle {
            fresh += meta.len();
        } else {
            out.leaving_bytes += meta.len();
            out.leaving.push(name);
        }
    }
    let stays = if busy(app, id) {
        Some(IN_USE.to_owned())
    } else if archive::archived(data, id) {
        Some("archived: its footage is the archive's to move".to_owned())
    } else if store::text(&row, "status") != "ready" {
        Some("not imported yet: kept until it is (edit script retry tries again, edit script delete lets it go)".to_owned())
    } else if now.saturating_sub(updated) < idle {
        Some(recent.to_owned())
    } else if let Some(why) = app.script.sync.refused(id) {
        Some(format!("the cloud wouldn't take the script ({why}): kept"))
    } else if app.script.sync.rev_of(data, id).is_none() {
        Some("the script isn't in the cloud yet: kept until it is".to_owned())
    } else {
        None
    };
    if let Some(why) = stays {
        out.leaving.clear();
        out.leaving_bytes = 0;
        out.why = why;
        return Ok(out);
    }
    out.why = match (out.leaving.is_empty(), only_here > 0) {
        (false, false) => {
            "in the cloud: goes when room is short, and comes back when it's needed".to_owned()
        }
        (false, true) => format!(
            "{:.1} GB is only on this computer and stays until the cloud has it; the rest goes when room is short",
            only_here as f64 / 1e9
        ),
        (true, _) if fresh > 0 => recent.to_owned(),
        (true, _) => "only on this computer: kept until the cloud has it".to_owned(),
    };
    Ok(out)
}

/// Leaves an idle script's footage to the cloud: the bytes freed.
pub fn free(app: &App, data: &Path, id: &str, now: u64, idle: u64) -> Result<u64, String> {
    Ok(let_go(app, data, id, now, idle, None)?.leaving_bytes)
}

/// A footage file here the cloud should hold whole, as it's named there.
#[derive(Clone)]
pub(crate) struct Leaving {
    pub path: PathBuf,
    pub bytes: u64,
    pub key: String,
}

/// Every script's footage that may be left to the cloud now, for the cloud to be asked about (blocking).
pub(crate) fn leaving(app: &App, data: &Path, now: u64) -> Vec<Leaving> {
    let mut out = Vec::new();
    for id in store::ids(data) {
        let (Ok(mut one), Ok(dir)) = (
            weigh(app, data, &id, now, IDLE_MS),
            store::script_dir(data, &id),
        ) else {
            continue;
        };
        for name in one.leaving {
            let key = one.in_edit.remove(&name).or_else(|| {
                let kept = app.script.sync.file_key(data, &id, &name)?;
                Some(kept.key)
            });
            let path = dir.join(&name);
            if let (Some(key), Ok(meta)) = (key, std::fs::metadata(&path)) {
                out.push(Leaving {
                    path,
                    bytes: meta.len(),
                    key,
                });
            }
        }
    }
    out
}

/// Leaves the footage in `whole`, which the cloud has just said it has, to it: the bytes freed (blocking).
pub(crate) fn leave(app: &App, data: &Path, whole: &HashSet<PathBuf>) -> u64 {
    if whole.is_empty() {
        return 0;
    }
    store::ids(data)
        .iter()
        .filter_map(|id| let_go(app, data, id, now_ms(), IDLE_MS, Some(whole)).ok())
        .map(|one| one.leaving_bytes)
        .sum()
}

/// `free`, with what went and why the rest stayed; only what's in `whole` when it's given.
fn let_go(
    app: &App,
    data: &Path,
    id: &str,
    now: u64,
    idle: u64,
    whole: Option<&HashSet<PathBuf>>,
) -> Result<Weighed, String> {
    let mut weighed = weigh(app, data, id, now, idle)?;
    if let Some(whole) = whole {
        let dir = store::script_dir(data, id).map_err(|error| error.message)?;
        weighed
            .leaving
            .retain(|name| whole.contains(&dir.join(name)));
        weighed.leaving_bytes = weighed
            .leaving
            .iter()
            .filter_map(|name| std::fs::metadata(dir.join(name)).ok())
            .map(|meta| meta.len())
            .sum();
    }
    if weighed.leaving.is_empty() {
        return Ok(weighed);
    }
    let dir = store::script_dir(data, id).map_err(|error| error.message)?;
    // The cloud's copy must be of a script that reads here, and nothing may have started on it meanwhile.
    store::read(&dir).map_err(|error| error.message)?;
    if busy(app, id) {
        weighed.leaving.clear();
        weighed.leaving_bytes = 0;
        weighed.why = IN_USE.to_owned();
        return Ok(weighed);
    }
    // Noted before they go, so a push in between keeps them in the cloud's list rather than dropping them.
    let own: Vec<String> = weighed
        .leaving
        .iter()
        .filter(|name| !weighed.in_edit.contains_key(*name))
        .cloned()
        .collect();
    cloud::left_in_cloud(data, id, &own);
    for name in &weighed.leaving {
        let _ = std::fs::remove_file(dir.join(name));
    }
    diag::info(
        "script",
        &format!(
            "{}: {} MB of footage left to the cloud ({})",
            cloud::named(id, &weighed.title),
            weighed.leaving_bytes / 1_000_000,
            weighed.leaving.join(", ")
        ),
    );
    Ok(weighed)
}

/// Every script holding footage here as `edit cache` lists it, the most first (blocking). `done`: the keys Home's
/// Done list keeps (`script:<id>`).
pub fn held_here(app: &App, data: &Path, done: &HashSet<String>, now: u64) -> Vec<Value> {
    let mut held: Vec<(u64, Value)> = store::ids(data)
        .into_iter()
        .filter_map(|id| {
            let one = weigh(app, data, &id, now, IDLE_MS).ok()?;
            (one.bytes > 0).then(|| {
                (
                    one.bytes,
                    serde_json::json!({
                        "id": id,
                        "short": crate::routes::short_id(&id),
                        "name": one.title,
                        "bytes": one.bytes,
                        "copies": one.leaving_bytes,
                        "done": done.contains(&format!("script:{id}")),
                        "changed": one.updated,
                        "why": one.why,
                    }),
                )
            })
        })
        .collect();
    held.sort_by_key(|one| std::cmp::Reverse(one.0));
    held.into_iter().map(|(_, one)| one).collect()
}

/// What `edit cache clean` let go of the scripts' footage.
#[derive(Default)]
pub struct Cleaned {
    pub files: u64,
    pub bytes: u64,
    pub kept: Option<String>,
}

/// One script's footage let go now, however lately it was changed: never while it's open or worked on, nor what the
/// cloud doesn't hold (blocking).
pub fn clean_one(app: &App, data: &Path, id: &str) -> Result<Cleaned, String> {
    let one = let_go(app, data, id, now_ms(), 0, None)?;
    Ok(Cleaned {
        files: one.leaving.len() as u64,
        bytes: one.leaving_bytes,
        kept: (one.leaving_bytes < one.bytes).then_some(one.why),
    })
}

/// The scripts' share of `edit cache clean` (blocking): the done ones' footage, and the ones not changed in
/// `older_than_ms`, go; then, while `over` bytes must still go, the ones left alone longest.
pub fn clean(
    app: &App,
    data: &Path,
    done: &HashSet<String>,
    older_than_ms: Option<u64>,
    over: i64,
) -> Cleaned {
    let now = now_ms();
    let mut order: Vec<(bool, u64, String)> = held_here(app, data, done, now)
        .iter()
        .filter(|one| one["copies"].as_u64().unwrap_or(0) > 0)
        .map(|one| {
            let changed = one["changed"].as_u64().unwrap_or(0);
            let let_go = one["done"] == true
                || older_than_ms.is_some_and(|ms| now.saturating_sub(changed) >= ms);
            (!let_go, changed, store::text(one, "id").to_owned())
        })
        .collect();
    order.sort();
    let mut out = Cleaned::default();
    for (needed, _, id) in order {
        if needed && i64::try_from(out.bytes).unwrap_or(i64::MAX) >= over {
            break;
        }
        if let Ok(one) = let_go(app, data, &id, now, IDLE_MS, None) {
            out.files += one.leaving.len() as u64;
            out.bytes += one.leaving_bytes;
        }
    }
    out
}

/// A footage file back from the cloud: the script's own copy, or Edit's original. False when the cloud has neither.
async fn from_cloud(app: &Arc<App>, data: &Path, id: &str, dir: &Path, name: &str) -> bool {
    let fetched = match shared(dir).get(name) {
        Some(key) => app
            .cloud
            .download(key, &dir.join(name), None)
            .await
            .map_err(|error| error.message().to_owned()),
        None if app
            .script
            .sync
            .file_key(data, id, name)
            .is_some_and(|kept| !kept.key.is_empty()) =>
        {
            cloud::fetch_file(app, data, id, name).await.map(|_| ())
        }
        None => return false,
    };
    match fetched {
        Ok(()) => true,
        Err(error) => {
            diag::warn(
                "script",
                &format!(
                    "{}: {name} didn't come back from the cloud: {error}",
                    cloud::named(id, "")
                ),
            );
            false
        }
    }
}

/// What a Drive case's recording must be to be the one the script was made from: its size as Drive listed it at import,
/// else as the script's sync last kept it, or its hash as Edit's originals name it.
enum Known {
    Size(u64),
    Hash(String),
}

/// A Drive case's recording `name` (`drive/NN.ext`, NN its place in the import's `drive/manifest.json`) downloaded
/// again from Drive. `None`: it isn't one. It's downloaded beside (`drive/.again/`) and put in place only when it's
/// the file the script was made from (`Known`); with nothing to tell it by, it isn't downloaded at all: a file changed
/// since isn't the one the script's words were timed on. `stop` (the job's) ends the download at its next piece.
async fn from_drive(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    dir: &Path,
    name: &str,
    stop: Option<Arc<AtomicBool>>,
) -> Option<Result<(), String>> {
    let file = name.strip_prefix("drive/")?;
    let (stem, _) = file.rsplit_once('.')?;
    let index: usize = stem.parse().ok()?;
    let listed = tokio::fs::read_to_string(dir.join("drive").join("manifest.json"))
        .await
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())?;
    let one = listed.get("recordings")?.as_array()?.get(index)?;
    let drive_id = store::text(one, "id").to_owned();
    if drive_id.is_empty() {
        return None;
    }
    let hashed = {
        let dir = dir.to_path_buf();
        tokio::task::spawn_blocking(move || shared(&dir))
            .await
            .unwrap_or_default()
            .get(name)
            .and_then(|key| crate::cloud_media::hash_folder_of_key(key))
    };
    let known = one
        .get("size")
        .and_then(Value::as_u64)
        .filter(|size| *size > 0)
        .or_else(|| {
            app.script
                .sync
                .file_key(data, id, name)
                .map(|kept| kept.size)
                .or_else(|| archive::away(dir)?.files.get(name).copied())
                .filter(|size| *size > 0)
        })
        .map(Known::Size)
        .or(hashed.map(Known::Hash));
    let Some(known) = known else {
        return Some(Err(
            "Edit kept neither its size nor its hash, so Drive's file can't be told from another and isn't fetched"
                .to_owned(),
        ));
    };
    let beside = dir.join("drive").join(".again");
    let fetched = async {
        let got = crate::drive_import::download(app, &beside, &drive_id, file, "", stop.as_deref())
            .await?;
        let differs = match &known {
            Known::Size(size) => {
                let got_size = tokio::fs::metadata(&got)
                    .await
                    .map_err(|error| error.to_string())?
                    .len();
                (got_size != *size).then(|| {
                    format!("Drive's file is {got_size} bytes now, not the {size} it was when the script was made")
                })
            }
            Known::Hash(hex) => {
                let (worker, path) = (Arc::clone(app), got.clone());
                let got_hex = tokio::task::spawn_blocking(move || {
                    crate::cloud_media::sha256_file(&worker, &path)
                })
                .await
                .map_err(|error| error.to_string())??;
                (got_hex != *hex)
                    .then(|| "Drive's file isn't the one the script was made from now".to_owned())
            }
        };
        if let Some(why) = differs {
            let _ = tokio::fs::remove_file(&got).await;
            return Err(why);
        }
        let place = dir.join(name);
        if tokio::fs::try_exists(&place).await.unwrap_or(false) {
            let _ = tokio::fs::remove_file(&got).await;
            return Ok(());
        }
        tokio::fs::rename(&got, &place)
            .await
            .map_err(|error| error.to_string())
    };
    Some(fetched.await)
}

/// Where a preview is made before it's moved into place: hidden, so the sync leaves it, and an .mp4 for FFmpeg.
fn making_beside(proxy: &Path) -> PathBuf {
    let short: String = crate::transcribe::uuid().chars().take(8).collect();
    proxy.with_file_name(format!(".proxy-making-{short}.mp4"))
}

/// Only invoked for an absent preview, never on a timeout or sign-in error.
/// A path sent by another computer is usable only inside this script's own folder.
pub(crate) async fn remake_preview(app: &Arc<App>, data: &Path, id: &str) -> Result<(), String> {
    let dir = store::script_dir(data, id).map_err(|e| e.message)?;
    let script = app.script.read_for(app, data, id).map_err(|e| e.message)?;
    let proxy = store::proxy_path(&dir);
    let _pins = crate::file_pins::pin([&dir]);
    if proxy.is_file() {
        return Ok(());
    }
    let original = in_folder(&dir, id, store::text(&script, "originalPath"))
        .and_then(|name| cloud::inside(&dir, &name))
        .filter(|p| {
            p.is_file()
                && p.canonicalize()
                    .ok()
                    .zip(dir.canonicalize().ok())
                    .is_some_and(|(p, d)| p.starts_with(d))
        });
    if let Some(source) = original.filter(|_| store::parts(&script).len() <= 1) {
        let duration = script
            .get("durationMs")
            .and_then(Value::as_f64)
            .unwrap_or_default();
        if duration <= 0. {
            return Err("the recording has no length to check it by".into());
        }
        let partial = tempfile::Builder::new()
            .prefix(".proxy-making-")
            .suffix(".mp4")
            .tempfile_in(&dir)
            .map_err(|e| e.to_string())?
            .into_temp_path();
        crate::playback::cut::progress(app, id, 1, 2);
        media::encode_proxy(&source, &partial, duration, None).await?;
        let got = media::streams(&partial).await?;
        if !got.video || differs(got.duration_ms, duration) {
            return Err(not_the_same(
                store::text(&script, "title"),
                got.duration_ms,
                duration,
            ));
        }
        if store::read(&dir).map_err(|e| e.message)? != script {
            return Err("the script changed while its preview was being made".into());
        }
        partial
            .persist_noclobber(&proxy)
            .map_err(|e| e.to_string())?;
    } else {
        rebuild(app, data, id, &dir, &script, None).await?;
    }
    cloud::forget_purged(data, id, "proxy.mp4");
    Ok(())
}

/// The script's recordings back on this Mac, from the cloud, else from where they came from: what couldn't come back.
pub async fn recordings(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    job: Option<&jobs::Job>,
) -> Result<Vec<String>, String> {
    let dir = store::script_dir(data, id).map_err(|error| error.message)?;
    let (script, went) = {
        let dir = dir.clone();
        tokio::task::spawn_blocking(move || (store::read(&dir), archive::away(&dir)))
            .await
            .map_err(|error| error.to_string())?
    };
    let script = script.map_err(|error| error.message)?;
    let title = store::text(&script, "title").to_owned();
    let mut missing = Vec::new();
    // The recording itself, as the import kept it (its path as the Mac that imported it wrote it).
    let original = in_folder(&dir, id, store::text(&script, "originalPath"))
        .filter(|name| name != "proxy.mp4");
    // With it a joined case's recordings, and any other footage the cloud names, or did before an archive took it.
    let mut wanted: Vec<String> = app
        .script
        .sync
        .file_names(data, id)
        .into_iter()
        .chain(shared(&dir).into_keys())
        .chain(went.into_iter().flat_map(|away| away.files.into_keys()))
        .filter(|name| is_footage(name) && name != "proxy.mp4" && !made_from_preview(name))
        .chain(original.clone())
        .collect();
    wanted.sort();
    wanted.dedup();
    for name in wanted {
        if dir.join(&name).is_file() {
            continue;
        }
        if let Some(job) = job {
            job.check()?;
            job.stage("Looking for the recordings");
        }
        if !from_cloud(app, data, id, &dir, &name).await
            && !again_from_drive(app, data, id, &dir, &name, job).await
            && !again_from_link(app, data, id, &dir, &name, job).await
        {
            missing.push(name);
        }
    }
    // Nowhere else to be had: from the script's own link.
    if let Some(name) = original.filter(|name| missing.contains(name)) {
        if let Some(link) = youtube_link(&script) {
            let stop = job.map(jobs::Job::flag);
            match sources::fetch_video_once(app, &link, &dir.join(&name), stop).await {
                Ok(()) => missing.retain(|one| *one != name),
                Err(error) => diag::warn(
                    "script",
                    &format!(
                        "{}: {title} can't come back: {error}",
                        cloud::named(id, &title)
                    ),
                ),
            }
        }
    }
    Ok(missing)
}

/// The script's preview on this Mac: as it is here, else from the cloud, else made again from its recordings (one
/// that's gone playing black: `come_back`), for work that needs the file itself. `must`: work waits on it, so black
/// stands in at once for what's only held up; a page that only plays it waits for the tries instead. With the cloud's
/// copy only the preview comes: bringing the recordings first kept a 19-hour case waiting for 20 minutes before the
/// videos asked for were looked at (Dec 19).
pub async fn preview_here(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    job: Option<&jobs::Job>,
    must: bool,
) -> Result<PathBuf, String> {
    let dir = store::script_dir(data, id).map_err(|error| error.message)?;
    let proxy = store::proxy_path(&dir);
    if proxy.is_file() {
        return Ok(proxy);
    }
    // Who asks at the same time shares one download.
    let gate = || app.ideas.downloads.gate(&proxy).lock_owned();
    let fetch = async {
        let _one = gate().await;
        cloud::fetch_checked(app, data, id, "proxy.mp4").await
    };
    let (in_cloud, named, waiting) = {
        let (app, data, id, dir) = (
            Arc::clone(app),
            data.to_path_buf(),
            id.to_owned(),
            dir.clone(),
        );
        tokio::task::spawn_blocking(move || {
            (
                !archive::archived(&data, &id) && archive::preview_in_cloud(&app, &data, &id),
                app.script.sync.file_key(&data, &id, "proxy.mp4").is_some(),
                archive::archived(&data, &id) || archive::away(&dir).is_some(),
            )
        })
        .await
        .map_err(|error| error.to_string())?
    };
    if in_cloud {
        let fetched = match job {
            Some(job) => scripting::or_stopped(job, fetch).await?,
            None => fetch.await,
        };
        match fetched {
            Ok(path) => return Ok(path),
            Err(problem) if !problem.gone => return Err(problem.message),
            // The cloud names one it hasn't got: it's made again as an archived one is.
            Err(_) => archive::preview_lost(&dir)?,
        }
    } else if !waiting && !named {
        // One never in the cloud: made again only when every recording of it is to be had.
        let remake = async {
            let _one = gate().await;
            remake_preview(app, data, id).await
        };
        return match job {
            Some(job) => scripting::or_stopped(job, remake).await?,
            None => remake.await,
        }
        .map(|()| proxy.clone());
    }
    archive::wait_back(app, data, id, job, must).await?;
    if proxy.is_file() {
        return Ok(proxy.clone());
    }
    Err(archive::failure(data, id).unwrap_or_else(|| {
        format!(
            "The script's preview isn't on {} or in the cloud.",
            app.machine
        )
    }))
}

/// One of the recordings a preview is made of: where it is on the preview's clock, and where it comes back from, or why
/// it can't.
struct Plan {
    title: String,
    start_ms: f64,
    duration_ms: f64,
    found: Result<Stretch, String>,
}

/// What of a script's missing footage (`away`) can come back, back: its recordings, and its preview made of them, with
/// black where one is gone. Answers what's gone. Err, with nothing changed: nothing came, for trouble that may pass,
/// and `must` (asked once that's known) doesn't say to go on without waiting.
///
/// The preview made before stays in place meanwhile, and what it has already is taken from it: only what's black in it
/// is fetched. The script is worked on all the while, so it's read again as the preview is put together, under the
/// preview's own gate (links.rs `join_on` holds it as it adds a recording).
pub async fn come_back(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    job: &jobs::Job,
    away: &archive::Away,
    must: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<archive::Gone>, String> {
    let dir = store::script_dir(data, id).map_err(|error| error.message)?;
    let proxy = store::proxy_path(&dir);
    let _pins = crate::file_pins::pin([&dir]);
    let fresh = !proxy.is_file()
        && !{
            let (app, data, id) = (Arc::clone(app), data.to_path_buf(), id.to_owned());
            tokio::task::spawn_blocking(move || archive::preview_in_cloud(&app, &data, &id))
                .await
                .map_err(|error| error.to_string())?
        };
    if fresh {
        recordings(app, data, id, Some(job)).await?;
    }
    if !away.preview || (!fresh && away.gone.is_empty()) {
        return Ok(Vec::new());
    }
    let plans = planned(&dir, &away.links).await?;
    let script = read_script(&dir).await?;
    let work = dir.join(".back");
    let count = plans.len();
    let mut came: HashMap<String, PathBuf> = HashMap::new();
    let mut gone: Vec<archive::Gone> = Vec::new();
    for (step, plan) in plans.iter().enumerate() {
        let slot = archive::slot(plan.start_ms);
        if !fresh
            && !away
                .gone
                .iter()
                .any(|one| archive::slot(one.start_ms) == slot)
        {
            continue;
        }
        job.check()?;
        job.stage(&if count > 1 {
            format!("{} · {} of {count}", plan.title, step + 1)
        } else {
            plan.title.clone()
        });
        let linked = away.links.contains_key(&slot);
        let kept = (count == 1 && !linked)
            .then(|| own_recording(&dir, id, &script))
            .flatten();
        let made = one_back(
            app, data, id, &dir, &work, step, plan, kept, linked, count, job,
        )
        .await;
        job.check()?;
        match made {
            Ok(piece) => {
                came.insert(slot, piece);
            }
            Err(why) => gone.push(archive::Gone {
                title: plan.title.clone(),
                start_ms: plan.start_ms,
                duration_ms: plan.duration_ms,
                why,
            }),
        }
    }
    if came.is_empty() {
        if !fresh {
            return Ok(gone);
        }
        if let Some(first) = gone.first() {
            if gone.iter().all(|one| passing(&one.why)) && !must() {
                return Err(first.why.clone());
            }
        }
    }
    let _gate = app.ideas.downloads.gate(&proxy).lock_owned().await;
    job.check()?;
    job.stage("Making the preview");
    // Made meanwhile by a page that only looked (playback/cut.rs): whole, so nothing is gone.
    if fresh && proxy.is_file() {
        let _ = tokio::fs::remove_dir_all(&work).await;
        return Ok(Vec::new());
    }
    if !fresh {
        cloud::fetch_file(app, data, id, "proxy.mp4").await?;
    }
    assemble(id, &dir, &work, fresh, &came, &gone, job).await?;
    cloud::forget_purged(data, id, "proxy.mp4");
    let given: Vec<(String, String)> = away
        .links
        .iter()
        .filter(|(slot, _)| came.contains_key(*slot))
        .map(|(slot, url)| (slot.clone(), url.clone()))
        .collect();
    if !given.is_empty() {
        let (app, dir) = (Arc::clone(app), dir.clone());
        tokio::task::spawn_blocking(move || {
            app.script
                .update(&dir, |script| take_links(script, &given), true)
                .map(|_| ())
                .map_err(|error| error.message)
        })
        .await
        .map_err(|error| error.to_string())??;
    }
    // A Drive download left partway carries on from what it has next time.
    if !gone.iter().any(|one| passing(&one.why)) {
        let _ = tokio::fs::remove_dir_all(&work).await;
    }
    diag::info(
        "script",
        &format!(
            "{}: the preview made again, {} of its {count} recording{} fetched and {} black",
            cloud::named(id, store::text(&script, "title")),
            came.len(),
            if count == 1 { "" } else { "s" },
            gone.len()
        ),
    );
    Ok(gone)
}

async fn read_script(dir: &Path) -> Result<Value, String> {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || store::read(&dir))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.message)
}

/// The preview's recordings in order, `links` in place of where they came from.
async fn planned(
    dir: &Path,
    links: &std::collections::BTreeMap<String, String>,
) -> Result<Vec<Plan>, String> {
    let (dir, links) = (dir.to_path_buf(), links.clone());
    tokio::task::spawn_blocking(move || {
        let mut script = store::read(&dir).map_err(|error| error.message)?;
        take_links(&mut script, &links.into_iter().collect::<Vec<_>>());
        Ok(plans_of(&script, &dir))
    })
    .await
    .map_err(|error| error.to_string())?
}

/// The recording of a script made of one, on this Mac: a file its person imported, or the import's own copy.
fn own_recording(dir: &Path, id: &str, script: &Value) -> Option<PathBuf> {
    let written = store::text(script, "originalPath");
    [
        in_folder(dir, id, written).map(|name| dir.join(name)),
        Some(PathBuf::from(written)).filter(|path| path.is_absolute()),
    ]
    .into_iter()
    .flatten()
    .find(|path| *path != store::proxy_path(dir) && path.is_file())
}

/// One recording fetched and made what the preview takes of it: the whole preview when it's the only one, else its
/// piece. Refused when it isn't as long as the words were heard on.
#[allow(clippy::too_many_arguments)]
async fn one_back(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    dir: &Path,
    work: &Path,
    step: usize,
    plan: &Plan,
    kept: Option<PathBuf>,
    linked: bool,
    count: usize,
    job: &jobs::Job,
) -> Result<PathBuf, String> {
    let file = match kept {
        Some(file) => file,
        None => {
            let stretch = plan.found.as_ref().map_err(Clone::clone)?;
            // Another link's download never carries on from (or stands in for) the one before it.
            let again = if linked {
                work.join("given")
            } else {
                work.to_path_buf()
            };
            if linked {
                let _ = tokio::fs::remove_dir_all(&again).await;
            }
            fetch_stretch(app, data, id, dir, &again, step, stretch, Some(job)).await?
        }
    };
    let piece = work.join("pieces").join(format!("{step:02}.mp4"));
    let made = async {
        let streams = media::streams(&file).await?;
        job.check()?;
        if count == 1 {
            if let Some(parent) = piece.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|error| error.to_string())?;
            }
            media::encode_proxy(&file, &piece, plan.duration_ms, Some(job.flag())).await?;
        } else {
            media::encode_piece(&file, &piece, &streams, Some(job.flag())).await?;
        }
        let length = media::streams(&piece).await?.duration_ms;
        if plan.duration_ms > 0.0 && differs(length, plan.duration_ms) {
            return Err(not_the_same(&plan.title, length, plan.duration_ms));
        }
        Ok(piece)
    }
    .await;
    if file.starts_with(work) {
        let _ = tokio::fs::remove_file(&file).await;
    }
    made
}

/// The preview put together and in place: what `came`, black for what's `gone`, and the rest as the one in place has it.
#[allow(clippy::too_many_arguments)]
async fn assemble(
    id: &str,
    dir: &Path,
    work: &Path,
    fresh: bool,
    came: &HashMap<String, PathBuf>,
    gone: &[archive::Gone],
    job: &jobs::Job,
) -> Result<(), String> {
    let proxy = store::proxy_path(dir);
    // As the script is now: a recording added meanwhile is in the preview in place.
    let plans = planned(dir, &std::collections::BTreeMap::new()).await?;
    let stop = || Some(job.flag());
    let mut pieces = Vec::new();
    let mut total = 0.0;
    for (step, plan) in plans.iter().enumerate() {
        job.check()?;
        let slot = archive::slot(plan.start_ms);
        total += plan.duration_ms;
        if let Some(piece) = came.get(&slot) {
            pieces.push(piece.clone());
            continue;
        }
        let piece = work.join("pieces").join(format!("rest-{step:02}.mp4"));
        if fresh || gone.iter().any(|one| archive::slot(one.start_ms) == slot) {
            media::black_piece(&piece, plan.duration_ms, stop()).await?;
        } else {
            media::cut_piece(&proxy, &piece, plan.start_ms, plan.duration_ms, stop()).await?;
        }
        pieces.push(piece);
    }
    let partial = making_beside(&proxy);
    let made = async {
        match pieces.as_slice() {
            [] => return Err("The script has no recording.".to_owned()),
            [one] => tokio::fs::rename(one, &partial)
                .await
                .map_err(|error| error.to_string())?,
            _ => media::join_pieces(&pieces, &partial, total, stop()).await?,
        }
        let length = media::streams(&partial).await?.duration_ms;
        if differs(length, total) {
            return Err(format!(
                "the preview came out {:.1} s long, not {:.1} s",
                length / 1000.0,
                total / 1000.0
            ));
        }
        tokio::fs::rename(&partial, &proxy)
            .await
            .map_err(|error| error.to_string())
    }
    .await;
    let _ = tokio::fs::remove_file(&partial).await;
    made.map_err(|why| {
        diag::warn(
            "script",
            &format!("{}: its preview wasn't made: {why}", cloud::named(id, "")),
        );
        why
    })
}

/// Links given for a script's recordings (each by where it starts) written where its own were, so whatever reads them
/// next (an edit, the Google Doc, another fetch) goes to the video that's there.
fn take_links(script: &mut Value, given: &[(String, String)]) {
    if given.is_empty() {
        return;
    }
    let whole = store::parts(script).is_empty();
    if whole && store::text(script, "sourceKind") == "youtube" {
        if let Some((_, url)) = given.iter().find(|(slot, _)| slot == "0") {
            store::object(script).insert("sourceUrl".to_owned(), serde_json::json!(url));
        }
        return;
    }
    let title = store::text(script, "title").to_owned();
    let duration = script
        .get("durationMs")
        .cloned()
        .unwrap_or_else(|| serde_json::json!(0));
    // `sourceUrl` is the case's folder or its list of videos, which stays: the one recording is a part of its own.
    let mut parts = if whole {
        vec![
            serde_json::json!({"title": title, "startMs": 0, "durationMs": duration, "audio": false}),
        ]
    } else {
        store::parts(script).to_vec()
    };
    let mut took = false;
    for part in &mut parts {
        let start = part.get("startMs").and_then(Value::as_f64).unwrap_or(0.0);
        let Some((_, url)) = given.iter().find(|(slot, _)| *slot == archive::slot(start)) else {
            continue;
        };
        let fields = store::object(part);
        fields.insert("url".to_owned(), serde_json::json!(url));
        // Edit's original of the file before it.
        fields.remove("mediaSource");
        fields.remove("originalKey");
        took = true;
    }
    if took {
        store::object(script).insert("parts".to_owned(), Value::Array(parts));
    }
}

/// A path a script's body names (its `originalPath`, as the Mac that imported it wrote it), as a path inside this
/// Mac's folder for the script; `None` when it isn't inside one.
fn in_folder(dir: &Path, id: &str, written: &str) -> Option<String> {
    if written.is_empty() {
        return None;
    }
    let relative = match Path::new(written).strip_prefix(dir) {
        Ok(rest) => rest.to_string_lossy().replace('\\', "/"),
        Err(_) => {
            let normal = written.replace('\\', "/");
            let marker = format!("/scripts/{id}/");
            let at = normal.find(&marker)?;
            normal.get(at + marker.len()..)?.to_owned()
        }
    };
    (!relative.is_empty()
        && relative
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != ".."))
    .then_some(relative)
}

/// Whether a preview made again is another length than the one the words were heard on: by more than refetch.rs
/// takes as the same (a quarter second, or half a percent of a long one).
fn differs(got_ms: f64, want_ms: f64) -> bool {
    (got_ms - want_ms).abs()
        > (crate::refetch::LENGTH_SLACK * 1000.0).max(want_ms * crate::refetch::LENGTH_SHARE)
}

/// What a restore that failed says when trying again by itself won't change it: what came back isn't the video, or
/// Edit has no way to fetch it again (`settled`). A download that failed partway isn't one of these.
const SETTLED: [&str; 7] = [
    "isn't the video the words were heard on",
    "which Edit can't fetch again",
    "has no link to fetch it again from",
    "has no length to check it by",
    "can't be told from another",
    "it was when the script was made",
    "isn't the one the script was made from",
];

/// Whether a restore's failure is one a retry by itself won't change (archive.rs doesn't try it again unasked).
pub fn settled(why: &str) -> bool {
    SETTLED.iter().any(|said| why.contains(said))
}

/// Whether it's trouble that may pass soon (the line, a busy site or encoder, a full disk), so what it stopped is on
/// its way rather than gone.
pub fn passing(why: &str) -> bool {
    use crate::failure::{kind_of, Failure, Kind};
    !settled(why)
        && matches!(
            kind_of(&Failure::new(why)),
            Kind::Passing | Kind::Quota | Kind::Limit | Kind::Encoder | Kind::Room
        )
}

/// Whether the person may have put it right (shared the file since), so trying it again now is worth offering.
pub fn persons(why: &str) -> bool {
    use crate::failure::{kind_of, Failure, Kind};
    !settled(why) && matches!(kind_of(&Failure::new(why)), Kind::Person | Kind::Signin)
}

fn not_the_same(title: &str, got_ms: f64, want_ms: f64) -> String {
    format!(
        "{title} came back {:.1} s long, not {:.1} s: it isn't the video the words were heard on",
        got_ms / 1000.0,
        want_ms / 1000.0
    )
}

/// Where a stretch of a preview made of the recordings themselves comes back from (`stretches`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// A Drive case's recording (`drive/NN.ext`): from the cloud, else Drive, by what its import kept (`from_drive`).
    Case(String),
    /// A Drive file (a compilation's video, a reused case), and the copy its import kept here.
    Drive { id: String, here: Option<String> },
    /// A Drive folder (a compilation's case): its first video, as the import took it.
    Folder { id: String, here: Option<String> },
    /// A YouTube video: the copy kept here, else Edit's originals, else YouTube.
    YouTube(String),
}

/// One stretch of the preview: a recording, and where on the preview's clock the words were heard on it.
#[derive(Clone, Debug, PartialEq)]
pub struct Stretch {
    pub title: String,
    pub url: String,
    pub origin: Origin,
    pub start_ms: f64,
    pub duration_ms: f64,
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// A kept list's skips (`skipped`: manifest ids, or a compilation's places).
fn skips(kept: Option<&Value>) -> HashSet<String> {
    kept.and_then(|kept| kept.get("skipped"))
        .and_then(Value::as_array)
        .map(|all| {
            all.iter()
                .filter_map(|one| one.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// What isn't in a joined preview: the person's skips, and the items that failed (the kept list's `missing`, and the
/// script's own: `{id}`, a compilation's place or a Drive recording's id).
fn left_out(kept: Option<&Value>, script: &Value) -> HashSet<String> {
    let mut out = skips(kept);
    out.extend(
        listed(kept, "missing")
            .iter()
            .filter_map(|one| one.as_str().map(str::to_owned)),
    );
    out.extend(
        script
            .get("missing")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|one| match one {
                Value::String(id) => id.clone(),
                _ => store::text(one, "id").to_owned(),
            })
            .filter(|id| !id.is_empty()),
    );
    out
}

fn listed<'a>(kept: Option<&'a Value>, field: &str) -> &'a [Value] {
    kept.and_then(|kept| kept.get(field))
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// What a preview made of the recordings themselves (several joined, or a YouTube video read from Edit's originals)
/// is made of, to make it again: the script's parts in order, or its one video, each with where it comes back from
/// (the case's `drive/manifest.json`, the compilation's `compilation/videos.json`). Err: one Edit can't fetch again,
/// or can't check once it has.
pub fn stretches(script: &Value, dir: &Path) -> Result<Vec<Stretch>, String> {
    plans_of(script, dir)
        .into_iter()
        .map(|plan| plan.found)
        .collect()
}

/// `stretches`, each told on its own, whether or not it can be fetched again.
fn plans_of(script: &Value, dir: &Path) -> Vec<Plan> {
    let kind = store::text(script, "sourceKind");
    let manifest = read_json(&dir.join("drive").join("manifest.json"));
    let videos = read_json(&dir.join("compilation").join("videos.json"));
    // The script's own recording, when a part names none (the first, before reused cases were added): its one video.
    let own = || -> Option<String> {
        match kind {
            "youtube" => Some(store::text(script, "sourceUrl").to_owned()),
            "compilation" => {
                let out = left_out(videos.as_ref(), script);
                let left: Vec<&Value> = listed(videos.as_ref(), "videos")
                    .iter()
                    .enumerate()
                    .filter(|(at, _)| !out.contains(&at.to_string()))
                    .map(|(_, one)| one)
                    .collect();
                match left.as_slice() {
                    [one] => Some(store::text(one, "url").to_owned()),
                    _ => None,
                }
            }
            "drive" => {
                let out = left_out(manifest.as_ref(), script);
                let chosen: Option<HashSet<String>> = manifest
                    .as_ref()
                    .and_then(|kept| kept.get("chosen"))
                    .and_then(Value::as_array)
                    .map(|all| {
                        all.iter()
                            .filter_map(|one| one.as_str().map(str::to_owned))
                            .collect()
                    });
                let left: Vec<&Value> = listed(manifest.as_ref(), "recordings")
                    .iter()
                    .filter(|one| {
                        let id = store::text(one, "id");
                        !out.contains(id)
                            && chosen.as_ref().is_none_or(|chosen| chosen.contains(id))
                    })
                    .collect();
                match left.as_slice() {
                    [one] => Some(format!(
                        "https://drive.google.com/file/d/{}/view",
                        store::text(one, "id")
                    )),
                    _ => None,
                }
            }
            _ => None,
        }
    };
    let title = store::text(script, "title");
    let parts = store::parts(script);
    let found: Vec<(String, Option<String>, f64, f64)> = if parts.is_empty() {
        let duration = script
            .get("durationMs")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        vec![(title.to_owned(), own(), 0.0, duration)]
    } else {
        parts
            .iter()
            .enumerate()
            .map(|(at, part)| {
                let named = match store::text(part, "title") {
                    "" => title.to_owned(),
                    named => named.to_owned(),
                };
                let url = match store::text(part, "url") {
                    "" if at == 0 => own(),
                    "" => None,
                    url => Some(url.to_owned()),
                };
                let number = |field: &str| part.get(field).and_then(Value::as_f64).unwrap_or(0.0);
                (named, url, number("startMs"), number("durationMs"))
            })
            .collect()
    };
    found
        .into_iter()
        .map(|(title, url, start_ms, duration_ms)| {
            let found = || {
                let url = url
                    .filter(|url| !url.trim().is_empty())
                    .ok_or_else(|| format!("{title} has no link to fetch it again from"))?;
                if duration_ms <= 0.0 {
                    return Err(format!("{title} has no length to check it by"));
                }
                let origin = origin_of(kind, url.trim(), manifest.as_ref(), videos.as_ref())
                    .ok_or_else(|| {
                        format!("{title} came from {url}, which Edit can't fetch again")
                    })?;
                Ok(Stretch {
                    title: title.clone(),
                    url,
                    origin,
                    start_ms,
                    duration_ms,
                })
            };
            let found = found();
            Plan {
                title,
                start_ms,
                duration_ms,
                found,
            }
        })
        .collect()
}

/// Where a recording comes back from by its link.
fn origin_of(
    kind: &str,
    url: &str,
    manifest: Option<&Value>,
    videos: Option<&Value>,
) -> Option<Origin> {
    if let Some(video) = sources::video_id(url) {
        return Some(Origin::YouTube(video));
    }
    let (folder, file) = super::trello::drive_link(url)
        .or_else(|| crate::drive_import::file_id(url).map(|id| (false, id)))?;
    // The copy a compilation's import kept of it (`compilation/NN.mp4`, NN its place in the list).
    let here = listed(videos, "videos")
        .iter()
        .position(|one| store::text(one, "url").trim() == url)
        .map(|at| format!("compilation/{at:02}.mp4"));
    if folder {
        return Some(Origin::Folder { id: file, here });
    }
    if kind == "drive" {
        if let Some((at, one)) = listed(manifest, "recordings")
            .iter()
            .enumerate()
            .find(|(_, one)| store::text(one, "id") == file)
        {
            return Some(Origin::Case(format!(
                "drive/{at:02}.{}",
                super::imports::extension(store::text(one, "name"))
            )));
        }
    }
    Some(Origin::Drive { id: file, here })
}

/// The copy of a stretch's recording the import kept in the script's folder, and the keys Edit's originals hold it at.
fn kept_copy(dir: &Path, origin: &Origin) -> (Option<PathBuf>, Vec<String>) {
    let usable = |path: &PathBuf| {
        path.is_file()
            && path
                .canonicalize()
                .ok()
                .zip(dir.canonicalize().ok())
                .is_some_and(|(p, d)| p.starts_with(d))
            && is_footage(&path.to_string_lossy())
            && !store::in_the_making(&path.file_name().unwrap_or_default().to_string_lossy())
    };
    match origin {
        Origin::Case(name) => (Some(dir.join(name)).filter(usable), Vec::new()),
        Origin::Drive { here, id } => {
            let source = format!("drive:{id}");
            let keys = read_json(&dir.join("edit-shared.json"))
                .and_then(|value| value.as_array().cloned())
                .unwrap_or_default()
                .iter()
                .filter(|one| {
                    store::text(one, "source") == source && !store::truthy(one.get("pending"))
                })
                .map(|one| store::text(one, "key").to_owned())
                .filter(|key| !key.is_empty())
                .collect();
            (
                here.as_ref().map(|name| dir.join(name)).filter(usable),
                keys,
            )
        }
        Origin::Folder { here, .. } => (
            here.as_ref().map(|name| dir.join(name)).filter(usable),
            Vec::new(),
        ),
        Origin::YouTube(video) => {
            let source = format!("youtube:{video}");
            let entries: Vec<Value> = read_json(&dir.join("edit-shared.json"))
                .and_then(|value| value.as_array().cloned())
                .unwrap_or_default()
                .into_iter()
                .filter(|one| store::text(one, "source") == source)
                .collect();
            let copies = dir.join(".originals").join(format!("youtube-{video}"));
            let here = entries
                .iter()
                .filter_map(|one| one.get("file").and_then(Value::as_str))
                .map(|file| dir.join(file))
                .chain(
                    std::fs::read_dir(&copies)
                        .into_iter()
                        .flatten()
                        .flatten()
                        .map(|entry| entry.path()),
                )
                .find(usable);
            let keys = entries
                .iter()
                .map(|one| store::text(one, "key").to_owned())
                .filter(|key| !key.is_empty())
                .collect();
            (here, keys)
        }
    }
}

/// A stretch's recording on this Mac: the copy its import kept, else Edit's originals (a YouTube video, a Drive
/// case's recording), else where it came from. Downloads land in `again` (a dot folder: no sync or room round reads it).
#[allow(clippy::too_many_arguments)]
async fn fetch_stretch(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    dir: &Path,
    again: &Path,
    step: usize,
    stretch: &Stretch,
    job: Option<&jobs::Job>,
) -> Result<PathBuf, String> {
    let stop = job.map(jobs::Job::flag);
    let title = &stretch.title;
    let (here, keys) = {
        let (dir, origin) = (dir.to_path_buf(), stretch.origin.clone());
        tokio::task::spawn_blocking(move || kept_copy(&dir, &origin))
            .await
            .map_err(|error| error.to_string())?
    };
    if let Some(path) = here {
        return Ok(path);
    }
    match &stretch.origin {
        Origin::Case(name) => {
            if from_cloud(app, data, id, dir, name).await {
                return Ok(dir.join(name));
            }
            match from_drive(app, data, id, dir, name, stop).await {
                Some(Ok(())) => Ok(dir.join(name)),
                Some(Err(why)) => Err(format!("{title} didn't come back from Drive: {why}")),
                None => Err(format!(
                    "{title} can't come back: its Drive file isn't known"
                )),
            }
        }
        Origin::Drive { id: file, .. } | Origin::Folder { id: file, .. } => {
            let dest = again.join(format!("{step:02}.mp4"));
            for key in &keys {
                if app.cloud.download(key, &dest, None).await.is_ok() {
                    return Ok(dest);
                }
            }
            let file = if matches!(stretch.origin, Origin::Folder { .. }) {
                crate::drive_import::recordings_in(app, file)
                    .await
                    .map_err(|why| format!("{title} didn't come back from Drive: {why}"))?
                    .first()
                    .map(|one| one.id.clone())
                    .ok_or_else(|| format!("{title}'s Drive folder has no video now"))?
            } else {
                file.clone()
            };
            crate::drive_import::download(
                app,
                again,
                &file,
                &format!("{step:02}.mp4"),
                "",
                stop.as_deref(),
            )
            .await
            .map_err(|why| format!("{title} didn't come back from Drive: {why}"))
        }
        Origin::YouTube(_) => {
            let dest = again.join(format!("{step:02}.mp4"));
            for key in &keys {
                if app.cloud.download(key, &dest, None).await.is_ok() {
                    return Ok(dest);
                }
            }
            sources::fetch_video_once(app, &stretch.url, &dest, stop)
                .await
                .map_err(|why| format!("{title} didn't come back from YouTube: {why}"))?;
            Ok(dest)
        }
    }
}

/// The preview made again from the recordings, as the import made it: one encoded whole, several each made its piece
/// and joined. Each must come back as long as the part the words were heard on, and end where it did (`differs`): a
/// file at the same link that isn't the same video is refused, and nothing is put in place.
async fn rebuild(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    dir: &Path,
    script: &Value,
    job: Option<&jobs::Job>,
) -> Result<(), String> {
    let found = {
        let (dir, script) = (dir.to_path_buf(), script.clone());
        tokio::task::spawn_blocking(move || stretches(&script, &dir))
            .await
            .map_err(|error| error.to_string())??
    };
    let again = dir.join(".again");
    let proxy = store::proxy_path(dir);
    let partial = making_beside(&proxy);
    let count = found.len();
    let stop = || job.map(jobs::Job::flag);
    let made = async {
        let mut pieces = Vec::new();
        let mut at = 0.0;
        for (step, stretch) in found.iter().enumerate() {
            if let Some(job) = job {
                job.check()?;
                job.stage(&if count > 1 {
                    format!("Bringing back {} · {} of {count}", stretch.title, step + 1)
                } else {
                    format!("Bringing back {}", stretch.title)
                });
            }
            let file = fetch_stretch(app, data, id, dir, &again, step, stretch, job).await?;
            let streams = media::streams(&file).await?;
            if let Some(job) = job {
                job.check()?;
                job.stage("Rebuilding the preview");
            }
            let length = if count == 1 {
                media::encode_proxy(&file, &partial, stretch.duration_ms, stop()).await?;
                media::streams(&partial).await?.duration_ms
            } else {
                let piece = again.join("pieces").join(format!("{step:02}.mp4"));
                if let Some(parent) = piece.parent() {
                    tokio::fs::create_dir_all(parent)
                        .await
                        .map_err(|error| error.to_string())?;
                }
                media::encode_piece(&file, &piece, &streams, stop()).await?;
                let length = media::streams(&piece).await?.duration_ms;
                pieces.push(piece);
                length
            };
            at += length;
            if differs(length, stretch.duration_ms)
                || differs(at, stretch.start_ms + stretch.duration_ms)
            {
                return Err(not_the_same(&stretch.title, length, stretch.duration_ms));
            }
        }
        if count > 1 {
            if let Some(job) = job {
                job.check()?;
            }
            media::join_pieces(&pieces, &partial, at, stop()).await?;
        }
        tokio::fs::rename(&partial, &proxy)
            .await
            .map_err(|error| error.to_string())
    }
    .await;
    let _ = tokio::fs::remove_file(&partial).await;
    // Kept when it failed, so a Drive download carries on from what it has next time.
    if made.is_ok() {
        let _ = tokio::fs::remove_dir_all(&again).await;
    }
    made?;
    diag::info(
        "script",
        &format!(
            "{}: the preview made again from {count} recording{}",
            cloud::named(id, store::text(script, "title")),
            if count == 1 { "" } else { "s" }
        ),
    );
    Ok(())
}

/// `from_drive`, said when it fails: whether `name` came back.
async fn again_from_drive(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    dir: &Path,
    name: &str,
    job: Option<&jobs::Job>,
) -> bool {
    match from_drive(app, data, id, dir, name, job.map(jobs::Job::flag)).await {
        Some(Ok(())) => true,
        Some(Err(error)) => {
            diag::warn(
                "script",
                &format!(
                    "{}: {name} didn't come back from Drive: {error}",
                    cloud::named(id, "")
                ),
            );
            false
        }
        None => false,
    }
}

/// A compilation's video as its import kept it (`compilation/NN.mp4`), fetched again from its link
/// (`compilation/videos.json`'s NN): the copy Edit's originals keep, else YouTube or Drive. `None`: `name` isn't one, or
/// its link isn't one Edit fetches. Its length is checked where the preview is made from it.
async fn from_link(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    dir: &Path,
    name: &str,
    job: Option<&jobs::Job>,
) -> Option<Result<(), String>> {
    let (number, _) = name.strip_prefix("compilation/")?.split_once('.')?;
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let at: usize = number.parse().ok()?;
    let videos = {
        let path = dir.join("compilation").join("videos.json");
        tokio::task::spawn_blocking(move || read_json(&path))
            .await
            .ok()??
    };
    let url = listed(Some(&videos), "videos")
        .get(at)
        .map(|one| store::text(one, "url").trim().to_owned())
        .filter(|url| !url.is_empty())?;
    let origin = match origin_of("compilation", &url, None, Some(&videos))? {
        // The copy it names is this very file, which isn't here.
        Origin::Drive { id, .. } => Origin::Drive { id, here: None },
        Origin::Folder { id, .. } => Origin::Folder { id, here: None },
        other => other,
    };
    let stretch = Stretch {
        title: name.to_owned(),
        url,
        origin,
        start_ms: 0.0,
        duration_ms: 0.0,
    };
    let again = dir.join(".again");
    let place = dir.join(name);
    let fetched = async {
        let got = fetch_stretch(app, data, id, dir, &again, at, &stretch, job).await?;
        if got != place {
            if let Some(parent) = place.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|error| error.to_string())?;
            }
            tokio::fs::rename(&got, &place)
                .await
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }
    .await;
    // Left only when it holds a Drive download to carry on from.
    let _ = tokio::fs::remove_dir(&again).await;
    Some(fetched)
}

/// `from_link`, said when it fails: whether `name` came back.
async fn again_from_link(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    dir: &Path,
    name: &str,
    job: Option<&jobs::Job>,
) -> bool {
    match from_link(app, data, id, dir, name, job).await {
        Some(Ok(())) => true,
        Some(Err(error)) => {
            diag::warn(
                "script",
                &format!(
                    "{}: {name} didn't come back from its link: {error}",
                    cloud::named(id, "")
                ),
            );
            false
        }
        None => false,
    }
}

/// The YouTube link a script's recording came from.
fn youtube_link(script: &Value) -> Option<String> {
    let url = store::text(script, "sourceUrl");
    (store::text(script, "sourceKind") == "youtube" && sources::video_id(url).is_some())
        .then(|| url.to_owned())
}

/// How many bytes of footage must go for the disk holding Edit's cache to keep what Edit keeps free on it; 0 or less
/// when it does.
pub fn over_budget(app: &App, free_bytes: u64) -> i64 {
    let keep = app
        .cloud_media
        .keep_free
        .load(std::sync::atomic::Ordering::Relaxed);
    i64::try_from(keep).unwrap_or(i64::MAX) - i64::try_from(free_bytes).unwrap_or(i64::MAX)
}

/// One round over every script: while `over` bytes must still go, the idle footage of the scripts left alone
/// longest; the bytes freed and the folders with no script.
pub fn round(
    app: &App,
    data: &Path,
    said: &mut HashMap<String, String>,
    over: i64,
) -> (u64, Vec<String>) {
    let mut strays = Vec::new();
    let mut scripts = Vec::new();
    for id in store::ids(data) {
        let has = store::script_dir(data, &id).is_ok_and(|dir| dir.join("script.json").is_file());
        if has {
            scripts.push(id);
        } else {
            strays.push(id);
        }
    }
    if over <= 0 {
        return (0, strays);
    }
    let mut order: Vec<(f64, String)> = scripts
        .into_iter()
        .map(|id| {
            let at = store::script_dir(data, &id)
                .ok()
                .and_then(|dir| {
                    app.script
                        .lists
                        .row_of(&dir)
                        .or_else(|| store::read(&dir).ok())
                })
                .and_then(|row| row.get("updatedAt").and_then(Value::as_f64))
                .unwrap_or(0.0);
            (at, id)
        })
        .collect();
    order.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut freed = 0_u64;
    let now = now_ms();
    for (_, id) in order {
        if i64::try_from(freed).unwrap_or(i64::MAX) >= over {
            break;
        }
        match free(app, data, &id, now, IDLE_MS) {
            Ok(bytes) => {
                said.remove(&id);
                freed += bytes;
            }
            Err(message) => {
                if said.get(&id) != Some(&message) {
                    diag::warn(
                        "script",
                        &format!(
                            "{}: its footage stays here: {message}",
                            cloud::named(&id, "")
                        ),
                    );
                    said.insert(id, message);
                }
            }
        }
    }
    (freed, strays)
}

/// The latest change anywhere in a folder (ms).
fn newest(dir: &Path) -> u64 {
    let mut latest = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(at) = stack.pop() {
        latest = latest.max(cloud::mtime(&at));
        let Ok(entries) = std::fs::read_dir(&at) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                stack.push(entry.path());
            } else {
                latest = latest.max(
                    std::fs::symlink_metadata(entry.path())
                        .ok()
                        .and_then(|meta| meta.modified().ok())
                        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
                        .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(0)),
                );
            }
        }
    }
    latest
}

/// The script folders Edit's projects play media from, or `None` when a project won't read.
fn used_by_projects(data: &Path, projects: &Path) -> Option<HashSet<String>> {
    let root = format!("{}/", store::scripts_root(data).display());
    let mut used = HashSet::new();
    let Ok(entries) = std::fs::read_dir(projects) else {
        return (!projects.exists()).then_some(used);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|one| one.to_str()) != Some("json") {
            continue;
        }
        let project: Value = serde_json::from_str(&std::fs::read_to_string(&path).ok()?).ok()?;
        for item in project
            .get("media")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
        {
            if let Some(rest) = item
                .get("path")
                .and_then(Value::as_str)
                .and_then(|path| path.strip_prefix(&root))
            {
                if let Some(id) = rest.split('/').next() {
                    used.insert(id.to_owned());
                }
            }
        }
    }
    Some(used)
}

/// Of `strays`, the folders nothing needs, removed: their ids.
pub fn clear_strays(
    app: &App,
    data: &Path,
    projects: &Path,
    strays: &[String],
    now: u64,
) -> Vec<String> {
    let mut cleared = Vec::new();
    if strays.is_empty() {
        return cleared;
    }
    let (Some(live), Some(used)) = (
        app.script.sync.live_in_cloud(),
        used_by_projects(data, projects),
    ) else {
        return cleared;
    };
    for id in strays {
        let Ok(dir) = store::script_dir(data, id) else {
            continue;
        };
        if live.contains(id)
            || used.contains(id)
            || app.script.working(id)
            || dir.join("script.json").is_file()
            || now.saturating_sub(newest(&dir)) < STRAY_QUIET_MS
        {
            continue;
        }
        let _ = std::fs::remove_dir_all(&dir);
        cleared.push(id.clone());
    }
    cleared
}

/// Up to ten folders' short ids, for the log.
fn short_ids(ids: &[String]) -> String {
    let mut out = ids
        .iter()
        .take(10)
        .map(|id| id.chars().take(8).collect::<String>())
        .collect::<Vec<_>>()
        .join(", ");
    if ids.len() > 10 {
        out.push_str(&format!(", and {} more", ids.len() - 10));
    }
    out
}

/// Notes every script's Drive recordings the cloud has by now (`streamed::note_drive`): how many.
pub async fn note_drive(app: &Arc<App>, data: &Path, asked: &mut HashMap<PathBuf, u64>) -> usize {
    let listed = {
        let data = data.to_path_buf();
        tokio::task::spawn_blocking(move || store::ids(&data)).await
    };
    let mut noted = 0;
    for id in listed.unwrap_or_default() {
        noted += super::streamed::note_drive(app, data, &id, asked).await;
    }
    noted
}

/// Leaves the idle scripts' footage to the cloud as room runs short, a couple of minutes after Edit starts and then
/// every ten, for as long as Edit runs.
pub fn start(app: &Arc<App>) {
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        let mut said: HashMap<String, String> = HashMap::new();
        let mut told = 0;
        let mut asked: HashMap<PathBuf, u64> = HashMap::new();
        tokio::time::sleep(FIRST).await;
        loop {
            let Some(app) = weak.upgrade() else {
                return;
            };
            let data = store::data_dir(app.store.home());
            let projects = app.store.home().join("projects");
            let cache = app.store.cache_dir();
            note_drive(&app, &data, &mut asked).await;
            let work = {
                let app = Arc::clone(&app);
                let mut kept = std::mem::take(&mut said);
                tokio::task::spawn_blocking(move || {
                    let over = over_budget(&app, crate::cache_cleanup::free_bytes(&cache));
                    let (freed, strays) = round(&app, &data, &mut kept, over);
                    let cleared = clear_strays(&app, &data, &projects, &strays, now_ms());
                    (freed, strays, cleared, kept)
                })
            };
            let Ok((freed, strays, cleared, kept)) = work.await else {
                return;
            };
            said = kept;
            if freed > 0 {
                diag::info(
                    "script",
                    &format!(
                        "{:.2} GB of scripts' footage left to the cloud",
                        freed as f64 / 1e9
                    ),
                );
            }
            if !cleared.is_empty() {
                diag::info("script", &format!("cleared {} folder{} among the scripts with no script.json, which nothing needed ({})", cleared.len(), if cleared.len() == 1 { "" } else { "s" }, short_ids(&cleared)));
            }
            let kept: Vec<String> = strays
                .into_iter()
                .filter(|id| !cleared.contains(id))
                .collect();
            if kept.len() > told {
                diag::warn("script", &format!("{} folder{} among the scripts {} no script.json, kept as something may still need them ({})", kept.len(), if kept.len() == 1 { "" } else { "s" }, if kept.len() == 1 { "has" } else { "have" }, short_ids(&kept)));
            }
            told = kept.len();
            drop(app);
            tokio::time::sleep(EVERY).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "edit-stretches-{name}-{}",
            crate::transcribe::uuid()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(dir: &Path, name: &str, value: &Value) {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value.to_string()).unwrap();
    }

    #[test]
    fn a_path_the_importing_mac_wrote_is_read_inside_this_macs_folder() {
        let dir = Path::new("/Users/me/.edit/script/scripts/abc123");
        assert_eq!(
            in_folder(
                dir,
                "abc123",
                "/Users/me/.edit/script/scripts/abc123/proxy.mp4"
            )
            .as_deref(),
            Some("proxy.mp4")
        );
        assert_eq!(
            in_folder(
                dir,
                "abc123",
                // A Mac on a build before script mode's folder was renamed.
                "/Users/someone/.edit/writer/scripts/abc123/drive/00.mov"
            )
            .as_deref(),
            Some("drive/00.mov")
        );
        assert_eq!(
            in_folder(dir, "abc123", "/Users/someone/Desktop/talk.mov"),
            None
        );
        assert_eq!(
            in_folder(dir, "abc123", "/x/scripts/abc123/../other/proxy.mp4"),
            None
        );
        assert_eq!(in_folder(dir, "abc123", ""), None);
    }

    #[test]
    fn a_failure_a_retry_cant_change_is_settled() {
        assert!(settled(&not_the_same("Two", 5_000.0, 3_000.0)));
        assert!(settled(
            "Two came from https://vimeo.com/1, which Edit can't fetch again"
        ));
        assert!(settled(
            "Drive's file is 9 bytes now, not the 10 it was when the script was made"
        ));
        assert!(!settled(
            "One didn't come back from YouTube: HTTP Error 503"
        ));
        assert!(!settled(
            "One didn't come back from Drive: connection reset"
        ));
    }

    #[test]
    fn an_archive_takes_here_only_the_footage_the_cloud_named() {
        let dir = folder("purge");
        for name in [
            "proxy.mp4",
            "compilation/00.mp4",
            "compilation/01.mp4",
            "transcript.json",
        ] {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"bytes").unwrap();
        }
        let named = vec![
            "proxy.mp4".to_owned(),
            "compilation/00.mp4".to_owned(),
            "transcript.json".to_owned(),
            "../x.mp4".to_owned(),
        ];
        assert_eq!(purge_named(&dir, &named), 10);
        assert!(!dir.join("proxy.mp4").exists());
        assert!(!dir.join("compilation/00.mp4").exists());
        assert!(dir.join("compilation/01.mp4").exists());
        assert!(dir.join("transcript.json").exists());
        assert!(made_from_preview("exact/0-1/stretch.m4a"));
        assert!(made_from_preview("pieces/abc.partial.mp4"));
        assert!(!made_from_preview("compilation/00.mp4"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_compilations_one_video_leaves_out_what_failed() {
        let dir = folder("one");
        write(
            &dir,
            "compilation/videos.json",
            &json!({
                "videos": [
                    {"url": "https://example.com/failed.mp4", "title": "Failed"},
                    {"url": "https://youtu.be/dQw4w9WgXcQ", "title": "One"},
                    {"url": "https://example.com/gone.mp4", "title": "Gone"}
                ],
                "skipped": [],
                "missing": ["2"]
            }),
        );
        let script = json!({"title": "T", "sourceKind": "compilation", "durationMs": 1000, "missing": [{"id": "0", "title": "Failed"}]});
        let found = stretches(&script, &dir).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].origin, Origin::YouTube("dQw4w9WgXcQ".to_owned()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_length_within_refetchs_slack_is_the_same_video() {
        assert!(!differs(10_200.0, 10_000.0));
        assert!(differs(10_300.0, 10_000.0));
        // Half a percent of an hour is 18 s.
        assert!(!differs(3_610_000.0, 3_600_000.0));
        assert!(differs(3_620_000.0, 3_600_000.0));
    }

    #[test]
    fn a_compilations_parts_come_back_from_their_links() {
        let dir = folder("compilation");
        write(
            &dir,
            "compilation/videos.json",
            &json!({
                "videos": [
                    {"url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ", "title": "One"},
                    {"url": "https://example.com/gone.mp4", "title": "Skipped"},
                    {"url": "https://drive.google.com/file/d/1AbCdEfGhIjKlMnOp/view", "title": "Two"},
                    {"url": "https://drive.google.com/drive/folders/1FoLdErIdAbCdEfGh", "title": "Three"}
                ],
                "skipped": ["1"]
            }),
        );
        let script = json!({
            "title": "Compiled",
            "sourceKind": "compilation",
            "parts": [
                {"title": "One", "startMs": 0, "durationMs": 1000, "url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ"},
                {"title": "Two", "startMs": 1000, "durationMs": 2000, "url": "https://drive.google.com/file/d/1AbCdEfGhIjKlMnOp/view"},
                {"title": "Three", "startMs": 3000, "durationMs": 500, "url": "https://drive.google.com/drive/folders/1FoLdErIdAbCdEfGh"}
            ]
        });
        let found = stretches(&script, &dir).unwrap();
        assert_eq!(found.len(), 3);
        assert_eq!(found[0].origin, Origin::YouTube("dQw4w9WgXcQ".to_owned()));
        assert_eq!(
            found[1].origin,
            Origin::Drive {
                id: "1AbCdEfGhIjKlMnOp".to_owned(),
                here: Some("compilation/02.mp4".to_owned())
            }
        );
        assert_eq!(
            found[2].origin,
            Origin::Folder {
                id: "1FoLdErIdAbCdEfGh".to_owned(),
                here: Some("compilation/03.mp4".to_owned())
            }
        );
        assert_eq!((found[1].start_ms, found[1].duration_ms), (1000.0, 2000.0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_part_edit_cant_fetch_or_check_again_is_refused() {
        let dir = folder("refused");
        let with = |part: Value| json!({"title": "T", "sourceKind": "compilation", "parts": [part, {"title": "B", "startMs": 1, "durationMs": 1, "url": "https://youtu.be/dQw4w9WgXcQ"}]});
        let err = stretches(&with(json!({"title": "A", "startMs": 0, "durationMs": 1000, "url": "https://example.com/a.mp4"})), &dir).unwrap_err();
        assert!(err.contains("can't fetch again"), "{err}");
        let err = stretches(&with(json!({"title": "A", "startMs": 0, "durationMs": 0, "url": "https://youtu.be/dQw4w9WgXcQ"})), &dir).unwrap_err();
        assert!(err.contains("no length"), "{err}");
        // A part with no link, with a compilation of several videos, has nothing to fetch.
        let err = stretches(&json!({"title": "T", "sourceKind": "compilation", "parts": [{"title": "A", "startMs": 0, "durationMs": 1}, {"title": "B", "startMs": 1, "durationMs": 1}]}), &dir).unwrap_err();
        assert!(err.contains("no link"), "{err}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_drive_cases_recordings_and_a_youtube_video_have_their_own_origins() {
        let dir = folder("case");
        write(
            &dir,
            "drive/manifest.json",
            &json!({"recordings": [{"id": "1RecOnEaBcDeFgHiJ", "name": "Cam A.MOV", "size": 10}, {"id": "1RecTwOaBcDeFgHiJ", "name": "b.mp4", "size": 20}], "skipped": []}),
        );
        let script = json!({
            "title": "Case",
            "sourceKind": "drive",
            "parts": [
                {"title": "Cam A", "startMs": 0, "durationMs": 1000, "url": "https://drive.google.com/file/d/1RecOnEaBcDeFgHiJ/view"},
                {"title": "b", "startMs": 1000, "durationMs": 1000, "url": "https://drive.google.com/file/d/1RecTwOaBcDeFgHiJ/view"}
            ]
        });
        let found = stretches(&script, &dir).unwrap();
        assert_eq!(
            found[0].origin,
            Origin::Case(format!(
                "drive/00.{}",
                super::super::imports::extension("Cam A.MOV")
            ))
        );
        assert_eq!(
            found[1].origin,
            Origin::Case(format!(
                "drive/01.{}",
                super::super::imports::extension("b.mp4")
            ))
        );
        let one = json!({"title": "Video", "sourceKind": "youtube", "sourceUrl": "https://youtu.be/dQw4w9WgXcQ", "durationMs": 5000});
        let found = stretches(&one, &dir).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].origin, Origin::YouTube("dQw4w9WgXcQ".to_owned()));
        assert_eq!(found[0].duration_ms, 5000.0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
