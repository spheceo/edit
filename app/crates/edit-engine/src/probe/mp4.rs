//! An MP4 or MOV read from its own boxes, by libavformat's mov.c (FFmpeg
//! 9.0) rules, so what it says is what ffprobe says of it: the sample tables
//! become FFmpeg's index (`mov_build_index`), edit lists are applied as
//! `mov_fix_index` applies them (a track's start, its length, which samples
//! are discarded), the frame rate is guessed as `ff_rfps_calculate` guesses
//! it, and the codec's own setup (an H.264 or HEVC SPS, an AAC config, an MP3
//! frame) says what its decoder would. Nothing is decoded and nothing runs:
//! the boxes before the footage and the `moov` are all that's read.
//!
//! Whatever these rules don't cover exactly (fragments, several sample
//! descriptions, a cover picture, gapless tags, chapters, codecs not listed
//! below, interlacing…) is `Unsure`, and the file is read by FFmpeg instead.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use super::codec::{self, Picture};
use super::{Info, Kind, Packet, Ratio, Stream};

/// Why a file was left to FFmpeg (tests and the log say).
pub(super) type Unsure = String;

const KEYFRAME: u8 = 1;
const DISCARD: u8 = 2;
/// A `moov` past this is no file of ours: FFmpeg reads it.
const MOST_MOOV: u64 = 512 * 1024 * 1024;
const NOPTS: i64 = i64::MIN;
const MAX_STD_TIMEBASES: usize = 30 * 12 + 30 + 3 + 6;
const ISML_MANIFEST: [u8; 16] = [
    0xa5, 0xd4, 0x0b, 0x30, 0xe8, 0x14, 0x11, 0xdd, 0xba, 0x2f, 0x08, 0x00, 0x20, 0x0c, 0x9a, 0x66,
];

#[derive(Clone, Copy, Debug)]
struct Entry {
    pos: u64,
    timestamp: i64,
    size: u32,
    flags: u8,
}

#[derive(Clone, Copy, Debug, Default)]
struct Tts {
    count: i64,
    offset: i64,
    duration: i64,
}

#[derive(Clone, Copy, Debug)]
struct Elst {
    duration: i64,
    time: i64,
}

/// What a track's sample description says it holds.
#[derive(Clone, Debug, PartialEq)]
enum Codec {
    H264,
    Hevc,
    Aac,
    Mp3,
    Pcm(&'static str, u32),
    /// A timecode, metadata or other data track (no codec of FFmpeg's).
    Data,
}

/// One `trak` as read, then as FFmpeg makes a stream of it.
#[derive(Debug)]
struct Track {
    kind: Kind,
    codec: Codec,
    enabled: bool,
    matrix: Option<[i32; 9]>,
    tkhd_width: u32,
    tkhd_height: u32,
    time_scale: i64,
    /// `st->duration` as it's narrowed (mdhd, then stts, then the edit list).
    duration: i64,
    format: [u8; 4],
    width: u32,
    height: u32,
    encoder: Option<String>,
    extradata: Vec<u8>,
    nal_length: usize,
    h_spacing: i64,
    v_spacing: i64,
    colr: Option<Colr>,
    audio_channels: u32,
    audio_rate: u32,
    audio_bits: u32,
    little_endian: bool,
    pcm_flags: Option<u32>,
    chan: Option<u32>,
    samples_per_frame: u32,
    bytes_per_frame: u32,
    stts: Vec<(u32, u32)>,
    ctts: Vec<(i32, i32)>,
    has_stss: bool,
    keyframes: Vec<u32>,
    stsc: Vec<(u32, u32, u32)>,
    stsz_sample_size: u32,
    sample_size: u32,
    sample_count: u32,
    sizes: Vec<u32>,
    chunks: Vec<u64>,
    elst: Vec<Elst>,
    // Made from the above.
    dts_shift: i64,
    duration_for_fps: i64,
    nb_frames_for_fps: i64,
    nb_frames: i64,
    entries: Vec<Entry>,
    tts: Vec<Tts>,
    ctts_present: bool,
    stts_present: bool,
    start_time: i64,
    bit_rate: i64,
    rfps: Rfps,
    r_frame_rate: (i64, i64),
    avg_frame_rate: (i64, i64),
    sar: (i64, i64),
    picture: Option<Picture>,
    mp3_parsed: bool,
}

#[derive(Clone, Copy, Debug)]
struct Colr {
    primaries: u32,
    transfer: u32,
    matrix: u32,
    full_range: Option<bool>,
}

/// `FFStream.info`'s frame-rate statistics (ff_rfps_add_frame).
#[derive(Debug)]
struct Rfps {
    last_dts: i64,
    duration_count: i64,
    duration_sum: i64,
    duration_gcd: i64,
    error: Vec<[[f64; 2]; 2]>,
}

impl Default for Rfps {
    fn default() -> Self {
        Self {
            last_dts: NOPTS,
            duration_count: 0,
            duration_sum: 0,
            duration_gcd: 0,
            error: vec![[[0.0; 2]; 2]; MAX_STD_TIMEBASES],
        }
    }
}

/// An MP4 or MOV as FFmpeg would open it.
pub(super) struct Movie {
    size: u64,
    tracks: Vec<Track>,
}

/// Whether a file starts like an MP4 or MOV (its first box's type).
pub(super) fn looks_like(path: &Path) -> bool {
    let mut head = [0u8; 8];
    path.is_file()
        && File::open(path)
            .and_then(|mut file| file.read_exact(&mut head))
            .is_ok()
        && matches!(
            &head[4..8],
            b"ftyp" | b"moov" | b"mdat" | b"free" | b"wide" | b"skip" | b"pnot"
        )
}

fn be16(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_be_bytes(
        data.get(at..at + 2)?.try_into().ok()?,
    )))
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn be64(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(data.get(at..at + 8)?.try_into().ok()?))
}

/// Boxes, each (type, body).
type Boxes<'a> = Vec<([u8; 4], &'a [u8])>;

/// The boxes in `data`, each (type, body); malformed is unsure.
fn boxes(data: &[u8]) -> Result<Boxes<'_>, Unsure> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + 8 <= data.len() {
        let size = be32(data, at).ok_or("short box")? as u64;
        let kind: [u8; 4] = data
            .get(at + 4..at + 8)
            .and_then(|kind| kind.try_into().ok())
            .ok_or("short box")?;
        let (header, size) = match size {
            1 => (16, be64(data, at + 8).ok_or("short box")?),
            0 => (8, (data.len() - at) as u64),
            size => (8, size),
        };
        if size < header as u64 || at as u64 + size > data.len() as u64 {
            return Err(format!("a {} box runs past its parent", show(kind)));
        }
        out.push((
            kind,
            data.get(at + header..at + size as usize)
                .ok_or("short box")?,
        ));
        at += size as usize;
    }
    Ok(out)
}

fn show(kind: [u8; 4]) -> String {
    kind.iter()
        .map(|&byte| {
            if byte.is_ascii_graphic() {
                byte as char
            } else {
                '?'
            }
        })
        .collect()
}

