//! The case's own video as pictures, for the thumbnail guide (ideas/frames.ts; Sphe, Nov 2: "we pick the base frame
//! e.g outside the house… and we pick the subjects, e.g the father, the child"). Two looks: YouTube's storyboard (the
//! small pictures its scrubber shows, nine to a sheet) to see the whole video cheaply, then a full-size frame at the
//! moments chosen, the sharpest of the second and a half around each.
//!
//! As the case's words, through the YouTube proxy first; the pictures come through the same proxy address (YouTube's
//! links work only from the address that asked for them). FFmpeg can't take the proxy itself, so it reads the video
//! from a forwarder on Edit's own port that asks for each range that way: `/api/ideas/frames/<token>/video.mp4`, a
//! token only that grab knows. FFmpeg sends no Edit token, so the address itself is the key (http/host.rs lets it
//! by). The proxy's address is a credential: never in a line.

use crate::fields::Fields as _;
use crate::http::Target;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::{stream, StreamExt, TryStreamExt};
use serde_json::Value;

use super::sources::clock;
use super::youtube::{self, Way};
use crate::team_turn::Stop;
use crate::{App, ResultMessage};

/// A storyboard sheet: its picture, the second its first tile shows, and its tiles.
#[derive(Clone, Debug)]
pub struct Sheet {
    pub url: String,
    pub start: f64,
    pub tiles: usize,
}

#[derive(Clone, Debug)]
pub struct Video {
    pub id: String,
    pub duration: f64,
    /// Seconds between two storyboard tiles.
    pub every: f64,
    pub columns: u64,
    pub rows: u64,
    pub sheets: Vec<Sheet>,
    /// The picture alone (H.264 up to 1080p over HTTPS), for frames; None when YouTube offers none.
    pub stream: Option<String>,
    pub way: Way,
    /// The proxy's address it was asked through ("" straight).
    pub proxy: String,
}

/// What yt-dlp says of the video: its duration and formats, and how it was asked.
pub struct Info {
    pub duration: f64,
    pub formats: Vec<Value>,
    pub way: Way,
    pub proxy: String,
}

async fn info(app: &Arc<App>, id: &str, stop: &Stop) -> Result<Info, String> {
    let hook = app.ideas.hooks.lock().info.clone();
    if let Some(hook) = hook {
        return hook(id.to_owned()).await;
    }
    let args: Vec<String> = ["--no-playlist", "--no-warnings", "-J"]
        .iter()
        .map(|one| (*one).to_owned())
        .collect();
    let asked = youtube::ask(app, id, &args, |tried| tried.code == 0, Some(stop))
        .await
        .map_err(|error| {
            format!(
                "YouTube didn't give the video ({})",
                error.message.chars().take(200).collect::<String>()
            )
        })?;
    let mut json: Value = serde_json::from_str(&asked.stdout)
        .map_err(|error| format!("yt-dlp's details: {error}"))?;
    Ok(Info {
        duration: json.number_or_zero("duration"),
        formats: json
            .get_mut("formats")
            .and_then(Value::as_array_mut)
            .map(std::mem::take)
            .unwrap_or_default(),
        way: asked.way,
        proxy: asked.proxy,
    })
}

