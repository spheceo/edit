//! What media holds, as the server asked ffprobe before Edit stopped
//! shipping it (`edit_engine::probe`: MP4/MOV read from their boxes here,
//! everything else by FFmpeg). Each runs on the addon's pool; a read that
//! takes past its limit (`limitMs`, else two minutes) fails.

use std::path::Path;
use std::time::Duration;

use edit_engine::probe::{self, Packet, Span};
use napi::bindgen_prelude::Buffer;
use napi_derive::napi;

fn limit(ms: Option<f64>) -> Duration {
    ms.filter(|ms| ms.is_finite() && *ms > 0.0)
        .map_or(probe::PROBE_LIMIT, |ms| Duration::from_millis(ms as u64))
}

/// What `path` (a file or an http(s) URL) holds: `ffprobe -show_format
/// -show_streams -of json`'s answer, its fields as ffprobe gave them.
#[napi(ts_return_type = "Promise<ProbeInfo>")]
pub async fn probe_info(path: String, limit_ms: Option<f64>) -> napi::Result<serde_json::Value> {
    crate::blocking("reading the media", move || {
        Ok(probe::info_within(Path::new(&path), limit(limit_ms))?.to_json(&path))
    })
    .await
}

/// One packet (`-show_packets`): its times in seconds.
#[napi(object)]
pub struct ProbePacket {
    pub stream: u32,
    pub pts: Option<f64>,
    pub dts: Option<f64>,
    pub duration: Option<f64>,
    pub key: bool,
    pub discard: bool,
}

impl From<Packet> for ProbePacket {
    fn from(packet: Packet) -> Self {
        ProbePacket {
            stream: packet.stream as u32,
            pts: packet.pts,
            dts: packet.dts,
            duration: packet.duration,
            key: packet.key,
            discard: packet.discard,
        }
    }
}

/// The first packet of `select` (`v:0`, `a:0`…), its times (`%+#1`).
#[napi]
pub async fn probe_first_packet(path: String, select: String) -> napi::Result<Option<ProbePacket>> {
    crate::blocking("reading the first packet", move || {
        Ok(probe::first_packet(Path::new(&path), &select)?.map(ProbePacket::from))
    })
    .await
}

/// Every packet of `select`, in the order they're read.
#[napi]
pub async fn probe_packets(
    path: String,
    select: String,
    limit_ms: Option<f64>,
) -> napi::Result<Vec<ProbePacket>> {
    crate::blocking("reading packets", move || {
        Ok(probe::packets(Path::new(&path), &select, limit(limit_ms))?
            .into_iter()
            .map(ProbePacket::from)
            .collect())
    })
    .await
}

/// Where the last packet of `select` the file holds ends (seconds), null
/// with none; `from` (seconds) is where a packet-by-packet read starts.
#[napi]
pub async fn probe_packets_end(
    path: String,
    select: String,
    from: Option<f64>,
    limit_ms: Option<f64>,
) -> napi::Result<Option<f64>> {
    crate::blocking("reading where the packets end", move || {
        probe::packets_end(Path::new(&path), &select, from, limit(limit_ms))
    })
    .await
}

/// How many packets of `select` there are to read (`-count_packets`).
#[napi]
pub async fn probe_count_packets(
    path: String,
    select: String,
    limit_ms: Option<f64>,
) -> napi::Result<i64> {
    crate::blocking("counting packets", move || {
        Ok(probe::count_packets(Path::new(&path), &select, limit(limit_ms))? as i64)
    })
    .await
}

/// Which keyframes `probeKeyframes` reads: those within `first` seconds of
/// the first picture, or from the last at or before `from` through `until`.
#[napi(object)]
pub struct KeyframeSpan {
    pub first: Option<f64>,
    pub from: Option<f64>,
    pub until: Option<f64>,
}

/// The first picture stream's keyframes in `span` (seconds): their
/// presentation times, or with `bestEffort` FFmpeg's guess for a picture
/// that has none (left out otherwise, as ffprobe's `pts_time` N/A).
#[napi]
pub async fn probe_keyframes(
    path: String,
    span: KeyframeSpan,
    best_effort: bool,
    limit_ms: Option<f64>,
) -> napi::Result<Vec<f64>> {
    let span = match span {
        KeyframeSpan {
            first: Some(first), ..
        } => Span::First(first),
        KeyframeSpan {
            from: Some(from),
            until: Some(until),
            ..
        } => Span::Between(from, until),
        _ => {
            return Err(napi::Error::from_reason(
                "a keyframe span is `first`, or `from` and `until`",
            ))
        }
    };
    crate::blocking("reading keyframes", move || {
        probe::keyframes(Path::new(&path), span, best_effort, limit(limit_ms))
    })
    .await
}

/// The first picture stream's codec setup (its parameter sets), null when
/// there's no picture: pieces joined without re-encoding have the same.
#[napi]
pub async fn probe_setup(path: String) -> napi::Result<Option<Buffer>> {
    let setup = crate::blocking("reading the picture's setup", move || {
        probe::picture_setup(Path::new(&path))
    })
    .await?;
    Ok(setup.map(Buffer::from))
}
