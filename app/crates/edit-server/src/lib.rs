//! Edit's server in Rust: one multi-threaded binary with the project model
//! (edit-core) and the engine (edit-engine) in-process, replacing the Bun
//! server (apps/server) slice by slice, behind the same HTTP and JSON
//! contracts, on the same home folder and files. MIGRATION.md says what has
//! come over and what's next.
//!
//! `serve` starts a server on a Tokio runtime the caller owns (the window,
//! tests); `run` is the `edit-server serve` command: its own runtime, until
//! it's told to stop.

use crate::fields::Fields as _;
pub mod accounts;
pub mod addons;
pub mod agent;
pub mod agent_library;
pub mod app_icon;
pub mod archive;
pub mod ask_claude;
pub mod asked_before;
pub mod avatars;
pub mod awake;
pub mod bots;
pub mod broll;
pub mod browser;
pub mod burned_subtitles;
pub mod cache_cleanup;
mod calls;
pub mod camera_clock;
pub mod cameras;
pub mod captions;
pub mod captions_core;
pub mod case_files;
pub mod changes;
pub mod channel_marks;
pub mod channel_tools;
pub mod channel_uses;
pub mod channels;
pub mod chapters;
mod chat_queue;
pub mod chat_sync;
pub mod checks;
pub mod claude;
pub mod clean;
pub mod clean_view;
pub mod cloud;
pub mod cloud_blocks;
pub mod cloud_media;
pub mod cloud_projects;
pub mod codex;
pub mod coming;
pub mod commands;
pub mod config;
use edit_formats::dates;
pub mod diag;
pub mod drive;
pub mod drive_import;
pub mod drives;
mod earlier_videos;
pub mod ears;
pub mod edit_notes;
pub mod effect_beneath;
pub mod effect_cloud;
pub mod effect_inputs;
pub mod effect_sound;
pub mod effect_tools;
pub mod effects;
mod effects_in;
pub mod encoder;
pub mod end_check;
pub mod events;
pub mod export_bar;
pub mod export_capacity;
pub mod export_folder;
pub mod export_speeds;
pub mod export_steps;
pub mod exports;
pub mod faces;
pub mod failure;
pub mod feedback;
mod fft;
mod fields;
pub mod file_pins;
pub mod files;
pub mod folder_access;
pub mod folders;
pub mod footage_map;
mod google;
pub mod gunfire_pass;
pub mod headroom;
pub mod hearing;
pub mod hearing_log;
pub mod house_pass;
pub mod house_rules;
pub mod http;
pub mod ideas;
mod ids;
pub mod import;
pub mod in_language;
pub mod jobs;
pub mod kanban;
pub mod keychain;
mod keyed_locks;
pub mod kinds;
pub mod lanes;
pub mod languages;
pub mod launcher;
pub mod ledger;
mod leftovers;
mod lessons_export;
pub mod library;
pub mod library_tools;
mod limited;
pub mod links;
pub mod local;
pub mod local_files;
pub mod log_read;
pub mod log_ship;
pub mod machines_line;
pub mod map_tiles;
mod markup;
pub mod mcp;
pub mod media;
pub mod memory;
pub mod memory_record;
pub mod missing_media;
pub mod moving_seats;
pub mod mp4_index;
pub mod music_removal;
pub mod names;
pub mod native_sources;
pub(crate) mod network;
pub mod offboard;
pub mod old_copies;
pub mod open_files;
pub mod opencode;
pub mod other_projects;
pub mod outages;
pub mod package;
pub mod paid;
pub mod patch;
mod patterns;
pub mod people;
pub mod platform;
pub mod playback;
pub mod playback_stream;
pub mod problem_reports;
pub mod process;
pub mod project_script;
pub mod project_state;
mod provider_process;
pub mod ranges;
pub mod refetch;
pub mod relay;
pub mod remote_actions;
pub mod remote_cli;
pub mod render;
pub mod research;
pub mod research_cloud;
pub mod research_web;
pub mod retry_after_update;
mod review_notes;
pub mod reviews;
pub mod routes;
pub mod run_lease;
pub mod scheduler;
pub mod script;
pub mod script_agent;
pub mod script_auto_edit;
pub mod script_handoff;
pub mod script_import;
pub mod script_layout;
pub mod seats;
pub mod service;
pub mod sharpness;
pub mod show_in;
pub mod skills;
pub mod slowed;
mod spans;
pub mod speaker_captions;
pub mod speakers;
pub mod stalls;
pub mod stills;
pub mod stop;
mod storage;
pub mod store;
pub mod storyboard;
pub mod subtitle_fixes;
pub mod subtitles;
pub mod subtitles_tools;
pub mod support;
pub mod take_voice;
pub mod teaching;
pub mod teaching_read;
mod team_chat;
pub mod team_docs;
pub mod team_feed;
mod team_pictures;

