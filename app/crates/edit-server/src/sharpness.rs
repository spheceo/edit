//! How close a source's picture can be taken (#161, framing.ts `holdsClip`/`capZoom`/`zoomPastSourceIssues`), and
//! how sharp it really is: a 1080p file can be a soft re-upload of a 480p or 720p original, upscaled on the way, its
//! declared size promising pixels it hasn't got (Dec 1–10: 48 of 253 clips zoomed past 1.2×, a lesson's 1.3–2× zoom
//! on an already cropped, soft re-upload).
//!
//! - **The cap.** A source pixel spreads over at most `MOST_UPSCALE` of the frame's (720p holds ~1.33× the filled
//!   frame at 1080p, 1080p 2×), and a subtle punch-in (`SUBTLE`, the channel lesson's 1.08–1.15) is always held.
//!   A crop is composition, not a punch-in: the scale that fills the frame with what's left of a cropped picture is
//!   allowed, and the cap is over it. Designed pictures (an effect's render, a framed photo, a see-through or cleaned
//!   copy, the Windows screen) are left alone.
//! - **The real resolution.** The middles of a few of a video's frames are taken apart by frequency (`spectrum`,
//!   rows and columns at the file's own pixels): a picture upscaled from 480p has next to no
//!   detail past 480p's finest, a sharp one's falls off gently (`frame_share`). The source's real size is the median
//!   of its frames that have detail to judge (a black or flat frame says nothing). Under
//!   `SOFT_SHARE` of its declared size it's a soft source: its cap is what its real pixels hold, and its subtle
//!   punch-in shrinks to `SOFT_SUBTLE` (a soft 480p upscale rests at fill, near 1.05×, never 1.15× or the 1.3–2× its
//!   declared 1080p would allow). Measured once per file (its path and size), kept in `<cache>/sharpness.json`.
//! - **Where it's used.** `apply_edit_plan` lowers every zoom past what its source holds (its punch-in's shape kept,
//!   only its closest point at the cap) and says so (`zoom_capped`); the audit's `zoom_past_source` names footage
//!   resting or punched in past it, a soft source's issue saying what it really is (`effective`).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use edit_core::{Clip, ClipContent, Media, MediaKind, Project};
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::App;

/// A source pixel spreads over at most this many of the frame's.
pub const MOST_UPSCALE: f64 = 2.0;
/// A punch-in this close (÷ the filled frame) is subtle, held by any sharp source.
pub const SUBTLE: f64 = 1.15;
/// A soft source's subtle punch-in: it rests at fill, near enough.
pub const SOFT_SUBTLE: f64 = 1.05;
/// Under this share of its declared size, a source is soft (an upscale).
pub const SOFT_SHARE: f64 = 0.8;
/// A frame whose finest detail is within this of its coarse (dB) is sharp.
const SHARP_DB: f64 = -21.0;
/// A soft frame's real size: where its detail comes within this of its floor (dB)...
const FLOOR_DB: f64 = 6.0;
/// ...or falls this far under its coarse detail's power law (dB), whichever is first.
const FALL_DB: f64 = 7.0;
/// A frame with less detail than this (mean step between neighbours, 0–255) says nothing about its sharpness.
const DETAIL_FLOOR: f64 = 0.25;
/// The window of each frame judged (its middle, at its own pixels: never resampled before the look).
const WINDOW: (usize, usize) = (1024, 576);
/// The frames of a video read.
const SAMPLES: usize = 5;
/// The most files measured in one look before an audit (the rest at the next).
const MOST_AT_ONCE: usize = 6;
/// The longest one look before an audit measures for.
const LOOK_FOR: Duration = Duration::from_secs(20);

/// What a file was measured as: its real size as a share of its declared one (1: as sharp as it says), or `None` when
/// it couldn't be told (no frame with detail, not on this computer).
type Known = Option<f64>;

static KNOWN: LazyLock<Mutex<HashMap<String, Known>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static LOADED: LazyLock<Mutex<Vec<PathBuf>>> = LazyLock::new(|| Mutex::new(Vec::new()));

fn cache_file(cache: &Path) -> PathBuf {
    cache.join("sharpness.json")
}

/// A file's key: its path and size (a file replaced in place is measured again).
fn key_of(media: &Media) -> Option<String> {
    let size = std::fs::metadata(&media.path).ok()?.len();
    Some(format!("{}\u{0}{size}", media.path))
}

