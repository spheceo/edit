//! Slice 6a: the MCP server and the agent's editing tools. JSON-RPC over `POST /mcp` (sessions, batches, 202 for
//! notifications, the tool list with its 15 tools loaded upfront, the `edit_project` prompt), the scoped per-token
//! servers, the edit tools on a project, a transactional `apply_edit_plan` and its revision check, `batch`,
//! `edit_history` and `undo_changes`, rendering and exporting through MCP, S6c's effect tools through MCP, and the
//! tools another slice brings answering in words. Rendering and exporting need a GPU: without one they say so and pass.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use common::{Answer, Client, Home, HOST};
use edit_server::mcp::registry::CORE_TOOLS;
use edit_server::mcp::scoped::{Call, Server, Session, ToolFuture};
use serde_json::{json, Value};

/// A JSON-RPC body posted to `path` (with a session when given).
async fn post(client: &Client, path: &str, body: &Value, session: Option<&str>) -> Answer {
    let mut request = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::HOST, HOST)
        .header("x-edit-token", &client.token)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(session) = session {
        request = request.header("mcp-session-id", session);
    }
    client
        .send(request.body(Body::from(body.to_string())).unwrap())
        .await
}

/// Tool `name` called as Edit's own agent on project `id`: (failed, its words).
async fn tool(client: &Client, id: &str, name: &str, args: Value) -> (bool, String) {
    let answer = post(
        client,
        &format!("/mcp?project={id}&by=edit"),
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": args } }),
        None,
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let result = answer.json()["result"].clone();
    assert!(result.is_object(), "{}", answer.text());
    (result["isError"] == json!(true), words(&result))
}

/// Tool `name` that has to succeed: its words.
async fn ok(client: &Client, id: &str, name: &str, args: Value) -> String {
    let (failed, said) = tool(client, id, name, args).await;
    assert!(!failed, "{name} failed: {said}");
    said
}

/// Tool `name` that has to fail: its words.
async fn refused(client: &Client, id: &str, name: &str, args: Value) -> String {
    let (failed, said) = tool(client, id, name, args).await;
    assert!(failed, "{name} should have failed: {said}");
    said
}

fn words(result: &Value) -> String {
    result["content"]
        .as_array()
        .map(|content| {
            content
                .iter()
                .filter_map(|item| item["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// The id after "added clip ".
fn added(said: &str) -> String {
    said.trim_start_matches("added clip ")
        .split_whitespace()
        .next()
        .unwrap()
        .to_owned()
}

fn gpu() -> bool {
    match edit_engine::render::new_renderer(64, 64) {
        Ok(_) => true,
        Err(error) => {
            eprintln!("skipped: no GPU here ({error})");
            false
        }
    }
}

// ── The protocol ──

#[tokio::test]
async fn initialize_batches_notifications_and_the_tool_list() {
    let home = Home::new();
    let client = Client::open(&home);
    let started = post(
        &client,
        "/mcp",
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-03-26", "clientInfo": { "name": "codex" } } }),
        None,
    )
    .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.text());
    let session = started.header("mcp-session-id").unwrap().to_owned();
    assert_eq!(session.len(), 36, "{session}");
    assert_eq!(session.as_bytes()[14], b'4', "a v4 UUID: {session}");
    assert_eq!(client.app.mcp.session(&session).as_deref(), Some("codex"));
    let result = &started.json()["result"];
    assert_eq!(result["protocolVersion"], "2025-03-26");
    assert_eq!(result["serverInfo"]["name"], "edit");
    assert!(result["instructions"].as_str().unwrap().len() > 1000);
    assert_eq!(result["capabilities"]["tools"]["listChanged"], false);

    // A version it doesn't know is answered with 2025-06-18; 2025-11-25 is known.
    for (asked, answered) in [
        ("1999-01-01", "2025-06-18"),
        ("2025-11-25", "2025-11-25"),
        ("2024-11-05", "2024-11-05"),
    ] {
        let again = post(
            &client,
            "/mcp?by=edit",
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "initialize", "params": { "protocolVersion": asked } }),
            None,
        )
        .await;
        assert_eq!(again.json()["result"]["protocolVersion"], answered);
        // Edit's own agent has no session.
        assert!(again.header("mcp-session-id").is_none());
    }

    // A notification: 202, nothing said.
    let noted = post(
        &client,
        "/mcp",
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        Some(&session),
    )
    .await;
    assert_eq!(noted.status, StatusCode::ACCEPTED);
    assert!(noted.bytes.is_empty());

    // A batch: one reply per message with an id, in order.
    let batch = post(
        &client,
        "/mcp",
        &json!([
            { "jsonrpc": "2.0", "id": "a", "method": "ping" },
            { "jsonrpc": "2.0", "method": "notifications/initialized" },
            { "jsonrpc": "2.0", "id": "b", "method": "tools/list" },
            { "jsonrpc": "2.0", "id": "c", "method": "nope" },
        ]),
        Some(&session),
    )
    .await;
    assert_eq!(batch.status, StatusCode::OK);
    let replies = batch.json();
    let replies = replies.as_array().unwrap();
    assert_eq!(replies.len(), 3);
    assert_eq!(replies[0]["id"], "a");
    assert_eq!(replies[0]["result"], json!({}));
    assert_eq!(replies[2]["error"]["code"], -32601);
    assert_eq!(replies[2]["error"]["message"], "unknown method nope");

    // Every tool tools.json declares, the 15 core ones loaded upfront and every other deferred.
    let tools = replies[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 140);
    let names: BTreeSet<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), tools.len());
    assert!(!names.contains("reframe"));
    assert!(!names.contains("import_music"));
    let preview = tools
        .iter()
        .find(|tool| tool["name"] == "preview_overlays")
        .unwrap();
    let schema = &preview["inputSchema"];
    assert_eq!(schema["required"], json!(["media", "start", "end"]));
    assert_eq!(schema["properties"]["guides"]["maxItems"], 8);
    assert!(schema["properties"].get("removeTimestamp").is_none());
    let upfront: BTreeSet<&str> = tools
        .iter()
        .filter(|tool| tool["_meta"]["anthropic/alwaysLoad"] != json!(false))
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(upfront, CORE_TOOLS.into_iter().collect::<BTreeSet<_>>());
    for tool in tools {
        assert!(tool["inputSchema"].is_object(), "{}", tool["name"]);
        assert!(tool["description"]
            .as_str()
            .is_some_and(|said| !said.is_empty()));
    }
    // Every declared tool has an answer: its own, or the slice it waits on.
    assert!(edit_server::mcp::registry::unregistered().is_empty());

    // GET is refused in words; DELETE has no route; a body that isn't JSON is refused.
    let got = client.get("/mcp").await;
    assert_eq!(got.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(got.text(), "POST JSON-RPC to /mcp");
    assert_eq!(
        client.delete("/mcp").await.status,
        StatusCode::METHOD_NOT_ALLOWED
    );
    let plain = client
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/mcp")
                .header(header::HOST, HOST)
                .header("x-edit-token", &client.token)
                .header(header::CONTENT_TYPE, "text/plain")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await;
    assert_eq!(plain.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let broken = client
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/mcp")
                .header(header::HOST, HOST)
                .header("x-edit-token", &client.token)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{"))
                .unwrap(),
        )
        .await;
    assert_eq!(broken.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn sessions_keep_the_newest_and_say_who_saved() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Who").await;
    let mut first = None;
    for index in 0..505 {
        let started = post(
            &client,
            "/mcp",
            &json!({ "jsonrpc": "2.0", "id": index, "method": "initialize", "params": { "clientInfo": { "name": "claude-code" } } }),
            None,
        )
        .await;
        first.get_or_insert_with(|| started.header("mcp-session-id").unwrap().to_owned());
    }
    assert_eq!(client.app.mcp.sessions_kept(), 500);
    assert!(client.app.mcp.session(first.as_deref().unwrap()).is_none());
    let latest = post(
        &client,
        "/mcp",
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "clientInfo": { "name": "edit" } } }),
        None,
    )
    .await;
    let session = latest.header("mcp-session-id").unwrap().to_owned();
    // A client can't pass for Edit's own agent by its name.
    assert_eq!(
        client.app.mcp.session(&session).as_deref(),
        Some("edit (mcp)")
    );
    let call = post(
        &client,
        &format!("/mcp?project={id}"),
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "add_clip", "arguments": { "clip": { "type": "solid", "start": 0, "duration": 30 } } } }),
        Some(&session),
    )
    .await;
    assert_eq!(call.json()["result"]["isError"], false, "{}", call.text());
    // Edit's agent reads that save as another agent's.
    let history = ok(&client, &id, "edit_history", json!({})).await;
    assert!(
        history.contains("another agent (edit (mcp), over MCP) (add_clip)"),
        "{history}"
    );
}

