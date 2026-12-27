//! Sharing a script for review on a Repack link (feedback.spheceo.com), and the notes reviewers leave there
//! (script/reviews.ts). Every call to Repack's `reviews:*` functions goes through Script mode's cloud (the relay's
//! script_cloud.ts), which adds the review site's app id for scripts (its script_names.ts `SCRIPT_APP`), so a script's
//! review is the same one it always was.
//!
//! A share runs on its own (the page can close and share other scripts meanwhile), in steps the page follows: its
//! preview checked in the cloud (waited for while it's still going up from here), the script's snapshot put up
//! (`SCRIPT_KEYS` + `reviews/<id>/v<n>/script.json`), the preview brought here if it was only in the cloud and put under the
//! review, then published (`reviews:publish`) as the next version under the same link. Cancel stops it at its next
//! step. `compress` makes the script as it is now the review's only version (v1); `remove_link` deletes the link for
//! good. Notes are kept in `<data>/reviews/notes.json` (each Mac its own copy), asked for again (`reviews:changes`)
//! when the review is read (at most every 15 s) and after each note, reply, check or delete made here.
//!
//! Notes the chat's agent fixes (turn_tools.rs `pull_feedback`, fixing.rs) are claimed first, so no note is fixed
//! twice, then resolved with what changed; a mark the review couldn't take is owed to it and tried at each poll.
//!
//! Team feed notices and a 45-second fallback refresh notes while the page is closed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{json, Map, Value};

use super::{blocks, cloud, store};
use crate::cloud::SCRIPT_KEYS;
use crate::files::{now_ms, write_atomic};
use crate::review_notes;
use crate::{diag, App};

/// The most a version's page data may be (Repack's cap is 512 KB).
const META_BYTES: usize = 480_000;
/// The text each block was last shared with, beside the script.
const SHARED_TEXT: &str = "review-text.json";
const PREVIEW_GOING_UP: &str =
    "Its preview is still going up to the cloud. Share it again once it's there.";
/// A refusal's line goes by itself after this.
const REFUSAL_FOR_MS: u64 = 5 * 60_000;
/// A rate is said only after this long of a step's own bytes.
const RATE_AFTER_MS: u64 = 3_000;
/// How often the notes are asked for again when the review is read.
const POLL_EVERY_MS: u64 = 15_000;

/// How a share waits for its preview to go up from here: how often it looks again, how long it waits for the sync to
/// take it up when nothing is sending it yet, and the most it waits at all (tests make them short).
pub static PREVIEW_WAIT: Mutex<(Duration, Duration, Duration)> = Mutex::new((
    Duration::from_secs(5),
    Duration::from_secs(60),
    Duration::from_secs(3 * 3600),
));

/// Why a share stopped.
#[derive(Clone, Debug, PartialEq)]
pub enum Stopped {
    /// Refused before it began (not ready, nothing to share).
    Refused(String),
    /// Refused while its preview isn't in the cloud yet: the line goes once it's up.
    PreviewNotUp(String),
    /// The person stopped it.
    Cancelled,
    Failed(String),
}

impl Stopped {
    pub fn message(&self) -> String {
        match self {
            Self::Refused(message) | Self::PreviewNotUp(message) | Self::Failed(message) => {
                message.clone()
            }
            Self::Cancelled => "Cancelled.".to_owned(),
        }
    }
}

impl From<String> for Stopped {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

#[derive(Clone, Debug, Default)]
struct Step {
    kind: &'static str,
    state: &'static str,
    total: Option<u64>,
    done: Option<u64>,
    started_at: Option<u64>,
    ended_at: Option<u64>,
    first: Option<(u64, u64)>,
    skipped: bool,
    waits: bool,
}

#[derive(Clone, Debug, Default)]
struct Running {
    started_at: u64,
    stage: String,
    name: Option<String>,
    version: Option<i64>,
    steps: Vec<Step>,
}

fn stage_of(kind: &str) -> &'static str {
    match kind {
        "check" => "checking the preview",
        "script" => "uploading the script",
        "fetch" => "bringing its preview here",
        "footage" => "uploading the footage",
        _ => "publishing",
    }
}

/// Script mode's shares here: those running, and the last of each that failed or landed.
#[derive(Default)]
pub struct Reviews {
    sharing: Mutex<HashMap<String, Running>>,
    failed: Mutex<HashMap<String, Value>>,
    landed: Mutex<HashMap<String, Value>>,
    dropped: Mutex<HashSet<String>>,
    waiting_preview: Mutex<HashMap<String, PathBuf>>,
    removing: Mutex<HashSet<String>>,
    polled: Mutex<u64>,
    polling: tokio::sync::Mutex<()>,
}

fn shown(step: &Step, now: u64) -> Value {
    let mut out = json!({"kind": step.kind, "state": step.state});
    let fields = store::object(&mut out);
    if let Some(total) = step.total {
        fields.insert("total".to_owned(), json!(total));
    }
    if step.state == "current" {
        if let Some(done) = step.done {
            fields.insert("done".to_owned(), json!(done));
        }
    }
    if step.skipped {
        fields.insert("skipped".to_owned(), json!(true));
    }
    if step.waits && step.state == "current" {
        fields.insert("waits".to_owned(), json!(true));
    }
    if let (Some(started), false) = (step.started_at, step.state == "waiting") {
        let until = if step.state == "done" {
            step.ended_at.unwrap_or(now)
        } else {
            now
        };
        fields.insert(
            "seconds".to_owned(),
            json!(until.saturating_sub(started) as f64 / 1000.0),
        );
    }
    if let (true, Some((at, first)), Some(done), Some(total)) =
        (step.state == "current", step.first, step.done, step.total)
    {
        if now.saturating_sub(at) >= RATE_AFTER_MS && done > first {
            let rate = (done - first) as f64 / now.saturating_sub(at).max(1) as f64;
            fields.insert(
                "leftS".to_owned(),
                json!((total.saturating_sub(done) as f64 / rate / 1000.0).max(0.0)),
            );
        }
    }
    out
}

/// The whole share 0–1 by the bytes it moves, and its time left once only the step under way moves bytes.
fn overall(steps: &[Value]) -> (Value, Value) {
    let counts = |one: &Value| one.get("total").is_some() && one.get("skipped").is_none();
    let moves = steps
        .iter()
        .any(|one| matches!(store::text(one, "kind"), "footage" | "fetch") && counts(one));
    if !moves {
        return (Value::Null, Value::Null);
    }
    let num = |one: &Value, field: &str| one.get(field).and_then(Value::as_f64).unwrap_or(0.0);
    let counted: Vec<&Value> = steps.iter().filter(|one| counts(one)).collect();
    let total: f64 = counted.iter().map(|one| num(one, "total")).sum();
    let done: f64 = counted
        .iter()
        .map(|one| match store::text(one, "state") {
            "done" => num(one, "total"),
            "current" => num(one, "done"),
            _ => 0.0,
        })
        .sum();
    let current = steps
        .iter()
        .position(|one| store::text(one, "state") == "current");
    let after = current.map_or(0, |at| {
        steps.iter().skip(at + 1).filter(|one| counts(one)).count()
    });
    let left = current
        .and_then(|at| steps.get(at))
        .and_then(|one| one.get("leftS"))
        .filter(|_| after == 0)
        .cloned()
        .unwrap_or(Value::Null);
    let progress = if total > 0.0 {
        json!((done / total).min(1.0))
    } else {
        Value::Null
    };
    (progress, left)
}

