//! The files and projects a person named to their agent on this computer: what mcp/path_guard.rs lets it open beyond the
//! project's own. Chats sync between people and computers, so a chat's text opens nothing. What does is this record,
//! kept here only (`<home>/agent/typed.json`, never synced), and written only when a message is sent from Edit's own
//! window or terminal command on this computer (routes/agent.rs `sent_here`), not one that came through the tunnel,
//! from a bot, from another computer, or from Edit itself.
//!
//! Each record holds the lines of the message with a path in them and the projects it named, the message it was, who
//! was signed in and this computer's id. It counts while all of that still holds: the same person signed in here, and
//! the message still in this project's chat. A new chat drops it; a restart doesn't.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;
use regex::Regex;
use serde::{Deserialize, Serialize};

use super::chat::Queued;
use crate::store::Store;
use crate::App;

/// Messages kept for a project, the newest.
const KEPT: usize = 100;
/// The most of a message kept (characters).
const LINES_MOST: usize = 8_000;
/// A project's name shorter than this is too common a word to count as naming it.
const NAME_LEAST: usize = 4;
/// How the page starts the message it writes itself when a script Doc changed (DocChangesBar.tsx): the Doc's words,
/// not the person's.
const DOC_CHANGED: &str = "The script Doc changed and I pulled it:";

/// What one message named.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Named {
    /// The message as it was sent (`Queued::id`).
    message: String,
    /// The chat's entry for it, once its turn started.
    #[serde(default)]
    entry: Option<String>,
    /// Who was signed in here; `None`, nobody.
    #[serde(default)]
    sub: Option<String>,
    machine: String,
    /// Its lines with a path in them, the person's own words only.
    #[serde(default)]
    pub lines: Vec<String>,
    /// The other projects it named, by id.
    #[serde(default)]
    pub projects: Vec<String>,
}

/// Every project's records.
#[derive(Default)]
pub(crate) struct Typed {
    file: PathBuf,
    all: Mutex<HashMap<String, Vec<Named>>>,
}

impl Typed {
    pub fn open(dir: &Path) -> Self {
        let file = dir.join("typed.json");
        let all = std::fs::read_to_string(&file)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Self {
            file,
            all: Mutex::new(all),
        }
    }

    fn change(
        &self,
        disk: &super::disk::Writer,
        change: impl FnOnce(&mut HashMap<String, Vec<Named>>) -> bool,
    ) {
        let mut all = self.all.lock();
        if change(&mut all) {
            all.retain(|_, own| !own.is_empty());
            disk.write(
                self.file.clone(),
                serde_json::to_string(&*all).unwrap_or_default(),
            );
        }
    }

    fn add(&self, disk: &super::disk::Writer, project: &str, one: Named) {
        self.change(disk, |all| {
            let own = all.entry(project.to_owned()).or_default();
            own.push(one);
            let old = own.len().saturating_sub(KEPT);
            own.drain(..old);
            true
        });
    }

    /// Message `message` is in the chat now, as `entry`.
    pub fn landed(&self, disk: &super::disk::Writer, project: &str, message: &str, entry: &str) {
        self.change(disk, |all| {
            all.get_mut(project)
                .and_then(|own| own.iter_mut().find(|one| one.message == message))
                .map(|one| one.entry = Some(entry.to_owned()))
                .is_some()
        });
    }

    /// The project's chat is gone: so is what was named in it.
    pub fn forget(&self, disk: &super::disk::Writer, project: &str) {
        self.change(disk, |all| all.remove(project).is_some());
    }

    /// What still counts, newest first.
    fn counts(
        &self,
        project: &str,
        machine: &str,
        sub: Option<&str>,
        entries: &HashSet<String>,
    ) -> Vec<Named> {
        self.all
            .lock()
            .get(project)
            .into_iter()
            .flatten()
            .rev()
            .filter(|one| {
                one.machine == machine
                    && one.sub.as_deref() == sub
                    && one.entry.as_ref().is_some_and(|id| entries.contains(id))
            })
            .cloned()
            .collect()
    }
}

