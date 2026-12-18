//! YouTube asked as an idea asks it (youtube.ts `ask`, youtube_words.ts with the `idea` use): through the YouTube
//! proxy first, each try from a fresh address (`session`), and straight from this Mac only when YouTube turns the
//! proxy's address away, one ask at a time with a rest between, never for ten minutes once YouTube refused it (Sphe,
//! Nov 10: "we can use the Mac ip but sparingly"). A case's words are its English captions, the best track chosen as
//! youtube_words.ts chooses it, kept in `cache/youtube-captions/<id>/` for every later reader.
//!
//! Managed yt-dlp updates verify the release checksum (youtube_auth.rs).

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::http::Method;
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::team_docs::now;
use crate::team_turn::Stop;
use crate::transcribe::Transcript;
use crate::{diag, re, App};

/// The video id in a YouTube link (watch?v=, youtu.be/, /shorts/, /live/, /embed/), else None.
pub fn video_id(url: &str) -> Option<String> {
    let url = url.trim();
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = authority
        .rsplit('@')
        .next()
        .unwrap_or(authority)
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let host = host
        .strip_prefix("www.")
        .or_else(|| host.strip_prefix("m."))
        .or_else(|| host.strip_prefix("music."))
        .unwrap_or(&host);
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let path = path.split('#').next().unwrap_or("");
    let query = query.split('#').next().unwrap_or("");
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let id = match host {
        "youtu.be" => path.split('/').next().map(str::to_owned),
        "youtube.com" | "youtube-nocookie.com" => match parts.first().copied() {
            Some("watch") => query
                .split('&')
                .find_map(|pair| pair.strip_prefix("v="))
                .map(str::to_owned),
            Some("shorts" | "live" | "embed" | "v") => parts.get(1).map(|one| (*one).to_owned()),
            _ => None,
        },
        _ => None,
    }?;
    (id.len() == 11
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'))
    .then_some(id)
}

/// The proxy's address from the relay, kept ten minutes ("" when there's none).
static PROXY: LazyLock<Mutex<Option<(i64, String)>>> = LazyLock::new(Default::default);
/// When YouTube last refused this machine's own address.
static STRAIGHT_REFUSED: LazyLock<Mutex<i64>> = LazyLock::new(|| Mutex::new(i64::MIN / 2));
/// Sparing straight asks go one at a time across Edit, a rest between them.
static STRAIGHT_LINE: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(Default::default);

const TURNED_AWAY_MS: i64 = 10 * 60_000;
const SPARING_REST_MS: u64 = 10_000;
pub const PROXY_TRIES: usize = 3;

/// One writer per destination, even when two imports ask for the same file.
#[derive(Default)]
pub(crate) struct Downloads {
    writing: Mutex<std::collections::HashMap<PathBuf, std::sync::Weak<tokio::sync::Mutex<()>>>>,
    waiting: Mutex<std::collections::HashMap<u64, u64>>,
    next: std::sync::atomic::AtomicU64,
}

pub(crate) struct Waiting<'a>(&'a Downloads, u64);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.waiting.lock().remove(&self.1);
    }
}

impl Downloads {
    pub(crate) fn gate(&self, path: &Path) -> Arc<tokio::sync::Mutex<()>> {
        let mut writing = self.writing.lock();
        writing.retain(|_, gate| gate.strong_count() > 0);
        if let Some(gate) = writing.get(path).and_then(std::sync::Weak::upgrade) {
            return gate;
        }
        let gate = Arc::new(tokio::sync::Mutex::new(()));
        writing.insert(path.to_owned(), Arc::downgrade(&gate));
        gate
    }

    pub(crate) fn park(&self, until: u64) -> Waiting<'_> {
        let key = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.waiting.lock().insert(key, until);
        Waiting(self, key)
    }

    pub(crate) fn status(&self) -> Value {
        let waits = self.waiting.lock();
        waits
            .values()
            .min()
            .map_or(Value::Null, |at| json!({"count":waits.len(),"until":at}))
    }
}

