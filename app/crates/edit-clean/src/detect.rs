//! Finding things to remove.
//!
//! **Static overlays** (`detect`): text in the same place for the whole video, like a
//! channel watermark. From frames sampled across the video:
//!
//! 1. Median frame: each pixel's middle value. Moving things fade; static things stay.
//! 2. Edge persistence: how often each pixel is an edge. Static things score high.
//! 3. Text finding (supplied by a backend, e.g. OCR) on the median frame.
//! 4. Each text box's persistent edges become that detection's pixel mask.
//!
//! **Text that comes and goes** (`detect_text`): subtitles, name tags. From text boxes
//! found in frames scanned through the video:
//!
//! 1. Boxes in the same place in consecutive scans form a span (one subtitle, start to end).
//! 2. Spans in overlapping places form one detection (all bottom subtitles = `subs1`).
//! 3. Anything on screen most of the video is left to the static detector.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::mask::{grow, overlaps, union, Rect};
use crate::{Frame, Gray, Result};

/// What kind of thing a detection is. Its name is used in IDs (`logo1`) and selectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Watermarks and channel logos: static for the whole video.
    Logo,
    /// Subtitles and captions.
    Subs,
    /// Other on-screen text.
    Text,
}

impl Kind {
    /// Canonical lowercase label (`"logo"`, `"subs"`, `"text"`).
    pub fn label(self) -> &'static str {
        match self {
            Kind::Logo => "logo",
            Kind::Subs => "subs",
            Kind::Text => "text",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// A text box found in an image, in pixels (origin top-left, end exclusive).
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TextBox {
    pub text: String,
    pub confidence: f32,
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
}

/// One thing found in the video that can be removed.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Detection {
    pub kind: Kind,
    /// Human-friendly name: kind + number, e.g. `logo1`.
    pub id: String,
    /// Short stable fingerprint of kind, position and text, e.g. `a3f9`.
    pub hash: String,
    /// What it says, if it's text.
    #[serde(default)]
    pub text: String,
    /// Bounding box (x0, y0, x1, y1) in frame pixels.
    pub bbox: (usize, usize, usize, usize),
    /// Frame size the detection was made at.
    pub frame: (usize, usize),
    /// Static overlays: luma pixel indices covered (what removal touches).
    #[serde(default)]
    pub pixels: Vec<usize>,
    /// Text that comes and goes: when and where it's on screen. Empty for static overlays.
    #[serde(default)]
    pub spans: Vec<Span>,
}

/// One appearance of a piece of text: on screen from `start` to `end` seconds, inside `bbox`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct Span {
    pub start: f64,
    pub end: f64,
    pub bbox: (usize, usize, usize, usize),
}

impl Detection {
    /// Whether a selector (`logo`, `logo1` or a hash like `a3f9`) refers to this detection.
    pub fn matches(&self, selector: &str) -> bool {
        selector == self.id || selector == self.hash || selector == self.kind.to_string()
    }

    /// The same detection at another frame size: its box, its spans' boxes and its covered
    /// pixels (each pixel of the new size covered when the pixel it falls on at the old size
    /// was). Edit detects at 960 px wide and removes at the source's size; the pixel indices
    /// were read as the source's, so the math un-blend learned and changed the wrong pixels
    /// and left logos and watermarks on (Dec 2, Cuffed & Caught at 1080p).
    pub fn at_size(&self, (w, h): (usize, usize)) -> Detection {
        let (fw, fh) = self.frame;
        if (fw, fh) == (w, h) || fw == 0 || fh == 0 || w == 0 || h == 0 {
            return self.clone();
        }
        let scale = |(x0, y0, x1, y1): (usize, usize, usize, usize)| {
            (
                (x0 * w / fw).min(w),
                (y0 * h / fh).min(h),
                (x1 * w).div_ceil(fw).min(w),
                (y1 * h).div_ceil(fh).min(h),
            )
        };
        let pixels = if self.pixels.is_empty() {
            Vec::new()
        } else {
            let mut covered = vec![false; fw * fh];
            let (mut min_x, mut min_y, mut max_x, mut max_y) = self.bbox;
            for &i in &self.pixels {
                if let Some(c) = covered.get_mut(i) {
                    *c = true;
                    let (px, py) = (i % fw, i / fw);
                    min_x = min_x.min(px);
                    min_y = min_y.min(py);
                    max_x = max_x.max(px + 1);
                    max_y = max_y.max(py + 1);
                }
            }
            let (x0, y0, x1, y1) = scale((min_x, min_y, max_x.min(fw), max_y.min(fh)));
            let mut out = Vec::new();
            for y in y0..y1 {
                let sy = (y * fh / h).min(fh - 1);
                for x in x0..x1 {
                    let sx = (x * fw / w).min(fw - 1);
                    if covered[sy * fw + sx] {
                        out.push(y * w + x);
                    }
                }
            }
            out
        };
        Detection {
            bbox: scale(self.bbox),
            frame: (w, h),
            pixels,
            spans: self
                .spans
                .iter()
                .map(|s| Span {
                    bbox: scale(s.bbox),
                    ..*s
                })
                .collect(),
            ..self.clone()
        }
    }
}

