//! Folders the system may ask the person about before Edit reads them, looked
//! at first on a thread of their own (folder_access.ts; kenobi, Nov 17: Edit's
//! cache on a removable drive, macOS asked, and the server answered nothing
//! until it was quit). macOS's privacy prompts hold the calling thread inside
//! the system call until the person answers; a hung network volume holds it
//! the same way.
//!
//! So each place that may ask (`root_of`) is looked at once, on the blocking
//! pool, and its answer remembered: granted, refused (macOS doesn't ask again)
//! or gone (not mounted: asked again after 30 s). Until a place has answered,
//! the routes that would touch it wait for it (`before_route`: the data
//! folder's places, a project's footage folders for its routes, the export
//! folder for an export's), every other request keeps being answered, and a
//! route that has waited 20 s answers 503 "Waiting for macOS: allow Edit to
//! use “Drive”." with `Retry-After: 2`. `GET /api/access` says the places
//! asked about for a second or more.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{MatchedPath, Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::json;
use tokio::sync::watch;

use crate::files::now_ms;
use crate::App;

/// How long a route waits for an answer before it says what it's waiting for.
pub const ROUTE_WAIT: Duration = Duration::from_secs(20);
/// A place that wasn't there is looked at again after this.
const GONE: Duration = Duration::from_secs(30);
/// A question open this long is said to the page.
const SHOWN_AFTER_MS: u64 = 1_000;

/// Home folders macOS keeps from an app until the person allows it.
const PROTECTED_HOME: [&str; 4] = [
    "Desktop",
    "Documents",
    "Downloads",
    "Library/Mobile Documents",
];

/// Routes that never read the data folder's cache or media, answered while a place is asked about.
const OPEN: [&str; 7] = [
    "/api/ws",
    "/api/health",
    "/api/window/next",
    "/fonts/{file}",
    "/api/diagnostics/client",
    "/api/presence",
    "/api/access",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Granted,
    Refused,
    Gone,
}

/// A place being asked about, for the page and the log.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Waiting {
    pub root: String,
    pub name: String,
    pub since: u64,
}

type Probe = Arc<dyn Fn(&Path) -> std::io::Result<()> + Send + Sync>;

/// The places asked about and how they answered.
pub struct FolderAccess {
    /// "macos", "linux" or another (asks nothing).
    platform: String,
    home: String,
    probe: Probe,
    answers: Mutex<HashMap<String, (Answer, Instant)>>,
    asking: Mutex<HashMap<String, (u64, watch::Receiver<bool>)>>,
    data_roots: Mutex<Vec<String>>,
    route_wait: Mutex<Duration>,
}

impl Default for FolderAccess {
    fn default() -> Self {
        Self::new(
            std::env::consts::OS,
            &crate::files::user_home().to_string_lossy(),
            Arc::new(|root: &Path| std::fs::read_dir(root).map(|_| ())),
        )
    }
}

/// `path` with `.` and `..` worked out, as `path.posix.normalize` does.
fn normalize(path: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            Component::ParentDir => {
                parts.pop();
            }
            _ => {}
        }
    }
    parts
}

fn basename(root: &str) -> String {
    root.rsplit('/').next().unwrap_or(root).to_owned()
}

impl FolderAccess {
    /// For `platform` ("macos", "linux") with the user's `home`; `probe` lists a place (what makes macOS ask).
    pub fn new(platform: &str, home: &str, probe: Probe) -> Self {
        Self {
            platform: platform.to_owned(),
            home: home.trim_end_matches('/').to_owned(),
            probe,
            answers: Mutex::new(HashMap::new()),
            asking: Mutex::new(HashMap::new()),
            data_roots: Mutex::new(Vec::new()),
            route_wait: Mutex::new(ROUTE_WAIT),
        }
    }

    /// How long a route waits (tests make it short).
    pub fn set_route_wait(&self, wait: Duration) {
        *self.route_wait.lock() = wait;
    }

