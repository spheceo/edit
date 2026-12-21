//! Edit's small model questions, asked of Claude through the person's own Claude Code (ai_claude.ts and the plain
//! question path of script/claude.ts): a system prompt, a prompt, the pictures it should look at, and the JSON shape
//! the answer takes. The watch's look at who speaks, the voices named, the speakers seen in the stills, a lesson's
//! clashes, a translation: each asks through `ask`, and gets the answer's text (the structured answer as JSON when a
//! schema was given).
//!
//! The run uses the shared Claude Code session with the question's model, its system prompt, its schema
//! (`--json-schema`), `--permission-mode dontAsk` and only `Read` of the folder its pictures were put in.
//!
//! Tests never run Claude: `Asks::stand_in` answers in its place (ai_claude.ts `standIn`), per app. The agent's own
//! turns (agent.ts, claude.ts: the plan's limit, usage, the live trace) are the agent panel's (Slice 6b), not here.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::Value;

use crate::{agent::plan, claude, diag, files::now_ms, App};

/// The models these questions use (script/claude.ts).
pub const OPUS: &str = "claude-opus-5-6";
pub const SONNET: &str = "claude-sonnet-5-6";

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
    pub web_search: bool,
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
    ask_patiently(app, &question, [20_000, 60_000]).await
}

pub(crate) async fn room<'a>(
    app: &'a App,
    label: &str,
    model: &str,
) -> Result<crate::memory::QuestionSlot<'a>, String> {
    app.agent.limit.room(model).await?;
    Ok(app.platform.memory.claude_turn(label).await)
}

pub(crate) async fn record(app: &App, label: &str, elapsed: u64, run: &claude::Ran) {
    let now = now_ms();
    let mut limit = false;
    if let Some(error) = run.error.as_deref().filter(|e| plan::is_limit(e)) {
        let offset = plan::offset_for(error).await;
        limit = app.agent.limit.note(error, now, offset);
    }
    let total = run
        .result
        .as_ref()
        .and_then(|result| result.get("total_cost_usd"))
        .and_then(Value::as_f64);
    if total.is_none() && !limit {
        return;
    }
    let session = run
        .result
        .as_ref()
        .and_then(|result| result.get("session_id")?.as_str().map(str::to_owned))
        .or_else(|| run.session.clone());
    let home = app.store.home().to_owned();
    let label = if run.error.is_some() {
        format!("{label} (failed)")
    } else {
        label.to_owned()
    };
    let _ = tokio::task::spawn_blocking(move || {
        if limit {
            plan::limit_hit(&home, now);
        }
        if let Some(total) = total {
            plan::record(&home, &label, total, now, elapsed, session.as_deref());
        }
    })
    .await;
}

