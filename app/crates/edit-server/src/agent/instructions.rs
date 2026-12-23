//! The edit agent's system prompt (agent.ts `editInstructions`): short, so its context stays clear. Who it is and
//! what it works with, how an effect and a sound work (`video.txt`, agent.ts's VIDEO_INSTRUCTIONS word for word), a
//! channel's project its channel's edit style and add-ons, and the project's name and size last. Ordered static →
//! channel → project, so agents on videos of the same channel share the longest prompt-cache prefix.
//!
//! A channel's agent is told what it remembers (the global skill and the channel's short lessons, in full), its
//! skills (the longer parts, by name and when to read each), and, for a teacher, when to keep what it's taught
//! (teaching.rs `keep_rule`, `DRAFT_RULE`); while the teaching can't be read, or nothing is taught yet, it's told so.

use serde_json::Value;

use edit_core::Project;

use crate::web_tools::LINKS;
use crate::App;

/// The video agent's tool and engine mechanics for graphics, footage, maps, sound, and the library.
pub const VIDEO_INSTRUCTIONS: &str = include_str!("video.txt");

/// The chat shows pictures.
const PICTURES: &str = "Your reply is Markdown and shows pictures: ![what it is](its file), such as a picture a tool showed you (its file is named under it) or an exported still.";

const PREAMBLE: &str = "You are the agent built into Edit, a video editor, working with the person watching: what you change appears in their viewer at once. You work through the `edit` tools (core tools are loaded directly; use ToolSearch to load any other `mcp__edit__*` tool when needed) and write code with your file tools (Read, Write, Edit, Glob, Grep), which work only in your working directory, the project's effects folder; you have no shell. Each tool call is a wait for them: do independent calls side by side. Reply in a line or two: what you made or changed, and where. ";

/// OpenCode's preamble: its tools are listed directly and named `edit_<name>`, with lowercase file tools and no
/// ToolSearch tool.
const OPENCODE_PREAMBLE: &str = "You are the agent built into Edit, a video editor, working with the person watching: what you change appears in their viewer at once. You work through the Edit tools, which are listed directly and named `edit_<name>` (for example `edit_get_edit_context` is get_edit_context and `edit_build_edit_stage` is build_edit_stage), and write code with your file tools (read, write, edit, glob, grep), which work only in your working directory, the project's effects folder; you have no shell. Each tool call is a wait for them: do independent calls side by side. Reply in a line or two: what you made or changed, and where. ";

/// Codex's preamble: its Edit tools are called inside `exec` as `tools.mcp__edit__<name>`, and it has a shell held to
/// the project's files (codex/confine.rs).
const CODEX_PREAMBLE: &str = "You are the agent built into Edit, a video editor, working with the person watching: what you change appears in their viewer at once. You work through the Edit tools, available in your `exec` tool as `tools.mcp__edit__<name>` (for example `tools.mcp__edit__get_edit_context` is get_edit_context and `tools.mcp__edit__build_edit_stage` is build_edit_stage; `ALL_TOOLS` lists them), and you can run shell commands in your working directory, the project's effects folder; they can read the project's own media too, nothing else on this computer, and have no network. Each tool call is a wait for them: do independent calls side by side. Reply in a line or two: what you made or changed, and where. ";

/// "30", or the NTSC rate ("29.97").
pub fn rate_text(settings: &edit_core::Settings) -> String {
    if !settings.ntsc {
        return settings.fps.to_string();
    }
    let rate = (f64::from(settings.fps) * 1000.0 * 1000.0 / 1001.0).round() / 1000.0;
    super::chat::js_number(rate).to_string()
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

/// "A & B", "A, B & C".
fn joined(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} & {last}", rest.join(", ")),
    }
}

/// How a channel is named to its agent.
pub(crate) fn channel_name(channel: &Value) -> String {
    let title = text(channel, "title");
    if channel.get("masked").and_then(Value::as_bool) == Some(true) {
        return format!("{title}, on YouTube");
    }
    if channel.get("youtubeId").is_none_or(Value::is_null) {
        return format!("{title} (a new channel, not on YouTube yet)");
    }
    let handle = text(channel, "handle");
    if handle.is_empty() {
        format!("{title}, on YouTube")
    } else {
        format!("{title} (@{handle}), on YouTube")
    }
}

/// The group a channel is in, as last read.
fn group_of(app: &App, key: &str, channel: Option<&Value>) -> Option<Value> {
    let groups = app.channels.known_groups();
    let named = channel
        .map(|one| text(one, "group"))
        .filter(|one| !one.is_empty());
    groups.into_iter().find(|group| {
        let mine = named == Some(text(group, "key"));
        let listed = group
            .get("channels")
            .and_then(Value::as_array)
            .is_some_and(|list| list.iter().any(|one| one.as_str() == Some(key)));
        mine || listed
    })
}

