//! What ffprobe said of a file, read from FFmpeg itself, for whatever the
//! MP4 reader doesn't take (other containers, URLs, MP4s it isn't sure of).
//!
//! - **Streams and format:** `ffmpeg -v trace -i` prints the input's dump
//!   (codecs, sizes, colours, rates, dispositions, metadata, side data) and
//!   libavformat's own timing lines ("stream N: start_time: … duration: …",
//!   "format: start_time: … duration: … bitrate=…"), which are ffprobe's
//!   values to the microsecond. The same run copies the first picture's
//!   packet into a fragmented MP4 on stdout, whose `avcC`/`hvcC` gives an
//!   H.264 or HEVC stream's level (the dump doesn't print it).
//!   What the dump rounds: frame rates (`29.97 fps` is snapped back to
//!   30000/1001, the rates cameras and encoders use), a stream's bit rate
//!   (to the kb/s, but exact for PCM), and the format's (exact again from
//!   the file's size and length, as libavformat works it out).
//! - **Packets:** `-fdebug ts` logs each packet as the demuxer hands it on
//!   ("read_frame_internal stream=…"), with its integer times, which are
//!   ffprobe's `-show_packets`.
//! - **Keyframes:** decoding only keyframes (`-skip_frame nokey`) through
//!   `showinfo`, as ffprobe's `-skip_frame nokey -show_frames` did.

use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::Stdio;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{codec, six, Format, Info, Kind, Packet, Ratio, Span, Stream};

/// libavformat's base for times not yet known (RELATIVE_TS_BASE): a
/// packet read before its stream's first time is known is logged from it.
const RELATIVE_TS_BASE: i64 = i64::MAX - (1 << 48);

/// What one FFmpeg run gave.
struct Run {
    lines: Vec<String>,
    stdout: Vec<u8>,
    /// Stopped by `keep` (not finished).
    stopped: bool,
}

/// Runs FFmpeg with `args` after the input options for `path`, gathering
/// its log lines (and stdout when `stdout`); `keep` sees each line and says
/// whether to read on (false: FFmpeg is stopped there). Killed after `limit`.
fn run(
    path: &Path,
    before_input: &[&str],
    after_input: &[&str],
    stdout: bool,
    limit: Duration,
    mut keep: impl FnMut(&str) -> bool,
) -> Result<Run, String> {
    crate::util::check_cancel()?;
    let mut command = crate::util::ffmpeg_command();
    // A periodic frame counter ends with a carriage return, so the next
    // showinfo packet can otherwise share its line and disappear from a probe.
    command.args(["-hide_banner", "-nostdin", "-nostats"]);
    command.args(before_input);
    command.args(["-protocol_whitelist", crate::util::protocols(path)]);
    command.args(crate::util::url_args(path));
    command.arg("-i").arg(path);
    command.args(after_input);
    command
        .stdin(Stdio::null())
        .stdout(if stdout {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("ffmpeg: {error}"))?;
    let stderr = child.stderr.take().ok_or("ffmpeg: no log")?;
    let output = child.stdout.take();
    // Stop kills a blocked input or log read. The probe deadline also
    // covers FFmpeg's exit, including after it has closed the log.
    let child = Arc::new(Mutex::new(crate::util::Watched::new(child)));
    let (done, ended) = mpsc::channel::<()>();
    let watched = Arc::clone(&child);
    let watch = std::thread::spawn(move || {
        if ended.recv_timeout(limit) == Err(mpsc::RecvTimeoutError::Timeout) {
            let _ = watched.lock().map(|mut child| child.child.kill());
            return true;
        }
        false
    });
    let reader = output.map(|mut output| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = output.read_to_end(&mut bytes);
            bytes
        })
    });
    let mut lines = Vec::new();
    let mut stopped = false;
    let mut log = BufReader::new(stderr);
    let mut line = Vec::new();
    loop {
        line.clear();
        match log.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches(['\n', '\r']);
        let more = !crate::util::cancelled() && keep(text);
        if worth_keeping(text) {
            lines.push(text.to_owned());
        }
        if !more {
            stopped = true;
            let _ = child.lock().map(|mut child| child.child.kill());
            break;
        }
    }
    drop(log);
    loop {
        let exited = child
            .lock()
            .map_err(|error| error.to_string())?
            .try_wait()
            .map_err(|error| format!("ffmpeg: {error}"))?;
        if exited.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = done.send(());
    let timed_out = watch.join().unwrap_or(false);
    let stdout = reader
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    crate::util::check_cancel()?;
    if timed_out {
        return Err(format!("reading it took over {} s", limit.as_secs()));
    }
    Ok(Run {
        lines,
        stdout,
        stopped,
    })
}

/// Whether a log line is one this reads (at trace level FFmpeg logs every
/// sample of an MP4's index, and every box: those aren't kept).
fn worth_keeping(line: &str) -> bool {
    if !line.starts_with('[') {
        return true;
    }
    if let Some(rest) = demuxer_line(line) {
        return rest.starts_with("read_frame_internal ")
            || rest.starts_with("format: start_time: ")
            || (rest.starts_with("stream ") && rest.contains(": start_time: "));
    }
    line.contains("header='") || line.starts_with("[Parsed_showinfo")
}

/// FFmpeg's error for a file it couldn't open, from its log.
fn open_error(lines: &[String]) -> String {
    lines
        .iter()
        .rev()
        .find(|line| {
            line.contains("Error opening input")
                || line.contains("Invalid data")
                || line.contains("No such file")
        })
        .or_else(|| lines.iter().rev().find(|line| !line.trim().is_empty()))
        .map_or_else(
            || "it couldn't be read".to_owned(),
            |line| line.trim().to_owned(),
        )
}