/// An edge is a brightness jump bigger than this (0–255).
const EDGE_MIN: i32 = 24;
/// A pixel is static if it's an edge in at least this share of sampled frames.
const PERSIST_SHARE: f32 = 0.72;
/// Minimum ratio of persistent edges to median single-frame edges inside a box:
/// stricter in the bottom subtitle band (so changing captions never become static logos)
/// and gentler higher up (so faint semi-transparent watermarks over busy scenes still pass).
const STATIC_EDGE_STABILITY_SUB_BAND: f32 = 0.36;
const STATIC_EDGE_STABILITY_DEFAULT: f32 = 0.16;
/// Padding around a text box when collecting its edges, and growth of the final mask.
const BOX_PAD: usize = 6;
const MASK_GROW: usize = 3;

/// Whether a static HUD text box looks like an authentic bodycam / dashcam stamp (camera brand,
/// unit serial, date/time, or GPS coordinates) that should stay untouched by default.
///
/// Only matches compact HUD text sitting in the narrow top/bottom camera-stamp strips, so large
/// channel watermarks like "BODYCAM SUMMIT" or editorial labels like "Actual case footage" are
/// never mistaken for camera metadata.
pub fn is_camera_stamp(text: &str, bbox: Rect, (w, h): (usize, usize)) -> bool {
    if w == 0 || h == 0 {
        return false;
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let bh = bbox.3.saturating_sub(bbox.1) as f32 / h as f32;
    let yc = ((bbox.1 + bbox.3) as f32 * 0.5) / h as f32;
    let in_top_hud = yc < 0.12 && bh < 0.068;
    let in_bottom_hud = yc > 0.91 && bh < 0.062;
    if !in_top_hud && !in_bottom_hud {
        return false;
    }

    let upper = trimmed.to_ascii_uppercase();

    // 1. Date / timestamp / timezone patterns (e.g. "2024-10-16 14:10:38 -0500", "09/26/2025 11:27:45").
    if has_date_or_time(&upper) {
        return true;
    }

    // 2. GPS coordinates (e.g. "N39.912674 W93.964012").
    if has_gps_coords(&upper) {
        return true;
    }

    // 3. Hardware camera brand / HUD headers.
    const BRAND_PREFIXES: &[&str] = &[
        "AXON",
        "MOTOROLA",
        "WATCHGUARD",
        "GETAC",
        "PANASONIC",
        "VIEVU",
        "COBAN",
        "DIGITAL ALLY",
        "PRO-VISION",
        "UTILITY",
        "BWC",
        "DASHCAM",
        "IN-CAR",
    ];
    if BRAND_PREFIXES.iter().any(|p| upper.contains(p)) {
        return true;
    }

    // "BODYCAM 4", "BODYCAM 1", or OCR-garbled "BODYCAML4TIONS" in the narrow top HUD strip,
    // while NOT matching channel names like "BODYCAM SUMMIT" or "BODYCAM WATCH".
    if let Some(rest) = upper.strip_prefix("BODYCAM") {
        let rest = rest.trim();
        if rest.is_empty() || rest.chars().any(|c| c.is_ascii_digit()) {
            return true;
        }
    }
    if let Some(rest) = upper.strip_prefix("CAM") {
        let rest = rest.trim_start_matches([' ', '#', '-', '_']);
        if rest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            return true;
        }
    }

    // 4. Compact camera serial / unit / officer code in the very top/bottom HUD strip
    //    (e.g. "BWL7-045834", "D01AQ3501", "X81048392").
    let tokens: Vec<&str> = upper.split_whitespace().collect();
    if !tokens.is_empty() && tokens.len() <= 2 && bh < 0.055 {
        let all_codes = tokens.iter().all(|t| {
            let digits = t.chars().filter(|c| c.is_ascii_digit()).count();
            let alpha = t.chars().filter(|c| c.is_ascii_alphabetic()).count();
            let valid = t
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.' | '/'));
            valid && digits >= 2 && (alpha > 0 || t.len() >= 5)
        });
        if all_codes {
            return true;
        }
    }

    false
}

