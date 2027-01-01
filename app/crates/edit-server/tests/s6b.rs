//! Slice 6b: the in-app agent over Claude Code's stream-json. A stand-in `claude` (Python, written per test into its
//! temporary home) speaks the real protocol over stdin/stdout: it answers `--version`, `auth status` and the
//! `initialize` and `interrupt` control requests, and for each user message streams a turn (system init, partial
//! text, the assistant's message, its result). Words in the message steer it: `[slow N]` works N seconds (an
//! interrupt cuts it short), `[tool]` calls Edit's MCP server over HTTP with the `--mcp-config` it was given
//! (`[wait]` its wait tool),
//! `[picture /a/file.png]` answers with that picture, `[error why]` fails the turn. Every start (its argv and cwd),
//! prompt, interrupt and MCP answer is written to its log for the tests to read. No real Claude is ever asked.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice
)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::Home;
use edit_server::agent::{self, Timing};
use edit_server::App;
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

/// What a test waits for at most.
const PATIENCE: Duration = Duration::from_secs(60);

const MOCK: &str = r#"#!/usr/bin/env python3
import json, os, sys, threading, time, uuid, urllib.request

LOG = __LOG__
argv = sys.argv[1:]

def log(entry):
    with open(LOG, "a") as f:
        f.write(json.dumps(entry) + "\n")

if argv[:1] == ["--version"]:
    print("2.1.99 (Claude Code)")
    sys.exit(0)
if argv[:2] == ["auth", "status"]:
    print(json.dumps({"loggedIn": True, "authMethod": "claude.ai", "apiProvider": "firstParty", "subscriptionType": "max"}))
    sys.exit(0)

def arg(name):
    if name in argv:
        at = argv.index(name)
        return argv[at + 1] if at + 1 < len(argv) else None
    return None

log({"start": argv, "cwd": os.getcwd()})

MODELS = [
    {"value": "default", "displayName": "Default (recommended)", "description": "Opus for everything"},
    {"value": "opus", "displayName": "Opus", "description": "The most capable", "supportsEffort": True,
     "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"], "resolvedModel": "claude-opus-5-6"},
    {"value": "sonnet", "displayName": "Sonnet", "description": "Fast", "supportsEffort": True,
     "supportedEffortLevels": ["low", "medium", "high"], "resolvedModel": "claude-sonnet-5-6"},
]

lock = threading.Lock()
def emit(message):
    with lock:
        sys.stdout.write(json.dumps(message) + "\n")
        sys.stdout.flush()

turns = []
cond = threading.Condition()
interrupted = threading.Event()
ended = [False]

def reader():
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        message = json.loads(line)
        kind = message.get("type")
        if kind == "control_request":
            request = message.get("request", {})
            subtype = request.get("subtype")
            answer = {}
            if subtype == "initialize":
                answer = {"commands": [], "models": MODELS, "account": {"subscriptionType": "max"}}
            elif subtype == "interrupt":
                log({"interrupt": True})
                interrupted.set()
            emit({"type": "control_response", "response": {"subtype": "success", "request_id": message.get("request_id"), "response": answer}})
        elif kind == "user":
            with cond:
                turns.append(message)
                cond.notify()
    with cond:
        ended[0] = True
        cond.notify()

threading.Thread(target=reader, daemon=True).start()

session = arg("--resume") or str(uuid.uuid4())
model = arg("--model") or "opus"

def text_of(message):
    content = message.get("message", {}).get("content")
    if isinstance(content, str):
        return content
    return "".join(block.get("text", "") for block in content if block.get("type") == "text")

def after(text, word):
    start = text.index(word) + len(word)
    return text[start:text.index("]", start)].strip()

def call_edit(tool, arguments):
    config = json.loads(arg("--mcp-config"))["mcpServers"]["edit"]
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": arguments}}).encode()
    headers = dict(config.get("headers", {}))
    headers["Content-Type"] = "application/json"
    headers["Accept"] = "application/json, text/event-stream"
    request = urllib.request.Request(config["url"], data=body, headers=headers, method="POST")
    with urllib.request.urlopen(request, timeout=30) as answer:
        result = json.loads(answer.read())["result"]
    said = "".join(item.get("text", "") for item in result.get("content", []))
    log({"mcp": tool, "url": config["url"], "error": bool(result.get("isError")), "text": said[:400]})
    return said, bool(result.get("isError"))