/// The video's storyboard and its picture stream, from yt-dlp's formats.
pub fn video_of(id: &str, info: Info) -> Video {
    // First matching format wins a tie, like the original stable sort.
    let best = |by: &str, accept: fn(&Value) -> bool| {
        info.formats
            .iter()
            .rev()
            .filter(|v| accept(v))
            .max_by(|a, b| a.number_or_zero(by).total_cmp(&b.number_or_zero(by)))
    };
    let board = best("width", |one| {
        one.string("format_id")
            .is_some_and(|id| id.starts_with("sb"))
            && !one.items("fragments").is_empty()
            && one.number_or_zero("width") > 0.
    });
    let mut sheets = Vec::new();
    let mut every = 0.0;
    if let Some(board) = board {
        let per = (board.number_or_zero("rows").max(1.0)
            * board.number_or_zero("columns").max(1.0))
        .max(1.0);
        let fragments = board.items("fragments");
        let full = fragments
            .first()
            .and_then(|one| one.number("duration"))
            .unwrap_or(info.duration / fragments.len().max(1) as f64);
        every = full / per;
        let mut start = 0.0;
        for one in fragments {
            let span = one.number("duration").unwrap_or(full);
            let tiles = if every > 0.0 {
                (span / every).round().clamp(1.0, per) as usize
            } else {
                1
            };
            sheets.push(Sheet {
                url: one.text("url").to_owned(),
                start,
                tiles,
            });
            start += span;
        }
    }
    let stream = best("height", |one| {
        one.string("url").is_some()
            && one.string("protocol") == Some("https")
            && one.string("acodec").is_none_or(|codec| codec == "none")
            && one
                .string("vcodec")
                .is_some_and(|codec| codec.starts_with("avc1"))
            && one.number_or_zero("height") <= 1080.
    });
    Video {
        id: id.to_owned(),
        duration: info.duration,
        every,
        columns: board.map_or(0, |one| one.number_or_zero("columns") as u64),
        rows: board.map_or(0, |one| one.number_or_zero("rows") as u64),
        sheets,
        stream: stream.and_then(|one| one.owned_string("url")),
        way: info.way,
        proxy: info.proxy,
    }
}

/// A turn reuses each successful lookup for both scanning and grabbing.
/// Keep at most one lookup in flight per turn, and allow retries on failure.
#[derive(Default)]
pub(crate) struct Videos(tokio::sync::Mutex<std::collections::HashMap<String, Arc<Video>>>);
impl Videos {
    pub async fn get(&self, app: &Arc<App>, id: &str, stop: &Stop) -> Result<Arc<Video>, String> {
        let mut videos = self.0.lock().await;
        stop.check()?;
        if let Some(found) = videos.get(id) {
            return Ok(Arc::clone(found));
        }
        let found = Arc::new(video_of(id, info(app, id, stop).await?));
        videos.insert(id.to_owned(), Arc::clone(&found));
        Ok(found)
    }
}

/// Seconds from "m:ss", "h:mm:ss", "[m:ss]" or a number; None when it's neither.
pub fn seconds_of(value: &Value) -> Option<f64> {
    if let Some(number) = value.as_f64() {
        return (number.is_finite() && number >= 0.0).then_some(number);
    }
    let text = value.as_str()?.trim();
    let text = text.strip_prefix('[').unwrap_or(text);
    let text = text.strip_suffix(']').unwrap_or(text);
    if !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
    {
        return text.parse().ok();
    }
    let parts = crate::re!(r"^(?:(\d+):)?(\d{1,2}):(\d{2}(?:\.\d+)?)$")?.captures(text)?;
    let hours: f64 = parts
        .get(1)
        .map_or(Some(0.0), |one| one.as_str().parse().ok())?;
    let minutes: f64 = parts.get(2)?.as_str().parse().ok()?;
    let seconds: f64 = parts.get(3)?.as_str().parse().ok()?;
    Some(hours * 3600.0 + minutes * 60.0 + seconds)
}

/// Sheets at most in one look: about thirteen minutes of a video at 5 s a tile.
pub const MAX_SHEETS: usize = 16;

/// A sheet saved here: its file and the times it covers.
pub struct Scanned {
    pub path: PathBuf,
    pub start: f64,
    pub end: f64,
    pub tiles: usize,
}

/// The sheets within `from`..`to`.
pub fn within(found: &Video, from: f64, to: f64) -> Vec<(usize, &Sheet)> {
    found
        .sheets
        .iter()
        .enumerate()
        .filter(|(_, one)| one.start + one.tiles as f64 * found.every > from && one.start < to)
        .collect()
}