pub mod team_turn;
pub mod thumbnails;
mod timeline_insert;
pub mod timeline_media;
mod timers;
pub mod trace;
pub mod trace_read;
mod tracking;
pub mod transcribe;
pub mod tunnel;
pub mod turn_end;
pub mod turns;
pub mod update;
pub mod update_paused;
pub mod upload_words;
pub mod uploads;
pub mod voice;
pub mod voiceover;
pub mod voices;
pub mod waits;
pub mod watch;
pub mod web_tools;
pub mod window;
pub mod word_cuts;
pub mod wyhash;
pub mod youtube_auth;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

pub use config::Config;

/// Keep the original error text at boundaries returning a message to Edit.
/// For network requests use service::words instead so signed URLs stay private.
pub(crate) trait ResultMessage<T> {
    fn or_message(self) -> Result<T, String>;
}

impl<T, E: std::fmt::Display> ResultMessage<T> for Result<T, E> {
    fn or_message(self) -> Result<T, String> {
        self.map_err(|error| error.to_string())
    }
}

/// Small lists accumulated one choice at a time keep their initial order and any existing entries.
pub(crate) fn push_unique<T: PartialEq>(items: &mut Vec<T>, value: T) {
    if !items.contains(&value) {
        items.push(value);
    }
}

/// Merge a borrowed list without cloning entries already present.
pub(crate) fn extend_unique<'a, T: PartialEq + Clone + 'a>(
    items: &mut Vec<T>,
    values: impl IntoIterator<Item = &'a T>,
) {
    for value in values {
        if !items.contains(value) {
            items.push(value.clone());
        }
    }
}

/// Walk a batch in first-seen order, with one lookup per item.
pub(crate) fn distinct<T: Copy + Eq + std::hash::Hash>(
    values: impl IntoIterator<Item = T>,
) -> impl Iterator<Item = T> {
    let mut seen = std::collections::HashSet::new();
    values.into_iter().filter(move |value| seen.insert(*value))
}

#[test]
fn list_merges_preserve_order_and_existing_repeats() {
    let mut current = vec!["a", "b", "a"];
    extend_unique(&mut current, &["c", "a", "d", "d"]);
    push_unique(&mut current, "b");
    push_unique(&mut current, "e");
    assert_eq!(current, ["a", "b", "a", "c", "d", "e"]);
    assert_eq!(
        distinct(current).collect::<Vec<_>>(),
        ["a", "b", "c", "d", "e"]
    );
}

pub(crate) use edit_formats::reject_if;

/// Hundreds of request and tool handlers pass different closures to the same blocking pool.
/// Give Tokio one task type per result type so changing one handler recompiles less code.
#[track_caller]
pub(crate) fn spawn_blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> JoinHandle<T> {
    let work: Box<dyn FnOnce() -> T + Send> = Box::new(work);
    tokio::task::spawn_blocking(work)
}

