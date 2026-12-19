//! One turn of Claude Code on a scoped MCP server (script/claude.ts `ask`/`askPatiently` and script/live.ts, as
//! Ideas and Thumbnails drive it): the person's own `claude`, none of their setup, the run's tools at
//! `/mcp/<area>/<token>` and nothing else but reading the run's own folder; what Claude says and each tool it runs
//! recorded on a live turn the page shows while it goes. Busy or overloaded, or the connection to Anthropic lost for
//! a moment, it's asked twice more (20 s, then 60 s apart) before the run fails; stopped, it ends at once.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::{claude, diag, App};

/// Stops a run: told once, heard by whoever waits on it.
#[derive(Clone)]
pub struct Stop(Arc<watch::Sender<bool>>);

impl Default for Stop {
    fn default() -> Self {
        Self(Arc::new(watch::channel(false).0))
    }
}

impl Stop {
    pub fn stop(&self) {
        self.0.send_replace(true);
    }

    pub fn stopped(&self) -> bool {
        *self.0.borrow()
    }

    /// Resolves once stopped.
    pub async fn wait(&self) {
        let mut seen = self.0.subscribe();
        let _ = seen.wait_for(|stopped| *stopped).await;
    }

    /// `ms` of nothing, ended early (an error) when stopped.
    pub async fn rest(&self, ms: u64) -> Result<(), String> {
        if self.stopped() {
            return Err("Stopped.".to_owned());
        }
        tokio::select! {
            () = tokio::time::sleep(Duration::from_millis(ms)) => Ok(()),
            () = self.wait() => Err("Stopped.".to_owned()),
        }
    }
}

/// A tool as the live turn shows it.
#[derive(Clone, Debug)]
pub struct Call {
    pub id: String,
    pub tool: String,
    /// running, done, error.
    pub state: &'static str,
    pub detail: Option<String>,
}

/// The turn Claude is on: what it has said and the tools it ran, in order.
#[derive(Clone, Debug, Default)]
pub struct Live {
    pub text: String,
    pub calls: Vec<Call>,
    pub started_at: i64,
}

impl Live {
    pub fn new() -> Self {
        Self {
            started_at: crate::team_docs::now(),
            ..Self::default()
        }
    }

    /// Its tools as an idea's or thumbnail's run keeps them: `{name, state, detail?}`.
    pub fn tools(&self) -> Vec<Value> {
        self.calls
            .iter()
            .map(|call| {
                let mut tool = json!({ "name": call.tool, "state": call.state });
                if let (Some(detail), Some(object)) = (&call.detail, tool.as_object_mut()) {
                    object.insert("detail".to_owned(), Value::String(detail.clone()));
                }
                tool
            })
            .collect()
    }

    fn said(&mut self, text: &str) {
        let words = text.trim();
        if words.is_empty() {
            return;
        }
        if self.text.is_empty() {
            self.text = words.to_owned();
        } else {
            self.text = format!("{}\n\n{words}", self.text);
        }
    }

    fn tool(&mut self, call: Call) {
        if let Some(known) = self.calls.iter_mut().find(|one| one.id == call.id) {
            known.state = call.state;
            if call.detail.is_some() {
                known.detail = call.detail;
            }
            if !call.tool.is_empty() {
                known.tool = call.tool;
            }
            return;
        }
        self.calls.push(call);
    }