impl Reviews {
    /// A script's share as it stands now: under way with its steps, or the last that failed or landed (`{}`: none).
    pub fn state(&self, sync: &cloud::Sync, id: &str) -> Value {
        let now = now_ms();
        if let Some(running) = self.sharing.lock().get(id) {
            let steps: Vec<Value> = running.steps.iter().map(|step| shown(step, now)).collect();
            let (progress, left) = overall(&steps);
            let mut sharing = json!({"startedAt": running.started_at, "stage": running.stage, "steps": steps, "progress": progress, "leftS": left});
            if let Some(version) = running.version {
                store::object(&mut sharing).insert("version".to_owned(), json!(version));
            }
            return json!({"sharing": sharing});
        }
        let failed = self.failed.lock().get(id).cloned();
        if let Some(failed) = &failed {
            if store::text(failed, "why") == "refused" {
                let data = self.waiting_preview.lock().get(id).cloned();
                let up = data.is_some_and(|data| {
                    sync.file_key(&data, id, "proxy.mp4")
                        .is_some_and(|kept| !kept.key.is_empty())
                        && sync.same_as_here(&data, id, "proxy.mp4")
                });
                let at = failed.get("at").and_then(Value::as_u64).unwrap_or(0);
                if up || now.saturating_sub(at) > REFUSAL_FOR_MS {
                    self.failed.lock().remove(id);
                    self.waiting_preview.lock().remove(id);
                    return self
                        .landed
                        .lock()
                        .get(id)
                        .map_or_else(|| json!({}), |done| json!({"shared": done}));
                }
            }
            return json!({"shareFailed": failed});
        }
        self.landed
            .lock()
            .get(id)
            .map_or_else(|| json!({}), |done| json!({"shared": done}))
    }

    /// Stops a running share: false when none runs.
    pub fn cancel(&self, id: &str) -> bool {
        let mut sharing = self.sharing.lock();
        let Some(running) = sharing.get_mut(id) else {
            return false;
        };
        running.stage = "cancelling".to_owned();
        self.dropped.lock().insert(id.to_owned());
        true
    }

    /// Whether a share of `id` runs now.
    pub fn sharing_now(&self, id: &str) -> bool {
        self.sharing.lock().contains_key(id)
    }

    fn halt(&self, id: &str) -> Result<(), Stopped> {
        if self.dropped.lock().contains(id) {
            Err(Stopped::Cancelled)
        } else {
            Ok(())
        }
    }

    fn mark(&self, id: &str, stage: &str) {
        if let Some(running) = self.sharing.lock().get_mut(id) {
            if running.stage != "cancelling" {
                running.stage = stage.to_owned();
            }
        }
    }

    fn plan(&self, id: &str, version: i64, steps: Vec<(&'static str, Option<u64>)>) {
        if let Some(running) = self.sharing.lock().get_mut(id) {
            running.version = Some(version);
            running.steps = steps
                .into_iter()
                .map(|(kind, total)| Step {
                    kind,
                    state: "waiting",
                    total,
                    ..Step::default()
                })
                .collect();
        }
    }

    fn begin(&self, id: &str, kind: &str) {
        self.mark(id, stage_of(kind));
        let mut sharing = self.sharing.lock();
        let Some(running) = sharing.get_mut(id) else {
            return;
        };
        let Some(at) = running.steps.iter().position(|one| one.kind == kind) else {
            return;
        };
        let now = now_ms();
        for one in running.steps.iter_mut().take(at) {
            if one.state != "done" {
                one.state = "done";
                one.ended_at = Some(now);
                one.started_at = one.started_at.or(Some(now));
            }
        }
        if let Some(step) = running.steps.get_mut(at) {
            if step.state == "waiting" {
                step.state = "current";
                step.started_at = Some(now);
            }
        }
    }

    fn moved(&self, id: &str, kind: &str, done: u64, total: u64) {
        let mut stage = None;
        if let Some(step) = self
            .sharing
            .lock()
            .get_mut(id)
            .and_then(|running| running.steps.iter_mut().find(|one| one.kind == kind))
        {
            if total > 0 {
                step.total = Some(total);
            }
            let done = done.min(step.total.unwrap_or(done));
            step.done = Some(done);
            step.first = step.first.or(Some((now_ms(), done)));
            if kind == "footage" && total > 0 {
                stage = Some(format!(
                    "{} {}%",
                    stage_of("footage"),
                    (done as f64 / total as f64 * 100.0).round()
                ));
            }
        }
        if let Some(stage) = stage {
            self.mark(id, &stage);
        }
    }

    fn skip(&self, id: &str, kind: &str) {
        self.begin(id, kind);
        if let Some(step) = self
            .sharing
            .lock()
            .get_mut(id)
            .and_then(|running| running.steps.iter_mut().find(|one| one.kind == kind))
        {
            step.state = "done";
            step.skipped = true;
            step.ended_at = Some(now_ms());
        }
    }

    fn waits(&self, id: &str) {
        if let Some(step) = self
            .sharing
            .lock()
            .get_mut(id)
            .and_then(|running| running.steps.iter_mut().find(|one| one.kind == "check"))
        {
            step.waits = true;
        }
    }
}

// ---------------------------------------------------------------- Repack's functions

/// A `reviews:` function's value (null as `{}`); its refusal in words.
async fn call(app: &App, kind: &str, path: &str, args: Value) -> Result<Value, String> {
    match cloud::convex(app, kind, path, args).await {
        Ok(cloud::Answer::Ok(value)) => Ok(if value.is_null() { json!({}) } else { value }),
        Ok(cloud::Answer::Refused { code, data }) => Err(format!(
            "The cloud refused {path}: {}",
            data.get("message")
                .and_then(Value::as_str)
                .map_or(code, str::to_owned)
        )),
        Err(problem) => Err(problem.message),
    }
}

/// Who shares, as Repack shows it.
fn by(app: &App) -> String {
    format!("Edit on {}", app.machine)
}

fn author(app: &App, fallback: &str) -> String {
    app.accounts
        .creator()
        .map(|who| who.name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| fallback.to_owned())
        .chars()
        .take(200)
        .collect()
}

// ---------------------------------------------------------------- what this Mac knows

fn known_path(data: &Path) -> PathBuf {
    data.join("reviews").join("notes.json")
}

const RECORDS: &[&str] = &["notes", "links", "tried", "attempts", "approved", "owed"];

fn load(data: &Path) -> Map<String, Value> {
    review_notes::read(&known_path(data), RECORDS).unwrap_or_else(review_notes::unavailable)
}

fn change<T: Default>(data: &Path, edit: impl FnOnce(&mut Map<String, Value>) -> T) -> T {
    try_change(data, edit).unwrap_or_else(review_notes::unavailable)
}

fn try_change<T>(
    data: &Path,
    edit: impl FnOnce(&mut Map<String, Value>) -> T,
) -> Result<T, String> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _turn = ONE_AT_A_TIME.lock();
    review_notes::edit(&known_path(data), RECORDS, edit).map(|(out, _)| out)
}

fn field<'a>(known: &'a mut Map<String, Value>, name: &str) -> &'a mut Map<String, Value> {
    store::object(known.entry(name.to_owned()).or_insert_with(|| json!({})))
}

