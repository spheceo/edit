//! Words on screen in footage: Apple's Vision text recognition on frames of
//! the light preview, one a second of source, kept per file in its cache dir
//! (`text-v1.json`) like the faces (faces.rs). What it's for: another
//! channel's burned-in calls to action ("SUBSCRIBE", the bell) and logos in a
//! re-upload, which the team wants blurred wherever they show (Corrupt Cop's
//! "Subscribe should be blurred here. This could appear throughout the
//! video"). Off macOS PaddleOCR reads them (`text_model`), kept in its own
//! file (`text-paddle-v1.json`). A sample refused by Vision stays out of the
//! cache so it can be read later.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::samples::{self, Scan};
use serde::{Deserialize, Serialize};

/// Frames looked at per second of source.
pub const RATE: f64 = 1.0;
/// The analysis's file in the media's cache dir; a new method is a new file.
#[cfg(target_os = "macos")]
const FILE: &str = "text-v1.json";
/// PaddleOCR's (off macOS): its own file, never taken for Vision's.
#[cfg(not(target_os = "macos"))]
const FILE: &str = "text-paddle-v1.json";
/// How wide the frames looked at are: a channel's subscribe button reads at this size.
const WIDE: u32 = 960;
/// Text the recogniser is less sure of is ignored.
const SURE: f32 = 0.3;

/// One piece of text seen: its box (x0, y0, x1, y1 as shares of the picture
/// from its top left) and what it says.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Seen {
    pub b: [f64; 4],
    pub t: String,
}

/// The text at each sample index (source seconds × RATE).
pub type Texts = BTreeMap<i64, Vec<Seen>>;

/// Read screen text at the requested samples. This is blocking work.
pub fn detect(source: &Path, size: (u32, u32), indexes: &BTreeSet<i64>) -> Result<Texts, String> {
    // One read per file at a time (faces.rs's locks, under a key of its own).
    let lock = crate::faces::lock_for(&source.with_extension("text"));
    let _held = lock.lock();
    let file = crate::util::media_cache(source).map(|dir| dir.join(FILE));
    samples::fill(
        file,
        indexes,
        cached(source).unwrap_or_default(),
        |missing| look(source, size, missing),
    )
}

fn look(source: &Path, size: (u32, u32), indexes: &[i64]) -> Result<Texts, String> {
    #[cfg(target_os = "macos")]
    let refusals = crate::mac_media::TextRefusals::default();
    let scan = Scan {
        width: WIDE,
        rate: RATE,
        reader_fps: 30.0,
        batch: 300,
        name: "text",
    };
    let out = scan.run(source, size, indexes, |bgra, wide, high| {
        #[cfg(target_os = "macos")]
        let Some(lines) = refusals.read(crate::mac_media::text(bgra, wide, high, false), true)
        else {
            return Ok(None);
        };
        #[cfg(not(target_os = "macos"))]
        let lines = crate::text_model::text(bgra, wide, high)?;
        let seen = lines
            .into_iter()
            .filter(|(_, sure, _)| *sure >= SURE)
            .map(|(b, _, t)| Seen {
                b: b.map(|value| (f64::from(value).clamp(0.0, 1.0) * 1000.0).round() / 1000.0),
                t,
            })
            .collect();
        Ok(Some(seen))
    })?;
    #[cfg(target_os = "macos")]
    refusals.finish("screen text", source)?;
    Ok(out)
}

/// The widest frame `read_at` decodes.
const AT_MOST_WIDE: u32 = 1920;

/// The words in `region` (x0, y0, x1, y1 as shares of the picture) of the
/// frames at `times` (source seconds, each the file's own frame there at
/// `fps`, its rate) of `source` (`size` its picture size), read at the file's
/// own size up to 1920 wide: small text a 960-wide frame loses, a bodycam's
/// clock in its corner (the server's camera_clock.ts, which keeps what it
/// reads). Boxes are shares of the whole picture, in `times`' order. On a
/// Mac, at Vision's accurate level (`mac_media::text`).
/// Blocking: call from spawn_blocking.
pub fn read_at(
    source: &Path,
    (width, height): (u32, u32),
    fps: f64,
    region: [f64; 4],
    times: &[f64],
) -> Result<Vec<Vec<Seen>>, String> {
    let cut = Cut::of((width, height), region)?;
    // Read in time order, a stretch per thread, then put back in the order asked.
    let mut order: Vec<usize> = (0..times.len()).collect();
    let time = |at: usize| times.get(at).copied().unwrap_or(0.0);
    order.sort_by(|a, b| time(*a).total_cmp(&time(*b)));
    let parts = order.len().div_ceil(8).clamp(1, 3);
    let chunk = order.len().div_ceil(parts).max(1);
    // Each time's index in `times` and what was read there.
    type Part = Vec<(usize, Vec<Seen>)>;
    #[cfg(target_os = "macos")]
    let refusals = crate::mac_media::TextRefusals::default();
    let read = |part: &[usize]| -> Result<Part, String> {
        let mut reader = crate::render::VideoReader::analysis_at(source, cut.wide, cut.high, fps);
        let mut crop = Vec::new();
        let mut out = Vec::with_capacity(part.len());
        for &at in part {
            cut.crop(reader.frame_at(time(at).max(0.0))?, &mut crop)?;
            let lines = lines_in(&crop, cut.w, cut.h);
            #[cfg(target_os = "macos")]
            let lines = refusals.read(lines, true).unwrap_or_default();
            #[cfg(not(target_os = "macos"))]
            let lines = lines?;
            let seen = cut.seen(lines);
            out.push((at, seen));
        }
        Ok(out)
    };
    let results: Vec<Result<Part, String>> = std::thread::scope(|scope| {
        let reads: Vec<_> = order
            .chunks(chunk)
            .map(|part| {
                scope.spawn(move || {
                    crate::util::background_thread();
                    read(part)
                })
            })
            .collect();
        reads
            .into_iter()
            .map(|read| {
                read.join()
                    .unwrap_or_else(|_| Err("text finder crashed".into()))
            })
            .collect()
    });
    let mut out = vec![Vec::new(); times.len()];
    for result in results {
        for (at, seen) in result? {
            if let Some(slot) = out.get_mut(at) {
                *slot = seen;
            }
        }
    }
    #[cfg(target_os = "macos")]
    refusals.finish("screen text", source)?;
    Ok(out)
}

