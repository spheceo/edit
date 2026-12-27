//! Add-ons (addons.ts): Edit's own code that checks, fixes or shapes an edit, by name, switched on per channel. A
//! project made without a channel has its style's add-ons; a channel's project starts from its style's list, then
//! what's set on the channel or its group (a skill item `addon-<name>` at the lane's place, read with the lessons:
//! `crate::skills`).
//!
//! Until the lessons are read (signed out, or not yet), nothing is set anywhere and every project runs its style's
//! own list.

use crate::fields::Fields as _;
use std::collections::HashMap;
use std::sync::OnceLock;

use edit_core::{Project, Style};
use parking_lot::RwLock;
use serde_json::{json, Map, Value};

/// What an add-on's item in the library is named.
pub const ADDON_PREFIX: &str = "addon-";
const OPEN: &str = "<addon>";
const CLOSE: &str = "</addon>";

/// The transitions a channel's lessons can hold its cut-ins to.
pub const TRANSITION_KINDS: [&str; 10] = [
    "light_leak",
    "burn",
    "flash",
    "red_flash",
    "dip",
    "drop",
    "dissolve",
    "shutter",
    "glitch",
    "whip",
];

/// One setting an add-on takes.
pub struct Setting {
    pub key: &'static str,
    pub default: fn() -> Value,
    /// What it takes, said to whoever sets it.
    pub words: &'static str,
    pub check: fn(&Value) -> bool,
}

/// One of Edit's add-ons.
pub struct BuiltIn {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    /// "edit" or "script".
    pub lane: &'static str,
    /// made, import, change, turn-end, tool.
    pub trigger: &'static str,
    pub settings: &'static [Setting],
    pub styles: &'static [Style],
}

/// When an add-on runs, as the agent reads it.
pub fn when_of(own: &BuiltIn) -> &'static str {
    match own.trigger {
        "made" if own.lane == "script" => "when a script is made in this channel",
        "made" => "when a project is made in this channel",
        "import" => "when footage is imported",
        "change" => "after each change you make, in that change's answer",
        "turn-end" => "when your turn ends",
        _ => "inside your tools",
    }
}

pub fn settings_text(settings: &Map<String, Value>) -> String {
    settings
        .iter()
        .map(|(key, value)| format!("{key} {}", said_value(value)))
        .collect::<Vec<_>>()
        .join("; ")
}

fn between(value: &Value, low: f64, high: f64, whole: bool) -> bool {
    value.as_f64().is_some_and(|number| {
        number.is_finite() && number >= low && number <= high && (!whole || number.fract() == 0.0)
    })
}

fn words(value: &Value) -> bool {
    value.as_array().is_some_and(|list| {
        list.iter()
            .all(|one| one.as_str().is_some_and(|text| !text.trim().is_empty()))
    })
}

const WINDOWS: &[Setting] = &[
    Setting {
        key: "least",
        default: || json!(0),
        words: "the fewest Windows screens a video has whatever its cut-ins (a whole number from 0 to 10)",
        check: |value| between(value, 0.0, 10.0, true),
    },
    Setting {
        key: "every",
        default: || json!(6),
        words: "one Windows screen for every this many cut-ins (a whole number from 1 to 50)",
        check: |value| between(value, 1.0, 50.0, true),
    },
];

const STRUCTURE: &[Setting] = &[
    Setting {
        key: "punch_in",
        default: || json!(1.08),
        words: "how close the teasers and the room under a narration reach somewhere, times the filled frame (1 to 1.5; 1 asks for no punch-in)",
        check: |value| between(value, 1.0, 1.5, false),
    },
    Setting {
        key: "room_share",
        default: || json!(0.3),
        words: "the share of each bridge's room time that close (0 to 1; 0 asks for none)",
        check: |value| between(value, 0.0, 1.0, false),
    },
];

const COURTROOM_TEXT: &[Setting] = &[Setting {
    key: "smallest",
    default: || json!(60),
    words: "the smallest text on screen, in pixels at 1080p (a whole number from 20 to 200)",
    check: |value| between(value, 20.0, 200.0, true),
}];

const MUTED: &[Setting] = &[
    Setting {
        key: "words",
        default: || json!([]),
        words: "more words of the channel's own muted in the sound and starred, a list",
        check: words,
    },
    Setting {
        key: "starred",
        default: || json!([]),
        words: "more words starred on screen but left heard in the sound, a list",
        check: words,
    },
];