/// FFmpeg 9 names the input (`in#0/wav`), FFmpeg 7 logs just the demuxer
/// (`wav`). Accept only demuxer records from the older unnumbered prefix,
/// so filter and network lines still reach their own parsers.
fn demuxer_line(line: &str) -> Option<&str> {
    let (prefix, rest) = line.strip_prefix('[')?.split_once("] ")?;
    if prefix.starts_with("in#0/") {
        return Some(rest);
    }
    let (name, _) = prefix.split_once(" @ 0x")?;
    if name.contains(['#', '/']) {
        return None;
    }
    (rest.starts_with("read_frame_internal ")
        || rest.starts_with("format: start_time: ")
        || (rest.starts_with("stream ") && rest.contains(": start_time: ")))
    .then_some(rest)
}

/// showinfo writes a frame's line in several goes, and FFmpeg's threads share
/// the log: a packet logged in between lands on that line, with no prefix of
/// its own.
fn packet_run_on(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("[Parsed_showinfo")?;
    rest.find("read_frame_internal ")
        .and_then(|at| rest.get(at..))
}

#[test]
fn a_packet_logged_inside_a_frames_line_is_still_read() {
    let line = "[Parsed_showinfo_0 @ 0x1] n:   1 pts:    434 pts_time:0.434 iskey:1 type:I mean:[121 130 127] stdev:[read_frame_internal stream=0, pts=868, dts=868, size=1472, duration=33, flags=1";
    assert!(worth_keeping(line));
    let packet = packet_run_on(line).and_then(packet_line).unwrap();
    assert_eq!(packet, (0, Some(868), Some(868), 33, 1, 1472));
    assert!(packet_run_on("[Parsed_showinfo_0 @ 0x1] n:   1 pts:    434").is_none());
}

#[test]
fn input_timings_survive_both_trace_formats() {
    for prefix in ["wav", "in#0/wav"] {
        let lines = [
            format!("[{prefix} @ 0x123] stream 0: start_time: NOPTS duration: 0.4"),
            format!("[{prefix} @ 0x123] format: start_time: NOPTS duration: 0.4 (estimate from stream) bitrate=707 kb/s"),
            "Input #0, wav, from 'boom.wav':".into(),
            "  Stream #0:0, 5, 1/44100: Audio: pcm_s16le ([1][0][0][0] / 0x0001), 44100 Hz, mono, s16, 705 kb/s".into()
        ];
        assert!(lines.iter().all(|line| worth_keeping(line)));
        let info = parse_dump(&lines).unwrap();
        assert_eq!(info.format.duration, Some(0.4));
        assert_eq!(info.streams.first().and_then(|s| s.duration), Some(0.4));
    }
    assert!(!worth_keeping(
        "[in#1/wav @ 0x123] format: start_time: NOPTS duration: 2.0"
    ));
    assert!(worth_keeping("[Parsed_showinfo_0 @ 0x123] n:1"));
}

/// A time as av_ts2timestr writes it (seconds, or NOPTS).
fn timestr(text: &str) -> Option<f64> {
    if text == "NOPTS" {
        return None;
    }
    text.parse().ok()
}

/// What `path` holds, from FFmpeg's dump of it. A DVR's AVI from a link is
/// read in the order it's stored, one request (`-seekable 0`): FFmpeg reads a
/// non-interleaved one's picture and sound seconds apart, and from a link each
/// jump is a request (86 for 60 frames, past the minute on JJ's line, Nov 18).
/// One whose header gives no length that way is read again by its index.
pub(super) fn info(path: &Path, limit: Duration) -> Result<Info, String> {
    let avi = crate::util::is_url(path)
        && path.to_str().is_some_and(|text| {
            let address = text.split(['?', '#']).next().unwrap_or(text);
            address.to_ascii_lowercase().ends_with(".avi")
        });
    if avi {
        if let Ok(info) = info_read(path, limit, true) {
            if info.format.duration.is_some_and(|seconds| seconds > 0.0) {
                return Ok(info);
            }
        }
    }
    info_read(path, limit, false)
}

/// `info`, read in stored order (`in_order`) or by the file's index.
fn info_read(path: &Path, limit: Duration, in_order: bool) -> Result<Info, String> {
    let mut before = vec!["-v", "trace", "-guess_layout_max", "0"];
    if in_order {
        before.extend(["-seekable", "0"]);
    }
    // Without a picture there's no packet to copy, and FFmpeg 9 maps the
    // sound instead of nothing (copying all of it): the dump is all there is
    // to read, done by its stream mapping (a 6 MB MP3 read whole: 40 ms).
    let mut picture = false;
    let run = run(
        path,
        // An unnamed layout stays unnamed (the CLI would name it, ffprobe doesn't).
        &before,
        &[
            "-map",
            "0:v:0?",
            "-c",
            "copy",
            "-frames:v",
            "1",
            "-f",
            "mp4",
            "-movflags",
            "frag_keyframe+empty_moov",
            "pipe:1",
        ],
        true,
        limit,
        |line| {
            let stream = line.trim_start();
            picture |= stream.starts_with("Stream #0:")
                && stream.contains(": Video: ")
                && !stream.contains("(attached pic)");
            picture || line != "Stream mapping:"
        },
    )?;
    let mut info = parse_dump(&run.lines).ok_or_else(|| open_error(&run.lines))?;
    let size = if crate::util::is_url(path) {
        url_size(&run.lines)
    } else {
        std::fs::metadata(path).ok().map(|meta| meta.len())
    };
    info.format.size = size;
    if let Some(rate) = info.format.bit_rate {
        // Exact from the size and length when it's how libavformat came by it.
        if let (Some(size), Some(duration)) = (size, info.format.duration) {
            let duration_us = (duration * 1e6).round();
            let exact = (size as f64 * 8.0 * 1e6 / duration_us) as i64;
            if exact / 1000 == rate / 1000 {
                info.format.bit_rate = Some(exact);
            }
        }
    }
    // A picture FFmpeg decoded nothing of (a fragmented MP4's head alone)
    // has no pixel format ("none" in the dump) and no level, as ffprobe says.
    for stream in &mut info.streams {
        if stream.pix_fmt.as_deref() == Some("none") {
            stream.pix_fmt = None;
        }
    }
    // The first picture's level (the dump doesn't print it), from its
    // setup as the MP4 muxer wrote it from the stream's own headers.
    let setup = setup_in(&run.stdout).unwrap_or_default();
    if let Some(stream) = info
        .streams
        .iter_mut()
        .find(|stream| stream.kind == Kind::Video && !stream.attached_pic)
    {
        let level = match stream.codec.as_deref() {
            _ if stream.pix_fmt.is_none() => None,
            Some("h264") if setup.first() == Some(&1) => setup.get(3).copied(),
            Some("hevc") if setup.len() > 22 => setup.get(12).copied(),
            Some("av1") if setup.len() >= 4 => setup.get(1).map(|byte| byte & 0x1f),
            _ => None,
        };
        stream.level = level.map(i64::from);
    }
    Ok(info)
}

