//! What a media file holds — its streams, codecs, sizes, rates, times and
//! packets — read without ffprobe, so Edit ships one FFmpeg binary, not two.
//!
//! An MP4 or MOV on disk (almost everything Edit reads: footage, its own
//! exports and chunks) is read here from its boxes, in about a millisecond
//! and with no process started ([`mp4`]: libavformat's mov.c rules, so the
//! answers are ffprobe's to the microsecond). Everything else (MP3, AAC,
//! WAV, MKV/WebM, MPEG-TS, AVI, images, cloud URLs), and any MP4 these rules
//! don't cover exactly, is read by FFmpeg itself ([`ffmpeg`]): `ffmpeg -i`
//! at trace level prints what ffprobe would (times to the microsecond from
//! the demuxer's own timing lines), and its `-fdebug ts` packet lines and
//! `showinfo` frame lines stand in for `-show_packets` and `-show_frames`.
//!
//! [`Info::to_json`] gives what `ffprobe -show_format -show_streams -of
//! json` gave (the fields Edit reads, with ffprobe's types and spellings),
//! so the server's readers didn't change. Times are ffprobe's printed
//! values (six decimals) parsed back, so sums and comparisons of them come
//! out to the same bits.

mod codec;
mod ffmpeg;
mod mp4;

use std::path::Path;
use std::time::Duration;

use serde_json::{json, Map, Value};

/// What a stream carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Video,
    Audio,
    Data,
    Subtitle,
    Attachment,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Video => "video",
            Kind::Audio => "audio",
            Kind::Data => "data",
            Kind::Subtitle => "subtitle",
            Kind::Attachment => "attachment",
        }
    }
}

/// A rational as FFmpeg keeps one (`0/0` when unknown, as ffprobe prints).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ratio {
    pub num: i64,
    pub den: i64,
}

impl Ratio {
    /// The value, when both parts are positive.
    pub fn value(self) -> Option<f64> {
        (self.num > 0 && self.den > 0).then_some(self.num as f64 / self.den as f64)
    }
}

/// One stream, with ffprobe's fields (`None` where ffprobe has none).
#[derive(Clone, Debug, PartialEq)]
pub struct Stream {
    pub index: usize,
    pub kind: Kind,
    pub codec: Option<String>,
    pub profile: Option<String>,
    pub level: Option<i64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub sar: Option<Ratio>,
    pub pix_fmt: Option<String>,
    pub color_range: Option<String>,
    pub color_space: Option<String>,
    pub color_transfer: Option<String>,
    pub color_primaries: Option<String>,
    pub r_frame_rate: Ratio,
    pub avg_frame_rate: Ratio,
    pub time_base: Ratio,
    pub start_pts: Option<i64>,
    pub start_time: Option<f64>,
    pub duration_ts: Option<i64>,
    pub duration: Option<f64>,
    pub bit_rate: Option<i64>,
    pub nb_frames: Option<i64>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u32>,
    pub channel_layout: Option<String>,
    pub default: bool,
    pub attached_pic: bool,
    /// Its metadata (`encoder`, `language`, Matroska's `NUMBER_OF_FRAMES`…).
    pub tags: Vec<(String, String)>,
    /// Its display matrix's rotation (degrees, as ffprobe's integer).
    pub rotation: Option<i64>,
}

impl Stream {
    pub(crate) fn new(index: usize, kind: Kind, time_base: Ratio) -> Stream {
        Stream {
            index,
            kind,
            codec: None,
            profile: None,
            level: None,
            width: None,
            height: None,
            sar: None,
            pix_fmt: None,
            color_range: None,
            color_space: None,
            color_transfer: None,
            color_primaries: None,
            r_frame_rate: Ratio::default(),
            avg_frame_rate: Ratio::default(),
            time_base,
            start_pts: None,
            start_time: None,
            duration_ts: None,
            duration: None,
            bit_rate: None,
            nb_frames: None,
            sample_rate: None,
            channels: None,
            channel_layout: None,
            default: false,
            attached_pic: false,
            tags: Vec::new(),
            rotation: None,
        }
    }

