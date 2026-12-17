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
//! Not here (yet), each an item of TODO.md: who says each line read turn by turn (caption_turns.ts), words spilled
//! across speakers put back.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value};

use super::jobs::{Job, Work};
use super::{cloud, media, store, versions};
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
    not_importing(app, id)?;
    let (data, dir, script) = script_of(app, id)?;
    let title = store::text(&script, "title").to_owned();
    let (app_run, id_run) = (Arc::clone(app), id.to_owned());
    app.script.jobs.start(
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
    let words = tokio::task::spawn_blocking(move || {
        fill_missing(&script, words_from(&heard.words, 0.0, 0))
    })
    .await
    .map_err(|e| e.to_string())?;
    job.check()?;
    let fresh = store::read(dir).map_err(|error| error.message)?;
    if fresh.get("revision").cloned().unwrap_or(Value::Null) != revision {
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
    not_importing(app, id)?;
    let (data, dir, script) = script_of(app, id)?;
    let title = store::text(&script, "title").to_owned();
    let (app_run, id_run) = (Arc::clone(app), id.to_owned());
    let work = Work {
        kind: "speakers",
        what: "checking speakers".to_owned(),
    };
    app.script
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
        .script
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
