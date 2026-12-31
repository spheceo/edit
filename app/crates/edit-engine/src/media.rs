//! Probing and preview making: scrub proxies, light previews, cloud
//! proxies, image thumbnails and waveforms. The scheduler that decides
//! when to make them (`Processor`, statuses, events) is the server's.
//!
//! Preview proxies are small enough to stream over Wi-Fi: H.264 with a
//! keyframe every half second and no B-frames, so the browser decodes at most
//! a few frames to land anywhere and plays forward on one decoder. Sound is a
//! separate AAC file, so decoding it never downloads the picture.
//! On a Linux CPU, an import with headroom can make both previews from
//! the same decode. The main preview still works if the light one fails.

use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

use edit_core::MediaKind;
use serde_json::Value;

/// Work the user is waiting on (an export) that's running now. Background
/// work (light previews, smoothing, the censor check's frames) pauses while
/// there is any: a fresh 30-minute import's two preview transcodes ran beside
/// its export and slowed it from ~7 to 12 minutes. An import's proxy and a
/// preview never pause (`Pause::Never`): someone is waiting on them too, and
/// with the exports, renders and proxies all on the Mac since Nov 3 an import
/// sat at 99% until the last of the queued exports was done.
static FOREGROUND: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

thread_local! {
    /// This thread's exports don't take the foreground (`as_background`).
    static QUIET: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Held while foreground work runs.
pub struct Foreground(bool);

impl Drop for Foreground {
    fn drop(&mut self) {
        if self.0 {
            FOREGROUND.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        }
    }
}

/// Takes the foreground, unless this thread's work is background (`as_background`).
pub fn foreground() -> Foreground {
    let counted = !QUIET.with(std::cell::Cell::get);
    if counted {
        FOREGROUND.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
    Foreground(counted)
}

/// Runs `work` (an export) without taking the foreground: smooth playback's
/// render, which gives way to real exports itself (playback_render.ts) and
/// used to stop every import on the Mac for minutes after each agent turn.
pub fn as_background<T>(work: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            QUIET.with(|quiet| quiet.set(self.0));
        }
    }
    let _reset = Reset(QUIET.with(|quiet| quiet.replace(true)));
    work()
}

/// Whether this thread's export is background work (smooth playback's render).
pub fn is_background() -> bool {
    QUIET.with(std::cell::Cell::get)
}

/// Whether media work waits while an export runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pause {
    /// Background work: it waits (FFmpeg stopped, native frames held).
    ForExports,
    /// Background analysis (a censor check): it waits while an export runs
    /// and while a person watches a play here (`util::playing`).
    ForPlays,
    /// An import's proxy or a preview: it runs beside the export.
    Never,
}

/// Whether an export holds the foreground now.
pub fn exporting() -> bool {
    FOREGROUND.load(std::sync::atomic::Ordering::Acquire) > 0
}

/// Waits while foreground work runs (background work calls it as it goes).
pub fn yield_to_foreground() {
    while FOREGROUND.load(std::sync::atomic::Ordering::Acquire) > 0 {
        std::thread::sleep(Duration::from_millis(300));
    }
}

pub const PROXY_MAX_WIDTH: u32 = 1920;
pub const PROXY_MAX_HEIGHT: u32 = 1080;
/// Waveform resolution.
pub const PEAKS_PER_SECOND: u32 = 100;
pub const THUMB_HEIGHT: u32 = 72;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Probe {
    pub kind: MediaKind,
    pub duration: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub has_audio: bool,
}

pub const VIDEO_EXTENSIONS: &[&str] = &["mp4", "mov", "m4v", "mkv", "webm", "avi", "mts", "mxf"];
pub const AUDIO_EXTENSIONS: &[&str] = &[
    "wav", "mp3", "m4a", "aac", "flac", "aif", "aiff", "ogg", "opus",
];

/// Still images (the server's `broll::is_image_path` is this one; a TS
/// server keeps its own list and a test compares them).
pub const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp", "tif", "tiff"];

/// A still image (png, jpg…), which imports as a clip of footage.
pub fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| IMAGE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

pub fn probe(path: &Path) -> Result<Probe, String> {
    #[cfg(target_os = "macos")]
    if crate::media::is_image_path(path) {
        let (width, height) = crate::mac_media::image_size(path)?;
        return Ok(Probe {
            kind: MediaKind::Image,
            duration: 30.0,
            width,
            height,
            fps: 0.0,
            has_audio: false,
        });
    }
    // ffprobe's JSON, read without it (`crate::probe`).
    let info: Value = crate::probe::info(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?
        .to_json(&path.to_string_lossy());
    let streams = info
        .get("streams")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let video = streams.iter().find(|stream| {
        stream["codec_type"] == "video"
            && stream
                .pointer("/disposition/attached_pic")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                == 0
    });
    let has_audio = streams.iter().any(|stream| stream["codec_type"] == "audio");
    let duration = info
        .pointer("/format/duration")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<f64>().ok())
        .or_else(|| {
            video
                .and_then(|stream| stream["duration"].as_str())
                .and_then(|value| value.parse().ok())
        })
        .unwrap_or(0.0);
    if let Some(video) = video {
        // Off a Mac FFmpeg reads a picture's size (ImageIO does on one), so
        // photos stay images everywhere: as 30 s videos the map's first-frame
        // stand-in was no longer seen as one (Nov 7, Linux).
        #[cfg(not(target_os = "macos"))]
        if is_image_path(path) {
            let (mut width, mut height) = (
                video["width"].as_u64().unwrap_or(0) as u32,
                video["height"].as_u64().unwrap_or(0) as u32,
            );
            if rotation_of(video).rem_euclid(180) == 90 {
                std::mem::swap(&mut width, &mut height);
            }
            if width == 0 || height == 0 {
                return Err(format!("{} has no picture size", path.display()));
            }
            return Ok(Probe {
                kind: MediaKind::Image,
                duration: 30.0,
                width,
                height,
                fps: 0.0,
                has_audio: false,
            });
        }
        let codec = video["codec_name"].as_str().unwrap_or_default();
        if duration <= 0.0
            || ["png", "mjpeg", "bmp", "gif", "webp", "tiff"].contains(&codec) && duration < 0.1
        {
            return Err(format!(
                "{} looks like a still image; images are not supported yet",
                path.display()
            ));
        }
        let rotation = rotation_of(video);
        let (mut width, mut height) = (
            video["width"].as_u64().unwrap_or(0) as u32,
            video["height"].as_u64().unwrap_or(0) as u32,
        );
        if rotation.rem_euclid(180) == 90 {
            std::mem::swap(&mut width, &mut height);
        }
        let fps = parse_rate(video["avg_frame_rate"].as_str())
            .or_else(|| parse_rate(video["r_frame_rate"].as_str()))
            .unwrap_or(30.0);
        return Ok(Probe {
            kind: MediaKind::Video,
            duration,
            width,
            height,
            fps,
            has_audio,
        });
    }
    if has_audio && duration > 0.0 {
        return Ok(Probe {
            kind: MediaKind::Audio,
            duration,
            width: 0,
            height: 0,
            fps: 0.0,
            has_audio: true,
        });
    }
    Err(format!("{} has no playable video or audio", path.display()))
}

fn rotation_of(stream: &Value) -> i64 {
    if let Some(list) = stream["side_data_list"].as_array() {
        for item in list {
            if let Some(rotation) = item["rotation"].as_f64() {
                return rotation.round() as i64;
            }
        }
    }
    stream
        .pointer("/tags/rotate")
        .and_then(Value::as_str)
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}