#[tokio::test]
async fn the_edit_project_prompt() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Prompted").await;
    let listed = post(
        &client,
        "/mcp",
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "prompts/list" }),
        None,
    )
    .await;
    let prompts = listed.json()["result"]["prompts"].clone();
    assert_eq!(prompts[0]["name"], "edit_project");
    let got = post(
        &client,
        "/mcp",
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "prompts/get", "params": { "name": "edit_project", "arguments": { "project_id": id } } }),
        None,
    )
    .await;
    let result = got.json()["result"].clone();
    assert_eq!(result["description"], "Edit project brief for Prompted");
    let brief = result["messages"][0]["content"]["text"].as_str().unwrap();
    assert!(brief.contains("Prompted"), "{brief}");
    assert_eq!(result["messages"][0]["role"], "user");
    let unknown = post(
        &client,
        "/mcp",
        &json!({ "jsonrpc": "2.0", "id": 3, "method": "prompts/get", "params": { "name": "other" } }),
        None,
    )
    .await;
    assert_eq!(unknown.json()["error"]["code"], -32602);
    // The brief as a tool says the same.
    let said = ok(&client, &id, "get_project_brief", json!({})).await;
    assert!(said.contains("Prompted"));
}

// ── The scoped servers ──

struct Ideas(Option<edit_server::lanes::Place>);

impl Session for Ideas {
    fn shared_lane(&self) -> Option<&edit_server::lanes::Place> {
        self.0.as_ref()
    }
    fn tools(&self) -> Vec<Value> {
        vec![
            json!({ "name": "save_idea", "description": "Keeps an idea.", "inputSchema": { "type": "object" } }),
        ]
    }

    fn call<'a>(&'a self, Call { name, args, .. }: Call<'a>) -> ToolFuture<'a> {
        use edit_server::mcp::registry::{image, text};
        Box::pin(async move {
            assert!(args.is_object());
            match name {
                "save_idea" => Ok(text(format!(
                    "{name}: {}",
                    args["title"].as_str().unwrap_or("")
                ))),
                "frame" => Ok(image(vec![0, 255], "Still", "image/jpeg")),
                _ => Err("unknown tool".to_owned()),
            }
        })
    }
}