    /// The times in seconds from those in its time base, as ffprobe prints them.
    pub(crate) fn settle_times(&mut self) {
        let tb = self.time_base;
        let seconds = |ts: i64| six(ts as f64 * (tb.num as f64 / tb.den as f64));
        if tb.den > 0 {
            self.start_time = self.start_pts.map(seconds);
            self.duration = self.duration_ts.map(seconds);
        }
    }

    /// A tag's value, its key matched as ffprobe's `stream_tags=` matches it.
    pub fn tag(&self, key: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.as_str())
    }

    /// ffprobe's JSON for it.
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("index".into(), json!(self.index));
        if let Some(codec) = &self.codec {
            out.insert("codec_name".into(), json!(codec));
        }
        if let Some(profile) = &self.profile {
            out.insert("profile".into(), json!(profile));
        }
        out.insert("codec_type".into(), json!(self.kind.name()));
        if self.kind == Kind::Video {
            if let (Some(width), Some(height)) = (self.width, self.height) {
                out.insert("width".into(), json!(width));
                out.insert("height".into(), json!(height));
                if let Some(sar) = self.sar.filter(|sar| sar.num > 0) {
                    out.insert(
                        "sample_aspect_ratio".into(),
                        json!(format!("{}:{}", sar.num, sar.den)),
                    );
                    let (num, den) = codec::reduce(
                        i64::from(width) * sar.num,
                        i64::from(height) * sar.den,
                        1024 * 1024,
                    );
                    out.insert("display_aspect_ratio".into(), json!(format!("{num}:{den}")));
                }
            }
            if let Some(pix_fmt) = &self.pix_fmt {
                out.insert("pix_fmt".into(), json!(pix_fmt));
            }
            // -99: FFmpeg's unknown level, as ffprobe prints it.
            out.insert("level".into(), json!(self.level.unwrap_or(-99)));
            for (key, value) in [
                ("color_range", &self.color_range),
                ("color_space", &self.color_space),
                ("color_transfer", &self.color_transfer),
                ("color_primaries", &self.color_primaries),
            ] {
                if let Some(value) = value {
                    out.insert(key.into(), json!(value));
                }
            }
        }
        if self.kind == Kind::Audio {
            if let Some(rate) = self.sample_rate {
                out.insert("sample_rate".into(), json!(rate.to_string()));
            }
            if let Some(channels) = self.channels {
                out.insert("channels".into(), json!(channels));
            }
            if let Some(layout) = &self.channel_layout {
                out.insert("channel_layout".into(), json!(layout));
            }
        }
        let ratio = |ratio: Ratio| json!(format!("{}/{}", ratio.num, ratio.den));
        out.insert("r_frame_rate".into(), ratio(self.r_frame_rate));
        out.insert("avg_frame_rate".into(), ratio(self.avg_frame_rate));
        out.insert("time_base".into(), ratio(self.time_base));
        if let Some(pts) = self.start_pts {
            out.insert("start_pts".into(), json!(pts));
        }
        if let Some(time) = self.start_time {
            out.insert("start_time".into(), json!(format!("{time:.6}")));
        }
        if let Some(ts) = self.duration_ts {
            out.insert("duration_ts".into(), json!(ts));
        }
        if let Some(duration) = self.duration {
            out.insert("duration".into(), json!(format!("{duration:.6}")));
        }
        if let Some(rate) = self.bit_rate.filter(|&rate| rate > 0) {
            out.insert("bit_rate".into(), json!(rate.to_string()));
        }
        if let Some(frames) = self.nb_frames.filter(|&frames| frames != 0) {
            out.insert("nb_frames".into(), json!(frames.to_string()));
        }
        out.insert(
            "disposition".into(),
            json!({ "default": u8::from(self.default), "attached_pic": u8::from(self.attached_pic) }),
        );
        if !self.tags.is_empty() {
            let tags: Map<String, Value> = self
                .tags
                .iter()
                .map(|(key, value)| (key.clone(), json!(value)))
                .collect();
            out.insert("tags".into(), Value::Object(tags));
        }
        if let Some(rotation) = self.rotation {
            out.insert(
                "side_data_list".into(),
                json!([{ "side_data_type": "Display Matrix", "rotation": rotation }]),
            );
        }
        Value::Object(out)
    }
}

