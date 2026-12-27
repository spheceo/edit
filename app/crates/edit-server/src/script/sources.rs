//! Where a script's footage comes from (youtube.ts, the part Script mode's core needs): a YouTube link's video id, its
//! title, and the video itself downloaded by yt-dlp (`youtube_auth::download_binary`: `EDIT_YTDLP`, Edit's own in
//! `<home>/bin`, fetched on first use and kept current, else one on PATH). A download goes beside its place and is
//! moved in whole, so half a video is never taken for one. A temporarily unavailable video download waits for
//! another round, ending on Stop or after the bounded YouTube retry schedule.
//!
//! A source is one source however its link is written (#201, `canonical`/`dedupe`): a YouTube video by its id, a Drive
//! file or folder by its id (`?usp=sharing` and the like left off), a Doc or Trello card by theirs, any other link
//! without its fragment, `www.` or trailing slash. Two starts in one long video (`t=`) stay two cases.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::{ideas::youtube, App};
use serde_json::Value;

/// The video id of a YouTube link (watch, youtu.be, shorts, live, embed), or `None`.
pub fn video_id(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url.trim()).ok()?;
    let host = parsed.host_str()?.to_lowercase();
    let host = ["www.", "m.", "music."]
        .iter()
        .find_map(|prefix| host.strip_prefix(prefix))
        .unwrap_or(&host)
        .to_owned();
    let parts: Vec<&str> = parsed
        .path_segments()
        .map(|parts| parts.filter(|part| !part.is_empty()).collect())
        .unwrap_or_default();
    let id = match host.as_str() {
        "youtu.be" => parts.first().map(|part| (*part).to_owned()),
        "youtube.com" | "youtube-nocookie.com" => match parts.first().copied() {
            Some("watch") => parsed
                .query_pairs()
                .find(|(name, _)| name == "v")
                .map(|(_, value)| value.into_owned()),
            Some("shorts" | "live" | "embed" | "v") => parts.get(1).map(|part| (*part).to_owned()),
            _ => None,
        },
        _ => None,
    }?;
    (id.len() == 11
        && id
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || char == '-' || char == '_'))
    .then_some(id)
}

/// A start hint a YouTube link carries (`t=63`, `t=1m3s`, `start=63`), in seconds.
fn start_hint(url: &str) -> Option<u64> {
    let parsed = reqwest::Url::parse(url.trim()).ok()?;
    let given = parsed
        .query_pairs()
        .find(|(name, _)| name == "t" || name == "start")
        .map(|(_, value)| value.into_owned())?;
    if let Ok(seconds) = given.trim_end_matches('s').parse::<u64>() {
        return Some(seconds);
    }
    let (mut total, mut number) = (0_u64, String::new());
    for char in given.chars() {
        match char {
            '0'..='9' => number.push(char),
            'h' | 'm' | 's' => {
                let unit = match char {
                    'h' => 3600,
                    'm' => 60,
                    _ => 1,
                };
                total += number.parse::<u64>().ok()? * unit;
                number.clear();
            }
            _ => return None,
        }
    }
    number.is_empty().then_some(total)
}

/// What a source link is, however it's written (#201): a YouTube video by its id (`youtu.be/X`,
/// `watch?v=X&t=10`, `shorts/X`), a Drive file or folder by its id (`?usp=sharing`, `/view`, a trailing slash
/// left off), a Doc and a Trello card by theirs, and any other link without its fragment, `www.` or trailing slash.
pub fn canonical(url: &str) -> String {
    let url = url.trim();
    if let Some(id) = video_id(url) {
        return format!("youtube:{id}");
    }
    if let Some((folder, id)) = super::trello::drive_link(url) {
        return format!("drive-{}:{id}", if folder { "folder" } else { "file" });
    }
    if let Some(id) = crate::drive_import::file_id(url) {
        return format!("drive-file:{id}");
    }
    if super::trello::is_doc(url) {
        if let Some(id) = super::preview::doc_id(url) {
            return format!("doc:{id}");
        }
    }
    if let Some(id) = super::trello::card_id(url) {
        return format!("trello:{id}");
    }
    let Ok(mut parsed) = reqwest::Url::parse(url) else {
        return url.trim_end_matches('/').to_owned();
    };
    parsed.set_fragment(None);
    let host = parsed.host_str().unwrap_or("").to_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_owned();
    let path = parsed.path().trim_end_matches('/').to_owned();
    match parsed.query().filter(|query| !query.is_empty()) {
        Some(query) => format!("{host}{path}?{query}"),
        None => format!("{host}{path}"),
    }
}

