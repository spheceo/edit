//! JSON-RPC for the tools attached to one Ideas, Thumbnails or script session (mcp/scoped.ts): a token per session,
//! posted to `/mcp/{ideas,thumbnails,script,script-turn}/{token}`. Each workspace hands this registry its sessions as
//! they start and takes them back as they end (S7's script mode, S8's Ideas and Thumbnails); a token no session holds
//! answers that the session has ended. During initialization the default protocol version is offered when the client
//! leaves it out or asks for one these tools don't support.
//!
//! Every session also has the web's tools (web_tools.rs) and Kanban's (kanban.rs), added here so no chat can be without
//! them.

use crate::fields::{Fields as _, ObjectField as _};
use crate::http::Target;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use parking_lot::RwLock;
use serde_json::{json, Value};

use crate::{kanban, web_tools, App};

pub const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";
pub const PROTOCOL_VERSIONS: [&str; 3] = ["2024-11-05", "2025-03-26", DEFAULT_PROTOCOL_VERSION];

/// Ideas and Thumbnails accept only declared fields. With no required
/// arguments the schema omits that key, as in their published tool lists.
pub(crate) fn tool(
    name: &str,
    description: impl AsRef<str>,
    properties: Value,
    required: &[&str],
) -> Value {
    let mut input =
        json!({ "type": "object", "additionalProperties": false, "properties": properties });
    if !required.is_empty() {
        input.put_if_object("required", json!(required));
    }
    json!({ "name": name, "description": description.as_ref(), "inputSchema": input })
}

/// The workspaces with scoped servers, as their routes name them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Server {
    Ideas,
    Thumbnails,
    Script,
    ScriptTurn,
}

impl Server {
    /// As its errors and `serverInfo` name it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Ideas => "Ideas",
            Self::Thumbnails => "Thumbnails",
            Self::Script | Self::ScriptTurn => "Script",
        }
    }

    /// The route's segment.
    pub fn path(self) -> &'static str {
        match self {
            Self::Ideas => "ideas",
            Self::Thumbnails => "thumbnails",
            Self::Script => "script",
            Self::ScriptTurn => "script-turn",
        }
    }

    /// What a token no session holds answers.
    pub fn ended(self) -> &'static str {
        match self {
            Self::Ideas => "This run has ended.",
            Self::Script => "This build has ended.",
            Self::Thumbnails | Self::ScriptTurn => "This turn has ended.",
        }
    }
}

/// A tool's result: its content and whether it failed.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolResult {
    pub content: Vec<Value>,
    pub is_error: bool,
}

impl ToolResult {
    /// `textResult`: one line of text.
    pub fn text(text: impl Into<String>, is_error: bool) -> Self {
        Self {
            content: vec![json!({ "type": "text", "text": text.into() })],
            is_error,
        }
    }

    fn to_json(&self) -> Value {
        json!({ "content": self.content, "isError": self.is_error })
    }
}

pub type ToolFuture = Pin<Box<dyn Future<Output = ToolResult> + Send>>;

/// One workspace session's tools.
pub trait Session: Send + Sync {
    fn tools(&self) -> Vec<Value>;
    fn call(&self, name: &str, args: Value) -> ToolFuture;
    /// The channel it works for, by its key: the one `channel_videos` means when none is named.
    fn channel(&self) -> Option<String> {
        None
    }
    /// The card its work is from, by its link, for the Kanban tool `name`; or why that tool isn't for it now.
    fn card(&self, _name: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
}

/// The sessions by workspace and token.
#[derive(Default)]
pub struct Servers {
    sessions: RwLock<HashMap<(Server, String), Arc<dyn Session>>>,
}

/// A turn owns its tools until completion or cancellation. Dropping the
/// future must revoke its token even when no answer or error was returned.
pub(crate) struct Grant<'a> {
    servers: &'a Servers,
    server: Server,
    pub token: String,
}

impl Drop for Grant<'_> {
    fn drop(&mut self) {
        self.servers.close(self.server, &self.token);
    }
}

