//! What a coded effect is given from the timeline beyond its own folder (effects.ts `giveFootage`, effect_inputs.ts
//! `track`): the agent's `effect_footage` and `effect_track`.
//!
//! - `effect_footage`: a stretch of one of the project's videos or sounds put into the effect's folder: its picture
//!   as an H.264 video the page plays and seeks itself (the file's masks burned in, as the compositor would hide
//!   them), its sound's levels frame by frame (`window.levels[key]`: loudness and 16 bands) and its wave
//!   (`window.waves[key]`), each a script, as the page has no network. A cloud file is read through its playback
//!   path here (its original isn't fetched first yet).
//! - `effect_track`: points (boxes) in the footage under the effect followed through it by Edit's tracker, written as
//!   `<as>.track.js`, frame by frame in frame pixels, so the effect's code draws wherever they are at any second.
//!
//! The picture beneath an effect (`effect_beneath`) is effect_beneath.rs's, and a sound made from code (`make_sound`)
//! effect_sound.rs's.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use edit_core::{Clip, ClipContent, Media, MediaKind, Project, TrackKind};
use regex::Regex;
use serde_json::{json, Value};

use crate::effect_tools::{text, Answer, Call};
use crate::speaker_captions::{footage_framing, to_project, to_source};
use crate::App;

/// Footage longer than this is given only as a stretch the agent names.
const WHOLE_FOOTAGE_S: f64 = 180.0;
/// The bands a sound's levels are given in, low to high.
const BANDS: usize = 16;
/// Samples a second of a sound's wave.
pub const WAVE_RATE: f64 = 4000.0;
/// The rate a sound is read at for its levels and wave.
const PCM_RATE: f64 = 24_000.0;
/// At most this long tracked in one go (the tracker's own limit).
const MOST_TRACKED_S: f64 = 180.0;

fn fixed(value: f64, places: usize) -> String {
    format!("{value:.places$}")
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    edit_engine::util::write_atomic(path, text.as_bytes())
        .map_err(|error| format!("{}: {error}", path.display()))
}

// ── effect_footage ──

/// The page's name for a given file: the media's name (or `as`), lower-case words joined by hyphens.
fn stem_of(given: &str) -> String {
    static EXTENSION: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"\.[A-Za-z0-9]+$").ok());
    let bare = EXTENSION.as_ref().map_or_else(
        || given.to_owned(),
        |extension| extension.replace(given, "").into_owned(),
    );
    let mut out = String::new();
    for c in bare.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out: String = out.trim_matches('-').chars().take(40).collect();
    let out = out.trim_end_matches('-').to_owned();
    if out.is_empty() {
        "footage".to_owned()
    } else {
        out
    }
}

/// FFmpeg's copy of a media file's masks (effects.ts `footageMaskFilter`): the same boxes and strength, applied while
/// the stretch is transcoded.
fn mask_filter(media: &Media, start: f64, end: f64, out_width: f64) -> Option<String> {
    let masks: Vec<_> = media
        .masks
        .iter()
        .filter(|mask| mask.from.unwrap_or(0.0) < end && mask.to.unwrap_or(media.duration) > start)
        .collect();
    if masks.is_empty() {
        return None;
    }
    let scale = out_width / f64::from(media.width.max(1));
    let mut parts = Vec::new();
    let mut input = "0:v".to_owned();
    let last = masks.len() - 1;
    for (index, mask) in masks.iter().enumerate() {
        let (base, blur_in, blurred, out) = (
            format!("mask{index}base"),
            format!("mask{index}in"),
            format!("mask{index}blurred"),
            format!("mask{index}out"),
        );
        let (x, y, w, h) = (
            fixed(f64::from(mask.x), 6),
            fixed(f64::from(mask.y), 6),
            fixed(f64::from(mask.width), 6),
            fixed(f64::from(mask.height), 6),
        );
        let radius = fixed((f64::from(mask.radius) * scale).max(1.0), 2);
        let from = start.max(mask.from.unwrap_or(0.0));
        let to = end.min(mask.to.unwrap_or(media.duration));
        let enable = if from <= start && to >= end {
            String::new()
        } else {
            format!(
                ":enable='between(t+{},{},{})'",
                fixed(start, 3),
                fixed(from, 3),
                fixed(to, 3)
            )
        };
        parts.push(format!("[{input}]split[{base}][{blur_in}]"));
        let mosaic = f64::from(mask.mosaic);
        let hide = if mosaic > 0.0 {
            let size = (mosaic * scale).round().max(1.0);
            format!("pixelize=w={size}:h={size}")
        } else {
            format!("gblur=sigma={radius}")
        };
        parts.push(format!(
            "[{blur_in}]crop=w='iw*{w}':h='ih*{h}':x='iw*{x}':y='ih*{y}',{hide}[{blurred}]"
        ));
        parts.push(format!(
            "[{base}][{blurred}]overlay=x='main_w*{x}':y='main_h*{y}'{enable}{}",
            if index == last {
                String::new()
            } else {
                format!("[{out}]")
            }
        ));
        input = out;
    }
    Some(parts.join(";"))
}