fn has_date_or_time(s: &str) -> bool {
    let bytes = s.as_bytes();
    // Look for HH:MM or YYYY-MM-DD / MM/DD/YYYY style digit runs with ':' or '-'/'/'.
    let mut colon_digits = 0usize;
    let mut date_seps = 0usize;
    for i in 1..bytes.len().saturating_sub(1) {
        if bytes[i] == b':' && bytes[i - 1].is_ascii_digit() && bytes[i + 1].is_ascii_digit() {
            colon_digits += 1;
        }
        if (bytes[i] == b'-' || bytes[i] == b'/')
            && bytes[i - 1].is_ascii_digit()
            && bytes[i + 1].is_ascii_digit()
        {
            date_seps += 1;
        }
    }
    if colon_digits >= 1 && (colon_digits >= 2 || date_seps >= 1 || s.contains("00")) {
        return true;
    }
    if date_seps >= 2 {
        return true;
    }
    // Timezone offset like -0500 / +0000 alongside digits.
    let digit_count = s.chars().filter(|c| c.is_ascii_digit()).count();
    if digit_count >= 6
        && (s.contains("UTC")
            || s.contains("GMT")
            || s.contains("EST")
            || s.contains("CST")
            || s.contains("MST")
            || s.contains("PST")
            || s.contains("EDT")
            || s.contains("CDT"))
    {
        return true;
    }
    false
}

fn has_gps_coords(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut hits = 0usize;
    for i in 0..bytes.len().saturating_sub(4) {
        if matches!(bytes[i], b'N' | b'S' | b'E' | b'W') && bytes[i + 1].is_ascii_digit() {
            let tail = &bytes[i + 1..];
            if let Some(dot) = tail.iter().position(|&b| b == b'.') {
                if (1..=3).contains(&dot)
                    && tail[..dot].iter().all(u8::is_ascii_digit)
                    && tail[dot + 1..]
                        .iter()
                        .take(3)
                        .filter(|b| b.is_ascii_digit())
                        .count()
                        >= 3
                {
                    hits += 1;
                }
            }
        }
    }
    hits >= 1
}

/// Find static overlays in frames sampled across a video, filtering authentic bodycam camera stamps.
pub fn detect(
    frames: &[Frame],
    find_text: impl Fn(&Gray) -> Result<Vec<TextBox>>,
) -> Result<Vec<Detection>> {
    Ok(detect_with_ignored(frames, find_text)?.0)
}