/// A URL's size, from the HTTP headers FFmpeg logged at trace level.
fn url_size(lines: &[String]) -> Option<u64> {
    let header = |line: &str, name: &str| -> Option<String> {
        let (_, value) = line.split_once("header='")?;
        let value = value.trim_end_matches('\'');
        let (key, value) = value.split_once(':')?;
        key.trim()
            .eq_ignore_ascii_case(name)
            .then(|| value.trim().to_owned())
    };
    lines
        .iter()
        .find_map(|line| {
            header(line, "Content-Range")?
                .rsplit_once('/')?
                .1
                .parse()
                .ok()
        })
        .or_else(|| {
            lines
                .iter()
                .find_map(|line| header(line, "Content-Length")?.parse().ok())
        })
}

/// The part of the dump a metadata line belongs to.
#[derive(Clone, Copy, PartialEq)]
enum Within {
    Nothing,
    Format,
    Stream(usize),
    StreamSideData(usize),
}

/// Streams and format from FFmpeg's trace log of opening a file.
fn parse_dump(lines: &[String]) -> Option<Info> {
    let mut timings: Vec<(usize, Option<f64>, Option<f64>)> = Vec::new();
    let mut format_times: Option<(Option<f64>, Option<f64>, i64)> = None;
    let mut name: Option<String> = None;
    let mut streams: Vec<Stream> = Vec::new();
    let mut format_tags = Vec::new();
    let mut within = Within::Nothing;
    let mut metadata_indent = 0usize;
    for line in lines {
        if let Some(rest) = demuxer_line(line) {
            if let Some(rest) = rest.strip_prefix("stream ") {
                // "stream 0: start_time: 1.4667 duration: 2.9696"
                let (index, rest) = rest.split_once(": start_time: ")?;
                let (start, duration) = rest.split_once(" duration: ")?;
                if let Ok(index) = index.parse() {
                    timings.push((index, timestr(start), timestr(duration)));
                }
            } else if let Some(rest) = rest.strip_prefix("format: start_time: ") {
                let (start, rest) = rest.split_once(" duration: ")?;
                let (duration, rest) = rest.split_once(' ').unwrap_or((rest, ""));
                let rate = rest
                    .split_once("bitrate=")
                    .and_then(|(_, rate)| rate.split_once(' '))
                    .and_then(|(rate, _)| rate.parse::<i64>().ok())
                    .unwrap_or(0);
                format_times = Some((timestr(start), timestr(duration), rate * 1000));
            }
            continue;
        }
        if line.starts_with('[') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("Input #0, ") {
            name = Some(rest.split_once(", from '")?.0.to_owned());
            within = Within::Nothing;
            continue;
        }
        if name.is_none() {
            continue;
        }
        if line.starts_with("Output #") || line.starts_with("Stream mapping") {
            break;
        }
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if trimmed.starts_with("Stream #0:") {
            // A stream group's (a timecode's, a picture's layers) come
            // first, the rest after: each once, by its index.
            let stream = parse_stream(trimmed)?;
            match streams.iter().position(|known| known.index == stream.index) {
                Some(at) => within = Within::Stream(at),
                None => {
                    within = Within::Stream(streams.len());
                    streams.push(stream);
                }
            }
            continue;
        }
        if trimmed == "Metadata:" {
            within = match within {
                Within::Nothing if indent <= 2 => Within::Format,
                Within::Stream(index) | Within::StreamSideData(index) => Within::Stream(index),
                other => other,
            };
            metadata_indent = indent;
            continue;
        }
        if trimmed == "Side data:" {
            if let Within::Stream(index) = within {
                within = Within::StreamSideData(index);
            }
            continue;
        }
        if trimmed.starts_with("Duration:")
            || trimmed.starts_with("Program ")
            || trimmed.starts_with("No Program")
            || trimmed.starts_with("Chapter")
        {
            within = Within::Nothing;
            continue;
        }
        match within {
            Within::StreamSideData(index) => {
                // "Display Matrix: rotation of -90.00 degrees"
                let lower = trimmed.to_ascii_lowercase();
                if let Some(rest) = lower
                    .strip_prefix("display matrix: rotation of ")
                    .or_else(|| lower.strip_prefix("displaymatrix: rotation of "))
                {
                    if let Some(degrees) = rest
                        .split_whitespace()
                        .next()
                        .and_then(|value| value.parse::<f64>().ok())
                    {
                        if let Some(stream) = streams.get_mut(index) {
                            stream.rotation = Some(degrees.trunc() as i64);
                        }
                    }
                }
            }
            Within::Stream(_) | Within::Format if indent > metadata_indent => {
                let tags = match within {
                    Within::Stream(index) => match streams.get_mut(index) {
                        Some(stream) => &mut stream.tags,
                        None => continue,
                    },
                    _ => &mut format_tags,
                };
                if let Some((key, value)) = trimmed.split_once(':') {
                    let (key, value) = (key.trim_end(), value.strip_prefix(' ').unwrap_or(value));
                    if key.is_empty() {
                        // A value's next line.
                        if let Some((_, last)) = tags.last_mut() {
                            last.push('\n');
                            last.push_str(value);
                        }
                    } else {
                        tags.push((key.to_owned(), value.to_owned()));
                    }
                }
            }
            _ => {}
        }
    }
    let name = name?;
    streams.sort_by_key(|stream| stream.index);
    if streams
        .iter()
        .enumerate()
        .any(|(at, stream)| stream.index != at)
    {
        return None;
    }
    for (index, start, duration) in timings {
        if let Some(stream) = streams.get_mut(index) {
            let tb = stream.time_base;
            let ticks = |seconds: f64| (seconds * tb.den as f64 / tb.num as f64).round() as i64;
            if tb.num > 0 && tb.den > 0 {
                stream.start_pts = start.map(ticks);
                stream.duration_ts = duration.map(ticks);
            }
            stream.start_time = start.map(six);
            stream.duration = duration.map(six);
        }
    }
    let (start, duration, rate) = format_times.unwrap_or((None, None, 0));
    let format = Format {
        name,
        start_time: start.map(six),
        duration: duration.map(six).filter(|&duration| duration > 0.0),
        size: None,
        bit_rate: (rate > 0).then_some(rate),
        tags: format_tags,
    };
    Some(Info {
        format,
        streams,
        native: false,
    })
}

