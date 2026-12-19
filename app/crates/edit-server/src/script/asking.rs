//! Script mode's turns of Claude (script/claude.ts): the person's own Claude Code on this script's tools or with one
//! structured answer, in a session a repair turn can carry on.
//!
//! - A plan used up (agent/plan.rs) is waited out, saying so as the job's stage, up to twice a question; a reset more
//!   than six hours off fails the work instead.
//! - Claude busy, or the connection to it lost for a moment, is asked twice more (20 s, then a minute later), unless a
//!   tool already changed something (`Turn::touched`).
//! - A reply spent wholly on thinking that reaches the output limit, before a tool changed anything, is stopped there
//!   and asked again a thinking level lower (`Overthought`). Claude Code would carry on thinking instead: JJ's 19-hour
//!   case at Max (Dec 18) thought 128k tokens twice, ~17 min each, wrote nothing and met `TURN_TIME`, and its steps
//!   build after it the same.
//! - A failure is said plainly (`explain`). Each ends with the answer, the job's stop, or `TURN_TIME`.
//! - A long case's transcript is taken whole: past ~120k tokens the window Claude Code compacts at grows with it.
//! - Each model attempt logs its script, stage, queue and run times, calls, cache usage and API price.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::jobs::{Job, STOPPED};
use super::store;
use crate::agent::plan;
use crate::files::now_ms;
use crate::mcp::scoped::Server;
use crate::{claude, diag, App};

/// Waits before another try.
const AGAIN: [Duration; 2] = [Duration::from_secs(20), Duration::from_secs(60)];
/// A used-up plan is waited out this many times in one question (a five-hour window, then another).
const LIMIT_WAITS: usize = 2;

/// A reply that stopped at the model's output limit before it was complete.
pub const CUT_OFF: &str = "Claude's reply was cut off at its output limit before the plan was complete. Nothing was saved. Build again; if it keeps happening, the script may be too long to write in one go.";

/// One question.
#[derive(Clone, Default)]
pub struct Turn {
    pub model: String,
    pub effort: String,
    pub system: String,
    pub prompt: String,
    /// The tools it has, by their server and token.
    pub tools: Option<(Server, String)>,
    /// A structured answer in this shape.
    pub schema: Option<Value>,
    /// Carries on an earlier session.
    pub resume: Option<String>,
    pub max_turns: Option<u32>,
    /// For the log: "Claude opus outlining".
    pub label: String,
    /// Whether its tools already changed something, so it isn't asked again from the start.
    pub touched: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

/// What a question came back with.
#[derive(Clone, Debug, Default)]
pub struct Answer {
    pub text: String,
    pub structured: Option<Value>,
    pub session: Option<String>,
    pub cost: f64,
    pub result: Value,
}

/// A failure, said as the person reads it: whether asking again a minute later could help, whether it's the plan's
/// limit, and what it spent all the same.
#[derive(Clone, Debug, PartialEq)]
pub struct Trouble {
    pub said: String,
    pub again: bool,
    pub limit: bool,
    /// Stopped for thinking through its whole output (`Overthought`): asked again a level lower.
    pub overthought: bool,
}

impl Trouble {
    pub(super) fn new(said: impl Into<String>) -> Self {
        Self {
            said: said.into(),
            again: false,
            limit: false,
            overthought: false,
        }
    }
}

/// What Claude Code tells the model when a reply reached the output limit, before it carries on (2.1.346).
const OUTPUT_LIMIT_HIT: &str = "Output token limit hit";

/// The thinking level below `effort`, if any.
pub fn lower_effort(effort: &str) -> Option<&'static str> {
    let at = claude::EFFORTS.iter().position(|one| *one == effort)?;
    claude::EFFORTS.get(at.checked_sub(1)?).copied()
}

/// Hears a turn's stream for a reply spent wholly on thinking that reached the output limit: Claude Code streams each
/// of a reply's blocks as an `assistant` message under the reply's id, then says the limit as a synthetic user message.
#[derive(Default)]
pub struct Overthought {
    reply: Option<String>,
    said: bool,
}