async fn ask_patiently(app: &App, question: &Question, waits: [u64; 2]) -> Result<String, String> {
    let mut attempts = 0;
    let mut resets = 0;
    loop {
        let slot = room(app, &question.label, &question.model).await?;
        let binary = crate::agent::binary(app)
            .await
            .ok_or(claude::NOT_INSTALLED)?;
        let cache = app.store.cache_dir();
        let q = question.clone();
        let (folder, prompt) = tokio::task::spawn_blocking(move || {
            let folder = crate::effects::Scratch::new(&cache, "claude-")
                .map_err(|e| format!("a folder for Claude's question: {e}"))?;
            let prompt = prompt_with_images(&q, folder.path())?;
            Ok::<_, String>((folder, prompt))
        })
        .await
        .map_err(|e| e.to_string())??;
        let mut options = claude::base(&binary, folder.path());
        options.persist_session = false;
        options.system_prompt = Some(if question.system.is_empty() {
            "Answer exactly as asked.".to_owned()
        } else {
            question.system.clone()
        });
        options.model = Some(question.model.clone());
        options.json_schema.clone_from(&question.schema);
        options.effort = question
            .effort
            .clone()
            .filter(|e| claude::EFFORTS.contains(&e.as_str()));
        options.permission_mode = Some("dontAsk".into());
        options.tools = Some(Vec::new());
        if !question.images.is_empty() {
            options.tools = Some(vec!["Read".into()]);
            options.allowed_tools = vec![format!("Read(/{}/**)", folder.path().display())];
        }
        // Dec 18. One-shot questions lost Claude's WebSearch fallback in the port.
        if question.web_search {
            options
                .tools
                .get_or_insert_with(Vec::new)
                .push("WebSearch".into());
            options.allowed_tools.push("WebSearch".into());
            options.max_turns = Some(6);
        }
        let began = now_ms();
        let message = claude::user_message(&prompt, &[]);
        let ran = claude::run_turn(
            &options,
            &message,
            question.timeout.unwrap_or(Duration::from_secs(40 * 60)),
            |_| {},
        )
        .await;
        drop(slot);
        drop(folder);
        record(app, &question.label, now_ms().saturating_sub(began), &ran).await;
        if let Some(error) = ran.error {
            if plan::is_limit(&error) && resets < 2 {
                resets += 1;
                continue;
            }
            if let Some(&ms) = waits
                .get(attempts)
                .filter(|_| crate::team_turn::explain(&error).again)
            {
                attempts += 1;
                diag::warn(
                    "claude",
                    &format!(
                        "{}: retrying after a temporary failure in {} s",
                        question.label,
                        ms / 1000
                    ),
                );
                tokio::time::sleep(Duration::from_millis(ms)).await;
                continue;
            }
            return Err(format!(
                "{}: {}",
                question.label,
                diag::gist(&diag::scrub(&error), 300)
            ));
        }
        let result = ran.result.unwrap_or(Value::Null);
        if let Some(structured) = result
            .get("structured_output")
            .filter(|s| s.is_object() || s.is_array())
        {
            return Ok(structured.to_string());
        }
        let text = result
            .get("result")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if text.is_empty() {
            return Err(format!(
                "{}: Claude Code ended without an answer",
                question.label
            ));
        }
        return Ok(text.to_owned());
    }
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

#[cfg(all(test, unix))]
mod provider_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[tokio::test]
    async fn transient_failure_is_counted_and_retried_but_login_failure_stops() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let binary = home.path().join("offline-provider");
        std::fs::write(&binary,r#"#!/bin/sh
set -eu
if test "$1" = --version; then echo fixture; exit 0; fi
case " $* " in *" --effort low "*) ;; *) exit 3 ;; esac
case " $* " in *" --no-session-persistence "*) ;; *) exit 4 ;; esac
IFS= read -r request
counter="$0.calls"
echo attempt >> "$counter"
case "$request" in
    *login*) echo '{"type":"result","subtype":"error","is_error":true,"result":"not logged in"}' ;;
    *) if [ "$(wc -l < "$counter")" -eq 1 ]; then
       echo '{"type":"result","subtype":"error","is_error":true,"result":"overloaded","total_cost_usd":0.01}'
       else
       echo '{"type":"result","subtype":"success","total_cost_usd":0.02,"structured_output":{"ok":true}}'
       fi ;;
esac
"#).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        app.agent.use_claude(Some(binary));
        let mut q = Question::new(SONNET, "test", "fixture", "test").with_effort("low");
        q.timeout = Some(Duration::from_secs(3));
        let reply = ask_patiently(&app, &q, [1, 1]).await.unwrap();
        assert_eq!(reply, r#"{"ok":true}"#);
        q.prompt = "login".into();
        assert!(ask_patiently(&app, &q, [1, 1])
            .await
            .unwrap_err()
            .contains("not logged in"));
        assert_eq!(
            std::fs::read_to_string(home.path().join("offline-provider.calls"))
                .unwrap()
                .lines()
                .count(),
            3
        );
        assert!((plan::spent_between(home.path(), 0, now_ms()) - 0.03).abs() < 1e-6);
    }
}
