//! Smooth slow motion (apps/server/src/slowed_media.ts, rife.ts and broll.ts's renderers): a smoothed render is
//! footage with its speed baked into new frames, made by VideoToolbox's frame-rate conversion on a Mac, RIFE (v4.6,
//! through rife-ncnn-vulkan on a real GPU) on Linux, and FFmpeg's motion-compensated interpolation where neither can.
//! The media carries a marker (`smoothed slow motion`, its note `{of, source_in, speed}`) so the slowdown stays
//! known after the clip goes back to 1×, and tools never slow the baked copy a second time.
//!
//! The work itself (`render`) is blocking; the agent's tool that cuts a slowed clip into a smoothed one, and its
//! background job and swap-in, are S6a's (broll.ts `smoothSlowMotion`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Once, OnceLock};
use std::time::{Duration, Instant};

use edit_core::{ClipContent, Marker, Media, Project};
use regex::Regex;
use serde_json::{json, Value};

use crate::diag;
use crate::files::is_file;

pub const SMOOTHED: &str = "smoothed slow motion";
// Kept at v2 through the tie fix (bf527d34): only a frame exactly between two pictures changes, not worth smoothing every slowed clip again.
const MAC_SMOOTHER: &str = "vt-frame-rate-conversion-v2";

/// What a smoothed render's marker says.
#[derive(Clone, Debug, PartialEq)]
pub struct Smoothed {
    /// The media the render was made from (`None` only for a render from before this was marked, known by its name).
    pub of: Option<String>,
    /// Where in that media it started.
    pub source_in: f64,
    /// The speed baked into the render (0.85: it plays at 85% speed).
    pub speed: f64,
}

static LEGACY: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)-(\d+(?:\.\d+)?)x-[0-9a-f]{12}\.mp4$").ok());

/// What a media's smoothed-slow-motion marker says, or `None` for any other file.
pub fn smoothed_info(media: &Media) -> Option<Smoothed> {
    let note = media
        .markers
        .iter()
        .find(|marker| marker.name == SMOOTHED)
        .map(|marker| marker.note.as_str());
    if let Some(parsed) = note.and_then(|note| serde_json::from_str::<Value>(note).ok()) {
        let of = parsed.get("of").and_then(Value::as_str);
        let source_in = parsed.get("source_in").and_then(Value::as_f64);
        let speed = parsed.get("speed").and_then(Value::as_f64);
        if let (Some(of), Some(source_in), Some(speed)) = (of, source_in, speed) {
            if source_in.is_finite() && speed > 0.0 && speed < 1.0 {
                return Some(Smoothed {
                    of: Some(of.to_owned()),
                    source_in,
                    speed,
                });
            }
        }
    }
    // Before the marker, the only record was the render's name (`clip-0.50x-<hash>.mp4`).
    let speed: f64 = LEGACY
        .as_ref()?
        .captures(&media.name)?
        .get(1)?
        .as_str()
        .parse()
        .ok()?;
    (speed > 0.0 && speed < 1.0).then_some(Smoothed {
        of: None,
        source_in: 0.0,
        speed,
    })
}

/// The marker a smoothed render carries.
pub fn smoothed_marker(info: &Smoothed) -> Marker {
    Marker {
        time: 0.0,
        name: SMOOTHED.to_owned(),
        note: json!({"of": info.of, "source_in": info.source_in, "speed": info.speed}).to_string(),
    }
}

/// `media` with its smoothed-slow-motion marker replaced (its other points kept).
pub fn mark_smoothed(media: &mut Media, info: &Smoothed) {
    media.markers.retain(|marker| marker.name != SMOOTHED);
    media.markers.push(smoothed_marker(info));
}

/// A number as JavaScript's `String(x)` writes it.
fn display(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e15 {
        format!("{}", x as i64)
    } else {
        format!("{x}")
    }
}