/// A note as Repack sends it, as Script mode keeps it.
pub fn note_of(value: &Value) -> Option<Value> {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    let number = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_f64)
            .map(|one| one.trunc() as i64)
    };
    let id = text("_id")
        .or_else(|| text("id"))
        .or_else(|| text("noteId"))?;
    let review = text("reviewId")?;
    let object = |key: &str| value.get(key).filter(|one| one.is_object());
    let mut note = json!({
        "id": id,
        "reviewId": review,
        "scriptId": text("sourceId"),
        "version": number("version").unwrap_or(1).max(1),
        "parentId": text("parentId"),
        "anchor": value.get("anchor").cloned().unwrap_or(Value::Null),
        "text": text("text").unwrap_or_default(),
        "author": text("author").unwrap_or_else(|| "Reviewer".to_owned()),
        "status": text("status").unwrap_or_else(|| "open".to_owned()),
        "doneInVersion": number("doneInVersion"),
        "changedRanges": value.get("changedRanges").filter(|one| one.is_array()).cloned().unwrap_or_else(|| json!([])),
        "fixSummary": text("fixSummary"),
        "attempted": object("attempt").is_some(),
        "fromApp": value.get("fromApp") == Some(&json!(true)),
        "deleted": value.get("deleted") == Some(&json!(true)),
        "confirmed": object("confirmed").is_some(),
        "createdAt": number("createdAt").unwrap_or(0),
        "updatedAt": number("updatedAt").or_else(|| number("createdAt")).unwrap_or(0),
    });
    let fields = store::object(&mut note);
    if let Some(intent) = text("intent").filter(|one| !one.trim().is_empty()) {
        fields.insert("intent".to_owned(), json!(intent));
    }
    for key in ["scope", "suggestion", "replacement", "outcome"] {
        if let Some(one) = text(key) {
            fields.insert(key.to_owned(), json!(one));
        }
    }
    if let Some(group) = text("group").filter(|one| !one.is_empty()) {
        fields.insert("group".to_owned(), json!(group));
    }
    if let Some(action) = text("action").filter(|one| !one.trim().is_empty()) {
        fields.insert("action".to_owned(), json!(action));
    }
    if let Some(context) = object("context") {
        fields.insert("context".to_owned(), context.clone());
    }
    if let Some(who) = object("confirmed")
        .and_then(|one| one.get("by"))
        .and_then(Value::as_str)
    {
        fields.insert("confirmedBy".to_owned(), json!(who));
    }
    if let Some(at) = object("notFixed")
        .and_then(|one| one.get("at"))
        .and_then(Value::as_f64)
    {
        fields.insert("notFixedAt".to_owned(), json!(at.trunc() as i64));
    }
    if let Some(version) = object("notFixed")
        .and_then(|one| one.get("version"))
        .and_then(Value::as_f64)
    {
        fields.insert("notFixedVersion".to_owned(), json!(version.trunc() as i64));
    }
    if let Some(at) = object("attempt")
        .and_then(|one| one.get("at"))
        .and_then(Value::as_f64)
    {
        fields.insert("attemptAt".to_owned(), json!(at.trunc() as i64));
    }
    Some(note)
}

/// A review's approved version, as Repack says it.
pub fn approval_of(value: &Value) -> Option<Value> {
    let version = value.get("version")?.as_f64()?;
    Some(json!({
        "version": version.trunc() as i64,
        "by": value.get("by").and_then(Value::as_str).unwrap_or(""),
        "at": value.get("at").and_then(Value::as_f64).map_or(0, |at| at.trunc() as i64),
    }))
}

/// The script's notes and approval come from the same read. Older reviews
/// identify the script only through the link kept on this Mac.
pub(super) struct Sheet {
    pub notes: Vec<Value>,
    pub approved: Value,
}

fn selected(known: &Map<String, Value>, id: &str) -> Vec<Value> {
    let mut notes: Vec<Value> = known
        .get("notes")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|notes| notes.values())
        .filter(|note| {
            note.get("scriptId").and_then(Value::as_str).or_else(|| {
                known
                    .get("links")?
                    .get(store::text(note, "reviewId"))?
                    .as_str()
            }) == Some(id)
        })
        .cloned()
        .collect();
    notes.sort_by_key(|note| note.get("createdAt").and_then(Value::as_i64).unwrap_or(0));
    notes
}

pub(super) fn sheet(data: &Path, id: &str) -> Sheet {
    let known = load(data);
    Sheet {
        notes: selected(&known, id),
        approved: known
            .get("approved")
            .and_then(|all| all.get(id))
            .cloned()
            .unwrap_or(Value::Null),
    }
}

pub fn notes_of(data: &Path, id: &str) -> Vec<Value> {
    selected(&load(data), id)
}

/// Every script's link, read from the scripts themselves: for a review shared on another Mac.
fn scan_links(data: &Path) -> Map<String, Value> {
    let mut links = Map::new();
    for id in store::ids(data) {
        let Ok(dir) = store::script_dir(data, &id) else {
            continue;
        };
        if let Ok(script) = store::read(&dir) {
            let review = script
                .get("review")
                .and_then(|review| review.get("reviewId"))
                .and_then(Value::as_str);
            if let Some(review) = review.filter(|one| !one.is_empty()) {
                links.insert(review.to_owned(), json!(id));
            }
        }
    }
    links
}

/// Script reviews have their own notes and cursor. Listen for the same
/// review notifications as edits, with the old 45-second offline-feed fallback.
/// The edit review worker already checks this computer in for both.
pub(super) fn start(app: &Arc<App>) {
    let wake = Arc::new(tokio::sync::Notify::new());
    let heard = Arc::clone(&wake);
    let feed = crate::team_feed::on(app, "reviews", Arc::new(move || heard.notify_one()));
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        let _feed = feed;
        let mut first = true;
        loop {
            let notified = tokio::select! {
                _ = wake.notified() => true,
                _ = tokio::time::sleep(Duration::from_secs(if first {3} else {45})) => false,
            };
            first = false;
            let Some(app) = weak.upgrade() else { return };
            let last = *app.script.reviews.polled.lock();
            if app.relay.cloud_enabled()
                && (notified || crate::team_feed::due(&app, 45_000, last, now_ms()))
            {
                let Some(round) = app.relay.outages.relay_poll() else {
                    continue;
                };
                if let Err(error) = poll(&app, &super::data_of(&app)).await {
                    if !round.quiet(&error) {
                        diag::warn("script", &format!("review notes: {error}"));
                    }
                }
            }
        }
    });
}

/// One round of changed notes (and approvals): whether anything changed.
pub async fn poll(app: &App, data: &Path) -> Result<bool, String> {
    let _turn = app.script.reviews.polling.lock().await;
    *app.script.reviews.polled.lock() = now_ms();
    let mut snapshot = review_notes::read(&known_path(data), RECORDS)?;
    let cursor = snapshot.get("cursor").and_then(Value::as_i64).unwrap_or(0);
    let links = snapshot.remove("links").unwrap_or_default();
    let owed = field(&mut snapshot, "owed");
    let owed = std::mem::take(owed);
    drop(snapshot);
    pay_owed(app, data, owed).await?;
    let listed = call(app, "query", "reviews:open", json!({}))
        .await
        .ok()
        .and_then(|value| value.as_array().cloned());
    let mut approved = Map::new();
    for row in listed.iter().flatten() {
        if let (Some(source), Some(found)) = (
            row.get("sourceId").and_then(Value::as_str),
            row.get("approved").and_then(approval_of),
        ) {
            approved.insert(source.to_owned(), found);
        }
    }
    let mut moved = try_change(data, |known| {
        // A failed listing must not clear the last known approvals.
        if listed.is_none() {
            return false;
        }
        let moved = known.get("approved") != Some(&Value::Object(approved.clone()));
        known.insert("approved".to_owned(), Value::Object(approved));
        let Some(listed) = listed.as_ref().filter(|listed| listed.len() < 1000) else {
            return moved;
        };
        let alive: HashSet<&str> = listed
            .iter()
            .filter_map(|row| row.get("reviewId").and_then(Value::as_str))
            .collect();
        let gone: Vec<String> = field(known, "notes")
            .iter()
            .filter(|(_, note)| !alive.contains(store::text(note, "reviewId")))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &gone {
            field(known, "notes").remove(id);
            field(known, "tried").remove(id);
            field(known, "attempts").remove(id);
        }
        moved || !gone.is_empty()
    })?;
    let mut at = cursor;
    let mut notes: Vec<Value> = Vec::new();
    for _ in 0..50 {
        let value = call(app, "query", "reviews:changes", json!({"cursor": at})).await?;
        notes.extend(
            value
                .get("notes")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default()
                .iter()
                .filter_map(note_of),
        );
        if let Some(next) = value.get("cursor").and_then(Value::as_f64) {
            at = next.trunc() as i64;
        }
        if value.get("more") != Some(&json!(true)) {
            break;
        }
    }
    if notes.is_empty() && at == cursor {
        return Ok(moved);
    }
    let scan = notes.iter().any(|one| {
        one.get("scriptId").is_none_or(Value::is_null)
            && links.get(store::text(one, "reviewId")).is_none()
    });
    let scanned = if scan { scan_links(data) } else { Map::new() };
    let changed = try_change(data, |known| {
        field(known, "links").extend(scanned);
        let links = known.get("links").cloned().unwrap_or_else(|| json!({}));
        let mut changed = false;
        for given in notes {
            let id = store::text(&given, "id").to_owned();
            if given.get("deleted") == Some(&json!(true)) {
                let all = field(known, "notes");
                let before = all.len();
                all.retain(|kept_id, kept| *kept_id != id && store::text(kept, "parentId") != id);
                changed |= all.len() != before;
                field(known, "tried").remove(&id);
                continue;
            }
            let mut one = given;
            let script = one
                .get("scriptId")
                .filter(|one| !one.is_null())
                .cloned()
                .or_else(|| links.get(store::text(&one, "reviewId")).cloned())
                .unwrap_or(Value::Null);
            let fields = store::object(&mut one);
            fields.insert("scriptId".to_owned(), script);
            fields.remove("deleted");
            let kept = field(known, "notes").get(&id).cloned();
            // Fixed here and its mark owed: it stays done here, never taken to fix again, until the review has it.
            let owed = field(known, "owed").contains_key(&id);
            if owed && kept.is_some() && is_open(&one) {
                continue;
            }
            let same = kept.as_ref().is_some_and(|kept| {
                kept.get("updatedAt") == one.get("updatedAt")
                    && kept.get("status") == one.get("status")
            });
            if !same {
                field(known, "notes").insert(id, one);
                changed = true;
            }
        }
        known.insert("cursor".to_owned(), json!(at));
        changed
    })?;
    moved |= changed;
    Ok(moved)
}

