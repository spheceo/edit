//! Self-update from the repo's GitHub Releases (update.ts): releases (`v0.0.1`) and nightlies (`nightly-12`). The
//! channel (`<home>/update.json`, Settings → Computers) picks which: Nightly offers whichever of the two came out last,
//! Stable releases only. Stable can be picked once a release is out (`stable`); a nightly newer than it stays until the
//! next one, as an older Edit may not read what a newer one saved. A computer whose channel nobody set follows the build
//! first installed on it: a nightly's says so as it starts (`keep_channel`), so an update to a release never moves it.
//!
//!   GET  /api/update          whether a newer build is out: {current, latest, channel, stable, phase, progress, error, enabled}
//!   POST /api/update          downloads it, checks its SHA-256, swaps it in (the one it replaces kept as `<exe>.prev`)
//!                             and starts again in place once the server has stopped cleanly (an exec: same pid,
//!                             flags and ports)
//!   PUT  /api/update/channel  `{channel: "nightly" | "stable"}`
//!
//! Release builds check on startup and once a minute. They use the releases' Atom feed to decide when to ask the
//! API again (tags changed, 30 min elapsed, or 3 min while a tag is still building). If the API fails, the nightly
//! channel can use a published asset's checksum from GitHub's downloads. A failed check keeps the last offer.
//! Only release builds (`EDIT_BUILD` set) update themselves; a source build would otherwise swap out cargo's.
//!
//! What's installed depends on where this program runs (MIGRATION.md S10):
//!
//! - In an Edit.app (`Contents/MacOS/edit-window`, the window with the server inside it, or the same binary serving
//!   headless): `Edit-<target>.zip`, the whole bundle replaced, its signature checked first and, when this one is
//!   signed by Edit's team, that the new one is too (update.ts `installApp`; a signed app can't have files swapped
//!   inside it). The window opens the new app again; a headless server starts again as its new binary.
//! - Anywhere else (a release's folder: `edit`, `edit-server` or `edit-window`, and the tools): `edit-<target>.tar.gz`,
//!   every program in it swapped in beside this one, the one running kept as `<name>.prev`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::config::current_build;
use crate::files::now_ms;
use crate::{diag, App};

const REPO: &str = "spheceo/edit";
/// How often a running release build looks for updates and refreshes its status.
const CHECK_EVERY: Duration = Duration::from_secs(60);
/// A tag still building is waited on sooner for this long after it appeared.
const BUILDING_MOST_MS: u64 = 90 * 60_000;
/// The API is asked again after this long even with the feed unchanged...
const ASK_ANYWAY_MS: u64 = 30 * 60_000;
/// ...or this soon while the feed has a tag the API's answer lacks (its build is still uploading).
const ASK_WHILE_BUILDING_MS: u64 = 3 * 60_000;

/// The one release from before Stable was a channel (Oct 21): not one to move to.
const BEFORE_STABLE: &str = "v0.0.0";

/// The newest release with a build for this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone)]
struct Answered {
    tags: String,
    release: Option<Release>,
    stable: Option<String>,
    stable_at: u64,
    at: u64,
    since: u64,
}

struct State {
    latest: Option<Release>,
    /// The newest release's tag, whichever channel this is on: Stable is there to pick.
    stable: Option<String>,
    checked: Option<Instant>,
    check_error: Option<String>,
    phase: &'static str,
    progress: f64,
    error: Option<String>,
    channel: Option<String>,
}

/// Where it asks (tests point these at their own server) and what it installs over.
#[derive(Clone, Debug)]
pub struct Sources {
    pub api: String,
    pub feed: Option<String>,
    /// Whether this build updates itself (`None`: release builds only).
    pub enabled: Option<bool>,
    /// The binary an install replaces (`None`: the running one).
    pub exe: Option<PathBuf>,
}

impl Default for Sources {
    fn default() -> Self {
        Self {
            api: format!("https://api.github.com/repos/{REPO}/releases"),
            feed: Some(format!("https://github.com/{REPO}/releases.atom")),
            enabled: None,
            exe: None,
        }
    }
}

pub struct Updater {
    // Drop releases the guard even if a request disappears mid-check.
    checking: tokio::sync::Mutex<()>,
    pub(crate) watching_idle: AtomicBool,
    /// Agents are held paused for an update (update_paused.rs).
    pub(crate) pausing: AtomicBool,
    state: Mutex<State>,
    sources: RwLock<Sources>,
    answered: Mutex<HashMap<String, Answered>>,
}

impl Default for Updater {
    fn default() -> Self {
        Self {
            checking: tokio::sync::Mutex::new(()),
            watching_idle: AtomicBool::new(false),
            pausing: AtomicBool::new(false),
            state: Mutex::new(State {
                latest: None,
                stable: None,
                checked: None,
                check_error: None,
                phase: "idle",
                progress: 0.0,
                error: None,
                channel: None,
            }),
            sources: RwLock::new(Sources::default()),
            answered: Mutex::default(),
        }
    }
}

impl Updater {
    /// Tests: where it asks, and what it installs over.
    pub fn use_sources(&self, change: impl FnOnce(&mut Sources)) {
        change(&mut self.sources.write());
        self.answered.lock().clear();
        let mut state = self.state.lock();
        state.latest = None;
        state.checked = None;
        state.check_error = None;
    }

    fn enabled(&self) -> bool {
        self.sources.read().enabled.unwrap_or_else(release_build)
    }
}

/// Whether this build installs updates itself: a release build, not on Windows.
pub fn release_build() -> bool {
    !cfg!(windows) && option_env!("EDIT_BUILD").is_some()
}

/// This build's version ("0.2.0"), and its nightly number when it's one.
fn version() -> &'static str {
    current_build()
        .strip_prefix('v')
        .unwrap_or(env!("CARGO_PKG_VERSION"))
}

fn nightly() -> Option<u64> {
    current_build().strip_prefix("nightly-")?.parse().ok()
}

/// The release archive for this machine, as the release workflow names it.
pub fn asset_target() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", _) => "x86_64-apple-darwin",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        _ => "x86_64-unknown-linux-gnu",
    }
}

/// What this install updates from: Edit.app's zip when it runs inside one, else the release archive.
fn asset_name() -> String {
    if running_bundle().is_some() {
        format!("Edit-{}.zip", asset_target())
    } else {
        format!("edit-{}.tar.gz", asset_target())
    }
}

/// The Edit.app `exe` is part of (`…/Edit.app/Contents/MacOS/edit-window`, `…/Contents/Resources/edit`), if it is.
pub fn app_bundle(exe: &Path) -> Option<PathBuf> {
    let folder = exe.parent()?;
    let contents = folder.parent()?;
    let bundle = contents.parent()?;
    let inside = matches!(folder.file_name()?.to_str()?, "MacOS" | "Resources");
    (inside
        && contents.file_name()? == "Contents"
        && bundle.extension().is_some_and(|ext| ext == "app"))
    .then(|| bundle.to_path_buf())
}

