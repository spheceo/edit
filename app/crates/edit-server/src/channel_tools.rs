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

use crate::agent_library::{self as library, Item};
use crate::mcp::registry::{text, Answer, ToolCall};
use crate::mcp::tools::reports::frame_words;
use crate::{addons, skills, teaching, App};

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

const STYLE_KINDS: [&str; 3] = ["skill", "template", "sound"];

fn kind_word(kind: &str) -> &'static str {
    match kind {
        "skill" => "lesson",
        "template" => "effect",
        _ => "sound",
    }
}

fn is_addon_item(item: &Item) -> bool {
    item.kind == "skill" && skills::is_addon(&item.name)
}

fn item_words(item: &Item) -> String {
    if is_addon_item(item) {
        format!(
            "add-on {}",
            item.name
                .strip_prefix(addons::ADDON_PREFIX)
                .unwrap_or(&item.name)
        )
    } else {
        format!("{} {}", kind_word(&item.kind), item.name)
    }
}

/// A channel's edit lane: its own lessons and its group's, and the effects and sounds kept, its own winning by name.
async fn style_of(app: &App, channel: &str) -> Result<Vec<Item>, String> {
    let places = skills::places_of(channel, "edit");
    let mut out = Vec::new();
    for kind in STYLE_KINDS {
        let all: Vec<Item> = library::list(app, kind, false)
            .await?
            .into_iter()
            .filter(|item| {
                library::own_place_of(&item.key)
                    .is_some_and(|own| places.iter().any(|place| place == own))
            })
            .collect();
        out.extend(skills::for_place(&all, &places));
    }
    Ok(out)
}

fn field<'a>(channel: &'a Value, name: &str) -> &'a str {
    channel
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// The channel the words name: its key, its @handle or its title.
fn named<'a>(all: &'a [Value], given: &str) -> Result<&'a Value, String> {
    let words = given.trim().trim_start_matches('@').to_lowercase();
    all.iter()
        .find(|one| {
            field(one, "key") == words
                || field(one, "handle").to_lowercase() == words
                || field(one, "title").to_lowercase() == words
        })
        .or_else(|| {
            all.iter()
                .find(|one| field(one, "title").to_lowercase().contains(&words))
        })
        .ok_or_else(|| {
            let titles: Vec<&str> = all.iter().map(|one| field(one, "title")).collect();
            format!(
                "no channel \"{given}\": the channels are {}",
                if titles.is_empty() {
                    "none yet".to_owned()
                } else {
                    titles.join(", ")
                }
            )
        })
}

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
    let answer = other_channels_said(app, &mine, &call.args).await?;
    let effect_brought = answer.starts_with("Brought ") && answer.contains(" effect ");
    Ok(text(if effect_brought {
        format!("{answer} An effect comes into this project with use_from_library.")
    } else {
        answer
    }))
}