/// Blocking callers choose how a worker failure reaches the user. Keep join failures
/// distinct from errors returned by the work itself. A dropped caller never runs the
/// work a second time.
pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    spawn_blocking(work).await.or_message()
}

/// Best-effort tasks return their default if the worker fails. Callers
/// that must distinguish failure from absence use `blocking` instead.
pub(crate) async fn blocking_default<T: Default + Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> T {
    spawn_blocking(work).await.unwrap_or_default()
}

#[tokio::test]
async fn only_best_effort_workers_default_on_failure() {
    assert_eq!(blocking_default(|| Some(2)).await, Some(2));
    assert!(!blocking_default(|| false).await);
    assert_eq!(
        blocking_default(|| -> Option<u8> { panic!("read failed") }).await,
        None
    );
    assert!(blocking(|| -> u8 { panic!("read failed") }).await.is_err());
}

pub(crate) async fn checked_work<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    spawn_blocking(work)
        .await
        .map_err(|error| format!("this crashed ({error}); this is a bug in Edit"))
}

/// File, engine and browser tools report their own failures to the caller verbatim.
pub async fn tool_work<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    spawn_blocking(work)
        .await
        .map_err(|error| format!("it crashed ({error}); this is a bug in Edit"))?
}

/// How long a stop waits for requests in flight before it lets go of them (those held open only to wait end at once:
/// `Platform::close`). A process left seconds after Quit is still Edit to macOS, which hands it an open meant for a
/// new one (the M4, Dec 16: Edit reopened within 3 s of Quit stayed closed).
const STOP_WAIT: Duration = Duration::from_secs(3);

/// Everything a request can reach.
pub struct App {
    pub(crate) storage: storage::Storage,
    pub store: Arc<store::Store>,
    pub jobs: jobs::Jobs,
    pub feed: events::Feed,
    pub exports: exports::Exports,
    pub scheduler: Arc<scheduler::Scheduler>,
    /// Smooth playback's renders (playback.rs).
    pub playback: playback::Playback,
    pub frames: render::Frames,
    pub waits: waits::Waits,
    pub(crate) pace: Arc<coming::pace::Pace>,
    /// The machine's side: the window, memory, the cache, folders that may ask.
    pub platform: platform::Platform,
    /// This computer's name, as teammates see it.
    pub machine: String,
    pub allowed_hosts: RwLock<Vec<String>>,
    /// The home's token internal routes want (`None`: not asked, as in tests that say so).
    pub api_token: Option<String>,
    /// The web UI's built files on disk; `None`: the packaged or embedded UI (http/assets.rs).
    pub web: Option<PathBuf>,
    pub started: Instant,
    port: AtomicU16,
    /// Slice 4: the sign-in, Edit's relay, the cloud (R2, Convex) and the channels.
    pub accounts: Arc<accounts::Accounts>,
    pub relay: Arc<relay::Relay>,
    /// Whether anything gets through this computer's own connection (a VPN's, above all).
    pub(crate) network: network::Network,
    pub cloud: Arc<cloud::Cloud>,
    pub channels: channels::Channels,
    /// Slice 3a: each file's previews and analysis, the sound library, and footage cleans.
    pub media: media::Processor,
    pub library: library::Library,
    pub(crate) google: google::Google,
    pub cleans: clean::Cleans,
    /// Slice 6c: coded effects (their pages served, watched and rendered) and the browsers they're drawn in.
    pub effects: effects::Effects,
    /// Slice 5a: cloud projects (the lock, push and pull), cloud media (uploads, streams, the reader), the 2 MiB
    /// block cache, archived projects and where each project's footage is.
    pub cloud_projects: Arc<cloud_projects::CloudProjects>,
    pub cloud_media: cloud_media::CloudMedia,
    pub blocks: Arc<cloud_blocks::Blocks>,
    pub archive: archive::Archive,
    pub footage: footage_map::Footage,
    /// Slice 6a: the MCP server's sessions, long tools in flight and the revisions the agent was shown.
    pub mcp: mcp::Mcp,
    /// Slice 5b: the team's live line (one socket per relay), this computer's tunnel and its door, self-update and
    /// the log's shipping to the team's cloud.
    pub machines: machines_line::Lines,
    pub tunnel: tunnel::Tunnel,
    /// Admins on this computer when it isn't theirs (support.rs).
    pub support: support::Support,
    /// The bots the person connected: their clips' links (bots.rs).
    pub(crate) bots: bots::Bots,
    pub(crate) devices: routes::devices::Directory,
    pub(crate) transfers: routes::transfers::Transfers,
    pub updater: update::Updater,
    pub log_ship: log_ship::LogShip,
    pub team_feed: team_feed::TeamFeed,
    pub reviews: reviews::Reviews,
    /// Slice 6a-2: each file's words (transcription through the relay, its waits and refinements).
    pub hearing: hearing::Hearing,
    /// Slice 6b: the in-app agent (Claude Code over stream-json): its chats, turns, queue, slots and first prompts.
    pub agent: agent::Agents,
    /// Slice 6a-3: the small questions asked of Claude (a stand-in in tests), and pyannote's voices.
    pub asks: ask_claude::Asks,
    pub voicing: voices::Voicing,
    /// What other videos asked for and nobody has made a lesson (asked_before.rs).
    pub asked_before: asked_before::AskedBefore,
    /// Slice 8: ideas (the team's, kept in the cloud) and Claude's runs on them.
    pub ideas: ideas::Ideas,
    pub(crate) chat_workers: routes::chat_queue::Workers,
    /// Slice 8: thumbnails (the team's, kept in the cloud), Claude's turns on them, OpenArt and the renderer.
    pub thumbnails: thumbnails::Thumbnails,
    /// Slice 7a: Script mode's scripts, their cloud sync and locks, jobs, storage rounds and imports.
    pub script: script::ScriptMode,
    /// Slice 7a: a project's script import (its job table, the Doc pulled again, the narration hold).
    pub project_scripts: project_script::ProjectScripts,
    /// Slice 7a: a project's image research (one collection at a time per project).
    pub research: research::Research,
    /// Slice 6a-4: the channel's lessons, memories and skills (with the add-ons' places), read from the cloud.
    pub skills: skills::Skills,
}

