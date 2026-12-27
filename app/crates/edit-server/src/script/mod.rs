//! Script mode (apps/server/src/script): each script on disk under `<home>/script/scripts/<id>/` in the Bun
//! server's JSON, its versions and chat beside it, synced to every Mac through the cloud (cloud.rs) under the same
//! lock as an edit's (locks.rs), its footage left to the cloud as room runs short (storage.rs), archived and restored
//! from Repack's page (archive.rs), and imported (imports.rs: a YouTube video straight to Edit's originals, a Drive
//! file or folder, a compilation; three at a time and the rest in line, each stopped without deleting it).
//!
//! What Slice 7b plugs in, all on `App.script`:
//! - `jobs.start(...)` runs a script agent turn as a script's job; `jobs.on_ended` hears each end.
//! - `on_saved` hears every save of a script (a cut that renders again); `on_pulled` every revision another Mac
//!   pushed.
//! - `set_share_state` answers a script's review share (`{sharing?, shareFailed?, shared?}`; none: `{}`).
//! - `set_shared_keys` adds Edit's original keys to a body as it's saved (script_handoff.ts `withSharedKeys`).
//! - `set_edit_project` answers which Edit project a script became (`GET .../edit`; none: `null`).
//! - `write`, `update` and `assign_channel` save a body as the routes do (the lock checked, listeners told).

pub mod archive;
pub mod asking;
pub mod audit;
pub mod blocks;
pub mod build;
pub mod can;
mod casefiles;
pub mod chat;
pub mod cloud;
pub(crate) mod comments;
pub mod docs;
pub mod edits;
pub mod exact;
pub mod finder;
pub mod fixing;
pub mod imports;
pub mod jobs;
pub mod links;
pub mod live;
pub mod locks;
pub mod long;
pub mod media;
pub mod missing;
pub mod names;
pub mod naming;
pub mod plan;
pub mod posts;
pub mod preview;
pub mod reading;
pub mod ready;
pub(crate) mod recovery;
pub mod research;
pub mod reuse;
pub mod reviews;
pub mod revise;
pub mod scripting;
pub(crate) mod share_words;
pub mod sources;
pub mod speech;
pub mod stamp;
pub mod storage;
pub mod store;
pub mod streamed;
pub mod style_learn;
pub mod styles;
pub(crate) mod sync;
pub mod tidy;
pub mod trello;
pub mod turn_tools;
pub mod turns;
pub mod versions;
pub mod window;
pub mod work;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::cloud_projects::{CloudProjects, SyncTiming};
use crate::files::{now_ms, write_atomic};
use crate::http::error::{failed, not_found, ApiResult};
use crate::App;

type Saved = Arc<dyn Fn(&str, &Value) + Send + Sync>;
type Pulled = Arc<dyn Fn(&str) + Send + Sync>;
type ShareState = Arc<dyn Fn(&str) -> Value + Send + Sync>;
type SharedKeys = Arc<dyn Fn(&Path, Value) -> Value + Send + Sync>;
type EditProject = Arc<dyn Fn(&App, &str) -> Value + Send + Sync>;

pub(crate) type SaveLock = parking_lot::ReentrantMutex<()>;

/// Script mode's state on this server.
pub struct ScriptMode {
    projects: Arc<CloudProjects>,
    pub lists: store::Lists,
    pub locks: locks::Locks,
    pub sync: cloud::Sync,
    pub jobs: jobs::Jobs,
    /// Footage coming back behind the scripts (archive.rs): never `working`, so a script is worked on meanwhile.
    pub footage: jobs::Jobs,
    /// How many jobs need a script's preview now (archive.rs `wait_back`).
    pub(crate) footage_wanted: Mutex<HashMap<String, usize>>,
    saves: Mutex<HashMap<PathBuf, std::sync::Weak<SaveLock>>>,
    exact: Mutex<HashMap<String, std::sync::Weak<tokio::sync::Mutex<()>>>>,
    pub imports: imports::Imports,
    pub reviews: reviews::Reviews,
    pub trello: trello::Trello,
    /// What `can` reads of a script, kept by its script.json's stamp.
    seen: Mutex<HashMap<PathBuf, (String, Value)>>,
    saved: Mutex<Vec<Saved>>,
    pulled: Mutex<Vec<Pulled>>,
    share_state: Mutex<Option<ShareState>>,
    shared_keys: Mutex<Option<SharedKeys>>,
    edit_project: Mutex<Option<EditProject>>,
}

