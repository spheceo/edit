//! Disk imports retain the source under its content hash. Only a verified,
//! smaller H.265 file (or one needed for size or rate) can replace it as the
//! export original. All writes go to private cache files, never the input.
//!
//! H.264 that's already small for its picture (`COMPACT_BITS`: what YouTube serves) is the original as it came.
//! Dec 22: seven YouTube videos, 115 minutes at 1.6-3.4 Mbps, held an import for 110 minutes while each was encoded
//! in turn to save a quarter of its bytes; the working copy they need is made behind the import.
//!
//! What a camera or a phone records in H.264 or H.265 (`stands_in`) plays as it is too, so nobody waits for its master:
//! the project has the master's size, rate and key from the start, the recording is read in its place, and the master
//! is made and sent up behind the import (local_first.rs `make_master`). Before, an hour of 1080p60 held its import for
//! the whole encode.
//! Dec 18: The Rust port still called ffprobe to inspect cloud masters after
//! Edit stopped shipping it. Read the same fields with the engine probe.
use crate::fields::Fields as _;
use crate::ResultMessage;
pub(super) mod checkpoints;

use crate::import::{Preparation, Progress};
use edit_engine::{master_encode, media::Probe};
use serde_json::Value;
use std::{path::Path, time::Duration};

pub(super) fn master_key(key: &str) -> String {
    if key.ends_with(".master.mp4") {
        return key.to_owned();
    }
    let stem = key
        .rsplit_once('.')
        .filter(|(base, ext)| !base.ends_with('/') && !ext.contains('/'))
        .map_or(key, |(base, _)| base);
    format!("{stem}.master.mp4")
}
pub(super) fn source_key(key: &str) -> String {
    let (folder, name) = key.rsplit_once('/').unwrap_or(("", key));
    format!("{folder}/source/{name}")
}

#[derive(Copy, Clone, Debug, PartialEq)]
struct Rate(u32, u32);
impl Rate {
    fn parse(value: &str) -> Option<Self> {
        let (n, d) = value
            .split_once('/')
            .or_else(|| value.split_once(':'))
            .unwrap_or((value, "1"));
        let rate = Self(n.parse().ok()?, d.parse().ok()?);
        (rate.0 > 0 && rate.1 > 0).then_some(rate)
    }
    fn fps(self) -> f64 {
        f64::from(self.0) / f64::from(self.1)
    }
}
fn rate_for(stream: Rate, average: Rate) -> Rate {
    const TARGETS: [Rate; 5] = [
        Rate(24000, 1001),
        Rate(24, 1),
        Rate(25, 1),
        Rate(30000, 1001),
        Rate(30, 1),
    ];
    let mut nominal = stream;
    let delta = (stream.fps() - average.fps()).abs() / stream.fps();
    if delta > 0.005 || stream.fps() > 240. {
        let standards = TARGETS.into_iter().chain([
            Rate(48000, 1001),
            Rate(48, 1),
            Rate(50, 1),
            Rate(60000, 1001),
            Rate(60, 1),
            Rate(100, 1),
            Rate(120000, 1001),
            Rate(120, 1),
        ]);
        let standard = standards
            .clone()
            .any(|r| (r.fps() - stream.fps()).abs() < 1e-6);
        if !standard || delta > 0.015 {
            let off = |r: Rate| (r.fps() - average.fps()).abs() / average.fps();
            nominal = standards
                .filter(|r| off(*r) <= 0.015)
                .min_by(|a, b| off(*a).total_cmp(&off(*b)))
                .unwrap_or_else(|| {
                    if standard {
                        stream
                    } else {
                        Rate(average.fps().round().max(1.) as u32, 1)
                    }
                });
        }
    }
    let mut fps = nominal.fps();
    if fps <= 30.001 {
        return nominal;
    }
    while fps > 30.001 {
        fps /= 2.;
    }
    TARGETS
        .into_iter()
        .find(|r| (fps - r.fps()).abs() < 1e-6)
        .unwrap_or(Rate(30, 1))
}

fn master_size(width: u32, height: u32) -> (u32, u32) {
    let (w, h) = if height > width {
        (1080., 1920.)
    } else {
        (1920., 1080.)
    };
    let scale = (w / f64::from(width)).min(h / f64::from(height)).min(1.);
    let even = |size| ((f64::from(size) * scale / 2.).floor() as u32).max(1) * 2;
    (even(width), even(height))
}
const WORKING_BPS: u64 = 1_800_000;
const SOUND_BPS: u64 = 128_000;