/// What `<cache>/sharpness.json` keeps, read once per cache folder.
fn load(cache: &Path) {
    let mut loaded = LOADED.lock();
    if loaded.iter().any(|one| one == cache) {
        return;
    }
    loaded.push(cache.to_path_buf());
    let Ok(text) = std::fs::read_to_string(cache_file(cache)) else {
        return;
    };
    let Ok(Value::Object(kept)) = serde_json::from_str::<Value>(&text) else {
        return;
    };
    let mut known = KNOWN.lock();
    for (key, value) in kept {
        known.entry(key).or_insert_with(|| value.as_f64());
    }
}

fn keep(cache: &Path, key: &str, share: Known) {
    KNOWN.lock().insert(key.to_owned(), share);
    let mut kept: BTreeMap<String, Value> = std::fs::read_to_string(cache_file(cache))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    kept.insert(
        key.to_owned(),
        share.map_or(Value::Null, |share| json!(share)),
    );
    let _ = std::fs::create_dir_all(cache);
    let _ = crate::files::write_atomic(
        &cache_file(cache),
        Value::Object(kept.into_iter().collect())
            .to_string()
            .as_bytes(),
    );
}

/// A file's real size as a share of its declared one, when it's been measured and told (1: sharp).
pub fn share_of(media: &Media) -> Option<f64> {
    let key = key_of(media)?;
    KNOWN.lock().get(&key).copied().flatten()
}

/// Remembers a file's measure (tests, and a file measured elsewhere).
pub fn remember(media: &Media, share: Option<f64>) {
    if let Some(key) = key_of(media) {
        KNOWN.lock().insert(key, share);
    }
}

// ------------------------------------------------------------------------------------------------ measuring

/// A picture's brightness, one value a pixel (0–255).
#[derive(Clone, Debug)]
pub struct Luma {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<f32>,
}

impl Luma {
    fn at(&self, x: usize, y: usize) -> f32 {
        self.pixels
            .get(
                y.min(self.height.saturating_sub(1)) * self.width
                    + x.min(self.width.saturating_sub(1)),
            )
            .copied()
            .unwrap_or(0.0)
    }
}

/// The picture's detail: the mean step between neighbouring pixels, across and down.
pub fn detail(image: &Luma) -> f64 {
    let (w, h) = (image.width, image.height);
    if w < 2 || h < 2 {
        return 0.0;
    }
    let mut sum = 0.0_f64;
    for y in 0..h - 1 {
        for x in 0..w - 1 {
            let here = image.at(x, y);
            sum += f64::from((image.at(x + 1, y) - here).abs() + (image.at(x, y + 1) - here).abs());
        }
    }
    #[allow(clippy::cast_precision_loss)]
    let count = ((w - 1) * (h - 1)) as f64;
    sum / count
}

/// `image` resized to `width` × `height`: averaged over each new pixel's area going down, bilinear going up.
pub fn resize(image: &Luma, width: usize, height: usize) -> Luma {
    let (sw, sh) = (image.width.max(1), image.height.max(1));
    let (width, height) = (width.max(1), height.max(1));
    #[allow(clippy::cast_precision_loss)]
    let (fx, fy) = (sw as f64 / width as f64, sh as f64 / height as f64);
    let mut pixels = Vec::with_capacity(width * height);
    if fx >= 1.0 && fy >= 1.0 {
        // Down: each new pixel the mean of the old ones it covers (their covered share weighed).
        for y in 0..height {
            #[allow(clippy::cast_precision_loss)]
            let (top, bottom) = (y as f64 * fy, (y + 1) as f64 * fy);
            for x in 0..width {
                #[allow(clippy::cast_precision_loss)]
                let (left, right) = (x as f64 * fx, (x + 1) as f64 * fx);
                let (mut sum, mut weight) = (0.0_f64, 0.0_f64);
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                for sy in top.floor() as usize..(bottom.ceil() as usize).min(sh) {
                    #[allow(clippy::cast_precision_loss)]
                    let wy = (bottom.min((sy + 1) as f64) - top.max(sy as f64)).max(0.0);
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    for sx in left.floor() as usize..(right.ceil() as usize).min(sw) {
                        #[allow(clippy::cast_precision_loss)]
                        let wx = (right.min((sx + 1) as f64) - left.max(sx as f64)).max(0.0);
                        sum += f64::from(image.at(sx, sy)) * wx * wy;
                        weight += wx * wy;
                    }
                }
                #[allow(clippy::cast_possible_truncation)]
                pixels.push(if weight > 0.0 {
                    (sum / weight) as f32
                } else {
                    0.0
                });
            }
        }
    } else {
        // Up: bilinear between the old pixels' centres.
        for y in 0..height {
            #[allow(clippy::cast_precision_loss)]
            let sy = ((y as f64 + 0.5) * fy - 0.5).clamp(0.0, (sh - 1) as f64);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let (y0, ty) = (sy.floor() as usize, sy - sy.floor());
            for x in 0..width {
                #[allow(clippy::cast_precision_loss)]
                let sx = ((x as f64 + 0.5) * fx - 0.5).clamp(0.0, (sw - 1) as f64);
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let (x0, tx) = (sx.floor() as usize, sx - sx.floor());
                let top =
                    f64::from(image.at(x0, y0)) * (1.0 - tx) + f64::from(image.at(x0 + 1, y0)) * tx;
                let bottom = f64::from(image.at(x0, y0 + 1)) * (1.0 - tx)
                    + f64::from(image.at(x0 + 1, y0 + 1)) * tx;
                #[allow(clippy::cast_possible_truncation)]
                pixels.push((top * (1.0 - ty) + bottom * ty) as f32);
            }
        }
    }
    Luma {
        width,
        height,
        pixels,
    }
}