/// Splits `text` at top-level ", " (not inside brackets or parentheses).
fn pieces(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0i32, 0usize);
    let mut bytes = text.bytes().enumerate().peekable();
    while let Some((at, byte)) = bytes.next() {
        match byte {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            // Both ASCII, so both sides of them are character boundaries.
            b',' if depth == 0 && bytes.peek().map(|(_, next)| *next) == Some(b' ') => {
                out.extend(text.get(start..at));
                start = at + 2;
                bytes.next();
            }
            _ => {}
        }
    }
    out.extend(text.get(start..));
    out
}

/// A rate dump_stream_format printed ("29.97", "25", "90k"), as the
/// fraction it most likely was: the NTSC rates (n·1000/1001) and whole ones.
fn snap_rate(text: &str) -> Ratio {
    let (value, thousands) = match text.strip_suffix('k') {
        Some(value) => (value, true),
        None => (text, false),
    };
    let Ok(mut value) = value.parse::<f64>() else {
        return Ratio::default();
    };
    if thousands {
        value *= 1000.0;
    }
    if value <= 0.0 {
        return Ratio::default();
    }
    let printed = |rate: f64| -> String {
        let hundredths = (rate * 100.0).round() as u64;
        if !hundredths.is_multiple_of(100) {
            format!("{rate:.2}")
        } else if !hundredths.is_multiple_of(100_000) {
            format!("{rate:.0}")
        } else {
            format!("{:.0}k", rate / 1000.0)
        }
    };
    let whole = value.round();
    if printed(whole) == text {
        return Ratio {
            num: whole as i64,
            den: 1,
        };
    }
    let ntsc = (value * 1.001).round();
    if printed(ntsc * 1000.0 / 1001.0) == text {
        let (num, den) = codec::reduce(ntsc as i64 * 1000, 1001, i64::from(i32::MAX));
        return Ratio { num, den };
    }
    let (num, den) = codec::reduce((value * 100.0).round() as i64, 100, i64::from(i32::MAX));
    Ratio { num, den }
}

fn ratio(text: &str, separator: char) -> Option<Ratio> {
    let (num, den) = text.split_once(separator)?;
    Some(Ratio {
        num: num.trim().parse().ok()?,
        den: den.trim().parse().ok()?,
    })
}

/// The channels a layout's name has (av_channel_layout_describe's names).
fn layout_channels(layout: &str) -> Option<u32> {
    let known = [
        ("mono", 1),
        ("stereo", 2),
        ("downmix", 2),
        ("2.1", 3),
        ("3.0", 3),
        ("3.0(back)", 3),
        ("4.0", 4),
        ("quad", 4),
        ("quad(side)", 4),
        ("3.1", 4),
        ("5.0", 5),
        ("5.0(side)", 5),
        ("4.1", 5),
        ("5.1", 6),
        ("5.1(side)", 6),
        ("6.0", 6),
        ("6.0(front)", 6),
        ("3.1.2", 6),
        ("hexagonal", 6),
        ("6.1", 7),
        ("6.1(back)", 7),
        ("6.1(front)", 7),
        ("7.0", 7),
        ("7.0(front)", 7),
        ("7.1", 8),
        ("7.1(wide)", 8),
        ("7.1(wide-side)", 8),
        ("5.1.2", 8),
        ("octagonal", 8),
        ("cube", 8),
        ("5.1.4", 10),
        ("7.1.2", 10),
        ("7.1.4", 12),
        ("7.2.3", 12),
        ("9.1.4", 14),
        ("9.1.6", 16),
        ("hexadecagonal", 16),
        ("binaural", 2),
        ("22.2", 24),
    ];
    if let Some((_, count)) = known.iter().find(|(name, _)| *name == layout) {
        return Some(*count);
    }
    if layout.contains('+') {
        return Some(layout.split('+').count() as u32);
    }
    None
}

/// Bits a PCM codec's samples have (av_get_bits_per_sample).
fn pcm_bits(codec: &str) -> Option<u32> {
    let rest = codec.strip_prefix("pcm_")?;
    let digits: String = rest
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(char::is_ascii_digit)
        .collect();
    match rest {
        "alaw" | "mulaw" | "vidc" => Some(8),
        _ => digits.parse().ok(),
    }
}