fn set(values: &mut [f64], index: usize, value: f64) {
    if let Some(slot) = values.get_mut(index) {
        *slot = value;
    }
}

/// In-place radix-2 FFT (`re.len()` a power of two).
fn fft(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut length = 2;
    while length <= n {
        let angle = -2.0 * std::f64::consts::PI / length as f64;
        for start in (0..n).step_by(length) {
            for k in 0..length / 2 {
                let (wr, wi) = ((angle * k as f64).cos(), (angle * k as f64).sin());
                let (low, high) = (start + k, start + k + length / 2);
                let (Some(&ar), Some(&ai), Some(&br), Some(&bi)) =
                    (re.get(high), im.get(high), re.get(low), im.get(low))
                else {
                    continue;
                };
                let (tr, ti) = (ar * wr - ai * wi, ar * wi + ai * wr);
                set(re, high, br - tr);
                set(re, low, br + tr);
                set(im, high, bi - ti);
                set(im, low, bi + ti);
            }
        }
        length <<= 1;
    }
}

/// A sound's levels a frame of the project at a time (effects.ts `levelsOf`): `rms[i]` how loud frame i is, and
/// `bands[i]` its loudness in 16 bands from 40 Hz to 12 kHz; each 0 (-60 dB) to 1 (full scale).
pub fn levels_of(samples: &[f32], rate: f64, fps: f64) -> Value {
    let frames = ((samples.len() as f64 / rate) * fps).floor() as usize;
    const SIZE: usize = 1024;
    let edges: Vec<f64> = (0..=BANDS)
        .map(|band| 40.0 * (12_000.0_f64 / 40.0).powf(band as f64 / BANDS as f64))
        .collect();
    let scale = |power: f64| ((10.0 * power.max(1e-12).log10() + 60.0) / 60.0).clamp(0.0, 1.0);
    let rounded = |value: f64| (value * 1000.0).round() / 1000.0;
    let at = |index: i64| -> f64 {
        usize::try_from(index)
            .ok()
            .and_then(|index| samples.get(index))
            .map_or(0.0, |sample| f64::from(*sample))
    };
    let mut rms = Vec::with_capacity(frames);
    let mut bands = Vec::with_capacity(frames);
    let mut re = vec![0.0; SIZE];
    let mut im = vec![0.0; SIZE];
    for index in 0..frames {
        let from = ((index as f64 / fps) * rate).floor() as i64;
        let to = (samples.len() as i64).min((((index + 1) as f64 / fps) * rate).floor() as i64);
        let sum: f64 = (from..to).map(|one| at(one).powi(2)).sum();
        rms.push(rounded(scale(if to > from {
            sum / (to - from) as f64
        } else {
            0.0
        })));
        let middle = (from + to) / 2;
        for (slot, (real, imaginary)) in re.iter_mut().zip(im.iter_mut()).enumerate() {
            let window =
                0.5 - 0.5 * ((2.0 * std::f64::consts::PI * slot as f64) / (SIZE - 1) as f64).cos();
            *real = at(middle - (SIZE / 2) as i64 + slot as i64) * window;
            *imaginary = 0.0;
        }
        fft(&mut re, &mut im);
        let quarter = (SIZE / 4) as f64;
        let row: Vec<f64> = (0..BANDS)
            .map(|band| {
                let edge = |at: usize| edges.get(at).copied().unwrap_or(0.0);
                let low = ((edge(band) * SIZE as f64) / rate).floor().max(1.0) as usize;
                let high = (((edge(band + 1) * SIZE as f64) / rate).floor() as usize).max(low + 1);
                let power: f64 = (low..high.min(SIZE / 2))
                    .map(|bin| {
                        let (r, i) = (
                            re.get(bin).copied().unwrap_or(0.0),
                            im.get(bin).copied().unwrap_or(0.0),
                        );
                        (r * r + i * i) / (quarter * quarter)
                    })
                    .sum();
                rounded(scale(power / (high - low) as f64))
            })
            .collect();
        bands.push(row);
    }
    json!({ "fps": fps, "frames": frames, "rms": rms, "bands": bands })
}