/// The side of the stretches whose spectrum is read (rows and columns of the window's middle).
const SPAN: usize = 512;

/// An in-place radix-2 FFT of `re` + i·`im` (their length a power of two).
fn fft(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        #[allow(clippy::cast_precision_loss)]
        let angle = -2.0 * std::f64::consts::PI / len as f64;
        let (wr, wi) = (angle.cos(), angle.sin());
        for start in (0..n).step_by(len) {
            let (mut cr, mut ci) = (1.0, 0.0);
            for k in 0..len / 2 {
                let (a, b) = (start + k, start + k + len / 2);
                let (Some(&br), Some(&bi)) = (re.get(b), im.get(b)) else {
                    return;
                };
                let (tr, ti) = (br * cr - bi * ci, br * ci + bi * cr);
                let (Some(&ar), Some(&ai)) = (re.get(a), im.get(a)) else {
                    return;
                };
                if let (Some(x), Some(y)) = (re.get_mut(b), im.get_mut(b)) {
                    *x = ar - tr;
                    *y = ai - ti;
                }
                if let (Some(x), Some(y)) = (re.get_mut(a), im.get_mut(a)) {
                    *x = ar + tr;
                    *y = ai + ti;
                }
                (cr, ci) = (cr * wr - ci * wi, cr * wi + ci * wr);
            }
        }
        len <<= 1;
    }
}

/// The picture's power at each frequency (`SPAN / 2` bins, bin k at k / (SPAN/2) of the Nyquist frequency), averaged
/// over the window's middle rows and columns, each stretch windowed (Hann) and its mean taken out. `None` when the
/// picture is smaller than a stretch.
pub fn spectrum(image: &Luma) -> Option<Vec<f64>> {
    let (w, h) = (image.width, image.height);
    if w < SPAN && h < SPAN {
        return None;
    }
    let mut power = vec![0.0_f64; SPAN / 2];
    let mut lines = 0_u32;
    #[allow(clippy::cast_precision_loss)]
    let hann: Vec<f64> = (0..SPAN)
        .map(|i| 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / (SPAN - 1) as f64).cos())
        .collect();
    let mut take = |values: Vec<f64>| {
        #[allow(clippy::cast_precision_loss)]
        let mean = values.iter().sum::<f64>() / values.len() as f64;
        let mut re: Vec<f64> = values
            .iter()
            .zip(&hann)
            .map(|(value, weight)| (value - mean) * weight)
            .collect();
        let mut im = vec![0.0; SPAN];
        fft(&mut re, &mut im);
        for (k, slot) in power.iter_mut().enumerate() {
            let (r, i) = (
                re.get(k + 1).copied().unwrap_or(0.0),
                im.get(k + 1).copied().unwrap_or(0.0),
            );
            *slot += r * r + i * i;
        }
        lines += 1;
    };
    if w >= SPAN {
        let x0 = (w - SPAN) / 2;
        for y in (0..h).step_by(2) {
            take((x0..x0 + SPAN).map(|x| f64::from(image.at(x, y))).collect());
        }
    }
    if h >= SPAN {
        let y0 = (h - SPAN) / 2;
        for x in (0..w).step_by(2) {
            take((y0..y0 + SPAN).map(|y| f64::from(image.at(x, y))).collect());
        }
    }
    if lines == 0 {
        return None;
    }
    for slot in &mut power {
        *slot /= f64::from(lines);
    }
    Some(power)
}