/// The container's own fields.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Format {
    pub name: String,
    pub start_time: Option<f64>,
    pub duration: Option<f64>,
    pub size: Option<u64>,
    pub bit_rate: Option<i64>,
    pub tags: Vec<(String, String)>,
}

/// What a file holds.
#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    pub format: Format,
    pub streams: Vec<Stream>,
    /// Read here (not by FFmpeg).
    pub native: bool,
}

impl Info {
    /// The first stream of `kind` that's footage (not a cover picture).
    pub fn first(&self, kind: Kind) -> Option<&Stream> {
        self.streams
            .iter()
            .find(|stream| stream.kind == kind && !stream.attached_pic)
    }

    /// The stream ffprobe's `-select_streams` `select` picks first.
    pub fn selected(&self, select: &str) -> Option<&Stream> {
        let (kind, nth) = parse_select(select)?;
        self.streams
            .iter()
            .filter(|stream| kind.is_none_or(|kind| stream.kind == kind))
            .nth(nth.unwrap_or(0))
    }

    /// `ffprobe -show_format -show_streams -of json` of `path`.
    pub fn to_json(&self, path: &str) -> Value {
        let mut format = Map::new();
        format.insert("filename".into(), json!(path));
        format.insert("nb_streams".into(), json!(self.streams.len()));
        format.insert("format_name".into(), json!(self.format.name));
        if let Some(start) = self.format.start_time {
            format.insert("start_time".into(), json!(format!("{start:.6}")));
        }
        if let Some(duration) = self.format.duration {
            format.insert("duration".into(), json!(format!("{duration:.6}")));
        }
        if let Some(size) = self.format.size {
            format.insert("size".into(), json!(size.to_string()));
        }
        if let Some(rate) = self.format.bit_rate.filter(|&rate| rate > 0) {
            format.insert("bit_rate".into(), json!(rate.to_string()));
        }
        if !self.format.tags.is_empty() {
            let tags: Map<String, Value> = self
                .format
                .tags
                .iter()
                .map(|(key, value)| (key.clone(), json!(value)))
                .collect();
            format.insert("tags".into(), Value::Object(tags));
        }
        json!({
            "streams": self.streams.iter().map(Stream::to_json).collect::<Vec<_>>(),
            "format": format,
        })
    }
}

/// One packet as ffprobe's `-show_packets` shows it (times in seconds).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Packet {
    pub stream: usize,
    pub pts: Option<f64>,
    pub dts: Option<f64>,
    pub duration: Option<f64>,
    pub key: bool,
    pub discard: bool,
}

/// Which keyframes [`keyframes`] reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Span {
    /// Those within this many seconds of the first picture (`%+N`).
    First(f64),
    /// From the last at or before `from` through `until` (`from%until`).
    Between(f64, f64),
}

/// `x` as ffprobe prints it (`%f`), read back.
pub(crate) fn six(x: f64) -> f64 {
    format!("{x:.6}").parse().unwrap_or(x)
}

/// `-select_streams`' `v`, `a`, `v:0`, `a:1`, `0`…: the kind, and which of
/// them (`None`: all).
pub(crate) fn parse_select(select: &str) -> Option<(Option<Kind>, Option<usize>)> {
    let (kind, nth) = match select.split_once(':') {
        Some((kind, nth)) => (kind, Some(nth.parse().ok()?)),
        None => match select.parse::<usize>() {
            Ok(index) => return Some((None, Some(index))),
            Err(_) => (select, None),
        },
    };
    let kind = match kind {
        "v" => Kind::Video,
        "a" => Kind::Audio,
        "d" => Kind::Data,
        "s" => Kind::Subtitle,
        "t" => Kind::Attachment,
        _ => return None,
    };
    Some((Some(kind), nth))
}