/// Two links to one source: the same canonical source, unless both are one YouTube video started at two different
/// places (`t=`): two cases cut from one long video stay two.
pub fn same_source(a: &str, b: &str) -> bool {
    if canonical(a) != canonical(b) {
        return false;
    }
    !matches!((start_hint(a), start_hint(b)), (Some(one), Some(other)) if one != other)
}

/// A link left out as the same source as one kept before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dropped {
    pub url: String,
    pub kept: String,
}

impl Dropped {
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({"url": self.url, "sameAs": self.kept})
    }
}

/// `items` with each source kept once (the first of each), and the links left out.
pub fn dedupe<T>(items: Vec<T>, url_of: impl Fn(&T) -> &str) -> (Vec<T>, Vec<Dropped>) {
    let mut kept: Vec<T> = Vec::with_capacity(items.len());
    let mut dropped = Vec::new();
    for item in items {
        let url = url_of(&item);
        match kept.iter().find(|one| same_source(url_of(one), url)) {
            Some(first) => dropped.push(Dropped {
                url: url.to_owned(),
                kept: url_of(first).to_owned(),
            }),
            None => kept.push(item),
        }
    }
    (kept, dropped)
}

async fn binary(app: &App) -> Result<PathBuf, String> {
    crate::youtube_auth::download_binary(app.store.home())
        .await
        .ok_or_else(|| format!("yt-dlp isn't on {} yet.", app.machine))
}

