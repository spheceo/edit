//! Thumbnails (apps/server/src/thumbnails): a YouTube thumbnail made in a chat with the person's own Claude Code,
//! which makes pictures on the team's OpenArt accounts (openart.rs), lays them out in layers (design.rs) and looks
//! at them drawn as the page draws them (render.rs, the page's own drawing code in Chrome). Thumbnails are the
//! team's: kept in mamagi through the relay, a copy here pushed behind (cloud.rs, team_docs.rs); their pictures on
//! R2 under the thumbnail's folder. Claude's turn is in run.rs, the routes in routes/thumbnails.rs.
//!
//! Started with the server: what a restart left unsent goes up, and a turn this Mac had going when Edit stopped is
//! carried on (the `thumbnail` resumer) when Edit is back soon. Before Edit stops, its turns stop without an ending,
//! to be carried on after it.

pub mod assets;
pub mod cloud;
pub mod design;
pub mod graphics;
pub mod openart;
pub mod render;
pub mod review;
pub mod run;
pub mod size;
pub mod types;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use parking_lot::Mutex;
use serde_json::Value;

use crate::jobs::{Job, Resume, Resumer, Resumers};
use crate::team_docs::TeamDocs;
use crate::App;

/// Tests' stand-in for lifting a subject out (Vision, on a Mac): `(input, output, point)` → the subject's box.
pub type CutoutHook =
    Arc<dyn Fn(PathBuf, PathBuf, Option<(f64, f64)>) -> Result<[f64; 4], String> + Send + Sync>;

/// Tests' stand-in for fetching OpenArt's picture (always on https): its link → `(bytes, type)`.
pub type DownloadHook =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<(Vec<u8>, String), String>> + Send + Sync>;

/// What tests put in place of Chrome, the Mac's Vision and OpenArt's picture host (none in a real run).
#[derive(Default)]
pub struct Hooks {
    pub draw: Option<render::DrawHook>,
    pub graphic: Option<render::GraphicHook>,
    pub cutout: Option<CutoutHook>,
    pub download: Option<DownloadHook>,
}

pub struct Thumbnails {
    pub docs: Arc<TeamDocs<cloud::ThumbnailsSpec>>,
    /// The turns on this Mac, by thumbnail.
    pub runs: Mutex<HashMap<String, Arc<run::Running>>>,
    /// Turns at once on this Mac.
    pub slots: Arc<tokio::sync::Semaphore>,
    /// Set once Edit is about to stop or restart: turns stop without an ending, to be carried on after it.
    pub restarting: AtomicBool,
    pub hooks: Mutex<Hooks>,
    pub openart: openart::State,
    pub renderer: render::Renderer,
    /// The team's assets as last read, and when.
    pub team_assets: Mutex<Option<(Instant, Vec<Value>)>>,
    /// A picture's upload: how long one try may take, and the waits before each try again.
    pub putting: Mutex<(Duration, Vec<u64>)>,
    /// When each shared thumbnail's review was last read (review.rs).
    pub reviews_read: Mutex<HashMap<String, Instant>>,
}

impl Default for Thumbnails {
    fn default() -> Self {
        Self {
            docs: Arc::new(TeamDocs::new(cloud::ThumbnailsSpec)),
            runs: Mutex::new(HashMap::new()),
            slots: Arc::new(tokio::sync::Semaphore::new(run::AT_ONCE)),
            restarting: AtomicBool::new(false),
            hooks: Mutex::new(Hooks::default()),
            openart: openart::State::default(),
            renderer: render::Renderer::default(),
            team_assets: Mutex::new(None),
            putting: Mutex::new((Duration::from_secs(120), vec![2_000, 8_000, 30_000])),
            reviews_read: Mutex::new(HashMap::new()),
        }
    }
}

/// OpenArt's account and pending pictures kept in Edit's home; each thumbnail kept here as well as in the cloud,
/// what a restart left unsent going up now.
pub fn start(app: &Arc<App>) {
    openart::use_home(app, Some(app.store.home().to_path_buf()));
    app.thumbnails.docs.use_home(Some(app.store.home()), app);
}

/// Before Edit stops: each turn is stopped without an ending, its job left as it was, so the next start carries it
/// on; the Chrome thumbnails are drawn in is closed.
pub fn stop(app: &App) {
    app.thumbnails.restarting.store(true, Ordering::Release);
    for one in app.thumbnails.runs.lock().values() {
        if !one.ending.load(Ordering::Acquire) {
            one.stop.stop();
        }
    }
    app.thumbnails.renderer.close();
}

/// A turn a restart cut short: carried on, its ending saved, or marked stopped.
pub fn resumers(app: &Arc<App>) -> Resumers {
    let weak: Weak<App> = Arc::downgrade(app);
    let resumer: Resumer = Arc::new(move |job: Job| {
        let weak = weak.clone();
        Box::pin(async move {
            let Some(app) = weak.upgrade() else {
                return Err(Resume::Gone("Edit is stopping".to_owned()));
            };
            run::resume_run(&app, job).await;
            Ok(())
        })
    });
    let mut out = HashMap::new();
    out.insert("thumbnail".to_owned(), resumer);
    out
}
