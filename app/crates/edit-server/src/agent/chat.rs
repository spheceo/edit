//! A project's chat as it's kept (agent.ts `Chat`, `Entry`, `Queued`): in memory with its running turn's state, and on
//! disk beside the project (`projects/<id>.chat.json`, chat_sync.rs carries it to the team's other Macs) in the Bun
//! server's exact format: `{provider, thread, model, effort, tools?, queue?, entries, savedAt}`, each entry's and
//! queued message's fields in their order, the empty options left out. A chat that can't be read is set aside, never
//! written over (`read_chat` refuses it as serde would).
//!
//! Also the words a new conversation starts with when the last one can't go on (`recap_of`, `handoff_brief`,
//! `fresh_prompt`), and a tool call's one-line summary (`summarize_args`).

use std::collections::BTreeMap;
use std::time::Instant;

use edit_core::{Project, ScriptBlock};
use serde::{Serialize, Serializer};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

/// A file attached to a person's message (chat_attachments.ts).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Attached {
    pub name: String,
    /// image, video, audio or file.
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

const KINDS: [&str; 4] = ["image", "video", "audio", "file"];
/// A message carries at most this many.
const ATTACHED_MOST: usize = 20;

/// The page's list (a JSON string, as the route's fields are), checked; nothing given is none.
pub fn read_attached(given: Option<&str>) -> Result<Vec<Attached>, String> {
    let Some(given) = given.filter(|given| !given.trim().is_empty()) else {
        return Ok(Vec::new());
    };
    let value: Value =
        serde_json::from_str(given).map_err(|_| "attachments: not JSON".to_owned())?;
    let list = value
        .as_array()
        .ok_or_else(|| "attachments: expected a list".to_owned())?;
    if list.len() > ATTACHED_MOST {
        return Err(format!(
            "attachments: at most {ATTACHED_MOST} files with one message"
        ));
    }
    list.iter()
        .enumerate()
        .map(|(index, item)| {
            let fields = item
                .as_object()
                .ok_or_else(|| format!("attachments[{index}]: expected a file"))?;
            let name = fields
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.trim().is_empty())
                .ok_or_else(|| format!("attachments[{index}]: missing its name"))?;
            let kind = fields
                .get("kind")
                .and_then(Value::as_str)
                .filter(|kind| KINDS.contains(kind))
                .unwrap_or("file");
            Ok(Attached {
                name: name.chars().take(200).collect(),
                kind: kind.to_owned(),
                media: fields
                    .get("media")
                    .and_then(Value::as_str)
                    .filter(|one| !one.is_empty())
                    .map(str::to_owned),
                file: fields
                    .get("file")
                    .and_then(Value::as_str)
                    .filter(|one| !one.is_empty())
                    .map(str::to_owned),
            })
        })
        .collect()
}

/// An entry's saved list, read back leniently (a bad one is dropped, never the chat).
pub fn saved_attached(value: Option<&Value>) -> Option<Vec<Attached>> {
    let list = value?.as_array()?;
    let out: Vec<Attached> = list
        .iter()
        .filter_map(|item| {
            let fields = item.as_object()?;
            let name = fields.get("name")?.as_str()?;
            Some(Attached {
                name: name.to_owned(),
                kind: fields
                    .get("kind")
                    .and_then(Value::as_str)
                    .filter(|kind| KINDS.contains(kind))
                    .unwrap_or("file")
                    .to_owned(),
                media: fields
                    .get("media")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                file: fields
                    .get("file")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            })
        })
        .collect();
    (!out.is_empty()).then_some(out)
}

/// What the model reads after the message about its files (the chat shows the files, not this).
pub fn attached_text(list: &[Attached], shown: &[String]) -> String {
    if list.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = list
        .iter()
        .map(|one| match &one.media {
            Some(media) => {
                let seen = if shown.contains(media) {
                    ", the picture above"
                } else {
                    ""
                };
                format!(
                    "- \"{}\": {} media {media}{seen} (in the project's media, uploaded just now)",
                    one.name, one.kind
                )
            }
            None => format!(
                "- \"{}\": a file (read_upload name \"{}\")",
                one.name,
                one.file.as_deref().unwrap_or(&one.name)
            ),
        })
        .collect();
    format!(
        "\n\nThe person attached {} to the message:\n{}",
        if list.len() == 1 {
            "this file"
        } else {
            "these files"
        },
        lines.join("\n")
    )
}