/// Why `clip` may not be slowed as it is, or `None` when it may: only a new or deeper slowdown of a smoothed render.
pub fn compounded_slowdown(
    project: &Project,
    clip: &edit_core::Clip,
    before: Option<&edit_core::Clip>,
) -> Option<String> {
    let ClipContent::Video { media, speed, .. } = &clip.content else {
        return None;
    };
    if *speed >= 0.999 {
        return None;
    }
    if let Some(before) = before {
        let earlier = match &before.content {
            ClipContent::Video { media, speed, .. } | ClipContent::Audio { media, speed, .. } => {
                Some((media, *speed))
            }
            _ => None,
        };
        if let Some((was, slowed)) = earlier {
            if was == media && *speed >= slowed - 1e-9 {
                return None;
            }
        }
    }
    let media = project.media(media)?;
    let smoothed = smoothed_info(media)?;
    let original = smoothed.of.map_or_else(
        || "its original media".to_owned(),
        |of| format!("{of}, the original it was rendered from"),
    );
    Some(format!(
        "{} already has {}× slow motion baked into it; slowing it again compounds it. Use {original} instead",
        media.name,
        display(smoothed.speed)
    ))
}

// ---------------------------------------------------------------- RIFE

/// RIFE's program and its model's folder (flownet.param, flownet.bin).
#[derive(Clone, Debug, PartialEq)]
pub struct Rife {
    pub program: PathBuf,
    pub model: PathBuf,
}

/// RIFE as the look at start found it.
static PROBE: LazyLock<Probe> = LazyLock::new(Probe::default);

struct Probe {
    started: Once,
    found: Arc<OnceLock<Option<Rife>>>,
}

impl Default for Probe {
    fn default() -> Self {
        Self {
            started: Once::new(),
            found: Arc::default(),
        }
    }
}

impl Probe {
    fn warm(&self, look: impl FnOnce() -> Option<Rife> + Send + 'static) {
        self.started.call_once(|| {
            let answer = self.found.clone();
            let _ = std::thread::Builder::new()
                .name("rife-look".into())
                .spawn(move || {
                    let _ = answer.set(look());
                });
        });
    }

    fn cached(&self) -> Option<Rife> {
        self.found.get().cloned().flatten()
    }
}

/// RIFE's files: those a Bun release wrote to `<home>/bin/rife`, the `rife` folder a Linux release ships beside this
/// program, else the checkout's `app/rife` (scripts/rife.sh); none off Linux or without them.
pub fn files(home: &Path) -> Option<Rife> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let installed = home.join("bin").join("rife");
    let shipped = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("rife")));
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../rife");
    [Some(installed), shipped, Some(repo)]
        .into_iter()
        .flatten()
        .find_map(|dir| {
            let program = dir.join("rife-ncnn-vulkan");
            let model = dir.join("rife-v4.6");
            (is_file(&program) && is_file(&model.join("flownet.bin")))
                .then_some(Rife { program, model })
        })
}

/// RIFE when it can smooth here, as `warm` found it; `None` until that look is done (a smoothing that starts in the
/// first seconds after launch is FFmpeg's).
pub fn rife() -> Option<Rife> {
    PROBE.cached()
}

/// Looks for RIFE once (at start, on a thread of its own): two tiny frames through it, to see what device it runs on
/// and that it runs at all.
pub fn warm(home: PathBuf) {
    PROBE.warm(move || files(&home).and_then(|have| check(&home, have)));
}

fn ffmpeg() -> String {
    edit_engine::util::ffmpeg().to_string_lossy().into_owned()
}

