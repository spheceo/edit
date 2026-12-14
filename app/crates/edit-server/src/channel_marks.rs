//! A channel's watermark (channel_marks.ts, @edit/types/watermark): the
//! pictures in the team's Watermarks folder on Drive, each linked to a
//! channel by its Drive id on the channel's page, or a picture uploaded on
//! the channel's page, kept in Edit's cloud by its content
//! (`edit/channels/<key>/watermark/<sha256>.<ext>`). Each channel sets its
//! own look (opacity, size, speed, moving or still).
//!
//! What an export carries is a mark (`mark_of`): the picture (a Drive id, or
//! `up/<channel>/<sha256>.<ext>`) and, when it isn't the house look, `~` and
//! the look's numbers. `with_watermark` lays it over a timeline as a locked
//! top track, its x and y keyframed in straight lines from wall to wall (or
//! still in the bottom-right corner), as the export and the channel page's
//! preview draw it.
//!
//! Drive is asked through the relay's Google gateway
//! (`<relay>/v1/google/www.googleapis.com/…`) with the person's own Edit
//! sign-in: the team's Google token never leaves the relay.
//!
//!   GET  /api/watermarks?project=              what the Export dialog offers
//!   GET  /api/channels/{key}/watermark         its picture
//!   GET  /api/channels/{key}/watermark/preview a frame with it, as the export draws it (PNG)
//!   POST /api/channels/{key}/watermark/preview the same with a picture's bytes, before it's uploaded
//!   POST /api/channels/{key}/watermark         a picture's bytes → {channel}: uploaded as its watermark

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use edit_core::Project;
use serde::Serialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::channels::{self, key_of, title_of};
use crate::files::now_ms;
use crate::http::error::{bad, ApiError, ApiResult};
use crate::{diag, App};

/// The team's Watermarks folder (Drive): one picture per channel.
pub const FOLDER: &str = "1E1I0ykeqXFqrjIcU8P6fQEXgNBwdS6OU";
const DRIVE: &str = "https://www.googleapis.com/drive/v3";
/// The biggest picture a channel's page takes as its watermark.
pub const UPLOAD_LIMIT: usize = 10 << 20;
/// Kept off the frame's edge, a share of its height.
pub const MARGIN: f64 = 0.02;
/// The track and clip the watermark is, on the exported timeline only.
pub const TRACK: &str = "watermark";

/// How a watermark looks and moves.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Look {
    pub opacity: f64,
    pub size: f64,
    pub speed: f64,
    pub motion: bool,
}

/// The house look: 10%, 14% of the frame's height, 0.04 frame heights a second, moving.
pub const HOUSE_LOOK: Look = Look {
    opacity: 0.1,
    size: 0.14,
    speed: 0.04,
    motion: true,
};

/// What a teacher may set on the channel's page.
pub const LOOK_RANGE: [(&str, f64, f64); 3] = [
    ("opacity", 0.02, 1.0),
    ("size", 0.03, 0.5),
    ("speed", 0.0, 0.5),
];

impl Look {
    fn get(&self, name: &str) -> f64 {
        match name {
            "opacity" => self.opacity,
            "size" => self.size,
            _ => self.speed,
        }
    }

    fn set(&mut self, name: &str, value: f64) {
        match name {
            "opacity" => self.opacity = value,
            "size" => self.size = value,
            _ => self.speed = value,
        }
    }

    /// A look a channel keeps (`watermarkLook`), the house's when it's missing or not one.
    pub fn of(value: Option<&Value>) -> Self {
        let Some(value) = value.filter(|value| value.is_object()) else {
            return HOUSE_LOOK;
        };
        let number =
            |name: &str, house: f64| value.get(name).and_then(Value::as_f64).unwrap_or(house);
        Self {
            opacity: number("opacity", HOUSE_LOOK.opacity),
            size: number("size", HOUSE_LOOK.size),
            speed: number("speed", HOUSE_LOOK.speed),
            motion: value.get("motion").and_then(Value::as_bool).unwrap_or(true),
        }
    }
}

/// A number as JavaScript writes it (`0.1`, `1`, never `1.0`).
fn js_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        #[allow(clippy::cast_possible_truncation)]
        let whole = value as i64;
        whole.to_string()
    } else {
        value.to_string()
    }
}

/// Where a mark's picture comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Picture {
    Drive {
        id: String,
    },
    Upload {
        channel: String,
        sha256: String,
        ext: String,
    },
}

/// An uploaded picture's place in Edit's cloud.
pub fn upload_key(channel: &str, sha256: &str, ext: &str) -> String {
    format!("edit/channels/{channel}/watermark/{sha256}.{ext}")
}

/// A channel's watermark as an export carries it: its picture, and its look unless it's the house's.
pub fn mark_of(picture: &Picture, look: Option<&Look>) -> String {
    let named = match picture {
        Picture::Drive { id } => id.clone(),
        Picture::Upload {
            channel,
            sha256,
            ext,
        } => format!("up/{channel}/{sha256}.{ext}"),
    };
    match look {
        Some(look) if *look != HOUSE_LOOK => format!(
            "{named}~{},{},{},{}",
            js_number(look.opacity),
            js_number(look.size),
            js_number(look.speed),
            u8::from(look.motion)
        ),
        _ => named,
    }
}

