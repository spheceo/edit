//! What the agent is taught, as last read from Edit's library (agent_library.ts "the agent's skills"): every lesson
//! (`skill:` items, a memory always in mind or a part read when needed), the channels' add-ons (`addon-<name>` items,
//! kept apart and indexed for `crate::addons`), and the effects and sounds by key and name. Read at most every 30 s
//! (a turn's start, a tool that reads what's taught), one read shared by every caller and waited on at most 20 s; a
//! failure keeps what was read before. Until the first read lands what's taught isn't known (`known`), never taken
//! for nothing.
//!
//! What a place's agent knows (`memories`, `skill`) is the global skill, then its channel lane's own items, then its
//! group's (`for_place`, `nearness`): an edit made without a channel knows the global skill alone. A version read is
//! held for an hour (`current`): a saved version never changes, so the cloud is asked only for what isn't held.

use crate::fields::Fields as _;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::json;

use crate::agent_library::{self as library, Item, Version, GLOBAL};
use crate::{addons, diag, App};

/// What's read stays fresh this long.
const FRESH_MS: u64 = 30_000;
/// A failed read is tried again this soon.
const RETRY_MS: u64 = 5_000;
/// How long a turn's start (or a tool) waits on a read; it carries on behind, and the caller goes with what was read.
pub const WAIT: Duration = Duration::from_secs(20);
/// How long a version read is held.
const HELD: Duration = Duration::from_secs(60 * 60);
/// Past this many held, everything held is dropped.
const HELD_MOST: usize = 5_000;

/// One of the agent's lessons: a memory (no note, always in its instructions) or a part (its note says when to read
/// it, and read_skill brings it in).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub text: String,
    pub note: Option<String>,
    /// Its item's key (whose it is).
    pub key: Option<String>,
    /// Its newest version when it was read: a save over a newer one is refused, not lost.
    pub latest: Option<u64>,
}

impl Skill {
    pub fn new(name: &str, text: &str) -> Self {
        Self {
            name: name.to_owned(),
            text: text.to_owned(),
            note: None,
            key: None,
            latest: None,
        }
    }

    /// Its item's key (`skill:<name>` when it was given none).
    pub fn item_key(&self) -> String {
        self.key
            .clone()
            .unwrap_or_else(|| library::skill_key(&self.name))
    }
}

/// Something kept in the library by a key and a name.
pub trait Keyed {
    fn key_of(&self) -> String;
    fn name_of(&self) -> &str;
}

impl Keyed for Skill {
    fn key_of(&self) -> String {
        self.item_key()
    }
    fn name_of(&self) -> &str {
        &self.name
    }
}

impl Keyed for Item {
    fn key_of(&self) -> String {
        self.key.clone()
    }
    fn name_of(&self) -> &str {
        &self.name
    }
}

impl Keyed for (String, String) {
    fn key_of(&self) -> String {
        self.0.clone()
    }
    fn name_of(&self) -> &str {
        &self.1
    }
}

#[derive(Default)]
struct State {
    skills: Vec<Skill>,
    sounds: Option<Vec<Item>>,
    addons: Vec<Skill>,
    /// The effects and sounds, by key and name.
    pieces: Vec<(String, String)>,
    read_at: u64,
    read: bool,
    /// Bumped by each save or put-away: a read begun before one isn't kept as fresh.
    changed: u64,
    /// Items put away here, with the `changed` they were put away at.
    put_away: HashMap<String, u64>,
    reading: Option<tokio::sync::watch::Receiver<bool>>,
    held: HashMap<(String, u64), (Version, Instant)>,
    /// The places this server last set add-ons at (`addons::index`).
    addon_places: HashSet<String>,
}

/// What this server last read of what's taught.
#[derive(Default)]
pub struct Skills {
    state: Mutex<State>,
    /// Immutable metadata keyed by its library file hash.
    pub(crate) audio_meta: Mutex<HashMap<String, crate::library_tools::AudioMeta>>,
}

fn now_ms() -> u64 {
    crate::files::now_ms()
}

/// Whether a name is a channel's add-on's (`addon-<name>`), never a lesson.
pub fn is_addon(name: &str) -> bool {
    name.starts_with(addons::ADDON_PREFIX)
}

/// The removal tools Edit had until Dec 2: a lesson still calling them stays in the cloud and is never read.
const OBSOLETE_REMOVAL_TOOLS: [&str; 3] = ["teach_removal", "start_removal", "check_removal"];

