//! Every change to a project and the patch that takes it back
//! (apps/server/src/changes.ts): who made it (the person, the agent, Edit by
//! itself), what it changed in a line, and what it touched, so any of them
//! can be undone later. Undoing is a new revision, so an undo is undone the
//! same way (that's redo). Kept for a project's last MOST changes in
//! `projects/changes/<id>.jsonl`, a line each, so a restart forgets nothing;
//! the same file the Bun server keeps. In memory a patch stays the text it is
//! in that file, read only to undo: read whole, 303 MB of these files (61
//! projects, Dec 25) held 2.7 GB for as long as the server ran.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::value::{to_raw_value, RawValue};
use serde_json::Value;

use crate::store::{Live, Store};

/// Changes kept a project.
const MOST: usize = 300;
/// What says which kind of project it is and whose channel, and where its footage lives: never changed by an undo.
const IDENTITY: [&str; 3] = ["channel", "removal_held", "local_media"];
/// The origins of `/undo` and `/redo` (a stack, as an editor's ⌘Z and ⇧⌘Z):
/// each takes back the change on top of its side (`stack`).
pub const UNDO_ORIGIN: &str = "undo";
pub const REDO_ORIGIN: &str = "redo";
/// The origin of an undo of chosen changes (`revs`, `back_to`): a change like
/// any other, which `/undo` can take back in turn.
pub const UNDO_CHOSEN_ORIGIN: &str = "undo-changes";

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Change {
    pub rev: u64,
    pub at: u64,
    /// "agent", "person", or Edit's own name for what it did ("effects", "cloud", "undo"…).
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// The clips it really changed or added, and where each of those and each it removed was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clips: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spans: Option<Vec<(i64, i64)>>,
    /// Tracks this change added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracks: Option<Vec<String>>,
    /// What changed, in a line.
    pub what: String,
    /// Takes this change back: a patch, as its JSON.
    undo: Box<RawValue>,
    /// What it changed (the patch's ids and fields).
    pub touched: Vec<String>,
}

impl Change {
    /// The patch that takes this change back.
    fn undo(&self) -> Result<Value, String> {
        serde_json::from_str(self.undo.get())
            .map_err(|error| format!("rev {}'s undo doesn't read: {error}", self.rev))
    }
}

thread_local! {
    /// The agent tool whose save is being made on this thread, and who called it (`as_call`).
    static CALL: std::cell::RefCell<Option<(String, String)>> = const { std::cell::RefCell::new(None) };
}

/// Runs `work` with its saves kept as agent tool `tool`'s, called by `client` (changes.ts reads `agentCalls` and
/// `callers` for this): "agent" with its tool and the client's key.
pub fn as_call<T>(tool: &str, client: &str, work: impl FnOnce() -> T) -> T {
    /// Puts back what was there, even when `work` panics (a worker thread goes on to save for others).
    struct Restore(Option<(String, String)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let before = self.0.take();
            CALL.with(|call| *call.borrow_mut() = before);
        }
    }
    let _restore =
        Restore(CALL.with(|call| call.replace(Some((tool.to_owned(), client.to_owned())))));
    work()
}

/// A clip the person changed by hand, as it was before and after (None: not there).
#[derive(Clone, Debug)]
pub struct HandEdit {
    pub before: Option<edit_core::Clip>,
    pub after: Option<edit_core::Clip>,
    /// By an undo or a redo in the editor, whoever made the change it took back.
    pub undone: bool,
}

/// Whose change `by` names, when it's the person's: Some(false) their own edit, Some(true) an undo or a redo.
fn persons(by: &str) -> Option<bool> {
    match by {
        "person" => Some(false),
        UNDO_ORIGIN | REDO_ORIGIN | UNDO_CHOSEN_ORIGIN => Some(true),
        _ => None,
    }
}

pub struct Changes {
    pub(crate) home: PathBuf,
    dir: PathBuf,
    kept: Mutex<HashMap<String, Vec<Change>>>,
}

impl Changes {
    pub fn new(home: &Path) -> Self {
        Self {
            home: home.to_owned(),
            dir: home.join("projects").join("changes"),
            kept: Mutex::new(HashMap::new()),
        }
    }

    fn file(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.jsonl"))
    }

    /// A project's changes, oldest first (read from disk once).
    pub fn of(&self, id: &str) -> Vec<Change> {
        let mut kept = self.kept.lock();
        self.loaded(&mut kept, id).clone()
    }

