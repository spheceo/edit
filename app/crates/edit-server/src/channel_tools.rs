//! A channel's agent setting its add-ons and reaching into other channels (addon_tools.ts `set_addon`,
//! channel_tools.ts and lanes.ts `otherChannels`).
//!
//! The person never flips a switch: they tell the agent ("make every video here a Short", "mute these words too"),
//! and it sets the add-on with `set_addon`, kept like a lesson (its group's by default, the channel's alone when asked)
//! by whoever may teach the channel. Settings merge: each one given is set, the others stay as they were, and one
//! given as null goes back to its default. A tool an add-on gives is listed from the agent's next turn.
//!
//! Other channels' styles aren't in the agent's instructions (Sphe, Nov 14: "It has to make the decision to go out and
//! find it"): `other_channels` lists them when it asks, shows one channel's edit style, and brings a piece of it (or
//! all of it, as a base) into this channel's own, a copy to change here. What this channel has of its own already
//! stays, and a lesson brought in that contradicts this channel's is said first, as a kept one is.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::agent_library as library;
use crate::mcp::registry::{text, Answer, ToolCall};
use crate::mcp::tools::reports::frame_words;
use crate::{addons, skills, App};

const NO_CHANNEL: &str = "This project isn't a channel's, so it has no add-ons: they're set on a channel. Say so to the person: an edit made for a channel (New edit, Channel) has them.";

fn channel_here(app: &App, project: &str) -> Result<(String, Arc<edit_core::Project>), String> {
    let live = app.store.get(project).ok_or("project vanished")?;
    let channel = live
        .project
        .channel
        .clone()
        .filter(|channel| !channel.is_empty())
        .ok_or(NO_CHANNEL)?;
    Ok((channel, live.project))
}

fn name_of(given: Option<&Value>) -> Result<&'static str, String> {
    let names: Vec<&str> = addons::CATALOGUE.iter().map(|one| one.name).collect();
    let said = given
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if said.is_empty() {
        return Err(format!("name is required: one of {}", names.join(", ")));
    }
    addons::built_in(said).map(|one| one.name).ok_or_else(|| {
        format!(
            "Edit has no add-on called {said}. The ones there are: {}.",
            names.join(", ")
        )
    })
}

/// The item an add-on is kept as (addons.ts `skillOf`), and its note.
pub fn skill_of(name: &str) -> String {
    format!("{}{name}", addons::ADDON_PREFIX)
}

fn note_of(name: &str) -> String {
    format!(
        "Add-on (Edit's code): {}",
        addons::built_in(name).map_or("", |one| one.description)
    )
}

/// What the answer says about when it starts.
fn starts_line(name: &str, on: bool) -> String {
    if !on {
        return "It stops from the next time it would have run.".to_owned();
    }
    let Some(own) = addons::built_in(name) else {
        return String::new();
    };
    let tools = if own.tools.is_empty() {
        String::new()
    } else {
        format!(
            " {} {} in your tools from your next turn (each turn lists them again), not this one.",
            own.tools.join(" and "),
            if own.tools.len() > 1 { "are" } else { "is" }
        )
    };
    match own.trigger {
        "made" if own.lane == "script" => {
            "It shapes every script made in this channel from now on; scripts already made stay what they are.".to_owned()
        }
        "made" => format!("It shapes every project made in this channel from now on; projects already made keep their frame.{tools}"),
        "import" => format!("It runs from the next import of footage here.{tools}"),
        "change" => format!("It runs from your next change: what it finds is in that change's answer.{tools}"),
        "turn-end" => format!("It runs from the end of this turn.{tools}"),
        _ if own.tools.is_empty() => "It holds inside your tools from your next call.".to_owned(),
        _ => tools.trim().to_owned(),
    }
}

/// The channels and what's taught read again when they're old.
async fn fresh(app: &Arc<App>) {
    tokio::join!(skills::refresh(app), crate::channels::refresh(app));
}