impl ScriptMode {
    pub fn new(projects: Arc<CloudProjects>) -> Self {
        Self {
            projects,
            lists: store::Lists::default(),
            locks: locks::Locks::default(),
            sync: cloud::Sync::default(),
            jobs: jobs::Jobs::default(),
            footage: jobs::Jobs::behind(),
            footage_wanted: Mutex::default(),
            saves: Mutex::default(),
            exact: Mutex::default(),
            imports: imports::Imports::default(),
            reviews: reviews::Reviews::default(),
            trello: trello::Trello::default(),
            seen: Mutex::new(HashMap::new()),
            saved: Mutex::new(Vec::new()),
            pulled: Mutex::new(Vec::new()),
            share_state: Mutex::new(None),
            shared_keys: Mutex::new(None),
            edit_project: Mutex::new(None),
        }
    }

    pub fn timing(&self) -> SyncTiming {
        self.projects.timing()
    }

    /// An import or a job (Claude, a restore) works on the script here.
    pub fn working(&self, id: &str) -> bool {
        self.jobs.running(id) || self.importing(id)
    }

    /// An import runs on the script here, or waits its turn (imports.rs: three at once).
    pub fn importing(&self, id: &str) -> bool {
        self.imports.importing(id)
    }

    // Serialize the revision check, read and write on this machine. The cloud
    // lock protects against other computers. An update calls write on this thread.
    pub(crate) fn save_lock(&self, dir: &Path) -> Arc<SaveLock> {
        let mut locks = self.saves.lock();
        locks.retain(|_, lock| lock.strong_count() > 0);
        let gate = locks
            .get(dir)
            .and_then(std::sync::Weak::upgrade)
            .unwrap_or_default();
        locks.insert(dir.to_owned(), Arc::downgrade(&gate));
        gate
    }

    /// Saves a script's body: refused while another computer holds its lock; every listener told.
    pub fn write(&self, dir: &Path, script: &Value) -> ApiResult<()> {
        let gate = self.save_lock(dir);
        let _save = gate.lock();
        let id = store::text(script, "id").to_owned();
        self.locks.may_write(&id, &self.timing())?;
        std::fs::create_dir_all(dir).map_err(|error| failed(error.to_string()))?;
        let keyed = match self.shared_keys.lock().clone() {
            Some(add) => add(dir, script.clone()),
            None => script.clone(),
        };
        write_atomic(
            &dir.join("script.json"),
            store::pretty(&store::body(&keyed)).as_bytes(),
        )
        .map_err(|error| failed(error.to_string()))?;
        let listeners: Vec<Saved> = self.saved.lock().clone();
        for listener in listeners {
            listener(&id, script);
        }
        Ok(())
    }

    /// Reads, changes and saves a script: its revision moved on unless `keep_revision`.
    pub fn update(
        &self,
        dir: &Path,
        change: impl FnOnce(&mut Value),
        keep_revision: bool,
    ) -> ApiResult<Value> {
        let gate = self.save_lock(dir);
        let _save = gate.lock();
        let mut script = store::read(dir)?;
        change(&mut script);
        let fields = store::object(&mut script);
        if !keep_revision {
            let revision = fields
                .get("revision")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            fields.insert("revision".to_owned(), json!(revision as i64 + 1));
        }
        fields.insert("updatedAt".to_owned(), json!(now_ms()));
        self.write(dir, &script)?;
        Ok(script)
    }

    /// Relabels the saved body's channel without normalizing it.
    pub fn assign_channel(&self, dir: &Path, channel: &str) -> ApiResult<()> {
        let gate = self.save_lock(dir);
        let _save = gate.lock();
        let text = std::fs::read_to_string(dir.join("script.json"))
            .map_err(|_| not_found("That script is missing."))?;
        let mut script: Value =
            serde_json::from_str(&text).map_err(|_| failed("That script could not be read."))?;
        self.locks
            .may_write(store::text(&script, "id"), &self.timing())?;
        let fields = store::object(&mut script);
        let revision = fields
            .get("revision")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        fields.insert("channel".to_owned(), json!(channel));
        fields.insert("revision".to_owned(), json!(revision as i64 + 1));
        fields.insert("updatedAt".to_owned(), json!(now_ms()));
        write_atomic(&dir.join("script.json"), store::pretty(&script).as_bytes())
            .map_err(|error| failed(error.to_string()))
    }

    /// Hears every save of a script.
    pub fn on_saved(&self, listener: impl Fn(&str, &Value) + Send + Sync + 'static) {
        self.saved.lock().push(Arc::new(listener));
    }

    /// Hears each revision another computer pushed, once it's on disk here.
    pub fn on_pulled(&self, listener: impl Fn(&str) + Send + Sync + 'static) {
        self.pulled.lock().push(Arc::new(listener));
    }