impl App {
    /// The app on `config`'s home: its store opened, the engine pointed at its cache and tools.
    pub fn open(config: &Config) -> std::io::Result<Arc<Self>> {
        std::fs::create_dir_all(&config.home)?;
        let storage = storage::Storage::open(&config.home)?;
        let store = Arc::new(store::Store::with_folders(
            &config.home,
            storage.pause().is_none(),
        )?);
        let home = store.home().to_path_buf();
        diag::open(&home);
        trace::open_file(&home);
        if storage.pause().is_none() {
            script::store::move_old_names(&home);
        }
        // Process-wide in the engine: the first server in a process sets them.
        edit_engine::util::use_tools(config::tool("ffmpeg"));
        edit_engine::util::use_cache_dir(store.cache_dir());
        edit_engine::log::use_sink(Box::new(diag::EngineSink));
        let google = google::Google::open(&home)?;
        let machine = config::machine_name().unwrap_or_else(|| "this computer".to_owned());
        let allowed = config::allowed_hosts(config.host.as_deref(), Some(&machine));
        let (accounts, relay, cloud) = accounts::open(&home, &store);
        let cloud_projects = Arc::new(cloud_projects::CloudProjects::open(&home, &machine));
        let whose = Arc::downgrade(&accounts);
        let app = Arc::new_cyclic(|weak| Self {
            storage,
            accounts,
            relay,
            network: network::Network::default(),
            cloud,
            channels: channels::Channels::default(),
            media: media::Processor::owned(store.cache_dir(), store.events.clone(), weak.clone()),
            library: library::Library::default(),
            google,
            cleans: clean::Cleans::default(),
            effects: effects::Effects::new(&home),
            script: script::ScriptMode::new(Arc::clone(&cloud_projects)),
            project_scripts: project_script::ProjectScripts::default(),
            research: research::Research::default(),
            cloud_projects,
            cloud_media: {
                let mut media = cloud_media::CloudMedia::with_reserve(cache_cleanup::reserve_for(
                    &store.cache_dir(),
                ));
                media.owner = weak.clone();
                media
            },
            blocks: Arc::new(cloud_blocks::Blocks::new(&store.cache_dir())),
            archive: archive::Archive::default(),
            footage: footage_map::Footage::default(),
            mcp: mcp::Mcp::default(),
            machines: machines_line::Lines::default(),
            tunnel: tunnel::Tunnel::default(),
            support: support::Support::default(),
            bots: bots::Bots::default(),
            devices: routes::devices::Directory::default(),
            transfers: routes::transfers::Transfers::default(),
            updater: update::Updater::default(),
            log_ship: log_ship::LogShip::default(),
            team_feed: team_feed::TeamFeed::default(),
            reviews: reviews::Reviews::default(),
            hearing: hearing::Hearing::default(),
            agent: agent::Agents::open(&home),
            asks: ask_claude::Asks::default(),
            voicing: voices::Voicing::default(),
            asked_before: asked_before::AskedBefore::default(),
            ideas: ideas::Ideas::default(),
            chat_workers: routes::chat_queue::Workers::default(),
            thumbnails: thumbnails::Thumbnails::default(),
            skills: skills::Skills::default(),
            jobs: {
                let jobs = jobs::Jobs::new(&home);
                jobs.use_encoder_busy(encoder::busy);
                jobs.use_who(move || {
                    whose
                        .upgrade()
                        .map_or(accounts::who::Who::Unknown, |accounts| accounts.who())
                });
                jobs
            },
            feed: events::Feed::default(),
            exports: exports::Exports::default(),
            scheduler: Arc::default(),
            playback: playback::Playback::default(),
            frames: render::Frames::new(store.cache_dir()),
            waits: waits::Waits::new(weak.clone()),
            pace: Arc::default(),
            platform: platform::Platform::new(&home),
            api_token: config.token.then(|| config::api_token(&home)),
            web: config
                .web
                .clone()
                .or_else(|| (!http::assets::embedded()).then(|| config.web_dir())),
            started: Instant::now(),
            port: AtomicU16::new(config.port),
            allowed_hosts: RwLock::new(allowed),
            machine,
            store,
        });
        let _ = app.platform.cleaner.owner.set(Arc::downgrade(&app));
        Ok(app)
    }

