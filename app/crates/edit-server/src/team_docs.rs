//! The team's documents (ideas, thumbnails) kept on this computer first, with the cloud's copy kept up to date behind
//! them (team_docs.ts; Sphe, Nov 22: "the ideas section is way more fragile ... compared to any other section"). They
//! lived only in mamagi, through the relay: every page load, every step of a run, every title Claude saved and every
//! lease renewal was a read and a commit there, so any moment the relay couldn't answer was an error on the page or a
//! failed chat. Edits and scripts never had this: they're files here, synced.
//!
//! Now each document is a file here too (`<home>/team-docs/<kind>/`), with the cloud's rev it was last in step with:
//! - A read answers from here. A copy more than a couple of seconds old is asked for again, waited on for half a
//!   second, else answered from here (the page asks again in a moment). Only a document never seen here needs the
//!   cloud to answer.
//! - A change is made here at once, its function kept, and pushed behind it (a commit naming the rev it began from).
//!   Overtaken by another Mac's, it's made again on the newer copy, so neither is lost. One a restart left unpushed
//!   (its function gone) is merged field by field: what changed here over what changed there.
//! - The cloud out of reach, the change waits here and goes up once it's back (asked again at 1 s, 2 s, 5 s ... then
//!   each minute, and at once when the cloud next answers). Refused (a permission), it's undone here and said.
//! - A caller that must know the cloud took it (a run's lease, one Mac at a time) waits for the push, up to
//!   `settle_ms`, and hears a refusal.
//!
//! Everything still ends up in the cloud: what's here is a copy that can be ahead of it, never one kept only here.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use futures_util::future::{BoxFuture, FutureExt, Shared};
use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::oneshot;

use crate::files::{now_ms, write_atomic};
use crate::service::ServiceError;
use crate::{diag, App};

/// A regex compiled once, where it's used: `None` only if the pattern were wrong (never, with the patterns written).
#[macro_export]
macro_rules! re {
    ($pattern:expr) => {{
        static RE: std::sync::LazyLock<Option<regex::Regex>> =
            std::sync::LazyLock::new(|| regex::Regex::new($pattern).ok());
        RE.as_ref()
    }};
}

/// Whether `re` matches `text`.
pub fn matches(re: Option<&regex::Regex>, text: &str) -> bool {
    re.is_some_and(|re| re.is_match(text))
}

/// `text` with every match of `re` replaced (`$1` names a group).
pub fn replaced(re: Option<&regex::Regex>, text: &str, with: &str) -> String {
    re.map_or_else(
        || text.to_owned(),
        |re| re.replace_all(text, with).into_owned(),
    )
}

/// Why a document's read or change failed.
#[derive(Clone, Debug)]
pub enum Failure {
    /// Not in the cloud (never was, or deleted): its words ("This idea was deleted.").
    Missing(String),
    /// A commit another one overtook.
    Conflict(String),
    /// The relay's own failure: out of reach, timed out, or refused with a status.
    Service {
        message: String,
        status: Option<u16>,
    },
    /// Anything else, in words (a change's own refusal, the cloud's error).
    Said(String),
}

impl Failure {
    pub fn message(&self) -> String {
        match self {
            Self::Missing(message) | Self::Conflict(message) | Self::Said(message) => {
                message.clone()
            }
            Self::Service { message, .. } => message.clone(),
        }
    }

    /// A refusal asking again won't change (a permission, a bad request), as opposed to the cloud out of reach,
    /// busy or a sign-in being renewed.
    fn refused(&self) -> bool {
        matches!(self, Self::Service { status: Some(status), .. }
            if (400..500).contains(status) && ![401, 408, 425, 429].contains(status))
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl From<ServiceError> for Failure {
    fn from(error: ServiceError) -> Self {
        let status = match &error {
            ServiceError::Refused { status, .. } => Some(*status),
            _ => None,
        };
        Self::Service {
            message: error.message().to_owned(),
            status,
        }
    }
}

/// A document: its id, and its time of change set as it's made.
pub trait Doc: Clone + Serialize + DeserializeOwned + Send + Sync + 'static {
    const PROJECT_TYPE: &'static str;
    fn channel(&self) -> Option<&str>;
    fn id(&self) -> &str;
    fn set_updated_at(&mut self, at: i64);
}

/// A stored document's creator is the relay's stamp, separate from the
/// editable display name in its body. Keep it with offline copies as well.
pub struct Fetched<T> {
    body: T,
    rev: i64,
    creator_sub: Option<String>,
}

impl<T> Fetched<T> {
    pub fn new(body: T, row: &Value) -> Self {
        Self {
            body,
            rev: row_rev(row),
            creator_sub: row
                .pointer("/createdBy/sub")
                .and_then(Value::as_str)
                .map(str::to_owned),
        }
    }
}

/// How one kind of document is read and written in the cloud, and listed. Rows are the cloud's list's (`id`, `rev`,
/// `updatedAt` and the rest as they are).
pub trait Spec: Send + Sync + 'static {
    type Doc: Doc;
    /// Its folder here and its area in the log.
    const KIND: &'static str;
    fn fetch(
        &self,
        app: &Arc<App>,
        id: &str,
    ) -> impl Future<Output = Result<Option<Fetched<Self::Doc>>, Failure>> + Send;
    fn list(&self, app: &Arc<App>) -> impl Future<Output = Result<Vec<Value>, Failure>> + Send;
    /// Commits `body` as the next rev after `base_rev`: the new rev, or `Failure::Conflict` when overtaken.
    fn commit(
        &self,
        app: &Arc<App>,
        body: &Self::Doc,
        base_rev: i64,
        by: &str,
    ) -> impl Future<Output = Result<i64, Failure>> + Send;
    fn remove(
        &self,
        app: &Arc<App>,
        id: &str,
        by: &str,
    ) -> impl Future<Output = Result<(), Failure>> + Send;
    /// What's said of a document that's gone.
    fn missing(&self) -> Failure;
    /// Its row in the list from the copy here, ahead of the cloud's list (`old`: the list's row, when it has one).
    fn row_of(&self, body: &Self::Doc, rev: i64, by: &str, old: Option<&Value>) -> Value;
}

