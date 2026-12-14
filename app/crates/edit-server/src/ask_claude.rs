//! Edit's small model questions, asked of Claude through the person's own Claude Code (ai_claude.ts and the plain
//! question path of script/claude.ts): a system prompt, a prompt, the pictures it should look at, and the JSON shape
//! the answer takes. The watch's look at who speaks, the voices named, the speakers seen in the stills, a lesson's
//! clashes, a translation: each asks through `ask`, and gets the answer's text (the structured answer as JSON when a
//! schema was given).
//!
//! The run is `claude -p --output-format json` with the question's model, its system prompt, its schema
//! (`--json-schema`), `--permission-mode dontAsk` and only `Read` of the folder its pictures were put in.
//!
//! Tests never run Claude: `Asks::stand_in` answers in its place (ai_claude.ts `standIn`), per app. The agent's own
//! turns (agent.ts, claude.ts: the plan's limit, usage, the live trace) are the agent panel's (Slice 6b), not here.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::Value;

use crate::{diag, App};

/// The models these questions use (script/claude.ts).
pub const OPUS: &str = "claude-opus-5-5";
pub const SONNET: &str = "claude-sonnet-5-5";

/// One question.
#[derive(Clone, Debug, Default)]
pub struct Question {
    pub model: String,
    pub system: String,
    pub prompt: String,
    /// A structured answer in this shape.
    pub schema: Option<Value>,
    /// Pictures to look at, in order (named in the prompt).
    pub images: Vec<PathBuf>,
    /// low, medium, high, xhigh or max.
    pub effort: Option<String>,
    /// For the log: "Claude sonnet seeing who speaks".
    pub label: String,
    /// How long it may take (40 minutes when none).
    pub timeout: Option<Duration>,
}

impl Question {
    pub fn new(model: &str, system: &str, prompt: impl Into<String>, label: &str) -> Self {
        Self {
            model: model.to_owned(),
            system: system.to_owned(),
            prompt: prompt.into(),
            label: label.to_owned(),
            ..Self::default()
        }
    }

    pub fn with_schema(mut self, schema: Value) -> Self {
        self.schema = Some(schema);
        self
    }

    pub fn with_images(mut self, images: Vec<PathBuf>) -> Self {
        self.images = images;
        self
    }

    pub fn with_effort(mut self, effort: &str) -> Self {
        self.effort = Some(effort.to_owned());
        self
    }
}

/// What answers in Claude's place (tests): the question to its answer's text, or a failure's words.
pub type StandIn = Arc<dyn Fn(&Question) -> Result<String, String> + Send + Sync>;

/// The stand-in, when a test set one, and the questions asked (for tests to read back).
#[derive(Default)]
pub struct Asks {
    stand_in: Mutex<Option<StandIn>>,
    asked: Mutex<Vec<Question>>,
}

impl Asks {
    /// Claude answered by `answer` from now on (tests).
    pub fn stand_in(&self, answer: StandIn) {
        *self.stand_in.lock() = Some(answer);
    }

    /// Every question asked so far (only kept while a stand-in answers).
    pub fn asked(&self) -> Vec<Question> {
        self.asked.lock().clone()
    }
}

/// The user's `claude`: on PATH or where its installers put it (claude.ts `findClaude`).
pub fn find_claude() -> Option<PathBuf> {
    let home = crate::files::user_home();
    let candidates = [
        crate::process::which("claude"),
        Some(home.join(".local/bin/claude")),
        Some(home.join(".claude/local/claude")),
        Some(PathBuf::from("/opt/homebrew/bin/claude")),
        Some(PathBuf::from("/usr/local/bin/claude")),
        Some(home.join(".npm-global/bin/claude")),
    ];
    candidates.into_iter().flatten().find(|path| path.is_file())
}

/// The question's prompt as Claude Code is given it: its pictures copied into a folder it may read, named in order.
fn prompt_with_images(question: &Question, folder: &Path) -> Result<String, String> {
    if question.images.is_empty() {
        return Ok(question.prompt.clone());
    }
    let mut lines = vec![question.prompt.clone(), String::new()];
    for (at, image) in question.images.iter().enumerate() {
        let extension = image.extension().map_or_else(
            || "jpg".to_owned(),
            |one| one.to_string_lossy().into_owned(),
        );
        let copy = folder.join(format!("image-{}.{extension}", at + 1));
        std::fs::copy(image, &copy)
            .map_err(|error| format!("a picture for Claude couldn't be copied: {error}"))?;
        lines.push(format!("[Image {}: {}]", at + 1, copy.display()));
    }
    lines.push(String::new());
    lines.push("Read each image file above (in order) before answering.".to_owned());
    Ok(lines.join("\n"))
}

/// Asks `question` of Claude: the answer's text, or the structured answer as JSON when it had a schema.
pub async fn ask(app: &App, question: Question) -> Result<String, String> {
    let stand_in = app.asks.stand_in.lock().clone();
    if let Some(answer) = stand_in {
        app.asks.asked.lock().push(question.clone());
        return answer(&question);
    }
    let cache = app.store.cache_dir();
    tokio::task::spawn_blocking(move || ask_now(&question, &cache))
        .await
        .map_err(|error| format!("asking Claude crashed ({error}); this is a bug in Edit"))?
}

/// Asks `question` and reads its answer as JSON (the structured answer, or JSON in its words).
pub async fn ask_json(app: &App, question: Question) -> Result<Value, String> {
    let label = question.label.clone();
    let said = ask(app, question).await?;
    extract_json(&said).ok_or_else(|| format!("{label}: Claude's answer wasn't JSON"))
}

