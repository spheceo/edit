//! Where each second of an MP4 lies in its bytes, from its own sample tables (mp4_index.ts).
//!
//! A streamed proxy's 2 MiB blocks (cloud_blocks.rs) and the reader FFmpeg cuts excerpts through (cloud_media.rs)
//! need to know which bytes a stretch of seconds reads: the `moov` of a faststart file says, for every sample of
//! every track, its time and its bytes. A file that isn't a faststart MP4, or whose index doesn't parse, has none
//! (`parse` says so) and its reader falls back on an even spread.

pub(crate) mod original;

/// One track's samples, in decode order.
#[derive(Clone, Debug)]
pub struct Track {
    pub video: bool,
    /// When each sample is shown (seconds, edit list applied).
    pub start: Vec<f64>,
    /// Where its bytes start in the file, and how many.
    pub offset: Vec<u64>,
    pub size: Vec<u32>,
    /// Decode indices of the keyframes, ascending; `None`: every sample is one.
    pub sync: Option<Vec<u32>>,
    /// Decode indices in presentation order, when the two differ (B-frames).
    pub order: Option<Vec<u32>>,
    /// Where the track's last sample ends, seconds.
    pub end: f64,
}

impl Track {
    fn count(&self) -> usize {
        self.size.len()
    }

    fn start_at(&self, n: usize) -> f64 {
        self.start.get(n).copied().unwrap_or(0.0)
    }
}

#[derive(Clone, Debug)]
pub struct Mp4Index {
    /// Bytes from the file's start through its `moov`.
    pub head: u64,
    pub tracks: Vec<Track>,
    /// About how much memory it takes.
    pub bytes: usize,
}

/// What reading a file's first bytes found.
#[derive(Debug)]
pub enum Parsed {
    Index(Mp4Index),
    /// Its `moov` runs past the bytes given: read this many and ask again.
    Need(u64),
    /// It has no index at its start to read, and why.
    None(String),
}

/// A `moov` past this is no proxy of ours.
const MOOV_MAX: u64 = 64 * 1024 * 1024;

fn u8_at(bytes: &[u8], at: usize) -> Result<u8, String> {
    bytes
        .get(at)
        .copied()
        .ok_or_else(|| "a box runs past its parent".to_owned())
}