/// Waits (tests shorten the retries and settle every change).
#[derive(Clone, Debug)]
pub struct Timing {
    /// A copy older than this is asked for again on a read.
    pub fresh_ms: u64,
    /// How long a read waits on that ask before answering from here.
    pub peek_ms: u64,
    /// How long a change waits for the cloud to take it, unless its caller says.
    pub settle_ms: u64,
    /// The pauses before asking the cloud again while it can't be reached.
    pub retry_ms: Vec<u64>,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            fresh_ms: 2_000,
            peek_ms: 500,
            settle_ms: 0,
            retry_ms: vec![1_000, 2_000, 5_000, 10_000, 30_000, 60_000],
        }
    }
}

/// A change's function: makes it on a copy (`Ok(false)`: nothing to change), or refuses it.
pub type ChangeFn<T> = Arc<dyn Fn(&mut T) -> Result<bool, Failure> + Send + Sync>;

struct Change<T> {
    seq: u64,
    change: ChangeFn<T>,
    done: Option<oneshot::Sender<Result<(), Failure>>>,
}

/// What's kept on disk for a document.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Kept<T> {
    body: T,
    creator_sub: Option<String>,
    /// The cloud's rev this copy began from (0: made here, not yet up).
    rev: i64,
    /// The cloud's copy at `rev`, kept while changes wait (what a merge after a restart starts from).
    base: Option<T>,
    /// Changes here the cloud hasn't got.
    waiting: bool,
    /// Who made the last of them.
    by: String,
    synced_at: i64,
}

struct Held<T> {
    body: T,
    creator_sub: Option<String>,
    rev: i64,
    base: Option<T>,
    waiting: bool,
    by: String,
    synced_at: i64,
    changes: Vec<Change<T>>,
    /// Every waiting change's function is here (not after a restart: then a merge).
    replayable: bool,
    pushing: bool,
    attempt: usize,
    conflicts: u32,
    timer: Option<u64>,
    /// This copy's own number: another one under the same id (dropped and fetched again) is another.
    generation: u64,
    /// Counts the body's changes, so a push knows whether what it sent is still all there is.
    edits: u64,
}

type Asked = Shared<BoxFuture<'static, Result<(), Failure>>>;

struct State<T> {
    docs: HashMap<String, Held<T>>,
    rows: Option<Vec<Value>>,
    listed_at: i64,
    listing: Option<Asked>,
    fetching: HashMap<String, Asked>,
    dir: Option<PathBuf>,
    seq: u64,
    generation: u64,
    timers: u64,
    quiet_until: i64,
    /// Documents with a change the cloud refused after its caller had gone on, for their page to say.
    undone: HashSet<String>,
}

const LIST: &str = "_list.json";

pub fn now() -> i64 {
    i64::try_from(now_ms()).unwrap_or(i64::MAX)
}

/// The team's documents of one kind, kept here first.
pub struct TeamDocs<S: Spec> {
    spec: S,
    app: Mutex<Weak<App>>,
    state: Mutex<State<S::Doc>>,
    timing: Mutex<Timing>,
}

impl<S: Spec> TeamDocs<S> {
    pub fn new(spec: S) -> Self {
        Self {
            spec,
            app: Mutex::new(Weak::new()),
            state: Mutex::new(State {
                docs: HashMap::new(),
                rows: None,
                listed_at: 0,
                listing: None,
                fetching: HashMap::new(),
                dir: None,
                seq: 0,
                generation: 0,
                timers: 0,
                quiet_until: 0,
                undone: HashSet::new(),
            }),
            timing: Mutex::new(Timing::default()),
        }
    }

    pub fn spec(&self) -> &S {
        &self.spec
    }

    /// Tests: shorter waits.
    pub fn set_timing(&self, timing: Timing) {
        *self.timing.lock() = timing;
    }

    pub fn timing(&self) -> Timing {
        self.timing.lock().clone()
    }

    fn app(&self) -> Result<Arc<App>, Failure> {
        self.app
            .lock()
            .upgrade()
            .ok_or_else(|| Failure::Said("Edit is stopping".to_owned()))
    }

