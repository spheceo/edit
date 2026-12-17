//! Ideas (apps/server/src/ideas): a case (a YouTube video or an article) repackaged into titles, a thumbnail guide
//! and a summary by Claude Code on this Mac, talked over in a chat, then sent to the team's Trello board as a card
//! and changed as its reviewers ask there. Ideas are the team's: kept in mamagi through the relay, a copy here pushed
//! behind (cloud.rs, team_docs.rs). Claude's run is in run.rs, the routes in routes/ideas.rs.
//!
//! Started with the server: what a restart left unsent goes up, and a run this Mac had going when Edit stopped is
//! carried on (the `idea` resumer) when Edit is back soon. Before Edit stops, its runs stop without an ending, to be
//! carried on after it.

pub mod board;
pub mod cloud;
pub mod frames;
pub mod policy;
pub mod run;
pub mod sources;
pub mod types;
pub mod youtube;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use futures_util::future::BoxFuture;
use parking_lot::Mutex;

use crate::jobs::{Job, Resume, Resumer, Resumers};
use crate::team_docs::TeamDocs;
use crate::transcribe::Transcript;
use crate::{kinds, App};

/// A test's stand-in for what reaches out to YouTube or the web.
pub type Hook<T> = Option<Arc<dyn Fn(String) -> BoxFuture<'static, T> + Send + Sync>>;

/// An article read: `(title, outlet, text)`.
pub type Article = (String, String, String);

/// What tests put in place of YouTube and the web (none in a real run).
#[derive(Default)]
pub struct Hooks {
    /// A video's words, by its id.
    pub words: Hook<Result<Transcript, youtube::NoWords>>,
    /// yt-dlp's details of a video (its storyboard and streams), by its id.
    pub info: Hook<Result<frames::Info, String>>,
    /// An article's `(title, outlet, text)`, by its link (None: nothing readable there).
    pub article: Hook<Result<Option<Article>, String>>,
    /// A picture's bytes, by its link.
    pub picture: Hook<Result<Vec<u8>, String>>,
}

pub struct Ideas {
    pub docs: Arc<TeamDocs<cloud::IdeasSpec>>,
    pub board: board::Kept,
    /// The runs on this Mac, by idea.
    pub runs: Mutex<HashMap<String, Arc<run::Running>>>,
    /// Runs at once on this Mac.
    pub slots: Arc<tokio::sync::Semaphore>,
    /// Grabs' videos, read by FFmpeg through Edit's port (frames.rs), by token.
    pub forwarding: Mutex<HashMap<String, frames::Forwarding>>,
    /// Ideas whose footage is being named now.
    pub naming: Mutex<HashSet<String>>,
    pub hooks: Mutex<Hooks>,
    /// Set once Edit is about to stop or restart: runs stop without an ending, to be carried on after it.
    pub restarting: AtomicBool,
    /// The waits before an idea asks YouTube again for its case's words, once YouTube turned Edit away.
    pub youtube_waits: Mutex<Vec<u64>>,
    pub(crate) downloads: youtube::Downloads,
}

impl Default for Ideas {
    fn default() -> Self {
        Self {
            docs: Arc::new(TeamDocs::new(cloud::IdeasSpec)),
            board: board::Kept::default(),
            runs: Mutex::new(HashMap::new()),
            slots: Arc::new(tokio::sync::Semaphore::new(run::AT_ONCE)),
            forwarding: Mutex::new(HashMap::new()),
            naming: Mutex::new(HashSet::new()),
            hooks: Mutex::new(Hooks::default()),
            restarting: AtomicBool::new(false),
            downloads: Default::default(),
            youtube_waits: Mutex::new(vec![2 * 60_000, 5 * 60_000, 10 * 60_000]),
        }
    }
}

/// Each idea kept here as well as in the cloud: what a restart left unsent goes up now.
pub fn start(app: &Arc<App>) {
    app.ideas.docs.use_home(Some(app.store.home()), app);
}

/// Before Edit stops: each run is stopped without an ending, its job left as it was, so the next start carries it on.
pub fn stop(app: &App) {
    app.ideas.restarting.store(true, Ordering::Release);
    for one in app.ideas.runs.lock().values() {
        if !one.ending.load(Ordering::Acquire) {
            one.stop.stop();
        }
    }
}

/// A run a restart cut short: carried on, its ending saved, or marked stopped.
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
    out.insert("idea".to_owned(), resumer);
    out
}

/// Whether the signed-in person works on ideas: an `ideas.*` capability, or a channel given to them (an admin, or
/// nobody signed in, has everything).
pub fn may_ideas(given: Option<&HashSet<String>>) -> bool {
    given.is_none_or(|given| given.iter().any(|perm| perm.starts_with("ideas.")))
        || kinds::any_channel(given)
}

/// Whether they work on one workspace's ideas (`ideas.<workspace>`).
pub fn may_workspace(workspace: &str, given: Option<&HashSet<String>>) -> bool {
    given.is_none_or(|given| given.contains(&format!("ideas.{workspace}")))
}

/// Whether they may work on this idea (or thumbnail): a channel's by the channel alone, any other by its workspace.
pub fn may_idea(workspace: &str, channel: Option<&str>, given: Option<&HashSet<String>>) -> bool {
    if kinds::on_channel(channel) {
        kinds::may_channel(channel, given)
    } else {
        may_workspace(workspace, given)
    }
}

/// The workspaces they work on.
pub fn workspaces_of(given: Option<&HashSet<String>>) -> Vec<String> {
    types::WORKSPACES
        .iter()
        .filter(|one| may_workspace(one, given))
        .map(|one| (*one).to_owned())
        .collect()
}

/// Who's asking, as an idea names them.
pub fn by(app: &App) -> String {
    app.accounts
        .creator()
        .map(|creator| creator.name)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Edit".to_owned())
}