fn is_channel_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 40
        && key
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && key
            .chars()
            .all(|char| char.is_ascii_lowercase() || char.is_ascii_digit() || char == '-')
}

/// A mark read back: its picture and look (the house's when it names none); `None` when it isn't one.
pub fn read_mark(mark: &str) -> Option<(Picture, Look)> {
    let (named, numbers) = match mark.split_once('~') {
        Some((named, numbers)) => (named, Some(numbers)),
        None => (mark, None),
    };
    let upload = named.strip_prefix("up/").and_then(|rest| {
        let (channel, file) = rest.split_once('/')?;
        let (sha256, ext) = file.split_once('.')?;
        let fine = is_channel_key(channel)
            && sha256.len() == 64
            && sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            && matches!(ext, "png" | "jpg" | "webp");
        fine.then(|| Picture::Upload {
            channel: channel.to_owned(),
            sha256: sha256.to_owned(),
            ext: ext.to_owned(),
        })
    });
    let drive = || {
        let fine = !named.is_empty()
            && named.len() <= 200
            && named
                .chars()
                .all(|char| char.is_ascii_alphanumeric() || char == '_' || char == '-');
        fine.then(|| Picture::Drive {
            id: named.to_owned(),
        })
    };
    let picture = upload.or_else(drive)?;
    let Some(numbers) = numbers else {
        return Some((picture, HOUSE_LOOK));
    };
    let parts: Vec<f64> = numbers
        .split(',')
        .map(|part| part.parse::<f64>().unwrap_or(f64::NAN))
        .collect();
    let at = |index: usize| parts.get(index).copied().unwrap_or(f64::NAN);
    let look = Look {
        opacity: at(0),
        size: at(1),
        speed: at(2),
        motion: at(3) == 1.0,
    };
    let within = LOOK_RANGE.iter().all(|(name, low, high)| {
        let value = look.get(name);
        value.is_finite() && value >= *low && value <= *high
    });
    within.then_some((picture, look))
}

/// A look as the channel page sends it: in range, and `None` when it's the house's (so the channel keeps none).
pub fn look_of(given: &Value) -> ApiResult<Option<Look>> {
    if given.is_null() {
        return Ok(None);
    }
    let Some(motion) = given.get("motion").and_then(Value::as_bool) else {
        return Err(bad(
            "watermarkLook is {opacity, size, speed, motion}, or null for the house look",
        ));
    };
    let mut look = Look {
        motion,
        ..HOUSE_LOOK
    };
    for (name, low, high) in LOOK_RANGE {
        let number = given.get(name).and_then(Value::as_f64);
        let Some(number) =
            number.filter(|number| number.is_finite() && *number >= low && *number <= high)
        else {
            return Err(bad(format!(
                "watermarkLook.{name} is between {} and {}",
                js_number(low),
                js_number(high)
            )));
        };
        look.set(name, (number * 1000.0).round() / 1000.0);
    }
    Ok((look != HOUSE_LOOK).then_some(look))
}

/// A channel's watermark as its exports carry it; `None`: it has none.
pub fn mark_for(channel: &Value) -> Option<String> {
    let look = channel
        .get("watermarkLook")
        .filter(|look| !look.is_null())
        .map(|look| Look::of(Some(look)));
    if let Some(upload) = channel
        .get("watermarkUpload")
        .filter(|upload| upload.is_object())
    {
        let picture = Picture::Upload {
            channel: key_of(channel).to_owned(),
            sha256: upload
                .get("sha256")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            ext: upload
                .get("ext")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        };
        return Some(mark_of(&picture, look.as_ref()));
    }
    let id = channel
        .get("watermark")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())?;
    Some(mark_of(
        &Picture::Drive { id: id.to_owned() },
        look.as_ref(),
    ))
}

/// A number in [0, 1) from `seed`, so each video starts the logo somewhere of its own.
pub fn unit(seed: &str, salt: u32) -> f64 {
    let mut hash: u32 = 2_166_136_261 ^ salt;
    for unit in seed.encode_utf16() {
        hash = (hash ^ u32::from(unit)).wrapping_mul(16_777_619);
    }
    f64::from(hash % 100_000) / 100_000.0
}

/// The logo's size in a `w`×`h` frame and how far its centre may go from the frame's each way.
pub fn box_of(look: &Look, w: f64, h: f64, logo_w: f64, logo_h: f64) -> (f64, f64, [f64; 2]) {
    let height = look.size * h;
    let width = height * logo_w.max(1.0) / logo_h.max(1.0);
    let margin = MARGIN * h;
    (
        width,
        height,
        [
            (w / 2.0 - margin - width / 2.0).max(0.0),
            (h / 2.0 - margin - height / 2.0).max(0.0),
        ],
    )
}

/// Where `seed`'s logo starts on each axis (from the frame's centre) and which way it heads first.
pub fn start_of(seed: &str, reach: [f64; 2]) -> ([f64; 2], [f64; 2]) {
    let heading = |salt| if unit(seed, salt) < 0.5 { 1.0 } else { -1.0 };
    (
        [
            (unit(seed, 1) * 2.0 - 1.0) * reach[0],
            (unit(seed, 2) * 2.0 - 1.0) * reach[1],
        ],
        [heading(3), heading(4)],
    )
}

