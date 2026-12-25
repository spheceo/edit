//! The map page's tiles through the relay (relay.ts `forwardTiles`), and
//! Google's map tiles kept on this computer for as long as Google's own
//! answer allows (map_tiles.ts).
//!
//! The page fetches `/v1/3dtiles/…` on Edit's own server; it's passed on to
//! the relay with this Edit's token, so headless Chrome never holds one.
//! Each tile says `cache-control: private, max-age=14400`, and is kept in
//! `<cache>/map-tiles/` as one file (a line of JSON, then the tile's bytes),
//! named by the tile's path and query without the key and the session.
//! Pages asking for the same tile at once wait on the one fetch. A tile is
//! dropped once its max-age has passed, and the least lately used go first
//! past `MOST_BYTES`; nothing is kept where the disk is short.
//!
//! One map session is shared by every map this Edit opens: Google bills a
//! root tileset request, which starts a session good for three hours, so the
//! root's answer is held in memory (never on disk) and handed to every map
//! for two hours.
//!
//! Google counts tiles a minute, for everybody's Edits together, and refuses what's over (#243). So the ones that aren't
//! kept are asked for a little apart (`SPACED`), further apart for a while after a refusal, and one refused so waits
//! with every other until the minute is over (`QUOTA_WAIT`), then is asked again: its map waits with it (`held`, which
//! the page asks after) and draws on. Past `QUOTA_PATIENCE` the refusal goes to the page, its render fails with what it
//! has drawn kept, and the next in line has its place until it's tried again. Every file here is read and written off the async workers.
//! The route itself is the map effect's (S6c); these are its helpers.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use parking_lot::Mutex;
use reqwest::Method;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::OnceCell;

use crate::files::now_ms;
use crate::relay::{auth_headers, Relay, UNREACHABLE};
use crate::{diag, service};

/// At most this much is kept: a place's tiles are some tens of MB.
pub const MOST_BYTES: u64 = 512 * 1024 * 1024;
/// No tile is kept longer than this, whatever it says.
const LONGEST_S: u64 = 24 * 60 * 60;
/// The tileset's root, held in memory as the shared session.
const ROOT: &str = "/v1/3dtiles/root.json";
pub const SHARED_SESSION_MS: u64 = 2 * 60 * 60_000;
/// Free space a kept tile must leave on its disk (storage.ts `cacheFloor`).
const CACHE_FLOOR_BYTES: u64 = 15_000_000_000;

/// Tiles asked of Google are this far apart: 6,000 a minute, where one map opening asked for them all at once.
const SPACED: Duration = Duration::from_millis(10);
/// And this far for `CAREFUL` after Google said they were too many.
const SPACED_CAREFUL: Duration = Duration::from_millis(40);
const CAREFUL: Duration = Duration::from_secs(10 * 60);
/// How long every tile waits once Google says the minute's are used up, and the longest one waits so in all: under what
/// a map's frame is given (render.rs `MAP_FRAME`).
const QUOTA_WAIT: Duration = Duration::from_secs(20);
const QUOTA_PATIENCE: Duration = Duration::from_secs(100);

/// When the next tile may be asked of Google.
#[derive(Default)]
struct Pace {
    next: Option<Instant>,
    /// No tile is asked for until then.
    held: Option<Instant>,
    refused: Option<Instant>,
}

impl Pace {
    /// How long from `now` this tile waits for its turn. It's asked again after the wait when others were refused in it.
    fn turn(&mut self, now: Instant) -> Duration {
        let careful = self.refused.is_some_and(|at| now < at + CAREFUL);
        let from = [Some(now), self.next, self.held]
            .into_iter()
            .flatten()
            .max()
            .unwrap_or(now);
        self.next = Some(from + if careful { SPACED_CAREFUL } else { SPACED });
        from - now
    }

    fn refused(&mut self, now: Instant) {
        self.refused = Some(now);
        if self.held.is_none_or(|until| until <= now) {
            self.held = Some(now + QUOTA_WAIT);
            // The turns given out before belong to the hold: they start again from its end.
            self.next = None;
        }
    }

    fn held(&self, now: Instant) -> Option<Duration> {
        self.held
            .and_then(|until| until.checked_duration_since(now))
            .filter(|left| !left.is_zero())
    }
}