/// A channel's project: its agent is taught that channel's edit style alone.
fn channel_text(app: &App, project: &Project, key: &str) -> String {
    let found = app.channels.channel_of(Some(key));
    let name = found
        .as_ref()
        .map_or_else(|| format!("{key}, on YouTube"), channel_name);
    let style = found
        .as_ref()
        .and_then(|one| one.get("lanes"))
        .map(|lanes| text(lanes, "edit").trim().to_owned())
        .unwrap_or_default();
    let group = group_of(app, key, found.as_ref());
    let shared = group
        .as_ref()
        .and_then(|one| one.get("lanes"))
        .map(|lanes| text(lanes, "edit").trim().to_owned())
        .unwrap_or_default();
    let narration = found
        .as_ref()
        .and_then(|one| one.get("narration"))
        .filter(|one| !one.is_null());
    let reads = match narration {
        None => String::new(),
        Some(narration) if text(narration, "kind") == "recorded" => {
            " Its scripts are narrated by the editor's own recording.".to_owned()
        }
        Some(narration) => format!(
            " Its scripts are narrated by the voice {} (voice id {}).",
            text(narration, "name"),
            text(narration, "id")
        ),
    };
    let usual = found
        .as_ref()
        .and_then(|one| one.get("compilation"))
        .and_then(Value::as_bool);
    let compilation = project.compilation.or(usual).unwrap_or(false);
    let shape = if project.compilation.is_some() && project.compilation != usual {
        format!(
            " This video is {}, unlike the channel's usual videos.",
            if compilation {
                "a compilation (several cases)"
            } else {
                "one case"
            }
        )
    } else {
        format!(
            " Its videos are {}.",
            if compilation {
                "compilations: several cases each"
            } else {
                "one case each"
            }
        )
    };
    let said = |text: &str| text.strip_suffix('.').unwrap_or(text).to_owned();
    let style_line = match &group {
        None if style.is_empty() => String::new(),
        None => format!(" Its edit style, in the team's words: {}.", said(&style)),
        Some(group) => {
            let others: Vec<String> = group
                .get("channels")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|one| *one != key)
                .filter_map(|one| app.channels.channel_of(Some(one)))
                .filter(|one| one.get("archived").and_then(Value::as_bool) != Some(true))
                .map(|one| {
                    let compilations =
                        if one.get("compilation").and_then(Value::as_bool) == Some(true) {
                            " (compilations)"
                        } else {
                            ""
                        };
                    format!("{}{compilations}", text(&one, "title"))
                })
                .collect();
            let mine = usual == Some(true);
            let mut out = format!(
                " It's in a group{}: they share one edit style, the group's, taught once for all of them{}. What's taught for this channel alone is its exceptions, and wins over the group's where they differ.",
                if others.is_empty() { String::new() } else { format!(" with {}", joined(&others)) },
                if mine { "; this channel's videos are compilations" } else { "" }
            );
            if !shared.is_empty() {
                out.push_str(&format!(
                    " The group's edit style, in the team's words: {}.",
                    said(&shared)
                ));
            }
            if !style.is_empty() {
                out.push_str(&format!(" For this channel alone: {}.", said(&style)));
            }
            out
        }
    };
    let keeps = if group.is_none() {
        "What you remember and save is this channel's edit style, its own; you're never given another channel's, nor the ideas, thumbnails or script styles. "
    } else {
        "What you remember and save is this channel's edit style: its group's, or its own exceptions; you're never given another channel's outside the group, nor the ideas, thumbnails or script styles. "
    };
    format!(
        "THIS PROJECT'S CHANNEL: {name}.{style_line}{reads}{shape} {keeps}The house's music and sound effects (list_library, add_sound_effect) are there when this channel's style or the person asks for them, never by default. When the person points you at something another channel has (a graphic, how it cuts), or asks you to start from another channel's style, find it with other_channels and bring it in as this channel's own copy, to change and rebrand here.\n\n"
    )
}

/// When an add-on runs, as the agent reads it.
fn when_of(own: &crate::addons::BuiltIn) -> String {
    let when = match own.trigger {
        "made" if own.lane == "script" => "when a script is made in this channel",
        "made" => "when a project is made in this channel",
        "import" => "when footage is imported",
        "change" => "after each change you make, in that change's answer",
        "turn-end" => "when your turn ends",
        _ => "inside your tools",
    };
    if own.tools.is_empty() {
        when.to_owned()
    } else {
        format!("{when}; gives you {}", own.tools.join(", "))
    }
}