/// The notes asked for again when they're read, at most every 15 s; a cloud that doesn't answer leaves them as kept.
async fn poll_lately(app: &App, data: &Path) {
    let last = *app.script.reviews.polled.lock();
    if now_ms().saturating_sub(last) < POLL_EVERY_MS || !app.relay.cloud_enabled() {
        return;
    }
    if let Err(error) = poll(app, data).await {
        diag::warn("script", &format!("review notes: {error}"));
    }
}

/// A script's review as the page shows it: its notes, its blocks as shared, its approval.
pub async fn review_state(app: &App, data: &Path, id: &str) -> Result<Value, String> {
    poll_lately(app, data).await;
    let dir = store::script_dir(data, id).map_err(|error| error.message)?;
    let script = store::read(&dir).map_err(|error| error.message)?;
    let page = sheet(data, id);
    Ok(json!({
        "notes": page.notes,
        "blocks": blocks::blocks_of(&script),
        "approved": page.approved,
    }))
}

/// Approves the script's latest shared version: the link takes no more notes; every note stays.
pub async fn approve(app: &App, data: &Path, id: &str) -> Result<Value, String> {
    let dir = store::script_dir(data, id).map_err(|error| error.message)?;
    let script = store::read(&dir).map_err(|error| error.message)?;
    let version = script
        .get("review")
        .and_then(|review| review.get("version"))
        .cloned()
        .ok_or("Share the script before approving it.")?;
    let value = call(
        app,
        "mutation",
        "reviews:approve",
        json!({"sourceId": id, "version": version, "by": by(app)}),
    )
    .await?;
    let found = value
        .get("approved")
        .and_then(approval_of)
        .ok_or("Repack approved it but didn't say which version.")?;
    diag::info(
        "script",
        &format!(
            "{}: v{} approved",
            cloud::named(id, store::text(&script, "title")),
            found.get("version").cloned().unwrap_or(Value::Null)
        ),
    );
    let kept = found.clone();
    change(data, |known| {
        field(known, "approved").insert(id.to_owned(), kept);
    });
    Ok(found)
}

/// Takes an approval back: the link takes notes again.
pub async fn unapprove(app: &App, data: &Path, id: &str) -> Result<(), String> {
    call(
        app,
        "mutation",
        "reviews:unapprove",
        json!({"sourceId": id}),
    )
    .await?;
    change(data, |known| {
        field(known, "approved").remove(id);
    });
    Ok(())
}

fn read_shared(dir: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(dir.join(SHARED_TEXT)).ok()?).ok()
}

fn keep_shared(dir: &Path, version: i64, found: &[Value]) {
    let _ = write_atomic(
        &dir.join(SHARED_TEXT),
        json!({"version": version, "blocks": blocks::texts(found)})
            .to_string()
            .as_bytes(),
    );
}

/// The shared text for a version shared before it was kept here: read from the snapshot each share puts up.
async fn shared_text_from_cloud(app: &App, dir: &Path, id: &str, version: i64) {
    if read_shared(dir).and_then(|kept| kept.get("version").and_then(Value::as_i64))
        == Some(version)
    {
        return;
    }
    let key = format!("{SCRIPT_KEYS}reviews/{id}/v{version}/script.json");
    let Ok(Some(bytes)) = cloud::get_bytes(app, &key).await else {
        return;
    };
    if let Ok(snapshot) = serde_json::from_slice::<Value>(&bytes) {
        keep_shared(dir, version, &blocks::blocks_of(&snapshot));
    }
}

/// A comment's words named in the shared version's text, as the review page anchors them.
pub fn shared_anchor(
    dir: &Path,
    link: &Value,
    revision: i64,
    anchor: &Value,
) -> Result<Value, String> {
    let block = store::text(anchor, "blockId").to_owned();
    let quote = store::text(anchor, "quote").to_owned();
    let start = anchor.get("start").and_then(Value::as_u64).unwrap_or(0) as usize;
    let end = anchor.get("end").and_then(Value::as_u64).unwrap_or(0) as usize;
    let version = link.get("version").and_then(Value::as_i64).unwrap_or(0);
    let shared = read_shared(dir);
    let text = shared
        .filter(|kept| kept.get("version").and_then(Value::as_i64) == Some(version))
        .and_then(|kept| kept.get("blocks")?.get(&block)?.as_str().map(str::to_owned));
    let Some(text) = text else {
        if link.get("revision").and_then(Value::as_i64) == Some(revision) {
            return Ok(anchor.clone());
        }
        return Err(format!("Share again to comment on these words: v{version} on the review page is from before the script's latest edits."));
    };
    let hay: Vec<u16> = text.encode_utf16().collect();
    let needle: Vec<u16> = quote.encode_utf16().collect();
    let at = |from: usize| hay.get(from..from + needle.len()) == Some(needle.as_slice());
    let found = if !needle.is_empty() && end == start + needle.len() && at(start) {
        Some(start)
    } else if needle.is_empty() || needle.len() > hay.len() {
        None
    } else {
        let hits: Vec<usize> = (0..=hay.len() - needle.len())
            .filter(|from| at(*from))
            .collect();
        (hits.len() == 1).then(|| hits.first().copied()).flatten()
    };
    let Some(found) = found else {
        return Err(format!("Those words aren't on the review page as v{version} reads. Share again to comment on them."));
    };
    Ok(
        json!({"kind": "text", "blockId": block, "start": found, "end": found + needle.len(), "quote": quote}),
    )
}

/// A note left from Edit on the script's latest review version, as a reviewer leaves one.
pub async fn add_note(
    app: &App,
    data: &Path,
    id: &str,
    given: &str,
    details: &Value,
) -> Result<(), String> {
    let text = given.trim();
    let intent = details.get("intent").and_then(Value::as_str);
    if text.is_empty() && intent != Some("suggestion") {
        return Err("Write the note first.".to_owned());
    }
    let dir = store::script_dir(data, id).map_err(|error| error.message)?;
    let script = store::read(&dir).map_err(|error| error.message)?;
    let link = script
        .get("review")
        .filter(|one| one.is_object())
        .cloned()
        .ok_or("Share the script for review first: notes live on its review page.")?;
    let version = link.get("version").and_then(Value::as_i64).unwrap_or(1);
    let mut args =
        json!({"reviewId": store::text(&link, "reviewId"), "version": version, "text": text});
    if let Some(anchor) = details.get("anchor").filter(|one| one.is_object()) {
        shared_text_from_cloud(app, &dir, id, version).await;
        let revision = script.get("revision").and_then(Value::as_i64).unwrap_or(0);
        let named = shared_anchor(&dir, &link, revision, anchor)?;
        store::object(&mut args).insert("anchor".to_owned(), named);
    }
    if let Some(intent) = intent.filter(|one| !one.is_empty()) {
        store::object(&mut args).insert("intent".to_owned(), json!(intent));
    }
    if let Some(replacement) = details.get("replacement").filter(|one| !one.is_null()) {
        store::object(&mut args).insert("replacement".to_owned(), replacement.clone());
    }
    let who = author(app, "");
    if !who.is_empty() {
        let mut signed = args.clone();
        store::object(&mut signed).insert("author".to_owned(), json!(who));
        match call(app, "mutation", "reviews:note", signed).await {
            Ok(_) => {
                let _ = poll(app, data).await;
                return Ok(());
            }
            Err(error) if !error.contains("author") => return Err(error),
            Err(_) => {}
        }
    }
    call(app, "mutation", "reviews:note", args).await?;
    let _ = poll(app, data).await;
    Ok(())
}