/// Both tools accept a range in the video. Ideas also explains a sparse scan
/// to the writer, whose next step is checking a case against its transcript.
pub(crate) async fn scan_video(
    app: &Arc<App>,
    found: &Video,
    dir: &Path,
    args: &Value,
    stop: &Stop,
    explain_spread: bool,
) -> Result<String, String> {
    let at = |key: &str, fallback: f64| match args.get(key).filter(|v| !v.is_null()) {
        None => Some(fallback),
        Some(v) => seconds_of(v),
    };
    let (from, to) = at("from", 0.0)
        .zip(at("to", found.duration))
        .filter(|(from, to)| from < to)
        .ok_or("from and to are times in the video (\"m:ss\"), from before to.")?;
    let sheets = tokio::select! {
        biased;
        () = stop.wait() => return Err("Stopped.".to_owned()),
        result = scan(app, found, dir, from, to.min(found.duration)) => result?,
    };
    if sheets.is_empty() {
        return Err(format!(
            "The video is {} long: nothing there.",
            clock(found.duration)
        ));
    }
    let inside = within(found, from, to).len();
    let spread = explain_spread && sheets.len() == MAX_SHEETS && inside > MAX_SHEETS;
    let mut lines = vec![format!(
        "The video ({}) as {} storyboard {}{}. Read each:",
        clock(found.duration),
        sheets.len(),
        if sheets.len() == 1 { "sheet" } else { "sheets" },
        if spread {
            format!(", spread over the stretch: you see {} of its {inside}. Before you grab frames or say something isn't in the video, scan the stretches the transcript points to (the find, the arrest, the confrontation) with from and to", sheets.len())
        } else {
            String::new()
        }
    )];
    lines.extend(
        sheets
            .iter()
            .map(|one| format!("- {}", sheet_text(found, one))),
    );
    Ok(lines.join("\n"))
}

/// The storyboard's sheets from `from` to `to` (seconds), at most MAX_SHEETS: every one when they fit, else spread
/// evenly over the stretch. Each saved in `dir`, with the times it covers.
pub async fn scan(
    app: &Arc<App>,
    found: &Video,
    dir: &Path,
    from: f64,
    to: f64,
) -> Result<Vec<Scanned>, String> {
    if found.sheets.is_empty() {
        return Err("YouTube has no storyboard for this video: grab frames at the transcript's times instead.".to_owned());
    }
    let inside = within(found, from, to);
    let picked: Vec<(usize, &Sheet)> = if inside.len() <= MAX_SHEETS {
        inside
    } else {
        (0..MAX_SHEETS)
            .filter_map(|n| {
                let at =
                    ((n * (inside.len() - 1)) as f64 / (MAX_SHEETS - 1) as f64).round() as usize;
                inside.get(at).copied()
            })
            .collect()
    };
    tokio::fs::create_dir_all(dir).await.or_message()?;
    // A turn can inspect several videos. Encode the ID so even case-insensitive
    // filesystems keep their sheets apart, and publish only complete downloads.
    let video = crate::ids::hex(found.id.as_bytes());
    let work: Vec<_> = picked
        .into_iter()
        .map(|(index, sheet)| {
            let path = dir.join(format!("storyboard-{video}-{:02}.jpg", index + 1));
            async move {
                if !tokio::fs::metadata(&path)
                    .await
                    .is_ok_and(|file| file.is_file() && file.len() > 0)
                {
                    let answer = fetch(app, &sheet.url, found.way, &found.proxy, None).await?;
                    crate::service::check_status(&answer, |code| {
                        format!("YouTube refused a storyboard sheet ({code})")
                    })?;
                    let bytes = answer
                        .bytes()
                        .await
                        .map_err(crate::service::request_error)?;
                    crate::reject_if(
                        bytes.is_empty(),
                        "YouTube returned an empty storyboard sheet.",
                    )?;
                    let target = path.clone();
                    crate::blocking(move || crate::files::write_cache(&target, &bytes))
                        .await?
                        .or_message()?;
                }
                Ok(Scanned {
                    path,
                    start: sheet.start,
                    end: found
                        .duration
                        .min(sheet.start + sheet.tiles as f64 * found.every),
                    tiles: sheet.tiles,
                })
            }
        })
        .collect();
    // Keep the storyboard in time order. Stop scheduling sheets on failure.
    stream::iter(work).buffered(4).try_collect().await
}