/// A number as JavaScript writes it: whole ones without a point.
pub fn js_number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9e15 {
        #[allow(clippy::cast_possible_truncation)]
        let whole = value as i64;
        json!(whole)
    } else {
        json!(value)
    }
}

fn number_or_null<S: Serializer>(value: &Option<f64>, serializer: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => js_number(*value).serialize(serializer),
        None => serializer.serialize_none(),
    }
}

/// One line of the chat.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Entry {
    pub id: String,
    /// user, assistant, tool, error, thinking, compact or note.
    pub kind: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Full tool arguments or an error's own words, shown when the row is opened.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<Attached>>,
    /// The id the person's page sent the message with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub send_id: Option<String>,
    /// "edit": a turn Edit started itself, shown as Edit's own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// A teaching call's answer, as the tool gave it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    pub at: u64,
    pub updated: u64,
}

impl Entry {
    pub fn new(id: String, kind: &str, text: impl Into<String>) -> Self {
        Self {
            id,
            kind: kind.to_owned(),
            text: text.into(),
            ..Self::default()
        }
    }

    pub fn with_status(mut self, status: &str) -> Self {
        self.status = Some(status.to_owned());
        self
    }

    /// Done or failed: nothing more comes for it.
    pub fn settled(&self) -> bool {
        matches!(self.status.as_deref(), Some("done" | "failed"))
    }
}

/// A message the person sent while a turn ran: it goes as the next turn when this one ends, or now by Steer.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Queued {
    pub id: String,
    pub text: String,
    pub at: u64,
    /// The editor's frame when it was written.
    #[serde(serialize_with = "number_or_null")]
    pub playhead: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<Attached>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub send_id: Option<String>,
    /// `edit do --budget`: its turn stops once it has spent this many US dollars.
    #[serde(
        rename = "budget_usd",
        skip_serializing_if = "Option::is_none",
        serialize_with = "number_or_null"
    )]
    pub budget: Option<f64>,
}

/// A saved chat's queue: what can't be read is left out (it never refuses the chat).
fn read_queue(value: Option<&Value>) -> Vec<Queued> {
    let Some(list) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|one| {
            let given = one.as_object()?;
            let id = given.get("id")?.as_str()?;
            let text = given.get("text")?.as_str()?;
            Some(Queued {
                id: id.to_owned(),
                text: text.to_owned(),
                at: whole(given.get("at")),
                playhead: given
                    .get("playhead")
                    .and_then(Value::as_f64)
                    .filter(|one| one.is_finite()),
                attachments: saved_attached(given.get("attachments")),
                model: given
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                effort: given
                    .get("effort")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                send_id: given
                    .get("send_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                budget: given
                    .get("budget_usd")
                    .and_then(Value::as_f64)
                    .filter(|one| one.is_finite() && *one > 0.0),
            })
        })
        .collect()
}

fn whole(value: Option<&Value>) -> u64 {
    match value {
        Some(Value::Number(number)) => number
            .as_u64()
            .or_else(|| {
                number.as_f64().filter(|one| *one >= 0.0).map(|one| {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let whole = one as u64;
                    whole
                })
            })
            .unwrap_or(0),
        _ => 0,
    }
}

/// The tools a Claude session last saw (tool_changes.ts): their arguments by name, and a hash of them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ToolSchema {
    pub hash: String,
    pub tools: BTreeMap<String, Vec<String>>,
}

impl ToolSchema {
    /// The schema of `tools` (their names and argument names).
    pub fn of(tools: BTreeMap<String, Vec<String>>) -> Self {
        let text = serde_json::to_string(&tools).unwrap_or_default();
        let digest = Sha256::digest(text.as_bytes());
        let hash: String = digest
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Self { hash, tools }
    }