/// av_rescale(a, b, c) rounding to nearest, halves away from zero.
fn rescale(a: i64, b: i64, c: i64) -> i64 {
    if c == 0 {
        return i64::MIN;
    }
    let product = i128::from(a) * i128::from(b);
    let c = i128::from(c);
    let half = c / 2;
    let value = if product >= 0 {
        (product + half) / c
    } else {
        -((-product + half) / c)
    };
    value.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

impl Movie {
    pub(super) fn open(path: &Path) -> Result<Movie, Unsure> {
        Self::open_tracks(path, false)
    }

    /// The first video track's sample table, including its edit list. Chapters
    /// and other tracks need no demuxing to read an export's picture index.
    pub(super) fn picture_index(path: &Path) -> Result<Movie, Unsure> {
        Self::open_tracks(path, true)
    }

    fn open_tracks(path: &Path, picture_only: bool) -> Result<Movie, Unsure> {
        crate::util::check_cancel()?;
        let mut file = File::open(path).map_err(|error| error.to_string())?;
        let size = file.metadata().map_err(|error| error.to_string())?.len();
        let mut at = 0u64;
        let mut moov: Option<Vec<u8>> = None;
        let mut isom = false;
        let mut qt_brand = false;
        while at + 8 <= size {
            crate::util::check_cancel()?;
            let mut head = [0u8; 16];
            file.seek(SeekFrom::Start(at)).map_err(|e| e.to_string())?;
            let want = (size - at).min(16) as usize;
            file.read_exact(head.get_mut(..want).ok_or("a box header past the end")?)
                .map_err(|e| e.to_string())?;
            let mut box_size = u64::from(be32(&head, 0).unwrap_or(0));
            let kind: [u8; 4] = head
                .get(4..8)
                .and_then(|kind| kind.try_into().ok())
                .unwrap_or([0; 4]);
            let mut header = 8;
            if box_size == 1 {
                if want < 16 {
                    return Err("a box header past the end".into());
                }
                box_size = be64(&head, 8).unwrap_or(0);
                header = 16;
            } else if box_size == 0 {
                box_size = size - at;
            }
            // An upload cut short (or still arriving) with its index first:
            // FFmpeg reads what's there, and so do we (`packets` stops at the end).
            if &kind == b"mdat" && moov.is_some() && box_size >= header && at + box_size > size {
                break;
            }
            if box_size < header || at + box_size > size {
                return Err(format!("a {} box past the end of the file", show(kind)));
            }
            match &kind {
                b"ftyp" => {
                    let mut body = vec![0u8; (box_size - header).min(256) as usize];
                    file.seek(SeekFrom::Start(at + header))
                        .map_err(|e| e.to_string())?;
                    file.read_exact(&mut body).map_err(|e| e.to_string())?;
                    isom = body.get(0..4).is_some_and(|brand| brand != b"qt  ");
                    qt_brand = body.get(8..).is_some_and(|brands| {
                        brands
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .any(|brand| brand == b"qt  ")
                    });
                }
                b"moov" => {
                    if moov.is_some() {
                        return Err("two moov boxes".into());
                    }
                    if box_size > MOST_MOOV {
                        return Err("a moov past 512 MB".into());
                    }
                    let mut body = vec![0u8; (box_size - header) as usize];
                    file.seek(SeekFrom::Start(at + header))
                        .map_err(|e| e.to_string())?;
                    // A large index on external storage can take several reads.
                    for block in body.chunks_mut(256 * 1024) {
                        crate::util::check_cancel()?;
                        file.read_exact(block).map_err(|e| e.to_string())?;
                    }
                    moov = Some(body);
                }
                b"mdat" | b"free" | b"skip" | b"wide" | b"pnot" | b"junk" | b"PICT" => {}
                // XMP and the like; a Smooth Streaming manifest sets bit rates.
                b"uuid" => {
                    let mut id = [0u8; 16];
                    file.seek(SeekFrom::Start(at + header))
                        .map_err(|e| e.to_string())?;
                    file.read_exact(&mut id).map_err(|e| e.to_string())?;
                    if id == ISML_MANIFEST {
                        return Err("a Smooth Streaming manifest".into());
                    }
                }
                other => return Err(format!("a top-level {} box", show(*other))),
            }
            at += box_size;
        }
        let moov = moov.ok_or("no moov")?;
        let mut movie = Movie {
            size,
            tracks: Vec::new(),
        };
        let mut global_scale = 0i64;
        let mut movie_matrix = [[0i64; 3]; 3];
        for (kind, body) in boxes(&moov)? {
            match &kind {
                b"mvhd" => {
                    let version = *body.first().ok_or("short mvhd")?;
                    let at = if version == 1 { 20 } else { 12 };
                    global_scale = i64::from(be32(body, at).ok_or("short mvhd")?);
                    // Its timescale and duration, rate, volume, 10 reserved bytes.
                    let matrix_at = at + if version == 1 { 12 } else { 8 } + 4 + 2 + 10;
                    for (i, row) in movie_matrix.iter_mut().enumerate() {
                        for (j, cell) in row.iter_mut().enumerate() {
                            *cell = i64::from(
                                be32(body, matrix_at + (i * 3 + j) * 4).ok_or("short mvhd")? as i32,
                            );
                        }
                    }
                }
                b"trak" => {
                    if picture_only && (!movie.tracks.is_empty() || !has_video_handler(body)?) {
                        continue;
                    }
                    let track = read_trak(body, isom, qt_brand, &movie_matrix, picture_only)?;
                    movie.tracks.push(track);
                }
                b"udta" | b"meta" if !picture_only => check_metadata(body)?,
                b"mvex" => return Err("a fragmented file".into()),
                b"cmov" => return Err("a compressed moov".into()),
                b"uuid" => return Err("a uuid box in moov".into()),
                b"iods" | b"free" | b"skip" | b"wide" | b"ctab" | b"clip" | b"prfl" => {}
                _ => {}
            }
        }
        if movie.tracks.is_empty() {
            return Err("no tracks".into());
        }
        for track in &mut movie.tracks {
            finish_trak(track, global_scale)?;
        }
        if picture_only {
            return Ok(movie);
        }
        for track in &mut movie.tracks {
            crate::util::check_cancel()?;
            read_codec(&mut file, track)?;
        }
        // mov_read_header's last word on the frame rate (ff_rfps_calculate).
        for track in &mut movie.tracks {
            if track.kind == Kind::Video {
                rfps_calculate(track);
                if track.r_frame_rate.0 == 0 {
                    return Err("a frame rate only reading packets would find".into());
                }
            }
        }
        Ok(movie)
    }

    fn by_select(&self, select: &str) -> Option<usize> {
        let (kind, nth) = super::parse_select(select)?;
        self.tracks
            .iter()
            .enumerate()
            .filter(|(_, track)| kind.is_none_or(|kind| track.kind == kind))
            .nth(nth.unwrap_or(0))
            .map(|(index, _)| index)
            .filter(|_| {
                nth.is_some()
                    || self
                        .tracks
                        .iter()
                        .filter(|track| kind.is_none_or(|kind| track.kind == kind))
                        .count()
                        == 1
            })
    }

    /// The stream `select` names, if its packets are FFmpeg's as read here
    /// (an MP3 FFmpeg re-parses isn't).
    fn plain(&self, select: &str) -> Option<&Track> {
        let track = self.tracks.get(self.by_select(select)?)?;
        (!track.mp3_parsed && track.codec != Codec::Mp3).then_some(track)
    }

    /// The packets ffprobe reads of `select`, from the index: up to the first
    /// past the end of the file (an upload cut short keeps the index of the
    /// whole recording, and reading stops there). `None`: not read this way
    /// (`select` names several streams, or one FFmpeg re-parses).
    fn packets(&self, select: &str) -> Option<Vec<Packet>> {
        Some(self.indexed_packets(select)?.collect())
    }

    pub(super) fn indexed_packets(
        &self,
        select: &str,
    ) -> Option<impl Iterator<Item = Packet> + '_> {
        let index = self.by_select(select)?;
        let track = self.plain(select)?;
        let tb = 1.0 / track.time_scale as f64;
        let (mut tts_index, mut tts_sample) = (0usize, 0i64);
        Some(
            track
                .entries
                .iter()
                .take_while(|entry| entry.pos < self.size && !crate::util::cancelled())
                .enumerate()
                .map(move |(current, entry)| {
                    let dts = entry.timestamp;
                    let mut duration = 0i64;
                    let tts = track.tts.get(tts_index).copied();
                    if track.stts_present {
                        if let Some(tts) = tts {
                            duration = tts.duration;
                        }
                    }
                    let pts = match tts {
                        Some(tts) if track.ctts_present => dts + track.dts_shift + tts.offset,
                        _ => {
                            if duration == 0 {
                                let next = track
                                    .entries
                                    .get(current + 1)
                                    .map_or(track.duration, |next| next.timestamp);
                                if next >= dts {
                                    duration = next - dts;
                                }
                            }
                            dts
                        }
                    };
                    if let Some(tts) = tts {
                        tts_sample += 1;
                        if tts.count == tts_sample {
                            tts_index += 1;
                            tts_sample = 0;
                        }
                    }
                    Packet {
                        stream: index,
                        pts: Some(super::six(pts as f64 * tb)),
                        dts: Some(super::six(dts as f64 * tb)),
                        duration: Some(super::six(duration as f64 * tb)),
                        key: entry.flags & KEYFRAME != 0,
                        discard: entry.flags & DISCARD != 0,
                    }
                }),
        )
    }

    /// The first packet of `select` ffprobe reads (its times: its key flag
    /// can be the parser's, which isn't read here).
    pub(super) fn first_packet(&self, select: &str) -> Option<Option<Packet>> {
        Some(self.indexed_packets(select)?.next())
    }

    /// Where the last of `select`'s packets ends (pts + duration, the most of
    /// any), as ffprobe's packets say.
    pub(super) fn packets_end(&self, select: &str) -> Option<Option<f64>> {
        let packets = self.packets(select)?;
        Some(
            packets
                .iter()
                .filter_map(|packet| Some(packet.pts? + packet.duration?))
                .reduce(f64::max),
        )
    }

    /// How many of `select`'s packets ffprobe reads (`-count_packets`): those
    /// `packets` lists, up to the first past the end of the file.
    pub(super) fn count(&self, select: &str) -> Option<u64> {
        let track = self.plain(select)?;
        Some(
            track
                .entries
                .iter()
                .take_while(|entry| entry.pos < self.size)
                .count() as u64,
        )
    }

    /// The codec setup (`extradata`) of `select`'s stream.
    pub(super) fn extradata(&self, select: &str) -> Option<Vec<u8>> {
        Some(self.tracks.get(self.by_select(select)?)?.extradata.clone())
    }

    pub(super) fn info(&self) -> Info {
        let mut streams = Vec::with_capacity(self.tracks.len());
        for (index, track) in self.tracks.iter().enumerate() {
            streams.push(stream_of(index, track));
        }
        let format = super::format_timings("mov,mp4,m4a,3gp,3g2,mj2", &streams, Some(self.size));
        Info {
            format,
            streams,
            native: true,
        }
    }
}

/// Rejects metadata FFmpeg turns into streams or timing: a cover picture
/// (an attached-picture stream), iTunes gapless info (a start pad).
fn check_metadata(body: &[u8]) -> Result<(), Unsure> {
    for needle in [&b"covr"[..], b"iTunSMPB", b"quicktime.artwork", b"chpl"] {
        if body.windows(needle.len()).any(|window| window == needle) {
            return Err(format!(
                "{} in its metadata",
                String::from_utf8_lossy(needle)
            ));
        }
    }
    Ok(())
}

fn has_video_handler(track: &[u8]) -> Result<bool, Unsure> {
    for (kind, body) in boxes(track)? {
        if &kind == b"mdia" {
            return Ok(boxes(body)?
                .iter()
                .any(|(kind, body)| kind == b"hdlr" && body.get(8..12) == Some(b"vide")));
        }
    }
    Ok(false)
}