/// The encoder's peak target for the full recording, allowing 25% for rate variation.
pub(crate) fn working_bytes(seconds: f64) -> u64 {
    (seconds.max(0.) * (WORKING_BPS + SOUND_BPS) as f64 * 1.25 / 8.).ceil() as u64
}

fn working_size(width: u32, height: u32) -> (u32, u32) {
    let scale = (720. / f64::from(width.min(height))).min(1.);
    let even = |size| ((f64::from(size) * scale / 2.).round() as u32).max(1) * 2;
    (even(width), even(height))
}
fn number(obj: &Value, name: &str) -> Option<f64> {
    let v = obj.get(name)?;
    v.as_f64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|v| v.is_finite())
}

/// Bits a pixel a frame gets, at most, in H.264 a master wouldn't make much smaller (1080p30 at 6.2 Mbps).
const COMPACT_BITS: f64 = 0.1;
/// Threads x265 may use on a machine with this many: the rest of its recipe never changes.
fn encode_pools(cores: usize) -> usize {
    (cores / 4).clamp(2, 8)
}

struct Info {
    hevc: bool,
    h264: bool,
    /// 8-bit 4:2:0, which every player and encoder here takes.
    plain: bool,
    shown: (u32, u32),
    /// Square pixels, not turned: its picture is `shown` as it's decoded.
    upright: bool,
    rate: Rate,
    average: Rate,
    length: f64,
    frames: Option<f64>,
    bitrate: Option<f64>,
    audio: Option<Audio>,
}
struct Audio {
    aac: bool,
    seconds: f64,
    offset: f64,
    hz: f64,
}
fn inspect(path: &Path) -> Result<Info, String> {
    let info = edit_engine::probe::info(path)?.to_json(&path.to_string_lossy());
    let streams = info.array("streams").ok_or("no streams")?;
    let kind = |stream: &Value| stream.owned_string("codec_type");
    let video = streams
        .iter()
        .find(|s| {
            kind(s).as_deref() == Some("video")
                && s.pointer("/disposition/attached_pic")
                    .and_then(Value::as_u64)
                    != Some(1)
        })
        .ok_or("no picture")?;
    let ratio = |name| video.string(name).and_then(Rate::parse);
    let rate = ratio("r_frame_rate").ok_or("missing frame rate")?;
    let length = number(video, "duration")
        .or_else(|| number(info.get("format")?, "duration"))
        .filter(|v| *v > 0.)
        .ok_or("missing length")?;
    let pixel = ratio("sample_aspect_ratio").unwrap_or(Rate(1, 1)).fps();
    let width = (number(video, "width").ok_or("missing width")? * pixel).round() as u32;
    let height = number(video, "height").ok_or("missing height")? as u32;
    let turn = video
        .items("side_data_list")
        .iter()
        .find_map(|side| number(side, "rotation"))
        .or_else(|| number(video.get("tags")?, "rotate"))
        .unwrap_or(0.);
    let shown = if ((turn / 90.).round().abs() as u32) % 2 == 1 {
        (height, width)
    } else {
        (width, height)
    };
    let audio = streams
        .iter()
        .find(|s| kind(s).as_deref() == Some("audio"))
        .map(|a| Audio {
            aac: a.string("codec_name") == Some("aac"),
            seconds: number(a, "duration").unwrap_or(length),
            offset: number(a, "start_time").unwrap_or(0.)
                - number(video, "start_time").unwrap_or(0.),
            hz: number(a, "sample_rate").unwrap_or(48000.),
        });
    Ok(Info {
        hevc: video.string("codec_name") == Some("hevc"),
        h264: video.string("codec_name") == Some("h264"),
        plain: video.string("pix_fmt") == Some("yuv420p"),
        shown,
        upright: turn == 0. && (pixel - 1.).abs() < 1e-9,
        rate,
        average: ratio("avg_frame_rate").unwrap_or(rate),
        length,
        frames: number(video, "nb_frames"),
        bitrate: number(video, "bit_rate"),
        audio,
    })
}