impl Overthought {
    /// Whether `message` is the limit met by a reply that said nothing but its thinking.
    pub fn hear(&mut self, message: &Value) -> bool {
        match store::text(message, "type") {
            "assistant" => {
                let id = message.pointer("/message/id").and_then(Value::as_str);
                if id.is_none() || id != self.reply.as_deref() {
                    self.reply = id.map(str::to_owned);
                    self.said = id.is_none();
                }
                let blocks = message
                    .pointer("/message/content")
                    .and_then(Value::as_array)
                    .map_or(&[][..], Vec::as_slice);
                self.said |= blocks
                    .iter()
                    .any(|block| !store::text(block, "type").ends_with("thinking"));
                false
            }
            "user" => {
                let synthetic = message.get("isSynthetic").and_then(Value::as_bool) == Some(true);
                let limit = message
                    .pointer("/message/content")
                    .and_then(Value::as_array)
                    .is_some_and(|blocks| {
                        blocks
                            .iter()
                            .any(|block| store::text(block, "text").starts_with(OUTPUT_LIMIT_HIT))
                    });
                let met = synthetic && limit && self.reply.is_some() && !self.said;
                self.reply = None;
                met
            }
            _ => false,
        }
    }
}

/// Why a reply stopped, for the log.
pub fn why_stopped(result: &Value) -> String {
    let field = |key: &str| match store::text(result, key) {
        "" => "?",
        said => said,
    };
    let count = |at: &str| result.pointer(at).and_then(Value::as_u64).unwrap_or(0);
    format!(
        "subtype {}, stop {}, {} turns, {} output tokens",
        field("subtype"),
        field("stop_reason"),
        count("/num_turns"),
        count("/usage/output_tokens")
    )
}

/// What a result means when it carries no answer: cut off, out of turns, refused.
pub fn stopped_short(result: &Value) -> Option<&'static str> {
    match (store::text(result, "stop_reason"), store::text(result, "subtype")) {
        ("max_tokens", _) => Some(CUT_OFF),
        (_, "error_max_turns") => Some("Claude used all its turns before the plan was finished. Build again; nothing was changed."),
        ("refusal", _) => Some("Claude declined to write this. Nothing was changed."),
        _ => None,
    }
}

/// What a Claude Code failure means, said plainly. Nothing is saved to a script until a plan passes, so each leaves it
/// as it was.
pub fn explain(said: &str) -> Trouble {
    let lower = said.to_lowercase();
    let has = |any: &[&str]| any.iter().any(|one| lower.contains(one));
    let quoted: String = said.trim().chars().take(240).collect();
    if claude::sign_in_problem(said) || has(&["not logged in", "/login", "invalid api key"]) {
        return Trouble::new("Claude Code on this computer is signed out. Run claude in a terminal and sign in, then build again.");
    }
    if plan::is_limit(said) {
        return Trouble {
            limit: true,
            ..Trouble::new(format!("Your Claude plan's usage limit is reached: \"{quoted}\" Build again once it resets."))
        };
    }
    if has(&[
        "max_tokens",
        "output token",
        "output limit",
        "maximum output",
    ]) {
        return Trouble::new(CUT_OFF);
    }
    if has(&["error_max_turns", "maximum number of turns", "max turns"]) {
        return Trouble::new("Claude used all its turns before the plan was finished. Build again; nothing was changed.");
    }
    if has(&["prompt is too long", "context length", "too many tokens"]) {
        return Trouble::new("This transcript is too long for one build.");
    }
    if has(&["didn't finish in"]) {
        return Trouble::new(
            "Claude worked for over 40 minutes and was stopped. Build again; nothing was changed.",
        );
    }
    if claude::busy_model(said)
        || has(&[
            "overloaded",
            "rate limit",
            " 429",
            " 500",
            " 502",
            " 503",
            " 529",
        ])
    {
        return Trouble {
            again: true,
            ..Trouble::new(format!("Anthropic is busy or overloaded right now (\"{quoted}\"). Try again in a few minutes."))
        };
    }
    if has(&[
        "could not resolve",
        "network",
        "econnreset",
        "fetch failed",
        "enotfound",
        "can't reach the api",
        "connection error",
    ]) {
        return Trouble {
            again: true,
            ..Trouble::new(
                "Claude Code couldn't reach Anthropic. Check the connection, then build again.",
            )
        };
    }
    Trouble::new(format!("Claude stopped: \"{quoted}\" Nothing was changed."))
}