/// How a sheet is read, for Claude: which second each tile shows.
pub fn sheet_text(found: &Video, sheet: &Scanned) -> String {
    format!(
        "{}: {}–{}, {} tiles ({} across), one every {:.1} s from {}, left to right then down",
        sheet.path.display(),
        clock(sheet.start),
        clock(sheet.end),
        sheet.tiles,
        found.columns,
        found.every,
        clock(sheet.start)
    )
}

/// Bytes the way the video's details came (a storyboard sheet, or a range of the video).
async fn fetch(
    app: &App,
    url: &str,
    way: Way,
    proxy: &str,
    range: Option<&str>,
) -> Result<reqwest::Response, String> {
    let client = if way == Way::Proxy {
        let proxy = if proxy.is_empty() {
            youtube::session(&youtube::proxy_url(app).await)
        } else {
            proxy.to_owned()
        };
        crate::reject_if(
            proxy.is_empty(),
            "The YouTube proxy isn't available just now.",
        )?;
        reqwest::Client::builder()
            .proxy(
                reqwest::Proxy::all(&proxy)
                    .map_err(|_| "the YouTube proxy's address is wrong".to_owned())?,
            )
            .build()
            .or_message()?
    } else {
        app.relay.http()
    };
    let mut request = client.get(url).timeout(Duration::from_secs(60));
    if let Some(range) = range {
        request = request.header("range", range);
    }
    request.send().await.map_err(|error| {
        let said = crate::service::request_error(error);
        crate::diag::scrub(&crate::patterns::replaced(
            crate::re!(r"https?://[^\s@]*@[^\s]*"),
            &said,
            "<proxy>",
        ))
    })
}

/// Frames at most in one grab.
pub const MAX_FRAMES: usize = 6;

pub(crate) fn frame_times(args: &Value, allow_thumbnail: bool) -> Result<Vec<f64>, String> {
    let times = args.items("times");
    let empty_ok = allow_thumbnail && args.is_true("thumbnail");
    let invalid = || {
        if allow_thumbnail {
            format!("times are 1–{MAX_FRAMES} times in the video, as \"m:ss\"; or thumbnail: true for its thumbnail.")
        } else {
            format!("times are 1–{MAX_FRAMES} times in the video, as \"m:ss\".")
        }
    };
    if (times.is_empty() && !empty_ok) || times.len() > MAX_FRAMES {
        return Err(invalid());
    }
    times
        .iter()
        .map(seconds_of)
        .collect::<Option<Vec<_>>>()
        .ok_or_else(invalid)
}

pub(crate) fn times_schema() -> Value {
    serde_json::json!({ "type": "array", "items": { "type": "string" }, "minItems": 1, "maxItems": MAX_FRAMES })
}

/// The stretch around each time looked through for its sharpest frame, and how many frames a second.
const WINDOW: f64 = 1.5;
const RATE: f64 = 6.0;

/// A grab's video, read by FFmpeg through Edit's port.
#[derive(Clone)]
pub struct Forwarding {
    pub stream: String,
    pub way: Way,
    pub proxy: String,
}

/// Expire the temporary playback URL even if the turn is interrupted.
struct Forwarded<'a>(&'a App, &'a str);

impl Drop for Forwarded<'_> {
    fn drop(&mut self) {
        self.0.ideas.forwarding.lock().remove(self.1);
    }
}