    /// The place that may ask before `path` is read, from the path alone; `None`: nothing to ask.
    pub fn root_of(&self, path: &str) -> Option<String> {
        if !path.starts_with('/') {
            return None;
        }
        let parts = normalize(path);
        let top = |count: usize| {
            (parts.len() >= count)
                .then(|| format!("/{}", parts.get(..count).unwrap_or(&[]).join("/")))
        };
        let first = parts.first().map(String::as_str);
        if self.platform == "macos" {
            if matches!(first, Some("Volumes" | "Network" | "net")) {
                return top(2);
            }
            let home = self.home.as_str();
            if home.is_empty() || home == "/" {
                return None;
            }
            let inside = path.strip_prefix(&format!("{home}/"))?;
            let inside = normalize(inside).join("/");
            if inside.is_empty() {
                return None;
            }
            for folder in PROTECTED_HOME {
                if inside == folder || inside.starts_with(&format!("{folder}/")) {
                    return Some(format!("{home}/{folder}"));
                }
            }
            let provider = inside
                .strip_prefix("Library/CloudStorage/")?
                .split('/')
                .next()?;
            return (!provider.is_empty())
                .then(|| format!("{home}/Library/CloudStorage/{provider}"));
        }
        if self.platform == "linux" {
            if first == Some("media") {
                return top(3).or_else(|| top(2));
            }
            if first == Some("run") && parts.get(1).map(String::as_str) == Some("media") {
                return top(4).or_else(|| top(3));
            }
            if first == Some("mnt") {
                return top(2);
            }
        }
        None
    }

    /// Where `path` really is, its links followed without touching a place that may ask (blocking).
    pub fn place_of(&self, path: &str) -> String {
        if !path.starts_with('/') {
            return path.to_owned();
        }
        let mut rest = normalize(path);
        let mut at = PathBuf::from("/");
        let mut hops = 0;
        while !rest.is_empty() && hops < 40 {
            let next = at.join(rest.remove(0));
            let next_text = next.to_string_lossy().into_owned();
            if self.root_of(&next_text).is_some() {
                return join_all(&next, &rest);
            }
            let link = match std::fs::symlink_metadata(&next) {
                Ok(meta) if meta.file_type().is_symlink() => std::fs::read_link(&next).ok(),
                Ok(_) => None,
                Err(_) => return join_all(&next, &rest),
            };
            match link {
                None => at = next,
                Some(target) => {
                    hops += 1;
                    let target = if target.is_absolute() {
                        target
                    } else {
                        at.join(target)
                    };
                    let mut parts = normalize(&target.to_string_lossy());
                    parts.append(&mut rest);
                    rest = parts;
                    at = PathBuf::from("/");
                }
            }
        }
        join_all(&at, &rest)
    }

    fn answered(&self, root: &str) -> bool {
        match self.answers.lock().get(root) {
            None => false,
            Some((Answer::Gone, at)) => at.elapsed() <= GONE,
            Some(_) => true,
        }
    }

    /// Whether a sync call on `path` can't wait on the system's question.
    pub fn ready(&self, path: &str) -> bool {
        self.root_of(path).is_none_or(|root| self.answered(&root))
    }

    /// How a place answered, or `None` while it hasn't (or nothing asks for it).
    pub fn state_of(&self, path: &str) -> Option<Answer> {
        let root = self.root_of(path)?;
        if !self.answered(&root) {
            return None;
        }
        self.answers.lock().get(&root).map(|(answer, _)| *answer)
    }

    /// The places asked about for a second or more.
    pub fn waiting(&self) -> Vec<Waiting> {
        let now = now_ms();
        let mut out: Vec<Waiting> = self
            .asking
            .lock()
            .iter()
            .filter(|(_, (since, _))| now.saturating_sub(*since) >= SHOWN_AFTER_MS)
            .map(|(root, (since, _))| Waiting {
                root: root.clone(),
                name: basename(root),
                since: *since,
            })
            .collect();
        out.sort_by(|a, b| a.since.cmp(&b.since).then_with(|| a.root.cmp(&b.root)));
        out
    }

    /// Asks `root` once (on the blocking pool), however many wait for it: a receiver that turns true once it answered.
    fn ask(self: &Arc<Self>, root: &str) -> watch::Receiver<bool> {
        let mut asking = self.asking.lock();
        if let Some((_, done)) = asking.get(root) {
            return done.clone();
        }
        let (sender, receiver) = watch::channel(false);
        let since = now_ms();
        asking.insert(root.to_owned(), (since, receiver.clone()));
        drop(asking);
        let access = Arc::clone(self);
        let root = root.to_owned();
        tokio::task::spawn_blocking(move || {
            let started = Instant::now();
            let answer = match (access.probe)(Path::new(&root)) {
                Ok(()) => Answer::Granted,
                Err(error) => match error.kind() {
                    std::io::ErrorKind::PermissionDenied => Answer::Refused,
                    std::io::ErrorKind::NotFound => Answer::Gone,
                    _ => Answer::Granted,
                },
            };
            access
                .answers
                .lock()
                .insert(root.clone(), (answer, Instant::now()));
            access.asking.lock().remove(&root);
            let took = started.elapsed();
            if took >= Duration::from_millis(SHOWN_AFTER_MS) || answer != Answer::Granted {
                let said = match answer {
                    Answer::Granted => "may be used",
                    Answer::Refused => {
                        "refused (System Settings › Privacy & Security › Files & Folders)"
                    }
                    Answer::Gone => "not there",
                };
                let after = if took >= Duration::from_millis(SHOWN_AFTER_MS) {
                    format!(" after {:.1} s", took.as_secs_f64())
                } else {
                    String::new()
                };
                crate::diag::info("access", &format!("{root}: {said}{after}"));
            }
            let _ = sender.send(true);
        });
        receiver
    }