    /// One message of the stream onto the turn: words and tools as they start, each tool's answer settling it.
    pub fn note(&mut self, message: &Value) {
        let kind = message.get("type").and_then(Value::as_str);
        let content = message
            .pointer("/message/content")
            .and_then(Value::as_array);
        match (kind, content) {
            (Some("assistant"), Some(blocks)) => {
                for block in blocks {
                    match block.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            self.said(block.get("text").and_then(Value::as_str).unwrap_or(""));
                        }
                        Some("tool_use") => {
                            let Some(id) = block.get("id").and_then(Value::as_str) else {
                                continue;
                            };
                            let name = block.get("name").and_then(Value::as_str).unwrap_or("");
                            self.tool(Call {
                                id: id.to_owned(),
                                tool: tool_name(name),
                                state: "running",
                                detail: block.get("input").and_then(input_detail),
                            });
                        }
                        _ => {}
                    }
                }
            }
            (Some("user"), Some(blocks)) => {
                for block in blocks {
                    if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                        continue;
                    }
                    let Some(id) = block.get("tool_use_id").and_then(Value::as_str) else {
                        continue;
                    };
                    let text = claude::result_text(block.get("content").unwrap_or(&Value::Null));
                    let error = block.get("is_error").and_then(Value::as_bool) == Some(true);
                    self.tool(Call {
                        id: id.to_owned(),
                        tool: String::new(),
                        state: if error { "error" } else { "done" },
                        detail: detail_of(&text),
                    });
                }
            }
            _ => {}
        }
    }
}

/// A tool's name without its server (`mcp__script__save_titles`: `save_titles`).
fn tool_name(name: &str) -> String {
    name.strip_prefix("mcp__script__")
        .map_or_else(|| claude::tool_name(name), str::to_owned)
}

fn clipped(line: &str) -> String {
    if line.chars().count() > 120 {
        format!("{}…", line.chars().take(117).collect::<String>())
    } else {
        line.to_owned()
    }
}

/// What a tool was asked, in a line: the words, not the whole argument object.
pub fn input_detail(input: &Value) -> Option<String> {
    let object = input.as_object()?;
    let prompt = ["prompt", "text", "title"]
        .iter()
        .find_map(|key| object.get(*key).and_then(Value::as_str))
        .unwrap_or("");
    let line = prompt.trim().lines().next().unwrap_or("").trim();
    (!line.is_empty()).then(|| clipped(line))
}

/// What a tool's answer says of itself, for its row: its first sentence, short; nothing for data.
pub fn detail_of(result: &str) -> Option<String> {
    let line = result.trim().lines().next().unwrap_or("").trim();
    if line.is_empty() || line.starts_with('{') || line.starts_with('[') {
        return None;
    }
    let first = first_sentence(line).trim_end_matches(':').trim().to_owned();
    Some(clipped(&first))
}

/// Up to the first `.`, `!` or `?` followed by whitespace.
fn first_sentence(line: &str) -> &str {
    let mut chars = line.char_indices().peekable();
    while let Some((at, char)) = chars.next() {
        if matches!(char, '.' | '!' | '?') {
            if let Some((_, next)) = chars.peek() {
                if next.is_whitespace() {
                    return line.get(..at + char.len_utf8()).unwrap_or(line);
                }
            }
        }
    }
    line
}

/// One question.
#[derive(Clone, Debug)]
pub struct Question {
    pub model: String,
    pub system: String,
    pub prompt: String,
    /// The run's tools, served over MCP at this address.
    pub tools: String,
    /// The one folder Claude may read (the run's pictures).
    pub read: Option<PathBuf>,
    pub max_turns: u32,
    pub effort: Option<String>,
    pub time: Duration,
    /// For the log: "Ideas i123".
    pub label: String,
}

/// What a question came back with.
#[derive(Clone, Debug, Default)]
pub struct Answer {
    pub text: Option<String>,
    pub session: Option<String>,
}

/// A failure, and whether asking again a minute later could help.
#[derive(Clone, Debug)]
pub struct Trouble {
    pub message: String,
    pub again: bool,
}

impl Trouble {
    fn new(message: impl Into<String>, again: bool) -> Self {
        Self {
            message: message.into(),
            again,
        }
    }
}

pub const STOPPED: &str = "Stopped by you. Completed work is saved.";

