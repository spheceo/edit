//! Cloud projects (cloud_projects.ts, sync_core.ts): with cloud on, projects are kept in Convex (Edit's `edit:`
//! functions, through the relay), so a teammate can open one on their Mac and carry on where someone else stopped.
//!
//! One machine edits a project at a time: it holds the project's lock, a two-minute lease renewed every 30 s, and
//! every write to a cloud project goes through the store's gate (`may_write`), which refuses one another machine
//! holds. The lock follows presence: held while an editor has the project open here (its heartbeat), or a write was
//! just made here with nobody looking (LINGER); it goes when the editor closes, Edit quits, or the heartbeat stops
//! (VIEWER_TTL). Another machine takes it only by Take over, and this one hears so within a renewal.
//!
//! What this machine knows lives in the data folder: `cloud.json` (`{holder?}`) and `cloud/projects.json` (per cloud
//! project: the cloud rev its copy is based on, whether it has changes not pushed yet, its lock token, the push sent
//! last and not answered yet, and whether someone worked on it here). The loop (`start`) pushes changes 6 s after the
//! last one (the JSON uploaded to Convex's storage, then `commitProject` on the base rev), renews and releases locks,
//! retries with backoff while offline, and watches a project someone else holds so the editor refreshes when they
//! let go. Saves never wait on the network: they land on disk and are queued.
//!
//! Locks: Unknown (not asked this session), Provisional (a new project, or the cloud couldn't be reached: edits
//! allowed and pushed once the lock is ours), Held, Elsewhere (read-only). Losing the lock with unpushed changes, or a
//! commit refused as a `conflict`, keeps this machine's version aside (`projects/kept/<id>/`) and takes the cloud's.
//! A push is written down before it's sent (`Saved.attempt`), so one whose answer was lost is known as this
//! machine's own on the next look and never counts as a conflict.
//!
//! A test build (not a release, or a home that isn't `~/.edit`) talking to the team's relay opens the team's
//! projects read-only (`guards_team_projects`); `EDIT_PROD_LOCKS=1` lets it on purpose.
//!
//! An agent turn or a script's import running here keeps the lock (`working_here`); a turn stops when someone else
//! takes over (agent.rs). Preparing, queued and running effects keep a held lock through placement.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use edit_core::{Creator, Project};
use parking_lot::{Condvar, Mutex};
use serde::Serialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;

use crate::cloud::{ConvexFailure, ConvexKind};
use crate::files::{now_ms, read_state};
use crate::{diag, App};

pub const SETTINGS: &str = "cloud.json";
pub const STATE_DIR: &str = "cloud";
pub const STATE: &str = "projects.json";
/// Who a guarded Edit is told holds a team project.
pub const GUARDED: &str = "A test build of Edit";
/// How many unanswered pushes on one base are remembered.
pub const EARLIER_KEPT: usize = 8;
/// A push this long is said in the log as it ends.
const PUSH_SAID_MS: u64 = 30_000;
/// Bodies read by `cloud_body` kept, the newest read last.
const BODIES_KEPT: usize = 40;

/// The timings the lock and the pushes run on, in ms (sync_core.ts `TIMING`; tests shorten them).
#[derive(Clone, Debug)]
pub struct SyncTiming {
    pub heartbeat: u64,
    pub viewer_ttl: u64,
    pub renew_every: u64,
    pub lease: u64,
    pub quick: u64,
    pub renew_call: u64,
    pub renew_retry: u64,
    pub slow: u64,
    pub quit_budget: u64,
    pub quit_call: u64,
    pub linger: u64,
    pub debounce: u64,
    pub check_every: u64,
    pub backoff_max: u64,
    /// The loop's nap between looks.
    pub nap: u64,
    /// How long after an open the page's block prefetch starts.
    pub prefetch_after: u64,
}

impl Default for SyncTiming {
    fn default() -> Self {
        Self {
            heartbeat: 30_000,
            viewer_ttl: 75_000,
            renew_every: 30_000,
            lease: 120_000,
            quick: 15_000,
            renew_call: 25_000,
            renew_retry: 5_000,
            slow: 180_000,
            quit_budget: 5_000,
            quit_call: 4_000,
            linger: 15_000,
            debounce: 6_000,
            check_every: 30_000,
            backoff_max: 60_000,
            nap: 1_000,
            // The page's own first asks go out first; what's read ahead gives way to them after (blocks.rs).
            prefetch_after: 250,
        }
    }
}

/// The relations the timings must keep, each one broken said in words (none: all kept).
pub fn timing_problems(t: &SyncTiming) -> Vec<&'static str> {
    let mut out = Vec::new();
    if t.viewer_ttl <= 2 * t.heartbeat {
        out.push("an editor must be able to miss a heartbeat: VIEWER_TTL > 2 × HEARTBEAT");
    }
    if 2 * (t.renew_every + t.quick) >= t.lease {
        out.push("the lease must outlast two failed renewals: 2 × (RENEW_EVERY + QUICK) < LEASE");
    }
    if 2 * (t.renew_every + t.renew_call) >= t.lease {
        out.push("the lease must outlast two renewals that took all their time");
    }
    if t.renew_every > t.heartbeat {
        out.push("a take-over must be heard within a heartbeat: RENEW_EVERY ≤ HEARTBEAT");
    }
    if t.quit_call >= t.quit_budget {
        out.push("one call must fit in the quit budget: QUIT_CALL < QUIT_BUDGET");
    }
    if t.linger >= t.viewer_ttl {
        out.push("nobody here holds a lock shorter than an editor does: LINGER < VIEWER_TTL");
    }
    if t.debounce >= t.renew_every {
        out.push("a push goes before the next renewal: DEBOUNCE < RENEW_EVERY");
    }
    if t.check_every > t.heartbeat {
        out.push("someone else's lock is looked at within a heartbeat: CHECK_EVERY ≤ HEARTBEAT");
    }
    out
}

// ── Who holds a lock ──

/// This data folder's holder id, made once and kept in `<home>/holder-id`.
pub fn holder_id(home: &Path) -> String {
    let path = home.join("holder-id");
    if let Ok(kept) = std::fs::read_to_string(&path) {
        let kept = kept.trim();
        if (8..=32).contains(&kept.len())
            && kept
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        {
            return kept.to_owned();
        }
    }
    let mut bytes = [0_u8; 6];
    let _ = getrandom::fill(&mut bytes);
    let made: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let _ = std::fs::create_dir_all(home);
    if let Err(error) = crate::files::write_atomic(&path, format!("{made}\n").as_bytes()) {
        diag::warn(
            "cloud",
            &format!("keeping this folder's holder id: {error}"),
        );
    }
    made
}

/// The holder as the cloud keeps it: the name teammates see, then this folder's id.
pub fn holder_label(name: &str, id: &str) -> String {
    let name: String = name.trim().chars().take(120).collect();
    let name = if name.is_empty() {
        "Someone".to_owned()
    } else {
        name
    };
    format!("{name} #{id}")
}

/// The name in a holder label, for people; a label from an older Edit as it is.
pub fn display_name(holder: &str) -> String {
    if let Some((name, tail)) = holder.rsplit_once(" #") {
        if (8..=32).contains(&tail.len())
            && tail
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        {
            return name.to_owned();
        }
    }
    holder.to_owned()
}

/// "Lauana's MacBook Pro #3f2a…" → "Lauana's Mac"; a computer named otherwise ("Sphe's PC") as it is.
pub fn made_on_name(holder: Option<&str>) -> Option<String> {
    let name = display_name(holder?).trim().to_owned();
    if name.is_empty() {
        return None;
    }
    for mark in ["'s", "’s"] {
        if let Some(at) = name.find(mark) {
            let after = name.get(at + mark.len()..).unwrap_or("");
            if after.is_empty() || !after.starts_with(|char: char| char.is_alphanumeric()) {
                let mac = after.contains("Mac");
                if let Some(owner) = name.get(..at).filter(|owner| mac && !owner.is_empty()) {
                    return Some(format!("{owner}'s Mac"));
                }
            }
        }
    }
    Some(name)
}

pub fn read_only(holder: &str) -> String {
    if holder == GUARDED {
        return "This Edit is a test build talking to the team's cloud, so the team's projects are read-only here."
            .to_owned();
    }
    format!(
        "{} is editing this project, so it's read-only here until they close it (or you take over in the editor).",
        display_name(holder)
    )
}

/// Whether an error is the relay refusing the sign-in.
pub fn sign_in_refused(message: &str) -> bool {
    message.trim_end().ends_with("(401)") || message.contains("Sign in to Edit")
}

// ── Pushes and conflicts ──

/// A push sent: the cloud rev it was based on and its body's hash, written down before it goes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Attempt {
    pub base: u64,
    pub hash: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub earlier: Vec<String>,
}

/// The attempt to write down for a push of `hash` on `base`, after `before`.
pub fn next_attempt(before: Option<&Attempt>, base: u64, hash: &str) -> Attempt {
    let Some(before) = before.filter(|before| before.base == base) else {
        return Attempt {
            base,
            hash: hash.to_owned(),
            earlier: Vec::new(),
        };
    };
    let mut earlier: Vec<String> = before
        .earlier
        .iter()
        .chain(std::iter::once(&before.hash))
        .filter(|one| one.as_str() != hash)
        .cloned()
        .collect();
    let drop = earlier.len().saturating_sub(EARLIER_KEPT);
    earlier.drain(..drop);
    Attempt {
        base,
        hash: hash.to_owned(),
        earlier,
    }
}

pub fn body_hash(body: &str) -> String {
    Sha256::digest(body.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Whether the cloud's rev is this machine's own push whose answer was lost.
pub fn is_own_save(attempt: Option<&Attempt>, rev: u64, landed: &str) -> bool {
    let Some(attempt) = attempt else {
        return false;
    };
    rev == attempt.base + 1
        && (attempt.hash == landed || attempt.earlier.iter().any(|one| one == landed))
}

/// What's kept on disk per cloud project.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Saved {
    pub rev: u64,
    pub dirty: bool,
    pub token: Option<String>,
    pub attempt: Option<Attempt>,
    pub worked: bool,
    /// Who signed out with these changes unsent: nobody else's Edit sends them (accounts/who.rs).
    pub left_by: Option<String>,
}

/// A Saved as serde reads it (defaults for what's missing), or `None` when it isn't one.
fn read_saved(value: &Value) -> Option<Saved> {
    let fields = value.as_object()?;
    let rev = match fields.get("rev") {
        None | Some(Value::Null) => 0,
        Some(rev) => rev.as_u64()?,
    };
    let dirty = match fields.get("dirty") {
        None | Some(Value::Null) => false,
        Some(dirty) => dirty.as_bool()?,
    };
    let token = match fields.get("token") {
        None | Some(Value::Null) => None,
        Some(token) => Some(token.as_str()?.to_owned()),
    };
    let worked = match fields.get("worked") {
        Some(Value::Bool(worked)) => *worked,
        None => token.is_some(),
        Some(_) => false,
    };
    let attempt = fields.get("attempt").and_then(|attempt| {
        let base = attempt.get("base")?.as_u64()?;
        let hash = attempt.get("hash")?.as_str()?.to_owned();
        let earlier = attempt
            .get("earlier")
            .and_then(Value::as_array)
            .map(|earlier| {
                earlier
                    .iter()
                    .filter_map(|one| one.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        Some(Attempt {
            base,
            hash,
            earlier,
        })
    });
    Some(Saved {
        rev,
        dirty,
        token,
        attempt,
        worked,
        left_by: fields
            .get("leftBy")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

#[derive(Serialize)]
struct SavedOut<'a> {
    rev: u64,
    dirty: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    token: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    attempt: Option<&'a Attempt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worked: Option<bool>,
    #[serde(rename = "leftBy", skip_serializing_if = "Option::is_none")]
    left_by: Option<&'a str>,
}

fn write_saved(saved: &Saved) -> SavedOut<'_> {
    SavedOut {
        rev: saved.rev,
        dirty: saved.dirty,
        token: saved.token.as_deref(),
        attempt: saved.attempt.as_ref(),
        worked: (saved.worked || saved.token.is_some()).then_some(saved.worked),
        left_by: saved.left_by.as_deref().filter(|_| saved.dirty),
    }
}

/// Writes `text` atomically, readable by this user only (it may hold lock tokens).
pub fn write_private(path: &Path, text: &str) -> Result<(), String> {
    use std::io::Write;
    // Fresh, exclusive 0600 files. A per-process name can collide across
    // simultaneous saves, or follow a stale symlink on PID reuse.
    let written = (|| -> std::io::Result<()> {
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(text.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|e| e.error)?;
        Ok(())
    })();
    written.map_err(|error| format!("saving {}: {error}", path.display()))
}

/// The holder of `cloud.json`, if it names one.
pub fn read_settings(home: &Path) -> Option<String> {
    let text = std::fs::read_to_string(home.join(SETTINGS)).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value.get("holder")?.as_str().map(str::to_owned)
}

/// What `cloud/projects.json` keeps.
pub fn read_saved_state(home: &Path) -> Vec<(String, Saved)> {
    let path = home.join(STATE_DIR).join(STATE);
    let value = match read_state(&path) {
        Ok(Some(value)) => value,
        Ok(None) => return Vec::new(),
        Err(message) => {
            diag::warn("cloud", &message);
            return Vec::new();
        }
    };
    let Some(map) = value.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (id, given) in map {
        match read_saved(given) {
            Some(saved) => out.push((id.clone(), saved)),
            None => diag::warn(
                "cloud",
                &format!("{id}'s cloud state in {STATE} doesn't read: it's asked about again"),
            ),
        }
    }
    out
}

// ── The lock ──

/// Who may edit a cloud project, as far as this machine knows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lock {
    Unknown,
    Provisional,
    Held,
    Elsewhere(String),
}

impl Lock {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Provisional => "provisional",
            Self::Held => "held",
            Self::Elsewhere(_) => "elsewhere",
        }
    }
}

/// The next network job for a project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Pull,
    Media,
    Acquire,
    Push,
    Renew,
    Release,
    Check,
}

/// What a write may do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Permission {
    Allow,
    Refuse(String),
    Ask,
}