/// A sound itself for a page to draw (effects.ts `waveScript`): its samples at `WAVE_RATE`, the loudest at ±127.
pub fn wave_script(key: &str, samples: &[f32], rate: f64) -> String {
    use base64::Engine as _;
    let step = rate / WAVE_RATE;
    let count = (samples.len() as f64 / step).floor() as usize;
    let mut thinned = Vec::with_capacity(count);
    let mut peak = 0.0_f64;
    for index in 0..count {
        let from = (index as f64 * step).floor() as usize;
        let to = (((index + 1) as f64 * step).floor() as usize).max(from + 1);
        let sum: f64 = (from..to)
            .map(|at| samples.get(at).map_or(0.0, |one| f64::from(*one)))
            .sum();
        // Kept as a 32-bit float, as effects.ts's Float32Array keeps it.
        let mean = f64::from((sum / (to - from) as f64) as f32);
        peak = peak.max(mean.abs());
        thinned.push(mean);
    }
    let bytes: Vec<u8> = thinned
        .iter()
        .map(|one| {
            // JavaScript's Math.round: a half rounds up, -2.5 to -2.
            let scaled = if peak > 0.0 {
                (one / peak * 127.0 + 0.5).floor()
            } else {
                0.0
            };
            (scaled as i8).to_ne_bytes()[0]
        })
        .collect();
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    format!(
        "(window.waves = window.waves || {{}})[{}] = {{ rate: {}, peak: {}, samples: new Int8Array(Uint8Array.from(atob(\"{encoded}\"), (c) => c.charCodeAt(0)).buffer) }};\n",
        json!(key),
        WAVE_RATE,
        crate::transcribe::js_json_number((peak * 1000.0).round() / 1000.0)
    )
}

async fn ffmpeg(args: Vec<String>) -> Result<Vec<u8>, String> {
    let output = tokio::process::Command::from(edit_engine::util::ffmpeg_command())
        .args(&args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|error| format!("ffmpeg: {error}"))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        let said = String::from_utf8_lossy(&output.stderr);
        Err(format!(
            "ffmpeg: {}",
            said.trim().lines().last().unwrap_or("failed")
        ))
    }
}