    /// The running build's: every declared tool's arguments, `project_id` left out.
    pub fn current() -> Self {
        let mut tools = BTreeMap::new();
        for tool in crate::mcp::registry::declared() {
            let Some(name) = tool.get("name").and_then(Value::as_str) else {
                continue;
            };
            let mut args: Vec<String> = tool
                .get("inputSchema")
                .and_then(|schema| schema.get("properties"))
                .and_then(Value::as_object)
                .map(|properties| {
                    properties
                        .keys()
                        .filter(|arg| *arg != "project_id")
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            args.sort();
            tools.insert(name.to_owned(), args);
        }
        Self::of(tools)
    }

    /// A schema as saved with a chat, or `None` when it isn't one.
    pub fn read(value: Option<&Value>) -> Option<Self> {
        let given = value?.as_object()?;
        let hash = given.get("hash")?.as_str()?;
        let tools = given
            .get("tools")?
            .as_object()?
            .iter()
            .filter_map(|(name, args)| {
                Some((
                    name.clone(),
                    args.as_array()?
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect(),
                ))
            })
            .collect();
        Some(Self {
            hash: hash.to_owned(),
            tools,
        })
    }

    /// One line saying what changed from `self` to `after`; "" when nothing a session would notice did.
    pub fn changes(&self, after: &Self) -> String {
        if self.hash == after.hash {
            return String::new();
        }
        let mut parts = Vec::new();
        let added: Vec<&str> = after
            .tools
            .keys()
            .filter(|name| !self.tools.contains_key(*name))
            .map(String::as_str)
            .collect();
        let removed: Vec<&str> = self
            .tools
            .keys()
            .filter(|name| !after.tools.contains_key(*name))
            .map(String::as_str)
            .collect();
        for (name, now) in &after.tools {
            let Some(was) = self.tools.get(name) else {
                continue;
            };
            let gained: Vec<&str> = now
                .iter()
                .filter(|arg| !was.contains(arg))
                .map(String::as_str)
                .collect();
            let lost: Vec<&str> = was
                .iter()
                .filter(|arg| !now.contains(arg))
                .map(String::as_str)
                .collect();
            if !gained.is_empty() {
                parts.push(format!("{name} gained {}", gained.join(", ")));
            }
            if !lost.is_empty() {
                parts.push(format!("{name} lost {}", lost.join(", ")));
            }
        }
        if !added.is_empty() {
            parts.push(format!(
                "new tool{} {}",
                if added.len() == 1 { "" } else { "s" },
                added.join(", ")
            ));
        }
        if !removed.is_empty() {
            parts.push(format!("gone: {}", removed.join(", ")));
        }
        if parts.is_empty() {
            return String::new();
        }
        format!(
            "(Edit updated since this chat last looked at its tools: {}. Use what's new where it fits; the tools' current descriptions say how.)",
            parts.join("; ")
        )
    }
}

/// A project's chat: what's saved, and its running turn's state.
#[derive(Clone, Debug)]
pub struct Chat {
    /// "claude", or `None` for one Claude Code can't resume (the Codex days').
    pub provider: Option<String>,
    pub thread: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub entries: Vec<Entry>,
    pub running: bool,
    /// When the running turn started, to time it.
    pub started: Option<Instant>,
    /// Turns restarted in a row after the model was at capacity.
    pub retries: u32,
    /// The person pressed stop: nothing restarts on its own until they send again.
    pub halted: bool,
    /// Identifies this work so retries can't revive an old turn.
    pub generation: u64,
    /// When the running turn last heard from its agent.
    pub heard: Instant,
    /// Edit ended the running turn itself: what it says after is ignored.
    pub dropped: bool,
    pub tools: Option<ToolSchema>,
    pub queue: Vec<Queued>,
    /// The running turn's budget in US dollars, `None`: the usual limits.
    pub budget: Option<f64>,
}

impl Default for Chat {
    fn default() -> Self {
        Self {
            provider: None,
            thread: None,
            model: None,
            effort: None,
            entries: Vec::new(),
            running: false,
            started: None,
            retries: 0,
            halted: false,
            generation: 0,
            heard: Instant::now(),
            dropped: false,
            tools: None,
            queue: Vec::new(),
            budget: None,
        }
    }
}

/// The chat as it's written to disk, its fields in the Bun server's order.
#[derive(Serialize)]
struct Snapshot<'a> {
    provider: &'a Option<String>,
    thread: &'a Option<String>,
    model: &'a Option<String>,
    effort: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<&'a ToolSchema>,
    #[serde(skip_serializing_if = "<[Queued]>::is_empty")]
    queue: &'a [Queued],
    entries: &'a [Entry],
    #[serde(rename = "savedAt")]
    saved_at: u64,
}

impl Chat {
    /// The file's text, saved `now`.
    pub fn snapshot(&self, now: u64) -> String {
        serde_json::to_string(&Snapshot {
            provider: &self.provider,
            thread: &self.thread,
            model: &self.model,
            effort: &self.effort,
            tools: self.tools.as_ref(),
            queue: &self.queue,
            entries: &self.entries,
            saved_at: now,
        })
        .unwrap_or_default()
    }