/// One "Stream #0:…" line of the dump.
fn parse_stream(line: &str) -> Option<Stream> {
    // "Stream #0:1[0x101](eng), 142, 1/90000: Audio: aac (LC) …"
    let rest = line.strip_prefix("Stream #0:")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let index: usize = digits.parse().ok()?;
    let (head, body) = rest.split_once(": ")?;
    // The debug fields: ", <frames read>, <num>/<den>".
    let time_base = head
        .rsplit(", ")
        .next()
        .and_then(|tb| ratio(tb, '/'))
        .unwrap_or_default();
    let (kind, body) = body.split_once(": ")?;
    let kind = match kind {
        "Video" => Kind::Video,
        "Audio" => Kind::Audio,
        "Data" => Kind::Data,
        "Subtitle" => Kind::Subtitle,
        "Attachment" => Kind::Attachment,
        _ => return None,
    };
    let mut stream = Stream::new(index, kind, time_base);
    // Its dispositions close the line: " (default) (attached pic)".
    let mut body = body.trim_end();
    while let Some((rest, tail)) = body.rsplit_once(" (") {
        let Some(name) = tail.strip_suffix(')') else {
            break;
        };
        if name.contains(['(', ')', ',']) {
            break;
        }
        match name {
            "default" => stream.default = true,
            "attached pic" => stream.attached_pic = true,
            "dub" | "original" | "comment" | "lyrics" | "karaoke" | "forced"
            | "hearing impaired" | "visual impaired" | "clean effects" | "timed thumbnails"
            | "non-diegetic" | "captions" | "descriptions" | "metadata" | "dependent"
            | "still image" | "multilayer" => {}
            _ => break,
        }
        body = rest;
    }
    let parts = pieces(body);
    // The codec: "h264 (High)", "mp3 (mp3float)", "av1 (libdav1d) (Main)".
    let mut words = parts.first()?.split(" (");
    let name = words.next()?.trim();
    if name != "none" && !name.is_empty() {
        stream.codec = Some(name.to_owned());
    }
    for group in words {
        let group = group.trim_end_matches(')');
        if group.contains(" / 0x") {
            break;
        }
        // A decoder's name (lower case, no spaces) when it isn't the codec's.
        let decoder = group
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
        if !decoder {
            stream.profile = Some(group.to_owned());
        }
    }
    for part in parts.iter().skip(1) {
        let part = part.trim();
        match kind {
            Kind::Video => parse_video_part(part, &mut stream),
            Kind::Audio => parse_audio_part(part, &mut stream),
            _ => {
                if let Some(rate) = part.strip_suffix(" kb/s") {
                    stream.bit_rate = rate.parse::<i64>().ok().map(|rate| rate * 1000);
                }
            }
        }
    }
    if kind == Kind::Audio {
        if let (Some(bits), Some(rate), Some(channels)) = (
            stream.codec.as_deref().and_then(pcm_bits),
            stream.sample_rate,
            stream.channels,
        ) {
            stream.bit_rate = Some(i64::from(rate) * i64::from(channels) * i64::from(bits));
        }
    }
    if kind != Kind::Video {
        stream.r_frame_rate = Ratio::default();
        stream.avg_frame_rate = Ratio::default();
    }
    Some(stream)
}

fn parse_video_part(part: &str, stream: &mut Stream) {
    if let Some(rate) = part.strip_suffix(" fps") {
        stream.avg_frame_rate = snap_rate(rate);
    } else if let Some(rate) = part.strip_suffix(" tbr") {
        stream.r_frame_rate = snap_rate(rate);
    } else if part.ends_with(" tbn")
        || part.ends_with(" tbc")
        || part.starts_with("start ")
        || part.contains("reference frame")
    {
    } else if let Some(rate) = part.strip_suffix(" kb/s") {
        stream.bit_rate = rate.parse::<i64>().ok().map(|rate| rate * 1000);
    } else if let Some(rest) = part.strip_prefix("SAR ") {
        // The stream's own aspect, when it isn't the codec's: it's the one used.
        if let Some(sar) = rest
            .split_whitespace()
            .next()
            .and_then(|sar| ratio(sar, ':'))
        {
            stream.sar = Some(sar);
        }
    } else if part.as_bytes().first().is_some_and(u8::is_ascii_digit) && part.contains('x') {
        // "640x360 (640x368) [SAR 1:1 DAR 16:9]"
        let size = part.split_whitespace().next().unwrap_or_default();
        if let Some((width, height)) = size.split_once('x') {
            stream.width = width.parse().ok();
            stream.height = height.parse().ok();
        }
        if stream.sar.is_none() {
            if let Some((_, after)) = part.split_once("[SAR ") {
                if let Some(sar) = after
                    .split_whitespace()
                    .next()
                    .and_then(|sar| ratio(sar, ':'))
                {
                    // Reduced, as ffprobe prints it (a cover's "72:72" is 1:1).
                    stream.sar = Some(sar)
                        .filter(|sar| sar.num > 0 && sar.den > 0)
                        .map(|sar| {
                            let (num, den) = codec::reduce(sar.num, sar.den, i64::from(i32::MAX));
                            Ratio { num, den }
                        });
                }
            }
        }
    } else if stream.pix_fmt.is_none()
        && part.chars().next().is_some_and(|c| c.is_ascii_lowercase())
    {
        // "yuv420p(tv, bt709, progressive)", "yuvj420p(pc, bt470bg/unknown/unknown, center)"
        let (format, details) = match part.split_once('(') {
            Some((format, details)) => (format, details.trim_end_matches(')')),
            None => (part, ""),
        };
        stream.pix_fmt = Some(format.to_owned());
        for detail in details.split(", ") {
            match detail {
                "tv" | "pc" => stream.color_range = Some(detail.to_owned()),
                _ if detail.ends_with(" bpc") => {}
                _ => {
                    let named = |name: &str| (name != "unknown").then(|| name.to_owned());
                    let colours: Vec<&str> = detail.split('/').collect();
                    if let [space, primaries, transfer] = colours.as_slice() {
                        stream.color_space = named(space);
                        stream.color_primaries = named(primaries);
                        stream.color_transfer = named(transfer);
                    } else if is_colour_space(detail) {
                        stream.color_space = named(detail);
                        stream.color_primaries = named(detail);
                        stream.color_transfer = named(detail);
                    }
                }
            }
        }
    }
}