pub async fn effect_footage(call: Call) -> Answer {
    let name = call
        .args
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .ok_or("name is required: the effect's folder under effects/")?
        .to_owned();
    let media_id = call
        .args
        .get("media_id")
        .and_then(Value::as_str)
        .ok_or("media_id is required")?
        .to_owned();
    let seconds = |key: &str| {
        call.args
            .get(key)
            .and_then(Value::as_f64)
            .filter(|value| value.is_finite())
    };
    let (from, to) = (seconds("start"), seconds("end"));
    let as_given = call
        .args
        .get("as")
        .and_then(Value::as_str)
        .filter(|one| !one.is_empty());
    let app: &Arc<App> = &call.app;
    let project = app
        .store
        .get(&call.project)
        .ok_or("no such project")?
        .project;
    let media = project
        .media(&media_id)
        .ok_or_else(|| format!("no media {media_id}"))?
        .clone();
    if media.kind == MediaKind::Image {
        return Err(format!("{media_id} is a picture: effect_picture gives one"));
    }
    if media.effect.is_some() {
        return Err(format!("{media_id} is an effect itself"));
    }
    let start = from.unwrap_or(0.0).max(0.0);
    let end = to.unwrap_or(media.duration).min(media.duration);
    if end <= start {
        return Err(format!(
            "start and end are seconds of {media_id}, 0 to {}, start before end",
            fixed(media.duration, 2)
        ));
    }
    if from.is_none() && to.is_none() && media.duration > WHOLE_FOOTAGE_S {
        return Err(format!(
            "{media_id} is {} minutes long: give start and end, the stretch the effect shows (any length)",
            fixed(media.duration / 60.0, 1)
        ));
    }
    let dir = crate::effects::folder(&app.store, &call.project, &name)?;
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let stem = stem_of(as_given.unwrap_or(&media.name));
    let width = f64::from(project.settings.width);
    let fps = project.fps();
    let range = [
        "-ss".to_owned(),
        fixed(start, 3),
        "-to".to_owned(),
        fixed(end, 3),
        "-i".to_owned(),
        media.path.clone(),
    ];
    let quiet = ["-hide_banner", "-loglevel", "error"].map(str::to_owned);
    let mut video = None;
    if media.kind == MediaKind::Video {
        let file = format!("{stem}.mp4");
        let partial = dir.join(format!("{stem}.partial.mp4"));
        let out_width = width.min(f64::from(media.width));
        let fit = format!("scale='min({},iw)':-2", project.settings.width);
        let mut args: Vec<String> = quiet.to_vec();
        args.push("-y".to_owned());
        if media.is_sparse() {
            let spans = crate::picture_input::spans(&project, &media, start, end)?;
            let w = (media.width.min(project.settings.width) & !1).max(2);
            let h = (((f64::from(w) / f64::from(media.width.max(1))) * f64::from(media.height))
                .round() as u32
                & !1)
                .max(2);
            let (_, mut graph) =
                crate::picture_input::video(&mut args, &spans, start, media.fps.max(1.0), (w, h))?;
            let mut picture = "picture";
            let mut masked = media.clone();
            for span in spans.iter().filter(|span| span.media.id != media.id) {
                for mask in &span.media.masks {
                    let from = mask.from.unwrap_or(start).max(span.time.start);
                    let to = mask.to.unwrap_or(end).min(span.time.end);
                    if to > from {
                        masked.masks.push(edit_core::MediaMask {
                            from: Some(from),
                            to: Some(to),
                            ..*mask
                        });
                    }
                }
            }
            if let Some(masks) = mask_filter(&masked, start, end, f64::from(w)) {
                graph.push(';');
                graph.push_str(&masks.replacen("[0:v]", "[picture]", 1));
                graph.push_str("[masked]");
                picture = "masked";
            }
            args.extend([
                "-filter_complex_threads".to_owned(),
                "1".to_owned(),
                "-filter_complex".to_owned(),
                graph,
                "-map".to_owned(),
                format!("[{picture}]"),
            ]);
        } else {
            let picture = match mask_filter(&media, start, end, out_width) {
                None => fit,
                Some(masks) => format!("{fit}[scaled];{}", masks.replacen("[0:v]", "[scaled]", 1)),
            };
            args.extend(range.iter().cloned());
            args.extend(["-vf".to_owned(), picture]);
        }
        args.extend(
            [
                "-an",
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-crf",
                "18",
                "-g",
                "10",
                "-pix_fmt",
                "yuv420p",
                "-movflags",
                "+faststart",
            ]
            .map(str::to_owned),
        );
        args.push(partial.to_string_lossy().into_owned());
        ffmpeg(args).await?;
        std::fs::rename(&partial, dir.join(&file)).map_err(|error| error.to_string())?;
        video = Some(file);
    }
    let (mut levels, mut wave) = (None, None);
    if media.kind == MediaKind::Audio || media.has_audio {
        let mut args: Vec<String> = quiet.to_vec();
        args.extend(range.iter().cloned());
        args.extend(["-vn", "-ac", "1", "-ar", "24000", "-f", "f32le", "-"].map(str::to_owned));
        let pcm = ffmpeg(args).await?;
        let samples: Vec<f32> = pcm
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes))
            .collect();
        let (key, stem_levels, stem_wave) = (
            stem.clone(),
            format!("{stem}.levels.js"),
            format!("{stem}.wave.js"),
        );
        let (levels_text, wave_text) = tokio::task::spawn_blocking(move || {
            (
                format!(
                    "(window.levels = window.levels || {{}})[{}] = {};\n",
                    json!(key),
                    levels_of(&samples, PCM_RATE, fps)
                ),
                wave_script(&key, &samples, PCM_RATE),
            )
        })
        .await
        .map_err(|error| error.to_string())?;
        write(&dir.join(&stem_levels), &levels_text)?;
        write(&dir.join(&stem_wave), &wave_text)?;
        levels = Some(stem_levels);
        wave = Some(stem_wave);
    }
    crate::library_tools::note_given(
        &dir,
        video.as_deref(),
        levels.as_deref(),
        wave.as_deref(),
        end - start,
        (media.width, media.height),
    )?;
    if let Some(file) = &video {
        crate::library_tools::note_source(&dir, file, &media_id, start, end)?;
    }
    let mut lines = vec![format!(
        "{} s of {media_id} from {} s, in effects/{name}/:",
        fixed(end - start, 2),
        fixed(start, 2)
    )];
    if let Some(file) = &video {
        lines.push(format!("- \"{file}\": its picture ({}x{}, no sound). Play it in the page and seek it to the moment in seek(t), returning a Promise that resolves on its \"seeked\" (its time 0 is {} s of the media); wait for its \"loadeddata\" in window.ready.", media.width, media.height, fixed(start, 2)));
    }
    if let Some(file) = &levels {
        lines.push(format!("- \"{file}\": its sound's levels. Load it with <script src=\"{file}\"></script> before your own script, and they're window.levels[{}]: {{ fps, frames, rms: [per frame], bands: [per frame][16, low to high] }}, each 0 (silent) to 1; frame i is i / fps seconds in.", json!(stem)));
    }
    if let Some(file) = &wave {
        lines.push(format!("- \"{file}\": the sound itself, its wave. Load it the same way, and it's window.waves[{}]: {{ rate: {WAVE_RATE}, peak, samples: Int8Array }}, sample i at i / rate seconds, -127 to 127 (the loudest of it at ±127). Draw it for a waveform: a stretch of it is the sound's own shape, where the levels are only how loud.", json!(stem)));
    }
    if video.is_none() && levels.is_none() {
        lines.push("- nothing: it has neither picture nor sound".to_owned());
    }
    Ok(text(lines.join("\n")))
}