    fn loaded<'a>(
        &self,
        kept: &'a mut HashMap<String, Vec<Change>>,
        id: &str,
    ) -> &'a mut Vec<Change> {
        kept.entry(id.to_owned()).or_insert_with(|| {
            let text = std::fs::read_to_string(self.file(id)).unwrap_or_default();
            // A line cut short by a crash is passed over.
            let mut list: Vec<Change> = text
                .lines()
                .filter(|line| !line.trim().is_empty())
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect();
            list.sort_by_key(|change| change.rev);
            let extra = list.len().saturating_sub(MOST);
            list.drain(..extra);
            list
        })
    }

    /// The person's own changes after revision `since` to the clips `pick` takes, oldest first, and the newest
    /// revision looked at: each seen as the project was either side of it, by taking every change after it back from
    /// `now`, so a clip they deleted, moved or lengthened is told from one an agent's re-run replaced since.
    pub fn by_hand(
        &self,
        id: &str,
        now: &edit_core::Project,
        since: u64,
        pick: impl Fn(&edit_core::Clip) -> bool,
    ) -> (u64, Vec<HandEdit>) {
        let mut kept = self.kept.lock();
        let list = self.loaded(&mut kept, id);
        let newest = list.last().map_or(0, |one| one.rev);
        if !list
            .iter()
            .any(|one| one.rev > since && persons(&one.by).is_some())
        {
            return (newest, Vec::new());
        }
        let mut clips: HashMap<String, edit_core::Clip> = now
            .clips
            .iter()
            .map(|clip| (clip.id.clone(), clip.clone()))
            .collect();
        let mut out = Vec::new();
        for change in list.iter().rev().take_while(|one| one.rev > since) {
            let undo = change.undo().unwrap_or_default();
            let Some(undo) = undo.pointer("/lists/clips") else {
                continue;
            };
            let listed = |name: &str| {
                undo.get(name)
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
            };
            let mut touched: std::collections::BTreeMap<String, Option<edit_core::Clip>> =
                std::collections::BTreeMap::new();
            for gone in listed("remove").filter_map(Value::as_str) {
                touched.insert(gone.to_owned(), clips.remove(gone));
            }
            for put in listed("put") {
                let Ok(clip) = edit_core::Clip::deserialize(put) else {
                    continue;
                };
                let after = clips.insert(clip.id.clone(), clip.clone());
                touched.entry(clip.id).or_insert(after);
            }
            let Some(undone) = persons(&change.by) else {
                continue;
            };
            let mut edits: Vec<HandEdit> = touched
                .into_iter()
                .map(|(one, after)| HandEdit {
                    before: clips.get(&one).cloned(),
                    after,
                    undone,
                })
                .filter(|edit| edit.before.iter().chain(&edit.after).any(&pick))
                .collect();
            // Within a change, a line put back comes after the ones taken away (so last here means first below).
            edits.sort_by_key(|edit| edit.before.is_some());
            out.extend(edits);
        }
        out.reverse();
        (newest, out)
    }

    /// Notes the save from `before` to `after` by `origin` (nothing when nothing changed).
    pub fn record(&self, id: &str, before: &Live, after: &Live, origin: &str) {
        let (Ok(old), Ok(new)) = (
            serde_json::to_value(&*before.project),
            serde_json::to_value(&*after.project),
        ) else {
            return;
        };
        let forward = crate::patch::diff(&old, &new);
        if crate::patch::empty(&forward) {
            return;
        }
        let Ok(undo) = to_raw_value(&crate::patch::diff(&new, &old)) else {
            return;
        };
        let (clips, spans) = clips_changed(&old, &forward);
        let tracks = tracks_added(&old, &forward);
        let call = CALL.with(|call| call.borrow().clone());
        let change = Change {
            rev: after.rev,
            at: crate::files::now_ms(),
            // The editor's saves come as its connection ("ui-…"); Edit's own work as a word.
            by: if call.is_some() {
                "agent".to_owned()
            } else if origin.is_empty() || origin.starts_with("ui-") {
                "person".to_owned()
            } else {
                origin.to_owned()
            },
            tool: call.as_ref().map(|(tool, _)| tool.clone()),
            client: call.map(|(_, client)| client),
            clips: (!clips.is_empty() || !spans.is_empty()).then_some(clips),
            spans: None,
            tracks: (!tracks.is_empty()).then_some(tracks),
            what: summary(&forward),
            undo,
            touched: crate::patch::touched(&forward).into_iter().collect(),
        };
        let change = Change {
            spans: change.clips.as_ref().map(|_| spans),
            ..change
        };
        if let Some(undone) = persons(&change.by) {
            let saved = (&*before.project, &*after.project);
            crate::subtitle_fixes::note(self, id, after.rev, saved, undone);
        }
        let mut kept = self.kept.lock();
        let list = self.loaded(&mut kept, id);
        list.push(change.clone());
        let extra = list.len().saturating_sub(MOST);
        list.drain(..extra);
        let written = std::fs::create_dir_all(&self.dir).and_then(|()| {
            // Rewritten now and then to its last MOST, else one line added.
            if list.len() == MOST && after.rev.is_multiple_of(50) {
                let mut text = String::new();
                for one in list.iter() {
                    text.push_str(&serde_json::to_string(one).unwrap_or_default());
                    text.push('\n');
                }
                crate::files::write_atomic(&self.file(id), text.as_bytes())
            } else {
                let mut file = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(self.file(id))?;
                file.write_all(
                    format!("{}\n", serde_json::to_string(&change).unwrap_or_default()).as_bytes(),
                )
            }
        });
        if let Err(error) = written {
            crate::diag::warn("changes", &format!("{id}: keeping a change: {error}"));
        }
    }
}