/// av_rescale_q(ts, tb, 1/1000000) rounding to nearest.
fn microseconds(ts: i64, tb: Ratio) -> i64 {
    let product = i128::from(ts) * i128::from(tb.num) * 1_000_000;
    let den = i128::from(tb.den);
    let half = den / 2;
    let value = if product >= 0 {
        (product + half) / den
    } else {
        -((-product + half) / den)
    };
    value.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

/// The container's start, length and bit rate from its streams', as
/// libavformat's update_stream_timings makes them (data and subtitle
/// streams only count when within a second of the rest).
pub(crate) fn format_timings(name: &str, streams: &[Stream], size: Option<u64>) -> Format {
    let (mut start, mut start_text) = (i64::MAX, i64::MAX);
    let (mut end, mut end_text) = (i64::MIN, i64::MIN);
    let (mut duration, mut duration_text) = (i64::MIN, i64::MIN);
    for stream in streams {
        let text = matches!(stream.kind, Kind::Subtitle | Kind::Data);
        let tb = stream.time_base;
        if tb.den == 0 {
            continue;
        }
        if let Some(pts) = stream.start_pts {
            let start1 = microseconds(pts, tb);
            if text {
                start_text = start_text.min(start1);
            } else {
                start = start.min(start1);
            }
            if let Some(length) = stream.duration_ts {
                let end1 = microseconds(length, tb);
                let fits = if end1 > 0 {
                    start1 <= i64::MAX - end1
                } else {
                    start1 >= i64::MIN - end1
                };
                if fits {
                    if text {
                        end_text = end_text.max(end1 + start1);
                    } else {
                        end = end.max(end1 + start1);
                    }
                }
            }
        }
        if let Some(length) = stream.duration_ts {
            let duration1 = microseconds(length, tb);
            if text {
                duration_text = duration_text.max(duration1);
            } else {
                duration = duration.max(duration1);
            }
        }
    }
    const SECOND: u64 = 1_000_000;
    if start == i64::MAX
        || (start > start_text && (start as u64).wrapping_sub(start_text as u64) < SECOND)
    {
        start = start_text;
    }
    if end == i64::MIN || (end < end_text && (end_text as u64).wrapping_sub(end as u64) < SECOND) {
        end = end_text;
    }
    if duration == i64::MIN
        || (duration < duration_text
            && (duration_text as u64).wrapping_sub(duration as u64) < SECOND)
    {
        duration = duration_text;
    }
    let mut format = Format {
        name: name.to_owned(),
        size,
        ..Format::default()
    };
    if start != i64::MAX {
        format.start_time = Some(six(start as f64 / 1e6));
        if end != i64::MIN
            && end >= start
            && (end as u64).wrapping_sub(start as u64) <= i64::MAX as u64
        {
            duration = duration.max(end - start);
        }
    }
    if duration != i64::MIN && duration > 0 {
        format.duration = Some(six(duration as f64 / 1e6));
        if let Some(size) = size.filter(|&size| size > 0) {
            let rate = size as f64 * 8.0 * 1e6 / duration as f64;
            if rate >= 0.0 && rate <= i64::MAX as f64 {
                format.bit_rate = Some(rate as i64);
            }
        }
    }
    format
}

/// How long one look at a file may take before it's given up on (a URL that
/// stopped answering, a disk that's gone): the reads here are of headers,
/// or a file's packets at disk speed.
pub const PROBE_LIMIT: Duration = Duration::from_secs(120);

/// What `path` (a file or an http(s) URL) holds.
pub fn info(path: &Path) -> Result<Info, String> {
    info_within(path, PROBE_LIMIT)
}

/// `info`, given up on past `limit` (FFmpeg's reading: an MP4 or MOV here
/// takes about a millisecond).
pub fn info_within(path: &Path, limit: Duration) -> Result<Info, String> {
    match native(path) {
        Some(Ok(movie)) => Ok(movie.info()),
        _ => ffmpeg::info(path, limit),
    }
}

/// Read an export's first picture track without reading any media payload.
fn picture_index(path: &Path) -> Result<mp4::Movie, String> {
    crate::util::check_cancel()?;
    if crate::util::is_url(path) || !mp4::looks_like(path) {
        return Err("not an MP4 or MOV on disk".to_owned());
    }
    mp4::Movie::picture_index(path)
}

/// The first picture track's indexed frame count.
pub(crate) fn indexed_picture_count(path: &Path) -> Result<i64, String> {
    let count = picture_index(path)?.count("v:0").filter(|&count| count > 0);
    count
        .map(|count| count as i64)
        .ok_or("it has no picture".to_owned())
}

/// Presentation and decode times and the sync-sample flags of the video index.
pub(crate) fn with_indexed_picture<T>(
    path: &Path,
    read: impl FnOnce(&mut dyn Iterator<Item = Packet>) -> Result<T, String>,
) -> Result<T, String> {
    let movie = picture_index(path)?;
    let mut packets = movie.indexed_packets("v:0").ok_or("it has no picture")?;
    read(&mut packets)
}

/// The MP4 or MOV at `path`, read here; `None` when it's not one (or a URL),
/// `Some(Err)` with why FFmpeg should read it instead.
fn native(path: &Path) -> Option<Result<mp4::Movie, String>> {
    if crate::util::cancelled() || crate::util::is_url(path) || !mp4::looks_like(path) {
        return None;
    }
    Some(mp4::Movie::open(path))
}

/// Why `path` isn't read here (`None`: it is). For tests and the log.
pub fn not_native(path: &Path) -> Option<String> {
    match native(path) {
        Some(Ok(_)) => None,
        Some(Err(why)) => Some(why),
        None => Some("not an MP4 or MOV on disk".to_owned()),
    }
}

/// The first packet of `select` (`v:0`, `a:0`…), as ffprobe reads it
/// (`-read_intervals %+#1`): its times only, its key flag may not be the parser's.
pub fn first_packet(path: &Path, select: &str) -> Result<Option<Packet>, String> {
    if let Some(Ok(movie)) = native(path) {
        if let Some(first) = movie.first_packet(select) {
            return Ok(first);
        }
    }
    ffmpeg::first_packet(path, select, PROBE_LIMIT)
}

/// Where the last packet of `select` ends (pts + duration, the most of any
/// read), reading to the end of what the file holds; `from` (seconds) starts
/// there when reading packet by packet. `None`: no packet.
pub fn packets_end(
    path: &Path,
    select: &str,
    from: Option<f64>,
    limit: Duration,
) -> Result<Option<f64>, String> {
    if let Some(Ok(movie)) = native(path) {
        if let Some(end) = movie.packets_end(select) {
            return Ok(end);
        }
    }
    let packets = ffmpeg::packets(path, select, from, limit)?;
    Ok(packets
        .iter()
        .filter_map(|packet| Some(packet.pts? + packet.duration?))
        .reduce(f64::max))
}

/// The packets of `select` there are to read (`-count_packets`).
pub fn count_packets(path: &Path, select: &str, limit: Duration) -> Result<u64, String> {
    if let Some(Ok(movie)) = native(path) {
        if let Some(count) = movie.count(select) {
            return Ok(count);
        }
    }
    Ok(ffmpeg::packets(path, select, None, limit)?.len() as u64)
}

/// The packets of the first picture stream an FFmpeg concat list joins.
pub fn count_listed(list: &Path, limit: Duration) -> Result<u64, String> {
    ffmpeg::count_listed(list, limit)
}

/// Every packet of `select`, as `-show_packets` lists them (key flags as
/// the parser sets them, so always read by FFmpeg).
pub fn packets(path: &Path, select: &str, limit: Duration) -> Result<Vec<Packet>, String> {
    ffmpeg::packets(path, select, None, limit)
}

/// The keyframes of the first picture stream shown in `span` (seconds):
/// their presentation times, or FFmpeg's best guess at one where a picture
/// has none (`best_effort`; without it such a picture is left out, as
/// ffprobe's `pts_time` gives it as N/A).
pub fn keyframes(
    path: &Path,
    span: Span,
    best_effort: bool,
    limit: Duration,
) -> Result<Vec<f64>, String> {
    ffmpeg::keyframes(path, span, best_effort, limit)
}

/// The codec setup (`extradata`: an H.264 or HEVC stream's parameter sets)
/// of the first picture stream: pieces joined without re-encoding must all
/// have the same. `None`: no picture.
pub fn picture_setup(path: &Path) -> Result<Option<Vec<u8>>, String> {
    if let Some(Ok(movie)) = native(path) {
        if let Some(setup) = movie.extradata("v:0") {
            return Ok(Some(setup));
        }
    }
    ffmpeg::picture_setup(path, PROBE_LIMIT)
}

/// CRC-32 (IEEE), as ffprobe's `-show_data_hash CRC32` writes it.
pub fn crc32_text(data: &[u8]) -> String {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    format!("CRC32:{:08x}", !crc)
}

#[cfg(test)]
mod tests;