// ── effect_track ──

/// A point to follow: its name in the data, its box at the moment given and at other moments.
struct Point {
    name: String,
    region: [f64; 4],
    boxes: Vec<(f64, [f64; 4])>,
}

fn box_of(value: Option<&Value>, what: &str) -> Result<[f64; 4], String> {
    let values: Vec<f64> = value
        .and_then(Value::as_array)
        .map(|all| {
            all.iter()
                .filter_map(Value::as_f64)
                .filter(|one| one.is_finite())
                .collect()
        })
        .unwrap_or_default();
    match values.as_slice() {
        [a, b, c, d]
            if value
                .and_then(Value::as_array)
                .is_some_and(|all| all.len() == 4) =>
        {
            Ok([*a, *b, *c, *d])
        }
        _ => Err(format!(
            "{what} is [x0, y0, x1, y1] in project pixels from the top-left"
        )),
    }
}

fn point_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|first| first.is_ascii_lowercase())
        && name.len() <= 32
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The topmost visible footage (a video that isn't an effect) at a timeline frame.
fn footage_at(project: &Project, frame: i64) -> Option<(Clip, Media)> {
    let order: Vec<&str> = project
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video && !track.hidden)
        .map(|track| track.id.as_str())
        .collect();
    let mut found = None;
    let mut best = -1_i64;
    for clip in &project.clips {
        let ClipContent::Video { media, .. } = &clip.content else {
            continue;
        };
        if !clip.contains(frame) {
            continue;
        }
        let Some(media) = project
            .media(media)
            .filter(|media| media.kind == MediaKind::Video && media.effect.is_none())
        else {
            continue;
        };
        let rank = order
            .iter()
            .position(|one| *one == clip.track)
            .map_or(-1, |rank| rank as i64);
        if rank >= best {
            best = rank;
            found = Some((clip.clone(), media.clone()));
        }
    }
    found
}

