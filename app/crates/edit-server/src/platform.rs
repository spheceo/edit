//! The server's side of the machine it runs on, started with the server
//! (`start`) and stopped with it (`stop`):
//! - the window's long poll (window.rs) and when it was last used (presence.ts);
//! - the places the system may ask about before they're read (folder_access.rs);
//! - memory and headroom, read on a loop, each reading kept in the memory
//!   record (memory.rs, headroom.rs, memory_record.rs);
//! - the cache cleaner: the ledger counted 30 s in, the first pass at 10
//!   minutes, then hourly (cache_cleanup.rs);
//! - the machine kept awake while something runs or host mode is on (awake.rs);
//! - host mode's login service (host.ts `service`, `hostOn`), and Edit's icon in the menu bar or tray (show_in.rs);
//! - a stop asked for (`POST /api/host/stop`), which `run` waits on;
//! - the server stopping (`close`): what's held open only to wait (the window's long poll, the page's socket, an
//!   `edit` command's stream) ends at once, so the stop waits only on real requests (lib.rs `Server::stop`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use parking_lot::Mutex;
use tokio::task::JoinHandle;

use crate::awake::Awake;
use crate::cache_cleanup::{Cleaner, Context, CLEAN_EVERY, COUNT_AFTER, FIRST_CLEAN_AFTER};
use crate::files::{now_ms, user_home};
use crate::folder_access::FolderAccess;
use crate::headroom::Watch;
use crate::local::{Background, Resets};
use crate::memory::Memory;
use crate::memory_record::Record;
use crate::window::Window;
use crate::App;

/// macOS's id for Edit, its LaunchAgent's label's start (host.ts `BUNDLE_ID`).
const BUNDLE_ID: &str = "com.spheceo.edit";

pub struct Platform {
    pub window: Window,
    pub access: Arc<FolderAccess>,
    pub memory: Memory,
    pub record: Arc<Record>,
    pub headroom: Arc<Watch>,
    pub cleaner: Arc<Cleaner>,
    pub awake: Arc<Awake>,
    pub resets: Resets,
    pub background: Background,
    /// When the window was last used (ms; 0: not since the server started).
    used_at: Arc<AtomicU64>,
    stop: tokio::sync::watch::Sender<bool>,
    closing: tokio::sync::watch::Sender<bool>,
    loops: Mutex<Vec<JoinHandle<()>>>,
    pub(crate) replacing: std::sync::atomic::AtomicBool,
    /// Why this run stops, and why the last one did (#241: turns were cut off and nothing said by what).
    stops_for: Mutex<String>,
    last_stop: Mutex<String>,
}

impl Platform {
    pub fn new(home: &Path) -> Self {
        let window = Window::default();
        window.set_icon(crate::app_icon::read(home));
        window.set_show(crate::show_in::read(home));
        Self {
            window,
            access: Arc::new(FolderAccess::default()),
            memory: Memory::default(),
            record: Arc::new(Record::open(home)),
            headroom: Arc::new(Watch::default()),
            cleaner: Arc::new(Cleaner::default()),
            awake: Arc::new(Awake::default()),
            resets: Resets::default(),
            background: Background::default(),
            used_at: Arc::new(AtomicU64::new(0)),
            stop: tokio::sync::watch::channel(false).0,
            closing: tokio::sync::watch::channel(false).0,
            loops: Mutex::new(Vec::new()),
            replacing: std::sync::atomic::AtomicBool::new(false),
            stops_for: Mutex::default(),
            last_stop: Mutex::default(),
        }
    }

    /// The window was used now (`POST /api/presence`).
    pub fn used(&self) {
        self.used_at.store(now_ms(), Ordering::Relaxed);
    }

    /// When the window was last used (ms), if since the server started.
    pub fn used_at(&self) -> Option<u64> {
        Some(self.used_at.load(Ordering::Relaxed)).filter(|at| *at > 0)
    }

    /// Asks the server to stop (`edit stop`, the window's Quit), and why: kept for the next run to say.
    pub fn ask_stop(&self, why: &str) {
        why.clone_into(&mut self.stops_for.lock());
        self.stop.send_replace(true);
    }