/// Keeps what `item` names, sent to project `project`'s chat from this computer by the person signed in here.
pub(super) async fn note(app: &Arc<App>, project: &str, item: &Queued) {
    let words = own_words(&item.text);
    if words.trim().is_empty() {
        return;
    }
    let (from, project, message) = (Arc::clone(app), project.to_owned(), item.id.clone());
    let _ = tokio::task::spawn_blocking(move || {
        let mut left = LINES_MOST;
        let lines: Vec<String> = words
            .lines()
            .filter(|line| crate::mcp::path_guard::names_a_path(line))
            .take_while(|line| {
                let count = line.chars().count();
                let fits = count <= left;
                left = left.saturating_sub(count);
                fits
            })
            .map(str::to_owned)
            .collect();
        let projects = projects_in(&from.store, &project, &words);
        if lines.is_empty() && projects.is_empty() {
            return;
        }
        let one = Named {
            message,
            entry: None,
            sub: from.accounts.person().map(|person| person.sub),
            machine: crate::accounts::machine_id(),
            lines,
            projects,
        };
        from.agent.typed.add(&from.agent.disk, &project, one);
    })
    .await;
}

/// What the person signed in here named in project `project`'s chat, on this computer, newest first.
pub(crate) async fn here(app: &Arc<App>, project: &str) -> Vec<Named> {
    let key = super::project_of(project).to_owned();
    super::ensure_loaded(app, &key).await;
    let entries: HashSet<String> = {
        let mut state = app.agent.state.lock();
        super::chat_mut(&mut state, app, &key)
            .entries
            .iter()
            .filter(|one| one.kind == "user")
            .map(|one| one.id.clone())
            .collect()
    };
    let app = Arc::clone(app);
    tokio::task::spawn_blocking(move || {
        let sub = app.accounts.person().map(|person| person.sub);
        app.agent.typed.counts(
            &key,
            &crate::accounts::machine_id(),
            sub.as_deref(),
            &entries,
        )
    })
    .await
    .unwrap_or_default()
}

/// The other projects `words` name (their id, or their whole name), of those the person may work on.
fn projects_in(store: &Store, project: &str, words: &str) -> Vec<String> {
    let words = words.to_lowercase();
    store
        .visible()
        .into_iter()
        .filter(|one| one.id != project)
        .filter(|one| {
            let name = one.name.trim().to_lowercase();
            named_in(&words, &one.id.to_lowercase())
                || name.chars().count() >= NAME_LEAST && named_in(&words, &name)
        })
        .map(|one| one.id)
        .collect()
}

/// Whether `name` is in `words` whole, not as part of a longer word or id.
fn named_in(words: &str, name: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    !name.is_empty()
        && words.match_indices(name).any(|(at, _)| {
            let before = words.get(..at).and_then(|text| text.chars().next_back());
            let after = words
                .get(at + name.len()..)
                .and_then(|text| text.chars().next());
            !before.is_some_and(part) && !after.is_some_and(part)
        })
}

/// A quote among a message's words, as the composer puts it (chatQuotes.ts `inlineQuote`).
static QUOTE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\[Quoted from [^\n]*?: “[\s\S]*?”\]").ok());