/// Whether `name` is a colour space all three of whose names are it (the
/// dump then prints it once).
fn is_colour_space(name: &str) -> bool {
    (0..32).any(|value| {
        codec::space_name(value) == Some(name)
            && codec::primaries_name(value) == Some(name)
            && codec::transfer_name(value) == Some(name)
    })
}

fn parse_audio_part(part: &str, stream: &mut Stream) {
    if let Some(rate) = part.strip_suffix(" Hz") {
        stream.sample_rate = rate.parse().ok();
    } else if let Some(rate) = part.strip_suffix(" kb/s") {
        stream.bit_rate = rate.parse::<i64>().ok().map(|rate| rate * 1000);
    } else if part.starts_with("delay ")
        || part.starts_with("padding ")
        || part.starts_with("start ")
        || part.starts_with("max. ")
    {
    } else if stream.channels.is_none() {
        // The layout ("stereo", "5.1(side)", "FL+FR", or "3 channels" when unnamed).
        if let Some(count) = part
            .strip_suffix(" channels")
            .and_then(|count| count.parse().ok())
        {
            stream.channels = Some(count);
        } else if let Some(count) = layout_channels(part) {
            stream.channels = Some(count);
            stream.channel_layout = Some(part.to_owned());
        }
    }
}

/// The payload of the first sample description's codec setup box (`avcC`,
/// `hvcC`, `vpcC`, `av1C`…) in an MP4 FFmpeg wrote; empty when it has none.
fn setup_in(mp4: &[u8]) -> Option<Vec<u8>> {
    /// The boxes in `data` (kind, body), up to the first that doesn't fit.
    fn boxes(data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
        let mut rest = data;
        std::iter::from_fn(move || {
            let size = u32::from_be_bytes(rest.get(0..4)?.try_into().ok()?) as usize;
            let kind = rest.get(4..8)?;
            // Under 8 bytes (not a box) gives none.
            let body = rest.get(8..size)?;
            rest = rest.get(size..)?;
            Some((kind, body))
        })
    }
    fn find<'a>(data: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
        let (first, deeper) = path.split_first()?;
        let (_, body) = boxes(data).find(|(kind, _)| *kind == first.as_slice())?;
        if deeper.is_empty() {
            Some(body)
        } else {
            find(body, deeper)
        }
    }
    let stsd = find(mp4, &[b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsd"])?;
    let entry = stsd.get(8..)?;
    let size = u32::from_be_bytes(entry.get(0..4)?.try_into().ok()?) as usize;
    let entry = entry.get(8..size)?;
    // A visual sample entry's boxes start after its 78 bytes.
    let setup = boxes(entry.get(78..).unwrap_or_default()).find(|(kind, _)| {
        matches!(
            *kind,
            b"avcC" | b"hvcC" | b"vpcC" | b"av1C" | b"glbl" | b"dvcC" | b"dvvC"
        )
    });
    Some(setup.map(|(_, body)| body.to_vec()).unwrap_or_default())
}

/// The streams `select` names, from the dump.
fn selected<'a>(info: &'a Info, select: &str) -> Vec<&'a Stream> {
    let Some((kind, nth)) = super::parse_select(select) else {
        return Vec::new();
    };
    let matching = info
        .streams
        .iter()
        .filter(|stream| kind.is_none_or(|kind| stream.kind == kind));
    match nth {
        Some(nth) => matching.skip(nth).take(1).collect(),
        None => matching.collect(),
    }
}

/// One `-fdebug ts` packet line: (stream, pts, dts, duration, flags).
fn packet_line(rest: &str) -> Option<Logged> {
    let rest = rest.strip_prefix("read_frame_internal ")?;
    let mut stream = None;
    let (mut pts, mut dts, mut size, mut duration, mut flags) = (None, None, 0i64, 0i64, 0u32);
    for field in rest.split(", ") {
        let (key, value) = field.split_once('=')?;
        let time = |value: &str| -> Option<i64> {
            let value: i64 = value.parse().ok()?;
            // A time from before its stream's first was known: from zero.
            Some(if value > RELATIVE_TS_BASE - (1 << 48) {
                value - RELATIVE_TS_BASE
            } else {
                value
            })
        };
        match key {
            "stream" => stream = value.parse().ok(),
            "pts" => pts = time(value),
            "dts" => dts = time(value),
            "size" => size = value.parse().unwrap_or(0),
            "duration" => duration = value.parse().unwrap_or(0),
            "flags" => flags = value.parse().unwrap_or(0),
            _ => {}
        }
    }
    Some((stream?, pts, dts, duration, flags, size))
}

/// One logged packet: stream, pts, dts, duration, flags, size.
type Logged = (usize, Option<i64>, Option<i64>, i64, u32, i64);
/// A packet handed on: stream, pts, dts, duration, flags.
type Handed = (usize, Option<i64>, Option<i64>, i64, u32);

