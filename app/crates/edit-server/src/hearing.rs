//! Each file's words (media.ts's `transcribe`, `retranscribe`, `refine` and the waits between): the one place a
//! transcription is started, so it's never paid for twice. A transcript is `pending` until it's asked for (it costs
//! money), `working` while Scribe hears it (claimed before anything can wait, so two requests can't start the same
//! paid hearing), `ready` once it's kept in the media's cache folder, `failed` with why, or `waiting` on something
//! outside Edit (the plan out of credit, the day's allowance used up): said plainly (`transcript_error`) and heard
//! again by itself at its time (`transcript_retry_at`). Heard again for the case's names and failed, the transcript it
//! had stands. Sound with its music removed has its source's words on the same clock: taken from there once the
//! source has them, never paid for twice.
//!
//! Not here yet: the free first words of a long file (Apple's recogniser and YouTube's captions, first_hearing.ts:
//! S7's), words shared by another machine's hearing of a cloud source (`wholeTranscript`, S5), pyannote's voices laid
//! over Scribe's (voices.rs says whether the relay's flag is on) and the voices named (speakers.ts). A transcript
//! Scribe heard only part of is heard whole when more of it is asked for (`refine`), rather than only the stretches
//! kept (S7's joined hearing).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;

use crate::media::{Stage, Status};
use crate::transcribe::{self, AskError, Timing, Transcript};
use crate::{diag, failure, hearing_log as log, App};

/// How long a music-removed sound waits for its source's words.
const FOLLOW_MOST: Duration = Duration::from_secs(15 * 60);