pub(crate) fn cooling_down() -> bool {
    now().saturating_sub(*STRAIGHT_REFUSED.lock()) < TURNED_AWAY_MS
}

pub(crate) fn turned_away() {
    *STRAIGHT_REFUSED.lock() = now();
}

/// The YouTube proxy the relay gives signed-in people; "" when there's none. Never logged.
pub async fn proxy_url(app: &App) -> String {
    if let Some((at, url)) = PROXY.lock().clone() {
        if now() - at < 600_000 {
            return url;
        }
    }
    match app
        .relay
        .json(
            Method::GET,
            "/v1/proxy",
            None,
            "the YouTube proxy",
            Duration::from_secs(20),
        )
        .await
    {
        Ok(answer) => {
            let url = answer
                .get("proxyUrl")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            *PROXY.lock() = Some((now(), url.clone()));
            url
        }
        Err(error) => {
            diag::warn(
                "youtube",
                &format!(
                    "asking the relay for the YouTube proxy: {}",
                    error.message()
                ),
            );
            String::new()
        }
    }
}

/// The proxy with an address of its own for one try (DataImpulse holds one exit address a login; a session id in the
/// login is a fresh one). Another proxy is used as it is.
pub fn session(proxy: &str) -> String {
    let Some((scheme, rest)) = proxy.split_once("://") else {
        return proxy.to_owned();
    };
    let Some((login, host)) = rest.rsplit_once('@') else {
        return proxy.to_owned();
    };
    let hostname = host.split([':', '/']).next().unwrap_or("");
    if !hostname.ends_with("dataimpulse.com") {
        return proxy.to_owned();
    }
    let (user, password) = login.split_once(':').unwrap_or((login, ""));
    let user = crate::team_docs::replaced(re!(r"(%3B|;)sessid\.[^;%]*"), user, "");
    let joiner = if user.contains("__") { "%3B" } else { "__" };
    let id = super::types::hex_token(8);
    let password = if password.is_empty() {
        String::new()
    } else {
        format!(":{password}")
    };
    format!("{scheme}://{user}{joiner}sessid.{id}{password}@{host}")
}

/// How a question was asked: through the proxy, or straight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    Proxy,
    Straight,
}

/// What yt-dlp said to one question.
pub struct Asked {
    pub way: Way,
    /// The proxy's address it was asked through ("" straight): a credential, never in a line.
    pub proxy: String,
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
}

/// No way was answered: `gone` when no way could be (taken down, private, signed-in only), else turned away for now.
#[derive(Debug)]
pub struct Unanswered {
    pub message: String,
    pub gone: bool,
}

pub(crate) fn error_line(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let error = lines
        .iter()
        .rev()
        .find(|line| line.trim_start().starts_with("ERROR:"))
        .or_else(|| lines.last())
        .copied()
        .unwrap_or("yt-dlp failed")
        .trim();
    let line = crate::team_docs::replaced(re!(r"^ERROR:\s*"), error, "");
    diag::scrub(&crate::team_docs::replaced(
        re!(r"https?://[^\s@]*@[^\s]*"),
        &line,
        "<proxy>",
    ))
}

/// Whether a failed try ends it: the video itself can't be had, or needs a signed-in YouTube.
pub(crate) fn gone(stderr: &str) -> bool {
    crate::team_docs::matches(
        re!(
            r"(?i)Video unavailable|has been removed|no longer available|copyright|Private video|This video is private|does not exist|terminated|confirm your age|age.restricted|members.only|Join this channel"
        ),
        stderr,
    )
}

pub(crate) fn refused(stderr: &str) -> bool {
    crate::team_docs::matches(
        re!(
            r"(?i)not a bot|HTTP Error 403|HTTP Error 429|Sign in to confirm|page needs to be reloaded"
        ),
        stderr,
    )
}