    /// The port it answers on.
    pub fn port(&self) -> u16 {
        self.port.load(Ordering::Relaxed)
    }
}

/// A running server.
pub struct Server {
    pub addr: SocketAddr,
    pub app: Arc<App>,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<std::io::Result<()>>,
    /// Ends this process's own FFmpeg, Claude and cloudflared children at quit: only a server on a fixed port is
    /// the process's whole life (one on port 0 is a test's, beside other tests' children).
    owns_process: bool,
}

impl Server {
    /// How long `stop` may take where `most` is enough for the rest: longer only to start again with paid requests
    /// still unanswered, which are waited for first (cut off, they'd be paid for twice). Edit.app's window allowed a
    /// restart the 6 s it gives Quit, so with one in flight nothing after that wait was done.
    pub fn stop_within(&self, most: Duration) -> Duration {
        if self.app.platform.replacing.load(Ordering::Acquire) && paid::count() > 0 {
            most + PAID_MOST
        } else {
            most
        }
    }

    /// Stops taking requests, lets those in flight finish (a few seconds at most), and stops the work it started.
    pub async fn stop(mut self) {
        self.app.cloud_media.stopping.store(true, Ordering::Release);
        let replacing = self.app.platform.replacing.load(Ordering::Acquire);
        let why = if replacing { "update" } else { "quit" };
        self.app.feed.publish_about(
            "server",
            &format!("stopping: {why}"),
            None,
            events::Severity::Warn,
            Some(serde_json::json!({"pid":std::process::id(),"why":why})),
        );
        self.app.platform.close();
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.app.jobs.stop();
        // Before anything is waited for: whoever stops this may give up on it.
        if replacing {
            update_paused::keep_renders(&self.app);
        }
        if replacing && !paid::settle(PAID_MOST).await {
            diag::warn!(
                "update",
                "{} paid requests still unanswered at restart",
                paid::count()
            );
        }
        agent::shutdown(
            &self.app,
            replacing.then_some("Edit is updating. This turn carries on by itself once it's back."),
        );
        // Remove the queue before dropping running tasks, whose completion
        // watchers would otherwise start the next import during shutdown.
        let imports = self.app.script.progress();
        for import in imports.iter().rev() {
            if let Some(id) = import.string("id") {
                self.app.script.imports_stop(id);
            }
        }
        if replacing {
            self.app.jobs.freeze(true);
        }
        self.app.effects.renders.stop();
        // Dec 18: draining connections first spent most of the window's quit budget.
        let cloud_shutdown = tokio::spawn({
            let app = Arc::clone(&self.app);
            async move {
                tokio::join!(cloud_projects::shutdown(&app), script::shutdown(&app));
            }
        });
        let task = &mut self.task;
        if tokio::time::timeout(STOP_WAIT, &mut *task).await.is_err() {
            // Streams that never end (a page's socket, `edit events --follow`): let go of them.
            task.abort();
        }
        ideas::stop(&self.app);
        thumbnails::stop(&self.app);
        teaching::stop_queue(&self.app);
        tunnel::stop(&self.app);
        team_feed::stop(&self.app);
        self.app.machines.close_all();
        tokio::join!(
            async {
                let _ = tokio::task::spawn_blocking(trace::flush).await;
                log_ship::finish(&self.app).await;
            },
            async {
                let _ = cloud_shutdown.await;
            }
        );
        self.app.cloud_projects.stop();
        playback::stop(&self.app);
        self.app.exports.stop_all();
        effects::stop(&self.app);
        // Waits for the frame renderer's thread to let go of the GPU (render.rs): blocking, so off the workers.
        let app = Arc::clone(&self.app);
        let _ = crate::spawn_blocking(move || app.frames.stop()).await;
        self.app.media.stop();
        self.app.hearing.stop();
        self.app.platform.stop();
        let _ = crate::spawn_blocking(trace::flush).await;
        let app = Arc::clone(&self.app);
        let _ = crate::spawn_blocking(move || app.agent.flush()).await;
        if replacing {
            self.app.jobs.planned_restart();
        }
        if self.app.api_token.is_some() {
            let own = self.owns_process;
            let _ = crate::spawn_blocking(move || leftovers::end(own, None)).await;
            config::mark_quit(self.app.store.home(), &self.app.platform.stops_for());
        }
    }

