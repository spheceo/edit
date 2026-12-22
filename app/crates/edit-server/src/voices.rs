//! Who speaks when, from pyannoteAI (Precision-3) through Edit's relay (voices.ts; apps/relay/src/diarize_jobs.ts),
//! while the relay's flag is on (Sphe, Nov 8: "scribe + pyannote for now, let's have it be a flag"). Scribe still
//! gives the words; pyannote gives the voices, as `speaker_N` like Scribe's, and the watch and the speakers name them.
//!
//! Why: Scribe's voices drift on a long file (an 84-minute interrogation had two people as one voice for 13 minutes),
//! where pyannote kept every voice apart start to end.
//!
//! A recording already in the cloud is heard there by its key (pyannote fetches it itself), whole, once, kept in the
//! cache by its key; each excerpt of it takes its stretch, so every excerpt of one case shares one set of voices. A
//! file only on this computer is sent as small Opus audio. Each job is kept beside what it's for (`<keep>.job`), so a
//! restart asks for the same job again rather than paying for a new one.
//! The bodycams are split again after new voices (cameras.rs).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use reqwest::header::{HeaderValue, CONTENT_TYPE};
use reqwest::Method;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::files::{now_ms, write_atomic};
use crate::transcribe::{Transcript, Word};
use crate::{diag, hearing_log as log, App};

/// What a transcript's `voices` says when its voices are pyannote's.
pub const MODEL: &str = "pyannote-precision-3";

/// One stretch of one voice, in the recording's seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct Turn {
    pub start: f64,
    pub end: f64,
    pub speaker: String,
}

/// How long between looks at a job, how long one may take, and how long the relay's flag is believed.
#[derive(Clone, Debug)]
pub struct Timing {
    pub poll: Duration,
    pub deadline: Duration,
    pub health: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(10),
            deadline: Duration::from_secs(3 * 3600),
            health: Duration::from_secs(60),
        }
    }
}

/// The relay's flag as last asked (by relay), jobs in flight (one per recording and keep), and the timing.
#[derive(Default)]
pub struct Voicing {
    health: Mutex<HashMap<String, (u64, bool)>>,
    timing: Mutex<Option<Timing>>,
    flights: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    forced: Mutex<Option<bool>>,
}

impl Voicing {
    pub fn timing(&self) -> Timing {
        self.timing.lock().clone().unwrap_or_default()
    }

    pub fn set_timing(&self, timing: Timing) {
        *self.timing.lock() = Some(timing);
    }

    /// Tests: the flag as given, or asked of the relay again (None).
    pub fn set_on_for_tests(&self, on: Option<bool>) {
        *self.forced.lock() = on;
    }

    fn flight(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(self.flights.lock().entry(key.to_owned()).or_default())
    }
}

/// Whether the relay gives pyannote's voices now (its /health `voices` is "pyannote", or an older relay's `diarize`),
/// asked once a minute of the relay asked now.
pub async fn on(app: &App) -> bool {
    if let Some(forced) = *app.voicing.forced.lock() {
        return forced;
    }
    let relay = app.relay.url();
    let fresh = app.voicing.timing().health;
    if let Some((at, on)) = app.voicing.health.lock().get(&relay).copied() {
        if now_ms().saturating_sub(at) < u64::try_from(fresh.as_millis()).unwrap_or(u64::MAX) {
            return on;
        }
    }
    let found = match app
        .relay
        .http()
        .get(format!("{relay}/health"))
        .timeout(Duration::from_secs(20))
        .send()
        .await
    {
        Ok(answer) if answer.status().is_success() => {
            let body = answer.bytes().await.unwrap_or_default();
            let said: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            match said.get("voices") {
                Some(Value::String(voices)) => voices == "pyannote",
                _ => said.get("diarize") == Some(&Value::Bool(true)),
            }
        }
        _ => false,
    };
    app.voicing.health.lock().insert(relay, (now_ms(), found));
    found
}

/// pyannote's "SPEAKER_01" as Edit's "speaker_1".
pub fn voice_id(speaker: &str) -> String {
    let digits: String = speaker
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if digits.is_empty() {
        // Every run of anything but a-z and 0-9 is one "_".
        let mut out = String::new();
        let mut gap = false;
        for c in speaker.to_lowercase().chars() {
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                if gap {
                    out.push('_');
                }
                gap = false;
                out.push(c);
            } else {
                gap = true;
            }
        }
        if gap {
            out.push('_');
        }
        return format!("speaker_{out}");
    }
    let n: u64 = digits.trim_start_matches('0').parse().unwrap_or(0);
    format!("speaker_{n}")
}