    /// The queue as it's sent: each message's fields, keys sorted (the Bun server's `sorted`).
    pub fn queue_json(&self) -> Vec<Value> {
        self.queue
            .iter()
            .map(|one| serde_json::to_value(one).unwrap_or(Value::Null))
            .collect()
    }

    /// The last person's message's id.
    pub fn last_user(&self) -> Option<&Entry> {
        self.entries.iter().rev().find(|one| one.kind == "user")
    }
}

/// A saved chat, read as serde reads `Chat` (every field defaults; a wrong type refuses the whole file).
pub fn read_chat(text: &str) -> Result<Chat, String> {
    let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let given = value
        .as_object()
        .ok_or_else(|| "invalid type: expected struct Chat".to_owned())?;
    let option = |name: &str| -> Result<Option<String>, String> {
        match given.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(_) => Err(format!("{name}: invalid type, expected a string")),
        }
    };
    let mut chat = Chat {
        thread: option("thread")?,
        provider: match option("provider")?.as_deref() {
            Some("claude") => Some("claude".to_owned()),
            Some("opencode") => Some("opencode".to_owned()),
            Some("codex") => Some("codex".to_owned()),
            _ => None,
        },
        model: option("model")?,
        effort: option("effort")?,
        tools: ToolSchema::read(given.get("tools")),
        queue: read_queue(given.get("queue")),
        ..Chat::default()
    };
    if let Some(entries) = given.get("entries") {
        let list = entries
            .as_array()
            .ok_or_else(|| "entries: invalid type, expected a sequence".to_owned())?;
        let mut used: std::collections::HashSet<String> = list
            .iter()
            .filter_map(|one| one.get("id")?.as_str().map(str::to_owned))
            .collect();
        for (index, item) in list.iter().enumerate() {
            let fields = item
                .as_object()
                .ok_or_else(|| "entries: invalid type, expected struct Entry".to_owned())?;
            // A legacy synced transcript can contain just the speaker and text.
            // Preserve its messages with stable IDs without loosening validation for tool calls.
            let id = match fields.get("id") {
                Some(Value::String(id)) => id.clone(),
                None if given.get("savedAt").is_some_and(Value::is_number)
                    && matches!(
                        fields.get("kind").and_then(Value::as_str),
                        Some("user" | "assistant")
                    )
                    && fields.get("text").is_some_and(Value::is_string) =>
                {
                    let mut id = format!("legacy-{index}");
                    while !used.insert(id.clone()) {
                        id.push('_');
                    }
                    id
                }
                _ => return Err("missing field `id`".to_owned()),
            };
            let kind = fields
                .get("kind")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing field `kind`".to_owned())?;
            let text_of = |name: &str| fields.get(name).and_then(Value::as_str).map(str::to_owned);
            chat.entries.push(Entry {
                id,
                kind: kind.to_owned(),
                text: text_of("text").unwrap_or_default(),
                tool: text_of("tool"),
                status: text_of("status"),
                detail: text_of("detail"),
                attachments: saved_attached(fields.get("attachments")),
                send_id: text_of("send_id"),
                by: (fields.get("by").and_then(Value::as_str) == Some("edit"))
                    .then(|| "edit".to_owned()),
                result: text_of("result"),
                at: whole(fields.get("at")),
                updated: whole(fields.get("updated")),
            });
        }
    }
    Ok(chat)
}