/// The files waiting to be heard again, and the refinements running, by file.
#[derive(Default)]
pub struct Hearing {
    timing: Mutex<Option<Timing>>,
    /// How often a tool waiting for a file's words looks again (tests make it short).
    poll: Mutex<Option<Duration>>,
    waits: Mutex<HashMap<String, tokio::task::AbortHandle>>,
    refining: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Hearing {
    /// How transcription waits (tests make it instant).
    pub fn timing(&self) -> Timing {
        self.timing.lock().clone().unwrap_or_default()
    }

    /// How often a tool waiting for a file's words looks again: every 2 s.
    pub fn poll(&self) -> Duration {
        self.poll.lock().unwrap_or(Duration::from_secs(2))
    }

    pub fn set_poll(&self, every: Duration) {
        *self.poll.lock() = Some(every);
    }

    pub fn set_timing(&self, change: impl FnOnce(&mut Timing)) {
        let mut timing = self.timing.lock();
        let mut now = timing.clone().unwrap_or_default();
        change(&mut now);
        *timing = Some(now);
    }

    fn stop_waiting(&self, source: &str) {
        if let Some(wait) = self.waits.lock().remove(source) {
            wait.abort();
        }
    }

    /// Stops every wait (the server stops).
    pub fn stop(&self) {
        for (_, wait) in self.waits.lock().drain() {
            wait.abort();
        }
    }
}

/// A file without words, named for the agent with why when it waits (`unheardName`).
pub fn unheard_name(name: &str, status: &Status) -> String {
    match (&status.transcript, &status.transcript_error) {
        (Stage::Waiting, Some(error)) => {
            format!("{name} ({})", error.strip_suffix('.').unwrap_or(error))
        }
        _ => name.to_owned(),
    }
}

/// "14:30": a time of day on this computer.
fn clock(ms: u64) -> String {
    crate::events::clock(ms).get(..5).unwrap_or("").to_owned()
}

/// What Edit says while hearing waits on something outside it (import_steps.ts `hearingWaits`).
pub fn hearing_waits(words: &str, at: u64, now: Option<u64>) -> String {
    let when = if now.is_some_and(|now| at <= now) {
        "now".to_owned()
    } else {
        format!("at {}", clock(at))
    };
    if failure::CREDIT.is_match(words) {
        return format!("The transcription plan (ElevenLabs) is out of credit: an admin adds credit, and Edit tries again by itself {when}.");
    }
    if failure::DAILY.is_match(words) {
        return format!(
            "Today's transcription allowance is used up; Edit tries again by itself {when}{}.",
            if when == "now" {
                ""
            } else {
                ", when it resets"
            }
        );
    }
    format!("Transcription is busy right now; Edit tries again by itself {when}.")
}

fn is_file(path: &Path) -> bool {
    path.is_file()
}

/// The source file a music-removed sound was cleaned from, or None for any other file.
fn cleaned_from(app: &App, source: &str) -> Option<String> {
    for summary in app.store.list() {
        let Some(live) = app.store.cached(&summary.id) else {
            continue;
        };
        let Some(media) = live.project.media.iter().find(|one| one.path == source) else {
            continue;
        };
        let Some(info) = crate::house_rules::cleaned_info(media) else {
            continue;
        };
        if let Some(original) = live.project.media.iter().find(|one| one.id == info.of) {
            return Some(original.path.clone());
        }
    }
    None
}

/// Transcribes `source` through the relay unless already done or running, listening for `keyterms` (the case's
/// names). `again` hears a finished one again (with names it wasn't given): the old transcript stays until the new one
/// is in. `whole`: Scribe hears all of it now. Answers the status at once; the hearing goes on in the background.
pub fn transcribe(
    app: &Arc<App>,
    source: &str,
    has_audio: bool,
    keyterms: &[String],
    again: bool,
    whole: bool,
) -> Status {
    let target = app.media.paths(source).transcript;
    let current = app.media.status(source);
    if !again
        && current.transcript != Stage::Working
        && is_file(&target)
        && current.transcript != Stage::Ready
    {
        app.media.set(source, |status| {
            status.transcript = Stage::Ready;
            status.transcript_error = None;
            status.transcript_retry_at = None;
        });
    }
    let current = app.media.status(source);
    if !has_audio
        || current.transcript == Stage::Working
        || (current.transcript == Stage::Ready && !again)
    {
        return current;
    }
    if !again {
        if let Some(original) = cleaned_from(app, source) {
            follow_words(app, source, &original, keyterms);
            return app.media.status(source);
        }
    }
    if current.transcript == Stage::Waiting
        && current
            .transcript_retry_at
            .is_some_and(|at| at > crate::files::now_ms())
    {
        return current;
    }
    app.hearing.stop_waiting(source);
    app.media.set(source, |status| {
        status.transcript = Stage::Working;
        status.transcript_error = None;
        status.transcript_retry_at = None;
    });
    let (app_for, source_for, keyterms_for) =
        (Arc::clone(app), source.to_owned(), keyterms.to_vec());
    tokio::spawn(async move {
        let app = app_for;
        let source = source_for;
        let keyterms = keyterms_for;
        let target = app.media.paths(&source).transcript;
        let began = std::time::Instant::now();
        let heard = transcribe::transcribe_file(&app, &source, &target, &keyterms, again).await;
        diag::info(
            "media",
            &format!(
                "media: transcription {} ({} ms)",
                diag::scrub(&source),
                began.elapsed().as_millis()
            ),
        );
        match heard {
            Ok(()) => {
                app.media
                    .set(&source, |status| status.transcript = Stage::Ready);
                // Its voices named in the background (speakers.rs), as each transcript comes in.
                crate::speakers::ensure(&app, &source);
            }
            Err(error) if again && is_file(&target) => {
                diag::warn(
                    "media",
                    &format!(
                        "{source}: hearing it again with the case's names: {error}; the transcript it had stands"
                    ),
                );
                app.media
                    .set(&source, |status| status.transcript = Stage::Ready);
            }
            Err(error) => {
                let words = error.message().to_owned();
                let kind = failure::kind_of(&failure::Failure::new(words.clone()));
                if kind == failure::Kind::Quota || matches!(error, AskError::Allowance(_)) {
                    let now = crate::files::now_ms();
                    let failed = failure::Failure::new(words.clone());
                    let at = failure::next_try(failure::Kind::Quota, 0, now, Some(&failed), false)
                        .unwrap_or(now + 30 * 60_000);
                    diag::warn(
                        "media",
                        &format!(
                            "{}: transcription waits until {}: {words}",
                            diag::scrub(&source),
                            crate::events::clock(at)
                        ),
                    );
                    app.media.set(&source, |status| {
                        status.transcript = Stage::Waiting;
                        status.transcript_error = Some(hearing_waits(&words, at, None));
                        status.transcript_retry_at = Some(at);
                    });
                    wait_then_hear(&app, &source, at, has_audio, keyterms, again, whole);
                    return;
                }
                app.media.set(&source, |status| {
                    status.transcript = Stage::Failed;
                    status.transcript_error = Some(words);
                });
            }
        }
    });
    app.media.status(source)
}

/// Transcribes `source` again, its transcript dropped first: for one the transcriber garbled.
pub fn retranscribe(app: &Arc<App>, source: &str, has_audio: bool, whole: bool) -> Status {
    if app.media.status(source).transcript == Stage::Working {
        return app.media.status(source);
    }
    let _ = std::fs::remove_file(app.media.paths(source).transcript);
    app.hearing.stop_waiting(source);
    app.media.set(source, |status| {
        status.transcript = Stage::Pending;
        status.transcript_error = None;
        status.transcript_retry_at = None;
    });
    transcribe(app, source, has_audio, &[], false, whole)
}

/// Hears `source` again at `at`, by itself, if it's still waiting then (the wait ends at `at`, or when it's asked
/// again or the server stops).
fn wait_then_hear(
    app: &Arc<App>,
    source: &str,
    at: u64,
    has_audio: bool,
    keyterms: Vec<String>,
    again: bool,
    whole: bool,
) {
    app.hearing.stop_waiting(source);
    let wait = Duration::from_millis(at.saturating_sub(crate::files::now_ms()));
    let (app_for, source_for) = (Arc::clone(app), source.to_owned());
    let task = tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        let (app, source) = (app_for, source_for);
        app.hearing.waits.lock().remove(&source);
        if app.media.status(&source).transcript != Stage::Waiting {
            return;
        }
        app.media
            .set(&source, |status| status.transcript_retry_at = None);
        transcribe(&app, &source, has_audio, &keyterms, again, whole);
    });
    app.hearing
        .waits
        .lock()
        .insert(source.to_owned(), task.abort_handle());
}