    /// Why this run stops. Nobody asked Edit itself: the system did (a shutdown, a sign-out, a service stopped).
    pub fn stops_for(&self) -> String {
        let why = self.stops_for.lock().clone();
        if why.is_empty() {
            "this computer shut down or signed out, or Edit's process was told to stop".to_owned()
        } else {
            why
        }
    }

    /// Notes why the last run ended (lib.rs `serve`).
    pub fn note_last_stop(&self, why: String) {
        *self.last_stop.lock() = why;
    }

    /// Why the last run ended; empty when there was none.
    pub fn last_stop(&self) -> String {
        self.last_stop.lock().clone()
    }

    /// Resolves once a stop is asked for.
    pub async fn stop_asked(&self) {
        let mut asked = self.stop.subscribe();
        let _ = asked.wait_for(|asked| *asked).await;
    }

    /// The server is stopping: what waits on `closing` ends now.
    pub fn close(&self) {
        self.closing.send_replace(true);
    }

    /// Resolves once the server is stopping.
    pub async fn closing(&self) {
        let mut closing = self.closing.subscribe();
        let _ = closing.wait_for(|closing| *closing).await;
    }

    /// Starts the machine's loops for `app`'s server.
    pub fn start(app: &Arc<App>) {
        let platform = &app.platform;
        let mut loops = platform.loops.lock();
        loops.push(crate::spawn_blocking(crate::process::prepare));
        let cache = app.store.cache_dir();
        loops.push(crate::spawn_blocking(move || {
            crate::exports::previous::retire_ahead(&cache)
        }));
        loops.push(tokio::spawn(reach_data_folder(Arc::downgrade(app))));
        let used_at = Arc::clone(&platform.used_at);
        let record = Arc::clone(&platform.record);
        let owner = Arc::downgrade(app);
        let maintenance = Mutex::new(Maintenance::default());
        loops.push(tokio::spawn(Arc::clone(&platform.headroom).run(
            move || Some(used_at.load(Ordering::Relaxed)).filter(|at| *at > 0),
            move |sample| {
                if sample.memory.level != crate::memory::Level::Ok {
                    crate::http::immutable::release();
                }
                if let Some(app) = owner.upgrade() {
                    maintenance.lock().sample(&app, sample.memory.level);
                }
                record.on_sample(sample, now_ms())
            },
        )));
        loops.push(tokio::spawn(watch_wake(Arc::downgrade(app))));
        loops.push(tokio::spawn(crate::network::watch(Arc::downgrade(app))));
        loops.push(tokio::spawn(keep_awake(Arc::downgrade(app))));
        loops.push(tokio::spawn(clean_cache(Arc::downgrade(app))));
        loops.push(tokio::spawn(crate::show_in::show(Arc::downgrade(app))));
    }

    /// Stops the loops and lets the machine sleep.
    pub fn stop(&self) {
        for one in self.loops.lock().drain(..) {
            one.abort();
        }
        self.awake.release(false);
    }
}

// Dec 18: cloud blocks stayed in memory under pressure and after Edit went idle.
#[derive(Default)]
struct Maintenance {
    quiet_since: Option<std::time::Instant>,
    shed_idle: bool,
    gpu_down: Option<u64>,
}

impl Maintenance {
    fn idle_release(&mut self, quiet: bool, now: std::time::Instant) -> bool {
        if !quiet {
            self.quiet_since = None;
            self.shed_idle = false;
            return false;
        }
        let since = *self.quiet_since.get_or_insert(now);
        if !self.shed_idle && now.duration_since(since).as_secs() >= 120 {
            self.shed_idle = true;
            return true;
        }
        false
    }