fn strings(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

/// Whether RIFE runs here on a real GPU.
pub fn check(home: &Path, have: Rife) -> Option<Rife> {
    let dir = home.join(format!(".rife-check-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let result = (|| {
        std::fs::create_dir_all(dir.join("in")).ok()?;
        std::fs::create_dir_all(dir.join("out")).ok()?;
        for name in ["1", "2"] {
            let mut argv = strings(&[
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=gray:s=64x64",
                "-frames:v",
                "1",
            ]);
            argv.insert(0, ffmpeg());
            argv.push(
                dir.join("in")
                    .join(format!("{name}.png"))
                    .to_string_lossy()
                    .into_owned(),
            );
            let _ = crate::process::run(&argv, Duration::from_secs(30));
        }
        let argv = vec![
            have.program.to_string_lossy().into_owned(),
            "-i".to_owned(),
            dir.join("in").to_string_lossy().into_owned(),
            "-o".to_owned(),
            dir.join("out").to_string_lossy().into_owned(),
            "-m".to_owned(),
            have.model.to_string_lossy().into_owned(),
            "-n".to_owned(),
            "3".to_owned(),
        ];
        let ran = crate::process::run(&argv, Duration::from_secs(30));
        let (ok, said) = match ran {
            Ok(done) => (
                done.status.success(),
                format!("{}{}", done.stdout_text(), done.stderr_text()),
            ),
            Err(error) => (false, error.to_string()),
        };
        let first = device_of(&said);
        match first {
            Some(device) if ok => {
                if Regex::new(r"(?i)llvmpipe|swiftshader|software")
                    .is_ok_and(|soft| soft.is_match(&device))
                {
                    diag::info(
                        "broll",
                        &format!("RIFE would run on Vulkan's software device ({device}); smoothing stays FFmpeg's"),
                    );
                    None
                } else {
                    diag::info(
                        "broll",
                        &format!("smoothing slow motion with RIFE on {device}"),
                    );
                    Some(have)
                }
            }
            _ => {
                let last = said
                    .trim()
                    .lines()
                    .last()
                    .unwrap_or("it didn't start")
                    .to_owned();
                diag::warn(
                    "broll",
                    &format!("RIFE didn't run here ({last}); smoothing stays FFmpeg's"),
                );
                None
            }
        }
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// The first Vulkan device rife-ncnn-vulkan names (`[0 NVIDIA GeForce RTX 4060]  queueC=…`).
pub fn device_of(said: &str) -> Option<String> {
    said.lines().find_map(|line| {
        let rest = line.strip_prefix("[0 ")?;
        let (device, _) = rest.split_once(']')?;
        (!device.is_empty()).then(|| device.to_owned())
    })
}

/// FFmpeg's `-framerate` for `fps`: NTSC rates as their exact fraction.
pub fn rate(fps: f64) -> String {
    let ntsc = (fps * 1001.0).round();
    if (fps - fps.round()).abs() > 1e-6 && (ntsc / 1001.0 - fps).abs() < 1e-6 {
        format!("{ntsc}/1001")
    } else {
        format!("{}", fps.round() as i64)
    }
}

/// The encoder's settings for footage Edit makes and then edits: a keyframe every half second and no B-frames.
pub fn seekable(fps: f64) -> Vec<String> {
    vec![
        "-g".to_owned(),
        ((fps / 2.0).round() as i64).max(1).to_string(),
        "-bf".to_owned(),
        "0".to_owned(),
    ]
}

/// A stretch's frame rate and colour matrix as FFmpeg reads them (the matrix by size when untagged).
fn probe_stretch(input: &str) -> (f64, String) {
    let info = edit_engine::probe::info_within(Path::new(input), Duration::from_secs(30)).ok();
    let stream = info.as_ref().and_then(|info| {
        info.streams
            .iter()
            .find(|stream| stream.kind == edit_engine::probe::Kind::Video)
    });
    let fps = stream
        .and_then(|stream| {
            stream
                .avg_frame_rate
                .value()
                .or_else(|| stream.r_frame_rate.value())
        })
        .unwrap_or(30.0);
    let tagged = stream
        .and_then(|stream| stream.color_space.as_deref())
        .unwrap_or("");
    let matrix = if ["bt709", "bt470bg", "smpte170m", "bt2020nc"].contains(&tagged) {
        tagged.to_owned()
    } else if stream.and_then(|stream| stream.height).unwrap_or(0) >= 720 {
        "bt709".to_owned()
    } else {
        "smpte170m".to_owned()
    };
    (fps, matrix)
}

/// What one smoothing is asked to make.
#[derive(Clone, Debug)]
pub struct Ask {
    pub input: String,
    pub start: f64,
    pub length: f64,
    pub speed: f64,
    pub fps: f64,
    pub width: u32,
    pub height: u32,
    pub out: PathBuf,
    /// The longest it may take.
    pub limit: Duration,
}

/// Why an ask can't be smoothed, or `None` when it can.
pub fn check_ask(ask: &Ask) -> Option<String> {
    if !(ask.speed > 0.0 && ask.speed < 1.0) {
        return Some(format!(
            "speed must be above 0 and below 1 to slow down (got {})",
            display(ask.speed)
        ));
    }
    if !(ask.length > 0.0 && ask.length.is_finite()) || !(ask.start >= 0.0 && ask.start.is_finite())
    {
        return Some("the stretch to smooth must start at or after 0 and last a while".to_owned());
    }
    if !(ask.fps > 0.0 && ask.fps.is_finite()) || ask.width < 2 || ask.height < 2 {
        return Some("the frame rate and size to smooth to must be set".to_owned());
    }
    None
}

fn run_tool(argv: &[String], left: Duration, what: &str) -> Result<(), String> {
    match crate::process::run(argv, left) {
        Ok(done) if done.status.success() => Ok(()),
        Ok(done) => Err(format!(
            "{what}: {}",
            crate::process::last_line(&done.stderr_text(), "it failed")
        )),
        Err(error) => Err(format!("{what}: {error}")),
    }
}

fn count_pngs(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "png"))
                .count()
        })
        .unwrap_or(0)
}