/// Asks YouTube about `target` with yt-dlp `args`, through the proxy first, then straight (sparing of this machine's
/// address), until `answered` says a try was.
// Dec 18: The Rust port omitted the player challenge runtime and never
// refreshed managed yt-dlp when a question exposed an outdated extractor.
pub async fn ask(
    app: &App,
    target: &str,
    args: &[String],
    answered: impl Fn(&Asked) -> bool,
    stop: Option<&Stop>,
) -> Result<Asked, Unanswered> {
    let url = if target.len() == 11 {
        format!("https://www.youtube.com/watch?v={target}")
    } else {
        target.to_owned()
    };
    let Some(binary) = crate::youtube_auth::download_binary(app.store.home()).await else {
        return Err(Unanswered {
            message: "yt-dlp isn't on this computer".to_owned(),
            gone: false,
        });
    };
    let base = proxy_url(app).await;
    let mut queue: Vec<Way> = Vec::new();
    if !base.is_empty() {
        queue.extend(std::iter::repeat_n(Way::Proxy, PROXY_TRIES));
    }
    if !cooling_down() {
        queue.push(Way::Straight);
    }
    let mut last = if cooling_down() {
        "YouTube turned this computer away a few minutes ago".to_owned()
    } else {
        "the YouTube proxy isn't available".to_owned()
    };
    let mut refreshed = false;
    for (at, way) in queue.iter().enumerate() {
        if stop.is_some_and(Stop::stopped) {
            return Err(Unanswered {
                message: "Stopped.".to_owned(),
                gone: false,
            });
        }
        let proxy = if *way == Way::Proxy {
            session(&base)
        } else {
            String::new()
        };
        let line = if *way == Way::Straight {
            Some(STRAIGHT_LINE.lock().await)
        } else {
            None
        };
        if *way == Way::Straight && cooling_down() {
            last = "YouTube turned this computer away a few minutes ago".to_owned();
            continue;
        }
        let (asked, answered) = loop {
            let mut command = tokio::process::Command::new(&binary);
            if *way == Way::Proxy {
                command.arg("--proxy").arg(&proxy);
            }
            command
                .args(crate::youtube_auth::runtime_args())
                .args(args)
                .arg(&url)
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true);
            let run = tokio::time::timeout(Duration::from_secs(120), command.output());
            let output = match stop {
                Some(stop) => tokio::select! {
                    output = run => output,
                    () = stop.wait() => return Err(Unanswered { message: "Stopped.".to_owned(), gone: false }),
                },
                None => run.await,
            };
            let asked = match output {
                Ok(Ok(output)) => Asked {
                    way: *way,
                    proxy: proxy.clone(),
                    stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                    stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                    code: output.status.code().unwrap_or(-1),
                },
                Ok(Err(error)) => Asked {
                    way: *way,
                    proxy: proxy.clone(),
                    stdout: String::new(),
                    stderr: format!("ERROR: {error}"),
                    code: -1,
                },
                Err(_) => Asked {
                    way: *way,
                    proxy: proxy.clone(),
                    stdout: String::new(),
                    stderr: "ERROR: YouTube took too long to answer and was timed out".to_owned(),
                    code: -1,
                },
            };
            let accepted = answered(&asked);
            if !accepted && !refreshed {
                if let Some(refresh) = crate::youtube_auth::after_failure(&binary, &asked.stderr) {
                    refreshed = true;
                    let result = match stop {
                        Some(stop) => tokio::select! {
                            result = refresh => result,
                            () = stop.wait() => return Err(Unanswered { message: "Stopped.".to_owned(), gone: false }),
                        },
                        None => refresh.await,
                    };
                    if result.unwrap_or(false) {
                        continue;
                    }
                }
            }
            break (asked, accepted);
        };
        if line.is_some() {
            // The next straight ask a rest after this one.
            let rest = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(SPARING_REST_MS)).await;
                drop(line);
            });
            drop(rest);
        }
        if answered {
            if *way == Way::Straight {
                *STRAIGHT_REFUSED.lock() = i64::MIN / 2;
            }
            return Ok(asked);
        }
        last = error_line(&asked.stderr);
        if *way == Way::Straight && refused(&asked.stderr) {
            turned_away();
        }
        if gone(&asked.stderr) {
            return Err(Unanswered {
                message: last,
                gone: true,
            });
        }
        if let Some(next) = queue.get(at + 1) {
            diag::warn(
                "ideas",
                &format!(
                    "{target}: YouTube didn't answer{} ({last}); asking {}",
                    if *way == Way::Proxy {
                        " through the proxy"
                    } else {
                        " straight from this computer"
                    },
                    if *next == Way::Proxy {
                        "through the proxy from another address"
                    } else {
                        "straight"
                    }
                ),
            );
            tokio::time::sleep(Duration::from_millis(1000)).await;
        }
    }
    Err(Unanswered {
        message: last,
        gone: false,
    })
}