/// The mean power between `from` and `to` (shares of the Nyquist frequency).
fn band(power: &[f64], from: f64, to: f64) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let bins = power.len() as f64;
    let picked: Vec<f64> = power
        .iter()
        .enumerate()
        .filter(|(k, _)| {
            #[allow(clippy::cast_precision_loss)]
            let at = (*k + 1) as f64 / bins;
            at > from && at <= to
        })
        .map(|(_, value)| *value)
        .collect();
    if picked.is_empty() {
        return 0.0;
    }
    #[allow(clippy::cast_precision_loss)]
    let mean = picked.iter().sum::<f64>() / picked.len() as f64;
    mean
}

/// A level in decibels.
fn db(power: f64) -> f64 {
    10.0 * power.max(1e-12).log10()
}

/// A frame's real size as a share of its own (1: sharp), or `None` when it has too little detail to tell. Read from
/// its spectrum (calibrated on the team's footage, Dec 15: a 1080p bodycam's finest detail sits 18 dB under its
/// coarse detail, a sharp test picture's 16; the same footage upscaled from 720p or 480p, re-encoded or not, 24–26,
/// a 388 kb/s interrogation 27, night footage upscaled from 480p 33–37):
/// - sharp: its finest detail (0.75–0.95 of the Nyquist frequency) within `SHARP_DB` of its coarse (0.1);
/// - else soft, its real size where its detail falls within `FLOOR_DB` of that floor, or (earlier) falls `FALL_DB`
///   under the power law its coarse detail follows (0.1 to 0.2): an upscale's spectrum drops off a cliff at the size
///   it came from, a picture's own falls gently.
pub fn frame_share(image: &Luma) -> Option<f64> {
    if detail(image) < DETAIL_FLOOR {
        return None;
    }
    let power = spectrum(image)?;
    let coarse = band(&power, 0.08, 0.12);
    if coarse <= 0.0 {
        return None;
    }
    let level = |from: f64, to: f64| db(band(&power, from, to)) - db(coarse);
    let finest = level(0.75, 0.95);
    if finest > SHARP_DB {
        return Some(1.0);
    }
    let per_octave = level(0.18, 0.22);
    let mut floor_at = None;
    let mut fall_at = None;
    #[allow(clippy::cast_precision_loss)]
    for step in 0..=26 {
        let at = 0.3 + 0.025 * f64::from(step);
        let here = level(at - 0.025, at + 0.025);
        if floor_at.is_none() && here <= finest + FLOOR_DB {
            floor_at = Some(at);
        }
        if fall_at.is_none() && per_octave * (at / 0.1).log2() - here >= FALL_DB {
            fall_at = Some(at);
        }
    }
    let at = match (floor_at, fall_at) {
        (Some(floor), Some(fall)) => floor.min(fall),
        (one, other) => one.or(other).unwrap_or(0.85),
    };
    Some(at.clamp(1.0 / 3.0, 0.85))
}

/// The middle of the frames' shares (the smaller of the two middle ones for an even count), or `None` with fewer than
/// two told (one may be a title card).
pub fn source_share(frames: &[Option<f64>]) -> Option<f64> {
    let mut told: Vec<f64> = frames.iter().flatten().copied().collect();
    if told.len() < 2.min(frames.len()) || told.is_empty() {
        return None;
    }
    told.sort_by(f64::total_cmp);
    told.get((told.len() - 1) / 2).copied()
}

/// The brightness of the middle of `media`'s frame at `time`, at its own pixels: FFmpeg's luma plane as the file holds
/// it (no colour matrix between, which would let sharp colour edges pass for detail), cropped to `WINDOW`. Blocking.
pub fn frame_luma(media: &Media, time: f64) -> Option<Luma> {
    let (window_w, window_h) = WINDOW;
    let crop = format!("crop=w='min({window_w},iw)':h='min({window_h},ih)'");
    let output = edit_engine::util::ffmpeg_command()
        .args([
            "-v",
            "error",
            "-nostdin",
            "-ss",
            &format!("{:.3}", time.max(0.0)),
            "-i",
        ])
        .arg(&media.path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            &crop,
            "-pix_fmt",
            "gray",
            "-f",
            "rawvideo",
            "-",
        ])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let (w, h) = (media.width as usize, media.height as usize);
    // As declared, or turned (a phone's portrait footage).
    let size = [
        (window_w.min(w), window_h.min(h)),
        (window_w.min(h), window_h.min(w)),
    ]
    .into_iter()
    .find(|(cw, ch)| cw * ch == output.stdout.len() && *cw > 0)?;
    Some(Luma {
        width: size.0,
        height: size.1,
        pixels: output.stdout.iter().map(|byte| f32::from(*byte)).collect(),
    })
}