fn old_removal(one: &Skill) -> bool {
    one.name == "removal"
        && (one.text.contains("<removal>")
            || OBSOLETE_REMOVAL_TOOLS.iter().any(|tool| {
                regex::Regex::new(&format!(r"\b{tool}\b"))
                    .is_ok_and(|found| found.is_match(&one.text))
            }))
}

/// Why a lesson can't be kept under `name`, or None: an add-on's name (set only by its own tool).
pub fn reserved_name(name: &str) -> Option<String> {
    is_addon(name).then(|| format!(
        "{name}: names starting {} are the channel's add-ons (Edit's own code it switches on), set only by their own tool, never kept as a lesson. Give the lesson another name.",
        addons::ADDON_PREFIX
    ))
}

/// How near an item is to the places (nearest first): its own place's index, the global skill after them all, None
/// for anything else (a channel's lane starts blank: none of the shared library comes through but the global skill).
pub fn nearness(key: &str, places: &[String]) -> Option<usize> {
    match library::own_place_of(key) {
        Some(own) => places.iter().position(|place| place == own),
        None => (key == library::skill_key(GLOBAL)).then_some(places.len()),
    }
}

/// Of `items`, the one of each name the places use (`nearness`), in their order.
pub fn for_place<T: Keyed + Clone>(items: &[T], places: &[String]) -> Vec<T> {
    let mut best: HashMap<String, (usize, usize)> = HashMap::new();
    for (at, item) in items.iter().enumerate() {
        let Some(near) = nearness(&item.key_of(), places) else {
            continue;
        };
        let name = item.name_of().to_owned();
        match best.get(&name) {
            Some((_, before)) if *before <= near => {}
            _ => {
                best.insert(name, (at, near));
            }
        }
    }
    items
        .iter()
        .enumerate()
        .filter(|(at, item)| {
            best.get(item.name_of())
                .is_some_and(|(chosen, _)| chosen == at)
        })
        .map(|(_, item)| item.clone())
        .collect()
}

/// Where an item comes from, for the places, in a few words.
pub fn origin_of(key: &str, places: &[String]) -> String {
    let own = library::own_place_of(key);
    match own {
        Some(own) if places.first().is_some_and(|first| first == own) => {
            "this channel's own".to_owned()
        }
        Some(own) if places.iter().skip(1).any(|place| place == own) => "its group's".to_owned(),
        Some(own) => match crate::channels::lane_of(own) {
            Some((channel, lane)) => format!("from {channel}'s {lane} style"),
            None => "Edit's shared library".to_owned(),
        },
        None => "Edit's shared library".to_owned(),
    }
}

/// Where a channel's lane is taught, nearest first: its own place, then its group's.
pub fn places_of(channel: &str, lane: &str) -> Vec<String> {
    addons::places_of(channel, lane)
}

/// A project's places (its channel's edit lane, then its group's); empty for one made without a channel.
pub fn places_of_project(project: &edit_core::Project) -> Vec<String> {
    project
        .channel
        .as_deref()
        .filter(|channel| !channel.is_empty())
        .map(|channel| places_of(channel, "edit"))
        .unwrap_or_default()
}

/// Whether the person here may teach (`agent.teach`; an admin, or nobody signed in, is one).
pub fn teacher(app: &App) -> bool {
    crate::channels::teacher(app)
}

/// Whether what's taught is known: read at least once since this server started.
pub fn known(app: &App) -> bool {
    app.skills.state.lock().read
}

/// What a place's agent knows: the global skill, then the place's own by name; never an add-on.
pub fn memories(app: &App, places: &[String]) -> Vec<Skill> {
    let skills: Vec<Skill> = app
        .skills
        .state
        .lock()
        .skills
        .iter()
        .map(|one| Skill {
            key: Some(one.item_key()),
            ..one.clone()
        })
        .collect();
    for_place(&skills, places)
}

/// One skill a place knows, as last read.
pub fn skill(app: &App, name: &str, places: &[String]) -> Option<Skill> {
    memories(app, places)
        .into_iter()
        .find(|one| one.name == name)
}

/// Whether a place has been taught anything of its own: a lesson past the global skill, or an effect or a sound.
pub fn taught_anything(app: &App, places: &[String]) -> bool {
    if memories(app, places).iter().any(|one| one.name != GLOBAL) {
        return true;
    }
    let pieces = app.skills.state.lock().pieces.clone();
    !for_place(&pieces, places).is_empty()
}