/// The frames a second a stream says, if it's one a video can have: a rate past these (ffprobe's `1000/90000`, a
/// stream's timebase read as its rate) is no rate, and the next one said, or 30, is taken instead (Nov 21 audit:
/// 0.011 fps went into the project and every frame count made from it).
const RATES: std::ops::RangeInclusive<f64> = 1.0..=1000.0;

fn parse_rate(rate: Option<&str>) -> Option<f64> {
    let (num, den) = rate?.split_once('/')?;
    let (num, den): (f64, f64) = (num.parse().ok()?, den.parse().ok()?);
    let fps = num / den;
    (num.is_finite() && den.is_finite() && num > 0.0 && den > 0.0 && RATES.contains(&fps))
        .then_some(fps)
}

/// Media whose analyses decode another file in their place (a pieced
/// proxy's original: reading the proxy would make every piece of it), by
/// `media_key`; what they make is still kept as the media's own.
fn read_instead() -> &'static parking_lot::Mutex<std::collections::HashMap<String, PathBuf>> {
    static READ: std::sync::OnceLock<
        parking_lot::Mutex<std::collections::HashMap<String, PathBuf>>,
    > = std::sync::OnceLock::new();
    READ.get_or_init(Default::default)
}

/// Has every analysis of `path` decode `read` instead (none: `path` itself).
pub fn analyse_from(path: &Path, read: Option<PathBuf>) {
    let key = media_key(path);
    match read {
        Some(read) => read_instead().lock().insert(key, read),
        None => read_instead().lock().remove(&key),
    };
}

/// The file an analysis of `path` decodes.
pub fn analysis_input(path: &Path) -> PathBuf {
    analysis_input_with_key(path, &media_key(path))
}

/// Looks up an analysis source using an identity already read by the caller.
pub fn analysis_input_with_key(path: &Path, key: &str) -> PathBuf {
    read_instead()
        .lock()
        .get(key)
        .cloned()
        .unwrap_or_else(|| path.to_path_buf())
}

/// Identity of a source file's content for cache reuse across projects.
pub fn media_key(path: &Path) -> String {
    // The loopback endpoint is only a range transport. Its port can change
    // between machines; the immutable R2 key is the analysis identity.
    if let Some(text) = path
        .to_str()
        .filter(|text| text.starts_with("http://127.0.0.1:"))
    {
        if let Some((_, key)) = text.split_once("/api/cloud/preview?key=") {
            let name = format!("cloud:{}", key.split('&').next().unwrap_or(key));
            return key_of(Path::new(&name), Path::new(&name));
        }
    }
    key_of(path, path)
}

/// The key of `file` (its size and modification time) under `name`.
pub fn key_of(name: &Path, file: &Path) -> String {
    key_with_metadata(name, std::fs::metadata(file).ok().as_ref())
}

/// The cache key when the caller already checked the file's metadata.
pub fn key_with_metadata(name: &Path, meta: Option<&std::fs::Metadata>) -> String {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    name.hash(&mut hasher);
    meta.map(std::fs::Metadata::len).hash(&mut hasher);
    meta.and_then(|meta| meta.modified().ok()).hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

pub struct CachePaths {
    /// Preview picture (video sources only, no sound).
    pub proxy: PathBuf,
    /// Preview sound (sources with audio).
    pub audio: PathBuf,
    /// Written once both preview files are complete.
    pub proxy_done: PathBuf,
    pub thumbs: PathBuf,
    pub thumbs_meta: PathBuf,
    pub peaks: PathBuf,
    pub transcript: PathBuf,
    /// The light preview picture, made with the main preview or from it.
    pub light: PathBuf,
}

impl CachePaths {
    pub fn in_dir(dir: &Path) -> Self {
        Self {
            proxy: dir.join("preview.mp4"),
            audio: dir.join("preview.m4a"),
            proxy_done: dir.join("preview.done"),
            thumbs: dir.join("thumbs.jpg"),
            thumbs_meta: dir.join("thumbs.json"),
            peaks: dir.join("peaks.bin"),
            transcript: dir.join("transcript.json"),
            light: dir.join("preview-light.mp4"),
        }
    }
}

/// Runs FFmpeg to the end: its output, or its last line of complaint.
/// `run` for background work (previews, proxies): while foreground work runs
/// (an export), the FFmpeg child is stopped (SIGSTOP) and continued after
/// (SIGCONT), so it never takes the hardware encoder, the decoders or the CPU
/// from the export; FFmpeg children used to run on beside it (the same
/// project's export took 4:33, 8:55 and 14:45).
pub fn run_background(command: &mut Command) -> Result<Vec<u8>, String> {
    run_paused(command, Pause::ForExports)
}

/// [`run_background`], or never stopped for an export when `pause` is `Never`.
pub fn run_paused(command: &mut Command, pause: Pause) -> Result<Vec<u8>, String> {
    run_watched(command, pause, None, |_| {})
}

#[cfg(target_os = "macos")]
const HARDWARE_FRAME_WAIT: Duration = Duration::from_secs(60);

// FFmpeg can keep reporting the same frame while VideoToolbox is wedged.
// Count only advancing frames, and allow a fresh interval after a pause.
struct FrameWatch {
    frame: Arc<AtomicU64>,
    last: u64,
    since: Instant,
    limit: Duration,
    stalled: bool,
}

impl FrameWatch {
    #[cfg(any(target_os = "macos", test))]
    fn new(limit: Duration) -> Self {
        Self {
            frame: Arc::default(),
            last: 0,
            since: Instant::now(),
            limit,
            stalled: false,
        }
    }

    fn expired(&mut self, paused: bool, now: Instant) -> bool {
        let frame = self.frame.load(Ordering::Relaxed);
        if paused || frame > self.last {
            self.last = frame;
            self.since = now;
        }
        self.stalled = now.duration_since(self.since) >= self.limit;
        self.stalled
    }
}

fn run_watched(
    command: &mut Command,
    pause: Pause,
    mut watch: Option<&mut FrameWatch>,
    mut progress: impl FnMut(u64),
) -> Result<Vec<u8>, String> {
    // Where there's no media guard, an orphaned group with a stopped job
    // gets SIGHUP and SIGCONT from the kernel.
    if !crate::util::guard_media_child(command) && pause != Pause::Never {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("ffmpeg is not available ({error}); install FFmpeg"))?;
    // Both pipes read as they fill, so a full one never blocks the child.
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("couldn't read FFmpeg's output pipe".into());
    };
    let out = if let Some(watch) = watch.as_ref() {
        let frame = watch.frame.clone();
        Some(std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(n) = line
                    .strip_prefix("frame=")
                    .and_then(|n| n.trim().parse().ok())
                {
                    frame.fetch_max(n, Ordering::Relaxed);
                }
            }
            Vec::new()
        }))
    } else {
        crate::util::drain_bytes(Some(stdout))
    };
    let err = crate::util::drain_bytes(child.stderr.take());
    struct Paused(i32, bool);
    impl Paused {
        fn set(&mut self, stop: bool) {
            if stop != self.1 {
                // SAFETY: signalling our own child by its pid.
                unsafe {
                    libc::kill(self.0, if stop { libc::SIGSTOP } else { libc::SIGCONT });
                }
                self.1 = stop;
            }
        }
    }
    impl Drop for Paused {
        // Never left stopped, whatever happens here.
        fn drop(&mut self) {
            self.set(false);
        }
    }
    let mut child = crate::util::Watched::new(child);
    let mut paused = Paused(child.child.id() as i32, false);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                paused.1 = false; // Already reaped. Never signal a reused pid.
                break status;
            }
            Ok(None) => {}
            Err(error) => return Err(error.to_string()),
        }
        if let Some(watch) = watch.as_mut() {
            let old = watch.last;
            if watch.expired(paused.1, Instant::now()) {
                let _ = child.child.kill();
                let status = child.wait().map_err(|e| e.to_string())?;
                paused.1 = false;
                break status;
            }
            if watch.last > old {
                progress(watch.last);
            }
        }
        paused.set(match pause {
            Pause::ForExports => exporting(),
            Pause::ForPlays => exporting() || crate::util::playing(),
            Pause::Never => false,
        });
        std::thread::sleep(Duration::from_millis(200));
    };
    drop(paused);
    let stdout = crate::util::drained(out);
    let stderr = crate::util::drained(err);
    if watch.is_some_and(|w| w.stalled) {
        return Err("VideoToolbox stopped advancing frames".into());
    }
    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr);
        return Err(crate::util::last_line(&stderr, "ffmpeg failed").to_owned());
    }
    Ok(stdout)
}