/// An entry as the page and the events get it: its keys sorted (the Bun server's `sorted`).
pub fn entry_json(entry: &Entry) -> Value {
    serde_json::to_value(entry).unwrap_or(Value::Null)
}

// ------------------------------------------------------------------------------------- a new conversation's words

/// The first words of a turn that starts a new conversation because the last one can't go on.
pub const SESSION_GONE: &str = "(Edit, automatically) The earlier conversation couldn't be picked up again, so this is a new one: get_edit_context shows what's already done.";

/// The most of the earlier chat a new conversation is told (characters).
const RECAP_CHARS: usize = 6000;
/// The most of any one message in it (characters).
const RECAP_MESSAGE_CHARS: usize = 600;

/// The first `count` characters of `text`.
pub fn take_chars(text: &str, count: usize) -> String {
    text.chars().take(count).collect()
}

fn squeeze(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What was said before the turn now starting: the person's messages and the agent's answers, the tools it ran
/// between them, newest kept first up to RECAP_CHARS. Empty when there was nothing before.
pub fn recap_of(entries: &[Entry]) -> String {
    let mut current = entries.len();
    while current > 0
        && entries
            .get(current - 1)
            .is_some_and(|one| one.kind != "user")
    {
        current -= 1;
    }
    let before = entries.get(..current.saturating_sub(1)).unwrap_or(&[]);
    let mut lines: Vec<String> = Vec::new();
    let mut tools: Vec<(String, usize)> = Vec::new();
    let ran = |tools: &mut Vec<(String, usize)>, lines: &mut Vec<String>| {
        if !tools.is_empty() {
            let named: Vec<String> = tools
                .iter()
                .map(|(name, times)| {
                    if *times > 1 {
                        format!("{name} ×{times}")
                    } else {
                        name.clone()
                    }
                })
                .collect();
            lines.push(format!("(you ran {})", named.join(", ")));
        }
        tools.clear();
    };
    for one in before {
        if one.kind == "tool" {
            if let Some(tool) = &one.tool {
                match tools.iter_mut().find(|(name, _)| name == tool) {
                    Some((_, times)) => *times += 1,
                    None => tools.push((tool.clone(), 1)),
                }
            }
        }
        if (one.kind != "user" && one.kind != "assistant") || one.text.trim().is_empty() {
            continue;
        }
        ran(&mut tools, &mut lines);
        let text = squeeze(&one.text);
        let said = if text.chars().count() > RECAP_MESSAGE_CHARS {
            format!("{}…", take_chars(&text, RECAP_MESSAGE_CHARS))
        } else {
            text
        };
        let who = if one.kind == "assistant" {
            "You"
        } else if one.by.as_deref() == Some("edit") {
            "Edit"
        } else {
            "Me"
        };
        lines.push(format!("{who}: {said}"));
    }
    ran(&mut tools, &mut lines);
    let mut kept: Vec<String> = Vec::new();
    let mut used = 0;
    for line in lines.iter().rev() {
        let count = line.chars().count();
        if used + count > RECAP_CHARS {
            kept.push("(earlier turns left out)".to_owned());
            break;
        }
        kept.push(line.clone());
        used += count + 1;
    }
    kept.reverse();
    kept.join("\n")
}

/// Rounded to a tenth, as `Math.round(x * 10) / 10` prints.
fn tenth(value: f64) -> String {
    let rounded = (value * 10.0).round() / 10.0;
    crate::claude::number_text(rounded)
}

/// A compact handoff for a new conversation: where the timeline stands, so it doesn't begin blind. "" for a project
/// with nothing in it yet.
pub fn handoff_brief(project: Option<&Project>) -> String {
    let Some(project) = project else {
        return String::new();
    };
    let blocks = project
        .script
        .as_ref()
        .map_or(0, |script| script.blocks.len());
    if project.clips.is_empty() && project.media.is_empty() && blocks == 0 {
        return String::new();
    }
    let fps = project.settings.fps;
    let end = project
        .clips
        .iter()
        .map(edit_core::Clip::end)
        .max()
        .unwrap_or(0)
        .max(0);
    #[allow(clippy::cast_precision_loss)]
    let seconds = end as f64 / f64::from(fps.max(1));
    let mut lines = vec![format!(
        "Project “{}”: timeline {} s, {} clips on {} tracks, {} media.",
        project.name,
        tenth(seconds),
        project.clips.len(),
        project.tracks.len(),
        project.media.len()
    )];
    if let Some(script) = &project.script {
        let comments: Vec<&str> = script
            .blocks
            .iter()
            .flat_map(|block| match block {
                ScriptBlock::Footage { comments, .. } | ScriptBlock::Narration { comments, .. } => {
                    comments.iter().map(|comment| comment.text.as_str())
                }
            })
            .collect();
        let mut line = format!("Script: {} blocks", script.blocks.len());
        if !comments.is_empty() {
            line.push_str(&format!(", {} comments", comments.len()));
        }
        line.push('.');
        if !comments.is_empty() {
            let notes: Vec<String> = comments
                .iter()
                .take(3)
                .map(|text| take_chars(&squeeze(text), 120))
                .collect();
            line.push_str(&format!(" Notes: {}", notes.join(" · ")));
        }
        lines.push(line);
    }
    lines.push("Read get_edit_context before measuring or changing anything; treat its tracks, media, script blocks, comments and audit issues as already established, not work to redo.".to_owned());
    lines.join("\n")
}

/// A new conversation's first message: why it's new, the handoff and what was said before, then the person's message.
pub fn fresh_prompt(entries: &[Entry], text: &str, brief: &str) -> String {
    let recap = recap_of(entries);
    let parts: Vec<String> = [
        (!brief.is_empty()).then(|| format!("Where the edit stands now:\n{brief}")),
        (!recap.is_empty()).then(|| format!("What was said before, oldest first:\n\n{recap}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        format!("{SESSION_GONE} My message:\n\n{text}")
    } else {
        format!(
            "{SESSION_GONE} {}\n\nMy message:\n\n{text}",
            parts.join("\n\n")
        )
    }
}

/// A resumed conversation Claude refuses before its first model call (too long, a picture it won't take): the turn
/// starts a new one instead.
pub fn stuck_conversation(error: &str) -> bool {
    static PATTERN: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)prompt is too long|invalid_request_error|request_too_large|request too large|could not process image|\bimage\b[^.]{0,120}\b(exceeds|too large|too big|dimensions)").ok()
    });
    PATTERN
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(error))
}

