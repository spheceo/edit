//! Work on a script's footage after its import, each a job of the script's (jobs.rs: one at a time, its stage on
//! the page, Stop heard), as imports.ts `complete`/`retrySpeakers` and reuse.ts `bringIn` run them:
//!
//! - Complete transcription (`POST …/complete-transcription`): the whole preview heard again by Scribe, and only the
//!   words (and who says them) put on the script as it is now; cuts, narration and corrections stay. Refused when the
//!   script changed meanwhile (the transcript is kept to apply again).
//! - Retry speaker checks (`POST …/speakers/retry`): Opus reads the conversation and names each voice
//!   (speakers.rs), kept as the script's `speakers`.
//! - Reused cases (`POST …/reuses`): a compilation's reused cases' videos brought in after its own footage (for its
//!   opening's intro clips), each its part (`reuse: <its link>`), heard on the joined clock.
//!
//! A file attached to a chat message (`POST …/upload?name=&size=`) is streamed into the script's `.added/uploads/<id>/`
//! until the message adds it (links.ts `receiveUpload`); one not sent is let go after two days.
//!
//! Not here (yet): who says each line read turn by turn (caption_turns.ts), words spilled across speakers put back,
//! and a reused case's moments picked before the build.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value};

use super::jobs::{Job, Work};
use super::{cloud, media, speech, store, versions};
use crate::App;

/// Attached files wait here, a folder each, until the message adds them.
const UPLOADS: &str = ".added/uploads";
/// An attached file not sent with a message after this long is let go.
const UPLOAD_KEPT_MS: u64 = 2 * 24 * 3_600_000;

fn script_of(app: &App, id: &str) -> Result<(PathBuf, PathBuf, Value), String> {
    let data = super::data_of(app);
    let dir = store::script_dir(&data, id).map_err(|error| error.message)?;
    let script = store::read(&dir).map_err(|error| error.message)?;
    Ok((data, dir, script))
}

/// Refuses while an import runs on the script (it isn't ready to change).
fn not_importing(app: &App, id: &str) -> Result<(), String> {
    if app.writer.importing(id) {
        return Err("This import is still running.".to_owned());
    }
    Ok(())
}

fn words_from(heard: &[crate::transcribe::Word], offset: f64, first: usize) -> Vec<Value> {
    heard
        .iter()
        .enumerate()
        .map(|(at, word)| {
            json!({
                "id": format!("w{:05}", first + at),
                "text": word.text,
                "startMs": (offset + word.start * 1000.0).round(),
                "endMs": (offset + word.end * 1000.0).round(),
                "speaker": word.speaker,
            })
        })
        .collect()
}

/// Completes the script's transcription as a job; its first status.
pub fn complete(app: &Arc<App>, id: &str) -> Result<Value, String> {
    not_importing(app, id)?;
    let (data, dir, script) = script_of(app, id)?;
    let title = store::text(&script, "title").to_owned();
    let (app_run, id_run) = (Arc::clone(app), id.to_owned());
    app.writer.jobs.start(
        &data,
        id,
        &title,
        Work::transcribe(),
        move |job| async move { complete_now(&app_run, job, &id_run, &dir).await },
    )
}

async fn complete_now(
    app: &Arc<App>,
    job: Job,
    id: &str,
    dir: &Path,
) -> Result<(String, f64), String> {
    let script = store::read(dir).map_err(|error| error.message)?;
    if store::text(&script, "status") != "ready" || store::truthy(script.get("commentary")) {
        return Err("Finish or retry the import before completing its transcription.".to_owned());
    }
    if store::truthy(script.get("noSpeech")) {
        return Err(
            "This project was opened without speech. It has no transcription to complete."
                .to_owned(),
        );
    }
    let revision = script.get("revision").cloned().unwrap_or(Value::Null);
    let before = store::words(&script).len();
    // Hearing needs the footage: back from the cloud if it was left there.
    job.stage("Bringing the footage here");
    let data = super::data_of(app);
    let proxy = cloud::fetch_file(app, &data, id, "proxy.mp4").await?;
    job.check()?;
    job.stage("Completing transcription");
    let target = dir
        .join("transcript")
        .join("complete")
        .join("transcript.json");
    crate::transcribe::transcribe_file(app, &proxy.to_string_lossy(), &target, &[], true)
        .await
        .map_err(|error| error.message().to_owned())?;
    job.check()?;
    let heard = crate::transcribe::Transcript::read(&target)
        .ok_or_else(|| "Scribe's transcript couldn't be read.".to_owned())?;
    let words = words_from(&heard.words, 0.0, 0);
    let fresh = store::read(dir).map_err(|error| error.message)?;
    if fresh.get("revision").cloned().unwrap_or(Value::Null) != revision {
        return Err("The project changed during transcription. The transcripts are saved; complete transcription again to apply them.".to_owned());
    }
    let count = words.len();
    let saved = app
        .writer
        .update(
            dir,
            |kept| {
                let fields = store::object(kept);
                fields.insert("words".to_owned(), json!(words));
                fields.remove("rough");
                fields.remove("exact");
            },
            false,
        )
        .map_err(|error| error.message)?;
    versions::keep(dir, versions::Author::Claude, &fresh, &saved);
    Ok((
        format!(
            "Transcription completed: {} words added; {count} words in total. Existing cuts, narration and spelling corrections kept.",
            count.saturating_sub(before)
        ),
        0.0,
    ))
}