/// Reuse the listing fetched alongside the lessons rather than contacting
/// the relay on every audit. Never trust a list after a library change.
pub(crate) fn sounds(app: &App) -> Option<Vec<Item>> {
    let state = app.skills.state.lock();
    if now_ms().saturating_sub(state.read_at) >= FRESH_MS {
        return None;
    }
    state.sounds.clone()
}

/// Every add-on item as last read, whatever its place.
pub fn addon_items(app: &App) -> Vec<Skill> {
    app.skills.state.lock().addons.clone()
}

/// What's taught read again at the next ask (one was just saved or put away).
pub fn forget(app: &App) {
    let mut state = app.skills.state.lock();
    state.read_at = 0;
    state.changed += 1;
}

/// Tests: the skills as given, read now.
pub fn use_for_tests(app: &App, given: Vec<Skill>, pieces: Vec<(String, String)>, known: bool) {
    let mut state = app.skills.state.lock();
    state.skills = given
        .iter()
        .filter(|one| !is_addon(&one.name))
        .cloned()
        .collect();
    state.addons = given
        .into_iter()
        .filter(|one| is_addon(&one.name))
        .collect();
    state.pieces = pieces;
    state.read_at = now_ms();
    state.read = known;
}

/// The version in use of an item just listed (its `current`): held, else asked for once.
pub async fn current(app: &App, item: &Item) -> Result<Option<Version>, String> {
    numbered(app, &item.key, item.current).await
}

/// Version `n` of an item: the one held, else asked for (and held).
pub async fn numbered(app: &App, key: &str, n: u64) -> Result<Option<Version>, String> {
    let id = (key.to_owned(), n);
    {
        let state = app.skills.state.lock();
        if let Some((version, at)) = state.held.get(&id) {
            if at.elapsed() < HELD {
                return Ok(Some(version.clone()));
            }
        }
    }
    let found = library::version(app, key, Some(n)).await?;
    let Some(found) = found else {
        return Ok(None);
    };
    if found.version.files.is_some() || found.version.text.is_some() {
        let mut state = app.skills.state.lock();
        if state.held.len() >= HELD_MOST {
            state.held.clear();
        }
        state
            .held
            .insert(id, (found.version.clone(), Instant::now()));
    }
    Ok(Some(found.version))
}

/// Reads what's taught, at most every 30 s, waiting at most `WAIT`: a failure keeps what was read before.
pub async fn refresh(app: &Arc<App>) {
    if !library::enabled(app) {
        return;
    }
    let mut waiting = {
        let mut state = app.skills.state.lock();
        match &state.reading {
            Some(reading) => reading.clone(),
            None => {
                if now_ms().saturating_sub(state.read_at) < FRESH_MS {
                    return;
                }
                let (done, reading) = tokio::sync::watch::channel(false);
                state.reading = Some(reading.clone());
                tokio::spawn(read(Arc::clone(app), done));
                reading
            }
        }
    };
    let _ = tokio::time::timeout(WAIT, waiting.wait_for(|done| *done)).await;
}