/// JSON with sorted keys, as the Bun server's `stableStringify` writes it (`indent` 2 for a tool row's detail).
pub fn stable(value: &Value, pretty: bool) -> String {
    // serde_json's maps are sorted here (no preserve_order), so its own writers give sorted keys.
    if pretty {
        serde_json::to_string_pretty(value).unwrap_or_default()
    } else {
        value.to_string()
    }
}

/// A one-line view of tool arguments for the chat ("text: Your title · start: 2").
pub fn summarize_args(args: &Value) -> String {
    let Some(object) = args.as_object() else {
        return String::new();
    };
    let mut keys: Vec<&String> = object.keys().filter(|key| *key != "project_id").collect();
    keys.sort();
    let text: Vec<String> = keys
        .into_iter()
        .map(|key| {
            let shown = match object.get(key) {
                Some(Value::String(text)) => text.clone(),
                Some(other) => stable(other, false),
                None => "null".to_owned(),
            };
            format!("{key}: {}", take_chars(&shown, 60))
        })
        .collect();
    let joined = text.join(" · ");
    if joined.chars().count() > 140 {
        format!("{}…", take_chars(&joined, 140))
    } else {
        joined
    }
}

/// What a failed call's line says: its error, or a batch's summary (its last line).
pub fn failed_text(tool: &str, said: &str) -> String {
    if tool == "batch" || tool.ends_with("__batch") {
        said.trim_end().lines().last().unwrap_or(said).to_owned()
    } else {
        said.to_owned()
    }
}