/// RIFE's smoothing (rife.ts `smooth`): the stretch as PNGs, RIFE's frames between them (the count the real frames
/// times the slowing, so each lands where it plays), encoded with libx264 at CRF 15. `work` is removed after.
pub fn smooth_with_rife(rife: &Rife, ask: &Ask, work: &Path) -> Result<(), String> {
    let began = Instant::now();
    let left = || {
        ask.limit
            .saturating_sub(began.elapsed())
            .max(Duration::from_secs(5))
    };
    let (source_fps, matrix) = probe_stretch(&ask.input);
    let frames = work.join("in");
    let made = work.join("out");
    let _ = std::fs::remove_dir_all(work);
    std::fs::create_dir_all(&frames).map_err(|error| error.to_string())?;
    std::fs::create_dir_all(&made).map_err(|error| error.to_string())?;
    let result = (|| {
        let mut argv = vec![ffmpeg()];
        argv.extend(strings(&[
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-ss",
        ]));
        argv.push(format!("{:.4}", ask.start));
        argv.push("-t".into());
        argv.push(format!("{:.4}", ask.length));
        argv.extend([
            "-i".to_owned(),
            ask.input.clone(),
            "-an".to_owned(),
            "-vf".to_owned(),
        ]);
        argv.push(format!(
            "scale=w='min({w},iw)':h='min({h},ih)':force_original_aspect_ratio=decrease:force_divisible_by=2:in_color_matrix={matrix},format=rgb24",
            w = ask.width,
            h = ask.height
        ));
        argv.extend(strings(&["-fps_mode", "passthrough"]));
        argv.push(frames.join("%08d.png").to_string_lossy().into_owned());
        run_tool(&argv, left(), "reading the stretch")?;
        let real = count_pngs(&frames);
        if real < 2 {
            return Err(format!("the stretch had {real} frame(s)"));
        }
        let wanted =
            real.max(((real as f64 * ask.fps) / (source_fps * ask.speed)).round() as usize);
        let argv = vec![
            rife.program.to_string_lossy().into_owned(),
            "-i".to_owned(),
            frames.to_string_lossy().into_owned(),
            "-o".to_owned(),
            made.to_string_lossy().into_owned(),
            "-m".to_owned(),
            rife.model.to_string_lossy().into_owned(),
            "-n".to_owned(),
            wanted.to_string(),
            "-j".to_owned(),
            "4:2:4".to_owned(),
            "-f".to_owned(),
            "%08d.png".to_owned(),
        ];
        run_tool(&argv, left(), "RIFE")?;
        let count = count_pngs(&made);
        if count != wanted {
            return Err(format!("RIFE made {count} frames, not {wanted}"));
        }
        let mut argv = vec![ffmpeg()];
        argv.extend(strings(&[
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-framerate",
        ]));
        argv.push(rate(ask.fps));
        argv.extend([
            "-i".to_owned(),
            made.join("%08d.png").to_string_lossy().into_owned(),
        ]);
        argv.push("-vf".to_owned());
        argv.push(format!(
            "scale=out_color_matrix={matrix}:out_range=tv,format=yuv420p"
        ));
        argv.extend([
            "-colorspace".to_owned(),
            matrix.clone(),
            "-color_range".to_owned(),
            "tv".to_owned(),
        ]);
        argv.extend(strings(&[
            "-c:v", "libx264", "-preset", "veryfast", "-crf", "15",
        ]));
        argv.extend(seekable(ask.fps));
        argv.extend(strings(&["-movflags", "+faststart"]));
        argv.push(ask.out.to_string_lossy().into_owned());
        run_tool(&argv, left(), "encoding the smoothed frames")
    })();
    let _ = std::fs::remove_dir_all(work);
    result
}