/// The Edit.app this program runs from, if it does (macOS only: elsewhere a folder named so is just a folder).
pub fn running_bundle() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    app_bundle(&std::fs::canonicalize(&exe).unwrap_or(exe))
}

/// The channel set in `<home>/update.json`; until one is, the one this build came from.
pub fn read_channel(home: &Path) -> String {
    channel_for(home, current_build())
}

fn channel_for(home: &Path, build: &str) -> String {
    let set = std::fs::read(home.join("update.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| Some(value.get("channel")?.as_str()? == "stable"));
    let stable = set.unwrap_or_else(|| newer(build, BEFORE_STABLE));
    if stable { "stable" } else { "nightly" }.to_owned()
}

/// Writes down a nightly's channel where nobody set one, so it stays on Nightly when a release is the next build out.
fn keep_channel(home: &Path) {
    if nightly().is_some() && !home.join("update.json").exists() {
        if let Err(error) = write_channel(home, "nightly") {
            diag::warn("update", &format!("keeping the channel: {error}"));
        }
    }
}

pub fn write_channel(home: &Path, channel: &str) -> Result<(), String> {
    let path = home.join("update.json");
    std::fs::create_dir_all(home)
        .and_then(|()| {
            crate::files::write_atomic(
                &path,
                format!("{}\n", json!({ "channel": channel })).as_bytes(),
            )
        })
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// Whether `version` ("0.2.0") is newer than `current`.
pub fn newer(version: &str, current: &str) -> bool {
    let parse = |text: &str| -> Option<Vec<u128>> {
        let parts: Vec<&str> = text.trim_start_matches('v').split('.').collect();
        if parts.len() != 3 {
            return None;
        }
        parts
            .iter()
            .map(|part| {
                let digits = part.strip_prefix('+').unwrap_or(part);
                (!digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()))
                    .then(|| digits.parse::<u128>().ok())
                    .flatten()
            })
            .collect()
    };
    match (parse(version), parse(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// Whether `tag` ("v0.0.1", "nightly-12") is ahead of this build: a nightly by its number, a release by its version.
pub fn ahead(tag: &str, version: &str, nightly: Option<u64>) -> bool {
    match tag
        .strip_prefix("nightly-")
        .and_then(|number| number.parse::<u64>().ok())
    {
        Some(number) => nightly.is_none_or(|mine| number > mine),
        None => newer(tag, version),
    }
}

/// Whether the feed's `tags` have a build for `channel` ahead of this one and of `answer` (the API's newest):
/// pushed, not yet published.
pub fn building(
    tags: &str,
    channel: &str,
    answer: Option<&str>,
    version: &str,
    nightly: Option<u64>,
) -> bool {
    let number = |tag: &str| {
        tag.strip_prefix("nightly-")
            .and_then(|n| n.parse::<u64>().ok())
    };
    tags.split(' ')
        .filter(|tag| {
            !tag.is_empty()
                && Some(*tag) != answer
                && (channel == "nightly" || tag.starts_with('v'))
        })
        .any(|tag| {
            if !ahead(tag, version, nightly) {
                return false;
            }
            let Some(answer) = answer else { return true };
            match (number(tag), number(answer)) {
                (Some(mine), Some(theirs)) => mine > theirs,
                (None, None) => newer(tag, answer),
                _ => false,
            }
        })
}

/// The release or nightly published last that has a build for this machine.
pub fn latest_build(releases: &[Value], name: &str) -> Option<Value> {
    let mut newest: Option<&Value> = None;
    for release in releases {
        if release.get("draft") == Some(&Value::Bool(true)) {
            continue;
        }
        let Some(published) = release.get("published_at").and_then(Value::as_str) else {
            continue;
        };
        let has = release
            .get("assets")
            .and_then(Value::as_array)
            .is_some_and(|assets| {
                assets
                    .iter()
                    .any(|asset| asset.get("name").and_then(Value::as_str) == Some(name))
            });
        if !has {
            continue;
        }
        let later = newest.is_none_or(|kept| {
            kept.get("published_at")
                .and_then(Value::as_str)
                .is_none_or(|kept| published > kept)
        });
        if later {
            newest = Some(release);
        }
    }
    newest.cloned()
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent("edit-updater")
            .connect_timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_default()
    })
}

/// GETs `url`: its status and body.
async fn fetch_text(url: &str) -> Result<(u16, String), String> {
    let answer = client()
        .get(url)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|error| format!("could not reach GitHub: {}", crate::service::words(&error)))?;
    let status = answer.status().as_u16();
    let body = answer
        .text()
        .await
        .map_err(|error| format!("could not reach GitHub: {}", crate::service::words(&error)))?;
    Ok((status, body))
}

/// The release feed's tags in entry order, newest first. The feed also includes unpublished tags.
async fn feed_tags(url: &str) -> Result<String, String> {
    let (code, body) = fetch_text(url).await?;
    if code != 200 {
        return Err(format!("the releases feed answered {code}"));
    }
    let tag = regex::Regex::new(r#"<link\s+[^<>]*href="[^"<>]*/releases/tag/([a-zA-Z0-9._-]+)""#)
        .map_err(|error| error.to_string())?;
    let tags: Vec<&str> = tag
        .captures_iter(&body)
        .filter_map(|found| found.get(1).map(|one| one.as_str()))
        .collect();
    Ok(tags.join(" "))
}

fn parse(body: &str) -> Result<Value, String> {
    serde_json::from_str(body).map_err(|error| format!("unexpected answer: {error}"))
}

/// `value` (a GitHub release) as an update, when it's ahead of this build.
async fn offered(value: &Value, only_ahead: bool) -> Result<Option<Release>, String> {
    let tag = value
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or("a release without a tag")?;
    if only_ahead && !ahead(tag, version(), nightly()) {
        return Ok(None);
    }
    let name = asset_name();
    let asset = value
        .get("assets")
        .and_then(Value::as_array)
        .and_then(|assets| {
            assets
                .iter()
                .find(|asset| asset.get("name").and_then(Value::as_str) == Some(name.as_str()))
        });
    let Some(asset) = asset else { return Ok(None) };
    let url = asset
        .get("browser_download_url")
        .and_then(Value::as_str)
        .ok_or("an asset without a download link")?;
    // GitHub hashes uploads itself; the .sha256 beside the archive is the fallback.
    let digest = asset
        .get("digest")
        .and_then(Value::as_str)
        .and_then(|digest| digest.strip_prefix("sha256:"));
    let sha256 = match digest {
        Some(digest) => digest.to_owned(),
        None => {
            let (code, body) = fetch_text(&format!("{url}.sha256")).await?;
            let first = body.split_whitespace().next().unwrap_or("");
            if code != 200 || first.is_empty() {
                return Err(format!("{tag} has no checksum for {name}"));
            }
            first.to_owned()
        }
    };
    Ok(Some(Release {
        tag: tag.to_owned(),
        url: url.to_owned(),
        size: asset.get("size").and_then(Value::as_u64).unwrap_or(0),
        sha256,
    }))
}

/// The newest build on `channel` with an archive for this machine, ahead of this one or not (`edit update --check`).
pub async fn newest(channel: &str) -> Result<Option<Release>, String> {
    ask_any(channel, &Sources::default().api, false).await
}

/// The build tagged `tag` (`edit update --to nightly-110`), older ones too.
pub async fn tagged(tag: &str) -> Result<Release, String> {
    let api = Sources::default().api;
    let encoded: String = tag
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(byte).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect();
    let (code, body) = fetch_text(&format!("{api}/tags/{encoded}")).await?;
    if code == 404 {
        return Err(format!("there's no release {tag}"));
    }
    if code != 200 {
        return Err(format!("GitHub answered {code}: {}", body.trim()));
    }
    let value = parse(&body)?;
    if !value.is_object() {
        return Err("unexpected answer: not a release".to_owned());
    }
    offered(&value, false)
        .await?
        .ok_or_else(|| format!("{tag} has no build for this machine ({})", asset_name()))
}

/// Whether `tag` is ahead of this build.
pub fn ahead_of_this(tag: &str) -> bool {
    ahead(tag, version(), nightly())
}

async fn ask(channel: &str, api: &str) -> Result<Option<Release>, String> {
    ask_any(channel, api, true).await
}

async fn ask_any(channel: &str, api: &str, only_ahead: bool) -> Result<Option<Release>, String> {
    if channel == "stable" {
        let (code, body) = fetch_text(&format!("{api}/latest")).await?;
        if code == 404 {
            return Ok(None);
        }
        if code != 200 {
            return Err(format!("GitHub answered {code}: {}", body.trim()));
        }
        let value = parse(&body)?;
        if !value.is_object() {
            return Err("unexpected answer: not a release".to_owned());
        }
        return offered(&value, only_ahead).await;
    }
    let (code, body) = fetch_text(&format!("{api}?per_page=30")).await?;
    if code != 200 {
        return Err(format!("GitHub answered {code}: {}", body.trim()));
    }
    let list = parse(&body)?;
    let list = list
        .as_array()
        .ok_or("unexpected answer: not a list of releases")?;
    match latest_build(list, &asset_name()) {
        Some(newest) => offered(&newest, only_ahead).await,
        None => Ok(None),
    }
}

/// Public downloads do not use the REST API. A tag in the Atom feed may still
/// be a draft, so require the checksum that is published beside its archive.
async fn published_asset(
    feed: &str,
    tags: &str,
    known: Option<&Release>,
) -> Result<Option<Release>, String> {
    let Some(downloads) = feed.strip_suffix(".atom") else {
        return Ok(None);
    };
    let name = asset_name();
    for tag in tags.split_whitespace() {
        if let Some(known) = known.filter(|known| known.tag == tag) {
            return Ok(Some(known.clone()));
        }
        if !(tag.starts_with("nightly-") || tag.starts_with('v')) || !ahead_of_this(tag) {
            continue;
        }
        let url = format!("{downloads}/download/{tag}/{name}");
        let (code, body) = fetch_text(&format!("{url}.sha256")).await?;
        if code == 404 {
            continue;
        }
        if code != 200 {
            return Err(format!("{tag} checksum answered HTTP {code}"));
        }
        let sha256 = body.split_whitespace().next().unwrap_or_default();
        if sha256.len() != 64 || !sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(format!("{tag} has an invalid checksum for {name}"));
        }
        return Ok(Some(Release {
            tag: tag.to_owned(),
            url,
            size: 0,
            sha256: sha256.to_owned(),
        }));
    }
    Ok(None)
}

/// The releases among the feed's `tags`.
fn releases_in(tags: &str) -> impl Iterator<Item = &str> {
    tags.split(' ').filter(|tag| tag.starts_with('v'))
}

/// The newest release's tag, once there's one to move to.
async fn newest_stable(api: &str) -> Result<Option<String>, String> {
    let (code, body) = fetch_text(&format!("{api}/latest")).await?;
    if code == 404 {
        return Ok(None);
    }
    if code != 200 {
        return Err(format!("GitHub answered {code}: {}", body.trim()));
    }
    Ok(parse(&body)?
        .get("tag_name")
        .and_then(Value::as_str)
        .filter(|tag| newer(tag, BEFORE_STABLE))
        .map(str::to_owned))
}

/// What a check found: the newest build on the channel ahead of this one (`None` when this one is current), and the
/// newest release.
type Found = (Option<Release>, Option<String>);

async fn check(updater: &Updater, channel: &str) -> Result<Found, String> {
    let (api, feed) = {
        let sources = updater.sources.read();
        (sources.api.clone(), sources.feed.clone())
    };
    let tags = match &feed {
        Some(feed) => feed_tags(feed).await.ok(),
        None => None,
    };
    let key = format!("{channel} {api}");
    let last = updater.answered.lock().get(&key).cloned();
    let now = now_ms();
    if let (Some(tags), Some(last)) = (&tags, &last) {
        let building = now.saturating_sub(last.since) < BUILDING_MOST_MS
            && building(
                &last.tags,
                channel,
                last.release.as_ref().map(|release| release.tag.as_str()),
                version(),
                nightly(),
            );
        let again = if building {
            ASK_WHILE_BUILDING_MS
        } else {
            ASK_ANYWAY_MS
        };
        if last.tags == *tags && now.saturating_sub(last.at) < again {
            return Ok((last.release.clone(), last.stable.clone()));
        }
    }
    let release = match ask(channel, &api).await {
        Ok(release) => release,
        Err(error) => match (&feed, &tags) {
            (Some(feed), Some(tags)) if channel == "nightly" => {
                let known = last.as_ref().and_then(|last| last.release.as_ref());
                match published_asset(feed, tags, known).await {
                    Ok(Some(release)) => Some(release),
                    Ok(None) => return Err(error),
                    Err(fallback) => return Err(format!("{error}; public downloads: {fallback}")),
                }
            }
            _ => return Err(error),
        },
    };
    // Asked half-hourly, or once the feed has another release: GitHub allows 60 asks an hour. Not reached: as last known,
    // never a failed check.
    let kept = last.as_ref().filter(|last| {
        now.saturating_sub(last.stable_at) < ASK_ANYWAY_MS
            && tags
                .as_deref()
                .is_some_and(|tags| releases_in(tags).eq(releases_in(&last.tags)))
    });
    let (stable, stable_at) = match kept {
        Some(last) => (last.stable.clone(), last.stable_at),
        None => match newest_stable(&api).await {
            Ok(stable) => (stable, now),
            Err(_) => (last.as_ref().and_then(|last| last.stable.clone()), 0),
        },
    };
    if let Some(tags) = tags {
        let since = match &last {
            Some(last) if last.tags == tags => last.since,
            _ => now,
        };
        updater.answered.lock().insert(
            key,
            Answered {
                tags,
                release: release.clone(),
                stable: stable.clone(),
                stable_at,
                at: now,
                since,
            },
        );
    }
    Ok((release, stable))
}

fn channel_of(app: &App) -> String {
    let mut state = app.updater.state.lock();
    state
        .channel
        .get_or_insert_with(|| read_channel(app.store.home()))
        .clone()
}

/// The current state, nothing asked for.
pub(crate) fn snapshot(app: &App) -> Value {
    let channel = channel_of(app);
    let state = app.updater.state.lock();
    json!({
        "current": current_build(),
        "latest": state.latest.as_ref().map(|release| release.tag.clone()),
        "channel": channel,
        "stable": state.stable,
        "phase": state.phase,
        "progress": state.progress,
        "error": state.error,
        "enabled": app.updater.enabled(),
    })
}

/// Read through the cache. An idle update intent needs to distinguish "already
/// current" from "cannot reach the release server right now".
pub(crate) async fn refreshed(app: &App) -> Result<Value, String> {
    let updater = &app.updater;
    let _check = updater.checking.lock().await;
    let due = updater.enabled() && {
        let state = updater.state.lock();
        let again = if state.check_error.is_some() {
            Duration::from_millis(ASK_WHILE_BUILDING_MS)
        } else {
            CHECK_EVERY
        };
        state.phase == "idle" && state.checked.is_none_or(|at| at.elapsed() >= again)
    };
    if due {
        let channel = channel_of(app);
        let found = check(updater, &channel).await;
        let mut state = updater.state.lock();
        // Settings may have changed while the network request was in flight.
        // Never install an answer from another channel.
        if state.channel.as_deref() != Some(channel.as_str()) {
            return Err("the update channel changed during the check".to_owned());
        }
        // The window may have started installing its previous offer while this check ran.
        if state.phase != "idle" {
            drop(state);
            return Ok(snapshot(app));
        }
        state.checked = Some(Instant::now());
        match found {
            Ok((found, stable)) => {
                state.latest = found;
                state.stable = stable;
                state.check_error = None;
            }
            Err(error) => {
                if state.check_error.is_none() {
                    let reason = error.split_whitespace().collect::<Vec<_>>().join(" ");
                    diag::warn("update", &format!("{channel} check failed: {reason}"));
                }
                state.check_error = Some(error);
            }
        }
    }
    if let Some(error) = updater.state.lock().check_error.clone() {
        return Err(error);
    }
    Ok(snapshot(app))
}

/// Check even when the window is closed or its timers are suspended.
pub(crate) fn start(app: &Arc<App>) {
    if !app.updater.enabled() {
        return;
    }
    keep_channel(app.store.home());
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        while let Some(app) = weak.upgrade() {
            if app.cloud_media.stopping.load(Ordering::Acquire) {
                break;
            }
            let _ = refreshed(&app).await;
            drop(app);
            // The next minute's check, unless the server has stopped.
            tokio::time::sleep(CHECK_EVERY).await;
        }
    });
}