fn key(frame: f64, value: f64) -> Value {
    json!({ "frame": frame, "value": value, "ease": "linear" })
}

/// One axis of the bounce: keyframes at the start, at every wall and at the end, straight lines between.
pub fn bounce(from: f64, direction: f64, reach: f64, speed: f64, frames: f64) -> Vec<(f64, f64)> {
    if reach <= 0.0 || speed <= 0.0 || frames <= 0.0 {
        return vec![(0.0, 0.0)];
    }
    let mut keys = vec![(0.0, from)];
    let mut position = from.clamp(-reach, reach);
    let mut heading = direction;
    let mut frame = 0.0;
    loop {
        let wall = heading * reach;
        let next = frame + (wall - position).abs() / speed;
        if next >= frames {
            keys.push((frames, position + heading * speed * (frames - frame)));
            return keys;
        }
        if next > frame {
            keys.push((next, wall));
        }
        position = wall;
        heading = -heading;
        frame = next;
    }
}

/// `keys` between frames `from` and `to`, counted from `from`.
fn slice(keys: &[(f64, f64)], from: f64, to: f64) -> Vec<(f64, f64)> {
    let at = |frame: f64| -> f64 {
        match keys.iter().position(|(at, _)| *at >= frame) {
            None => keys.last().map_or(0.0, |(_, value)| *value),
            Some(0) => keys.first().map_or(0.0, |(_, value)| *value),
            Some(after) => {
                let (Some(a), Some(b)) = (keys.get(after - 1), keys.get(after)) else {
                    return 0.0;
                };
                a.1 + (b.1 - a.1) * (frame - a.0) / (b.0 - a.0)
            }
        }
    };
    let mut out = vec![(0.0, at(from))];
    out.extend(
        keys.iter()
            .filter(|(frame, _)| *frame > from && *frame < to)
            .map(|(frame, value)| (frame - from, *value)),
    );
    out.push((to - from, at(to)));
    out
}

/// A picture's media for `with_watermark`.
#[derive(Clone, Debug)]
pub struct Logo {
    pub id: String,
    pub name: String,
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub duration: f64,
}

/// `project` with `logo` across frames `start..end` at `look`, shown over `spans` (timeline frames): a new locked
/// top track with a clip per span. The project given is left as it was.
pub fn with_watermark(
    project: &Project,
    start: i64,
    end: i64,
    logo: &Logo,
    spans: &[(i64, i64)],
    look: &Look,
) -> Result<Project, String> {
    let frames = end - start;
    if frames <= 0 || spans.is_empty() {
        return Ok(project.clone());
    }
    let width = f64::from(project.settings.width);
    let height = f64::from(project.settings.height);
    let fps = f64::from(project.settings.fps)
        * if project.settings.ntsc {
            1000.0 / 1001.0
        } else {
            1.0
        };
    let fit = (width / f64::from(logo.width.max(1))).min(height / f64::from(logo.height.max(1)));
    let (_, logo_h, reach) = box_of(
        look,
        width,
        height,
        f64::from(logo.width),
        f64::from(logo.height),
    );
    let scale = logo_h / (f64::from(logo.height) * fit).max(1.0);
    let speed = look.speed * height / fps;
    let still = !look.motion || speed <= 0.0;
    let (from, heading) = start_of(&project.id, reach);
    #[allow(clippy::cast_precision_loss)]
    let total = frames as f64;
    let x = if still {
        vec![(0.0, reach[0])]
    } else {
        bounce(from[0], heading[0], reach[0], speed, total)
    };
    let y = if still {
        vec![(0.0, reach[1])]
    } else {
        bounce(from[1], heading[1], reach[1], speed, total)
    };
    let mut out = serde_json::to_value(project).map_err(|error| error.to_string())?;
    let mut ids: std::collections::HashSet<String> = project
        .tracks
        .iter()
        .map(|one| one.id.clone())
        .chain(project.clips.iter().map(|one| one.id.clone()))
        .chain(project.media.iter().map(|one| one.id.clone()))
        .collect();
    let mut fresh = |base: &str| {
        let mut id = base.to_owned();
        let mut n = 2;
        while ids.contains(&id) {
            id = format!("{base}-{n}");
            n += 1;
        }
        ids.insert(id.clone());
        id
    };
    let media_id = fresh(&logo.id);
    let track_id = fresh(TRACK);
    let media = json!({
        "id": media_id, "name": logo.name, "path": logo.path, "kind": "image",
        "duration": logo.duration, "width": logo.width, "height": logo.height, "fps": 0, "has_audio": false,
    });
    let track =
        json!({ "id": track_id, "kind": "video", "hidden": false, "muted": false, "locked": true });
    let first = |keys: &[(f64, f64)]| keys.first().map_or(0.0, |(_, value)| *value);
    let clips: Vec<Value> = spans
        .iter()
        .map(|(span_start, span_end)| {
            #[allow(clippy::cast_precision_loss)]
            let (a, b) = ((span_start - start) as f64, (span_end - start) as f64);
            let mut clip = json!({
                "id": fresh(TRACK), "track": track_id, "type": "video",
                "name": format!("Watermark: {}", logo.name), "color": "purple",
                "start": span_start, "duration": span_end - span_start, "fade_in": 0, "fade_out": 0,
                "media": media_id, "source_in": 0, "speed": 1, "opacity": look.opacity,
            });
            if let Some(fields) = clip.as_object_mut() {
                if still {
                    fields.insert(
                        "transform".to_owned(),
                        json!({ "x": first(&x), "y": first(&y), "scale": scale, "rotation": 0 }),
                    );
                } else {
                    let (kx, ky) = (slice(&x, a, b), slice(&y, a, b));
                    fields.insert(
                        "transform".to_owned(),
                        json!({ "x": first(&kx), "y": first(&ky), "scale": scale, "rotation": 0 }),
                    );
                    fields.insert(
                        "keyframes".to_owned(),
                        json!({
                            "x": kx.iter().map(|(frame, value)| key(*frame, *value)).collect::<Vec<_>>(),
                            "y": ky.iter().map(|(frame, value)| key(*frame, *value)).collect::<Vec<_>>(),
                        }),
                    );
                }
            }
            clip
        })
        .collect();
    let push = |out: &mut Value, field: &str, items: Vec<Value>| {
        if let Some(Value::Array(list)) = out.get_mut(field) {
            list.extend(items);
        }
    };
    push(&mut out, "media", vec![media]);
    push(&mut out, "tracks", vec![track]);
    push(&mut out, "clips", clips);
    serde_json::from_value(out).map_err(|error| format!("the watermarked timeline: {error}"))
}