/// What a Claude Code failure means, said plainly (script/claude.ts `explain`).
pub fn explain(said: &str) -> Trouble {
    let lower = said.to_lowercase();
    let quoted: String = said.trim().chars().take(240).collect();
    let machine = "this computer";
    if lower.contains("failed to start")
        || lower.contains("enoent")
        || lower.contains("starting claude code")
    {
        return Trouble::new(
            format!("Install Claude Code on {machine} (the claude command), then build again."),
            false,
        );
    }
    if claude::sign_in_problem(said)
        || lower.contains("not logged in")
        || lower.contains("/login")
        || lower.contains("invalid api key")
        || lower.contains("authentication")
    {
        return Trouble::new(claude::SIGN_IN_AGAIN, false);
    }
    if lower.contains("usage limit")
        || lower.contains("limit reached")
        || lower.contains("hit your limit")
    {
        return Trouble::new(format!("Your Claude plan's usage limit is reached: \"{quoted}\" Build again once it resets."), false);
    }
    if lower.contains("max_tokens")
        || lower.contains("output token")
        || lower.contains("output limit")
    {
        return Trouble::new("Claude's reply was cut off at its output limit before the plan was complete. Nothing was saved.", false);
    }
    if lower.contains("error_max_turns")
        || lower.contains("maximum number of turns")
        || lower.contains("max turns")
    {
        return Trouble::new("Claude used all its turns before the plan was finished. Build again; nothing was changed.", false);
    }
    if lower.contains("prompt is too long")
        || lower.contains("context length")
        || lower.contains("too many tokens")
    {
        return Trouble::new("This transcript is too long for one build.", false);
    }
    if lower.contains("didn't finish in") || lower.contains("took too long") {
        return Trouble::new(
            "Claude worked too long and was stopped. Ask again; nothing was changed.",
            false,
        );
    }
    if claude::busy_model(said) || lower.contains("overloaded") || lower.contains("rate limit") {
        return Trouble::new(format!("Anthropic is busy or overloaded right now (\"{quoted}\"). Try again in a few minutes."), true);
    }
    if lower.contains("could not resolve")
        || lower.contains("network")
        || lower.contains("econnreset")
        || lower.contains("fetch failed")
        || lower.contains("enotfound")
        || lower.contains("can't reach the api")
    {
        return Trouble::new(
            "Claude Code couldn't reach Anthropic. Check the connection, then build again.",
            true,
        );
    }
    Trouble::new(
        format!("Claude stopped: \"{quoted}\" Nothing was changed."),
        false,
    )
}

/// One question, its stream onto `live`, ended when `stop` is told.
pub async fn ask(
    app: &Arc<App>,
    question: &Question,
    live: &Arc<Mutex<Live>>,
    stop: &Stop,
) -> Result<Answer, Trouble> {
    let slot = tokio::select! {
        biased;
        () = stop.wait()=>return Err(Trouble::new(STOPPED,false)),
        slot = crate::ask_claude::room(app,&question.label,&question.model)=>slot.map_err(|message|Trouble::new(message,false))?,
    };
    let Some(binary) = crate::agent::binary(app).await else {
        return Err(Trouble::new(claude::NOT_INSTALLED, false));
    };
    let cwd = question
        .read
        .clone()
        .unwrap_or_else(|| app.store.home().join("script").join("claude"));
    let mut options = claude::base(&binary, &cwd);
    options.model = Some(question.model.clone());
    options.system_prompt = Some(question.system.clone());
    options.persist_session = false;
    options.max_turns = Some(question.max_turns);
    if let Some(effort) = question
        .effort
        .as_ref()
        .filter(|effort| claude::EFFORTS.contains(&effort.as_str()))
    {
        options.effort = Some(effort.clone());
    }
    options.tools = Some(if question.read.is_some() {
        vec!["Read".to_owned()]
    } else {
        Vec::new()
    });
    let mut allowed = vec!["mcp__script".to_owned()];
    if let Some(read) = &question.read {
        allowed.push(format!("Read(/{}/**)", read.display()));
    }
    options.allowed_tools = allowed;
    options.permission_mode = Some("dontAsk".to_owned());
    options.mcp_servers.insert(
        "script".to_owned(),
        json!({ "type": "http", "url": question.tools }),
    );
    let began = crate::team_docs::now();
    diag::info(
        "script",
        &format!(
            "{}: asked ({} KB of prompt)",
            question.label,
            question.prompt.len() / 1024
        ),
    );
    let message = claude::user_message(&question.prompt, &[]);
    let noted = Arc::clone(live);
    let ran = tokio::select! {
        ran = claude::run_turn(&options, &message, question.time, move |message| noted.lock().note(message)) => ran,
        () = stop.wait() => return Err(Trouble::new(STOPPED, false)),
    };
    drop(slot);
    let elapsed = crate::team_docs::now().saturating_sub(began);
    crate::ask_claude::record(app, &question.label, elapsed.max(0) as u64, &ran).await;
    let seconds = elapsed / 1000;
    if let Some(error) = ran.error {
        diag::warn(
            "script",
            &format!(
                "{}: stopped after {seconds} s: {}",
                question.label,
                diag::gist(&error, 300)
            ),
        );
        if stop.stopped() {
            return Err(Trouble::new(STOPPED, false));
        }
        return Err(explain(&error));
    }
    diag::info(
        "script",
        &format!("{}: answered in {seconds} s", question.label),
    );
    let result = ran.result.unwrap_or(Value::Null);
    Ok(Answer {
        text: result
            .get("result")
            .and_then(Value::as_str)
            .map(str::to_owned),
        session: ran.session,
    })
}

