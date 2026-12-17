//! Voice-over projects (voice.ts): a script of lines, each spoken by an ElevenLabs voice through Edit's relay
//! (`/v1/speech`), kept as takes to listen to and choose between. Each lives in `<home>/voice/<id>/` (project.json,
//! takes/<take>.mp3), written as the Bun server writes it, so either server reads the other's.
//!
//! Line edits are matched by stable IDs, so a reorder keeps its chosen takes. The
//! saved project is replaced before any audio it no longer references is removed.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::files::{now_ms, write_atomic};
use crate::{diag, App};

/// The team's narration voice: new voice-overs start with it.
pub const HOUSE_VOICE: &str = crate::channels::HOUSE_VOICE;
const MAX_LINE_CHARS: usize = 5000;
/// Times a line is asked for again after the relay couldn't be reached.
const SPEAK_RETRIES: u32 = 2;

fn default_model() -> String {
    "eleven_v4".to_owned()
}
const fn half() -> f32 {
    0.5
}
const fn similarity() -> f32 {
    0.75
}
const fn yes() -> bool {
    true
}
const fn one() -> f32 {
    1.0
}

/// How a voice speaks (ElevenLabs' voice settings, plus which voice and model).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct VoiceSettings {
    #[serde(default)]
    pub voice_id: Option<String>,
    #[serde(default)]
    pub voice_name: Option<String>,
    #[serde(default = "default_model")]
    pub model_id: String,
    #[serde(default = "half")]
    pub stability: f32,
    #[serde(default = "similarity")]
    pub similarity_boost: f32,
    #[serde(default)]
    pub style: f32,
    #[serde(default = "yes")]
    pub use_speaker_boost: bool,
    #[serde(default = "one")]
    pub speed: f32,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self {
            voice_id: Some(HOUSE_VOICE.to_owned()),
            voice_name: None,
            model_id: default_model(),
            stability: 0.5,
            similarity_boost: 0.75,
            style: 0.0,
            use_speaker_boost: true,
            // Quicker than the voice's own pace (the team's call: 1.1 on Oct 16, then "slightly faster, maybe 5%").
            speed: 1.15,
        }
    }
}

/// One recording of a line.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Take {
    pub id: String,
    pub created_ms: u64,
    /// The words as they were when it was made (the line may have changed since).
    pub text: String,
    pub settings: VoiceSettings,
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default)]
    pub characters: u64,
    /// ElevenLabs' id for the request that made it: the next line's take can follow on from it (request stitching).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Line {
    pub id: String,
    #[serde(default)]
    pub text: String,
    /// Where it came from ("Cut-in 3"), when imported from a video project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default)]
    pub takes: Vec<Take>,
    /// The take to use.
    #[serde(default)]
    pub chosen: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct VoiceProject {
    pub id: String,
    pub name: String,
    pub created_ms: u64,
    pub modified_ms: u64,
    #[serde(default)]
    pub voice: VoiceSettings,
    /// The video project its lines came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default)]
    pub lines: Vec<Line>,
    #[serde(default)]
    pub next_id: u64,
}

/// A video project's voice-over speaks in `voice_id` from now on (takes already made keep theirs). Whether it changed.
pub fn speak_in(project: &mut VoiceProject, voice_id: &str) -> bool {
    if project.voice.voice_id.as_deref() == Some(voice_id) {
        return false;
    }
    project.voice.voice_id = Some(voice_id.to_owned());
    project.voice.voice_name = None;
    true
}

#[derive(Deserialize)]
struct Changes {
    name: String,
    voice: VoiceSettings,
    lines: Vec<LineChange>,
}

#[derive(Deserialize)]
struct LineChange {
    id: Option<String>,
    text: String,
    label: Option<String>,
    chosen: Option<String>,
}

// Protect short read/modify/write operations across Voices instances. Never
// hold this lock during a relay request or while decoding sound.
static EDIT: Mutex<()> = Mutex::new(());

/// The voice-overs kept under a home.
pub struct Voices {
    home: PathBuf,
}

/// The account's voices, as the relay last listed them, for ten minutes.
static LISTING: LazyLock<Mutex<Option<(Instant, Value)>>> = LazyLock::new(Mutex::default);

/// Tests: how long a line waits before it's asked for again.
static AGAIN: LazyLock<Mutex<Duration>> = LazyLock::new(|| Mutex::new(Duration::from_secs(2)));

pub fn set_retry_wait(wait: Duration) {
    *AGAIN.lock() = wait;
}

