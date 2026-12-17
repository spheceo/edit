//! What the signed-in person may work on (kinds.ts): the kinds of video an
//! admin gave them at accounts.spheceo.com (the access token's `perms`:
//! `video.subtitles`, `edit.bodycam`, `edit.interrogation`, …) and the
//! channels given to them (`channel.<key>`, or `channel.<key>.label` for one
//! seen by its label alone). Work outside them "is hidden, not read-only":
//! it isn't listed, opening it says it isn't available, and the store
//! refuses changes to it and new work of it.
//!
//! A project's kind: a subtitled video is `video.subtitles`, anything else
//! `edit.<style>`; one with only footage (or nothing) yet is open to
//! subtitlers too. Work on a channel (Edit V2) is the channel's alone: given
//! the channel, its edits are theirs whatever kinds they hold. Work of no
//! channel keeps the kinds rule exactly.
//!
//! Nobody signed in (tests, a local relay with `EDIT_RELAY_TOKEN`) or an
//! admin may work on everything: `Signed::granted` is `None` then.
//! accounts.rs sets who's signed in here; the store reads it.

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::Arc;

use edit_core::{Creator, Style};
use parking_lot::RwLock;

/// What the rule needs of a project (or its summary).
#[derive(Clone, Debug, Default)]
pub struct Shape {
    pub style: Style,
    /// Subtitles over footage.
    pub subtitles: bool,
    /// Nothing but footage (or nothing at all) yet.
    pub footage_only: bool,
    /// The channel it's for (Edit V2), when it's one's.
    pub channel: Option<String>,
}

/// Who's signed in, as the store needs it: what they may work on, and who a new project is by.
#[derive(Clone, Default)]
pub struct Signed(Arc<RwLock<SignedIn>>);

#[derive(Clone, Default)]
pub struct SignedIn {
    /// `None`: everything (an admin, or nobody signed in).
    pub granted: Option<Arc<HashSet<String>>>,
    /// Who a new project is by (`Project::created_by`); `None` signed out.
    pub creator: Option<Creator>,
}

impl Signed {
    /// What the signed-in person may work on (`None`: everything).
    pub fn granted(&self) -> Option<Arc<HashSet<String>>> {
        self.0.read().granted.clone()
    }

    pub fn creator(&self) -> Option<Creator> {
        self.0.read().creator.clone()
    }

    /// Someone signed in (`granted` their perms, `None` for an admin), or nobody (`None`, `None`).
    pub fn set(&self, granted: Option<HashSet<String>>, creator: Option<Creator>) {
        *self.0.write() = SignedIn {
            granted: granted.map(Arc::new),
            creator,
        };
    }
}

/// The kinds of video and how they're named to a person: what it's called, and what an admin gives.
const LABELS: [(&str, &str, &str); 5] = [
    ("video.subtitles", "subtitled videos", "Subtitled videos"),
    ("edit.bodycam", "bodycam edits", "Bodycam edits"),
    (
        "edit.interrogation",
        "interrogation edits",
        "Interrogation edits",
    ),
    ("edit.courtroom", "courtroom edits", "Courtroom edits"),
    ("edit.shorts", "Shorts", "Shorts"),
];

fn label(kind: &str) -> Option<(&'static str, &'static str)> {
    LABELS
        .iter()
        .find(|(one, _, _)| *one == kind)
        .map(|(_, said, grant)| (*said, *grant))
}

/// A style as projects name it (`bodycam`).
pub fn style_name(style: Style) -> String {
    serde_json::to_value(style)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "bodycam".to_owned())
}

pub fn kind_of(shape: &Shape) -> String {
    if shape.subtitles {
        "video.subtitles".to_owned()
    } else {
        format!("edit.{}", style_name(shape.style))
    }
}

/// Whether work names a channel (Edit V2's); none and "" are no channel's (V1).
pub fn on_channel(channel: Option<&str>) -> bool {
    channel.is_some_and(|channel| !channel.is_empty())
}

/// Whether they've been given any channel (in full or by its label).
pub fn any_channel(given: Option<&HashSet<String>>) -> bool {
    given.is_none_or(|given| given.iter().any(|perm| perm.starts_with("channel.")))
}