/// FFmpeg's smoothing (broll.ts's last resort): motion-compensated interpolation, two threads.
pub fn smooth_with_ffmpeg(ask: &Ask) -> Result<(), String> {
    let filter = format!(
        "scale=w='min({w},iw)':h='min({h},ih)':force_original_aspect_ratio=decrease:force_divisible_by=2,setpts=PTS/{speed:.6},minterpolate=fps={fps}:mi_mode=mci:mc_mode=aobmc:me_mode=bidir:vsbmc=1,format=yuv420p",
        w = ask.width,
        h = ask.height,
        speed = ask.speed,
        fps = display(ask.fps)
    );
    let mut argv = vec![ffmpeg()];
    argv.extend(strings(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-threads",
        "2",
        "-filter_threads",
        "1",
        "-ss",
    ]));
    argv.push(format!("{:.4}", ask.start));
    argv.push("-t".into());
    argv.push(format!("{:.4}", ask.length));
    argv.extend([
        "-i".to_owned(),
        ask.input.clone(),
        "-an".to_owned(),
        "-vf".to_owned(),
        filter,
    ]);
    argv.extend(strings(&[
        "-c:v", "libx264", "-preset", "veryfast", "-crf", "15",
    ]));
    argv.extend(seekable(ask.fps));
    argv.extend(strings(&["-threads", "2", "-movflags", "+faststart"]));
    argv.push(ask.out.to_string_lossy().into_owned());
    match crate::process::run(&crate::process::low_priority(&argv), ask.limit) {
        Ok(done) if done.status.success() => Ok(()),
        Ok(done) => Err(format!(
            "couldn't slow it smoothly: {}",
            done.stderr_text().trim()
        )),
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => Err(format!(
            "optical flow exceeded {} seconds; kept the original slowed clip",
            ask.limit.as_secs()
        )),
        Err(error) => Err(format!("couldn't slow it smoothly: {error}")),
    }
}

/// Whether VideoToolbox's frame-rate conversion works here (a Mac on a recent macOS).
pub fn mac_supported() -> bool {
    #[cfg(target_os = "macos")]
    return edit_engine::mac_media::smooth_supported();
    #[cfg(not(target_os = "macos"))]
    false
}

/// The smoother renders are made with now: a new one makes every older render stale.
pub fn current_smoother() -> &'static str {
    if mac_supported() {
        MAC_SMOOTHER
    } else if rife().is_some() {
        "rife-v4.6-v1"
    } else {
        "bounded-optical-flow-v2"
    }
}

/// Whether slowed shots smooth in seconds here (VideoToolbox on a Mac, RIFE on Linux's GPU).
pub fn smooths_fast() -> bool {
    mac_supported() || rife().is_some()
}