impl Voices {
    pub fn of(app: &App) -> Self {
        Self::new(app.store.home())
    }

    pub fn new(home: &Path) -> Self {
        Self {
            home: home.join("voice"),
        }
    }

    fn dir(&self, id: &str) -> Result<PathBuf, String> {
        if !crate::store::valid_id(id) {
            return Err("no such voice-over".to_owned());
        }
        Ok(self.home.join(id))
    }

    pub fn take_path(&self, id: &str, take: &str) -> Result<PathBuf, String> {
        if !crate::store::valid_id(take) {
            return Err("no such take".to_owned());
        }
        Ok(self.dir(id)?.join("takes").join(format!("{take}.mp3")))
    }

    pub fn get(&self, id: &str) -> Result<VoiceProject, String> {
        let path = self.dir(id)?.join("project.json");
        let text = std::fs::read_to_string(&path).map_err(|_| "no such voice-over".to_owned())?;
        serde_json::from_str(&text)
            .map_err(|error| format!("{} can't be read: {error}", path.display()))
    }

    /// Writes a voice-over, stamping it modified now.
    pub fn save(&self, project: &mut VoiceProject) -> Result<(), String> {
        project.modified_ms = now_ms();
        let dir = self.dir(&project.id)?;
        std::fs::create_dir_all(dir.join("takes")).map_err(|error| error.to_string())?;
        let text = serde_json::to_vec_pretty(project).map_err(|error| error.to_string())?;
        write_atomic(&dir.join("project.json"), &text).map_err(|error| error.to_string())
    }

    /// Every voice-over, the most recently changed first.
    pub fn list(&self) -> Vec<VoiceProject> {
        let mut out: Vec<VoiceProject> = std::fs::read_dir(&self.home)
            .map(|names| {
                names
                    .flatten()
                    .filter_map(|entry| self.get(&entry.file_name().to_string_lossy()).ok())
                    .collect()
            })
            .unwrap_or_default();
        out.sort_by_key(|project| std::cmp::Reverse(project.modified_ms));
        out
    }

    /// A new voice-over; with `lines`, one line each (e.g. a video project's cut-ins).
    pub fn create(
        &self,
        name: &str,
        source: Option<&str>,
        lines: &[(String, Option<String>)],
        voice_id: Option<&str>,
    ) -> Result<VoiceProject, String> {
        let _edit = EDIT.lock();
        let now = now_ms();
        let mut voice = VoiceSettings::default();
        if let Some(voice_id) = voice_id {
            voice.voice_id = Some(voice_id.to_owned());
        }
        let mut project = VoiceProject {
            id: format!("v{now}"),
            name: if name.trim().is_empty() {
                "Untitled voice-over".to_owned()
            } else {
                name.trim().to_owned()
            },
            created_ms: now,
            modified_ms: now,
            voice,
            source: source.map(str::to_owned),
            lines: Vec::new(),
            next_id: 0,
        };
        let empty = [(String::new(), None)];
        for (text, label) in if lines.is_empty() { &empty[..] } else { lines } {
            project.next_id += 1;
            project.lines.push(Line {
                id: format!("l{}", project.next_id),
                text: text.clone(),
                label: label.clone(),
                takes: Vec::new(),
                chosen: None,
            });
        }
        while self.dir(&project.id)?.exists() {
            project.id = format!("v{now}-{}", project.next_id);
            project.next_id += 1;
        }
        self.save(&mut project)?;
        diag::info(
            "voice",
            &format!(
                "created voice-over {} ({} lines)",
                project.name,
                project.lines.len()
            ),
        );
        Ok(project)
    }