    /// Resolves once every place in `roots` has answered (asking each that hasn't, once).
    pub async fn reach_roots(self: &Arc<Self>, roots: &[String]) {
        let open: Vec<watch::Receiver<bool>> = roots
            .iter()
            .filter(|root| !self.answered(root))
            .map(|root| self.ask(root))
            .collect();
        for mut done in open {
            let _ = done.wait_for(|done| *done).await;
        }
    }

    /// The places `paths` are in (their links followed) that haven't answered (blocking: links are read).
    pub fn unanswered(&self, paths: &[String]) -> Vec<String> {
        let mut roots: Vec<String> = Vec::new();
        for path in paths {
            let root = self
                .root_of(path)
                .or_else(|| self.root_of(&self.place_of(path)));
            if let Some(root) = root {
                if !self.answered(&root) && !roots.contains(&root) {
                    roots.push(root);
                }
            }
        }
        roots
    }

    /// "Waiting for macOS: allow Edit to use “Drive”." for the places in `roots`.
    pub fn waiting_line(&self, roots: &[String]) -> String {
        let mut names: Vec<String> = Vec::new();
        for root in roots {
            let name = format!("“{}”", basename(root));
            if !names.contains(&name) {
                names.push(name);
            }
        }
        let what = match names.as_slice() {
            [] => "a folder".to_owned(),
            [one] => one.clone(),
            [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
        };
        if self.platform == "macos" {
            format!("Waiting for macOS: allow Edit to use {what}.")
        } else {
            format!("Waiting for {what} to answer.")
        }
    }

    /// The data folder's places that may ask (its cache or media a link to another drive); blocking.
    pub fn use_data_folder(&self, home: &Path) -> Vec<String> {
        let home = home.to_string_lossy().into_owned();
        let roots = self.unanswered(&[
            home.clone(),
            format!("{home}/cache"),
            format!("{home}/media"),
        ]);
        roots.clone_into(&mut self.data_roots.lock());
        roots
    }

    fn roots_of_paths<'a>(&self, paths: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        let mut roots: Vec<String> = Vec::new();
        for path in paths {
            if let Some(root) = self.root_of(path) {
                if !roots.contains(&root) {
                    roots.push(root);
                }
            }
        }
        roots
    }

    /// Waits at most the route wait for `roots`; the 503 after.
    pub async fn capped(self: &Arc<Self>, roots: Vec<String>) -> Result<(), Box<Response>> {
        let wait = *self.route_wait.lock();
        if tokio::time::timeout(wait, self.reach_roots(&roots))
            .await
            .is_ok()
        {
            return Ok(());
        }
        let open: Vec<String> = roots
            .into_iter()
            .filter(|root| !self.answered(root))
            .collect();
        Err(Box::new(still_waiting(&self.waiting_line(&open))))
    }
}

fn join_all(at: &Path, rest: &[String]) -> String {
    let mut path = at.to_path_buf();
    for part in rest {
        path.push(part);
    }
    path.to_string_lossy().into_owned()
}

/// A route's wait that ran out: a 503 that says to ask again soon.
pub fn still_waiting(message: &str) -> Response {
    let mut response = (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({ "error": message, "waiting": true })),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, header::HeaderValue::from_static("2"));
    response
}

/// The export folder as saved (`export-folder.json`), read without looking at the folder itself.
fn saved_export_folder(home: &Path) -> Option<String> {
    let text = std::fs::read_to_string(home.join("export-folder.json")).ok()?;
    let saved: serde_json::Value = serde_json::from_str(&text).ok()?;
    saved.get("path")?.as_str().map(str::to_owned)
}