#[tokio::test]
async fn scoped_servers_answer_by_their_token() {
    let home = Home::new();
    let client = Client::open(&home);
    let started = post(
        &client,
        "/mcp/script/abc",
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2099-01-01" } }),
        None,
    )
    .await;
    assert_eq!(started.status, StatusCode::OK);
    assert_eq!(started.json()["result"]["serverInfo"]["name"], "script");
    assert_eq!(started.json()["result"]["protocolVersion"], "2025-06-18");
    // No session holds the token: it has ended.
    for (path, ended) in [
        ("/mcp/script/abc", "This build has ended."),
        ("/mcp/script-turn/abc", "This turn has ended."),
        ("/mcp/ideas/abc", "This run has ended."),
        ("/mcp/thumbnails/abc", "This turn has ended."),
    ] {
        let listed = post(
            &client,
            path,
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
            None,
        )
        .await;
        assert_eq!(listed.json()["error"]["code"], -32001, "{path}");
        assert_eq!(listed.json()["error"]["message"], ended, "{path}");
    }
    client
        .app
        .mcp
        .scoped
        .open(Server::Ideas, "tok", Arc::new(Ideas(None)));
    let batch = post(
        &client,
        "/mcp/ideas/tok",
        &json!([
            { "jsonrpc": "2.0", "id": 1, "method": "tools/list" },
            { "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "save_idea", "arguments": { "title": "Bodycam" } } },
            { "jsonrpc": "2.0", "method": "notifications/initialized" },
        ]),
        None,
    )
    .await;
    let replies = batch.json();
    assert_eq!(replies.as_array().unwrap().len(), 2);
    assert_eq!(replies[0]["result"]["tools"][0]["name"], "save_idea");
    assert_eq!(
        replies[1]["result"],
        json!({ "content": [{ "type": "text", "text": "save_idea: Bodycam" }], "isError": false })
    );
    assert!(!replies[0]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["name"] == "remember"));
    // A failed call in a batch doesn't poison the next tool or drop its picture.
    let recovered = post(&client, "/mcp/ideas/tok", &json!([
        { "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "unknown" } },
        { "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "frame", "arguments": [] } }
    ]), None).await.json();
    assert_eq!(
        recovered,
        json!([
            { "jsonrpc": "2.0", "id": 3, "result": {"isError":true, "content":[{"type":"text", "text":"unknown tool"}]} },
            { "jsonrpc": "2.0", "id": 4, "result": {"isError":false, "content":[
                {"type":"image", "mimeType":"image/jpeg", "data":"AP8="}, {"type":"text", "text":"Still"}
            ]} }
        ])
    );
    // Another workspace's token is another server's.
    let elsewhere = post(
        &client,
        "/mcp/thumbnails/tok",
        &json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }),
        None,
    )
    .await;
    assert_eq!(elsewhere.json()["error"]["code"], -32001);
    // What the web's tools are is the same in every chat (web_tools.rs), after its own.
    for (server, path) in [
        (Server::Ideas, "/mcp/ideas/web"),
        (Server::Thumbnails, "/mcp/thumbnails/web"),
        (Server::Script, "/mcp/script/web"),
        (Server::ScriptTurn, "/mcp/script-turn/web"),
    ] {
        let lane = match server {
            Server::Ideas | Server::Thumbnails => {
                edit_server::lanes::Place::of(Some("news"), server.path(), "chat")
            }
            _ => None,
        };
        let taught = lane.is_some();
        client
            .app
            .mcp
            .scoped
            .open(server, "web", Arc::new(Ideas(lane)));
        let listed = post(
            &client,
            path,
            &json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/list" }),
            None,
        )
        .await
        .json();
        let names: BTreeSet<&str> = listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        for name in edit_server::web_tools::NAMES
            .iter()
            .chain(&edit_server::kanban::NAMES)
        {
            assert!(names.contains(name), "{path}: {name}");
        }
        for name in edit_server::lanes::TOOL_NAMES {
            assert_eq!(names.contains(name), taught, "{path}: {name}");
        }
        client.app.mcp.scoped.close(server, "web");
    }
    client.app.mcp.scoped.close(Server::Ideas, "tok");
    let ended = post(
        &client,
        "/mcp/ideas/tok",
        &json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "save_idea" } }),
        None,
    )
    .await;
    assert_eq!(ended.json()["error"]["message"], "This run has ended.");
    let notice = post(
        &client,
        "/mcp/ideas/tok",
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        None,
    )
    .await;
    assert_eq!(notice.status, StatusCode::ACCEPTED);
}

// ── The edit tools ──

#[tokio::test]
async fn edit_tools_change_the_project_and_history_undoes_them() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Edited").await;
    let projects = ok(&client, &id, "list_projects", json!({})).await;
    assert!(projects.contains(&id), "{projects}");

    let first = added(
        &ok(
            &client,
            &id,
            "add_clip",
            json!({ "clip": { "type": "solid", "start": 0, "duration": 60 } }),
        )
        .await,
    );
    let second = added(
        &ok(
            &client,
            &id,
            "add_clip",
            json!({ "clip": { "type": "solid", "start": 90, "duration": 30 } }),
        )
        .await,
    );
    assert_ne!(first, second);
    let missing = refused(
        &client,
        &id,
        "add_clip",
        json!({ "clip": { "type": "solid", "start": 0 } }),
    )
    .await;
    assert!(
        missing.starts_with("duration is required here"),
        "{missing}"
    );

    let updated = ok(
        &client,
        &id,
        "update_clip",
        json!({ "clip_id": first, "patch": { "name": "Flash" } }),
    )
    .await;
    assert!(
        updated.starts_with(&format!("updated {first}: ")),
        "{updated}"
    );
    assert_eq!(
        client
            .app
            .store
            .get(&id)
            .unwrap()
            .project
            .clip(&first)
            .unwrap()
            .name
            .as_deref(),
        Some("Flash")
    );
    let read = ok(&client, &id, "get_project", json!({})).await;
    assert!(read.contains("Flash"), "{read}");

    let marked = ok(&client, &id, "set_in_out", json!({ "in": 0, "out": 2 })).await;
    assert!(marked.starts_with("in/out: "), "{marked}");
    let ranged = ok(
        &client,
        &id,
        "set_ranges",
        json!({ "ranges": [{ "start": 0, "end": 1, "name": "Open" }, { "start": 3, "end": 4 }] }),
    )
    .await;
    assert!(
        ranged.starts_with("2 stretches marked to export"),
        "{ranged}"
    );
    assert!(
        ranged.contains("Open 0.00–1.00s; Part 2 3.00–4.00s"),
        "{ranged}"
    );
    let project = client.app.store.get(&id).unwrap().project;
    assert_eq!(project.mark_in, None);
    assert_eq!(project.ranges.len(), 2);
    assert_eq!(
        ok(&client, &id, "set_ranges", json!({ "ranges": [] })).await,
        "marked stretches cleared"
    );
    assert!(
        refused(&client, &id, "set_ranges", json!({ "cut_ins": true }))
            .await
            .contains("no cut-ins")
    );

    let gaps = ok(&client, &id, "close_gaps", json!({})).await;
    assert!(gaps.starts_with("closed 1 gap"), "{gaps}");
    assert_eq!(
        client
            .app
            .store
            .get(&id)
            .unwrap()
            .project
            .clip(&second)
            .unwrap()
            .start,
        60
    );

    let deleted = ok(
        &client,
        &id,
        "delete_clips",
        json!({ "clip_ids": [second] }),
    )
    .await;
    assert_eq!(deleted, "deleted 1 clip(s)");
    assert!(client
        .app
        .store
        .get(&id)
        .unwrap()
        .project
        .clip(&second)
        .is_none());

    let history = ok(&client, &id, "edit_history", json!({ "count": 3 })).await;
    assert!(
        history.starts_with("The newest changes (undo_changes takes their revs):"),
        "{history}"
    );
    assert!(history.contains("you (delete_clips)"), "{history}");
    assert_eq!(history.lines().count(), 4, "{history}");
    let rev = client.app.store.get(&id).unwrap().rev;
    let undone = ok(&client, &id, "undo_changes", json!({ "revs": [rev] })).await;
    assert!(
        undone.contains("undo_changes takes it back too"),
        "{undone}"
    );
    assert!(client
        .app
        .store
        .get(&id)
        .unwrap()
        .project
        .clip(&second)
        .is_some());
    let kept = refused(&client, &id, "undo_changes", json!({ "kept": "draft" })).await;
    assert_eq!(kept, "no version kept aside named draft");
}