/// The packets FFmpeg's demuxer handed on, once each: those read while the
/// file was opened (before its dump) are handed on again from a buffer
/// without being logged, unless the demuxer went back and read them again.
fn packets_logged(lines: &[String], info: &Info) -> Vec<Handed> {
    let mut before: Vec<Logged> = Vec::new();
    let mut after: Vec<Logged> = Vec::new();
    let mut opened = false;
    for line in lines {
        if line.starts_with("Input #0, ") {
            opened = true;
            continue;
        }
        let Some(rest) = demuxer_line(line).or_else(|| packet_run_on(line)) else {
            continue;
        };
        let Some(packet) = packet_line(rest) else {
            continue;
        };
        // The end: no packet.
        if packet.5 == 0 && packet.1.is_none() && packet.2.is_none() {
            continue;
        }
        if opened {
            after.push(packet);
        } else {
            before.push(packet);
        }
    }
    // Per stream: when the first read after the dump is the first read
    // opening it, the demuxer went back and read them again (MPEG-TS, after
    // timing the file from its end).
    let mut streams: Vec<usize> = before.iter().chain(&after).map(|packet| packet.0).collect();
    streams.sort_unstable();
    streams.dedup();
    let first = |packets: &[Logged], stream: usize| {
        packets
            .iter()
            .find(|packet| packet.0 == stream)
            .map(|packet| (packet.1, packet.5))
    };
    let reread: Vec<usize> = streams
        .iter()
        .copied()
        .filter(|&stream| {
            first(&after, stream).is_some() && first(&after, stream) == first(&before, stream)
        })
        .collect();
    before.retain(|packet| !reread.contains(&packet.0));
    for stream in streams {
        fill_reordered_dts(&mut before, stream);
    }
    // FFmpeg 7 logs the first Matroska AAC packet before it knows the
    // frame size. libavformat fills that buffered duration in later. Only
    // restore it when the next packet confirms the exact timestamp gap.
    if info.format.name.starts_with("matroska") {
        for audio in info
            .streams
            .iter()
            .filter(|s| s.codec.as_deref() == Some("aac"))
        {
            let mut packets = before.iter_mut().filter(|p| p.0 == audio.index);
            if let (Some(first), Some(next)) = (packets.next(), packets.next()) {
                if let (Some(start), Some(end)) = (first.1, next.1) {
                    if first.3 == 0 && next.3 > 0 && end.checked_sub(start) == Some(next.3) {
                        first.3 = next.3;
                    }
                }
            }
        }
    }
    before.extend(after);
    before
        .into_iter()
        .map(|(stream, pts, dts, duration, flags, _)| (stream, pts, dts, duration, flags))
        .collect()
}

/// The decoding times libavformat fills in on packets it buffered while
/// opening the file, once it knows how far pictures are reordered
/// (update_dts_from_pts: each is the least of the last `delay + 1` shown,
/// none until that many are): logged before, so not in the log. The delay
/// is the one that gives the decoding times it did log.
fn fill_reordered_dts(packets: &mut [Logged], stream: usize) {
    let mut mine: Vec<&mut Logged> = packets
        .iter_mut()
        .filter(|packet| packet.0 == stream)
        .collect();
    let missing = mine
        .iter()
        .any(|packet| packet.1.is_some() && packet.2.is_none());
    let known = mine
        .iter()
        .any(|packet| packet.1.is_some() && packet.2.is_some());
    if !missing || !known {
        return;
    }
    let reordered = |delay: usize| -> Vec<Option<i64>> {
        // The last `delay + 1` shown, least first.
        let mut shown = vec![i64::MIN; delay + 1];
        mine.iter()
            .map(|packet| {
                let pts = packet.1?;
                if let Some(least) = shown.first_mut() {
                    *least = pts;
                }
                let mut k = 0;
                while k < delay && shown.get(k) > shown.get(k + 1) {
                    shown.swap(k, k + 1);
                    k += 1;
                }
                shown.first().copied().filter(|&least| least != i64::MIN)
            })
            .collect()
    };
    let Some(dts) = (0..=16).map(reordered).find(|dts| {
        mine.iter()
            .zip(dts)
            .all(|(packet, dts)| packet.1.is_none() || packet.2.is_none() || packet.2 == *dts)
    }) else {
        return;
    };
    for (packet, dts) in mine.iter_mut().zip(dts) {
        if packet.1.is_some() && packet.2.is_none() {
            packet.2 = dts;
        }
    }
}

/// The packets of `select`, from `from` (seconds, where the demuxer seeks to).
pub(super) fn packets(
    path: &Path,
    select: &str,
    from: Option<f64>,
    limit: Duration,
) -> Result<Vec<Packet>, String> {
    let seek = from.map(|from| format!("{from}"));
    let mut before: Vec<&str> = vec!["-v", "debug", "-fdebug", "ts"];
    if let Some(seek) = &seek {
        before.extend(["-seek_timestamp", "1", "-ss", seek]);
    }
    let map = format!("0:{select}");
    let run = run(
        path,
        &before,
        &["-map", &map, "-c", "copy", "-f", "null", "-"],
        false,
        limit,
        |_| true,
    )?;
    let info = parse_dump(&run.lines).ok_or_else(|| open_error(&run.lines))?;
    let wanted: Vec<(usize, Ratio)> = selected(&info, select)
        .iter()
        .map(|stream| (stream.index, stream.time_base))
        .collect();
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let mut logged = packets_logged(&run.lines, &info);
    if seek.is_some() {
        // A seek reads afresh after the dump: those read opening it aren't handed on.
        let opened = run
            .lines
            .iter()
            .position(|line| line.starts_with("Input #0, "))
            .unwrap_or(0);
        let after: Vec<_> = run.lines.get(opened..).unwrap_or_default().to_vec();
        logged = packets_logged(&after, &info);
    }
    Ok(logged
        .into_iter()
        .filter_map(|(stream, pts, dts, duration, flags)| {
            let tb = wanted.iter().find(|(index, _)| *index == stream)?.1;
            let seconds = |ts: i64| six(ts as f64 * (tb.num as f64 / tb.den as f64));
            Some(Packet {
                stream,
                pts: pts.map(seconds),
                dts: dts.map(seconds),
                duration: Some(seconds(duration)),
                key: flags & 1 != 0,
                discard: flags & 4 != 0,
            })
        })
        .collect())
}