/// Whether Google says a minute's tiles are used up: not the relay's own refusal, nor a day's allowance.
fn over_the_minute(got: &Fetched) -> bool {
    if got.status != 429 {
        return false;
    }
    let said = String::from_utf8_lossy(&got.body);
    serde_json::from_slice::<Value>(&got.body)
        .is_ok_and(|value| value.pointer("/error/message").is_some() || value.is_array())
        && !said.contains("per day")
}

/// A tile fetch's bounded retries: three tries end within about 25 s, inside the map page's 30 s stall.
#[derive(Clone, Copy, Debug)]
pub struct TileRetry {
    pub tries: u32,
    pub timeout: Duration,
    pub backoff: Duration,
}

impl Default for TileRetry {
    fn default() -> Self {
        Self {
            tries: 3,
            timeout: Duration::from_secs(8),
            backoff: Duration::from_millis(400),
        }
    }
}

/// A kept tile still good.
#[derive(Clone, Debug)]
pub struct Tile {
    pub body: Vec<u8>,
    pub kind: String,
    pub etag: Option<String>,
    /// Seconds it's good for still.
    pub left: u64,
}

#[derive(Clone)]
struct Fetched {
    status: u16,
    headers: reqwest::header::HeaderMap,
    body: Vec<u8>,
}

struct Shared {
    body: Vec<u8>,
    kind: String,
    session: Option<String>,
    at: u64,
}

/// A tile being fetched: every ask for it waits on the one fetch.
type Coming = Arc<OnceCell<Result<Fetched, String>>>;

/// The relay's map state: the shared root session, the tiles being fetched, and what each folder holds.
#[derive(Default)]
pub struct Tiles {
    shared: Mutex<Option<Shared>>,
    asking_root: tokio::sync::Mutex<()>,
    coming: Mutex<HashMap<String, Coming>>,
    sizes: Mutex<HashMap<PathBuf, u64>>,
    pub retry: Mutex<TileRetry>,
    pace: Mutex<Pace>,
    /// The free space kept on the disk (`CACHE_FLOOR_BYTES` when unset; tests set it).
    floor: Option<u64>,
}

impl Tiles {
    /// Forgets the shared map session (tests).
    pub fn forget_session(&self) {
        *self.shared.lock() = None;
    }

    /// How long tiles wait still for Google's quota: a map that gets none meanwhile isn't stuck.
    pub fn held(&self) -> Option<Duration> {
        self.pace.lock().held(Instant::now())
    }
}

/// The seconds a tile may be kept (its `max-age`), or `None` when it may not be (none, no-store, no-cache).
pub fn max_age_of(cache_control: Option<&str>) -> Option<u64> {
    let said = cache_control?.to_ascii_lowercase();
    let parts: Vec<&str> = said.split(',').map(str::trim).collect();
    if parts
        .iter()
        .any(|part| part.starts_with("no-store") || part.starts_with("no-cache"))
    {
        return None;
    }
    let age = parts
        .iter()
        .find_map(|part| part.strip_prefix("max-age="))
        .and_then(|digits| {
            let digits: String = digits.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u64>().ok()
        })?;
    let seconds = age.min(LONGEST_S);
    (seconds > 0).then_some(seconds)
}