fn read_trak(
    body: &[u8],
    isom: bool,
    qt_brand: bool,
    movie_matrix: &[[i64; 3]; 3],
    picture_only: bool,
) -> Result<Track, Unsure> {
    let mut track = Track {
        kind: Kind::Data,
        codec: Codec::Data,
        enabled: false,
        matrix: None,
        tkhd_width: 0,
        tkhd_height: 0,
        time_scale: 0,
        duration: 0,
        format: [0; 4],
        width: 0,
        height: 0,
        encoder: None,
        extradata: Vec::new(),
        nal_length: 4,
        h_spacing: 0,
        v_spacing: 0,
        colr: None,
        audio_channels: 0,
        audio_rate: 0,
        audio_bits: 0,
        little_endian: false,
        pcm_flags: None,
        chan: None,
        samples_per_frame: 0,
        bytes_per_frame: 0,
        stts: Vec::new(),
        ctts: Vec::new(),
        has_stss: false,
        keyframes: Vec::new(),
        stsc: Vec::new(),
        stsz_sample_size: 0,
        sample_size: 0,
        sample_count: 0,
        sizes: Vec::new(),
        chunks: Vec::new(),
        elst: Vec::new(),
        dts_shift: 0,
        duration_for_fps: 0,
        nb_frames_for_fps: 0,
        nb_frames: 0,
        entries: Vec::new(),
        tts: Vec::new(),
        ctts_present: false,
        stts_present: false,
        start_time: NOPTS,
        bit_rate: 0,
        rfps: Rfps::default(),
        r_frame_rate: (0, 0),
        avg_frame_rate: (0, 0),
        sar: (0, 1),
        picture: None,
        mp3_parsed: false,
    };
    let mut handler = [0u8; 4];
    let mut stsd: Option<&[u8]> = None;
    let mut seen_tkhd = false;
    for (kind, body) in boxes(body)? {
        match &kind {
            b"tkhd" => {
                if seen_tkhd {
                    return Err("two tkhd".into());
                }
                seen_tkhd = true;
                read_tkhd(body, &mut track, movie_matrix)?;
            }
            b"mdia" => {
                for (kind, body) in boxes(body)? {
                    match &kind {
                        b"mdhd" => {
                            let version = *body.first().ok_or("short mdhd")?;
                            if version > 1 {
                                return Err("an mdhd version past 1".into());
                            }
                            let at = if version == 1 { 20 } else { 12 };
                            track.time_scale =
                                i64::from(be32(body, at).ok_or("short mdhd")? as i32);
                            if track.time_scale <= 0 {
                                track.time_scale = 1;
                            }
                            track.duration = if version == 1 {
                                let value = be64(body, at + 4).ok_or("short mdhd")?;
                                if value == u64::MAX {
                                    0
                                } else {
                                    value as i64
                                }
                            } else {
                                let value = be32(body, at + 4).ok_or("short mdhd")?;
                                if value == u32::MAX {
                                    0
                                } else {
                                    i64::from(value)
                                }
                            };
                        }
                        b"hdlr" => {
                            handler = body
                                .get(8..12)
                                .ok_or("short hdlr")?
                                .try_into()
                                .unwrap_or([0; 4]);
                            match &handler {
                                b"vide" => track.kind = Kind::Video,
                                b"soun" => track.kind = Kind::Audio,
                                b"subp" | b"clcp" => return Err("a subtitle track".into()),
                                b"m1a " => return Err("an MPEG-1 audio handler".into()),
                                _ => {}
                            }
                        }
                        b"minf" => {
                            for (kind, body) in boxes(body)? {
                                match &kind {
                                    b"dinf" => {
                                        for (kind, body) in boxes(body)? {
                                            if &kind == b"dref" {
                                                check_dref(body)?;
                                            }
                                        }
                                    }
                                    b"stbl" => {
                                        for (kind, body) in boxes(body)? {
                                            read_stbl_box(kind, body, &mut track, &mut stsd)?;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            b"edts" => {
                for (kind, body) in boxes(body)? {
                    if &kind == b"elst" {
                        read_elst(body, &mut track)?;
                    }
                }
            }
            b"tref" if !picture_only => {
                for (kind, _) in boxes(body)? {
                    if &kind == b"chap" {
                        return Err("a chapter track reference".into());
                    }
                }
            }
            b"udta" | b"meta" if !picture_only => check_metadata(body)?,
            _ => {}
        }
    }
    let _ = handler;
    let stsd = stsd.ok_or("no stsd")?;
    read_stsd(stsd, &mut track, isom, qt_brand)?;
    Ok(track)
}

fn read_tkhd(body: &[u8], track: &mut Track, movie: &[[i64; 3]; 3]) -> Result<(), Unsure> {
    let version = *body.first().ok_or("short tkhd")?;
    let flags = be32(body, 0).ok_or("short tkhd")? & 0xff_ffff;
    track.enabled = flags & 1 != 0;
    let base = if version == 1 {
        4 + 8 + 8 + 4 + 4 + 8
    } else {
        4 + 4 + 4 + 4 + 4 + 4
    };
    let matrix_at = base + 8 + 2 + 2 + 2 + 2;
    let mut display = [[0i64; 3]; 3];
    for (i, row) in display.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            *cell = i64::from(be32(body, matrix_at + (i * 3 + j) * 4).ok_or("short tkhd")? as i32);
        }
    }
    let width = be32(body, matrix_at + 36).ok_or("short tkhd")? as i32;
    let height = be32(body, matrix_at + 40).ok_or("short tkhd")? as i32;
    track.tkhd_width = (width >> 16).max(0) as u32;
    track.tkhd_height = (height >> 16).max(0) as u32;
    let mut result = [[0i64; 3]; 3];
    let shifts = [16, 16, 30];
    // display × movie, each term shifted and summed in 32 bits (mov.c's).
    for (row, display_row) in result.iter_mut().zip(&display) {
        for (j, cell) in row.iter_mut().enumerate() {
            for ((d, movie_row), shift) in display_row.iter().zip(movie).zip(shifts) {
                let m = movie_row.get(j).copied().unwrap_or(0);
                *cell = (*cell as i32).wrapping_add(((d * m) >> shift) as i32) as i64;
            }
        }
    }
    let identity = [[1i64 << 16, 0, 0], [0, 1 << 16, 0], [0, 0, 1 << 30]];
    if result != identity {
        let mut matrix = [0i32; 9];
        for (cell, value) in matrix.iter_mut().zip(result.as_flattened()) {
            *cell = *value as i32;
        }
        // A matrix that scales one axis more than the other makes an aspect
        // (av_d2q of a double): left to FFmpeg.
        let scale = |a: i32, b: i32| f64::from(a).hypot(f64::from(b));
        let (x, y) = (scale(matrix[0], matrix[3]), scale(matrix[1], matrix[4]));
        if width != 0
            && height != 0
            && x > 1.0
            && y > 1.0
            && x < f64::from(1 << 24)
            && y < f64::from(1 << 24)
            && ((x / y) - 1.0).abs() > 0.01
        {
            return Err("a display matrix with an aspect of its own".into());
        }
        track.matrix = Some(matrix);
    }
    Ok(())
}

/// A sample reference to another file (an alias): FFmpeg's to follow.
fn check_dref(body: &[u8]) -> Result<(), Unsure> {
    let entries = be32(body, 4).ok_or("short dref")?;
    let mut at = 8usize;
    for _ in 0..entries {
        let size = be32(body, at).ok_or("short dref")? as usize;
        let flags = be32(body, at + 8).ok_or("short dref")? & 0xff_ffff;
        if flags & 1 == 0 {
            return Err("its samples are in another file".into());
        }
        if size < 12 {
            return Err("short dref entry".into());
        }
        at += size;
    }
    Ok(())
}

fn read_stbl_box<'a>(
    kind: [u8; 4],
    body: &'a [u8],
    track: &mut Track,
    stsd: &mut Option<&'a [u8]>,
) -> Result<(), Unsure> {
    match &kind {
        b"stsd" => {
            if stsd.is_some() {
                return Err("two stsd".into());
            }
            *stsd = Some(body);
        }
        b"stts" => {
            if !track.stts.is_empty() {
                return Err("two stts".into());
            }
            let entries = be32(body, 4).ok_or("short stts")? as usize;
            if body.len() < 8 + entries * 8 {
                return Err("short stts".into());
            }
            track.stts = (0..entries)
                .map(|i| {
                    (
                        be32(body, 8 + i * 8).unwrap_or(0),
                        be32(body, 12 + i * 8).unwrap_or(0),
                    )
                })
                .collect();
        }
        b"ctts" => {
            let entries = be32(body, 4).ok_or("short ctts")? as usize;
            if body.len() < 8 + entries * 8 {
                return Err("short ctts".into());
            }
            track.ctts = (0..entries)
                .map(|i| {
                    (
                        be32(body, 8 + i * 8).unwrap_or(0) as i32,
                        be32(body, 12 + i * 8).unwrap_or(0) as i32,
                    )
                })
                .collect();
        }
        b"stss" => {
            let entries = be32(body, 4).ok_or("short stss")? as usize;
            if body.len() < 8 + entries * 4 {
                return Err("short stss".into());
            }
            track.has_stss = true;
            track.keyframes = (0..entries)
                .map(|i| be32(body, 8 + i * 4).unwrap_or(0))
                .collect();
        }
        b"stsc" => {
            let entries = be32(body, 4).ok_or("short stsc")? as usize;
            if body.len() < 8 + entries * 12 {
                return Err("short stsc".into());
            }
            track.stsc = (0..entries)
                .map(|i| {
                    (
                        be32(body, 8 + i * 12).unwrap_or(0),
                        be32(body, 12 + i * 12).unwrap_or(0),
                        be32(body, 16 + i * 12).unwrap_or(0),
                    )
                })
                .collect();
            for (i, entry) in track.stsc.iter().enumerate() {
                let next = track.stsc.get(i + 1);
                if entry.0 == 0 || next.is_some_and(|next| next.0 <= entry.0) || entry.1 == 0 {
                    return Err("an stsc FFmpeg would mend".into());
                }
            }
        }
        b"stsz" => {
            let size = be32(body, 4).ok_or("short stsz")?;
            let count = be32(body, 8).ok_or("short stsz")?;
            if track.sample_size == 0 {
                track.sample_size = size;
            }
            track.stsz_sample_size = size;
            track.sample_count = count;
            if size == 0 {
                if body.len() < 12 + count as usize * 4 {
                    return Err("short stsz".into());
                }
                track.sizes = (0..count as usize)
                    .map(|i| be32(body, 12 + i * 4).unwrap_or(0))
                    .collect();
            }
        }
        b"stco" => {
            let entries = be32(body, 4).ok_or("short stco")? as usize;
            if body.len() < 8 + entries * 4 {
                return Err("short stco".into());
            }
            track.chunks = (0..entries)
                .map(|i| u64::from(be32(body, 8 + i * 4).unwrap_or(0)))
                .collect();
        }
        b"co64" => {
            let entries = be32(body, 4).ok_or("short co64")? as usize;
            if body.len() < 8 + entries * 8 {
                return Err("short co64".into());
            }
            track.chunks = (0..entries)
                .map(|i| be64(body, 8 + i * 8).unwrap_or(0))
                .collect();
        }
        b"stz2" => return Err("a compact sample size table".into()),
        b"stps" => return Err("partial sync samples".into()),
        b"sbgp" => {
            let grouping = body.get(4..8).unwrap_or_default();
            if grouping == b"rap " || grouping == b"sync" {
                return Err("sample groups that make key frames".into());
            }
        }
        _ => {}
    }
    Ok(())
}

fn read_elst(body: &[u8], track: &mut Track) -> Result<(), Unsure> {
    let version = *body.first().ok_or("short elst")?;
    let count = be32(body, 4).ok_or("short elst")? as usize;
    let size = if version == 1 { 20 } else { 12 };
    if body.len() - 8 != count * size {
        return Err("an elst of the wrong size".into());
    }
    track.elst.clear();
    for i in 0..count {
        let at = 8 + i * size;
        let (duration, time) = if version == 1 {
            (
                be64(body, at).unwrap_or(0) as i64,
                be64(body, at + 8).unwrap_or(0) as i64,
            )
        } else {
            (
                i64::from(be32(body, at).unwrap_or(0)),
                i64::from(be32(body, at + 4).unwrap_or(0) as i32),
            )
        };
        let rate = be32(body, at + size - 4).unwrap_or(0);
        if duration < 0 || rate != 0x10000 {
            return Err("an edit at another speed".into());
        }
        track.elst.push(Elst { duration, time });
    }
    Ok(())
}

fn read_stsd(body: &[u8], track: &mut Track, isom: bool, qt_brand: bool) -> Result<(), Unsure> {
    let stsd_version = *body.first().ok_or("short stsd")?;
    let entries = be32(body, 4).ok_or("short stsd")?;
    if entries != 1 {
        return Err(format!("{entries} sample descriptions"));
    }
    let size = be32(body, 8).ok_or("short stsd")? as usize;
    let entry = body.get(8..8 + size).ok_or("short stsd entry")?;
    if size < 16 {
        return Err("short stsd entry".into());
    }
    let format: [u8; 4] = entry
        .get(4..8)
        .and_then(|format| format.try_into().ok())
        .unwrap_or([0; 4]);
    track.format = format;
    let video = matches!(
        &format,
        b"avc1" | b"avc3" | b"hvc1" | b"hev1" | b"dvh1" | b"dvhe"
    );
    let audio = matches!(
        &format,
        b"mp4a" | b".mp3" | b"sowt" | b"twos" | b"in24" | b"in32" | b"fl32" | b"fl64" | b"lpcm"
    );
    let children_at = if track.kind == Kind::Video || (track.kind != Kind::Audio && video) {
        if !video {
            return Err(format!("a {} picture", show(format)));
        }
        track.kind = Kind::Video;
        track.codec = if format.starts_with(b"avc") {
            Codec::H264
        } else {
            Codec::Hevc
        };
        track.width = be16(entry, 32).ok_or("short visual entry")?;
        track.height = be16(entry, 34).ok_or("short visual entry")?;
        let length = usize::from(*entry.get(50).ok_or("short visual entry")?).min(31);
        let name = entry.get(51..51 + length).ok_or("short visual entry")?;
        let name: Vec<u8> = name.iter().copied().take_while(|&byte| byte != 0).collect();
        if !name.is_ascii() {
            return Err("a compressor name in MacRoman".into());
        }
        if !name.is_empty() {
            track.encoder = Some(String::from_utf8_lossy(&name).into_owned());
        }
        if name.starts_with(b"Planar Y'CbCr 8-bit 4:2:0") {
            return Err("a planar picture".into());
        }
        86
    } else if track.kind == Kind::Audio || audio {
        if !audio {
            return Err(format!("{} sound", show(format)));
        }
        track.kind = Kind::Audio;
        let version = be16(entry, 16).ok_or("short sound entry")?;
        track.audio_channels = be16(entry, 24).ok_or("short sound entry")?;
        track.audio_bits = be16(entry, 26).ok_or("short sound entry")?;
        let audio_cid = be16(entry, 28).ok_or("short sound entry")? as u16 as i16;
        track.audio_rate = be32(entry, 32).ok_or("short sound entry")? >> 16;
        let mut at = 36;
        let extras = !isom || qt_brand || (stsd_version == 0 && version > 0);
        if !extras && version > 0 {
            return Err("a sound description FFmpeg reads short".into());
        }
        if extras && version == 1 {
            track.samples_per_frame = be32(entry, 36).ok_or("short sound entry")?;
            track.bytes_per_frame = be32(entry, 44).ok_or("short sound entry")?;
            at += 16;
        } else if extras && version == 2 {
            let rate = f64::from_bits(be64(entry, 40).ok_or("short sound entry")?);
            track.audio_rate = rate as u32;
            track.audio_channels = be32(entry, 48).ok_or("short sound entry")?;
            track.audio_bits = be32(entry, 56).ok_or("short sound entry")?;
            track.pcm_flags = Some(be32(entry, 60).ok_or("short sound entry")?);
            track.bytes_per_frame = be32(entry, 64).ok_or("short sound entry")?;
            track.samples_per_frame = be32(entry, 68).ok_or("short sound entry")?;
            at += 36;
        } else if version > 2 {
            return Err("a sound description past version 2".into());
        }
        if (version == 0 || (version == 1 && audio_cid != -2)) && extras && &format == b".mp3" {
            track.mp3_parsed = true;
        }
        at
    } else {
        // A timecode track: nothing ffprobe decodes; its rate is its own
        // (mov_parse_stsd_data).
        if &format != b"tmcd" {
            return Err(format!("a {} track", show(format)));
        }
        track.kind = Kind::Data;
        track.codec = Codec::Data;
        if entry.len() > 32 {
            track.avg_frame_rate = (
                i64::from(be32(entry, 24).unwrap_or(0)),
                i64::from(be32(entry, 28).unwrap_or(0)),
            );
        }
        return Ok(());
    };
    if let Some(children) = entry
        .get(children_at..)
        .filter(|children| children.len() > 8)
    {
        read_entry_children(children, track)?;
    }
    if track.kind == Kind::Audio {
        settle_audio(track)?;
    }
    Ok(())
}

fn read_entry_children(data: &[u8], track: &mut Track) -> Result<(), Unsure> {
    for (kind, body) in boxes(data)? {
        match &kind {
            b"avcC" | b"hvcC" => {
                if !track.extradata.is_empty() {
                    return Err("two codec setups".into());
                }
                track.extradata = body.to_vec();
            }
            b"pasp" => {
                let (num, den) = (
                    be32(body, 0).ok_or("short pasp")? as i32,
                    be32(body, 4).ok_or("short pasp")? as i32,
                );
                if den != 0 {
                    track.h_spacing = i64::from(num);
                    track.v_spacing = i64::from(den);
                }
            }
            b"colr" => {
                let kind = body.get(0..4).ok_or("short colr")?;
                if kind == b"nclx" || kind == b"nclc" {
                    let primaries = be16(body, 4).ok_or("short colr")?;
                    let transfer = be16(body, 6).ok_or("short colr")?;
                    let matrix = be16(body, 8).ok_or("short colr")?;
                    let full_range = if kind == b"nclx" {
                        Some(body.get(10).ok_or("short colr")? >> 7 != 0)
                    } else {
                        track.colr.and_then(|colr| colr.full_range)
                    };
                    track.colr = Some(Colr {
                        primaries: if codec::primaries_name(primaries).is_some() {
                            primaries
                        } else {
                            2
                        },
                        transfer: if codec::transfer_name(transfer).is_some() {
                            transfer
                        } else {
                            2
                        },
                        matrix: if codec::space_name(matrix).is_some() {
                            matrix
                        } else {
                            2
                        },
                        full_range,
                    });
                }
            }
            b"esds" => read_esds(body, track)?,
            b"wave" => read_entry_children(body, track)?,
            b"enda" => track.little_endian = be16(body, 0).ok_or("short enda")? & 0xff == 1,
            b"chan" => {
                if track.chan.is_some() {
                    return Err("two channel layouts".into());
                }
                let tag = be32(body, 4).ok_or("short chan")?;
                let bitmap = be32(body, 8).ok_or("short chan")?;
                track.chan = Some(match (tag, bitmap) {
                    (0x0064_0001, _) | (0x0001_0000, 4) => 1,
                    (0x0065_0002, _) | (0x0001_0000, 3) => 2,
                    _ => return Err("a channel layout of its own".into()),
                });
            }
            b"glbl" | b"dOps" | b"dfLa" | b"dac3" | b"dec3" | b"alac" | b"chnl" | b"pcmC"
            | b"SA3D" | b"hvcE" | b"lhvC" | b"vexu" | b"sinf" | b"frma" | b"strf" | b"clap"
            | b"kind" => {
                if &kind == b"frma" {
                    continue;
                }
                return Err(format!("a {} box in its description", show(kind)));
            }
            _ => {}
        }
    }
    Ok(())
}

/// ff_mp4_read_dec_config_descr: the object type and its config.
fn read_esds(body: &[u8], track: &mut Track) -> Result<(), Unsure> {
    let mut at = 4usize;
    let descr = |at: &mut usize| -> Option<(u8, usize)> {
        let tag = *body.get(*at)?;
        *at += 1;
        let mut length = 0usize;
        for _ in 0..4 {
            let byte = *body.get(*at)?;
            *at += 1;
            length = (length << 7) | usize::from(byte & 0x7f);
            if byte & 0x80 == 0 {
                break;
            }
        }
        Some((tag, length))
    };
    let (tag, _) = descr(&mut at).ok_or("short esds")?;
    if tag == 3 {
        at += 2; // ES id
        let flags = *body.get(at).ok_or("short esds")?;
        at += 1;
        if flags & 0x80 != 0 {
            at += 2;
        }
        if flags & 0x40 != 0 {
            let length = usize::from(*body.get(at).ok_or("short esds")?);
            at += 1 + length;
        }
        if flags & 0x20 != 0 {
            at += 2;
        }
    } else {
        at += 2;
    }
    let (tag, _) = descr(&mut at).ok_or("short esds")?;
    if tag != 4 {
        return Err("an esds without its decoder config".into());
    }
    let object = *body.get(at).ok_or("short esds")?;
    at += 13;
    track.codec = match object {
        0x40 | 0x66 | 0x67 | 0x68 => Codec::Aac,
        0x69 | 0x6b => Codec::Mp3,
        _ => return Err(format!("an object type {object:#x}")),
    };
    if let Some((5, length)) = descr(&mut at) {
        track.extradata = body.get(at..at + length).ok_or("short esds")?.to_vec();
    }
    Ok(())
}

/// The sound's codec as mov_parse_stsd_audio and its boxes leave it.
fn settle_audio(track: &mut Track) -> Result<(), Unsure> {
    let format = track.format;
    let pcm = |name: &'static str, bits: u32| Codec::Pcm(name, bits);
    track.codec = match &format {
        b"mp4a" => match track.codec {
            Codec::Aac | Codec::Mp3 => track.codec.clone(),
            _ => return Err("an mp4a without its config".into()),
        },
        b".mp3" => Codec::Mp3,
        b"sowt" => match track.audio_bits {
            8 => pcm("pcm_s8", 8),
            24 => pcm("pcm_s24le", 24),
            32 => pcm("pcm_s32le", 32),
            _ => pcm("pcm_s16le", 16),
        },
        b"twos" => match track.audio_bits {
            8 => pcm("pcm_s8", 8),
            24 => pcm("pcm_s24be", 24),
            32 => pcm("pcm_s32be", 32),
            _ => pcm("pcm_s16be", 16),
        },
        b"in24" => {
            if track.little_endian {
                pcm("pcm_s24le", 24)
            } else {
                pcm("pcm_s24be", 24)
            }
        }
        b"in32" => {
            if track.little_endian {
                pcm("pcm_s32le", 32)
            } else {
                pcm("pcm_s32be", 32)
            }
        }
        b"fl32" => {
            if track.little_endian {
                pcm("pcm_f32le", 32)
            } else {
                pcm("pcm_f32be", 32)
            }
        }
        b"fl64" => {
            if track.little_endian {
                pcm("pcm_f64le", 64)
            } else {
                pcm("pcm_f64be", 64)
            }
        }
        b"lpcm" => {
            let flags = track.pcm_flags.ok_or("an lpcm without its flags")?;
            let (float, big) = (flags & 1 != 0, flags & 2 != 0);
            match (float, track.audio_bits, big) {
                (true, 32, false) => pcm("pcm_f32le", 32),
                (true, 32, true) => pcm("pcm_f32be", 32),
                (true, 64, false) => pcm("pcm_f64le", 64),
                (true, 64, true) => pcm("pcm_f64be", 64),
                (false, 16, false) if flags & 4 != 0 => pcm("pcm_s16le", 16),
                (false, 16, true) if flags & 4 != 0 => pcm("pcm_s16be", 16),
                (false, 24, false) if flags & 4 != 0 => pcm("pcm_s24le", 24),
                (false, 24, true) if flags & 4 != 0 => pcm("pcm_s24be", 24),
                (false, 32, false) if flags & 4 != 0 => pcm("pcm_s32le", 32),
                (false, 32, true) if flags & 4 != 0 => pcm("pcm_s32be", 32),
                _ => return Err("an lpcm of its own kind".into()),
            }
        }
        _ => return Err(format!("{} sound", show(format))),
    };
    if let Codec::Pcm(_, bits) = track.codec {
        // av_get_bits_per_sample: each sample frame's size.
        track.sample_size = (bits >> 3) * track.audio_channels;
        if track.chan.is_none() || track.chan != Some(track.audio_channels) {
            return Err("PCM without a channel layout to name".into());
        }
    }
    Ok(())
}

/// What mov_read_trak does with the tables once they're read.
fn finish_trak(track: &mut Track, global_scale: i64) -> Result<(), Unsure> {
    if track.chunks.is_empty() && track.stts.is_empty() && !track.stsc.is_empty() {
        track.stsc.clear();
    }
    if (!track.chunks.is_empty()
        && (track.stts.is_empty()
            || track.stsc.is_empty()
            || (track.sample_size == 0 && track.sample_count == 0)))
        || (track.chunks.is_empty() && track.sample_count > 0)
    {
        return Err("a track missing its tables".into());
    }
    if track
        .stsc
        .last()
        .is_some_and(|last| u64::from(last.0) > track.chunks.len() as u64)
    {
        return Err("an stsc past its chunks".into());
    }
    if track.time_scale <= 0 {
        track.time_scale = if global_scale > 0 { global_scale } else { 1 };
    }
    // mov_read_stts.
    let mut duration = 0i64;
    let mut total = 0i64;
    for &(count, sample_duration) in &track.stts {
        if sample_duration > u32::MAX - 48000 * 10 {
            return Err("an stts entry FFmpeg clips".into());
        }
        duration += i64::from(sample_duration) * i64::from(count);
        total += i64::from(count);
    }
    if duration > 0 {
        track.duration_for_fps += duration;
        track.nb_frames_for_fps += total;
    }
    track.nb_frames = total;
    if duration != 0 {
        track.duration = track.duration.min(duration);
    }
    if duration == 0 && !track.stts.is_empty() && track.kind == Kind::Data {
        return Err("a data track FFmpeg discards".into());
    }
    // mov_read_ctts.
    let entries = track.ctts.len();
    let mut kept = Vec::with_capacity(entries);
    for (i, &(count, offset)) in track.ctts.iter().enumerate() {
        if count <= 0 {
            continue;
        }
        kept.push((count, offset));
        if i + 2 < entries && offset < 0 {
            let offset = if offset == i32::MIN {
                offset + 1
            } else {
                offset
            };
            track.dts_shift = track.dts_shift.max(-i64::from(offset));
        }
    }
    track.ctts = kept;
    if total != i64::from(track.sample_count) && track.sample_size == 0 {
        return Err("an stts and stsz that disagree".into());
    }
    if track.has_stss && track.keyframes.is_empty() {
        return Err("an empty stss".into());
    }
    build_index(track, global_scale)?;
    if track.kind == Kind::Video {
        if track.h_spacing != 0 && track.v_spacing != 0 {
            track.sar = codec::reduce(track.h_spacing, track.v_spacing, i64::from(i32::MAX));
        }
        // No pasp, and a track shown at another size than it's coded.
        let (width, height) = (i64::from(track.width), i64::from(track.height));
        let (shown_width, shown_height) =
            (i64::from(track.tkhd_width), i64::from(track.tkhd_height));
        if track.sar.0 == 0
            && width > 0
            && height > 0
            && shown_width > 0
            && shown_height > 0
            && (width != shown_width || height != shown_height)
        {
            track.sar = codec::reduce(
                height * shown_width,
                width * shown_height,
                i64::from(i32::MAX),
            );
        }
        // Every sample but the last lasting as long as the first.
        let first = track.tts.first().map(|tts| tts.duration);
        let middle = track
            .tts
            .get(1..track.tts.len().saturating_sub(1))
            .unwrap_or_default();
        if let Some(first) = first.filter(|&first| {
            !track.stts.is_empty() && middle.iter().all(|tts| tts.duration == first)
        }) {
            track.r_frame_rate = codec::reduce(track.time_scale, first, i64::from(i32::MAX));
        }
        if track.nb_frames_for_fps > 0 && track.duration_for_fps > 0 {
            track.avg_frame_rate = codec::reduce(
                track.time_scale * track.nb_frames_for_fps,
                track.duration_for_fps,
                i64::from(i32::MAX),
            );
        }
    }
    if track.codec == Codec::Mp3
        && track.time_scale == i64::from(track.audio_rate)
        && track
            .tts
            .first()
            .is_some_and(|first| track.tts.iter().any(|tts| tts.duration != first.duration))
    {
        track.mp3_parsed = true;
    }
    Ok(())
}

/// mov_build_index (with advanced edit lists, FFmpeg's default).
fn build_index(track: &mut Track, global_scale: i64) -> Result<(), Unsure> {
    if !track.elst.is_empty() && global_scale <= 0 {
        return Err("edits without a movie timescale".into());
    }
    let audio_chunks = track.kind == Kind::Audio && matches!(track.stts.as_slice(), [(_, 1)]);
    let mut current_dts = 0i64 - track.dts_shift;
    let mut stream_size = 0u64;
    let sample_count = track.sample_count as usize;
    track.ctts_present = !track.ctts.is_empty();
    if !audio_chunks {
        if sample_count == 0 {
            return Err("no samples".into());
        }
        // mov_merge_tts_data: one entry a sample.
        let mut tts = Vec::new();
        if track.ctts_present {
            tts = Vec::with_capacity(sample_count);
            'ctts: for &(count, offset) in &track.ctts {
                for _ in 0..count {
                    if tts.len() >= sample_count {
                        break 'ctts;
                    }
                    tts.push(Tts {
                        count: 1,
                        offset: i64::from(offset),
                        duration: 0,
                    });
                }
            }
        }
        track.stts_present = !track.stts.is_empty();
        let mut index = 0usize;
        'stts: for &(count, duration) in &track.stts {
            for _ in 0..count {
                if index >= sample_count {
                    break 'stts;
                }
                if let Some(entry) = tts.get_mut(index) {
                    entry.duration = i64::from(duration);
                } else {
                    tts.push(Tts {
                        count: 1,
                        offset: 0,
                        duration: i64::from(duration),
                    });
                }
                index += 1;
            }
        }
        if tts.len() != sample_count {
            return Err("timing tables shorter than the samples".into());
        }
        track.tts = tts;
        let key_off = u32::from(track.keyframes.first().is_some_and(|&first| first > 0));
        let mut entries = Vec::with_capacity(sample_count);
        let (mut stsc_index, mut stss_index, mut current_sample) = (0usize, 0usize, 0usize);
        for (i, &chunk) in track.chunks.iter().enumerate() {
            crate::util::check_cancel()?;
            let mut offset = chunk;
            while track
                .stsc
                .get(stsc_index + 1)
                .is_some_and(|next| i as u32 + 1 == next.0)
            {
                stsc_index += 1;
            }
            let next = track.chunks.get(i + 1).copied().unwrap_or(u64::MAX);
            let (_, per_chunk, id) = *track
                .stsc
                .get(stsc_index)
                .ok_or("no sample-to-chunk entry")?;
            if next > chunk
                && track.sample_size > 0
                && track.sample_size < track.stsz_sample_size
                && u64::from(per_chunk) * u64::from(track.stsz_sample_size) > next - chunk
            {
                return Err("an stsz size FFmpeg ignores".into());
            }
            if track.stsz_sample_size > 0 && track.stsz_sample_size < track.sample_size {
                return Err("an stsz size FFmpeg ignores".into());
            }
            if id != 1 {
                return Err("samples of another description".into());
            }
            for _ in 0..per_chunk {
                if current_sample >= sample_count {
                    return Err("more samples in chunks than in stsz".into());
                }
                let mut keyframe = false;
                if !track.has_stss
                    || track
                        .keyframes
                        .get(stss_index)
                        .is_some_and(|&key| current_sample as u32 + key_off == key)
                {
                    keyframe = true;
                    if stss_index + 1 < track.keyframes.len() {
                        stss_index += 1;
                    }
                }
                let size = if track.stsz_sample_size > 0 {
                    track.stsz_sample_size
                } else {
                    *track
                        .sizes
                        .get(current_sample)
                        .ok_or("a sample with no size")?
                };
                if size > 0x3FFF_FFFF {
                    return Err("a sample past 1 GB".into());
                }
                entries.push(Entry {
                    pos: offset,
                    timestamp: current_dts,
                    size,
                    flags: if keyframe { KEYFRAME } else { 0 },
                });
                if track.kind == Kind::Video && entries.len() < 100 {
                    rfps_add_frame(&mut track.rfps, track.time_scale, current_dts);
                }
                offset += u64::from(size);
                stream_size += u64::from(size);
                current_dts += track.tts.get(current_sample).map_or(0, |tts| tts.duration);
                current_sample += 1;
            }
        }
        if current_sample != sample_count {
            return Err("fewer samples in chunks than in stsz".into());
        }
        if track.duration > 0 {
            track.bit_rate = ((stream_size * 8).wrapping_mul(track.time_scale as u64)
                / track.duration as u64) as i64;
        }
        track.entries = entries;
    } else {
        // Uncompressed sound in runs of up to 1024 samples a packet.
        if track.chunks.is_empty() {
            return Err("no chunks".into());
        }
        let samples_per_frame = track.samples_per_frame;
        if samples_per_frame > 1 || track.sample_size == 0 {
            return Err("packed sound frames".into());
        }
        let mut entries = Vec::new();
        let mut stsc_index = 0usize;
        for (i, &chunk) in track.chunks.iter().enumerate() {
            let mut offset = chunk;
            if track
                .stsc
                .get(stsc_index + 1)
                .is_some_and(|next| i as u32 + 1 == next.0)
            {
                stsc_index += 1;
            }
            let mut left = track
                .stsc
                .get(stsc_index)
                .ok_or("no sample-to-chunk entry")?
                .1;
            while left > 0 {
                let samples = left.min(1024);
                let size = samples * track.sample_size;
                entries.push(Entry {
                    pos: offset,
                    timestamp: current_dts,
                    size,
                    flags: KEYFRAME,
                });
                offset += u64::from(size);
                current_dts += i64::from(samples);
                left -= samples;
            }
        }
        if track.ctts_present {
            return Err("composition offsets on uncompressed sound".into());
        }
        // Merged with no stts: each packet lasts until the next one.
        track.stts_present = false;
        track.entries = entries;
    }
    fix_index(track, global_scale)?;
    // A video track's start is its first picture's (mov_build_index); any
    // other's is its first packet's, as reading it says
    // (update_initial_timestamps): the same sum, as a packet's pts is.
    let first = track.entries.first().map(|entry| entry.timestamp);
    if let Some(first) = first.filter(|_| track.start_time == NOPTS) {
        track.start_time = first;
        if track.ctts_present || track.kind == Kind::Video {
            track.start_time += track.dts_shift + track.tts.first().map_or(0, |first| first.offset);
        }
    }
    Ok(())
}

/// ff_index_search_timestamp over `entries`.
fn search(entries: &[Entry], wanted: i64, backward: bool, any: bool) -> i64 {
    let count = entries.len() as i64;
    // The entry at a signed index (none before the first or past the last).
    let at = |i: i64| usize::try_from(i).ok().and_then(|i| entries.get(i));
    let (mut a, mut b) = (-1i64, count);
    if at(b - 1).is_some_and(|last| last.timestamp < wanted) {
        a = b - 1;
    }
    while b - a > 1 {
        let mut m = (a + b) >> 1;
        while at(m).is_some_and(|entry| entry.flags & DISCARD != 0) && m < b && m < count - 1 {
            m += 1;
            if m == b && at(m).is_some_and(|entry| entry.timestamp >= wanted) {
                m = b - 1;
                break;
            }
        }
        let Some(timestamp) = at(m).map(|entry| entry.timestamp) else {
            return -1;
        };
        if timestamp >= wanted {
            b = m;
        }
        if timestamp <= wanted {
            a = m;
        }
    }
    let mut m = if backward { a } else { b };
    if !any {
        while at(m).is_some_and(|entry| entry.flags & KEYFRAME == 0) {
            m += if backward { -1 } else { 1 };
        }
    }
    if m == count {
        -1
    } else {
        m
    }
}

/// find_prev_closest_index: the entry an edit starts decoding from.
fn prev_closest(
    track: &Track,
    old: &[Entry],
    old_tts: &[Tts],
    wanted: i64,
    any: bool,
) -> Option<(i64, i64, i64)> {
    let mut wanted = wanted;
    if track.dts_shift > 0 {
        wanted -= track.dts_shift;
    }
    // The entry and timing run at signed indexes (none outside them).
    let entry = |i: i64| usize::try_from(i).ok().and_then(|i| old.get(i));
    let run = |i: i64| usize::try_from(i).ok().and_then(|i| old_tts.get(i));
    let mut index = search(old, wanted, true, any);
    if index >= 0 {
        let mut i = index;
        while i > 0
            && entry(i)
                .zip(entry(i - 1))
                .is_some_and(|(this, before)| this.timestamp == before.timestamp)
        {
            if any || entry(i - 1).is_some_and(|before| before.flags & KEYFRAME != 0) {
                index = i - 1;
            }
            i -= 1;
        }
    }
    let (mut tts_index, mut tts_sample) = (0i64, 0i64);
    if track.ctts_present && index >= 0 {
        for _ in 0..index {
            if let Some(current) = run(tts_index) {
                tts_sample += 1;
                if current.count == tts_sample {
                    tts_index += 1;
                    tts_sample = 0;
                }
            }
        }
        while let (Some(at), Some(current)) = (entry(index), run(tts_index)) {
            if at.timestamp + current.offset <= wanted && at.flags & KEYFRAME != 0 {
                break;
            }
            index -= 1;
            if tts_sample == 0 {
                tts_index -= 1;
                if let Some(before) = run(tts_index) {
                    tts_sample = before.count - 1;
                }
            } else {
                tts_sample -= 1;
            }
        }
    }
    (index >= 0).then_some((index, tts_index, tts_sample))
}

/// mov_fix_index: the edit list applied to the index.
fn fix_index(track: &mut Track, global_scale: i64) -> Result<(), Unsure> {
    if track.elst.is_empty() || track.entries.is_empty() {
        return Ok(());
    }
    let old = std::mem::take(&mut track.entries);
    let old_tts = std::mem::take(&mut track.tts);
    let has_tts = track.ctts_present || track.stts_present;
    let old_tts_count = if has_tts { old_tts.len() } else { 0 };
    let audio = track.kind == Kind::Audio;
    let mut entries: Vec<Entry> = Vec::with_capacity(old.len());
    let mut tts: Vec<Tts> = Vec::with_capacity(old_tts.len());
    let mut min_corrected_pts = -1i64;
    let mut edit_list_dts_entry_end = 0i64;
    if track.dts_shift > 0 {
        edit_list_dts_entry_end -= track.dts_shift;
    }
    let start_dts = edit_list_dts_entry_end;
    let mut empty_edits = 0i64;
    let mut found_non_empty = false;
    let mut first_non_zero_audio_edit = -1i32;
    let mut skip_samples = 0i64;
    let mut frame_duration_buffer: Vec<i64> = Vec::new();
    for edit in track.elst.clone() {
        let media_time = edit.time;
        let mut duration = rescale(edit.duration, track.time_scale, global_scale);
        if (duration as u64).wrapping_add(media_time as u64) > i64::MAX as u64 {
            duration = 0;
        }
        let mut edit_list_dts_counter = edit_list_dts_entry_end;
        edit_list_dts_entry_end = edit_list_dts_entry_end.saturating_add(duration);
        if edit_list_dts_entry_end == i64::MAX {
            break;
        }
        let mut num_discarded_begin = 0usize;
        if !found_non_empty && media_time == -1 {
            empty_edits += duration;
            continue;
        }
        found_non_empty = true;
        if audio {
            first_non_zero_audio_edit = if first_non_zero_audio_edit < 0 { 1 } else { 0 };
            if first_non_zero_audio_edit > 0 {
                skip_samples = 0;
            }
        }
        let mut search_timestamp = media_time;
        if audio {
            let first = old.first().map_or(i64::MIN, |first| first.timestamp);
            search_timestamp = (search_timestamp - track.time_scale).max(first);
        }
        let (mut index, mut tts_index_old, mut tts_sample_old) =
            prev_closest(track, &old, &old_tts, search_timestamp, false)
                .or_else(|| prev_closest(track, &old, &old_tts, search_timestamp, true))
                .unwrap_or((0, 0, 0));
        let mut edit_list_start_tts_sample = tts_sample_old;
        let mut edit_list_start_encountered = false;
        let mut found_keyframe_after_edit = false;
        while let Some(&current) = usize::try_from(index).ok().and_then(|at| old.get(at)) {
            crate::util::check_cancel()?;
            let frame_duration = old
                .get(index as usize + 1)
                .map_or(duration, |next| next.timestamp - current.timestamp);
            let mut flags = current.flags;
            let mut curr_cts = current.timestamp + track.dts_shift;
            let mut curr_ctts = 0i64;
            if let Some(&entry) = usize::try_from(tts_index_old)
                .ok()
                .filter(|&at| has_tts && at < old_tts_count)
                .and_then(|at| old_tts.get(at))
            {
                curr_ctts = entry.offset;
                curr_cts += curr_ctts;
                tts_sample_old += 1;
                if tts_sample_old == entry.count {
                    tts.push(Tts {
                        count: entry.count - edit_list_start_tts_sample,
                        offset: entry.offset,
                        duration: entry.duration,
                    });
                    tts_index_old += 1;
                    tts_sample_old = 0;
                    edit_list_start_tts_sample = 0;
                }
            }
            if curr_cts < media_time || curr_cts >= duration + media_time {
                if audio
                    && curr_cts < media_time
                    && curr_cts + frame_duration > media_time
                    && first_non_zero_audio_edit > 0
                {
                    let packet_skip_samples = media_time - curr_cts;
                    skip_samples += packet_skip_samples;
                    edit_list_dts_counter -= packet_skip_samples;
                    if !edit_list_start_encountered {
                        edit_list_start_encountered = true;
                        fix_timestamps(&mut entries, edit_list_dts_counter, &frame_duration_buffer);
                        frame_duration_buffer.clear();
                    }
                } else {
                    flags |= DISCARD;
                    if !edit_list_start_encountered {
                        num_discarded_begin += 1;
                        frame_duration_buffer.push(frame_duration);
                        if audio && first_non_zero_audio_edit > 0 {
                            skip_samples += frame_duration;
                        }
                    }
                }
            } else {
                let corrected = edit_list_dts_counter + curr_ctts + track.dts_shift;
                min_corrected_pts = if min_corrected_pts < 0 {
                    corrected
                } else {
                    min_corrected_pts.min(corrected)
                };
                if !edit_list_start_encountered {
                    edit_list_start_encountered = true;
                    fix_timestamps(&mut entries, edit_list_dts_counter, &frame_duration_buffer);
                    frame_duration_buffer.clear();
                }
            }
            let _ = num_discarded_begin;
            entries.push(Entry {
                pos: current.pos,
                timestamp: edit_list_dts_counter,
                size: current.size,
                flags,
            });
            if edit_list_start_encountered {
                edit_list_dts_counter += frame_duration;
            }
            index += 1;
            if curr_cts + frame_duration >= duration + media_time
                && (flags & KEYFRAME != 0 || audio)
            {
                if track.ctts_present {
                    if !audio && !found_keyframe_after_edit {
                        found_keyframe_after_edit = true;
                        continue;
                    }
                    let entry = usize::try_from(tts_index_old)
                        .ok()
                        .and_then(|at| old_tts.get(at));
                    if let Some(&entry) = entry.filter(|_| tts_sample_old != 0) {
                        tts.push(Tts {
                            count: tts_sample_old - edit_list_start_tts_sample,
                            offset: entry.offset,
                            duration: entry.duration,
                        });
                    }
                }
                break;
            }
        }
    }
    min_corrected_pts -= empty_edits;
    if track.kind == Kind::Video && min_corrected_pts > 0 {
        for entry in &mut entries {
            entry.timestamp -= min_corrected_pts;
        }
    }
    track.start_time = empty_edits;
    track.duration = track.duration.min(edit_list_dts_entry_end - start_dts);
    let _ = skip_samples;
    track.entries = entries;
    track.tts = tts;
    Ok(())
}

/// fix_index_entry_timestamps: the discarded run before an edit's start
/// counted back from where it starts.
fn fix_timestamps(entries: &mut [Entry], end_ts: i64, durations: &[i64]) {
    let mut end_ts = end_ts;
    for (entry, duration) in entries.iter_mut().rev().zip(durations.iter().rev()) {
        end_ts -= duration;
        entry.timestamp = end_ts;
    }
}

fn std_framerate(i: usize) -> i64 {
    if i < 30 * 12 {
        return (i as i64 + 1) * 1001;
    }
    let i = i - 30 * 12;
    if i < 30 {
        return (i as i64 + 31) * 1001 * 12;
    }
    let i = i - 30;
    if let Some(rate) = [80, 120, 240].get(i) {
        return rate * 1001 * 12;
    }
    // Past the last (MAX_STD_TIMEBASES), none.
    [24, 30, 60, 12, 15, 48]
        .get(i - 3)
        .map_or(0, |rate| rate * 1000 * 12)
}

/// ff_rfps_add_frame.
fn rfps_add_frame(info: &mut Rfps, time_scale: i64, ts: i64) {
    let last = info.last_dts;
    if last != NOPTS && ts > last {
        let dts = ts as f64 * (1.0 / time_scale as f64);
        let duration = ts - last;
        for (i, error) in info.error.iter_mut().enumerate() {
            if error[0][1] < 1e10 {
                let framerate = std_framerate(i) as f64;
                let sdts = dts * framerate / (1001.0 * 12.0);
                for (j, slot) in error.iter_mut().enumerate() {
                    let ticks = (sdts + j as f64 * 0.5).round_ties_even() as i64;
                    let error = sdts - ticks as f64 + j as f64 * 0.5;
                    slot[0] += error;
                    slot[1] += error * error;
                }
            }
        }
        info.duration_count += 1;
        info.duration_sum += duration;
        if info.duration_count % 10 == 0 {
            let n = info.duration_count as f64;
            for error in &mut info.error {
                if error[0][1] < 1e10 {
                    let a0 = error[0][0] / n;
                    let error0 = error[0][1] / n - a0 * a0;
                    let a1 = error[1][0] / n;
                    let error1 = error[1][1] / n - a1 * a1;
                    if error0 > 0.04 && error1 > 0.04 {
                        error[0][1] = 2e10;
                        error[1][1] = 2e10;
                    }
                }
            }
        }
        if info.duration_count > 3 {
            info.duration_gcd = codec::gcd(info.duration_gcd as u64, duration as u64) as i64;
        }
    }
    if ts != NOPTS {
        info.last_dts = ts;
    }
}

/// ff_rfps_calculate as mov_read_header runs it: before any packet is read,
/// with the decoder not yet opened (its time base is the stream's).
fn rfps_calculate(track: &mut Track) {
    if track.r_frame_rate.0 != 0 {
        return;
    }
    let (tb_num, tb_den) = (1i64, track.time_scale);
    let unreliable = tb_den >= 101 * tb_num || tb_den < 5 * tb_num;
    let info = &track.rfps;
    if unreliable
        && info.duration_count > 15
        && info.duration_gcd > 1.max(tb_den / (500 * tb_num))
        && info.duration_gcd < i64::MAX / tb_num
    {
        track.r_frame_rate = codec::reduce(tb_den, tb_num * info.duration_gcd, i64::from(i32::MAX));
    }
    if info.duration_count > 1 && track.r_frame_rate.0 == 0 && unreliable {
        let mut num = 0i64;
        let mut best_error = 0.01;
        let tb = tb_num as f64 / tb_den as f64;
        for (j, errors) in info.error.iter().enumerate().take(MAX_STD_TIMEBASES) {
            let rate = std_framerate(j);
            if rate < 1001 * 12 {
                continue;
            }
            if tb * info.duration_sum as f64 / (info.duration_count as f64)
                < (1001.0 * 12.0 * 0.8) / rate as f64
            {
                continue;
            }
            for [sum, squares] in errors {
                let n = info.duration_count as f64;
                let a = sum / n;
                let error = squares / n - a * a;
                if error < best_error && best_error > 0.000000001 {
                    best_error = error;
                    num = rate;
                }
            }
        }
        // ref_rate: the time base's inverse.
        let reference = tb_den as f64 / tb_num as f64;
        if num != 0 && (num as f64 / (12.0 * 1001.0)) < 1.01 * reference {
            track.r_frame_rate = codec::reduce(num, 12 * 1001, i64::from(i32::MAX));
        }
    }
}

/// The codec's own setup, read as its decoder reads it.
fn read_codec(file: &mut File, track: &mut Track) -> Result<(), Unsure> {
    // The picture's SPS as its setup (avcC, hvcC) gives it.
    let mut setup_sps: Option<Vec<u8>> = None;
    match track.codec {
        Codec::H264 => {
            let data = &track.extradata;
            if data.len() < 7 || data.first() != Some(&1) {
                return Err("an avcC FFmpeg reads otherwise".into());
            }
            track.nal_length = usize::from(data.get(4).ok_or("short avcC")? & 3) + 1;
            let count = data.get(5).ok_or("short avcC")? & 0x1f;
            if count != 1 {
                return Err(format!("{count} SPS in its avcC"));
            }
            let length = be16(data, 6).ok_or("short avcC")? as usize;
            let sps = data.get(8..8 + length).ok_or("short avcC")?;
            let picture = codec::h264_sps(sps, (track.width, track.height))
                .ok_or("an SPS FFmpeg reads otherwise")?;
            setup_sps = Some(sps.to_vec());
            track.picture = Some(picture);
        }
        Codec::Hevc => {
            let data = &track.extradata;
            if data.len() < 23 {
                return Err("short hvcC".into());
            }
            track.nal_length = usize::from(data.get(21).ok_or("short hvcC")? & 3) + 1;
            let arrays = *data.get(22).ok_or("short hvcC")?;
            let mut at = 23usize;
            let mut found: Option<&[u8]> = None;
            for _ in 0..arrays {
                let kind = data.get(at).ok_or("short hvcC")? & 0x3f;
                let count = be16(data, at + 1).ok_or("short hvcC")?;
                at += 3;
                for _ in 0..count {
                    let length = be16(data, at).ok_or("short hvcC")? as usize;
                    let nal = data.get(at + 2..at + 2 + length).ok_or("short hvcC")?;
                    if kind == 33 {
                        if found.is_some() {
                            return Err("two SPS in its hvcC".into());
                        }
                        found = Some(nal);
                    }
                    at += 2 + length;
                }
            }
            let sps = found.ok_or("no SPS in its hvcC")?;
            let picture = codec::hevc_sps(sps).ok_or("an SPS FFmpeg reads otherwise")?;
            setup_sps = Some(sps.to_vec());
            track.picture = Some(picture);
        }
        Codec::Aac => {
            codec::aac_config(&track.extradata)
                .ok_or("an AAC config only FFmpeg's decoder reads")?;
        }
        Codec::Mp3 => {
            let first = track.entries.first().ok_or("no MP3 frames")?;
            let mut header = [0u8; 4];
            file.seek(SeekFrom::Start(first.pos))
                .map_err(|e| e.to_string())?;
            file.read_exact(&mut header).map_err(|e| e.to_string())?;
            let (rate, channels, _) =
                codec::mp3_header(header).ok_or("an MP3 frame FFmpeg reads otherwise")?;
            track.audio_rate = rate;
            track.audio_channels = channels;
        }
        _ => {}
    }
    if track.picture.is_some() {
        // What the decoder reads before it: the first picture's own SPS over
        // its setup's (Dec 14: cleaned excerpts' avcC said no colours, their
        // pictures' SPS BT.709, which ffprobe gave), and an alternative
        // transfer in its SEI. Either is FFmpeg's to read.
        let first = track.entries.first().ok_or("no pictures")?;
        let size = (first.size as usize).min(4 << 20);
        let mut sample = vec![0u8; size];
        file.seek(SeekFrom::Start(first.pos))
            .map_err(|e| e.to_string())?;
        file.read_exact(&mut sample).map_err(|e| e.to_string())?;
        let hevc = track.codec == Codec::Hevc;
        let (sps, sei) = if hevc { (33, 39) } else { (7, 6) };
        for nal in nal_units(&sample, track.nal_length) {
            let kind = nal.first().map(|&byte| {
                if hevc {
                    (byte >> 1) & 0x3f
                } else {
                    byte & 0x1f
                }
            });
            if kind == Some(sps) && Some(nal) != setup_sps.as_deref() {
                return Err("an SPS in its first picture unlike its setup's".into());
            }
            if kind == Some(sei) && has_alternative_transfer(nal, hevc) {
                return Err("an alternative transfer in its first picture".into());
            }
        }
    }
    Ok(())
}

/// A sample's NAL units, each led by its size in `nal_length` bytes.
fn nal_units(sample: &[u8], nal_length: usize) -> impl Iterator<Item = &[u8]> {
    let mut rest = sample;
    std::iter::from_fn(move || {
        if nal_length == 0 {
            return None;
        }
        let (size, after) = rest.split_at_checked(nal_length)?;
        let length = size
            .iter()
            .fold(0usize, |length, &byte| (length << 8) | usize::from(byte));
        let (nal, after) = after.split_at_checked(length)?;
        rest = after;
        Some(nal)
    })
}

/// Whether an SEI NAL unit carries an alternative transfer (payload 147).
fn has_alternative_transfer(nal: &[u8], hevc: bool) -> bool {
    let payload = codec::unescape(nal.get(if hevc { 2 } else { 1 }..).unwrap_or_default());
    let byte = |at: usize| payload.get(at).copied();
    let mut i = 0usize;
    // Each message: its type and size, each a run of 0xff and a last byte.
    while byte(i).is_some_and(|value| value != 0x80) {
        let mut kind = 0usize;
        while byte(i) == Some(0xff) {
            kind += 255;
            i += 1;
        }
        let Some(last) = byte(i) else { break };
        kind += usize::from(last);
        i += 1;
        let mut size = 0usize;
        while byte(i) == Some(0xff) {
            size += 255;
            i += 1;
        }
        let Some(last) = byte(i) else { break };
        size += usize::from(last);
        i += 1;
        if kind == 147 {
            return true;
        }
        i += size;
    }
    false
}

/// av_display_rotation_get, as ffprobe prints it (an integer).
fn rotation(matrix: &[i32; 9]) -> Option<i64> {
    let fixed = |value: i32| f64::from(value) / f64::from(1 << 16);
    let scale0 = fixed(matrix[0]).hypot(fixed(matrix[3]));
    let scale1 = fixed(matrix[1]).hypot(fixed(matrix[4]));
    if scale0 == 0.0 || scale1 == 0.0 {
        return None;
    }
    let rotation =
        (fixed(matrix[1]) / scale1).atan2(fixed(matrix[0]) / scale0) * 180.0 / std::f64::consts::PI;
    Some((-rotation) as i64)
}

fn stream_of(index: usize, track: &Track) -> Stream {
    let tb = Ratio {
        num: 1,
        den: track.time_scale,
    };
    let mut stream = Stream::new(index, track.kind, tb);
    stream.default = track.enabled;
    stream.start_pts = (track.start_time != NOPTS).then_some(track.start_time);
    stream.duration_ts = Some(track.duration);
    stream.nb_frames = Some(track.nb_frames);
    stream.bit_rate = (track.bit_rate > 0).then_some(track.bit_rate);
    if let Some(encoder) = &track.encoder {
        stream.tags.push(("encoder".to_owned(), encoder.clone()));
    }
    match &track.codec {
        Codec::H264 | Codec::Hevc => {
            // Read with its codec when it was opened here (`read_codec`).
            let Some(picture) = track.picture.as_ref() else {
                return stream;
            };
            stream.codec = Some(
                if track.codec == Codec::H264 {
                    "h264"
                } else {
                    "hevc"
                }
                .to_owned(),
            );
            stream.profile = picture.profile.map(str::to_owned);
            stream.level = Some(picture.level);
            stream.width = Some(picture.width);
            stream.height = Some(picture.height);
            // The container's colour, then what the stream says over it.
            let mut range = track.colr.and_then(|colr| colr.full_range);
            let mut colours = track
                .colr
                .map(|colr| (colr.primaries, colr.transfer, colr.matrix));
            if picture.overrides_container {
                range = picture.full_range;
                colours = picture.colours;
            } else {
                if picture.full_range.is_some() {
                    range = picture.full_range;
                }
                if picture.colours.is_some() {
                    colours = picture.colours;
                }
            }
            let rgb = colours.is_some_and(|(_, _, matrix)| matrix == 0);
            stream.pix_fmt = Some(
                if track.codec == Codec::H264 && range == Some(true) && !rgb {
                    codec::jpeg_range(picture.pix_fmt)
                } else {
                    picture.pix_fmt
                }
                .to_owned(),
            );
            if rgb && track.codec == Codec::H264 && picture.pix_fmt.starts_with("yuv444") {
                // GBR planes: named otherwise; read by FFmpeg next time.
                stream.pix_fmt = None;
            }
            stream.color_range = range.map(|full| codec::range_name(full).to_owned());
            if let Some((primaries, transfer, matrix)) = colours {
                let named = |name: Option<&'static str>| {
                    name.filter(|&name| name != "unknown").map(str::to_owned)
                };
                stream.color_primaries = named(codec::primaries_name(primaries));
                stream.color_transfer = named(codec::transfer_name(transfer));
                stream.color_space = named(codec::space_name(matrix));
            }
            let sar = if track.sar.0 > 0 && track.sar.1 > 0 {
                track.sar
            } else {
                picture.sar
            };
            if sar.0 > 0 && sar.1 > 0 {
                let (num, den) = codec::reduce(sar.0, sar.1, i64::from(i32::MAX));
                stream.sar = Some(Ratio { num, den });
            }
            stream.r_frame_rate = Ratio {
                num: track.r_frame_rate.0,
                den: track.r_frame_rate.1,
            };
            stream.avg_frame_rate = Ratio {
                num: track.avg_frame_rate.0,
                den: track.avg_frame_rate.1,
            };
            stream.rotation = track.matrix.as_ref().and_then(rotation);
        }
        Codec::Aac => {
            stream.codec = Some("aac".to_owned());
            if let Some(aac) = codec::aac_config(&track.extradata) {
                stream.profile = Some(aac.profile.to_owned());
                stream.sample_rate = Some(aac.sample_rate);
                stream.channels = Some(aac.channels);
                stream.channel_layout = Some(aac.layout.to_owned());
            }
        }
        Codec::Mp3 => {
            stream.codec = Some("mp3".to_owned());
            stream.sample_rate = Some(track.audio_rate);
            stream.channels = Some(track.audio_channels);
            stream.channel_layout = Some(
                if track.audio_channels == 1 {
                    "mono"
                } else {
                    "stereo"
                }
                .to_owned(),
            );
        }
        Codec::Pcm(name, bits) => {
            stream.codec = Some((*name).to_owned());
            stream.sample_rate = Some(track.audio_rate);
            stream.channels = Some(track.audio_channels);
            stream.channel_layout = Some(
                if track.audio_channels == 1 {
                    "mono"
                } else {
                    "stereo"
                }
                .to_owned(),
            );
            if stream.bit_rate.is_none() {
                stream.bit_rate = Some(
                    i64::from(track.audio_rate)
                        * i64::from(track.audio_channels)
                        * i64::from(*bits),
                );
            }
        }
        Codec::Data => {
            stream.avg_frame_rate = Ratio {
                num: track.avg_frame_rate.0,
                den: track.avg_frame_rate.1,
            };
        }
    }
    stream.settle_times();
    stream
}