pub fn run(command: &mut Command) -> Result<Vec<u8>, String> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("ffmpeg is not available ({error}); install FFmpeg"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(crate::util::last_line(&stderr, "ffmpeg failed").to_owned());
    }
    Ok(output.stdout)
}

/// The light preview of `source` in the media cache, if it's been made.
pub fn light_preview(cache: &Path, source: &Path) -> Option<PathBuf> {
    let path = cache.join(media_key(source)).join("preview-light.mp4");
    path.is_file().then_some(path)
}

/// A 720p copy of the preview at ~1.5 Mbit/s (a quarter of the data), same
/// half-second GOPs and no reordering: what a preview over the internet streams.
/// Made from the source when the preview picture is missing (a finished
/// preview whose picture was removed, or one made before pictures were kept),
/// on the source's clock either way.
pub fn make_light(source: &Path, paths: &CachePaths, probe: &Probe) -> Result<(), String> {
    let partial = crate::util::partial(&paths.light, "mp4");
    let input = if paths.proxy.is_file() {
        paths.proxy.as_path()
    } else {
        source
    };
    #[cfg(target_os = "macos")]
    if hardware_video(
        input,
        probe,
        (1280, 720),
        1_500_000,
        false,
        &partial,
        Pause::ForExports,
    )
    .unwrap_or_else(|| {
        native_proxy(
            input,
            &partial,
            probe,
            1280,
            720,
            1_500_000,
            Pause::ForExports,
            |_| {},
        )
    }) {
        return std::fs::rename(&partial, &paths.light).map_err(|error| error.to_string());
    }
    // NVENC and CUDA's decode with a slot of the machine's card (gpu.rs), held while FFmpeg runs; else libx264.
    let card = if preview_fits_nvenc(probe.width, probe.height) {
        crate::gpu::take("a light preview")
    } else {
        None
    };
    let nvenc = card.is_some();
    let mut command = crate::util::quiet_ffmpeg();
    command
        .args([
            "-y",
            "-threads",
            "2",
            "-filter_threads",
            filter_threads(nvenc),
        ])
        .args(hardware_decode(nvenc))
        .arg("-i")
        .arg(input);
    light_output(&mut command, probe, nvenc, &partial);
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("ffmpeg: {error}"))?;
    if !output.status.success() {
        let _ = std::fs::remove_file(&partial);
        return Err(format!(
            "light preview: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    std::fs::rename(&partial, &paths.light).map_err(|error| error.to_string())
}

fn light_output(command: &mut Command, probe: &Probe, nvenc: bool, partial: &Path) {
    let gop = (probe.fps / 2.0).round().max(1.0).to_string();
    command
        .args([
            "-map",
            "0:v:0",
            "-vf",
            // The source (unlike the preview) may be any size, matrix or pixel format.
            "scale=w=-2:h='min(720,ih)':out_color_matrix=bt709:out_range=tv,format=yuv420p",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
            "-threads",
            "2",
        ])
        .args(preview_encoder(nvenc, "26", None, "1500k", "3000k"))
        .args(["-g", &gop, "-bf", "0", "-an", "-movflags", "+faststart"])
        .arg(partial);
}

/// H.264 NVENC on the RTX 4060 rejects pictures below 146×50, even
/// when the card probe succeeded. Check the displayed dimensions after
/// fitting the previews too, including very tall and very wide sources.
fn preview_fits_nvenc(width: u32, height: u32) -> bool {
    let (w, h) = (u64::from(width), u64::from(height));
    w >= 146 && h >= 50 && w * 720 >= h * 146 && h * u64::from(PROXY_MAX_WIDTH) >= w * 50
}

/// A preview's or proxy's encoder off the Mac's native paths: NVENC where an
/// NVIDIA card answers (imports several times faster than libx264 on the CPU,
/// Nov 7), else libx264 at `superfast`; at `crf` (NVENC's constant quality a
/// step higher, for the same look), or at `rate` when one is given, never past
/// `ceiling`. The caller sets the GOP and no B-frames. `superfast`, not
/// `veryfast` (Dec 5, a 4-core cloud machine with no GPU, 1080p60 bodycam): a
/// proxy 1.45x faster at SSIM 0.987 against 0.990; exports read the originals.
fn preview_encoder(
    nvenc: bool,
    crf: &str,
    rate: Option<&str>,
    ceiling: &str,
    buffer: &str,
) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    let mut push = |items: &[&str]| args.extend(items.iter().map(|item| (*item).to_owned()));
    if nvenc {
        push(&[
            "-c:v",
            "h264_nvenc",
            "-preset",
            "p4",
            "-profile:v",
            "high",
            "-rc",
            "vbr",
        ]);
        match rate {
            Some(rate) => push(&["-b:v", rate]),
            None => {
                let cq = (crf.parse::<u32>().unwrap_or(23) + 1).to_string();
                push(&["-cq", &cq, "-b:v", "0"]);
            }
        }
    } else {
        push(&["-c:v", "libx264", "-preset", "superfast"]);
        match rate {
            Some(rate) => push(&["-b:v", rate]),
            None => push(&["-crf", crf]),
        }
    }
    push(&["-maxrate", ceiling, "-bufsize", buffer]);
    args
}

/// FFmpeg's filter threads for a preview's resize: four beside NVENC, where the
/// resize is what's left on the CPU (a 4K proxy: 8.2 s on one, 3.3 s on four,
/// Nov 7), one beside libx264, which four only slowed (17.6 s against 11.3).
fn filter_threads(nvenc: bool) -> &'static str {
    if nvenc {
        "4"
    } else {
        "1"
    }
}

/// Decoding on an NVIDIA card (frames handed back for FFmpeg's scale) with a slot of the machine's (`nvenc`: gpu.rs `take`); none on a Mac (its own paths decode there) or without one.
fn hardware_decode(nvenc: bool) -> Vec<String> {
    if nvenc {
        vec!["-hwaccel".to_owned(), "cuda".to_owned()]
    } else {
        Vec::new()
    }
}