/// Smooths `ask` with the best this machine has: VideoToolbox, then RIFE, then FFmpeg, each falling to the next when
/// it fails. Written beside `ask.out` first and moved into place. Which smoother made it.
pub fn render(ask: &Ask) -> Result<&'static str, String> {
    if let Some(why) = check_ask(ask) {
        return Err(why);
    }
    let mut partial = ask.out.as_os_str().to_owned();
    partial.push(".partial.mp4");
    let partial = PathBuf::from(partial);
    let into = Ask {
        out: partial.clone(),
        ..ask.clone()
    };
    let landed = |smoother: &'static str| {
        std::fs::rename(&partial, &ask.out)
            .map(|()| smoother)
            .map_err(|error| error.to_string())
    };
    #[cfg(target_os = "macos")]
    if mac_supported() {
        let bitrate = (20_000_000.0 * f64::from(ask.width) * f64::from(ask.height)
            / (1920.0 * 1080.0)
            * (ask.fps / 30.0))
            .round()
            .max(4_000_000.0) as u64;
        match edit_engine::mac_media::smooth(
            Path::new(&ask.input),
            ask.start,
            ask.length,
            ask.speed,
            ask.fps,
            (ask.width, ask.height),
            bitrate,
            &partial,
        ) {
            Ok(()) => return landed(MAC_SMOOTHER),
            Err(error) => {
                let _ = std::fs::remove_file(&partial);
                diag::warn(
                    "broll",
                    &format!("smoothing on VideoToolbox: {error}; FFmpeg's optical flow instead"),
                );
            }
        }
    }
    if let Some(rife) = rife() {
        let mut work = ask.out.as_os_str().to_owned();
        work.push(".frames");
        match smooth_with_rife(&rife, &into, Path::new(&work)) {
            Ok(()) => return landed("rife-v4.6-v1"),
            Err(error) => {
                let _ = std::fs::remove_file(&partial);
                diag::warn(
                    "broll",
                    &format!("smoothing with RIFE: {error}; FFmpeg's optical flow instead"),
                );
            }
        }
    }
    if let Err(error) = smooth_with_ffmpeg(&into) {
        let _ = std::fs::remove_file(&partial);
        return Err(error);
    }
    landed("bounded-optical-flow-v2")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asking_during_a_suspended_probe_never_waits_or_starts_a_second_one() {
        let probe = Probe::default();
        let result = Rife {
            program: "rife".into(),
            model: "model".into(),
        };
        let found = result.clone();
        let (resume, wait) = std::sync::mpsc::channel();
        assert_eq!(probe.cached(), None);
        probe.warm(move || {
            wait.recv_timeout(Duration::from_secs(5)).ok()?;
            Some(found)
        });
        let (ran, called) = std::sync::mpsc::channel();
        probe.warm(move || {
            let _ = ran.send(());
            None
        });
        assert_eq!(probe.cached(), None);
        resume.send(()).unwrap();
        let start = Instant::now();
        while probe.cached().is_none() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(probe.cached(), Some(result));
        assert!(called.try_recv().is_err());
    }

    fn media(name: &str, markers: Vec<Marker>) -> Media {
        serde_json::from_value(json!({
            "id": "m2", "name": name, "path": "/x.mp4", "kind": "video", "duration": 4.0,
        }))
        .map(|mut media: Media| {
            media.markers = markers;
            media
        })
        .unwrap()
    }

    #[test]
    fn smoothed_renders_are_known_by_their_marker_or_old_name() {
        let info = Smoothed {
            of: Some("m1".to_owned()),
            source_in: 2.5,
            speed: 0.5,
        };
        let marked = media("a.mp4", vec![smoothed_marker(&info)]);
        assert_eq!(smoothed_info(&marked), Some(info));
        let legacy = media("clip-0.25x-0123456789ab.mp4", Vec::new());
        assert_eq!(smoothed_info(&legacy).unwrap().speed, 0.25);
        assert_eq!(smoothed_info(&media("clip.mp4", Vec::new())), None);
        assert_eq!(
            smoothed_info(&media("clip-2x-0123456789ab.mp4", Vec::new())),
            None
        );
    }

    #[test]
    fn rates_and_devices_are_read_as_ffmpeg_and_rife_say_them() {
        assert_eq!(rate(29.97002997), "30000/1001");
        assert_eq!(rate(30.0), "30");
        assert_eq!(rate(23.976023976), "24000/1001");
        assert_eq!(
            device_of("[0 NVIDIA GeForce RTX 4060]  queueC=2[8]\n"),
            Some("NVIDIA GeForce RTX 4060".to_owned())
        );
        assert_eq!(device_of("nothing"), None);
        assert_eq!(seekable(30.0), vec!["-g", "15", "-bf", "0"]);
    }

    #[test]
    fn a_slowdown_is_checked_before_it_is_made() {
        let ask = Ask {
            input: "/x.mp4".to_owned(),
            start: 0.0,
            length: 1.0,
            speed: 1.5,
            fps: 30.0,
            width: 1920,
            height: 1080,
            out: PathBuf::from("/tmp/o.mp4"),
            limit: Duration::from_secs(1),
        };
        assert!(check_ask(&ask).unwrap().contains("below 1"));
        assert!(check_ask(&Ask {
            speed: 0.5,
            ..ask.clone()
        })
        .is_none());
        assert!(check_ask(&Ask {
            speed: 0.5,
            length: 0.0,
            ..ask
        })
        .is_some());
    }
}