/// The current state, asking GitHub first if it's been a while. A temporary
/// outage leaves the last known state visible to the UI.
pub async fn status(app: &Arc<App>) -> Value {
    // The window gives up after five seconds. Keep the shared check alive
    // if its HTTP request goes away so the next poll can use the result.
    let checking = Arc::clone(app);
    match tokio::spawn(async move { refreshed(&checking).await }).await {
        Ok(Ok(state)) => state,
        _ => snapshot(app),
    }
}

/// Switches channel and asks GitHub again.
pub async fn set_channel(app: &Arc<App>, channel: &str) -> Result<Value, String> {
    if channel != "nightly" && channel != "stable" {
        return Err(format!("no such channel: {channel} (nightly or stable)"));
    }
    {
        let mut state = app.updater.state.lock();
        write_channel(app.store.home(), channel)?;
        if state.channel.as_deref() != Some(channel) {
            state.channel = Some(channel.to_owned());
            state.latest = None;
            state.checked = None;
            state.check_error = None;
        }
    }
    Ok(status(app).await)
}

/// When an installed update may start Edit again: asked every second once it's in place.
pub type CanRestart = Arc<dyn Fn() -> bool + Send + Sync>;

/// An update that starts Edit again as soon as it's installed, whatever runs (`--now`, a person's own restart).
pub fn at_once() -> Option<CanRestart> {
    Some(Arc::new(|| true))
}