/// The first packet of `select`.
pub(super) fn first_packet(
    path: &Path,
    select: &str,
    limit: Duration,
) -> Result<Option<Packet>, String> {
    let map = format!("0:{select}");
    let run = run(
        path,
        &["-v", "debug", "-fdebug", "ts"],
        &[
            "-map", &map, "-c", "copy", "-frames", "1", "-f", "null", "-",
        ],
        false,
        limit,
        |_| true,
    )?;
    let info = parse_dump(&run.lines).ok_or_else(|| open_error(&run.lines))?;
    let Some(stream) = selected(&info, select)
        .first()
        .map(|stream| (stream.index, stream.time_base))
    else {
        return Ok(None);
    };
    let (index, tb) = stream;
    let seconds = |ts: i64| six(ts as f64 * (tb.num as f64 / tb.den as f64));
    Ok(packets_logged(&run.lines, &info)
        .into_iter()
        .find(|packet| packet.0 == index)
        .map(|(stream, pts, dts, duration, flags)| Packet {
            stream,
            pts: pts.map(seconds),
            dts: dts.map(seconds),
            duration: Some(seconds(duration)),
            key: flags & 1 != 0,
            discard: flags & 4 != 0,
        }))
}

/// The first picture stream's packets an FFmpeg concat list joins.
pub(super) fn count_listed(list: &Path, limit: Duration) -> Result<u64, String> {
    let run = run(
        list,
        &["-v", "debug", "-fdebug", "ts", "-f", "concat", "-safe", "0"],
        &["-map", "0:v:0", "-c", "copy", "-f", "null", "-"],
        false,
        limit,
        |_| true,
    )?;
    let info = parse_dump(&run.lines).ok_or_else(|| open_error(&run.lines))?;
    let index = selected(&info, "v:0")
        .first()
        .map(|stream| stream.index)
        .ok_or("the join has no picture")?;
    Ok(packets_logged(&run.lines, &info)
        .iter()
        .filter(|packet| packet.0 == index)
        .count() as u64)
}

/// Keyframes of the first picture stream within `span` (see [`super::keyframes`]).
pub(super) fn keyframes(
    path: &Path,
    span: Span,
    best_effort: bool,
    limit: Duration,
) -> Result<Vec<f64>, String> {
    let mut before: Vec<String> = [
        "-v",
        "debug",
        "-fdebug",
        "ts",
        "-copyts",
        "-skip_frame",
        "nokey",
    ]
    .map(str::to_owned)
    .to_vec();
    if let Span::Between(from, _) = span {
        before.extend(["-seek_timestamp", "1", "-noaccurate_seek", "-ss"].map(str::to_owned));
        before.push(format!("{from}"));
    }
    let before: Vec<&str> = before.iter().map(String::as_str).collect();
    // Frames' times in showinfo's time base, and the first packet's.
    let mut time_base: Option<Ratio> = None;
    let mut end: Option<f64> = match span {
        Span::Between(_, until) => Some(until),
        Span::First(_) => None,
    };
    let mut frames: Vec<f64> = Vec::new();
    let run = run(
        path,
        &before,
        &[
            "-map",
            "0:v:0",
            "-vf",
            "showinfo",
            "-fps_mode",
            "passthrough",
            "-f",
            "null",
            "-",
        ],
        false,
        limit,
        |line| {
            if !line.starts_with("[Parsed_showinfo") {
                return true;
            }
            let Some((_, rest)) = line.split_once("] ") else {
                return true;
            };
            if let Some(config) = rest.strip_prefix("config in time_base: ") {
                time_base = config.split(',').next().and_then(|tb| ratio(tb, '/'));
                return true;
            }
            let Some(pts) = rest
                .split_once(" pts:")
                .and_then(|(_, rest)| rest.split_whitespace().next())
                .and_then(|pts| pts.parse::<i64>().ok())
            else {
                return true;
            };
            let Some(tb) = time_base.filter(|tb| tb.num > 0 && tb.den > 0) else {
                return true;
            };
            let seconds = six(pts as f64 * (tb.num as f64 / tb.den as f64));
            if end.is_none() {
                if let Span::First(window) = span {
                    end = Some(seconds + window);
                }
            }
            if end.is_some_and(|end| seconds >= end) {
                return false;
            }
            frames.push(seconds);
            true
        },
    )?;
    if !run.stopped && !run.lines.iter().any(|line| line.starts_with("Input #0, ")) {
        return Err(open_error(&run.lines));
    }
    if best_effort {
        return Ok(frames);
    }
    // A picture whose packet had no time has none (ffprobe's N/A).
    let info = parse_dump(&run.lines).ok_or_else(|| open_error(&run.lines))?;
    let Some((index, tb)) = selected(&info, "v:0")
        .first()
        .map(|stream| (stream.index, stream.time_base))
    else {
        return Ok(Vec::new());
    };
    let timed: Vec<f64> = packets_logged(&run.lines, &info)
        .into_iter()
        .filter(|packet| packet.0 == index)
        .filter_map(|packet| packet.1)
        .map(|pts| six(pts as f64 * (tb.num as f64 / tb.den as f64)))
        .collect();
    Ok(frames
        .into_iter()
        .filter(|time| timed.contains(time))
        .collect())
}

/// The first picture stream's codec setup, from its first packet copied into an MP4.
pub(super) fn picture_setup(path: &Path, limit: Duration) -> Result<Option<Vec<u8>>, String> {
    let mut picture = false;
    let run = run(
        path,
        &["-v", "info"],
        &[
            "-map",
            "0:v:0?",
            "-c",
            "copy",
            "-frames:v",
            "1",
            "-f",
            "mp4",
            "-movflags",
            "frag_keyframe+empty_moov",
            "pipe:1",
        ],
        true,
        limit,
        // Without one, done at the stream mapping (as `info_read`).
        |line| {
            picture |= line.trim_start().starts_with("Stream #0:") && line.contains(": Video: ");
            picture || line != "Stream mapping:"
        },
    )?;
    let has_picture = run
        .lines
        .iter()
        .any(|line| line.trim_start().starts_with("Stream #0:") && line.contains(": Video: "));
    if !run.lines.iter().any(|line| line.starts_with("Input #0, ")) {
        return Err(open_error(&run.lines));
    }
    if !has_picture {
        return Ok(None);
    }
    Ok(Some(setup_in(&run.stdout).unwrap_or_default()))
}