const TRANSITIONS: &[Setting] = &[Setting {
    key: "kinds",
    default: || json!([]),
    words: "the kinds this channel uses, a list of light_leak, burn, flash, red_flash, dip, drop, dissolve, shutter, glitch, whip (empty: any)",
    check: |value| {
        value.as_array().is_some_and(|list| {
            list.iter().all(|one| {
                one.as_str()
                    .is_some_and(|kind| TRANSITION_KINDS.contains(&kind))
            })
        })
    },
}];

use Style::{Bodycam, Courtroom, Interrogation};

/// Every add-on, in addons.ts's order.
pub const CATALOGUE: &[BuiltIn] = &[
    BuiltIn { name: "bodycam-intro", title: "Bodycam intro checks", description: "Says when the intro's teasers run past 40 seconds, or the intro doesn't end on the arrest (only for an edit not cut from a script).", lane: "edit", trigger: "change", settings: &[], styles: &[Bodycam] },
    BuiltIn { name: "windows-screens", title: "Windows screen checks", description: "Says when the cut-ins have too few Windows screens (one for every six, or at least the channel's least), or a screen has fewer than three windows on it.", lane: "edit", trigger: "change", settings: WINDOWS, styles: &[Bodycam] },
    BuiltIn { name: "intro-captions", title: "Intro captions check", description: "Says when the intro's lines are plain subtitles instead of the speakers' captions.", lane: "edit", trigger: "change", settings: &[], styles: &[Bodycam, Interrogation] },
    BuiltIn { name: "held-broll", title: "Held B-roll", description: "A fixed camera (a hearing, an interview room) is held and pushed in on, not cut up: says when its footage is cut up, and doesn't ask for long shots to be broken up.", lane: "edit", trigger: "change", settings: &[], styles: &[Courtroom, Interrogation] },
    BuiltIn { name: "interrogation-music", title: "Interrogation music", description: "Music beds may run up to 90 seconds over a section and the same song carry across bridges (said only from six uses, not three); says when a drone or pulsing bed plays under a bridge's narration.", lane: "edit", trigger: "change", settings: &[], styles: &[Interrogation] },
    BuiltIn { name: "interrogation-structure", title: "Interrogation structure checks", description: "Says when the tape's start isn't felt (a riser, a hit, the music cut), the countdown is late, the video ends on a new picture after the last page, the teasers or the room are held too wide, the first hook comes in unmarked, the person questioned isn't introduced by name, or a bridge shows only the room.", lane: "edit", trigger: "change", settings: STRUCTURE, styles: &[Interrogation] },
    BuiltIn { name: "courtroom-text", title: "Courtroom text", description: "Words on screen big enough to read on a phone, and subtitles white whoever speaks: says when they aren't, and keeps unlabelled subtitles white.", lane: "edit", trigger: "change", settings: COURTROOM_TEXT, styles: &[Courtroom] },
    BuiltIn { name: "case-research", title: "Research the case after import", description: "When the footage is in, the agent researches the case (articles, photos) before editing.", lane: "edit", trigger: "import", settings: &[], styles: &[Bodycam, Interrogation, Courtroom] },
    BuiltIn { name: "end-check", title: "Check when a turn ends", description: "When a turn that changed the edit ends, Edit runs the edit's checks again where it changed, in the background; if something there is still wrong, the agent is started again with what was found, to fix it and say what it changed. Nothing shows when nothing is.", lane: "edit", trigger: "turn-end", settings: &[], styles: &[] },
    BuiltIn { name: "muted-words", title: "Extra muted words", description: "More words muted in the sound and starred on screen than the house's own list.", lane: "edit", trigger: "turn-end", settings: MUTED, styles: &[] },
    BuiltIn { name: "court-script", title: "Courtroom script", description: "A script made in this channel is a courtroom case: the Doc's running time and total clip length, and court clip names.", lane: "script", trigger: "made", settings: &[], styles: &[Courtroom] },
    BuiltIn { name: "transitions", title: "The channel's transitions", description: "Cut-ins go in and out only on the channel's own transitions: another kind (a glitch, a flash, a shutter) is refused when it's placed and said when it's in a graphic, and the same one every time is never asked to be varied.", lane: "edit", trigger: "change", settings: TRANSITIONS, styles: &[] },
    BuiltIn { name: "narration-approval", title: "Narration waits for a yes", description: "Edit never pays to voice a project's narration until the person has seen the lines: the agent drafts them, ends its turn and asks, and voices them once they say yes.", lane: "edit", trigger: "tool", settings: &[], styles: &[] },
];