/// Measures a video file's real size (blocking: reads a few frames' middles).
pub fn measure(media: &Media) -> Option<f64> {
    if media.kind != MediaKind::Video || media.width < 64 || media.height < 64 {
        return None;
    }
    let length = media.duration.max(0.0);
    #[allow(clippy::cast_precision_loss)]
    let frames: Vec<Option<f64>> = (0..SAMPLES)
        .map(|at| {
            let time = length * (0.1 + 0.8 * at as f64 / (SAMPLES - 1) as f64);
            frame_share(&frame_luma(media, time)?)
        })
        .collect();
    source_share(&frames)
}

/// Measures, within a bound, the project's footage on screen not measured yet (before an audit). Never fails what
/// asked; a file not on this computer stays unknown.
pub async fn ensure(app: &Arc<App>, project: &Project) {
    let cache = app.store.cache_dir();
    // Each with the file its picture is measured in: a sparse cleaned copy's filler holds none, so its original's
    // (edit-core cleaned.rs), kept under the copy's key.
    let mut wanted: Vec<(Media, Media)> = Vec::new();
    for clip in &project.clips {
        let ClipContent::Video { media, .. } = &clip.content else {
            continue;
        };
        let Some(media) = project.media(media) else {
            continue;
        };
        if media.kind == MediaKind::Video
            && designed(media, clip).is_none()
            && !wanted.iter().any(|(one, _)| one.path == media.path)
        {
            if let Some(read) = project.picture_through(media, 0.0, media.duration) {
                wanted.push((media.clone(), read.clone()));
            }
        }
    }
    let _ = tokio::task::spawn_blocking(move || {
        load(&cache);
        let began = Instant::now();
        let mut looked = 0;
        for (media, read) in wanted {
            if looked >= MOST_AT_ONCE || began.elapsed() > LOOK_FOR {
                break;
            }
            let Some(key) = key_of(&media) else { continue };
            if KNOWN.lock().contains_key(&key) {
                continue;
            }
            looked += 1;
            let share = measure(&read);
            if let Some(share) = share.filter(|share| *share < SOFT_SHARE) {
                crate::diag::info(
                    "framing",
                    &format!(
                        "{}: a soft source, its picture about {}p though it's {}p ({:.2} of it): its zoom is capped by that",
                        media.name,
                        effective_height(&media, share),
                        media.height,
                        share
                    ),
                );
            }
            keep(&cache, &key, share);
        }
    })
    .await;
}

fn effective_height(media: &Media, share: f64) -> u32 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let height = (f64::from(media.height) * share).round() as u32;
    height
}

// ------------------------------------------------------------------------------------------------ the cap

fn round(value: f64, places: i32) -> f64 {
    let scale = 10_f64.powi(places);
    (value * scale).round() / scale
}

/// Why a clip's picture is designed rather than resolved from a camera's (an effect, a framed photo, a see-through or
/// cleaned copy, the Windows screen): its zoom isn't capped.
fn designed(media: &Media, clip: &Clip) -> Option<&'static str> {
    if media.effect.is_some() {
        return Some("effect");
    }
    if media.stacked_alpha || media.cleans.is_some() {
        return Some("see-through");
    }
    if let ClipContent::Video { frame: Some(_), .. } = &clip.content {
        return Some("framed");
    }
    if clip
        .name
        .as_deref()
        .is_some_and(|name| name.contains("Desktop · "))
    {
        return Some("desktop");
    }
    None
}

/// A crop's share on one side, its keys' largest too.
fn crop_share(clip: &Clip, side: &str, given: f32) -> f64 {
    let keyed = clip
        .keyframes
        .get(&format!("crop.{side}"))
        .map(|keys| {
            keys.iter()
                .map(|key| f64::from(key.value))
                .fold(0.0, f64::max)
        })
        .unwrap_or(0.0);
    f64::from(given).max(keyed).max(0.0)
}