impl Servers {
    pub(crate) fn grant(
        &self,
        server: Server,
        session: Arc<dyn Session>,
    ) -> Result<Grant<'_>, String> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes)
            .map_err(|e| format!("Could not open tools for the turn: {e}"))?;
        let token = format!("{:032x}", u128::from_be_bytes(bytes));
        self.open(server, &token, session);
        Ok(Grant {
            servers: self,
            server,
            token,
        })
    }

    /// A session's tools, reached at its token from now on.
    pub fn open(&self, server: Server, token: &str, session: Arc<dyn Session>) {
        self.sessions
            .write()
            .insert((server, token.to_owned()), session);
    }

    /// The session ended: its token answers that.
    pub fn close(&self, server: Server, token: &str) {
        self.sessions.write().remove(&(server, token.to_owned()));
    }

    pub fn get(&self, server: Server, token: &str) -> Option<Arc<dyn Session>> {
        self.sessions
            .read()
            .get(&(server, token.to_owned()))
            .cloned()
    }
}

/// The answer to one message on a scoped server; None for a notification.
pub async fn answer_scoped(
    app: &Arc<App>,
    message: &Value,
    server: Server,
    session: Option<Arc<dyn Session>>,
) -> Option<Value> {
    let fields = message.as_object()?;
    let id = fields.get("id").cloned();
    let method = fields.get("method");
    let params = fields.get("params");
    let reply = |result: Value| json!({ "jsonrpc": "2.0", "id": id, "result": result });
    let failure = |code: i64, message: &str| json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } });
    match method.and_then(Value::as_str) {
        Some("initialize") => {
            let requested = params.and_then(|params| params.string("protocolVersion"));
            let version = requested
                .filter(|one| PROTOCOL_VERSIONS.contains(one))
                .unwrap_or(DEFAULT_PROTOCOL_VERSION);
            Some(reply(json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": server.label().to_lowercase(), "version": "1" },
            })))
        }
        Some("ping") => Some(reply(json!({}))),
        Some("tools/list") => Some(match session {
            None => failure(-32001, server.ended()),
            Some(session) => {
                let mut tools = session.tools();
                tools.extend(web_tools::tools());
                reply(json!({ "tools": tools }))
            }
        }),
        Some("tools/call") => {
            let Some(session) = session else {
                return id.is_some().then(|| failure(-32001, server.ended()));
            };
            let name = params
                .and_then(|params| params.string("name"))
                .unwrap_or("");
            let args = params
                .and_then(|params| params.get("arguments"))
                .filter(|args| args.is_object())
                .cloned()
                .unwrap_or_else(|| json!({}));
            // Opened as what it is, by the same rule on who may as if it had been asked for by name.
            let (name, args) =
                kanban::opened(name, &args).map_or((name, args), |args| (kanban::READ, args));
            let shared = if web_tools::NAMES.contains(&name) {
                Some(web_tools::answer(app, session.channel().as_deref(), name, &args).await)
            } else if kanban::NAMES.contains(&name) {
                Some(match session.card(name) {
                    Ok(own) => kanban::answer(app, own.as_deref(), name, &args).await,
                    Err(why) => Err(why),
                })
            } else {
                None
            };
            let result = if let Some(shared) = shared {
                match shared {
                    Ok(content) => ToolResult {
                        content: content.iter().map(web_tools::Content::to_json).collect(),
                        is_error: false,
                    },
                    Err(error) => ToolResult::text(error, true),
                }
            } else {
                session.call(name, args).await
            };
            Some(reply(result.to_json()))
        }
        other => id.is_some().then(|| {
            let said = match other {
                Some(method) => method.to_owned(),
                None => method.map_or("undefined".to_owned(), Value::to_string),
            };
            failure(-32601, &format!("{} has no method {said}.", server.label()))
        }),
    }
}