    /// Runs until the listener fails or the server is stopped.
    pub async fn wait(mut self) -> std::io::Result<()> {
        match (&mut self.task).await {
            Ok(result) => result,
            Err(error) => Err(std::io::Error::other(error)),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // A test can drop its server without awaiting shutdown while the router still holds the App.
        drop(self.stop.take());
        self.app.frames.stop();
    }
}

fn follows_real_work(trials: Option<&str>) -> bool {
    trials != Some("1")
}

#[cfg(test)]
#[test]
fn trial_servers_skip_real_work() {
    assert!(!follows_real_work(Some("1")));
    assert!(follows_real_work(Some("0")));
    assert!(follows_real_work(None));
}

/// Starts a server for `config` on the caller's Tokio runtime.
pub async fn serve(config: Config) -> std::io::Result<Server> {
    // Before anything opens a file or starts a child, which inherits it (open_files.rs).
    let files = open_files::raise();
    // Someone removed from the team: the copies Edit keeps here go before anything opens them (offboard.rs).
    let home = config.home.clone();
    let _ = crate::spawn_blocking(move || offboard::clear_if_told(&home)).await;
    let options = config.clone();
    let app = crate::spawn_blocking(move || App::open(&options))
        .await
        .map_err(std::io::Error::other)??;
    offboard::mark_left(&app);
    if let Some((before, after)) = files.filter(|(before, after)| after > before) {
        diag::info!("server", "open files allowed: {before} → {after}");
    }
    let host = config
        .host
        .clone()
        .unwrap_or_else(|| "127.0.0.1".to_owned());
    let listener = tokio::net::TcpListener::bind((host.as_str(), config.port)).await?;
    let addr = listener.local_addr()?;
    app.port.store(addr.port(), Ordering::Relaxed);
    // How the last run ended, read before this run marks itself running (log_ship.rs ships it).
    app.log_ship
        .note_stopped(log_ship::last_stop(app.store.home()));
    if app.api_token.is_some() {
        if let Some(why) = config::take_last_stop(app.store.home()) {
            diag::info!("edit", "the last run ended: {why}");
            app.platform.note_last_stop(why);
        }
    }
    if let Some(token) = app.api_token.as_deref() {
        // This process's own children are leftovers only when an update re-ran it in place (the last run's pid is
        // this one's); otherwise they're another server's in the same process (a test's).
        let execed = log_ship::last_pid(app.store.home()) == Some(std::process::id());
        let owner = Arc::clone(&app);
        let _ = crate::spawn_blocking(move || {
            leftovers::end(
                execed,
                owner.api_token.as_deref().map(|token| (addr.port(), token)),
            );
        })
        .await;
        config::mark_running(app.store.home(), addr.port(), token);
    }
    diag::info!(
        "edit",
        "{} answering on http://{addr} for {}",
        config::current_build(),
        app.store.home().display()
    );
    if app.storage.pause().is_none() {
        start_work(Arc::clone(&app), &config);
    } else {
        // Keep the owner and drive status reachable. No project sync, cleanup or recovered work.
        accounts::attach(&app);
        tunnel::start(&app);
    }
    storage::start(&app);
    let router = http::router(Arc::clone(&app));
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = stopped.await;
        })
        .await
    });
    Ok(Server {
        addr,
        app,
        stop: Some(stop),
        task,
        owns_process: config.port != 0,
    })
}