async fn read(app: Arc<App>, done: tokio::sync::watch::Sender<bool>) {
    let mut tries = 0;
    loop {
        tries += 1;
        let asked = app.skills.state.lock().changed;
        let lists = tokio::join!(
            library::list(&app, "skill", false),
            library::list(&app, "template", false),
            library::list(&app, "sound", false)
        );
        let (items, templates, sounds) = match lists {
            (Ok(items), Ok(templates), Ok(sounds)) => (items, templates, sounds),
            (Err(error), _, _) | (_, Err(error), _) | (_, _, Err(error)) => {
                app.skills.state.lock().read_at = now_ms().saturating_sub(FRESH_MS) + RETRY_MS;
                diag::warn(
                    "library",
                    &format!("the agent's skills from the cloud: {error}"),
                );
                break;
            }
        };
        let texts = futures_util::future::join_all(items.iter().map(|item| {
            let app = Arc::clone(&app);
            async move {
                current(&app, item)
                    .await
                    .map(|found| found.and_then(|version| version.text))
            }
        }))
        .await;
        let mut next = Vec::new();
        let mut failed = None;
        for (item, text) in items.iter().zip(texts) {
            let text = match text {
                Ok(text) => text,
                Err(error) => {
                    failed = Some(error);
                    break;
                }
            };
            let gone = app.skills.state.lock().put_away.get(&item.key).copied();
            if gone.is_some_and(|gone| asked < gone) {
                continue;
            }
            if let Some(text) = text.filter(|text| !text.trim().is_empty()) {
                next.push(Skill {
                    name: item.name.clone(),
                    text: text.trim().to_owned(),
                    note: item.note.clone().filter(|note| !note.is_empty()),
                    key: Some(item.key.clone()),
                    latest: Some(item.latest),
                });
            }
        }
        if let Some(error) = failed {
            app.skills.state.lock().read_at = now_ms().saturating_sub(FRESH_MS) + RETRY_MS;
            diag::warn(
                "library",
                &format!("the agent's skills from the cloud: {error}"),
            );
            break;
        }
        next.sort_by(|a, b| {
            (b.name == GLOBAL)
                .cmp(&(a.name == GLOBAL))
                .then_with(|| a.name.cmp(&b.name))
        });
        let unchanged = {
            let mut state = app.skills.state.lock();
            let unchanged = asked == state.changed;
            if unchanged {
                state.pieces = templates
                    .iter()
                    .chain(sounds.iter())
                    .map(|item| (item.key.clone(), item.name.clone()))
                    .collect();
                state.sounds = Some(sounds);
                state.skills = next
                    .iter()
                    .filter(|one| !is_addon(&one.name) && !old_removal(one))
                    .cloned()
                    .collect();
                state.addons = next
                    .iter()
                    .filter(|one| is_addon(&one.name))
                    .cloned()
                    .collect();
                state.read = true;
            }
            if unchanged || tries == 3 {
                state.read_at = if unchanged { now_ms() } else { 0 };
            }
            unchanged
        };
        if unchanged {
            index_addons(&app);
        }
        if unchanged || tries == 3 {
            break;
        }
    }
    app.skills.state.lock().reading = None;
    let _ = done.send(true);
}

/// The add-on items as read, indexed by place then name for `crate::addons` (an unreadable one said once, and set
/// nowhere).
fn index_addons(app: &App) {
    let read = addon_items(app);
    let mut at: HashMap<String, HashMap<String, addons::Item>> = HashMap::new();
    for one in &read {
        let key = one.item_key();
        let name = one
            .name
            .strip_prefix(addons::ADDON_PREFIX)
            .unwrap_or(&one.name);
        if addons::RETIRED.contains(&name) || addons::NOT_YET.contains(&name) {
            continue;
        }
        let place = library::own_place_of(&key);
        let lane = place.and_then(crate::channels::lane_of);
        let parsed = match (addons::built_in(name), place, lane) {
            (None, _, _) => Err("Edit has no add-on of that name".to_owned()),
            (_, None, _) | (_, _, None) => {
                Err("it isn't kept at a channel's or a group's lane".to_owned())
            }
            (Some(own), Some(_), Some((_, lane))) if lane != own.lane => Err(format!(
                "it's the {} lane's, kept in the {lane} lane",
                own.lane
            )),
            (Some(_), Some(_), Some(_)) => addons::parse(name, &one.text),
        };
        match parsed {
            Ok((on, settings)) => {
                if let Some(place) = place {
                    at.entry(place.to_owned()).or_default().insert(
                        name.to_owned(),
                        addons::Item {
                            on,
                            settings,
                            from: "channel",
                            key: key.clone(),
                            latest: one.latest,
                        },
                    );
                }
            }
            Err(error) => diag::warn(
                "addons",
                &format!("{key} is read as nothing, so what it would set doesn't hold: {error}"),
            ),
        }
    }
    let mut state = app.skills.state.lock();
    let mut index = addons::index().write();
    for place in state.addon_places.drain() {
        index.at.remove(&place);
    }
    for (place, items) in at {
        state.addon_places.insert(place.clone());
        index.at.insert(place, items);
    }
}

/// Puts an item away (out of every list unless asked for, its versions kept), or back: out of what agents are told
/// at once.
pub async fn archive(app: &App, key: &str, archived: bool) -> Result<(), String> {
    library::archive(app, key, archived).await?;
    forget(app);
    let mut state = app.skills.state.lock();
    if archived {
        let changed = state.changed;
        state.put_away.insert(key.to_owned(), changed);
        state.skills.retain(|one| one.item_key() != key);
        state.addons.retain(|one| one.item_key() != key);
    } else {
        state.put_away.remove(key);
    }
    Ok(())
}