/// The turns an update's restart waits for (#195: an update restarted Edit three hours into a 50-minute video's
/// build turn, and the `edit do` queued behind it and the `edit wait` on it failed): an agent turn running or about
/// to (a queued message, a retry, one a restart cut short), and a script Claude works on.
pub fn turns_running(app: &App) -> Vec<String> {
    let mut out = Vec::new();
    if app.agent.has_running_turns(&app.jobs) {
        out.push("an agent turn".to_owned());
    }
    let writing = app.script.jobs.running_list();
    if !writing.is_empty() {
        out.push(if writing.len() == 1 {
            "a script's build".to_owned()
        } else {
            format!("{} scripts' builds", writing.len())
        });
    }
    out
}

/// Starts installing the newest release; the server starts again into it when done. `can_restart` is asked again
/// just before, as work may have started meanwhile; `None` waits for no agent turn or script build to be running
/// (`turns_running`), so an update never cuts a turn off (`at_once` for one asked to restart now).
pub async fn install(app: &Arc<App>, can_restart: Option<CanRestart>) -> Result<Value, String> {
    if !app.updater.enabled() {
        return Err("this build doesn't update itself; pull and rebuild".to_owned());
    }
    let release = {
        let mut state = app.updater.state.lock();
        if state.phase != "idle" {
            drop(state);
            return Ok(snapshot(app));
        }
        let Some(release) = state.latest.clone() else {
            return Err("Edit is up to date".to_owned());
        };
        state.phase = "downloading";
        state.progress = 0.0;
        state.error = None;
        release
    };
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        let Some(app) = weak.upgrade() else { return };
        let staged = app.store.home().join("updates");
        let exe = app.updater.sources.read().exe.clone();
        let progress = {
            let app = Arc::clone(&app);
            move |share: f64| app.updater.state.lock().progress = share
        };
        let done = install_release(&progress, &release, &staged, exe).await;
        match done {
            Ok(exe) => {
                app.updater.state.lock().phase = "restarting";
                diag::info("update", &format!("updated to {}; restarting", release.tag));
                // Let the request that started this (and a status poll) answer first.
                tokio::time::sleep(Duration::from_millis(500)).await;
                let mut said = false;
                loop {
                    let held = match &can_restart {
                        Some(can) => (!can()).then(Vec::new),
                        None => Some(turns_running(&app)).filter(|turns| !turns.is_empty()),
                    };
                    let Some(held) = held else { break };
                    if !said && !held.is_empty() {
                        said = true;
                        diag::info(
                            "update",
                            &format!(
                                "{} is installed; Edit starts again on it once {} {} done",
                                release.tag,
                                held.join(" and "),
                                if held.len() == 1 { "is" } else { "are" }
                            ),
                        );
                    }
                    tokio::time::sleep(restart_look()).await;
                }
                let why = match &can_restart {
                    Some(_) => format!(
                        "{} was installed and someone asked for it at once",
                        release.tag
                    ),
                    None => format!("{} was installed", release.tag),
                };
                restart_into(&app, exe, &why);
            }
            Err(said) => {
                diag::error(
                    "update",
                    &format!("update to {} failed: {said}", release.tag),
                );
                let mut state = app.updater.state.lock();
                state.phase = "idle";
                state.progress = 0.0;
                state.error = Some(said);
            }
        }
    });
    Ok(snapshot(app))
}