    /// Keeps the copies in `home` (none: in memory only), and pushes what a restart left waiting.
    pub fn use_home(self: &Arc<Self>, home: Option<&Path>, app: &Arc<App>) {
        self.forget();
        *self.app.lock() = Arc::downgrade(app);
        let Some(home) = home else { return };
        let dir = home.join("team-docs").join(S::KIND);
        if let Err(error) = std::fs::create_dir_all(&dir) {
            diag::warn(
                S::KIND,
                &format!("couldn't make the folder for the copies here: {error}"),
            );
            return;
        }
        let rows = std::fs::read(dir.join(LIST))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|kept| kept.get("rows").and_then(Value::as_array).cloned());
        let mut ids = Vec::new();
        {
            let mut state = self.state.lock();
            state.dir = Some(dir.clone());
            state.rows = rows;
            for name in files(&dir) {
                let Some(held) = load_file(&mut state, &dir.join(&name)) else {
                    continue;
                };
                if !held.waiting {
                    continue;
                }
                ids.push(held.body.id().to_owned());
                state.docs.insert(held.body.id().to_owned(), held);
            }
        }
        if !ids.is_empty() {
            diag::info(
                S::KIND,
                &format!(
                    "{} change(s) made here before Edit stopped going up to the cloud",
                    ids.len()
                ),
            );
        }
        for id in ids {
            self.push(&id);
        }
    }

    /// Whether a change made here was undone since this was last asked.
    pub fn take_undone(&self, id: &str) -> bool {
        self.state.lock().undone.remove(id)
    }

    /// Lets go of every copy in memory (tests; a new home).
    pub fn forget(&self) {
        let mut state = self.state.lock();
        state.undone.clear();
        state.docs.clear();
        state.fetching.clear();
        state.rows = None;
        state.listed_at = 0;
        state.listing = None;
        state.dir = None;
    }

    /// How many documents have changes still on their way to the cloud.
    pub fn waiting(&self) -> usize {
        self.state
            .lock()
            .docs
            .values()
            .filter(|held| held.waiting)
            .count()
    }

    /// Resolves once nothing made here is still going up, or the cloud can't be reached for it (tests).
    pub async fn settled(&self) {
        for _ in 0..500 {
            {
                let state = self.state.lock();
                let quiet = state
                    .docs
                    .values()
                    .all(|held| !held.pushing && (!held.waiting || held.timer.is_some()));
                if quiet && state.fetching.is_empty() && state.listing.is_none() {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Every document's row, newest change first: the cloud's list with what's here ahead of it.
    pub async fn list(self: &Arc<Self>) -> Result<Vec<Value>, Failure> {
        let (have_rows, listed_at) = {
            let state = self.state.lock();
            (state.rows.is_some(), state.listed_at)
        };
        let timing = self.timing();
        if !have_rows {
            if let Err(error) = self.refresh_list().await {
                // No list kept here yet and the cloud out of reach: the copies here are the list. None at all is
                // still a failure, never an empty list that reads as everything gone.
                let mut state = self.state.lock();
                if let Some(dir) = state.dir.clone() {
                    for name in files(&dir) {
                        if let Some(held) = load_file(&mut state, &dir.join(&name)) {
                            let id = held.body.id().to_owned();
                            state.docs.entry(id).or_insert(held);
                        }
                    }
                }
                if state.docs.is_empty() {
                    return Err(error);
                }
                drop(state);
                self.quiet("the list", &error);
            }
        } else if now() - listed_at > i64::try_from(timing.fresh_ms).unwrap_or(i64::MAX) {
            let asked = self.refresh_list();
            if let Ok(Err(error)) =
                tokio::time::timeout(Duration::from_millis(timing.peek_ms), asked).await
            {
                self.quiet("the list", &error);
            }
        }
        let who = self.app()?.store.signed.snapshot();
        let state = self.state.lock();
        let mut out: Vec<Value> = state.rows.clone().unwrap_or_default();
        for (id, held) in &state.docs {
            let at = out.iter().position(|row| row_id(row) == Some(id.as_str()));
            let old = at.and_then(|at| out.get(at));
            let newer = match old {
                None => true,
                Some(old) => held.waiting || held.rev > row_rev(old),
            };
            if newer {
                let row = self.spec.row_of(&held.body, held.rev, &held.by, old);
                match at.and_then(|at| out.get_mut(at)) {
                    Some(slot) => *slot = row,
                    None => out.push(row),
                }
            }
        }
        out.retain(|row| {
            let sub = row
                .pointer("/createdBy/sub")
                .and_then(Value::as_str)
                .or_else(|| state.docs.get(row_id(row)?)?.creator_sub.as_deref());
            who.channel_allows(
                row.pointer("/summary/channel").and_then(Value::as_str),
                S::Doc::PROJECT_TYPE,
                sub,
            )
        });
        out.sort_by_key(|row| std::cmp::Reverse(row_updated(row)));
        Ok(out)
    }

    /// One document and the cloud rev its copy here began from, or None when it's gone.
    pub async fn get(self: &Arc<Self>, id: &str) -> Result<Option<(S::Doc, i64)>, Failure> {
        let timing = self.timing();
        match self.load(id) {
            None => self.refresh(id).await?,
            Some(synced_at)
                if now() - synced_at > i64::try_from(timing.fresh_ms).unwrap_or(i64::MAX) =>
            {
                let asked = self.refresh(id);
                if let Ok(Err(error)) =
                    tokio::time::timeout(Duration::from_millis(timing.peek_ms), asked).await
                {
                    self.quiet(id, &error);
                }
            }
            Some(_) => {}
        }
        self.out(id)
    }

    /// Changes a document here (`change` may answer false: nothing to change, and may refuse), then pushes it.
    /// Waits `settle_ms` for the cloud to take it (a refusal, or the change failing on a newer copy, returned);
    /// beyond that, or with the cloud out of reach, it goes up behind.
    pub async fn change(
        self: &Arc<Self>,
        id: &str,
        by: &str,
        change: ChangeFn<S::Doc>,
        settle_ms: Option<u64>,
    ) -> Result<(S::Doc, i64), Failure> {
        if self.load(id).is_none() {
            self.refresh(id).await?;
        }
        let settle_ms = settle_ms.unwrap_or_else(|| self.timing().settle_ms);
        let waiting = {
            let state = self.state.lock();
            match state.docs.get(id) {
                None => return Err(self.spec.missing()),
                Some(held) => held.waiting,
            }
        };
        // One that waits on the cloud (a lease) is decided on its newest copy when the cloud answers in time, not on
        // one that may be a few seconds old: it could still show another Mac's run that has ended.
        if settle_ms > 0 && !waiting {
            let _ = tokio::time::timeout(Duration::from_millis(settle_ms), self.refresh(id)).await;
            if !self.state.lock().docs.contains_key(id) {
                return Err(self.spec.missing());
            }
        }
        let who = self.app()?.store.signed.snapshot();
        let (seq, settled) = {
            let mut state = self.state.lock();
            let Some(held) = state.docs.get(id) else {
                return Err(self.spec.missing());
            };
            if !who.channel_allows(
                held.body.channel(),
                S::Doc::PROJECT_TYPE,
                held.creator_sub.as_deref(),
            ) {
                return Err(self.spec.missing());
            }
            let mut next = held.body.clone();
            if !change(&mut next)? {
                return Ok((held.body.clone(), held.rev));
            }
            if !who.channel_allows(
                next.channel(),
                S::Doc::PROJECT_TYPE,
                held.creator_sub.as_deref(),
            ) {
                return Err(self.spec.missing());
            }
            next.set_updated_at(now());
            let (sender, receiver) = if settle_ms > 0 {
                let (sender, receiver) = oneshot::channel();
                (Some(sender), Some(receiver))
            } else {
                (None, None)
            };
            let seq = take(&mut state, id, next, by, change, sender);
            (seq, receiver)
        };
        self.push(id);
        if let Some(settled) = settled {
            if let Ok(Ok(Err(error))) =
                tokio::time::timeout(Duration::from_millis(settle_ms), settled).await
            {
                return Err(error);
            }
            let mut state = self.state.lock();
            if let Some(held) = state.docs.get_mut(id) {
                for one in &mut held.changes {
                    if one.seq == seq {
                        one.done = None;
                    }
                }
            }
        }
        self.out(id)?.ok_or_else(|| self.spec.missing())
    }

    /// A new document, made here and pushed behind (waiting `settle_ms`, as a change does).
    pub async fn create(
        self: &Arc<Self>,
        body: S::Doc,
        by: &str,
        settle_ms: Option<u64>,
    ) -> Result<(S::Doc, i64), Failure> {
        let creator_sub = self.app()?.store.signed.creator().map(|by| by.sub);
        let mut made = body;
        made.set_updated_at(now());
        let id = made.id().to_owned();
        let settle_ms = settle_ms.unwrap_or_else(|| self.timing().settle_ms);
        let (seq, settled) = {
            let mut state = self.state.lock();
            state.generation += 1;
            let generation = state.generation;
            state.docs.insert(
                id.clone(),
                Held {
                    body: made.clone(),
                    creator_sub,
                    rev: 0,
                    base: None,
                    waiting: false,
                    by: by.to_owned(),
                    synced_at: now(),
                    changes: Vec::new(),
                    replayable: true,
                    pushing: false,
                    attempt: 0,
                    conflicts: 0,
                    timer: None,
                    generation,
                    edits: 0,
                },
            );
            // Made again whole on a copy the cloud already has under its id (never, with ids as made).
            let whole = made.clone();
            let again: ChangeFn<S::Doc> = Arc::new(move |fresh: &mut S::Doc| {
                *fresh = whole.clone();
                Ok(true)
            });
            let (sender, receiver) = if settle_ms > 0 {
                let (sender, receiver) = oneshot::channel();
                (Some(sender), Some(receiver))
            } else {
                (None, None)
            };
            let seq = take(&mut state, &id, made, by, again, sender);
            (seq, receiver)
        };
        self.push(&id);
        if let Some(settled) = settled {
            if let Ok(Ok(Err(error))) =
                tokio::time::timeout(Duration::from_millis(settle_ms), settled).await
            {
                return Err(error);
            }
            let mut state = self.state.lock();
            if let Some(held) = state.docs.get_mut(&id) {
                for one in &mut held.changes {
                    if one.seq == seq {
                        one.done = None;
                    }
                }
            }
        }
        self.out(&id)?.ok_or_else(|| self.spec.missing())
    }

    /// Commits exactly `body` at `base_rev` in the cloud (no copy here first), and keeps it here: the new rev.
    pub async fn commit(
        self: &Arc<Self>,
        body: &S::Doc,
        base_rev: i64,
        by: &str,
    ) -> Result<i64, Failure> {
        let app = self.app()?;
        let rev = self.spec.commit(&app, body, base_rev, by).await?;
        let id = body.id().to_owned();
        self.load(&id);
        let waiting = self
            .state
            .lock()
            .docs
            .get(&id)
            .is_some_and(|held| held.waiting);
        if waiting {
            // Changes here wait on an older copy: made again on this one when they next go up.
            self.push(&id);
            return Ok(rev);
        }
        let mut kept = body.clone();
        kept.set_updated_at(now());
        let mut state = self.state.lock();
        state.generation += 1;
        let creator_sub = if base_rev == 0 {
            app.store.signed.creator().map(|by| by.sub)
        } else {
            state
                .docs
                .get(&id)
                .and_then(|held| held.creator_sub.clone())
        };
        let held = Held {
            body: kept,
            creator_sub,
            rev,
            base: None,
            waiting: false,
            by: by.to_owned(),
            synced_at: now(),
            changes: Vec::new(),
            replayable: true,
            pushing: false,
            attempt: 0,
            conflicts: 0,
            timer: None,
            generation: state.generation,
            edits: 0,
        };
        save(state.dir.as_deref(), &held);
        state.docs.insert(id, held);
        Ok(rev)
    }

    /// Deletes a document in the cloud (it has to answer), then here.
    pub async fn remove(self: &Arc<Self>, id: &str, by: &str) -> Result<(), Failure> {
        let app = self.app()?;
        match self.spec.remove(&app, id, by).await {
            Ok(()) | Err(Failure::Missing(_)) => {}
            Err(error) => return Err(error),
        }
        self.drop_doc(id, None);
        Ok(())
    }

    // -----------------------------------------------------------------------------------------------------------

    fn out(&self, id: &str) -> Result<Option<(S::Doc, i64)>, Failure> {
        let who = self.app()?.store.signed.snapshot();
        let state = self.state.lock();
        Ok(state
            .docs
            .get(id)
            .filter(|held| {
                who.channel_allows(
                    held.body.channel(),
                    S::Doc::PROJECT_TYPE,
                    held.creator_sub.as_deref(),
                )
            })
            .map(|held| (held.body.clone(), held.rev)))
    }

    /// Says a read that failed (the copy here answered), at most once a minute.
    fn quiet(&self, what: &str, error: &Failure) {
        {
            let mut state = self.state.lock();
            if now() < state.quiet_until {
                return;
            }
            state.quiet_until = now() + 60_000;
        }
        diag::info(
            S::KIND,
            &format!(
                "{what}: answered from the copy here, as the cloud couldn't be asked ({error})"
            ),
        );
    }

    /// The copy here, read from the disk when it isn't in memory: its sync time, or None.
    fn load(&self, id: &str) -> Option<i64> {
        let mut state = self.state.lock();
        if let Some(held) = state.docs.get(id) {
            return Some(held.synced_at);
        }
        let dir = state.dir.clone()?;
        let held = load_file(&mut state, &dir.join(file_name(id)))?;
        if held.body.id() != id {
            return None;
        }
        let synced_at = held.synced_at;
        state.docs.insert(id.to_owned(), held);
        Some(synced_at)
    }

    /// Lets go of a document here (deleted, in the cloud or by a refusal of what was made here); its waiting
    /// callers told.
    fn drop_doc(&self, id: &str, error: Option<Failure>) {
        let mut state = self.state.lock();
        if let Some(held) = state.docs.remove(id) {
            for change in held.changes {
                if let Some(done) = change.done {
                    let _ = done.send(Err(error.clone().unwrap_or_else(|| self.spec.missing())));
                }
            }
        }
        if let Some(rows) = &mut state.rows {
            rows.retain(|row| row_id(row) != Some(id));
        }
        if let Some(dir) = &state.dir {
            let _ = std::fs::remove_file(dir.join(file_name(id)));
        }
    }

    /// Asks the cloud for a document (one ask at a time each) and brings the copy here up to it.
    fn refresh(self: &Arc<Self>, id: &str) -> Asked {
        let mut state = self.state.lock();
        if let Some(going) = state.fetching.get(id) {
            return going.clone();
        }
        let this = Arc::clone(self);
        let key = id.to_owned();
        let task = tokio::spawn(async move {
            let found = this.fetched(&key).await;
            this.state.lock().fetching.remove(&key);
            found
        });
        let asked = async move {
            task.await
                .unwrap_or_else(|error| Err(Failure::Said(format!("asking the cloud: {error}"))))
        }
        .boxed()
        .shared();
        state.fetching.insert(id.to_owned(), asked.clone());
        asked
    }

    async fn fetched(self: &Arc<Self>, id: &str) -> Result<(), Failure> {
        let app = self.app()?;
        let found = self.spec.fetch(&app, id).await?;
        self.answered();
        self.load(id);
        let mut push = false;
        let mut gone = false;
        {
            let mut state = self.state.lock();
            let dir = state.dir.clone();
            match (found, state.docs.get_mut(id)) {
                (None, Some(held)) => gone = !held.waiting,
                (None, None) => {}
                (
                    Some(Fetched {
                        body,
                        rev,
                        creator_sub,
                    }),
                    None,
                ) => {
                    state.generation += 1;
                    let held = Held {
                        body,
                        creator_sub,
                        rev,
                        base: None,
                        waiting: false,
                        by: String::new(),
                        synced_at: now(),
                        changes: Vec::new(),
                        replayable: true,
                        pushing: false,
                        attempt: 0,
                        conflicts: 0,
                        timer: None,
                        generation: state.generation,
                        edits: 0,
                    };
                    save(dir.as_deref(), &held);
                    state.docs.insert(id.to_owned(), held);
                }
                (
                    Some(Fetched {
                        body,
                        rev,
                        creator_sub,
                    }),
                    Some(held),
                ) => {
                    held.synced_at = now();
                    if rev >= held.rev && creator_sub != held.creator_sub {
                        held.creator_sub = creator_sub;
                        save(dir.as_deref(), held);
                    }
                    if held.waiting {
                        // Newer there while changes wait here: they're made again on it as they go up.
                        push = rev > held.rev;
                    } else if rev > held.rev {
                        // Only a newer rev: an answer asked for before this copy's own push landed is older than it.
                        held.body = body;
                        held.rev = rev;
                        held.edits += 1;
                        save(dir.as_deref(), held);
                    }
                }
            }
        }
        if gone {
            self.drop_doc(id, None);
        }
        if push {
            self.push(id);
        }
        Ok(())
    }

    fn refresh_list(self: &Arc<Self>) -> Asked {
        let mut state = self.state.lock();
        if let Some(going) = &state.listing {
            return going.clone();
        }
        let this = Arc::clone(self);
        let task = tokio::spawn(async move {
            let done = this.listed().await;
            this.state.lock().listing = None;
            done
        });
        let asked = async move {
            task.await
                .unwrap_or_else(|error| Err(Failure::Said(format!("asking the cloud: {error}"))))
        }
        .boxed()
        .shared();
        state.listing = Some(asked.clone());
        asked
    }

    async fn listed(self: &Arc<Self>) -> Result<(), Failure> {
        let asked_at = now();
        let app = self.app()?;
        let rows = self.spec.list(&app).await?;
        self.answered();
        let gone: Vec<String> = {
            let mut state = self.state.lock();
            let listed: HashSet<String> = rows
                .iter()
                .filter_map(|row| row_id(row).map(str::to_owned))
                .collect();
            state.rows = Some(rows);
            state.listed_at = now();
            if let (Some(dir), Some(rows)) = (&state.dir, &state.rows) {
                if let Err(error) = write_atomic(
                    &dir.join(LIST),
                    serde_json::json!({ "rows": rows }).to_string().as_bytes(),
                ) {
                    diag::warn(S::KIND, &format!("couldn't keep the list here: {error}"));
                }
            }
            // Gone from the cloud: the copies here that were in step with it before this list was asked for.
            let gone: Vec<String> = state
                .docs
                .iter()
                .filter(|(id, held)| {
                    !listed.contains(*id) && !held.waiting && held.synced_at < asked_at
                })
                .map(|(id, _)| id.clone())
                .collect();
            if let Some(dir) = state.dir.clone() {
                for name in files(&dir) {
                    let id = decode(name.strip_suffix(".json").unwrap_or(&name));
                    if !listed.contains(&id) && !state.docs.contains_key(&id) {
                        let _ = std::fs::remove_file(dir.join(&name));
                    }
                }
            }
            gone
        };
        for id in gone {
            self.drop_doc(&id, None);
        }
        Ok(())
    }

    /// The cloud answered: what waits for it to come back goes now.
    fn answered(self: &Arc<Self>) {
        let ids: Vec<String> = self
            .state
            .lock()
            .docs
            .iter()
            .filter(|(_, held)| held.waiting && held.timer.is_some())
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            self.push(&id);
        }
    }

    fn push(self: &Arc<Self>, id: &str) {
        let generation = {
            let mut state = self.state.lock();
            let Some(held) = state.docs.get_mut(id) else {
                return;
            };
            if held.pushing || !held.waiting {
                return;
            }
            held.timer = None;
            held.pushing = true;
            held.generation
        };
        let this = Arc::clone(self);
        let id = id.to_owned();
        tokio::spawn(async move {
            this.pushing(&id, generation).await;
            let mut state = this.state.lock();
            if let Some(held) = state.docs.get_mut(&id) {
                if held.generation == generation {
                    held.pushing = false;
                }
            }
        });
    }

    async fn pushing(self: &Arc<Self>, id: &str, generation: u64) {
        let Ok(app) = self.app() else { return };
        loop {
            let (sent, base_rev, by, up_to, edits) = {
                let state = self.state.lock();
                let Some(held) = state
                    .docs
                    .get(id)
                    .filter(|held| held.generation == generation)
                else {
                    return;
                };
                if !held.waiting {
                    return;
                }
                (
                    held.body.clone(),
                    held.rev,
                    held.by.clone(),
                    state.seq,
                    held.edits,
                )
            };
            match self.spec.commit(&app, &sent, base_rev, &by).await {
                Ok(rev) => {
                    let done = {
                        let mut state = self.state.lock();
                        let dir = state.dir.clone();
                        let Some(held) = state
                            .docs
                            .get_mut(id)
                            .filter(|held| held.generation == generation)
                        else {
                            return;
                        };
                        held.rev = rev;
                        held.synced_at = now();
                        held.attempt = 0;
                        held.conflicts = 0;
                        let (done, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut held.changes)
                            .into_iter()
                            .partition(|change| change.seq <= up_to);
                        held.changes = rest;
                        if held.edits == edits {
                            held.waiting = false;
                            held.base = None;
                            held.replayable = true;
                        } else {
                            held.base = Some(sent.clone());
                        }
                        save(dir.as_deref(), held);
                        let by = held.by.clone();
                        if let Some(rows) = &mut state.rows {
                            for row in rows.iter_mut() {
                                if row_id(row) == Some(id) {
                                    *row = self.spec.row_of(&sent, rev, &by, Some(row));
                                }
                            }
                        }
                        done
                    };
                    for change in done {
                        if let Some(done) = change.done {
                            let _ = done.send(Ok(()));
                        }
                    }
                    self.answered();
                }
                Err(error) => {
                    let conflicts = self
                        .state
                        .lock()
                        .docs
                        .get(id)
                        .map_or(0, |held| held.conflicts);
                    if matches!(error, Failure::Conflict(_)) && conflicts < 10 {
                        if let Some(held) = self.state.lock().docs.get_mut(id) {
                            held.conflicts += 1;
                        }
                        if self.rebase(&app, id, generation).await {
                            continue;
                        }
                        return;
                    }
                    if matches!(error, Failure::Missing(_)) {
                        diag::warn(
                            S::KIND,
                            &format!(
                                "{id}: deleted in the cloud, so what was made here on it is let go"
                            ),
                        );
                        self.drop_doc(id, None);
                        return;
                    }
                    if error.refused() {
                        self.undo(id, generation, &error);
                        return;
                    }
                    self.later(id, generation, &error);
                    return;
                }
            }
        }
    }

    /// Overtaken: the cloud's newer copy, with what waits here made again on it (merged, after a restart). Whether
    /// to push again.
    async fn rebase(self: &Arc<Self>, app: &Arc<App>, id: &str, generation: u64) -> bool {
        let theirs = match self.spec.fetch(app, id).await {
            Ok(theirs) => theirs,
            Err(error) => {
                self.later(id, generation, &error);
                return false;
            }
        };
        let Some(Fetched {
            body: theirs,
            rev: their_rev,
            creator_sub,
        }) = theirs
        else {
            diag::warn(
                S::KIND,
                &format!("{id}: deleted in the cloud, so what was made here on it is let go"),
            );
            self.drop_doc(id, None);
            return false;
        };
        let mut told = Vec::new();
        let waiting = {
            let mut state = self.state.lock();
            let dir = state.dir.clone();
            let mut undone = false;
            let Some(held) = state
                .docs
                .get_mut(id)
                .filter(|held| held.generation == generation)
            else {
                return false;
            };
            held.creator_sub = creator_sub;
            let mut body = theirs.clone();
            if held.replayable {
                let mut kept = Vec::new();
                for mut change in std::mem::take(&mut held.changes) {
                    let mut tried = body.clone();
                    match (change.change)(&mut tried) {
                        Ok(true) => {
                            body = tried;
                            kept.push(change);
                        }
                        Ok(false) => kept.push(change),
                        Err(error) => {
                            // It doesn't hold on the newer copy (another Mac took the run meanwhile): its caller
                            // told, the rest go on.
                            diag::info(
                                S::KIND,
                                &format!("{id}: a change made here no longer holds on the cloud's newer copy: {error}"),
                            );
                            match change.done.take() {
                                Some(done) => told.push((done, Err(error))),
                                None => undone = true,
                            }
                        }
                    }
                }
                held.changes = kept;
            } else {
                body = merge_docs(held.base.as_ref(), &held.body, &theirs).unwrap_or(body);
            }
            diag::info(
                S::KIND,
                &format!("{id}: changed elsewhere meanwhile; making the change again on top"),
            );
            held.base = Some(theirs.clone());
            held.rev = their_rev;
            held.synced_at = now();
            let same = without_time(&body) == without_time(&theirs);
            held.edits += 1;
            if same {
                held.body = theirs;
                for change in std::mem::take(&mut held.changes) {
                    if let Some(done) = change.done {
                        told.push((done, Ok(())));
                    }
                }
                held.waiting = false;
                held.base = None;
                held.replayable = true;
            } else {
                body.set_updated_at(now());
                held.body = body;
            }
            save(dir.as_deref(), held);
            let waiting = held.waiting;
            if undone {
                state.undone.insert(id.to_owned());
            }
            waiting
        };
        for (done, result) in told {
            let _ = done.send(result);
        }
        waiting
    }

    /// Refused: what was made here undone (the cloud's copy back), its callers told.
    fn undo(self: &Arc<Self>, id: &str, generation: u64, error: &Failure) {
        diag::warn(
            S::KIND,
            &format!("{id}: the cloud refused what was made here, so it's undone: {error}"),
        );
        let fresh = {
            let state = self.state.lock();
            state
                .docs
                .get(id)
                .filter(|held| held.generation == generation)
                .map(|held| held.base.is_none() && held.rev == 0)
        };
        match fresh {
            None => return,
            Some(true) => {
                self.drop_doc(id, Some(error.clone()));
                return;
            }
            Some(false) => {}
        }
        let mut told = Vec::new();
        {
            let mut state = self.state.lock();
            let dir = state.dir.clone();
            let mut undone = false;
            if let Some(held) = state.docs.get_mut(id) {
                // Nobody waiting on it (none at all after a restart): the page says it.
                undone = held.changes.is_empty()
                    || held.changes.iter().any(|change| change.done.is_none());
                for change in std::mem::take(&mut held.changes) {
                    if let Some(done) = change.done {
                        told.push(done);
                    }
                }
                if let Some(base) = held.base.take() {
                    held.body = base;
                }
                held.edits += 1;
                held.waiting = false;
                held.replayable = true;
                held.synced_at = 0;
                save(dir.as_deref(), held);
            }
            if undone {
                state.undone.insert(id.to_owned());
            }
        }
        for done in told {
            let _ = done.send(Err(error.clone()));
        }
    }

    /// The cloud out of reach: kept here and asked again later; whoever waits on it goes on with the copy here.
    fn later(self: &Arc<Self>, id: &str, generation: u64, error: &Failure) {
        let waits = self.timing().retry_ms;
        let (ms, attempt, timer) = {
            let mut state = self.state.lock();
            state.timers += 1;
            let timer = state.timers;
            let Some(held) = state
                .docs
                .get_mut(id)
                .filter(|held| held.generation == generation)
            else {
                return;
            };
            for change in &mut held.changes {
                if let Some(done) = change.done.take() {
                    let _ = done.send(Ok(()));
                }
            }
            let ms = waits
                .get(held.attempt.min(waits.len().saturating_sub(1)))
                .copied()
                .unwrap_or(60_000);
            held.attempt += 1;
            held.timer = Some(timer);
            (ms, held.attempt, timer)
        };
        if attempt == 1 || attempt % 10 == 0 {
            diag::warn(
                S::KIND,
                &format!(
                    "{id}: kept here until the cloud takes it ({error}); asking again in {} s",
                    (ms + 500) / 1000
                ),
            );
        }
        let this = Arc::clone(self);
        let id = id.to_owned();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            let due = {
                let mut state = this.state.lock();
                match state.docs.get_mut(&id) {
                    Some(held) if held.generation == generation && held.timer == Some(timer) => {
                        held.timer = None;
                        true
                    }
                    _ => false,
                }
            };
            if due {
                this.push(&id);
            }
        });
    }
}