/// The file a tile is kept in: its path and query, less what changes from one asking to the next.
pub fn name_of(path: &str, query: &str) -> String {
    let mut params: Vec<(String, String)> = url_pairs(query)
        .into_iter()
        .filter(|(key, _)| key != "key" && key != "session")
        .collect();
    params.sort_by(|a, b| a.0.cmp(&b.0));
    let mut encoded = reqwest::Url::parse("http://tiles/").ok();
    let joined = encoded.as_mut().map_or_else(String::new, |url| {
        url.query_pairs_mut().extend_pairs(params.iter());
        url.query().unwrap_or_default().to_owned()
    });
    let digest = Sha256::digest(format!("{path}?{joined}").as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn url_pairs(query: &str) -> Vec<(String, String)> {
    reqwest::Url::parse(&format!("http://tiles/?{query}"))
        .map(|url| url.query_pairs().into_owned().collect())
        .unwrap_or_default()
}

/// Where a home keeps its tiles.
pub fn folder_of(cache: &Path) -> PathBuf {
    cache.join("map-tiles")
}

fn modified_ms(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |at| u64::try_from(at.as_millis()).unwrap_or(0))
}

fn set_used(path: &Path, at_ms: u64) {
    let at = UNIX_EPOCH + Duration::from_millis(at_ms);
    if let Ok(file) = std::fs::File::options().write(true).open(path) {
        let _ = file.set_modified(at);
    }
}

/// Free bytes on `dir`'s disk (its nearest folder that's there); `None` when it can't be told.
fn free_bytes(dir: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let mut at = Some(dir);
        while let Some(here) = at {
            let Ok(path) = std::ffi::CString::new(here.as_os_str().as_bytes()) else {
                return None;
            };
            let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
            // SAFETY: `path` is a valid C string and `stats` is written by statvfs before it's read.
            if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } == 0 {
                // SAFETY: statvfs answered 0, so it filled `stats`.
                let stats = unsafe { stats.assume_init() };
                #[allow(clippy::useless_conversion)]
                return Some(u64::from(stats.f_bavail).saturating_mul(u64::from(stats.f_frsize)));
            }
            at = here.parent();
        }
        None
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        None
    }
}

/// A kept tile still good, else `None` (one past its time removed). Blocking: run it off the async workers.
pub fn read(dir: &Path, path: &str, query: &str, now: u64) -> Option<Tile> {
    let file = dir.join(name_of(path, query));
    let bytes = std::fs::read(&file).ok()?;
    let end = bytes.iter().position(|byte| *byte == b'\n');
    let head = end
        .and_then(|end| bytes.get(..end))
        .and_then(|head| serde_json::from_slice::<Value>(head).ok())
        .unwrap_or(Value::Null);
    let expires = head.get("expires").and_then(Value::as_u64).unwrap_or(0);
    let Some(end) = end.filter(|_| expires > now) else {
        let _ = std::fs::remove_file(&file);
        return None;
    };
    set_used(&file, now);
    Some(Tile {
        body: bytes.get(end + 1..).map(<[u8]>::to_vec).unwrap_or_default(),
        kind: head
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("application/octet-stream")
            .to_owned(),
        etag: head.get("etag").and_then(Value::as_str).map(str::to_owned),
        left: ((expires - now) / 1000).max(1),
    })
}

/// Keeps a tile Google answered (200) for as long as its cache-control says, where the disk has room. Blocking.
pub fn keep(
    tiles: &Tiles,
    dir: &Path,
    path: &str,
    query: &str,
    headers: &reqwest::header::HeaderMap,
    body: &[u8],
    now: u64,
) {
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let Some(age) = max_age_of(header("cache-control")) else {
        return;
    };
    if body.is_empty() {
        return;
    }
    let length = u64::try_from(body.len()).unwrap_or(u64::MAX);
    let floor = tiles.floor.unwrap_or(CACHE_FLOOR_BYTES);
    if free_bytes(dir).is_some_and(|free| free < floor.saturating_add(length)) {
        return;
    }
    let kept = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let used = size_of(tiles, dir, now);
        let head = format!(
            "{}\n",
            json!({
                "type": header("content-type").unwrap_or("application/octet-stream"),
                "etag": header("etag"),
                "expires": now + age * 1000,
            })
        );
        let file = dir.join(name_of(path, query));
        let before = std::fs::metadata(&file).map_or(0, |meta| meta.len());
        let temp = dir.join(format!(
            "{}.{}.{}.partial",
            name_of(path, query),
            std::process::id(),
            crate::files::next_file_id()
        ));
        let mut bytes = head.into_bytes();
        let head_len = u64::try_from(bytes.len()).unwrap_or(0);
        bytes.extend_from_slice(body);
        std::fs::write(&temp, &bytes)?;
        set_used(&temp, now);
        std::fs::rename(&temp, &file)?;
        let total = {
            let mut sizes = tiles.sizes.lock();
            let size = sizes.entry(dir.to_path_buf()).or_insert(used);
            *size = size.saturating_sub(before) + head_len + length;
            *size
        };
        if total > MOST_BYTES {
            trim(tiles, dir, now, MOST_BYTES / 10 * 8);
        }
        Ok(())
    })();
    if let Err(error) = kept {
        diag::warn("maps", &format!("couldn't keep a map tile: {error}"));
    }
}