def result(subtype, error, text, cost):
    message = {"type": "result", "subtype": subtype, "is_error": error, "duration_ms": 12, "num_turns": 1,
               "session_id": session, "total_cost_usd": cost, "model": model,
               "usage": {"input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}}
    if error:
        message["errors"] = [text]
    else:
        message["result"] = text
    emit(message)

def stream(message_id, block, delta, close):
    emit({"type": "stream_event", "session_id": session, "event": {"type": "message_start", "message": {"id": message_id, "role": "assistant", "model": model, "content": []}}})
    emit({"type": "stream_event", "session_id": session, "event": {"type": "content_block_start", "index": 0, "content_block": block}})
    emit({"type": "stream_event", "session_id": session, "event": {"type": "content_block_delta", "index": 0, "delta": delta}})
    if close:
        emit({"type": "stream_event", "session_id": session, "event": {"type": "content_block_stop", "index": 0}})

def finish(message_id, content):
    if message_id == "msg_1":
        emit({"type": "stream_event", "session_id": session, "event": {"type": "content_block_stop", "index": 0}})
    emit({"type": "stream_event", "session_id": session, "event": {"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 5}}})
    emit({"type": "stream_event", "session_id": session, "event": {"type": "message_stop"}})
    emit({"type": "assistant", "session_id": session, "parent_tool_use_id": None,
          "message": {"id": message_id, "role": "assistant", "model": model, "content": content}})

def turn(message):
    interrupted.clear()
    text = text_of(message)
    log({"prompt": text, "session": session, "images": sum(1 for block in message.get("message", {}).get("content", []) if isinstance(block, dict) and block.get("type") == "image")})
    emit({"type": "system", "subtype": "init", "session_id": session, "model": model, "cwd": os.getcwd(),
          "tools": ["Read", "mcp__edit__get_project"], "mcp_servers": [{"name": "edit", "status": "connected"}]})
    if "[error" in text:
        result("error_during_execution", True, after(text, "[error"), 0.001)
        return
    stream("msg_1", {"type": "text", "text": ""}, {"type": "text_delta", "text": "Working on it"}, False)
    if "[slow" in text:
        until = time.time() + float(after(text, "[slow"))
        while time.time() < until and not interrupted.is_set():
            time.sleep(0.02)
        if interrupted.is_set():
            emit({"type": "stream_event", "session_id": session, "event": {"type": "content_block_stop", "index": 0}})
            result("error_during_execution", True, "Request was aborted.", 0.002)
            return
    finish("msg_1", [{"type": "text", "text": "Working on it"}])
    if "[tool]" in text:
        use = {"type": "tool_use", "id": "toolu_1", "name": "mcp__edit__get_project", "input": {}}
        stream("msg_2", dict(use), {"type": "input_json_delta", "partial_json": "{}"}, True)
        finish("msg_2", [use])
        said, failed = call_edit("get_project", {})
        emit({"type": "user", "session_id": session, "parent_tool_use_id": None,
              "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "is_error": failed,
                                                       "content": [{"type": "text", "text": said}]}]}})
    if "[wait]" in text:
        call_edit("wait", {"for": ["clean", "link"]})
    if "[status]" in text:
        call_edit("wait", {"for": ["clean"], "at_most": 0})
    answer = "Done."
    if "[ask" in text:
        answer = "Cut it. " + after(text, "[ask") + "?"
    if "[picture" in text:
        answer = "Here it is: ![the frame](" + after(text, "[picture") + ")"
    stream("msg_3", {"type": "text", "text": ""}, {"type": "text_delta", "text": answer}, True)
    finish("msg_3", [{"type": "text", "text": answer}])
    result("success", False, answer, 0.01)

while True:
    with cond:
        while not turns and not ended[0]:
            cond.wait()
        if not turns:
            break
        message = turns.pop(0)
    turn(message)
"#;

/// A python3 on this machine, or the test is skipped.
fn python() -> bool {
    let found = std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    if !found {
        eprintln!("skipped: no python3 here for the stand-in claude");
    }
    found
}

struct Live {
    server: edit_server::Server,
    app: Arc<App>,
    http: reqwest::Client,
    base: String,
    token: String,
    log: PathBuf,
}

impl Live {
    /// A server on `home` whose agent runs the stand-in `claude`, its waits shortened.
    async fn start(home: &Home, timing: impl FnOnce(&mut Timing)) -> Self {
        let server = edit_server::serve(home.config()).await.unwrap();
        let app = Arc::clone(&server.app);
        let log = home.path().join("fake-claude.log");
        let mock = home.path().join("fake-claude");
        common::program::test_program(
            &mock,
            &MOCK.replace("__LOG__", &json!(log.to_string_lossy()).to_string()),
        );
        app.agent.use_claude(Some(mock));
        let mut given = Timing {
            settle: Duration::from_millis(100),
            edit_tools_wait: Duration::from_millis(100),
            busy_unit: Duration::from_millis(100),
            stop_grace: Duration::from_secs(5),
            first_prompt_every: Duration::from_millis(100),
            ..Timing::default()
        };
        timing(&mut given);
        app.agent.set_timing(given);
        let token = app.api_token.clone().unwrap();
        let base = format!("http://{}", server.addr);
        Self {
            server,
            app,
            http: reqwest::Client::new(),
            base,
            token,
            log,
        }
    }

    async fn send(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.base))
            .header("x-edit-token", &self.token);
        if let Some(body) = body {
            request = request
                .header("content-type", "application/json")
                .body(body.to_string());
        }
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        let bytes = response.bytes().await.unwrap();
        let value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        (status, value)
    }

    async fn get(&self, path: &str) -> Value {
        let (status, value) = self.send(reqwest::Method::GET, path, None).await;
        assert_eq!(status, 200, "GET {path}: {value}");
        value
    }

    async fn post(&self, path: &str, body: Value) -> Value {
        let (status, value) = self.send(reqwest::Method::POST, path, Some(body)).await;
        assert_eq!(status, 200, "POST {path}: {value}");
        value
    }

    async fn project(&self, name: &str) -> String {
        let made = self.post("/api/projects", json!({ "name": name })).await;
        made["project"]["id"].as_str().unwrap().to_owned()
    }

    async fn say(&self, id: &str, text: &str) -> Value {
        self.post(
            &format!("/api/projects/{id}/agent"),
            json!({ "text": text }),
        )
        .await
    }

    async fn chat(&self, id: &str) -> Value {
        self.get(&format!("/api/projects/{id}/agent")).await
    }

    /// The stand-in's log so far.
    fn log(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    /// The prompts the stand-in was sent, in order.
    fn prompts(&self) -> Vec<String> {
        self.log()
            .iter()
            .filter_map(|line| line["prompt"].as_str().map(str::to_owned))
            .collect()
    }

    /// Waits until `done` holds of the chat.
    async fn until_chat(&self, id: &str, what: &str, done: impl Fn(&Value) -> bool) -> Value {
        let started = Instant::now();
        loop {
            let chat = self.chat(id).await;
            if done(&chat) {
                return chat;
            }
            assert!(started.elapsed() < PATIENCE, "waited for {what}: {chat:#}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Waits until `done` holds of the stand-in's log.
    async fn until_log(&self, what: &str, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        let started = Instant::now();
        loop {
            let log = self.log();
            if done(&log) {
                return log;
            }
            assert!(started.elapsed() < PATIENCE, "waited for {what}: {log:#?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn idle(&self, id: &str) -> Value {
        self.until_chat(id, "the turn to end", |chat| {
            chat["running"] == json!(false)
        })
        .await
    }

    // The command can answer before the agent's background writer has replaced the file.
    async fn flush(&self) {
        let app = Arc::clone(&self.app);
        tokio::task::spawn_blocking(move || app.agent.flush())
            .await
            .unwrap();
    }

    async fn socket(
        &self,
    ) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>
    {
        let mut request = format!("ws://{}/api/ws", self.server.addr)
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("x-edit-token", self.token.parse().unwrap());
        tokio_tungstenite::connect_async(request).await.unwrap().0
    }

    async fn stop(self) {
        self.server.stop().await;
    }
}

fn entries<'a>(chat: &'a Value, kind: &str) -> Vec<&'a Value> {
    chat["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["kind"] == kind)
        .collect()
}

fn user_texts(chat: &Value) -> Vec<String> {
    entries(chat, "user")
        .iter()
        .map(|entry| entry["text"].as_str().unwrap().to_owned())
        .collect()
}

/// The turns' runs of the stand-in, each its argv.
fn starts(log: &[Value]) -> Vec<Vec<String>> {
    log.iter()
        .filter_map(|line| line["start"].as_array())
        .map(|argv| {
            argv.iter()
                .map(|one| one.as_str().unwrap().to_owned())
                .collect()
        })
        // A turn's run, not a model list's.
        .filter(|argv: &Vec<String>| argv.iter().any(|one| one == "--include-partial-messages"))
        .collect()
}

fn flag<'a>(argv: &'a [String], name: &str) -> Option<&'a str> {
    let at = argv.iter().position(|one| one == name)?;
    argv.get(at + 1).map(String::as_str)
}

fn running(chat: &Value) -> bool {
    chat["running"] == json!(true)
}

// ── A turn, end to end ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turn_sent_through_a_personal_tunnel_uses_only_that_computers_project_and_tools() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    if !python() {
        return;
    }
    let home = Home::new();
    let live = Live::start(&home, |_| {}).await;
    // Startup can finish restoring the empty test home after the server starts listening.
    tokio::time::timeout(PATIENCE, async {
        while live.app.accounts.status_json()["restoring"] == true {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("account restoration to finish before installing the test owner");
    live.app.relay.set_url("http://127.0.0.1:1");
    live.app
        .accounts
        .signed_in_for_tests(&["use", "edit.bodycam"], false);
    live.app
        .tunnel
        .trust_for_tests("personal-test", "person-test", false);
    let id = live.project("On the Mini").await;
    let door = edit_server::tunnel::door_router(Arc::clone(&live.app));
    let instruction = "[tool] check this project";
    let send = |machine: &str| {
        let request = Request::post(format!("/api/projects/{id}/agent"))
            .header("authorization", "Bearer personal-test")
            .header("x-edit-device", machine)
            .header("x-edit-from-afar", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({"text": instruction}).to_string()))
            .unwrap();
        door.clone().oneshot(request)
    };
    assert_eq!(send("other-computer").await.unwrap().status(), 403);
    assert!(live.log().is_empty());
    let machine = edit_server::accounts::machine_id();
    assert_eq!(send(&machine).await.unwrap().status(), 200);
    let chat = live.idle(&id).await;
    assert_eq!(user_texts(&chat), [instruction]);
    let log = live.log();
    let calls: Vec<_> = log
        .iter()
        .filter(|row| row["mcp"] == "get_project")
        .collect();
    assert_eq!(calls.len(), 1, "{chat:#}");
    assert_eq!(calls[0]["error"], false);
    assert!(calls[0]["text"].as_str().unwrap().contains("On the Mini"));
    assert_eq!(
        calls[0]["url"],
        format!(
            "http://127.0.0.1:{}/mcp?project={id}&by=edit",
            live.server.addr.port()
        )
    );
    // Stopped through the tunnel: the chat says whether it was the person or their assistant.
    live.app
        .tunnel
        .trust_bot_for_tests("bot-test", "person-test", false);
    for (token, words) in [
        ("personal-test", "Stopped by you."),
        ("bot-test", "Stopped by Test bot, your connected assistant."),
    ] {
        live.say(&id, "[slow 30] go").await;
        live.until_chat(&id, "the turn to run", running).await;
        let request = Request::post(format!("/api/projects/{id}/agent/stop"))
            .header("authorization", format!("Bearer {token}"))
            .header("x-edit-device", machine.as_str())
            .header("x-edit-from-afar", "1")
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();
        assert_eq!(door.clone().oneshot(request).await.unwrap().status(), 200);
        let chat = live.idle(&id).await;
        assert_eq!(
            chat["entries"].as_array().unwrap().last().unwrap()["text"],
            words
        );
    }
    live.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turn_streams_over_the_socket_calls_edit_and_is_kept_in_the_chat_file() {
    if !python() {
        return;
    }
    let home = Home::new();
    let live = Live::start(&home, |_| {}).await;
    let id = live.project("Bodycam one").await;
    let mut socket = live.socket().await;

    let sent = live.say(&id, "[tool] tighten the intro").await;
    assert_eq!(sent, json!({ "ok": true }));
    let chat = live.idle(&id).await;

    // Claude Code was started as the agent panel starts it, Edit's MCP server (this project, Edit's own) its tools.
    let log = live.log();
    let argv = starts(&log).remove(0);
    for word in [
        "--input-format",
        "--output-format",
        "--verbose",
        "--include-partial-messages",
    ] {
        assert!(argv.iter().any(|one| one == word), "{word}: {argv:?}");
    }
    assert_eq!(flag(&argv, "--input-format"), Some("stream-json"));
    assert_eq!(flag(&argv, "--output-format"), Some("stream-json"));
    assert_eq!(flag(&argv, "--permission-mode"), Some("dontAsk"));
    assert!(flag(&argv, "--model").is_some(), "{argv:?}");
    assert!(flag(&argv, "--resume").is_none(), "a new chat: {argv:?}");
    let config: Value = serde_json::from_str(flag(&argv, "--mcp-config").unwrap()).unwrap();
    let edit = &config["mcpServers"]["edit"];
    assert_eq!(
        edit["url"],
        format!(
            "http://127.0.0.1:{}/mcp?project={id}&by=edit",
            live.server.addr.port()
        )
    );
    assert_eq!(edit["headers"]["X-Edit-Token"], live.token);
    assert!(flag(&argv, "--system-prompt")
        .unwrap()
        .contains("THIS PROJECT: \"Bodycam one\""));
    assert!(flag(&argv, "--allowedTools").unwrap().contains("mcp__edit"));
    // In the project's own folder.
    let cwd = log.iter().find_map(|line| line["cwd"].as_str()).unwrap();
    assert!(cwd.ends_with("effects"), "{cwd}");

    // The stand-in reached Edit's tools with what it was given.
    let called = log
        .iter()
        .find(|line| line["mcp"] == "get_project")
        .unwrap();
    assert_eq!(called["error"], false, "{called}");
    assert!(
        called["text"].as_str().unwrap().contains("Bodycam one"),
        "{called}"
    );

    // The chat: the person's words, the tool, the answer; the conversation's thread kept.
    assert_eq!(user_texts(&chat), ["[tool] tighten the intro"]);
    assert!(!entries(&chat, "tool").is_empty(), "{chat:#}");
    let answers: Vec<&str> = entries(&chat, "assistant")
        .iter()
        .filter_map(|entry| entry["text"].as_str())
        .collect();
    assert!(answers.contains(&"Done."), "{chat:#}");
    let session = log
        .iter()
        .find_map(|line| line["session"].as_str())
        .unwrap()
        .to_owned();

    // The page heard it as it went.
    let mut heard = Vec::new();
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(5) {
        let Ok(Some(Ok(message))) =
            tokio::time::timeout(Duration::from_millis(500), socket.next()).await
        else {
            break;
        };
        if let Message::Text(text) = message {
            let event: Value = serde_json::from_str(&text).unwrap();
            if event["type"] == "agent" && event["project"] == id.as_str() {
                heard.push(event);
            }
        }
    }
    let events: Vec<&str> = heard
        .iter()
        .filter_map(|one| one["event"].as_str())
        .collect();
    assert!(events.contains(&"status"), "{events:?}");
    assert!(
        heard.iter().any(|one| one["entry"]["kind"] == "tool"),
        "a tool call was streamed: {heard:#?}"
    );
    assert!(
        heard.iter().any(|one| one["entry"]["kind"] == "assistant"),
        "the answer was streamed: {heard:#?}"
    );

    // Kept in the chat file, in Bun's format, so chat sync carries it.
    let file = home.path().join("projects").join(format!("{id}.chat.json"));
    let started = Instant::now();
    let saved = loop {
        let saved: Value = std::fs::read_to_string(&file)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Value::Null);
        let answered = entries(&saved, "assistant")
            .iter()
            .any(|entry| entry["text"] == "Done.");
        if saved["thread"] == session.as_str() && answered {
            break saved;
        }
        assert!(started.elapsed() < PATIENCE, "{saved:#}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(saved["provider"], "claude");
    assert!(saved["savedAt"].as_f64().unwrap() > 0.0, "{saved:#}");
    assert_eq!(user_texts(&saved), ["[tool] tighten the intro"]);

    // The next message goes on with the same conversation.
    live.say(&id, "and the outro").await;
    live.until_log("a second turn", |log| starts(log).len() == 2)
        .await;
    let chat = live.idle(&id).await;
    let argv = starts(&live.log()).remove(1);
    assert_eq!(flag(&argv, "--resume"), Some(session.as_str()));
    assert_eq!(
        user_texts(&chat),
        ["[tool] tighten the intro", "and the outro"]
    );

    // A failed turn says why in the chat.
    live.say(&id, "[error the footage folder is gone]").await;
    let chat = live
        .until_chat(&id, "the error", |chat| {
            !running(chat) && !entries(chat, "error").is_empty()
        })
        .await;
    let said = entries(&chat, "error")[0]["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(said.contains("the footage folder is gone"), "{said}");
    live.stop().await;
}

// ── The queue, steering, pause, resume, stop ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_sent_while_a_turn_runs_is_queued_once_then_sent() {
    if !python() {
        return;
    }
    let home = Home::new();
    let live = Live::start(&home, |_| {}).await;
    let id = live.project("Queue").await;
    live.say(&id, "[slow 1.5] first").await;
    live.until_chat(&id, "the turn to run", running).await;

    let body = json!({ "text": "second", "send_id": "page-1", "playhead": "42.5" });
    let route = format!("/api/projects/{id}/agent");
    let (queued, concurrent) = tokio::join!(
        live.post(&route, body.clone()),
        live.post(&route, body.clone())
    );
    assert_eq!(
        queued, concurrent,
        "overlapping retries must name the same queue item"
    );
    assert_eq!(queued["ok"], true);
    assert_eq!(queued["queued"]["text"], "second");
    assert_eq!(queued["queued"]["playhead"], 42.5);
    assert_eq!(queued["queued"]["send_id"], "page-1");
    let qid = queued["queued"]["id"].as_str().unwrap().to_owned();
    // Sent again (its answer lost): the first one's answer, not a second message.
    let again = live.post(&format!("/api/projects/{id}/agent"), body).await;
    assert_eq!(again["queued"]["id"], qid.as_str());
    let chat = live.chat(&id).await;
    assert_eq!(chat["queue"].as_array().unwrap().len(), 1, "{chat:#}");

    // A send id that isn't one is refused.
    let (status, refused) = live
        .send(
            reqwest::Method::POST,
            &format!("/api/projects/{id}/agent"),
            Some(json!({ "text": "x", "send_id": "no spaces" })),
        )
        .await;
    assert_eq!(status, 400);
    assert_eq!(
        refused["error"],
        "send_id is up to 100 letters, digits, dashes and underscores"
    );

    // The queued message goes once the turn ends, in the same conversation.
    let chat = live
        .until_chat(&id, "the queued message to run", |chat| {
            !running(chat)
                && user_texts(chat).len() == 2
                && chat["queue"].as_array().is_none_or(Vec::is_empty)
        })
        .await;
    assert_eq!(user_texts(&chat), ["[slow 1.5] first", "second"]);
    let log = live.log();
    let argv = starts(&log);
    assert_eq!(argv.len(), 2);
    let first = log
        .iter()
        .find_map(|line| line["session"].as_str())
        .unwrap();
    assert_eq!(flag(&argv[1], "--resume"), Some(first));
    assert_eq!(live.prompts().len(), 2);
    // Sent once more after it went: still the one message.
    let late = live
        .post(
            &format!("/api/projects/{id}/agent"),
            json!({ "text": "second", "send_id": "page-1" }),
        )
        .await;
    assert_eq!(late, json!({ "ok": true }));
    assert_eq!(user_texts(&live.chat(&id).await).len(), 2);
    live.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn steering_stops_the_turn_and_sends_the_queued_message_in_its_place() {
    if !python() {
        return;
    }
    let home = Home::new();
    let live = Live::start(&home, |_| {}).await;
    let id = live.project("Steer").await;
    live.say(&id, "[slow 30] the long way").await;
    live.until_log("the turn to start", |log| {
        log.iter().any(|line| line["prompt"].is_string())
    })
    .await;
    let queued = live.say(&id, "do this instead").await;
    let qid = queued["queued"]["id"].as_str().unwrap().to_owned();

    let started = Instant::now();
    let steered = live
        .post(
            &format!("/api/projects/{id}/agent/queue/{qid}/steer"),
            json!({}),
        )
        .await;
    assert_eq!(steered, json!({ "ok": true }));
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "steering waited out the turn"
    );
    let chat = live
        .until_chat(&id, "the steered message to run", |chat| {
            !running(chat) && user_texts(chat).len() == 2
        })
        .await;
    assert_eq!(
        user_texts(&chat),
        ["[slow 30] the long way", "do this instead"]
    );
    assert!(
        chat["queue"].as_array().is_none_or(Vec::is_empty),
        "{chat:#}"
    );
    let log = live.log();
    assert!(log.iter().any(|line| line["interrupt"] == true), "{log:#?}");
    let first = log
        .iter()
        .find_map(|line| line["session"].as_str())
        .unwrap();
    assert_eq!(flag(&starts(&log)[1], "--resume"), Some(first));
    // A message that isn't queued can't be steered.
    let (status, _) = live
        .send(
            reqwest::Method::POST,
            &format!("/api/projects/{id}/agent/queue/{qid}/steer"),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, 500);
    live.stop().await;
}

/// A person's bot asks for an update now: the agents working are paused for it and carry on after, but not one a
/// person had paused or resumed themselves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agents_paused_for_an_update_carry_on_after_it() {
    if !python() {
        return;
    }
    let home = Home::new();
    let live = Live::start(&home, |_| {}).await;
    let working = live.project("Working").await;
    let theirs = live.project("Paused by a person").await;
    live.post(&format!("/api/projects/{theirs}/agent/pause"), json!({}))
        .await;
    live.say(&working, "[slow 30] cut the b-roll").await;
    live.until_log("the turn to start", |log| {
        log.iter().any(|line| line["prompt"].is_string())
    })
    .await;

    let mut asked = std::collections::BTreeSet::new();
    edit_server::update_paused::pause_agents(&live.app, &mut asked).await;
    live.idle(&working).await;
    assert!(live.app.agent.paused(&working));
    assert!(edit_server::update::turns_running(&live.app).is_empty());
    let kept = home.path().join("update-paused.json");
    let noted: Value = serde_json::from_str(&std::fs::read_to_string(&kept).unwrap()).unwrap();
    assert_eq!(noted, json!([working]));

    edit_server::update_paused::carry_on(&live.app).await;
    live.until_log("the paused turn to carry on", |log| {
        log.iter().filter(|line| line["prompt"].is_string()).count() == 2
    })
    .await;
    assert!(live.prompts()[1].contains("You were paused while working on this request"));
    assert!(!live.app.agent.paused(&working));
    assert!(live.app.agent.paused(&theirs), "a person's own pause stays");
    assert!(!kept.exists());
    // Asked once: a chat going again isn't paused for the same update twice.
    edit_server::update_paused::pause_agents(&live.app, &mut asked).await;
    assert!(!live.app.agent.paused(&working));
    live.stop().await;
}

/// One a person pauses while an update holds it stays paused after: the update's own pause was over the same edit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_edit_paused_by_a_person_during_an_update_stays_paused() {
    if !python() {
        return;
    }
    let home = Home::new();
    let live = Live::start(&home, |_| {}).await;
    let id = live.project("Held").await;
    live.say(&id, "[slow 30] cut the b-roll").await;
    live.until_log("the turn to start", |log| {
        log.iter().any(|line| line["prompt"].is_string())
    })
    .await;
    let mut asked = std::collections::BTreeSet::new();
    edit_server::update_paused::pause_agents(&live.app, &mut asked).await;
    live.idle(&id).await;
    live.post(&format!("/api/projects/{id}/agent/pause"), json!({}))
        .await;
    edit_server::update_paused::carry_on(&live.app).await;
    assert!(live.app.agent.paused(&id));
    assert_eq!(live.prompts().len(), 1, "nothing carried on");
    live.stop().await;
}

/// An edit that goes on on another computer leaves no pause behind, and its first message goes with it once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_holds_an_edit_goes_with_it_to_another_computer() {
    if !python() {
        return;
    }
    let home = Home::new();
    let live = Live::start(&home, |_| {}).await;
    let id = live.project("Moved").await;
    let pause = format!("/api/projects/{id}/agent/pause");
    live.post(&pause, json!({})).await;
    live.post(
        &format!("/api/projects/{id}/first-prompt"),
        json!({ "text": "Start the editing workflow." }),
    )
    .await;
    let over = live.post(&pause, json!({ "over": true })).await;
    assert_eq!(
        over,
        json!({ "ok": true, "paused": false, "first": "Start the editing workflow." })
    );
    assert!(!live.app.agent.paused(&id));
    let again = live.post(&pause, json!({ "over": true })).await;
    assert_eq!(again["first"], Value::Null);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(live.prompts().is_empty(), "nothing was started here");

    // Its name alone, over nothing else.
    let named = live
        .send(
            reqwest::Method::PUT,
            &format!("/api/projects/{id}/name"),
            Some(json!({ "name": "  The right name " })),
        )
        .await;
    assert_eq!((named.0, &named.1["name"]), (200, &json!("The right name")));
    assert_eq!(
        live.get(&format!("/api/host/projects/{id}/state")).await["name"],
        "The right name"
    );
    for name in ["  ", "a\nb"] {
        let (status, _) = live
            .send(
                reqwest::Method::PUT,
                &format!("/api/projects/{id}/name"),
                Some(json!({ "name": name })),
            )
            .await;
        assert_eq!(status, 400);
    }
    live.stop().await;
}

/// A turn that ends with a question says what it asks until the next one starts, across a restart too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_an_agent_asks_is_kept_until_its_next_turn() {
    if !python() {
        return;
    }
    let home = Home::new();
    let live = Live::start(&home, |_| {}).await;
    let id = live.project("Asks").await;
    let state = format!("/api/host/projects/{id}/state");
    live.say(&id, "[ask Which county is it]").await;
    let until = std::time::Instant::now() + Duration::from_secs(30);
    while live.get(&state).await["agent"]["asks"] != "Which county is it?" {
        assert!(std::time::Instant::now() < until, "it was never said");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    live.flush().await;
    let kept: Value =
        serde_json::from_str(&std::fs::read_to_string(home.path().join("asks.json")).unwrap())
            .unwrap();
    assert_eq!(kept[&id][0], "Which county is it?");
    live.say(&id, "[slow 30] Kent").await;
    assert_eq!(live.get(&state).await["agent"]["asks"], Value::Null);
    live.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_resume_cancel_and_stop() {
    if !python() {
        return;
    }
    let home = Home::new();
    let live = Live::start(&home, |_| {}).await;
    let id = live.project("Pause").await;

    // Resume with nothing paused says so.
    let (status, said) = live
        .send(
            reqwest::Method::POST,
            &format!("/api/projects/{id}/agent/resume"),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, 500);
    assert_eq!(said["error"], "the agent isn't paused");

    live.say(&id, "[slow 30] cut the b-roll").await;
    live.until_log("the turn to start", |log| {
        log.iter().any(|line| line["prompt"].is_string())
    })
    .await;

    // A queued message, cancelled.
    let queued = live.say(&id, "never mind this").await;
    let qid = queued["queued"]["id"].as_str().unwrap().to_owned();
    let cancelled = live
        .post(
            &format!("/api/projects/{id}/agent/queue/{qid}/cancel"),
            json!({}),
        )
        .await;
    assert_eq!(cancelled, json!({ "ok": true, "cancelled": true }));
    let again = live
        .post(
            &format!("/api/projects/{id}/agent/queue/{qid}/cancel"),
            json!({}),
        )
        .await;
    assert_eq!(again["cancelled"], false);

    // Pause: the turn interrupted, its conversation kept, the project noted paused.
    let paused = live
        .post(&format!("/api/projects/{id}/agent/pause"), json!({}))
        .await;
    assert_eq!(paused, json!({ "ok": true, "paused": true }));
    live.idle(&id).await;
    assert!(live.log().iter().any(|line| line["interrupt"] == true));
    live.flush().await;
    let kept: Value =
        serde_json::from_str(&std::fs::read_to_string(home.path().join("paused.json")).unwrap())
            .unwrap();
    assert_eq!(kept, json!([id]));

    // Resume: a new turn on the same conversation, told what it was doing.
    let resumed = live
        .post(&format!("/api/projects/{id}/agent/resume"), json!({}))
        .await;
    assert_eq!(resumed, json!({ "ok": true, "paused": false }));
    let log = live
        .until_log("the resumed turn", |log| {
            log.iter().filter(|line| line["prompt"].is_string()).count() == 2
        })
        .await;
    let prompts = live.prompts();
    assert!(
        prompts[1]
            .contains("You were paused while working on this request: [slow 30] cut the b-roll"),
        "{prompts:?}"
    );
    let first = log
        .iter()
        .find_map(|line| line["session"].as_str())
        .unwrap();
    assert_eq!(flag(&starts(&log)[1], "--resume"), Some(first));
    live.flush().await;
    let kept: Value =
        serde_json::from_str(&std::fs::read_to_string(home.path().join("paused.json")).unwrap())
            .unwrap();
    assert_eq!(kept, json!([]));

    // Stop: the turn ends now, its queue dropped.
    live.until_chat(&id, "the resumed turn to run", running)
        .await;
    live.say(&id, "queued behind it").await;
    let stopped = live
        .post(&format!("/api/projects/{id}/agent/stop"), json!({}))
        .await;
    assert_eq!(stopped["ok"], true);
    assert_eq!(stopped["dropped"], 1);
    let chat = live.idle(&id).await;
    assert!(
        chat["queue"].as_array().is_none_or(Vec::is_empty),
        "{chat:#}"
    );
    // The chat says who it was: the page's Stop, then the edit command's.
    let said = |chat: &Value| chat["entries"].as_array().unwrap().last().unwrap()["text"].clone();
    assert_eq!(said(&chat), "Stopped by you.");
    live.say(&id, "[slow 30] once more").await;
    live.until_chat(&id, "the next turn to run", running).await;
    live.post(
        &format!("/api/projects/{id}/agent/stop?from=command"),
        json!({}),
    )
    .await;
    assert_eq!(said(&live.idle(&id).await), "Stopped by the edit command.");
    live.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_reads_queued_revisions_before_returning_to_an_old_export() {
    if !python() {
        return;
    }
    let home = Home::new();
    let live = Live::start(&home, |_| {}).await;
    let id = live.project("Queued revisions").await;
    let root = format!("/api/projects/{id}/agent");
    let original = "[slow 3] export and share the cut";
    live.say(&id, original).await;
    live.until_log("the original request", |log| {
        log.iter().any(|l| l["prompt"].is_string())
    })
    .await;
    live.post(&format!("{root}/pause"), json!({})).await;
    live.idle(&id).await;
    let revision = "[slow 2] replace the intro sound";
    let later = "fix the outro title";
    let item = json!({"text":revision,"send_id":"intro-1","playhead":"42.5"});
    let first = live.post(&root, item.clone()).await;
    assert_eq!(first["queued"]["send_id"], "intro-1");
    assert_eq!(live.say(&id, later).await["queued"]["text"], later);
    assert_eq!(live.prompts().len(), 1);

    live.post(&format!("{root}/resume"), json!({})).await;
    live.until_chat(&id, "the first revision to start", |chat| {
        running(chat) && user_texts(chat).last().is_some_and(|text| text == revision)
    })
    .await;
    for name in ["export", "share_for_review"] {
        let result = edit_server::mcp::call(
            &live.app,
            name,
            json!({}),
            Some(id.clone()),
            edit_server::mcp::Caller::in_app(),
        )
        .await;
        let message = result.unwrap_err().message();
        assert!(
            message.contains("revisions are queued"),
            "{name}: {message}"
        );
    }
    let chat = live
        .until_chat(&id, "the queued edits to finish", |chat| {
            !running(chat)
                && user_texts(chat).len() >= 3
                && chat["queue"].as_array().is_none_or(Vec::is_empty)
        })
        .await;
    let log = live.log();
    let prompts = live.prompts();
    let retried = live.post(&root, item).await;
    live.stop().await;
    assert_eq!(
        prompts.len(),
        3,
        "an automatic replay ran before the requested edits: {prompts:?}"
    );
    assert!(prompts[1].contains(revision), "{prompts:?}");
    assert!(prompts[2].contains(later), "{prompts:?}");
    assert_eq!(user_texts(&chat), [original, revision, later]);
    assert!(retried["queued"].is_null());
    let session = log
        .iter()
        .find_map(|line| line["session"].as_str())
        .unwrap();
    assert_eq!(flag(&starts(&log)[1], "--resume"), Some(session));
}

/// Paused while its footage still comes in: its first message and what Edit sends by itself wait for the resume (#246).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_starts_on_a_paused_project_until_its_resumed() {
    if !python() {
        return;
    }
    let home = Home::new();
    let live = Live::start(&home, |_| {}).await;
    let id = live.project("Paused early").await;
    live.post(&format!("/api/projects/{id}/agent/pause"), json!({}))
        .await;
    live.post(
        &format!("/api/projects/{id}/first-prompt"),
        json!({ "text": "Start the editing workflow." }),
    )
    .await;
    edit_server::agent::send(&live.app, &id, "(Edit, automatically) Research the case.")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(live.prompts().is_empty(), "{:?}", live.prompts());
    assert!(!live.app.agent.running(&id));
    assert!(edit_server::local::first_prompt(live.app.store.home(), &id).is_some());

    live.post(&format!("/api/projects/{id}/agent/resume"), json!({}))
        .await;
    live.until_log("both to be sent once it's resumed", |log| {
        log.iter().filter(|line| line["prompt"].is_string()).count() == 2
    })
    .await;
    assert!(edit_server::local::first_prompt(live.app.store.home(), &id).is_none());
    live.stop().await;
}

// ── Slots and first prompts ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_prompts_wait_for_a_slot_and_go_oldest_first() {
    if !python() {
        return;
    }
    let home = Home::new();
    let live = Live::start(&home, |timing| timing.slots = Some(1)).await;
    let busy = live.project("Busy").await;
    let older = live.project("Older").await;
    let newer = live.project("Newer").await;

    live.say(&busy, "[slow 60] busy work").await;
    live.until_chat(&busy, "the turn to run", running).await;
    let (status, response) = live
        .send(
            reqwest::Method::POST,
            &format!("/api/channels/other/projects/{busy}"),
            None,
        )
        .await;
    assert_eq!(status, 409, "{response}");
    assert!(
        response.to_string().contains("Its agent is working"),
        "{response}"
    );
    live.post(
        &format!("/api/projects/{older}/first-prompt"),
        json!({ "text": "first for older" }),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    live.post(
        &format!("/api/projects/{newer}/first-prompt"),
        json!({ "text": "first for newer" }),
    )
    .await;

    // Held for the one slot, and `edit agents` says so.
    let started = Instant::now();
    let host = loop {
        let host = live.get("/api/host/agents").await;
        let waiting = host["waiting"].as_array().unwrap();
        if waiting.len() == 2 && waiting.iter().all(|one| one["why"].is_string()) {
            break host;
        }
        assert!(started.elapsed() < PATIENCE, "{host:#}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(host["cap"], 1);
    let running_now = host["running"].as_array().unwrap();
    assert_eq!(running_now.len(), 1, "{host:#}");
    assert_eq!(running_now[0]["project"], busy.as_str());
    assert_eq!(running_now[0]["name"], "Busy");
    let statuses = live.get("/api/projects/status").await;
    assert_eq!(statuses[&busy]["working"], true);
    assert!(statuses[&busy]["working_line"]
        .as_str()
        .is_some_and(|line| line.starts_with("working")));
    assert_eq!(statuses[&older]["working"], false);
    let waiting = host["waiting"].as_array().unwrap();
    assert_eq!(waiting[0]["project"], older.as_str());
    assert_eq!(waiting[1]["project"], newer.as_str());
    assert!(
        waiting[0]["why"]
            .as_str()
            .unwrap()
            .contains("the most this machine runs at once"),
        "{host:#}"
    );
    assert!(live.prompts().iter().all(|one| !one.contains("first for")));

    // The busy turn ends: the older goes, then the newer.
    let stopped = live
        .post(&format!("/api/projects/{busy}/agent/stop"), json!({}))
        .await;
    assert_eq!(stopped["ok"], true);
    live.until_log("both first prompts", |_| {
        let prompts = live.prompts();
        prompts
            .iter()
            .filter(|one| one.contains("first for"))
            .count()
            == 2
    })
    .await;
    let prompts = live.prompts();
    let older_at = prompts
        .iter()
        .position(|one| one.contains("first for older"))
        .unwrap();
    let newer_at = prompts
        .iter()
        .position(|one| one.contains("first for newer"))
        .unwrap();
    assert!(older_at < newer_at, "{prompts:?}");
    live.idle(&older).await;
    live.idle(&newer).await;
    assert_eq!(user_texts(&live.chat(&older).await), ["first for older"]);
    // Sent, so forgotten.
    let started = Instant::now();
    loop {
        let left: Value = serde_json::from_str(
            &std::fs::read_to_string(home.path().join("first-prompts.json"))
                .unwrap_or_else(|_| "{}".into()),
        )
        .unwrap();
        if left == json!({}) {
            break;
        }
        assert!(started.elapsed() < PATIENCE, "{left}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let host = live.get("/api/host/agents").await;
    assert_eq!(host["waiting"], json!([]));
    let statuses = live.get("/api/projects/status").await;
    assert_eq!(statuses[&busy]["working"], false);
    assert!(statuses[&busy]["working_line"].is_null());
    live.stop().await;
}

// ── Models, status, setup ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_setup_stays_ready_while_a_saved_failure_is_rechecked() {
    let home = Home::new();
    let saved = home.path().join("agent/claude-support.json");
    std::fs::create_dir_all(saved.parent().unwrap()).unwrap();
    std::fs::write(
        &saved,
        r#"{"state":{"phase":"error","error":"network unavailable"}}"#,
    )
    .unwrap();
    let live = Live::start(&home, |_| {}).await;
    live.app
        .agent
        .use_claude(Some(write_setup_probe(home.path())));
    let setup = "/api/agent/claude";
    assert_eq!(live.get(setup).await["phase"], "idle");

    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let status = live.get(setup).await;
            if status["phase"] == "ready" {
                assert_eq!(status["error"], Value::Null);
                break;
            }
            assert_eq!(status["phase"], "idle", "{status:#}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the quiet five-second launch retry published ready");
    let state: Value = serde_json::from_slice(&std::fs::read(saved).unwrap()).unwrap();
    assert_eq!(state["unverified"], true);
    live.stop().await;
}

fn write_setup_probe(home: &Path) -> PathBuf {
    let fake = home.join("setup-probe");
    common::program::test_program(&fake, "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 2.1.99; exit 0; fi\necho 'getaddrinfo ENOTFOUND'\nexit 1\n");
    fake
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn models_survive_a_missing_claude_and_recover_without_changing_the_default() {
    use edit_server::{codex, opencode};

    if !python() {
        return;
    }
    let home = Home::new();
    let live = Live::start(&home, |_| {}).await;
    let path = "/api/agent/models";
    let missing = home.path().join("missing");
    let ready = home.path().join("ready");
    common::program::test_program(&ready, "#!/bin/sh\necho 1.2.3\n");
    let agent = &live.app.agent;
    agent.use_claude(Some(missing.clone()));
    agent.use_opencode(Some(missing.clone()));
    agent.use_codex(Some(missing.clone()));
    let (status, _) = live.send(reqwest::Method::GET, path, None).await;
    assert_ne!(status, 200);

    agent.use_codex(Some(ready.clone()));
    let list = live.get(path).await;
    assert_eq!(list["provider"], "codex");
    assert_eq!(list["models"], json!([]));
    assert_eq!(list["rows"].as_array().unwrap().len(), 1);
    assert_eq!(list["rows"][0]["alias"], codex::MODEL);
    assert_eq!(list["rows"][0]["efforts"], json!([codex::EFFORT]));
    agent.use_opencode(Some(ready));
    agent.use_codex(Some(missing));
    let other = live.get("/api/agent/models?refresh=true").await;
    assert_eq!(other["provider"], "opencode");
    assert_eq!(
        other["rows"].as_array().unwrap().len(),
        opencode::MODELS.len()
    );
    live.flush().await;
    assert!(!home.path().join("agent/claude-models.json").exists());

    agent.use_claude(Some(home.path().join("fake-claude")));
    let back = live.get(path).await;
    assert_eq!(back["provider"], "claude");
    assert_eq!(back["models"][0]["id"], "opus");
    assert_eq!(back["default"], list["default"]);
    assert!(back["rows"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["alias"] == opencode::MODELS[0]));
    live.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn models_status_and_what_a_message_may_ask_for() {
    if !python() {
        return;
    }
    let home = Home::new();
    let live = Live::start(&home, |_| {}).await;
    let id = live.project("Models").await;

    let status = live.get("/api/agent").await;
    assert_eq!(status["ready"], true, "{status:#}");
    assert_eq!(status["state"], "ready");
    let setup = live.get("/api/setup").await;
    let claude = setup["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["id"] == "claude")
        .unwrap()
        .clone();
    assert_eq!(claude["ok"], true, "{setup:#}");

    // Claude Code's own model list, through its initialize answer.
    let models = live.get("/api/agent/models?refresh=true").await;
    let ids: Vec<&str> = models["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|model| model["id"].as_str())
        .collect();
    assert_eq!(ids, ["opus", "sonnet"]);
    assert_eq!(
        models["models"][1]["efforts"],
        json!(["low", "medium", "high"])
    );
    assert_eq!(models["provider"], "claude");
    live.flush().await;
    assert!(home.path().join("agent/claude-models.json").exists());

    // The person's pick, and a project's own.
    let choice = live.get("/api/models").await;
    assert!(choice.is_object(), "{choice}");
    let (status, saved) = live
        .send(
            reqwest::Method::PUT,
            "/api/models",
            Some(json!({ "project": id, "model": "claude-sonnet-5-5" })),
        )
        .await;
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["projects"][&id], "claude-sonnet-5-6", "{saved:#}");
    assert_eq!(
        live.get("/api/models").await["projects"][&id],
        "claude-sonnet-5-6"
    );
    let (status, refused) = live
        .send(
            reqwest::Method::PUT,
            "/api/models",
            Some(json!({ "project": id })),
        )
        .await;
    assert_eq!(status, 400);
    assert_eq!(refused["error"], "expected {project, model}");
    let (status, _) = live
        .send(
            reqwest::Method::PUT,
            "/api/models",
            Some(json!(["not", "a", "choice"])),
        )
        .await;
    assert_eq!(status, 400);

    // What a message may ask for.
    let path = format!("/api/projects/{id}/agent");
    for (body, error) in [
        (json!({ "text": "   " }), "say something"),
        (json!({ "text": "go", "model": "gpt-9" }), ""),
    ] {
        let (status, said) = live
            .send(reqwest::Method::POST, &path, Some(body.clone()))
            .await;
        assert_eq!(status, 400, "{body}: {said}");
        if !error.is_empty() {
            assert_eq!(said["error"], error, "{body}");
        } else {
            assert!(said["error"].as_str().unwrap().contains("opus"), "{said}");
        }
    }
    let (status, _) = live
        .send(
            reqwest::Method::POST,
            "/api/agent/claude",
            Some(json!({ "action": "reinstall" })),
        )
        .await;
    assert_eq!(status, 400);
    let (status, _) = live
        .send(reqwest::Method::GET, "/api/projects/nope/agent", None)
        .await;
    assert_eq!(status, 404);

    // The model asked for rides its message into Claude Code's flags; a turn has no dollar or turn limit (an
    // older client's budget is ignored).
    live.post(
        &path,
        json!({ "text": "capped", "budget_usd": "7.5", "model": "sonnet", "effort": "low" }),
    )
    .await;
    live.until_log("the capped turn", |log| !starts(log).is_empty())
        .await;
    live.idle(&id).await;
    let argv = starts(&live.log()).remove(0);
    assert_eq!(flag(&argv, "--max-budget-usd"), None);
    assert_eq!(flag(&argv, "--max-turns"), None);
    assert_eq!(flag(&argv, "--model"), Some("sonnet"));
    assert_eq!(flag(&argv, "--effort"), Some("low"));
    let models = live.get("/api/agent/models").await;
    let used = models["used"].as_array().unwrap();
    assert_eq!(used.len(), 1, "{models:#}");
    assert_eq!(used[0]["model"], "sonnet");
    let host = live.get("/api/host/agents").await;
    assert_eq!(host["running"], json!([]));
    live.stop().await;
}

// ── Pictures ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_picture_the_agent_shows_is_kept_by_content_and_served() {
    if !python() {
        return;
    }
    let home = Home::new();
    let live = Live::start(&home, |_| {}).await;
    let id = live.project("Pictures").await;
    let folder = live.app.store.uploads_dir(&id);
    std::fs::create_dir_all(&folder).unwrap();
    let bytes = b"\x89PNG\r\n\x1a\nnot really a picture".to_vec();
    let file = folder.join("frame.png");
    std::fs::write(&file, &bytes).unwrap();

    live.say(&id, &format!("[picture {}]", file.display()))
        .await;
    let chat = live
        .until_chat(&id, "the picture to be placed", |chat| {
            entries(chat, "assistant").iter().any(|entry| {
                entry["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("/chat-pictures/"))
            })
        })
        .await;
    let text = entries(&chat, "assistant")
        .iter()
        .filter_map(|entry| entry["text"].as_str())
        .find(|text| text.contains("/chat-pictures/"))
        .unwrap()
        .to_owned();
    let start = text.find("](").unwrap() + 2;
    let address = &text[start..text[start..].find(')').unwrap() + start];
    assert!(
        address.starts_with(&format!("/api/projects/{id}/chat-pictures/")),
        "{address}"
    );
    let name = address.rsplit('/').next().unwrap();
    assert!(folder.join("chat-pictures").join(name).is_file());

    let response = live
        .http
        .get(format!("{}{address}", live.base))
        .header("x-edit-token", &live.token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(
        response.headers()["cache-control"],
        "private, max-age=31536000, immutable"
    );
    assert_eq!(response.headers()["content-type"], "image/png");
    assert_eq!(response.bytes().await.unwrap().to_vec(), bytes);

    let (status, said) = live
        .send(
            reqwest::Method::GET,
            &format!("/api/projects/{id}/chat-pictures/0123456789abcdef.png"),
            None,
        )
        .await;
    assert_eq!(status, 404);
    assert_eq!(said["error"], "No such picture.");
    let (status, _) = live
        .send(
            reqwest::Method::GET,
            &format!("/api/projects/{id}/chat-pictures/..%2Fframe.png"),
            None,
        )
        .await;
    assert_eq!(status, 404);
    live.stop().await;
}

// ── A new chat through MCP, and restarts ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn new_chat_ends_the_conversation_with_the_turn() {
    if !python() {
        return;
    }
    let home = Home::new();
    let live = Live::start(&home, |_| {}).await;
    let id = live.project("Fresh").await;
    live.say(&id, "[slow 1] one").await;
    live.until_chat(&id, "the turn to run", running).await;
    // The agent's own call, as Claude Code makes it.
    let answer = live
        .http
        .post(format!("{}/mcp?project={id}&by=edit", live.base))
        .header("x-edit-token", &live.token)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "new_chat", "arguments": {} } })
                .to_string(),
        )
        .send()
        .await
        .unwrap();
    let answer: Value = serde_json::from_slice(&answer.bytes().await.unwrap()).unwrap();
    assert_ne!(answer["result"]["isError"], true, "{answer:#}");
    assert!(answer["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("This conversation ends when your turn does"));
    live.until_chat(&id, "the chat to go", |chat| {
        !running(chat) && user_texts(chat).is_empty()
    })
    .await;
    live.say(&id, "two").await;
    live.until_log("the new conversation", |log| starts(log).len() == 2)
        .await;
    live.idle(&id).await;
    let argv = starts(&live.log()).remove(1);
    assert!(flag(&argv, "--resume").is_none(), "{argv:?}");
    live.stop().await;
}

// ── The sessions Claude Code keeps ──

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_agents_idle_sessions_no_chat_goes_on_with_are_swept() {
    let home = Home::new();
    let server = edit_server::serve(home.config()).await.unwrap();
    let app = Arc::clone(&server.app);
    let mut client = common::Client::open(&home);
    client.app = Arc::clone(&app);
    client.router = edit_server::http::router(Arc::clone(&app));
    let id = client.new_project("Swept").await;

    let root = tempfile::tempdir().unwrap();
    let real = |path: PathBuf| std::fs::canonicalize(&path).unwrap_or(path);
    let workspace = real(home.path().join("agent").join("workspace"));
    let media = real(home.path().join("media"));
    let named = |path: &Path| agent::sessions::folder_name(&path.to_string_lossy());
    let ours = root.path().join(named(&workspace));
    let effects = root.path().join(format!("{}-{id}-effects", named(&media)));
    let gone = root
        .path()
        .join(format!("{}-p1-gone-effects", named(&media)));
    let theirs = root.path().join("-Users-someone-code-thing");
    for folder in [&ours, &effects, &gone, &theirs] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let kept = "11111111-1111-4111-8111-111111111111";
    let old = "22222222-2222-4222-8222-222222222222";
    let effect_old = "33333333-3333-4333-8333-333333333333";
    std::fs::write(ours.join(format!("{kept}.jsonl")), "{}\n").unwrap();
    std::fs::write(ours.join(format!("{old}.jsonl")), "{}\n").unwrap();
    std::fs::create_dir_all(ours.join(old).join("tool-results")).unwrap();
    std::fs::write(effects.join(format!("{effect_old}.jsonl")), "{}\n").unwrap();
    std::fs::write(gone.join(format!("{old}.jsonl")), "{}\n").unwrap();
    std::fs::write(theirs.join(format!("{old}.jsonl")), "{}\n").unwrap();
    // The project's chat goes on with `kept`.
    std::fs::write(
        home.path().join("projects").join(format!("{id}.chat.json")),
        json!({ "provider": "claude", "thread": kept, "entries": [], "running": false, "savedAt": 1 }).to_string(),
    )
    .unwrap();

    let now = edit_server::files::now_ms();
    let fresh = agent::sessions::sweep(&app, root.path(), now, false);
    assert_eq!(
        fresh,
        agent::sessions::Swept::default(),
        "nothing is idle yet"
    );
    let later = now + agent::sessions::IDLE_MS + 60_000;
    let dry = agent::sessions::sweep(&app, root.path(), later, true);
    assert_eq!(dry.sessions, 3);
    assert!(ours.join(format!("{old}.jsonl")).exists());
    let swept = agent::sessions::sweep(&app, root.path(), later, false);
    assert_eq!(swept.sessions, 3);
    assert!(
        ours.join(format!("{kept}.jsonl")).exists(),
        "a chat goes on with it"
    );
    assert!(!ours.join(format!("{old}.jsonl")).exists());
    assert!(!ours.join(old).exists());
    assert!(!effects.join(format!("{effect_old}.jsonl")).exists());
    assert!(!gone.exists(), "a deleted project's folder goes");
    assert!(
        theirs.join(format!("{old}.jsonl")).exists(),
        "the person's own sessions stay"
    );
    server.stop().await;
}

/// #233: an agent stayed in its turn for five hours, looking at a render again and again.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_ends_on_long_work_and_edit_starts_the_next_when_its_over() {
    if !python() {
        return;
    }
    let home = Home::new();
    let live = Live::start(&home, |timing| {
        timing.wake = Some((Duration::from_millis(50), Duration::from_millis(150)));
    })
    .await;
    let id = live.project("Long work").await;
    let estimate = || {
        // A twentieth done in a minute: 19 more to go.
        let args = json!({
            "fraction": 0.05, "chunks_from": 0.0, "chunks_since_ms": edit_server::files::now_ms() - 60_000,
            "chunks_done": 1, "chunks_total": 100
        });
        args.as_object().unwrap().clone()
    };
    let begin = |args| {
        live.app
            .jobs
            .begin("clean", &id, args, "", Some("file 1 of 1"))
    };
    let waits = |log: &[Value]| log.iter().filter(|line| line["mcp"] == "wait").count();
    let saved = || {
        let file = live.app.agent.dir().join("wakes.json");
        let resume: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        resume.get(&id).is_some()
    };

    let job = begin(estimate());
    live.say(&id, "Clean it and finish the edit [wait]").await;
    let log = live
        .until_log("the wait's answer", |log| waits(log) == 1)
        .await;
    let said = log.iter().find(|line| line["mcp"] == "wait").unwrap();
    let said = said["text"].as_str().unwrap();
    assert!(said.contains("Edit starts you again by itself"), "{said}");
    live.idle(&id).await;
    live.flush().await;
    assert!(saved(), "a restart can continue the task");
    assert_eq!(live.prompts().len(), 1, "nothing starts while it runs");
    // `edit do --wait` isn't told it ended.
    let now = edit_server::waits::turn_now(&live.app, &id, None, None);
    assert!(
        now.line.contains("goes on once this is over"),
        "{}",
        now.line
    );

    live.app
        .jobs
        .settle(&job, edit_server::jobs::State::Done, None, None);
    live.until_log("the turn Edit starts", |_| live.prompts().len() == 2)
        .await;
    let prompt = live.prompts().remove(1);
    assert!(
        prompt.contains("What you were waiting for is over"),
        "{prompt}"
    );
    live.idle(&id).await;
    live.flush().await;
    assert!(!saved(), "it must only restart once");

    // A job can get its first estimate after the wait began.
    let job = begin(Default::default());
    live.say(&id, "And again [wait]").await;
    live.until_log("a wait without an estimate", |_| {
        live.app.agent.waits_now(&id)
    })
    .await;
    live.app.jobs.patch(&job, estimate());
    live.until_log("the second wait", |log| waits(log) == 2)
        .await;
    live.idle(&id).await;
    live.flush().await;
    assert!(saved(), "the new estimate should release the turn");
    // A message since then takes its place.
    live.say(&id, "Leave it").await;
    live.until_log("that message", |_| live.prompts().len() == 4)
        .await;
    live.app
        .jobs
        .settle(&job, edit_server::jobs::State::Done, None, None);
    live.idle(&id).await;
    live.flush().await;
    assert!(!saved(), "a new message supersedes the previous task");
    assert_eq!(live.prompts().len(), 4);

    // Zero asks for status only. It can't schedule a fresh turn.
    let job = begin(estimate());
    live.say(&id, "How far? [status]").await;
    let log = live.until_log("the status", |log| waits(log) == 3).await;
    let status = log.iter().rev().find(|line| line["mcp"] == "wait").unwrap();
    let said = status["text"].as_str().unwrap();
    assert!(said.starts_with("still running: "), "{said}");
    assert!(!said.contains("Edit starts you again"), "{said}");
    live.idle(&id).await;
    live.flush().await;
    assert!(!saved(), "asking for status must not schedule a turn");

    // A pasted link still gets progress updates, even with a long clean in the same wait.
    let link = edit_server::coming::begin(&live.app, edit_server::coming::Kind::Link, &id, "link");
    live.say(&id, "Tell me how far the download is [wait]")
        .await;
    live.until_log("the link progress wait", |log| {
        live.app.agent.waits_now(&id) || waits(log) == 4
    })
    .await;
    assert!(live.app.agent.waits_now(&id));
    drop(link);
    live.app
        .jobs
        .settle(&job, edit_server::jobs::State::Done, None, None);
    live.idle(&id).await;
    live.flush().await;
    assert!(!saved());

    // Neither a Stop nor a pause can leave a restart request on disk,
    // even between the turn ending and the next check of the job.
    let job = begin(estimate());
    for (count, action) in [(5, "stop"), (6, "pause")] {
        live.say(&id, "Finish when it's ready [wait]").await;
        live.until_log("a saved wait", |log| waits(log) == count)
            .await;
        live.idle(&id).await;
        live.flush().await;
        assert!(saved());
        live.post(&format!("/api/projects/{id}/agent/{action}"), json!({}))
            .await;
        live.flush().await;
        assert!(!saved(), "{action} left a restart pending");
    }
    live.app
        .jobs
        .settle(&job, edit_server::jobs::State::Done, None, None);
    assert_eq!(live.prompts().len(), 8);

    // Reopen the saved chats without starting any agent. Only the other
    // project's unfinished request should still be pending.
    let second = live.project("Still working").await;
    // The first easy frames can suggest one minute left. The turn must
    // also be released if a later estimate grows to nineteen minutes.
    let mut brief = estimate();
    brief.insert("fraction".to_owned(), json!(0.5));
    let key = live.app.jobs.begin("clean", &second, brief, "", None);
    live.say(&second, "Finish later [wait]").await;
    live.until_log("a wait on the short estimate", |_| {
        live.app.agent.waits_now(&second)
    })
    .await;
    live.app.jobs.patch(&key, estimate());
    live.until_log("the other project's wait", |log| waits(log) == 7)
        .await;
    live.idle(&second).await;
    live.flush().await;
    live.stop().await;
    let reopened = App::open(&home.config()).unwrap();
    for (key, pending) in [(&id, false), (&second, true)] {
        agent::ensure_loaded(&reopened, key).await;
        let now = edit_server::waits::turn_now(&reopened, key, None, None);
        assert_eq!(
            now.line.contains("goes on once this is over"),
            pending,
            "{}",
            now.line
        );
    }
}
