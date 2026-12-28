//! The channel's transitions held as its lessons say (transitions.ts): a channel sets its kinds once (the
//! `transitions` add-on's `kinds`); then a plan's transition of another kind is refused, and one on the timeline or
//! coded into a graphic is said (`transition_off_lesson`). A clip's kind is what it is: the house op's clip name, the
//! effect it shows, and for the agent's own graphics a glitch or a shutter coded inside them.

use crate::patterns::PatternExt as _;
use std::collections::{BTreeMap, HashMap};

use edit_core::{Clip, ClipContent, Project};
use serde_json::{json, Value};

use super::view::{name, pattern, Pattern, View};

pattern!(IS_LEAK, r"(?i)^light leak$");
pattern!(IS_BURN, r"(?i)^bridge flash$");
pattern!(IS_RED, r"(?i)^red flash$");
pattern!(IS_FLASH, r"(?i)^flash$");
pattern!(IS_DIP, r"(?i)^dip$");
pattern!(IS_DROP, r"(?i)^drop$|vertical drop$");
pattern!(IS_DISSOLVE, r"(?i)^dissolve · ");
/// The house ops' clip names.
static NAMED: [(&Pattern, &str); 7] = [
    (&IS_LEAK, "light_leak"),
    (&IS_BURN, "burn"),
    (&IS_RED, "red_flash"),
    (&IS_FLASH, "flash"),
    (&IS_DIP, "dip"),
    (&IS_DROP, "drop"),
    (&IS_DISSOLVE, "dissolve"),
];

pattern!(
    SAYS_LEAK,
    r"(?i)(^|[-_ ])(light[-_ ]?leak|commentary[-_ ]leak|leak)([-_ ]|$)"
);
pattern!(SAYS_BURN, r"(?i)(^|[-_ ])burn([-_ ]|$)");
pattern!(SAYS_GLITCH, r"(?i)(^|[-_ ])glitch");
pattern!(SAYS_SHUTTER, r"(?i)(^|[-_ ])shutter");
pattern!(SAYS_WHIP, r"(?i)(^|[-_ ])whip");
pattern!(SAYS_RED, r"(?i)(^|[-_ ])red[-_ ]flash");
pattern!(SAYS_FLASH, r"(?i)(^|[-_ ])flash");
pattern!(SAYS_DIP, r"(?i)(^|[-_ ])dip([-_ ]|$)");
pattern!(SAYS_DISSOLVE, r"(?i)(^|[-_ ])dissolve");
/// Words in an effect's name that say which transition it is.
static WORDS: [(&Pattern, &str); 9] = [
    (&SAYS_LEAK, "light_leak"),
    (&SAYS_BURN, "burn"),
    (&SAYS_GLITCH, "glitch"),
    (&SAYS_SHUTTER, "shutter"),
    (&SAYS_WHIP, "whip"),
    (&SAYS_RED, "red_flash"),
    (&SAYS_FLASH, "flash"),
    (&SAYS_DIP, "dip"),
    (&SAYS_DISSOLVE, "dissolve"),
];

/// The kinds the channel's lessons hold its transitions to; empty when any goes.
pub fn allowed(project: &Project) -> Vec<String> {
    crate::addons::setting(project, "transitions", "kinds")
        .and_then(|kinds| serde_json::from_value(kinds).ok())
        .unwrap_or_default()
}

/// Why a transition of `kind` isn't placed: the channel doesn't use it.
pub fn refused(project: &Project, kind: &str) -> Option<String> {
    let kinds = allowed(project);
    let first = kinds.first()?;
    (!kinds.iter().any(|own| own == kind)).then(|| {
        format!(
            "this channel's transitions are {} (its lesson): use {first} here instead of {kind}",
            kinds.join(", ")
        )
    })
}

/// The kinds a clip is: a graphic can be several, its name's and what's coded in it.
fn kinds_of(view: &View, clip: &Clip, code: &mut impl FnMut(&str) -> String) -> Vec<&'static str> {
    let named = name(clip).trim();
    if let Some((_, kind)) = NAMED.iter().find(|(pattern, _)| pattern.is(named)) {
        return vec![kind];
    }
    let said = |text: &str| -> Vec<&'static str> {
        WORDS
            .iter()
            .filter(|(pattern, _)| pattern.is(text))
            .map(|(_, kind)| *kind)
            .collect()
    };
    let media = view.media(clip).filter(|_| clip.is_video());
    let Some((media, effect)) = media.and_then(|media| Some((media, media.effect.as_deref()?)))
    else {
        let own = matches!(
            clip.content,
            ClipContent::Adjustment { .. } | ClipContent::Solid { .. }
        );
        return if own { said(named) } else { Vec::new() };
    };
    let mut kinds = said(media.effect_from.as_deref().unwrap_or(effect));
    let page = code(effect).to_lowercase();
    for kind in ["glitch", "shutter"] {
        if page.contains(kind) && !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    kinds
}

pattern!(
    IS_HOUSE,
    r"(?i)^(opening dip|dip|flash|red flash|light leak|bridge flash|drop|vertical drop|dissolve)\b"
);

pub(super) fn is_leak(view: &View, clip: &Clip) -> bool {
    !clip.is_audio()
        && (IS_LEAK.is(name(clip).trim())
            || (clip.is_video()
                && view.media(clip).is_some_and(|m| m.effect.is_some())
                && kinds_of(view, clip, &mut |_| String::new()).contains(&"light_leak")))
}

/// Whether a clip is a transition at all: its frames are black, flashed or moving on purpose.
pub fn is_one(view: &View, clip: &Clip) -> bool {
    IS_HOUSE.is(name(clip).trim()) || !kinds_of(view, clip, &mut |_| String::new()).is_empty()
}

/// One issue a kind the channel doesn't use, its clips listed. `code`: an effect's scene.html.
pub fn off_lesson(view: &View, code: impl Fn(&str) -> String) -> Vec<Value> {
    let allowed = allowed(view.project);
    let Some(first) = allowed.first() else {
        return Vec::new();
    };
    let mut read: HashMap<String, String> = HashMap::new();
    let mut once = |effect: &str| -> String {
        read.entry(effect.to_owned())
            .or_insert_with(|| code(effect))
            .clone()
    };
    let mut found: BTreeMap<&str, (Vec<&str>, i64, bool)> = BTreeMap::new();
    for clip in view.shown().filter(|clip| name(clip) != "Opening dip") {
        for kind in kinds_of(view, clip, &mut once) {
            if allowed.iter().any(|own| own == kind) {
                continue;
            }
            let own = found.entry(kind).or_insert((Vec::new(), clip.start, false));
            own.0.push(&clip.id);
            own.1 = own.1.min(clip.start);
            own.2 |= view.media(clip).is_some_and(|media| media.effect.is_some());
        }
    }
    let uses = allowed.join(", ");
    found
        .into_iter()
        .map(|(kind, (clips, start, graphics))| {
            let fix = if graphics {
                format!("this channel's transitions are {uses} (its lesson): take the {kind} out of these graphics' joins and go in and out on {first} instead")
            } else {
                format!("this channel's transitions are {uses} (its lesson): replace each {kind} with {first} on the same cut")
            };
            json!({ "kind": "transition_off_lesson", "transition": kind, "clips": clips.iter().take(12).collect::<Vec<_>>(), "count": clips.len(), "start": start, "channel_uses": allowed, "fix": fix })
        })
        .collect()
}