/// Names the script's voices again as a job; its first status.
pub fn retry_speakers(app: &Arc<App>, id: &str) -> Result<Value, String> {
    not_importing(app, id)?;
    let (data, dir, script) = script_of(app, id)?;
    let title = store::text(&script, "title").to_owned();
    let (app_run, id_run) = (Arc::clone(app), id.to_owned());
    let work = Work {
        kind: "speakers",
        what: "checking speakers".to_owned(),
    };
    app.writer
        .jobs
        .start(&data, id, &title, work, move |job| async move {
            let _ = &id_run;
            speakers_now(&app_run, job, &dir).await
        })
}

async fn speakers_now(app: &Arc<App>, job: Job, dir: &Path) -> Result<(String, f64), String> {
    let script = store::read(dir).map_err(|error| error.message)?;
    let revision = script.get("revision").cloned().unwrap_or(Value::Null);
    job.stage("Reading who says each line");
    let words: Vec<crate::transcribe::Word> = store::words(&script)
        .iter()
        .map(|word| crate::transcribe::Word {
            text: store::text(word, "text").to_owned(),
            start: word.get("startMs").and_then(Value::as_f64).unwrap_or(0.0) / 1000.0,
            end: word.get("endMs").and_then(Value::as_f64).unwrap_or(0.0) / 1000.0,
            speaker: word
                .get("speaker")
                .and_then(Value::as_str)
                .map(str::to_owned),
            confidence: None,
        })
        .collect();
    let named = crate::speakers::name_words(app, &words).await?;
    job.check()?;
    if named.is_empty() {
        return Ok((
            "No voices to name: the transcript has no speakers.".to_owned(),
            0.0,
        ));
    }
    let labels = crate::speakers::labels(&named);
    let fresh = store::read(dir).map_err(|error| error.message)?;
    if fresh.get("revision").cloned().unwrap_or(Value::Null) != revision {
        return Err("The script changed while checking speakers. Retry to apply them.".to_owned());
    }
    let count = labels.len();
    let saved = app
        .writer
        .update(
            dir,
            |kept| {
                let fields = store::object(kept);
                fields.insert("speakers".to_owned(), json!(labels));
                let notes: Vec<Value> = fields
                    .get("notes")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|note| {
                        !note
                            .as_str()
                            .unwrap_or("")
                            .starts_with("Who says each line")
                    })
                    .collect();
                fields.insert("notes".to_owned(), json!(notes));
            },
            false,
        )
        .map_err(|error| error.message)?;
    versions::keep(dir, versions::Author::Claude, &fresh, &saved);
    Ok((
        format!("Named {count} voice{}.", if count == 1 { "" } else { "s" }),
        0.0,
    ))
}

/// A compilation's reused cases not brought in yet.
pub fn missing_reuses(script: &Value) -> Vec<String> {
    let parts = store::parts(script);
    script
        .get("reuses")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|reuse| store::text(reuse, "url").to_owned())
        .filter(|url| !parts.iter().any(|part| store::text(part, "reuse") == url))
        .collect()
}