/// A change made on a held document: its new body, kept with its function and saved. Its sequence number.
fn take<T: Doc>(
    state: &mut State<T>,
    id: &str,
    next: T,
    by: &str,
    change: ChangeFn<T>,
    done: Option<oneshot::Sender<Result<(), Failure>>>,
) -> u64 {
    state.seq += 1;
    let seq = state.seq;
    let dir = state.dir.clone();
    if let Some(held) = state.docs.get_mut(id) {
        if !held.waiting {
            held.base = (held.rev > 0).then(|| held.body.clone());
        }
        held.body = next;
        held.edits += 1;
        held.waiting = true;
        held.by = by.to_owned();
        held.changes.push(Change { seq, change, done });
        save(dir.as_deref(), held);
    }
    seq
}

fn save<T: Doc>(dir: Option<&Path>, held: &Held<T>) {
    let Some(dir) = dir else { return };
    let kept = serde_json::json!({
        "body": held.body,
        "creatorSub": held.creator_sub,
        "rev": held.rev,
        "base": held.base,
        "waiting": held.waiting,
        "by": held.by,
        "syncedAt": held.synced_at,
    });
    if let Err(error) = write_atomic(
        &dir.join(file_name(held.body.id())),
        kept.to_string().as_bytes(),
    ) {
        diag::warn(
            "team-docs",
            &format!("{}: couldn't keep the copy here: {error}", held.body.id()),
        );
    }
}