#[tokio::test]
async fn restored_operations_preview_commit_and_undo_as_one_edit() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Eight operations").await;
    let (before, ()) = client.app.store.update(&id, "test", |p| {
        p.media = serde_json::from_value(json!([
            {"id":"m1","name":"b.mp4","path":"/x/b.mp4","kind":"video","duration":600,"width":1920,"height":1080,"fps":30,"has_audio":true},
            {"id":"vo","name":"vo.wav","path":"/x/vo.wav","kind":"audio","duration":20,"has_audio":true},
            {"id":"photo","name":"face","kind":"image","width":1280,"height":720,"duration":0,"path":"face.jpg"}
        ])).unwrap();
        p.clips = serde_json::from_value(json!([
            {"id":"card","track":"v1","start":300,"duration":300,"type":"solid","link":"l9"},
            {"id":"words","track":"v2","start":300,"duration":300,"type":"text","text":"The building.","link":"l9"},
            {"id":"voice","track":"a5","start":300,"duration":300,"type":"audio","media":"vo","name":"Voice-over"}
        ])).unwrap();
        p.script=Some(serde_json::from_value(json!({"blocks":[{"kind":"narration","text":"The building.","clip":"card","voiceover":"voice"}]})).unwrap());
        Ok(())
    }).unwrap();
    let plan = json!([
        {"op":"both_ears","select":{"ids":["voice"]},"side":"both"},
        {"op":"cover_cut_in","cut_in":1,"shots":[{"media":"m1","source_in":10},{"media":"m1","source_in":100,"at":15}]},
        {"op":"transition","at":30,"kind":"dip"},
        {"op":"film_look","start":0,"end":60,"soft_edges":true,"tag":"hello"},
        {"op":"call","start":60,"end":120},
        {"op":"red_quote","face":[0,20],"text":"hello","start":120,"duration":60},
        {"op":"annotate","notes":[{"point":[10,20],"text":"hello"}],"start":180,"duration":60},
        {"op":"evidence_board","items":[{"media":"photo","at":250,"label":"one"},{"media":"photo","at":270,"label":"two"}],"start":240,"end":300,"illustrative":true,"title":"Photos"}
    ]);
    let mut invalid = plan.clone();
    invalid
        .as_array_mut()
        .unwrap()
        .push(json!({"op":"both_ears","select":{"ids":["voice"]},"side":"bad"}));
    let error = refused(
        &client,
        &id,
        "apply_edit_plan",
        json!({"base_rev":before.rev,"operations":invalid}),
    )
    .await;
    assert!(error.contains("side"), "{error}");
    let dry = ok(
        &client,
        &id,
        "apply_edit_plan",
        json!({"base_rev":before.rev,"dry_run":true,"operations":plan}),
    )
    .await;
    assert!(dry.contains("\"saved\":false"), "{dry}");
    assert_eq!(client.app.store.get(&id).unwrap().rev, before.rev);
    let saved = ok(
        &client,
        &id,
        "apply_edit_plan",
        json!({"base_rev":before.rev,"operations":plan}),
    )
    .await;
    assert!(saved.contains("\"saved\":true"), "{saved}");
    let after = client.app.store.get(&id).unwrap();
    assert_eq!(after.rev, before.rev + 1);
    assert!(after.project.clip("card").is_none());
    let markers: Vec<_> = after
        .project
        .markers
        .iter()
        .map(|m| (m.frame, m.name.as_str()))
        .collect();
    assert_eq!(
        markers,
        [
            (180, "annotation"),
            (250, "board photo"),
            (270, "board photo")
        ]
    );
    let voice = serde_json::to_value(after.project.clip("voice").unwrap()).unwrap();
    assert_eq!(voice["channel"], "both");
    ok(&client, &id, "undo_changes", json!({"revs":[after.rev]})).await;
    let restored = client.app.store.get(&id).unwrap();
    assert_eq!(restored.project.clips, before.project.clips);
    assert_eq!(restored.project.markers, before.project.markers);
}

