//! Who answers (`@edit/types/models`, model_choice.ts, agent_models.ts): the person's pick in the chats' model menu,
//! kept in `<home>/models.json` (how hard every chat thinks, the model a script's or idea's revisions run on, each
//! project's own model); Claude Code's own models as one list for everything that picks one (`edit models`, `edit do
//! --model --effort`, the app's menu), kept a day in `<home>/agent/claude-models.json`, beside the OpenCode and Codex
//! models an edit chat offers; and what each chat's latest turn ran on and spent (`<home>/agent/turns-used.json`).

use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::claude;

/// A model the menus name: what Claude Code is asked for, and what the chat shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClaudeModel {
    pub id: &'static str,
    pub name: &'static str,
}

pub const OPUS: ClaudeModel = ClaudeModel {
    id: "claude-opus-5-6",
    name: "Opus 5.6",
};
pub const SONNET: ClaudeModel = ClaudeModel {
    id: "claude-sonnet-5-6",
    name: "Sonnet 5.6",
};
pub const FABLE: ClaudeModel = ClaudeModel {
    id: "claude-fable-5-2",
    name: "Fable 5.2",
};
/// The versions before these, and what follows each: a pick saved as one (`models.json`, a browser's own copy) goes on
/// to the new version by itself, never back to the default. A turn already run on one keeps its name.
pub const OLDER: [(ClaudeModel, ClaudeModel); 2] = [
    (
        ClaudeModel {
            id: "claude-opus-5-5",
            name: "Opus 5.5",
        },
        OPUS,
    ),
    (
        ClaudeModel {
            id: "claude-sonnet-5-5",
            name: "Sonnet 5.5",
        },
        SONNET,
    ),
];
/// `id`, or the version that follows it.
pub fn current(id: &str) -> &str {
    OLDER
        .iter()
        .find(|(old, _)| old.id == id)
        .map_or(id, |(_, new)| new.id)
}
/// OpenCode's two cheap models, offered in an edit's chat beside the Claude ones.
pub const DEEPSEEK: ClaudeModel = ClaudeModel {
    id: crate::opencode::DEEPSEEK,
    name: "DeepSeek V4.1 Flash",
};
pub const GLM: ClaudeModel = ClaudeModel {
    id: crate::opencode::GLM,
    name: "GLM-5.3-Flash",
};
pub const MUSE: ClaudeModel = ClaudeModel {
    id: crate::opencode::MUSE,
    name: "Muse Ember 1.1",
};
/// Codex's model, offered in an edit's chat beside the Claude and OpenCode ones, fixed at low reasoning.
pub const CODEX: ClaudeModel = ClaudeModel {
    id: crate::codex::MODEL,
    name: crate::codex::NAME,
};

/// What a revision can be asked of, in the menu's order.
pub const REVISION_MODELS: [ClaudeModel; 2] = [OPUS, SONNET];
/// The thinking levels the menu offers, in order.
pub const EFFORTS: [&str; 4] = ["low", "medium", "high", "xhigh"];
pub const DEFAULT_EFFORT: &str = "medium";
/// An edit's turns until the person picks: Opus 5.6, thinking high.
pub const EDIT_MODEL: ClaudeModel = OPUS;
pub const EDIT_EFFORT: &str = "high";
/// Models available in an edit chat at any time, in menu order.
pub const EDIT_MODELS: [ClaudeModel; 7] = [FABLE, OPUS, SONNET, DEEPSEEK, GLM, MUSE, CODEX];
/// How many projects' picks are kept (the oldest go first).
pub const PROJECT_PICKS: usize = 500;

/// The person's choice in the model menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelChoice {
    pub revision: String,
    pub effort: String,
    pub edit_effort: String,
    /// Each project's own pick, oldest first.
    pub projects: Vec<(String, String)>,
}

impl Default for ModelChoice {
    fn default() -> Self {
        Self {
            revision: OPUS.id.to_owned(),
            effort: DEFAULT_EFFORT.to_owned(),
            edit_effort: EDIT_EFFORT.to_owned(),
            projects: Vec::new(),
        }
    }
}