/// Waits for the plan's reset when it's used up for `model`, saying so as the job's stage.
async fn room(app: &App, job: &Job, model: &str) -> Result<(), Trouble> {
    let now = now_ms();
    let Some(until) = app.agent.limit.until_for(model, now) else {
        return Ok(());
    };
    if until.saturating_sub(now) > plan::MAX_WAIT_MS {
        return Err(Trouble::new(plan::too_long(until)));
    }
    let was = job.stage_now();
    job.stage(&format!(
        "Waiting for your Claude plan (back at {})",
        plan::when(until, now)
    ));
    while app.agent.limit.until_for(model, now_ms()).is_some() {
        job.wait(5_000).await.map_err(Trouble::new)?;
    }
    if let Some(was) = was {
        job.stage(&was);
    }
    Ok(())
}

/// One question, asked again as the module says.
pub async fn ask(app: &Arc<App>, job: &Job, turn: &Turn) -> Result<Answer, Trouble> {
    let mut turn = turn.clone();
    let (mut tries, mut waits) = (0, 0);
    let mut attempt = 0;
    loop {
        job.check().map_err(Trouble::new)?;
        let waiting = Instant::now();
        room(app, job, &turn.model).await?;
        attempt += 1;
        let trouble = match ask_now(app, job, &turn, attempt, waiting.elapsed()).await {
            Ok(answer) => return Ok(answer),
            Err(trouble) => trouble,
        };
        if trouble.overthought && super::trial::Trial::of(app, &job.id).is_none() {
            if let Some(lower) = lower_effort(&turn.effort) {
                diag::warn(
                    "script",
                    &format!(
                        "{}: thought through its whole output at {} without answering; asking again at {lower}",
                        turn.label, turn.effort
                    ),
                );
                lower.clone_into(&mut turn.effort);
                continue;
            }
        }
        let touched = turn.touched.as_ref().is_some_and(|touched| touched());
        if trouble.limit && waits < LIMIT_WAITS && !touched {
            waits += 1;
            continue;
        }
        let wait = AGAIN
            .get(tries)
            .filter(|_| trouble.again && !touched)
            .copied();
        let Some(wait) = wait else {
            return Err(trouble);
        };
        tries += 1;
        diag::warn(
            "script",
            &format!(
                "{}: {} Trying again in {} s.",
                turn.label,
                trouble.said,
                wait.as_secs()
            ),
        );
        let millis = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
        job.wait(millis).await.map_err(Trouble::new)?;
    }
}

#[derive(Default)]
struct Calls {
    replies: HashSet<String>,
    tools: HashSet<String>,
}

impl Calls {
    fn hear(&mut self, message: &Value) {
        if store::text(message, "type") != "assistant" {
            return;
        }
        if let Some(id) = message.pointer("/message/id").and_then(Value::as_str) {
            self.replies.insert(id.to_owned());
        }
        if let Some(blocks) = message
            .pointer("/message/content")
            .and_then(Value::as_array)
        {
            for block in blocks.iter().filter(|block| {
                matches!(store::text(block, "type"), "tool_use" | "server_tool_use")
            }) {
                if let Some(id) = block.get("id").and_then(Value::as_str) {
                    self.tools.insert(id.to_owned());
                }
            }
        }
    }

    fn summary(&self, result: &Value) -> String {
        let number = |path: &str| {
            result
                .pointer(path)
                .and_then(Value::as_u64)
                .map_or_else(|| "?".to_owned(), |n| n.to_string())
        };
        format!(
            "replies={} tools={} api_ms={} input={} cache_read={} cache_write={} output={}",
            self.replies.len(),
            self.tools.len(),
            number("/duration_api_ms"),
            number("/usage/input_tokens"),
            number("/usage/cache_read_input_tokens"),
            number("/usage/cache_creation_input_tokens"),
            number("/usage/output_tokens"),
        )
    }
}