// ------------------------------------------------------------------------------------------------------- captions

pub const MODEL: &str = "youtube-captions";

/// No words to be had, saying why; `turned_away`: YouTube turned Edit away for now (it passes).
#[derive(Clone, Debug)]
pub struct NoWords {
    pub message: String,
    pub turned_away: bool,
}

const MS_A_LETTER: f64 = 60.0;
const MS_A_DIGIT: f64 = 250.0;
const SHORTEST_MS: f64 = 60.0;

/// How long `word` takes to say, at most, in ms.
pub fn spoken_ms(word: &str) -> f64 {
    let letters = word.chars().filter(|char| char.is_alphabetic()).count() as f64;
    let digits = word.chars().filter(char::is_ascii_digit).count() as f64;
    (letters * MS_A_LETTER + digits * MS_A_DIGIT).max(SHORTEST_MS)
}

/// An English track's language code: "en", "en-orig", or "en-" and a region; never a translation.
pub fn english(language: &str) -> bool {
    if language.is_empty()
        || !language
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        return false;
    }
    let lower = language.to_lowercase().replace('_', "-");
    if lower == "en" || lower == "en-orig" {
        return true;
    }
    let parts: Vec<&str> = lower.split('-').filter(|part| !part.is_empty()).collect();
    if parts.first() != Some(&"en") {
        return false;
    }
    let rest = parts.get(1..).unwrap_or(&[]);
    !rest.is_empty()
        && rest.iter().all(|part| {
            (2..=4).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_lowercase())
        })
}

fn segments(value: &Value) -> impl Iterator<Item = &Value> {
    value
        .get("events")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|event| {
            event
                .get("segs")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        })
}

/// Whether a track times its words (most of them a segment of their own), not only its lines.
pub fn word_timed(value: &Value) -> bool {
    let mut total = 0;
    let mut timed = 0;
    for segment in segments(value) {
        let text = segment.get("utf8").and_then(Value::as_str).unwrap_or("");
        let count = text.trim_start_matches('>').split_whitespace().count();
        total += count;
        if count == 1 && segment.get("tOffsetMs").is_some_and(Value::is_number) {
            timed += 1;
        }
    }
    total > 0 && timed * 2 >= total
}