fn settings_text(settings: &serde_json::Map<String, Value>) -> String {
    settings
        .iter()
        .map(|(key, value)| {
            let said = match value {
                Value::Array(list) => {
                    let joined = list
                        .iter()
                        .map(|one| one.as_str().map_or_else(|| one.to_string(), str::to_owned))
                        .collect::<Vec<_>>()
                        .join(", ");
                    if joined.is_empty() {
                        "none".to_owned()
                    } else {
                        joined
                    }
                }
                Value::String(said) => said.clone(),
                other => other.to_string(),
            };
            format!("{key} {said}")
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// A channel's add-ons as its agent is told them: only once the channel has an item.
fn addons_text(app: &App, project: &Project, key: &str) -> String {
    let items = crate::addons::items_at(key, "edit");
    if items.is_empty() {
        return String::new();
    }
    let grouped = group_of(app, key, app.channels.channel_of(Some(key)).as_ref()).is_some();
    let mut lines = Vec::new();
    let mut off = Vec::new();
    // In the catalogue's order, whichever place each is set at.
    for own in crate::addons::CATALOGUE {
        let Some(item) = items.get(own.name) else {
            continue;
        };
        if !item.on {
            off.push(own.title);
            continue;
        }
        if !crate::addons::has(project, own.name) {
            continue;
        }
        let place = if item.from == "group" {
            "the group's"
        } else if grouped {
            "this channel only"
        } else {
            ""
        };
        let said: Vec<String> = [place.to_owned(), settings_text(&item.settings)]
            .into_iter()
            .filter(|one| !one.is_empty())
            .collect();
        let said = if said.is_empty() {
            String::new()
        } else {
            format!(" ({})", said.join("; "))
        };
        lines.push(format!(
            "- {}{said}: {} Runs {}.",
            own.title,
            own.description,
            when_of(own)
        ));
    }
    format!(
        "THIS CHANNEL'S ADD-ONS (Edit's own code, set for this channel; each runs by itself):{}{}\nThere are more (addons lists them): when the team asks for something that should hold for every video here, see whether one does it and set it with set_addon.\n\n",
        if lines.is_empty() {
            " none on for this project.".to_owned()
        } else {
            format!("\n{}", lines.join("\n"))
        },
        if off.is_empty() {
            String::new()
        } else {
            format!("\nSwitched off here: {}.", off.join(", "))
        }
    )
}

/// A lesson Edit can check by itself is set on its add-on too (agent.ts `CHECKED_RULE`).
const CHECKED_RULE: &str = "A lesson Edit can check by itself is also set with set_addon in the same turn, so every edit is held to it from the first pass: the channel's transitions (transitions kinds), how close it frames teasers and the room (interrogation-structure punch_in, room_share), the fewest Windows screens a video has (windows-screens least). Say so in the same line.";

/// Said while the channel's teaching couldn't be read (agent.ts `UNREAD`).
const UNREAD: &str = "THIS CHANNEL'S TEACHING COULDN'T BE READ from Edit's cloud just now (it's slow or out of reach), so its lessons, effects and sounds aren't here this turn. Do what's asked plainly, and tell the person once, in a line, that the channel's style didn't load and to ask again in a moment for it; keep nothing to the library this turn.";

/// Said while the channel's edit style is still empty (agent.ts `UNTAUGHT`).
const UNTAUGHT: &str = "THIS CHANNEL ISN'T TAUGHT YET: no lessons, effects or sounds of its own, so there's no house style here to follow and you don't start on the edit by yourself. Do what the person asks (build, look at and place effects, bring footage in, cut), and say plainly, once, that nothing is taught yet and what you chose on your own. Never keep a lesson or an effect only to get started: draft what you build and what they like with draft_teaching (it's how this channel gets its first teaching), keep what they say to keep, or bring another channel's style in with other_channels when they point you at one.";

/// What the agent remembers and its skills, from the library as last read: (memory, skills).
fn library_text(app: &App, places: &[String]) -> (String, String) {
    let known = crate::skills::memories(app, places);
    let own = |one: &crate::skills::Skill| {
        let first = places.first().filter(|_| places.len() > 1);
        let mine = one
            .key
            .as_deref()
            .and_then(crate::agent_library::own_place_of);
        if first.is_some() && mine == first.map(String::as_str) {
            " (this channel only)"
        } else {
            ""
        }
    };
    let remembered: Vec<String> = known
        .iter()
        .filter(|one| one.note.is_none())
        .map(|one| {
            if one.name == crate::agent_library::GLOBAL {
                one.text.clone()
            } else {
                format!("[{}{}] {}", one.name, own(one), one.text)
            }
        })
        .collect();
    let parts: Vec<String> = known
        .iter()
        .filter_map(|one| {
            one.note
                .as_ref()
                .map(|note| format!("- {}{}: {note}", one.name, own(one)))
        })
        .collect();
    let memory = if remembered.is_empty() {
        String::new()
    } else {
        format!(
            "\n\nWHAT YOU REMEMBER (the library; keep it short, as it says):\n{}",
            remembered.join("\n")
        )
    };
    let skills = if parts.is_empty() {
        String::new()
    } else {
        format!(
            "\n\nYOUR SKILLS (the library): how the team does each part of this channel's edit. read_skill one before you work on that part (or answer about it), once per conversation; what you're taught goes into them.\n{}",
            parts.join("\n")
        )
    };
    (memory, skills)
}

/// The instructions every turn of `project`'s agent carries.
pub fn agent_instructions(app: &App, project: &Project) -> String {
    agent_instructions_for(app, project, "claude")
}

/// The instructions every turn of `project`'s agent carries on `provider` ("claude", "opencode" or "codex").
pub fn agent_instructions_for(app: &App, project: &Project, provider: &str) -> String {
    let key = project.channel.as_deref().filter(|one| !one.is_empty());
    let channel = key.map(|key| channel_text(app, project, key));
    let addons = key
        .map(|key| addons_text(app, project, key))
        .unwrap_or_default();
    let keeping = match key {
        None => "This project isn't a channel's, so nothing is kept from the person's feedback: don't offer to keep it.".to_owned(),
        Some(key) if crate::channels::teacher(app) => {
            let grouped = group_of(app, key, app.channels.channel_of(Some(key)).as_ref()).is_some();
            format!(
                "{} {CHECKED_RULE} {}",
                crate::teaching::keep_rule("video", "keep it with remember", true, grouped),
                crate::teaching::DRAFT_RULE
            )
        }
        Some(_) => "This person isn't a teacher, so nothing is kept from their feedback: don't offer to keep it.".to_owned(),
    };
    let places = crate::skills::places_of_project(project);
    let (memory, skills) = library_text(app, &places);
    let state = match key {
        None => "",
        Some(_) if !crate::skills::known(app) => UNREAD,
        Some(_) if !crate::skills::taught_anything(app, &places) => UNTAUGHT,
        Some(_) => "",
    };
    let state = if state.is_empty() {
        String::new()
    } else {
        format!("\n\n{state}")
    };
    let settings = &project.settings;
    let opencode = provider == "opencode";
    let codex = provider == "codex";
    let preamble = if opencode {
        OPENCODE_PREAMBLE
    } else if codex {
        CODEX_PREAMBLE
    } else {
        PREAMBLE
    };
    let video = if opencode {
        VIDEO_INSTRUCTIONS.replace(
            "Use ToolSearch for build_edit_stage.",
            "Use edit_build_edit_stage (all Edit tools are listed directly; there is no ToolSearch).",
        )
    } else if codex {
        VIDEO_INSTRUCTIONS.replace(
            "Use ToolSearch for build_edit_stage.",
            "Call build_edit_stage as tools.mcp__edit__build_edit_stage in exec (all Edit tools are available there; there is no ToolSearch).",
        )
    } else {
        VIDEO_INSTRUCTIONS.to_owned()
    };
    format!(
        "{preamble}{PICTURES}\n\n{video}\n\n{LINKS}\n\n{}{addons}{keeping}{memory}{skills}{state}\n\nTHIS PROJECT: \"{}\" ({}x{} at {} fps).",
        channel.unwrap_or_default(),
        project.name,
        settings.width,
        settings.height,
        rate_text(settings)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_video_instructions_are_agent_ts_word_for_word() {
        assert!(VIDEO_INSTRUCTIONS.starts_with("VIDEO EDITING: follow your channel's skills"));
        assert!(VIDEO_INSTRUCTIONS.contains("`<name>/scene.html`"));
        assert!(VIDEO_INSTRUCTIONS.ends_with(
            "\"The rule should only be if I'm telling you to blur the specific person\")."
        ));
    }

    #[test]
    fn rates_read_as_people_say_them() {
        let mut settings = edit_core::Settings::default();
        assert_eq!(rate_text(&settings), "30");
        settings.ntsc = true;
        assert_eq!(rate_text(&settings), "29.97");
        settings.fps = 24;
        assert_eq!(rate_text(&settings), "23.976");
        assert_eq!(joined(&["A".into(), "B".into(), "C".into()]), "A, B & C");
    }
}
