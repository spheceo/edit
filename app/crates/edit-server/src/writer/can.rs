//! What the signed-in person may do in Script mode (script/can.ts): the kinds of script an admin granted them at
//! accounts.spheceo.com, read from the token's `perms` as kinds.rs reads Edit's. A script of a kind someone can't
//! write is hidden from them: not listed, not opened, no agent work on it. A channel's script (Edit V2), a commentary
//! included, is the channel's alone: the channel given is all it takes to make, see and write it.

use std::collections::HashSet;

use serde_json::Value;

use crate::kinds::{may_channel, on_channel};

pub const INTERROGATION: &str = "scripts.interrogation";
pub const INTERROGATION_COMPILATION: &str = "scripts.interrogation-compilation";
pub const FOIA: &str = "scripts.foia";
pub const FOIA_COMPILATION: &str = "scripts.foia-compilation";
pub const COURTROOM: &str = "scripts.courtroom";
pub const COURTROOM_COMPILATION: &str = "scripts.courtroom-compilation";
pub const COMMENTARY: &str = "scripts.commentary";
pub const LESSONS: &str = "review.lessons";

pub const NOT_AVAILABLE: &str = "This script isn't available to your account.";

/// Whether the signed-in person has `id` (everything for an admin, or no one signed in).
pub fn has(id: &str, given: Option<&HashSet<String>>) -> bool {
    given.is_none_or(|given| given.contains(id))
}

fn text<'a>(script: &'a Value, field: &str) -> Option<&'a str> {
    script.get(field).and_then(Value::as_str)
}

/// The kind of work a script (or its row) is.
pub fn work_of(script: &Value) -> &'static str {
    if text(script, "sourceKind") == Some("commentary") {
        return COMMENTARY;
    }
    let kind = text(script, "kind").unwrap_or("interrogation");
    if script.get("compilation").and_then(Value::as_bool) == Some(true) {
        return match kind {
            "courtroom" => COURTROOM_COMPILATION,
            "foia" => FOIA_COMPILATION,
            _ => INTERROGATION_COMPILATION,
        };
    }
    match kind {
        "foia" => FOIA,
        "courtroom" => COURTROOM,
        _ => INTERROGATION,
    }
}

/// A channel's script, footage or commentary: who was given the channel may see and write it.
pub fn is_channel_script(script: &Value) -> bool {
    on_channel(text(script, "channel"))
}

/// May see and write this script.
pub fn sees(script: &Value, given: Option<&HashSet<String>>) -> bool {
    if is_channel_script(script) {
        may_channel(text(script, "channel"), given)
    } else {
        has(work_of(script), given)
    }
}

fn doing(id: &str) -> &'static str {
    match id {
        INTERROGATION => "write interrogation scripts",
        INTERROGATION_COMPILATION => "write interrogation compilations",
        FOIA => "write bodycam (FOIA) scripts",
        FOIA_COMPILATION => "write bodycam compilations",
        COURTROOM => "write courtroom scripts",
        COURTROOM_COMPILATION => "write courtroom compilations",
        COMMENTARY => "write commentary scripts",
        LESSONS => "teach Script mode from feedback",
        _ => "do that",
    }
}

pub fn refusal(id: &str) -> String {
    format!(
        "Your account can't {} yet. Ask an admin at accounts.spheceo.com.",
        doing(id)
    )
}

/// Refused (its words) when the person can't do `id`.
pub fn require(id: &str, given: Option<&HashSet<String>>) -> Result<(), String> {
    if has(id, given) {
        Ok(())
    } else {
        Err(refusal(id))
    }
}

pub fn require_script(script: &Value, given: Option<&HashSet<String>>) -> Result<(), String> {
    if sees(script, given) {
        Ok(())
    } else {
        Err(NOT_AVAILABLE.to_owned())
    }
}

/// Building as `kind`: refused when the person can't write that kind; a channel's script has no kind of theirs to
/// ask for.
pub fn require_kind(
    script: &Value,
    kind: &str,
    given: Option<&HashSet<String>>,
) -> Result<(), String> {
    let mut asked = script.clone();
    if let Some(fields) = asked.as_object_mut() {
        fields.insert("kind".to_owned(), Value::String(kind.to_owned()));
    }
    if is_channel_script(script) {
        return require_script(&asked, given);
    }
    require(work_of(&asked), given)
}

/// The one-case formats this person may write, in the editor's order.
pub fn single_kinds(given: Option<&HashSet<String>>) -> Vec<&'static str> {
    [
        ("interrogation", INTERROGATION),
        ("foia", FOIA),
        ("courtroom", COURTROOM),
    ]
    .into_iter()
    .filter(|(_, id)| has(id, given))
    .map(|(kind, _)| kind)
    .collect()
}

/// The compilation formats this person may write.
pub fn compilation_kinds(given: Option<&HashSet<String>>) -> Vec<&'static str> {
    [
        ("interrogation", INTERROGATION_COMPILATION),
        ("foia", FOIA_COMPILATION),
        ("courtroom", COURTROOM_COMPILATION),
    ]
    .into_iter()
    .filter(|(_, id)| has(id, given))
    .map(|(kind, _)| kind)
    .collect()
}

/// The format a new one-case import starts as: the first this person may write.
pub fn first_single_kind(given: Option<&HashSet<String>>) -> Result<&'static str, String> {
    single_kinds(given)
        .first()
        .copied()
        .ok_or_else(|| refusal(INTERROGATION))
}

/// The format a new compilation starts as: the first this person may write.
pub fn first_compilation_kind(given: Option<&HashSet<String>>) -> Result<&'static str, String> {
    compilation_kinds(given)
        .first()
        .copied()
        .ok_or_else(|| refusal(INTERROGATION_COMPILATION))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_scripts_work_is_its_kind_and_shape() {
        assert_eq!(work_of(&json!({"sourceKind": "youtube"})), INTERROGATION);
        assert_eq!(
            work_of(&json!({"sourceKind": "youtube", "kind": "foia", "compilation": true})),
            FOIA_COMPILATION
        );
        assert_eq!(work_of(&json!({"sourceKind": "commentary"})), COMMENTARY);
        let given: HashSet<String> = ["channel.v2".to_owned()].into_iter().collect();
        assert!(sees(&json!({"channel": "v2"}), Some(&given)));
        assert!(!sees(&json!({"sourceKind": "youtube"}), Some(&given)));
        assert!(sees(&json!({"sourceKind": "youtube"}), None));
    }
}
