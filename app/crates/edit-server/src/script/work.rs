//! Work on a script's footage after its import, each a job of the script's (jobs.rs: one at a time, its stage on
//! the page, Stop heard), as imports.ts `complete`/`retrySpeakers` run them (a compilation's reused cases: reuse.rs):
//!
//! - Complete transcription (`POST …/complete-transcription`): Scribe fills gaps without renumbering saved words; cuts and narration stay. Refused when the
//!   script changed meanwhile (the transcript is kept to apply again).
//! - Retry speaker checks (`POST …/speakers/retry`): Opus reads the conversation and names each voice
//!   (speakers.rs), kept as the script's `speakers`.
//!
//! A file attached to a chat message (`POST …/upload?name=&size=`) is streamed into the script's `.added/uploads/<id>/`
//! until the message adds it (links.ts `receiveUpload`); one not sent is let go after two days.
//!
//! Rough transcripts are split into speaking turns. Scribe turns are checked for words assigned to a neighbour.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value};

use super::jobs::Job;
use super::{media, store, versions};
use crate::App;

/// Attached files wait here, a folder each, until the message adds them.
const UPLOADS: &str = ".added/uploads";
/// An attached file not sent with a message after this long is let go.
const UPLOAD_KEPT_MS: u64 = 2 * 24 * 3_600_000;

pub(super) fn script_of(app: &App, id: &str) -> Result<(PathBuf, PathBuf, Value), String> {
    let data = super::data_of(app);
    let dir = store::script_dir(&data, id).map_err(|error| error.message)?;
    let script = store::read(&dir).map_err(|error| error.message)?;
    Ok((data, dir, script))
}