fn load_file<T: Doc>(state: &mut State<T>, path: &Path) -> Option<Held<T>> {
    let bytes = std::fs::read(path).ok()?;
    let kept: Kept<T> = serde_json::from_slice(&bytes).ok()?;
    state.generation += 1;
    Some(Held {
        body: kept.body,
        creator_sub: kept.creator_sub,
        rev: kept.rev,
        base: kept.base,
        waiting: kept.waiting,
        by: kept.by,
        synced_at: kept.synced_at,
        changes: Vec::new(),
        replayable: !kept.waiting,
        pushing: false,
        attempt: 0,
        conflicts: 0,
        timer: None,
        generation: state.generation,
        edits: 0,
    })
}

fn files(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.ends_with(".json") && name != LIST)
        .collect()
}

/// A document's file: its id as `encodeURIComponent` writes it.
fn file_name(id: &str) -> String {
    let mut out = String::new();
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out.push_str(".json");
    out
}

fn decode(name: &str) -> String {
    let bytes = name.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        if byte == b'%' {
            if let Some(code) = bytes
                .get(at + 1..at + 3)
                .and_then(|hex| std::str::from_utf8(hex).ok())
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
            {
                out.push(code);
                at += 3;
                continue;
            }
        }
        out.push(byte);
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn row_id(row: &Value) -> Option<&str> {
    row.get("id").and_then(Value::as_str)
}

fn row_rev(row: &Value) -> i64 {
    row.get("rev").and_then(number).unwrap_or(0)
}

fn row_updated(row: &Value) -> i64 {
    row.get("updatedAt").and_then(number).unwrap_or(0)
}

/// A JSON number as a whole number (one written as a float too).
pub fn number(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        value
            .as_f64()
            .filter(|float| float.is_finite())
            .map(|float| float.round() as i64)
    })
}