/// What the folder holds, worked out once (past-time tiles and pieces of writes cut short removed on the way).
fn size_of(tiles: &Tiles, dir: &Path, now: u64) -> u64 {
    if let Some(known) = tiles.sizes.lock().get(dir) {
        return *known;
    }
    trim(tiles, dir, now, MOST_BYTES);
    tiles.sizes.lock().get(dir).copied().unwrap_or(0)
}

/// Removes tiles past their time, writes cut short, then the least lately used until no more than `most` is kept.
fn trim(tiles: &Tiles, dir: &Path, now: u64, most: u64) {
    let Ok(names) = std::fs::read_dir(dir) else {
        tiles.sizes.lock().insert(dir.to_path_buf(), 0);
        return;
    };
    let mut files: Vec<(PathBuf, u64, u64)> = Vec::new();
    for entry in names.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let used = modified_ms(&meta);
        let partial = path
            .extension()
            .is_some_and(|extension| extension == "partial");
        let age = now.saturating_sub(used);
        if (partial && age > 60 * 60_000) || age > LONGEST_S * 1000 {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        if !partial {
            files.push((path, meta.len(), used));
        }
    }
    let mut total: u64 = files.iter().map(|(_, size, _)| size).sum();
    files.sort_by_key(|(_, _, used)| *used);
    for (path, size, _) in files {
        if total <= most {
            break;
        }
        let _ = std::fs::remove_file(&path);
        total = total.saturating_sub(size);
    }
    tiles.sizes.lock().insert(dir.to_path_buf(), total);
}

/// Forgets what it knew of every folder's size (tests).
pub fn forget_sizes(tiles: &Tiles) {
    tiles.sizes.lock().clear();
}

/// Whether a tile answer is a moment's trouble worth trying again (never a refusal, a missing tile, or the quota).
fn retry_tile_status(status: u16) -> bool {
    status == 408 || status == 425 || status >= 500
}

fn origin_of(headers: &HeaderMap) -> Option<HeaderValue> {
    headers.get("origin").cloned()
}

fn unreachable(origin: Option<HeaderValue>, error: &str) -> Response {
    let mut response = Response::new(Body::from(
        json!({ "error": format!("{UNREACHABLE}: {error}") }).to_string(),
    ));
    *response.status_mut() = StatusCode::BAD_GATEWAY;
    response
        .headers_mut()
        .insert("content-type", HeaderValue::from_static("application/json"));
    if let Some(origin) = origin {
        response
            .headers_mut()
            .insert("access-control-allow-origin", origin);
    }
    response
}

/// One tile from the relay, with the sign-in's token, retried a bounded few times.
async fn ask_tile(relay: &Relay, path: &str, query: &str, accept: &str) -> Result<Fetched, String> {
    let used = relay.token().await;
    let retry = *relay.tiles.retry.lock();
    let tries = retry.tries.max(1);
    let url = if query.is_empty() {
        format!("{}{path}", relay.url())
    } else {
        format!("{}{path}?{query}", relay.url())
    };
    let mut last = String::new();
    for attempt in 0..tries {
        if attempt > 0 {
            tokio::time::sleep(retry.backoff * 2_u32.saturating_pow(attempt - 1)).await;
        }
        let mut headers = auth_headers(used.as_deref())?;
        if let Ok(accept) = reqwest::header::HeaderValue::from_str(accept) {
            headers.insert("accept", accept);
        }
        match service::request(
            &relay.http(),
            crate::relay::SERVICE,
            Method::GET,
            &url,
            headers,
            None,
            retry.timeout,
        )
        .await
        {
            Ok(answer) => {
                relay.note_answered();
                if !retry_tile_status(answer.status) || attempt + 1 >= tries {
                    return Ok(Fetched {
                        status: answer.status,
                        headers: answer.headers,
                        body: answer.body,
                    });
                }
                last = format!("the relay answered {}", answer.status);
            }
            Err(error) => {
                let said = error
                    .message()
                    .strip_prefix("could not reach Edit's relay: ")
                    .unwrap_or(error.message())
                    .to_owned();
                relay.note_unreachable(&format!("{UNREACHABLE}: {said}"));
                last = said;
            }
        }
    }
    Err(last)
}