fn verify(
    input: &Info,
    path: &Path,
    size: (u32, u32),
    rate: Rate,
    master: bool,
) -> Result<(), String> {
    let got = inspect(path)?;
    let frame = (1. / rate.fps()).max(1. / input.average.fps()) + 1e-6;
    if got.hevc != master
        || (!master && !got.h264)
        || got.shown != size
        || (got.rate.fps() - rate.fps()).abs() > 0.001
        || (got.length - input.length).abs() > frame
        || got
            .frames
            .is_some_and(|frames| (frames - (got.length * rate.fps()).round()).abs() > 1.)
    {
        return Err("the encoded picture does not match its source".to_owned());
    }
    match (&input.audio, got.audio) {
        (None, None) => Ok(()),
        (Some(source), Some(audio))
            if (audio.seconds - source.seconds).abs() <= 1024. / source.hz.max(8000.) + 0.001
                && (audio.offset - source.offset).abs() <= frame =>
        {
            Ok(())
        }
        _ => Err("the encoded audio does not match its source".to_owned()),
    }
}

/// Cache files can survive interrupted encodes, format upgrades and disk
/// corruption. Check their streams before putting them back into a project.
pub(super) fn reusable(source: &Path, path: &Path, master: bool) -> bool {
    let Ok(info) = inspect(source) else {
        return false;
    };
    let size = master_size(info.shown.0, info.shown.1);
    let rate = rate_for(info.rate, info.average);
    if master {
        return verify(&info, path, size, rate, true).is_ok();
    }
    if verify(&info, path, working_size(size.0, size.1), rate, false).is_ok() {
        return true;
    }
    let rate = if info.average.fps() > 30. {
        Rate(30, 1)
    } else {
        info.average
    };
    verify(
        &info,
        path,
        working_size(info.shown.0, info.shown.1),
        rate,
        false,
    )
    .is_ok()
}

/// H.264 a master would only make a little smaller.
fn compact(info: &Info) -> bool {
    let pixels = f64::from(info.shown.0) * f64::from(info.shown.1) * info.average.fps();
    info.h264
        && info.plain
        && info
            .bitrate
            .is_some_and(|bits| bits > 0. && bits <= pixels * COMPACT_BITS)
}

/// Frames at one steady rate.
fn steady(info: &Info) -> bool {
    (info.rate.fps() - info.average.fps()).abs() / info.rate.fps() <= 0.005
}

fn needs_master(info: &Info) -> bool {
    let rate = rate_for(info.rate, info.average);
    !(info.hevc || compact(info))
        || master_size(info.shown.0, info.shown.1) != info.shown
        || (rate.fps() - info.rate.fps()).abs() > 0.001
        || !steady(info)
}

/// What the master of `input` will be, when `input` can be read in its place until it's made: a recording every player
/// here takes, whose pictures the master keeps the times of.
pub(super) fn stands_in(input: &Path) -> Option<Probe> {
    let container = input.extension().and_then(|ext| ext.to_str())?;
    if !["mp4", "mov", "m4v"].contains(&container.to_ascii_lowercase().as_str()) {
        return None;
    }
    let info = inspect(input).ok()?;
    if !((info.h264 || info.hevc) && info.plain && info.upright && steady(&info)) {
        return None;
    }
    let (width, height) = master_size(info.shown.0, info.shown.1);
    let fps = rate_for(info.rate, info.average).fps();
    let mut probe = edit_engine::media::probe(input).ok()?;
    // Whole frames of the master, so no clip runs past its last one.
    probe.duration = ((probe.duration * fps + 1e-6).floor() / fps).min(probe.duration);
    Some(Probe {
        width,
        height,
        fps,
        ..probe
    })
}
pub(super) fn already_master(input: &Path) -> bool {
    inspect(input).is_ok_and(|info| !needs_master(&info))
}

