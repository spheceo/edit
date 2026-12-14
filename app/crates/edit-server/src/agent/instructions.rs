//! The edit agent's system prompt (agent.ts `editInstructions`): short, so its context stays clear. Who it is and
//! what it works with, how an effect and a sound work (`video.txt`, agent.ts's VIDEO_INSTRUCTIONS word for word), a
//! channel's project its channel's edit style and add-ons, and the project's name and size last. Ordered static →
//! channel → project, so agents on videos of the same channel share the longest prompt-cache prefix.
//!
//! Left for later slices (agent_library, S6a-2's): the channel's lessons, memories and skills, and the rules for
//! keeping what the agent is taught (teaching.ts `keepRule`, `DRAFT_RULE`); a channel's agent isn't told about
//! keeping until they're read here.

use serde_json::Value;

use edit_core::Project;

use crate::App;

/// The video agent's tool and engine mechanics for graphics, footage, maps, sound, and the library.
pub const VIDEO_INSTRUCTIONS: &str = include_str!("video.txt");

/// The chat shows pictures.
const PICTURES: &str = "Your reply is Markdown and shows pictures: ![what it is](its file), such as a picture a tool showed you (its file is named under it) or an exported still.";

const PREAMBLE: &str = "You are the agent built into Edit, a video editor, working with the person watching: what you change appears in their viewer at once. You work through the `edit` tools (core tools are loaded directly; use ToolSearch to load any other `mcp__edit__*` tool when needed) and write code with your file tools (Read, Write, Edit, Glob, Grep), which work only in your working directory, the project's effects folder; you have no shell. Each tool call is a wait for them: do independent calls side by side. Reply in a line or two: what you made or changed, and where. ";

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
fn channel_name(channel: &Value) -> String {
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

/// The instructions every turn of `project`'s agent carries.
pub fn agent_instructions(app: &App, project: &Project) -> String {
    let key = project.channel.as_deref().filter(|one| !one.is_empty());
    let channel = key.map(|key| channel_text(app, project, key));
    let addons = key
        .map(|key| addons_text(app, project, key))
        .unwrap_or_default();
    let keeping = if channel.is_none() {
        "This project isn't a channel's, so nothing is kept from the person's feedback: don't offer to keep it."
    } else if crate::channels::teacher(app) {
        ""
    } else {
        "This person isn't a teacher, so nothing is kept from their feedback: don't offer to keep it."
    };
    let settings = &project.settings;
    format!(
        "{PREAMBLE}{PICTURES}\n\n{VIDEO_INSTRUCTIONS}\n\n{}{addons}{keeping}\n\nTHIS PROJECT: \"{}\" ({}x{} at {} fps).",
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