/// Installs `release` where this program lives (`edit update`, run by the server program): the binary to start
/// again into. `staged` is a folder of its own to download into, removed after.
pub async fn install_here(release: &Release, staged: &Path) -> Result<PathBuf, String> {
    install_release(&|_| {}, release, staged, None).await
}

/// Downloads, verifies and swaps in `release`; the binary to start again into. `progress` hears 0–1.
async fn install_release(
    progress: &(dyn Fn(f64) + Send + Sync),
    release: &Release,
    staged: &Path,
    exe: Option<PathBuf>,
) -> Result<PathBuf, String> {
    let _ = std::fs::remove_dir_all(staged);
    std::fs::create_dir_all(staged).map_err(|error| format!("{}: {error}", staged.display()))?;
    let exe = match exe {
        Some(exe) => exe,
        None => std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .map_err(|error| format!("could not find the running binary: {error}"))?,
    };
    let bundle = if cfg!(target_os = "macos") {
        app_bundle(&exe)
    } else {
        None
    };
    let archive = staged.join(if bundle.is_some() {
        "Edit.zip"
    } else {
        "edit.tar.gz"
    });
    download(progress, &release.url, &archive, release.size).await?;
    let digest = {
        let archive = archive.clone();
        tokio::task::spawn_blocking(move || sha256_of(&archive))
            .await
            .map_err(|error| error.to_string())??
    };
    if !digest.eq_ignore_ascii_case(&release.sha256) {
        return Err(format!(
            "the download is corrupt (SHA-256 {digest}, expected {})",
            release.sha256
        ));
    }
    let staged = staged.to_path_buf();
    if let Some(bundle) = bundle {
        tokio::task::spawn_blocking(move || {
            let installed = install_app(&archive, &bundle);
            let _ = std::fs::remove_dir_all(&staged);
            installed
        })
        .await
        .map_err(|error| error.to_string())??;
        progress(1.0);
        // The same path inside the new app: the window opens it again, a headless server becomes it.
        return Ok(exe);
    }
    let swapped = tokio::task::spawn_blocking(move || {
        let unpacked = staged.join("unpacked");
        std::fs::create_dir_all(&unpacked).map_err(|error| error.to_string())?;
        let out = crate::process::run(
            &[
                "tar".to_owned(),
                "-xzf".to_owned(),
                archive.to_string_lossy().into_owned(),
                "-C".to_owned(),
                unpacked.to_string_lossy().into_owned(),
            ],
            Duration::from_secs(300),
        )
        .map_err(|error| format!("tar: {error}"))?;
        if !out.status.success() {
            return Err(format!(
                "could not unpack the update: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        // A legacy rollback removes the separate server. Never do this under a live server.
        let _held = if legacy_layout(&unpacked, &exe) {
            let home = staged.parent().ok_or("no home for this update")?;
            Some(
                crate::config::hold_lock(home)
                    .ok_or("Stop Edit before installing a single-program release")?,
            )
        } else {
            None
        };
        let exe = swap_all(&unpacked, &exe)?;
        let _ = std::fs::remove_dir_all(&staged);
        Ok(exe)
    })
    .await
    .map_err(|error| error.to_string())??;
    progress(1.0);
    Ok(swapped)
}

/// Replaces Edit.app at `bundle` with the one in `zip`, whole (update.ts `installApp`): unpacked beside it (the same
/// disk, so the swap is two renames), its signature checked (and when this one is signed by Edit's team, that the new
/// one is too: the checksum comes from the same release, so the signature is what's trusted), then the old one moved
/// aside and removed. Blocking.
pub fn install_app(zip: &Path, bundle: &Path) -> Result<(), String> {
    let dir = bundle.parent().ok_or("Edit.app has no folder")?;
    let unpacked = dir.join(format!(".Edit-update-{}", std::process::id()));
    let unwritable = |error: std::io::Error| {
        format!(
            "can't write to {} ({error}); install the new Edit from its disk image",
            dir.display()
        )
    };
    let _ = std::fs::remove_dir_all(&unpacked);
    std::fs::create_dir(&unpacked).map_err(unwritable)?;
    let swapped = swap_app(zip, bundle, dir, &unpacked);
    let _ = std::fs::remove_dir_all(&unpacked);
    swapped
}

fn swap_app(zip: &Path, bundle: &Path, dir: &Path, unpacked: &Path) -> Result<(), String> {
    let unwritable = |error: std::io::Error| {
        format!(
            "can't write to {} ({error}); install the new Edit from its disk image",
            dir.display()
        )
    };
    let tool = |argv: &[&str], time: u64| -> Result<(), String> {
        let argv: Vec<String> = argv.iter().map(|one| (*one).to_owned()).collect();
        let out = crate::process::run(&argv, Duration::from_secs(time))
            .map_err(|error| format!("{}: {error}", argv.first().map_or("", String::as_str)))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
        }
    };
    let text = |path: &Path| path.to_string_lossy().into_owned();
    // ditto keeps the bundle's signature, links and attributes as zipped.
    tool(
        &["/usr/bin/ditto", "-x", "-k", &text(zip), &text(unpacked)],
        600,
    )
    .map_err(|said| format!("could not unpack the update: {said}"))?;
    let apps: Vec<PathBuf> = std::fs::read_dir(unpacked)
        .map_err(|error| error.to_string())?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "app"))
        .collect();
    let [fresh] = apps.as_slice() else {
        return Err("the update has no Edit.app".to_owned());
    };
    let contents = fresh.join("Contents");
    if !contents.join("MacOS/edit-window").is_file() && !contents.join("Resources/edit").is_file() {
        return Err("the update's Edit.app has no server".to_owned());
    }
    tool(
        &[
            "/usr/bin/codesign",
            "--verify",
            "--deep",
            "--strict",
            &text(fresh),
        ],
        120,
    )
    .map_err(|said| format!("the update's signature is broken: {said}"))?;
    let team = crate::keychain::team_of(bundle);
    match team.as_deref() {
        None => return Err("this Edit isn't signed with a Developer ID, so it can't update itself: install the new one from its disk image".to_owned()),
        Some(team) if team != crate::keychain::EDIT_TEAM => {
            return Err(format!("this Edit is signed by {team}, not Edit's team: install the new one from its disk image"));
        }
        Some(team) => {
            if crate::keychain::team_of(fresh).as_deref() != Some(team) {
                return Err(format!("the update isn't signed by {team}, who signed this Edit"));
            }
        }
    }
    let old = dir.join(format!(".Edit-old-{}.app", std::process::id()));
    std::fs::rename(bundle, &old).map_err(unwritable)?;
    if let Err(error) = std::fs::rename(fresh, bundle) {
        let _ = std::fs::rename(&old, bundle);
        return Err(unwritable(error));
    }
    // The running program's files stay readable until it's started again; they go with the folder.
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

async fn download(
    progress: &(dyn Fn(f64) + Send + Sync),
    url: &str,
    path: &Path,
    size: u64,
) -> Result<(), String> {
    use futures_util::StreamExt;
    use std::io::Write;
    let answer = client()
        .get(url)
        .timeout(Duration::from_secs(1800))
        .send()
        .await
        .map_err(|error| format!("download failed: {}", crate::service::words(&error)))?;
    if !answer.status().is_success() {
        return Err(format!(
            "download failed: GitHub answered {}",
            answer.status().as_u16()
        ));
    }
    let size = if size == 0 {
        answer.content_length().unwrap_or(0)
    } else {
        size
    };
    let mut file = std::fs::File::create(path).map_err(|error| error.to_string())?;
    let mut have = 0_u64;
    let mut stream = answer.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk =
            chunk.map_err(|error| format!("download failed: {}", crate::service::words(&error)))?;
        file.write_all(&chunk).map_err(|error| error.to_string())?;
        have += u64::try_from(chunk.len()).unwrap_or(0);
        progress((have as f64 / size.max(1) as f64).min(0.99));
    }
    file.flush().map_err(|error| error.to_string())
}