/// The closest scale `clip`'s source holds in `project`'s frame, its crop taken into account; `share` is the source's
/// real size as a share of its declared one (1: sharp; under `SOFT_SHARE`, soft: it rests at fill).
pub fn holds_clip(project: &Project, media: &Media, clip: &Clip, share: f64) -> f64 {
    let (frame_w, frame_h) = (
        f64::from(project.settings.width.max(1)),
        f64::from(project.settings.height.max(1)),
    );
    let (w, h) = (
        f64::from(media.width.max(1)),
        f64::from(media.height.max(1)),
    );
    let fit = (frame_w / w).min(frame_h / h);
    let crop = match &clip.content {
        ClipContent::Video { crop, .. } => *crop,
        _ => edit_core::Crop::default(),
    };
    let visible_w = w
        * (1.0 - crop_share(clip, "left", crop.left) - crop_share(clip, "right", crop.right))
            .max(0.05);
    let visible_h = h
        * (1.0 - crop_share(clip, "top", crop.top) - crop_share(clip, "bottom", crop.bottom))
            .max(0.05);
    let needed = (frame_w / (visible_w * fit)).max(frame_h / (visible_h * fit)) * 1.004;
    if share < SOFT_SHARE {
        // A soft re-upload has no crisp pixels to spread: it rests at fill, a hair closer at most (#161).
        return round(needed * SOFT_SUBTLE, 3);
    }
    round((needed * SUBTLE).max(MOST_UPSCALE / fit), 3)
}

/// The scale that fills the frame with the whole picture.
fn filled(project: &Project, media: &Media) -> f64 {
    let (frame_w, frame_h) = (
        f64::from(project.settings.width.max(1)),
        f64::from(project.settings.height.max(1)),
    );
    let (w, h) = (
        f64::from(media.width.max(1)),
        f64::from(media.height.max(1)),
    );
    let fit = (frame_w / w).min(frame_h / h);
    (frame_w / (w * fit)).max(frame_h / (h * fit)) * 1.004
}

/// A clip's largest scale: its keys', else its own.
fn largest_scale(clip: &Clip) -> f64 {
    let ClipContent::Video { transform, .. } = &clip.content else {
        return 1.0;
    };
    match clip.keyframes.get("scale").filter(|keys| !keys.is_empty()) {
        Some(keys) => keys
            .iter()
            .map(|key| f64::from(key.value))
            .fold(f64::MIN, f64::max),
        None => f64::from(transform.scale),
    }
}

/// A zoom `cap_zoom` lowered: the clip, its media, the scale before and after, and the source's real share when it's
/// soft.
#[derive(Clone, Debug, PartialEq)]
pub struct ZoomCap {
    pub clip: String,
    pub media: String,
    pub from: f64,
    pub to: f64,
    pub soft: Option<f64>,
}

impl ZoomCap {
    /// How a plan's answer says it.
    pub fn said(&self) -> String {
        match self.soft {
            Some(share) => format!(
                "{} ×{} → ×{} (a soft source: its picture is about {}% of its declared size, and holds no closer)",
                self.clip,
                self.from,
                self.to,
                (share * 100.0).round()
            ),
            None => format!(
                "{} ×{} → ×{} (its source's resolution holds no closer)",
                self.clip, self.from, self.to
            ),
        }
    }
}

/// The real share a source is known to have, when it's soft.
fn soft_share(media: &Media) -> Option<f64> {
    share_of(media).filter(|share| *share < SOFT_SHARE)
}

/// Lowers a footage or picture clip's scale and scale keys to what its source holds (`holds_clip`, at its real size
/// when it's known to be soft): the whole move scaled down, so a punch-in keeps its shape with only its closest point
/// at the cap. What changed, or `None`.
pub fn cap_zoom(project: &mut Project, clip_id: &str) -> Option<ZoomCap> {
    let clip = project.clips.iter().find(|clip| clip.id == clip_id)?;
    let ClipContent::Video { media, .. } = &clip.content else {
        return None;
    };
    let media = project.media(media)?.clone();
    if !matches!(media.kind, MediaKind::Video | MediaKind::Image)
        || media.width == 0
        || media.height == 0
    {
        return None;
    }
    if designed(&media, clip).is_some() {
        return None;
    }
    let soft = if media.kind == MediaKind::Video {
        soft_share(&media)
    } else {
        None
    };
    let most = holds_clip(project, &media, clip, soft.unwrap_or(1.0));
    let largest = largest_scale(clip);
    if largest <= most + 1e-6 {
        return None;
    }
    let factor = most / largest;
    let clip = project.clips.iter_mut().find(|clip| clip.id == clip_id)?;
    if let ClipContent::Video { transform, .. } = &mut clip.content {
        #[allow(clippy::cast_possible_truncation)]
        let scaled = round(f64::from(transform.scale) * factor, 4) as f32;
        transform.scale = scaled;
    }
    if let Some(keys) = clip.keyframes.get_mut("scale") {
        for key in keys {
            #[allow(clippy::cast_possible_truncation)]
            let scaled = round(f64::from(key.value) * factor, 4) as f32;
            key.value = scaled;
        }
    }
    Some(ZoomCap {
        clip: clip_id.to_owned(),
        media: media.id,
        from: round(largest, 3),
        to: round(most, 3),
        soft,
    })
}