fn base_args() -> Vec<String> {
    ["--ignore-config", "--no-warnings", "--no-playlist"]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

// Keep sign-in local (never through the proxy) and to what needs it: an explicit content restriction at once, a bot
// check only once every other route met it too (`fetch_video`). A refusal or an unavailable proxy alone must never
// cause a request with personal cookies.
fn restricted(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    !lower.contains("not a bot")
        && [
            "confirm your age",
            "age-restricted",
            "age restricted",
            "members-only",
            "members only",
            "join this channel",
            "inappropriate for some users",
        ]
        .iter()
        .any(|s| lower.contains(s))
}

/// YouTube's "Sign in to confirm you're not a bot".
fn bot_check(error: &str) -> bool {
    error.to_ascii_lowercase().contains("not a bot")
}

/// The person's YouTube sign-in from Chrome, for one run of yt-dlp; Err says how to give Edit one.
async fn sign_in(app: &App) -> Result<crate::youtube_auth::Cookies, String> {
    use crate::youtube_auth::{cookies, is_on, TURN_ON};
    let home = app.store.home().to_path_buf();
    tokio::task::spawn_blocking(move || {
        cookies(&home).ok_or_else(|| {
            if is_on(&home) {
                "YouTube only gives this video to a signed-in account. Sign in to YouTube in Chrome, then press Check in Settings → YouTube.".to_owned()
            } else {
                format!("YouTube only gives this video to a signed-in account. {TURN_ON}")
            }
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

pub(super) struct Details {
    pub title: String,
    pub channel: String,
    pub duration: Option<f64>,
    pub problem: Option<String>,
}

fn details(v: &Value) -> Details {
    let seconds = v["durationSeconds"]
        .as_f64()
        .or_else(|| v["duration"].as_f64())
        .filter(|n| *n > 0.);
    let live = v["live"].as_str().or_else(|| v["live_status"].as_str());
    let problem = if v["is_live"] == true || matches!(live, Some("live" | "is_live")) {
        Some("It's live now. Import it once the stream has ended.")
    } else if matches!(live, Some("upcoming" | "is_upcoming")) {
        Some("It hasn't premiered yet.")
    } else if seconds.is_none() {
        Some("YouTube doesn't give its length.")
    } else if seconds.is_some_and(|n| n > 36000.) {
        Some("It runs over 10 hours.")
    } else {
        None
    };
    Details {
        title: v["title"]
            .as_str()
            .unwrap_or("YouTube video")
            .chars()
            .take(180)
            .collect(),
        channel: v["channel"]
            .as_str()
            .or_else(|| v["uploader"].as_str())
            .unwrap_or_default()
            .into(),
        duration: seconds.map(|n| (n * 1000.).floor()),
        problem: problem.map(str::to_owned),
    }
}

pub(super) fn trouble(message: String) -> (Option<String>, Option<String>) {
    let lower = message.to_ascii_lowercase();
    if lower.contains("isn't a youtube video link")
        || restricted(&message)
        || youtube::gone(&message)
        || lower.contains("settings → youtube")
        || lower.contains("premiere")
        || lower.contains("live event")
        || lower.contains("isn't on this computer")
    {
        (Some(message), None)
    } else {
        (
            None,
            Some(
                "YouTube couldn't confirm the video just now. Edit will try again during import."
                    .into(),
            ),
        )
    }
}

/// Video `id`'s public details from the relay (YouTube's API, which has no bot check); None when it has none to give
/// (no cloud, an age-restricted video, no length).
pub(super) async fn relay_details(app: &App, id: &str) -> Option<Details> {
    if !app.relay.cloud_enabled() {
        return None;
    }
    let reply = app
        .relay
        .json(
            axum::http::Method::GET,
            &format!("/v1/youtube/check?ids={id}"),
            None,
            "YouTube's details",
            Duration::from_secs(15),
        )
        .await
        .ok()?;
    let video = reply.get("videos")?.get(id)?;
    (video["ageRestricted"] != true && video["durationSeconds"].as_f64().is_some_and(|n| n > 0.))
        .then(|| details(video))
}

// Read public details through the relay first. Use the same fallback as
// other YouTube metadata requests, with a direct-only gated video retry.
pub(super) async fn probe(app: &App, url: &str) -> Result<Details, String> {
    let Some(id) = video_id(url) else {
        return Err("That isn't a YouTube video link.".into());
    };
    if let Some(found) = relay_details(app, &id).await {
        return Ok(found);
    }
    let mut args = base_args();
    args.extend(["--skip-download".into(), "--dump-single-json".into()]);
    let read = |s: &str| {
        serde_json::from_str::<Value>(s)
            .map_err(|_| "YouTube didn't return video details.".to_owned())
    };
    match youtube::ask(
        app,
        &id,
        &args,
        |a| a.code == 0 && !a.stdout.trim().is_empty(),
        None,
    )
    .await
    {
        Ok(answer) => {
            let video = read(&answer.stdout)?;
            if video
                .get("age_limit")
                .and_then(Value::as_f64)
                .unwrap_or_default()
                < 18.
            {
                return Ok(details(&video));
            }
        }
        Err(error) if !restricted(&error.message) => return Err(error.message),
        Err(_) => {}
    }
    let mut argv = vec![binary(app).await?.to_string_lossy().into_owned()];
    argv.extend(crate::youtube_auth::runtime_args());
    argv.extend(args);
    // Held until yt-dlp has ended: its folder goes with it.
    let cookies = sign_in(app).await?;
    argv.extend(cookies.args.iter().cloned());
    argv.push(format!("https://www.youtube.com/watch?v={id}"));
    let result = crate::process::run_async(argv, Duration::from_secs(90))
        .await
        .map_err(|e| e.to_string())?;
    if !result.status.success() {
        return Err("Check this video's access in Chrome and Settings → YouTube.".into());
    }
    Ok(details(&read(&result.stdout_text())?))
}

pub async fn title(app: &App, url: &str) -> Result<String, String> {
    if video_id(url).is_some() {
        return Ok(probe(app, url).await?.title);
    }
    // Non-YouTube posts retain their own direct title lookup.
    let mut argv = vec![binary(app).await?.to_string_lossy().into_owned()];
    argv.extend(base_args());
    argv.extend([
        "--skip-download".to_owned(),
        "--print".to_owned(),
        "title".to_owned(),
        url.to_owned(),
    ]);
    let output = crate::process::run_async(argv, Duration::from_secs(90))
        .await
        .map_err(|error| format!("yt-dlp: {error}"))?;
    let said = output.stdout_text();
    let title = said.lines().next().unwrap_or("").trim().to_owned();
    if !output.status.success() || title.is_empty() {
        return Err(crate::process::last_line(
            &output.stderr_text(),
            "yt-dlp couldn't read the video",
        ));
    }
    Ok(title)
}

/// A silent downloader gets ten minutes. A sleeping machine does not use up
/// the timer. Give an interrupted attempt one retry on the same route.
#[derive(Default)]
struct DownloadWatch {
    last: u64,
    changed: u64,
    bytes: u64,
    woke: bool,
}

impl DownloadWatch {
    fn stalled(&mut self, now: u64, bytes: u64) -> bool {
        if now.saturating_sub(self.last) > 10_250 {
            self.woke = true;
            self.changed = now;
        }
        self.last = now;
        if bytes != self.bytes {
            self.bytes = bytes;
            self.changed = now;
        }
        now.saturating_sub(self.changed) >= 600_000
    }
}

async fn pause(ms: u64, stop: Option<&AtomicBool>) -> Result<(), String> {
    let until = tokio::time::Instant::now() + Duration::from_millis(ms);
    loop {
        if stop.is_some_and(|s| s.load(Ordering::Acquire)) {
            return Err(super::jobs::STOPPED.into());
        }
        let left = until.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        tokio::time::sleep(left.min(Duration::from_millis(250))).await;
    }
}

// Dec 18: The Rust port put the paid 720p proxy first for footage and timed
// sound out as a question. Downloads share the stall watch and route policy.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Download {
    Video,
    Sound,
}

impl Download {
    fn direct_attempt(self, attempt: usize, proxies: usize) -> bool {
        match self {
            Self::Video => attempt < 2,
            Self::Sound => attempt == proxies,
        }
    }

    fn attempts(self, proxies: usize) -> usize {
        proxies + if self == Self::Video { 2 } else { 1 }
    }
}

/// Downloads the YouTube video at `url` to `dest` once per destination.
pub async fn fetch_video(
    app: &App,
    url: &str,
    dest: &Path,
    on_percent: Option<Arc<dyn Fn(u32) + Send + Sync>>,
    stop: Option<Arc<AtomicBool>>,
) -> Result<(), String> {
    fetch(
        app,
        url,
        dest,
        on_percent,
        stop,
        Download::Video,
        true,
        true,
    )
    .await
}

/// `fetch_video` with one round of tries, for a caller that tries again by itself later (storage.rs): others wait on what
/// it does meanwhile.
pub async fn fetch_video_once(
    app: &App,
    url: &str,
    dest: &Path,
    stop: Option<Arc<AtomicBool>>,
) -> Result<(), String> {
    fetch(app, url, dest, None, stop, Download::Video, true, false).await
}

#[allow(clippy::too_many_arguments)]
async fn fetch(
    app: &App,
    url: &str,
    dest: &Path,
    on_percent: Option<Arc<dyn Fn(u32) + Send + Sync>>,
    stop: Option<Arc<AtomicBool>>,
    download: Download,
    // Chrome's sign-in for a video an editor named: footage always, a sound only when its caller says so.
    sign_in: bool,
    // Whether trouble that may pass is waited out here (`youtube::Retry`).
    waits: bool,
) -> Result<(), String> {
    let _writer = app.ideas.downloads.gate(dest).lock_owned().await;
    if dest.is_file() && std::fs::metadata(dest).is_ok_and(|meta| meta.len() > 0) {
        return Ok(());
    }
    let id = video_id(url).ok_or_else(|| format!("{url} isn't a YouTube video link."))?;
    let url = format!("https://www.youtube.com/watch?v={id}");
    pause(0, stop.as_deref()).await?;
    let mut last = youtube::COOLING_DOWN.to_owned();
    let mut signed_in_tried = false;
    let mut retry: Option<youtube::Retry> = None;
    loop {
        let base = youtube::proxy_url(app).await;
        let attempts = if base.is_empty() {
            0
        } else {
            youtube::PROXY_TRIES
        };
        let mut all_refused = true;
        let mut retryable = true;
        for attempt in 0..download.attempts(attempts) {
            pause(0, stop.as_deref()).await?;
            // A transfer already underway keeps its own stall timer.
            if retry
                .as_ref()
                .is_some_and(|retry| tokio::time::Instant::now() >= retry.deadline())
            {
                return Err(if sign_in {
                    youtube::with_way_in(app.store.home(), last).await
                } else {
                    last
                });
            }
            let proxy =
                (!download.direct_attempt(attempt, attempts)).then(|| youtube::session(&base));
            if proxy.is_none() && !youtube::cooldown_left().is_zero() {
                continue;
            }
            let route = proxy.as_deref().map_or(Route::Direct, Route::Proxy);
            match fetch_through(
                app,
                &url,
                dest,
                on_percent.clone(),
                stop.clone(),
                route,
                download,
            )
            .await
            {
                Ok(()) => {
                    if proxy.is_none() {
                        youtube::straight_answered();
                    }
                    return Ok(());
                }
                Err(error) if sign_in && restricted(&error) => {
                    match fetch_through(
                        app,
                        &url,
                        dest,
                        on_percent.clone(),
                        stop.clone(),
                        Route::SignedIn,
                        download,
                    )
                    .await
                    {
                        Err(error) if youtube::download_retryable(&error) => {
                            last = error;
                            all_refused = false;
                            break;
                        }
                        result => return result,
                    }
                }
                Err(error) => {
                    last = crate::links::scrubbed(&error);
                    if youtube::gone(&last) || last == super::jobs::STOPPED {
                        return Err(last);
                    }
                    retryable &= youtube::download_retryable(&last);
                    if !youtube::refused(&last) {
                        all_refused = false;
                    } else if proxy.is_none() {
                        youtube::turned_away_by(&last);
                    }
                }
            }
        }
        if sign_in
            && all_refused
            && !signed_in_tried
            && bot_check(&last)
            && self::sign_in(app).await.is_ok()
        {
            signed_in_tried = true;
            let route = Route::SignedIn;
            match fetch_through(
                app,
                &url,
                dest,
                on_percent.clone(),
                stop.clone(),
                route,
                download,
            )
            .await
            {
                Ok(()) => {
                    crate::diag::info(
                        "youtube",
                        &format!("{id}: every route met YouTube's bot check; it came in with Chrome's sign-in"),
                    );
                    return Ok(());
                }
                Err(error) => {
                    let said = crate::links::scrubbed(&error);
                    crate::diag::warn(
                        "youtube",
                        &format!("{id}: Chrome's sign-in didn't get it either: {said}"),
                    );
                    if said == super::jobs::STOPPED {
                        return Err(said);
                    }
                }
            }
        }
        if !retryable || !waits || download == Download::Sound {
            break;
        }
        let Some(wait) = retry
            .get_or_insert_with(youtube::Retry::new)
            .next(youtube::cooldown_left(), !base.is_empty())
        else {
            break;
        };
        let until = crate::files::now_ms().saturating_add(wait);
        let _parked = app.ideas.downloads.park(until);
        let at = youtube::retry_at(until);
        crate::diag::warn(
            "youtube",
            &format!("{id}: YouTube couldn't be downloaded just now. Trying again at {at}"),
        );
        pause(wait, stop.as_deref()).await?;
    }
    Err(if sign_in {
        youtube::with_way_in(app.store.home(), last).await
    } else {
        last
    })
}

/// `fetch_video` for any link yt-dlp reads (a post's video: the caller checks it's one), unchecked.
pub async fn fetch_with_ytdlp(
    app: &App,
    url: &str,
    dest: &Path,
    on_percent: Option<Arc<dyn Fn(u32) + Send + Sync>>,
    stop: Option<Arc<AtomicBool>>,
) -> Result<(), String> {
    let _writer = app.ideas.downloads.gate(dest).lock_owned().await;
    fetch_through(
        app,
        url,
        dest,
        on_percent,
        stop,
        Route::Direct,
        Download::Video,
    )
    .await
}

enum Route<'a> {
    Direct,
    Proxy(&'a str),
    SignedIn,
}

async fn fetch_through(
    app: &App,
    url: &str,
    dest: &Path,
    on_percent: Option<Arc<dyn Fn(u32) + Send + Sync>>,
    stop: Option<Arc<AtomicBool>>,
    route: Route<'_>,
    download: Download,
) -> Result<(), String> {
    if tokio::fs::metadata(dest)
        .await
        .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
    {
        return Ok(());
    }
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| error.to_string())?;
    }
    // A changed source or format must not resume an unrelated partial file.
    use sha2::{Digest, Sha256};
    let proxy = matches!(route, Route::Proxy(_));
    let (format, retries) = if download == Download::Sound {
        ("ba[ext=m4a]/ba/b", if proxy { "1" } else { "5" })
    } else if proxy {
        ("bv*[vcodec^=avc1][height<=720][protocol=https]+ba[ext=m4a][protocol=https]/b[vcodec^=avc1][ext=mp4][height<=720]/bv*[height<=720]+ba/b[height<=720][vcodec!=none]","1")
    } else if video_id(url).is_some() {
        ("bv*[vcodec^=avc1][height<=1080][protocol=https]+ba[ext=m4a][protocol=https]/b[vcodec^=avc1][ext=mp4][height<=1080]/bv*[height<=1080]+ba/b[height<=1080][vcodec!=none]","5")
    } else {
        ("bv*+ba/b", "5")
    };
    let digest = Sha256::digest(format!("{url}\0{format}").as_bytes());
    let partial_extension = if download == Download::Video {
        "mp4"
    } else {
        "media"
    };
    let partial = dest.with_extension(format!("downloading-{digest:x}.{partial_extension}"));
    let _ = tokio::fs::remove_file(&partial).await;
    let mut argv = vec![binary(app).await?.to_string_lossy().into_owned()];
    argv.extend(base_args());
    argv.extend(crate::youtube_auth::runtime_args());
    // Held until yt-dlp has ended: its folder goes with it.
    let mut _cookies = None;
    match route {
        Route::Proxy(proxy) => argv.extend(["--proxy".to_owned(), proxy.to_owned()]),
        Route::SignedIn => {
            let cookies = sign_in(app).await?;
            argv.extend(cookies.args.iter().cloned());
            _cookies = Some(cookies);
        }
        Route::Direct => {}
    }
    let ffmpeg = PathBuf::from(crate::config::tool("ffmpeg"));
    if ffmpeg.is_absolute() {
        argv.extend([
            "--ffmpeg-location".into(),
            ffmpeg.to_string_lossy().into_owned(),
        ]);
    }
    argv.extend([
        "--newline".to_owned(),
        "--progress".to_owned(),
        "--no-mtime".to_owned(),
        "--retries".to_owned(),
        retries.to_owned(),
        "--fragment-retries".to_owned(),
        retries.to_owned(),
        "--socket-timeout".to_owned(),
        "30".to_owned(),
        "-f".to_owned(),
        format.to_owned(),
        "--merge-output-format".to_owned(),
        "mp4".to_owned(),
        "--continue".to_owned(),
        "-o".to_owned(),
        partial.to_string_lossy().into_owned(),
        url.to_owned(),
    ]);
    let mut woke_once = false;
    loop {
        let mut watch = DownloadWatch::default();
        let tried = download_once(
            &argv,
            &partial,
            dest,
            &on_percent,
            stop.as_deref(),
            &mut watch,
        )
        .await;
        if watch.woke
            && !woke_once
            && tried.is_err()
            && !stop.as_deref().is_some_and(|s| s.load(Ordering::Acquire))
        {
            woke_once = true;
            continue;
        }
        return tried;
    }
}

// A long download can report many thousands of fragments. Rereading its
// entire log on each progress tick would make the amount of IO quadratic.
async fn log_tail(path: &Path) -> String {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return String::new();
    };
    let from = file
        .metadata()
        .await
        .map_or(0, |m| m.len().saturating_sub(65536));
    if file.seek(std::io::SeekFrom::Start(from)).await.is_err() {
        return String::new();
    }
    let mut bytes = Vec::new();
    let _ = file.take(65536).read_to_end(&mut bytes).await;
    String::from_utf8_lossy(&bytes).into_owned()
}

async fn download_once(
    argv: &[String],
    partial: &Path,
    dest: &Path,
    on_percent: &Option<Arc<dyn Fn(u32) + Send + Sync>>,
    stop: Option<&AtomicBool>,
    watch: &mut DownloadWatch,
) -> Result<(), String> {
    let mut command =
        crate::process::Group::command(argv).map_err(|error| format!("yt-dlp: {error}"))?;
    let log = partial.with_extension("log");
    let file = tokio::fs::File::create(&log)
        .await
        .map_err(|error| error.to_string())?
        .into_std()
        .await;
    let errors = file.try_clone().map_err(|error| error.to_string())?;
    command.stdout(file).stderr(errors);
    let mut child =
        crate::process::Group::spawn(command).map_err(|error| format!("yt-dlp: {error}"))?;
    let began = crate::files::now_ms();
    let mut shown = 0;

    let ended = loop {
        if stop
            .as_ref()
            .is_some_and(|stop| stop.load(Ordering::Acquire))
        {
            child.kill();
            break Err(super::jobs::STOPPED.to_owned());
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {
                let bytes = tokio::fs::metadata(&log).await.map_or(0, |m| m.len());
                let changed = bytes != watch.bytes;
                if watch.stalled(crate::files::now_ms().saturating_sub(began), bytes) {
                    child.kill();
                    break Err("The download stood still for ten minutes.".to_owned());
                }
                if let Some(report) = on_percent.as_ref().filter(|_| changed) {
                    let said = log_tail(&log).await;
                    let percent = said
                        .lines()
                        .rev()
                        .find_map(|line| {
                            let at = line.find('%')?;
                            line.get(..at)?.rsplit(' ').next()?.parse::<f64>().ok()
                        })
                        .map_or(0, |percent| percent.clamp(0.0, 100.0) as u32);
                    if percent > shown {
                        shown = percent;
                        report(percent);
                    }
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Err(error) => break Err(format!("yt-dlp: {error}")),
        }
    };
    let said = log_tail(&log).await;
    let _ = tokio::fs::remove_file(&log).await;
    let landed = match ended {
        Ok(status)
            if status.success()
                && std::fs::metadata(partial).is_ok_and(|m| m.is_file() && m.len() > 0) =>
        {
            tokio::fs::rename(partial, dest)
                .await
                .map_err(|error| error.to_string())
        }
        Ok(status) if status.success() => Err("yt-dlp did not produce a media file".to_owned()),
        Ok(_) => {
            if let Some(binary) = argv.first() {
                let _ = crate::youtube_auth::after_failure(Path::new(binary), &said);
            }
            let proxy = argv.windows(2).find_map(|pair| match pair {
                [flag, value] if flag == "--proxy" => Some(value.as_str()),
                _ => None,
            });
            Err(youtube::error_line(&said, proxy.unwrap_or("")))
        }
        Err(error) => Err(error),
    };
    if landed.is_err() {
        let _ = tokio::fs::remove_file(partial).await;
    }
    landed
}

/// YouTube sound uses the sparing download routes for research and ideas; `named`: a video an editor named (a style
/// reference), whose sound is fetched with Chrome's sign-in once every route met the bot check, as footage is.
pub async fn fetch_sound(
    app: &App,
    id: &str,
    folder: &Path,
    named: bool,
) -> Result<PathBuf, String> {
    let url = format!("https://www.youtube.com/watch?v={id}");
    let id = video_id(&url)
        .filter(|found| found == id)
        .ok_or("Invalid YouTube video ID.")?;
    // yt-dlp chooses the original audio container and FFmpeg detects it from the bytes.
    let dest = folder.join(format!("{id}.media"));
    fetch(app, &url, &dest, None, None, Download::Sound, named, false).await?;
    Ok(dest)
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    #[test]
    fn footage_tries_direct_twice_before_the_proxy_and_sound_is_sparing() {
        use super::Download;
        let direct = |download: Download, proxies| {
            (0..download.attempts(proxies))
                .map(|attempt| download.direct_attempt(attempt, proxies))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            direct(Download::Video, 3),
            [true, true, false, false, false]
        );
        assert_eq!(direct(Download::Video, 0), [true, true]);
        assert_eq!(direct(Download::Sound, 3), [false, false, false, true]);
    }

    #[test]
    fn ten_minutes_of_silence_excludes_suspension_and_resets_on_progress() {
        let mut watch = DownloadWatch::default();
        for i in 0..=60 {
            assert_eq!(watch.stalled(i * 10_000, 0), i == 60);
        }
        assert!(!watch.stalled(601_000, 50));
        assert!(!watch.woke);
        assert!(!watch.stalled(2_000_000, 50));
        assert!(watch.woke);
        assert_eq!(
            youtube::error_line("ERROR: Private video\nWARNING: HTTP Error 403", ""),
            "Private video"
        );
    }

    #[test]
    fn only_a_bot_check_is_one_for_chromes_sign_in_once_every_route_met_it() {
        assert!(super::bot_check(
            "ERROR: [youtube] hZcmyiGRzl8: Sign in to confirm you’re not a bot. This helps protect our community."
        ));
        for error in [
            "HTTP Error 429: Too Many Requests",
            "HTTP Error 403: Forbidden",
            "Sign in to confirm your age",
            "Requested format is not available",
            "YouTube took too long",
        ] {
            assert!(!super::bot_check(error), "{error}");
        }
    }

    #[test]
    fn temporary_refusals_never_require_chrome_or_block_a_script() {
        for error in [
            "Sign in to confirm you’re not a bot",
            "HTTP Error 429",
            "YouTube took too long",
        ] {
            assert!(!super::restricted(error));
            let (problem, warning) = super::trouble(error.into());
            assert!(problem.is_none() && warning.is_some());
        }
        for error in ["Join this channel", "confirm your age"] {
            assert!(super::restricted(error));
            assert!(super::trouble(error.into()).0.is_some());
        }
        assert!(super::trouble("Private video".into()).0.is_some());
        for v in [
            serde_json::json!({"live":"live","durationSeconds":1}),
            serde_json::json!({"live_status":"is_upcoming"}),
            serde_json::json!({"duration":36001}),
        ] {
            assert!(super::details(&v).problem.is_some());
        }
    }

    use super::*;

    #[test]
    fn a_video_id_is_read_from_each_kind_of_link() {
        for url in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=10",
            "https://youtu.be/dQw4w9WgXcQ",
            "https://m.youtube.com/shorts/dQw4w9WgXcQ",
            "https://www.youtube.com/live/dQw4w9WgXcQ",
        ] {
            assert_eq!(video_id(url).as_deref(), Some("dQw4w9WgXcQ"), "{url}");
        }
        assert_eq!(video_id("https://example.com/watch?v=dQw4w9WgXcQ"), None);
        assert_eq!(video_id("https://youtube.com/watch?v=short"), None);
    }

    #[test]
    fn one_source_however_its_link_is_written() {
        let video = canonical("https://youtu.be/dQw4w9WgXcQ");
        for url in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=10",
            "https://m.youtube.com/shorts/dQw4w9WgXcQ",
            "http://youtube.com/watch?feature=share&v=dQw4w9WgXcQ",
        ] {
            assert_eq!(canonical(url), video, "{url}");
        }
        let folder =
            canonical("https://drive.google.com/drive/folders/1AbCdEfGhIjKlMnOp?usp=sharing");
        for url in [
            "https://drive.google.com/drive/folders/1AbCdEfGhIjKlMnOp",
            "https://drive.google.com/drive/u/0/folders/1AbCdEfGhIjKlMnOp?usp=drive_link",
        ] {
            assert_eq!(canonical(url), folder, "{url}");
        }
        let file = canonical("https://drive.google.com/file/d/1ZyXwVuTsRqPoNmLk/view?usp=sharing");
        assert_eq!(
            canonical("https://drive.google.com/open?id=1ZyXwVuTsRqPoNmLk"),
            file
        );
        assert_eq!(
            canonical("https://drive.google.com/file/d/1ZyXwVuTsRqPoNmLk"),
            file
        );
        assert_ne!(file, folder);
        assert_eq!(
            canonical("https://www.example.com/case/#top"),
            canonical("https://example.com/case")
        );
    }

    #[test]
    fn duplicates_are_dropped_and_said() {
        let given = vec![
            "https://drive.google.com/drive/folders/1AbCdEfGhIjKlMnOp?usp=sharing",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://drive.google.com/drive/folders/1AbCdEfGhIjKlMnOp",
            "https://youtu.be/dQw4w9WgXcQ",
            // Two cases cut from one long video, each at its own start, stay two.
            "https://youtu.be/aaaaaaaaaaa?t=60",
            "https://youtu.be/aaaaaaaaaaa?t=1h2m",
        ];
        let (kept, dropped) = dedupe(given, |one| one);
        assert_eq!(kept.len(), 4, "{kept:?}");
        assert_eq!(dropped.len(), 2);
        assert_eq!(
            dropped[0].kept,
            "https://drive.google.com/drive/folders/1AbCdEfGhIjKlMnOp?usp=sharing"
        );
        assert_eq!(dropped[1].url, "https://youtu.be/dQw4w9WgXcQ");
    }
}