/// The turns as pyannote gave them, held to what they must be.
pub fn read_turns(value: Option<&Value>) -> Result<Vec<Turn>, String> {
    let Some(Value::Array(list)) = value else {
        return Err("pyannote's answer has no voices".to_owned());
    };
    let mut turns: Vec<Turn> = list
        .iter()
        .filter_map(|one| {
            let start = one.get("start")?.as_f64()?;
            let end = one.get("end")?.as_f64()?;
            let speaker = one.get("speaker")?.as_str()?;
            (start.is_finite() && end.is_finite() && end > start).then(|| Turn {
                start,
                end,
                speaker: voice_id(speaker),
            })
        })
        .collect();
    turns.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.end.total_cmp(&b.end)));
    Ok(turns)
}

fn turns_json(turns: &[Turn]) -> Value {
    Value::Array(
        turns
            .iter()
            .map(|turn| json!({ "start": turn.start, "end": turn.end, "speaker": turn.speaker }))
            .collect(),
    )
}

/// One request to the relay with this Edit's sign-in.
async fn ask(
    app: &App,
    method: Method,
    route: &str,
    body: Option<Vec<u8>>,
) -> Result<crate::service::Answer, String> {
    let mut headers = app.relay.signed_headers().await?;
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    crate::service::request(
        &app.relay.http(),
        "the voices relay",
        method,
        &format!("{}{route}", app.relay.url()),
        headers,
        body,
        Duration::from_secs(120),
    )
    .await
    .map_err(|error| {
        format!(
            "Edit's relay can't be reached for the voices: {}",
            error.message()
        )
    })
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn job_path(keep: &Path) -> PathBuf {
    let mut name = keep.as_os_str().to_owned();
    name.push(".job");
    PathBuf::from(name)
}

/// The voices of the audio at `key` in the cloud: kept in `keep` once heard; the job beside it while pyannote works,
/// so a restart follows the same job. Excerpts of one recording heard at once share its one job.
pub async fn of_key(app: &App, key: &str, keep: &Path) -> Result<Vec<Turn>, String> {
    let flight = app.voicing.flight(&format!("{key}\n{}", keep.display()));
    let _held = flight.lock().await;
    heard_by_key(app, key, keep).await
}

async fn heard_by_key(app: &App, key: &str, keep: &Path) -> Result<Vec<Turn>, String> {
    if let Some(kept) = read_json(keep) {
        if kept.get("key").and_then(Value::as_str) == Some(key) {
            return read_turns(kept.get("turns"));
        }
    }
    let job_file = job_path(keep);
    let mut id: Option<String> = read_json(&job_file).and_then(|job| {
        let fresh = job
            .get("at")
            .and_then(Value::as_f64)
            .is_some_and(|at| (now_ms() as f64) - at < 24.0 * 3_600_000.0);
        (job.get("key").and_then(Value::as_str) == Some(key) && fresh)
            .then(|| job.get("id").and_then(Value::as_str).map(str::to_owned))
            .flatten()
    });
    if let Some(parent) = keep.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if id.is_none() {
        let started = ask(
            app,
            Method::POST,
            "/v1/diarize/jobs",
            Some(json!({ "key": key }).to_string().into_bytes()),
        )
        .await?;
        let text = started.text();
        if started.status != 202 && started.status != 200 {
            return Err(format!(
                "the relay couldn't start the voices ({}): {}",
                started.status,
                text.chars().take(200).collect::<String>()
            ));
        }
        let made = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|value| value.get("id").and_then(Value::as_str).map(str::to_owned))
            .ok_or_else(|| "the relay's answer has no job id".to_owned())?;
        let _ = write_atomic(
            &job_file,
            json!({ "key": key, "id": made, "at": now_ms() })
                .to_string()
                .as_bytes(),
        );
        id = Some(made);
    }
    let id = id.unwrap_or_default();
    let timing = app.voicing.timing();
    let began = std::time::Instant::now();
    loop {
        let route = format!(
            "/v1/diarize/jobs/{}?key={}",
            crate::cloud_media::encode_component(&id),
            crate::cloud_media::encode_component(key)
        );
        let answer = match ask(app, Method::GET, &route, None).await {
            Ok(answer) => Some(answer),
            Err(error) => {
                diag::warn(
                    "voices",
                    &format!("{key}: asking for its voices: {error}; asking again"),
                );
                None
            }
        };
        if let Some(answer) = &answer {
            if answer.status == 200 {
                let value: Value = serde_json::from_slice(&answer.body).unwrap_or(Value::Null);
                let turns = read_turns(value.get("segments"))?;
                let _ = write_atomic(
                    keep,
                    json!({ "key": key, "model": MODEL, "turns": turns_json(&turns) })
                        .to_string()
                        .as_bytes(),
                );
                let _ = std::fs::remove_file(&job_file);
                return Ok(turns);
            }
            if answer.status != 202 && !(answer.status >= 500 && answer.status != 502) {
                let _ = std::fs::remove_file(&job_file);
                return Err(format!(
                    "pyannote's voices failed ({}): {}",
                    answer.status,
                    answer.text().chars().take(200).collect::<String>()
                ));
            }
        }
        if began.elapsed() > timing.deadline {
            let _ = std::fs::remove_file(&job_file);
            return Err(format!(
                "pyannote's voices didn't come within {} min",
                (timing.deadline.as_secs_f64() / 60.0).round()
            ));
        }
        tokio::time::sleep(timing.poll).await;
    }
}