    fn sample(&mut self, app: &App, level: crate::memory::Level) {
        let window = &app.platform.window;
        let quiet = !window.attached()
            && !window.has_viewers()
            && crate::remote_actions::busy_with(app).is_empty();
        let idle_release = self.idle_release(quiet, std::time::Instant::now());
        if level != crate::memory::Level::Ok || idle_release {
            app.blocks.let_go_of_held();
        }
        // Dec 18: a stalled GPU was visible only in edit status.
        if let Some(since) = self.new_gpu_outage(edit_engine::gpu::down()) {
            let title = "GPU not responding";
            let body = format!(
                "Since {}: restart the computer. Work runs on the CPU meanwhile.",
                crate::events::clock(since)
            );
            window.notify(crate::window::Notice {
                key: "gpu-down".into(),
                title: title.into(),
                body: body.clone(),
                path: "/".into(),
            });
            app.feed.publish_about(
                "gpu",
                &format!("{title}. {body}"),
                None,
                crate::events::Severity::Warn,
                None,
            );
        }
    }

    fn new_gpu_outage(&mut self, down: Option<u64>) -> Option<u64> {
        let previous = std::mem::replace(&mut self.gpu_down, down);
        down.filter(|_| previous.is_none())
    }
}

#[cfg(test)]
mod maintenance_tests {
    use super::Maintenance;
    use std::time::{Duration, Instant};

    #[test]
    fn idle_memory_release_waits_two_minutes_and_rearms_after_activity() {
        let mut state = Maintenance::default();
        let now = Instant::now();
        let later = now + Duration::from_secs(120);
        assert!(!state.idle_release(true, now));
        assert!(!state.idle_release(true, later - Duration::from_secs(1)));
        assert!(state.idle_release(true, later));
        assert!(!state.idle_release(true, later));
        assert!(!state.idle_release(false, later));
        assert!(!state.idle_release(true, later));
        assert!(state.idle_release(true, later + Duration::from_secs(120)));
    }

    #[test]
    fn gpu_notice_fires_once_until_the_gpu_recovers() {
        let mut state = Maintenance::default();
        assert_eq!(state.new_gpu_outage(Some(42)), Some(42));
        assert_eq!(state.new_gpu_outage(Some(42)), None);
        assert_eq!(state.new_gpu_outage(None), None);
        assert_eq!(state.new_gpu_outage(Some(43)), Some(43));
    }
}

/// Waiting work protects its own source footage for a day. A stale job
/// must not pin an otherwise unused project forever.
fn holds_footage(job: &crate::jobs::Job, now: u64) -> bool {
    job.live()
        && !job.sending_pinned_review()
        && (job.state != crate::jobs::State::Waiting
            || now.saturating_sub(job.updated_ms) < 86_400_000)
}

pub(crate) fn wire_recovery(app: &Arc<App>) {
    let weak = Arc::downgrade(app);
    app.jobs.use_room_check(move |bytes| {
        weak.upgrade()
            .is_some_and(|app| crate::cache_cleanup::room_to_go_on(&app, bytes))
    });
    app.jobs.note_awake(now_ms());
}

/// Wall time includes suspend on platforms whose monotonic clock pauses.
/// The runner checks the same heartbeat before claiming an overdue job.
async fn watch_wake(app: Weak<App>) {
    use std::time::Duration;
    let mut last = now_ms();
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let Some(app) = app.upgrade() else { return };
        let now = now_ms();
        let gap = now.saturating_sub(last);
        if gap > crate::jobs::WAKE_GAP_MS {
            crate::network::renew(&app).await;
            let _ = tokio::time::timeout(Duration::from_secs(120), async {
                while app.accounts.has_session()
                    && app.accounts.token_left_ms() < crate::accounts::WAKE_RENEW_UNDER_MS
                {
                    // Timing out the wake barrier must not cancel a renewal
                    // after it consumed a refresh token.
                    let accounts = Arc::clone(&app.accounts);
                    let _ = tokio::spawn(async move { accounts.renew().await }).await;
                    if app.accounts.access_token().is_some() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            })
            .await;
            app.jobs.note_awake(now_ms());
            let jobs = app.jobs.shared();
            let _ = crate::spawn_blocking(move || {
                jobs.wake_passing(&format!(
                    "the machine woke after {}",
                    crate::diag::human(gap as f64)
                ));
            })
            .await;
            let jobs = app.jobs.shared();
            tokio::spawn(async move {
                jobs.wake(None).await;
            });
        }
        last = now_ms();
        app.jobs.note_awake(last);
    }
}

