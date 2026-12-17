//! A script's words (mac_speech.ts, transcription.ts's first hearing): heard on this Mac, free, by Apple's
//! SpeechTranscriber through `edit-speech` (macOS 26 or later; beside this binary, or in the app's Resources), and by
//! Scribe through Edit's relay (transcribe.rs) where it can't be. Apple's transcript is transcribe.rs's,
//! `model: "apple-speech"`, no speakers. One hearing at a time: Apple's recogniser is one process for the whole Mac.
//!
//! The helper is `[edit-speech, file, "--ffmpeg", ffmpeg]`: progress on stderr as `speech: …` lines, and
//! `{words: [{text, start, end}], language?, ms?, seconds?}` on stdout. A helper that says nothing for five minutes,
//! or runs past twice the audio's length (at least ten minutes), is stopped and Scribe hears the file instead.

use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::Value;

use crate::files::write_atomic;
use crate::transcribe::{Transcript, Word};
use crate::{diag, App};

/// Where a hearing is, as the helper says it ("speech: …").
pub type Progress = Arc<dyn Fn(&str) + Send + Sync>;

pub const MODEL: &str = "apple-speech";
const QUIET: Duration = Duration::from_secs(5 * 60);
const LEAST: Duration = Duration::from_secs(10 * 60);

/// The helper in place of the one found beside this binary (tests: a script; `Some(None)`: none, on any system).
static HELPER: Mutex<Option<Option<PathBuf>>> = Mutex::new(None);
/// One hearing at a time.
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Sets the helper (tests).
pub fn use_helper(path: Option<PathBuf>) {
    *HELPER.lock() = Some(path);
}

fn darwin_26() -> bool {
    cfg!(target_os = "macos")
        && crate::process::output_of(&["uname", "-r"], Duration::from_secs(5))
            .and_then(|release| {
                release
                    .split('.')
                    .next()
                    .and_then(|major| major.trim().parse::<u32>().ok())
            })
            .is_some_and(|major| major >= 25)
}

/// The helper's path, when this Mac hears on device.
pub fn helper() -> Option<PathBuf> {
    if let Some(given) = HELPER.lock().clone() {
        return given;
    }
    if !darwin_26() {
        return None;
    }
    let beside = std::env::current_exe().ok()?.canonicalize().ok()?;
    let dir = beside.parent()?;
    [
        dir.join("edit-speech"),
        dir.join("../Resources/edit-speech"),
    ]
    .into_iter()
    .find(|path| path.is_file())
}

/// Human-facing model installation progress from edit-speech.
pub(super) fn apple_stage(said: &str) -> Option<String> {
    match said {
        "downloading the en-US model" => {
            Some("Downloading Apple's speech model, once for this Mac.".into())
        }
        "model installed" => Some("Transcribing.".into()),
        _ => {
            let pct = said.strip_prefix("model ")?.strip_suffix('%')?;
            if pct.is_empty() || !pct.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            Some(format!(
                "Downloading Apple's speech model, once for this Mac: {pct}%."
            ))
        }
    }
}

struct Cancel(Arc<AtomicBool>);
impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Hears `file` with Apple's recogniser and writes its transcript to `target`; the helper's reason when it can't.
pub async fn hear(
    file: &Path,
    target: &Path,
    length_ms: f64,
    on_progress: Option<Progress>,
) -> Result<Transcript, String> {
    let path = helper().ok_or("on-device speech needs macOS 26 or later and edit-speech")?;
    // The blocking worker retains the turn until the helper really exits.
    // Dropping this future stops that worker even after spawn_blocking starts.
    let turn = TURN.lock().await;
    let cancel = Cancel(Arc::new(AtomicBool::new(false)));
    let stop = Arc::clone(&cancel.0);
    let (file, target) = (file.to_path_buf(), target.to_path_buf());
    tokio::task::spawn_blocking(move || {
        let _turn = turn;
        run(&path, &file, &target, length_ms, on_progress, &stop)
    })
    .await
    .map_err(|error| error.to_string())?
}