/// The voices of a file only on this computer: its audio sent as small Opus (~14 MB an hour), then as `of_key`.
pub async fn of_file(app: &Arc<App>, source: &str, keep: &Path) -> Result<Vec<Turn>, String> {
    if let Some(kept) = read_json(keep) {
        if kept.get("file").and_then(Value::as_str) == Some(source) {
            return read_turns(kept.get("turns"));
        }
    }
    let mut key = read_json(&job_path(keep)).and_then(|job| {
        job.get("key")
            .and_then(Value::as_str)
            .filter(|key| key.starts_with("edit/transcribe/"))
            .map(str::to_owned)
    });
    if key.is_none() {
        let audio = crate::transcribe::with_extension(keep, "ogg");
        if let Some(parent) = keep.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let (input, out) = (source.to_owned(), audio.clone());
        let made = tokio::task::spawn_blocking(move || {
            let path = Path::new(&input);
            let mut argv: Vec<String> = vec![
                edit_engine::util::ffmpeg().to_string_lossy().into_owned(),
                "-hide_banner".into(),
                "-loglevel".into(),
                "error".into(),
                "-y".into(),
                "-protocol_whitelist".into(),
                edit_engine::util::protocols(path).to_owned(),
            ];
            argv.extend(
                edit_engine::util::url_args(path)
                    .iter()
                    .map(|one| (*one).to_owned()),
            );
            argv.extend(
                [
                    "-i",
                    &input,
                    "-map",
                    "0:a:0",
                    "-ac",
                    "1",
                    "-ar",
                    "16000",
                    "-c:a",
                    "libopus",
                    "-b:a",
                    "32k",
                    "-application",
                    "voip",
                ]
                .iter()
                .map(|one| (*one).to_owned()),
            );
            argv.push(out.to_string_lossy().into_owned());
            match crate::process::run(&argv, Duration::from_secs(6 * 3600)) {
                Ok(done) if done.status.success() => Ok(()),
                Ok(done) => Err(format!(
                    "could not make its audio for the voices: {}",
                    diag::gist(&done.stderr_text(), 300)
                )),
                Err(error) => Err(format!("could not make its audio for the voices: {error}")),
            }
        })
        .await
        .map_err(|error| error.to_string())?;
        if let Err(error) = made {
            let _ = std::fs::remove_file(&audio);
            return Err(error);
        }
        let named = format!("edit/transcribe/{}.ogg", crate::transcribe::uuid());
        let sent = app.cloud.upload_file(&audio, &named, None, None).await;
        let _ = std::fs::remove_file(&audio);
        sent.map_err(|error| error.to_string())?;
        key = Some(named);
    }
    let key = key.unwrap_or_default();
    let turns = of_key(app, &key, keep).await?;
    let _ = write_atomic(
        keep,
        json!({ "file": source, "model": MODEL, "turns": turns_json(&turns) })
            .to_string()
            .as_bytes(),
    );
    Ok(turns)
}

