//! The probe's answers against ffprobe's (when it's on PATH, as in CI): files
//! of each kind Edit reads, made here with FFmpeg, field by field.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use serde_json::Value;

use super::*;

/// ffprobe, if there is one to check against.
fn ffprobe() -> Option<&'static str> {
    static FOUND: OnceLock<bool> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            Command::new("ffprobe")
                .arg("-version")
                .output()
                .is_ok_and(|out| out.status.success())
        })
        .then_some("ffprobe")
}

fn ffprobe_json(path: &Path) -> Value {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_format",
            "-show_streams",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .expect("ffprobe runs");
    serde_json::from_slice(&out.stdout).expect("ffprobe's JSON")
}

fn ffmpeg(args: &[&str]) {
    let out = crate::util::ffmpeg_command()
        .args(["-hide_banner", "-v", "error", "-y"])
        .args(args)
        .output()
        .expect("ffmpeg runs");
    assert!(
        out.status.success(),
        "ffmpeg {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The fields Edit reads, as ffprobe gives them; `approximate` leaves out
/// what FFmpeg's dump rounds (a stream's bit rate, its index's frame count).
const STREAM_FIELDS: [&str; 22] = [
    "codec_type",
    "codec_name",
    "profile",
    "width",
    "height",
    "pix_fmt",
    "level",
    "color_range",
    "color_space",
    "color_transfer",
    "color_primaries",
    "r_frame_rate",
    "avg_frame_rate",
    "time_base",
    "start_time",
    "duration",
    "sample_rate",
    "channels",
    "channel_layout",
    "sample_aspect_ratio",
    "display_aspect_ratio",
    "start_pts",
];
const EXACT_ONLY: [&str; 3] = ["bit_rate", "nb_frames", "duration_ts"];
const FORMAT_FIELDS: [&str; 5] = ["format_name", "start_time", "duration", "size", "bit_rate"];

/// How `mine` differs from ffprobe's `theirs` in what Edit reads.
fn differences(mine: &Value, theirs: &Value, native: bool) -> Vec<String> {
    let mut out = Vec::new();
    let same = |a: Option<&Value>, b: Option<&Value>| match (a, b) {
        (Some(Value::Number(a)), Some(Value::String(b)))
        | (Some(Value::String(b)), Some(Value::Number(a))) => a.to_string() == *b,
        (a, b) => a == b,
    };
    let empty = Vec::new();
    let mine_streams = mine["streams"].as_array().unwrap_or(&empty);
    let their_streams = theirs["streams"].as_array().unwrap_or(&empty);
    if mine_streams.len() != their_streams.len() {
        out.push(format!(
            "{} streams, not {}",
            mine_streams.len(),
            their_streams.len()
        ));
        return out;
    }
    for (index, (a, b)) in mine_streams.iter().zip(their_streams).enumerate() {
        let pcm = b["codec_name"]
            .as_str()
            .is_some_and(|name| name.starts_with("pcm_"));
        let fields = STREAM_FIELDS.iter().chain(
            EXACT_ONLY
                .iter()
                .filter(|field| native || (pcm && **field == "bit_rate")),
        );
        for field in fields {
            // The fallback's start_pts is from a printed time: whole ticks only at ≤1 MHz.
            if !native
                && *field == "start_pts"
                && b["time_base"].as_str().is_some_and(fine_time_base)
            {
                continue;
            }
            // FFmpeg's dump prints rates to 1/100: the fallback's are those.
            let rate = field.ends_with("frame_rate");
            if !native
                && rate
                && (b["codec_type"] == "data" || close_rates(a.get(*field), b.get(*field)))
            {
                continue;
            }
            if !same(a.get(*field), b.get(*field)) {
                out.push(format!(
                    "stream {index} {field}: {:?}, not {:?}",
                    a.get(*field),
                    b.get(*field)
                ));
            }
        }
        for field in ["default", "attached_pic"] {
            if a["disposition"][field] != b["disposition"][field] {
                out.push(format!("stream {index} disposition {field}"));
            }
        }
        let rotation = |stream: &Value| {
            stream["side_data_list"]
                .as_array()
                .and_then(|list| list.iter().find_map(|data| data.get("rotation").cloned()))
        };
        if rotation(a) != rotation(b) {
            out.push(format!(
                "stream {index} rotation: {:?}, not {:?}",
                rotation(a),
                rotation(b)
            ));
        }
        let encoder = |stream: &Value| stream["tags"]["encoder"].clone();
        if encoder(a) != encoder(b) {
            out.push(format!(
                "stream {index} encoder: {:?}, not {:?}",
                encoder(a),
                encoder(b)
            ));
        }
    }
    for field in FORMAT_FIELDS {
        if !same(mine["format"].get(field), theirs["format"].get(field)) {
            out.push(format!(
                "format {field}: {:?}, not {:?}",
                mine["format"].get(field),
                theirs["format"].get(field)
            ));
        }
    }
    out
}

fn close_rates(a: Option<&Value>, b: Option<&Value>) -> bool {
    let value = |rate: Option<&Value>| {
        let (num, den) = rate?.as_str()?.split_once('/')?;
        let (num, den): (f64, f64) = (num.parse().ok()?, den.parse().ok()?);
        Some(if den > 0.0 {
            format!("{:.2}", num / den)
        } else {
            String::new()
        })
    };
    value(a).is_some() && value(a) == value(b)
}

fn fine_time_base(tb: &str) -> bool {
    tb.split_once('/')
        .and_then(|(_, den)| den.parse::<u64>().ok())
        .is_some_and(|den| den > 1_000_000)
}

/// Media of each kind Edit reads, made once.
fn media() -> &'static [(PathBuf, bool)] {
    static MADE: OnceLock<Vec<(PathBuf, bool)>> = OnceLock::new();
    MADE.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("edit-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let at = |name: &str| dir.join(name).to_string_lossy().into_owned();
        let picture = [
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=30000/1001:duration=3",
        ];
        let sound = [
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=3",
        ];
        let both = |out: &str, extra: &[&str]| {
            let mut args: Vec<&str> = picture.to_vec();
            args.extend(sound);
            args.extend(extra);
            args.push(out);
            ffmpeg(&args);
        };
        let made = [
            ("h264_aac.mp4", true),
            ("hevc10.mp4", true),
            ("pcm.mov", true),
            ("rotated.mp4", true),
            ("aspect.mp4", true),
            ("full_range.mp4", true),
            ("variable.mp4", true),
            ("timecode.mov", true),
            ("picture.mkv", false),
            ("picture.ts", false),
            ("vp9.webm", false),
            ("sound.mp3", false),
            ("sound.wav", false),
            ("sound.m4a", true),
            ("still.png", false),
        ];
        both(
            &at("h264_aac.mp4"),
            &["-c:v", "libx264", "-bf", "2", "-g", "30", "-c:a", "aac"],
        );
        both(
            &at("hevc10.mp4"),
            &[
                "-c:v",
                "libx265",
                "-x265-params",
                "log-level=error",
                "-pix_fmt",
                "yuv420p10le",
                "-tag:v",
                "hvc1",
                "-an",
            ],
        );
        both(&at("pcm.mov"), &["-c:v", "libx264", "-c:a", "pcm_s16le"]);
        ffmpeg(&[
            "-display_rotation:v:0",
            "90",
            "-i",
            &at("h264_aac.mp4"),
            "-c",
            "copy",
            &at("rotated.mp4"),
        ]);
        both(
            &at("aspect.mp4"),
            &["-vf", "setsar=4/3", "-c:v", "libx264", "-an"],
        );
        both(
            &at("full_range.mp4"),
            &[
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuvj420p",
                "-color_range",
                "pc",
                "-colorspace",
                "bt709",
                "-color_primaries",
                "bt709",
                "-color_trc",
                "bt709",
                "-an",
            ],
        );
        both(
            &at("variable.mp4"),
            &[
                "-vf",
                "select='not(mod(n\\,7))+lt(n\\,40)'",
                "-fps_mode",
                "vfr",
                "-c:v",
                "libx264",
                "-an",
            ],
        );
        both(
            &at("timecode.mov"),
            &["-timecode", "01:00:00:00", "-c:v", "libx264", "-c:a", "aac"],
        );
        both(&at("picture.mkv"), &["-c:v", "libx264", "-c:a", "aac"]);
        both(&at("picture.ts"), &["-c:v", "libx264", "-c:a", "aac"]);
        // Edit's FFmpeg reads VP9 and never writes it, so this one is kept (3 s of testsrc2 and a tone, libvpx-vp9 and
        // libopus).
        let vp9 = include_bytes!("../test_footage/vp9.webm");
        std::fs::write(at("vp9.webm"), vp9).expect("the VP9 file");
        let mut args: Vec<&str> = sound.to_vec();
        args.extend(["-c:a", "libmp3lame"]);
        let mp3 = at("sound.mp3");
        args.push(&mp3);
        ffmpeg(&args);
        let mut args: Vec<&str> = sound.to_vec();
        let wav = at("sound.wav");
        args.push(&wav);
        ffmpeg(&args);
        let mut args: Vec<&str> = sound.to_vec();
        args.extend(["-c:a", "aac"]);
        let m4a = at("sound.m4a");
        args.push(&m4a);
        ffmpeg(&args);
        ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=64x48",
            "-frames:v",
            "1",
            &at("still.png"),
        ]);
        made.iter()
            .map(|(name, native)| (dir.join(name), *native))
            .collect()
    })
}