    pub(crate) fn saved_elsewhere(&self, id: &str) {
        let listeners: Vec<Pulled> = self.pulled.lock().clone();
        for listener in listeners {
            listener(id);
        }
    }

    pub fn set_share_state(&self, hook: impl Fn(&str) -> Value + Send + Sync + 'static) {
        *self.share_state.lock() = Some(Arc::new(hook));
    }

    /// A script's review share, as the page shows it (`{}` with nothing shared): reviews.rs's unless a hook answers.
    pub fn share_state(&self, id: &str) -> Value {
        match self.share_state.lock().clone() {
            Some(hook) => hook(id),
            None => self.reviews.state(&self.sync, id),
        }
    }

    pub fn set_shared_keys(&self, hook: impl Fn(&Path, Value) -> Value + Send + Sync + 'static) {
        *self.shared_keys.lock() = Some(Arc::new(hook));
    }

    pub fn set_edit_project(&self, hook: impl Fn(&App, &str) -> Value + Send + Sync + 'static) {
        *self.edit_project.lock() = Some(Arc::new(hook));
    }

    /// The Edit project this script became, if it has one.
    pub fn edit_project(&self, app: &App, id: &str) -> Value {
        self.edit_project
            .lock()
            .clone()
            .map_or(Value::Null, |hook| hook(app, id))
    }

    /// What `can` reads of script `id`, parsed once a change: refused when the person may not see it.
    pub fn check_for(&self, app: &App, data: &Path, id: &str) -> ApiResult<()> {
        let dir = store::script_dir(data, id)?;
        let path = dir.join("script.json");
        let stamp = stamp_of(&path).ok_or_else(|| not_found("That script is missing."))?;
        let kept = self
            .seen
            .lock()
            .get(&dir)
            .filter(|(at, _)| *at == stamp)
            .map(|(_, fields)| fields.clone());
        let fields = match kept {
            Some(fields) => fields,
            None => {
                let script = store::read(&dir)?;
                let fields = json!({
                    "sourceKind": script.get("sourceKind").cloned().unwrap_or(Value::Null),
                    "compilation": script.get("compilation").cloned().unwrap_or(Value::Null),
                    "kind": script.get("kind").cloned().unwrap_or(Value::Null),
                    "channel": script.get("channel"),
                    "createdBy": script.get("createdBy"),
                });
                self.seen.lock().insert(dir, (stamp, fields.clone()));
                fields
            }
        };
        can::require_script(&fields, &app.store.signed.snapshot()).map_err(|message| {
            crate::http::error::ApiError::new(axum::http::StatusCode::FORBIDDEN, message)
        })
    }

    /// Whether the signed-in person may see script `id`.
    pub fn sees(&self, app: &App, data: &Path, id: &str) -> bool {
        self.check_for(app, data, id).is_ok()
    }

    /// The script `id` read for the signed-in person: refused when its kind isn't theirs.
    pub fn read_for(&self, app: &App, data: &Path, id: &str) -> ApiResult<Value> {
        let dir = store::script_dir(data, id)?;
        if !dir.join("script.json").is_file() {
            return Err(not_found("That script is missing."));
        }
        let script = store::read(&dir)?;
        can::require_script(&script, &app.store.signed.snapshot()).map_err(|message| {
            crate::http::error::ApiError::new(axum::http::StatusCode::FORBIDDEN, message)
        })?;
        Ok(script)
    }

    /// A script as the page reads it: the body, where its preview is, and this Mac's state of it.
    pub fn detail(&self, app: &App, data: &Path, mut script: Value) -> Value {
        let id = store::text(&script, "id").to_owned();
        let Ok(dir) = store::script_dir(data, &id) else {
            return script;
        };
        let building = self.jobs.running(&id);
        let failed = store::run_failed(&dir).is_some();
        let state = store::writing_state(&script, building, failed);
        let import_status = script.get("status").cloned().unwrap_or(Value::Null);
        let proxy = store::proxy_path(&dir);
        let proxy_here = proxy.is_file();
        let away = archive::state(app, data, &id, &dir);
        let ready = import_status == json!("ready");
        let coming = !proxy_here
            && ready
            && away.is_none()
            && self.sync.rev_of(data, &id).is_some()
            && self.sync.file_key(data, &id, "proxy.mp4").is_none();
        let preview_up =
            (proxy_here && away.is_none() && !self.sync.same_as_here(data, &id, "proxy.mp4"))
                .then(|| preview_line(&self.sync.footage_state(data, &id, "proxy.mp4"), now_ms()));
        let share = self.share_state(&id);
        let fields = store::object(&mut script);
        fields.insert("status".to_owned(), json!(state));
        fields.insert("importStatus".to_owned(), import_status);
        fields.insert(
            "proxyPath".to_owned(),
            if proxy_here {
                json!(proxy.to_string_lossy())
            } else {
                Value::Null
            },
        );
        if let Some(check) = work::speaker_check(&dir) {
            fields.insert("speakerCheck".to_owned(), check);
        }
        if let Some(away) = away {
            fields.insert("archive".to_owned(), away);
        }
        if coming {
            fields.insert("footageComing".to_owned(), json!(true));
        }
        if let Some(line) = preview_up {
            fields.insert("previewUp".to_owned(), json!(line));
        }
        if let Some(share) = share.as_object() {
            for (name, value) in share {
                fields.insert(name.clone(), value.clone());
            }
        }
        script
    }
}