/// A reply under a note, signed with the person's name.
pub async fn reply(app: &App, data: &Path, note: &str, given: &str) -> Result<(), String> {
    let text = given.trim();
    if text.is_empty() {
        return Err("Write the reply first.".to_owned());
    }
    call(
        app,
        "mutation",
        "reviews:reply",
        json!({"noteId": note, "text": text, "author": author(app, "Edit")}),
    )
    .await?;
    let _ = poll(app, data).await;
    Ok(())
}

/// A person's word on a fix: confirmed, or sent back (the note opens again), with what still isn't right.
pub async fn check(
    app: &App,
    data: &Path,
    note: &str,
    verdict: &str,
    given: Option<&str>,
) -> Result<(), String> {
    if verdict != "confirmed" && verdict != "notFixed" {
        return Err("A fix is confirmed or sent back.".to_owned());
    }
    let mut args = json!({"noteId": note, "author": author(app, "Edit"), "verdict": verdict});
    let text = given.unwrap_or("").trim();
    if !text.is_empty() {
        store::object(&mut args).insert("text".to_owned(), json!(text));
    }
    if let Err(error) = call(app, "mutation", "reviews:check", args).await {
        return Err(
            if error.contains("Could not find public function") || error.contains("reviews:check") {
                "Checking a fix from Edit needs Repack's latest update; do it on the review page for now.".to_owned()
            } else {
                error
            },
        );
    }
    let _ = poll(app, data).await;
    Ok(())
}

// ---------------------------------------------------------------- fixing (script/fixing.rs, turn_tools.rs)

pub fn is_open(note: &Value) -> bool {
    store::text(note, "status") != "done"
}

pub fn is_suggestion(note: &Value) -> bool {
    store::text(note, "intent") == "suggestion" || note.get("replacement").is_some()
}

pub fn note(data: &Path, id: &str) -> Option<Value> {
    load(data).get("notes")?.get(id).cloned()
}

/// Takes notes to fix: the ids this computer got (not replies, done, or under another run's claim).
pub async fn claim(app: &App, notes: &[String]) -> Result<Vec<String>, String> {
    let notes = notes.get(..100).unwrap_or(notes);
    let value = call(
        app,
        "mutation",
        "reviews:claim",
        json!({"noteIds": notes, "by": by(app), "machine": crate::accounts::machine_id(), "manual": true}),
    )
    .await?;
    Ok(value
        .get("claimed")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect())
}

/// Lets go of notes a turn couldn't get to, so a later one may take them.
pub async fn release(app: &App, notes: &[String]) -> Result<(), String> {
    call(
        app,
        "mutation",
        "reviews:release",
        json!({"noteIds": notes, "by": by(app)}),
    )
    .await
    .map(|_| ())
}

/// The grant can take time. Return a fresh copy of the full conversation
/// from the same read that records the attempts, independent of note count.
pub(super) fn mark_tried(
    data: &Path,
    script: &str,
    notes: &[String],
) -> Result<Vec<Value>, String> {
    try_change(data, |known| {
        for id in notes {
            let tries = field(known, "attempts")
                .get(id)
                .and_then(Value::as_u64)
                .unwrap_or(0);
            field(known, "attempts").insert(id.clone(), json!(tries + 1));
            field(known, "tried").insert(id.clone(), json!(now_ms()));
        }
        selected(known, script)
    })
}

/// How a note ended, as the review keeps it.
#[derive(Clone, Debug)]
pub struct Mark {
    pub version: i64,
    /// What changed, for the review page to mark.
    pub ranges: Vec<Value>,
    pub summary: String,
    /// A suggestion's: "accepted" or "rejected".
    pub outcome: Option<&'static str>,
}

/// Marks a note done on its review, and here. A mark the review couldn't take is owed to it and tried at each poll, so
/// the note is never fixed twice: whether it landed.
pub async fn resolve(app: &App, data: &Path, id: &str, mark: &Mark) -> bool {
    let owed = json!({"version": mark.version, "ranges": mark.ranges, "summary": mark.summary, "outcome": mark.outcome, "at": now_ms()});
    let landed = send_mark(app, id, &owed).await;
    if let Err(error) = &landed {
        diag::warn(
            "script",
            &format!(
                "review note {id}: marking it done on the review failed, so it's owed: {error}"
            ),
        );
    }
    // One write for both, so a stop between can't leave it done here with nothing owed.
    change(data, |known| {
        if let Some(note) = field(known, "notes").get_mut(id) {
            let fields = store::object(note);
            fields.insert("status".to_owned(), json!("done"));
            fields.insert("doneInVersion".to_owned(), json!(mark.version));
            fields.insert("changedRanges".to_owned(), json!(mark.ranges));
            fields.insert("fixSummary".to_owned(), json!(mark.summary));
            fields.insert("updatedAt".to_owned(), json!(now_ms()));
        }
        if landed.is_err() {
            field(known, "owed").insert(id.to_owned(), owed);
        }
    });
    landed.is_ok()
}

async fn send_mark(app: &App, id: &str, owed: &Value) -> Result<(), String> {
    let mut args = json!({"noteId": id, "version": owed.get("version"), "changedRanges": owed.get("ranges"), "fixSummary": owed.get("summary")});
    if let Some(outcome) = owed.get("outcome").filter(|one| one.is_string()) {
        store::object(&mut args).insert("outcome".to_owned(), outcome.clone());
    }
    call(app, "mutation", "reviews:resolve", args)
        .await
        .map(|_| ())
}

/// The owed marks, tried again: each one that lands is no longer owed; one whose note is gone is let go.
async fn pay_owed(app: &App, data: &Path, owed: Map<String, Value>) -> Result<(), String> {
    if owed.is_empty() {
        return Ok(());
    }
    let mut sent = HashSet::new();
    for (id, mark) in &owed {
        let landed = send_mark(app, id, mark).await;
        if let Err(error) = landed {
            diag::warn(
                "script",
                &format!("review note {id}: still couldn't be marked on the review: {error}"),
            );
        } else {
            sent.insert(id.clone());
        }
    }
    settle_marks(data, owed, &sent)
}

fn settle_marks(
    data: &Path,
    owed: Map<String, Value>,
    sent: &HashSet<String>,
) -> Result<(), String> {
    // One write for the batch. A newer mark made while the cloud answered
    // still needs to reach the review, even if the previous one went through.
    try_change(data, |known| {
        for (id, mark) in owed {
            if (sent.contains(&id) || !field(known, "notes").contains_key(&id))
                && field(known, "owed").get(&id) == Some(&mark)
            {
                field(known, "owed").remove(&id);
            }
        }
    })
}

/// A reply the agent writes while fixing (why a note is left), signed as the agent, never as the person signed in.
pub async fn agent_reply(app: &App, data: &Path, note: &str, text: &str) -> Result<(), String> {
    call(
        app,
        "mutation",
        "reviews:reply",
        json!({"noteId": note, "text": text, "author": "Edit's agent"}),
    )
    .await?;
    let _ = poll(app, data).await;
    Ok(())
}