pub fn make_proxy(
    source: &Path,
    probe: &Probe,
    paths: &CachePaths,
    also_light: bool,
    stopped: impl Fn() -> bool,
    mut progress: impl FnMut(f32),
) -> Result<(), String> {
    let _ = std::fs::remove_file(&paths.proxy_done);
    let video = probe.kind == MediaKind::Video;
    let video_tmp = crate::util::partial(&paths.proxy, "mp4");
    let audio_tmp = crate::util::partial(&paths.audio, "m4a");
    let _video = crate::util::TempFileGuard::new(video_tmp.clone());
    let _audio = crate::util::TempFileGuard::new(audio_tmp.clone());
    // The picture in VideoToolbox from end to end first (`hardware_video`),
    // then the native BGRA path, then libx264 below.
    #[cfg(target_os = "macos")]
    let native = video
        && hardware_video(
            source,
            probe,
            (PROXY_MAX_WIDTH, PROXY_MAX_HEIGHT),
            8_000_000,
            false,
            &video_tmp,
            Pause::Never,
        )
        .unwrap_or_else(|| {
            native_proxy(
                source,
                &video_tmp,
                probe,
                PROXY_MAX_WIDTH,
                PROXY_MAX_HEIGHT,
                8_000_000,
                Pause::Never,
                &mut progress,
            )
        });
    #[cfg(not(target_os = "macos"))]
    let native = false;
    if native && !probe.has_audio {
        std::fs::rename(&video_tmp, &paths.proxy).map_err(|error| error.to_string())?;
        return std::fs::write(&paths.proxy_done, b"").map_err(|error| error.to_string());
    }
    // NVENC and CUDA's decode with a slot of the machine's card (gpu.rs), held while FFmpeg runs; else libx264.
    let fits = preview_fits_nvenc(probe.width, probe.height);
    let card = if video && !native && fits {
        crate::gpu::take("a proxy")
    } else {
        None
    };
    let nvenc = card.is_some();
    let mut command = crate::util::quiet_ffmpeg();
    command
        .args([
            "-nostats",
            "-threads",
            "2",
            "-filter_threads",
            filter_threads(nvenc),
            "-y",
            "-progress",
            "pipe:1",
            "-protocol_whitelist",
            "file,pipe",
        ])
        .args(if video && !native {
            hardware_decode(nvenc)
        } else {
            Vec::new()
        })
        .arg("-i")
        .arg(source);
    if video && !native {
        // Half-second GOPs: seeking decodes at most ~15 frames, and playback
        // streams at a few Mbit/s instead of the ~70 an all-intra 1080p file needs.
        let gop = (probe.fps / 2.0).round().max(1.0).to_string();
        command
            .args([
                "-map",
                "0:v:0",
                "-vf",
                &format!(
                    "scale=w='min({PROXY_MAX_WIDTH},iw)':h='min({PROXY_MAX_HEIGHT},ih)':force_original_aspect_ratio=decrease:force_divisible_by=2:out_color_matrix=bt709:out_range=tv,format=yuv420p"
                ),
                // Tagged BT.709 so the browser decodes the colours FFmpeg (and so the export) sees.
                "-colorspace",
                "bt709",
                "-color_primaries",
                "bt709",
                "-color_trc",
                "bt709",
                "-color_range",
                "tv",
                "-threads",
                "2",
            ])
            // Never past the other paths' 8 Mbit/s: grainy bodycam at
            // CRF 20 alone came out at ~29 (a 6.6 GB preview).
            .args(preview_encoder(nvenc, "20", None, "8M", "16M"))
            .args([
                "-g",
                &gop,
                // No reordering: each frame comes out of the decoder as soon as it goes in.
                "-bf",
                "0",
                "-an",
                "-movflags",
                "+faststart",
            ])
            .arg(&video_tmp);
    }
    if probe.has_audio {
        command
            .args([
                "-map",
                "0:a:0",
                "-vn",
                "-c:a",
                "aac",
                "-b:a",
                "160k",
                "-ac",
                "2",
                "-movflags",
                "+faststart",
            ])
            .arg(&audio_tmp);
    }
    edit_formats::reject_if(!video && !probe.has_audio, "proxy: nothing to encode")?;
    // A second encoder costs some RAM but avoids decoding the whole main
    // preview again. Only combine when the main picture keeps its dimensions.
    // Never turn a missed GPU slot or an ongoing export into extra CPU work.
    let together = also_light
        && cfg!(target_os = "linux")
        && video
        && !nvenc
        && (1..=PROXY_MAX_WIDTH).contains(&probe.width)
        && (1..=PROXY_MAX_HEIGHT).contains(&probe.height)
        && probe.width.is_multiple_of(2)
        && probe.height.is_multiple_of(2)
        && !paths.light.exists()
        && !exporting()
        && (!fits || !crate::gpu::nvenc());
    let light = encode_previews(
        &mut command,
        probe,
        together.then_some(paths.light.as_path()),
        stopped,
        &mut progress,
    )?;
    for (tmp, out, wanted) in [
        (&video_tmp, &paths.proxy, video),
        (&audio_tmp, &paths.audio, probe.has_audio),
    ] {
        if wanted {
            std::fs::rename(tmp, out).map_err(|error| error.to_string())?;
        }
    }
    std::fs::write(&paths.proxy_done, b"").map_err(|error| error.to_string())?;
    if let Some(draft) = light {
        // A failed rename leaves the primary usable and the light copy due.
        let _ = std::fs::rename(draft.path(), &paths.light);
    }
    Ok(())
}

fn encode_previews(
    command: &mut Command,
    probe: &Probe,
    light: Option<&Path>,
    stopped: impl Fn() -> bool,
    progress: &mut impl FnMut(f32),
) -> Result<Option<crate::util::TempFileGuard>, String> {
    if let Some(path) = light {
        let draft = crate::util::TempFileGuard::new(crate::util::partial(path, "mp4"));
        let mut both = crate::util::ffmpeg_command();
        both.args(command.get_args());
        light_output(&mut both, probe, false, draft.path());
        if encode_preview(&mut both, probe, progress).is_ok() {
            return Ok(Some(draft));
        }
        // The plain command overwrites any incomplete outputs from a failed
        // pair. The caller can still make the light file in its own slot.
        if stopped() {
            return Err("cancelled".to_owned());
        }
    }
    encode_preview(command, probe, progress)?;
    Ok(None)
}

fn encode_preview(
    command: &mut Command,
    probe: &Probe,
    progress: &mut impl FnMut(f32),
) -> Result<(), String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("ffmpeg is not available ({error}); install FFmpeg"))?;
    let stderr_thread = crate::util::drain_text(child.stderr.take());
    let mut last_emit = Instant::now() - Duration::from_secs(1);
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(value) = line.strip_prefix("out_time_us=") {
                if let Ok(us) = value.trim().parse::<f64>() {
                    if last_emit.elapsed() > Duration::from_millis(250) && probe.duration > 0.0 {
                        last_emit = Instant::now();
                        progress((us / 1e6 / probe.duration).clamp(0.0, 0.99) as f32);
                    }
                }
            }
        }
    }
    let status = child.wait().map_err(|error| error.to_string())?;
    let stderr = crate::util::drained(stderr_thread);
    if !status.success() {
        let reason =
            crate::util::ffmpeg_said(&stderr).unwrap_or_else(|| "encode failed".to_owned());
        return Err(format!("proxy: {reason}"));
    }
    Ok(())
}