/// JSON in an answer's words: the whole of it, else its first object or list (script/claude.ts `extractJson`).
pub fn extract_json(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        return Some(value);
    }
    let unfenced = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|rest| rest.strip_suffix("```"))
        .map(str::trim);
    if let Some(inner) = unfenced {
        if let Ok(value) = serde_json::from_str::<Value>(inner) {
            return Some(value);
        }
    }
    for (open, close) in [('{', '}'), ('[', ']')] {
        if let (Some(from), Some(to)) = (trimmed.find(open), trimmed.rfind(close)) {
            if let Some(inner) = trimmed.get(from..=to) {
                if let Ok(value) = serde_json::from_str::<Value>(inner) {
                    return Some(value);
                }
            }
        }
    }
    None
}

fn ask_now(question: &Question, cache: &Path) -> Result<String, String> {
    let binary = find_claude().ok_or_else(|| {
        "Install Claude Code on this computer (the claude command), then try again.".to_owned()
    })?;
    let folder = crate::effects::Scratch::new(cache, "claude-")
        .map_err(|error| format!("a folder for Claude's question: {error}"))?;
    let prompt = prompt_with_images(question, folder.path())?;
    let mut command = std::process::Command::new(binary);
    command
        .arg("-p")
        .args(["--output-format", "json"])
        .args(["--model", &question.model])
        .args([
            "--system-prompt",
            if question.system.is_empty() {
                "Answer exactly as asked."
            } else {
                &question.system
            },
        ])
        .args(["--permission-mode", "dontAsk"])
        .current_dir(folder.path());
    if question.images.is_empty() {
        command.args(["--tools", ""]);
    } else {
        let read = folder.path().to_string_lossy().into_owned();
        command
            .args(["--tools", "Read"])
            .args([
                "--allowedTools",
                &format!("Read(/{}/**)", read.trim_start_matches('/')),
            ])
            .args(["--add-dir", &read]);
    }
    if let Some(schema) = &question.schema {
        command.args(["--json-schema", &schema.to_string()]);
    }
    if let Some(effort) = &question.effort {
        command.env("CLAUDE_CODE_EFFORT_LEVEL", effort);
    }
    let asked = folder.path().join("prompt.txt");
    std::fs::write(&asked, prompt.as_bytes())
        .map_err(|error| format!("a folder for Claude's question: {error}"))?;
    let stdin = std::fs::File::open(&asked)
        .map_err(|error| format!("a folder for Claude's question: {error}"))?;
    command
        .stdin(std::process::Stdio::from(stdin))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let began = std::time::Instant::now();
    diag::info(
        "claude",
        &format!(
            "{}: asked ({} KB of prompt)",
            question.label,
            prompt.len() / 1024
        ),
    );
    let mut child = crate::process::Group::spawn(command)
        .map_err(|error| format!("Claude Code couldn't start: {error}"))?;
    let drain = |pipe: Option<Box<dyn std::io::Read + Send>>| {
        std::thread::spawn(move || {
            let mut out = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut out);
            }
            String::from_utf8_lossy(&out).into_owned()
        })
    };
    let stdout = drain(
        child
            .child()
            .stdout
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn std::io::Read + Send>),
    );
    let stderr = drain(
        child
            .child()
            .stderr
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn std::io::Read + Send>),
    );
    let deadline =
        std::time::Instant::now() + question.timeout.unwrap_or(Duration::from_secs(40 * 60));
    let status = child
        .wait_until(deadline)
        .map_err(|error| format!("Claude Code: {error}"))?;
    let Some(status) = status else {
        child.kill();
        return Err(format!(
            "{}: Claude took too long and was stopped",
            question.label
        ));
    };
    let out = stdout.join().unwrap_or_default();
    let said = stderr.join().unwrap_or_default();
    let result: Value = serde_json::from_str(out.trim()).map_err(|_| {
        format!(
            "{}: Claude Code ended without an answer: {}",
            question.label,
            diag::gist(if said.trim().is_empty() { &out } else { &said }, 300)
        )
    })?;
    let failed = !status.success()
        || result.get("is_error") == Some(&Value::Bool(true))
        || result
            .get("subtype")
            .and_then(Value::as_str)
            .is_some_and(|subtype| subtype != "success");
    if failed {
        let said = result
            .get("result")
            .and_then(Value::as_str)
            .unwrap_or("Claude Code failed");
        diag::warn(
            "claude",
            &format!(
                "{}: stopped after {} s: {}",
                question.label,
                began.elapsed().as_secs(),
                diag::gist(said, 300)
            ),
        );
        return Err(format!("{}: {said}", question.label));
    }
    diag::info(
        "claude",
        &format!(
            "{}: answered in {} s",
            question.label,
            began.elapsed().as_secs()
        ),
    );
    match result.get("structured_output") {
        Some(structured) if structured.is_object() || structured.is_array() => {
            Ok(structured.to_string())
        }
        _ => Ok(result
            .get("result")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_is_found_in_what_claude_says() {
        assert_eq!(
            extract_json(r#"{"a":1}"#),
            Some(serde_json::json!({"a": 1}))
        );
        assert_eq!(
            extract_json("```json\n{\"a\":2}\n```"),
            Some(serde_json::json!({"a": 2}))
        );
        assert_eq!(
            extract_json("Here it is: {\"a\":3} done"),
            Some(serde_json::json!({"a": 3}))
        );
        assert_eq!(extract_json("nothing"), None);
    }
}