/// Find static overlays and return `(detections, ignored_camera_stamp_boxes)`.
///
/// Passing `ignored_camera_stamp_boxes` to [`detect_text_with_options`] ensures ticking camera
/// timestamps and GPS coordinates aren't re-detected as timed subtitles or text.
pub fn detect_with_ignored(
    frames: &[Frame],
    find_text: impl Fn(&Gray) -> Result<Vec<TextBox>>,
) -> Result<(Vec<Detection>, Vec<Rect>)> {
    let Some(first) = frames.first() else {
        return Ok((vec![], vec![]));
    };
    let (w, h) = (first.w, first.h);
    let (persistent, median, frame_edges) = static_layers(frames);

    let mut boxes = find_text(&median)?;
    boxes.sort_by_key(|b| (b.y0, b.x0));

    let mut ignored: Vec<Rect> = Vec::new();
    let mut raw_candidates: Vec<(Rect, String, Vec<bool>)> = Vec::new();

    for b in boxes {
        let bb = (b.x0, b.y0, b.x1, b.y1);
        if is_camera_stamp(&b.text, bb, (w, h)) {
            let pad = 2usize;
            ignored.push((
                b.x0.saturating_sub(pad),
                b.y0.saturating_sub(pad),
                (b.x1 + pad).min(w),
                (b.y1 + pad).min(h),
            ));
            continue;
        }

        // Reject changing subtitles that left blurry ghost edges in the median frame:
        // stricter in the bottom subtitle band, gentler higher up for faint watermarks.
        let yc = (b.y0 + b.y1) / 2;
        let min_stability = if yc > h * 83 / 100 {
            STATIC_EDGE_STABILITY_SUB_BAND
        } else {
            STATIC_EDGE_STABILITY_DEFAULT
        };
        let stability = box_edge_stability(&persistent, &frame_edges, w, h, bb);
        if stability < min_stability {
            continue;
        }

        let line_h = b.y1.saturating_sub(b.y0).max(8);
        let box_pad = BOX_PAD + line_h / 4;
        // Expand horizontally into adjacent persistent edges of the same line (e.g. if OCR read
        // "daily" but missed the faint "dose" right beside it), while keeping vertical reach
        // tight so a central watermark never leaks down into the bottom subtitle band.
        let search_x = (line_h * 5).min(w / 3);
        let search_y = box_pad.min(12);
        let search_area = (
            b.x0.saturating_sub(search_x),
            b.y0.saturating_sub(search_y),
            (b.x1 + search_x).min(w),
            (b.y1 + search_y).min(h),
        );
        let seed_area = (
            b.x0.saturating_sub(box_pad),
            b.y0.saturating_sub(box_pad),
            (b.x1 + box_pad).min(w),
            (b.y1 + box_pad).min(h),
        );
        let bridge_x = (line_h * 2 / 3).clamp(6, 26);
        let bridge_y = (line_h / 6).clamp(2, 6);
        let collected = collect_connected_persistent(
            &persistent,
            w,
            h,
            seed_area,
            search_area,
            bridge_x,
            bridge_y,
            &ignored,
        );
        if !collected.iter().any(|&v| v) {
            continue;
        }
        let mut mask = grow(&collected, w, h, MASK_GROW);
        let mask_bbox = mask_bounds(&mask, w, h).unwrap_or(seed_area);
        let fill_area = (
            mask_bbox.0.saturating_sub(2),
            mask_bbox.1.saturating_sub(2),
            (mask_bbox.2 + 2).min(w),
            (mask_bbox.3 + 2).min(h),
        );
        fill_holes(&mut mask, w, fill_area);
        let final_bbox = union(bb, mask_bounds(&mask, w, h).unwrap_or(bb));
        raw_candidates.push((final_bbox, b.text, mask));
    }

    // Merge closely stacked or adjacent static overlay pieces (e.g. two lines of one watermark
    // like "daily dose" + "of crime") into a single detection so removal processes them cleanly
    // in one pass with no seam between lines.
    let mut merged: Vec<(Rect, Vec<String>, Vec<bool>)> = Vec::new();
    for (bb, text, mask) in raw_candidates {
        if let Some(pos) = merged
            .iter()
            .position(|(mbb, _, _)| should_merge_static(*mbb, bb))
        {
            merged[pos].0 = union(merged[pos].0, bb);
            if !text.is_empty() && !merged[pos].1.iter().any(|t| t == &text) {
                merged[pos].1.push(text);
            }
            for (dst, src) in merged[pos].2.iter_mut().zip(mask.iter()) {
                *dst |= *src;
            }
        } else {
            merged.push((bb, vec![text], mask));
        }
    }
    // Transitive merge in case a third box bridges two earlier ones.
    while let Some((a, b)) = (0..merged.len())
        .flat_map(|a| (a + 1..merged.len()).map(move |b| (a, b)))
        .find(|&(a, b)| should_merge_static(merged[a].0, merged[b].0))
    {
        let (bb, texts, mask) = merged.swap_remove(b);
        merged[a].0 = union(merged[a].0, bb);
        for t in texts {
            if !t.is_empty() && !merged[a].1.iter().any(|e| e == &t) {
                merged[a].1.push(t);
            }
        }
        for (dst, src) in merged[a].2.iter_mut().zip(mask.iter()) {
            *dst |= *src;
        }
    }
    merged.sort_by_key(|(bb, _, _)| (bb.1, bb.0));

    let mut detections = Vec::new();
    for (bb, texts, mask) in merged {
        let pixels: Vec<usize> = (0..w * h).filter(|&i| mask[i]).collect();
        if pixels.is_empty() {
            continue;
        }
        let kind = Kind::Logo;
        let number = detections
            .iter()
            .filter(|d: &&Detection| d.kind == kind)
            .count()
            + 1;
        let text = texts.join(" / ");
        detections.push(Detection {
            hash: fingerprint(&[
                &kind.to_string(),
                &text,
                &format!("{},{},{},{}", bb.0, bb.1, bb.2, bb.3),
            ]),
            id: format!("{kind}{number}"),
            kind,
            text,
            bbox: bb,
            frame: (w, h),
            pixels,
            spans: vec![],
        });
    }
    Ok((detections, ignored))
}