fn run(
    path: &Path,
    file: &Path,
    target: &Path,
    length_ms: f64,
    on_progress: Option<Progress>,
    stop: &AtomicBool,
) -> Result<Transcript, String> {
    if stop.load(Ordering::Acquire) {
        return Err("Stopped.".into());
    }
    let argv = vec![
        path.to_string_lossy().into_owned(),
        file.to_string_lossy().into_owned(),
        "--ffmpeg".to_owned(),
        crate::config::tool("ffmpeg").to_string_lossy().into_owned(),
    ];
    let mut command = crate::process::Group::command(&argv).map_err(|error| error.to_string())?;
    command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child =
        crate::process::Group::spawn(command).map_err(|error| format!("edit-speech: {error}"))?;
    let stdout = child.child().stdout.take();
    let stderr = child.child().stderr.take();
    let said_at = Arc::new(Mutex::new(Instant::now()));
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let reader = {
        let (said_at, lines) = (Arc::clone(&said_at), Arc::clone(&lines));
        std::thread::spawn(move || {
            let Some(stderr) = stderr else {
                return;
            };
            for line in std::io::BufReader::new(stderr)
                .lines()
                .map_while(Result::ok)
            {
                let line = line.trim().to_owned();
                if line.is_empty() {
                    continue;
                }
                if let Some(progress) = line.strip_prefix("speech: ") {
                    *said_at.lock() = Instant::now();
                    if let Some(report) = &on_progress {
                        report(progress);
                    }
                }
                lines.lock().push(line);
            }
        })
    };
    let output = std::thread::spawn(move || {
        let mut out = String::new();
        if let Some(mut stdout) = stdout {
            let _ = stdout.read_to_string(&mut out);
        }
        out
    });
    let cap = if length_ms > 0.0 {
        LEAST.max(Duration::from_millis((length_ms * 2.0) as u64))
    } else {
        Duration::MAX
    };
    let mut last = Instant::now();
    let mut awake = Duration::ZERO;
    let status = loop {
        if stop.load(Ordering::Acquire) {
            child.kill();
            return Err("Stopped.".into());
        }
        let now = Instant::now();
        let elapsed = now.duration_since(last);
        last = now;
        if elapsed > Duration::from_secs(10) {
            *said_at.lock() = now;
        } else {
            awake += elapsed;
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if said_at.lock().elapsed() >= QUIET {
                    child.kill();
                    return Err("Apple's recogniser said nothing for 5 minutes".to_owned());
                }
                if awake >= cap {
                    child.kill();
                    return Err(format!(
                        "Apple's recogniser took more than {} minutes",
                        cap.as_secs() / 60
                    ));
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(error) => return Err(error.to_string()),
        }
    };
    let out = output.join().unwrap_or_default();
    let _ = reader.join();
    if !status.success() {
        let said = lines.lock().clone();
        let reason = said
            .iter()
            .rev()
            .find(|line| !line.starts_with("speech: "))
            .or_else(|| said.last())
            .cloned();
        return Err(
            reason.unwrap_or_else(|| format!("edit-speech exited {}", status.code().unwrap_or(-1)))
        );
    }
    let heard: Value = serde_json::from_str(&out).map_err(|_| {
        format!(
            "edit-speech's answer wasn't JSON: {}",
            out.chars().take(200).collect::<String>()
        )
    })?;
    let words: Vec<Word> = heard
        .get("words")
        .and_then(Value::as_array)
        .ok_or("edit-speech's answer had no words")?
        .iter()
        .filter_map(|word| {
            let text = word.get("text")?.as_str().filter(|text| !text.is_empty())?;
            let start = word.get("start")?.as_f64().filter(|at| at.is_finite())?;
            let end = word.get("end")?.as_f64().filter(|at| at.is_finite())?;
            Some(Word::new(text, start, end.max(start)))
        })
        .collect();
    let transcript = Transcript {
        model: MODEL.to_owned(),
        language: Some(
            heard
                .get("language")
                .and_then(Value::as_str)
                .unwrap_or("en-US")
                .to_owned(),
        ),
        words,
        ..Transcript::default()
    };
    if let Some(parent) = target.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if stop.load(Ordering::Acquire) {
        return Err("Stopped.".into());
    }
    write_atomic(target, transcript.serialize().as_bytes()).map_err(|error| error.to_string())?;
    diag::info(
        "speech",
        &format!(
            "{}: {} words in {:.1} s",
            file.display(),
            transcript.words.len(),
            heard.get("ms").and_then(Value::as_f64).unwrap_or(0.0) / 1000.0
        ),
    );
    Ok(transcript)
}

/// A file's words: Apple's where this Mac hears on device, else Scribe's; kept at `target`.
pub async fn transcribe(
    app: &App,
    file: &Path,
    target: &Path,
    length_ms: f64,
    on_progress: Option<Progress>,
) -> Result<Transcript, String> {
    transcribe_with(app, file, target, length_ms, on_progress, None).await
}

async fn transcribe_with(
    app: &App,
    file: &Path,
    target: &Path,
    length_ms: f64,
    on_progress: Option<Progress>,
    case: Option<(&Path, &Value)>,
) -> Result<Transcript, String> {
    if helper().is_some() {
        match hear(file, target, length_ms, on_progress).await {
            Ok(transcript) => return Ok(transcript),
            Err(error) => diag::warn(
                "speech",
                &format!(
                    "{}: Apple's recogniser couldn't hear it ({error}), so Scribe does",
                    file.display()
                ),
            ),
        }
    }
    let names = match case {
        Some((dir, script)) => super::turns::names_of(app, dir, script).await,
        None => Vec::new(),
    };
    crate::transcribe::transcribe_file(app, &file.to_string_lossy(), target, &names, false)
        .await
        .map_err(|error| error.message().to_owned())?;
    Transcript::read(target).ok_or_else(|| "Scribe's transcript couldn't be read.".to_owned())
}

/// A recording can change position between retries. Reuse a hearing only
/// for the same source. Never promote partial analysis or captions to Scribe.
pub(super) async fn first_words(
    app: &App,
    file: &Path,
    folder: &Path,
    url: &str,
    length: f64,
    case: (&Path, &Value),
    progress: Progress,
) -> Result<Transcript, String> {
    let video = super::sources::video_id(url);
    let source = video
        .as_ref()
        .map(|id| format!("youtube:{id}"))
        .or_else(|| {
            super::imports::drive_of(url)
                .ok()
                .and_then(|(folder, id)| (!folder).then(|| format!("drive:{id}")))
        });
    let target = folder.join("transcript.json");
    let Some(source) = source else {
        return transcribe_with(app, file, &target, length, Some(progress), Some(case)).await;
    };
    std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    let marker = folder.join("source.txt");
    let captions = folder.join("captions.json");
    let partial = folder.join("partial.json");
    if let Ok(saved) = std::fs::read_to_string(&marker) {
        let cached = if saved == format!("{source}\ntranscript.json") {
            Some(&target)
        } else if saved == format!("{source}\ncaptions.json") {
            Some(&captions)
        } else if saved == format!("{source}\npartial.json") {
            Some(&partial)
        } else {
            None
        };
        if let Some(heard) = cached
            .and_then(|path| Transcript::read(path))
            .filter(|t| !t.words.is_empty())
        {
            return Ok(heard);
        }
    }
    // Invalidate the marker before replacing either file, even if the task is stopped.
    write_atomic(&marker, b"").map_err(|e| e.to_string())?;
    let finish = |heard: Transcript, path: &Path| -> Result<Transcript, String> {
        write_atomic(
            &marker,
            format!(
                "{source}\n{}",
                path.file_name().unwrap_or_default().to_string_lossy()
            )
            .as_bytes(),
        )
        .map_err(|e| e.to_string())?;
        Ok(heard)
    };
    if app.cloud.enabled() {
        if let Some(prefix) = crate::cloud_media::analysis_prefix(&source) {
            let lookup = crate::cloud_media::shared_words(app, &prefix, folder);
            if let Ok(Some((text, _))) = tokio::time::timeout(Duration::from_secs(10), lookup).await
            {
                if let Some(heard) = serde_json::from_str(&text)
                    .ok()
                    .as_ref()
                    .and_then(Transcript::from_json)
                    .filter(|t| {
                        !t.words.is_empty()
                            && t.heard.as_ref().map_or_else(
                                || t.model.starts_with("scribe"),
                                |spans| !spans.is_empty(),
                            )
                    })
                {
                    let dest = if heard.heard.is_some() {
                        &partial
                    } else {
                        &target
                    };
                    write_atomic(dest, text.as_bytes()).map_err(|e| e.to_string())?;
                    return finish(heard, dest);
                }
            }
        }
    }
    if let Some(id) = video {
        if let Some(words) = crate::ideas::youtube::timed_words(app, &id).await {
            write_atomic(&captions, words.serialize().as_bytes()).map_err(|e| e.to_string())?;
            return finish(words, &captions);
        }
    }
    let heard = transcribe_with(app, file, &target, length, Some(progress), Some(case)).await?;
    finish(heard, &target)
}

/// Stretches already heard exactly in Edit, on the joined script clock.
/// A name counts only when each recording was heard with that hint.
#[derive(Default)]
pub(super) struct Spans {
    times: Vec<[f64; 2]>,
    terms: Vec<String>,
}
impl Spans {
    pub fn whole(&mut self, t: &Transcript, offset: f64, length: f64) {
        self.include(
            &Transcript {
                heard: Some(vec![[0., length / 1000.]]),
                keyterms: t.keyterms.clone(),
                ..Default::default()
            },
            offset,
        );
    }
    pub fn include(&mut self, t: &Transcript, offset: f64) {
        let Some(spans) = &t.heard else { return };
        self.terms = t
            .keyterms
            .iter()
            .filter(|name| {
                self.times.is_empty()
                    || self
                        .terms
                        .iter()
                        .any(|old| old.to_lowercase() == name.to_lowercase())
            })
            .cloned()
            .collect();
        self.times.extend(
            spans
                .iter()
                .filter(|[a, b]| a.is_finite() && b.is_finite() && a < b)
                .map(|[a, b]| [offset + (a * 1000.).round(), offset + (b * 1000.).round()]),
        );
    }
    pub fn save(&self, fields: &mut serde_json::Map<String, Value>) {
        if !self.times.is_empty() {
            fields.insert("exact".into(), serde_json::json!(self.times));
            fields.insert("exactKeyterms".into(), serde_json::json!(self.terms));
        }
    }
}
#[test]
fn shared_hearings_use_joined_times_and_common_hints() {
    let mut kept = Spans::default();
    let mut t = Transcript {
        heard: Some(vec![[1., 2.2]]),
        keyterms: vec!["Amy".into(), "Tom".into()],
        ..Default::default()
    };
    kept.include(&t, 0.);
    t.keyterms = vec!["amy".into()];
    kept.include(&t, 5000.);
    assert_eq!(kept.times, [[1000., 2200.], [6000., 7200.]]);
    assert_eq!(kept.terms, ["amy"]);
}

#[test]
fn apple_download_progress_only_recognizes_model_events() {
    assert_eq!(
        apple_stage("model 38%").as_deref(),
        Some("Downloading Apple's speech model, once for this Mac: 38%.")
    );
    assert_eq!(
        apple_stage("model installed").as_deref(),
        Some("Transcribing.")
    );
    assert_eq!(apple_stage("model pending"), None);
}