/// Add-ons Edit has taken out with their styles (commentary's and horror's, Dec 2026): a channel's item for one is
/// passed over without a word, not said as unreadable on every read of the lessons.
pub const RETIRED: [&str; 8] = [
    "short-form",
    "essay-checks",
    "horror-look",
    "no-competitor-footage",
    "post-details",
    "reverb-out",
    "youtube-excerpts",
    "essay-script",
];

/// Add-ons nothing here does yet (TODO.md), so they aren't offered: a channel's item for one is passed over too, and
/// works again once it's back in `CATALOGUE`.
pub const NOT_YET: [&str; 0] = [];

/// The add-on called `name`.
pub fn built_in(name: &str) -> Option<&'static BuiltIn> {
    CATALOGUE.iter().find(|one| one.name == name)
}

/// What's set on a channel's place for an add-on.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub on: bool,
    /// Only those set; each over its default.
    pub settings: Map<String, Value>,
    /// "group" or "channel".
    pub from: &'static str,
    pub key: String,
    pub latest: Option<u64>,
}

/// The add-on items as last read, by place then name (`crate::skills` sets them with each read of the lessons), and
/// each channel's places (its lane, then its group's), nearest first.
#[derive(Default)]
pub struct Index {
    pub at: HashMap<String, HashMap<String, Item>>,
    pub groups: HashMap<String, String>,
    pub styles: HashMap<String, Style>,
}

pub fn index() -> &'static RwLock<Index> {
    static INDEX: OnceLock<RwLock<Index>> = OnceLock::new();
    INDEX.get_or_init(|| RwLock::new(Index::default()))
}

/// A lane's place (channels.ts `laneKey`).
pub fn lane_key(channel: &str, lane: &str) -> String {
    format!("{channel}--{lane}")
}

/// A channel's places for a lane, nearest first (channels.ts `placesOf`).
pub fn places_of(channel: &str, lane: &str) -> Vec<String> {
    let group = index().read().groups.get(channel).cloned();
    match group {
        Some(group) => vec![lane_key(channel, lane), lane_key(&group, lane)],
        None => vec![lane_key(channel, lane)],
    }
}

/// What's set for a channel's lane, by name, the channel's own over its group's.
pub fn items_at(channel: &str, lane: &str) -> HashMap<String, Item> {
    let index = index().read();
    let mut out = HashMap::new();
    for (near, place) in places_of_locked(&index, channel, lane).iter().enumerate() {
        for (name, item) in index.at.get(place).into_iter().flatten() {
            out.entry(name.clone()).or_insert_with(|| Item {
                from: if near == 0 { "channel" } else { "group" },
                ..item.clone()
            });
        }
    }
    out
}

fn places_of_locked(index: &Index, channel: &str, lane: &str) -> Vec<String> {
    match index.groups.get(channel) {
        Some(group) => vec![lane_key(channel, lane), lane_key(group, lane)],
        None => vec![lane_key(channel, lane)],
    }
}

/// What's set for one add-on of a channel (its own, else its group's).
pub fn item_of(channel: &str, name: &str) -> Option<Item> {
    let lane = built_in(name)?.lane;
    items_at(channel, lane).remove(name)
}

fn defaults(one: &BuiltIn) -> Map<String, Value> {
    one.settings
        .iter()
        .map(|setting| (setting.key.to_owned(), (setting.default)()))
        .collect()
}

/// An add-on as it stands on a channel.
#[derive(Clone, Debug)]
pub struct Effective {
    pub name: &'static str,
    pub on: bool,
    /// "default", "group" or "channel".
    pub from: &'static str,
    pub settings: Map<String, Value>,
}

/// A channel's lane, its defaults those of `style`.
pub fn lane(channel: &str, which: &str, style: Style) -> Vec<Effective> {
    let items = items_at(channel, which);
    CATALOGUE
        .iter()
        .filter(|one| one.lane == which)
        .map(|one| {
            let mut settings = defaults(one);
            match items.get(one.name) {
                None => Effective {
                    name: one.name,
                    on: one.styles.contains(&style),
                    from: "default",
                    settings,
                },
                Some(item) => {
                    settings.extend(item.settings.clone());
                    Effective {
                        name: one.name,
                        on: item.on,
                        from: item.from,
                        settings,
                    }
                }
            }
        })
        .collect()
}

/// A channel's style as a project made in it now gets it; bodycam until it's read.
pub fn channel_style(channel: &str) -> Style {
    index()
        .read()
        .styles
        .get(channel)
        .copied()
        .unwrap_or_default()
}