fn should_merge_static(a: Rect, b: Rect) -> bool {
    if overlaps(a, b) {
        return true;
    }
    let ah = a.3.saturating_sub(a.1);
    let bh = b.3.saturating_sub(b.1);
    let min_h = ah.min(bh).max(8);
    let max_h = ah.max(bh).max(8);
    // Reject merging wildly different heights (e.g. a huge banner and a tiny icon far away).
    if max_h > min_h * 3 {
        return false;
    }
    let dx = b.0.saturating_sub(a.2).max(a.0.saturating_sub(b.2));
    let dy = b.1.saturating_sub(a.3).max(a.1.saturating_sub(b.3));
    // Vertically stacked lines of one logo/watermark (overlapping horizontally, small vertical gap).
    let horiz_overlap = a.2.min(b.2).saturating_sub(a.0.max(b.0));
    if horiz_overlap >= min_h / 2 && dy <= min_h.max(14) {
        return true;
    }
    // Same-line adjacent words of one logo/label.
    let vert_overlap = a.3.min(b.3).saturating_sub(a.1.max(b.1));
    if vert_overlap >= min_h / 2 && dx <= min_h * 2 {
        return true;
    }
    false
}

fn box_edge_stability(
    persistent: &[bool],
    frame_edges: &[Vec<bool>],
    w: usize,
    h: usize,
    bb: Rect,
) -> f32 {
    if frame_edges.is_empty() {
        return 1.0;
    }
    let x0 = bb.0.min(w);
    let y0 = bb.1.min(h);
    let x1 = bb.2.min(w);
    let y1 = bb.3.min(h);
    let mut p_cnt = 0usize;
    for y in y0..y1 {
        let row = y * w;
        for x in x0..x1 {
            if persistent[row + x] {
                p_cnt += 1;
            }
        }
    }
    if p_cnt == 0 {
        return 0.0;
    }
    let mut per_frame: Vec<usize> = frame_edges
        .iter()
        .map(|fe| {
            let mut c = 0usize;
            for y in y0..y1 {
                let row = y * w;
                for x in x0..x1 {
                    if fe[row + x] {
                        c += 1;
                    }
                }
            }
            c
        })
        .collect();
    let mid = per_frame.len() / 2;
    let med = *per_frame.select_nth_unstable(mid).1;
    if med == 0 {
        return 0.0;
    }
    (p_cnt as f32 / med as f32).min(1.0)
}

#[allow(clippy::too_many_arguments)]
fn collect_connected_persistent(
    persistent: &[bool],
    w: usize,
    h: usize,
    seed: Rect,
    search: Rect,
    bridge_x: usize,
    bridge_y: usize,
    ignored: &[Rect],
) -> Vec<bool> {
    let mut out = vec![false; w * h];
    let mut queue: Vec<(usize, usize)> = Vec::new();
    let is_ignored = |x: usize, y: usize| {
        ignored
            .iter()
            .any(|r| x >= r.0 && x < r.2 && y >= r.1 && y < r.3)
    };
    for y in seed.1..seed.3.min(h) {
        let row = y * w;
        for x in seed.0..seed.2.min(w) {
            if persistent[row + x] && !is_ignored(x, y) {
                out[row + x] = true;
                queue.push((x, y));
            }
        }
    }
    // Expand to nearby persistent pixels within `search` using an anisotropic bridge so adjacent
    // letters/words of the same static watermark (e.g. "dose" beside "daily") are captured.
    while let Some((cx, cy)) = queue.pop() {
        let x0 = cx.saturating_sub(bridge_x).max(search.0);
        let x1 = (cx + bridge_x + 1).min(search.2).min(w);
        let y0 = cy.saturating_sub(bridge_y).max(search.1);
        let y1 = (cy + bridge_y + 1).min(search.3).min(h);
        for ny in y0..y1 {
            let row = ny * w;
            for nx in x0..x1 {
                let idx = row + nx;
                if persistent[idx] && !out[idx] && !is_ignored(nx, ny) {
                    out[idx] = true;
                    queue.push((nx, ny));
                }
            }
        }
    }
    out
}

fn mask_bounds(mask: &[bool], w: usize, h: usize) -> Option<Rect> {
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0usize, 0usize);
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            if mask[row + x] {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1, y1))
}

/// Text must be seen in at least this many scans in a row: shorter blips are usually
/// text-like texture (labels, reflections), and real subtitles stay up for a second or more.
const MIN_SCANS: usize = 3;
/// Shorter minimum for bottom-band subtitles so brisk 1.5–2 s lines are caught reliably.
const MIN_SUB_SCANS: usize = 2;
/// Boxes overlapping by at least this share of their union are the same text.
const SAME_TEXT: f64 = 0.5;
/// Text seen in less than this share of scans counts as coming and going.
const TRANSIENT_SHARE: f64 = 0.55;