/// A json3 track as words, each ">>" opening a turn of its own.
pub fn parse(value: &Value) -> Option<Transcript> {
    let events = value
        .get("events")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let number =
        |value: Option<&Value>| value.and_then(Value::as_f64).filter(|one| one.is_finite());
    let mut said: Vec<(String, f64, bool, Option<f64>)> = Vec::new();
    for (index, event) in events.iter().enumerate() {
        let Some(start) = number(event.get("tStartMs")).filter(|start| *start >= 0.0) else {
            continue;
        };
        let next_event = events
            .iter()
            .skip(index + 1)
            .filter_map(|next| number(next.get("tStartMs")))
            .find(|at| *at > start);
        let duration = number(event.get("dDurationMs"))
            .filter(|duration| *duration > 0.0)
            .map(|duration| start + duration);
        let event_end = match (duration, next_event) {
            (Some(duration), Some(next)) => Some(duration.min(next)),
            (duration, next) => duration.or(next),
        };
        let segs = event
            .get("segs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for (at_index, segment) in segs.iter().enumerate() {
            let raw = segment
                .get("utf8")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let change = segment.get("isSpeakerChange").and_then(Value::as_f64) == Some(1.0)
                || raw.starts_with(">>");
            let text = raw.strip_prefix(">>").unwrap_or(raw).trim();
            let offset = number(segment.get("tOffsetMs")).unwrap_or(0.0);
            if offset < 0.0 {
                continue;
            }
            let at = start + offset;
            let next_offset = segs
                .iter()
                .skip(at_index + 1)
                .filter_map(|next| number(next.get("tOffsetMs")))
                .find(|next| *next > offset);
            let next = next_offset.map(|next| start + next);
            let bound = match (next, event_end) {
                (Some(next), Some(end)) => Some(next.min(end)),
                (next, end) => next.or(end),
            };
            let limit = bound.filter(|bound| *bound > at);
            let pieces: Vec<&str> = text.split_whitespace().collect();
            if pieces.is_empty() {
                if change {
                    said.push((String::new(), at, true, limit));
                }
                continue;
            }
            let total: f64 = pieces.iter().map(|piece| spoken_ms(piece)).sum();
            let span = limit.map_or(total, |limit| limit - at);
            let mut elapsed = 0.0;
            for (index, piece) in pieces.iter().enumerate() {
                said.push((
                    (*piece).to_owned(),
                    at + (elapsed / total) * span,
                    change && index == 0,
                    limit,
                ));
                elapsed += spoken_ms(piece);
            }
        }
    }
    let mut words: Vec<(String, f64, bool, Option<f64>)> = Vec::new();
    let mut carry = false;
    let mut bracket = false;
    for (text, at, change, limit) in said {
        let opens = text.starts_with('[');
        if opens || bracket || text.is_empty() {
            carry |= change;
            bracket = (opens || bracket) && !text.ends_with(']');
            continue;
        }
        words.push((text, at, change || carry, limit));
        carry = false;
    }
    words.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
    let mut turn = 0;
    let mut out = Vec::new();
    for (index, (text, at, change, limit)) in words.iter().enumerate() {
        if *change || index == 0 {
            turn += 1;
        }
        let next = words.get(index + 1).map_or(at + 2_000.0, |next| next.1);
        let end = (at + spoken_ms(text))
            .min(next.max(at + 1.0))
            .min(limit.unwrap_or(f64::INFINITY))
            .max(at + 1.0);
        out.push(json!({ "text": text, "start": at / 1000.0, "end": end / 1000.0, "speaker": format!("caption_turn_{turn}") }));
    }
    Transcript::from_json(&json!({ "model": MODEL, "language": "en", "words": out }))
}

/// The best English track in `folder` (yt-dlp's `captions.<language>.json3`): the original word-timed one, then any
/// word-timed, then manual cues and other line-timed tracks; an automatic translation never. `(timed, words)`.
pub fn select(folder: &Path, info: Option<&Value>) -> Option<(bool, Transcript)> {
    let mut candidates: Vec<((u8, bool, String), bool, Transcript)> = Vec::new();
    for entry in std::fs::read_dir(folder).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(language) = name
            .strip_prefix("captions.")
            .and_then(|rest| rest.strip_suffix(".json3"))
        else {
            continue;
        };
        if !english(language) {
            continue;
        }
        let manual = info
            .and_then(|info| info.pointer(&format!("/subtitles/{language}")))
            .and_then(Value::as_array)
            .is_some_and(|list| !list.is_empty());
        let requested = info
            .and_then(|info| info.pointer(&format!("/requested_subtitles/{language}/url")))
            .and_then(Value::as_str);
        let translated = requested
            .is_some_and(|url| url.split(['?', '&']).any(|part| part.starts_with("tlang=")));
        if translated && !manual {
            continue;
        }
        let Some(value) = std::fs::read(entry.path())
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        else {
            continue;
        };
        let Some(words) = parse(&value).filter(|words| !words.words.is_empty()) else {
            continue;
        };
        let timed = word_timed(&value);
        let rank = if language == "en-orig" && timed {
            0
        } else if timed {
            1
        } else if manual {
            2
        } else {
            3
        };
        candidates.push(((rank, language != "en", language.to_owned()), timed, words));
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    candidates
        .into_iter()
        .next()
        .map(|(_, timed, words)| (timed, words))
}

