//! A full edit planned once and built by several agents side by side (Sphe, Dec 24: "instead of an agent calling a
//! bunch of tool calls, maybe it could plan out the entire edit").
//!
//! One agent building an edit alone made 167 to 845 calls one after another in a conversation that filled up and was
//! compacted, 98 to 228 minutes from script to first export (eight edits, December). Now it reads everything once,
//! makes the cut final, and writes the whole edit's plan by section. Each section goes to an agent of its own (Claude
//! Code's own sub-agents, `Agent` with `subagent_type: section`), which knows all the channel's lessons and builds,
//! looks at and fixes that part. All of them work at once. Then the first agent looks through the finished cut, as it
//! always did.
//!
//! What keeps them out of each other's way:
//! - Nothing moves time once they start: the tools that do aren't theirs (`KEPT_BACK`).
//! - Each stage names its section and is refused if it changes anything outside it (mcp/tools/plan.rs `Section`).
//! - They run in the foreground (`CLAUDE_CODE_DISABLE_BACKGROUND_TASKS`), so the turn is over when they are, and Stop
//!   ends them with it.
//!
//! OpenCode's and Codex's agents have no sub-agents here, and build alone as before.
//!
//! Off (`OFFERED`) until edits built this way have been compared with ones built alone (TODO.md).

use serde_json::{json, Value};

use crate::claude::Options;

/// Whether a turn's agent can hand sections out. While it's off, one agent builds the whole edit.
pub const OFFERED: bool = false;

/// Told to the agent that plans the edit, after its other instructions.
const DIRECTOR: &str = include_str!("sections_director.txt");
/// Told to a section's agent, after the same instructions the first has.
const BUILDER: &str = include_str!("sections_builder.txt");

/// What a section's agent can't use: what moves time or tracks under the others, reaches past this edit, or is done
/// once for the whole of it.
const KEPT_BACK: [&str; 37] = [
    "add_cut_in",
    "add_subtitles",
    "archive_in_library",
    "clean_footage",
    "close_gaps",
    "draft_teaching",
    "export",
    "extend_clip",
    "feedback_answer",
    "feedback_done",
    "feedback_reopen",
    "feedback_unfixed",
    "finish_edit",
    "import_music",
    "insert_compilation_case",
    "level_footage",
    "new_chat",
    "place_voiceovers",
    "pull_feedback",
    "pull_script",
    "realign_script",
    "recover_project",
    "redo_speakers",
    "remember",
    "remove_media",
    "remove_time",
    "repack_subtitles",
    "reset_edit",
    "revoice_cut_in",
    "save_to_library",
    "set_segments",
    "share_for_review",
    "speed_voiceover",
    "teach_drafted",
    "tidy_tracks",
    "tighten_voiceover",
    "undo_changes",
];

/// Lets this turn's agent hand sections out; `instructions` is what every turn of the project's agent is told.
pub fn offer(options: &mut Options, instructions: &str) {
    options.system_prompt = Some(format!("{instructions}\n\n{DIRECTOR}"));
    if let Some(tools) = options.tools.as_mut() {
        tools.push("Agent".to_owned());
    }
    options.allowed_tools.push("Agent".to_owned());
    let mut without: Vec<String> = KEPT_BACK
        .iter()
        .map(|tool| format!("mcp__edit__{tool}"))
        .collect();
    without.push("Agent".to_owned());
    options.agents = Some(agents(instructions, &without));
    options.set_env("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1");
    options.set_env("CLAUDE_AGENT_SDK_DISABLE_BUILTIN_AGENTS", "1");
}

fn agents(instructions: &str, without: &[String]) -> Value {
    json!({
        "section": {
            "description": "Builds one section of a full edit, beside the agents building the others.",
            "prompt": format!("{instructions}\n\n{BUILDER}"),
            "disallowedTools": without,
        }
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_sections_agent_knows_the_lessons_and_cant_move_time() {
        let mut options = Options {
            tools: Some(vec!["Read".to_owned()]),
            ..Options::default()
        };
        offer(&mut options, "THE LESSONS");
        assert_eq!(options.tools.unwrap(), ["Read", "Agent"]);
        assert!(options.system_prompt.unwrap().starts_with("THE LESSONS"));
        let agents = options.agents.unwrap();
        let section = agents.get("section").unwrap();
        let prompt = section.get("prompt").and_then(Value::as_str).unwrap();
        assert!(prompt.starts_with("THE LESSONS") && prompt.contains("section"));
        let without = section.get("disallowedTools").unwrap().as_array().unwrap();
        assert!(without.contains(&json!("mcp__edit__remove_time")));
        assert!(without.contains(&json!("Agent")));
    }

    #[test]
    fn every_tool_kept_back_is_one_there_is() {
        let tools: Vec<Value> = serde_json::from_str(include_str!("../mcp/tools.json")).unwrap();
        for name in KEPT_BACK {
            assert!(
                tools
                    .iter()
                    .any(|tool| tool.get("name") == Some(&json!(name))),
                "{name}"
            );
        }
    }
}