pub async fn effect_track(call: Call) -> Answer {
    let name = call
        .args
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .ok_or("name is required: the effect's folder under effects/")?
        .to_owned();
    let time = call
        .args
        .get("time")
        .and_then(Value::as_f64)
        .filter(|time| time.is_finite() && *time >= 0.0)
        .ok_or("time is required: the timeline second the boxes are as given")?;
    let given = call
        .args
        .get("points")
        .and_then(Value::as_array)
        .ok_or("points is a list of {name, box, boxes?}")?;
    let mut points = Vec::new();
    for (at, one) in given.iter().enumerate() {
        let name = one
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("points[{at}] needs a name"))?
            .to_owned();
        let region = box_of(one.get("box"), &format!("{name}'s box"))?;
        let mut boxes = Vec::new();
        for more in one
            .get("boxes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let when = more
                .get("time")
                .and_then(Value::as_f64)
                .ok_or_else(|| format!("{name}'s boxes are {{time, box}}"))?;
            boxes.push((
                when,
                box_of(more.get("box"), &format!("{name}'s box at {when}"))?,
            ));
        }
        points.push(Point {
            name,
            region,
            boxes,
        });
    }
    let span = (
        call.args.get("from").and_then(Value::as_f64),
        call.args.get("to").and_then(Value::as_f64),
    );
    let as_name = call
        .args
        .get("as")
        .and_then(Value::as_str)
        .unwrap_or("track")
        .to_owned();
    track(
        &call.app,
        &call.project,
        &name,
        time,
        &points,
        span,
        &as_name,
    )
    .await
    .map(text)
}