#[test]
fn what_each_kind_of_file_holds_is_what_ffprobe_says() {
    if ffprobe().is_none() {
        eprintln!("no ffprobe on PATH: nothing to check against");
        return;
    }
    let mut wrong = Vec::new();
    for (path, native) in media() {
        let info = info(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        if info.native != *native {
            wrong.push(format!(
                "{}: read {} ({:?})",
                path.display(),
                if info.native { "here" } else { "by FFmpeg" },
                not_native(path)
            ));
        }
        let text = path.to_string_lossy();
        for difference in differences(&info.to_json(&text), &ffprobe_json(path), info.native) {
            wrong.push(format!("{}: {difference}", path.display()));
        }
        // And by FFmpeg, as any file it can't read itself would be.
        if info.native {
            let read = super::ffmpeg::info(path, PROBE_LIMIT).expect("FFmpeg reads it");
            for difference in differences(&read.to_json(&text), &ffprobe_json(path), false) {
                wrong.push(format!("{} (FFmpeg): {difference}", path.display()));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A packet as ffprobe printed it: (pts, dts, duration, flags).
type PrintedPacket = (Option<f64>, Option<f64>, Option<f64>, String);

/// ffprobe's packets of `select`.
fn ffprobe_packets(path: &Path, select: &str) -> Vec<PrintedPacket> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            select,
            "-show_entries",
            "packet=pts_time,dts_time,duration_time,flags",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .expect("ffprobe runs");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|line| {
            let parts: Vec<&str> = line.split(',').collect();
            let time = |at: usize| parts.get(at).and_then(|value| value.parse().ok());
            (
                time(0),
                time(1),
                time(2),
                parts.get(3).unwrap_or(&"").to_string(),
            )
        })
        .collect()
}

#[test]
fn packets_and_their_ends_are_ffprobes() {
    if ffprobe().is_none() {
        return;
    }
    let mut wrong = Vec::new();
    for (path, _) in media() {
        for select in ["v:0", "a:0"] {
            let theirs = ffprobe_packets(path, select);
            let mine = packets(path, select, PROBE_LIMIT).expect("its packets");
            let mine: Vec<_> = mine
                .iter()
                .map(|packet| {
                    let flags = format!(
                        "{}{}_",
                        if packet.key { 'K' } else { '_' },
                        if packet.discard { 'D' } else { '_' }
                    );
                    (packet.pts, packet.dts, packet.duration, flags)
                })
                .collect();
            if mine != theirs {
                let first = mine.iter().zip(&theirs).position(|(a, b)| a != b);
                wrong.push(format!(
                    "{} {select}: {} packets, not {} (first difference at {first:?}: {:?} / {:?})",
                    path.display(),
                    mine.len(),
                    theirs.len(),
                    first.map(|at| &mine[at]),
                    first.map(|at| &theirs[at]),
                ));
            }
            let first = first_packet(path, select).expect("its first packet");
            let theirs_first = theirs.first().map(|packet| (packet.0, packet.1));
            if first.map(|packet| (packet.pts, packet.dts)) != theirs_first {
                wrong.push(format!(
                    "{} {select} first packet: {first:?}, not {theirs_first:?}",
                    path.display()
                ));
            }
            let end = packets_end(path, select, None, PROBE_LIMIT).expect("its end");
            let theirs_end = theirs
                .iter()
                .filter_map(|packet| Some(packet.0? + packet.2?))
                .reduce(f64::max);
            if end != theirs_end {
                wrong.push(format!(
                    "{} {select} end: {end:?}, not {theirs_end:?}",
                    path.display()
                ));
            }
            let count = count_packets(path, select, PROBE_LIMIT).expect("its count");
            if count != theirs.len() as u64 {
                wrong.push(format!(
                    "{} {select}: counted {count}, not {}",
                    path.display(),
                    theirs.len()
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// ffprobe's keyframe times (`-skip_frame nokey -show_frames`).
fn ffprobe_keyframes(path: &Path, interval: &str, field: &str) -> Vec<f64> {
    let entries = format!("frame={field}");
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-skip_frame",
            "nokey",
            "-show_entries",
            &entries,
            "-of",
            "csv=p=0",
            "-read_intervals",
            interval,
        ])
        .arg(path)
        .output()
        .expect("ffprobe runs");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| line.trim().trim_end_matches(',').parse().ok())
        .collect()
}

#[test]
fn keyframes_are_ffprobes() {
    if ffprobe().is_none() {
        return;
    }
    let mut wrong = Vec::new();
    for (path, _) in media() {
        if !info(path).is_ok_and(|info| info.first(Kind::Video).is_some())
            || path.extension().is_some_and(|e| e == "png")
        {
            continue;
        }
        let first = keyframes(path, Span::First(1.5), false, PROBE_LIMIT).expect("its keyframes");
        let theirs = ffprobe_keyframes(path, "%+1.5", "pts_time");
        if first != theirs {
            wrong.push(format!(
                "{} first 1.5 s: {first:?}, not {theirs:?}",
                path.display()
            ));
        }
        // The last keyframe before 2 s, as keyframeBefore finds it.
        let between =
            keyframes(path, Span::Between(1.2, 2.001), true, PROBE_LIMIT).expect("its keyframes");
        let theirs = ffprobe_keyframes(path, "1.2%2.001", "best_effort_timestamp_time");
        let best = |times: &[f64]| {
            times
                .iter()
                .copied()
                .filter(|&time| time <= 2.0 + 1e-6)
                .reduce(f64::max)
        };
        if best(&between) != best(&theirs) {
            wrong.push(format!(
                "{} before 2 s: {between:?}, not {theirs:?}",
                path.display()
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_picture_setup_is_its_avcc_wherever_it_is_read() {
    let Some((path, _)) = media().first() else {
        return;
    };
    let here = picture_setup(path).expect("its setup").expect("a picture");
    let by_ffmpeg = super::ffmpeg::picture_setup(path, PROBE_LIMIT)
        .expect("its setup")
        .expect("a picture");
    assert_eq!(here.first(), Some(&1), "an avcC");
    assert_eq!(here, by_ffmpeg);
    let sound = media()
        .iter()
        .find(|(path, _)| path.extension().is_some_and(|e| e == "mp3"));
    if let Some((sound, _)) = sound {
        assert_eq!(picture_setup(sound).expect("read"), None);
    }
}

#[test]
fn an_upload_cut_short_ends_where_its_packets_do() {
    let Some((path, _)) = media().first() else {
        return;
    };
    // Its index first, as Edit's uploads and the cameras' are.
    let front = path.with_file_name("front.mp4");
    let (from, to) = (
        path.to_string_lossy().into_owned(),
        front.to_string_lossy().into_owned(),
    );
    ffmpeg(&["-i", &from, "-c", "copy", "-movflags", "+faststart", &to]);
    let whole = std::fs::read(&front).expect("the file");
    let cut = path.with_file_name("cut.mp4");
    std::fs::write(&cut, &whole[..whole.len() * 2 / 3]).expect("written");
    assert_eq!(not_native(&cut), None, "it's read here");
    let claimed = info(&cut)
        .expect("its header")
        .format
        .duration
        .expect("a length");
    let end = packets_end(&cut, "v:0", None, PROBE_LIMIT)
        .expect("read")
        .expect("packets");
    assert!(end < claimed - 0.5, "ends at {end}, claims {claimed}");
    if ffprobe().is_some() {
        let mine = info(&cut)
            .expect("its header")
            .to_json(&cut.to_string_lossy());
        assert_eq!(
            differences(&mine, &ffprobe_json(&cut), true),
            Vec::<String>::new()
        );
        let theirs = ffprobe_packets(&cut, "v:0")
            .iter()
            .filter_map(|packet| Some(packet.0? + packet.2?))
            .reduce(f64::max);
        assert_eq!(Some(end), theirs);
        let count = ffprobe_packets(&cut, "v:0").len() as u64;
        assert_eq!(
            count_packets(&cut, "v:0", PROBE_LIMIT).expect("counted"),
            count
        );
    }
}

#[test]
fn reading_an_mp4_here_takes_about_a_millisecond() {
    let Some((path, _)) = media().first() else {
        return;
    };
    let started = std::time::Instant::now();
    for _ in 0..100 {
        info(path).expect("read");
    }
    let each = started.elapsed() / 100;
    eprintln!("an MP4 read here: {each:?}");
    assert!(each < Duration::from_millis(20), "{each:?}");
}

#[test]
fn the_crc_is_ieees() {
    assert_eq!(crc32_text(b"123456789"), "CRC32:cbf43926");
}

#[test]
fn a_selection_names_kinds_and_which() {
    assert_eq!(parse_select("v:0"), Some((Some(Kind::Video), Some(0))));
    assert_eq!(parse_select("a"), Some((Some(Kind::Audio), None)));
    assert_eq!(parse_select("2"), Some((None, Some(2))));
    assert_eq!(parse_select("x:0"), None);
}

/// Every file the team has (`EDIT_PROBE_ORACLE`: a folder of ffprobe JSON,
/// each led by its file's path on a line of its own), read both ways. Run by
/// hand: `EDIT_PROBE_ORACLE=… cargo test -p edit-engine --release probe::tests::the_teams_files -- --ignored --nocapture`.
#[test]
#[ignore]
fn the_teams_files() {
    let Some(folder) = std::env::var_os("EDIT_PROBE_ORACLE") else {
        return;
    };
    let mut entries: Vec<_> = std::fs::read_dir(folder)
        .expect("the oracle")
        .flatten()
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    let (mut native, mut fallback, mut wrong_files) = (0usize, 0usize, 0usize);
    let mut reasons: std::collections::BTreeMap<String, usize> = Default::default();
    let mut fields: std::collections::BTreeMap<String, usize> = Default::default();
    let mut native_time = Duration::ZERO;
    for entry in entries {
        let text = std::fs::read_to_string(&entry).expect("oracle entry");
        let Some((path, json)) = text.split_once('\n') else {
            continue;
        };
        let Ok(theirs) = serde_json::from_str::<Value>(json) else {
            continue;
        };
        let path = Path::new(path);
        if !path.exists() {
            continue;
        }
        let started = std::time::Instant::now();
        let Ok(info) = info(path) else {
            wrong_files += 1;
            *fields.entry("unreadable".into()).or_default() += 1;
            continue;
        };
        if info.native {
            native += 1;
            native_time += started.elapsed();
        } else {
            fallback += 1;
            if let Some(why) = not_native(path) {
                *reasons.entry(why).or_default() += 1;
            }
        }
        let differences = differences(&info.to_json(&path.to_string_lossy()), &theirs, info.native);
        if !differences.is_empty() {
            wrong_files += 1;
            if wrong_files <= 20 {
                eprintln!("{}: {differences:?}", path.display());
            }
            for difference in differences {
                let field: String = difference.split(':').next().unwrap_or_default().to_owned();
                *fields.entry(field).or_default() += 1;
            }
        }
    }
    eprintln!(
        "native {native} (avg {:?}), FFmpeg {fallback}, differing {wrong_files}",
        native_time
            .checked_div(native.max(1) as u32)
            .unwrap_or_default()
    );
    eprintln!("FFmpeg read: {reasons:#?}");
    eprintln!("fields differing: {fields:#?}");
    assert_eq!(wrong_files, 0);
}