/// Brings a compilation's reused cases' videos into its footage as a job; its first status.
pub fn reuses(app: &Arc<App>, id: &str, given: Vec<String>) -> Result<Value, String> {
    not_importing(app, id)?;
    let (data, dir, script) = script_of(app, id)?;
    let urls = if given.is_empty() {
        missing_reuses(&script)
    } else {
        given
    };
    if urls.is_empty() {
        return Err("Every reused case is already imported.".to_owned());
    }
    let title = store::text(&script, "title").to_owned();
    let (app_run, id_run) = (Arc::clone(app), id.to_owned());
    let work = Work {
        kind: "reuse",
        what: "bringing in the reused cases".to_owned(),
    };
    app.writer
        .jobs
        .start(&data, id, &title, work, move |job| async move {
            reuses_now(&app_run, job, &id_run, &dir, urls).await
        })
}

async fn reuses_now(
    app: &Arc<App>,
    job: Job,
    id: &str,
    dir: &Path,
    urls: Vec<String>,
) -> Result<(String, f64), String> {
    let script = store::read(dir).map_err(|error| error.message)?;
    let data = super::data_of(app);
    let base = cloud::fetch_file(app, &data, id, "proxy.mp4")
        .await
        .map_err(|_| {
            "The preview isn't on this computer or in the cloud. Restore the footage first."
                .to_owned()
        })?;
    let folder = dir.join(".reuse");
    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    let known = script
        .get("reuses")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let title_of = |url: &str| {
        known
            .iter()
            .find(|one| store::text(one, "url") == url)
            .map(|one| store::text(one, "title").trim().to_owned())
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| "The reused case".to_owned())
    };
    // The footage so far as a piece, so the reused videos join onto it without encoding them twice.
    job.stage("Preparing the footage");
    let base_found = media::streams(&base).await?;
    let base_piece = folder.join("base.mp4");
    if !media::readable(&base_piece).await {
        media::encode_piece(&base, &base_piece, &base_found, Some(job.flag())).await?;
    }
    let count = urls.len();
    let mut pieces: Vec<(String, PathBuf, media::Streams)> = Vec::new();
    for (step, url) in urls.iter().enumerate() {
        job.check()?;
        let label = if count > 1 {
            format!(" {} of {count}", step + 1)
        } else {
            String::new()
        };
        job.stage(&format!("Downloading the reused case{label}"));
        let download = folder.join(format!("{step:02}.mp4"));
        if !media::readable(&download).await {
            if let Some((false, file)) = super::trello::drive_link(url) {
                let got = crate::drive_import::download(
                    app,
                    &folder,
                    &file,
                    &format!("{step:02}.mp4"),
                    &format!("script:{id}"),
                    None,
                )
                .await;
                got.map_err(|error| format!("{} couldn't be downloaded: {error}", title_of(url)))?;
            } else {
                super::sources::fetch_video(app, url, &download, None, Some(job.flag()))
                    .await
                    .map_err(|error| {
                        format!("{} couldn't be downloaded: {error}", title_of(url))
                    })?;
            }
        }
        let found = media::streams(&download)
            .await
            .map_err(|_| format!("{} couldn't be read as video.", title_of(url)))?;
        let piece = folder.join(format!("{step:02}-joined.mp4"));
        job.stage(&format!("Preparing the reused case{label}"));
        media::encode_piece(&download, &piece, &found, Some(job.flag())).await?;
        let made = media::streams(&piece).await?;
        let _ = std::fs::remove_file(&download);
        pieces.push((url.clone(), piece, made));
    }
    job.check()?;
    job.stage("Adding the footage");
    let joined = folder.join("footage.mp4");
    let mut all = vec![base_piece.clone()];
    all.extend(pieces.iter().map(|(_, piece, _)| piece.clone()));
    let total: f64 = base_found.duration_ms
        + pieces
            .iter()
            .map(|(_, _, found)| found.duration_ms)
            .sum::<f64>();
    media::join_pieces(&all, &joined, total, Some(job.flag())).await?;
    // Each reused case heard on the joined clock.
    let mut start = script
        .get("durationMs")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .max(base_found.duration_ms);
    let mut parts: Vec<Value> = Vec::new();
    let mut words: Vec<Value> = Vec::new();
    let first = store::words(&script).len();
    for (step, (url, piece, found)) in pieces.iter().enumerate() {
        job.check()?;
        job.stage(&format!(
            "Transcribing the reused case{}",
            if count > 1 {
                format!(" {} of {count}", step + 1)
            } else {
                String::new()
            }
        ));
        let target = dir
            .join("transcript")
            .join(format!("reuse-{step:02}"))
            .join("transcript.json");
        let heard = speech::transcribe(app, piece, &target, found.duration_ms, None).await?;
        words.extend(words_from(&heard.words, start, first + words.len()));
        parts.push(json!({"title": title_of(url), "startMs": start, "durationMs": found.duration_ms, "audio": !found.video, "url": url, "reuse": url}));
        start += found.duration_ms;
    }
    job.check()?;
    let proxy = store::proxy_path(dir);
    std::fs::rename(&joined, &proxy).map_err(|error| error.to_string())?;
    let before = store::read(dir).map_err(|error| error.message)?;
    let added = parts.len();
    let saved = app
        .writer
        .update(
            dir,
            |kept| {
                let mut all_parts: Vec<Value> = store::parts(kept).to_vec();
                if all_parts.is_empty() {
                    all_parts.push(json!({"title": store::text(kept, "title"), "startMs": 0, "durationMs": base_found.duration_ms, "audio": !base_found.video}));
                }
                all_parts.extend(parts);
                let mut all_words: Vec<Value> = store::words(kept).to_vec();
                all_words.extend(words);
                let fields = store::object(kept);
                fields.insert("parts".to_owned(), json!(all_parts));
                fields.insert("words".to_owned(), json!(all_words));
                fields.insert("durationMs".to_owned(), json!(start));
                fields.insert("originalPath".to_owned(), json!(proxy.to_string_lossy()));
            },
            false,
        )
        .map_err(|error| error.message)?;
    versions::keep(dir, versions::Author::Edit, &before, &saved);
    let _ = std::fs::remove_dir_all(&folder);
    cloud::send_now(app, &data, id, "proxy.mp4");
    Ok((
        format!("Brought in {added} reused case{}: its footage is after the compilation's own, for the opening's intro clips.", if added == 1 { "" } else { "s" }),
        0.0,
    ))
}