/// Whether Claude Code's first message says Edit's own tools (`edit`) failed to connect.
pub fn edit_tools_failed(message: &Value) -> bool {
    if message.get("type").and_then(Value::as_str) != Some("system")
        || message.get("subtype").and_then(Value::as_str) != Some("init")
    {
        return false;
    }
    message
        .get("mcp_servers")
        .and_then(Value::as_array)
        .and_then(|servers| {
            servers
                .iter()
                .find(|server| server.get("name").and_then(Value::as_str) == Some("edit"))
        })
        .is_some_and(|edit| {
            !matches!(
                edit.get("status").and_then(Value::as_str),
                Some("connected" | "pending")
            )
        })
}

/// Whether a turn's very first tool call(s) failed with "No such tool available" before Edit's MCP server connected.
pub fn edit_tool_missing(message: &Value, succeeded: usize) -> bool {
    if succeeded > 0 || message.get("type").and_then(Value::as_str) != Some("user") {
        return false;
    }
    message
        .get("message")
        .and_then(|inner| inner.get("content"))
        .and_then(Value::as_array)
        .is_some_and(|blocks| {
            blocks.iter().any(|block| {
                block.get("type").and_then(Value::as_str) == Some("tool_result")
                    && block.get("is_error").and_then(Value::as_bool) == Some(true)
                    && crate::claude::result_text(block.get("content").unwrap_or(&Value::Null))
                        .to_lowercase()
                        .contains("no such tool available")
            })
        })
}