/// `ask_tile` in its turn, waiting out a minute whose tiles are used up.
async fn ask_in_turn(
    relay: &Relay,
    path: &str,
    query: &str,
    accept: &str,
) -> Result<Fetched, String> {
    let started = Instant::now();
    loop {
        let wait = relay.tiles.pace.lock().turn(Instant::now());
        tokio::time::sleep(wait).await;
        if relay.tiles.held().is_some() {
            if started.elapsed() < QUOTA_PATIENCE {
                continue;
            }
            return Err("Google's map quota is used up for now".to_owned());
        }
        let got = ask_tile(relay, path, query, accept).await?;
        if !over_the_minute(&got) {
            return Ok(got);
        }
        let new = relay.tiles.held().is_none();
        relay.tiles.pace.lock().refused(Instant::now());
        if new {
            diag::warn(
                "maps",
                &format!(
                    "Google's map tiles for this minute are used up: every map waits {} s and goes on",
                    QUOTA_WAIT.as_secs()
                ),
            );
        }
        if started.elapsed() + QUOTA_WAIT > QUOTA_PATIENCE {
            return Ok(got);
        }
    }
}

/// A tile's answer passed on to the page, its headers Google's.
fn tile_answer(relay: &Relay, origin: Option<HeaderValue>, query: &str, got: Fetched) -> Response {
    let mut response = Response::new(Body::from(got.body));
    *response.status_mut() = StatusCode::from_u16(got.status).unwrap_or(StatusCode::BAD_GATEWAY);
    for name in ["content-type", "cache-control", "etag"] {
        if let Some(value) = got
            .headers
            .get(name)
            .and_then(|value| HeaderValue::from_bytes(value.as_bytes()).ok())
        {
            response.headers_mut().insert(name, value);
        }
    }
    if let Some(origin) = origin {
        response
            .headers_mut()
            .insert("access-control-allow-origin", origin);
    }
    // Refused under the shared session (Google ended it early): the next map opens a new one.
    if matches!(got.status, 400 | 401 | 403 | 410) {
        let session = url_pairs(query)
            .into_iter()
            .find(|(key, _)| key == "session")
            .map(|(_, value)| value);
        let mut shared = relay.tiles.shared.lock();
        if session.is_some() && shared.as_ref().is_some_and(|held| held.session == session) {
            *shared = None;
        }
    }
    response
}

/// The tileset's root: the shared session while it's good, else asked once for every map opening at once.
async fn shared_root(relay: &Relay, origin: Option<HeaderValue>, query: &str) -> Response {
    let answer = |status: u16, kind: &str, body: Vec<u8>| {
        let mut response = Response::new(Body::from(body));
        *response.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
        if let Ok(kind) = HeaderValue::from_str(kind) {
            response.headers_mut().insert("content-type", kind);
        }
        response
            .headers_mut()
            .insert("cache-control", HeaderValue::from_static("no-store"));
        if let Some(origin) = origin.clone() {
            response
                .headers_mut()
                .insert("access-control-allow-origin", origin);
        }
        response
    };
    let held = |relay: &Relay| {
        relay.tiles.shared.lock().as_ref().and_then(|shared| {
            (now_ms().saturating_sub(shared.at) < SHARED_SESSION_MS)
                .then(|| (shared.kind.clone(), shared.body.clone()))
        })
    };
    if let Some((kind, body)) = held(relay) {
        return answer(200, &kind, body);
    }
    let _asking = relay.tiles.asking_root.lock().await;
    // Another map asked while this one waited.
    if let Some((kind, body)) = held(relay) {
        return answer(200, &kind, body);
    }
    let url = if query.is_empty() {
        format!("{}{ROOT}", relay.url())
    } else {
        format!("{}{ROOT}?{query}", relay.url())
    };
    let mut headers = match relay.signed_headers().await {
        Ok(headers) => headers,
        Err(error) => return unreachable(origin, &error),
    };
    headers.insert(
        "accept",
        reqwest::header::HeaderValue::from_static("application/json"),
    );
    let got = service::request(
        &relay.http(),
        crate::relay::SERVICE,
        Method::GET,
        &url,
        headers,
        None,
        Duration::from_secs(60),
    )
    .await;
    let got = match got {
        Ok(got) => {
            relay.note_answered();
            got
        }
        Err(error) => {
            let said = error
                .message()
                .strip_prefix("could not reach Edit's relay: ")
                .unwrap_or(error.message())
                .to_owned();
            relay.note_unreachable(&format!("{UNREACHABLE}: {said}"));
            return unreachable(origin, &said);
        }
    };
    let kind = got
        .header("content-type")
        .unwrap_or("application/json")
        .to_owned();
    // A refusal (today's maps used up, signed out) is passed on as it is, and asked again next time.
    if got.status == 200 {
        let text = String::from_utf8_lossy(&got.body);
        let session = text
            .find("session=")
            .and_then(|at| text.get(at + "session=".len()..))
            .map(|rest| {
                rest.chars()
                    .take_while(|char| !matches!(char, '&' | '"' | '\\'))
                    .collect::<String>()
            })
            .filter(|session| !session.is_empty());
        *relay.tiles.shared.lock() = Some(Shared {
            body: got.body.clone(),
            kind: kind.clone(),
            session,
            at: now_ms(),
        });
    }
    answer(got.status, &kind, got.body)
}