/// A picture in the Watermarks folder: a channel's logo.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct DrivePicture {
    pub id: String,
    pub code: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub md5: Option<String>,
}

/// A Watermarks folder picture: `SI_watermark.png` → SI; `InspectorTed_watermark_under.png` → Inspector Ted.
pub fn picture_of(id: &str, file: &str, md5: Option<&str>) -> DrivePicture {
    let stem = match file.rsplit_once('.') {
        Some((stem, ext))
            if !ext.is_empty() && ext.chars().all(|char| char.is_ascii_alphanumeric()) =>
        {
            stem
        }
        _ => file,
    };
    let lower = stem.to_lowercase();
    let cut = lower.find("watermark").map_or(stem, |at| {
        let before = stem.get(..at).unwrap_or(stem);
        before.trim_end_matches(['_', ' ', '-'])
    });
    let code = if cut.trim().is_empty() {
        file.to_owned()
    } else {
        cut.trim().to_owned()
    };
    let mut name = String::new();
    let mut previous: Option<char> = None;
    for char in code.chars() {
        if previous.is_some_and(|before| before.is_ascii_lowercase()) && char.is_ascii_uppercase() {
            name.push(' ');
        }
        name.push(char);
        previous = Some(char);
    }
    DrivePicture {
        id: id.to_owned(),
        code,
        name,
        md5: md5.filter(|md5| !md5.is_empty()).map(str::to_owned),
    }
}

/// A Drive failure in words (library.ts `driveError`).
pub fn drive_error(code: u16, body: &str) -> String {
    let message = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "request failed".to_owned());
    match code {
        401 | 403 => format!("Google Drive refused the sound library ({code}): {message}"),
        404 => "Google Drive can't find the sound library folder (or that file).".to_owned(),
        _ => format!("Google Drive answered {code}: {message}"),
    }
}

/// A Google API URL as this server reaches it: through the relay's Google gateway.
fn google(app: &App, url: &str) -> String {
    let rest = url.strip_prefix("https://").unwrap_or(url);
    format!("{}/v1/google/{rest}", app.relay.url())
}

/// One GET to Google's API through the relay, with the person's sign-in: the answer's bytes.
pub(crate) async fn drive_get(app: &App, url: &str, timeout: Duration) -> Result<Vec<u8>, String> {
    let headers = app.relay.signed_headers().await?;
    if headers.is_empty() {
        if app.accounts.has_session() {
            return Err(format!(
                "{}: {}",
                crate::relay::UNREACHABLE,
                app.accounts.renewal_words()
            ));
        }
        return Err("The sound library and Google Drive need you signed in to Edit.".to_owned());
    }
    let answer = crate::service::request(
        app.relay.http(),
        "Google Drive",
        reqwest::Method::GET,
        &google(app, url),
        headers,
        None,
        timeout,
    )
    .await
    .map_err(|error| error.message().to_owned())?;
    if answer.status != 200 {
        return Err(drive_error(answer.status, &answer.text()));
    }
    Ok(answer.body)
}

fn encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The folder's pictures, by name; looked up again after five minutes.
pub async fn pictures(app: &App, fresh: bool) -> Result<Vec<DrivePicture>, String> {
    if !fresh {
        if let Some((at, kept)) = app.channels.pictures() {
            if now_ms().saturating_sub(at) < 5 * 60_000 {
                return Ok(kept);
            }
        }
    }
    let mut found = Vec::new();
    let mut page = String::new();
    loop {
        let query = format!("'{FOLDER}' in parents and trashed = false");
        let mut url = format!(
            "{DRIVE}/files?q={}&pageSize=200&supportsAllDrives=true&includeItemsFromAllDrives=true&fields=nextPageToken,files(id,name,mimeType,md5Checksum)",
            encode(&query)
        );
        if !page.is_empty() {
            url.push_str(&format!("&pageToken={}", encode(&page)));
        }
        let body = drive_get(app, &url, Duration::from_secs(30)).await?;
        let value: Value = serde_json::from_slice(&body)
            .map_err(|error| format!("Google Drive's answer: {error}"))?;
        for file in value
            .get("files")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let text = |name: &str| file.get(name).and_then(Value::as_str);
            if text("mimeType").is_some_and(|kind| kind.starts_with("image/")) {
                if let (Some(id), Some(name)) = (text("id"), text("name")) {
                    found.push(picture_of(id, name, text("md5Checksum")));
                }
            }
        }
        match value.get("nextPageToken").and_then(Value::as_str) {
            Some(next) => page = next.to_owned(),
            None => break,
        }
    }
    found.sort_by_key(|one| one.name.to_lowercase());
    app.channels.keep_pictures(found.clone());
    Ok(found)
}