/// The sorted object for `map`.
pub fn object(map: Map<String, Value>) -> Value {
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(kind: &str, text: &str) -> Entry {
        Entry::new(format!("{kind}-1"), kind, text)
    }

    #[test]
    fn a_chat_reads_back_as_it_was_written() {
        let mut chat = Chat {
            provider: Some("claude".into()),
            thread: Some("t1".into()),
            ..Chat::default()
        };
        let mut entry = said("user", "hello");
        entry.send_id = Some("s1".into());
        entry.at = 5;
        entry.updated = 6;
        chat.entries.push(entry);
        chat.queue.push(Queued {
            id: "q1".into(),
            text: "next".into(),
            at: 7,
            playhead: Some(12.0),
            budget: Some(12.5),
            ..Queued::default()
        });
        let text = chat.snapshot(99);
        assert_eq!(
            text,
            r#"{"provider":"claude","thread":"t1","model":null,"effort":null,"queue":[{"id":"q1","text":"next","at":7,"playhead":12,"budget_usd":12.5}],"entries":[{"id":"user-1","kind":"user","text":"hello","send_id":"s1","at":5,"updated":6}],"savedAt":99}"#
        );
        let back = read_chat(&text).unwrap();
        assert_eq!(back.entries, chat.entries);
        assert_eq!(back.queue, chat.queue);
        assert_eq!(back.thread.as_deref(), Some("t1"));
    }

    #[test]
    fn legacy_chat_entries_survive_cloud_pull_with_stable_unique_ids() {
        let legacy = r#"{"savedAt":5,"entries":[{"kind":"user","text":"first"},{"kind":"assistant","text":"second","id":"legacy-0"}]}"#;
        let chat = read_chat(legacy).unwrap();
        assert_eq!(chat.entries.first().unwrap().id, "legacy-0_");
        assert_eq!(chat.entries, read_chat(legacy).unwrap().entries);
        assert!(read_chat(r#"{"savedAt":5,"entries":[{"kind":"tool","text":"bad"}]}"#).is_err());
    }

    #[test]
    fn a_chat_with_a_wrong_type_is_refused() {
        assert!(read_chat(r#"{"thread": 3}"#).is_err());
        assert!(read_chat(r#"{"entries": [{"kind": "user"}]}"#).is_err());
        assert!(read_chat("[]").is_err());
        assert_eq!(
            read_chat(r#"{"provider": "codex", "thread": "x"}"#)
                .unwrap()
                .provider
                .as_deref(),
            Some("codex")
        );
        assert_eq!(
            read_chat(r#"{"provider": "opencode", "thread": "ses_1"}"#)
                .unwrap()
                .provider
                .as_deref(),
            Some("opencode")
        );
    }

    #[test]
    fn a_recap_says_what_came_before_the_message() {
        let mut tool = said("tool", "");
        tool.tool = Some("get_edit_context".into());
        let entries = vec![
            said("user", "make it   tight"),
            tool.clone(),
            tool,
            said("assistant", "Tightened."),
            said("user", "now this"),
        ];
        assert_eq!(
            recap_of(&entries),
            "Me: make it tight\n(you ran get_edit_context ×2)\nYou: Tightened."
        );
        assert_eq!(recap_of(&[said("user", "only")]), "");
        assert!(fresh_prompt(&entries, "now this", "").ends_with("My message:\n\nnow this"));
        assert_eq!(
            fresh_prompt(&[], "hi", ""),
            format!("{SESSION_GONE} My message:\n\nhi")
        );
    }

    #[test]
    fn arguments_read_in_a_line() {
        assert_eq!(
            summarize_args(&json!({ "text": "Your title", "start": 2, "project_id": "p" })),
            "start: 2 · text: Your title"
        );
        assert_eq!(summarize_args(&json!([1])), "");
        assert_eq!(
            failed_text("batch", "a\n2 applied, 1 refused\n"),
            "2 applied, 1 refused"
        );
    }

    #[test]
    fn tool_changes_are_said_once() {
        let before = ToolSchema::of(BTreeMap::from([
            ("look".to_owned(), vec!["at".to_owned()]),
            ("gone".to_owned(), vec![]),
        ]));
        let after = ToolSchema::of(BTreeMap::from([
            ("look".to_owned(), vec!["at".to_owned(), "pick".to_owned()]),
            ("wait".to_owned(), vec![]),
        ]));
        assert_eq!(
            before.changes(&after),
            "(Edit updated since this chat last looked at its tools: look gained pick; new tool wait; gone: gone. Use what's new where it fits; the tools' current descriptions say how.)"
        );
        assert_eq!(after.changes(&after), "");
        assert_eq!(before.hash.len(), 16);
    }

    #[test]
    fn stuck_and_missing_tools_are_seen() {
        assert!(stuck_conversation("prompt is too long: 1200000 tokens"));
        assert!(!stuck_conversation("overloaded"));
        assert!(edit_tools_failed(
            &json!({ "type": "system", "subtype": "init", "mcp_servers": [{ "name": "edit", "status": "failed" }] })
        ));
        assert!(!edit_tools_failed(
            &json!({ "type": "system", "subtype": "init", "mcp_servers": [{ "name": "edit", "status": "connected" }] })
        ));
        let missing = json!({ "type": "user", "message": { "content": [{ "type": "tool_result", "is_error": true, "content": "No such tool available: mcp__edit__x" }] } });
        assert!(edit_tool_missing(&missing, 0));
        assert!(!edit_tool_missing(&missing, 1));
    }

    #[test]
    fn attachments_are_checked() {
        let list = read_attached(Some(r#"[{"name": "a.png", "kind": "image", "media": "m1"}, {"name": "b.pdf", "kind": "doc", "file": "b.pdf"}]"#)).unwrap();
        assert_eq!(list[1].kind, "file");
        assert!(read_attached(Some("{}")).is_err());
        assert!(read_attached(Some(r#"[{"kind": "image"}]"#)).is_err());
        let text = attached_text(&list, &["m1".to_owned()]);
        assert!(text.contains("image media m1, the picture above"));
        assert!(text.contains("read_upload name \"b.pdf\""));
    }
}