/// How long "this video has no captions" stands before YouTube is asked again.
const NONE_MS: i64 = 30 * 60_000;

fn kept(path: &Path) -> Option<Transcript> {
    let value: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let found = Transcript::from_json(&value)?;
    (found.model == MODEL && !found.words.is_empty()).then_some(found)
}

/// The video's captions as words (a manual track's cues will do: an idea reads, never cuts), kept for every later
/// reader. None when the video has none; Unanswered when YouTube couldn't be asked.
async fn read(app: &App, id: &str, stop: &Stop) -> Result<Option<Transcript>, Unanswered> {
    let dir = app
        .store
        .home()
        .join("cache")
        .join("youtube-captions")
        .join(id);
    let have = || kept(&dir.join("transcript-v1.json")).or_else(|| kept(&dir.join("cues-v1.json")));
    if let Some(found) = have() {
        return Ok(Some(found));
    }
    let none = dir.join("unavailable.json");
    if let Some(at) = std::fs::read_to_string(&none)
        .ok()
        .and_then(|text| text.trim().parse::<i64>().ok())
    {
        if now() - at < NONE_MS {
            return Ok(None);
        }
    }
    let folder: PathBuf = app
        .store
        .home()
        .join("cache")
        .join("youtube-captions")
        .join(format!(".asking-{id}-{}", super::types::hex_token(8)));
    let _ = std::fs::create_dir_all(&folder);
    let args: Vec<String> = [
        "--skip-download",
        "--no-simulate",
        "--no-playlist",
        "--ignore-errors",
        "--write-subs",
        "--write-auto-subs",
        "--sub-langs",
        "en-orig,en.*",
        "--sub-format",
        "json3",
        "--print",
        "%(.{subtitles,requested_subtitles})j",
        "-o",
    ]
    .iter()
    .map(|one| (*one).to_owned())
    .chain(std::iter::once(
        folder.join("captions").to_string_lossy().into_owned(),
    ))
    .collect();
    let tracks = |folder: &Path| {
        std::fs::read_dir(folder).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|entry| entry.file_name().to_string_lossy().ends_with(".json3"))
        })
    };
    let asked = ask(
        app,
        id,
        &args,
        |tried| {
            tracks(&folder)
                || (tried.code == 0
                    && !tried
                        .stderr
                        .to_lowercase()
                        .contains("unable to download video subtitles"))
        },
        Some(stop),
    )
    .await;
    let asked = match asked {
        Ok(asked) => asked,
        Err(error) => {
            let _ = std::fs::remove_dir_all(&folder);
            return Err(error);
        }
    };
    let info = asked
        .stdout
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<Value>(line).ok());
    let chosen = select(&folder, info.as_ref());
    let _ = std::fs::remove_dir_all(&folder);
    let _ = std::fs::create_dir_all(&dir);
    if let Some((timed, words)) = &chosen {
        let name = if *timed {
            "transcript-v1.json"
        } else {
            "cues-v1.json"
        };
        let _ = crate::files::write_atomic(&dir.join(name), words.serialize().as_bytes());
        diag::info(
            "ideas",
            &format!(
                "{id}: YouTube captions ({}){}",
                if *timed {
                    "word-timed"
                } else {
                    "timed by the line"
                },
                if asked.way == Way::Proxy {
                    ", through the proxy"
                } else {
                    ""
                }
            ),
        );
    }
    if chosen.as_ref().is_none_or(|(timed, _)| !timed) {
        let _ = crate::files::write_atomic(&none, now().to_string().as_bytes());
    }
    Ok(have())
}