impl ModelChoice {
    /// A saved or sent choice, anything unknown in it taken as the default.
    pub fn read(value: &Value) -> Self {
        let given = value.as_object().cloned().unwrap_or_default();
        let defaults = Self::default();
        let revision = REVISION_MODELS
            .iter()
            .find(|model| {
                given.get("revision").and_then(Value::as_str).map(current) == Some(model.id)
            })
            .map_or(defaults.revision, |model| model.id.to_owned());
        let level = |value: Option<&Value>, fallback: String| {
            value
                .and_then(Value::as_str)
                .filter(|level| EFFORTS.contains(level))
                .map_or(fallback, str::to_owned)
        };
        let effort = level(given.get("effort"), defaults.effort);
        let edit_effort = level(
            given.get("edit_effort").or_else(|| given.get("hq_effort")),
            defaults.edit_effort,
        );
        let picks: Vec<(String, String)> = given
            .get("projects")
            .and_then(Value::as_object)
            .map(|projects| {
                projects
                    .iter()
                    .filter_map(|(project, model)| {
                        let model = current(model.as_str()?);
                        EDIT_MODELS
                            .iter()
                            .any(|one| one.id == model)
                            .then(|| (project.clone(), model.to_owned()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let skip = picks.len().saturating_sub(PROJECT_PICKS);
        Self {
            revision,
            effort,
            edit_effort,
            projects: picks.into_iter().skip(skip).collect(),
        }
    }

    /// `self` with `project`'s pick set to `model` (the newest kept), or taken back to Opus 5.6 when it isn't one.
    pub fn with_project_pick(&self, project: &str, model: &str) -> Self {
        let model = current(model);
        let mut next = self.clone();
        next.projects.retain(|(one, _)| one != project);
        if EDIT_MODELS.iter().any(|one| one.id == model) {
            next.projects.push((project.to_owned(), model.to_owned()));
        }
        let skip = next.projects.len().saturating_sub(PROJECT_PICKS);
        next.projects.drain(..skip);
        next
    }

    /// An edit's own model pick.
    pub fn project_model(&self, project: &str) -> ClaudeModel {
        self.projects
            .iter()
            .find(|(one, _)| one == project)
            .and_then(|(_, model)| EDIT_MODELS.iter().find(|one| one.id == model))
            .copied()
            .unwrap_or(EDIT_MODEL)
    }

    /// As the routes send it: keys sorted (the Bun server's `sortedJson`).
    pub fn json(&self) -> Value {
        let projects: Map<String, Value> = self
            .projects
            .iter()
            .map(|(project, model)| (project.clone(), json!(model)))
            .collect();
        json!({
            "revision": self.revision,
            "effort": self.effort,
            "edit_effort": self.edit_effort,
            "projects": projects,
        })
    }

    /// As it's kept in `models.json`: its fields in order, the projects oldest first, a line's end after.
    pub fn file_text(&self) -> String {
        let projects: Vec<String> = self
            .projects
            .iter()
            .map(|(project, model)| format!("{}:{}", json!(project), json!(model)))
            .collect();
        format!(
            "{{\"revision\":{},\"effort\":{},\"edit_effort\":{},\"projects\":{{{}}}}}\n",
            json!(self.revision),
            json!(self.effort),
            json!(self.edit_effort),
            projects.join(",")
        )
    }
}

/// A model id's name as the chat shows it ("Sonnet 5.6"); Claude Code's own `opus` is Opus's.
pub fn name_of(id: &str) -> &'static str {
    if let Some(name) = crate::opencode::name_of(id) {
        return name;
    }
    if let Some(name) = crate::codex::name_of(id) {
        return name;
    }
    if id == FABLE.id {
        return FABLE.name;
    }
    REVISION_MODELS
        .iter()
        .chain(OLDER.iter().map(|(old, _)| old))
        .find(|model| model.id == id)
        .map(|model| model.name)
        .unwrap_or(if id.contains("sonnet") {
            SONNET.name
        } else {
            OPUS.name
        })
}

// ------------------------------------------------------------------------------------- Claude Code's own models

/// One model as `edit models` and the menu list it.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ModelRow {
    pub alias: String,
    pub resolved: Option<String>,
    pub name: String,
    pub description: String,
    pub efforts: Vec<String>,
}

/// Claude Code's models as rows (its own "default" row left out).
pub fn rows(models: &[Value]) -> Vec<ModelRow> {
    models
        .iter()
        .filter(|model| model.get("value").and_then(Value::as_str) != Some("default"))
        .map(|model| ModelRow {
            alias: model
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            resolved: model
                .get("resolvedModel")
                .and_then(Value::as_str)
                .map(str::to_owned),
            name: claude::display_name(model),
            description: model
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            efforts: claude::efforts_of(model),
        })
        .collect()
}

/// Edit's own Claude models that Claude Code's list doesn't name: it runs a model newer than itself when asked by id,
/// and lists it only once it's updated.
pub fn unlisted_rows(models: &[Value]) -> Vec<ModelRow> {
    [OPUS, SONNET, FABLE]
        .into_iter()
        .filter(|model| find(models, model.id).is_none())
        .map(|model| ModelRow {
            alias: model.id.to_owned(),
            resolved: Some(model.id.to_owned()),
            name: model.name.to_owned(),
            description: "Edit's own pick".to_owned(),
            efforts: EFFORTS.iter().map(|one| (*one).to_owned()).collect(),
        })
        .collect()
}

/// The OpenCode models the edit chat menu offers, as `edit models` lists them beside Claude Code's.
pub fn opencode_rows() -> Vec<ModelRow> {
    [DEEPSEEK, GLM, MUSE]
        .into_iter()
        .map(|model| ModelRow {
            alias: model.id.to_owned(),
            resolved: Some(model.id.to_owned()),
            name: model.name.to_owned(),
            description: "OpenCode".to_owned(),
            efforts: EFFORTS.iter().map(|one| (*one).to_owned()).collect(),
        })
        .collect()
}

/// The Codex model the edit chat menu offers, as `edit models` lists it beside Claude Code's and OpenCode's.
pub fn codex_rows() -> Vec<ModelRow> {
    vec![ModelRow {
        alias: CODEX.id.to_owned(),
        resolved: Some(CODEX.id.to_owned()),
        name: CODEX.name.to_owned(),
        description: "Codex".to_owned(),
        efforts: vec![crate::codex::EFFORT.to_owned()],
    }]
}

/// "[1m]" and the like set aside.
fn base(model: &str) -> &str {
    if model.ends_with(']') {
        if let Some(at) = model.rfind('[') {
            return model.get(..at).unwrap_or(model);
        }
    }
    model
}

/// The row `model` names: its alias or the id it resolves to.
pub fn find<'a>(models: &'a [Value], model: &str) -> Option<&'a Value> {
    let want = base(model);
    models.iter().find(|one| {
        one.get("value").and_then(Value::as_str) == Some(want)
            || one.get("resolvedModel").and_then(Value::as_str) == Some(want)
    })
}

/// "opus (claude-opus-5-6), sonnet (claude-sonnet-5-6), and 9 older ones by id": the names a turn takes.
pub fn names(models: &[Value]) -> String {
    let all = rows(models);
    let aliased: Vec<&ModelRow> = all
        .iter()
        .filter(|row| {
            row.resolved
                .as_ref()
                .is_some_and(|resolved| *resolved != row.alias)
        })
        .collect();
    if aliased.is_empty() {
        return all
            .iter()
            .map(|row| row.alias.as_str())
            .collect::<Vec<_>>()
            .join(", ");
    }
    let older = all.len() - aliased.len();
    let listed: Vec<String> = aliased
        .iter()
        .map(|row| format!("{} ({})", row.alias, row.resolved.as_deref().unwrap_or("")))
        .collect();
    format!(
        "{}{}",
        listed.join(", "),
        if older > 0 {
            format!(
                ", and {older} older one{} by id",
                if older == 1 { "" } else { "s" }
            )
        } else {
            String::new()
        }
    )
}

/// Why a turn can't run on `model` at `effort`, or `None` when it can. `models` empty: the list can't be read, so only
/// the effort's own words are checked. With no model named, the effort is checked against `fallback`.
pub fn check_turn(
    models: &[Value],
    model: Option<&str>,
    effort: Option<&str>,
    fallback: &str,
) -> Option<String> {
    if let Some(effort) = effort {
        if !EFFORTS.contains(&effort) {
            return Some(format!(
                "effort is {}, not \"{effort}\"",
                EFFORTS.join(", ")
            ));
        }
    }
    if crate::opencode::is_model(model.unwrap_or(fallback)) {
        return None;
    }
    if crate::codex::is_model(model.unwrap_or(fallback)) {
        if let Some(effort) = effort {
            if effort != crate::codex::EFFORT {
                return Some(format!(
                    "{} takes effort {}, not \"{effort}\"",
                    crate::codex::NAME,
                    crate::codex::EFFORT
                ));
            }
        }
        return None;
    }
    if models.is_empty() {
        return None;
    }
    let row = find(models, model.unwrap_or(fallback));
    if let (Some(model), None) = (model, row) {
        // Edit's own models run by id before Claude Code lists them, at every level the menu has.
        if [OPUS, SONNET, FABLE]
            .iter()
            .any(|one| one.id == base(model))
        {
            return None;
        }
        return Some(format!(
            "\"{model}\" isn't one of Claude Code's models here: {} (edit models lists them)",
            names(models)
        ));
    }
    let (Some(effort), Some(row)) = (effort, row) else {
        return None;
    };
    let takes = claude::efforts_of(row);
    let name = claude::display_name(row);
    if takes.is_empty() {
        return Some(format!(
            "{name} takes no effort level: leave out the effort"
        ));
    }
    if !takes.iter().any(|one| one == effort) {
        return Some(format!(
            "{name} takes effort {}, not \"{effort}\"",
            takes.join(", ")
        ));
    }
    None
}

// ------------------------------------------------------------------------------------- what each turn ran on

/// A turn's model, effort and spend: the latest of each chat.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct TurnUse {
    pub chat: String,
    pub project: String,
    pub model: String,
    pub effort: Option<String>,
    pub spent_usd: Option<f64>,
    pub started: u64,
    pub ended: Option<u64>,
}

/// The most chats remembered (the oldest go first).
pub const USED_MOST: usize = 300;

/// The record as kept: oldest first.
#[derive(Clone, Debug, Default)]
pub struct Used {
    pub rows: Vec<TurnUse>,
    /// Each chat's turn generation the record is of, so a turn's retries add to its spend.
    pub generations: std::collections::HashMap<String, u64>,
}

impl Used {
    /// The record as read from `turns-used.json`.
    pub fn read(text: &str) -> Self {
        let rows = serde_json::from_str::<Value>(text)
            .ok()
            .and_then(|value| value.as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|row| {
                Some(TurnUse {
                    chat: row.get("chat")?.as_str()?.to_owned(),
                    project: row
                        .get("project")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    model: row.get("model")?.as_str()?.to_owned(),
                    effort: row.get("effort").and_then(Value::as_str).map(str::to_owned),
                    spent_usd: row.get("spent_usd").and_then(Value::as_f64),
                    started: row.get("started").and_then(Value::as_u64).unwrap_or(0),
                    ended: row.get("ended").and_then(Value::as_u64),
                })
            })
            .collect();
        Self {
            rows,
            generations: std::collections::HashMap::new(),
        }
    }