fn sha256_of(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).map_err(|error| error.to_string())?;
    Ok(crate::tunnel::hex(&hasher.finalize()))
}

/// Check the archive before changing the installation. A stable or older build has no edit-ui,
/// but silently skipping an unreadable entry in a new nightly could leave it with the old UI.
fn programs(unpacked: &Path, server: &str) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(unpacked).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == server || name.starts_with('.') {
            continue;
        }
        let meta = entry
            .metadata()
            .map_err(|error| format!("{name}: {error}"))?;
        if !meta.is_file() {
            if name == "edit-ui" {
                return Err("the nightly's edit-ui is not a regular file".into());
            }
            continue;
        }
        #[cfg(unix)]
        let executable = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0;
        #[cfg(not(unix))]
        let executable = false;
        if executable || matches!(name.as_str(), "edit-ffmpeg" | "edit-ffprobe" | "edit-ui") {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

fn legacy_layout(unpacked: &Path, running: &Path) -> bool {
    running
        .file_name()
        .is_some_and(|name| name == "edit-server")
        && !unpacked.join("edit-server").exists()
        && unpacked.join("edit").is_file()
}

/// Swaps every program in `unpacked` in beside `running`: the others first, then the UI and server together.
/// Keep the previous program and its UI as `<name>.prev`. Edit.app instead swaps the whole signed bundle.
pub fn swap_all(unpacked: &Path, running: &Path) -> Result<PathBuf, String> {
    let name = running
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "edit".to_owned());
    let binary = [name.as_str(), "edit"]
        .iter()
        .map(|one| unpacked.join(one))
        .find(|path| path.is_file())
        .ok_or("the update has no edit binary")?;
    let server = binary
        .file_name()
        .map(|one| one.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dir = running.parent().ok_or("the running binary has no folder")?;
    let mut new_ui = false;
    for one in programs(unpacked, &server)? {
        if one == "edit-ui" {
            new_ui = true;
        } else {
            swap_in(&unpacked.join(&one), dir, &dir.join(&one), &one)?;
        }
    }
    // Linux's slow-motion smoothing (slowed.rs), a folder beside the server: replaced whole.
    let rife = unpacked.join("rife");
    if rife.is_dir() {
        let into = dir.join("rife");
        let _ = std::fs::remove_dir_all(&into);
        if let Err(error) = std::fs::rename(&rife, &into) {
            diag::warn(
                "update",
                &format!("couldn't put RIFE in {}: {error}", into.display()),
            );
        }
    }
    let previous = PathBuf::from(format!("{}.prev", running.display()));
    let _ = std::fs::remove_file(&previous);
    if std::fs::hard_link(running, &previous).is_err() {
        if let Err(error) = std::fs::copy(running, &previous) {
            diag::warn(
                "update",
                &format!(
                    "couldn't keep {} as {}: {error}",
                    running.display(),
                    previous.display()
                ),
            );
        }
    }
    let ui = dir.join("edit-ui");
    let backup_ui = dir.join("edit-ui.prev");
    let had_ui = ui.is_file();
    if had_ui {
        let _ = std::fs::remove_file(&backup_ui);
        std::fs::hard_link(&ui, &backup_ui)
            .or_else(|_| std::fs::copy(&ui, &backup_ui).map(|_| ()))
            .map_err(|e| format!("couldn't keep the previous nightly UI: {e}"))?;
    }
    // A single-program release must replace the CLI. Keep both halves of the previous install.
    if legacy_layout(unpacked, running) {
        let cli = dir.join("edit");
        let backup = dir.join("edit.prev");
        if cli.exists() {
            std::fs::copy(&cli, dir.join(".edit-prev-update")).map_err(|e| e.to_string())?;
            std::fs::rename(dir.join(".edit-prev-update"), &backup).map_err(|e| e.to_string())?;
        }
        swap_in(&binary, dir, &cli, "edit")?;
        if let Err(error) = std::fs::remove_file(running) {
            if backup.exists() {
                std::fs::rename(backup, &cli)
                    .map_err(|e| format!("{error}; restoring edit: {e}"))?;
            }
            return Err(error.to_string());
        }
        return Ok(cli);
    }
    // Do both copies before switching either file. A full disk must not strand the old program.
    let staged = stage(&binary, dir, &name)?;
    if new_ui {
        if let Err(error) = swap_in(&unpacked.join("edit-ui"), dir, &ui, "edit-ui") {
            let _ = std::fs::remove_file(&staged);
            return Err(error);
        }
    }
    if let Err(error) = replace(&staged, running) {
        if new_ui {
            if had_ui {
                std::fs::rename(&backup_ui, &ui)
                    .map_err(|e| format!("{error}, restoring the previous UI: {e}"))?;
            } else {
                let _ = std::fs::remove_file(&ui);
            }
        }
        return Err(error);
    }
    Ok(running.to_path_buf())
}

fn swap_in(fresh: &Path, dir: &Path, exe: &Path, name: &str) -> Result<(), String> {
    replace(&stage(fresh, dir, name)?, exe)
}

fn stage(fresh: &Path, dir: &Path, name: &str) -> Result<PathBuf, String> {
    let temp = dir.join(format!(".{name}-update"));
    let unwritable = |error: std::io::Error| {
        // A failed copy can leave a large partial file on an already full disk.
        let _ = std::fs::remove_file(&temp);
        format!(
            "can't write to {} ({error}); reinstall with the install script",
            dir.display()
        )
    };
    std::fs::copy(fresh, &temp).map_err(unwritable)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755))
            .map_err(unwritable)?;
    }
    Ok(temp)
}

fn replace(temp: &Path, exe: &Path) -> Result<(), String> {
    if let Err(error) = std::fs::rename(temp, exe) {
        let _ = std::fs::remove_file(temp);
        return Err(format!("couldn't replace {}: {error}", exe.display()));
    }
    Ok(())
}

/// How often an installed update looks whether it may start Edit again (tests shorten it).
static RESTART_LOOK_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000);