    /// Apply a voice-over edit. A supplied take must belong to that line.
    pub fn update(&self, id: &str, changes: Value) -> Result<VoiceProject, String> {
        let changes: Changes = serde_json::from_value(changes).map_err(|e| e.to_string())?;
        let _edit = EDIT.lock();
        let mut project = self.get(id)?;
        if !changes.name.trim().is_empty() {
            project.name = changes.name.trim().to_owned();
        }
        let mut voice = changes.voice;
        voice.stability = voice.stability.clamp(0., 1.);
        voice.similarity_boost = voice.similarity_boost.clamp(0., 1.);
        voice.style = voice.style.clamp(0., 1.);
        voice.speed = voice.speed.clamp(0.7, 1.2);
        project.voice = voice;
        let mut old = std::mem::take(&mut project.lines);
        // Older projects may not yet have the counter.
        for line in &old {
            if let Some(n) = line
                .id
                .strip_prefix('l')
                .and_then(|n| n.parse::<u64>().ok())
            {
                project.next_id = project.next_id.max(n);
            }
        }
        for change in changes.lines {
            let found = old
                .iter()
                .position(|line| Some(&line.id) == change.id.as_ref());
            let mut line = if let Some(at) = found {
                old.swap_remove(at)
            } else {
                project.next_id = project.next_id.checked_add(1).ok_or("too many lines")?;
                Line {
                    id: format!("l{}", project.next_id),
                    text: String::new(),
                    label: None,
                    takes: vec![],
                    chosen: None,
                }
            };
            line.text = within_line(&change.text);
            line.label = change.label;
            line.chosen = change
                .chosen
                .filter(|chosen| line.takes.iter().any(|take| &take.id == chosen));
            project.lines.push(line);
        }
        self.save(&mut project)?;
        for take in old.into_iter().flat_map(|line| line.takes) {
            self.remove_unused(&project, &take.id)?;
        }
        Ok(project)
    }

    fn remove_unused(&self, project: &VoiceProject, take: &str) -> Result<(), String> {
        if project
            .lines
            .iter()
            .flat_map(|line| &line.takes)
            .any(|one| one.id == take)
        {
            return Ok(());
        }
        match std::fs::remove_file(self.take_path(&project.id, take)?) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }

    pub fn delete_take(&self, id: &str, line_id: &str, take: &str) -> Result<VoiceProject, String> {
        let _edit = EDIT.lock();
        let mut project = self.get(id)?;
        let line = project
            .lines
            .iter_mut()
            .find(|line| line.id == line_id)
            .ok_or("no such line")?;
        let at = line
            .takes
            .iter()
            .position(|own| own.id == take)
            .ok_or("no such take")?;
        line.takes.remove(at);
        if line.chosen.as_deref() == Some(take) {
            line.chosen = line.takes.last().map(|one| one.id.clone());
        }
        self.save(&mut project)?;
        self.remove_unused(&project, take)?;
        Ok(project)
    }

    /// Keep a voice-over aside so an accidental deletion is recoverable.
    pub fn delete(&self, id: &str) -> Result<(), String> {
        let _edit = EDIT.lock();
        self.get(id)?;
        let bin = self.home.join("deleted");
        std::fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
        std::fs::rename(self.dir(id)?, bin.join(format!("{id}-{}", now_ms())))
            .map_err(|e| e.to_string())
    }

    pub fn chosen_takes(&self, id: &str) -> Result<Vec<(usize, Option<String>, PathBuf)>, String> {
        Ok(self
            .get(id)?
            .lines
            .into_iter()
            .enumerate()
            .filter_map(|(n, line)| {
                let take = line.chosen?;
                let path = self.take_path(id, &take).ok()?;
                path.is_file().then_some((n + 1, line.label, path))
            })
            .collect())
    }

    /// Combine chosen takes in line order. Concat reads relative paths made
    /// only from valid take IDs, independent of quotes in the home directory.
    pub async fn full(&self, id: &str) -> Result<PathBuf, String> {
        let takes = self.chosen_takes(id)?;
        if takes.is_empty() {
            return Err("No lines have been spoken yet.".into());
        }
        let dir = self.dir(id)?;
        tokio::task::spawn_blocking(move || {
            use std::io::Write;
            let mut list = tempfile::NamedTempFile::new_in(&dir).map_err(|e| e.to_string())?;
            for (_, _, path) in takes {
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .ok_or("no such take")?;
                writeln!(list, "file 'takes/{name}'").map_err(|e| e.to_string())?;
            }
            let tmp = tempfile::NamedTempFile::new_in(&dir).map_err(|e| e.to_string())?;
            let done = crate::process::run(
                &[
                    edit_engine::util::ffmpeg().to_string_lossy().into_owned(),
                    "-v".into(),
                    "error".into(),
                    "-nostdin".into(),
                    "-y".into(),
                    "-f".into(),
                    "concat".into(),
                    "-i".into(),
                    list.path().to_string_lossy().into_owned(),
                    "-c:a".into(),
                    "libmp3lame".into(),
                    "-b:a".into(),
                    "192k".into(),
                    "-f".into(),
                    "mp3".into(),
                    tmp.path().to_string_lossy().into_owned(),
                ],
                Duration::from_secs(3600),
            )
            .map_err(|e| e.to_string())?;
            if !done.status.success() {
                return Err(crate::process::last_line(
                    &done.stderr_text(),
                    "Could not join voice-over takes",
                ));
            }
            let output = dir.join("full.mp3");
            tmp.persist(&output).map_err(|e| e.to_string())?;
            Ok(output)
        })
        .await
        .map_err(|e| e.to_string())?
    }