fn without_time<T: Doc>(body: &T) -> Value {
    let mut value = serde_json::to_value(body).unwrap_or(Value::Null);
    if let Some(object) = value.as_object_mut() {
        object.insert("updatedAt".to_owned(), Value::from(0));
    }
    value
}

fn merge_docs<T: Doc>(base: Option<&T>, mine: &T, theirs: &T) -> Option<T> {
    let base = base.and_then(|base| serde_json::to_value(base).ok());
    let mine = serde_json::to_value(mine).ok()?;
    let theirs = serde_json::to_value(theirs).ok()?;
    serde_json::from_value(merge3(base.as_ref(), &mine, &theirs)).ok()
}

/// `mine` and `theirs` both from `base`: theirs, with each field changed here taken from here. A list changed on
/// both sides keeps both sides' additions and removals (two chats' turns, two people's titles).
pub fn merge3(base: Option<&Value>, mine: &Value, theirs: &Value) -> Value {
    let empty = Map::new();
    let mut out = theirs.as_object().cloned().unwrap_or_default();
    let from = base.and_then(Value::as_object).unwrap_or(&empty);
    let here = mine.as_object().unwrap_or(&empty);
    let mut keys: Vec<&String> = from.keys().chain(here.keys()).collect();
    keys.sort();
    keys.dedup();
    for key in keys {
        if key == "updatedAt" || here.get(key) == from.get(key) {
            continue;
        }
        let there = out.get(key);
        let was = from.get(key);
        match (here.get(key), there, was) {
            (Some(Value::Array(mine)), Some(Value::Array(there)), Some(Value::Array(was)))
                if there != was =>
            {
                let merged = merge_lists(was, mine, there);
                out.insert(key.clone(), Value::Array(merged));
            }
            (Some(value), _, _) => {
                out.insert(key.clone(), value.clone());
            }
            (None, _, _) => {
                out.remove(key);
            }
        }
    }
    Value::Object(out)
}