/// Which changes to undo.
pub enum Undo {
    /// These revisions' changes.
    Revs(Vec<u64>),
    /// Every change after this revision.
    BackTo(u64),
    /// The change on top of the undo stack (made with `UNDO_ORIGIN`).
    Last,
    /// The undo on top of the redo stack (made with `REDO_ORIGIN`).
    Redo,
}

/// The stacks the log implies, oldest first: the changes `/undo` can take
/// back, and the undos `/redo` can (each its undo's revision). An undo takes
/// the top of the first onto the second, a redo the other way, and any other
/// change starts the second afresh, as in an editor.
pub fn stack(list: &[Change]) -> (Vec<u64>, Vec<u64>) {
    let (mut done, mut undone) = (Vec::new(), Vec::new());
    for one in list {
        match one.by.as_str() {
            UNDO_ORIGIN => {
                if done.pop().is_some() {
                    undone.push(one.rev);
                }
            }
            REDO_ORIGIN => {
                if undone.pop().is_some() {
                    done.push(one.rev);
                }
            }
            _ => {
                done.push(one.rev);
                undone.clear();
            }
        }
    }
    (done, undone)
}

/// Undoes changes to project `id` as one new change (by `origin`), and says what it did.
pub fn undo(store: &Store, id: &str, which: Undo, origin: &str) -> Result<String, String> {
    let list = store.changes.of(id);
    let chosen: Vec<Change> = match which {
        Undo::BackTo(back_to) => {
            let chosen: Vec<Change> = list
                .iter()
                .filter(|one| one.rev > back_to)
                .cloned()
                .collect();
            if chosen.is_empty() {
                return Err(format!("nothing changed after rev {back_to}"));
            }
            if let Some(oldest) = list.first() {
                if oldest.rev > back_to + 1 {
                    return Err(format!(
                        "changes before rev {} aren't kept: the furthest back is {}",
                        oldest.rev,
                        oldest.rev - 1
                    ));
                }
            }
            chosen
        }
        Undo::Last | Undo::Redo => {
            let (done, undone) = stack(&list);
            let (top, none) = match which {
                Undo::Redo => (undone.last(), "nothing to redo"),
                _ => (done.last(), "nothing to undo"),
            };
            let top = top.ok_or_else(|| none.to_owned())?;
            list.iter().filter(|one| one.rev == *top).cloned().collect()
        }
        Undo::Revs(revs) => {
            let wanted: HashSet<u64> = revs.into_iter().collect();
            if wanted.is_empty() {
                return Err(
                    "give revs (the changes to undo) or back_to (a revision to go back to)"
                        .to_owned(),
                );
            }
            let chosen: Vec<Change> = list
                .iter()
                .filter(|one| wanted.contains(&one.rev))
                .cloned()
                .collect();
            let mut missing: Vec<u64> = wanted
                .iter()
                .filter(|rev| !chosen.iter().any(|one| one.rev == **rev))
                .copied()
                .collect();
            if !missing.is_empty() {
                missing.sort_unstable();
                let named: Vec<String> = missing.iter().map(u64::to_string).collect();
                return Err(format!(
                    "no change kept at rev {}: edit_history lists them",
                    named.join(", ")
                ));
            }
            chosen
        }
    };
    if chosen.is_empty() {
        return Err("nothing to undo".to_owned());
    }
    // Each against what came after it and stays: undone over a later change to the same thing, that change would be lost.
    let undone: HashSet<u64> = chosen.iter().map(|one| one.rev).collect();
    for one in &chosen {
        let later: Vec<&Change> = list
            .iter()
            .filter(|other| {
                other.rev > one.rev
                    && !undone.contains(&other.rev)
                    && other.touched.iter().any(|name| one.touched.contains(name))
            })
            .collect();
        if let Some(first) = later.first() {
            let revs: Vec<String> = later
                .iter()
                .map(|other| format!("{} ({})", other.rev, other.by))
                .collect();
            let same: Vec<&str> = first
                .touched
                .iter()
                .filter(|name| one.touched.contains(name))
                .take(4)
                .map(String::as_str)
                .collect();
            return Err(format!(
                "rev {} can't be undone alone: rev {} changed the same {} since. Undo those with it, or go back to {}",
                one.rev,
                revs.join(", "),
                same.join(", "),
                one.rev - 1
            ));
        }
    }
    if chosen.iter().all(|one| {
        !one.touched.is_empty()
            && one
                .touched
                .iter()
                .all(|name| IDENTITY.contains(&name.as_str()))
    }) {
        return Err("those changes moved this project onto its channel, which isn't an edit and isn't undone".to_owned());
    }
    let mut newest_first = chosen;
    newest_first.sort_by_key(|one| std::cmp::Reverse(one.rev));
    store.update(id, origin, |project| {
        let now = serde_json::to_value(&*project).map_err(|error| error.to_string())?;
        let mut restored = now.clone();
        for one in &newest_first {
            edit_core::patch::apply(&mut restored, &one.undo()?)?;
        }
        if let (Some(restored), Some(now)) = (restored.as_object_mut(), now.as_object()) {
            for key in IDENTITY {
                match now.get(key) {
                    Some(value) => restored.insert(key.to_owned(), value.clone()),
                    None => restored.remove(key),
                };
            }
        }
        *project = serde_json::from_value(restored)
            .map_err(|error| format!("the undone project doesn't read: {error}"))?;
        Ok(())
    })?;
    let said: Vec<String> = newest_first
        .iter()
        .map(|one| format!("rev {} ({})", one.rev, one.what))
        .collect();
    Ok(format!(
        "Undone: {}. It's one new change: it can be undone too.",
        said.join("; ")
    ))
}

