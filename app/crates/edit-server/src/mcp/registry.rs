//! The MCP tools' declarations and who answers each (mcp/registry.ts): the tools as `tools.json` declares them
//! (names, descriptions, schemas, the very file the Bun server reads), the 15 kept loaded upfront (`CORE_TOOLS`; every
//! other one carries `_meta["anthropic/alwaysLoad"]: false` so Claude Code defers its schema behind ToolSearch), the
//! tools an add-on gives (`withheld`), and the handler each tool name runs (`crate::mcp::tools`).

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use edit_core::Project;
use serde_json::{json, Map, Value};

use crate::addons;
pub use crate::effect_tools::{image, text, Content};
use crate::App;

/// The declarations, as the Bun server's tools.json has them (kept the same file while both servers exist).
const DECLARED: &str = include_str!("tools.json");

/// Everyday edit tools kept loaded upfront (~10.5k tokens); the rest stay deferred behind Claude Code's ToolSearch
/// until a turn needs them (registry.ts `CORE_TOOLS`).
pub const CORE_TOOLS: [&str; 15] = [
    "get_project_brief",
    "get_edit_context",
    "apply_edit_plan",
    "batch",
    "render_frame",
    "contact_sheet",
    "look_at_media",
    "look_at_effect",
    "add_effect",
    "read_skill",
    "review_edit",
    "finish_edit",
    "wait",
    "update_clips",
    "update_clip",
];

/// Tools that leave the edit as it is: they look, listen, read or search. Claude Code runs the calls of one message
/// side by side only when each says it's read-only (`readOnlyHint`), and one after another otherwise. Without it a
/// 190 s `watch_footage` held up eight reads sent beside it, about 25 minutes an edit (measured over 8 of the team's
/// edits). A tool that saves a clip, a track or a setting never belongs here: two at once would each plan on a cut the
/// other is changing. Ones that only fill a cache or a transcript do.
pub const LOOK_TOOLS: [&str; 41] = [
    "list_projects",
    "other_projects",
    "get_project_brief",
    "get_edit_context",
    "get_project",
    "review_edit",
    "read_skill",
    "library",
    "list_library",
    "other_channels",
    "channel_uses",
    "channel_videos",
    "addons",
    "effect_versions",
    "edit_history",
    "render_frame",
    "contact_sheet",
    "look_at_media",
    "look_at_effect",
    "look_at_found",
    "check_shots",
    "find_in_footage",
    "find_camera_time",
    "media_transcript",
    "read_transcript",
    "transcribe",
    "listen",
    "measure_audio",
    "clean_detect",
    "search_web",
    "read_page",
    "read_youtube",
    "read_kanban",
    "search_youtube",
    "read_broll_source",
    "case_articles",
    "case_files",
    "read_upload",
    "read_review",
    "read_render_log",
    "wait",
];

/// Who a tool call came from: Edit's own agent (its turns connect with `?by=edit`) or another MCP client, by the name
/// its `initialize` gave ("mcp" when it gave none). `key` tells them apart in what's kept (changes.rs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    pub in_app: bool,
    pub key: String,
}

impl Caller {
    /// Edit's own agent, as its turns call (and what a call that says nothing of who it is counts as).
    pub fn in_app() -> Self {
        Self {
            in_app: true,
            key: IN_APP_KEY.to_owned(),
        }
    }

    pub fn outside(key: impl Into<String>) -> Self {
        Self {
            in_app: false,
            key: key.into(),
        }
    }
}

/// Edit's own agent's key (`IN_APP.key`).
pub const IN_APP_KEY: &str = "edit";

/// One call of a tool.
#[derive(Clone)]
pub struct ToolCall {
    pub app: Arc<App>,
    /// The tool's name.
    pub tool: String,
    /// Who called.
    pub caller: Caller,
    /// The tool's arguments (`{}` when none were sent).
    pub args: Value,
    /// The project it works on (resolved: explicit, the scope's, the UI's, else the most recent); "" for a tool that
    /// works with none (`list_projects`).
    pub project: String,
    /// `?project=` of the connection, when it's scoped to one project (Edit's own chats).
    pub scope: Option<String>,
}

impl ToolCall {
    pub fn arg(&self, name: &str) -> Option<&Value> {
        self.args.get(name).filter(|value| !value.is_null())
    }

    pub fn string(&self, name: &str) -> Option<&str> {
        self.args.get(name).and_then(Value::as_str)
    }

    pub fn number(&self, name: &str) -> Option<f64> {
        self.args.get(name).and_then(Value::as_f64)
    }

    /// A whole number (`Number.isInteger`): 3 and 3.0 alike.
    pub fn int(&self, name: &str) -> Option<i64> {
        int_of(self.args.get(name)?)
    }

    pub fn flag(&self, name: &str) -> Option<bool> {
        self.args.get(name).and_then(Value::as_bool)
    }
}

/// A whole number as JavaScript's `Number.isInteger` reads one.
pub fn int_of(value: &Value) -> Option<i64> {
    if let Some(whole) = value.as_i64() {
        return Some(whole);
    }
    let float = value.as_f64()?;
    #[allow(clippy::cast_possible_truncation)]
    (float.is_finite() && float.fract() == 0.0 && float.abs() < 9.007_199_254_740_992e15)
        .then_some(float as i64)
}

/// Why a tool failed.
#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    /// The agent's error text.
    Said(String),
    /// A whole answer that is still a failure (a batch with a call refused in it): it goes back as it is, marked as an
    /// error (registry.ts `Refused`).
    Refused(Vec<Content>),
}