/// A cloud project's state on this machine.
#[derive(Clone, Debug)]
pub struct Entry {
    pub saved: Saved,
    pub lock: Lock,
    pub busy: Option<Step>,
    pub renewing: bool,
    pub edits: u64,
    pub changed_at: Option<u64>,
    pub renewed_at: Option<u64>,
    pub checked_at: Option<u64>,
    pub retry_at: Option<u64>,
    pub failures: u32,
    pub renew_retry_at: Option<u64>,
    pub renew_failures: u32,
    pub offline: bool,
    pub lapsed: bool,
    pub closing: bool,
    pub asking: bool,
    pub want_pull: bool,
    pub want_media: bool,
    pub viewers: HashMap<String, u64>,
    pub note: Option<String>,
    pub missing: Option<String>,
}

fn since(now: u64, at: u64) -> u64 {
    now.saturating_sub(at)
}

impl Entry {
    pub fn new(saved: Saved) -> Self {
        let lock = if saved.token.is_some() {
            Lock::Held
        } else {
            Lock::Unknown
        };
        Self {
            saved,
            lock,
            busy: None,
            renewing: false,
            edits: 0,
            changed_at: None,
            renewed_at: None,
            checked_at: None,
            retry_at: None,
            failures: 0,
            renew_retry_at: None,
            renew_failures: 0,
            offline: false,
            lapsed: false,
            closing: false,
            asking: false,
            want_pull: false,
            want_media: false,
            viewers: HashMap::new(),
            note: None,
            missing: None,
        }
    }

    /// A project made here (or moved to the cloud): pushed as rev 1, and worked on here from the start.
    pub fn fresh() -> Self {
        let mut entry = Self::new(Saved {
            rev: 0,
            dirty: true,
            worked: true,
            ..Saved::default()
        });
        entry.lock = Lock::Provisional;
        entry
    }

    /// Someone works on it here; whether that's new.
    pub fn worked_on(&mut self) -> bool {
        if self.saved.worked {
            return false;
        }
        self.saved.worked = true;
        true
    }

    pub fn watched(&self, now: u64, t: &SyncTiming) -> bool {
        self.viewers
            .values()
            .any(|seen| since(now, *seen) < t.viewer_ttl)
    }

    pub fn lingering(&self, now: u64, t: &SyncTiming) -> bool {
        self.changed_at.is_some_and(|at| since(now, at) < t.linger)
    }

    pub fn writable(&self, now: u64, t: &SyncTiming) -> bool {
        !matches!(self.lock, Lock::Elsewhere(_)) && self.write_paused(now, t).is_none()
    }

    /// Why a write waits while this machine's held lock may no longer be safe.
    pub fn write_paused(&self, at: u64, t: &SyncTiming) -> Option<String> {
        let unrenewed = self.unrenewed_for(at)?;
        if unrenewed < t.lease.saturating_sub(t.quick) {
            return None;
        }
        Some(format!(
            "this project's cloud lock hasn't been renewed for {} s, so its lease may have lapsed and another computer could be editing it; try again in a moment (writing resumes by itself when a renewal gets through)",
            (unrenewed + 500) / 1000
        ))
    }

    /// What to do next, if anything.
    pub fn step(&self, now: u64, working: bool, keeping: bool, t: &SyncTiming) -> Option<Step> {
        if self.busy.is_some() {
            return None;
        }
        let watched = self.watched(now, t);
        let held = self.lock == Lock::Held;
        let keeps = if working || (keeping && held) {
            true
        } else if self.closing {
            false
        } else {
            watched || self.lingering(now, t)
        };
        let letting_go = held && !self.saved.dirty && !keeps;
        if held && !letting_go && self.renew_due(now, t) {
            return Some(Step::Renew);
        }
        if self.retry_at.is_some_and(|at| now < at) {
            return None;
        }
        if self.want_pull {
            return Some(Step::Pull);
        }
        if self.want_media {
            return Some(Step::Media);
        }
        match &self.lock {
            Lock::Held => {
                let settled = self.closing
                    || self
                        .changed_at
                        .is_none_or(|at| since(now, at) >= t.debounce);
                if self.saved.dirty && settled {
                    return Some(Step::Push);
                }
                letting_go.then_some(Step::Release)
            }
            Lock::Unknown | Lock::Provisional => {
                (self.saved.dirty || working || self.asking || (watched && !self.closing))
                    .then_some(Step::Acquire)
            }
            Lock::Elsewhere(_) => {
                let due = self
                    .checked_at
                    .is_none_or(|at| since(now, at) >= t.check_every);
                (watched && due).then_some(Step::Check)
            }
        }
    }

    /// Why Edit's own work may not write it now, or `None` when it may.
    pub fn background_refusal(
        &self,
        on: bool,
        working: bool,
        now: u64,
        t: &SyncTiming,
    ) -> Option<String> {
        if self.lock == Lock::Provisional && self.saved.rev == 0 {
            return None;
        }
        if !on {
            return Some("signed out".to_owned());
        }
        if let Lock::Elsewhere(holder) = &self.lock {
            return Some(format!("{} is editing it", display_name(holder)));
        }
        if self.lock != Lock::Held {
            return Some("nobody here has it open".to_owned());
        }
        if self.renewed_at.is_none() {
            return Some("its lock isn't confirmed since Edit started".to_owned());
        }
        if self.write_paused(now, t).is_some() {
            return Some("its cloud lock may have lapsed while renewals fail".to_owned());
        }
        (!(self.saved.worked || working))
            .then(|| "it's only open here: nobody has changed it on this computer".to_owned())
    }

    pub fn renew_due(&self, now: u64, t: &SyncTiming) -> bool {
        if self.renew_retry_at.is_some_and(|at| now < at) {
            return false;
        }
        self.renewed_at
            .is_none_or(|at| since(now, at) >= t.renew_every)
    }

    /// A renewal couldn't reach the cloud: tried again soon. The second in a row is said.
    pub fn renew_failed(&mut self, now: u64, why: &str, t: &SyncTiming) -> Option<String> {
        self.offline = true;
        self.renew_failures += 1;
        self.renew_retry_at = Some(now + t.renew_retry);
        let unrenewed = self.unrenewed_for(now)?;
        if self.renew_failures != 2 {
            return None;
        }
        let left = t.lease.saturating_sub(unrenewed);
        let lease = if left > 0 {
            format!("its lease runs out in {} s", (left + 500) / 1000)
        } else {
            "its lease has run out".to_owned()
        };
        Some(format!(
            "its lock hasn't been renewed for {} s ({why}): {lease} unless a renewal gets through, and then another computer could take it",
            (unrenewed + 500) / 1000
        ))
    }

    pub fn unrenewed_for(&self, now: u64) -> Option<u64> {
        if self.lock != Lock::Held || self.renew_failures == 0 {
            return None;
        }
        self.renewed_at.map(|at| since(now, at))
    }

    /// Whether the held lock's lease needs renewing while another step runs.
    pub fn keep_alive_due(&self, now: u64, t: &SyncTiming) -> bool {
        if self.lock != Lock::Held || self.saved.token.is_none() || self.renewing {
            return false;
        }
        match self.busy {
            // Acquisition can still be downloading the project after the lease is held.
            None | Some(Step::Renew | Step::Release) => false,
            Some(_) => self
                .renewed_at
                .is_none_or(|at| since(now, at) >= t.renew_every),
        }
    }

    pub fn permission(&self, now: u64, t: &SyncTiming) -> Permission {
        match &self.lock {
            Lock::Held => self
                .write_paused(now, t)
                .map_or(Permission::Allow, Permission::Refuse),
            Lock::Provisional => Permission::Allow,
            Lock::Elsewhere(holder) => {
                if self
                    .checked_at
                    .is_none_or(|at| since(now, at) >= t.check_every)
                {
                    Permission::Ask
                } else {
                    Permission::Refuse(read_only(holder))
                }
            }
            Lock::Unknown => Permission::Ask,
        }
    }

    pub fn wrote(&mut self, now: u64) {
        self.edits += 1;
        self.changed_at = Some(now);
        self.closing = false;
        self.saved.dirty = true;
    }

    pub fn acquired(&mut self, token: String, now: u64) {
        self.saved.token = Some(token);
        self.lock = Lock::Held;
        self.lapsed = false;
        self.renewed_at = Some(now);
        if self.asking {
            self.saved.worked = true;
        }
        self.asking = false;
        self.succeeded();
    }

    pub fn elsewhere(&mut self, holder: String, now: u64) {
        self.saved.token = None;
        self.saved.worked = false;
        self.asking = false;
        self.lock = Lock::Elsewhere(holder);
        self.lapsed = false;
        self.checked_at = Some(now);
        self.closing = false;
        self.succeeded();
    }

    pub fn forget_lock(&mut self) {
        self.saved.token = None;
        self.lock = Lock::Unknown;
        self.lapsed = true;
    }

    pub fn released(&mut self) {
        self.saved.token = None;
        self.saved.worked = false;
        self.asking = false;
        self.lock = Lock::Unknown;
        self.lapsed = false;
        self.closing = false;
        self.renewed_at = None;
    }

    pub fn pushed(&mut self, rev: u64, edits: u64) {
        self.saved.rev = rev;
        if self.edits == edits {
            self.saved.dirty = false;
        }
        self.note = None;
        self.succeeded();
    }

    pub fn succeeded(&mut self) {
        self.offline = false;
        self.failures = 0;
        self.retry_at = None;
        self.renew_failures = 0;
        self.renew_retry_at = None;
        if self.note.as_deref().is_some_and(sign_in_refused) {
            self.note = None;
        }
    }

    pub fn unreachable(&mut self, now: u64, t: &SyncTiming) {
        self.offline = true;
        self.back_off(now, t);
        if self.lock == Lock::Unknown {
            self.lock = Lock::Provisional;
        }
    }

    pub fn failed(&mut self, message: String, now: u64, t: &SyncTiming) {
        self.note = Some(message);
        self.back_off(now, t);
    }

    pub fn back_off(&mut self, now: u64, t: &SyncTiming) {
        self.failures += 1;
        let power = self.failures.saturating_sub(1).min(8);
        let wait = (5_000_u64 << power).min(t.backoff_max);
        self.retry_at = Some(now + wait);
    }

    /// What the UI shows.
    pub fn status(&self, on: bool, now: u64, t: &SyncTiming) -> Value {
        let holder = match &self.lock {
            Lock::Elsewhere(holder) => Some(holder.clone()),
            _ => None,
        };
        let pushing = matches!(self.busy, Some(Step::Push | Step::Pull));
        let sync = if !on {
            "off"
        } else if holder.is_some() {
            "readonly"
        } else if pushing {
            "syncing"
        } else if self.offline {
            "offline"
        } else if self.note.is_some() {
            "error"
        } else if self.saved.dirty {
            "pending"
        } else {
            "synced"
        };
        let message: Vec<String> = [self.write_paused(now, t), self.note.clone()]
            .into_iter()
            .flatten()
            .collect();
        let mut out = json!({
            "cloud": true,
            "dirty": self.saved.dirty,
            "holder": holder.map(|holder| display_name(&holder)),
            "lock": self.lock.kind(),
            "writable": self.writable(now, t),
            "message": if message.is_empty() { Value::Null } else { Value::String(message.join(" ")) },
            "missing": self.missing,
            "on": on,
            "rev": self.saved.rev,
            "sync": sync,
        });
        if let (Some(unrenewed), Some(map)) = (self.unrenewed_for(now), out.as_object_mut()) {
            map.insert("unrenewed_s".to_owned(), json!((unrenewed + 500) / 1000));
        }
        out
    }
}

// ── Convex through the relay ──

pub enum Acquired {
    Got(String),
    HeldBy(String),
}

pub enum Renewed {
    Yes,
    Lost(Option<String>),
}

/// A cloud project's record in Convex.
#[derive(Clone, Debug)]
pub struct Meta {
    pub rev: u64,
    pub body_url: String,
    /// Who holds a live lease.
    pub holder: Option<String>,
    pub created_by: Option<Creator>,
    pub summary: Value,
    pub updated_by: Option<String>,
}

/// Convex's `createdBy` as a project's `created_by`.
pub fn creator_of(value: &Value) -> Option<Creator> {
    let sub = value.get("sub")?.as_str().filter(|sub| !sub.is_empty())?;
    let name = value.get("name")?.as_str()?;
    let picture = value
        .get("picture")
        .and_then(Value::as_str)
        .filter(|picture| !picture.is_empty())
        .map(str::to_owned);
    Some(Creator {
        sub: sub.to_owned(),
        name: name.to_owned(),
        picture,
    })
}