/// Waits before another try (20 s, then 60 s); tests shorten them.
pub static AGAIN_MS: parking_lot::Mutex<[u64; 2]> = parking_lot::Mutex::new([20_000, 60_000]);

/// `ask`, asked twice more when Anthropic is busy or the connection dropped for a moment.
pub async fn ask_patiently(
    app: &Arc<App>,
    question: &Question,
    live: &Arc<Mutex<Live>>,
    stop: &Stop,
) -> Result<Answer, String> {
    let waits = *AGAIN_MS.lock();
    let (mut attempt, mut resets) = (0, 0);
    loop {
        match ask(app, question, live, stop).await {
            Ok(answer) => return Ok(answer),
            Err(trouble) => {
                // The tools may have modified the document or charged for a picture.
                // Retrying a fresh session after a tool call risks doing it twice.
                if !live.lock().calls.is_empty() || stop.stopped() {
                    return Err(trouble.message);
                }
                if resets < 2
                    && app.agent.limit.until(crate::files::now_ms()).is_some()
                    && crate::agent::plan::is_limit(&trouble.message)
                {
                    resets += 1;
                    continue;
                }
                let Some(wait) = waits.get(attempt).copied().filter(|_| trouble.again) else {
                    return Err(trouble.message);
                };
                diag::warn(
                    "script",
                    &format!(
                        "{}: {} Trying again in {} s.",
                        question.label,
                        trouble.message,
                        wait / 1000
                    ),
                );
                stop.rest(wait).await.map_err(|_| STOPPED.to_owned())?;
                attempt += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn details_are_first_sentences() {
        assert_eq!(
            detail_of("Saved 3 titles; the idea has 3. Refused: none.").as_deref(),
            Some("Saved 3 titles; the idea has 3.")
        );
        assert_eq!(detail_of("{\"a\":1}"), None);
        assert_eq!(detail_of("Read each:\n- x").as_deref(), Some("Read each"));
    }

    #[test]
    fn a_stream_makes_the_live_turn() {
        let mut live = Live::new();
        live.note(&json!({ "type": "assistant", "message": { "content": [
            { "type": "text", "text": "Looking." },
            { "type": "tool_use", "id": "t1", "name": "mcp__script__save_titles", "input": { "titles": ["a"] } },
        ] } }));
        live.note(&json!({ "type": "user", "message": { "content": [
            { "type": "tool_result", "tool_use_id": "t1", "content": [{ "type": "text", "text": "Saved 1 title." }] },
        ] } }));
        assert_eq!(live.text, "Looking.");
        assert_eq!(
            live.tools(),
            vec![json!({ "name": "save_titles", "state": "done", "detail": "Saved 1 title." })]
        );
    }
}