/// Projects with work under way. A contended render registry makes the
/// snapshot incomplete, so the cleaner skips project-owned files this pass.
pub(crate) fn cache_activity(app: &App) -> (std::collections::HashSet<String>, bool) {
    let exporting = app.exports.projects_for_cleanup();
    let rendering = app.effects.renders.projects_for_cleanup();
    let incomplete = exporting.is_none() || rendering.is_none();
    let mut busy: std::collections::HashSet<String> = exporting.into_iter().flatten().collect();
    busy.extend(rendering.into_iter().flatten());
    busy.extend(app.agent.running_projects());
    let now = now_ms();
    busy.extend(app.platform.cleaner.recent(now));
    busy.extend(
        app.jobs
            .snapshot()
            .iter()
            .filter(|job| holds_footage(job, now))
            .map(|job| job.project.clone()),
    );
    (busy, incomplete)
}

/// What a cache pass needs of the server (blocking: the projects are listed).
pub fn cache_context(app: &App) -> Context {
    let (busy, render_activity_unknown) = cache_activity(app);
    Context {
        home: app.store.home().to_path_buf(),
        cache: app.store.cache_dir(),
        busy,
        render_activity_unknown,
        done: Default::default(),
        names: app
            .store
            .list()
            .into_iter()
            .map(|summary| (summary.id, summary.name))
            .collect(),
        free: None,
    }
}

/// The data folder's places that may ask, asked about once at the start.
async fn reach_data_folder(app: Weak<App>) {
    let Some(strong) = app.upgrade() else {
        return;
    };
    let access = Arc::clone(&strong.platform.access);
    let home = strong.store.home().to_path_buf();
    drop(strong);
    let asked = Arc::clone(&access);
    let roots = crate::blocking_default(move || asked.use_data_folder(&home)).await;
    if !roots.is_empty() {
        access.reach_roots(&roots).await;
    }
}

/// Every 15 s: the machine held awake while something runs, or host mode is on.
async fn keep_awake(app: Weak<App>) {
    loop {
        let Some(strong) = app.upgrade() else {
            return;
        };
        let looked = crate::spawn_blocking(move || {
            let working = crate::remote_actions::busy_with(&strong).into_iter().next();
            let reachable = host_on(strong.store.home());
            strong.platform.awake.look(working.as_deref(), reachable);
        })
        .await;
        if looked.is_err() {
            crate::diag::warn("awake", "looking at what runs crashed; looking again");
        }
        tokio::time::sleep(crate::awake::EVERY).await;
    }
}

/// The ledger counted 30 s in, the first pass at 10 minutes, then hourly.
async fn clean_cache(app: Weak<App>) {
    tokio::time::sleep(COUNT_AFTER).await;
    cache_pass(&app, false).await;
    tokio::time::sleep(FIRST_CLEAN_AFTER.saturating_sub(COUNT_AFTER)).await;
    loop {
        cache_pass(&app, true).await;
        tokio::time::sleep(CLEAN_EVERY).await;
    }
}

/// One count or pass, unless the cache's place hasn't answered yet (asked now, cleaned next time).
async fn cache_pass(app: &Weak<App>, clean: bool) {
    let Some(strong) = app.upgrade() else {
        return;
    };
    let access = Arc::clone(&strong.platform.access);
    let projects_done = if clean {
        Cleaner::done_on_home(&strong).await
    } else {
        Default::default()
    };
    let done = crate::spawn_blocking(move || {
        let cache = strong.store.cache_dir().to_string_lossy().into_owned();
        let open = strong.platform.access.unanswered(&[cache]);
        if !open.is_empty() {
            return Err(open);
        }
        let mut ctx = cache_context(&strong);
        ctx.done = projects_done;
        let cleaner = &strong.platform.cleaner;
        Ok(if clean {
            cleaner.clean(&ctx)
        } else {
            format!("this computer holds {} of Edit's", cleaner.count(&ctx))
        })
    })
    .await;
    match done {
        Ok(Ok(line)) => {
            crate::diag::info("cache", &line);
            if clean {
                if let Some(app) = app.upgrade() {
                    crate::exports::retention::run(Arc::clone(&app), false).await;
                    let _ = crate::spawn_blocking(move || {
                        crate::cache_cleanup::twins::run(&app);
                    })
                    .await;
                }
            }
        }
        Ok(Err(open)) => {
            tokio::spawn(async move { access.reach_roots(&open).await });
        }
        Err(_) => crate::diag::warn(
            "cache",
            "the cache's pass crashed; it runs again within the hour",
        ),
    }
}