/// A region of the frames read for words: the frame's size as decoded (up to
/// AT_MOST_WIDE across) and the region's pixels in it.
#[derive(Clone, Copy)]
struct Cut {
    wide: u32,
    high: u32,
    x0: usize,
    y0: usize,
    w: usize,
    h: usize,
}

impl Cut {
    fn of((width, height): (u32, u32), region: [f64; 4]) -> Result<Self, String> {
        let wide = AT_MOST_WIDE.min(width.max(2)) & !1;
        let high = ((f64::from(wide) * f64::from(height.max(1)) / f64::from(width.max(1))).round()
            as u32
            & !1)
            .max(2);
        let share = |value: f64| value.clamp(0.0, 1.0);
        let x0 = (share(region[0]) * f64::from(wide)).floor() as usize;
        let y0 = (share(region[1]) * f64::from(high)).floor() as usize;
        let x1 = ((share(region[2]) * f64::from(wide)).ceil() as usize).min(wide as usize);
        let y1 = ((share(region[3]) * f64::from(high)).ceil() as usize).min(high as usize);
        if x1 < x0 + 8 || y1 < y0 + 8 {
            return Err("the region to read is too small".to_owned());
        }
        Ok(Self {
            wide,
            high,
            x0,
            y0,
            w: x1 - x0,
            h: y1 - y0,
        })
    }

    /// The region's pixels out of a decoded frame.
    fn crop(&self, bgra: &[u8], into: &mut Vec<u8>) -> Result<(), String> {
        into.resize(self.w * self.h * 4, 0);
        let stride = self.wide as usize * 4;
        for (row, line) in into.chunks_exact_mut(self.w * 4).enumerate() {
            let from = (self.y0 + row) * stride + self.x0 * 4;
            let Some(pixels) = bgra.get(from..from + self.w * 4) else {
                return Err("the frame is smaller than its size".to_owned());
            };
            line.copy_from_slice(pixels);
        }
        Ok(())
    }

    /// The lines read in the region (boxes as its shares), sure enough, as shares of the whole picture.
    fn seen(&self, lines: Vec<Line>) -> Vec<Seen> {
        let to_frame = |value: f32, from: usize, across: usize, whole: u32| {
            let at =
                (from as f64 + f64::from(value).clamp(0.0, 1.0) * across as f64) / f64::from(whole);
            (at * 1000.0).round() / 1000.0
        };
        lines
            .into_iter()
            .filter(|(_, sure, _)| *sure >= SURE)
            .map(|(b, _, t)| Seen {
                b: [
                    to_frame(b[0], self.x0, self.w, self.wide),
                    to_frame(b[1], self.y0, self.h, self.high),
                    to_frame(b[2], self.x0, self.w, self.wide),
                    to_frame(b[3], self.y0, self.h, self.high),
                ],
                t,
            })
            .collect()
    }
}

/// A line read: its box (shares of what was read), how sure, its words.
type Line = ([f32; 4], f32, String);

/// The lines in a `w`×`h` BGRA crop, at Vision's accurate level on a Mac (a
/// clock's every digit), PaddleOCR elsewhere.
fn lines_in(crop: &[u8], w: usize, h: usize) -> Result<Vec<Line>, String> {
    #[cfg(target_os = "macos")]
    return crate::mac_media::text(crop, w as u32, h as u32, true);
    #[cfg(not(target_os = "macos"))]
    return crate::text_model::text(crop, w as u32, h as u32);
}

/// The text read in `source` so far, without looking at anything new (the audit).
pub fn cached(source: &Path) -> Option<Texts> {
    samples::cached(source, FILE)
}