/// Find text that comes and goes, from text boxes found in frames scanned through the video
/// (`scans`: time in seconds, boxes found then). `statics` are skipped. `step` is the time
/// between scans; spans are widened by half of it each side, so nothing is cut short.
pub fn detect_text(
    scans: &[(f64, Vec<TextBox>)],
    step: f64,
    frame: (usize, usize),
    statics: &[Detection],
) -> Vec<Detection> {
    let max_t = scans.last().map_or(0.0, |(t, _)| *t + step.max(0.0));
    detect_text_with_options(scans, step, max_t, frame, statics, &[])
}

/// Same as [`detect_text`], plus `duration` clamping and `ignored` boxes (e.g. bodycam camera
/// stamps) that must never become timed detections.
pub fn detect_text_with_options(
    scans: &[(f64, Vec<TextBox>)],
    step: f64,
    duration: f64,
    frame: (usize, usize),
    statics: &[Detection],
    ignored: &[Rect],
) -> Vec<Detection> {
    let safe_step = if step.is_finite() && step > 0.0 {
        step
    } else {
        1.0
    };
    let area = |r: Rect| ((r.2 - r.0) * (r.3 - r.1)) as f64;
    let same = |a: Rect, b: Rect| {
        let i = (a.2.min(b.2).saturating_sub(a.0.max(b.0))
            * a.3.min(b.3).saturating_sub(a.1.max(b.1))) as f64;
        i >= SAME_TEXT * (area(a) + area(b) - i)
    };
    let mostly_inside = |inner: Rect, outer: Rect, min_share: f64| -> bool {
        let ix = inner.2.min(outer.2).saturating_sub(inner.0.max(outer.0));
        let iy = inner.3.min(outer.3).saturating_sub(inner.1.max(outer.1));
        let inter = (ix * iy) as f64;
        let inner_area = area(inner).max(1.0);
        inter >= min_share * inner_area
    };
    let is_bottom_sub = |r: Rect| (r.1 + r.3) / 2 > frame.1 * 62 / 100;

    // 1. Spans: one per piece of text on screen. Within each scan, merge multi-line subtitle
    //    lines stacked right on top of each other so a 2-line caption becomes one clean box.
    struct Open {
        span: Span,
        last: Rect,
        seen: usize,
        missed: usize,
    }
    let mut open: Vec<Open> = vec![];
    let mut spans: Vec<(Span, usize)> = vec![];
    for (t, boxes) in scans {
        let mut frame_rects: Vec<Rect> = Vec::with_capacity(boxes.len());
        for b in boxes {
            let bb = (b.x0, b.y0, b.x1, b.y1);
            if statics.iter().any(|d| mostly_inside(bb, d.bbox, 0.45))
                || ignored.iter().any(|&r| mostly_inside(bb, r, 0.40))
                || (!b.text.is_empty() && is_camera_stamp(&b.text, bb, frame))
            {
                continue;
            }
            frame_rects.push(bb);
        }
        // Merge stacked/adjacent subtitle lines on the same frame in the bottom subtitle band,
        // without crossing into any ignored camera stamp (e.g. bottom-left GPS coordinates).
        let merged_rects = merge_same_frame_subtitles(frame_rects, frame, ignored);

        let mut next: Vec<Open> = vec![];
        for bb in merged_rects {
            match open.iter().position(|o| same(o.last, bb)) {
                Some(k) => {
                    let mut o = open.swap_remove(k);
                    (o.span.end, o.span.bbox, o.last, o.seen, o.missed) =
                        (*t, union(o.span.bbox, bb), bb, o.seen + 1, 0);
                    next.push(o);
                }
                None => next.push(Open {
                    span: Span {
                        start: *t,
                        end: *t,
                        bbox: bb,
                    },
                    last: bb,
                    seen: 1,
                    missed: 0,
                }),
            }
        }
        for mut o in open.drain(..) {
            if o.missed == 0 {
                o.missed = 1;
                next.push(o);
            } else {
                spans.push((o.span, o.seen));
            }
        }
        open = next;
    }
    spans.extend(open.drain(..).map(|o| (o.span, o.seen)));
    let total = scans.len().max(1) as f64;
    let max_end = if duration.is_finite() && duration > 0.0 {
        duration
    } else {
        f64::INFINITY
    };
    let widen = |mut s: Span| {
        s.start = (s.start - safe_step / 2.0).max(0.0);
        s.end = (s.end + safe_step / 2.0).min(max_end);
        s
    };
    // Keep spans that come and go, OR bottom-band subtitles (which can stay on screen almost
    // continuously on short clips while the words keep changing).
    spans.retain(|(s, n)| (*n as f64) < TRANSIENT_SHARE * total || is_bottom_sub(s.bbox));
    let (long, brief): (Vec<_>, Vec<_>) = spans.into_iter().partition(|(s, n)| {
        let min_req = if is_bottom_sub(s.bbox) {
            MIN_SUB_SCANS
        } else {
            MIN_SCANS
        };
        *n >= min_req
    });

    // 2. Group spans whose boxes overlap into one detection each, merging groups that grow
    //    into each other.
    let mut groups: Vec<(Rect, Vec<Span>)> = vec![];
    for (s, _) in long {
        let s = widen(s);
        match groups.iter().position(|(area, _)| overlaps(*area, s.bbox)) {
            Some(g) => {
                groups[g].0 = union(groups[g].0, s.bbox);
                groups[g].1.push(s);
            }
            None => groups.push((s.bbox, vec![s])),
        }
    }
    while let Some((a, b)) = (0..groups.len())
        .flat_map(|a| (a + 1..groups.len()).map(move |b| (a, b)))
        .find(|&(a, b)| overlaps(groups[a].0, groups[b].0))
    {
        let (area, spans) = groups.swap_remove(b);
        groups[a].0 = union(groups[a].0, area);
        groups[a].1.extend(spans);
    }
    // A brief blip inside or vertically adjacent to an established subtitle group is that
    // subtitle too (e.g. a quick 1-second 3rd line), not background texture.
    let sub_pad = (frame.1 / 18).max(20);
    for (s, _) in brief {
        let expanded = (
            s.bbox.0,
            s.bbox.1.saturating_sub(sub_pad),
            s.bbox.2,
            (s.bbox.3 + sub_pad).min(frame.1),
        );
        if let Some(g) = groups.iter_mut().find(|(area, _)| {
            overlaps(*area, s.bbox) || (is_bottom_sub(s.bbox) && overlaps(*area, expanded))
        }) {
            g.0 = union(g.0, s.bbox);
            g.1.push(widen(s));
        }
    }
    for (_, spans) in &mut groups {
        spans.sort_by(|a, b| a.start.total_cmp(&b.start));
    }
    groups.sort_by(|a, b| a.1[0].start.total_cmp(&b.1[0].start));

    let mut detections: Vec<Detection> = vec![];
    for (area, spans) in groups {
        let kind = if (area.1 + area.3) / 2 > frame.1 * 2 / 3 {
            Kind::Subs
        } else {
            Kind::Text
        };
        let number = detections.iter().filter(|d| d.kind == kind).count() + 1;
        let rounded = format!(
            "{},{},{},{}",
            area.0 / 32,
            area.1 / 32,
            area.2 / 32,
            area.3 / 32
        );
        detections.push(Detection {
            hash: fingerprint(&[&kind.to_string(), &rounded]),
            id: format!("{kind}{number}"),
            kind,
            text: String::new(),
            bbox: area,
            frame,
            pixels: vec![],
            spans,
        });
    }
    detections
}