/// Before a route runs: waits (at most 20 s) for the places it would read.
pub async fn before_route(
    State(app): State<Arc<App>>,
    matched: Option<MatchedPath>,
    request: Request,
    next: Next,
) -> Response {
    let pattern = matched.as_ref().map_or("", MatchedPath::as_str).to_owned();
    if OPEN.contains(&pattern.as_str()) {
        return next.run(request).await;
    }
    let access = Arc::clone(&app.platform.access);
    let mut roots: Vec<String> = access
        .data_roots
        .lock()
        .iter()
        .filter(|root| !access.answered(root))
        .cloned()
        .collect();
    if pattern.starts_with("/api/projects/{id}") {
        let id = request
            .uri()
            .path()
            .strip_prefix("/api/projects/")
            .and_then(|rest| rest.split('/').next())
            .unwrap_or("")
            .to_owned();
        let live = match app.store.cached(&id) {
            Some(live) => Some(live),
            None => {
                let store_app = Arc::clone(&app);
                tokio::task::spawn_blocking(move || store_app.store.get(&id))
                    .await
                    .ok()
                    .flatten()
            }
        };
        if let Some(live) = live {
            let found =
                access.roots_of_paths(live.project.media.iter().map(|media| media.path.as_str()));
            for root in found {
                if !access.answered(&root) && !roots.contains(&root) {
                    roots.push(root);
                }
            }
        }
    }
    if pattern.contains("export") || pattern.contains("share") {
        let home = app.store.home().to_path_buf();
        let folder = tokio::task::spawn_blocking(move || saved_export_folder(&home))
            .await
            .ok()
            .flatten();
        if let Some(root) = folder.and_then(|folder| access.root_of(&folder)) {
            if !access.answered(&root) && !roots.contains(&root) {
                roots.push(root);
            }
        }
    }
    if roots.is_empty() {
        return next.run(request).await;
    }
    match access.capped(roots).await {
        Ok(()) => next.run(request).await,
        Err(response) => *response,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mac() -> FolderAccess {
        FolderAccess::new("macos", "/Users/jj", Arc::new(|_: &Path| Ok(())))
    }

    #[test]
    fn places_that_may_ask_are_read_from_the_path() {
        let access = mac();
        assert_eq!(
            access.root_of("/Volumes/Drive/edit-cache/x").as_deref(),
            Some("/Volumes/Drive")
        );
        assert_eq!(
            access.root_of("/Users/jj/Desktop/a.mov").as_deref(),
            Some("/Users/jj/Desktop")
        );
        assert_eq!(
            access
                .root_of("/Users/jj/Library/CloudStorage/GoogleDrive-x/My Drive/a")
                .as_deref(),
            Some("/Users/jj/Library/CloudStorage/GoogleDrive-x")
        );
        assert_eq!(access.root_of("/Users/jj/.edit/cache"), None);
        assert_eq!(access.root_of("relative/path"), None);
        let linux = FolderAccess::new("linux", "/home/s", Arc::new(|_: &Path| Ok(())));
        assert_eq!(
            linux.root_of("/media/s/Drive/x").as_deref(),
            Some("/media/s/Drive")
        );
        assert_eq!(
            linux.root_of("/run/media/s/Drive/x").as_deref(),
            Some("/run/media/s/Drive")
        );
        assert_eq!(linux.root_of("/mnt/nas/x").as_deref(), Some("/mnt/nas"));
        assert_eq!(linux.root_of("/home/s/x"), None);
        assert_eq!(
            access.waiting_line(&[
                "/Volumes/A".into(),
                "/Volumes/B".into(),
                "/Volumes/C".into()
            ]),
            "Waiting for macOS: allow Edit to use “A”, “B” and “C”."
        );
        assert_eq!(linux.waiting_line(&[]), "Waiting for a folder to answer.");
    }

    #[test]
    fn links_are_followed_to_the_place() {
        let dir = tempfile::tempdir().unwrap();
        let access = FolderAccess::new("linux", "/home/x", Arc::new(|_: &Path| Ok(())));
        let link = dir.path().join("cache");
        std::os::unix::fs::symlink("/mnt/drive/edit-cache", &link).unwrap();
        let place = access.place_of(&format!("{}/a/b", link.display()));
        assert_eq!(place, "/mnt/drive/edit-cache/a/b");
        assert_eq!(
            access.unanswered(&[format!("{}/a", link.display())]),
            vec!["/mnt/drive".to_owned()]
        );
    }

    #[tokio::test]
    async fn a_place_that_doesnt_answer_is_a_503_with_retry_after() {
        let gate = Arc::new(std::sync::Barrier::new(2));
        let held = Arc::clone(&gate);
        let access = Arc::new(FolderAccess::new(
            "linux",
            "/home/x",
            Arc::new(move |_: &Path| {
                held.wait();
                Ok(())
            }),
        ));
        access.set_route_wait(Duration::from_millis(50));
        let refused = access.capped(vec!["/mnt/slow".into()]).await.unwrap_err();
        assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(refused.headers().get(header::RETRY_AFTER).unwrap(), "2");
        assert!(!access.ready("/mnt/slow/x"));
        gate.wait();
        access.reach_roots(&["/mnt/slow".into()]).await;
        assert!(access.ready("/mnt/slow/x"));
        assert_eq!(access.state_of("/mnt/slow/y"), Some(Answer::Granted));
    }
}