// Dec 18: The Rust port stopped at missing English captions. Ideas can
// still use the video's words by hearing its downloaded sound.
pub(super) async fn idea_words(
    app: &Arc<App>,
    id: &str,
    stop: &Stop,
) -> Result<Transcript, NoWords> {
    words_with(app, id, stop, true).await
}

pub async fn words(app: &Arc<App>, id: &str, stop: &Stop) -> Result<Transcript, NoWords> {
    words_with(app, id, stop, false).await
}

async fn words_with(app: &App, id: &str, stop: &Stop, hear: bool) -> Result<Transcript, NoWords> {
    let hook = app.ideas.hooks.lock().words.clone();
    if let Some(hook) = hook {
        return hook(id.to_owned()).await;
    }
    words_or_hear(read(app, id, stop).await, hear, || async {
        let result = tokio::select! {
            result = hear_sound(app, id) => result,
            () = stop.wait() => Err("Stopped.".to_owned()),
        };
        match result {
            Ok(words) => words,
            Err(error) => {
                diag::warn(
                    "ideas",
                    &format!("{id}: hearing it in place of captions: {error}"),
                );
                None
            }
        }
    })
    .await
}

async fn words_or_hear(
    captions: Result<Option<Transcript>, Unanswered>,
    listen: bool,
    hear: impl AsyncFnOnce() -> Option<Transcript>,
) -> Result<Transcript, NoWords> {
    match captions {
        Ok(Some(found)) => Ok(found),
        Ok(None) if listen => hear().await.ok_or_else(|| NoWords {
            message: "This video has no English captions, and nothing was heard in its sound.".to_owned(),
            turned_away: false,
        }),
        Ok(None) => Err(NoWords {
            message: "This video has no English captions.".to_owned(),
            turned_away: false,
        }),
        Err(error) if error.gone => Err(NoWords {
            message: format!("YouTube doesn't give this video ({}).", error.message),
            turned_away: false,
        }),
        Err(_) => Err(NoWords {
            message: "YouTube turned Edit away just now, so the video's words weren't read: try again in a few minutes.".to_owned(),
            turned_away: true,
        }),
    }
}

async fn hear_sound(app: &App, id: &str) -> Result<Option<Transcript>, String> {
    let folder = app.store.home().join("cache/youtube-captions").join(id);
    let target = folder.join("heard-v1.json");
    let _writer = app.ideas.downloads.gate(&target).lock_owned().await;
    let kept = || Transcript::read(&target).filter(|found| !found.words.is_empty());
    if let Some(words) = kept() {
        return Ok(Some(words));
    }
    tokio::fs::create_dir_all(&folder)
        .await
        .map_err(|error| error.to_string())?;
    let sound = tempfile::tempdir_in(&folder).map_err(|error| error.to_string())?;
    let path = crate::script::sources::fetch_sound(app, id, sound.path()).await?;
    use crate::script::speech;
    let audio = path.clone();
    let apple_length = tokio::task::spawn_blocking(move || {
        speech::helper()?;
        let duration = edit_engine::probe::info(&audio)
            .ok()
            .and_then(|info| info.format.duration)
            .unwrap_or_default();
        Some(duration * 1000.)
    })
    .await
    .map_err(|error| error.to_string())?;
    if let Some(length_ms) = apple_length {
        speech::hear(&path, &target, length_ms, None).await?;
    } else {
        crate::transcribe::transcribe_file(app, &path.to_string_lossy(), &target, &[], false)
            .await
            .map_err(|error| error.message().to_owned())?;
    }
    Ok(kept())
}