/// Deletes a note left from Edit, with its replies.
pub async fn delete_note(app: &App, data: &Path, note: &str) -> Result<(), String> {
    call(
        app,
        "mutation",
        "reviews:deleteNote",
        json!({"noteId": note}),
    )
    .await?;
    let _ = poll(app, data).await;
    Ok(())
}

// ---------------------------------------------------------------- sharing

/// What the review page shows: refused when the import isn't done or there's nothing yet.
fn shareable(script: &Value) -> Result<Vec<Value>, Stopped> {
    if store::text(script, "status") != "ready" {
        return Err(Stopped::Refused(
            "Share a script once its import has finished.".to_owned(),
        ));
    }
    let found = blocks::blocks_of(script);
    if found.is_empty() {
        return Err(Stopped::Refused(
            "There's nothing in the script to share yet.".to_owned(),
        ));
    }
    Ok(found)
}

/// The review page plays the preview from the cloud, so sharing waits until that preview is verified there.
async fn preview_in_cloud(app: &App, data: &Path, id: &str, dir: &Path) -> Result<(), Stopped> {
    match app
        .script
        .sync
        .file_key(data, id, "proxy.mp4")
        .filter(|kept| !kept.key.is_empty())
    {
        Some(kept) => {
            let found = cloud::head(app, &kept.key).await.map_err(|problem| {
                Stopped::Failed(format!("Couldn't verify its preview in the cloud ({}). Check the connection, then share again.", problem.message))
            })?;
            if found != Some(kept.size) || !app.script.sync.same_as_here(data, id, "proxy.mp4") {
                return Err(Stopped::PreviewNotUp(PREVIEW_GOING_UP.to_owned()));
            }
            Ok(())
        }
        None if store::proxy_path(dir).is_file() => {
            Err(Stopped::PreviewNotUp(PREVIEW_GOING_UP.to_owned()))
        }
        None => Ok(()),
    }
}

/// `preview_in_cloud`, waited for while the preview is still going up from this computer; the share's Cancel ends
/// the wait.
async fn preview_up(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    dir: &Path,
    script: &Value,
) -> Result<(), Stopped> {
    let began = now_ms();
    let mut said = String::new();
    loop {
        match preview_in_cloud(app, data, id, dir).await {
            Err(Stopped::PreviewNotUp(_)) => {}
            other => return other,
        }
        let (every, grace, most) = *PREVIEW_WAIT.lock();
        let waited = now_ms().saturating_sub(began);
        let going = app.script.sync.footage_going(data, id, "proxy.mp4")
            || cloud::send_now(app, data, id, "proxy.mp4");
        let state = app.script.sync.footage_state(data, id, "proxy.mp4");
        let where_now = super::preview_line(&state, now_ms());
        if u128::from(waited) > most.as_millis()
            || (!going && u128::from(waited) >= grace.as_millis())
        {
            return Err(Stopped::PreviewNotUp(if going {
                format!("Its preview is still going up to the cloud ({where_now}). Share it again once it's there.")
            } else {
                "Its preview isn't in the cloud yet and isn't queued to go up from here. Share it again once it's there.".to_owned()
            }));
        }
        app.script.reviews.waits(id);
        if where_now != said {
            if said.is_empty() {
                diag::info(
                    "script",
                    &format!(
                        "{}: its preview isn't in the cloud yet ({where_now}); the share waits for it",
                        cloud::named(id, store::text(script, "title"))
                    ),
                );
            }
            said.clone_from(&where_now);
            app.script
                .reviews
                .mark(id, &format!("waiting for its preview: {where_now}"));
        }
        app.script.sync.sync_soon();
        let waited_until = now_ms() + every.as_millis() as u64;
        while now_ms() < waited_until {
            app.script.reviews.halt(id)?;
            tokio::time::sleep(Duration::from_millis(100).min(every)).await;
        }
        app.script.reviews.halt(id)?;
    }
}

/// What the review page shows and plays: the blocks, the outline rail against the format's target, and the preview
/// the clips play from (put under the review, again only when it changed).
async fn meta_of(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    script: &Value,
    found: &[Value],
    track: bool,
) -> Result<Value, Stopped> {
    let mut meta = json!({
        "format": "footage",
        "revision": script.get("revision").cloned().unwrap_or(json!(1)),
        "outline": blocks::outline(script, found),
    });
    if let Some([low, aim, high]) = blocks::target_ms(script) {
        let fields = store::object(&mut meta);
        fields.insert("targetMs".to_owned(), json!(aim));
        fields.insert("targetRangeMs".to_owned(), json!([low, high]));
    }
    let reviews = &app.script.reviews;
    let dir = store::script_dir(data, id).map_err(|error| Stopped::Failed(error.message))?;
    if track && !store::proxy_path(&dir).is_file() {
        reviews.begin(id, "fetch");
    }
    let proxy = super::storage::preview_here(app, data, id, None, true).await?;
    let size = std::fs::metadata(&proxy).map_or(0, |meta| meta.len());
    if track {
        reviews.moved(id, "fetch", size, size);
    }
    let key = format!("{SCRIPT_KEYS}reviews/{id}/preview.mp4");
    if track {
        reviews.begin(id, "footage");
    }
    reviews.halt(id)?;
    let there = cloud::head(app, &key)
        .await
        .map_err(|problem| Stopped::Failed(problem.message))?;
    if there == Some(size) {
        if track {
            reviews.skip(id, "footage");
        }
    } else {
        let report: Option<crate::cloud::Report> = track.then(|| {
            let (app, id) = (Arc::clone(app), id.to_owned());
            Arc::new(move |done: u64, total: u64| {
                app.script.reviews.moved(&id, "footage", done, total);
            }) as crate::cloud::Report
        });
        cloud::put_file(app, id, &key, &proxy, report)
            .await
            .map_err(|problem| Stopped::Failed(problem.message))?;
    }
    store::object(&mut meta).insert(
        "preview".to_owned(),
        json!({"key": key, "durationMs": script.get("durationMs").cloned().unwrap_or(json!(0)), "sizeBytes": size}),
    );
    store::object(&mut meta).insert("blocks".to_owned(), json!(found));
    if meta.to_string().len() > META_BYTES {
        let words: Map<String, Value> = found
            .iter()
            .filter(|block| {
                block
                    .get("words")
                    .and_then(Value::as_array)
                    .is_some_and(|all| !all.is_empty())
            })
            .map(|block| {
                (
                    store::text(block, "id").to_owned(),
                    block.get("words").cloned().unwrap_or(Value::Null),
                )
            })
            .collect();
        let key = format!(
            "{SCRIPT_KEYS}reviews/{id}/{}/words.json",
            crate::transcribe::uuid()
        );
        cloud::put_bytes(
            app,
            &key,
            Value::Object(words).to_string().into_bytes(),
            "application/json",
        )
        .await
        .map_err(|problem| Stopped::Failed(problem.message))?;
        let slim: Vec<Value> = found
            .iter()
            .map(|block| {
                let mut block = block.clone();
                store::object(&mut block).remove("words");
                block
            })
            .collect();
        let fields = store::object(&mut meta);
        fields.insert("blocks".to_owned(), json!(slim));
        fields.insert("wordsKey".to_owned(), json!(key));
        if meta.to_string().len() > META_BYTES {
            return Err(Stopped::Failed(
                "This script is too long to share in one review page.".to_owned(),
            ));
        }
    }
    Ok(meta)
}