/// Where a lesson's next version is kept and how it's checked.
#[derive(Clone, Debug, Default)]
pub struct Keeping {
    pub key: Option<String>,
    pub latest: Option<u64>,
    pub source: Option<String>,
}

/// A skill's next version (in use at once): a teacher's. A note makes it a part, read when needed.
pub async fn save_skill(
    app: &App,
    name: &str,
    text: &str,
    reason: &str,
    note: Option<&str>,
    keeping: Keeping,
) -> Result<u64, crate::cloud::ConvexFailure> {
    let key = keeping
        .key
        .clone()
        .unwrap_or_else(|| library::skill_key(name));
    let mut args = json!({ "key": key, "name": name, "text": text, "reason": reason });
    if let Some(fields) = args.as_object_mut() {
        if let Some(note) = note {
            fields.insert("note".into(), json!(note));
        }
        if let Some(latest) = keeping.latest {
            fields.insert("latest".into(), json!(latest));
        }
        if let Some(source) = &keeping.source {
            fields.insert("source".into(), json!(source));
        }
    }
    library::note_project(&mut args);
    let saved = app.cloud.mutation("edit:saveLibraryVersion", &args).await?;
    forget(app);
    Ok(saved.unsigned("n").unwrap_or(0))
}

/// What the agent is told when its save lost to someone else's since it read the lesson.
pub async fn changed_since(app: &App, name: &str, key: &str) -> String {
    forget(app);
    let now = library::version(app, key, None)
        .await
        .ok()
        .flatten()
        .and_then(|found| found.version.text)
        .map(|text| text.trim().to_owned());
    format!(
        "Someone else changed {name} since this conversation read it. As it is now:\n{}\nPut your change into that, keeping theirs, and remember it again.",
        now.unwrap_or_else(|| "(couldn't be read: remember it again in a moment)".to_owned())
    )
}

/// An item's version in use kept again under another key (one channel's brought into another's), its note, brief
/// and category with it.
pub async fn copy_item(app: &App, from: &Item, to_key: &str, reason: &str) -> Result<bool, String> {
    let Some(found) = library::version(app, &from.key, None).await? else {
        return Ok(false);
    };
    let kept = found.version;
    let mut args = json!({
        "key": to_key,
        "name": from.name,
        "reason": reason,
        "from": { "key": from.key, "n": kept.n },
    });
    if let Some(fields) = args.as_object_mut() {
        if let Some(files) = &kept.files {
            fields.insert("files".into(), json!(files));
        }
        if let Some(text) = &kept.text {
            fields.insert("text".into(), json!(text));
        }
        for (field, value) in [
            ("note", &from.note),
            ("brief", &from.brief),
            ("category", &from.category),
        ] {
            if let Some(value) = value {
                fields.insert(field.into(), json!(value));
            }
        }
    }
    library::note_project(&mut args);
    app.cloud
        .mutation("edit:saveLibraryVersion", &args)
        .await
        .map_err(|error| error.message())?;
    forget(app);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(key: &str, name: &str) -> (String, String) {
        (key.to_owned(), name.to_owned())
    }

    #[test]
    fn a_place_uses_its_own_then_its_groups_then_the_global_skill() {
        let places = vec!["c1--edit".to_owned(), "g1--edit".to_owned()];
        let items = vec![
            item("skill:global", "global"),
            item("skill:@g1--edit/cuts", "cuts"),
            item("skill:@c1--edit/cuts", "cuts"),
            item("skill:@c2--edit/music", "music"),
            item("skill:intro", "intro"),
        ];
        let used = for_place(&items, &places);
        assert_eq!(
            used,
            vec![
                item("skill:global", "global"),
                item("skill:@c1--edit/cuts", "cuts")
            ]
        );
        assert_eq!(for_place(&items, &[]), vec![item("skill:global", "global")]);
        assert_eq!(
            origin_of("skill:@c1--edit/cuts", &places),
            "this channel's own"
        );
        assert_eq!(origin_of("skill:@g1--edit/cuts", &places), "its group's");
        assert_eq!(
            origin_of("template:@c2--edit/x", &places),
            "from c2's edit style"
        );
        assert_eq!(origin_of("template:x", &places), "Edit's shared library");
        assert!(reserved_name("addon-transitions").is_some());
        assert!(reserved_name("cuts").is_none());
        assert!(old_removal(&Skill::new(
            "removal",
            "use start_removal first"
        )));
        assert!(!old_removal(&Skill::new("removal", "blur the logo")));
    }
}