    /// Speaks a line with the project's voice: a new take, chosen.
    pub async fn generate(
        &self,
        app: &App,
        id: &str,
        line_id: &str,
    ) -> Result<VoiceProject, String> {
        let project = self.get(id)?;
        let index = project
            .lines
            .iter()
            .position(|line| line.id == line_id)
            .ok_or_else(|| "no such line".to_owned())?;
        let settings = project.voice.clone();
        let voice = settings
            .voice_id
            .clone()
            .ok_or_else(|| "Choose a voice first.".to_owned())?;
        let text = project
            .lines
            .get(index)
            .map(|line| line.text.trim().to_owned())
            .unwrap_or_default();
        if text.is_empty() {
            return Err("This line has no words yet.".to_owned());
        }
        // The lines around it, so the delivery flows from one into the next.
        let neighbour = |at: Option<usize>| {
            at.and_then(|at| project.lines.get(at))
                .map(|line| line.text.trim().to_owned())
                .filter(|words| !words.is_empty())
        };
        // The take chosen for the line before, if made with this model and voice: this line carries on from it.
        let previous = index
            .checked_sub(1)
            .and_then(|at| project.lines.get(at))
            .and_then(|before| {
                before
                    .takes
                    .iter()
                    .find(|take| Some(&take.id) == before.chosen.as_ref())
            })
            .filter(|take| {
                take.settings.model_id == settings.model_id
                    && take.settings.voice_id == settings.voice_id
            })
            .and_then(|take| take.request_id.clone())
            .map(|request| vec![request]);
        let body = json!({
            "model_id": settings.model_id,
            "next_text": neighbour(Some(index + 1)),
            "output_format": "mp3_44100_128",
            "previous_request_ids": previous,
            "previous_text": neighbour(index.checked_sub(1)),
            "text": text,
            "voice_id": voice,
            "voice_settings": {
                "similarity_boost": settings.similarity_boost,
                "speed": settings.speed,
                "stability": settings.stability,
                "style": settings.style,
                "use_speaker_boost": settings.use_speaker_boost,
            },
        });
        // Distinct files even when two lines start within the same millisecond.
        static LAST: Mutex<u64> = Mutex::new(0);
        let take_id = {
            let mut last = LAST.lock();
            *last = now_ms().max(last.saturating_add(1));
            format!("t{}", *last)
        };
        let path = self.take_path(id, &take_id)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let began = Instant::now();
        let request_id = speak(app, &body, &path).await?;
        diag::info(
            "voice",
            &format!(
                "voice: generate a line: {} line {} in {} ms",
                project.name,
                index + 1,
                began.elapsed().as_millis()
            ),
        );
        let duration = {
            let path = path.clone();
            tokio::task::spawn_blocking(move || edit_engine::media::probe(&path).ok())
                .await
                .ok()
                .flatten()
                .map(|probe| probe.duration)
        };
        // Read again: the words or other lines may have changed while it spoke.
        let _edit = EDIT.lock();
        let mut now = self.get(id)?;
        let Some(spoken) = now.lines.iter_mut().find(|line| line.id == line_id) else {
            let _ = std::fs::remove_file(&path);
            return Err("The line was deleted while it was being spoken.".to_owned());
        };
        spoken.takes.push(Take {
            id: take_id.clone(),
            created_ms: now_ms(),
            characters: text.chars().count() as u64,
            text,
            settings,
            duration,
            request_id,
        });
        spoken.chosen = Some(take_id);
        self.save(&mut now)?;
        Ok(now)
    }

    /// The account's voices (from the relay), kept for ten minutes.
    pub async fn voices(app: &App, refresh: bool) -> Result<Value, String> {
        if !refresh {
            if let Some((at, listing)) = LISTING.lock().as_ref() {
                if at.elapsed() < Duration::from_secs(600) {
                    return Ok(listing.clone());
                }
            }
        }
        let listing = app
            .relay
            .json(
                Method::GET,
                "/v1/voices",
                None,
                "voices",
                Duration::from_secs(300),
            )
            .await
            .map_err(|error| error.message().to_owned())?;
        *LISTING.lock() = Some((Instant::now(), listing.clone()));
        Ok(listing)
    }
}