/// Every add-on of a channel's lane as a project made in it now has them.
pub fn of_channel(channel: &str, which: &str) -> Vec<Effective> {
    lane(channel, which, channel_style(channel))
}

/// Dec 18: The channel page lost the titles of its active, explicitly set add-ons in the port.
pub fn names_on(channel: &str) -> Value {
    let titles = |lane| -> Vec<_> {
        of_channel(channel, lane)
            .into_iter()
            .filter(|item| item.on && item.from != "default")
            .filter_map(|item| built_in(item.name))
            .map(|item| item.title)
            .collect()
    };
    json!({"edit": titles("edit"), "script": titles("script")})
}

/// The add-on as it holds on this project; None when it doesn't.
pub fn holding(project: &Project, name: &str) -> Option<Effective> {
    let own = built_in(name)?;
    let Some(channel) = project.channel.as_deref().filter(|one| !one.is_empty()) else {
        return own.styles.contains(&project.style).then(|| Effective {
            name: own.name,
            on: true,
            from: "default",
            settings: defaults(own),
        });
    };
    lane(channel, own.lane, project.style)
        .into_iter()
        .find(|one| one.name == name && one.on)
}

/// Whether a project has an add-on.
pub fn has(project: &Project, name: &str) -> bool {
    holding(project, name).is_some()
}

/// An add-on's setting on this project; None when it doesn't have it.
pub fn setting(project: &Project, name: &str, key: &str) -> Option<Value> {
    holding(project, name)?.settings.get(key).cloned()
}

/// `given` as an add-on's settings, or why not.
pub fn checked(name: &str, given: Option<&Value>) -> Result<Map<String, Value>, String> {
    let own = built_in(name).ok_or_else(|| format!("Edit has no add-on called {name}"))?;
    let says = if own.settings.is_empty() {
        format!("{name} takes no settings")
    } else {
        format!(
            "{name} takes {}",
            own.settings
                .iter()
                .map(|setting| format!("{}: {}", setting.key, setting.words))
                .collect::<Vec<_>>()
                .join("; ")
        )
    };
    let Some(given) = given.filter(|value| !value.is_null()) else {
        return Ok(Map::new());
    };
    let Some(fields) = given.as_object() else {
        return Err(format!("settings is an object: {says}"));
    };
    for (key, value) in fields {
        let Some(one) = own.settings.iter().find(|setting| setting.key == key) else {
            return Err(format!("{key} isn't one of its settings: {says}"));
        };
        if !(one.check)(value) {
            return Err(format!("{key} is {}, not {value}", one.words));
        }
    }
    Ok(fields.clone())
}