#[tokio::test]
async fn context_continues_the_original_span_without_repeating_the_audit() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Many rows").await;
    client
        .app
        .store
        .update(&id, "test", |p| {
            for i in 0..600 {
                p.clips.push(
                    serde_json::from_value(json!({
                        "id": format!("test-{i}"), "track": p.tracks[i%2].id,
                        "type": "solid", "start": (i/2)*30, "duration": 30,
                        "name": "中".repeat(75)
                    }))
                    .unwrap(),
                );
            }
            Ok(())
        })
        .unwrap();
    let read = "get_edit_context";
    let first: Value =
        serde_json::from_str(&ok(&client, &id, read, json!({"start": 1, "end": 295})).await)
            .unwrap();
    assert!(first.get("audit").is_some());
    let mut rows = first["clips"].as_array().unwrap().clone();
    let ticket = first["next_clip_page"].clone();
    assert!(ticket.is_object());
    let mut page = ticket.clone();
    let mut count = 0;
    while !page.is_null() {
        let response = ok(&client, &id, read, json!({"clip_page": page})).await;
        assert!(response.len() <= 36_000);
        let next: Value = serde_json::from_str(&response).unwrap();
        assert_eq!(next["rev"], first["rev"]);
        assert!(next.get("audit").is_none());
        let more = next["clips"].as_array().unwrap();
        assert!(!more.is_empty());
        rows.extend_from_slice(more);
        page = next["next_clip_page"].clone();
        count += 1;
        assert!(count <= 10);
    }
    assert!(count >= 2);
    assert_eq!(rows.len(), 588);
    for (i, row) in rows.iter().enumerate() {
        assert!(row
            .as_str()
            .unwrap()
            .starts_with(&format!("test-{} ", i + 2)));
    }
    for invalid in [
        json!({"clip_page": {}}),
        json!({"clip_page": ticket, "start": 0}),
    ] {
        assert!(refused(&client, &id, read, invalid)
            .await
            .contains("clip_page"));
    }
    client
        .app
        .store
        .update(&id, "test", |p| {
            p.clips.pop();
            Ok(())
        })
        .unwrap();
    assert!(refused(&client, &id, read, json!({"clip_page": ticket}))
        .await
        .contains("out of date"));
}

#[tokio::test]
async fn a_plan_saves_whole_or_not_at_all() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Planned").await;
    let context: Value =
        serde_json::from_str(&ok(&client, &id, "get_edit_context", json!({})).await).unwrap();
    let rev = context["rev"].as_u64().unwrap();
    assert_eq!(rev, client.app.store.get(&id).unwrap().rev);

    // A plan with a step it can't take saves nothing.
    let failed = refused(
        &client,
        &id,
        "apply_edit_plan",
        json!({ "base_rev": rev, "operations": [
            { "op": "add", "clip": { "type": "solid", "start": 0, "duration": 30 } },
            { "op": "update", "select": { "ids": ["nope"] }, "patch": { "name": "x" } },
        ] }),
    )
    .await;
    assert!(!failed.is_empty());
    assert_eq!(client.app.store.get(&id).unwrap().rev, rev);
    assert!(client.app.store.get(&id).unwrap().project.clips.is_empty());

    let dry = ok(
        &client,
        &id,
        "apply_edit_plan",
        json!({ "base_rev": rev, "dry_run": true, "operations": [{ "op": "add", "clip": { "type": "solid", "start": 0, "duration": 30 } }] }),
    )
    .await;
    assert!(dry.contains("\"saved\":false"), "{dry}");
    assert_eq!(client.app.store.get(&id).unwrap().rev, rev);

    let saved = ok(
        &client,
        &id,
        "apply_edit_plan",
        json!({ "base_rev": rev, "operations": [
            { "op": "add", "as": "a", "clip": { "type": "solid", "start": 0, "duration": 30, "name": "A" } },
            { "op": "add", "clip": { "type": "solid", "start": 30, "duration": 30, "name": "B" } },
            { "op": "update", "select": { "ids": [{ "$ref": "a" }] }, "patch": { "name": "A2" } },
        ] }),
    )
    .await;
    assert!(saved.contains("\"saved\":true"), "{saved}");
    let live = client.app.store.get(&id).unwrap();
    assert_eq!(live.rev, rev + 1);
    let names: Vec<&str> = live
        .project
        .clips
        .iter()
        .filter_map(|clip| clip.name.as_deref())
        .collect();
    assert_eq!(names, ["A2", "B"]);

    // A revision the agent was never shown is refused.
    let stale = refused(
        &client,
        &id,
        "apply_edit_plan",
        json!({ "base_rev": rev + 40, "operations": [] }),
    )
    .await;
    assert!(stale.starts_with("revision conflict: expected"), "{stale}");

    // A person's change since the agent read it, to the same clip, is a conflict; elsewhere, the plan goes on.
    let read = client.app.store.get(&id).unwrap().rev;
    let a = live.project.clips[0].id.clone();
    client
        .app
        .store
        .update(&id, "person", |project| {
            project.clips[0].name = Some("Person".to_owned());
            Ok(())
        })
        .unwrap();
    let clash = refused(
        &client,
        &id,
        "apply_edit_plan",
        json!({ "base_rev": read, "operations": [{ "op": "update", "select": { "ids": [a] }, "patch": { "name": "Agent" } }] }),
    )
    .await;
    assert!(clash.starts_with("revision conflict"), "{clash}");
    assert!(clash.contains("changed since you read"), "{clash}");
    let elsewhere = ok(
        &client,
        &id,
        "apply_edit_plan",
        json!({ "base_rev": read, "operations": [{ "op": "add", "clip": { "type": "solid", "start": 60, "duration": 30, "name": "C" } }] }),
    )
    .await;
    assert!(elsewhere.contains("\"saved\":true"), "{elsewhere}");
    let names: Vec<String> = client
        .app
        .store
        .get(&id)
        .unwrap()
        .project
        .clips
        .iter()
        .filter_map(|clip| clip.name.clone())
        .collect();
    assert_eq!(names, ["Person", "B", "C"]);

    // A retired step says what replaced it.
    let retired = refused(
        &client,
        &id,
        "apply_edit_plan",
        json!({ "base_rev": client.app.store.get(&id).unwrap().rev, "operations": [{ "op": "blur_marks" }] }),
    )
    .await;
    assert!(!retired.is_empty());
}