/// The cloud proxy's picture: ≤1080p H.264 (VideoToolbox) at 4 Mbit/s for
/// 1080p (less for smaller pictures, down to 0.8), the preview's half-second
/// keyframes, no B-frames and BT.709 tags, so it can be the preview as it is.
/// A 1080p minute is ~31 MB.
pub const CLOUD_PROXY_BITRATE: u64 = 4_000_000;

/// The cloud proxy's bitrate for a picture `width`×`height` (before fitting in 1080p).
pub fn cloud_proxy_bitrate(width: u32, height: u32) -> u64 {
    // Bigger pictures are scaled to 1080p: the clamp holds them at the top rate.
    let pixels = u64::from(width) * u64::from(height);
    let full = u64::from(PROXY_MAX_WIDTH) * u64::from(PROXY_MAX_HEIGHT);
    (CLOUD_PROXY_BITRATE * pixels / full).clamp(800_000, CLOUD_PROXY_BITRATE)
}

/// Makes the proxy every machine edits a cloud media with (`cloud_media`):
/// the preview's picture at [`CLOUD_PROXY_BITRATE`] and the sound as 160
/// kbit/s stereo AAC (what preview.m4a has; transcription and the agent's
/// listening lose nothing to it), in one MP4 at `out`. `source` is a file or a
/// presigned URL (FFmpeg reads that; AVFoundation's reader only reads files).
/// Nothing is left at `out` (or beside it) on failure. The error isn't
/// scrubbed of URLs: the caller does that.
pub fn make_cloud_proxy(source: &Path, probe: &Probe, out: &Path) -> Result<(), String> {
    if probe.kind != MediaKind::Video {
        return Err("only footage gets a cloud proxy".to_owned());
    }
    struct Scratch(Vec<PathBuf>);
    impl Drop for Scratch {
        fn drop(&mut self) {
            for path in &self.0 {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    }
    let partial = crate::util::partial(out, "mp4");
    let picture = out.with_extension("picture.mp4");
    let _scratch = Scratch(vec![partial.clone(), picture.clone()]);
    let bitrate = cloud_proxy_bitrate(probe.width, probe.height);
    // Decoding, scaling and encoding all in VideoToolbox, frames never
    // leaving the GPU: twice the native path's speed (a 29-minute 1080p
    // interrogation in 4.4 minutes instead of 8.5; the native path copies
    // every frame out as BGRA and back), at the hardware encoder's own rate.
    #[cfg(target_os = "macos")]
    let hardware = hardware_video(
        source,
        probe,
        (PROXY_MAX_WIDTH, PROXY_MAX_HEIGHT),
        bitrate,
        true,
        &partial,
        Pause::Never,
    );
    #[cfg(target_os = "macos")]
    if hardware == Some(true) {
        return std::fs::rename(&partial, out).map_err(|error| error.to_string());
    }
    #[cfg(target_os = "macos")]
    let native = hardware.is_none()
        && !crate::util::is_url(source)
        && native_proxy(
            source,
            &picture,
            probe,
            PROXY_MAX_WIDTH,
            PROXY_MAX_HEIGHT,
            bitrate,
            Pause::Never,
            |_| {},
        );
    #[cfg(not(target_os = "macos"))]
    let native = false;
    // NVENC and CUDA's decode with a slot of the machine's card (gpu.rs), held while FFmpeg runs; else libx264.
    let card = if native || !preview_fits_nvenc(probe.width, probe.height) {
        None
    } else {
        crate::gpu::take("a proxy")
    };
    let nvenc = card.is_some();
    let mut command = crate::util::quiet_ffmpeg();
    command.args([
        "-nostdin",
        "-y",
        "-threads",
        "2",
        "-filter_threads",
        filter_threads(nvenc),
    ]);
    let protocols = crate::util::protocols(source);
    if native {
        // The picture as encoded; the sound from the source.
        command
            .args(["-protocol_whitelist", "file,pipe", "-i"])
            .arg(&picture)
            .args(["-protocol_whitelist", protocols])
            .args(crate::util::url_args(source))
            .arg("-i")
            .arg(source)
            .args(["-map", "0:v:0", "-map", "1:a:0?", "-c:v", "copy"]);
    } else {
        let gop = (probe.fps / 2.0).round().max(1.0).to_string();
        let rate = format!("{}k", bitrate / 1000);
        let ceiling = format!("{}k", bitrate * 5 / 4 / 1000);
        let buffer = format!("{}k", bitrate * 2 / 1000);
        command
            .args(["-protocol_whitelist", protocols])
            .args(crate::util::url_args(source))
            .args(hardware_decode(nvenc))
            .arg("-i")
            .arg(source)
            .args([
                "-map",
                "0:v:0",
                "-map",
                "0:a:0?",
                "-vf",
                &format!(
                    "scale=w='min({PROXY_MAX_WIDTH},iw)':h='min({PROXY_MAX_HEIGHT},ih)':force_original_aspect_ratio=decrease:force_divisible_by=2:out_color_matrix=bt709:out_range=tv,format=yuv420p"
                ),
                "-colorspace",
                "bt709",
                "-color_primaries",
                "bt709",
                "-color_trc",
                "bt709",
                "-color_range",
                "tv",
            ])
            .args(preview_encoder(nvenc, "", Some(&rate), &ceiling, &buffer))
            .args(["-g", &gop, "-bf", "0"]);
    }
    command
        .args([
            "-c:a",
            "aac",
            "-b:a",
            "160k",
            "-ac",
            "2",
            "-movflags",
            "+faststart",
        ])
        .arg(&partial);
    // Never the command line in an error: a URL in it is a credential. FFmpeg's
    // own complaint can still name the URL, so callers scrub this error
    // (`cloud_media::scrub`) before showing or logging it.
    run_paused(&mut command, Pause::Never).map_err(|error| format!("proxy: {error}"))?;
    std::fs::rename(&partial, out).map_err(|error| error.to_string())
}

/// A cloud proxy's preview files: the proxy itself as the picture (a hard
/// link, so its bytes are on disk once) and its AAC sound copied out.
pub fn preview_from_cloud_proxy(
    source: &Path,
    probe: &Probe,
    paths: &CachePaths,
) -> Result<(), String> {
    let _ = std::fs::remove_file(&paths.proxy_done);
    let video_tmp = crate::util::partial(&paths.proxy, "mp4");
    let audio_tmp = crate::util::partial(&paths.audio, "m4a");
    let _ = std::fs::remove_file(&video_tmp);
    let result = (|| {
        if std::fs::hard_link(source, &video_tmp).is_err() {
            std::fs::copy(source, &video_tmp).map_err(|error| error.to_string())?;
        }
        if probe.has_audio {
            run(crate::util::quiet_ffmpeg()
                .args(["-y", "-protocol_whitelist", "file,pipe", "-i"])
                .arg(source)
                .args([
                    "-map",
                    "0:a:0",
                    "-vn",
                    "-c:a",
                    "copy",
                    "-movflags",
                    "+faststart",
                ])
                .arg(&audio_tmp))
            .map_err(|error| format!("preview sound: {error}"))?;
            std::fs::rename(&audio_tmp, &paths.audio).map_err(|error| error.to_string())?;
        }
        std::fs::rename(&video_tmp, &paths.proxy).map_err(|error| error.to_string())?;
        std::fs::write(&paths.proxy_done, b"").map_err(|error| error.to_string())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&video_tmp);
        let _ = std::fs::remove_file(&audio_tmp);
    }
    result
}

/// AVFoundation/VideoToolbox transcodes the picture without a raw-video pipe
/// or x264 frame queues. Audio is produced separately by the compatibility path.
#[cfg(target_os = "macos")]
/// A file's name for a log line (never a URL's query).
fn probe_name(source: &Path) -> String {
    if crate::util::is_url(source) {
        "a cloud file".to_owned()
    } else {
        source.display().to_string()
    }
}

#[cfg(target_os = "macos")]
/// Fit the preview in VideoToolbox with BT.709, half-second GOPs, no
/// B-frames and optional stereo AAC. None lets the native path try an
/// unsupported input. Some(false) goes straight to software after a stall
/// because the native path would enter the same hardware in-process.
fn hardware_video(
    source: &Path,
    probe: &Probe,
    (max_w, max_h): (u32, u32),
    bitrate: u64,
    sound: bool,
    partial: &Path,
    pause: Pause,
) -> Option<bool> {
    if std::env::var_os("EDIT_FFMPEG_VIDEO").is_some() {
        return None;
    }
    let fit = (f64::from(max_w) / f64::from(probe.width.max(2)))
        .min(f64::from(max_h) / f64::from(probe.height.max(2)))
        .min(1.0);
    let even = |size: u32| ((f64::from(size) * fit).round() as u32 / 2 * 2).max(2);
    let (width, height) = (even(probe.width), even(probe.height));
    let fps = if probe.fps.is_finite() && probe.fps > 0.0 {
        probe.fps
    } else {
        30.0
    };
    // FFmpeg turns a phone's video upright only for frames it decodes to memory: these stay on the GPU, so it's
    // turned here (without it, a portrait clip's preview was sideways and squashed while its export was upright).
    let turned = match crate::probe::info(source)
        .ok()?
        .first(crate::probe::Kind::Video)?
        .rotation
        .unwrap_or(0)
        .rem_euclid(360)
    {
        0 => "",
        90 => "transpose_vt=dir=cclock,",
        180 => "transpose_vt=dir=reversal,",
        270 => "transpose_vt=dir=clock,",
        _ => return None,
    };
    let gop = (fps / 2.0).round().max(1.0).to_string();
    let rate = format!("{}k", bitrate / 1000);
    let ceiling = format!("{}k", bitrate * 5 / 4 / 1000);
    let buffer = format!("{}k", bitrate * 2 / 1000);
    let mut command = crate::util::quiet_ffmpeg();
    command
        .args(["-nostdin",
            "-progress",
            "pipe:1",
            "-y",
            "-threads",
            "2",
            "-hwaccel",
            "videotoolbox",
            "-hwaccel_output_format",
            "videotoolbox_vld",
            ]).args(crate::util::input_args(source))
        .arg("-i")
        .arg(source)
        .args(["-map", "0:v:0"])
        .args(if sound { &["-map", "0:a:0?"][..] } else { &[][..] })
        .args([
            "-vf",
            &format!(
                "{turned}scale_vt=w={width}:h={height}:color_matrix=bt709:color_primaries=bt709:color_transfer=bt709"
            ),
            "-fps_mode",
            "cfr",
            "-r",
            &format!("{fps}"),
            "-c:v",
            "h264_videotoolbox",
            "-prio_speed",
            "1",
            "-b:v",
            &rate,
            "-maxrate",
            &ceiling,
            "-bufsize",
            &buffer,
            "-g",
            &gop,
            "-bf",
            "0",
            // No colour tags here: scale_vt converts to BT.709 and tags the
            // frames itself, and footage with none of its own fails with them.
        ])
        .args(if sound {
            &["-c:a", "aac", "-b:a", "160k", "-ac", "2"][..]
        } else {
            &["-an"][..]
        })
        .args(["-movflags", "+faststart"])
        .arg(partial);
    let mut watch = FrameWatch::new(HARDWARE_FRAME_WAIT);
    match run_watched(&mut command, pause, Some(&mut watch), |_| {}) {
        Ok(_) => Some(true),
        Err(error) => {
            let _ = std::fs::remove_file(partial);
            // FFmpeg's complaint can name a URL, which is a credential.
            let why = if !watch.stalled && crate::util::is_url(source) {
                "FFmpeg failed".to_owned()
            } else {
                error
            };
            crate::log::warn(
                "media",
                format!(
                    "hardware proxy of {}: {why}; {}",
                    probe_name(source),
                    if watch.stalled {
                        "using libx264"
                    } else {
                        "trying the native reader"
                    },
                ),
            );
            watch.stalled.then_some(false)
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) const NATIVE_PROXY_ARG: &str = "--edit-native-proxy";

/// The compatibility transcode uses AVFoundation for input FFmpeg's hardware
/// path refused. Run it in a child so even a stuck VideoToolbox call can be
/// ended before the same job retries with libx264.
#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
fn native_proxy(
    source: &Path,
    output: &Path,
    probe: &Probe,
    max_w: u32,
    max_h: u32,
    bitrate: u64,
    pause: Pause,
    mut progress: impl FnMut(f32),
) -> bool {
    if std::env::var_os("EDIT_FFMPEG_VIDEO").is_some() {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let mut command = Command::new(exe);
    command.arg(NATIVE_PROXY_ARG);
    // Only Edit's executable entry points implement the child command.
    if !crate::util::guard_media_child(&mut command) {
        return false;
    }
    let fit = (f64::from(max_w) / f64::from(probe.width.max(2)))
        .min(f64::from(max_h) / f64::from(probe.height.max(2)))
        .min(1.0);
    let even = |size: u32| ((f64::from(size) * fit).round() as u32 / 2 * 2).max(2);
    let fps = if probe.fps.is_finite() && probe.fps > 0.0 {
        probe.fps
    } else {
        30.0
    };
    let frames = (probe.duration * fps).ceil().max(1.0) as i64;
    command.arg(source).arg(output).args([
        even(probe.width).to_string(),
        even(probe.height).to_string(),
        fps.to_string(),
        frames.to_string(),
        bitrate.to_string(),
    ]);
    let mut watch = FrameWatch::new(HARDWARE_FRAME_WAIT);
    let result = run_watched(&mut command, pause, Some(&mut watch), |frame| {
        progress((frame as f32 / frames as f32).min(0.99));
    });
    if let Err(error) = result {
        let _ = std::fs::remove_file(output);
        crate::log::warn(
            "media",
            format!(
                "native preview of {}: {error}; using libx264",
                probe_name(source)
            ),
        );
        return false;
    }
    true
}

#[cfg(target_os = "macos")]
pub(crate) fn native_proxy_main(
    args: impl Iterator<Item = std::ffi::OsString>,
) -> std::process::ExitCode {
    use crate::mac_media::{Order, Reader, Writer, WriterOptions};
    use std::process::ExitCode;
    let args: Vec<_> = args.collect();
    let [source, output, width, height, fps, frames, bitrate] = args.as_slice() else {
        return ExitCode::from(2);
    };
    fn number(arg: &std::ffi::OsStr) -> &str {
        arg.to_str().unwrap_or_default()
    }
    let (Ok(width), Ok(height), Ok(fps), Ok(frames), Ok(bitrate)) = (
        number(width).parse::<u32>(),
        number(height).parse::<u32>(),
        number(fps).parse::<f64>(),
        number(frames).parse::<i64>(),
        number(bitrate).parse::<u64>(),
    ) else {
        return ExitCode::from(2);
    };
    let result = (|| {
        let mut reader = Reader::open(Path::new(source), width, height)?;
        let mut writer = Writer::open(
            Path::new(output),
            width,
            height,
            fps,
            WriterOptions {
                hevc: false,
                bitrate,
                key_interval: (fps / 2.0).round().max(1.0) as i32,
                finished: false,
                faststart: true,
                yuv420: false,
            },
        )?;
        let stride = width as usize * 4;
        let mut bgra = vec![0; stride * height as usize];
        let mut reported = Instant::now();
        for frame in 0..frames {
            reader.frame(frame as f64 / fps, &mut bgra, Order::Bgra, frame > 0)?;
            writer.frame(frame, &bgra, stride, Order::Bgra)?;
            if reported.elapsed() >= Duration::from_millis(250) || frame == 0 || frame + 1 == frames
            {
                println!("frame={}", frame + 1);
                reported = Instant::now();
            }
        }
        writer.finish(frames)
    })();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

pub fn make_image_thumbs(source: &Path, paths: &CachePaths) -> Result<u32, String> {
    let partial = crate::util::partial(&paths.thumbs, "jpg");
    #[cfg(target_os = "macos")]
    let result = crate::mac_media::image_thumbnail(source, &partial);
    #[cfg(not(target_os = "macos"))]
    let result = run(crate::util::ffmpeg_command()
        .args(["-v", "error", "-y", "-threads", "1", "-i"])
        .arg(source)
        .args([
            "-frames:v",
            "1",
            "-vf",
            "scale=320:320:force_original_aspect_ratio=decrease",
            "-threads",
            "1",
        ])
        .arg(&partial))
    .map(|_| ());
    if let Err(error) = result {
        let _ = std::fs::remove_file(&partial);
        return Err(error);
    }
    std::fs::rename(&partial, &paths.thumbs).map_err(|error| error.to_string())?;
    crate::util::write_atomic(&paths.thumbs_meta, br#"{"count":1,"interval":30}"#)
        .map_err(|error| error.to_string())?;
    Ok(1)
}

/// One byte per 1/`PEAKS_PER_SECOND` s: the peak absolute amplitude scaled to 0..255.
pub fn make_peaks(source: &Path, out: &Path) -> Result<(), String> {
    let rate = PEAKS_PER_SECOND * 40;
    let tmp = out.with_extension("partial");
    // Background work beside the player: below what a person watches.
    let mut child = crate::util::background_command(&mut crate::util::quiet_ffmpeg())
        .args(crate::util::input_args(source))
        .arg("-i")
        .arg(source)
        .args([
            "-map",
            "0:a:0",
            "-ac",
            "1",
            "-ar",
            &rate.to_string(),
            "-f",
            "f32le",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("ffmpeg: {error}"))?;
    let result = (|| {
        let mut reader = BufReader::new(child.stdout.take().ok_or("ffmpeg stdout")?);
        let mut writer =
            BufWriter::new(std::fs::File::create(&tmp).map_err(|error| error.to_string())?);
        let mut sample = [0; 4];
        let mut peak = 0.0_f32;
        let mut count = 0;
        loop {
            match reader.read_exact(&mut sample) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(error) => return Err(error.to_string()),
            }
            peak = peak.max(f32::from_le_bytes(sample).abs());
            count += 1;
            if count == 40 {
                writer
                    .write_all(&[(peak.min(1.0).sqrt() * 255.0).round() as u8])
                    .map_err(|error| error.to_string())?;
                count = 0;
                peak = 0.0;
            }
        }
        if count > 0 {
            writer
                .write_all(&[(peak.min(1.0).sqrt() * 255.0).round() as u8])
                .map_err(|error| error.to_string())?;
        }
        writer.flush().map_err(|error| error.to_string())
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|error| error.to_string())?;
    if result.is_err() || !status.success() {
        let _ = std::fs::remove_file(&tmp);
        result?;
        return Err("waveform decoding failed".to_owned());
    }
    std::fs::rename(tmp, out).map_err(|error| error.to_string())
}

#[cfg(test)]
mod background_tests {
    use super::*;

    #[test]
    fn tiny_or_thin_previews_use_software_even_with_a_working_card() {
        for (w, h) in [(128, 72), (144, 256), (256, 48), (256, 1440), (4096, 100)] {
            assert!(!preview_fits_nvenc(w, h), "{w}×{h}");
        }
        for (w, h) in [(146, 50), (256, 144), (1080, 1920), (3840, 2160)] {
            assert!(preview_fits_nvenc(w, h), "{w}×{h}");
        }
    }

    #[test]
    fn a_light_preview_can_share_the_input_and_fail_without_losing_the_main_picture() {
        let dir = std::env::temp_dir().join(format!("edit-paired-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = CachePaths::in_dir(&dir);
        let info = Probe {
            kind: MediaKind::Video,
            duration: 0.5,
            width: 320,
            height: 180,
            fps: 30.,
            has_audio: false,
        };
        let mut command = crate::util::ffmpeg_command();
        command
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=30:duration=0.5",
                "-map",
                "0:v:0",
                "-c:v",
                "libx264",
                "-threads",
                "1",
            ])
            .arg(&paths.proxy);
        let mut pair = |path: &Path, stop| {
            encode_previews(&mut command, &info, Some(path), || stop, &mut |_| {})
        };
        let light = pair(&paths.light, false).unwrap().unwrap();
        assert_eq!(probe(light.path()).unwrap(), info);
        assert_eq!(probe(&paths.proxy).unwrap(), info);
        let draft = light.path().to_owned();
        drop(light);
        assert!(!draft.exists());
        // The second output has no parent. Still make the main preview
        // unless the server stopped in between.
        let missing = dir.join("absent/light.mp4");
        std::fs::remove_file(&paths.proxy).unwrap();
        assert!(pair(&missing, false).unwrap().is_none());
        assert_eq!(probe(&paths.proxy).unwrap(), info);
        assert_eq!(pair(&missing, true).err().as_deref(), Some("cancelled"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn existing_light_picture_survives_a_rebuilt_main_preview_and_a_failed_source() {
        let dir = std::env::temp_dir().join(format!("edit-reuse-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = CachePaths::in_dir(&dir);
        let source = dir.join("source.mp4");
        assert!(crate::util::ffmpeg_command()
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=30:duration=0.5",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=0.5:sample_rate=48000",
                "-c:v",
                "libx264",
                "-threads",
                "1",
                "-c:a",
                "aac",
            ])
            .arg(&source)
            .status()
            .unwrap()
            .success());
        let info = probe(&source).unwrap();
        std::fs::write(&paths.light, b"already here").unwrap();
        let make = || make_proxy(&source, &info, &paths, true, || false, |_| {});
        make().unwrap();
        assert!(paths.proxy_done.is_file());
        assert!(probe(&paths.audio).unwrap().has_audio);
        assert!(!probe(&paths.proxy).unwrap().has_audio);
        std::fs::remove_file(&source).unwrap();
        assert!(make().is_err());
        assert!(!paths.proxy_done.exists());
        assert_eq!(std::fs::read(&paths.light).unwrap(), b"already here");
        assert!(std::fs::read_dir(&dir).unwrap().all(|f| !f
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".partial.")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn repeated_frames_do_not_extend_the_deadline_but_pauses_do() {
        let mut watch = FrameWatch::new(Duration::from_secs(10));
        let start = watch.since;
        watch.frame.store(3, Ordering::Relaxed);
        assert!(!watch.expired(false, start + Duration::from_secs(9)));
        assert!(!watch.expired(true, start + Duration::from_secs(30)));
        watch.frame.store(3, Ordering::Relaxed);
        assert!(!watch.expired(false, start + Duration::from_secs(39)));
        assert!(watch.expired(false, start + Duration::from_secs(40)));
    }

    #[test]
    fn stalled_encoder_is_killed_and_reaped() {
        let mut watch = FrameWatch::new(Duration::from_millis(500));
        let error = run_watched(
            Command::new("sh").args(["-c", "echo frame=7; exec sleep 10"]),
            Pause::Never,
            Some(&mut watch),
            |_| {},
        )
        .unwrap_err();
        assert!(watch.stalled, "{error}");
        assert_eq!(watch.last, 7);
    }

    #[test]
    fn background_work_stops_while_foreground_work_runs() {
        // Watched, not timed: the job is seen stopped (ps says T) while an
        // export holds the foreground, and finishing once it's let go. It
        // was a stopwatch (held 1.5 s, so done after 2.2 s), and a loaded
        // runner's late thread made it 1.6 s (CI's Linux, Nov 8, twice).
        let dir = std::env::temp_dir().join(format!("edit-background-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = format!(
            "echo $$ > '{0}/pid'; while [ ! -f '{0}/go' ]; do sleep 0.02; done; echo done",
            dir.display()
        );
        let job =
            std::thread::spawn(move || run_background(Command::new("sh").args(["-c", &script])));
        let deadline = Instant::now() + Duration::from_secs(30);
        let pid = loop {
            if let Ok(pid) = std::fs::read_to_string(dir.join("pid")) {
                if !pid.trim().is_empty() {
                    break pid.trim().to_owned();
                }
            }
            assert!(Instant::now() < deadline, "the job never started");
            std::thread::sleep(Duration::from_millis(10));
        };
        let state = || {
            let out = Command::new("ps")
                .args(["-o", "state=", "-p", &pid])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        let export = foreground();
        while !state().starts_with('T') {
            assert!(
                Instant::now() < deadline,
                "never stopped for the export: {}",
                state()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let child_pid = pid.trim().parse::<i32>().unwrap();
        // SAFETY: getpgid only queries the stopped child's process group.
        assert_eq!(unsafe { libc::getpgid(child_pid) }, child_pid);
        // Stopped, it can't see this until it's continued.
        std::fs::write(dir.join("go"), "").unwrap();
        assert!(state().starts_with('T'));
        assert!(!job.is_finished());
        drop(export);
        let out = job.join().unwrap().unwrap();
        assert_eq!(String::from_utf8_lossy(&out).trim(), "done");
        let _ = std::fs::remove_dir_all(&dir);
        // An import's proxy (Pause::Never) runs to its end beside the export.
        let export = foreground();
        let (sent, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sent.send(run_paused(
                Command::new("sh").args(["-c", "echo ran"]),
                Pause::Never,
            ));
        });
        let out = finished
            .recv_timeout(Duration::from_secs(30))
            .expect("held while the export ran")
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out).trim(), "ran");
        drop(export);
        // Smooth playback's render doesn't take the foreground.
        as_background(|| {
            assert!(!foreground().0);
        });
        assert!(foreground().0);
        // Failures say what FFmpeg said last.
        let error =
            run_background(Command::new("sh").args(["-c", "echo first >&2; echo why >&2; exit 3"]))
                .unwrap_err();
        assert_eq!(error, "why");
    }
}

#[cfg(all(test, target_os = "macos"))]
mod hardware_tests {
    use super::*;

    /// Each corner its own grey, so a picture turned the wrong way (or not at all) can't pass.
    #[test]
    fn a_turned_phone_video_is_upright_in_its_hardware_preview() {
        let dir = std::env::temp_dir().join(format!("edit-turned-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ffmpeg = |args: &[&str]| {
            let out = crate::util::ffmpeg_command()
                .args(["-v", "error", "-y"])
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            out.stdout
        };
        let source = dir.join("0.mp4");
        ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "color=gray:size=640x360:rate=30:duration=0.5,format=yuv420p,\
             geq=lum='40+50*gte(X,W/2)+100*gte(Y,H/2)':cb=128:cr=128",
            "-c:v",
            "libx264",
            source.to_str().unwrap(),
        ]);
        let grey = |path: &Path| {
            ffmpeg(&[
                "-i",
                path.to_str().unwrap(),
                "-frames:v",
                "1",
                "-pix_fmt",
                "gray",
                "-f",
                "rawvideo",
                "pipe:1",
            ])
        };
        for (turn, size) in [
            ("0", (640, 360)),
            ("90", (360, 640)),
            ("-90", (360, 640)),
            ("180", (640, 360)),
        ] {
            let turned = dir.join(format!("turned{turn}.mp4"));
            ffmpeg(&[
                "-display_rotation",
                turn,
                "-i",
                source.to_str().unwrap(),
                "-c",
                "copy",
                turned.to_str().unwrap(),
            ]);
            let info = probe(&turned).unwrap();
            assert_eq!((info.width, info.height), size, "{turn}");
            let made = dir.join(format!("made{turn}.mp4"));
            let done = hardware_video(
                &turned,
                &info,
                (640, 640),
                2_000_000,
                false,
                &made,
                Pause::Never,
            );
            if turn == "0" && done != Some(true) {
                // A Mac without the hardware encoder (a virtual one): the other paths make its previews.
                break;
            }
            assert_eq!(done, Some(true), "{turn}");
            let shown = probe(&made).unwrap();
            assert_eq!((shown.width, shown.height), size, "{turn}");
            let (a, b) = (grey(&turned), grey(&made));
            assert_eq!(a.len(), b.len(), "{turn}");
            let delta = a
                .iter()
                .zip(&b)
                .map(|(a, b)| u64::from(a.abs_diff(*b)))
                .sum::<u64>() as f64
                / a.len() as f64;
            assert!(delta < 6.0, "turned {turn}: {delta} off");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod rate_tests {
    use super::*;

    #[test]
    fn a_rate_no_video_has_is_not_taken() {
        assert_eq!(
            parse_rate(Some("30000/1001")).map(|fps| (fps * 1000.0).round()),
            Some(29970.0)
        );
        assert_eq!(parse_rate(Some("1000/90000")), None);
        assert_eq!(parse_rate(Some("90000/1")), None);
        assert_eq!(parse_rate(Some("0/0")), None);
    }
}

#[cfg(test)]
mod analysis_input_tests {
    use super::*;

    #[test]
    fn a_media_analysed_from_another_file_reads_it_until_told_otherwise() {
        // A pieced proxy's address (its port changes; the key is the identity) and its original.
        let proxy = Path::new("http://127.0.0.1:7710/api/cloud/preview?key=edit%2Fpieces%2Fv2%2Fsha256%2Fab%2Fproxy.mp4");
        let original = PathBuf::from("/footage/ten-hours.mp4");
        assert_eq!(analysis_input(proxy), proxy);
        analyse_from(proxy, Some(original.clone()));
        let moved = Path::new("http://127.0.0.1:7700/api/cloud/preview?key=edit%2Fpieces%2Fv2%2Fsha256%2Fab%2Fproxy.mp4");
        assert_eq!(analysis_input(moved), original);
        analyse_from(proxy, None);
        assert_eq!(analysis_input(proxy), proxy);
    }
}