fn restart_look() -> Duration {
    Duration::from_millis(RESTART_LOOK_MS.load(Ordering::Relaxed))
}

/// Looks this often whether an installed update may start Edit again (tests).
pub fn set_restart_look(every: Duration) {
    RESTART_LOOK_MS.store(
        u64::try_from(every.as_millis()).unwrap_or(1_000).max(10),
        Ordering::Relaxed,
    );
}

// ── Starting again in place ──

static RESTART_INTO: Mutex<Option<PathBuf>> = Mutex::new(None);
static RESTARTING: AtomicBool = AtomicBool::new(false);

/// Starts this Edit again as `exe` once the server has stopped cleanly (lib.rs `run` execs it).
pub fn restart_into(app: &App, exe: PathBuf, why: &str) {
    *RESTART_INTO.lock() = Some(exe);
    RESTARTING.store(true, Ordering::Release);
    app.platform.replacing.store(true, Ordering::Release);
    app.platform.ask_stop(why);
}

/// On Linux /proc/self/exe follows the old inode after an atomic upgrade.
/// Restart the installed file, never the now-unlinked image.
pub(crate) fn restart_program() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    #[cfg(target_os = "linux")]
    let exe = installed_program(exe)?;
    Ok(exe)
}

#[cfg(target_os = "linux")]
fn installed_program(exe: PathBuf) -> std::io::Result<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let Some(path) = exe.as_os_str().as_bytes().strip_suffix(b" (deleted)") else {
        return Ok(exe);
    };
    let installed = Path::new(std::ffi::OsStr::from_bytes(path));
    if installed.is_file() {
        return Ok(installed.to_owned());
    }
    // A downgrade to a single-program release removes edit-server.
    let legacy = installed.with_file_name("edit");
    if installed
        .file_name()
        .is_some_and(|name| name == "edit-server")
        && legacy.is_file()
    {
        return Ok(legacy);
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        format!("no installed program at {}", installed.display()),
    ))
}

/// Starts this Edit again as nobody's, its sign-in having ended (accounts/who.rs): stopped as when it's closed, so
/// nothing carries on, in a moment, once the page has its answer.
pub fn start_over(app: &Arc<App>) {
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(600)).await;
        let Some(app) = weak.upgrade() else { return };
        match restart_program() {
            Ok(exe) => {
                diag::info("accounts", "the sign-in ended: starting over");
                *RESTART_INTO.lock() = Some(exe);
                app.platform.ask_stop("its sign-in ended");
            }
            Err(error) => diag::error("accounts", &format!("could not start over: {error}")),
        }
    });
}

/// Starts this Edit again where it runs, after `after` (remote support's restart).
pub fn restart_soon(app: &Arc<App>, after: Duration, why: &'static str) {
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        tokio::time::sleep(after).await;
        let Some(app) = weak.upgrade() else { return };
        match restart_program() {
            Ok(exe) => restart_into(&app, exe, why),
            Err(error) => diag::error("update", &format!("could not restart: {error}")),
        }
    });
}

/// Whether a restart was asked for (the window and `edit status` say "restarting").
pub fn restarting() -> bool {
    RESTARTING.load(Ordering::Acquire)
}

/// The binary a restart asked for, once the server has stopped (the window starts it again itself: in Edit.app,
/// the app opened again; `exec_if_asked` is `edit-server serve`'s).
pub fn take_restart() -> Option<PathBuf> {
    RESTART_INTO.lock().take()
}