/// Scripts cut at individual words. Line-timed cues are useful only for reading.
pub(crate) async fn timed_words(app: &App, id: &str) -> Option<Transcript> {
    let stop = Stop::default();
    read(app, id, &stop).await.ok()??;
    kept(
        &app.store
            .home()
            .join("cache/youtube-captions")
            .join(id)
            .join("transcript-v1.json"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_an_idea_with_confirmed_missing_captions_hears_the_sound() {
        let heard = parse(&json!({
            "events": [{
                "tStartMs": 0,
                "dDurationMs": 1000,
                "segs": [{ "utf8": "Hello", "tOffsetMs": 0 }]
            }]
        }))
        .unwrap();
        let found = words_or_hear(Ok(None), true, || async { Some(heard) }).await;
        assert_eq!(found.ok().unwrap().words.len(), 1);
        assert!(words_or_hear(Ok(None), false, || async {
            panic!("heard a captions-only use")
        })
        .await
        .is_err());
        let refused = Err(Unanswered {
            message: "bot check".into(),
            gone: false,
        });
        let found =
            words_or_hear(refused, true, || async { panic!("heard a refused video") }).await;
        assert!(found.err().unwrap().turned_away);
    }

    #[test]
    fn a_wait_is_scoped_to_its_download() {
        let downloads = Downloads::default();
        let one = downloads.park(200);
        let two = downloads.park(100);
        assert_eq!(downloads.status(), json!({"count":2,"until":100}));
        drop(two);
        assert_eq!(downloads.status(), json!({"count":1,"until":200}));
        drop(one);
        assert_eq!(downloads.status(), Value::Null);
        let path = Path::new("clip.mp4");
        let a = downloads.gate(path);
        assert!(Arc::ptr_eq(&a, &downloads.gate(path)));
        assert!(!Arc::ptr_eq(&a, &downloads.gate(Path::new("else.mp4"))));
    }

    #[test]
    fn ids_come_from_every_kind_of_link() {
        for link in [
            "https://www.youtube.com/watch?v=abcdefghijk&t=3",
            "https://youtu.be/abcdefghijk?si=x",
            "https://m.youtube.com/shorts/abcdefghijk",
            "https://youtube.com/live/abcdefghijk",
        ] {
            assert_eq!(video_id(link).as_deref(), Some("abcdefghijk"), "{link}");
        }
        assert_eq!(video_id("https://example.com/watch?v=abcdefghijk"), None);
        assert_eq!(video_id("https://youtu.be/short"), None);
    }

    #[test]
    fn sessions_are_fresh_addresses() {
        let fresh = session("http://user:pass@gw.dataimpulse.com:823");
        assert!(fresh.starts_with("http://user__sessid."));
        assert!(fresh.ends_with(":pass@gw.dataimpulse.com:823"));
        assert_eq!(
            session("http://a:b@proxy.example:1"),
            "http://a:b@proxy.example:1"
        );
    }

    #[test]
    fn captions_are_read_as_words() {
        let track = json!({ "events": [
            { "tStartMs": 0, "dDurationMs": 2000, "segs": [{ "utf8": ">> Hello" }, { "utf8": " there", "tOffsetMs": 500 }] },
            { "tStartMs": 2000, "dDurationMs": 1000, "segs": [{ "utf8": "[Music]" }, { "utf8": " >> Bye", "tOffsetMs": 100, "isSpeakerChange": 1 }] },
        ] });
        let words = parse(&track).unwrap();
        assert_eq!(words.words.len(), 3);
        assert_eq!(words.words[0].text, "Hello");
        assert_eq!(words.words[2].text, "Bye");
        assert_ne!(words.words[0].speaker, words.words[2].speaker);
        assert!(english("en-US") && english("en-orig") && !english("en-de-x1"));
    }
}