fn merge_lists(base: &[Value], mine: &[Value], theirs: &[Value]) -> Vec<Value> {
    let added: Vec<Value> = mine
        .iter()
        .filter(|one| !base.contains(one) && !theirs.contains(one))
        .cloned()
        .collect();
    theirs
        .iter()
        .cloned()
        .chain(added)
        .filter(|one| !(base.contains(one) && !mine.contains(one)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn merges_fields_and_lists() {
        let base = json!({ "id": "a", "title": "x", "chat": [1, 2], "notes": "n", "updatedAt": 1 });
        let mine =
            json!({ "id": "a", "title": "mine", "chat": [1, 2, 3], "notes": "n", "updatedAt": 5 });
        let theirs = json!({ "id": "a", "title": "x", "chat": [1, 2, 4], "notes": "theirs", "updatedAt": 3 });
        let merged = merge3(Some(&base), &mine, &theirs);
        assert_eq!(merged["title"], "mine");
        assert_eq!(merged["notes"], "theirs");
        assert_eq!(merged["chat"], json!([1, 2, 4, 3]));
        assert_eq!(merged["updatedAt"], 3);
    }

    #[test]
    fn names_files_as_uri_components() {
        assert_eq!(file_name("abc-1"), "abc-1.json");
        assert_eq!(file_name("a/b c"), "a%2Fb%20c.json");
        assert_eq!(decode("a%2Fb%20c"), "a/b c");
    }
}