/// Every footage or picture clip in `project` capped by what its source holds (`cap_zoom`).
pub fn cap_zooms(project: &mut Project) -> Vec<ZoomCap> {
    let ids: Vec<String> = project.clips.iter().map(|clip| clip.id.clone()).collect();
    ids.iter().filter_map(|id| cap_zoom(project, id)).collect()
}

/// The audit's `zoom_past_source`: footage on screen scaled closer than its resolution holds, resting or punched in,
/// by its declared size or (a soft source) its real one; one issue per file.
pub fn zoom_past_source_issues(project: &Project) -> Vec<Value> {
    struct Over {
        media: Media,
        clips: Vec<(String, i64)>,
        largest: f64,
        most: f64,
    }
    let mut by_media: Vec<(String, Over)> = Vec::new();
    for clip in &project.clips {
        let ClipContent::Video { media, .. } = &clip.content else {
            continue;
        };
        if project.track(&clip.track).is_none_or(|track| track.hidden) {
            continue;
        }
        let Some(media) = project.media(media) else {
            continue;
        };
        if media.kind != MediaKind::Video || designed(media, clip).is_some() {
            continue;
        }
        let share = soft_share(media).unwrap_or(1.0);
        let most = holds_clip(project, media, clip, share);
        let largest = largest_scale(clip);
        if largest <= most * 1.005 {
            continue;
        }
        let key = format!("{}/{}", media.id, (most * 1000.0).round());
        match by_media.iter_mut().find(|(one, _)| *one == key) {
            Some((_, over)) => {
                over.clips.push((clip.id.clone(), clip.start));
                over.largest = over.largest.max(largest);
                over.most = over.most.max(most);
            }
            None => by_media.push((
                key,
                Over {
                    media: media.clone(),
                    clips: vec![(clip.id.clone(), clip.start)],
                    largest,
                    most,
                },
            )),
        }
    }
    by_media
        .into_iter()
        .map(|(_, mut over)| {
            over.clips.sort_by_key(|(_, start)| *start);
            let fill = filled(project, &over.media);
            let holds = round(over.most / fill, 2);
            let media = &over.media;
            let mut issue = json!({
                "kind": "zoom_past_source",
                "media": media.id,
                "name": media.name,
                "clips": over.clips.len(),
                "first": over.clips.iter().take(8).map(|(clip, _)| clip.clone()).collect::<Vec<_>>(),
                "start": over.clips.first().map_or(0, |(_, start)| *start),
                "largest": round(over.largest / fill, 2),
                "holds": holds,
                "max_scale": over.most,
            });
            let fix = match soft_share(media) {
                Some(share) => {
                    if let Some(fields) = issue.as_object_mut() {
                        fields.insert(
                            "effective".to_owned(),
                            json!({
                                "height": effective_height(media, share),
                                "share": round(share, 2),
                                "declared": format!("{}×{}", media.width, media.height),
                            }),
                        );
                    }
                    format!(
                        "a soft source: the {}×{} file's picture is really about {}p (an upscaled re-upload), so it goes soft past {holds}× the filled frame (clip scale {}): rest it at fill and keep any punch-in at or under that; clean_footage a watermark or subtitles rather than cropping past them",
                        media.width,
                        media.height,
                        effective_height(media, share),
                        over.most
                    )
                }
                None => format!(
                    "the {}×{} source goes soft past {holds}× the filled frame (clip scale {}): rest at fill and keep every punch-in and push at or under that, subtle (1.08–1.15×); clean_footage a watermark or subtitles rather than cropping past them",
                    media.width, media.height, over.most
                ),
            };
            if let Some(fields) = issue.as_object_mut() {
                fields.insert("fix".to_owned(), json!(fix));
            }
            issue
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture of fine random detail, `width` × `height`.
    fn sharp(width: usize, height: usize, seed: u64) -> Luma {
        let mut state = seed;
        let pixels = (0..width * height)
            .map(|_| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                #[allow(clippy::cast_precision_loss)]
                let value = ((state >> 33) % 256) as f32;
                value
            })
            .collect();
        Luma {
            width,
            height,
            pixels,
        }
    }

    #[test]
    fn a_sharp_picture_keeps_its_size_and_an_upscale_says_where_it_came_from() {
        let full = sharp(1024, 576, 7);
        assert_eq!(frame_share(&full), Some(1.0));
        // 480p's worth of detail, upscaled to 1080p's size: soft, and about where it came from.
        let upscaled = resize(&sharp(455, 256, 9), 1024, 576);
        let share = frame_share(&upscaled).unwrap();
        assert!(share < SOFT_SHARE, "{share}");
        assert!((0.33..=0.6).contains(&share), "{share}");
        // A flat picture tells nothing.
        let flat = Luma {
            width: 1024,
            height: 576,
            pixels: vec![40.0; 1024 * 576],
        };
        assert_eq!(frame_share(&flat), None);
    }

    #[test]
    fn a_source_is_the_middle_of_its_frames() {
        assert_eq!(
            source_share(&[Some(0.5), Some(1.0), Some(0.444), None, Some(0.5)]),
            Some(0.5)
        );
        assert_eq!(source_share(&[None, None, Some(0.5)]), None);
        assert_eq!(source_share(&[Some(0.5)]), Some(0.5));
        assert_eq!(source_share(&[]), None);
    }

    fn project_with(width: u32, height: u32, scale: f32) -> Project {
        let mut project: Project = serde_json::from_value(json!({
            "version": 1, "id": "p1", "name": "Zoom",
            "settings": { "width": 1920, "height": 1080, "fps": 30 },
            "tracks": [{ "id": "v1", "kind": "video" }],
            "media": [{ "id": "m1", "name": "upload.mp4", "path": "/nowhere/upload.mp4", "kind": "video",
                        "duration": 60.0, "width": width, "height": height, "fps": 30.0 }],
            "clips": [{ "id": "c1", "track": "v1", "start": 0, "duration": 90, "type": "video", "media": "m1",
                        "source_in": 0.0, "transform": { "scale": scale } }],
            "next_id": 2
        }))
        .unwrap();
        project.id = "p1".to_owned();
        project
    }

    #[test]
    fn a_sharp_1080p_source_holds_2x_and_a_soft_one_near_fill() {
        let project = project_with(1920, 1080, 1.0);
        let (media, clip) = (&project.media[0], &project.clips[0]);
        assert_eq!(holds_clip(&project, media, clip, 1.0), 2.0);
        // A 1080p file whose picture is really 720p's or 480p's: it rests at fill, a hair closer at most.
        assert_eq!(holds_clip(&project, media, clip, 2.0 / 3.0), 1.054);
        assert_eq!(holds_clip(&project, media, clip, 4.0 / 9.0), 1.054);
        // A real 720p file holds 1.33× at 1080p, as its own pixels allow.
        let small = project_with(1280, 720, 1.0);
        assert_eq!(
            holds_clip(&small, &small.media[0], &small.clips[0], 1.0),
            1.333
        );
    }

    #[test]
    fn caps_keep_a_punch_ins_shape() {
        let mut project = project_with(1280, 720, 1.2);
        project.clips[0].keyframes.insert(
            "scale".to_owned(),
            serde_json::from_value(
                json!([{ "frame": 0.0, "value": 1.2 }, { "frame": 60.0, "value": 2.0 }]),
            )
            .unwrap(),
        );
        let capped = cap_zooms(&mut project);
        assert_eq!(capped.len(), 1);
        assert_eq!((capped[0].from, capped[0].to), (2.0, 1.333));
        let keys = &project.clips[0].keyframes["scale"];
        assert!((f64::from(keys[1].value) - 1.333).abs() < 1e-3);
        assert!((f64::from(keys[0].value) - 0.8).abs() < 1e-3);
        assert!(capped[0]
            .said()
            .contains("its source's resolution holds no closer"));
        let issues = zoom_past_source_issues(&project_with(1280, 720, 1.6));
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0]["holds"], json!(1.33));
    }
}