/// Makes `input`'s master, its working copy, or both in one reading. Whether the master is the one to keep: smaller, or
/// another size or rate.
pub(super) fn converted(
    app: &crate::App,
    input: &Path,
    master: Option<&Path>,
    working: Option<&Path>,
    progress: Progress<'_>,
) -> Result<bool, String> {
    let info = inspect(input)?;
    let size = master_size(info.shown.0, info.shown.1);
    let rate = rate_for(info.rate, info.average);
    let resized =
        size != info.shown || (rate.fps() - info.rate.fps()).abs() > 0.001 || !steady(&info);
    let master = master.filter(|_| !info.hevc || resized);
    let picture = if master.is_some() { size } else { info.shown };
    let work = working_size(picture.0, picture.1);
    let desired = if master.is_some() {
        rate
    } else {
        let r = info.average;
        if r.fps() > 30. {
            Rate(30, 1)
        } else {
            r
        }
    };
    let bytes = crate::drives::metadata_blocking(input).or_message()?.len();
    let bps = ((bytes as f64 * 8. / info.length) - SOUND_BPS as f64)
        .clamp(400000., WORKING_BPS as f64)
        .round() as u64;
    let mut args = vec![crate::config::tool("ffmpeg").to_string_lossy().into_owned()];
    let mut add = |list: &[&str]| args.extend(list.iter().map(|s| (*s).to_owned()));
    if progress.is_some() {
        add(&["-nostats", "-progress", "pipe:1"]);
    }
    add(&[
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-protocol_whitelist",
        "file,pipe",
        "-i",
        &input.to_string_lossy(),
        "-filter_complex_threads",
        "2",
    ]);
    let fps = format!("fps={}/{}", desired.0, desired.1);
    let scale = |(w, h)| format!("scale={w}:{h},setsar=1,format=yuv420p");
    if let Some(master) = master {
        let graph = if working.is_some() {
            format!(
                "[0:V:0]{fps},{},split=2[m][w];[w]{}[p]",
                scale(size),
                scale(work)
            )
        } else {
            format!("[0:V:0]{fps},{}[m]", scale(size))
        };
        add(&[
            "-filter_complex",
            &graph,
            "-map",
            "[m]",
            "-map",
            "0:a:0?",
            "-map_chapters",
            "-1",
        ]);
        let pools = format!(
            "pools={}:",
            encode_pools(std::thread::available_parallelism().map_or(1, usize::from))
        );
        let recipe: Vec<String> = master_encode::MasterEncoder::Libx265
            .codec_args()
            .iter()
            .map(|arg| arg.replace("pools=2:", &pools))
            .collect();
        add(&recipe.iter().map(String::as_str).collect::<Vec<_>>());
        add(&["-g", &master_encode::key_interval(rate.fps())]);
        if let Some(video) = info.bitrate {
            let max = (video * 0.75).round().max(64000.) as u64;
            add(&[
                "-maxrate",
                &max.to_string(),
                "-bufsize",
                &max.saturating_mul(2).to_string(),
            ]);
        }
        if info.audio.as_ref().is_some_and(|a| a.aac) {
            add(&["-c:a", "copy"]);
        } else {
            add(&["-c:a", "aac", "-b:a", "192k"]);
        }
        add(&[
            "-movflags",
            "+faststart",
            "-f",
            "mp4",
            &master.to_string_lossy(),
        ]);
    }
    if let Some(working) = working {
        if master.is_some() {
            add(&["-map", "[p]"]);
        } else {
            add(&["-map", "0:V:0", "-vf", &format!("{fps},{}", scale(work))]);
        }
        add(&[
            "-map",
            "0:a:0?",
            "-map_chapters",
            "-1",
            "-c:v",
            "libx264",
            "-threads",
            "2",
            "-preset",
            "veryfast",
            "-crf",
            "23",
            "-maxrate",
            &bps.to_string(),
            "-bufsize",
            &bps.saturating_mul(2).to_string(),
            "-g",
            &desired.fps().round().max(1.).to_string(),
            "-c:a",
            "aac",
            "-b:a",
            &format!("{}k", SOUND_BPS / 1_000),
            "-ac",
            "2",
            "-movflags",
            "+faststart",
            "-f",
            "mp4",
            &working.to_string_lossy(),
        ]);
    }
    let outputs: Vec<&Path> = master.into_iter().chain(working).collect();
    if outputs.is_empty() {
        return Ok(false);
    }
    run_encode(
        app,
        &args,
        &outputs,
        progress.map(|report| (info.length, report)),
    )?;
    if let Some(working) = working {
        verify(&info, working, work, desired, false)?;
    }
    if let Some(master) = master {
        verify(&info, master, size, rate, true)?;
        return Ok(resized || master.metadata().or_message()?.len() < bytes);
    }
    Ok(false)
}