fn stamp_of(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let at = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(format!("{}:{at}", meta.len()))
}

/// Where a script's footage is on its way up, as the page says it.
pub fn preview_line(state: &Value, now: u64) -> String {
    let mb = |bytes: f64| format!("{} MB", thousands(((bytes / 1e6).round() as u64).max(1)));
    let num = |field: &str| state.get(field).and_then(Value::as_f64).unwrap_or(0.0);
    match store::text(state, "state") {
        "queued" => {
            let ahead = num("ahead") as u64;
            if ahead == 0 {
                format!("queued to go up next ({})", mb(num("total")))
            } else {
                format!(
                    "queued to go up behind {ahead} other file{} ({})",
                    if ahead == 1 { "" } else { "s" },
                    mb(num("total"))
                )
            }
        }
        "sending" => format!("going up: {} of {}", mb(num("done")), mb(num("total"))),
        "retrying" => format!(
            "going up again in {} s ({})",
            ((num("at") - now as f64) / 1000.0).round().max(1.0) as u64,
            store::text(state, "why")
        ),
        "up" => "up; the sync names it next".to_owned(),
        _ => "not queued to go up from here".to_owned(),
    }
}

fn thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (at, char) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(char);
    }
    out
}

/// `value` as a URL's query value.
pub fn encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// A URL's `%XX`-encoded value read back (`+` as a space); one that isn't UTF-8 is kept as it was.
pub fn decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let hex = bytes
            .get(at + 1..at + 3)
            .and_then(|pair| std::str::from_utf8(pair).ok())
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        match (byte, hex) {
            (b'%', Some(decoded)) => {
                out.push(decoded);
                at += 3;
            }
            (b'+', _) => {
                out.push(b' ');
                at += 1;
            }
            _ => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| value.to_owned())
}

/// The scripts' data folder of this app.
pub fn data_of(app: &App) -> PathBuf {
    store::data_dir(app.store.home())
}

/// Starts Script mode: the locks taken back, jobs a restart cut off said so, the sync, the storage rounds and the
/// archive's reactions.
pub fn start(app: &Arc<App>) {
    let _ = app.script.jobs.owner.set(Arc::downgrade(app));
    let data = data_of(app);
    let _ = std::fs::create_dir_all(store::scripts_root(&data));
    app.script.locks.start(&data);
    for id in store::ids(&data) {
        if !recovery::resume(app, &data, &id)
            && !crate::script_agent::resume_revision(app, &data, &id)
            && !scripting::resume(app, &data, &id)
        {
            app.script.jobs.mark_interrupted(&data, &id);
            if let Ok(dir) = store::script_dir(&data, &id) {
                ready::close(app, &dir);
            }
        }
    }
    // Imports a restart cut off before they had a row of their own carry on (a stopped one never does).
    imports::adopt_cut(app, &data);
    cloud::start(app);
    sync::start(app);
    storage::start(app);
    streamed::settle_pending(app);
    reviews::start(app);
    let weak = Arc::downgrade(app);
    // Archives and restores heard from the cloud, acted on after each pull.
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            let Some(app) = weak.upgrade() else {
                return;
            };
            let data = data_of(&app);
            let reacting = Arc::clone(&app);
            let _ = tokio::task::spawn_blocking(move || archive::react(&reacting, &data)).await;
        }
    });
}

/// Lets go of Script mode as Edit quits: the sync stopped and every lock released.
pub async fn shutdown(app: &Arc<App>) {
    app.script.sync.stop();
    locks::release_all(app).await;
}

/// Script ids this person may see that work is running on here (the progress list).
pub fn visible(app: &App, data: &Path, ids: HashSet<String>) -> HashSet<String> {
    ids.into_iter()
        .filter(|id| app.script.sees(app, data, id))
        .collect()
}