/// The holder of a lease that hasn't run out by this machine's clock.
pub fn live_holder(lock: &Value) -> Option<String> {
    let until = lock.get("until")?.as_u64()?;
    if until <= now_ms() {
        return None;
    }
    lock.get("holder")?.as_str().map(str::to_owned)
}

fn creator_value(creator: Option<&Creator>) -> Value {
    creator.map_or(Value::Null, |creator| {
        serde_json::to_value(creator).unwrap_or(Value::Null)
    })
}

/// What `commitProject` keeps beside a body, for listing without it.
pub fn summary(project: &Project) -> Value {
    let shape = crate::store::shape_of(project);
    let mut out = json!({
        "clips": project.clips.len(),
        "cloudMedia": project.media.iter().filter(|media| media.cloud.is_some()).count(),
        "durationFrames": project.duration(),
        "fps": project.settings.fps,
        "height": project.settings.height,
        "media": project.media.len(),
        "style": project.style,
        "subtitles": shape.subtitles,
        "footageOnly": shape.footage_only,
        "width": project.settings.width,
    });
    if let Some(map) = out.as_object_mut() {
        if project.origin.as_deref() == Some("dev") {
            map.insert("dev".to_owned(), Value::Bool(true));
            if project.shown {
                map.insert("shown".to_owned(), Value::Bool(true));
            }
        }
        if let Some(channel) = project.channel.as_ref().filter(|one| !one.is_empty()) {
            map.insert("channel".to_owned(), json!(channel));
        }
        if let Some(note) = project.note.as_ref().filter(|one| !one.is_empty()) {
            map.insert("note".to_owned(), json!(note));
        }
    }
    out
}

/// A cloud project's shape for kinds, from the summary its commits keep.
pub fn cloud_shape(given: &Value) -> crate::kinds::Shape {
    crate::kinds::Shape {
        style: given
            .get("style")
            .and_then(|style| serde_json::from_value(style.clone()).ok())
            .unwrap_or_default(),
        subtitles: given.get("subtitles") == Some(&Value::Bool(true)),
        footage_only: given.get("footageOnly") == Some(&Value::Bool(true)),
        channel: given
            .get("channel")
            .and_then(Value::as_str)
            .map(str::to_owned),
    }
}

/// Whether this Edit keeps off the team's projects: a build that isn't a release, or a release in a home that isn't
/// `~/.edit`, talking to the team's relay.
pub fn guards_team_projects(relay_url: &str, home: &Path) -> bool {
    if std::env::var("EDIT_PROD_LOCKS").as_deref() == Ok("1") {
        return false;
    }
    if relay_url.trim_end_matches('/') != crate::relay::DEFAULT_RELAY {
        return false;
    }
    let release = option_env!("EDIT_BUILD").is_some();
    let prod_home = crate::files::user_home().join(".edit");
    let test_home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf())
        != std::fs::canonicalize(&prod_home).unwrap_or(prod_home);
    !release || test_home
}

fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

fn field_str(value: &Value, name: &str) -> Option<String> {
    value.get(name).and_then(Value::as_str).map(str::to_owned)
}

/// A body read from the cloud, and the export keys it names.
#[derive(Clone, Debug)]
pub struct CloudBody {
    pub rev: u64,
    pub project: Arc<Project>,
    pub exports: std::collections::BTreeSet<String>,
}

// ── Cloud projects on this machine ──

/// The store's gate into cloud projects (store.rs `WriteGate`).
struct Gate(Weak<CloudProjects>);

/// Origins of Edit's own work nobody here asked for: never take a lock (cloud_projects.ts `background`).
const BACKGROUND: &[&str] = &["effects", "voice", "effect-renders"];
/// Origins of Edit's own upkeep: may take the lock, but nobody's work on the project.
const UPKEEP: &[&str] = &["old-copies"];

impl crate::store::WriteGate for Gate {
    fn may_write(&self, id: &str, origin: &str) -> Result<(), String> {
        let Some(projects) = self.0.upgrade() else {
            return Ok(());
        };
        if origin == "cloud" {
            return Ok(());
        }
        projects.may_write_blocking(id, BACKGROUND.contains(&origin), false)
    }

    fn wrote(&self, id: &str, origin: &str) {
        let Some(projects) = self.0.upgrade() else {
            return;
        };
        if origin == "cloud" {
            return;
        }
        projects.wrote(
            id,
            !BACKGROUND.contains(&origin) && !UPKEEP.contains(&origin),
        );
    }

    fn created(&self, id: &str) {
        if let Some(projects) = self.0.upgrade() {
            projects.created(id);
        }
    }
}

/// Cloud projects on this machine (one per server).
pub struct CloudProjects {
    home: PathBuf,
    holder: String,
    entries: Mutex<HashMap<String, Entry>>,
    step_finished: Condvar,
    writing: Mutex<()>,
    notify: Notify,
    stopped: AtomicBool,
    timing: Mutex<SyncTiming>,
    clock: Instant,
    app: OnceLock<Weak<App>>,
    runtime: OnceLock<tokio::runtime::Handle>,
    bodies: Mutex<VecDeque<(String, CloudBody)>>,
    made_on: Mutex<HashMap<String, Option<String>>>,
}

/// Clears the busy step even if the operation unwinds or an async caller is cancelled.
struct BusyStep {
    projects: Arc<CloudProjects>,
    id: String,
}

impl BusyStep {
    fn new(projects: &Arc<CloudProjects>, id: &str) -> Self {
        Self {
            projects: Arc::clone(projects),
            id: id.to_owned(),
        }
    }
}

impl Drop for BusyStep {
    fn drop(&mut self) {
        self.projects.with(&self.id, |entry| entry.busy = None);
    }
}

impl CloudProjects {
    /// Reads the setting and per-project state of `home`.
    pub fn open(home: &Path, machine: &str) -> Self {
        let given = std::env::var("EDIT_CLOUD_HOLDER").unwrap_or_default();
        let holder = if given.trim().is_empty() {
            let name = read_settings(home).unwrap_or_else(|| machine.to_owned());
            holder_label(&name, &holder_id(home))
        } else {
            given.trim().to_owned()
        };
        let entries = read_saved_state(home)
            .into_iter()
            .map(|(id, saved)| (id, Entry::new(saved)))
            .collect();
        Self {
            home: home.to_path_buf(),
            holder,
            entries: Mutex::new(entries),
            step_finished: Condvar::new(),
            writing: Mutex::new(()),
            notify: Notify::new(),
            stopped: AtomicBool::new(false),
            timing: Mutex::new(SyncTiming::default()),
            clock: Instant::now(),
            app: OnceLock::new(),
            runtime: OnceLock::new(),
            bodies: Mutex::new(VecDeque::new()),
            made_on: Mutex::new(HashMap::new()),
        }
    }

    pub fn timing(&self) -> SyncTiming {
        self.timing.lock().clone()
    }

    /// Changes the timings (tests).
    pub fn set_timing(&self, change: impl FnOnce(&mut SyncTiming)) {
        change(&mut self.timing.lock());
    }