/// Drain FFmpeg independently of the stall watchdog. At most 99 updates can be buffered.
/// Only the owning worker publishes them, so a cancelled child cannot update a later import.
fn encode_percent(
    output: impl std::io::Read + Send + 'static,
    duration: f64,
) -> std::io::Result<std::sync::mpsc::Receiver<u8>> {
    use std::io::{BufRead, BufReader};
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::Builder::new().spawn(move || {
        let mut last = 0;
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            let Some(us) = line
                .strip_prefix("out_time_us=")
                .and_then(|s| s.parse::<u64>().ok())
            else {
                continue;
            };
            // Leave completion to the probe and publish checks after FFmpeg exits.
            let percent = (us as f64 / 1e6 / duration * 100.).min(99.) as u8;
            if percent > last {
                if send.send(percent).is_err() {
                    break;
                }
                last = percent;
            }
        }
    })?;
    Ok(receive)
}

fn run_encode(
    app: &crate::App,
    args: &[String],
    outputs: &[&Path],
    progress: Option<(f64, &dyn Fn(Preparation))>,
) -> Result<(), String> {
    let encoder = crate::encoder::background_with_wait(
        || {
            app.cloud_media
                .stopping
                .load(std::sync::atomic::Ordering::Acquire)
        },
        || {
            if let Some((_, report)) = progress {
                report(Preparation::Queued);
            }
        },
    )?;
    super::local_first::room(app, 0)?;
    // A wedged encoder must not keep the next import or a quit waiting.
    // Watch both files since FFmpeg can be moving the index for one of them.
    let mut command = crate::process::Group::command(args).or_message()?;
    let log = tempfile::tempfile().or_message()?;
    command
        .stdout(if progress.is_some() {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        })
        .stderr(log.try_clone().or_message()?);
    let mut child = crate::process::Group::spawn(command).or_message()?;
    let updates =
        if let Some(((duration, report), pipe)) = progress.zip(child.child().stdout.take()) {
            let updates = encode_percent(pipe, duration).or_message()?;
            report(Preparation::Encoding(0));
            Some((updates, report))
        } else {
            None
        };
    let mut changed = std::time::Instant::now();
    let mut sampled = changed;
    let mut alone = Duration::ZERO;
    let mut last = None;
    loop {
        if let Some(status) = child
            .wait_until(std::time::Instant::now() + Duration::from_millis(500))
            .or_message()?
        {
            if !status.success() {
                use std::io::{Read, Seek};
                let mut log = log;
                let _ = log.rewind();
                let mut stderr = String::new();
                let _ = log.take(4096).read_to_string(&mut stderr);
                return Err(crate::process::last_line(
                    &stderr,
                    "video conversion failed",
                ));
            }
            break;
        }
        if app
            .cloud_media
            .stopping
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Err("the server is stopping".to_owned());
        }
        super::local_first::room(app, 0)?;
        if let Some((updates, report)) = &updates {
            if let Some(percent) = updates.try_iter().last() {
                report(Preparation::Encoding(percent));
            }
        }
        let stamp = |p: &Path| p.metadata().ok().map(|m| (m.len(), m.modified().ok()));
        let current: Vec<_> = outputs.iter().map(|path| stamp(path)).collect();
        let now = std::time::Instant::now();
        if last.as_ref() != Some(&current) {
            last = Some(current);
            changed = now;
            alone = Duration::ZERO;
        } else if !encoder.shared() {
            alone += now.saturating_duration_since(sampled);
        }
        sampled = now;
        // Count only unshared time against this encoder's own allowance.
        // A pair of stalled writers must still release their leases.
        if alone >= Duration::from_secs(120) || changed.elapsed() >= Duration::from_secs(600) {
            return Err("the video encoder made no progress in two minutes".to_owned());
        }
    }
    super::local_first::room(app, 0)
}