/// A refused plan, or stage, is fixed by saying only what was wrong with it.
#[tokio::test]
async fn a_refused_plan_is_kept_for_its_fixes() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Fixed").await;
    let rev = || client.app.store.get(&id).unwrap().rev;
    let clips = || client.app.store.get(&id).unwrap().project.clips.len();
    let none = refused(
        &client,
        &id,
        "apply_edit_plan",
        json!({"base_rev":rev(),"fixes":{}}),
    )
    .await;
    assert!(none.contains("no refused plan"), "{none}");
    let card = |start: i64| json!({"op":"add","clip":{"type":"solid","track":"v1","start":start,"duration":30}});
    let wrong = json!([card(0), {"op":"desktop","start":0}, card(30), {"op":"spin"}]);
    let said = refused(
        &client,
        &id,
        "apply_edit_plan",
        json!({"base_rev":rev(),"operations":wrong}),
    )
    .await;
    assert!(
        said.contains("operation 2: ") && said.contains("operation 4: ") && said.contains("fixes"),
        "{said}"
    );
    let past = refused(
        &client,
        &id,
        "apply_edit_plan",
        json!({"base_rev":rev(),"fixes":{"9":null}}),
    )
    .await;
    assert!(past.contains("no operation 9"), "{past}");
    // One of the two still wrong: the plan stays kept, numbered as it was.
    let said = refused(
        &client,
        &id,
        "apply_edit_plan",
        json!({"base_rev":rev(),"fixes":{"2":null}}),
    )
    .await;
    assert!(
        !said.contains("operation 2") && said.contains("operation 4: "),
        "{said}"
    );
    assert_eq!(clips(), 0);
    ok(
        &client,
        &id,
        "apply_edit_plan",
        json!({"base_rev":rev(),"fixes":{"4":card(60)}}),
    )
    .await;
    assert_eq!(clips(), 3);
    let gone = refused(
        &client,
        &id,
        "apply_edit_plan",
        json!({"base_rev":rev(),"fixes":{}}),
    )
    .await;
    assert!(
        gone.contains("no refused plan"),
        "saved, it's done with: {gone}"
    );

    // A stage read on an older revision, then one with a wrong operation.
    let stage =
        json!({"base_rev":rev() - 1,"operations":[card(90), {"op":"spin"}],"review_frames":[0]});
    let said = refused(&client, &id, "build_edit_stage", stage).await;
    assert!(
        said.contains("Read get_edit_context again") && said.contains("fixes"),
        "{said}"
    );
    let said = refused(
        &client,
        &id,
        "build_edit_stage",
        json!({"base_rev":rev(),"fixes":{},"review_frames":[0]}),
    )
    .await;
    assert!(
        said.contains("operation 2: ") && said.contains("fixes"),
        "{said}"
    );
    assert_eq!(clips(), 3);
    let (_, said) = tool(
        &client,
        &id,
        "build_edit_stage",
        json!({"base_rev":rev(),"fixes":{"2":card(120)},"review_frames":[0]}),
    )
    .await;
    assert_eq!(clips(), 5, "{said}");
}

/// An edit's sections are built side by side (agent/sections.rs): each stage stays in its own frames, on the edit as its
/// agent read it, whatever the others saved since.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sections_are_built_side_by_side_and_keep_to_themselves() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Sections").await;
    let clips = || client.app.store.get(&id).unwrap().project.clips.clone();
    let rev = || client.app.store.get(&id).unwrap().rev;
    let card = |start: i64| json!({"op":"add","clip":{"type":"solid","start":start,"duration":30}});
    let all: Vec<Value> = (0..20).map(|n| card(n * 30)).collect();
    ok(
        &client,
        &id,
        "apply_edit_plan",
        json!({"base_rev":rev(),"operations":all}),
    )
    .await;
    // Every section's agent read the same edit.
    ok(&client, &id, "get_edit_context", json!({})).await;
    let read = rev();
    let sections: Vec<Value> = (0..5)
        .map(|n| json!({"start":n * 120,"end":(n + 1) * 120}))
        .collect();
    let name = |n: usize| format!("made by {n}");
    let stages = sections.iter().enumerate().map(|(n, section)| {
        let (start, name) = (section["start"].as_i64().unwrap(), name(n));
        let operations = json!([
            {"op":"add","clip":{"type":"text","text":name,"start":start + 30,"duration":60,"track":"new"}},
            {"op":"update","select":{"type":"solid","start":start,"end":start + 30},"patch":{"name":name}},
        ]);
        tool(
            &client,
            &id,
            "build_edit_stage",
            json!({"base_rev":read,"section":section,"operations":operations,"review_frames":[start + 40]}),
        )
    });
    for (n, (_, said)) in futures_util::future::join_all(stages)
        .await
        .iter()
        .enumerate()
    {
        assert!(said.contains("apply_edit_plan: "), "section {n}: {said}");
        assert!(!said.contains("elsewhere"), "section {n}: {said}");
        assert!(!said.contains("revision conflict"), "section {n}: {said}");
    }
    for n in 0..5 {
        let start = i64::try_from(n).unwrap() * 120;
        let mine: Vec<_> = clips()
            .into_iter()
            .filter(|clip| clip.name.as_deref() == Some(&name(n)))
            .collect();
        assert!(
            mine.iter().any(|clip| clip.start == start),
            "section {n}: {mine:?}"
        );
    }
    let texts = clips()
        .iter()
        .filter(|clip| matches!(clip.content, edit_core::ClipContent::Text { .. }))
        .count();
    assert_eq!(texts, 5);
    let mut ids: Vec<String> = clips().iter().map(|clip| clip.id.clone()).collect();
    let made = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), made, "no two clips share an id");

    // What's in another section isn't this one's to change; its refused plan is kept as its own.
    let before = clips();
    let said = refused(
        &client,
        &id,
        "apply_edit_plan",
        json!({"base_rev":rev(),"section":sections[1],"operations":[card(130), {"op":"delete","select":{"type":"solid","start":390,"end":420}}]}),
    )
    .await;
    assert!(said.contains("frames 120 to 240"), "{said}");
    assert!(said.contains("frames 390 to 420"), "{said}");
    assert_eq!(clips(), before);
    let other = refused(
        &client,
        &id,
        "apply_edit_plan",
        json!({"base_rev":rev(),"section":sections[2],"fixes":{"2":null}}),
    )
    .await;
    assert!(other.contains("no refused plan"), "{other}");
    ok(
        &client,
        &id,
        "apply_edit_plan",
        json!({"base_rev":rev(),"section":sections[1],"fixes":{"1":{"op":"add","clip":{"type":"solid","start":130,"duration":30,"track":"new"}},"2":null}}),
    )
    .await;
    assert_eq!(clips().len(), before.len() + 1);

    let said = refused(
        &client,
        &id,
        "build_edit_stage",
        json!({"base_rev":rev(),"section":sections[1],"finish":true,"review_frames":[130]}),
    )
    .await;
    assert!(said.contains("finish is the whole edit's"), "{said}");
}