/// A frame grabbed: the second asked, the second it shows, its file.
pub struct Grabbed {
    pub asked: f64,
    pub at: f64,
    pub path: PathBuf,
}

impl Grabbed {
    pub fn description(&self) -> String {
        let (at, asked) = (clock(self.at), clock(self.asked));
        if at == asked {
            format!("the frame at {at}")
        } else {
            format!("the frame at {at} (asked {asked})")
        }
    }
}

/// Full-size frames (up to 1080p) at these seconds: for each, the sharpest of the frames in the second and a half
/// around it, as a JPEG in `dir`.
pub async fn grab(
    app: &Arc<App>,
    found: &Video,
    times: &[f64],
    dir: &Path,
    stop: &Stop,
) -> Result<Vec<Grabbed>, String> {
    let late: Vec<String> = times
        .iter()
        .filter(|one| **one > found.duration)
        .map(|one| clock(*one))
        .collect();
    if !late.is_empty() {
        return Err(format!(
            "The video is {} long: {} is past its end.",
            clock(found.duration),
            late.join(", ")
        ));
    }
    let stream = found
        .stream
        .clone()
        .ok_or("YouTube offers no picture stream for this video to take frames from.")?;
    let port = app.port();
    if port == 0 {
        return Err("Edit isn't listening on a port for FFmpeg to read the video from.".to_owned());
    }
    tokio::fs::create_dir_all(dir).await.or_message()?;
    let token = super::types::hex_token(16);
    app.ideas.forwarding.lock().insert(
        token.clone(),
        Forwarding {
            stream,
            way: found.way,
            proxy: found.proxy.clone(),
        },
    );
    let _forwarding = Forwarded(app, &token);
    let source = format!(
        "http://127.0.0.1:{port}{}",
        FORWARD_ROUTE.replace("{token}", &token)
    );
    // At most three FFmpeg processes. A failure drops the remaining reads.
    let work: Vec<_> = times
        .iter()
        .map(|at| sharpest(&source, *at, found.duration, dir, stop))
        .collect();
    stream::iter(work).buffered(3).try_collect().await
}

/// The forwarder's route on Edit's port: a grab's video, a range at a time.
pub const FORWARD_ROUTE: &str = "/api/ideas/frames/{token}/video.mp4";