async fn track(
    app: &Arc<App>,
    project_id: &str,
    name: &str,
    time: f64,
    points: &[Point],
    span: (Option<f64>, Option<f64>),
    as_name: &str,
) -> Result<String, String> {
    let project = app.store.get(project_id).ok_or("no such project")?.project;
    let dir: PathBuf = crate::effects::folder(&app.store, project_id, name)?;
    if !dir.join(crate::effects::ENTRY).is_file() {
        return Err(format!(
            "no effect \"{name}\": write its {} first",
            crate::effects::ENTRY
        ));
    }
    if !point_name(as_name) {
        return Err(
            "as is a short lower-case word (letters, digits, _), starting with a letter".to_owned(),
        );
    }
    if points.is_empty() || points.len() > 8 {
        return Err("points: one to eight, each {name, box}".to_owned());
    }
    if let Some(bad) = points.iter().find(|point| !point_name(&point.name)) {
        return Err(format!(
            "point name \"{}\": a short lower-case word (letters, digits, _)",
            bad.name
        ));
    }
    let fps = project.fps();
    let (width, height) = (
        f64::from(project.settings.width),
        f64::from(project.settings.height),
    );
    let frame = (time * fps).floor() as i64;
    let (shot, media) = footage_at(&project, frame).ok_or_else(|| {
        format!(
            "no footage at {} s to track (a video clip that isn't an effect)",
            fixed(time, 2)
        )
    })?;
    let (source_in, speed, transform) = match &shot.content {
        ClipContent::Video {
            source_in,
            speed,
            transform,
            ..
        } => (*source_in, *speed, *transform),
        _ => (0.0, 1.0, edit_core::Transform::default()),
    };
    let first = shot
        .start
        .max(span.0.map_or(i64::MIN, |from| (from * fps).round() as i64));
    let last = shot
        .end()
        .min(span.1.map_or(i64::MAX, |to| (to * fps).round() as i64));
    if last - first < 2 {
        return Err(format!(
            "the footage there ({}) plays {}–{} s: give from and to inside it",
            shot.id,
            fixed(shot.start as f64 / fps, 2),
            fixed(shot.end() as f64 / fps, 2)
        ));
    }
    if (last - first) as f64 / fps > MOST_TRACKED_S {
        return Err(format!("at most {MOST_TRACKED_S} s tracked in one call (the tracker holds that much footage at once; this is {} s): track it in stretches, each with its own from, to and as, and in the page use each stretch's track over its own seconds", fixed((last - first) as f64 / fps, 0)));
    }
    let to_source_time = |at: i64| source_in + ((at - shot.start) as f64 / fps) * speed;
    let to_timeline_frame =
        |seconds: f64| shot.start as f64 + ((seconds - source_in) / speed) * fps;
    let size = (media.width, media.height);
    let frame_px = (width, height);
    let to_source_box = |at: i64, b: [f64; 4]| -> [f64; 4] {
        let fit = footage_framing(&shot, &transform, at);
        let a = to_source(
            size,
            &fit,
            frame_px,
            (b[0] - width / 2.0, b[1] - height / 2.0),
        );
        let c = to_source(
            size,
            &fit,
            frame_px,
            (b[2] - width / 2.0, b[3] - height / 2.0),
        );
        [a.0.min(c.0), a.1.min(c.1), a.0.max(c.0), a.1.max(c.1)]
    };
    let frames = last - first;
    let mut paths = serde_json::Map::new();
    let mut lost = serde_json::Map::new();
    let mut lost_lines = Vec::new();
    let mut cuts: Vec<f64> = Vec::new();
    let round2 = |value: f64| (value * 100.0).round() / 100.0;
    for point in points {
        let mut anchors = vec![edit_engine::track::Anchor {
            at: to_source_time(frame),
            region: to_source_box(frame, point.region),
        }];
        for (when, region) in &point.boxes {
            let at = (when * fps).floor() as i64;
            if !shot.contains(at) {
                return Err(format!(
                    "{}'s box at {} s isn't on the footage tracked ({})",
                    point.name,
                    fixed(*when, 2),
                    shot.id
                ));
            }
            anchors.push(edit_engine::track::Anchor {
                at: to_source_time(at),
                region: to_source_box(at, *region),
            });
        }
        let source = anchors.first().map_or([0.0; 4], |anchor| anchor.region);
        let (from, to) = (to_source_time(first), to_source_time(last));
        let read = project
            .picture_through(&media, from.min(to), from.max(to))
            .ok_or("the original picture is missing")?;
        let (path, media_fps) = (PathBuf::from(&read.path), read.fps);
        let tracked = tokio::task::spawn_blocking(move || {
            edit_engine::track::track_anchors_with_options(
                &path,
                size,
                media_fps,
                from,
                to,
                &anchors,
                edit_engine::track::TrackOptions { face_guided: false },
            )
        })
        .await
        .map_err(|error| format!("the tracker crashed ({error}); this is a bug in Edit"))??;
        if tracked.samples.len() < 2 {
            return Err(format!(
                "lost {} straight away: give a tighter box around something distinct",
                point.name
            ));
        }
        let (sw, sh) = (source[2] - source[0], source[3] - source[1]);
        struct Seen {
            at: f64,
            x: f64,
            y: f64,
            w: f64,
            h: f64,
        }
        let seen: Vec<Seen> = tracked
            .samples
            .iter()
            .map(|sample| {
                let at = to_timeline_frame(sample.time);
                let fit = footage_framing(&shot, &transform, at.round() as i64);
                let a = to_project(
                    size,
                    &fit,
                    frame_px,
                    (sample.x - sw / 2.0, sample.y - sh / 2.0),
                );
                let b = to_project(
                    size,
                    &fit,
                    frame_px,
                    (sample.x + sw / 2.0, sample.y + sh / 2.0),
                );
                Seen {
                    at,
                    x: (a.0 + b.0) / 2.0 + width / 2.0,
                    y: (a.1 + b.1) / 2.0 + height / 2.0,
                    w: (b.0 - a.0).abs(),
                    h: (b.1 - a.1).abs(),
                }
            })
            .collect();
        let (mut xs, mut ys, mut ws, mut hs) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut next = 0;
        for index in 0..frames {
            let at = (first + index) as f64;
            while next + 1 < seen.len() && seen.get(next + 1).is_some_and(|one| one.at <= at) {
                next += 1;
            }
            let (Some(a), Some(b)) = (seen.get(next), seen.get((next + 1).min(seen.len() - 1)))
            else {
                continue;
            };
            let t = if b.at > a.at {
                ((at - a.at) / (b.at - a.at)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let mix = |x: f64, y: f64| ((x + (y - x) * t) * 10.0).round() / 10.0;
            xs.push(mix(a.x, b.x));
            ys.push(mix(a.y, b.y));
            ws.push(mix(a.w, b.w));
            hs.push(mix(a.h, b.h));
        }
        paths.insert(
            point.name.clone(),
            json!({ "x": xs, "y": ys, "w": ws, "h": hs }),
        );
        let seconds = |source: f64| round2((to_timeline_frame(source) - first as f64) / fps);
        let gone: Vec<(f64, f64)> = tracked
            .lost
            .iter()
            .map(|(a, b)| (seconds(*a), seconds(*b)))
            .collect();
        if !gone.is_empty() {
            let said: Vec<String> = gone
                .iter()
                .map(|(a, b)| format!("{}–{} s", fixed(*a, 2), fixed(*b, 2)))
                .collect();
            lost_lines.push(format!(
                "Lost {} at {} (it rides with the camera there): look, and track again with its box there in boxes.",
                point.name,
                said.join(", ")
            ));
        }
        lost.insert(
            point.name.clone(),
            json!(gone.iter().map(|(a, b)| [a, b]).collect::<Vec<_>>()),
        );
        cuts = tracked.cuts.iter().map(|cut| seconds(*cut)).collect();
    }
    let data = json!({
        "fps": fps,
        "start": ((first as f64 / fps) * 1000.0).round() / 1000.0,
        "frames": frames,
        "points": paths,
        "lost": lost,
        "cuts": cuts,
    });
    let key = json!(as_name);
    write(
        &dir.join(format!("{as_name}.track.js")),
        &format!(
            "// Tracked by Edit (effect_track): each point's centre (x, y) and size (w, h) in frame pixels from the top-left, one entry a frame from `start` (timeline seconds).\n(window.tracks = window.tracks || {{}})[{key}] = {data};\nwindow.tracks[{key}].at = function (name, t) {{\n  const p = this.points[name], f = Math.min(Math.max(t * this.fps, 0), this.frames - 1), i = Math.floor(f), j = Math.min(i + 1, this.frames - 1), k = f - i;\n  const mix = (list) => list[i] + (list[j] - list[i]) * k;\n  return {{ x: mix(p.x), y: mix(p.y), w: mix(p.w), h: mix(p.h) }};\n}};\n"
        ),
    )?;
    let names: Vec<&str> = points.iter().map(|point| point.name.as_str()).collect();
    let mut lines = vec![format!(
        "effects/{name}/{as_name}.track.js: {} over {}–{} s of {} ({frames} frames). Load it with <script src=\"{as_name}.track.js\"></script>; window.tracks.{as_name}.at(name, t) is {{x, y, w, h}} in frame pixels at second t of an effect whose clip starts at {} s (place it there).",
        names.join(", "),
        fixed(first as f64 / fps, 2),
        fixed(last as f64 / fps, 2),
        shot.id,
        fixed(first as f64 / fps, 2)
    )];
    if !cuts.is_empty() {
        let said: Vec<String> = cuts
            .iter()
            .map(|cut| format!("{} s", fixed(*cut, 2)))
            .collect();
        lines.push(format!("The footage cuts at {} into it.", said.join(", ")));
    }
    lines.extend(lost_lines);
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_and_waves_read_a_tone() {
        let rate = 24_000.0;
        let samples: Vec<f32> = (0..24_000)
            .map(|at| (0.5 * (2.0 * std::f64::consts::PI * 440.0 * at as f64 / rate).sin()) as f32)
            .collect();
        let levels = levels_of(&samples, rate, 30.0);
        assert_eq!(levels["frames"], 30);
        let rms = levels["rms"][10].as_f64().unwrap_or_default();
        assert!(rms > 0.8 && rms < 1.0, "{rms}");
        let bands = levels["bands"][10].as_array().cloned().unwrap_or_default();
        assert_eq!(bands.len(), 16);
        let loudest = bands
            .iter()
            .enumerate()
            .max_by(|a, b| {
                a.1.as_f64()
                    .unwrap_or_default()
                    .total_cmp(&b.1.as_f64().unwrap_or_default())
            })
            .map(|(band, _)| band);
        assert!(
            loudest.is_some_and(|band| (6..=9).contains(&band)),
            "440 Hz is in the middle bands: {bands:?}"
        );
        let wave = wave_script("tone", &samples, rate);
        assert!(
            wave.starts_with(
                "(window.waves = window.waves || {})[\"tone\"] = { rate: 4000, peak: 0.49, samples: "
            ),
            "{wave}"
        );
        assert_eq!(stem_of("Bodycam Clip 2.MP4"), "bodycam-clip-2");
        assert_eq!(stem_of("!!!"), "footage");
        assert!(point_name("corner_tl") && !point_name("Corner") && !point_name("1st"));
    }
}