/// `POST /mcp/<server>/{token}`: one message or a batch, answered together.
async fn scoped_request(
    server: Server,
    app: Arc<App>,
    token: String,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match crate::mcp::read_json(&headers, &body) {
        Ok(body) => body,
        Err(refused) => return *refused,
    };
    let session = app.mcp.scoped.get(server, &token);
    let batch = body.is_array();
    let messages = match body {
        Value::Array(list) => list,
        one => vec![one],
    };
    let mut answers = Vec::new();
    for message in &messages {
        if let Some(answer) = answer_scoped(&app, message, server, session.clone()).await {
            answers.push(answer);
        }
    }
    if answers.is_empty() {
        return StatusCode::ACCEPTED.into_response();
    }
    if batch {
        axum::Json(Value::Array(answers)).into_response()
    } else {
        axum::Json(answers.swap_remove(0)).into_response()
    }
}

macro_rules! route {
    ($server:expr) => {
        post(
            |Target(app, token): Target, headers: HeaderMap, body: Bytes| async move {
                scoped_request($server, app, token, headers, body).await
            },
        )
    };
}

/// The scoped servers' routes.
pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/mcp/ideas/{token}", route!(Server::Ideas))
        .route("/mcp/thumbnails/{token}", route!(Server::Thumbnails))
        .route("/mcp/script/{token}", route!(Server::Script))
        .route("/mcp/script-turn/{token}", route!(Server::ScriptTurn))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_tools_declare_every_required_input_and_share_frame_limits() {
        let ideas = crate::ideas::run::tools();
        let mut thumbnails = crate::thumbnails::run::tools();
        let graphics = crate::thumbnails::graphics::tools();
        let names: Vec<_> = graphics.iter().map(|tool| tool.text("name")).collect();
        assert_eq!(names, crate::thumbnails::graphics::NAMES);
        thumbnails.extend(graphics);
        for list in [&ideas, &thumbnails] {
            let mut names = std::collections::HashSet::new();
            for item in list {
                let name = item.text("name");
                assert!(!name.is_empty() && names.insert(name), "{name}");
                assert!(!item.text("description").is_empty(), "{name}");
                let input = &item["inputSchema"];
                assert_eq!(input["type"], "object", "{name}");
                assert_eq!(input["additionalProperties"], false, "{name}");
                let properties = input["properties"].as_object().unwrap();
                if let Some(required) = input.get("required") {
                    let keys = required.as_array().unwrap();
                    assert!(!keys.is_empty());
                    for key in keys {
                        assert!(
                            properties.contains_key(key.as_str().unwrap()),
                            "{name}: {key}"
                        );
                    }
                }
            }
            let grab = list
                .iter()
                .find(|t| t.text("name") == "grab_frames")
                .unwrap();
            assert_eq!(
                grab["inputSchema"]["properties"]["times"]["maxItems"],
                crate::ideas::frames::MAX_FRAMES
            );
        }
    }

    struct Tools;
    impl Session for Tools {
        fn tools(&self) -> Vec<Value> {
            Vec::new()
        }
        fn call(&self, _: &str, _: Value) -> ToolFuture {
            Box::pin(async { ToolResult::text("unused", false) })
        }
    }

    #[tokio::test]
    async fn aborting_a_turn_revokes_only_its_own_tools() {
        let servers = Arc::new(Servers::default());
        let other = servers.grant(Server::Script, Arc::new(Tools)).unwrap();
        for server in [
            Server::Ideas,
            Server::Thumbnails,
            Server::Script,
            Server::ScriptTurn,
        ] {
            let (sent, received) = tokio::sync::oneshot::channel();
            let task = tokio::spawn({
                let servers = Arc::clone(&servers);
                async move {
                    let grant = servers.grant(server, Arc::new(Tools)).unwrap();
                    sent.send(grant.token.clone()).unwrap();
                    std::future::pending::<()>().await;
                }
            });
            let token = received.await.unwrap();
            assert!(servers.get(server, &token).is_some());
            assert!(
                servers.get(Server::Thumbnails, &token).is_none() || server == Server::Thumbnails
            );
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            assert!(servers.get(server, &token).is_none());
            assert!(servers.get(Server::Script, &other.token).is_some());
        }
    }
}