    /// The monotonic clock entries run on (ms).
    pub fn now(&self) -> u64 {
        u64::try_from(self.clock.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Who holds a lock from here.
    pub fn holder(&self) -> &str {
        &self.holder
    }

    fn app(&self) -> Option<Arc<App>> {
        self.app.get()?.upgrade()
    }

    pub fn on(&self) -> bool {
        self.app().is_some_and(|app| app.cloud.enabled())
    }

    /// Marks the projects with unsent changes as `person`'s, who has signed out (accounts/who.rs).
    pub fn left_by(&self, person: &str) {
        let mut left = 0;
        for entry in self.entries.lock().values_mut() {
            if entry.saved.dirty && entry.saved.left_by.is_none() {
                entry.saved.left_by = Some(person.to_owned());
                left += 1;
            }
        }
        if left > 0 {
            self.persist();
        }
    }

    /// Whether `id` has changes someone else left unsent here.
    pub fn someone_elses(&self, id: &str, who: &crate::accounts::who::Who) -> bool {
        self.entries.lock().get(id).is_some_and(|entry| {
            entry.saved.dirty
                && entry.saved.left_by.is_some()
                && !who.may_run(entry.saved.left_by.as_deref())
        })
    }

    pub fn is_cloud(&self, id: &str) -> bool {
        self.entries.lock().contains_key(id)
    }

    pub fn with<T>(&self, id: &str, change: impl FnOnce(&mut Entry) -> T) -> Option<T> {
        let mut entries = self.entries.lock();
        let entry = entries.get_mut(id)?;
        let was_busy = entry.busy.is_some();
        let result = change(entry);
        if was_busy && entry.busy.is_none() {
            self.step_finished.notify_all();
        }
        Some(result)
    }

    /// A copy of every entry (tests, `edit hold`).
    pub fn entries(&self) -> Vec<(String, Entry)> {
        let mut out: Vec<(String, Entry)> = self
            .entries
            .lock()
            .iter()
            .map(|(id, entry)| (id.clone(), entry.clone()))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    pub fn status(&self, id: &str) -> Value {
        let on = self.on();
        let (now, t) = (self.now(), self.timing());
        self.entries.lock().get(id).map_or_else(
            || json!({ "cloud": false, "on": on }),
            |entry| entry.status(on, now, &t),
        )
    }

    pub fn statuses(&self) -> Value {
        let on = self.on();
        let (now, t) = (self.now(), self.timing());
        let out: Map<String, Value> = self
            .entries
            .lock()
            .iter()
            .map(|(id, entry)| (id.clone(), entry.status(on, now, &t)))
            .collect();
        Value::Object(out)
    }

    pub fn emit(&self, id: &str) {
        if let Some(app) = self.app() {
            app.store.events.emit_value(&json!({
                "type": "cloud",
                "id": id,
                "status": self.status(id),
            }));
        }
    }

    /// Writes `cloud/projects.json`. Blocking (small).
    pub fn persist(&self) {
        // Take the snapshot after entering the write queue. An older write
        // finishing late must not restore stale locks or lose pending edits.
        let _held = self.writing.lock();
        let text = {
            let entries = self.entries.lock();
            let saved: BTreeMap<&str, SavedOut<'_>> = entries
                .iter()
                .map(|(id, entry)| (id.as_str(), write_saved(&entry.saved)))
                .collect();
            match serde_json::to_string_pretty(&saved) {
                Ok(body) => body,
                Err(error) => {
                    diag::warn(
                        "cloud",
                        &format!("could not serialize cloud state: {error}"),
                    );
                    return;
                }
            }
        };
        let dir = self.home.join(STATE_DIR);
        let _ = std::fs::create_dir_all(&dir);
        if let Err(error) = write_private(&dir.join(STATE), &text) {
            diag::warn("cloud", &format!("saving cloud/{STATE}: {error}"));
        }
    }

    pub fn set_missing(&self, id: &str, missing: Option<String>) {
        let changed = self.with(id, |entry| {
            let changed = entry.missing != missing;
            entry.missing = missing;
            changed
        });
        if changed == Some(true) {
            self.emit(id);
        }
    }

    /// Every project waiting out a failure is tried again now: how many were waiting.
    pub fn retry_now(&self) -> usize {
        let mut waiting = 0;
        for entry in self.entries.lock().values_mut() {
            if entry.retry_at.take().is_some() {
                waiting += 1;
            }
        }
        self.wake();
        waiting
    }

    pub fn wake(&self) {
        self.notify.notify_one();
    }

    async fn nap(&self, ms: u64) {
        tokio::select! {
            () = self.notify.notified() => {}
            () = tokio::time::sleep(Duration::from_millis(ms)) => {}
        }
    }

    pub fn saved_rev(&self, id: &str) -> u64 {
        self.with(id, |entry| entry.saved.rev).unwrap_or(0)
    }

    pub fn dirty(&self, id: &str) -> bool {
        self.with(id, |entry| entry.saved.dirty).unwrap_or(false)
    }

    // ── The store's hooks ──

    /// Whether this machine may change project `id` now (on a blocking thread: a lock not asked about yet is asked
    /// for on the server's runtime and waited on).
    pub fn may_write_blocking(
        self: &Arc<Self>,
        id: &str,
        background: bool,
        confirm: bool,
    ) -> Result<(), String> {
        if background {
            return match self.background_refusal(id, false) {
                Some(refused) => Err(format!(
                    "Edit's own work on {id} waits until someone works on it on this computer ({refused})"
                )),
                None => Ok(()),
            };
        }
        if !self.on() {
            return Ok(());
        }
        let t = self.timing();
        {
            let mut entries = self.entries.lock();
            loop {
                let Some(entry) = entries.get_mut(id) else {
                    return Ok(());
                };
                let permission = entry.permission(self.now(), &t);
                let unconfirmed = confirm
                    && ((entry.lock == Lock::Provisional && entry.saved.rev > 0)
                        || entry.busy == Some(Step::Release));
                // An acquired lease can be visible before the claim saves the latest body.
                let claiming = entry.busy == Some(Step::Acquire);
                match permission {
                    Permission::Allow if !unconfirmed && !claiming => return Ok(()),
                    Permission::Refuse(why) => return Err(why),
                    _ if entry.busy.is_none() => {
                        entry.busy = Some(Step::Acquire);
                        break;
                    }
                    // The running step wakes us when it clears busy. A claim ends after
                    // acquireLock and getProject (quick per call), the body download (slow),
                    // and any local save.
                    _ => self.step_finished.wait(&mut entries),
                }
            }
        }
        let busy = BusyStep::new(self, id);
        let result = match (self.app(), self.runtime.get()) {
            (Some(app), Some(runtime)) => {
                let (send, receive) = std::sync::mpsc::channel();
                let id_owned = id.to_owned();
                runtime.spawn(async move {
                    let _ = send.send(claim(&app, &id_owned).await);
                });
                // The claim answers after acquireLock and getProject (quick per call), the body
                // download (slow), and any local save. A stopped task closes the channel.
                let answer = move || {
                    receive.recv().unwrap_or_else(|_| {
                        Err("still checking who's editing this project; try again".to_owned())
                    })
                };
                // Called on a runtime worker (an async step's save, Dec 19's hung share), the claim just
                // spawned sits in this worker's own slot, which no other worker takes: hand the worker's
                // tasks on while this thread waits.
                match tokio::runtime::Handle::try_current().map(|now| now.runtime_flavor()) {
                    Ok(tokio::runtime::RuntimeFlavor::MultiThread) => {
                        tokio::task::block_in_place(answer)
                    }
                    _ => answer(),
                }
            }
            _ => Ok(()),
        };
        drop(busy);
        self.persist();
        self.emit(id);
        self.wake();
        result
    }

    /// Why Edit's own work may not write project `id` now, or `None` (always for one only on this machine).
    pub fn background_refusal(&self, id: &str, rescue: bool) -> Option<String> {
        let on = self.on();
        let (now, t) = (self.now(), self.timing());
        let entries = self.entries.lock();
        let entry = entries.get(id)?;
        let working =
            entry.lock == Lock::Held && (rescue || (!entry.saved.worked && working_here(self, id)));
        entry.background_refusal(on, working, now, &t)
    }

    /// Whether this machine is the one editing project `id` now, for Edit's own work.
    pub fn holds_here(&self, id: &str) -> bool {
        self.background_refusal(id, false).is_none()
    }

    /// A project was saved here; `work`: a person's or an agent's change, not Edit's own upkeep.
    pub fn wrote(&self, id: &str, work: bool) {
        let now = self.now();
        let changed = self.with(id, |entry| {
            let was = entry.saved.dirty;
            entry.wrote(now);
            (!was, work && entry.worked_on())
        });
        if let Some((flipped, worked)) = changed {
            if flipped || worked {
                self.persist();
            }
        }
        self.wake();
    }

    /// Someone here asked for work on `id` that Edit's own work does: worked on here from now.
    pub fn asked(&self, id: &str) {
        let worked = self.with(id, |entry| match entry.lock {
            Lock::Elsewhere(_) => false,
            Lock::Held => entry.worked_on(),
            _ => {
                entry.asking = true;
                false
            }
        });
        if worked == Some(true) {
            self.persist();
        }
    }

    /// A push of `body` on cloud rev `base` is about to go: written down first.
    pub fn attempting(&self, id: &str, base: u64, body: &str) {
        let hash = body_hash(body);
        self.with(id, |entry| {
            entry.saved.attempt = Some(next_attempt(entry.saved.attempt.as_ref(), base, &hash));
        });
        self.persist();
    }

    /// A project was made here: with cloud on it's a cloud project.
    pub fn created(&self, id: &str) {
        if !self.on() {
            return;
        }
        let previous = self.entries.lock().insert(id.to_owned(), Entry::fresh());
        if previous.is_some_and(|entry| entry.busy.is_some()) {
            self.step_finished.notify_all();
        }
        self.persist();
        self.wake();
    }

    /// The editor has `id` open (`client` says so every 30 s).
    pub fn viewing(&self, id: &str, client: &str) {
        let now = self.now();
        self.with(id, |entry| {
            entry.viewers.insert(client.to_owned(), now);
            entry.closing = false;
        });
        self.wake();
    }

    /// The editor closed `id`: push what's left and let the lock go.
    pub fn closed(&self, id: &str, client: &str) {
        self.with(id, |entry| {
            entry.viewers.remove(client);
            if entry.viewers.is_empty() {
                entry.closing = true;
            }
        });
        self.wake();
    }

    /// Registers a project only on this machine as a cloud project, pushed as new.
    pub fn adopt(&self, id: &str) {
        self.entries
            .lock()
            .entry(id.to_owned())
            .or_insert_with(Entry::fresh);
        self.persist();
        self.wake();
    }

    /// Forgets a project (deleted, or deleted from the cloud).
    pub fn forget(&self, id: &str) {
        let removed = self.entries.lock().remove(id);
        if removed.is_some_and(|entry| entry.busy.is_some()) {
            self.step_finished.notify_all();
        }
        self.persist();
    }

    /// Stops the loop.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.wake();
    }
}

/// Whether an agent turn or a script's import is running on project `id` here (its lock is kept meanwhile).
fn working_here(projects: &CloudProjects, id: &str) -> bool {
    projects
        .app
        .get()
        .and_then(Weak::upgrade)
        .is_some_and(|app| {
            app.agent.running_projects().iter().any(|one| one == id)
                || app.project_scripts.working(id)
        })
}

fn projects_of(app: &App) -> &Arc<CloudProjects> {
    &app.cloud_projects
}

// ── Remote calls ──

async fn convex_call(
    app: &App,
    kind: &str,
    path: &str,
    args: Value,
    within: u64,
) -> Result<Value, ConvexFailure> {
    match tokio::time::timeout(ms(within), app.cloud.convex(kind, path, &args)).await {
        Ok(result) => result,
        Err(_) => Err(ConvexFailure::unreachable(
            &format!(
                "{}: no answer to {path} in {} s",
                crate::relay::UNREACHABLE,
                within / 1000
            ),
            false,
        )),
    }
}

/// One request to Convex's storage; the answer's body. A request that gets nowhere is unreachable.
async fn storage(
    app: &App,
    post: Option<String>,
    url: &str,
    within: u64,
) -> Result<Vec<u8>, ConvexFailure> {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        let start: String = url.chars().take(60).collect();
        return Err(ConvexFailure::relay(&format!("not a URL: {start}"), None));
    }
    let client = app.relay.http();
    let request = match post {
        Some(body) => client
            .post(url)
            .header("content-type", "application/json")
            .body(body),
        None => client.get(url),
    };
    let answer = request.timeout(ms(within)).send().await.map_err(|error| {
        ConvexFailure::unreachable(&format!("could not reach the cloud: {error}"), false)
    })?;
    let status = answer.status().as_u16();
    let bytes = answer.bytes().await.map_err(|error| {
        ConvexFailure::unreachable(&format!("could not reach the cloud: {error}"), false)
    })?;
    if status != 200 {
        let said: String = String::from_utf8_lossy(&bytes).chars().take(200).collect();
        return Err(ConvexFailure::relay(
            &format!("cloud storage answered {status}: {said}"),
            Some(status),
        ));
    }
    Ok(bytes.to_vec())
}

fn guarded(app: &App) -> bool {
    guards_team_projects(&app.relay.url(), app.store.home())
}

/// A team project's cloud copy, as a guarded Edit sees it: one it may not write.
async fn teams_project(app: &App, id: &str, holder: &str) -> Result<bool, ConvexFailure> {
    Ok(remote_get(app, id)
        .await?
        .is_some_and(|meta| meta.updated_by.as_deref() != Some(holder)))
}

pub async fn remote_acquire(
    app: &App,
    id: &str,
    holder: &str,
    force: bool,
) -> Result<Acquired, ConvexFailure> {
    if guarded(app) && teams_project(app, id, holder).await? {
        return Ok(Acquired::HeldBy(GUARDED.to_owned()));
    }
    let quick = projects_of(app).timing().quick;
    let answer = convex_call(
        app,
        "mutation",
        "edit:acquireLock",
        json!({ "projectId": id, "holder": holder, "force": force }),
        quick,
    )
    .await?;
    if answer.get("acquired") == Some(&Value::Bool(true)) {
        let token = field_str(&answer, "token").filter(|token| !token.is_empty());
        return token
            .map(Acquired::Got)
            .ok_or_else(|| ConvexFailure::relay("acquireLock gave no token", None));
    }
    Ok(Acquired::HeldBy(
        field_str(&answer, "heldBy").unwrap_or_else(|| "Someone".to_owned()),
    ))
}

async fn remote_renew(app: &App, id: &str, token: &str) -> Result<Renewed, ConvexFailure> {
    let within = projects_of(app).timing().renew_call;
    let answer = convex_call(
        app,
        "mutation",
        "edit:renewLock",
        json!({ "projectId": id, "lockToken": token }),
        within,
    )
    .await?;
    if answer.get("renewed") == Some(&Value::Bool(true)) {
        return Ok(Renewed::Yes);
    }
    let live = answer
        .get("until")
        .and_then(Value::as_u64)
        .is_some_and(|until| until > now_ms());
    Ok(Renewed::Lost(field_str(&answer, "heldBy").filter(|_| live)))
}

async fn remote_release(
    app: &App,
    id: &str,
    token: &str,
    within: u64,
) -> Result<(), ConvexFailure> {
    convex_call(
        app,
        "mutation",
        "edit:releaseLock",
        json!({ "projectId": id, "lockToken": token }),
        within,
    )
    .await
    .map(|_| ())
}

pub async fn remote_get(app: &App, id: &str) -> Result<Option<Meta>, ConvexFailure> {
    let quick = projects_of(app).timing().quick;
    let answer = convex_call(
        app,
        "query",
        "edit:getProject",
        json!({ "projectId": id }),
        quick,
    )
    .await?;
    if answer.is_null() {
        return Ok(None);
    }
    Ok(Some(Meta {
        rev: answer.get("rev").and_then(Value::as_u64).unwrap_or(0),
        body_url: field_str(&answer, "bodyUrl").unwrap_or_default(),
        holder: answer.get("lock").and_then(live_holder),
        created_by: answer.get("createdBy").and_then(creator_of),
        summary: answer.get("summary").cloned().unwrap_or(Value::Null),
        updated_by: field_str(&answer, "updatedBy"),
    }))
}

pub async fn remote_list(app: &App) -> Result<Vec<Value>, ConvexFailure> {
    let quick = projects_of(app).timing().quick;
    let answer = convex_call(app, "query", "edit:listProjects", json!({}), quick).await?;
    Ok(match answer {
        Value::Array(items) => items,
        _ => Vec::new(),
    })
}

async fn remote_delete(app: &App, id: &str, token: Option<&str>) -> Result<bool, ConvexFailure> {
    let quick = projects_of(app).timing().quick;
    let args = match token {
        Some(token) => json!({ "projectId": id, "lockToken": token }),
        None => json!({ "projectId": id }),
    };
    let answer = convex_call(app, "mutation", "edit:deleteProject", args, quick).await?;
    Ok(answer.get("deleted") == Some(&Value::Bool(true)))
}

const PENDING_PROXY: &str = "pending_proxy";

/// Uploads `project` and commits it as the rev after `base`: the new rev. A project remains editable on this machine
/// while its import uploads. Its shared body can name the new proxy as soon as R2 confirms the object.
async fn remote_push(
    app: &Arc<App>,
    project: &Project,
    body: String,
    base: u64,
    token: Option<&str>,
    quick: u64,
    slow: u64,
) -> Result<u64, ConvexFailure> {
    let holder = projects_of(app).holder().to_owned();
    if guarded(app) && teams_project(app, &project.id, &holder).await? {
        return Err(ConvexFailure::function(
            &read_only(GUARDED),
            Some("locked".to_owned()),
            Value::Null,
        ));
    }
    for key in crate::cloud_media::pending_proxies(app, project)
        .await
        .map_err(|why| ConvexFailure::relay(&why, None))?
    {
        if app
            .cloud
            .head(&key)
            .await
            .map_err(|err| ConvexFailure::relay(err.message(), None))?
            .is_none()
        {
            return Err(ConvexFailure::function(
                "Waiting for the new footage preview to upload",
                Some(PENDING_PROXY.to_owned()),
                Value::Null,
            ));
        }
    }
    let size = body.len();
    let url = convex_call(app, "mutation", "edit:uploadUrl", json!({}), quick).await?;
    let Some(url) = url.as_str() else {
        return Err(ConvexFailure::relay("uploadUrl gave no URL", None));
    };
    let answer = storage(app, Some(body), url, slow).await?;
    let storage_id = serde_json::from_slice::<Value>(&answer)
        .ok()
        .and_then(|value| field_str(&value, "storageId"))
        .ok_or_else(|| ConvexFailure::relay("the upload gave no storage id", None))?;
    let mut args = json!({
        "baseRev": base,
        "bodySize": size,
        "holder": holder,
        "name": project.name,
        "projectId": project.id,
        "storageId": storage_id,
        "summary": summary(project),
    });
    if let (Some(token), Some(map)) = (token, args.as_object_mut()) {
        map.insert("lockToken".to_owned(), json!(token));
    }
    let committed = convex_call(app, "mutation", "edit:commitProject", args, quick).await?;
    committed
        .get("rev")
        .and_then(Value::as_u64)
        .ok_or_else(|| ConvexFailure::relay("commitProject gave no rev", None))
}

/// The project stored at `url`, and its text.
async fn remote_download(app: &App, url: &str) -> Result<(Project, String), String> {
    let slow = projects_of(app).timing().slow;
    let bytes = storage(app, None, url, slow)
        .await
        .map_err(|failure| failure.message())?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let project =
        crate::store::parse(&text).map_err(|error| format!("the cloud's project file: {error}"))?;
    Ok((project, text))
}

fn with_creator(mut project: Project, meta: &Meta) -> Project {
    // A downloaded body's author is not authoritative. The relay stamps the first commit.
    project.created_by.clone_from(&meta.created_by);
    project
}

/// Project `id` as the cloud has it now, read only. Fetched only when its revision changed.
pub async fn cloud_body(app: &App, id: &str) -> Result<Option<CloudBody>, String> {
    let projects = projects_of(app);
    let Some(meta) = remote_get(app, id)
        .await
        .map_err(|failure| failure.message())?
    else {
        return Ok(None);
    };
    if meta.body_url.is_empty() {
        return Ok(None);
    }
    let known = {
        let mut bodies = projects.bodies.lock();
        let at = bodies.iter().position(|(one, _)| one == id);
        at.and_then(|at| bodies.remove(at)).map(|(_, body)| body)
    };
    let read = match known {
        Some(body) if body.rev == meta.rev => body,
        _ => {
            let (project, text) = remote_download(app, &meta.body_url).await?;
            CloudBody {
                rev: meta.rev,
                project: Arc::new(project),
                exports: export_keys(&text),
            }
        }
    };
    let mut bodies = projects.bodies.lock();
    bodies.push_back((id.to_owned(), read.clone()));
    while bodies.len() > BODIES_KEPT {
        bodies.pop_front();
    }
    Ok(Some(read))
}

/// The keys under `edit/exports/` a body's text names (its URL-escaped preview addresses too).
pub fn export_keys(text: &str) -> std::collections::BTreeSet<String> {
    let unescaped = percent_decode(text);
    let mut out = std::collections::BTreeSet::new();
    for source in [text, unescaped.as_str()] {
        let mut rest = source;
        while let Some(at) = rest.find("edit/exports/") {
            let tail = rest.get(at..).unwrap_or("");
            let end = tail.find(['"', '\\', '\n', '?', '&']).unwrap_or(tail.len());
            if let Some(key) = tail
                .get(..end)
                .filter(|key| key.len() > "edit/exports/".len())
            {
                out.insert(key.to_owned());
            }
            rest = tail.get(end.max(1)..).unwrap_or("");
        }
    }
    out
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes.get(at).copied().unwrap_or(0);
        if byte == b'%' {
            let hex = bytes
                .get(at + 1..at + 3)
                .and_then(|pair| std::str::from_utf8(pair).ok())
                .and_then(|pair| u8::from_str_radix(pair, 16).ok());
            if let Some(value) = hex {
                out.push(value);
                at += 3;
                continue;
            }
        }
        out.push(byte);
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ── The loop ──

/// Opens cloud projects for `app` (its store's gate attached) and starts the loop.
pub fn start(app: &Arc<App>) {
    // Dec 18: signing out revoked the credentials before releasing this Mac's locks.
    let weak = Arc::downgrade(app);
    app.accounts.before_sign_out(Arc::new(move || {
        let app = weak.upgrade();
        Box::pin(async move {
            if let Some(app) = app {
                // Their agents first, so nothing they change now is missed below. Edit starts over after.
                if app.accounts.starts_over() {
                    crate::agent::shutdown(
                        &app,
                        Some("You signed out during this turn. Send a message to carry on."),
                    );
                }
                release_all(&app).await;
            }
            Ok(())
        })
    }));
    let projects = projects_of(app);
    let _ = projects.app.set(Arc::downgrade(app));
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        let _ = projects.runtime.set(runtime);
    }
    app.store.set_gate(Arc::new(Gate(Arc::downgrade(projects))));
    if projects.on() {
        diag::info(
            "cloud",
            &format!("cloud on as {} ({})", projects.holder(), app.relay.url()),
        );
    }
    let app = Arc::clone(app);
    tokio::spawn(async move {
        // Supervised: a loop that panics is said and started again 5 s later, until it's stopped.
        while !app.cloud_projects.stopped.load(Ordering::Acquire) {
            let running = tokio::spawn(run_loop(Arc::clone(&app))).await;
            if let Err(error) = running {
                diag::error(
                    "cloud",
                    &format!("cloud sync stopped: {error}; starting it again"),
                );
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    });
}

async fn run_loop(app: Arc<App>) {
    let projects = Arc::clone(projects_of(&app));
    while !projects.stopped.load(Ordering::Acquire) {
        if projects.on() {
            let (at, t) = (projects.now(), projects.timing());
            let mut due = Vec::new();
            let mut alive = Vec::new();
            {
                let mut entries = projects.entries.lock();
                if projects.stopped.load(Ordering::Acquire) {
                    break;
                }
                let who = app.accounts.who();
                for (id, entry) in entries.iter_mut() {
                    if !entry.saved.dirty {
                        entry.saved.left_by = None;
                    } else if !who.may_run(entry.saved.left_by.as_deref()) {
                        continue;
                    }
                    if entry.keep_alive_due(at, &t) {
                        entry.renewing = true;
                        alive.push(id.clone());
                    }
                    if let Some(step) = entry.step(
                        at,
                        working_here(&projects, id),
                        entry.lock == Lock::Held && app.effects.renders.busy(id),
                        &t,
                    ) {
                        entry.busy = Some(step);
                        due.push((id.clone(), step));
                    }
                }
            }
            for id in alive {
                let app = Arc::clone(&app);
                tokio::spawn(async move {
                    keep_alive(&app, &id).await;
                    app.cloud_projects.with(&id, |entry| entry.renewing = false);
                });
            }
            for (id, step) in due {
                let app = Arc::clone(&app);
                let busy = BusyStep::new(&projects, &id);
                tokio::spawn(async move {
                    let projects = projects_of(&app);
                    if matches!(step, Step::Push | Step::Pull) {
                        projects.emit(&id);
                    }
                    let _ = tokio::spawn({
                        let (app, id) = (Arc::clone(&app), id.clone());
                        async move {
                            run_step(&app, &id, step).await;
                            drop(busy);
                        }
                    })
                    .await;
                    persist(&app).await;
                    projects.emit(&id);
                    projects.wake();
                });
            }
        }
        projects.nap(projects.timing().nap).await;
    }
}

async fn persist(app: &Arc<App>) {
    let projects = Arc::clone(projects_of(app));
    let _ = tokio::task::spawn_blocking(move || projects.persist()).await;
}

/// Runs one step for `id` (the entry is marked busy meanwhile); a failure is noted on it.
pub async fn run_step(app: &Arc<App>, id: &str, step: Step) {
    let projects = projects_of(app);
    let result = match step {
        Step::Pull => pull(app, id).await,
        Step::Media => {
            projects.with(id, |entry| entry.want_media = false);
            crate::cloud_media::ensure_local(app, id).await
        }
        Step::Acquire => acquire(app, id, false).await,
        Step::Push => push(app, id).await,
        Step::Renew => renew(app, id).await,
        Step::Release => {
            release(app, id).await;
            Ok(())
        }
        Step::Check => check(app, id).await,
    };
    if let Err(message) = result {
        diag::warn("cloud", &format!("{step:?} {id}: {message}"));
        let (now, t) = (projects.now(), projects.timing());
        projects.with(id, |entry| entry.failed(message, now, &t));
    }
}

/// What a failed Convex call leads to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FailureDecision {
    Offline,
    Lost(String),
    RetakeLock,
    Conflict,
    Error(String),
}

pub fn decide_failure(failure: &ConvexFailure, me: &str) -> FailureDecision {
    if failure.kind == ConvexKind::Unreachable {
        return FailureDecision::Offline;
    }
    if failure.code.as_deref() == Some("locked") && failure.kind == ConvexKind::Function {
        return match failure.data.get("heldBy").and_then(Value::as_str) {
            Some(holder) if holder != me => FailureDecision::Lost(holder.to_owned()),
            _ => FailureDecision::RetakeLock,
        };
    }
    if failure.code.as_deref() == Some("conflict") {
        return FailureDecision::Conflict;
    }
    FailureDecision::Error(failure.message())
}

/// Handles a failed call: offline is a retry, a refused lock is someone else's turn, anything else an error.
async fn failure(app: &Arc<App>, id: &str, given: ConvexFailure) -> Result<(), String> {
    let projects = projects_of(app);
    if given.code.as_deref() == Some(PENDING_PROXY) {
        let next = projects.now() + projects.timing().renew_retry;
        projects.with(id, |entry| entry.retry_at = Some(next));
        return Ok(());
    }
    match decide_failure(&given, projects.holder()) {
        FailureDecision::Offline => {
            let (now, t) = (projects.now(), projects.timing());
            projects.with(id, |entry| entry.unreachable(now, &t));
            Ok(())
        }
        FailureDecision::Lost(holder) => Box::pin(lost(app, id, &holder)).await,
        FailureDecision::RetakeLock => {
            projects.with(id, Entry::forget_lock);
            Ok(())
        }
        FailureDecision::Conflict => Box::pin(conflict(app, id)).await,
        FailureDecision::Error(message) => {
            if given.said.trim() != message {
                let said: String = given.said.chars().take(300).collect();
                diag::warn("cloud", &format!("{id}: Convex said: {said}"));
            }
            Err(message)
        }
    }
}

/// A renewed or briefly lapsed lease is still this editor's. Only a
/// genuine change of hands can replace a known older effect folder.
fn acquired_here(app: &Arc<App>, id: &str, token: String, now: u64) {
    projects_of(app).with(id, |entry| {
        if entry.lock != Lock::Held && !entry.lapsed {
            crate::effects::versions::took_over(app, id);
        }
        entry.acquired(token, now);
    });
    crate::effects::render::render_soon(app, id);
}

/// Takes the lock for a write (`may_write`); a newer cloud version is taken first, so the write lands on it.
async fn claim(app: &Arc<App>, id: &str) -> Result<(), String> {
    let projects = projects_of(app);
    let holder = projects.holder().to_owned();
    let at = projects.now();
    let t = projects.timing();
    let acquired = match remote_acquire(app, id, &holder, false).await {
        Ok(acquired) => acquired,
        Err(failure) if failure.kind == ConvexKind::Unreachable => {
            let theirs = projects.with(id, |entry| {
                entry.unreachable(at, &t);
                entry.checked_at = Some(at);
                match &entry.lock {
                    Lock::Elsewhere(holder) => Some(holder.clone()),
                    _ => None,
                }
            });
            return match theirs.flatten() {
                Some(theirs) => Err(read_only(&theirs)),
                None => Ok(()),
            };
        }
        Err(failure) => {
            return Err(format!(
                "couldn't take the project's cloud lock: {}",
                failure.message()
            ))
        }
    };
    let token = match acquired {
        Acquired::HeldBy(held_by) => {
            let dirty = projects.dirty(id);
            projects.with(id, |entry| {
                entry.elsewhere(held_by.clone(), at);
                entry.want_pull = dirty || entry.want_pull;
            });
            return Err(read_only(&held_by));
        }
        Acquired::Got(token) => token,
    };
    acquired_here(app, id, token, at);
    let Ok(Some(meta)) = remote_get(app, id).await else {
        return Ok(());
    };
    if meta.rev > projects.saved_rev(id) && !projects.dirty(id) {
        let Ok((project, _)) = remote_download(app, &meta.body_url).await else {
            return Ok(());
        };
        let project = with_creator(project, &meta);
        if meta.rev > projects.saved_rev(id) && !projects.dirty(id) {
            take(app, id, project, meta.rev).await?;
            projects.with(id, |entry| entry.want_media = true);
        }
    }
    Ok(())
}

/// Saves the cloud's `project` at `rev` as this machine's copy.
async fn take(app: &Arc<App>, id: &str, project: Project, rev: u64) -> Result<(), String> {
    if project.id != id {
        return Err(format!(
            "the cloud's body for {id} holds project {}",
            project.id
        ));
    }
    let worker = Arc::clone(app);
    tokio::task::spawn_blocking(move || worker.store.put(project, "cloud").map(|_| ()))
        .await
        .map_err(|error| error.to_string())??;
    let projects = projects_of(app);
    projects
        .entries
        .lock()
        .entry(id.to_owned())
        .or_insert_with(|| Entry::new(Saved::default()));
    projects.with(id, |entry| {
        entry.saved.rev = rev;
        entry.saved.dirty = false;
    });
    persist(app).await;
    Ok(())
}

/// Takes the lock (`force`: from whoever has it), then catches up with the cloud.
async fn acquire(app: &Arc<App>, id: &str, force: bool) -> Result<(), String> {
    let projects = projects_of(app);
    let holder = projects.holder().to_owned();
    let acquired = match remote_acquire(app, id, &holder, force).await {
        Ok(acquired) => acquired,
        Err(error) => return failure(app, id, error).await,
    };
    match acquired {
        Acquired::Got(token) => {
            let now = projects.now();
            acquired_here(app, id, token, now);
            catch_up(app, id).await
        }
        Acquired::HeldBy(held_by) if held_by == holder => Ok(()),
        Acquired::HeldBy(held_by) => lost(app, id, &held_by).await,
    }
}

/// With the lock just taken: a newer cloud version comes here (a conflict over changes here too).
async fn catch_up(app: &Arc<App>, id: &str) -> Result<(), String> {
    let projects = projects_of(app);
    let meta = match remote_get(app, id).await {
        Ok(meta) => meta,
        Err(error) => return failure(app, id, error).await,
    };
    let rev = projects.saved_rev(id);
    let dirty = projects.dirty(id);
    match meta {
        Some(meta) if meta.rev > rev && dirty => conflict(app, id).await,
        Some(meta) if meta.rev > rev => pull(app, id).await,
        Some(_) => Ok(()),
        None => {
            if rev > 0 {
                release(app, id).await;
                projects.forget(id);
                diag::info(
                    "cloud",
                    &format!("{id} was deleted from the cloud; kept on this machine only"),
                );
            }
            Ok(())
        }
    }
}

/// Takes the cloud's version (and the footage it needs here).
async fn pull(app: &Arc<App>, id: &str) -> Result<(), String> {
    let projects = projects_of(app);
    projects.with(id, |entry| entry.want_pull = false);
    let meta = match remote_get(app, id).await {
        Ok(meta) => meta,
        Err(error) => return failure(app, id, error).await,
    };
    let Some(meta) = meta else {
        return Err("it isn't in the cloud any more".to_owned());
    };
    let project = match remote_download(app, &meta.body_url).await {
        Ok((project, _)) => with_creator(project, &meta),
        Err(message) => return failure(app, id, ConvexFailure::relay(&message, None)).await,
    };
    if projects.dirty(id) {
        keep_ours(app, id, None).await?;
    }
    take(app, id, project, meta.rev).await?;
    projects.with(id, |entry| entry.want_media = true);
    Ok(())
}

/// Keeps this machine's version of `id` aside for good before the cloud's is taken.
async fn keep_ours(app: &Arc<App>, id: &str, took_over: Option<&str>) -> Result<(), String> {
    let worker = Arc::clone(app);
    let owned = id.to_owned();
    let kept = tokio::task::spawn_blocking(move || {
        let Some(live) = worker.store.get(&owned) else {
            return Ok(None);
        };
        crate::local::keep_aside(worker.store.home(), &owned, &live.project, None)
            .map(|kept| Some((kept, live.project.name.clone())))
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| format!("keeping {id}'s changes aside: {error}"))?;
    let Some((kept, name)) = kept else {
        return Ok(());
    };
    let who = took_over.map_or_else(
        || "a conflict".to_owned(),
        |holder| format!("{} took over", display_name(holder)),
    );
    diag::warn(
        "cloud",
        &format!("{id}: {who}; this machine's changes kept aside (projects/kept/{id}/{kept}.json)"),
    );
    let back = ": ask the agent to bring them back";
    let message = match took_over {
        Some(holder) => format!(
            "{} took over “{name}” before your last changes reached the cloud. They're kept on this computer{back}.",
            display_name(holder)
        ),
        None => format!(
            "“{name}” was changed on another computer meanwhile, so that version is open. Your last changes are kept on this computer{back}."
        ),
    };
    projects_of(app).with(id, |entry| {
        entry.saved.dirty = false;
        entry.saved.attempt = None;
        entry.note = None;
    });
    app.store.events.emit_value(&json!({
        "type": "cloud-conflict",
        "id": id,
        "message": message,
    }));
    Ok(())
}

/// The cloud has moved on past this machine's base: keep ours aside, take theirs.
async fn conflict(app: &Arc<App>, id: &str) -> Result<(), String> {
    if own_save(app, id).await {
        return Ok(());
    }
    if projects_of(app).dirty(id) {
        keep_ours(app, id, None).await?;
    }
    pull(app, id).await
}

/// Whether the "conflict" is this machine's own save, whose answer was lost.
async fn own_save(app: &Arc<App>, id: &str) -> bool {
    let projects = projects_of(app);
    let Some(attempt) = projects
        .with(id, |entry| entry.saved.attempt.clone())
        .flatten()
    else {
        return false;
    };
    let checked: Result<bool, String> = async {
        let Some(meta) = remote_get(app, id)
            .await
            .map_err(|failure| failure.message())?
        else {
            return Ok(false);
        };
        if meta.rev != attempt.base + 1 || meta.body_url.is_empty() {
            return Ok(false);
        }
        let slow = projects.timing().slow;
        let body = storage(app, None, &meta.body_url, slow)
            .await
            .map_err(|failure| failure.message())?;
        let landed = body_hash(&String::from_utf8_lossy(&body));
        if !is_own_save(Some(&attempt), meta.rev, &landed) {
            return Ok(false);
        }
        let still = app
            .store
            .cached(id)
            .is_some_and(|live| body_hash(&live.json) == landed);
        projects.with(id, |entry| {
            entry.saved.rev = meta.rev;
            entry.saved.dirty = !still;
            entry.saved.attempt = None;
            entry.note = None;
            entry.succeeded();
        });
        persist(app).await;
        diag::info(
            "cloud",
            &format!(
                "{id}: the cloud's rev {} is this machine's own save (its answer was lost): taken as saved, no copy",
                meta.rev
            ),
        );
        Ok(true)
    }
    .await;
    checked.unwrap_or_else(|message| {
        diag::warn(
            "cloud",
            &format!("{id}: checking whether a conflict is its own lost save: {message}"),
        );
        false
    })
}

/// Someone else took over a project held here: the editor hears it at once.
fn took_over(app: &App, id: &str, holder: &str) {
    let name = display_name(holder);
    diag::info("cloud", &format!("{id}: {name} took over"));
    app.store.events.emit_value(&json!({
        "type": "cloud-lost",
        "id": id,
        "holder": name,
        "message": format!("{name} took over this project, so it's read-only here now."),
    }));
}

/// Someone else has the lock: changes made here are kept aside, the editor goes read-only and shows their version.
async fn lost(app: &Arc<App>, id: &str, holder: &str) -> Result<(), String> {
    let projects = projects_of(app);
    let had_changes = projects.dirty(id);
    let held = projects.with(id, |entry| entry.lock == Lock::Held) == Some(true);
    if had_changes {
        keep_ours(app, id, Some(holder)).await?;
    }
    let now = projects.now();
    projects.with(id, |entry| entry.elsewhere(holder.to_owned(), now));
    if held {
        took_over(app, id, holder);
        // The agent stops its turn there and says who took over (agent.rs `lock_lost`).
        crate::agent::lock_lost(app, id, &display_name(holder));
    }
    let newer = match remote_get(app, id).await {
        Ok(meta) => meta.is_some_and(|meta| meta.rev > projects.saved_rev(id)),
        Err(error) => return Box::pin(failure(app, id, error)).await,
    };
    if had_changes || newer {
        Box::pin(pull(app, id)).await?;
    }
    Ok(())
}

async fn push(app: &Arc<App>, id: &str) -> Result<(), String> {
    let projects = projects_of(app);
    // Count edits before reading the body. A later edit must stay dirty even
    // when it lands while the store read is finishing.
    let Some((base, token, edits)) = projects.with(id, |entry| {
        (entry.saved.rev, entry.saved.token.clone(), entry.edits)
    }) else {
        return Ok(());
    };
    let worker = Arc::clone(app);
    let owned = id.to_owned();
    let live = tokio::task::spawn_blocking(move || worker.store.get(&owned))
        .await
        .map_err(|error| error.to_string())?;
    let Some(live) = live else {
        projects.forget(id);
        return Ok(());
    };
    let started = Instant::now();
    let body = live.json.to_string();
    projects.attempting(id, base, &body);
    let t = projects.timing();
    let rev = match remote_push(
        app,
        &live.project,
        body,
        base,
        token.as_deref(),
        t.quick,
        t.slow,
    )
    .await
    {
        Ok(rev) => rev,
        Err(error) => return failure(app, id, error).await,
    };
    let took = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
    #[allow(clippy::cast_precision_loss)]
    diag::keep("cloud: push", took as f64, false);
    if took >= PUSH_SAID_MS {
        #[allow(clippy::cast_precision_loss)]
        let human = diag::human(took as f64);
        diag::info("cloud", &format!("{id}: push of rev {rev} took {human}"));
    }
    projects.with(id, |entry| {
        entry.pushed(rev, edits);
        entry.saved.attempt = None;
    });
    // Whatever the edit uses that isn't in the cloud yet goes up.
    crate::cloud_media::backfill_soon(app, id);
    crate::chat_sync::push_soon(app, id);
    Ok(())
}

fn temporary_renewal(failure: &ConvexFailure) -> bool {
    failure.kind == ConvexKind::Unreachable
        || (failure.kind == ConvexKind::Relay
            && failure
                .status
                .is_some_and(|status| status == 408 || status == 429 || status >= 500))
}

async fn renew(app: &Arc<App>, id: &str) -> Result<(), String> {
    let projects = projects_of(app);
    let Some(token) = projects
        .with(id, |entry| entry.saved.token.clone())
        .flatten()
    else {
        projects.with(id, Entry::forget_lock);
        return Ok(());
    };
    let renewed = match remote_renew(app, id, &token).await {
        Ok(renewed) => renewed,
        Err(error) if temporary_renewal(&error) => {
            let (now, t) = (projects.now(), projects.timing());
            let risk = projects
                .with(id, |entry| entry.renew_failed(now, &error.message(), &t))
                .flatten();
            if let Some(risk) = risk {
                diag::warn("cloud", &format!("{id}: {risk}"));
            }
            return Ok(());
        }
        Err(error) => return failure(app, id, error).await,
    };
    match renewed {
        Renewed::Yes => {
            let now = projects.now();
            projects.with(id, |entry| {
                entry.renewed_at = Some(now);
                entry.succeeded();
            });
            Ok(())
        }
        Renewed::Lost(Some(holder)) if holder != projects.holder() => lost(app, id, &holder).await,
        Renewed::Lost(_) => {
            projects.with(id, Entry::forget_lock);
            Ok(())
        }
    }
}

/// Renews the lease beside a long step: only a renewal.
async fn keep_alive(app: &Arc<App>, id: &str) {
    let projects = projects_of(app);
    let Some(token) = projects
        .with(id, |entry| entry.saved.token.clone())
        .flatten()
    else {
        return;
    };
    match remote_renew(app, id, &token).await {
        Ok(Renewed::Yes) => {
            let now = projects.now();
            projects.with(id, |entry| {
                if entry.saved.token.as_deref() == Some(token.as_str()) {
                    entry.renewed_at = Some(now);
                }
            });
        }
        Ok(Renewed::Lost(_)) => {}
        Err(error) => diag::warn(
            "cloud",
            &format!("renewing {id} during a long transfer: {}", error.message()),
        ),
    }
}

async fn release(app: &Arc<App>, id: &str) {
    let projects = projects_of(app);
    let token = projects
        .with(id, |entry| {
            let token = entry.saved.token.clone();
            entry.released();
            token
        })
        .flatten();
    if let Some(token) = token {
        // Offline, the lease runs out by itself in two minutes.
        let _ = remote_release(app, id, &token, projects.timing().quick).await;
    }
}

/// Someone else holds it and it's open here: when they let go, take it (with their latest version).
async fn check(app: &Arc<App>, id: &str) -> Result<(), String> {
    let projects = projects_of(app);
    let now = projects.now();
    projects.with(id, |entry| entry.checked_at = Some(now));
    let meta = match remote_get(app, id).await {
        Ok(Some(meta)) => meta,
        Ok(None) => return Ok(()),
        Err(error) => return failure(app, id, error).await,
    };
    let newer = meta.rev > projects.saved_rev(id);
    if let Some(holder) = meta.holder.filter(|holder| holder != projects.holder()) {
        projects.with(id, |entry| entry.lock = Lock::Elsewhere(holder));
        if newer {
            pull(app, id).await?;
        }
        return Ok(());
    }
    if projects.dirty(id) {
        return acquire(app, id, false).await;
    }
    projects.with(id, |entry| {
        if matches!(entry.lock, Lock::Elsewhere(_)) {
            entry.forget_lock();
        }
    });
    projects.emit(id);
    if newer {
        pull(app, id).await?;
    }
    Ok(())
}

// ── Requests from the UI ──

/// Why a request was refused, with the status it answers.
#[derive(Debug)]
pub struct Refused {
    pub status: u16,
    pub message: String,
}

impl Refused {
    fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

/// A cloud project this machine holds the lock of, and what keeps it here.
pub fn held_here(app: &App) -> Vec<Value> {
    let projects = projects_of(app);
    let (at, t) = (projects.now(), projects.timing());
    let mut out = Vec::new();
    for (id, entry) in projects.entries() {
        if entry.lock != Lock::Held {
            continue;
        }
        let mut keeping = Vec::new();
        if entry.watched(at, &t) {
            keeping.push("open in the editor here");
        }
        if working_here(projects, &id) {
            keeping.push("an agent turn or an import here");
        }
        if app.effects.renders.busy(&id) {
            keeping.push("Edit's own work here (an effect's render)");
        }
        if entry.saved.dirty {
            keeping.push("changes not pushed yet");
        } else if entry.lingering(at, &t) {
            keeping.push("a change just made here");
        }
        let mut row = json!({
            "id": id,
            "name": app.store.cached(&id).map(|live| live.project.name.clone()),
            "rev": entry.saved.rev,
            "confirmed": entry.renewed_at.is_some(),
            "keeping": keeping,
        });
        if let (Some(unrenewed), Some(map)) = (entry.unrenewed_for(at), row.as_object_mut()) {
            map.insert("unrenewed_s".to_owned(), json!((unrenewed + 500) / 1000));
        }
        out.push(row);
    }
    out
}

/// Waits up to `most` for `id`'s running step to end, then reserves `step`.
async fn take_turn(
    projects: &Arc<CloudProjects>,
    id: &str,
    step: Step,
    most: Duration,
) -> Result<BusyStep, Refused> {
    let began = Instant::now();
    loop {
        let taken = projects.with(id, |entry| {
            if entry.busy.is_none() {
                entry.busy = Some(step);
                true
            } else {
                false
            }
        });
        match taken {
            None => return Err(Refused::new(409, "this isn't a cloud project")),
            Some(true) => return Ok(BusyStep::new(projects, id)),
            Some(false) => {}
        }
        if began.elapsed() > most {
            return Err(Refused::new(
                409,
                "its cloud sync is busy; try again in a moment",
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Lets go of project `id`'s lock here, its changes pushed first.
pub async fn release_here(app: &Arc<App>, id: &str) -> Result<Value, Refused> {
    let projects = projects_of(app);
    let Some(lock) = projects.with(id, |entry| entry.lock.clone()) else {
        return Err(Refused::new(409, "this isn't a cloud project"));
    };
    if !matches!(lock, Lock::Held | Lock::Provisional) {
        return Ok(json!({ "released": false, "held": false, "lock": lock.kind() }));
    }
    if working_here(projects, id) {
        return Err(Refused::new(
            409,
            "an agent turn or an import runs on it here: stop it first (edit agents, edit jobs)",
        ));
    }
    let t = projects.timing();
    let busy = take_turn(projects, id, Step::Push, ms(t.quick + 5_000)).await?;
    let now = projects.now();
    let (viewers, closing, watched) = projects
        .with(id, |entry| {
            let kept = (entry.viewers.clone(), entry.closing, entry.watched(now, &t));
            entry.viewers.clear();
            entry.closing = true;
            kept
        })
        .unwrap_or_default();
    let done: Result<(), Refused> = async {
        if projects.dirty(id) {
            run_step(app, id, Step::Push).await;
            let (dirty, held, note) = projects
                .with(id, |entry| {
                    (
                        entry.saved.dirty,
                        entry.lock == Lock::Held,
                        entry.note.clone(),
                    )
                })
                .unwrap_or((true, false, None));
            if dirty || !held {
                return Err(Refused::new(
                    409,
                    format!(
                        "its changes didn't go up, so it's kept here: {}",
                        note.unwrap_or_else(|| "try again".to_owned())
                    ),
                ));
            }
        }
        projects.with(id, |entry| entry.busy = Some(Step::Release));
        release(app, id).await;
        Ok(())
    }
    .await;
    if done.is_err() {
        projects.with(id, |entry| {
            for (client, seen) in &viewers {
                entry.viewers.entry(client.clone()).or_insert(*seen);
            }
            if entry.closing {
                entry.closing = closing;
            }
        });
    }
    drop(busy);
    persist(app).await;
    projects.emit(id);
    projects.wake();
    done?;
    diag::info(
        "cloud",
        &format!("{id}: its lock let go from the edit command"),
    );
    let mut out = json!({ "released": true, "held": false });
    if let (true, Some(map)) = (watched, out.as_object_mut()) {
        map.insert(
            "note".to_owned(),
            json!("it was open in the editor here, which takes it back on its next look unless it's closed"),
        );
    }
    Ok(out)
}

/// Opens `id` in the editor for `client`: a project only in the cloud is downloaded first; the lock is asked for
/// (or who has it found out) before answering.
pub async fn open(app: &Arc<App>, id: &str, client: &str) -> Result<Value, Refused> {
    let projects = projects_of(app);
    if !projects.on() {
        return Ok(projects.status(id));
    }
    let here = {
        let (worker, owned) = (Arc::clone(app), id.to_owned());
        tokio::task::spawn_blocking(move || worker.store.get(&owned).is_some())
            .await
            .unwrap_or(false)
    };
    if !here {
        download(app, id).await?;
    }
    {
        let (worker, owned) = (Arc::clone(app), id.to_owned());
        let why = tokio::task::spawn_blocking(move || worker.store.unavailable(&owned))
            .await
            .unwrap_or(None);
        if let Some(why) = why {
            return Err(Refused::new(403, why));
        }
    }
    {
        let (app, id) = (Arc::clone(app), id.to_owned());
        let after = projects.timing().prefetch_after;
        tokio::spawn(async move {
            tokio::time::sleep(ms(after)).await;
            if app.store.cached(&id).is_none() {
                return;
            }
            if let Err(why) = crate::cloud_media::prefetch_project(&app, &id).await {
                diag::warn("cloud", &format!("reading {id}'s proxies ahead: {why}"));
            }
        });
    }
    // Register the viewer and reserve the lock check together. Waking the
    // worker first let it claim Acquire before open could wait for its result,
    // briefly reporting a teammate's locked project as writable.
    let now = projects.now();
    let step = projects
        .with(id, |entry| {
            entry.viewers.insert(client.to_owned(), now);
            entry.closing = false;
            entry.note = None;
            if entry.busy.is_some() {
                return None;
            }
            let next = match entry.lock {
                Lock::Unknown | Lock::Provisional => Some(Step::Acquire),
                Lock::Elsewhere(_) => Some(Step::Check),
                Lock::Held => None,
            };
            entry.retry_at = None;
            entry.busy = next;
            next
        })
        .flatten();
    projects.wake();
    if let Some(step) = step {
        let busy = BusyStep::new(projects, id);
        run_step(app, id, step).await;
        drop(busy);
        persist(app).await;
        projects.emit(id);
    }
    let (worker, project) = (Arc::clone(app), id.to_owned());
    let missing_footage = tokio::task::spawn_blocking(move || {
        worker.store.cached(&project).is_some_and(|live| {
            live.project.media.iter().any(|media| {
                media.cloud.is_some()
                    && crate::drives::present_blocking(Path::new(&media.path))
                        .is_ok_and(|here| !here)
            })
        })
    })
    .await
    .unwrap_or(false);
    if missing_footage {
        projects.with(id, |entry| entry.want_media = true);
    }
    crate::cloud_media::backfill_soon(app, id);
    Ok(projects.status(id))
}

/// A project only the cloud has, brought here as opening it does, without opening it.
pub async fn fetch_here(app: &Arc<App>, id: &str) -> Result<(), Refused> {
    if !projects_of(app).on() || app.store.cached(id).is_some() {
        return Ok(());
    }
    let (worker, owned) = (Arc::clone(app), id.to_owned());
    let here = tokio::task::spawn_blocking(move || worker.store.get(&owned).is_some())
        .await
        .unwrap_or(false);
    if here {
        return Ok(());
    }
    download(app, id).await
}

async fn download(app: &Arc<App>, id: &str) -> Result<(), Refused> {
    let projects = projects_of(app);
    if !crate::store::valid_id(id) {
        return Err(Refused::new(404, "no such project"));
    }
    projects
        .entries
        .lock()
        .entry(id.to_owned())
        .or_insert_with(|| Entry::new(Saved::default()));
    let fetched: Result<Option<(Project, Meta)>, Refused> = async {
        let meta = remote_get(app, id)
            .await
            .map_err(|failure| Refused::new(404, failure.message()))?;
        let Some(meta) = meta else {
            return Ok(None);
        };
        let shape = cloud_shape(&meta.summary);
        let sub = meta.created_by.as_ref().map(|by| by.sub.as_str());
        if !app.store.signed.snapshot().sees_edit(&shape, sub) {
            return Err(Refused::new(403, crate::kinds::UNAVAILABLE));
        }
        let (project, _) = remote_download(app, &meta.body_url)
            .await
            .map_err(|message| Refused::new(404, message))?;
        Ok(Some((with_creator(project, &meta), meta)))
    }
    .await;
    let (project, meta) = match fetched {
        Ok(Some(found)) => found,
        Ok(None) => {
            projects.forget(id);
            return Err(Refused::new(404, "no such project"));
        }
        Err(refused) => {
            projects.forget(id);
            if refused.status == 403 {
                return Err(refused);
            }
            return Err(Refused::new(
                404,
                format!("Couldn't download it from the cloud: {}", refused.message),
            ));
        }
    };
    projects
        .made_on
        .lock()
        .insert(id.to_owned(), made_on_name(meta.updated_by.as_deref()));
    take(app, id, project, meta.rev)
        .await
        .map_err(|message| Refused::new(404, message))?;
    diag::info(
        "cloud",
        &format!("{id} downloaded from the cloud (rev {})", meta.rev),
    );
    // The editor opens now; the footage follows in the background, and the research and chat another Mac did.
    for which in 0..3 {
        let (app, id) = (Arc::clone(app), id.to_owned());
        tokio::spawn(async move {
            let (what, result) = match which {
                0 => ("footage", crate::cloud_media::ensure_local(&app, &id).await),
                1 => ("research", crate::research_cloud::pull(&app, &id).await),
                _ => (
                    "chat",
                    crate::chat_sync::pull(&app, &id, app.agent.chat_loaded(&id)).await,
                ),
            };
            if let Err(why) = result {
                diag::warn("cloud", &format!("fetching {id}'s {what}: {why}"));
            }
        });
    }
    Ok(())
}

/// The computer project `id` was last edited on, as the cloud said; `None` when it's this one or nobody says.
pub fn made_on(app: &Arc<App>, id: &str) -> Option<String> {
    let projects = projects_of(app);
    let mine = made_on_name(Some(projects.holder()));
    if let Some(known) = projects.made_on.lock().get(id).cloned() {
        return if known == mine { None } else { known };
    }
    if !projects.on() {
        return None;
    }
    projects.made_on.lock().insert(id.to_owned(), None);
    let (app, id) = (Arc::clone(app), id.to_owned());
    tokio::spawn(async move {
        let projects = projects_of(&app);
        match remote_get(&app, &id).await {
            Ok(meta) => {
                projects.made_on.lock().insert(
                    id,
                    made_on_name(meta.and_then(|meta| meta.updated_by).as_deref()),
                );
            }
            Err(_) => {
                projects.made_on.lock().remove(&id);
            }
        }
    });
    None
}

/// `edit take <id>`: a cloud project brought to this machine as opening it does, and who's editing it now.
pub async fn take_here(app: &Arc<App>, id: &str) -> Result<Value, Refused> {
    let projects = projects_of(app);
    let (worker, owned) = (Arc::clone(app), id.to_owned());
    let here = tokio::task::spawn_blocking(move || worker.store.get(&owned).is_some())
        .await
        .unwrap_or(false);
    if !projects.on() {
        if here {
            return Ok(json!({ "brought": false, "cloud": false, "holder": null }));
        }
        return Err(Refused::new(
            409,
            "this Edit isn't signed in, so a cloud project can't be brought here (edit login)",
        ));
    }
    if here && !projects.is_cloud(id) {
        return Ok(json!({ "brought": false, "cloud": false, "holder": null }));
    }
    fetch_here(app, id)
        .await
        .map_err(|refused| Refused::new(409, refused.message))?;
    let meta = remote_get(app, id)
        .await
        .map_err(|failure| Refused::new(409, failure.message()))?;
    let holder = meta
        .and_then(|meta| meta.holder)
        .filter(|holder| holder != projects.holder())
        .map(|holder| display_name(&holder));
    Ok(json!({ "brought": !here, "cloud": true, "holder": holder }))
}

/// Takes the lock from whoever has it and shows their latest version.
pub async fn take_over(app: &Arc<App>, id: &str) -> Result<Value, Refused> {
    let projects = projects_of(app);
    if !projects.on() || !projects.is_cloud(id) {
        return Err(Refused::new(409, "this isn't a cloud project"));
    }
    let busy = take_turn(projects, id, Step::Acquire, Duration::from_secs(30)).await?;
    let result = acquire(app, id, true).await;
    drop(busy);
    persist(app).await;
    projects.emit(id);
    result.map_err(|message| Refused::new(409, message))?;
    Ok(projects.status(id))
}

/// Moves a project only on this machine to the cloud; its media follow after the first push.
pub async fn move_to_cloud(app: &Arc<App>, id: &str, footage: bool) -> Result<Value, Refused> {
    let projects = projects_of(app);
    if !projects.on() {
        return Err(Refused::new(
            400,
            "Cloud is off: this build has no cloud token.",
        ));
    }
    let (worker, owned) = (Arc::clone(app), id.to_owned());
    let here = tokio::task::spawn_blocking(move || {
        let here = worker.store.get(&owned).is_some();
        if here && !footage {
            crate::cloud_media::set_no_footage(worker.store.home(), &owned, true);
        }
        here
    })
    .await
    .unwrap_or(false);
    if !here {
        return Err(Refused::new(400, "no such project"));
    }
    projects.adopt(id);
    projects.emit(id);
    Ok(projects.status(id))
}

/// Deletes `id` from the cloud (before it's deleted here); whether the cloud had it.
pub async fn remove(app: &Arc<App>, id: &str) -> Result<bool, String> {
    let projects = projects_of(app);
    let local = app.store.cached(id).is_some() || {
        let (worker, owned) = (Arc::clone(app), id.to_owned());
        tokio::task::spawn_blocking(move || worker.store.get(&owned).is_some())
            .await
            .unwrap_or(false)
    };
    if !projects.on() || !crate::store::valid_id(id) {
        projects.forget(id);
        return Ok(false);
    }
    if local && !projects.is_cloud(id) {
        return Ok(false);
    }
    let holder = projects.holder().to_owned();
    let kept = projects
        .with(id, |entry| entry.saved.token.clone())
        .flatten();
    let deleted: Result<bool, ConvexFailure> = async {
        let token = match kept {
            Some(token) => token,
            None => match remote_acquire(app, id, &holder, false).await? {
                Acquired::HeldBy(held_by) => {
                    return Err(ConvexFailure::function(
                        &format!("{held_by} is editing it."),
                        Some("locked".to_owned()),
                        Value::Null,
                    ))
                }
                Acquired::Got(token) => token,
            },
        };
        remote_delete(app, id, Some(&token)).await
    }
    .await;
    let deleted = deleted.map_err(|failure| match failure.kind {
        ConvexKind::Unreachable => {
            "Can't reach the cloud to delete it there too; try again when you're online.".to_owned()
        }
        ConvexKind::Function if failure.code.as_deref() == Some("locked") => {
            format!("Can't delete it: {}", failure.said)
        }
        _ => failure.message(),
    })?;
    projects.forget(id);
    diag::info("cloud", &format!("{id} deleted from the cloud"));
    Ok(deleted)
}

/// The cloud's projects for the home screen, with each one's lock, whether it's here, and this machine's statuses.
pub async fn list(app: &Arc<App>) -> Value {
    let projects = projects_of(app);
    if !projects.on() {
        return json!({ "on": false, "statuses": projects.statuses() });
    }
    let holder = projects.holder().to_owned();
    let items = match remote_list(app).await {
        Ok(items) => items,
        Err(failure) => {
            return json!({
                "error": failure.message(),
                "holder": holder,
                "offline": failure.kind == ConvexKind::Unreachable,
                "on": true,
                "statuses": projects.statuses(),
            })
        }
    };
    let statuses = projects.statuses();
    let who = app.store.signed.snapshot();
    let rows: Vec<Value> = items
        .iter()
        .filter(|item| {
            who.sees_edit(
                &cloud_shape(item.get("summary").unwrap_or(&Value::Null)),
                item.pointer("/createdBy/sub").and_then(Value::as_str),
            )
        })
        .map(|item| {
            let id = field_str(item, "projectId").unwrap_or_default();
            let holder_now = item.get("lock").and_then(live_holder);
            let updated_by = item.get("updatedBy").cloned().unwrap_or(Value::Null);
            json!({
                "here": holder_now.as_deref() == Some(holder.as_str()),
                "holder": holder_now.as_deref().map(display_name),
                "local": crate::store::valid_id(&id) && local_file(app, &id),
                "created_by": creator_value(item.get("createdBy").and_then(creator_of).as_ref()),
                "name": item.get("name").cloned().unwrap_or(Value::Null),
                "rev": item.get("rev").cloned().unwrap_or(Value::Null),
                "summary": item.get("summary").cloned().unwrap_or(Value::Null),
                "updated_by": updated_by.as_str().map_or(updated_by.clone(), |by| json!(display_name(by))),
                "updated_here": updated_by.as_str() == Some(holder.as_str()),
                "updated_ms": item.get("updatedAt").cloned().unwrap_or(Value::Null),
                "id": id,
            })
        })
        .collect();
    json!({ "holder": holder, "on": true, "projects": rows, "statuses": statuses })
}

fn local_file(app: &App, id: &str) -> bool {
    app.store.cached(id).is_some()
        || app
            .store
            .home()
            .join("projects")
            .join(format!("{id}.json"))
            .is_file()
}

/// The cloud's projects, each one's id, name and rev, of every kind: `None` with the cloud off.
pub async fn listed(app: &Arc<App>) -> Result<Option<Vec<(String, String, u64)>>, String> {
    if !projects_of(app).on() {
        return Ok(None);
    }
    let items = remote_list(app)
        .await
        .map_err(|failure| failure.message())?;
    Ok(Some(
        items
            .iter()
            .filter_map(|item| {
                Some((
                    field_str(item, "projectId")?,
                    field_str(item, "name")?,
                    item.get("rev").and_then(Value::as_u64).unwrap_or(0),
                ))
            })
            .collect(),
    ))
}

/// This machine's record of cloud project `id`: its base rev and whether it has changes not pushed.
pub fn synced(app: &App, id: &str) -> Option<(u64, bool)> {
    let projects = projects_of(app);
    projects.with(id, |entry| (entry.saved.rev, entry.saved.dirty))
}

/// On the way out: pushes what's left and lets every lock go, inside the quit budget.
pub async fn shutdown(app: &Arc<App>) {
    let projects = projects_of(app);
    projects.stop();
    if !projects.on() {
        return;
    }
    let held = projects.entries().into_iter().filter_map(|(id, entry)| {
        (entry.saved.token.is_some() || entry.busy == Some(Step::Acquire)).then_some(id)
    });
    let t = projects.timing();
    let call = t.quit_call;
    let budget = t.quit_budget;
    let wait = ms(t.quick + 5_000);
    let work = futures_util::future::join_all(held.map(|id| {
        let app = Arc::clone(app);
        async move {
            let projects = projects_of(&app);
            // Wait inside the shared quit budget. An in-flight save can advance
            // the base or clear dirty, and a release can remove our lock.
            let Ok(busy) = take_turn(projects, &id, Step::Release, wait).await else {
                return;
            };
            let Some((token, dirty, base, edits)) = projects
                .with(&id, |entry| {
                    entry
                        .saved
                        .token
                        .clone()
                        .map(|token| (token, entry.saved.dirty, entry.saved.rev, entry.edits))
                })
                .flatten()
            else {
                return;
            };
            if let (true, Some(live)) = (dirty, app.store.cached(&id)) {
                let body = live.json.to_string();
                projects.attempting(&id, base, &body);
                match remote_push(&app, &live.project, body, base, Some(&token), call, call).await {
                    Ok(rev) => {
                        projects.with(&id, |entry| {
                            entry.pushed(rev, edits);
                            entry.saved.attempt = None;
                        });
                    }
                    Err(failure) => diag::warn(
                        "cloud",
                        &format!("pushing {id} on exit: {}", failure.message()),
                    ),
                }
            }
            let _ = remote_release(&app, &id, &token, call).await;
            projects.with(&id, Entry::released);
            drop(busy);
            projects.persist();
        }
    }));
    let _ = tokio::time::timeout(ms(budget), work).await;
}

/// Lets go of every lock (signing out).
pub async fn release_all(app: &Arc<App>) {
    let projects = projects_of(app);
    let held: Vec<String> = projects
        .entries()
        .into_iter()
        .filter(|(_, entry)| entry.saved.token.is_some())
        .map(|(id, _)| id)
        .collect();
    for id in held {
        release(app, &id).await;
    }
    persist(app).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn quit_starts_cloud_shutdown_while_a_connection_is_still_draining() {
        let home = tempfile::tempdir().unwrap();
        let mut config = crate::Config::new(home.path());
        config.token = false;
        let app = App::open(&config).unwrap();
        let (release, drain) = tokio::sync::oneshot::channel();
        // Stand in for the listener task without binding a socket or starting cloud sync.
        let server = crate::Server {
            app: Arc::clone(&app),
            addr: ([127, 0, 0, 1], 0).into(),
            stop: None,
            task: tokio::spawn(async move {
                let _ = drain.await;
                Ok(())
            }),
            owns_process: false,
        };
        let quit = tokio::spawn(server.stop());
        let began = tokio::time::timeout(Duration::from_secs(1), async {
            while !app.cloud_projects.stopped.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        let _ = release.send(());
        quit.await.unwrap();
        assert!(
            began.is_ok(),
            "cloud shutdown waited for the listener to drain"
        );
    }

    #[test]
    fn parallel_cloud_saves_reopen_with_every_project_and_private_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let sync = CloudProjects::open(dir.path(), "local");
        std::thread::scope(|scope| {
            let sync = &sync;
            for n in 0..16 {
                scope.spawn(move || {
                    let id = format!("p{n}");
                    sync.adopt(&id);
                    sync.with(&id, |entry| entry.saved.rev = n + 1);
                    sync.persist();
                });
            }
        });
        let again = CloudProjects::open(dir.path(), "local");
        for n in 0..16 {
            assert_eq!(again.saved_rev(&format!("p{n}")), n + 1);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                dir.path()
                    .join(STATE_DIR)
                    .join(STATE)
                    .metadata()
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o077,
                0
            );
        }
    }

    #[test]
    fn timings_keep_their_relations() {
        assert!(timing_problems(&SyncTiming::default()).is_empty());
    }

    #[test]
    fn holders_are_shown_without_their_folder_id() {
        assert_eq!(display_name("Sphe's MacBook #k3j2abcd12"), "Sphe's MacBook");
        assert_eq!(display_name("Old Mac"), "Old Mac");
        assert_eq!(
            made_on_name(Some("Lauana's MacBook Pro #3f2a1b2c")),
            Some("Lauana's Mac".to_owned())
        );
        assert_eq!(
            made_on_name(Some("Sphe's PC")),
            Some("Sphe's PC".to_owned())
        );
        assert_eq!(holder_label("  ", "abcdefgh"), "Someone #abcdefgh");
    }

    #[test]
    fn earlier_attempts_on_one_base_are_remembered() {
        let first = next_attempt(None, 3, "a");
        let second = next_attempt(Some(&first), 3, "b");
        assert_eq!(second.earlier, vec!["a".to_owned()]);
        assert!(is_own_save(Some(&second), 4, "a"));
        assert!(is_own_save(Some(&second), 4, "b"));
        assert!(!is_own_save(Some(&second), 5, "b"));
        let moved = next_attempt(Some(&second), 4, "c");
        assert!(moved.earlier.is_empty());
    }

    #[test]
    fn saved_state_reads_as_the_bun_server_wrote_it() {
        let old =
            read_saved(&json!({ "rev": 3, "dirty": false, "token": "t" })).unwrap_or_default();
        assert!(old.worked);
        let none = read_saved(&json!({ "rev": 3, "dirty": true })).unwrap_or_default();
        assert!(!none.worked);
        assert!(read_saved(&json!({ "rev": -1 })).is_none());
        let text = serde_json::to_string(&write_saved(&Saved {
            rev: 2,
            dirty: true,
            token: None,
            attempt: None,
            worked: false,
            left_by: None,
        }))
        .unwrap_or_default();
        assert_eq!(text, r#"{"rev":2,"dirty":true}"#);
        // Someone's own unsent changes stay marked as theirs through a restart.
        let theirs = json!({ "rev": 2, "dirty": true, "leftBy": "person-a" });
        let read = read_saved(&theirs).unwrap_or_default();
        assert_eq!(read.left_by.as_deref(), Some("person-a"));
        assert_eq!(
            serde_json::to_value(write_saved(&read)).unwrap_or_default()["leftBy"],
            "person-a"
        );
    }

    #[test]
    fn a_failed_call_leads_where_it_should() {
        let me = "Me #abcdefgh";
        assert_eq!(
            decide_failure(&ConvexFailure::unreachable("x", false), me),
            FailureDecision::Offline
        );
        let theirs = ConvexFailure::function(
            "locked",
            Some("locked".to_owned()),
            json!({ "heldBy": "Them" }),
        );
        assert_eq!(
            decide_failure(&theirs, me),
            FailureDecision::Lost("Them".to_owned())
        );
        let ours =
            ConvexFailure::function("locked", Some("locked".to_owned()), json!({ "heldBy": me }));
        assert_eq!(decide_failure(&ours, me), FailureDecision::RetakeLock);
        let conflict = ConvexFailure::function("c", Some("conflict".to_owned()), Value::Null);
        assert_eq!(decide_failure(&conflict, me), FailureDecision::Conflict);
    }

    #[test]
    fn the_lock_follows_presence() {
        let t = SyncTiming::default();
        let mut entry = Entry::new(Saved::default());
        assert_eq!(entry.step(0, false, false, &t), None);
        entry.viewers.insert("page".to_owned(), 0);
        assert_eq!(entry.step(1, false, false, &t), Some(Step::Acquire));
        entry.acquired("token".to_owned(), 1);
        assert_eq!(entry.step(2, false, false, &t), None);
        entry.wrote(3);
        assert_eq!(entry.step(4, false, false, &t), None);
        assert_eq!(
            entry.step(3 + t.debounce, false, false, &t),
            Some(Step::Push)
        );
        entry.pushed(1, entry.edits);
        assert_eq!(
            entry.step(10 + t.renew_every, false, false, &t),
            Some(Step::Renew)
        );
        entry.viewers.clear();
        entry.closing = true;
        assert_eq!(
            entry.step(20 + t.renew_every, false, false, &t),
            Some(Step::Release)
        );
        assert_eq!(
            export_keys(r#""edit%2Fexports%2Fp1%2Feffect-a.mp4""#).len(),
            1
        );
    }
}