    /// The file's text: each row's fields in order, numbers as JavaScript writes them.
    pub fn text(&self) -> String {
        let number = |value: Option<f64>| value.map_or(Value::Null, super::chat::js_number);
        let lines: Vec<String> = self
            .rows
            .iter()
            .map(|row| {
                format!(
                    "{{\"chat\":{},\"project\":{},\"model\":{},\"effort\":{},\"spent_usd\":{},\"started\":{},\"ended\":{}}}",
                    json!(row.chat),
                    json!(row.project),
                    json!(row.model),
                    json!(row.effort),
                    number(row.spent_usd),
                    row.started,
                    json!(row.ended)
                )
            })
            .collect();
        format!("[{}]", lines.join(","))
    }

    /// A turn starting (or its retry, the same `generation`): what it runs on.
    pub fn note_turn(&mut self, row: TurnUse, generation: u64) {
        let was = self.rows.iter().position(|one| one.chat == row.chat);
        let same = self.generations.get(&row.chat) == Some(&generation) && was.is_some();
        self.generations.insert(row.chat.clone(), generation);
        let before = was.map(|at| self.rows.remove(at));
        let mut row = row;
        if same {
            if let Some(before) = before {
                row.spent_usd = before.spent_usd;
                row.started = before.started;
            }
        }
        self.rows.push(row);
        let skip = self.rows.len().saturating_sub(USED_MOST);
        self.rows.drain(..skip);
    }