#[tokio::test]
async fn a_batch_runs_calls_in_order_with_references() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Batched").await;
    let said = ok(
        &client,
        &id,
        "batch",
        json!({ "calls": [
            { "tool": "add_clip", "args": { "clip": { "type": "solid", "start": 0, "duration": 30 } } },
            { "tool": "mcp__edit__update_clip", "args": { "clip_id": "$1", "patch": { "name": "Named" } } },
        ] }),
    )
    .await;
    assert!(said.starts_with("[1] add_clip: added clip "), "{said}");
    assert!(said.contains("[2] update_clip: updated "), "{said}");
    let project = client.app.store.get(&id).unwrap().project;
    assert_eq!(project.clips[0].name.as_deref(), Some("Named"));

    let stopped = refused(
        &client,
        &id,
        "batch",
        json!({ "calls": [
            { "tool": "update_clip", "args": { "clip_id": "$1", "patch": {} } },
            { "tool": "add_clip", "args": { "clip": { "type": "solid", "start": 0, "duration": 30 } } },
        ] }),
    )
    .await;
    assert!(
        stopped.contains("[1] update_clip: FAILED: $1: there's no earlier call 1"),
        "{stopped}"
    );
    assert!(
        stopped.contains("stopped; calls 2 to 2 didn't run"),
        "{stopped}"
    );
    assert!(
        stopped.ends_with(
            "0 applied, 1 refused, 1 didn't run: [1] update_clip: $1: there's no earlier call 1"
        ),
        "{stopped}"
    );

    let slow = refused(
        &client,
        &id,
        "batch",
        json!({ "keep_going": true, "calls": [
            { "tool": "export", "args": {} },
            { "tool": "edit_history", "args": {} },
        ] }),
    )
    .await;
    assert!(
        slow.contains("[1] export: FAILED: export can't run in a batch; call it on its own"),
        "{slow}"
    );
    assert!(
        slow.contains("[2] edit_history: The newest changes"),
        "{slow}"
    );
    assert!(
        slow.ends_with(
            "1 applied, 1 refused: [1] export: export can't run in a batch; call it on its own"
        ),
        "{slow}"
    );
}

// ── Looking, exporting and waiting ──

#[tokio::test]
async fn only_the_commands_tools_have_a_project_route() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Remote").await;
    let ask = |name: &str, args: Value| {
        let path = format!("/api/projects/{id}/tools/{name}");
        let client = &client;
        async move { post(client, &path, &args, None).await }
    };
    // The same answer /mcp gives, without its envelope.
    for (name, args) in [
        ("render_frame", json!({ "frame": "x" })),
        ("feedback_done", json!({ "note": "n1", "summary": "cut" })),
        ("feedback_unfixed", json!({ "note": "n1", "reason": "no" })),
        ("feedback_answer", json!({ "note": "n1", "answer": "yes" })),
    ] {
        let answer = ask(name, args.clone()).await;
        assert_eq!(answer.status, 200, "{name}: {}", answer.text());
        let (failed, said) = tool(&client, &id, name, args).await;
        let result = answer.json();
        assert_eq!(result["isError"], failed, "{name}");
        // `tool` gives the words alone, joined; a picture comes before them.
        let words: Vec<&str> = result["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|one| one["text"].as_str())
            .collect();
        assert_eq!(words.join("\n"), said, "{name}");
    }
    for name in ["export", "delete_clips", "remember", "get_project"] {
        assert_eq!(ask(name, json!({})).await.status, 404, "{name}");
    }
}

#[tokio::test]
async fn render_frame_still_frame_export_and_wait() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Rendered").await;
    client
        .app
        .store
        .update(&id, "test", |project| {
            project.settings.width = 320;
            project.settings.height = 180;
            project.settings.fps = 30;
            Ok(())
        })
        .unwrap();
    ok(
        &client,
        &id,
        "add_clip",
        json!({ "clip": { "type": "solid", "start": 0, "duration": 30 } }),
    )
    .await;
    // Nothing running: wait says so at once.
    assert_eq!(
        ok(&client, &id, "wait", json!({})).await,
        "nothing of that is running: go on"
    );
    // A still needs media.
    assert_eq!(
        refused(
            &client,
            &id,
            "still_frame",
            json!({ "media_id": "m9", "time": 0 })
        )
        .await,
        "no media m9"
    );
    // Exports go in Edit's exports folder only.
    let outside = refused(
        &client,
        &id,
        "export",
        json!({ "path": "/tmp/elsewhere.mp4" }),
    )
    .await;
    assert!(outside.starts_with("exports go in "), "{outside}");
    // The library is the team's Drive: signed out, it says why.
    let (failed, library) = tool(&client, &id, "list_library", json!({})).await;
    assert!(failed && !library.is_empty(), "{library}");
    if !gpu() {
        return;
    }
    let answer = post(
        &client,
        &format!("/mcp?project={id}&by=edit"),
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "render_frame", "arguments": { "frame": 10 } } }),
        None,
    )
    .await;
    let result = answer.json()["result"].clone();
    assert_eq!(result["isError"], false, "{}", answer.text());
    let image = result["content"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "image")
        .cloned()
        .unwrap();
    assert!(image["mimeType"].as_str().unwrap().starts_with("image/"));
    assert!(image["data"].as_str().unwrap().len() > 100);

    // Nested looks keep one file per picture, and report in the order asked.
    let batch = ok(
        &client,
        &id,
        "batch",
        json!({"calls": [
            {"tool":"render_frame","args":{"frame":10}},
            {"tool":"mcp__edit__render_frame","args":{"frame":1}}
        ]}),
    )
    .await;
    let paths = batch
        .lines()
        .filter_map(|line| line.split_once("(file: "))
        .collect::<Vec<_>>();
    assert_eq!(paths.len(), 2, "{batch}");
    for (at, (label, file)) in paths.iter().enumerate() {
        assert!(
            label.starts_with(&format!("[{}] render_frame: ", at + 1)),
            "{batch}"
        );
        let path = std::path::Path::new(file.strip_suffix(')').unwrap());
        assert!(path.is_file(), "{batch}");
    }

    // Into the temporary home's exports (the default is this machine's own export folder).
    let into = home.path().join("exports").join("Rendered.mp4");
    let started = ok(&client, &id, "export", json!({ "path": into })).await;
    assert!(started.starts_with("export started → "), "{started}");
    let path = started.trim_start_matches("export started → ").to_owned();
    assert_eq!(std::path::Path::new(&path), into);
    let mut waited = String::new();
    for _ in 0..4 {
        waited = ok(
            &client,
            &id,
            "wait",
            json!({ "for": ["export"], "at_most": 60 }),
        )
        .await;
        if !waited.starts_with("still running") {
            break;
        }
    }
    assert!(
        waited.starts_with("done") || waited == "nothing of that is running: go on",
        "{waited}"
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !std::path::Path::new(&path).exists() && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(std::path::Path::new(&path).exists(), "{path}");
}