/// `set_addon`: one add-on switched on or off for the channel, its settings merged over what's set.
pub async fn set_addon(call: ToolCall) -> Answer {
    let app = &call.app;
    let (channel, project) = channel_here(app, &call.project)?;
    if !library::enabled(app) {
        return Err("The library needs this computer signed in to Edit: nothing is kept or shared signed out".into());
    }
    if !skills::teacher(app) {
        return Err("Setting a channel's add-ons is a teacher's to do (agent.teach; admins have it): this computer's account isn't one. Say so to the person: an admin can make them a teacher at accounts.spheceo.com.".into());
    }
    if !skills::known(app) {
        skills::refresh(app).await;
    }
    if !skills::known(app) {
        return Err("What's set on this channel couldn't be read from Edit's cloud yet, so nothing is set now. Say so to the person, and set it in a moment, once it reads.".into());
    }
    let name = name_of(call.args.get("name"))?;
    let on = call
        .flag("on")
        .ok_or("on is true (switch it on here) or false (off here)")?;
    let reason = call
        .string("reason")
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .ok_or("reason is required: what the person said")?
        .to_owned();
    let given_settings = call.args.get("settings").filter(|value| !value.is_null());
    if let Some(given) = given_settings.filter(|given| !given.is_object()) {
        addons::checked(name, Some(given))?;
    }
    fresh(app).await;
    let own = addons::built_in(name).ok_or("unknown add-on")?;
    let (place, words) = app
        .channels
        .kept_in(&channel, own.lane, call.args.get("for"))?;
    let skill = skill_of(name);
    let key = library::own_key("skill", &place, &skill);
    let before = addons::item_of(&channel, name);
    let there = skills::addon_items(app)
        .into_iter()
        .find(|one| one.item_key() == key);
    let at_place = there
        .as_ref()
        .and_then(|one| addons::parse(name, &one.text).ok());
    let base: Map<String, Value> = match (&at_place, &before) {
        (Some((_, settings)), _) => settings.clone(),
        (None, Some(item)) if item.from == "group" => item.settings.clone(),
        _ => Map::new(),
    };
    let given: Map<String, Value> = given_settings
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let cleared: Vec<String> = given
        .iter()
        .filter(|(_, value)| value.is_null())
        .map(|(key, _)| key.clone())
        .collect();
    let set: Map<String, Value> = given
        .into_iter()
        .filter(|(_, value)| !value.is_null())
        .collect();
    if let Some(stray) = cleared.iter().find(|one| {
        !own.settings
            .iter()
            .any(|setting| setting.key == one.as_str())
    }) {
        let mut asked = Map::new();
        asked.insert(stray.clone(), Value::Null);
        return Err(addons::checked(name, Some(&Value::Object(asked)))
            .err()
            .unwrap_or_else(|| format!("{stray} isn't one of its settings"))
            .into());
    }
    let own_given = addons::checked(name, Some(&Value::Object(set)))?;
    let mut merged = base;
    merged.extend(own_given);
    for one in &cleared {
        merged.remove(one);
    }
    let settings = addons::checked(name, Some(&Value::Object(merged)))?;
    let where_said = if words.is_empty() {
        String::new()
    } else {
        format!(" {words}")
    };
    if let Some((was_on, was)) = &at_place {
        if *was_on == on && *was == settings {
            return Ok(text(format!(
                "{} That's already how it's set{where_said}: nothing changed.",
                addons::summary(name, on, &settings)
            )));
        }
    }
    let keeping = skills::Keeping {
        key: Some(key.clone()),
        latest: there.as_ref().and_then(|one| one.latest),
        source: None,
    };
    let saved = skills::save_skill(
        app,
        &skill,
        &addons::write(name, on, &settings),
        &reason,
        Some(&note_of(name)),
        keeping,
    )
    .await;
    let n = match saved {
        Ok(n) => n,
        Err(failure) => {
            let said = failure.message();
            if !(said.contains("newer") || said.contains("latest") || said.contains("changed")) {
                return Err(said.into());
            }
            skills::forget(app);
            skills::refresh(app).await;
            let now = addons::item_of(&channel, name);
            return Err(format!(
                "Someone else set {name} on this channel since this conversation read it, so nothing changed: {} Tell the person, and set it again only if they still want theirs.",
                now.map_or_else(|| "it's at Edit's default now".to_owned(), |now| addons::summary(name, now.on, &now.settings))
            )
            .into());
        }
    };
    skills::forget(app);
    skills::refresh(app).await;
    let now = addons::item_of(&channel, name);
    let shadowed = now
        .as_ref()
        .is_some_and(|now| now.key != key && now.from == "channel");
    let holds_here = own.lane == "script" || addons::has(&project, name);
    let mut said = format!(
        "{} Kept as {skill} (version {n}){where_said}. {}",
        addons::summary(name, on, &settings),
        starts_line(name, on)
    );
    if on && !holds_here && !shadowed && now.as_ref().is_some_and(|now| now.on) {
        said.push_str(&format!(
            " It doesn't run on this project, though: it's for {}, and this one is {}.",
            frame_words(name),
            if addons::form_of(&project) == "long" {
                "a long one"
            } else {
                "a Short"
            }
        ));
    }
    if let Some(now) = now.filter(|_| shadowed) {
        said.push_str(&format!(
            " This channel's own setting still wins here ({}): set it with for: \"channel\" to change it for this channel.",
            if now.on { "on" } else { "off" }
        ));
    }
    Ok(text(said))
}

// ── other_channels ──

pub async fn other_channels(call: ToolCall) -> Answer {
    let app = &call.app;
    if !library::enabled(app) {
        return Err("Channels need this computer signed in to Edit.".into());
    }
    let mine = app
        .store
        .get(&call.project)
        .and_then(|live| live.project.channel.clone())
        .filter(|channel| !channel.is_empty())
        .ok_or("This project isn't a channel's: other_channels is for a channel's project.")?;
    let answer = crate::lanes::other_channels(app, &mine, "edit", &call.args)
        .await?
        .said;
    let effect_brought = answer.starts_with("Brought ") && answer.contains(" effect ");
    Ok(text(if effect_brought {
        format!("{answer} An effect comes into this project with use_from_library.")
    } else {
        answer
    }))
}

/// `channel_uses` (channel_uses.rs), answered as the MCP tools are.
pub async fn channel_uses(call: ToolCall) -> Answer {
    let answer = crate::channel_uses::channel_uses(crate::effect_tools::Call {
        app: call.app,
        project: call.project,
        args: call.args,
    })
    .await?;
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_addon_says_when_it_starts() {
        assert_eq!(
            starts_line("anything", false),
            "It stops from the next time it would have run."
        );
        assert!(skill_of("shorts").starts_with(addons::ADDON_PREFIX));
    }
}