/// Gives each word the voice pyannote heard over most of it (the nearest turn within a second when none covers it,
/// else the nearer word's), replacing whatever voices it had.
pub fn label(words: &mut [Word], turns: &[Turn]) {
    let mut voice: Vec<Option<String>> = Vec::with_capacity(words.len());
    let mut from = 0;
    for word in words.iter() {
        while turns
            .get(from)
            .is_some_and(|turn| turn.end < word.start - 1.0)
        {
            from += 1;
        }
        let mut said: Vec<(String, f64)> = Vec::new();
        let mut near: Option<(f64, &str)> = None;
        for turn in turns
            .iter()
            .skip(from)
            .take_while(|turn| turn.start <= word.end + 1.0)
        {
            let overlap = turn.end.min(word.end) - turn.start.max(word.start);
            if overlap > 0.0 {
                match said
                    .iter_mut()
                    .find(|(speaker, _)| *speaker == turn.speaker)
                {
                    Some((_, total)) => *total += overlap,
                    None => said.push((turn.speaker.clone(), overlap)),
                }
            }
            let gap = (turn.start - word.end).max(word.start - turn.end).max(0.0);
            if near.is_none_or(|(best, _)| gap < best) {
                near = Some((gap, &turn.speaker));
            }
        }
        said.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        voice.push(match said.first() {
            Some((speaker, _)) => Some(speaker.clone()),
            None => near
                .filter(|(gap, _)| *gap <= 1.0)
                .map(|(_, speaker)| speaker.to_owned()),
        });
    }
    // (start, end, voice) of each word, so the fill below reads a copy while it writes the words.
    let heard: Vec<(f64, f64, Option<String>)> = words
        .iter()
        .zip(&voice)
        .map(|(word, voice)| (word.start, word.end, voice.clone()))
        .collect();
    for (index, word) in words.iter_mut().enumerate() {
        let Some((start, end, own)) = heard.get(index) else {
            continue;
        };
        if own.is_some() {
            word.speaker.clone_from(own);
            continue;
        }
        let before = heard
            .iter()
            .take(index)
            .rev()
            .find(|(_, _, voice)| voice.is_some());
        let after = heard
            .iter()
            .skip(index + 1)
            .find(|(_, _, voice)| voice.is_some());
        let gap_before = before.map_or(f64::INFINITY, |(_, other_end, _)| start - other_end);
        let gap_after = after.map_or(f64::INFINITY, |(other_start, _, _)| other_start - end);
        let chosen = if gap_after < gap_before {
            after
        } else {
            before
        };
        word.speaker = chosen.and_then(|(_, _, voice)| voice.clone());
    }
}

/// A whole recording's voices, or None when pyannote can't hear it, then remembered for a day so its excerpts each
/// take their own audio's voices instead of asking again and again.
async fn whole_recording(app: &App, key: &str) -> Option<Vec<Turn>> {
    let hash = crate::effects::hex(&Sha256::digest(key.as_bytes()));
    let keep = app
        .store
        .cache_dir()
        .join("voices")
        .join(format!("{}.json", hash.get(..32).unwrap_or(&hash)));
    let failed = crate::transcribe::with_extension(&keep, "json.failed");
    if let Some(at) = std::fs::read_to_string(&failed)
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok())
    {
        if now_ms().saturating_sub(at) < 24 * 3_600_000 {
            return None;
        }
    }
    match of_key(app, key, &keep).await {
        Ok(turns) => Some(turns),
        Err(error) => {
            diag::warn(
                "voices",
                &format!("{key}: its whole recording's voices: {error}; each excerpt is heard on its own"),
            );
            if let Some(parent) = keep.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = write_atomic(&failed, now_ms().to_string().as_bytes());
            None
        }
    }
}

/// A cloud source's whole recording and where an excerpt of it starts and ends (seconds), when it has one.
async fn recording_of(app: &App, source: &str) -> Option<(String, f64, f64)> {
    let (base, span) = match source.split_once('#') {
        Some((base, span)) => (base, Some(span)),
        None => (source, None),
    };
    let (start, end) = match span {
        None => (0.0, f64::INFINITY),
        Some(span) => {
            let (from, to) = span.split_once('-')?;
            (
                from.parse::<f64>().ok()? / 1000.0,
                to.parse::<f64>().ok()? / 1000.0,
            )
        }
    };
    let record = crate::cloud_media::get_record(app, base).await.ok()?;
    let key = crate::cloud_media::ready_original(record.as_ref())?;
    Some((key, start, end))
}