fn u16_at(bytes: &[u8], at: usize) -> Result<u16, String> {
    Ok(u16::from_be_bytes([
        u8_at(bytes, at)?,
        u8_at(bytes, at + 1)?,
    ]))
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32, String> {
    let slice = bytes
        .get(at..at + 4)
        .ok_or_else(|| "a box runs past its parent".to_owned())?;
    let mut out = [0_u8; 4];
    out.copy_from_slice(slice);
    Ok(u32::from_be_bytes(out))
}

fn i32_at(bytes: &[u8], at: usize) -> Result<i32, String> {
    Ok(u32_at(bytes, at)?.cast_signed())
}

fn u64_at(bytes: &[u8], at: usize) -> Result<u64, String> {
    let slice = bytes
        .get(at..at + 8)
        .ok_or_else(|| "a box runs past its parent".to_owned())?;
    let mut out = [0_u8; 8];
    out.copy_from_slice(slice);
    Ok(u64::from_be_bytes(out))
}

fn kind_at(bytes: &[u8], at: usize) -> Result<[u8; 4], String> {
    let slice = bytes
        .get(at..at + 4)
        .ok_or_else(|| "a box runs past its parent".to_owned())?;
    let mut out = [0_u8; 4];
    out.copy_from_slice(slice);
    Ok(out)
}

fn to_usize(value: u64) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

#[derive(Clone, Copy, Debug)]
struct Box_ {
    kind: [u8; 4],
    body: usize,
    end: usize,
}

fn boxes(bytes: &[u8], from: usize, to: usize) -> Result<Vec<Box_>, String> {
    let mut out = Vec::new();
    let mut at = from;
    while at + 8 <= to {
        let mut size = u64::from(u32_at(bytes, at)?);
        let kind = kind_at(bytes, at + 4)?;
        let mut body = at + 8;
        if size == 1 {
            if at + 16 > to {
                break;
            }
            size = u64_at(bytes, at + 8)?;
            body = at + 16;
        } else if size == 0 {
            size = (to - at) as u64;
        }
        let end = at.saturating_add(to_usize(size));
        if to_usize(size) < body - at || end > to {
            return Err(format!(
                "a {} box runs past its parent",
                String::from_utf8_lossy(&kind)
            ));
        }
        out.push(Box_ { kind, body, end });
        at = end;
    }
    Ok(out)
}

fn child(bytes: &[u8], parent: &Box_, kind: &[u8; 4]) -> Result<Option<Box_>, String> {
    Ok(boxes(bytes, parent.body, parent.end)?
        .into_iter()
        .find(|one| &one.kind == kind))
}

/// The index of an MP4 whose first `bytes` are given (`total`: the file's size).
pub fn parse(bytes: &[u8], total: u64) -> Parsed {
    let limit = to_usize(total).min(bytes.len());
    let mut at = 0_usize;
    while at + 8 <= limit {
        let (Ok(size32), Ok(kind)) = (u32_at(bytes, at), kind_at(bytes, at + 4)) else {
            break;
        };
        let mut size = u64::from(size32);
        if size == 1 {
            if at + 16 > bytes.len() {
                return Parsed::Need((at + 16) as u64);
            }
            size = u64_at(bytes, at + 8).unwrap_or(0);
        } else if size == 0 {
            size = total.saturating_sub(at as u64);
        }
        if size < 8 || !kind.iter().all(|byte| (0x20..=0x7e).contains(byte)) {
            return Parsed::None("not an MP4".to_owned());
        }
        if &kind == b"mdat" {
            return Parsed::None("its index isn't at its start".to_owned());
        }
        if &kind == b"moov" {
            if size > MOOV_MAX {
                return Parsed::None(format!("its index is {size} bytes"));
            }
            let end = at as u64 + size;
            if end > bytes.len() as u64 {
                return Parsed::Need(end);
            }
            return match moov(
                bytes,
                &Box_ {
                    kind,
                    body: at + 8,
                    end: to_usize(end),
                },
            ) {
                Ok(index) => Parsed::Index(index),
                Err(why) => Parsed::None(why),
            };
        }
        at = at.saturating_add(to_usize(size));
    }
    if at as u64 >= total {
        Parsed::None("no index".to_owned())
    } else {
        Parsed::Need(at as u64 + 16)
    }
}

/// The index in a `moov` box (`bytes`: the box, its header first), wherever in its file it was.
pub fn from_moov(bytes: &[u8]) -> Result<Mp4Index, String> {
    let found = boxes(bytes, 0, bytes.len())?;
    match found.first() {
        Some(first) if &first.kind == b"moov" => moov(bytes, first),
        _ => Err("no index".to_owned()),
    }
}

/// When each keyframe of the first picture track is shown (seconds, ascending).
pub fn keyframes(index: &Mp4Index) -> Vec<f64> {
    let Some(video) = index.tracks.iter().find(|track| track.video) else {
        return Vec::new();
    };
    let mut times: Vec<f64> = match &video.sync {
        None => video.start.clone(),
        Some(sync) => sync.iter().map(|n| video.start_at(*n as usize)).collect(),
    };
    times.sort_by(f64::total_cmp);
    times
}

fn moov(bytes: &[u8], parent: &Box_) -> Result<Mp4Index, String> {
    if child(bytes, parent, b"mvex")?.is_some() {
        return Err("its samples are in fragments".to_owned());
    }
    let movie_scale = match child(bytes, parent, b"mvhd")? {
        Some(mvhd) => {
            let wide = u8_at(bytes, mvhd.body)? == 1;
            u32_at(bytes, mvhd.body + if wide { 20 } else { 12 })?
        }
        None => 0,
    };
    let mut tracks = Vec::new();
    for trak in boxes(bytes, parent.body, parent.end)? {
        if &trak.kind != b"trak" {
            continue;
        }
        if let Some(track) = track_of(bytes, &trak, movie_scale)? {
            tracks.push(track);
        }
    }
    if tracks.is_empty() {
        return Err("no picture or sound in its index".to_owned());
    }
    let size = tracks
        .iter()
        .map(|one| {
            one.count() * 21
                + one.sync.as_ref().map_or(0, Vec::len) * 4
                + one.order.as_ref().map_or(0, Vec::len) * 4
        })
        .sum();
    Ok(Mp4Index {
        head: parent.end as u64,
        tracks,
        bytes: size,
    })
}

#[allow(clippy::too_many_lines)]
fn track_of(bytes: &[u8], trak: &Box_, movie_scale: u32) -> Result<Option<Track>, String> {
    let Some(mdia) = child(bytes, trak, b"mdia")? else {
        return Ok(None);
    };
    let (Some(hdlr), Some(mdhd), Some(minf)) = (
        child(bytes, &mdia, b"hdlr")?,
        child(bytes, &mdia, b"mdhd")?,
        child(bytes, &mdia, b"minf")?,
    ) else {
        return Ok(None);
    };
    let Some(stbl) = child(bytes, &minf, b"stbl")? else {
        return Ok(None);
    };
    let handler = kind_at(bytes, hdlr.body + 8)?;
    let video = match &handler {
        b"vide" => true,
        b"soun" => false,
        _ => return Ok(None),
    };
    let wide = u8_at(bytes, mdhd.body)? == 1;
    let scale = f64::from(u32_at(bytes, mdhd.body + if wide { 20 } else { 12 })?);
    if scale <= 0.0 {
        return Err("a track with no timescale".to_owned());
    }
    let table = |kind: &[u8; 4]| child(bytes, &stbl, kind);

    // Sizes.
    let sizes: Vec<u32> = if let Some(stsz) = table(b"stsz")? {
        let fixed = u32_at(bytes, stsz.body + 4)?;
        let count = u32_at(bytes, stsz.body + 8)? as usize;
        // A fixed-size stsz table is tiny even when its declared count
        // would allocate gigabytes. Fall back to the decoder in that case.
        if count > 8_000_000 || (fixed == 0 && count > stsz.end.saturating_sub(stsz.body + 12) / 4)
        {
            return Err("invalid or oversized sample table".into());
        }
        if fixed != 0 {
            vec![fixed; count]
        } else {
            (0..count)
                .map(|n| u32_at(bytes, stsz.body + 12 + n * 4))
                .collect::<Result<_, _>>()?
        }
    } else if let Some(stz2) = table(b"stz2")? {
        let field = u8_at(bytes, stz2.body + 7)?;
        let count = u32_at(bytes, stz2.body + 8)? as usize;
        let at = stz2.body + 12;
        if count > 8_000_000
            || !matches!(field, 4 | 8 | 16)
            || count * usize::from(field) > stz2.end.saturating_sub(at) * 8
        {
            return Err("invalid or oversized compact sample table".into());
        }
        (0..count)
            .map(|n| -> Result<u32, String> {
                Ok(match field {
                    4 => {
                        let byte = u8_at(bytes, at + (n >> 1))?;
                        u32::from(if n & 1 == 1 { byte & 15 } else { byte >> 4 })
                    }
                    8 => u32::from(u8_at(bytes, at + n)?),
                    _ => u32::from(u16_at(bytes, at + n * 2)?),
                })
            })
            .collect::<Result<_, _>>()?
    } else {
        return Err("a track with no sample sizes".to_owned());
    };
    let count = sizes.len();
    if count == 0 {
        return Ok(None);
    }

    // Offsets: each chunk's start, its samples one after another.
    let stco = table(b"stco")?;
    let co64 = table(b"co64")?;
    let (Some(chunk_box), Some(stsc)) = (stco.or(co64), table(b"stsc")?) else {
        return Err("a track with no chunk offsets".to_owned());
    };
    let narrow = stco.is_some();
    let chunks = u32_at(bytes, chunk_box.body + 4)? as usize;
    let chunk_at = |n: usize| -> Result<u64, String> {
        if narrow {
            Ok(u64::from(u32_at(bytes, chunk_box.body + 8 + n * 4)?))
        } else {
            u64_at(bytes, chunk_box.body + 8 + n * 8)
        }
    };
    let runs = u32_at(bytes, stsc.body + 4)? as usize;
    let mut offset = vec![0_u64; count];
    let mut sample = 0_usize;
    for run in 0..runs {
        if sample >= count {
            break;
        }
        let first = (u32_at(bytes, stsc.body + 8 + run * 12)? as usize).saturating_sub(1);
        let each = u32_at(bytes, stsc.body + 8 + run * 12 + 4)? as usize;
        let next = if run + 1 < runs {
            (u32_at(bytes, stsc.body + 8 + (run + 1) * 12)? as usize).saturating_sub(1)
        } else {
            chunks
        };
        let mut chunk = first;
        while chunk < next && chunk < chunks && sample < count {
            let mut at = chunk_at(chunk)?;
            for _ in 0..each {
                if sample >= count {
                    break;
                }
                if let Some(slot) = offset.get_mut(sample) {
                    *slot = at;
                }
                at = at
                    .checked_add(u64::from(sizes.get(sample).copied().unwrap_or(0)))
                    .ok_or("invalid sample offset")?;
                sample += 1;
            }
            chunk += 1;
        }
    }
    if sample < count {
        return Err("a track's chunks hold fewer samples than it has".to_owned());
    }

    // Times: decode deltas, composition offsets, less the edit list's start.
    let Some(stts) = table(b"stts")? else {
        return Err("a track with no sample times".to_owned());
    };
    let mut ticks = vec![0_f64; count];
    let mut dts = 0_f64;
    let mut last_delta = 0_f64;
    sample = 0;
    let entries = u32_at(bytes, stts.body + 4)? as usize;
    for entry in 0..entries {
        if sample >= count {
            break;
        }
        let many = u32_at(bytes, stts.body + 8 + entry * 8)?;
        last_delta = f64::from(u32_at(bytes, stts.body + 8 + entry * 8 + 4)?);
        for _ in 0..many {
            if sample >= count {
                break;
            }
            if let Some(slot) = ticks.get_mut(sample) {
                *slot = dts;
            }
            sample += 1;
            dts += last_delta;
        }
    }
    while sample < count {
        if let Some(slot) = ticks.get_mut(sample) {
            *slot = dts;
        }
        sample += 1;
        dts += last_delta;
    }
    if let Some(ctts) = table(b"ctts")? {
        let many = u32_at(bytes, ctts.body + 4)? as usize;
        sample = 0;
        for entry in 0..many {
            if sample >= count {
                break;
            }
            let run = u32_at(bytes, ctts.body + 8 + entry * 8)?;
            let shift = f64::from(i32_at(bytes, ctts.body + 8 + entry * 8 + 4)?);
            for _ in 0..run {
                if sample >= count {
                    break;
                }
                if let Some(slot) = ticks.get_mut(sample) {
                    *slot += shift;
                }
                sample += 1;
            }
        }
    }
    let mut media_time = 0_f64;
    let mut delay = 0_f64;
    if let Some(edts) = child(bytes, trak, b"edts")? {
        if let Some(elst) = child(bytes, &edts, b"elst")? {
            let wide = u8_at(bytes, elst.body)? == 1;
            let many = u32_at(bytes, elst.body + 4)? as usize;
            for entry in 0..many {
                let at = elst.body + 8 + entry * if wide { 20 } else { 12 };
                #[allow(clippy::cast_precision_loss)]
                let (duration, time) = if wide {
                    (
                        u64_at(bytes, at)? as f64,
                        u64_at(bytes, at + 8)?.cast_signed() as f64,
                    )
                } else {
                    (
                        f64::from(u32_at(bytes, at)?),
                        f64::from(i32_at(bytes, at + 4)?),
                    )
                };
                if (time - -1.0).abs() < f64::EPSILON {
                    if movie_scale > 0 {
                        delay += duration / f64::from(movie_scale);
                    }
                    continue;
                }
                media_time = time;
                break;
            }
        }
    }
    let mut start = vec![0_f64; count];
    let mut reordered = false;
    for n in 0..count {
        let value = (ticks.get(n).copied().unwrap_or(0.0) - media_time) / scale + delay;
        if let Some(slot) = start.get_mut(n) {
            *slot = value;
        }
        if n > 0 && value < start.get(n - 1).copied().unwrap_or(0.0) {
            reordered = true;
        }
    }
    let tail = if reordered {
        start
            .iter()
            .skip(count.saturating_sub(8))
            .copied()
            .fold(f64::NEG_INFINITY, f64::max)
    } else {
        start.last().copied().unwrap_or(0.0)
    };
    let end = tail + last_delta / scale;
    let order = reordered.then(|| {
        let mut order: Vec<u32> = (0..u32::try_from(count).unwrap_or(u32::MAX)).collect();
        order.sort_by(|a, b| {
            start
                .get(*a as usize)
                .copied()
                .unwrap_or(0.0)
                .total_cmp(&start.get(*b as usize).copied().unwrap_or(0.0))
        });
        order
    });
    let sync = match table(b"stss")? {
        Some(stss) => {
            let many = u32_at(bytes, stss.body + 4)? as usize;
            let mut sync: Vec<u32> = (0..many)
                .map(|n| u32_at(bytes, stss.body + 8 + n * 4).map(|one| one.saturating_sub(1)))
                .collect::<Result<_, _>>()?;
            sync.sort_unstable();
            Some(sync)
        }
        None => None,
    };
    Ok(Some(Track {
        video,
        start,
        offset,
        size: sizes,
        sync,
        order,
        end,
    }))
}

/// The first `n` in [0, length) for which `pass(n)` holds (`pass` false then true), or `length`.
fn search(length: usize, pass: impl Fn(usize) -> bool) -> usize {
    let (mut lo, mut hi) = (0, length);
    while lo < hi {
        let mid = usize::midpoint(lo, hi);
        if pass(mid) {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo
}

/// The decode indices [first, last] of `track` a reader reads to play `from..to`: from the keyframe before it.
fn samples_for(track: &Track, from: f64, to: f64) -> Option<(usize, usize)> {
    if from >= track.end {
        return None;
    }
    let count = track.count();
    let (mut first, last) = match &track.order {
        None => {
            let first = search(count, |n| track.start_at(n) > from).saturating_sub(1);
            let after = search(count, |n| track.start_at(n) >= to);
            if after == 0 || after - 1 < first {
                return None;
            }
            (first, after - 1)
        }
        Some(order) => {
            let mut first = count;
            let mut last: Option<usize> = None;
            for p in 0..count {
                let n = order.get(p).copied().unwrap_or(0) as usize;
                let next = if p + 1 < count {
                    track.start_at(order.get(p + 1).copied().unwrap_or(0) as usize)
                } else {
                    track.end
                };
                if track.start_at(n) < to && next > from {
                    first = first.min(n);
                    last = Some(last.map_or(n, |last| last.max(n)));
                }
            }
            (first, last?)
        }
    };
    if let Some(sync) = &track.sync {
        let at = search(sync.len(), |n| {
            sync.get(n).copied().unwrap_or(u32::MAX) as usize > first
        });
        first = if at > 0 {
            sync.get(at - 1).copied().unwrap_or(0) as usize
        } else {
            0
        };
    } else if !track.video {
        // A sound decoder primes on the sample before.
        first = first.saturating_sub(1);
    }
    Some((first, last))
}

/// The byte ranges ([start, end), sorted, apart) a reader needs to play `from..to` seconds: the head, and each
/// track's samples from the keyframe before `from` through `to`.
pub fn ranges_for(index: &Mp4Index, from: f64, to: f64) -> Vec<(u64, u64)> {
    ranges_with_head(index, from, to, index.head)
}

/// `ranges_for` with the head given (0: only the samples).
pub fn ranges_with_head(index: &Mp4Index, from: f64, to: f64, head: u64) -> Vec<(u64, u64)> {
    let mut ranges: Vec<(u64, u64)> = vec![(0, head)];
    for track in &index.tracks {
        let Some((first, last)) = samples_for(track, from, to.max(from)) else {
            continue;
        };
        let mut open: Option<(u64, u64)> = None;
        for n in first..=last {
            let a = track.offset.get(n).copied().unwrap_or(0);
            let b = a + u64::from(track.size.get(n).copied().unwrap_or(0));
            match open.as_mut() {
                Some(range) if a == range.1 => range.1 = b,
                _ => {
                    if let Some(range) = open.take() {
                        ranges.push(range);
                    }
                    open = Some((a, b));
                }
            }
        }
        if let Some(range) = open {
            ranges.push(range);
        }
    }
    ranges.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (a, b) in ranges {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// The blocks (of `block` bytes each, ascending) a reader needs to play `from..to` seconds.
pub fn blocks_for(index: &Mp4Index, from: f64, to: f64, block: u64) -> Vec<u64> {
    let mut out: Vec<u64> = Vec::new();
    for (a, b) in ranges_for(index, from, to) {
        if b <= a {
            continue;
        }
        let start = (a / block).max(out.last().map_or(0, |last| last + 1));
        for n in start..=(b - 1) / block {
            out.push(n);
        }
    }
    out
}

/// Seconds playable from the cached blocks. Test decode dependencies in
/// decode order, then combine the gaps on the presentation clock (B frames).
/// A track is silent outside its own duration, so it holds nothing back there.
pub fn seconds_here(index: &Mp4Index, here: impl Fn(u64) -> bool, block: u64) -> Vec<(f64, f64)> {
    if block == 0 || !(0..index.head.div_ceil(block)).all(&here) {
        return vec![];
    }
    let mut gaps: Vec<(f64, f64)> = Vec::new();
    for track in &index.tracks {
        let mut ok = Vec::with_capacity(track.count());
        let mut chain = false;
        let mut sync = track.sync.iter().flatten().peekable();
        for (n, (&offset, &size)) in track.offset.iter().zip(&track.size).enumerate() {
            let last = offset.saturating_add(u64::from(size.saturating_sub(1)));
            let has = (offset / block..=last / block).all(&here);
            while sync.peek().is_some_and(|v| (**v as usize) < n) {
                sync.next();
            }
            let key =
                track.sync.is_none() || n == 0 || sync.peek().is_some_and(|v| **v as usize == n);
            chain = has && (key || chain);
            ok.push(chain);
        }
        let decode = |p: usize| {
            track
                .order
                .as_ref()
                .and_then(|order| order.get(p))
                .map_or(p, |n| *n as usize)
        };
        let first_gap = gaps.len();
        for p in 0..track.count() {
            let n = decode(p);
            if ok.get(n) == Some(&true) {
                continue;
            }
            let a = track.start_at(n);
            let b = if p + 1 == track.count() {
                track.end
            } else {
                track.start_at(decode(p + 1))
            };
            if b > a {
                if let Some((_, end)) = gaps
                    .get_mut(first_gap..)
                    .and_then(|spans| spans.last_mut())
                    .filter(|(_, end)| a <= *end + 1e-9)
                {
                    *end = end.max(b);
                } else {
                    gaps.push((a, b));
                }
            }
        }
    }
    gaps.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut result = vec![];
    let mut start = f64::NEG_INFINITY;
    for (a, b) in gaps {
        if a > start {
            result.push((start, a));
        }
        start = start.max(b);
    }
    result.push((start, f64::INFINITY));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playable_seconds_require_the_head_and_every_frame_since_a_key() {
        let video = Track {
            video: true,
            start: vec![0., 2., 1., 3., 4.],
            order: Some(vec![0, 2, 1, 3, 4]),
            offset: vec![10, 20, 30, 40, 50],
            size: vec![10; 5],
            sync: Some(vec![0, 4]),
            end: 5.,
        };
        let audio = Track {
            video: false,
            start: vec![4., 5.],
            order: None,
            offset: vec![60, 70],
            size: vec![10; 2],
            sync: None,
            end: 6.,
        };
        let index = Mp4Index {
            head: 10,
            bytes: 0,
            tracks: vec![video, audio],
        };
        assert!(seconds_here(&index, |n| n != 0, 10).is_empty());
        assert_eq!(
            seconds_here(&index, |n| n != 2, 10),
            [(f64::NEG_INFINITY, 1.), (4., f64::INFINITY)]
        );
        assert_eq!(
            seconds_here(&index, |n| n != 3 && n != 6, 10),
            [(f64::NEG_INFINITY, 1.), (2., 3.), (5., f64::INFINITY)]
        );
    }

    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = u32::try_from(body.len() + 8)
            .unwrap_or(0)
            .to_be_bytes()
            .to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn full(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut with = vec![0, 0, 0, 0];
        with.extend_from_slice(body);
        boxed(kind, &with)
    }

    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|one| one.to_be_bytes()).collect()
    }

    /// A faststart file of one picture track: `count` samples of 100 bytes, one a second, a keyframe every 2.
    pub fn sample_file(count: u32) -> Vec<u8> {
        let ftyp = boxed(b"ftyp", b"isom\0\0\0\0");
        let hdlr = full(b"hdlr", &[0, 0, 0, 0, b'v', b'i', b'd', b'e', 0, 0, 0, 0]);
        let mdhd = full(b"mdhd", &words(&[0, 0, 1000, count * 1000, 0]));
        let stsz = full(b"stsz", &words(&[100, count]));
        let stsc = full(b"stsc", &words(&[1, 1, 1, 1]));
        let stts = full(b"stts", &words(&[1, count, 1000]));
        let keys: Vec<u32> = (0..count).step_by(2).map(|n| n + 1).collect();
        let mut stss_body = words(&[u32::try_from(keys.len()).unwrap_or(0)]);
        stss_body.extend(words(&keys));
        let stss = full(b"stss", &stss_body);
        // The offsets are filled in once the moov's size is known.
        let build = |base: u32| {
            let offsets: Vec<u32> = (0..count).map(|n| base + n * 100).collect();
            let mut stco_body = words(&[count]);
            stco_body.extend(words(&offsets));
            let stco = full(b"stco", &stco_body);
            let stbl = boxed(
                b"stbl",
                &[stsz.clone(), stsc.clone(), stts.clone(), stss.clone(), stco].concat(),
            );
            let minf = boxed(b"minf", &stbl);
            let mdia = boxed(b"mdia", &[mdhd.clone(), hdlr.clone(), minf].concat());
            let trak = boxed(b"trak", &mdia);
            boxed(b"moov", &trak)
        };
        let probe = build(0);
        let base = u32::try_from(ftyp.len() + probe.len() + 8).unwrap_or(0);
        let moov = build(base);
        let mdat = boxed(b"mdat", &vec![7_u8; (count * 100) as usize]);
        [ftyp, moov, mdat].concat()
    }

    #[tokio::test]
    async fn a_tail_index_skips_the_movie_and_invalid_counts_fall_back() {
        let file = sample_file(10);
        let Parsed::Index(index) = parse(&file, file.len() as u64) else {
            panic!("no index")
        };
        let mut tail = [
            &file[..16],
            &file[index.head as usize..],
            &file[16..index.head as usize],
        ]
        .concat();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("late.mov");
        std::fs::write(&path, &tail).unwrap();
        assert_eq!(original::before(&path, 5.1).await, Some(4.));
        assert_eq!(original::before(&path, 8.).await, Some(8.));
        let n = tail.windows(4).position(|s| s == b"stsz").unwrap() + 12;
        tail[n..n + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        let bad = dir.path().join("bad.mov");
        std::fs::write(&bad, &tail).unwrap();
        assert_eq!(original::before(&bad, 8.).await, None);
    }

    #[test]
    fn a_faststart_files_seconds_are_found_in_its_bytes() {
        let file = sample_file(10);
        let Parsed::Index(index) = parse(&file, file.len() as u64) else {
            panic!("no index");
        };
        assert_eq!(index.tracks.len(), 1);
        let head = index.head;
        // Second 5 starts on the keyframe at 4.
        let ranges = ranges_for(&index, 5.0, 6.0);
        assert_eq!(ranges.first(), Some(&(0, head)));
        assert_eq!(ranges.get(1), Some(&(head + 8 + 400, head + 8 + 600)));
        assert_eq!(keyframes(&index), vec![0.0, 2.0, 4.0, 6.0, 8.0]);
        assert!(matches!(
            parse(file.get(..40).unwrap_or(&[]), file.len() as u64),
            Parsed::Need(_)
        ));
        assert!(matches!(parse(b"not an mp4 at all", 17), Parsed::None(_)));
        let blocks = blocks_for(&index, 0.0, 10.0, 256);
        assert_eq!(blocks.first(), Some(&0));
    }
}