fn said_value(value: &Value) -> String {
    match value {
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
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The line the person reads.
pub fn summary(name: &str, on: bool, settings: &Map<String, Value>) -> String {
    let own = built_in(name);
    let set = settings_text(settings);
    format!(
        "{} is {} here{}: {}",
        own.map_or(name, |one| one.title),
        if on { "on" } else { "off" },
        if set.is_empty() {
            String::new()
        } else {
            format!(" ({set})")
        },
        own.map_or("", |one| one.description)
    )
}

/// An add-on's item's text as kept: its line, then its data.
pub fn write(name: &str, on: bool, settings: &Map<String, Value>) -> String {
    format!(
        "{}\n{OPEN}{}{CLOSE}",
        summary(name, on, settings),
        json!({"v": 1, "on": on, "settings": settings})
    )
}

/// An item's text read: what it sets, or why it's read as nothing.
pub fn parse(name: &str, text: &str) -> Result<(bool, Map<String, Value>), String> {
    let start = text.find(OPEN);
    let end = start.and_then(|start| {
        text.get(start + OPEN.len()..)
            .and_then(|rest| rest.find(CLOSE))
            .map(|at| at + start + OPEN.len())
    });
    let (Some(start), Some(end)) = (start, end) else {
        return Err(format!("no {OPEN}…{CLOSE} in it"));
    };
    let data = text.get(start + OPEN.len()..end).unwrap_or("");
    let given: Value =
        serde_json::from_str(data).map_err(|error| format!("its data isn't JSON ({error})"))?;
    let Some(fields) = given.as_object() else {
        return Err("its data isn't an object".to_owned());
    };
    if fields.get("v") != Some(&json!(1)) {
        return Err(format!(
            "it's version {} of an add-on, and this Edit reads 1",
            fields
                .get("v")
                .map_or("undefined".to_owned(), Value::to_string)
        ));
    }
    let Some(on) = fields.boolean("on") else {
        return Err("on isn't true or false".to_owned());
    };
    // A setting Edit has since dropped (muted-words' `list`, Dec 2026) is left out, not the whole item with it.
    let mut given = fields.get("settings").cloned();
    if let (Some(Value::Object(settings)), Some(own)) = (given.as_mut(), built_in(name)) {
        settings.retain(|key, _| {
            own.settings
                .iter()
                .any(|setting| setting.key == key.as_str())
        });
    }
    let settings = checked(name, given.as_ref())?;
    Ok((on, settings))
}

#[cfg(test)]
mod tests {
    #[test]
    fn channel_addon_names_exclude_defaults_and_retired_items() {
        let key = "addon-names-test";
        let place = lane_key(key, "edit");
        assert_eq!(names_on(key), json!({"edit": [], "script": []}));
        let items = ["short-form", "case-research"]
            .into_iter()
            .map(|name| {
                (
                    name.to_owned(),
                    Item {
                        on: true,
                        settings: Map::new(),
                        from: "channel",
                        key: place.clone(),
                        latest: None,
                    },
                )
            })
            .collect();
        index().write().at.insert(place.clone(), items);
        assert_eq!(
            names_on(key),
            json!({"edit": ["Research the case after import"], "script": []})
        );
        index().write().at.remove(&place);
    }

    use super::*;

    #[test]
    fn an_item_keeping_a_dropped_setting_still_reads() {
        // muted-words chose between commentary's and horror's lists until those styles went (Dec 2026).
        let text = write("muted-words", true, &Map::new()).replace(
            r#""settings":{}"#,
            r#""settings":{"list":"horror","words":["damn"]}"#,
        );
        let (on, settings) = parse("muted-words", &text).unwrap();
        assert!(on);
        assert_eq!(Value::Object(settings), json!({ "words": ["damn"] }));
        assert!(checked("muted-words", Some(&json!({ "list": "horror" }))).is_err());
        assert!(RETIRED
            .iter()
            .chain(&NOT_YET)
            .all(|name| built_in(name).is_none()));
    }
}

// A literal absent from all production code cannot be read. This is a smoke
// test for newly advertised controls, not a substitute for behavioural tests.
#[cfg(test)]
mod advertised {
    use std::{collections::HashSet, path::Path, sync::LazyLock};
    static READ: LazyLock<HashSet<String>> = LazyLock::new(|| {
        fn scan(dir: &Path, found: &mut HashSet<String>) {
            for file in std::fs::read_dir(dir).unwrap() {
                let path = file.unwrap().path();
                if path.is_dir() {
                    if !path.ends_with("tests") {
                        scan(&path, found);
                    }
                } else if path.extension().is_some_and(|ext| ext == "rs")
                    && !path.ends_with("addons.rs")
                {
                    let text = std::fs::read_to_string(path).unwrap();
                    for line in text.lines().filter(|l| !l.trim().starts_with("//")) {
                        // Typed argument structs deserialize field names directly.
                        if let Some((field, ty)) = line.trim().split_once(": ") {
                            if ty.starts_with("Option<")
                                && field.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                            {
                                found.insert(field.to_owned());
                            }
                        }
                        for term in line.split('"').skip(1).step_by(2) {
                            if term.len() < 80 {
                                found.insert(term.to_owned());
                            }
                        }
                    }
                }
            }
        }
        let mut found = HashSet::new();
        scan(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut found,
        );
        found
    });
    #[test]
    fn every_addon_is_read() {
        for item in super::CATALOGUE {
            assert!(READ.contains(item.name), "unread add-on {}", item.name);
        }
    }
    #[test]
    fn every_advertised_option_is_read() {
        // Kanban's go on to the relay as they are, which reads them.
        let relay = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/relay/src/kanban.ts"),
        )
        .unwrap();
        for tool in crate::mcp::registry::declared() {
            let Some(props) = tool
                .pointer("/inputSchema/properties")
                .and_then(serde_json::Value::as_object)
            else {
                continue;
            };
            let relayed = tool["name"]
                .as_str()
                .is_some_and(|name| crate::kanban::NAMES.contains(&name));
            for field in props.keys() {
                let there = || {
                    relay.contains(&format!("\"{field}\""))
                        || relay.contains(&format!("given.{field}"))
                };
                assert!(
                    READ.contains(field) || (relayed && there()),
                    "unread option {}.{field}",
                    tool["name"]
                );
            }
        }
    }
}