/// A forward patch as a line: what it added, changed and removed.
fn summary(forward: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(lists) = forward.get("lists").and_then(Value::as_object) {
        for (name, list) in lists {
            let put = list
                .get("put")
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice);
            let removed = list
                .get("remove")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let mut bits = Vec::new();
            if !put.is_empty() {
                bits.push(format!("{} added or changed", put.len()));
            }
            if removed > 0 {
                bits.push(format!("{removed} removed"));
            }
            if list.get("order").is_some() && put.is_empty() && removed == 0 {
                bits.push("reordered".to_owned());
            }
            if bits.is_empty() {
                continue;
            }
            let ids = if !put.is_empty() && put.len() <= 3 {
                let ids: Vec<&str> = put
                    .iter()
                    .filter_map(|item| item.get("id").and_then(Value::as_str))
                    .collect();
                format!(" ({})", ids.join(", "))
            } else {
                String::new()
            };
            parts.push(format!("{name}: {}{ids}", bits.join(", ")));
        }
    }
    let mut fields: Vec<String> = forward
        .get("set")
        .and_then(Value::as_object)
        .map(|set| set.keys().cloned().collect())
        .unwrap_or_default();
    fields.extend(
        forward
            .get("unset")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned),
    );
    if !fields.is_empty() {
        parts.push(fields.join(", "));
    }
    if parts.is_empty() {
        "nothing visible".to_owned()
    } else {
        parts.join("; ")
    }
}

fn clip_span(clip: &Value) -> Option<(i64, i64)> {
    let start = clip.get("start")?.as_i64()?;
    let duration = clip.get("duration")?.as_i64()?;
    Some((start, start.saturating_add(duration)))
}

/// The clips a change really changed or added (one only moved along isn't), and the stretches they covered.
fn clips_changed(before: &Value, forward: &Value) -> (Vec<String>, Vec<(i64, i64)>) {
    let Some(list) = forward.get("lists").and_then(|lists| lists.get("clips")) else {
        return (Vec::new(), Vec::new());
    };
    let was: HashMap<&str, &Value> = before
        .get("clips")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|clip| Some((clip.get("id")?.as_str()?, clip)))
        .collect();
    let unmoved = |clip: &Value| {
        let mut clip = clip.clone();
        if let Some(object) = clip.as_object_mut() {
            object.insert("start".to_owned(), Value::from(0));
        }
        clip
    };
    let (mut clips, mut spans) = (Vec::new(), Vec::new());
    for item in list
        .get("put")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        if was.get(id).is_some_and(|old| unmoved(old) == unmoved(item)) {
            continue;
        }
        clips.push(id.to_owned());
        spans.extend(clip_span(item));
    }
    for removed in list
        .get("remove")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        spans.extend(was.get(removed).and_then(|old| clip_span(old)));
    }
    (clips, spans)
}

/// The tracks a forward patch adds.
fn tracks_added(before: &Value, forward: &Value) -> Vec<String> {
    let was: BTreeSet<&str> = before
        .get("tracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|track| track.get("id")?.as_str())
        .collect();
    forward
        .get("lists")
        .and_then(|lists| lists.get("tracks"))
        .and_then(|list| list.get("put"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|track| track.get("id")?.as_str())
        .filter(|id| !was.contains(id))
        .map(str::to_owned)
        .collect()
}