/// Publishes the script as it stands: its first version, or the next under the same link.
async fn share_next(app: &Arc<App>, data: &Path, id: &str) -> Result<Value, Stopped> {
    let reviews = &app.script.reviews;
    let dir = store::script_dir(data, id).map_err(|error| Stopped::Failed(error.message))?;
    let script = store::read(&dir).map_err(|error| Stopped::Failed(error.message))?;
    if let Some(running) = reviews.sharing.lock().get_mut(id) {
        let title = store::text(&script, "title").trim();
        running.name = Some(if title.is_empty() {
            "Script".to_owned()
        } else {
            title.to_owned()
        });
    }
    let found = shareable(&script)?;
    reviews.halt(id)?;
    let next = script
        .get("review")
        .and_then(|review| review.get("version"))
        .and_then(Value::as_i64)
        .unwrap_or(0)
        + 1;
    let snapshot = script.to_string();
    let here = store::proxy_path(&dir).is_file();
    let preview_bytes = if here {
        std::fs::metadata(store::proxy_path(&dir))
            .ok()
            .map(|meta| meta.len())
    } else {
        app.script
            .sync
            .file_key(data, id, "proxy.mp4")
            .map(|kept| kept.size)
    };
    let mut steps: Vec<(&'static str, Option<u64>)> =
        vec![("check", None), ("script", Some(snapshot.len() as u64))];
    if !here {
        steps.push(("fetch", preview_bytes));
    }
    steps.push(("footage", preview_bytes));
    steps.push(("publish", None));
    reviews.plan(id, next, steps);
    reviews.begin(id, "check");
    preview_up(app, data, id, &dir, &script).await?;
    reviews.halt(id)?;
    let key = format!("{SCRIPT_KEYS}reviews/{id}/v{next}/script.json");
    reviews.begin(id, "script");
    cloud::put_bytes(app, &key, snapshot.into_bytes(), "application/json")
        .await
        .map_err(|problem| Stopped::Failed(problem.message))?;
    reviews.halt(id)?;
    let meta = meta_of(app, data, id, &script, &found, true).await?;
    reviews.halt(id)?;
    reviews.begin(id, "publish");
    let title = store::text(&script, "title").to_owned();
    let value = call(
        app,
        "mutation",
        "reviews:publish",
        json!({"sourceId": id, "title": title, "kind": "script", "key": key, "meta": meta, "sourceRev": script.get("revision").cloned().unwrap_or(json!(1)), "by": by(app)}),
    )
    .await
    .map_err(|error| {
        diag::error("script", &format!("{}: couldn't share: {error}", cloud::named(id, &title)));
        Stopped::Failed(error)
    })?;
    let (Some(review), Some(url)) = (
        value
            .get("reviewId")
            .and_then(Value::as_str)
            .map(str::to_owned),
        value.get("url").and_then(Value::as_str).map(str::to_owned),
    ) else {
        return Err(Stopped::Failed(
            "Repack published the review but sent no link.".to_owned(),
        ));
    };
    let version = value
        .get("version")
        .and_then(Value::as_f64)
        .map_or(1, |one| one.trunc() as i64);
    diag::info(
        "script",
        &format!(
            "{}: shared as v{version} ({} blocks) at {url}",
            cloud::named(id, &title),
            found.len()
        ),
    );
    let link = json!({"reviewId": review, "token": value.get("token").and_then(Value::as_str).unwrap_or(""), "url": url, "version": version, "revision": script.get("revision").cloned().unwrap_or(json!(1)), "sharedAt": now_ms()});
    let now = app
        .script
        .update(
            &dir,
            |kept| {
                store::object(kept).insert("review".to_owned(), link);
            },
            true,
        )
        .map_err(|error| Stopped::Failed(error.message))?;
    keep_shared(&dir, version, &found);
    change(data, |known| {
        field(known, "links").insert(review.clone(), json!(id));
        field(known, "approved").remove(id);
    });
    Ok(now)
}

/// Starts sharing a script on its own: refused at once when it's already being shared, its link is being deleted or
/// Claude is on it. Ends with the share, answered on `done`.
pub fn start_share(
    app: &Arc<App>,
    data: &Path,
    id: &str,
) -> Result<tokio::sync::oneshot::Receiver<Result<Value, Stopped>>, String> {
    let reviews = &app.script.reviews;
    if reviews.sharing.lock().contains_key(id) {
        return Err(
            "This script is already being shared: it carries on if you close this.".to_owned(),
        );
    }
    if reviews.removing.lock().contains(id) {
        return Err(
            "This script's review link is being deleted: share it again once that's done."
                .to_owned(),
        );
    }
    if app.script.jobs.running(id) {
        return Err(
            "Claude is still working on this script. Share it when that's done.".to_owned(),
        );
    }
    reviews.sharing.lock().insert(
        id.to_owned(),
        Running {
            started_at: now_ms(),
            stage: stage_of("check").to_owned(),
            ..Running::default()
        },
    );
    reviews.dropped.lock().remove(id);
    reviews.failed.lock().remove(id);
    reviews.waiting_preview.lock().remove(id);
    reviews.landed.lock().remove(id);
    let (tell, done) = tokio::sync::oneshot::channel();
    let (app, data, id) = (Arc::clone(app), data.to_path_buf(), id.to_owned());
    tokio::spawn(async move {
        let mut shared = share_next(&app, &data, &id).await;
        let reviews = &app.script.reviews;
        if reviews.dropped.lock().contains(&id) {
            shared = Err(Stopped::Cancelled);
        }
        let now = now_ms();
        match &shared {
            Ok(script) => {
                if let Some(running) = reviews.sharing.lock().get_mut(&id) {
                    for step in &mut running.steps {
                        if step.state != "done" {
                            step.state = "done";
                            step.ended_at = Some(now);
                            step.started_at = step.started_at.or(Some(now));
                        }
                    }
                    let version = script
                        .get("review")
                        .and_then(|review| review.get("version"))
                        .and_then(Value::as_i64)
                        .or(running.version)
                        .unwrap_or(1);
                    let steps: Vec<Value> =
                        running.steps.iter().map(|step| shown(step, now)).collect();
                    reviews.landed.lock().insert(
                        id.clone(),
                        json!({"at": now, "version": version, "steps": steps}),
                    );
                }
            }
            Err(Stopped::Cancelled) => {
                reviews.failed.lock().insert(
                    id.clone(),
                    json!({"error": "Cancelled.", "at": now, "why": "cancelled"}),
                );
            }
            Err(Stopped::Refused(message)) => {
                reviews.failed.lock().insert(
                    id.clone(),
                    json!({"error": message, "at": now, "why": "refused"}),
                );
            }
            Err(Stopped::PreviewNotUp(message)) => {
                reviews.failed.lock().insert(
                    id.clone(),
                    json!({"error": message, "at": now, "why": "refused"}),
                );
                reviews
                    .waiting_preview
                    .lock()
                    .insert(id.clone(), data.clone());
            }
            Err(Stopped::Failed(message)) => {
                let step = reviews.sharing.lock().get(&id).and_then(|running| {
                    running
                        .steps
                        .iter()
                        .find(|one| one.state == "current")
                        .map(|one| one.kind)
                });
                let mut failed = json!({"error": message, "at": now});
                if let Some(step) = step {
                    store::object(&mut failed).insert("step".to_owned(), json!(step));
                }
                reviews.failed.lock().insert(id.clone(), failed);
                diag::warn("script", &format!("sharing {id}: {message}"));
            }
        }
        reviews.sharing.lock().remove(&id);
        reviews.dropped.lock().remove(&id);
        let _ = tell.send(shared);
    });
    Ok(done)
}

/// Makes the script as it is now the review's only version, v1, on the same link: later versions go, every note moves
/// onto v1.
pub async fn compress(app: &Arc<App>, data: &Path, id: &str) -> Result<Value, String> {
    if app.script.jobs.running(id) {
        return Err(
            "Claude is still working on this script. Make it v1 when that's done.".to_owned(),
        );
    }
    let dir = store::script_dir(data, id).map_err(|error| error.message)?;
    let script = store::read(&dir).map_err(|error| error.message)?;
    let link = script
        .get("review")
        .filter(|one| one.is_object())
        .cloned()
        .ok_or("Share the script first: there's no review to make v1.")?;
    let found = shareable(&script).map_err(|stopped| stopped.message())?;
    preview_in_cloud(app, data, id, &dir)
        .await
        .map_err(|stopped| stopped.message())?;
    let key = format!("{SCRIPT_KEYS}reviews/{id}/v1/script.json");
    cloud::put_bytes(
        app,
        &key,
        script.to_string().into_bytes(),
        "application/json",
    )
    .await
    .map_err(|problem| problem.message)?;
    let meta = meta_of(app, data, id, &script, &found, false)
        .await
        .map_err(|stopped| stopped.message())?;
    let answer = call(
        app,
        "mutation",
        "reviews:compress",
        json!({"sourceId": id, "key": key, "meta": meta, "sourceRev": script.get("revision").cloned().unwrap_or(json!(1)), "by": by(app)}),
    )
    .await
    .map_err(|error| {
        if error.contains("Could not find public function") {
            "Making a review v1 needs Repack's latest update.".to_owned()
        } else {
            error
        }
    })?;
    let removed: Vec<String> = answer
        .get("removed")
        .and_then(Value::as_array)
        .map(|all| {
            all.iter()
                .filter_map(Value::as_i64)
                .map(|one| one.to_string())
                .collect()
        })
        .unwrap_or_default();
    diag::info(
        "script",
        &format!(
            "{}: made v1 on the same link ({} blocks), removing v{} at {}",
            cloud::named(id, store::text(&script, "title")),
            found.len(),
            removed.join(", v"),
            store::text(&link, "url")
        ),
    );
    let revision = script.get("revision").cloned().unwrap_or(json!(1));
    let now = app
        .script
        .update(
            &dir,
            |kept| {
                let mut review = link.clone();
                let fields = store::object(&mut review);
                fields.insert("version".to_owned(), json!(1));
                fields.insert("revision".to_owned(), revision);
                fields.insert("sharedAt".to_owned(), json!(now_ms()));
                store::object(kept).insert("review".to_owned(), review);
            },
            true,
        )
        .map_err(|error| error.message)?;
    keep_shared(&dir, 1, &found);
    change(data, |known| {
        field(known, "approved").remove(id);
    });
    Ok(now)
}

/// Deletes the script's review link for good: Repack's review, every version, note and reply, its files under
/// `SCRIPT_KEYS` + `reviews/<id>/`, and what this Mac kept of it. Refused while it's being shared or Claude is on it.
pub async fn remove_link(app: &Arc<App>, data: &Path, id: &str) -> Result<Value, String> {
    let reviews = &app.script.reviews;
    if reviews.sharing.lock().contains_key(id) {
        return Err(
            "This script is being shared now: delete the link once that's done.".to_owned(),
        );
    }
    if app.script.jobs.running(id) {
        return Err(
            "Claude is still working on this script. Delete the link when that's done.".to_owned(),
        );
    }
    let dir = store::script_dir(data, id).map_err(|error| error.message)?;
    let link = store::read(&dir)
        .map_err(|error| error.message)?
        .get("review")
        .filter(|one| one.is_object())
        .cloned()
        .ok_or("This script has no review link to delete.")?;
    if !reviews.removing.lock().insert(id.to_owned()) {
        return Err("This script's review link is already being deleted.".to_owned());
    }
    let done = async {
        let answer = call(app, "mutation", "reviews:remove", json!({"sourceId": id}))
            .await
            .map_err(|error| {
                if error.contains("Could not find public function") {
                    "Deleting a review link needs the cloud's latest update.".to_owned()
                } else {
                    error
                }
            })?;
        let keys: Vec<String> = answer
            .get("keys")
            .and_then(Value::as_array)
            .map(|all| {
                all.iter()
                    .filter_map(|one| one.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let deleted = cloud::remove_under(app, &format!("{SCRIPT_KEYS}reviews/{id}/"), &keys)
            .await
            .unwrap_or(0);
        let now = app
            .script
            .update(
                &dir,
                |kept| {
                    store::object(kept).remove("review");
                },
                true,
            )
            .map_err(|error| error.message)?;
        let _ = std::fs::remove_file(dir.join(SHARED_TEXT));
        let review = store::text(&link, "reviewId").to_owned();
        change(data, |known| {
            let links = known.get("links").cloned().unwrap_or_else(|| json!({}));
            let gone: Vec<String> = field(known, "notes")
                .iter()
                .filter(|(_, kept)| {
                    store::text(kept, "reviewId") == review
                        || kept.get("scriptId").and_then(Value::as_str).or_else(|| {
                            links
                                .get(store::text(kept, "reviewId"))
                                .and_then(Value::as_str)
                        }) == Some(id)
                })
                .map(|(note, _)| note.clone())
                .collect();
            for note in &gone {
                field(known, "notes").remove(note);
                field(known, "tried").remove(note);
                field(known, "attempts").remove(note);
            }
            field(known, "links").remove(&review);
            field(known, "approved").remove(id);
        });
        reviews.failed.lock().remove(id);
        diag::info(
            "script",
            &format!(
                "{}: review link deleted ({}; {deleted} files deleted)",
                cloud::named(id, store::text(&now, "title")),
                store::text(&link, "url")
            ),
        );
        Ok(now)
    }
    .await;
    reviews.removing.lock().remove(id);
    done
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn a_note_as_repack_sends_it() {
        let note = note_of(&json!({"_id": "n1", "reviewId": "r1", "version": 2.0, "text": "Cut this", "attempt": {"at": 5.0}, "notFixed": {"at": 9.0, "version": 2}, "intent": "cut", "createdAt": 3})).unwrap();
        assert_eq!(note["id"], "n1");
        assert_eq!(note["version"], 2);
        assert_eq!(note["attempted"], true);
        assert_eq!(note["notFixedAt"], 9);
        assert_eq!(note["intent"], "cut");
        assert_eq!(note["author"], "Reviewer");
        assert!(note_of(&json!({"text": "no ids"})).is_none());
    }

    #[test]
    fn a_shares_steps_say_how_far_it_is() {
        let steps = vec![
            json!({"kind": "check", "state": "done"}),
            json!({"kind": "footage", "state": "current", "total": 100, "done": 25}),
            json!({"kind": "publish", "state": "waiting"}),
        ];
        let (progress, _) = overall(&steps);
        assert_eq!(progress, json!(0.25));
    }
}

#[cfg(test)]
mod note_tests {
    use super::*;
    use crate::review_notes::Replies;

    #[test]
    fn a_late_receipt_only_clears_the_marks_actually_sent() {
        let home = tempfile::tempdir().unwrap();
        let data = home.path();
        let mut old = Map::new();
        for id in ["ok", "newer", "offline", "deleted"] {
            old.insert(id.to_owned(), json!({"version": 1}));
        }
        change(data, |state| {
            field(state, "owed").extend(old.clone());
            field(state, "owed").insert("newer".into(), json!({"version":2}));
            for id in ["ok", "newer", "offline"] {
                field(state, "notes").insert(id.to_owned(), json!({"id":id}));
            }
        });
        settle_marks(data, old, &HashSet::from(["newer".into(), "ok".into()])).unwrap();
        assert_eq!(
            load(data)["owed"],
            json!({"offline":{"version":1}, "newer":{"version":2}})
        );
    }

    #[test]
    fn a_claim_reads_the_latest_thread_once_and_stays_in_its_script() {
        let home = tempfile::tempdir().unwrap();
        let data = home.path();
        change(data, |known| {
            known.insert("approved".into(), json!({"other":{"version": 7}}));
            known.insert("links".into(), json!({"review":"story"}));
            known.insert(
                "notes".into(),
                json!({
                    "a":{"id":"a","scriptId":"story","createdAt":1},
                    "other":{"scriptId":"other","reviewId":"review","parentId":"a","createdAt":2},
                    "r":{"reviewId":"review","parentId":"a","createdAt":3,"text":"first"}
                }),
            );
        });
        let page = sheet(data, "story");
        assert_eq!(page.notes.len(), 2);
        assert!(page.approved.is_null());
        change(data, |known| {
            field(known, "notes").insert(
                "late".into(),
                json!({"reviewId":"review","parentId":"a","createdAt":4,"text":"late"}),
            );
        });
        let fresh = mark_tried(data, "story", &["a".into()]).unwrap();
        let replies = Replies::new(&fresh);
        let texts: Vec<_> = replies.under("a").map(|r| store::text(r, "text")).collect();
        assert_eq!(texts, ["first", "late"]);
        assert_eq!(load(data).get("attempts"), Some(&json!({"a":1})));
    }
}