async fn ask_now(
    app: &Arc<App>,
    job: &Job,
    turn: &Turn,
    attempt: u32,
    plan_wait: Duration,
) -> Result<Answer, Trouble> {
    let waiting = Instant::now();
    let slot = tokio::select! {
        biased;
        () = job.until_stopped() => return Err(Trouble::new(STOPPED)),
        slot = app.platform.memory.claude_turn(&turn.label) => slot,
    };
    let memory_wait = waiting.elapsed();
    let binary = crate::agent::binary(app)
        .await
        .ok_or_else(|| Trouble::new(claude::NOT_INSTALLED))?;
    let cwd = app.store.home().join("script").join("claude");
    let _ = std::fs::create_dir_all(&cwd);
    let mut options = claude::base(&binary, &cwd);
    options.model = Some(turn.model.clone());
    options.system_prompt = Some(turn.system.clone());
    options.max_turns = turn.max_turns;
    options.resume.clone_from(&turn.resume);
    options.json_schema.clone_from(&turn.schema);
    if claude::EFFORTS.contains(&turn.effort.as_str()) {
        options.effort = Some(turn.effort.clone());
    }
    options.tools = Some(Vec::new());
    options.permission_mode = Some("dontAsk".to_owned());
    if let Some((server, token)) = &turn.tools {
        options.allowed_tools = vec!["mcp__script".to_owned()];
        options.include_partial_messages = true;
        options.mcp_servers.insert(
            "script".to_owned(),
            json!({"type": "http", "url": format!("http://127.0.0.1:{}/mcp/{}/{token}", app.port(), server.path())}),
        );
    }
    // About 3.5 characters a token, 150k for the work past the prompt.
    let tokens = (turn.system.chars().count() + turn.prompt.chars().count()) as u64 * 2 / 7;
    if tokens >= 120_000 {
        options.set_env(
            "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
            claude::FULL_COMPACT_WINDOW
                .min(tokens + 150_000)
                .to_string(),
        );
    }
    let budget = super::trial::Trial::of(app, &job.id)
        .map(|trial| super::trial::Budget::reserve(&trial, &turn.label))
        .transpose()?;
    options.max_budget_usd = budget.as_ref().map(|budget| budget.cap);
    let message = claude::user_message(&turn.prompt, &[]);
    let stage = format!(
        "{}: {} model={} effort={} attempt={attempt} plan_wait_s={:.3} memory_wait_s={:.3}",
        job.id,
        turn.label,
        turn.model,
        turn.effort,
        plan_wait.as_secs_f64(),
        memory_wait.as_secs_f64(),
    );
    diag::info(
        "script",
        &format!(
            "{stage}: asked ({} bytes system, {} bytes prompt)",
            turn.system.len(),
            turn.prompt.len()
        ),
    );
    let began = Instant::now();
    let time = *crate::script_agent::TURN_TIME.lock();
    let (hears, locks) = (job.clone(), Arc::clone(app));
    let overthought = Arc::new(tokio::sync::Notify::new());
    let (mut thinking, says, touched) = (
        lower_effort(&turn.effort).map(|_| Overthought::default()),
        Arc::clone(&overthought),
        turn.touched.clone(),
    );
    let mut calls = Calls::default();
    let stats = &mut calls;
    let ran = tokio::select! {
        ran = claude::run_turn(&options, &message, time, move |message| {
            stats.hear(message);
            locks.script.locks.touch(&hears.id);
            hears.hear(message);
            if thinking.as_mut().is_some_and(|thinking| thinking.hear(message))
                && !touched.as_ref().is_some_and(|touched| touched())
            {
                says.notify_one();
            }
        }) => Ok(ran),
        () = job.until_stopped() => Err(Trouble::new(STOPPED)),
        () = overthought.notified() => {
            Err(Trouble {
                overthought: true,
                ..Trouble::new("Claude thought through its whole reply without writing it. Build again; nothing was changed.")
            })
        }
    };
    drop(slot);
    let elapsed = began.elapsed();
    let seconds = elapsed.as_secs_f64();
    let ran = ran.inspect_err(|trouble: &Trouble| {
        diag::info(
            "script",
            &format!(
                "{stage}: stopped in {seconds:.3} s ({} cost_usd=?): {}",
                calls.summary(&Value::Null),
                trouble.said
            ),
        );
    })?;
    let result = ran.result.unwrap_or(Value::Null);
    let reported = result.get("total_cost_usd").and_then(Value::as_f64);
    let total = reported.unwrap_or(0.0);
    let session = result
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or(ran.session);
    let cost = {
        let failed = if ran.error.is_some() { " (failed)" } else { "" };
        let (home, label, took, session) = (
            app.store.home().to_path_buf(),
            format!("{}{failed}", turn.label),
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
            session.clone(),
        );
        // The session's total so far, less what a resumed one had spent before.
        tokio::task::spawn_blocking(move || {
            plan::record(&home, &label, total, now_ms(), took, session.as_deref())
        })
        .await
        .unwrap_or(total)
    };
    let cost_usd = reported.map_or_else(|| "?".to_owned(), |_| format!("{cost:.4}"));
    if let (Some(budget), Some(_)) = (budget, reported) {
        budget.settle(cost).map_err(Trouble::new)?;
    }
    let metrics = format!(
        "{} cost_usd={cost_usd}; {}",
        calls.summary(&result),
        why_stopped(&result)
    );
    if let Some(error) = ran.error {
        diag::warn(
            "script",
            &format!(
                "{stage}: stopped after {seconds:.3} s ({metrics}): {}",
                diag::gist(&error, 300)
            ),
        );
        if let Some(said) = stopped_short(&result) {
            return Err(Trouble::new(said));
        }
        let trouble = explain(&error);
        if trouble.limit {
            let offset = plan::offset_for(&error).await;
            app.agent.limit.note(&error, now_ms(), offset);
        }
        return Err(trouble);
    }
    diag::info(
        "script",
        &format!("{stage}: answered in {seconds:.3} s ({metrics})"),
    );
    Ok(Answer {
        text: store::text(&result, "result").to_owned(),
        structured: result
            .get("structured_output")
            .filter(|one| one.is_object())
            .cloned(),
        session,
        cost,
        result,
    })
}