/// Refuses while an import runs on the script (it isn't ready to change).
pub(super) fn not_importing(app: &App, id: &str) -> Result<(), String> {
    if app.script.importing(id) {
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

// Match saved words in order, near their original time. A correction may
// cover several tokens. Then pair unmatched spellings only between their
// neighbours, so a short missing word survives even when timings overlap.
fn fill_missing(script: &Value, recovered: Vec<Value>) -> Vec<Value> {
    let saved = store::words(script);
    if saved.is_empty() {
        return recovered;
    }
    let normal = |s: &str| {
        s.to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric())
            .collect::<String>()
    };
    let tokens = |s: &str| {
        s.split_whitespace()
            .map(normal)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
    };
    let start = |w: &Value| w["startMs"].as_f64().unwrap_or_default();
    let end = |w: &Value| w["endMs"].as_f64().unwrap_or_default();
    let normalized: Vec<_> = recovered
        .iter()
        .map(|w| normal(store::text(w, "text")))
        .collect();
    let mut used = vec![false; recovered.len()];
    let mut floor = 0;
    let mut first = 0;
    let mut anchors = Vec::with_capacity(saved.len());
    for old in saved {
        while recovered
            .get(first)
            .is_some_and(|w| end(w) + 1500. < start(old))
        {
            first += 1;
        }
        let variants = [
            tokens(store::text(&script["corrections"], store::text(old, "id"))),
            tokens(store::text(old, "text")),
        ];
        let best = recovered
            .iter()
            .enumerate()
            .skip(first.max(floor))
            .take_while(|(_, w)| start(w) <= end(old) + 1500.)
            .filter_map(|(at, w)| {
                let want = variants.iter().find(|v| {
                    !v.is_empty() && normalized.get(at..at + v.len()) == Some(v.as_slice())
                })?;
                Some(((start(w) - start(old)).abs(), at..at + want.len()))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, range)| range);
        if let Some(range) = &best {
            floor = range.end;
            if let Some(span) = used.get_mut(range.clone()) {
                span.fill(true);
            }
        }
        anchors.push(best);
    }
    let mut ceiling = recovered.len();
    let mut ceilings = Vec::with_capacity(saved.len());
    for anchor in anchors.iter().rev() {
        ceilings.push(ceiling);
        if let Some(range) = anchor {
            ceiling = range.start;
        }
    }
    floor = 0;
    first = 0;
    for ((old, anchor), limit) in saved.iter().zip(anchors).zip(ceilings.into_iter().rev()) {
        if let Some(range) = anchor {
            floor = range.end;
            continue;
        }
        while recovered
            .get(first)
            .is_some_and(|w| end(w) + 150. < start(old))
        {
            first += 1;
        }
        let best = recovered
            .iter()
            .enumerate()
            .take(limit)
            .skip(first.max(floor))
            .take_while(|(_, w)| start(w) < end(old) + 150.)
            .filter(|(_, w)| end(w) + 150. > start(old))
            .min_by(|(_, a), (_, b)| {
                (start(a) - start(old))
                    .abs()
                    .total_cmp(&(start(b) - start(old)).abs())
            });
        if let Some((at, _)) = best {
            if let Some(flag) = used.get_mut(at) {
                *flag = true;
            }
            floor = at + 1;
        }
    }
    let mut out = saved.to_vec();
    for (mut word, taken) in recovered.into_iter().zip(used) {
        if !taken {
            store::object(&mut word).insert(
                "id".into(),
                json!(format!("w-{}", crate::transcribe::uuid())),
            );
            out.push(word);
        }
    }
    out.sort_by(|a, b| {
        start(a)
            .total_cmp(&start(b))
            .then_with(|| end(a).total_cmp(&end(b)))
    });
    out
}

/// Completes the script's transcription as a job; its first status.
pub fn complete(app: &Arc<App>, id: &str) -> Result<Value, String> {
    super::recovery::start(app, id, super::recovery::Task::Transcribe)
}

pub(super) async fn complete_now(
    app: &Arc<App>,
    job: Job,
    id: &str,
    dir: &Path,
) -> Result<(String, f64), String> {
    let script = store::read(dir).map_err(|error| error.message)?;
    if store::text(&script, "status") != "ready" {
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
    // Only fetch the preview when a recording has no completed hearing.
    let data = super::data_of(app);
    let mut proxy = None;
    job.check()?;
    job.stage("Completing transcription");
    let parts = store::parts(&script);
    let mut words = Vec::new();
    let mut names = None;
    for index in 0..parts.len().max(1) {
        job.check()?;
        let part = parts.get(index).unwrap_or(&script);
        let offset = super::tidy::num(part, "startMs");
        let length = super::tidy::num(part, "durationMs");
        if length <= 0. {
            return Err("A recording has no length.".into());
        }
        let key = if parts.is_empty() {
            "whole".into()
        } else {
            format!("part-{:02}", index + 1)
        };
        let folder = dir.join("transcript").join(&key);
        let url = if parts.is_empty() {
            store::text(&script, "sourceUrl")
        } else {
            store::text(part, "url")
        };
        let source = super::sources::video_id(url)
            .map(|id| format!("youtube:{id}"))
            .or_else(|| {
                super::imports::drive_of(url)
                    .ok()
                    .and_then(|(folder, id)| (!folder).then(|| format!("drive:{id}")))
            });
        let mut cache = vec![];
        if source.is_some_and(|source| {
            std::fs::read_to_string(folder.join("source.txt")).ok()
                == Some(format!("{source}\ntranscript.json"))
        }) {
            cache.push(folder.join("transcript.json"));
        }
        // A changed source or a different position in the joined preview
        // cannot reuse a previous completion's audio or transcript.
        use sha2::{Digest, Sha256};
        let hash = format!(
            "{:x}",
            Sha256::digest(format!("{url}/{offset}/{length}/{key}").as_bytes())
        );
        let target = dir
            .join("transcript")
            .join("complete")
            .join(hash)
            .join("transcript.json");
        cache.push(target.clone());
        let heard = if let Some(saved) = cache
            .iter()
            .filter_map(|p| crate::transcribe::Transcript::read(p))
            .find(|t| t.heard.is_none() && t.model.starts_with("scribe") && !t.words.is_empty())
        {
            saved
        } else {
            if proxy.is_none() {
                job.stage("Bringing the footage here");
                proxy = Some(super::storage::preview_here(app, &data, id, Some(&job), true).await?);
                job.check()?;
                job.stage("Completing transcription");
            }
            let proxy = proxy.as_ref().ok_or("Missing proxy.mp4")?;
            // Footage that's gone plays silence: its words stay as they were heard.
            if super::archive::black(&super::archive::black_spans(dir), offset, offset + length) {
                words.extend(
                    store::words(&script)
                        .iter()
                        .filter(|word| {
                            super::tidy::part_at(parts, super::tidy::num(word, "startMs")) == index
                        })
                        .cloned(),
                );
                continue;
            }
            if names.is_none() {
                names = Some(super::turns::names_of(app, dir, &script).await);
            }
            let slice = target.with_extension("mka");
            let source = if parts.is_empty() {
                proxy.clone()
            } else {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                let args = vec![
                    crate::config::tool("ffmpeg").to_string_lossy().into_owned(),
                    "-nostdin".into(),
                    "-v".into(),
                    "error".into(),
                    "-y".into(),
                    "-ss".into(),
                    format!("{:.3}", offset / 1000.),
                    "-i".into(),
                    proxy.to_string_lossy().into_owned(),
                    "-t".into(),
                    format!("{:.3}", length / 1000.),
                    "-map".into(),
                    "0:a:0".into(),
                    "-c:a".into(),
                    "copy".into(),
                    slice.to_string_lossy().into_owned(),
                ];
                let out = crate::process::run_async(args, std::time::Duration::from_secs(600))
                    .await
                    .map_err(|e| e.to_string())?;
                if !out.status.success() {
                    return Err(format!(
                        "Couldn't read recording {}: {}",
                        index + 1,
                        out.stderr_text()
                    ));
                }
                slice.clone()
            };
            let result = crate::transcribe::transcribe_file(
                app,
                &source.to_string_lossy(),
                &target,
                names.as_deref().unwrap_or_default(),
                false,
            )
            .await;
            let _ = std::fs::remove_file(slice);
            result.map_err(|e| e.message().to_owned())?;
            crate::transcribe::Transcript::read(&target)
                .ok_or("Scribe's transcript couldn't be read.")?
        };
        let mut recovered = words_from(&heard.words, offset, words.len());
        recovered.retain(|word| super::tidy::num(word, "startMs") < offset + length);
        if !parts.is_empty() {
            for word in &mut recovered {
                if let Some(speaker) = word
                    .get("speaker")
                    .and_then(Value::as_str)
                    .map(|s| format!("{}:{s}", index + 1))
                {
                    store::object(word).insert("speaker".into(), json!(speaker));
                }
            }
        }
        let saved = store::words(&script)
            .iter()
            .filter(|word| super::tidy::part_at(parts, super::tidy::num(word, "startMs")) == index)
            .collect::<Vec<_>>();
        let local = json!({"words":saved,"corrections":script.get("corrections")});
        words.extend(
            tokio::task::spawn_blocking(move || fill_missing(&local, recovered))
                .await
                .map_err(|e| e.to_string())?,
        );
    }
    if words.is_empty() {
        return Err("No words were heard.".into());
    }
    if before == 0 {
        for (i, word) in words.iter_mut().enumerate() {
            store::object(word).insert("id".into(), json!(format!("w{i:05}")));
        }
    }
    let mut checked = script.clone();
    store::object(&mut checked).insert("words".into(), Value::Array(words));
    if before == 0 {
        super::turns::read_turns(app, dir, &mut checked, &|_, _| {}).await;
        super::turns::fix_spills(app, dir, &mut checked, None).await;
    }
    let words = store::words(&checked);
    job.check()?;
    let gate = app.script.save_lock(dir);
    let _held = gate.lock();
    let fresh = store::read(dir).map_err(|error| error.message)?;
    if fresh.get("revision").cloned().unwrap_or(Value::Null) != revision
        || store::words(&fresh) != store::words(&script)
        || fresh.get("channel") != script.get("channel")
    {
        return Err("The project changed during transcription. The transcripts are saved; complete transcription again to apply them.".to_owned());
    }
    let count = words.len();
    let saved = app
        .script
        .update(
            dir,
            |kept| {
                let fields = store::object(kept);
                fields.insert("words".to_owned(), json!(words));
                if before == 0 {
                    for key in ["speakers", "suspects", "notes"] {
                        if let Some(value) = checked.get(key) {
                            fields.insert(key.into(), value.clone());
                        }
                    }
                    fields.remove("rough");
                    fields.remove("exact");
                }
            },
            false,
        )
        .map_err(|error| error.message)?;
    versions::keep(dir, versions::Author::Claude, &fresh, &saved);
    Ok((
        format!(
            "Transcription completed: {} words added; {count} words in total. Saved words, corrections, highlights, cuts and narration kept.",
            count.saturating_sub(before)
        ),
        0.0,
    ))
}

/// Names the script's voices again as a job; its first status.
pub fn retry_speakers(app: &Arc<App>, id: &str) -> Result<Value, String> {
    super::recovery::start(app, id, super::recovery::Task::Speakers)
}

pub(super) fn speaker_check(dir: &Path) -> Option<Value> {
    std::fs::read(dir.join("watch/status.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter(Value::is_object)
}

fn applied(dir: &Path) {
    if let Some(mut status) = speaker_check(dir) {
        store::object(&mut status).insert("needsApply".into(), Value::Bool(false));
        let _ = crate::files::write_atomic(
            &dir.join("watch/status.json"),
            status.to_string().as_bytes(),
        );
    }
}

pub(super) async fn speakers_now(
    app: &Arc<App>,
    job: Job,
    dir: &Path,
) -> Result<(String, f64), String> {
    let script = store::read(dir).map_err(|error| error.message)?;
    let revision = script.get("revision").cloned().unwrap_or(Value::Null);
    job.stage("Reading who says each line");
    let mut checked = script.clone();
    let result = if store::truthy(script.get("rough"))
        || speaker_check(dir).is_some()
        || dir.join("turns").is_dir()
        || script
            .get("notes")
            .and_then(Value::as_array)
            .is_some_and(|notes| {
                notes
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|note| note.starts_with("Who says each line"))
            })
        || store::words(&script)
            .iter()
            .all(|w| store::text(w, "speaker").is_empty())
    {
        let result = super::scripting::or_stopped(
            &job,
            super::turns::retry(app, dir, &mut checked, &|done, total| {
                job.stage(&format!("Reading who says each line: {done} of {total}"))
            }),
        )
        .await??;
        job.stage("Putting each word with its speaker");
        super::scripting::or_stopped(&job, super::turns::fix_spills(app, dir, &mut checked, None))
            .await?;
        result
    } else {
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
        let count = labels.len();
        store::object(&mut checked).insert("speakers".into(), json!(labels));
        let moved = super::turns::fix_spills(app, dir, &mut checked, None).await;
        format!("Named {count} voices. Reassigned {moved} words.")
    };
    job.check()?;
    let gate = app.script.save_lock(dir);
    let _held = gate.lock();
    let fresh = store::read(dir).map_err(|e| e.message)?;
    if fresh.get("revision").cloned().unwrap_or(Value::Null) != revision
        || store::words(&fresh) != store::words(&script)
        || fresh.get("channel") != script.get("channel")
    {
        return Err("The script changed while checking speakers. Retry to apply them.".into());
    }
    let saved = app
        .script
        .update(
            dir,
            |kept| {
                for field in ["words", "speakers", "notes", "suspects"] {
                    if let Some(value) = checked.get(field) {
                        store::object(kept).insert(field.into(), value.clone());
                    }
                }
            },
            false,
        )
        .map_err(|e| e.message)?;
    applied(dir);
    versions::keep(dir, versions::Author::Claude, &fresh, &saved);
    Ok((result, 0.0))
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

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod recovery_tests {
    use super::*;
    #[test]
    fn corrections_and_short_gaps_keep_their_own_ids() {
        let word = |id: &str, text: &str, ms: u64| json!({"id":id,"text":text,"startMs":ms,"endMs":ms+180});
        let old = json!({"words":[word("a","Jon",0),word("b","here",400),word("c","here",3000)],"corrections":{"a":"John Doe"}});
        let filled = fill_missing(
            &old,
            vec![
                word("1", "John", 0),
                word("2", "Doe,", 100),
                word("3", "is", 300),
                word("4", "here", 400),
                word("5", "here", 3000),
            ],
        );
        assert_eq!(filled.len(), 4);
        assert_eq!(filled[0], old["words"][0]);
        assert_eq!(filled[1]["text"], "is");
        assert!(store::text(&filled[1], "id").starts_with("w-"));
        assert_eq!(filled[2], old["words"][1]);
        assert_eq!(filled[3], old["words"][2]);
    }
}

#[test]
#[allow(clippy::unwrap_used)]
fn only_a_saved_retry_acknowledges_legacy_checks() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    assert_eq!(speaker_check(dir), None);
    std::fs::create_dir(dir.join("watch")).unwrap();
    std::fs::write(
        dir.join("watch/status.json"),
        json!({"needsApply":true,"cached":3}).to_string(),
    )
    .unwrap();
    applied(dir);
    assert_eq!(
        speaker_check(dir),
        Some(json!({"needsApply":false,"cached":3}))
    );
}