fn start_work(app: Arc<App>, config: &Config) {
    // Read while the page loads, so Home's list is there when it asks.
    let ahead = Arc::clone(&app);
    drop(crate::spawn_blocking(move || ahead.store.list()));
    events::attach(&app);
    stalls::start(&app);
    outages::attach(&app);
    app.cloud.attach(&app);
    platform::wire_recovery(&app);
    waits::attach(&app);
    if config.sign_in_on_terminal {
        app.accounts.sign_in_on_terminal(true);
    }
    // A server that owns its process (never a test's) starts over once a sign-in ends (accounts/who.rs).
    if config.port != 0 {
        let weak = Arc::downgrade(&app);
        app.accounts.when_ended(Arc::new(move || {
            if let Some(app) = weak.upgrade() {
                update::start_over(&app);
            }
        }));
    }
    accounts::attach(&app);
    offboard::attach(&app);
    exports::attach(&app);
    exports::ahead::watch(&app);
    playback::attach(&app);
    refetch::attach(&app);
    // Install handlers before any recovered job can enter a script workflow.
    script_import::register(&app);
    tokio::spawn({
        let app = Arc::clone(&app);
        async move {
            drives::mounted().await;
            let mut resumers = exports::resumers(&app);
            resumers.extend(missing_media::resumers(&app));
            resumers.extend(clean::resumers(&app));
            resumers.extend(cloud_media::resumers(&app));
            resumers.extend(reviews::resumers(&app));
            resumers.extend(feedback::resumers(&app));
            resumers.extend(drive_import::resumers(&app));
            resumers.extend(drive::resumers(&app));
            resumers.extend(archive::resumers(&app));
            resumers.extend(refetch::resumers(&app));
            resumers.extend(agent::resumers(&app));
            resumers.extend(ideas::resumers(&app));
            resumers.extend(thumbnails::resumers(&app));
            resumers.extend(script_import::resumers(&app));
            resumers.extend(script::imports::resumers(&app));
            resumers.extend(script::missing::resumers(&app));
            resumers.extend(script::finder::resumers(&app));
            resumers.extend(watch::resumers(&app));
            app.jobs.resume(resumers).await
        }
    });
    clean::follow(&app);
    cloud_projects::start(&app);
    research_cloud::start(&app);
    // Subscribe before a resumed script can finish.
    if follows_real_work(std::env::var("EDIT_TRIALS").ok().as_deref()) {
        bots::attach(&app);
    }
    script::start(&app);
    script_auto_edit::start(&app);
    effect_cloud::start(&app);
    ideas::start(&app);
    thumbnails::start(&app);
    // Dec 18: trial servers began following reviews and retrying real work.
    if follows_real_work(std::env::var("EDIT_TRIALS").ok().as_deref()) {
        reviews::start(&app);
        retry_after_update::start(&app);
        archive::start(&app);
        old_copies::start(&app);
    }
    slowed::warm(app.store.home().to_path_buf());
    // Slice 5b: the team's live feed, this computer's tunnel, the log and report kept in the cloud, and the
    // update-when-idle watch (each skips what a trial server or a test's home shouldn't do).
    team_feed::start(&app);
    // Lessons a restart left waiting in the teaching queue (teaching_queue.ts `start`).
    teaching::start_queue(&app);
    agent::attach(&app);
    tunnel::start(&app);
    remote_actions::keep_latest(&app);
    update::start(&app);
    remote_actions::watch_idle(&app);
    update_paused::start(&app);
    launcher::start(app.store.home());
    platform::Platform::start(&app);
    effects::start(&app);
}