impl Failure {
    pub fn message(&self) -> String {
        match self {
            Self::Said(said) => said.clone(),
            Self::Refused(content) => content
                .iter()
                .filter_map(|one| match one {
                    Content::Text(text) => Some(text.as_str()),
                    Content::Image { .. } => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }
}

impl From<String> for Failure {
    fn from(said: String) -> Self {
        Self::Said(said)
    }
}

impl From<&str> for Failure {
    fn from(said: &str) -> Self {
        Self::Said(said.to_owned())
    }
}

/// What a tool answers.
pub type Answer = Result<Vec<Content>, Failure>;
pub type BoxAnswer = Pin<Box<dyn Future<Output = Answer> + Send>>;
pub type Handler = fn(ToolCall) -> BoxAnswer;

/// A handler and how it's called.
#[derive(Clone, Copy)]
pub struct Registered {
    pub handler: Handler,
    /// Called without resolving a project first (`list_projects`).
    pub no_project: bool,
}

/// Every declared tool, in tools.json's order.
pub fn declared() -> &'static [Value] {
    static TOOLS: OnceLock<Vec<Value>> = OnceLock::new();
    TOOLS.get_or_init(|| match serde_json::from_str::<Vec<Value>>(DECLARED) {
        Ok(tools) => tools,
        Err(error) => {
            crate::diag::warn("mcp", &format!("tools.json doesn't read: {error}"));
            Vec::new()
        }
    })
}

/// Whether tools.json declares `name`.
pub fn is_declared(name: &str) -> bool {
    declared()
        .iter()
        .any(|tool| tool.get("name").and_then(Value::as_str) == Some(name))
}

/// The declaration with its metadata: every tool but the core ones deferred, and the ones that only look marked so.
fn with_meta(tool: &Value) -> Value {
    let name = tool.get("name").and_then(Value::as_str).unwrap_or("");
    let (core, looks) = (CORE_TOOLS.contains(&name), LOOK_TOOLS.contains(&name));
    let mut tool = tool.clone();
    if let Some(fields) = tool.as_object_mut() {
        if looks {
            fields.insert("annotations".to_owned(), json!({ "readOnlyHint": true }));
        }
        if core {
            return tool;
        }
        let meta = fields
            .entry("_meta")
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(meta) = meta.as_object_mut() {
            meta.insert("anthropic/alwaysLoad".to_owned(), Value::Bool(false));
        }
    }
    tool
}

/// Every declared tool, add-on tools included: what an unscoped client sees on `/mcp` (`allTools`). Each call is still
/// checked against its project's add-ons (`withheld`).
pub fn all_tools() -> Vec<Value> {
    declared().iter().map(with_meta).collect()
}

/// The tools a scoped connection lists (`toolsFor`): an add-on's tools only on a channel's project that has it.
pub fn tools_for(project: Option<&Project>) -> Vec<Value> {
    let given: BTreeSet<&str> = match project {
        Some(project)
            if project
                .channel
                .as_deref()
                .is_some_and(|one| !one.is_empty()) =>
        {
            addons::given_by()
                .iter()
                .filter(|(_, by)| by.iter().any(|name| addons::has(project, name)))
                .map(|(tool, _)| *tool)
                .collect()
        }
        _ => BTreeSet::new(),
    };
    let addon_tools = addons::addon_tools();
    declared()
        .iter()
        .filter(|tool| {
            let name = tool.get("name").and_then(Value::as_str).unwrap_or("");
            !addon_tools.contains(&name) || given.contains(name)
        })
        .map(with_meta)
        .collect()
}

/// Why a channel's project can't call `name`, a tool only an add-on gives (one it doesn't have), or None.
pub fn withheld(project: Option<&Project>, name: &str) -> Option<String> {
    let project = project?;
    let channel = project.channel.as_deref().filter(|one| !one.is_empty())?;
    let by = addons::given_by().get(name)?;
    if by.iter().any(|one| addons::has(project, one)) {
        return None;
    }
    let said = by
        .iter()
        .map(|one| addons::title_of(one))
        .collect::<Vec<_>>()
        .join(" or ");
    let set_here = by
        .iter()
        .any(|one| addons::item_of(channel, one).is_some_and(|item| item.on));
    let long = addons::form_of(project) == "long";
    Some(if set_here {
        format!(
            "{name} comes with this channel's {said} add-on, which is on here for its {} only: this project is {}.",
            if long { "Shorts" } else { "long videos" },
            if long { "a long one" } else { "a Short" }
        )
    } else {
        format!(
            "{name} comes with this channel's {said} add-on, which isn't on here. If the person wants it for every video here, set_addon switches it on (a teacher's to do), and {name} is yours from your next turn."
        )
    })
}

/// The registered handlers, by tool name.
pub fn handlers() -> &'static HashMap<&'static str, Registered> {
    static HANDLERS: OnceLock<HashMap<&'static str, Registered>> = OnceLock::new();
    HANDLERS.get_or_init(crate::mcp::tools::table)
}

/// The handler for `name`, if one is registered.
pub fn handler_for(name: &str) -> Option<Registered> {
    handlers().get(name).copied()
}

/// The tools declared but not registered (none, once every slice is in).
pub fn unregistered() -> Vec<String> {
    declared()
        .iter()
        .filter_map(|tool| tool.get("name").and_then(Value::as_str))
        .filter(|name| handler_for(name).is_none())
        .map(str::to_owned)
        .collect()
}

/// A tool's answer as MCP content.
pub fn content_json(content: &[Content]) -> Value {
    Value::Array(content.iter().map(Content::to_json).collect())
}

/// `{type: "text", text}` lines of an answer, joined (tests, `edit tool`).
pub fn text_of(content: &[Content]) -> String {
    Failure::Refused(content.to_vec()).message()
}

/// An empty JSON object, for a call given no arguments.
pub fn no_args() -> Value {
    json!({})
}