/// Host mode's login service for the Edit on `home` (host.ts `service`).
#[derive(Clone, Debug)]
pub struct Service {
    /// launchd's label, or systemd's unit name without `.service`.
    pub name: String,
    pub file: PathBuf,
    pub systemd: bool,
}

fn default_home() -> PathBuf {
    user_home().join(".edit")
}

/// The service for `home`: the default home's is plain, another's its own; `None` off macOS and Linux.
pub fn service(home: &Path) -> Option<Service> {
    let default = default_home();
    let plain =
        home == default || std::fs::canonicalize(&default).is_ok_and(|default| default == home);
    let own = if plain {
        String::new()
    } else {
        format!("-{}", crate::routes::short_id(&home.to_string_lossy()))
    };
    match std::env::consts::OS {
        "macos" => {
            let name = format!("{BUNDLE_ID}.server{own}");
            Some(Service {
                file: user_home()
                    .join("Library")
                    .join("LaunchAgents")
                    .join(format!("{name}.plist")),
                name,
                systemd: false,
            })
        }
        "linux" => {
            let name = format!("edit{own}");
            let config = std::env::var_os("XDG_CONFIG_HOME")
                .filter(|config| !config.is_empty())
                .map_or_else(|| user_home().join(".config"), PathBuf::from);
            Some(Service {
                file: config
                    .join("systemd")
                    .join("user")
                    .join(format!("{name}.service")),
                name,
                systemd: true,
            })
        }
        _ => None,
    }
}

/// Whether host mode is on for `home`: its service file there and, on Linux, enabled (blocking).
pub fn host_on(home: &Path) -> bool {
    let Some(one) = service(home) else {
        return false;
    };
    if !one.file.exists() {
        return false;
    }
    if !one.systemd {
        return true;
    }
    one.file.parent().is_some_and(|dir| {
        std::fs::symlink_metadata(
            dir.join("default.target.wants")
                .join(format!("{}.service", one.name)),
        )
        .is_ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_pinned_review_upload_can_release_its_other_project_files() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("full.mp4");
        let mut job: crate::jobs::Job = serde_json::from_value(serde_json::json!({
            "key":"full:p", "state":"running", "kind":"full","project":"p", "updated_ms":1, "started_ms":1,
            "args":{"name":"full","path":path,"key":"edit/reviews/p/full.mp4"}
        })).unwrap();
        assert!(holds_footage(&job, 2));
        {
            let _pin = crate::file_pins::pin([&path]);
            assert!(!holds_footage(&job, 2));
            job.args.remove("key");
            assert!(holds_footage(&job, 2));
        }
        assert!(holds_footage(&job, 2));
    }

    #[test]
    fn jobs_protect_working_footage_and_only_recent_waits() {
        let mut job: crate::jobs::Job = serde_json::from_value(serde_json::json!({
            "key":"clean:p", "state":"running", "kind":"clean","project":"p", "updated_ms":1, "started_ms":1
        })).unwrap();
        assert!(holds_footage(&job, 86_400_001));
        job.state = crate::jobs::State::Waiting;
        assert!(holds_footage(&job, 86_400_000));
        assert!(!holds_footage(&job, 86_400_001));
        job.state = crate::jobs::State::Done;
        assert!(!holds_footage(&job, 2));
    }
}
