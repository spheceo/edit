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
//! channel keeps the kinds rule exactly. For a channel with `own.<key>.<type>`,
//! the signed account must also match that project's original creator. This
//! applies to local copies even before the next cloud refresh.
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

impl SignedIn {
    /// A channel grant may be narrowed independently for each type. A display
    /// name, a last editor or an older project without a creator never matches.
    pub fn channel_allows(&self, channel: Option<&str>, kind: &str, sub: Option<&str>) -> bool {
        let Some(channel) = channel.filter(|key| !key.is_empty()) else {
            return true;
        };
        let Some(given) = &self.granted else {
            return true;
        };
        may_channel(Some(channel), Some(given))
            && (!given.contains(&format!("own.{channel}.{kind}"))
                || self
                    .creator
                    .as_ref()
                    .is_some_and(|who| !who.sub.is_empty() && Some(who.sub.as_str()) == sub))
    }

    pub fn sees_edit(&self, shape: &Shape, sub: Option<&str>) -> bool {
        self.can_edit(shape.channel.as_deref(), sub, || {
            may_work(shape, self.granted.as_deref())
        })
    }

    /// Only unassigned edits need classification by footage and subtitles.
    pub(crate) fn can_edit(
        &self,
        channel: Option<&str>,
        sub: Option<&str>,
        legacy: impl FnOnce() -> bool,
    ) -> bool {
        if on_channel(channel) {
            self.channel_allows(channel, "edit", sub)
        } else {
            self.granted.is_none() || legacy()
        }
    }
}

impl Signed {
    /// Keep the grants and account from the same sign-in for the whole check.
    pub fn snapshot(&self) -> SignedIn {
        self.0.read().clone()
    }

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

/// Why a project isn't there for them, and why they can't make one. Neither names its kind or its channel
/// (Sphe, Dec 17: errors "shouldn't show any niche/channel that is outside of someone's permissions").
pub const UNAVAILABLE: &str =
    "This project isn't available to your account: ask an admin at accounts.spheceo.com.";
pub const CANT_MAKE: &str =
    "Your account can't make this edit: ask an admin at accounts.spheceo.com.";

/// A style as projects name it (`bodycam`).
pub fn style_name(style: Style) -> String {
    style.name().to_owned()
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

/// The kinds of idea, each with its own board and capability (`ideas.<workspace>`).
pub const WORKSPACES: [&str; 2] = ["interrogation", "bodycam"];

/// Whether they work on one workspace's ideas (`ideas.<workspace>`).
pub fn may_workspace(workspace: &str, given: Option<&HashSet<String>>) -> bool {
    let name = if workspace.is_empty() {
        "interrogation"
    } else {
        workspace
    };
    given.is_none_or(|given| WORKSPACES.contains(&name) && given.contains(&format!("ideas.{name}")))
}

/// Whether they may work on this idea (or thumbnail): a channel's by the channel alone, any other by its workspace.
pub fn may_idea(workspace: &str, channel: Option<&str>, given: Option<&HashSet<String>>) -> bool {
    if on_channel(channel) {
        may_channel(channel, given)
    } else {
        may_workspace(workspace, given)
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
    style != Style::Shorts
        && given.is_none_or(|given| {
            given.contains(&format!("edit.{}", style_name(style)))
                || given.contains("video.subtitles")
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

/// A change the signed-in person may not make (store.ts `refusalOf`): to a project of a kind they can't work on,
/// or one that turns it into one. `None` when it's fine.
pub fn refusal_of(
    before: &Shape,
    after: &Shape,
    given: Option<&HashSet<String>>,
) -> Option<String> {
    let given = given?;
    if !may_work(before, Some(given)) {
        return Some(UNAVAILABLE.to_owned());
    }
    if may_work(after, Some(given)) {
        None
    } else {
        Some(CANT_MAKE.to_owned())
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
        assert!(!may_start(Style::Shorts, None));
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
    fn a_cached_project_needs_its_original_creator_only_on_the_selected_channel_and_type() {
        let signed = Signed::default();
        let grants = perms(&[
            "channel.ted.label",
            "channel.sam",
            "own.ted.edit",
            "own.sam.script",
            "own.sam.thumbnail",
            "own.ted.idea",
        ]);
        let ted = shape(Style::Bodycam, Some("ted"));
        let sam = shape(Style::Bodycam, Some("sam"));
        for sub in ["a", "b"] {
            signed.set(
                Some(grants.clone()),
                Some(Creator {
                    sub: sub.to_owned(),
                    ..Creator::default()
                }),
            );
            let who = signed.snapshot();
            assert_eq!(who.sees_edit(&ted, Some("a")), sub == "a");
            assert!(!who.sees_edit(&ted, None));
            assert!(who.sees_edit(&sam, Some("other")));
            assert!(who.channel_allows(Some("ted"), "script", None));
            assert_eq!(
                who.channel_allows(Some("sam"), "script", Some("b")),
                sub == "b"
            );
            assert!(!who.channel_allows(Some("sam"), "thumbnail", None));
            assert_eq!(
                who.channel_allows(Some("ted"), "idea", Some("a")),
                sub == "a"
            );
            assert!(!who.channel_allows(Some("other"), "idea", Some(sub)));
        }
        signed.set(Some(grants), None);
        assert!(!signed.snapshot().sees_edit(&ted, None));
        signed.set(None, None);
        assert!(signed.snapshot().sees_edit(&ted, None));
    }

    #[test]
    fn refusals_never_name_a_kind_or_a_channel() {
        let given = perms(&["edit.bodycam"]);
        let refused = refusal_of(
            &shape(Style::Bodycam, None),
            &shape(Style::Courtroom, None),
            Some(&given),
        )
        .unwrap();
        assert_eq!(refused, CANT_MAKE);
        assert_eq!(
            refusal_of(
                &shape(Style::Bodycam, Some("ted")),
                &shape(Style::Bodycam, Some("ted")),
                Some(&given)
            )
            .unwrap(),
            UNAVAILABLE
        );
        for said in [UNAVAILABLE, CANT_MAKE] {
            for named in ["bodycam", "courtroom", "ted", "edits:"] {
                assert!(!said.to_lowercase().contains(named), "{said}");
            }
        }
    }
}