/// The input itself makes a fast enough local preview only if we know its
/// key frames are close together. A missing index asks for a working copy.
pub(super) fn ownable(path: &Path, probe: &Probe) -> bool {
    use std::io::Read;
    let Ok((file, meta)) = crate::drives::file_blocking(path, |path| {
        let file = std::fs::File::open(path)?;
        let meta = file.metadata()?;
        Ok((file, meta))
    }) else {
        return false;
    };
    if probe.width.min(probe.height) == 0
        || probe.width.min(probe.height) > 1080
        || probe.fps > 30.5
        || probe.duration <= 0.
        || meta.len() as f64 * 8. / probe.duration > 16_000_000.
    {
        return false;
    }
    let mut data = Vec::new();
    if file.take(8 << 20).read_to_end(&mut data).is_err() {
        return false;
    }
    let crate::mp4_index::Parsed::Index(index) = crate::mp4_index::parse(&data, meta.len()) else {
        return false;
    };
    let keys = crate::mp4_index::keyframes(&index);
    !keys.is_empty()
        && keys.first().is_some_and(|at| *at <= 2.)
        && keys.windows(2).all(|pair| {
            pair.last()
                .zip(pair.first())
                .is_some_and(|(b, a)| b - a <= 2.)
        })
        && keys.last().is_some_and(|at| probe.duration - at <= 2.)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encoding_percent_follows_the_output_clock_and_waits_for_verification() {
        let lines = b"frame=12\nout_time_us=N/A\nout_time_us=-1\nout_time_us=2500000\nout_time_us=2550000\nout_time_us=2400000\nout_time_us=5100000\nout_time_us=10050000\nprogress=end\n";
        let values: Vec<_> = encode_percent(&lines[..], 10.)
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(values, [25, 51, 99]);
    }

    #[test]
    fn master_inspection_reads_local_video_with_the_engine_probe() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.mp4");
        let Ok(status) = edit_engine::util::ffmpeg_command()
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=64x48:r=25:d=1",
                "-c:v",
                "libx264",
            ])
            .arg(&path)
            .status()
        else {
            return;
        };
        assert!(status.success());
        let info = inspect(&path).unwrap();
        assert_eq!(info.shown, (64, 48));
        assert_eq!(info.rate, Rate(25, 1));
        assert_eq!(info.length, 1.);
    }

    #[test]
    fn footage_already_small_is_the_original_as_it_came() {
        let info = |shown: (u32, u32), bitrate: f64| Info {
            hevc: false,
            h264: true,
            plain: true,
            shown,
            upright: true,
            rate: Rate(30, 1),
            average: Rate(30, 1),
            length: 60.,
            frames: None,
            bitrate: Some(bitrate),
            audio: None,
        };
        // As YouTube serves them, and as a body camera records.
        assert!(!needs_master(&info((1920, 1080), 3.4e6)));
        assert!(!needs_master(&info((1280, 720), 1.64e6)));
        assert!(needs_master(&info((1920, 1080), 12e6)));
        // Bigger or faster than Edit works in, another codec, or a size nobody knows: made into a master.
        assert!(needs_master(&info((3840, 2160), 9e6)));
        let of = |change: fn(&mut Info)| {
            let mut one = info((1920, 1080), 3e6);
            change(&mut one);
            needs_master(&one)
        };
        assert!(of(|one| one.rate = Rate(60, 1)));
        assert!(of(|one| one.h264 = false));
        assert!(of(|one| one.plain = false));
        assert!(of(|one| one.bitrate = None));
        assert_eq!([4, 8, 16, 32, 128].map(encode_pools), [2, 2, 4, 8, 8]);
    }

    #[test]
    fn rate_size_and_storage_match_existing_media() {
        for (source, out) in [
            (Rate(60000, 1001), Rate(30000, 1001)),
            (Rate(120, 1), Rate(30, 1)),
            (Rate(50, 1), Rate(25, 1)),
            (Rate(45, 1), Rate(30, 1)),
            (Rate(24000, 1001), Rate(24000, 1001)),
        ] {
            assert_eq!(rate_for(source, source), out);
        }
        assert_eq!(
            rate_for(Rate(90000, 1), Rate(29978, 1000)),
            Rate(30000, 1001)
        );
        assert_eq!(master_size(2160, 3840), (1080, 1920));
        assert_eq!(master_size(701, 481), (700, 480));
        assert_eq!(working_size(1920, 1080), (1280, 720));
        assert_eq!(
            master_key("edit/originals/one.two.mov"),
            "edit/originals/one.two.master.mp4"
        );
        assert_eq!(
            source_key("edit/originals/a.mp4"),
            "edit/originals/source/a.mp4"
        );
    }
}