/// How long paid requests in flight get to be answered before Edit starts again.
const PAID_MOST: Duration = Duration::from_secs(120);
/// The longest a stop takes, `PAID_MOST` included.
const STOP_MOST: Duration = Duration::from_secs(3 * 60);

/// `edit-server serve`: its own runtime, until Ctrl-C or SIGTERM.
pub fn run(config: Config) -> std::io::Result<()> {
    let _held = config::hold_lock(&{
        std::fs::create_dir_all(&config.home)?;
        config.home.clone()
    })
    .ok_or_else(|| {
        std::io::Error::other(format!(
            "another Edit server is running on {}",
            config.home.display()
        ))
    })?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let ran = runtime.block_on(async move {
        let server = serve(config).await?;
        let app = Arc::clone(&server.app);
        tokio::select! {
            () = quit_signal() => {}
            () = app.platform.stop_asked() => {}
        }
        diag::info!("edit", "stopping: {}", app.platform.stops_for());
        // A renderer that hangs never lets go of the card, and a restart is what gets Edit out of that (#220).
        if tokio::time::timeout(STOP_MOST, server.stop())
            .await
            .is_err()
        {
            diag::warn("edit", "still stopping after 3 minutes: going anyway");
        }
        Ok(())
    });
    // State has been flushed. A stalled blocking codec must not hold the process lock indefinitely.
    runtime.shutdown_timeout(STOP_WAIT);
    drop(_held);
    // An update swapped in (update.rs): this process becomes the new build, with the same arguments.
    update::exec_if_asked();
    ran
}

async fn quit_signal() {
    #[cfg(unix)]
    {
        let mut term =
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                Ok(term) => term,
                Err(_) => {
                    let _ = tokio::signal::ctrl_c().await;
                    return;
                }
            };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