/// A structured answer, its JSON read from the answer's words when it didn't come as structured output.
pub fn plan_of(answer: &Answer) -> Option<Value> {
    answer
        .structured
        .clone()
        .or_else(|| crate::ask_claude::extract_json(&answer.text).filter(Value::is_object))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_says_what_it_means_and_whether_to_ask_again() {
        assert!(explain("You've hit your 5-hour limit · resets 11:50pm (Asia/Dubai)").limit);
        assert!(explain("API Error: 529 overloaded_error").again);
        assert!(explain("fetch failed").again);
        assert_eq!(
            explain("response exceeded the output token maximum").said,
            CUT_OFF
        );
        let other = explain("something odd");
        assert!(!other.again && !other.limit);
        assert_eq!(
            other.said,
            "Claude stopped: \"something odd\" Nothing was changed."
        );
        assert_eq!(
            stopped_short(&json!({ "subtype": "success", "stop_reason": "end_turn" })),
            None
        );
    }

    #[test]
    fn a_thinking_level_steps_down_to_low() {
        assert_eq!(lower_effort("max"), Some("xhigh"));
        assert_eq!(lower_effort("xhigh"), Some("high"));
        assert_eq!(lower_effort("low"), None);
        assert_eq!(lower_effort(""), None);
    }

    /// Claude Code 2.1.346's stream (its blocks one message each, under the reply's id), as heard on Dec 18.
    #[test]
    fn only_a_reply_of_thinking_that_meets_the_limit_is_overthought() {
        let reply = |id: &str, kind: &str| json!({ "type": "assistant", "message": { "id": id, "content": [{ "type": kind }] } });
        let limit = json!({ "type": "user", "isSynthetic": true, "message": { "role": "user", "content": [{
            "type": "text",
            "text": "Output token limit hit. Resume directly — no apology, no recap of what you were doing."
        }] } });
        let mut heard = Overthought::default();
        assert!(!heard.hear(
            &json!({ "type": "system", "subtype": "thinking_tokens", "estimated_tokens": 50 })
        ));
        assert!(!heard.hear(&reply("msg_1", "thinking")));
        assert!(heard.hear(&limit));

        // A reply that wrote or called something past its thinking was working: Claude Code carries it on.
        let mut heard = Overthought::default();
        assert!(!heard.hear(&reply("msg_2", "thinking")));
        assert!(!heard.hear(&reply("msg_2", "tool_use")));
        assert!(!heard.hear(&limit));
        assert!(!heard.hear(&reply("msg_3", "redacted_thinking")));
        assert!(heard.hear(&limit));

        // Only Claude Code's own word counts, after a reply: not the person's, nor a tool's result.
        let mut heard = Overthought::default();
        assert!(!heard.hear(&limit));
        assert!(!heard.hear(&reply("msg_4", "thinking")));
        let mut said = limit.clone();
        said["isSynthetic"] = json!(false);
        assert!(!heard.hear(&said));
    }
}