/// Whether they may see work of this channel, in full or by its label; work of no channel is anyone's.
pub fn may_channel(channel: Option<&str>, given: Option<&HashSet<String>>) -> bool {
    let Some(given) = given else {
        return true;
    };
    match channel {
        None | Some("") => true,
        Some(channel) => {
            given.contains(&format!("channel.{channel}"))
                || given.contains(&format!("channel.{channel}.label"))
        }
    }
}

thread_local! {
    /// The channel a project is being made for, in the moment before its channel is set (`starting_on`).
    static STARTING: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Runs `work` (on this thread) with `channel` as the one a project is being made for: the store makes a project
/// with no channel, then sets it with a save held to the kinds rule on both sides, and the side before is a V1
/// project with nothing in it, which someone given only the channel may not work on. Inside `work` alone, and only
/// for who holds `channel`, a project of nothing but footage (or nothing) with no channel counts as theirs.
pub fn starting_on<T>(channel: &str, work: impl FnOnce() -> T) -> T {
    let before = STARTING.with(|starting| starting.replace(Some(channel.to_owned())));
    let out = work();
    STARTING.with(|starting| *starting.borrow_mut() = before);
    out
}

/// Whether they may see and change a project of this shape.
pub fn may_work(shape: &Shape, given: Option<&HashSet<String>>) -> bool {
    let Some(given) = given else {
        return true;
    };
    // A channel's: the channel given is all it takes, a subtitled one too.
    if on_channel(shape.channel.as_deref()) {
        return may_channel(shape.channel.as_deref(), Some(given));
    }
    let starting = STARTING.with(|starting| starting.borrow().clone());
    if let Some(channel) = starting {
        if shape.footage_only && may_channel(Some(&channel), Some(given)) {
            return true;
        }
    }
    if !shape.subtitles && given.contains(&format!("edit.{}", style_name(shape.style))) {
        return true;
    }
    given.contains("video.subtitles") && (shape.subtitles || shape.footage_only)
}

/// Whether they may start a project of `style` (a subtitled video starts as one too).
pub fn may_start(style: Style, given: Option<&HashSet<String>>) -> bool {
    given.is_none_or(|given| {
        given.contains(&format!("edit.{}", style_name(style))) || given.contains("video.subtitles")
    })
}

/// Whether they may make a full edit of `style` (a script import, a script).
pub fn may_edit(style: Style, given: Option<&HashSet<String>>) -> bool {
    given.is_none_or(|given| given.contains(&format!("edit.{}", style_name(style))))
}

/// Whether they may make a full edit of `style` on a project of `channel`: a channel's edit is theirs once they're
/// given the channel, whatever kinds they hold (as `may_work`); one of no channel goes by the kind (`may_edit`).
pub fn may_edit_on(style: Style, channel: Option<&str>, given: Option<&HashSet<String>>) -> bool {
    if on_channel(channel) {
        return may_channel(channel, given);
    }
    may_edit(style, given)
}

/// Whether they may make full edits of any style.
pub fn edits_any(given: Option<&HashSet<String>>) -> bool {
    given.is_none_or(|given| given.iter().any(|perm| perm.starts_with("edit.")))
}

/// Why a project they can't work on isn't there for them.
pub fn unavailable(shape: Option<&Shape>, given: Option<&HashSet<String>>) -> String {
    // Its channel isn't theirs (never named: they may not know it).
    if let Some(shape) = shape {
        if !may_channel(shape.channel.as_deref(), given) {
            return "This project isn't available to your account: it's for a channel you haven't been given. An admin can give you it at accounts.spheceo.com.".to_owned();
        }
    }
    match shape.and_then(|shape| label(&kind_of(shape))) {
        None => "This project isn't available to your account.".to_owned(),
        Some((said, grant)) => format!(
            "This project isn't available to your account: it's one of the {said}. An admin can give you {grant} at accounts.spheceo.com."
        ),
    }
}

/// Why they can't make a project of this kind (a change that would turn one into it, a new one, an import).
pub fn cant_make(kind: &str) -> String {
    match label(kind) {
        None => "Your account can't make this kind of video: ask an admin at accounts.spheceo.com."
            .to_owned(),
        Some((said, grant)) => format!(
            "Your account can't make {said}: an admin can give you {grant} at accounts.spheceo.com."
        ),
    }
}

/// A change the signed-in person may not make (store.ts `refusalOf`): to a project of a kind they can't work on,
/// or one that turns it into one. `None` when it's fine.
pub fn refusal_of(
    before: &Shape,
    after: &Shape,
    given: Option<&HashSet<String>>,
) -> Option<String> {
    let given = given?;
    if !may_work(before, Some(given)) {
        return Some(unavailable(Some(before), Some(given)));
    }
    if may_work(after, Some(given)) {
        None
    } else {
        Some(cant_make(&kind_of(after)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn perms(list: &[&str]) -> HashSet<String> {
        list.iter().map(|one| (*one).to_owned()).collect()
    }

    fn shape(style: Style, channel: Option<&str>) -> Shape {
        Shape {
            style,
            channel: channel.map(str::to_owned),
            ..Shape::default()
        }
    }

    #[test]
    fn nobody_signed_in_may_do_everything() {
        assert!(may_work(&shape(Style::Courtroom, Some("x")), None));
        assert!(may_start(Style::Shorts, None));
        assert!(refusal_of(&Shape::default(), &Shape::default(), None).is_none());
    }

    #[test]
    fn kinds_and_channels_decide_what_is_theirs() {
        let given = perms(&["edit.bodycam", "channel.ted.label"]);
        assert!(may_work(&shape(Style::Bodycam, None), Some(&given)));
        assert!(!may_work(&shape(Style::Courtroom, None), Some(&given)));
        // A channel given (by its label) is all it takes, whatever its style.
        assert!(may_work(
            &shape(Style::Courtroom, Some("ted")),
            Some(&given)
        ));
        assert!(!may_work(&shape(Style::Bodycam, Some("sam")), Some(&given)));
        assert!(may_start(Style::Bodycam, Some(&given)));
        assert!(!may_start(Style::Courtroom, Some(&given)));
        let subtitler = perms(&["video.subtitles"]);
        let footage = Shape {
            footage_only: true,
            ..shape(Style::Courtroom, None)
        };
        assert!(may_work(&footage, Some(&subtitler)));
        assert!(may_start(Style::Courtroom, Some(&subtitler)));
        // Given a channel and no kinds: its edits take a script, anything of no channel or another channel doesn't.
        let channel_only = perms(&["use", "channel.fear-factory"]);
        assert!(may_edit_on(
            Style::Bodycam,
            Some("fear-factory"),
            Some(&channel_only)
        ));
        assert!(!may_edit_on(Style::Bodycam, None, Some(&channel_only)));
        assert!(!may_edit_on(
            Style::Bodycam,
            Some("other"),
            Some(&channel_only)
        ));
        assert!(!may_edit(Style::Courtroom, Some(&subtitler)));
    }

    #[test]
    fn a_project_being_made_for_a_channel_is_theirs_in_the_moment_between() {
        let given = perms(&["channel.ted"]);
        let empty = Shape {
            footage_only: true,
            ..shape(Style::Courtroom, None)
        };
        assert!(!may_work(&empty, Some(&given)));
        assert!(starting_on("ted", || may_work(&empty, Some(&given))));
        assert!(!starting_on("sam", || may_work(&empty, Some(&given))));
        assert!(!may_work(&empty, Some(&given)));
    }

    #[test]
    fn refusals_say_what_to_ask_for() {
        let given = perms(&["edit.bodycam"]);
        assert_eq!(
            refusal_of(
                &shape(Style::Bodycam, None),
                &shape(Style::Courtroom, None),
                Some(&given)
            )
            .unwrap(),
            "Your account can't make courtroom edits: an admin can give you Courtroom edits at accounts.spheceo.com."
        );
        assert_eq!(
            unavailable(Some(&shape(Style::Bodycam, Some("ted"))), Some(&given)),
            "This project isn't available to your account: it's for a channel you haven't been given. An admin can give you it at accounts.spheceo.com."
        );
        assert_eq!(
            unavailable(Some(&shape(Style::Shorts, None)), Some(&given)),
            "This project isn't available to your account: it's one of the Shorts. An admin can give you Shorts at accounts.spheceo.com."
        );
    }
}