/// Gives the transcript at `target` pyannote's voices, when the flag is on and it hasn't them yet (or `force`): a
/// cloud recording's (heard whole and cut to the excerpt), else the file's own. Its old names go (the watch and the
/// speakers name the new voices). True when it changed. Never fails: without them, its voices stay.
pub async fn revoice(
    app: &Arc<App>,
    source: &str,
    target: &Path,
    cloud_source: Option<&str>,
    force: bool,
) -> bool {
    if !on(app).await {
        return false;
    }
    let Some(transcript) = Transcript::read(target) else {
        return false;
    };
    if (transcript.voices.as_deref() == Some(MODEL) && !force) || transcript.words.is_empty() {
        return false;
    }
    let began = std::time::Instant::now();
    let recording = match cloud_source {
        Some(cloud) => recording_of(app, cloud).await,
        None => None,
    };
    let whole = match &recording {
        Some((key, _, _)) => whole_recording(app, key).await,
        None => None,
    };
    let (turns, from) = match (&recording, whole) {
        (Some((_, start, end)), Some(whole)) => (
            whole
                .into_iter()
                .filter(|turn| turn.end > *start && turn.start < *end)
                .map(|turn| Turn {
                    start: (turn.start - start).max(0.0),
                    end: turn.end.min(*end) - start,
                    speaker: turn.speaker,
                })
                .collect::<Vec<_>>(),
            "its whole recording",
        ),
        _ => {
            let keep = crate::transcribe::with_extension(target, "json.voices.json");
            match of_file(app, source, &keep).await {
                Ok(turns) => (turns, "its own audio"),
                Err(error) => {
                    diag::warn(
                        "voices",
                        &format!(
                            "{source}: pyannote's voices: {error}; its voices stay as they were"
                        ),
                    );
                    return false;
                }
            }
        }
    };
    let cameras = crate::cameras::read(app, source).await;
    // Read again: nothing written meanwhile is lost.
    let Some(mut now) = Transcript::read(target) else {
        return false;
    };
    label(&mut now.words, &turns);
    now.voices = Some(MODEL.to_owned());
    now.speakers.clear();
    now.roles.clear();
    now.colors.clear();
    now.looks.clear();
    now.cameras.clear();
    if let Some(cameras) = cameras {
        crate::cameras::apply(&mut now, &cameras);
    }
    if let Err(error) = write_atomic(target, now.serialize().as_bytes()) {
        diag::warn("voices", &format!("{source}: keeping its voices: {error}"));
        return false;
    }
    let mut heard: Vec<&str> = now
        .words
        .iter()
        .filter_map(|word| word.speaker.as_deref())
        .collect();
    heard.sort_unstable();
    heard.dedup();
    #[allow(clippy::cast_possible_truncation)]
    let took = began.elapsed().as_millis() as u64;
    log::line(&format!(
        "{}: {} gave its {} voices, from {from}, in {}; Scribe's words stay",
        cloud_source.map_or_else(|| log::label_of(source), log::name_of),
        log::said(Some(MODEL)),
        heard.len(),
        log::took(took)
    ));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(start: f64, end: f64) -> Word {
        Word::new("w", start, end)
    }

    #[test]
    fn pyannotes_names_are_edits() {
        assert_eq!(voice_id("SPEAKER_01"), "speaker_1");
        assert_eq!(voice_id("SPEAKER_10"), "speaker_10");
        assert_eq!(voice_id("Alice B"), "speaker_alice_b");
    }

    #[test]
    fn each_word_takes_the_voice_heard_over_most_of_it() {
        let turns = vec![
            Turn {
                start: 0.0,
                end: 1.0,
                speaker: "speaker_0".into(),
            },
            Turn {
                start: 1.0,
                end: 3.0,
                speaker: "speaker_1".into(),
            },
        ];
        let mut words = vec![
            word(0.1, 0.5),
            word(0.8, 1.6),
            word(5.0, 5.2),
            word(9.0, 9.5),
        ];
        label(&mut words, &turns);
        assert_eq!(words[0].speaker.as_deref(), Some("speaker_0"));
        assert_eq!(words[1].speaker.as_deref(), Some("speaker_1"));
        // Far from every turn: the nearer labelled word's.
        assert_eq!(words[2].speaker.as_deref(), Some("speaker_1"));
        assert_eq!(words[3].speaker.as_deref(), Some("speaker_1"));
    }
}