/// A music-removed sound's words: its source's, once the source has them.
fn follow_words(app: &Arc<App>, source: &str, original: &str, keyterms: &[String]) {
    app.hearing.stop_waiting(source);
    app.media.set(source, |status| {
        status.transcript = Stage::Working;
        status.transcript_error = None;
        status.transcript_retry_at = None;
    });
    let (app, source, original, keyterms) = (
        Arc::clone(app),
        source.to_owned(),
        original.to_owned(),
        keyterms.to_vec(),
    );
    tokio::spawn(async move {
        transcribe(&app, &original, true, &keyterms, false, false);
        let started = std::time::Instant::now();
        let from = app.media.paths(&original).transcript;
        while !is_file(&from) {
            let known = app.media.status(&original);
            if known.transcript == Stage::Waiting {
                let at = known
                    .transcript_retry_at
                    .unwrap_or_else(|| crate::files::now_ms() + 60_000);
                app.media.set(&source, |status| {
                    status.transcript = Stage::Waiting;
                    status.transcript_retry_at = Some(at);
                    status.transcript_error = known.transcript_error.clone();
                });
                wait_then_hear(&app, &source, at, true, keyterms, false, false);
                return;
            }
            if known.transcript == Stage::Failed || started.elapsed() > FOLLOW_MOST {
                let said = known
                    .transcript_error
                    .unwrap_or_else(|| "its source has no words yet".to_owned());
                app.media.set(&source, |status| {
                    status.transcript = Stage::Failed;
                    status.transcript_error = Some(said);
                });
                return;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        let target = app.media.paths(&source).transcript;
        if let Some(folder) = target.parent() {
            let _ = std::fs::create_dir_all(folder);
        }
        match std::fs::copy(&from, &target) {
            Ok(_) => app
                .media
                .set(&source, |status| status.transcript = Stage::Ready),
            Err(error) => app.media.set(&source, |status| {
                status.transcript = Stage::Failed;
                status.transcript_error = Some(error.to_string());
            }),
        }
    });
}

/// Scribe's words over every stretch of `source` in `kept` (seconds into it) that has only rough words: answers
/// whether anything was heard. One refinement at a time a file, so two readers never pay for the same stretch. A
/// file heard whole already isn't heard again unless `again`.
pub async fn refine(
    app: &Arc<App>,
    source: &str,
    kept: &[[f64; 2]],
    keyterms: &[String],
    again: bool,
) -> Result<bool, String> {
    let lock = Arc::clone(
        app.hearing
            .refining
            .lock()
            .entry(source.to_owned())
            .or_default(),
    );
    let _held = lock.lock().await;
    let target = app.media.paths(source).transcript;
    let Some(transcript) = Transcript::read(&target) else {
        return Ok(false);
    };
    if !again && transcribe::hears_all(transcript.heard.as_deref(), kept) {
        return Ok(false);
    }
    let length = transcribe::seconds(Path::new(source)).await;
    let name = log::label_of(source);
    let rough = transcript
        .rough
        .clone()
        .unwrap_or_else(|| transcript.model.clone());
    log::line(&format!(
        "{name}: Scribe to hear all {} of it{}, replacing {}'s words",
        log::clock(length),
        if again {
            format!(" again, for the case's {} names", keyterms.len())
        } else {
            String::new()
        },
        log::said(Some(&rough))
    ));
    let began = std::time::Instant::now();
    let work = target.with_file_name("kept");
    let _ = std::fs::create_dir_all(&work);
    let whole = work.join("whole.json");
    let heard = transcribe::transcribe_file(app, source, &whole, keyterms, false).await;
    if let Err(error) = heard {
        log::line(&format!(
            "{name}: Scribe's hearing failed ({error}); what it answered is kept for the next try"
        ));
        return Err(error.to_string());
    }
    // What naming or the watch wrote meanwhile stays: the new words take the old ones' place.
    let mut now = Transcript::read(&whole).ok_or("the new words don't read")?;
    if let Some(before) = Transcript::read(&target) {
        now.speakers = before.speakers;
        now.roles = before.roles;
        now.colors = before.colors;
        now.looks = before.looks;
        now.cameras = before.cameras;
    }
    crate::files::write_atomic(&target, now.serialize().as_bytes())
        .map_err(|error| error.to_string())?;
    let _ = std::fs::remove_dir_all(&work);
    #[allow(clippy::cast_possible_truncation)]
    let took = began.elapsed().as_millis() as u64;
    log::line(&format!(
        "{name}: now {} for all {}, {} words, in {}",
        log::said(Some(&now.model)),
        log::clock(length),
        log::count(now.words.len()),
        log::took(took)
    ));
    Ok(true)
}

/// The transcript kept for `source`, if any.
pub fn transcript_of(app: &App, source: &str) -> Option<Transcript> {
    Transcript::read(&app.media.paths(source).transcript)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_are_said_plainly() {
        assert!(
            hearing_waits("quota_exceeded: no credits remaining", 0, Some(5))
                .contains("out of credit")
        );
        assert!(
            hearing_waits("Today's transcription allowance is used up", 10, Some(5))
                .ends_with(", when it resets.")
        );
        assert!(hearing_waits("busy", 0, Some(5)).ends_with("now."));
    }
}