/// A folder picture on this computer (`<cache>/watermarks/`), fetched from Drive when it's missing or changed.
async fn logo_file(app: &App, picture: &DrivePicture) -> Result<PathBuf, String> {
    let dir = app.store.cache_dir().join("watermarks");
    let path = dir.join(format!(
        "{}-{}.png",
        picture.id,
        picture.md5.as_deref().unwrap_or("x")
    ));
    let checking = path.clone();
    if blocking(move || std::fs::metadata(&checking).is_ok_and(|meta| meta.len() > 0)).await? {
        return Ok(path);
    }
    let url = format!(
        "{DRIVE}/files/{}?alt=media&supportsAllDrives=true",
        encode(&picture.id)
    );
    let bytes = drive_get(app, &url, Duration::from_secs(60))
        .await
        .map_err(|error| format!("couldn't fetch {}'s watermark: {error}", picture.name))?;
    let writing = path.clone();
    blocking(move || write_file(&writing, &bytes)).await??;
    Ok(path)
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    }
    let mut partial = path.as_os_str().to_owned();
    partial.push(".part");
    let partial = PathBuf::from(partial);
    std::fs::write(&partial, bytes).map_err(|error| error.to_string())?;
    std::fs::rename(&partial, path).map_err(|error| error.to_string())
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| format!("this crashed ({error}); this is a bug in Edit"))
}

/// A mark's picture on this computer and what it's called, from Drive or Edit's cloud.
pub async fn picture_file(
    app: &App,
    picture: &Picture,
) -> Result<(PathBuf, String, String), String> {
    match picture {
        Picture::Upload {
            channel,
            sha256,
            ext,
        } => {
            let path = app
                .store
                .cache_dir()
                .join("watermarks")
                .join(format!("{sha256}.{ext}"));
            let checking = path.clone();
            let there =
                blocking(move || std::fs::metadata(&checking).is_ok_and(|meta| meta.len() > 0))
                    .await?;
            if !there {
                app.cloud
                    .download(&upload_key(channel, sha256, ext), &path, None)
                    .await
                    .map_err(|error| error.message().to_owned())?;
            }
            Ok((
                path,
                sha256.chars().take(8).collect(),
                "The channel's".to_owned(),
            ))
        }
        Picture::Drive { id } => {
            let mut found = pictures(app, false)
                .await?
                .into_iter()
                .find(|one| &one.id == id);
            if found.is_none() {
                found = pictures(app, true)
                    .await?
                    .into_iter()
                    .find(|one| &one.id == id);
            }
            let Some(found) = found else {
                return Err("that channel's watermark isn't in the Watermarks folder any more: pick it again".to_owned());
            };
            let path = logo_file(app, &found).await?;
            Ok((path, found.code.clone(), format!("{}'s", found.name)))
        }
    }
}

/// A channel's watermark picture on this computer, for its page: `None` when it has none.
pub async fn channel_picture(app: &App, channel: &Value) -> Result<Option<PathBuf>, String> {
    let Some((picture, _)) = mark_for(channel).as_deref().and_then(read_mark) else {
        return Ok(None);
    };
    Ok(Some(picture_file(app, &picture).await?.0))
}