// ── S6c's effect tools, and what other slices bring ──

#[tokio::test]
async fn effect_tools_and_cut_in_cover_answer_through_mcp() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Effects").await;
    assert!(refused(&client, &id, "add_effect", json!({}))
        .await
        .contains("name is required"));
    assert!(refused(
        &client,
        &id,
        "effect_versions",
        json!({ "name": "title-card" })
    )
    .await
    .contains("signed in"));
    // B-roll answers for itself now (#nightly-141); a cut-in also validates its arguments.
    let search = refused(&client, &id, "search_broll", json!({ "query": "x" })).await;
    assert_eq!(
        search,
        "queries must contain 0–8 specific visual searches (empty lists saved sources and observations)"
    );
    let cover = refused(&client, &id, "cover_cut_in", json!({"cut_in":1,"shots":[]})).await;
    assert!(cover.contains("at least one shot"), "{cover}");
    // The review's feedback is S6a-5's now: it answers for itself, and needs Edit's cloud.
    let feedback = refused(&client, &id, "pull_feedback", json!({})).await;
    assert_eq!(
        feedback,
        "pulling the feedback needs Edit's cloud (sign in)"
    );
    let addons = refused(&client, &id, "addons", json!({})).await;
    assert!(
        addons.starts_with("This project isn't a channel's"),
        "{addons}"
    );

    // A signed-out report keeps its diagnostics on this machine, once a day per tool and error.
    client.app.relay.set_url("offline://test");
    let reported = ok(
        &client,
        &id,
        "report_problem",
        json!({ "tool": "place_label", "error": "needs a clip id" }),
    )
    .await;
    assert!(
        reported.starts_with("couldn't send it to the team"),
        "{reported}"
    );
    assert!(reported.contains("Sign in to Edit"), "{reported}");
    let mut kept = std::fs::read_dir(home.path().join("reports-sent")).unwrap();
    let report = std::fs::read_to_string(kept.next().unwrap().unwrap().path()).unwrap();
    assert!(kept.next().is_none());
    assert!(report.contains("Error: needs a clip id"), "{report}");
    assert!(report.contains("Work under way:"), "{report}");
    let again = ok(
        &client,
        &id,
        "report_problem",
        json!({ "tool": "place_label", "error": "needs a clip id" }),
    )
    .await;
    assert!(again.starts_with("already reported today"), "{again}");
    assert!(refused(
        &client,
        &id,
        "report_problem",
        json!({ "tool": "Bad Name", "error": "x" })
    )
    .await
    .starts_with("tool: "));

    let log = ok(&client, &id, "read_render_log", json!({ "since": "1h" })).await;
    assert!(
        log.starts_with("no render log lines in the last 1h"),
        "{log}"
    );
    assert!(
        refused(&client, &id, "read_render_log", json!({ "since": "soon" }))
            .await
            .starts_with("since: ")
    );
    let unknown = post(
        &client,
        &format!("/mcp?project={id}&by=edit"),
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "no_such_tool" } }),
        None,
    )
    .await;
    assert_eq!(
        words(&unknown.json()["result"]),
        "unknown tool no_such_tool"
    );
}

#[tokio::test]
async fn background_media_refresh_and_restart_preserve_plan_revisions() {
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Changed in the background").await;
    client.app.store.update(&id,"test",|p|{
        p.media=serde_json::from_value(json!([{"id":"m1","name":"a.mp4","path":"/tmp/a.mp4","kind":"video","duration":10.0,"width":640,"height":360,"fps":30,"has_audio":false}])).unwrap();
        Ok(())
    }).unwrap();
    let shown: Value =
        serde_json::from_str(&ok(&client, &id, "get_edit_context", json!({})).await).unwrap();
    let base = shown["rev"].as_u64().unwrap();
    client
        .app
        .store
        .update(&id, "cloud", |p| {
            p.media.first_mut().unwrap().path = "/tmp/b.mp4".into();
            Ok(())
        })
        .unwrap();
    let add = |start| json!([{"op":"add","clip":{"type":"solid","track":"v1","start":start,"duration":30}}]);
    let answer: Value = serde_json::from_str(
        &ok(
            &client,
            &id,
            "apply_edit_plan",
            json!({"base_rev":base,"operations":add(0)}),
        )
        .await,
    )
    .unwrap();
    assert_eq!(answer["rev"], base + 2);
    let saved = client.app.store.get(&id).unwrap();
    assert_eq!(saved.project.media("m1").unwrap().path, "/tmp/b.mp4");
    assert_eq!(saved.project.clips.len(), 1);
    drop(client);
    let client = Client::open(&home);
    let answer: Value = serde_json::from_str(
        &ok(
            &client,
            &id,
            "apply_edit_plan",
            json!({"base_rev":saved.rev,"operations":add(30)}),
        )
        .await,
    )
    .unwrap();
    assert_eq!(answer["rev"], saved.rev + 1);
    assert_eq!(client.app.store.get(&id).unwrap().project.clips.len(), 2);
    let stop = std::sync::atomic::AtomicBool::new(true);
    let cancelled = edit_server::effects::ready::renders(
        &client.app,
        &id,
        None,
        std::time::Duration::from_secs(1),
        Some(&stop),
    )
    .await;
    assert!(cancelled.unwrap_err().contains("cancelled"));
}