async fn other_channels_said(app: &Arc<App>, mine: &str, args: &Value) -> Result<String, String> {
    let shown = |style: &[Item]| {
        style
            .iter()
            .filter(|one| !is_addon_item(one))
            .cloned()
            .collect::<Vec<_>>()
    };
    let others: Vec<Value> = crate::channels::list(app, false)
        .await
        .map_err(|error| error.message)?
        .into_iter()
        .filter(|one| field(one, "key") != mine)
        .collect();
    let asked = args
        .get("channel")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|one| !one.is_empty());
    let Some(asked) = asked else {
        if others.is_empty() {
            return Ok("There are no other channels.".to_owned());
        }
        let mut lines = Vec::new();
        for one in &others {
            let count = shown(&style_of(app, field(one, "key")).await?).len();
            let handle = field(one, "handle");
            let lane = one
                .pointer("/lanes/edit")
                .and_then(Value::as_str)
                .unwrap_or_default();
            lines.push(format!(
                "- {}{}: {}{}",
                field(one, "title"),
                if handle.is_empty() {
                    String::new()
                } else {
                    format!(" (@{handle})")
                },
                if count == 0 {
                    "nothing taught yet".to_owned()
                } else {
                    format!("{count} lessons, effects and sounds")
                },
                if lane.is_empty() {
                    String::new()
                } else {
                    format!(". Its edit style: {lane}")
                }
            ));
        }
        return Ok(format!(
            "{}\nother_channels with channel shows one's; bring copies a piece of it here.",
            lines.join("\n")
        ));
    };
    let from = named(&others, asked)?;
    let title = field(from, "title").to_owned();
    let style = style_of(app, field(from, "key")).await?;
    let Some(bring) = args.get("bring").filter(|one| !one.is_null()) else {
        let listed = shown(&style);
        if listed.is_empty() {
            return Ok(format!("{title}'s edit style has nothing taught yet."));
        }
        let lane = from
            .pointer("/lanes/edit")
            .and_then(Value::as_str)
            .unwrap_or_default();
        return Ok(format!(
            "{title}'s edit style{}:\n{}\nbring: a name, or \"all\" for the whole style as this channel's base.",
            if lane.is_empty() { String::new() } else { format!(" (\"{lane}\")") },
            listed
                .iter()
                .map(|one| format!(
                    "- {} {}{}: {}",
                    kind_word(&one.kind),
                    one.name,
                    one.category.as_deref().map(|category| format!(" [{category}]")).unwrap_or_default(),
                    one.note.as_deref().unwrap_or_default()
                ))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    };
    let bring = bring
        .as_str()
        .map(str::trim)
        .filter(|one| !one.is_empty())
        .ok_or("bring is a name from that channel's style, or \"all\"")?;
    let wanted: Vec<Item> = if bring == "all" {
        style.clone()
    } else {
        style
            .iter()
            .filter(|one| one.name == bring)
            .cloned()
            .collect()
    };
    if wanted.is_empty() {
        return Err(format!(
            "{title}'s edit style has no {bring}: other_channels with channel lists it"
        ));
    }
    if !skills::teacher(app) {
        return Err("Bringing another channel's edit style in is a teacher's to do (agent.teach; admins have it): this computer's account isn't one. Say so to the person: an admin can make them a teacher at accounts.spheceo.com.".to_owned());
    }
    if !skills::known(app) {
        skills::refresh(app).await;
    }
    if !skills::known(app) {
        return Err("What's taught couldn't be read from Edit's cloud yet, so nothing is kept now. Say so to the person, and keep it in a moment, once it reads.".to_owned());
    }
    let (place, words) = app.channels.kept_in(mine, "edit", args.get("for"))?;
    let mine_now = style_of(app, mine).await?;
    let settled = args
        .get("settled")
        .and_then(Value::as_str)
        .is_some_and(|said| !said.trim().is_empty())
        && bring != "all";
    let here = skills::memories(app, &skills::places_of(mine, "edit"));
    let (mut already, mut brought, mut kept, mut clashed, mut unread, mut unchecked) = (
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let mut clashing: Vec<teaching::Problem> = Vec::new();
    for item in &wanted {
        if let Some(own) = mine_now
            .iter()
            .find(|one| one.kind == item.kind && one.name == item.name)
        {
            let theirs_now = skills::current(app, own).await.ok().flatten();
            let same = match &theirs_now {
                Some(version)
                    if version
                        .from
                        .as_ref()
                        .is_some_and(|from| from.key == item.key && from.n == item.current) =>
                {
                    true
                }
                Some(version) if own.kind == "skill" => {
                    let theirs = skills::current(app, item)
                        .await
                        .ok()
                        .flatten()
                        .and_then(|one| one.text);
                    version.text.is_some() && version.text == theirs
                }
                _ => false,
            };
            if same {
                already.push(item.name.clone());
            } else {
                kept.push(item.name.clone());
            }
            continue;
        }
        let lesson_text = if item.kind == "skill" && !is_addon_item(item) {
            skills::current(app, item)
                .await
                .ok()
                .flatten()
                .and_then(|one| one.text)
        } else {
            None
        };
        if let Some(lesson_text) = lesson_text.filter(|_| !settled) {
            match teaching::review(app, &item.name, &lesson_text, &here, None, None)
                .await
                .and_then(|found| found.conflicts)
            {
                None => unchecked.push(item.name.clone()),
                Some(found) if !found.is_empty() => {
                    clashing.extend(found.into_iter().map(|mut one| {
                        one.why = format!("{}: {}", item.name, one.why);
                        one
                    }));
                    clashed.push(item.name.clone());
                    continue;
                }
                Some(_) => {}
            }
        }
        let to = library::own_key(&item.kind, &place, &item.name);
        match skills::copy_item(
            app,
            item,
            &to,
            &format!("brought from {title}'s edit style"),
        )
        .await
        {
            Ok(true) => brought.push(item_words(item)),
            _ => unread.push(item.name.clone()),
        }
    }
    skills::forget(app);
    let mut said = if brought.is_empty() {
        "Nothing new brought.".to_owned()
    } else {
        format!(
            "Brought into this channel's own edit style{}, to change here: {}.",
            if words.is_empty() {
                String::new()
            } else {
                format!(" ({words})")
            },
            brought.join(", ")
        )
    };
    if !kept.is_empty() {
        said.push_str(&format!(
            " This channel has its own {} already, kept as they are.",
            kept.join(", ")
        ));
    }
    if !already.is_empty() {
        said.push_str(&format!(
            " {} came from it before, as it is there.",
            already.join(", ")
        ));
    }
    if !unread.is_empty() {
        said.push_str(&format!(
            " {} couldn't be read from {title}'s just now, so it isn't here: bring it again in a moment.",
            unread.join(", ")
        ));
    }
    if !unchecked.is_empty() {
        said.push_str(&format!(
            "\n{} couldn't be checked against what's taught here just now: if one might clash with a lesson here, say so to the person.",
            unchecked.join(", ")
        ));
    }
    if !clashing.is_empty() {
        said.push_str(&format!(
            "\n{} (Here: bring each again by its name with settled.)",
            teaching::refusal(&clashing, "archive_in_library")
        ));
    }
    Ok(said)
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
        let channels = vec![
            serde_json::json!({ "key": "ff", "title": "Female Felons", "handle": "femalefelons" }),
            serde_json::json!({ "key": "di", "title": "Daily Interrogation" }),
        ];
        assert_eq!(
            named(&channels, "@FemaleFelons").map(|one| field(one, "key")),
            Ok("ff")
        );
        assert_eq!(
            named(&channels, "interrogation").map(|one| field(one, "key")),
            Ok("di")
        );
        assert!(named(&channels, "nobody").is_err_and(
            |said| said.contains("the channels are Female Felons, Daily Interrogation")
        ));
    }
}