    /// A turn's run ended: what it spent, added to its retries'.
    pub fn note_end(&mut self, chat: &str, spent: Option<f64>, now: u64) -> bool {
        let Some(row) = self.rows.iter_mut().find(|one| one.chat == chat) else {
            return false;
        };
        row.ended = Some(now);
        if let Some(spent) = spent {
            row.spent_usd =
                Some(((row.spent_usd.unwrap_or(0.0) + spent) * 10_000.0).round() / 10_000.0);
        }
        true
    }

    /// The latest turn of `chat`.
    pub fn turn_of(&self, chat: &str) -> Option<&TurnUse> {
        self.rows.iter().find(|one| one.chat == chat)
    }

    /// Every chat's latest turn, the newest first.
    pub fn newest_first(&self) -> Vec<TurnUse> {
        let mut rows = self.rows.clone();
        rows.sort_by_key(|a| std::cmp::Reverse(a.started));
        rows
    }
}

/// A turn's use as the routes send it (keys sorted, numbers as JavaScript writes them).
pub fn use_json(row: &TurnUse) -> Value {
    let mut value = serde_json::to_value(row).unwrap_or(Value::Null);
    if let Some(fields) = value.as_object_mut() {
        if let Some(number) = fields.get("spent_usd").and_then(Value::as_f64) {
            fields.insert("spent_usd".to_owned(), super::chat::js_number(number));
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_reads_what_it_knows() {
        let choice = ModelChoice::read(&json!({
            "revision": "claude-sonnet-5-5",
            "effort": "huge",
            "hq_effort": "max",
            "projects": { "a": "claude-fable-5-2", "b": "gpt-9" },
        }));
        assert_eq!(choice.revision, SONNET.id);
        assert_eq!(choice.effort, DEFAULT_EFFORT);
        assert_eq!(choice.edit_effort, EDIT_EFFORT);
        assert_eq!(
            ModelChoice::read(&json!({ "edit_effort": "xhigh" })).edit_effort,
            "xhigh"
        );
        assert_eq!(choice.projects, vec![("a".to_owned(), FABLE.id.to_owned())]);
        assert_eq!(choice.project_model("a"), FABLE);
        assert_eq!(choice.project_model("z"), OPUS);
        let back = choice.with_project_pick("a", "nope");
        assert!(back.projects.is_empty());
        assert_eq!(
            choice.file_text(),
            "{\"revision\":\"claude-sonnet-5-6\",\"effort\":\"medium\",\"edit_effort\":\"high\",\"projects\":{\"a\":\"claude-fable-5-2\"}}\n"
        );
    }

    #[test]
    fn a_pick_of_an_older_version_goes_on_to_the_new_one() {
        let choice = ModelChoice::read(&json!({
            "revision": "claude-sonnet-5-5",
            "projects": { "a": "claude-sonnet-5-5", "b": "claude-opus-5-5" },
        }));
        assert_eq!(choice.revision, SONNET.id);
        assert_eq!(choice.project_model("a"), SONNET);
        assert_eq!(choice.project_model("b"), OPUS);
        let sent = choice.with_project_pick("c", "claude-sonnet-5-5");
        assert_eq!(sent.project_model("c"), SONNET);
    }

    #[test]
    fn edits_own_models_run_before_claude_code_lists_them() {
        let models = listed();
        assert_eq!(
            check_turn(&models, Some(OPUS.id), Some("xhigh"), "opus"),
            None
        );
        assert_eq!(
            check_turn(&models, Some(SONNET.id), Some("low"), "opus"),
            None
        );
        let ids = |models: &[Value]| -> Vec<String> {
            unlisted_rows(models)
                .into_iter()
                .map(|row| row.alias)
                .collect()
        };
        assert_eq!(ids(&models), [OPUS.id, SONNET.id, FABLE.id]);
        assert_eq!(
            ids(&[json!({ "value": "opus", "resolvedModel": OPUS.id })]),
            [SONNET.id, FABLE.id]
        );
    }

    #[test]
    fn names_read_as_the_chat_shows_them() {
        assert_eq!(name_of("claude-fable-5-2"), "Fable 5.2");
        assert_eq!(name_of("claude-sonnet-4"), "Sonnet 5.6");
        assert_eq!(name_of("opus"), "Opus 5.6");
        assert_eq!(name_of("claude-opus-5-5"), "Opus 5.5");
        assert_eq!(name_of(DEEPSEEK.id), "DeepSeek V4.1 Flash");
        assert_eq!(name_of(GLM.id), "GLM-5.3-Flash");
        assert_eq!(name_of(MUSE.id), "Muse Ember 1.1");
        assert_eq!(name_of(CODEX.id), "GPT-6.3 Astra");
    }

    fn listed() -> Vec<Value> {
        vec![
            json!({ "value": "default" }),
            json!({ "value": "opus", "resolvedModel": "claude-opus-5-5", "displayName": "Opus", "supportsEffort": true, "supportedEffortLevels": ["low", "high"] }),
            json!({ "value": "haiku", "displayName": "Haiku" }),
            json!({ "value": "claude-opus-4-1" }),
        ]
    }

    #[test]
    fn a_turn_is_checked_against_the_list() {
        let models = listed();
        assert_eq!(
            check_turn(&models, Some("opus"), Some("high"), "opus"),
            None
        );
        assert_eq!(
            check_turn(&models, Some("claude-opus-5-5[1m]"), None, "opus"),
            None
        );
        assert_eq!(
            check_turn(&models, None, Some("fast"), "opus").as_deref(),
            Some("effort is low, medium, high, xhigh, not \"fast\"")
        );
        assert_eq!(
            check_turn(&models, Some("gpt"), None, "opus").as_deref(),
            Some("\"gpt\" isn't one of Claude Code's models here: opus (claude-opus-5-5), and 2 older ones by id (edit models lists them)")
        );
        assert_eq!(
            check_turn(&models, Some("haiku"), Some("low"), "opus").as_deref(),
            Some("Haiku takes no effort level: leave out the effort")
        );
        assert_eq!(
            check_turn(&models, None, Some("medium"), "opus").as_deref(),
            Some("Opus takes effort low, high, not \"medium\"")
        );
        assert_eq!(check_turn(&[], Some("anything"), Some("low"), "opus"), None);
        assert_eq!(
            check_turn(&models, Some(CODEX.id), Some("low"), "opus"),
            None
        );
        assert_eq!(
            check_turn(&models, Some(CODEX.id), Some("high"), "opus").as_deref(),
            Some("GPT-6.3 Astra takes effort low, not \"high\"")
        );
    }

    #[test]
    fn retries_add_to_a_turns_spend() {
        let mut used = Used::default();
        let row = |model: &str, at: u64| TurnUse {
            chat: "p".into(),
            project: "p".into(),
            model: model.into(),
            effort: None,
            spent_usd: None,
            started: at,
            ended: None,
        };
        used.note_turn(row("opus", 1), 7);
        used.note_end("p", Some(0.5), 2);
        used.note_turn(row("opus", 3), 7);
        used.note_end("p", Some(0.25), 4);
        let turn = used.turn_of("p").unwrap();
        assert_eq!(turn.spent_usd, Some(0.75));
        assert_eq!(turn.started, 1);
        used.note_turn(row("opus", 5), 8);
        assert_eq!(used.turn_of("p").unwrap().spent_usd, None);
        let back = Used::read(&used.text());
        assert_eq!(back.rows, used.rows);
    }
}