/// Sends `body` to the relay's /v1/speech and writes the audio to `path`: ElevenLabs' request id, for stitching the
/// next line onto it. Paid until the take is in place.
async fn speak(app: &App, body: &Value, path: &Path) -> Result<Option<String>, String> {
    let _paid = crate::paid::enter().await;
    let partial = crate::transcribe::with_extension(path, "partial");
    let mut attempt = 0;
    let answer = loop {
        match app
            .relay
            .ask(
                Method::POST,
                "/v1/speech",
                Some(body),
                Duration::from_secs(300),
                None,
            )
            .await
        {
            Ok(answer) => break answer,
            Err(error) => {
                // A connection dropped part way is tried again, twice, before the line fails.
                if attempt >= SPEAK_RETRIES
                    || !error.message().starts_with(crate::relay::UNREACHABLE)
                {
                    return Err(error.message().to_owned());
                }
                diag::warn(
                    "voice",
                    &format!("speaking a line: {}; trying again", error.message()),
                );
                attempt += 1;
                let wait = *AGAIN.lock() * attempt;
                tokio::time::sleep(wait).await;
            }
        }
    };
    if answer.status != 200 {
        return Err(crate::relay::failure(answer.status, &answer.body, "voices"));
    }
    let written =
        std::fs::write(&partial, &answer.body).and_then(|()| std::fs::rename(&partial, path));
    if let Err(error) = written {
        let _ = std::fs::remove_file(&partial);
        return Err(error.to_string());
    }
    Ok(answer
        .header("x-request-id")
        .map(str::trim)
        .filter(|request| !request.is_empty())
        .map(str::to_owned))
}

/// Keeps `text` to what ElevenLabs takes in one line.
pub fn within_line(text: &str) -> String {
    text.chars().take(MAX_LINE_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reordered_lines_keep_only_their_own_takes() {
        let dir = tempfile::tempdir().unwrap();
        let voices = Voices::new(dir.path());
        let mut project = voices
            .create(
                "test",
                None,
                &[("One".into(), None), ("Two".into(), None)],
                None,
            )
            .unwrap();
        let id = project.id.clone();
        for take in ["t1", "t2"] {
            project.lines[1].takes.push(
                serde_json::from_value(
                    json!({"id":take,"created_ms":0,"text":"Two","settings":{}}),
                )
                .unwrap(),
            );
            std::fs::write(voices.take_path(&id, take).unwrap(), "mp3").unwrap();
        }
        voices.save(&mut project).unwrap();
        let updated = voices.update(&id,json!({"name":" New ","voice":{"speed":5},"lines":[{"id":"l2","text":"Two!","chosen":"t2"},{"id":"l1","text":"One","chosen":"t1"},{"text":"Three"}]})).unwrap();
        assert_eq!(updated.name, "New");
        assert_eq!(updated.voice.speed, 1.2);
        assert_eq!(updated.lines[0].chosen.as_deref(), Some("t2"));
        assert_eq!(updated.lines[1].chosen, None);
        assert_eq!(updated.lines[2].id, "l3");
        assert!(voices.delete_take(&id, "l1", "t2").is_err());
        let kept = voices.delete_take(&id, "l2", "t2").unwrap();
        assert_eq!(kept.lines[0].chosen.as_deref(), Some("t1"));
        assert_eq!(voices.chosen_takes(&id).unwrap().len(), 1);
        voices
            .update(
                &id,
                json!({"name":"New","voice":{},"lines":[{"id":"l1","text":"One"}]}),
            )
            .unwrap();
        assert!(!voices.take_path(&id, "t1").unwrap().exists());
        assert!(voices
            .update(&id, json!({"voice":{},"lines":[]}))
            .unwrap_err()
            .contains("missing field `name`"));
        voices.delete(&id).unwrap();
        assert!(voices.list().is_empty());
        assert_eq!(
            std::fs::read_dir(dir.path().join("voice/deleted"))
                .unwrap()
                .count(),
            1
        );
    }

    #[test]
    fn a_voice_over_reads_as_the_bun_server_wrote_it() {
        let read: VoiceProject = serde_json::from_value(json!({
            "id": "v1", "name": "x", "created_ms": 1, "modified_ms": 2,
            "lines": [{"id": "l1", "text": "Hello", "takes": [], "chosen": null}],
        }))
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(read.voice.voice_id.as_deref(), Some(HOUSE_VOICE));
        assert!((read.voice.speed - 1.15).abs() < 1e-6);
        let mut moved = read.clone();
        assert!(speak_in(&mut moved, "other"));
        assert!(!speak_in(&mut moved, "other"));
    }
}