/// Merge stacked / same-line subtitle boxes within one scan frame (bottom subtitle band only),
/// so a two-line caption becomes one tight box rather than splitting into competing spans.
fn merge_same_frame_subtitles(
    mut rects: Vec<Rect>,
    frame: (usize, usize),
    ignored: &[Rect],
) -> Vec<Rect> {
    let sub_y = frame.1 * 62 / 100;
    let max_vgap = (frame.1 / 20).max(16);
    let max_hgap = (frame.0 / 24).max(20);
    let mut changed = true;
    while changed {
        changed = false;
        'outer: for i in 0..rects.len() {
            let a = rects[i];
            if (a.1 + a.3) / 2 <= sub_y {
                continue;
            }
            for j in (i + 1)..rects.len() {
                let b = rects[j];
                if (b.1 + b.3) / 2 <= sub_y {
                    continue;
                }
                let dx = b.0.saturating_sub(a.2).max(a.0.saturating_sub(b.2));
                let dy = b.1.saturating_sub(a.3).max(a.1.saturating_sub(b.3));
                let horiz_overlap = a.2.min(b.2).saturating_sub(a.0.max(b.0));
                let vert_overlap = a.3.min(b.3).saturating_sub(a.1.max(b.1));
                let same_line = vert_overlap > 0 && dx <= max_hgap;
                let stacked = (horiz_overlap > 0 || dx <= max_hgap) && dy <= max_vgap;
                if same_line || stacked {
                    let combined = union(a, b);
                    if ignored.iter().any(|&r| overlaps(r, combined)) {
                        continue;
                    }
                    rects[i] = combined;
                    rects.swap_remove(j);
                    changed = true;
                    break 'outer;
                }
            }
        }
    }
    rects
}