/// A picture's file type from its first bytes (PNG, JPEG, WebP); `None` for anything else.
pub fn picture_type(bytes: &[u8]) -> Option<&'static str> {
    let starts = |values: &[u8]| bytes.get(..values.len()) == Some(values);
    if starts(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) {
        Some("png")
    } else if starts(&[0xff, 0xd8, 0xff]) {
        Some("jpg")
    } else if starts(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("webp")
    } else {
        None
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A picture's size, read by the engine; refused in words when it isn't one (or smaller than 8×8).
async fn probe_picture(path: &Path) -> ApiResult<edit_engine::media::Probe> {
    let probing = path.to_path_buf();
    let probe = blocking(move || edit_engine::media::probe(&probing))
        .await
        .map_err(crate::http::error::failed)?;
    match probe {
        Ok(probe)
            if probe.kind == edit_core::MediaKind::Image
                && probe.width >= 8
                && probe.height >= 8 =>
        {
            Ok(probe)
        }
        _ => Err(bad(
            "That picture couldn't be read: try a PNG with a transparent background.",
        )),
    }
}

/// A picture uploaded on a channel's page as its watermark: kept in Edit's cloud by its content, and the channel
/// pointed at it. The channel as it is now.
pub async fn upload_watermark(app: &Arc<App>, key: &str, bytes: Vec<u8>) -> ApiResult<Value> {
    let Some(ext) = picture_type(&bytes) else {
        return Err(bad("A watermark is a PNG, JPEG or WebP picture."));
    };
    let sha256 = sha256_hex(&bytes);
    let path = app
        .store
        .cache_dir()
        .join("watermarks")
        .join(format!("{sha256}.{ext}"));
    let (writing, kept) = (path.clone(), bytes);
    blocking(move || write_file(&writing, &kept))
        .await
        .and_then(|written| written)
        .map_err(crate::http::error::failed)?;
    let probe = probe_picture(&path).await?;
    app.cloud
        .upload_file(&path, &upload_key(key, &sha256, ext), None, None)
        .await
        .map_err(|error| channels::asked(error.message()))?;
    diag::info(
        "watermark",
        &format!(
            "{key}: a {}×{} {ext} uploaded as its watermark ({})",
            probe.width,
            probe.height,
            sha256.chars().take(12).collect::<String>()
        ),
    );
    set_watermark(
        app,
        key,
        json!({ "watermark": { "sha256": sha256, "ext": ext } }),
    )
    .await
}

/// A channel's watermark changed (its picture, or its look): the channel back.
pub async fn set_watermark(app: &App, key: &str, change: Value) -> ApiResult<Value> {
    channels::need_teacher(app)?;
    let mut args = Map::new();
    args.insert("key".to_owned(), Value::String(key.to_owned()));
    if let Value::Object(change) = change {
        args.extend(change);
    }
    let channel = channels::mutation(app, "channels:setChannel", Value::Object(args)).await?;
    app.channels.forget();
    Ok(channel)
}

/// What a project's Export dialog offers: a channel's project its channel's logo first, then the other channels'
/// and the folder's pictures no channel has; a project of no channel every picture, by its linked channel's name.
pub fn offer_for(
    app: &App,
    project_channel: Option<&str>,
    given: &[DrivePicture],
    picked: &[String],
) -> ApiResult<Value> {
    let known = app.channels.known();
    let shown =
        |one: &DrivePicture, name: &str| json!({ "id": one.id, "code": one.code, "name": name });
    let visible = |one: &&Value| {
        one.get("archived") != Some(&Value::Bool(true))
            && one.get("masked") != Some(&Value::Bool(true))
    };
    let by_name = |a: &Value, b: &Value| {
        let name = |one: &Value| {
            one.get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        name(a).cmp(&name(b))
    };
    if let Some(key) = project_channel.filter(|key| !key.is_empty()) {
        let Some(channel) = app.channels.channel_of(Some(key)) else {
            return Err(bad("Its channel couldn't be read: try again in a moment."));
        };
        let logo_of = |one: &Value| -> Option<Value> {
            let mark = mark_for(one)?;
            let code = if one.get("watermarkUpload").is_some_and(Value::is_object) {
                title_of(one).to_owned()
            } else {
                let id = one.get("watermark").and_then(Value::as_str)?;
                given.iter().find(|picture| picture.id == id)?.code.clone()
            };
            Some(json!({ "id": mark, "code": code, "name": title_of(one) }))
        };
        let mine: Vec<Value> = logo_of(&channel).into_iter().collect();
        let mut others: Vec<Value> = known
            .iter()
            .filter(|one| key_of(one) != key_of(&channel))
            .filter(visible)
            .filter_map(logo_of)
            .collect();
        others.sort_by(by_name);
        let linked: std::collections::HashSet<&str> = known
            .iter()
            .filter_map(|one| one.get("watermark").and_then(Value::as_str))
            .collect();
        let mut loose: Vec<Value> = given
            .iter()
            .filter(|one| !linked.contains(one.id.as_str()))
            .map(|one| shown(one, &one.name))
            .collect();
        loose.sort_by(by_name);
        let usual = mine
            .first()
            .and_then(|one| one.get("id"))
            .cloned()
            .unwrap_or(Value::Null);
        let mut channels = mine;
        channels.extend(others);
        channels.extend(loose);
        return Ok(json!({
            "channel": { "key": key_of(&channel), "name": title_of(&channel) },
            "channels": channels,
            "usual": usual,
        }));
    }
    let linked: std::collections::HashMap<&str, &str> = known
        .iter()
        .filter(visible)
        .filter_map(|one| Some((one.get("watermark").and_then(Value::as_str)?, title_of(one))))
        .collect();
    let mut named: Vec<Value> = given
        .iter()
        .map(|one| {
            shown(
                one,
                linked.get(one.id.as_str()).copied().unwrap_or(&one.name),
            )
        })
        .collect();
    named.sort_by(by_name);
    let mut counts: Vec<(String, usize)> = Vec::new();
    for id in picked {
        if named
            .iter()
            .any(|one| one.get("id").and_then(Value::as_str) == Some(id))
        {
            match counts.iter_mut().find(|(one, _)| one == id) {
                Some((_, count)) => *count += 1,
                None => counts.push((id.clone(), 1)),
            }
        }
    }
    let most = counts
        .iter()
        .max_by_key(|(_, count)| *count)
        .map(|(id, _)| id.clone());
    let usual = most.or_else(|| {
        named
            .iter()
            .filter_map(|one| one.get("id").and_then(Value::as_str))
            .find(|id| linked.contains_key(id))
            .map(str::to_owned)
    });
    Ok(json!({ "channel": null, "channels": named, "usual": usual }))
}

/// The watermark each project's last share went with on this computer (`<home>/reviews.json` `shareWatermark`).
pub fn share_watermarks(home: &Path) -> Vec<String> {
    std::fs::read_to_string(home.join("reviews.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| {
            value
                .get("shareWatermark")
                .and_then(Value::as_object)
                .cloned()
        })
        .map(|picked| {
            picked
                .values()
                .filter_map(|one| one.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// What a preview of a channel's watermark asks.
#[derive(Clone, Debug, Default)]
pub struct PreviewAsk {
    pub bytes: Option<Vec<u8>>,
    pub opacity: Option<f64>,
    pub size: Option<f64>,
    pub speed: Option<f64>,
    pub motion: Option<bool>,
    pub project: Option<String>,
    pub time: Option<f64>,
    pub frame: Option<f64>,
    pub max_side: Option<f64>,
}

/// A rendered preview.
pub struct Preview {
    pub png: Vec<u8>,
    pub frame: i64,
    pub time: f64,
    pub project: Option<(String, String)>,
    pub look: Look,
}

/// Renders a frame with `channel`'s watermark (or the picture asked, before it's uploaded) as the export draws it,
/// over the project asked, else the channel's newest one here, else a 1080p dark backdrop. Nothing is saved.
pub async fn preview(app: &Arc<App>, channel: &Value, ask: PreviewAsk) -> ApiResult<Preview> {
    let base = channel
        .get("watermarkLook")
        .filter(|look| !look.is_null())
        .map_or(HOUSE_LOOK, |look| Look::of(Some(look)));
    let look = Look {
        opacity: ask.opacity.unwrap_or(base.opacity),
        size: ask.size.unwrap_or(base.size),
        speed: ask.speed.unwrap_or(base.speed),
        motion: ask.motion.unwrap_or(base.motion),
    };
    for (name, low, high) in LOOK_RANGE {
        let value = look.get(name);
        if !value.is_finite() || value < low || value > high {
            return Err(bad(format!(
                "{name} is between {} and {}",
                js_number(low),
                js_number(high)
            )));
        }
    }
    let (path, code) = match ask.bytes {
        Some(bytes) => {
            let Some(ext) = picture_type(&bytes) else {
                return Err(bad("A watermark is a PNG, JPEG or WebP picture."));
            };
            let sha256 = sha256_hex(&bytes);
            let path = app
                .store
                .cache_dir()
                .join("watermarks")
                .join(format!("preview-{}.{ext}", sha256.chars().take(16).collect::<String>()));
            let writing = path.clone();
            blocking(move || write_file(&writing, &bytes))
                .await
                .and_then(|written| written)
                .map_err(crate::http::error::failed)?;
            (path, sha256.chars().take(8).collect::<String>())
        }
        None => match channel_picture(app, channel).await.map_err(bad)? {
            Some(path) => (path, key_of(channel).to_owned()),
            None => {
                return Err(ApiError::new(
                    StatusCode::NOT_FOUND,
                    format!(
                        "{} has no watermark yet: upload one first, or pass --file to preview a picture.",
                        title_of(channel)
                    ),
                ))
            }
        },
    };
    let probe = probe_picture(&path).await?;
    let logo = Logo {
        id: format!("watermark-{}", code.to_lowercase()),
        name: format!("{} watermark", title_of(channel)),
        path: path.display().to_string(),
        width: probe.width,
        height: probe.height,
        duration: probe.duration,
    };
    #[allow(clippy::cast_possible_truncation)]
    let max_side = ask.max_side.unwrap_or(1280.0).round().clamp(64.0, 4096.0) as u32;
    let target = {
        let (app, key, asked) = (
            Arc::clone(app),
            key_of(channel).to_owned(),
            ask.project.clone(),
        );
        blocking(move || -> ApiResult<Option<crate::store::Live>> {
            if let Some(id) = asked {
                return app.store.get(&id).map(Some).ok_or_else(|| {
                    ApiError::new(StatusCode::NOT_FOUND, format!("no project {id}"))
                });
            }
            Ok(app
                .store
                .visible()
                .into_iter()
                .filter(|one| one.channel.as_deref() == Some(key.as_str()))
                .filter_map(|one| app.store.get(&one.id))
                .find(|live| !live.project.clips.is_empty()))
        })
        .await
        .map_err(crate::http::error::failed)??
    };
    #[allow(clippy::cast_possible_truncation)]
    let floor = |value: f64| value.max(0.0).floor() as i64;
    let (project, frame, fps, named) = match target {
        Some(live) => {
            let project = (*live.project).clone();
            let fps = f64::from(project.settings.fps)
                * if project.settings.ntsc {
                    1000.0 / 1001.0
                } else {
                    1.0
                };
            let total = project.duration().max(1);
            #[allow(clippy::cast_possible_truncation)]
            let ten = (10.0 * fps).round() as i64;
            let frame = match (ask.frame, ask.time) {
                (Some(frame), _) => floor(frame),
                (None, Some(time)) => floor(time * fps),
                (None, None) => ten.min((total - 1).max(0)),
            };
            let named = Some((project.id.clone(), project.name.clone()));
            (project, frame, fps, named)
        }
        None => {
            let mut backdrop = Project::new(
                key_of(channel).to_owned(),
                title_of(channel).to_owned(),
                edit_core::Settings {
                    width: 1920,
                    height: 1080,
                    fps: 30,
                    ntsc: false,
                },
            );
            let frame = match (ask.frame, ask.time) {
                (Some(frame), _) => floor(frame),
                (None, Some(time)) => floor(time * 30.0),
                (None, None) => 300,
            };
            let end = (frame + 1).max(600);
            let track = backdrop
                .tracks
                .first()
                .map(|track| track.id.clone())
                .unwrap_or_default();
            let mut value = serde_json::to_value(&backdrop)
                .map_err(|error| crate::http::error::failed(error.to_string()))?;
            if let Some(Value::Array(clips)) = value.get_mut("clips") {
                clips.push(json!({
                    "id": "backdrop", "track": track, "type": "solid", "name": "Backdrop", "color": "blue",
                    "start": 0, "duration": end, "fade_in": 0, "fade_out": 0, "fill": [0.11, 0.12, 0.14, 1], "opacity": 1,
                }));
            }
            backdrop = serde_json::from_value(value)
                .map_err(|error| crate::http::error::failed(error.to_string()))?;
            (backdrop, frame, 30.0, None)
        }
    };
    let end = (frame + 1).max(project.duration()).max(1);
    let marked = with_watermark(&project, 0, end, &logo, &[(0, end)], &look)
        .map_err(crate::http::error::failed)?;
    let images = app
        .frames
        .renderer()
        .render(marked, vec![frame], max_side)
        .await
        .map_err(crate::http::error::failed)?;
    let image = images
        .into_iter()
        .next()
        .ok_or_else(|| crate::http::error::failed("nothing was rendered"))?;
    let png = blocking(move || edit_engine::render::encode_png(&image))
        .await
        .map_err(crate::http::error::failed)?
        .map_err(crate::http::error::failed)?;
    #[allow(clippy::cast_precision_loss)]
    let time = ((frame as f64 / fps) * 100.0).round() / 100.0;
    Ok(Preview {
        png,
        frame,
        time,
        project: named,
        look,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_round_trip() {
        let drive = Picture::Drive {
            id: "abc_123".to_owned(),
        };
        assert_eq!(mark_of(&drive, None), "abc_123");
        assert_eq!(mark_of(&drive, Some(&HOUSE_LOOK)), "abc_123");
        let look = Look {
            opacity: 0.2,
            size: 0.1,
            speed: 0.0,
            motion: false,
        };
        let mark = mark_of(&drive, Some(&look));
        assert_eq!(mark, "abc_123~0.2,0.1,0,0");
        assert_eq!(read_mark(&mark), Some((drive, look)));
        let sha = "a".repeat(64);
        let upload = format!("up/drin/{sha}.png");
        assert!(matches!(
            read_mark(&upload),
            Some((Picture::Upload { .. }, _))
        ));
        assert!(read_mark("abc~5,0.1,0,1").is_none());
        assert!(read_mark("not a mark!").is_none());
    }

    #[test]
    fn folder_pictures_are_named_from_their_files() {
        assert_eq!(picture_of("1", "SI_watermark.png", None).code, "SI");
        let ted = picture_of("2", "InspectorTed_watermark_under.png", Some("m"));
        assert_eq!(ted.code, "InspectorTed");
        assert_eq!(ted.name, "Inspector Ted");
    }

    #[test]
    fn looks_are_checked_and_the_house_look_is_none() {
        assert_eq!(
            look_of(&json!({ "opacity": 0.1, "size": 0.14, "speed": 0.04, "motion": true }))
                .unwrap(),
            None
        );
        assert!(
            look_of(&json!({ "opacity": 2, "size": 0.14, "speed": 0.04, "motion": true })).is_err()
        );
        assert!(look_of(&json!({ "opacity": 0.5 })).is_err());
    }

    #[test]
    fn the_bounce_turns_at_the_walls() {
        let keys = bounce(0.0, 1.0, 10.0, 1.0, 35.0);
        assert_eq!(keys.first(), Some(&(0.0, 0.0)));
        assert!(keys.contains(&(10.0, 10.0)));
        assert!(keys.contains(&(30.0, -10.0)));
        assert_eq!(keys.last(), Some(&(35.0, -5.0)));
        let cut = slice(&keys, 5.0, 15.0);
        assert_eq!(cut.first(), Some(&(0.0, 5.0)));
        assert_eq!(cut.last(), Some(&(10.0, 5.0)));
    }

    #[test]
    fn units_match_the_pages() {
        // As @edit/types/watermark's `unit` gives them (FNV-1a over UTF-16).
        let value = unit("p1", 1);
        assert!((0.0..1.0).contains(&value));
        assert!((unit("p1", 1) - value).abs() < f64::EPSILON);
    }

    #[test]
    fn pictures_are_told_by_their_first_bytes() {
        assert_eq!(picture_type(b"\x89PNG\r\n\x1a\nrest"), Some("png"));
        assert_eq!(picture_type(b"\xff\xd8\xff\xe0"), Some("jpg"));
        assert_eq!(picture_type(b"RIFF\0\0\0\0WEBPVP8 "), Some("webp"));
        assert_eq!(picture_type(b"GIF89a"), None);
    }
}
