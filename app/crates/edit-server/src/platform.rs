//! The server's side of the machine it runs on, started with the server
//! (`start`) and stopped with it (`stop`):
//! - the window's long poll (window.rs) and when it was last used (presence.ts);
//! - the places the system may ask about before they're read (folder_access.rs);
//! - memory and headroom, read on a loop, each reading kept in the memory
//!   record (memory.rs, headroom.rs, memory_record.rs);
//! - the cache cleaner: the ledger counted 30 s in, the first pass at 10
//!   minutes, then hourly (cache_cleanup.rs);
//! - the machine kept awake while something runs or host mode is on (awake.rs);
//! - host mode's login service (host.ts `service`, `hostOn`);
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
}

impl Platform {
    pub fn new(home: &Path) -> Self {
        let window = Window::default();
        window.set_icon(crate::app_icon::read(home));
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

    /// Asks the server to stop (`edit stop`, the window's Quit).
    pub fn ask_stop(&self) {
        self.stop.send_replace(true);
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
        loops.push(tokio::task::spawn_blocking(crate::process::prepare));
        loops.push(tokio::spawn(reach_data_folder(Arc::downgrade(app))));
        let used_at = Arc::clone(&platform.used_at);
        let record = Arc::clone(&platform.record);
        loops.push(tokio::spawn(Arc::clone(&platform.headroom).run(
            move || Some(used_at.load(Ordering::Relaxed)).filter(|at| *at > 0),
            move |sample| record.on_sample(sample, now_ms()),
        )));
        loops.push(tokio::spawn(keep_awake(Arc::downgrade(app))));
        loops.push(tokio::spawn(clean_cache(Arc::downgrade(app))));
    }

    /// Stops the loops and lets the machine sleep.
    pub fn stop(&self) {
        for one in self.loops.lock().drain(..) {
            one.abort();
        }
        self.awake.release(false);
    }
}

/// What a cache pass needs of the server (blocking: the projects are listed).
pub fn cache_context(app: &App) -> Context {
    Context {
        home: app.store.home().to_path_buf(),
        cache: app.store.cache_dir(),
        busy: app.exports.running().into_iter().collect(),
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
    let roots = tokio::task::spawn_blocking(move || asked.use_data_folder(&home))
        .await
        .unwrap_or_default();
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
        let looked = tokio::task::spawn_blocking(move || {
            let working = strong
                .exports
                .running()
                .first()
                .map(|id| format!("export:{id}"));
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
    let done = tokio::task::spawn_blocking(move || {
        let cache = strong.store.cache_dir().to_string_lossy().into_owned();
        let open = strong.platform.access.unanswered(&[cache]);
        if !open.is_empty() {
            return Err(open);
        }
        let ctx = cache_context(&strong);
        let cleaner = &strong.platform.cleaner;
        Ok(if clean {
            cleaner.clean(&ctx)
        } else {
            format!("this computer holds {} of Edit's", cleaner.count(&ctx))
        })
    })
    .await;
    match done {
        Ok(Ok(line)) => crate::diag::info("cache", &line),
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