// ---------------------------------------------------------------- attached files

/// The last part of a path, as a file's name; `None` for none.
fn file_name(given: &str) -> Option<String> {
    let last = given.rsplit(['/', '\\']).find(|part| !part.is_empty())?;
    (last != "..").then(|| last.to_owned())
}

/// Attached files no message took, let go after two days.
fn sweep_uploads(dir: &Path) {
    let Ok(listed) = std::fs::read_dir(dir.join(UPLOADS)) else {
        return;
    };
    for entry in listed.flatten() {
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|age| age.as_millis() > u128::from(UPLOAD_KEPT_MS));
        if old {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Where an upload's file is kept until its message adds it.
pub fn upload_folder(dir: &Path, upload: &str) -> Option<PathBuf> {
    (upload.len() == 36
        && upload
            .chars()
            .all(|char| char.is_ascii_hexdigit() || char == '-'))
    .then(|| dir.join(UPLOADS).join(upload))
}

/// Checks a name and size before anything is received: the file's name, and where it goes.
pub fn prepare_upload(
    dir: &Path,
    given: &str,
    size: Option<u64>,
) -> Result<(String, String, PathBuf), String> {
    let name = file_name(given)
        .map(|name| name.trim().to_owned())
        .unwrap_or_default();
    if name.is_empty() || name.starts_with('.') {
        return Err("That file has no name.".to_owned());
    }
    if size == Some(0) {
        return Err(format!("{name} is empty."));
    }
    sweep_uploads(dir);
    if let Some(size) = size {
        let free = crate::cache_cleanup::free_bytes(dir);
        if free < size.saturating_add(2_000_000_000) {
            return Err(format!(
                "Attaching {name} needs {} GB free on this computer; it has {} GB. Free some room, then attach it again.",
                (size + 2_000_000_000).div_ceil(1_000_000_000),
                free / 1_000_000_000
            ));
        }
    }
    let upload = crate::transcribe::uuid();
    let folder = dir.join(UPLOADS).join(&upload);
    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    Ok((upload, name, folder))
}

/// A received file, checked: video or sound with a length, else it's let go.
pub async fn check_upload(folder: &Path, name: &str) -> Result<(), String> {
    let path = folder.join(name);
    let ok = media::streams(&path)
        .await
        .is_ok_and(|found| found.duration_ms > 0.0 && (found.video || found.audio));
    if ok {
        return Ok(());
    }
    let _ = std::fs::remove_dir_all(folder);
    Err(format!(
        "{name} isn't video or sound, so it can't be added to the footage."
    ))
}