/// The map page's tiles (`GET /v1/3dtiles/…`), passed on to the relay with this Edit's token. With `kept_in`, each
/// tile is kept there as long as Google's answer allows and answered from it while good.
pub async fn forward_tiles(
    relay: &Arc<Relay>,
    asked: &HeaderMap,
    path: &str,
    query: &str,
    kept_in: Option<PathBuf>,
) -> Response {
    let origin = origin_of(asked);
    if path == ROOT {
        return shared_root(relay, origin, query).await;
    }
    let accept = asked
        .get("accept")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("*/*")
        .to_owned();
    let Some(dir) = kept_in else {
        return match ask_in_turn(relay, path, query, &accept).await {
            Ok(got) => tile_answer(relay, origin, query, got),
            Err(error) => unreachable(origin, &error),
        };
    };
    let (reading, from, asking) = (dir.clone(), path.to_owned(), query.to_owned());
    let kept = tokio::task::spawn_blocking(move || read(&reading, &from, &asking, now_ms()))
        .await
        .ok()
        .flatten();
    if let Some(kept) = kept {
        let mut response = Response::new(Body::from(kept.body));
        if let Ok(kind) = HeaderValue::from_str(&kept.kind) {
            response.headers_mut().insert("content-type", kind);
        }
        if let Ok(control) = HeaderValue::from_str(&format!("private, max-age={}", kept.left)) {
            response.headers_mut().insert("cache-control", control);
        }
        if let Some(etag) = kept.etag.and_then(|etag| HeaderValue::from_str(&etag).ok()) {
            response.headers_mut().insert("etag", etag);
        }
        if let Some(origin) = origin {
            response
                .headers_mut()
                .insert("access-control-allow-origin", origin);
        }
        return response;
    }
    let name = dir.join(name_of(path, query)).display().to_string();
    let cell = Arc::clone(
        relay
            .tiles
            .coming
            .lock()
            .entry(name.clone())
            .or_insert_with(|| Arc::new(OnceCell::new())),
    );
    let got = cell
        .get_or_init(|| async {
            let got = ask_in_turn(relay, path, query, &accept).await?;
            // Kept before the asking ends, so a page asking again meanwhile waits on this rather than fetching again.
            if got.status == 200 {
                let relay = Arc::clone(relay);
                let (dir, path, query, kept) =
                    (dir.clone(), path.to_owned(), query.to_owned(), got.clone());
                let _ = tokio::task::spawn_blocking(move || {
                    keep(
                        &relay.tiles,
                        &dir,
                        &path,
                        &query,
                        &kept.headers,
                        &kept.body,
                        now_ms(),
                    );
                })
                .await;
            }
            Ok(got)
        })
        .await
        .clone();
    relay.tiles.coming.lock().remove(&name);
    match got {
        Ok(got) => tile_answer(relay, origin, query, got),
        Err(error) => unreachable(origin, &error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_transient_tile_statuses_retry_and_quota_refusals_do_not() {
        for code in [408, 425, 500, 502, 503, 504] {
            assert!(retry_tile_status(code));
        }
        for code in [200, 400, 401, 403, 404, 429] {
            assert!(!retry_tile_status(code));
        }
    }

    #[test]
    fn tiles_wait_out_a_minute_that_is_used_up_and_then_go_slower() {
        let mut pace = Pace::default();
        let now = Instant::now();
        assert_eq!(pace.turn(now), Duration::ZERO);
        assert_eq!(pace.turn(now), SPACED);
        assert_eq!(pace.turn(now), SPACED * 2);
        assert_eq!(pace.held(now), None);
        pace.refused(now);
        // The others of the same burst are refused too: one wait, not one after another.
        let later = now + Duration::from_secs(1);
        pace.refused(later);
        assert_eq!(pace.held(later), Some(QUOTA_WAIT - Duration::from_secs(1)));
        assert_eq!(pace.turn(later), QUOTA_WAIT - Duration::from_secs(1));
        assert_eq!(
            pace.turn(later),
            QUOTA_WAIT - Duration::from_secs(1) + SPACED_CAREFUL
        );
        let over = now + QUOTA_WAIT + CAREFUL + Duration::from_secs(5);
        assert_eq!(pace.held(over), None);
        assert_eq!(pace.turn(over), Duration::ZERO);
        assert_eq!(pace.turn(over), SPACED);
    }

    #[test]
    fn only_googles_minute_is_waited_out() {
        let said = |status: u16, body: &str| Fetched {
            status,
            headers: reqwest::header::HeaderMap::new(),
            body: body.as_bytes().to_vec(),
        };
        let google = r#"{"error":{"code":429,"message":"Quota exceeded for quota metric '3D Tiles renderer uncharged requests' and limit '... per minute'","status":"RESOURCE_EXHAUSTED"}}"#;
        assert!(over_the_minute(&said(429, google)));
        assert!(!over_the_minute(&said(
            429,
            &google.replace("per minute", "per day")
        )));
        assert!(!over_the_minute(&said(
            429,
            r#"{"error":"Today's maps are used up"}"#
        )));
        assert!(!over_the_minute(&said(403, google)));
    }

    #[test]
    fn max_age_is_read_from_cache_control() {
        assert_eq!(max_age_of(Some("private, max-age=14400")), Some(14_400));
        assert_eq!(max_age_of(Some("max-age=999999")), Some(LONGEST_S));
        assert_eq!(max_age_of(Some("no-store, max-age=10")), None);
        assert_eq!(max_age_of(Some("max-age=0")), None);
        assert_eq!(max_age_of(None), None);
    }

    #[test]
    fn names_leave_out_the_key_and_the_session() {
        assert_eq!(
            name_of("/v1/3dtiles/a.glb", "session=1&key=k&b=2&a=1"),
            name_of("/v1/3dtiles/a.glb", "a=1&b=2&session=9")
        );
        assert_ne!(
            name_of("/v1/3dtiles/a.glb", "a=1"),
            name_of("/v1/3dtiles/b.glb", "a=1")
        );
    }

    #[test]
    fn tiles_are_kept_read_and_expire() {
        let dir = std::env::temp_dir().join(format!("edit-tiles-{}", crate::files::next_file_id()));
        // Whatever this disk has free: the floor is the cache's rule, not this test's.
        let tiles = Tiles {
            floor: Some(0),
            ..Tiles::default()
        };
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "cache-control",
            reqwest::header::HeaderValue::from_static("max-age=60"),
        );
        headers.insert(
            "content-type",
            reqwest::header::HeaderValue::from_static("model/gltf-binary"),
        );
        keep(
            &tiles,
            &dir,
            "/v1/3dtiles/x",
            "a=1",
            &headers,
            b"tile",
            1_000,
        );
        let tile = read(&dir, "/v1/3dtiles/x", "a=1&session=s", 2_000).unwrap();
        assert_eq!(tile.body, b"tile");
        assert_eq!(tile.kind, "model/gltf-binary");
        assert_eq!(tile.left, 59);
        assert!(read(&dir, "/v1/3dtiles/x", "a=1", 62_000).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