/// After a clean stop (lib.rs `run`): becomes the binary a restart asked for, with the same arguments. Every socket
/// and file Rust opens is close-on-exec, so the new server binds the same ports. Returns only when it couldn't.
pub fn exec_if_asked() {
    let Some(exe) = RESTART_INTO.lock().take() else {
        return;
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = std::process::Command::new(&exe)
            .args(std::env::args_os().skip(1))
            .exec();
        diag::error(
            "update",
            &format!("could not restart into {}: {error}", exe.display()),
        );
    }
    #[cfg(not(unix))]
    diag::error(
        "update",
        &format!(
            "could not restart into {}: not on this system",
            exe.display()
        ),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_channel_nobody_set_is_the_builds_own() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(channel_for(home.path(), "nightly-160"), "nightly");
        assert_eq!(channel_for(home.path(), "v0.0.0"), "nightly");
        assert_eq!(channel_for(home.path(), "v0.0.1"), "stable");
        // One set stays, whatever's installed: a release taken on Nightly is followed by the next nightly.
        write_channel(home.path(), "nightly").unwrap();
        assert_eq!(channel_for(home.path(), "v0.0.1"), "nightly");
        write_channel(home.path(), "stable").unwrap();
        assert_eq!(channel_for(home.path(), "nightly-160"), "stable");
    }

    #[test]
    fn an_app_bundle_is_found_from_its_programs() {
        let app = Path::new("/Applications/Edit.app");
        assert_eq!(
            app_bundle(&app.join("Contents/MacOS/edit-window")).as_deref(),
            Some(app)
        );
        assert_eq!(
            app_bundle(&app.join("Contents/Resources/edit")).as_deref(),
            Some(app)
        );
        assert_eq!(
            app_bundle(Path::new("/home/x/.local/bin/edit-server")),
            None
        );
        assert_eq!(
            app_bundle(Path::new("/x/Edit.app/Contents/Frameworks/y")),
            None
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_replaced_program_restarts_into_the_new_file() {
        let bin = tempfile::tempdir().unwrap();
        let server = bin.path().join("edit-server");
        let old = bin.path().join("edit-server (deleted)");
        assert!(installed_program(old.clone()).is_err());
        let legacy = bin.path().join("edit");
        std::fs::write(&legacy, "legacy").unwrap();
        assert_eq!(installed_program(old.clone()).unwrap(), legacy);
        std::fs::write(&server, "new").unwrap();
        assert_eq!(installed_program(old).unwrap(), server);
        assert_eq!(installed_program(server.clone()).unwrap(), server);
    }

    #[test]
    fn a_malformed_ui_stops_the_update_before_any_files_are_replaced() {
        let bin = tempfile::tempdir().unwrap();
        let update = tempfile::tempdir().unwrap();
        let server = bin.path().join("edit-server");
        std::fs::write(&server, "old server").unwrap();
        std::fs::write(update.path().join("edit-server"), "new server").unwrap();
        std::fs::write(update.path().join("edit-ffmpeg"), "new tool").unwrap();
        std::fs::create_dir(update.path().join("edit-ui")).unwrap();
        let error = swap_all(update.path(), &server).unwrap_err();
        assert!(error.contains("edit-ui"));
        assert_eq!(std::fs::read_to_string(&server).unwrap(), "old server");
        assert!(!bin.path().join("edit-ffmpeg").exists());
    }

    #[test]
    fn a_failed_copy_leaves_no_partial_update() {
        let bin = tempfile::tempdir().unwrap();
        let partial = bin.path().join(".edit-ui-update");
        std::fs::write(&partial, "unfinished").unwrap();
        assert!(stage(&bin.path().join("missing"), bin.path(), "edit-ui").is_err());
        assert!(!partial.exists());
    }

    #[test]
    fn a_nightly_keeps_the_previous_program_and_ui_together_even_if_the_swap_fails() {
        let bin = tempfile::tempdir().unwrap();
        let update = tempfile::tempdir().unwrap();
        let server = bin.path().join("edit-server");
        let ui = bin.path().join("edit-ui");
        std::fs::write(&server, "old server").unwrap();
        std::fs::write(&ui, "old UI").unwrap();
        std::fs::write(update.path().join("edit-server"), "new server").unwrap();
        std::fs::write(update.path().join("edit-ui"), "new UI").unwrap();
        for name in [".edit-server-update", ".edit-ui-update"] {
            let blocked = bin.path().join(name);
            std::fs::create_dir(&blocked).unwrap();
            assert!(swap_all(update.path(), &server).is_err());
            assert_eq!(std::fs::read_to_string(&server).unwrap(), "old server");
            assert_eq!(std::fs::read_to_string(&ui).unwrap(), "old UI");
            std::fs::remove_dir(blocked).unwrap();
            assert!(!bin.path().join(".edit-server-update").exists());
        }
        swap_all(update.path(), &server).unwrap();
        for (file, expected) in [
            ("edit-server", "new server"),
            ("edit-ui", "new UI"),
            ("edit-server.prev", "old server"),
            ("edit-ui.prev", "old UI"),
        ] {
            assert_eq!(
                std::fs::read_to_string(bin.path().join(file)).unwrap(),
                expected
            );
        }
    }

    #[tokio::test]
    async fn a_cancelled_check_can_be_retried_without_losing_the_idle_request() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path().to_owned())).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        app.updater.use_sources(|sources| {
            sources.api = format!("http://{}/releases", listener.local_addr().unwrap());
            sources.feed = None;
            sources.enabled = Some(true);
        });
        let other = app.clone();
        let request = tokio::spawn(async move { refreshed(&other).await });
        let (socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
            .await
            .unwrap()
            .unwrap();
        request.abort();
        let _ = request.await;
        drop(socket);
        drop(listener);
        assert!(app.updater.checking.try_lock().is_ok());
        assert!(refreshed(&app).await.is_err());
        assert!(app.updater.state.lock().check_error.is_some());
    }

    #[tokio::test]
    async fn nightly_updates_survive_a_rate_limited_release_api() {
        use axum::{http::StatusCode, routing::get, Router};
        use std::sync::atomic::AtomicUsize;

        let asked = Arc::new(AtomicUsize::new(0));
        let downloads_up = Arc::new(AtomicBool::new(true));
        let github = Router::new()
            .route(
                "/releases",
                get({
                    let asked = Arc::clone(&asked);
                    move || async move {
                        asked.fetch_add(1, Ordering::SeqCst);
                        (StatusCode::FORBIDDEN, "API rate limit exceeded")
                    }
                }),
            )
            .route(
                "/releases.atom",
                get(|| async {
                    r#"<link rel="alternate" href="https://github.com/spheceo/edit/releases/tag/nightly-99999"/>
                       <link rel="alternate" href="https://github.com/spheceo/edit/releases/tag/nightly-99998"/>"#
                }),
            )
            .route(
                "/releases/download/{tag}/{file}",
                get({
                    let up = Arc::clone(&downloads_up);
                    move |axum::extract::Path((tag, file)): axum::extract::Path<(String, String)>| async move {
                        if !up.load(Ordering::SeqCst) {
                            return (StatusCode::SERVICE_UNAVAILABLE, String::new());
                        }
                        if tag == "nightly-99998" && file == format!("{}.sha256", asset_name()) {
                            (StatusCode::OK, format!("{}  {}", "a".repeat(64), asset_name()))
                        } else {
                            (StatusCode::NOT_FOUND, String::new())
                        }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/releases", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, github).await.unwrap() });
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path().to_owned())).unwrap();
        app.updater.use_sources(|sources| {
            sources.api = base.clone();
            sources.feed = Some(format!("{base}.atom"));
            sources.enabled = Some(true);
        });

        start(&app);
        // The startup check finds the published asset before a window ever requests status.
        tokio::time::timeout(Duration::from_secs(5), async {
            while app.updater.state.lock().latest.is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the startup check should find the published nightly");
        let offer = app.updater.state.lock().latest.clone().unwrap();
        assert_eq!(
            offer.tag, "nightly-99998",
            "the first feed entry is a draft"
        );
        assert_eq!(offer.sha256, "a".repeat(64));
        assert_eq!(
            offer.url,
            format!("{base}/download/nightly-99998/{}", asset_name())
        );

        // Expire the successful answer, then leave the API forbidden and the public downloads unavailable.
        downloads_up.store(false, Ordering::SeqCst);
        app.updater.state.lock().checked = Some(Instant::now() - CHECK_EVERY);
        for cached in app.updater.answered.lock().values_mut() {
            cached.at = 0;
        }
        let error = refreshed(&app).await.unwrap_err();
        assert!(
            error.contains("GitHub answered 403: API rate limit exceeded"),
            "{error}"
        );
        assert!(error.contains("checksum answered HTTP 503"), "{error}");
        assert_eq!(status(&app).await["latest"], offer.tag);
        assert_eq!(
            refreshed(&app).await.unwrap_err(),
            error,
            "idle updates keep waiting"
        );
        assert_eq!(asked.load(Ordering::SeqCst), 2, "failed checks back off");

        // The same process can recover when the downloads are back, without a restart.
        downloads_up.store(true, Ordering::SeqCst);
        app.updater.state.lock().checked =
            Some(Instant::now() - Duration::from_millis(ASK_WHILE_BUILDING_MS));
        assert_eq!(refreshed(&app).await.unwrap()["latest"], offer.tag);
        assert!(app.updater.state.lock().check_error.is_none());
        assert_eq!(asked.load(Ordering::SeqCst), 3);
        server.abort();
    }

    #[test]
    fn versions_compare() {
        assert!(newer("v0.2.0", "0.1.9"));
        assert!(!newer("v0.1.0", "0.1.0"));
        assert!(!newer("nonsense", "0.1.0"));
        assert!(ahead("nightly-13", "0.0.0", Some(12)));
        assert!(!ahead("nightly-12", "0.0.0", Some(12)));
        assert!(ahead("nightly-1", "0.0.0", None));
        assert!(ahead("nightly-147", "0.0.0", Some(146)));
        assert!(!ahead("nightly-146", "0.0.0", Some(147)));
        assert!(ahead("nightly-100", "0.0.0", Some(99)));
    }

    #[test]
    fn a_pushed_tag_is_building() {
        assert!(building(
            "nightly-13 nightly-14",
            "nightly",
            Some("nightly-13"),
            "0.0.0",
            Some(12)
        ));
        assert!(!building(
            "nightly-13",
            "nightly",
            Some("nightly-13"),
            "0.0.0",
            Some(12)
        ));
        assert!(!building("nightly-14", "stable", None, "0.0.0", Some(12)));
    }
}