/// One range FFmpeg asks of a grab's video, fetched the way the video's details came.
pub async fn forward(Target(app, token): Target, headers: HeaderMap) -> Response {
    let Some(video) = app.ideas.forwarding.lock().get(&token).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let range = headers
        .get("range")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let answer = match fetch(
        &app,
        &video.stream,
        video.way,
        &video.proxy,
        range.as_deref(),
    )
    .await
    {
        Ok(answer) => answer,
        Err(error) => return (StatusCode::BAD_GATEWAY, error).into_response(),
    };
    let status = StatusCode::from_u16(answer.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut builder = Response::builder().status(status);
    for name in [
        "content-type",
        "content-length",
        "content-range",
        "accept-ranges",
    ] {
        if let Some(value) = answer.headers().get(name) {
            builder = builder.header(name, value.clone());
        }
    }
    // FFmpeg seeks with a new request on the same connection: one connection each.
    builder = builder.header("connection", "close");
    builder
        .body(Body::from_stream(answer.bytes_stream()))
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

/// The sharpest frame around `asked`: one FFmpeg run writes the frames full size and a small grey copy of each.
async fn sharpest(
    source: &str,
    asked: f64,
    duration: f64,
    dir: &Path,
    stop: &Stop,
) -> Result<Grabbed, String> {
    const W: usize = 160;
    const H: usize = 90;
    let start = (asked - WINDOW / 2.0)
        .min((duration - WINDOW).max(0.0))
        .max(0.0);
    stop.check()?;
    // Requests can overlap even within one grab. Never let a nearby timestamp
    // or another video overwrite the frames this process is choosing between.
    let folder = dir.to_owned();
    let scratch = crate::blocking(move || crate::files::Scratch::new(&folder, "grab-"))
        .await?
        .or_message()?;
    let child = tokio::process::Command::from(edit_engine::util::quiet_ffmpeg())
        .args(["-y", "-ss"])
        .arg(format!("{start:.3}"))
        .args(["-t", &WINDOW.to_string(), "-i", source, "-filter_complex"])
        .arg(format!(
            "[0:v]fps={RATE},split[a][b];[b]scale={W}:{H},format=gray[g]"
        ))
        .args(["-map", "[a]", "-q:v", "2"])
        .current_dir(scratch.path())
        .arg("%02d.jpg")
        .args(["-map", "[g]", "-f", "rawvideo", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("FFmpeg didn't start: {error}"))?;
    // Drain both pipes at once. Waiting for all the pixels before reading a long
    // decoder warning can fill stderr and block FFmpeg until the timeout.
    let output = tokio::select! {
        biased;
        () = stop.wait() => return Err("Stopped.".to_owned()),
        result = tokio::time::timeout(Duration::from_secs(90), child.wait_with_output()) =>
            result.map_err(|_| format!("no frame at {}: FFmpeg took too long", clock(asked)))?.or_message()?,
    };
    let path = dir.join(format!(
        "frame-{}-{}.jpg",
        (asked * 10.).round() as i64,
        crate::ids::uuid()
    ));
    crate::blocking(move || {
        let mut made: Vec<PathBuf> = std::fs::read_dir(scratch.path())
            .or_message()?
            .flatten()
            .map(|entry| entry.path())
            .collect();
        made.sort();
        let score = |n: usize| {
            output
                .stdout
                .get(n * W * H..(n + 1) * W * H)
                .map_or(0., |pixels| sharpness(pixels, W, H))
        };
        // The first of equally sharp frames wins, including a still picture.
        let Some((best, _, source)) = made
            .iter()
            .enumerate()
            .rev()
            .map(|(n, file)| (n, score(n), file))
            .max_by(|a, b| a.1.total_cmp(&b.1))
        else {
            let why = if output.status.success() {
                String::new()
            } else {
                let said = String::from_utf8_lossy(&output.stderr);
                let last = said.trim().lines().last().unwrap_or("FFmpeg failed");
                format!(" ({})", last.chars().take(160).collect::<String>())
            };
            return Err(format!("no frame at {}{why}", clock(asked)));
        };
        std::fs::rename(source, &path).or_message()?;
        Ok(Grabbed {
            asked,
            at: start + best as f64 / RATE,
            path,
        })
    })
    .await?
}

/// How sharp a grey picture is: the variance of its Laplacian (a blur has little edge left).
pub fn sharpness(pixels: &[u8], width: usize, height: usize) -> f64 {
    if pixels.len() < width * height {
        return 0.0;
    }
    let at = |index: usize| f64::from(pixels.get(index).copied().unwrap_or(0));
    let (mut sum, mut squares, mut count) = (0.0, 0.0, 0.0);
    for y in 1..height.saturating_sub(1) {
        for x in 1..width.saturating_sub(1) {
            let index = y * width + x;
            let value = 4.0 * at(index)
                - at(index - 1)
                - at(index + 1)
                - at(index - width)
                - at(index + width);
            sum += value;
            squares += value * value;
            count += 1.0;
        }
    }
    if count == 0.0 {
        return 0.0;
    }
    let mean = sum / count;
    squares / count - mean * mean
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn nearby_frame_requests_have_separate_inputs_and_results() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let source = dir.join("source.mp4");
        let Ok(made) = edit_engine::util::quiet_ffmpeg()
            .args([
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=128x72:d=2:r=30",
                "-c:v",
                "libx264",
            ])
            .arg(&source)
            .status()
        else {
            return;
        };
        assert!(made.success());
        let stop = Stop::default();
        let grab = |at| sharpest(source.to_str().unwrap(), at, 2., dir, &stop);
        let first = grab(1.).await.unwrap();
        let bytes = std::fs::read(&first.path).unwrap();
        let (same, near) = tokio::join!(grab(1.), grab(1.01));
        let same = same.unwrap();
        let near = near.unwrap();
        assert!(!bytes.is_empty());
        assert_ne!(first.path, same.path);
        assert_ne!(same.path, near.path);
        assert_eq!(first.at, same.at);
        assert_eq!(bytes, std::fs::read(&same.path).unwrap());
        assert_eq!(bytes, std::fs::read(&first.path).unwrap());
        stop.stop();
        assert!(grab(1.).await.is_err());
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 4);
    }

    #[test]
    fn times_are_read() {
        assert_eq!(seconds_of(&json!("4:12")), Some(252.0));
        assert_eq!(seconds_of(&json!("[1:02:03]")), Some(3723.0));
        assert_eq!(seconds_of(&json!("12.5")), Some(12.5));
        assert_eq!(seconds_of(&json!(7)), Some(7.0));
        assert_eq!(seconds_of(&json!("soon")), None);
    }

    #[test]
    fn only_thumbnails_accept_a_thumbnail_in_place_of_a_frame() {
        for thumbnail in [true, false] {
            let ask = |args| frame_times(&args, thumbnail);
            assert_eq!(ask(json!({"times":["1:15",5,5]})).unwrap(), [75., 5., 5.]);
            assert!(ask(json!({})).is_err());
            assert_eq!(ask(json!({"thumbnail":true})).is_ok(), thumbnail);
            assert!(ask(json!({"thumbnail":true,"times":[2,"bad"]})).is_err());
            assert!(ask(json!({"times":vec![0;MAX_FRAMES+1]})).is_err());
        }
    }

    #[tokio::test]
    async fn a_turn_retries_failed_video_lookups_then_shares_the_answer() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&calls);
        app.ideas.hooks.lock().info = Some(Arc::new(move |_| {
            let attempt = count.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if attempt == 0 {
                    return Err("temporary".to_owned());
                }
                Ok(Info {
                    duration: 2.,
                    formats: vec![],
                    way: Way::Straight,
                    proxy: String::new(),
                })
            })
        }));
        let videos = Videos::default();
        let stop = Stop::default();
        let get = || videos.get(&app, "first", &stop);
        assert!(get().await.is_err());
        let (one, two) = tokio::join!(get(), get());
        assert!(Arc::ptr_eq(&one.unwrap(), &two.unwrap()));
        assert_eq!(
            videos.get(&app, "second", &stop).await.unwrap().id,
            "second"
        );
        stop.stop();
        assert!(get().await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn storyboards_and_streams_are_found() {
        let found = video_of(
            "abcdefghijk",
            Info {
                duration: 100.0,
                formats: vec![
                    json!({ "format_id": "sb0", "width": 320, "rows": 3, "columns": 3, "fragments": [
                        { "url": "https://sb/1", "duration": 45 }, { "url": "https://sb/2", "duration": 45 }, { "url": "https://sb/3", "duration": 10 },
                    ] }),
                    json!({ "format_id": "137", "url": "https://v/1080", "protocol": "https", "vcodec": "avc1.640028", "acodec": "none", "height": 1080 }),
                    json!({ "format_id": "tie", "url": "https://v/different", "protocol": "https", "vcodec": "avc1", "height": 1080 }),
                    json!({ "format_id": "136", "url": "https://v/720", "protocol": "https", "vcodec": "avc1.4d401f", "acodec": "none", "height": 720 }),
                ],
                way: Way::Straight,
                proxy: String::new(),
            },
        );
        assert_eq!(found.sheets.len(), 3);
        assert!((found.every - 5.0).abs() < 1e-9);
        assert_eq!(found.sheets[2].tiles, 2);
        assert_eq!(found.stream.as_deref(), Some("https://v/1080"));
    }
}