/// A message without what isn't the person's own: all of one Edit or its page wrote or that passes on a guest's review
/// notes, and in any other what's quoted (the composer's quotes, `>` lines) or fenced (pasted output).
fn own_words(text: &str) -> String {
    if text.starts_with("(Edit,")
        || text.starts_with(DOC_CHANGED)
        || text.contains(crate::feedback::UNTRUSTED_OPEN)
    {
        return String::new();
    }
    let Some(quote) = QUOTE.as_ref() else {
        return String::new();
    };
    // The way quotes were put before: whole, in front of the words.
    let text = if text.starts_with("Quoted from ") {
        text.rsplit_once("”\n\n").map_or("", |(_, words)| words)
    } else {
        text
    };
    let text = quote.replace_all(text, " ");
    let mut fence: Option<&str> = None;
    let mut out = String::new();
    for line in text.lines() {
        let start = line.trim_start();
        let mark = ["```", "~~~"]
            .into_iter()
            .find(|mark| start.starts_with(mark));
        match (fence, mark) {
            (Some(open), Some(mark)) if open == mark => fence = None,
            (None, Some(mark)) => fence = Some(mark),
            (None, None) if !start.starts_with('>') => {
                out.push_str(line);
                out.push('\n');
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_persons_own_words_count() {
        for text in [
            "(Edit, automatically) look at /a/b.mp4",
            "(Edit, background) look at /a/b.mp4",
            "The script Doc changed and I pulled it: more\n- Narration rewritten: \"see /a/b.mp4\"",
            "> /a/b.mp4",
            "```\n/a/b.mp4\n```",
            "~~~\n/a/b.mp4\n```\n/a/b.mp4\n~~~",
            "```\n/a/b.mp4",
            "[Quoted from narration 3 (clip c1, characters 0–9): “see\n/a/b.mp4”]",
            "Quoted from the script:\n“see /a/b.mp4”\n\n",
        ] {
            assert!(!own_words(text).contains("/a/b.mp4"), "{text}");
        }
        let guest = format!("notes {} /a/b.mp4", crate::feedback::UNTRUSTED_OPEN);
        assert_eq!(own_words(&guest), "");
        let mixed =
            "use /a/mine.mp4 [Quoted from the title: “/a/b.mp4”] here\n> /a/c.mp4\nand /a/d.mp4";
        let own = own_words(mixed);
        assert!(own.contains("/a/mine.mp4") && own.contains("/a/d.mp4"));
        assert!(!own.contains("/a/b.mp4") && !own.contains("/a/c.mp4"));
        assert!(
            own_words("Quoted from the script:\n“/a/b.mp4”\n\nuse /a/mine.mp4").contains("mine")
        );
    }

    #[test]
    fn a_name_counts_whole() {
        assert!(named_in(
            "the outro from river chase, please",
            "river chase"
        ));
        assert!(!named_in("the riverchase one", "river chase"));
        assert!(!named_in("ab12-x", "ab12"));
        assert!(!named_in("anything", ""));
    }

    #[test]
    fn a_record_counts_here_for_who_typed_it_while_its_message_is_in_the_chat() {
        let dir = tempfile::tempdir().unwrap();
        let disk = super::super::disk::Writer::default();
        let typed = Typed::open(dir.path());
        let one = Named {
            message: "queued-1".into(),
            sub: Some("me".into()),
            machine: "here".into(),
            lines: vec!["/a/b.mp4".into()],
            ..Named::default()
        };
        typed.add(&disk, "p", one);
        let chat = HashSet::from(["user-1".to_owned()]);
        let count = |typed: &Typed, project: &str, machine: &str, sub: Option<&str>| {
            typed.counts(project, machine, sub, &chat).len()
        };
        // Still queued: its turn hasn't started.
        assert_eq!(count(&typed, "p", "here", Some("me")), 0);
        typed.landed(&disk, "p", "queued-1", "user-1");
        assert_eq!(count(&typed, "p", "here", Some("me")), 1);
        // Another project, computer or account, nobody signed in, or a chat without the message.
        assert_eq!(count(&typed, "q", "here", Some("me")), 0);
        assert_eq!(count(&typed, "p", "there", Some("me")), 0);
        assert_eq!(count(&typed, "p", "here", Some("you")), 0);
        assert_eq!(count(&typed, "p", "here", None), 0);
        assert!(typed
            .counts("p", "here", Some("me"), &HashSet::new())
            .is_empty());
        // A restart reads it back; a new chat drops it.
        disk.flush();
        let again = Typed::open(dir.path());
        assert_eq!(count(&again, "p", "here", Some("me")), 1);
        again.forget(&disk, "p");
        assert_eq!(count(&again, "p", "here", Some("me")), 0);
        disk.flush();
        assert_eq!(count(&Typed::open(dir.path()), "p", "here", Some("me")), 0);
    }
}