/// Which luma pixels are persistent edges, the per-pixel median frame, and sampled per-frame
/// edge maps (used to distinguish static overlays from changing subtitles).
fn static_layers(frames: &[Frame]) -> (Vec<bool>, Gray, Vec<Vec<bool>>) {
    let (w, h, n) = (frames[0].w, frames[0].h, frames.len());
    let mut edges = vec![0u16; w * h];
    let keep_step = (n / 12).max(1);
    let mut kept_edges: Vec<Vec<bool>> = Vec::with_capacity(n.min(12));
    for (fi, f) in frames.iter().enumerate() {
        let save = fi % keep_step == 0 && kept_edges.len() < 12;
        let mut fe = if save { vec![false; w * h] } else { Vec::new() };
        for y in 1..h - 1 {
            for x in 1..w - 1 {
                let p = |i: usize| f.y[i] as i32;
                let i = y * w + x;
                let g = (p(i + 1) - p(i - 1)).abs() + (p(i + w) - p(i - w)).abs();
                if g > EDGE_MIN {
                    edges[i] += 1;
                    if save {
                        fe[i] = true;
                    }
                }
            }
        }
        if save {
            kept_edges.push(fe);
        }
    }
    let persistent = edges
        .iter()
        .map(|&c| c as f32 >= PERSIST_SHARE * n as f32)
        .collect();

    let mut column = vec![0u8; n];
    let px = (0..w * h)
        .map(|i| {
            for (k, f) in frames.iter().enumerate() {
                column[k] = f.y[i];
            }
            *column.select_nth_unstable(n / 2).1
        })
        .collect();
    (persistent, Gray { w, h, px }, kept_edges)
}

/// Within `area` (x0, y0, x1, y1), add every pixel the mask fully encloses, such as the
/// inside of a thick letter stroke, which has no edges of its own.
fn fill_holes(mask: &mut [bool], w: usize, area: (usize, usize, usize, usize)) {
    let (x0, y0, x1, y1) = area;
    let mut outside = vec![false; mask.len()];
    let mut stack: Vec<usize> = (x0..x1)
        .flat_map(|x| [y0 * w + x, (y1 - 1) * w + x])
        .chain((y0..y1).flat_map(|y| [y * w + x0, y * w + x1 - 1]))
        .collect();
    while let Some(i) = stack.pop() {
        if mask[i] || outside[i] {
            continue;
        }
        outside[i] = true;
        let (x, y) = (i % w, i / w);
        if x > x0 {
            stack.push(i - 1)
        }
        if x + 1 < x1 {
            stack.push(i + 1)
        }
        if y > y0 {
            stack.push(i - w)
        }
        if y + 1 < y1 {
            stack.push(i + w)
        }
    }
    for y in y0..y1 {
        for i in y * w + x0..y * w + x1 {
            mask[i] |= !outside[i];
        }
    }
}

/// 4 hex characters from FNV-1a over the parts. Stable across runs and machines.
fn fingerprint(parts: &[&str]) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in parts.join("|").bytes() {
        hash = (hash ^ byte as u32).wrapping_mul(0x0100_0193);
    }
    format!("{:04x}", (hash ^ (hash >> 16)) & 0xffff)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_stamp_filter_keeps_hud_and_removes_channel_marks() {
        let f = (960, 540);
        assert!(is_camera_stamp("BODYCAM 4", (77, 3, 181, 24), f));
        assert!(is_camera_stamp("BODYCAML4TIONS", (72, 5, 218, 22), f));
        assert!(is_camera_stamp(
            "2024-10-16 14:10:38 -0500",
            (672, 5, 952, 22),
            f
        ));
        assert!(is_camera_stamp(
            "N39.912674 W93.964012",
            (11, 518, 246, 535),
            f
        ));
        assert!(is_camera_stamp("MOTOROLA SOLUTIONS", (20, 4, 220, 22), f));
        assert!(is_camera_stamp("BWL7-045834", (840, 4, 945, 22), f));
        assert!(is_camera_stamp(
            "AXON BODY 4 D01AQ3501",
            (600, 25, 860, 48),
            f
        ));

        // Editorial labels and channel watermarks must NOT be filtered as camera stamps.
        assert!(!is_camera_stamp(
            "Actual case footage",
            (23, 24, 364, 68),
            f
        ));
        assert!(!is_camera_stamp("daily dose", (381, 351, 583, 392), f));
        assert!(!is_camera_stamp("of crime", (382, 398, 582, 437), f));
        assert!(!is_camera_stamp("BODYCAM SUMMIT", (200, 460, 760, 520), f));
    }
}
