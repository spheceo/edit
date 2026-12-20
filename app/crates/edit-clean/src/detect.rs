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
    /// A watermark or channel logo that moves across the frame, timed box by timed box.
    MovingLogo,
    /// Subtitles and captions.
    Subs,
    /// Other on-screen text.
    Text,
}

impl Kind {
    /// Canonical lowercase label (`"logo"`, `"moving_logo"`, `"subs"`, `"text"`).
    pub fn label(self) -> &'static str {
        match self {
            Kind::Logo => "logo",
            Kind::MovingLogo => "moving_logo",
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
    /// A box drawn by hand (`--add`), not found: its timing and shape are a person's guess, so
    /// nothing about it is trusted the way a detected subtitle's is (#68).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub manual: bool,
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
/// A chroma edge is a Cb/Cr jump bigger than this across neighboring chroma samples
/// (catches solid colored logos like red "RC" on a mid-tone background where luma contrast is low).
const CHROMA_EDGE_MIN: i32 = 20;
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

/// Whether a box sits in a compact top/bottom HUD strip or corner where camera timestamps,
/// device codes, and GPS coordinates live (never centered creator subtitles).
pub fn is_corner_hud_candidate(bbox: Rect, (w, h): (usize, usize)) -> bool {
    if w == 0 || h == 0 {
        return false;
    }
    let bh = bbox.3.saturating_sub(bbox.1) as f32 / h as f32;
    let bw = bbox.2.saturating_sub(bbox.0) as f32 / w as f32;
    let xc = ((bbox.0 + bbox.2) as f32 * 0.5) / w as f32;
    let yc = ((bbox.1 + bbox.3) as f32 * 0.5) / h as f32;
    let in_corner_x = (xc < 0.40 || xc > 0.60) && bw < 0.52;
    let top_corner = yc < 0.17 && bh < 0.10 && in_corner_x;
    let bottom_corner = yc > 0.82 && bh < 0.10 && in_corner_x;
    let top_strip = yc < 0.13 && bh < 0.08;
    let bottom_strip = yc > 0.88 && bh < 0.075 && bw < 0.62;
    top_corner || bottom_corner || top_strip || bottom_strip
}

/// Whether a static HUD text box looks like an authentic bodycam / dashcam / interrogation
/// camera stamp (camera brand, unit serial, date/time, or GPS coordinates) that should stay
/// untouched by default.
///
/// Only matches compact HUD text sitting in the narrow top/bottom camera-stamp strips or corners,
/// so large channel watermarks like "BODYCAM SUMMIT" or editorial labels like "Actual case footage"
/// are never mistaken for camera metadata.
pub fn is_camera_stamp(text: &str, bbox: Rect, (w, h): (usize, usize)) -> bool {
    if w == 0 || h == 0 {
        return false;
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let bh = bbox.3.saturating_sub(bbox.1) as f32 / h as f32;
    let xc = ((bbox.0 + bbox.2) as f32 * 0.5) / w as f32;
    let yc = ((bbox.1 + bbox.3) as f32 * 0.5) / h as f32;
    let in_corner_x = xc < 0.40 || xc > 0.60;
    let in_top_hud = (yc < 0.13 && bh < 0.075) || (yc < 0.17 && bh < 0.10 && in_corner_x);
    let in_bottom_hud = (yc > 0.89 && bh < 0.075) || (yc > 0.82 && bh < 0.10 && in_corner_x);
    if !in_top_hud && !in_bottom_hud {
        return false;
    }

    let upper = trimmed.to_ascii_uppercase();

    // 1. Date / timestamp / timezone patterns (e.g. "2024-10-16 14:10:38 -0500", "09/26/2025 11:27:45",
    //    "03.15.2023 02:14 PM", "14:22:08", or a corner clock "14:22").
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
    if let Some(rest) = upper.strip_prefix("CH") {
        let rest = rest.trim_start_matches([' ', '#', '-', '_']);
        if rest.chars().next().is_some_and(|c| c.is_ascii_digit())
            && rest.chars().take(3).all(|c| c.is_ascii_digit())
        {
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
    // Look for HH:MM(:SS) or YYYY-MM-DD / MM/DD/YYYY / YYYY.MM.DD style digit runs.
    let mut colon_digits = 0usize;
    let mut date_seps = 0usize;
    let mut dot_seps = 0usize;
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
        if bytes[i] == b'.' && bytes[i - 1].is_ascii_digit() && bytes[i + 1].is_ascii_digit() {
            dot_seps += 1;
        }
    }
    let digit_count = s.chars().filter(|c| c.is_ascii_digit()).count();
    let alpha_count = s.chars().filter(|c| c.is_ascii_alphabetic()).count();
    let alnum = (digit_count + alpha_count).max(1);
    let has_meridiem = s
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| tok == "AM" || tok == "PM");
    let has_month = s.split(|c: char| !c.is_ascii_alphabetic()).any(|tok| {
        matches!(
            tok,
            "JAN"
                | "FEB"
                | "MAR"
                | "APR"
                | "MAY"
                | "JUN"
                | "JUL"
                | "AUG"
                | "SEP"
                | "SEPT"
                | "OCT"
                | "NOV"
                | "DEC"
        )
    });
    if colon_digits >= 2 {
        return true;
    }
    if colon_digits >= 1
        && (date_seps >= 1
            || dot_seps >= 2
            || has_meridiem
            || has_month
            || s.contains("00")
            || digit_count * 100 >= alnum * 40)
    {
        return true;
    }
    if date_seps >= 2 || dot_seps >= 2 {
        return true;
    }
    if has_month && digit_count >= 4 {
        return true;
    }
    // Timezone offset like -0500 / +0000 alongside digits.
    digit_count >= 6
        && (s.contains("UTC")
            || s.contains("GMT")
            || s.contains("EST")
            || s.contains("CST")
            || s.contains("MST")
            || s.contains("PST")
            || s.contains("EDT")
            || s.contains("CDT"))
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

/// Which of `boxes` (one frame's, or the median's) are a camera's stamp: a line
/// [`is_camera_stamp`] knows, and every line stacked on one in the same corner, left or right
/// aligned with it. A bodycam's corner block is a timestamp, a unit code and the officer's name,
/// and the name says nothing a stamp's line does, so it was taken for a watermark and faded
/// (#92, Dec 5). Only lines in a HUD corner join, so a creator's caption under a corner clock
/// never does.
pub fn camera_stamp_lines(boxes: &[TextBox], frame: (usize, usize)) -> Vec<bool> {
    let rect = |b: &TextBox| (b.x0, b.y0, b.x1, b.y1);
    let mut stamp: Vec<bool> = boxes
        .iter()
        .map(|b| is_camera_stamp(&b.text, rect(b), frame))
        .collect();
    let stacked = |a: Rect, b: Rect| {
        let line = (a.3 - a.1).max(b.3 - b.1).max(4);
        let gap = b.1.saturating_sub(a.3).max(a.1.saturating_sub(b.3));
        let aligned = a.0.abs_diff(b.0) <= line
            || a.2.abs_diff(b.2) <= line
            || a.2.min(b.2).saturating_sub(a.0.max(b.0)) * 2 >= (a.2 - a.0).min(b.2 - b.0);
        gap * 5 <= line * 6 && aligned
    };
    loop {
        let mut grew = false;
        for i in 0..boxes.len() {
            if stamp[i] || !is_corner_hud_candidate(rect(&boxes[i]), frame) {
                continue;
            }
            if (0..boxes.len()).any(|j| stamp[j] && stacked(rect(&boxes[j]), rect(&boxes[i]))) {
                stamp[i] = true;
                grew = true;
            }
        }
        if !grew {
            return stamp;
        }
    }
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
    detect_with_ignored_color(frames, |median| find_text(&median.luma()))
}

/// Same as [`detect_with_ignored`], passing the full color NV12 median [`Frame`] to `find_text`
/// so OCR sees colored watermarks (like solid red logos on a mid-tone wall) in full color, and
/// also discovering compact static colored marks that OCR misses.
pub fn detect_with_ignored_color(
    frames: &[Frame],
    find_text: impl Fn(&Frame) -> Result<Vec<TextBox>>,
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
    let sub_band_top = h * 78 / 100;
    let stamps = camera_stamp_lines(&boxes, (w, h));

    for (b, stamp) in boxes.into_iter().zip(stamps) {
        let bb = (b.x0, b.y0, b.x1, b.y1);
        if stamp {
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
        // "daily" but missed the faint "dose" right beside it). Vertically, allow multi-line logos
        // (e.g. a 3-line serif channel logo whose bottom line "Stories" OCR missed or clipped) to
        // grow within the logo's horizontal column while never leaking into the bottom subtitle band.
        let search_x = (line_h * 5).min(w / 3);
        let search_y_up = if b.y0 < sub_band_top {
            line_h.clamp(box_pad, (h / 6).max(box_pad))
        } else {
            box_pad.min(12)
        };
        let search_y_down = if b.y1 < sub_band_top {
            (line_h * 3 / 2)
                .clamp(box_pad, (h / 5).max(box_pad))
                .min(sub_band_top.saturating_sub(b.y1).max(box_pad.min(12)))
        } else {
            box_pad.min(12)
        };
        let search_area = (
            b.x0.saturating_sub(search_x),
            b.y0.saturating_sub(search_y_up),
            (b.x1 + search_x).min(w),
            (b.y1 + search_y_down).min(h),
        );
        let seed_area = (
            b.x0.saturating_sub(box_pad),
            b.y0.saturating_sub(box_pad),
            (b.x1 + box_pad).min(w),
            (b.y1 + box_pad).min(h),
        );
        let col_band = (b.x0.saturating_sub(line_h), (b.x1 + line_h).min(w));
        let bridge_x = (line_h * 2 / 3).clamp(6, 26);
        let bridge_y = (line_h / 2).clamp(6, 18);
        let collected = collect_connected_persistent(
            &persistent,
            w,
            h,
            seed_area,
            search_area,
            col_band,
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

    // Also discover compact static colored marks (e.g. a solid red "RC" badge/monogram mid-frame)
    // that OCR missed because they are stylized graphics or low luma contrast.
    let existing_boxes: Vec<Rect> = raw_candidates.iter().map(|(r, _, _)| *r).collect();
    for (bb, mask) in
        detect_static_chromatic_marks(frames, &median, &persistent, &existing_boxes, &ignored)
    {
        raw_candidates.push((bb, String::new(), mask));
    }
    let existing_boxes: Vec<Rect> = raw_candidates.iter().map(|(r, _, _)| *r).collect();
    for (bb, mask) in detect_static_faint_marks(frames, &existing_boxes, &ignored) {
        raw_candidates.push((bb, String::new(), mask));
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
            manual: false,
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
    // Allow a multi-line merged logo block (e.g. 2 lines already merged) to absorb a 3rd line
    // stacked directly below it, while still rejecting huge banners merging with tiny far icons.
    if max_h > min_h * 5 {
        return false;
    }
    let dx = b.0.saturating_sub(a.2).max(a.0.saturating_sub(b.2));
    let dy = b.1.saturating_sub(a.3).max(a.1.saturating_sub(b.3));
    // Vertically stacked lines of one logo/watermark (overlapping horizontally, small vertical gap).
    let horiz_overlap = a.2.min(b.2).saturating_sub(a.0.max(b.0));
    let acx = (a.0 + a.2) / 2;
    let bcx = (b.0 + b.2) / 2;
    let centered_under = (acx >= b.0 && acx <= b.2) || (bcx >= a.0 && bcx <= a.2);
    if (horiz_overlap >= min_h / 3 || centered_under) && dy <= min_h.max(18) {
        return true;
    }
    // Same-line adjacent words of one logo/label.
    let vert_overlap = a.3.min(b.3).saturating_sub(a.1.max(b.1));
    vert_overlap >= min_h / 2 && dx <= min_h * 2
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
    col_band: (usize, usize),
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
    // Rows outside the primary seed band where persistent horizontal background lines (e.g. a wall
    // trim or door molding running across the frame) extend well past both sides of `col_band` are
    // blocked so vertical multi-line logo growth never leaks into room architecture.
    let row_is_scene_line = |y: usize| -> bool {
        if y >= seed.1 && y < seed.3 {
            return false;
        }
        let row = y * w;
        let left_out = col_band.0 >= 16
            && (col_band.0 - 16..col_band.0)
                .filter(|&x| persistent[row + x])
                .count()
                >= 10;
        let right_out = col_band.1 + 16 <= w
            && (col_band.1..col_band.1 + 16)
                .filter(|&x| persistent[row + x])
                .count()
                >= 10;
        left_out && right_out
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
    // Expand to nearby persistent pixels within `search`: horizontally across the seed's line for
    // missed sibling words, and vertically inside `col_band` for stacked lines of multi-line logos.
    while let Some((cx, cy)) = queue.pop() {
        let in_seed_y = cy >= seed.1 && cy < seed.3;
        let bx = if in_seed_y {
            bridge_x
        } else {
            bridge_x.min(12)
        };
        let x0 = cx
            .saturating_sub(bx)
            .max(if in_seed_y { search.0 } else { col_band.0 });
        let x1 = (cx + bx + 1)
            .min(if in_seed_y { search.2 } else { col_band.1 })
            .min(w);
        let y0 = cy.saturating_sub(bridge_y).max(search.1);
        let y1 = (cy + bridge_y + 1).min(search.3).min(h);
        for ny in y0..y1 {
            let ny_outside_seed = ny < seed.1 || ny >= seed.3;
            if ny_outside_seed && row_is_scene_line(ny) {
                continue;
            }
            let nx0 = if ny_outside_seed {
                x0.max(col_band.0)
            } else {
                x0
            };
            let nx1 = if ny_outside_seed {
                x1.min(col_band.1)
            } else {
                x1
            };
            let row = ny * w;
            for nx in nx0..nx1 {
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

/// Discover compact, high-saturation, temporally constant static marks (e.g. a solid red "RC"
/// badge or colored channel monogram) that OCR missed.
fn detect_static_chromatic_marks(
    frames: &[Frame],
    median: &Frame,
    persistent: &[bool],
    existing: &[Rect],
    ignored: &[Rect],
) -> Vec<(Rect, Vec<bool>)> {
    let (w, h, n) = (median.w, median.h, frames.len());
    let (cw, ch) = (w / 2, h / 2);
    if n < 3 || cw < 8 || ch < 8 || median.uv.len() < w * ch {
        return Vec::new();
    }

    // 1. Identify chroma cells with strong saturation and high temporal color+luma constancy.
    const MIN_SAT: f32 = 38.0;
    const UV_TOL: u8 = 8;
    const Y_TOL: u8 = 14;
    const CONSTANCY_SHARE: f32 = 0.80;
    let min_frames = (n as f32 * CONSTANCY_SHARE).ceil() as usize;

    let mut sat_static = vec![false; cw * ch];
    for cy in 1..ch - 1 {
        let uv_row = cy * w;
        let y_row = (cy * 2) * w;
        for cx in 1..cw - 1 {
            let uvi = uv_row + cx * 2;
            let med_cb = median.uv[uvi];
            let med_cr = median.uv[uvi + 1];
            let dcb = med_cb as f32 - 128.0;
            let dcr = med_cr as f32 - 128.0;
            if (dcb * dcb + dcr * dcr).sqrt() < MIN_SAT {
                continue;
            }
            let yi = y_row + cx * 2;
            let med_y = median.y[yi];
            let mut stable = 0usize;
            for f in frames {
                if f.uv.len() <= uvi + 1 || f.y.len() <= yi {
                    continue;
                }
                if f.uv[uvi].abs_diff(med_cb) <= UV_TOL
                    && f.uv[uvi + 1].abs_diff(med_cr) <= UV_TOL
                    && f.y[yi].abs_diff(med_y) <= Y_TOL
                {
                    stable += 1;
                }
            }
            if stable >= min_frames {
                sat_static[cy * cw + cx] = true;
            }
        }
    }

    // 2. Group nearby saturated static cells into connected components (bridging up to 6 chroma
    //    cells = 12 luma pixels so adjacent letters like "R" and "C" merge cleanly).
    const BRIDGE_C: usize = 6;
    let mut visited = vec![false; cw * ch];
    let mut out: Vec<(Rect, Vec<bool>)> = Vec::new();
    let frame_area = (w * h) as f64;
    let min_w = (w / 60).max(12);
    let min_h = (h / 45).max(12);
    let max_w = (w * 30 / 100).max(min_w + 1);
    let max_h = (h * 28 / 100).max(min_h + 1);

    let overlap_share = |a: Rect, b: Rect| -> f64 {
        let ix = a.2.min(b.2).saturating_sub(a.0.max(b.0));
        let iy = a.3.min(b.3).saturating_sub(a.1.max(b.1));
        let inter = (ix * iy) as f64;
        let area = ((a.2 - a.0) * (a.3 - a.1)).max(1) as f64;
        inter / area
    };

    for sy in 1..ch - 1 {
        for sx in 1..cw - 1 {
            let start = sy * cw + sx;
            if !sat_static[start] || visited[start] {
                continue;
            }
            visited[start] = true;
            let mut stack = vec![(sx, sy)];
            let mut cells: Vec<(usize, usize)> = Vec::new();
            let (mut min_cx, mut min_cy, mut max_cx, mut max_cy) = (sx, sy, sx + 1, sy + 1);
            while let Some((cx, cy)) = stack.pop() {
                cells.push((cx, cy));
                min_cx = min_cx.min(cx);
                min_cy = min_cy.min(cy);
                max_cx = max_cx.max(cx + 1);
                max_cy = max_cy.max(cy + 1);
                let x0 = cx.saturating_sub(BRIDGE_C).max(1);
                let x1 = (cx + BRIDGE_C + 1).min(cw - 1);
                let y0 = cy.saturating_sub(BRIDGE_C).max(1);
                let y1 = (cy + BRIDGE_C + 1).min(ch - 1);
                for ny in y0..y1 {
                    let row = ny * cw;
                    for nx in x0..x1 {
                        let idx = row + nx;
                        if sat_static[idx] && !visited[idx] {
                            visited[idx] = true;
                            stack.push((nx, ny));
                        }
                    }
                }
            }
            let bb: Rect = (
                min_cx * 2,
                min_cy * 2,
                (max_cx * 2).min(w),
                (max_cy * 2).min(h),
            );
            let bw = bb.2.saturating_sub(bb.0);
            let bh = bb.3.saturating_sub(bb.1);
            let area = (bw * bh) as f64;
            if bw < min_w
                || bh < min_h
                || bw > max_w
                || bh > max_h
                || area < frame_area * 0.0005
                || area > frame_area * 0.05
            {
                continue;
            }
            // Skip anything already covered by an OCR-seeded logo or an ignored camera stamp.
            if existing.iter().any(|&r| overlap_share(bb, r) >= 0.35)
                || ignored.iter().any(|&r| overlap_share(bb, r) >= 0.30)
            {
                continue;
            }
            // Verify the component stands out sharply in chroma from the surrounding clean ring
            // (so broad colored room surfaces never false-positive).
            let (mut sum_cb, mut sum_cr) = (0.0f64, 0.0f64);
            for &(cx, cy) in &cells {
                let uvi = cy * w + cx * 2;
                sum_cb += median.uv[uvi] as f64;
                sum_cr += median.uv[uvi + 1] as f64;
            }
            let mean_cb = sum_cb / cells.len() as f64;
            let mean_cr = sum_cr / cells.len() as f64;
            let ring_pad = 4usize;
            let rx0 = min_cx.saturating_sub(ring_pad);
            let ry0 = min_cy.saturating_sub(ring_pad);
            let rx1 = (max_cx + ring_pad).min(cw);
            let ry1 = (max_cy + ring_pad).min(ch);
            let (mut r_diff, mut r_cnt) = (0.0f64, 0usize);
            for cy in ry0..ry1 {
                for cx in rx0..rx1 {
                    if cx >= min_cx && cx < max_cx && cy >= min_cy && cy < max_cy {
                        continue;
                    }
                    let uvi = cy * w + cx * 2;
                    let dcb = median.uv[uvi] as f64 - mean_cb;
                    let dcr = median.uv[uvi + 1] as f64 - mean_cr;
                    r_diff += (dcb * dcb + dcr * dcr).sqrt();
                    r_cnt += 1;
                }
            }
            if r_cnt == 0 || (r_diff / r_cnt as f64) < 26.0 {
                continue;
            }
            // Verify persistent edges exist around/within the mark (crisp graphic overlay).
            let ex0 = bb.0.saturating_sub(2);
            let ey0 = bb.1.saturating_sub(2);
            let ex1 = (bb.2 + 2).min(w);
            let ey1 = (bb.3 + 2).min(h);
            let mut p_edges = 0usize;
            for y in ey0..ey1 {
                let row = y * w;
                for x in ex0..ex1 {
                    if persistent[row + x] {
                        p_edges += 1;
                    }
                }
            }
            let min_edges = (bw + bh) / 2;
            if p_edges < min_edges {
                continue;
            }

            let mut raw = vec![false; w * h];
            for &(cx, cy) in &cells {
                let y0 = cy * 2;
                let x0 = cx * 2;
                for dy in 0..2 {
                    let y = y0 + dy;
                    if y >= h {
                        continue;
                    }
                    let row = y * w;
                    for dx in 0..2 {
                        let x = x0 + dx;
                        if x < w {
                            raw[row + x] = true;
                        }
                    }
                }
            }
            let mut mask = grow(&raw, w, h, MASK_GROW);
            let mask_bb = mask_bounds(&mask, w, h).unwrap_or(bb);
            let fill_area = (
                mask_bb.0.saturating_sub(2),
                mask_bb.1.saturating_sub(2),
                (mask_bb.2 + 2).min(w),
                (mask_bb.3 + 2).min(h),
            );
            fill_holes(&mut mask, w, fill_area);
            let final_bb = union(bb, mask_bounds(&mask, w, h).unwrap_or(bb));
            out.push((final_bb, mask));
        }
    }
    out
}

/// Faint and see-through marks OCR never read (#69: BODYCAM GOAT, the large NYDETECTIVE,
/// the faint Midwest Patrol, Dec 4), found by how their edges hold. An overlay's edge points the
/// same way in every frame, whatever is behind it (a white mark is brighter than the scene on
/// its inside edge, frame after frame), while the moving scene's edges point every way and
/// average out (the watermark's "median of gradients" of Dekel et al., CVPR 2017). So: pixels
/// whose gradient summed over the samples keeps most of its size, a clear edge on average, in
/// a box of text's size and density, around which the scene changes and its own edges don't
/// hold. A shot that doesn't move holds everywhere and gives nothing (OCR is all there is
/// then), and a hood or dashboard is a long line, not text.
fn detect_static_faint_marks(
    frames: &[Frame],
    existing: &[Rect],
    ignored: &[Rect],
) -> Vec<(Rect, Vec<bool>)> {
    let (w, h, n) = (frames[0].w, frames[0].h, frames.len());
    if n < 8 || w < 32 || h < 32 {
        return Vec::new();
    }
    // Per pixel: summed signed gradient, summed gradient size, and the luma's spread over time.
    let mut sx = vec![0i32; w * h];
    let mut sy = vec![0i32; w * h];
    let mut mag = vec![0u32; w * h];
    let mut sum = vec![0u32; w * h];
    let mut sq = vec![0u64; w * h];
    for f in frames {
        if f.y.len() < w * h {
            return Vec::new();
        }
        for y in 1..h - 1 {
            for x in 1..w - 1 {
                let i = y * w + x;
                let gx = i32::from(f.y[i + 1]) - i32::from(f.y[i - 1]);
                let gy = i32::from(f.y[i + w]) - i32::from(f.y[i - w]);
                sx[i] += gx;
                sy[i] += gy;
                mag[i] += gx.unsigned_abs() + gy.unsigned_abs();
            }
        }
        for (i, &v) in f.y.iter().enumerate().take(w * h) {
            sum[i] += u32::from(v);
            sq[i] += u64::from(v) * u64::from(v);
        }
    }
    let nf = n as f32;
    // A held edge: its average gradient at least `EDGE` (the size of a faint mark's edge, ~a
    // third of EDGE_MIN), and at least `HOLD` of its size kept when summed.
    const EDGE: f32 = 8.0;
    const HOLD: f32 = 0.55;
    let held: Vec<bool> = (0..w * h)
        .map(|i| {
            let kept = (sx[i].unsigned_abs() + sy[i].unsigned_abs()) as f32;
            kept / nf >= EDGE && kept >= HOLD * mag[i] as f32
        })
        .collect();
    // An edgy pixel whose edge doesn't hold: the scene moving.
    let moving_edge = |i: usize| {
        let kept = (sx[i].unsigned_abs() + sy[i].unsigned_abs()) as f32;
        mag[i] as f32 / nf >= EDGE * 2.0 && kept < 0.3 * mag[i] as f32
    };
    let spread = |i: usize| {
        let m = sum[i] as f32 / nf;
        (sq[i] as f32 / nf - m * m).max(0.0).sqrt()
    };

    // Strokes of a mark bridged into words (a gap ~a letter's width at 540p).
    let bridge = ((h as f32 / 540.0) * 6.0).round().max(3.0) as usize;
    let joined = grow(&held, w, h, bridge);
    let mut seen = vec![false; w * h];
    let mut out = Vec::new();
    let frame_area = (w * h) as f64;
    for start in 0..w * h {
        if !joined[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        let mut stack = vec![start];
        let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
        let mut px = Vec::new();
        while let Some(i) = stack.pop() {
            let (x, y) = (i % w, i / w);
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x + 1);
            y1 = y1.max(y + 1);
            if held[i] {
                px.push(i);
            }
            for j in [
                (x > 0).then(|| i - 1),
                (x + 1 < w).then(|| i + 1),
                (y > 0).then(|| i - w),
                (y + 1 < h).then(|| i + w),
            ]
            .into_iter()
            .flatten()
            {
                if joined[j] && !seen[j] {
                    seen[j] = true;
                    stack.push(j);
                }
            }
        }
        // Back from the bridging to the strokes' own extent.
        let (bx0, by0) = ((x0 + bridge).min(w), (y0 + bridge).min(h));
        let (bx1, by1) = (x1.saturating_sub(bridge), y1.saturating_sub(bridge));
        if bx1 <= bx0 || by1 <= by0 {
            continue;
        }
        let bb: Rect = (bx0, by0, bx1, by1);
        let (bw, bh) = (bx1 - bx0, by1 - by0);
        let area = (bw * bh) as f64;
        // Text's size and shape: not a speck, not a line across the frame, not half of it.
        if bw < (w / 40).max(12)
            || bh < (h / 45).max(8)
            || bw > w * 45 / 100
            || bh > h * 30 / 100
            || area > frame_area * 0.12
            || (px.len() as f64) < area * 0.06
        {
            continue;
        }
        let covered = |r: Rect, share: f64| {
            let ix = bb.2.min(r.2).saturating_sub(bb.0.max(r.0));
            let iy = bb.3.min(r.3).saturating_sub(bb.1.max(r.1));
            (ix * iy) as f64 >= share * area
        };
        if existing.iter().any(|&r| covered(r, 0.35)) || ignored.iter().any(|&r| covered(r, 0.2)) {
            continue;
        }
        // Around it: the scene must change, and its own edges mostly not hold.
        let ring = (bh / 2).max(8);
        let (rx0, ry0) = (bb.0.saturating_sub(ring), bb.1.saturating_sub(ring));
        let (rx1, ry1) = ((bb.2 + ring).min(w), (bb.3 + ring).min(h));
        let (mut ring_px, mut ring_spread, mut ring_held, mut ring_moving) =
            (0usize, 0f32, 0usize, 0usize);
        for y in (ry0..ry1).step_by(2) {
            for x in (rx0..rx1).step_by(2) {
                if (bb.0..bb.2).contains(&x) && (bb.1..bb.3).contains(&y) {
                    continue;
                }
                let i = y * w + x;
                ring_px += 1;
                ring_spread += spread(i);
                if held[i] {
                    ring_held += 1;
                }
                if moving_edge(i) {
                    ring_moving += 1;
                }
            }
        }
        if ring_px == 0
            || ring_spread / (ring_px as f32) < 12.0
            || ring_moving * 2 < ring_held * 5
            || ring_held * 10 > ring_px
        {
            continue;
        }
        let mut raw = vec![false; w * h];
        for &i in &px {
            raw[i] = true;
        }
        let mut mask = grow(&raw, w, h, MASK_GROW);
        let fill_area = (
            bb.0.saturating_sub(MASK_GROW + 2),
            bb.1.saturating_sub(MASK_GROW + 2),
            (bb.2 + MASK_GROW + 2).min(w),
            (bb.3 + MASK_GROW + 2).min(h),
        );
        fill_holes(&mut mask, w, fill_area);
        let final_bb = mask_bounds(&mask, w, h).unwrap_or(bb);
        out.push((final_bb, mask));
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
/// between scans; spans are widened by all of it each side, so nothing is cut short.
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
        text: String,
        moved: bool,
        seen: usize,
        missed: usize,
    }
    let mut open: Vec<Open> = vec![];
    let mut spans: Vec<(Span, usize, bool)> = vec![];
    for (t, boxes) in scans {
        let mut frame_rects: Vec<(Rect, String)> = Vec::with_capacity(boxes.len());
        let stamps = camera_stamp_lines(boxes, frame);
        for (b, stamp) in boxes.iter().zip(stamps) {
            let bb = (b.x0, b.y0, b.x1, b.y1);
            if statics.iter().any(|d| mostly_inside(bb, d.bbox, 0.45))
                || ignored.iter().any(|&r| mostly_inside(bb, r, 0.40))
                || stamp
            {
                continue;
            }
            frame_rects.push((bb, b.text.clone()));
        }
        // Merge stacked/adjacent subtitle lines on the same frame in the bottom subtitle band,
        // without crossing into any ignored camera stamp (e.g. bottom-left GPS coordinates).
        let merged_rects = merge_same_frame_subtitles(
            frame_rects.iter().map(|(r, _)| *r).collect(),
            frame,
            ignored,
        );
        let words = |bb: Rect| {
            frame_rects
                .iter()
                .find(|(r, _)| *r == bb)
                .map(|(_, text)| text.clone())
                .unwrap_or_default()
        };
        let letters_of = |text: &str| {
            text.chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect::<String>()
        };
        // A watermark drifting between scans no longer overlaps itself, but it is still the same
        // words at the same size. Follow it by OCR text and dimensions; scene text in two places
        // does not become one span because equal words on a shirt/sign rarely repeat as one compact
        // moving box, and static text still prefers the overlap match above.
        let moving_match = |o: &Open, bb: Rect, text: &str| {
            let a = letters_of(&o.text);
            let b = letters_of(text);
            if a.len() < 3 || b.len() < 3 || !(a == b || a.contains(&b) || b.contains(&a)) {
                return false;
            }
            let (aw, ah) = (o.last.2 - o.last.0, o.last.3 - o.last.1);
            let (bw, bh) = (bb.2 - bb.0, bb.3 - bb.1);
            aw.abs_diff(bw) * 5 <= aw.max(bw)
                && ah.abs_diff(bh) * 5 <= ah.max(bh)
                && (o.last.0 + o.last.2).abs_diff(bb.0 + bb.2) / 2 <= frame.0 / 4
                && (o.last.1 + o.last.3).abs_diff(bb.1 + bb.3) / 2 <= frame.1 / 4
        };

        let mut next: Vec<Open> = vec![];
        for bb in merged_rects {
            let text = words(bb);
            match open
                .iter()
                .position(|o| same(o.last, bb) || moving_match(o, bb, &text))
            {
                Some(k) => {
                    let mut o = open.swap_remove(k);
                    let centre_move = (o.last.0 + o.last.2).abs_diff(bb.0 + bb.2) / 2
                        + (o.last.1 + o.last.3).abs_diff(bb.1 + bb.3) / 2;
                    let drifting = centre_move > 2 || !same(o.last, bb);
                    (o.span.end, o.span.bbox, o.last, o.moved, o.seen, o.missed) = (
                        *t,
                        union(o.span.bbox, bb),
                        bb,
                        o.moved || drifting,
                        o.seen + 1,
                        0,
                    );
                    if !text.is_empty() {
                        o.text = text.clone();
                    }
                    next.push(o);
                }
                None => next.push(Open {
                    span: Span {
                        start: *t,
                        end: *t,
                        bbox: bb,
                    },
                    last: bb,
                    text,
                    moved: false,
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
                spans.push((o.span, o.seen, o.moved));
            }
        }
        open = next;
    }
    spans.extend(open.drain(..).map(|o| (o.span, o.seen, o.moved)));
    let total = scans.len().max(1) as f64;
    let max_end = if duration.is_finite() && duration > 0.0 {
        duration
    } else {
        f64::INFINITY
    };
    // Text first seen at one scan came on after the scan before it, and last seen at one went off
    // before the next: anywhere in a whole step either side. Half a step each side (as until Dec
    // 5) let a caption show through for up to half a step at each change, 1–2 frames at 2 fps and
    // ~10 at 1 fps (#92: czs45's flashes at 0:10.2, 0:11.2, 0:14.77, case 1 at 14:40, 30:00). The
    // fill reaches a frame or two with no text, which shows nothing; a missed frame shows the text.
    let widen = |mut s: Span| {
        s.start = (s.start - safe_step).max(0.0);
        s.end = (s.end + safe_step).min(max_end);
        s
    };
    // Keep spans that come and go, OR bottom-band subtitles (which can stay on screen almost
    // continuously on short clips while the words keep changing).
    spans.retain(|(s, n, _)| (*n as f64) < TRANSIENT_SHARE * total || is_bottom_sub(s.bbox));
    let (long, brief): (Vec<_>, Vec<_>) = spans.into_iter().partition(|(s, n, _)| {
        let min_req = if is_bottom_sub(s.bbox) {
            MIN_SUB_SCANS
        } else {
            MIN_SCANS
        };
        *n >= min_req
    });

    // 2. Group spans into detections: one for a line of subtitles, one for each other piece of
    //    text. A span joins a group when it sits on the same line as one of the group's spans
    //    (`same_line`), not when it touches the box around them all: grown that way, one group
    //    took in everything it came to touch, subtitles, a logo, a hoodie, name bars and a
    //    judge's nameplate as one `text1` of 445 spans, so keeping the scene's text meant
    //    dropping the subtitles with it (#69, nggty m6, 5z2se m7).
    let same_line = |a: Rect, b: Rect| {
        if !overlaps(a, b) {
            return false;
        }
        let (ah, bh) = (a.3 - a.1, b.3 - b.1);
        let rows = a.3.min(b.3).saturating_sub(a.1.max(b.1));
        if rows * 2 < ah.min(bh) {
            return false;
        }
        // Lines of one subtitle are centred on the same place whatever their width; anything
        // else is the same text only when they're mostly the same box.
        let (acx, bcx) = ((a.0 + a.2) / 2, (b.0 + b.2) / 2);
        let centred = acx.abs_diff(bcx) * 100 <= frame.0.max(1) * 8;
        let shared = area((a.0.max(b.0), a.1.max(b.1), a.2.min(b.2), a.3.min(b.3)));
        centred || shared >= 0.5 * area(a).min(area(b))
    };
    let mut groups: Vec<(Rect, Vec<Span>, bool)> = vec![];
    let (moving_long, still_long): (Vec<_>, Vec<_>) =
        long.into_iter().partition(|(_, _, moved)| *moved);
    for (s, _, _) in moving_long {
        groups.push((s.bbox, vec![widen(s)], true));
    }
    for (s, _, _) in still_long {
        let s = widen(s);
        let joins: Vec<usize> = (0..groups.len())
            .filter(|&g| !groups[g].2 && groups[g].1.iter().any(|o| same_line(o.bbox, s.bbox)))
            .collect();
        match joins.split_first() {
            None => groups.push((s.bbox, vec![s], false)),
            Some((&first, rest)) => {
                // Spans it bridges are one detection from now on.
                for &g in rest.iter().rev() {
                    let (area, spans, _) = groups.swap_remove(g);
                    groups[first].0 = union(groups[first].0, area);
                    groups[first].1.extend(spans);
                }
                groups[first].0 = union(groups[first].0, s.bbox);
                groups[first].1.push(s);
            }
        }
    }
    // A brief blip inside or vertically adjacent to an established subtitle group is that
    // subtitle too (e.g. a quick 1-second 3rd line), not background texture.
    let sub_pad = (frame.1 / 18).max(20);
    for (s, _, moved) in brief {
        if moved {
            groups.push((s.bbox, vec![widen(s)], true));
            continue;
        }
        let expanded = (
            s.bbox.0,
            s.bbox.1.saturating_sub(sub_pad),
            s.bbox.2,
            (s.bbox.3 + sub_pad).min(frame.1),
        );
        if let Some(g) = groups.iter_mut().find(|(_, spans, moving)| {
            !*moving
                && spans.iter().any(|o| {
                    same_line(o.bbox, s.bbox)
                        || (is_bottom_sub(s.bbox) && overlaps(o.bbox, expanded))
                })
        }) {
            g.0 = union(g.0, s.bbox);
            g.1.push(widen(s));
        }
    }
    for (_, spans, _) in &mut groups {
        spans.sort_by(|a, b| a.start.total_cmp(&b.start));
    }
    groups.sort_by(|a, b| a.1[0].start.total_cmp(&b.1[0].start));

    let mut detections: Vec<Detection> = vec![];
    for (area, spans, moving) in groups {
        // Subtitles: the low band, or a line that keeps coming back centred across the frame
        // wherever it sits (captions placed mid-frame); anything else is text in the scene, a
        // name bar or a sign, kept apart so it can be kept (#69).
        let mut offsets: Vec<usize> = spans
            .iter()
            .map(|s| ((s.bbox.0 + s.bbox.2) / 2).abs_diff(frame.0 / 2))
            .collect();
        offsets.sort_unstable();
        let offset = offsets[offsets.len() / 2];
        let centred_line = spans.len() >= 3 && offset * 100 <= frame.0 * 6;
        let low_band = (area.1 + area.3) / 2 > frame.1 * 2 / 3 && offset * 100 <= frame.0 * 20;
        let kind = if moving {
            Kind::MovingLogo
        } else if low_band || centred_line {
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
            manual: false,
        });
    }
    detections
}

/// Drop static detections in the lower part of the frame that are really subtitles. Captions on
/// screen most of the time (dialogue with short gaps) leave edges at the same baseline in most
/// sampled frames, and the median frame's blur of them reads as text, so they pass as a logo;
/// then every subtitle box inside it is skipped as part of that logo, and the "logo" is filled on
/// every frame, gaps too (Dec 3: a 4-minute 480p night clip, `logo2` "19OEDUEDEGN(EIETTOErNTE").
/// A real logo is in about the same box in nearly every scan; captions are missing from some and
/// change width from line to line. Returns the dropped ones' ids.
pub fn drop_changing_statics(
    statics: &mut Vec<Detection>,
    scans: &[(f64, Vec<TextBox>)],
    frame: (usize, usize),
) -> Vec<String> {
    if scans.len() < 8 {
        return vec![];
    }
    let mut dropped = vec![];
    statics.retain(|d| {
        let b = d.bbox;
        if (b.1 + b.3) / 2 <= frame.1 * 62 / 100 {
            return true;
        }
        let mut present = 0usize;
        let mut own_box = 0usize;
        let mut widths: Vec<usize> = vec![];
        for (_, boxes) in scans {
            // Its own box, found again as it is: a logo the subtitles pass over or sit beside
            // has that in nearly every scan, whatever else is found in it (BODYCAM GOAT, bottom
            // centre, was dropped as subtitles and never removed, #69).
            if boxes.iter().any(|t| {
                let ix = t.x1.min(b.2).saturating_sub(t.x0.max(b.0));
                let iy = t.y1.min(b.3).saturating_sub(t.y0.max(b.1));
                let inter = ix * iy;
                let union = (t.x1 - t.x0) * (t.y1 - t.y0) + (b.2 - b.0) * (b.3 - b.1) - inter;
                inter * 10 >= union * 6
            }) {
                own_box += 1;
            }
            let inside: Vec<&TextBox> = boxes
                .iter()
                .filter(|t| {
                    let ix = t.x1.min(b.2).saturating_sub(t.x0.max(b.0));
                    let iy = t.y1.min(b.3).saturating_sub(t.y0.max(b.1));
                    let a = (t.x1 - t.x0).max(1) * (t.y1 - t.y0).max(1);
                    ix * iy * 2 >= a
                })
                .collect();
            if let (Some(x0), Some(x1)) = (
                inside.iter().map(|t| t.x0).min(),
                inside.iter().map(|t| t.x1).max(),
            ) {
                present += 1;
                widths.push(x1 - x0);
            }
        }
        let n = scans.len();
        widths.sort_unstable();
        let changing = match (widths.first(), widths.last()) {
            (Some(&lo), Some(&hi)) => {
                let mid = widths[widths.len() / 2].max(1);
                // More than a quarter of the scans with a box differ by over 15% from the median width.
                let off = widths
                    .iter()
                    .filter(|&&wd| wd.abs_diff(mid) * 100 > mid * 15)
                    .count();
                hi > lo && off * 4 > widths.len()
            }
            _ => false,
        };
        let comes_and_goes = present * 100 < n * 85;
        let stays = own_box * 10 >= n * 9;
        let subtitle = !stays && present * 4 >= n && (changing || comes_and_goes);
        if subtitle {
            dropped.push(d.id.clone());
        }
        !subtitle
    });
    dropped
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
                let (ah, bh) = (a.3 - a.1, b.3 - b.1);
                let (aw, bw) = (a.2 - a.0, b.2 - b.0);
                // Words of one line: side by side, as tall as each other, a word's gap apart.
                // Lines of one caption: one above the other, centred together or mostly over
                // each other. A name bar or a sign beside the caption's row is neither (it was
                // made one with the caption here, and with every line after it, #69).
                let same_line = vert_overlap * 2 >= ah.min(bh)
                    && horiz_overlap == 0
                    && dx <= max_hgap.min(ah.max(bh) * 3 / 2)
                    && ah.max(bh) * 5 <= ah.min(bh) * 8;
                let centred = ((a.0 + a.2) / 2).abs_diff((b.0 + b.2) / 2) * 100 <= frame.0 * 8;
                let stacked = (centred || horiz_overlap * 2 >= aw.min(bw)) && dy <= max_vgap;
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

/// Which luma pixels are persistent edges (luma or chroma), the per-pixel median NV12 frame,
/// and sampled per-frame edge maps (used to distinguish static overlays from changing subtitles).
fn static_layers(frames: &[Frame]) -> (Vec<bool>, Frame, Vec<Vec<bool>>) {
    let (w, h, n) = (frames[0].w, frames[0].h, frames.len());
    let (cw, ch) = (w / 2, h / 2);
    let mut edges = vec![0u16; w * h];
    let keep_step = (n / 12).max(1);
    let mut kept_edges: Vec<Vec<bool>> = Vec::with_capacity(n.min(12));
    for (fi, f) in frames.iter().enumerate() {
        let save = fi % keep_step == 0 && kept_edges.len() < 12;
        let mut fe = if save { vec![false; w * h] } else { Vec::new() };
        let has_uv = cw >= 3 && ch >= 3 && f.uv.len() >= w * ch;
        for y in 1..h - 1 {
            let cy = y / 2;
            let uv_ok_y = has_uv && cy > 0 && cy + 1 < ch;
            for x in 1..w - 1 {
                let p = |i: usize| f.y[i] as i32;
                let i = y * w + x;
                let gy = (p(i + 1) - p(i - 1)).abs() + (p(i + w) - p(i - w)).abs();
                let mut is_edge = gy > EDGE_MIN;
                if !is_edge && uv_ok_y {
                    let cx = x / 2;
                    if cx > 0 && cx + 1 < cw {
                        let left = cy * w + (cx - 1) * 2;
                        let right = cy * w + (cx + 1) * 2;
                        let up = (cy - 1) * w + cx * 2;
                        let down = (cy + 1) * w + cx * 2;
                        let guv = (f.uv[right] as i32 - f.uv[left] as i32).abs()
                            + (f.uv[right + 1] as i32 - f.uv[left + 1] as i32).abs()
                            + (f.uv[down] as i32 - f.uv[up] as i32).abs()
                            + (f.uv[down + 1] as i32 - f.uv[up + 1] as i32).abs();
                        is_edge = guv > CHROMA_EDGE_MIN;
                    }
                }
                if is_edge {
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
    let y = (0..w * h)
        .map(|i| {
            for (k, f) in frames.iter().enumerate() {
                column[k] = f.y[i];
            }
            *column.select_nth_unstable(n / 2).1
        })
        .collect();
    let uv_len = frames[0].uv.len();
    let uv = (0..uv_len)
        .map(|i| {
            for (k, f) in frames.iter().enumerate() {
                column[k] = f.uv.get(i).copied().unwrap_or(128);
            }
            *column.select_nth_unstable(n / 2).1
        })
        .collect();
    let median = Frame {
        pts: frames[0].pts,
        w,
        h,
        y,
        uv,
    };
    (persistent, median, kept_edges)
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
pub(crate) fn fingerprint(parts: &[&str]) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in parts.join("|").bytes() {
        hash = (hash ^ byte as u32).wrapping_mul(0x0100_0193);
    }
    format!("{:04x}", (hash ^ (hash >> 16)) & 0xffff)
}

#[cfg(test)]
mod tests {
    fn tb(x0: usize, x1: usize, y0: usize, y1: usize) -> TextBox {
        TextBox {
            text: String::new(),
            confidence: 1.0,
            x0,
            y0,
            x1,
            y1,
        }
    }

    fn logo_at(id: &str, bbox: Rect) -> Detection {
        Detection {
            kind: Kind::Logo,
            id: id.into(),
            hash: String::new(),
            text: String::new(),
            bbox,
            frame: (854, 480),
            pixels: vec![1],
            spans: vec![],
            manual: false,
        }
    }

    #[test]
    fn captions_mistaken_for_a_logo_are_dropped_and_a_real_bottom_logo_kept() {
        let mut statics = vec![
            logo_at("logo1", (238, 404, 593, 446)),
            logo_at("logo2", (700, 430, 830, 460)),
        ];
        let scans: Vec<(f64, Vec<TextBox>)> = (0..40)
            .map(|i| {
                let mut boxes = vec![tb(705, 825, 434, 456)];
                // Captions: on three scans in four, a different width each line.
                if i % 4 != 3 {
                    let half = 60 + (i * 37) % 110;
                    boxes.push(tb(415 - half, 415 + half, 410, 440));
                }
                (i as f64 * 0.5, boxes)
            })
            .collect();
        let dropped = drop_changing_statics(&mut statics, &scans, (854, 480));
        assert_eq!(dropped, vec!["logo1".to_string()]);
        assert_eq!(statics.len(), 1);
        assert_eq!(statics[0].id, "logo2");
    }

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

        // Issue #56: bottom-left interrogation camera timestamps (slightly higher than 0.91 or
        // using single-colon HH:MM, dots, AM/PM, or month names) must be classified as footage.
        let f480 = (854, 480);
        assert!(is_camera_stamp(
            "03/15/2023 14:22:08",
            (14, 408, 220, 444),
            f480
        ));
        assert!(is_camera_stamp(
            "2023.05.14 02:15 PM",
            (12, 412, 230, 446),
            f480
        ));
        assert!(is_camera_stamp("14:22", (16, 420, 96, 446), f480));
        assert!(is_camera_stamp(
            "MAR 15 2023 14:22",
            (12, 418, 210, 446),
            f480
        ));
        assert!(is_corner_hud_candidate((14, 408, 220, 444), f480));
        // Centered subtitle mentioning a time is NOT a camera stamp.
        assert!(!is_camera_stamp(
            "We left the house at 2:30 yesterday",
            (180, 390, 674, 424),
            f480
        ));
        assert!(!is_corner_hud_candidate((180, 390, 674, 424), f480));
    }

    #[test]
    fn static_red_mark_mid_frame_detected_even_when_ocr_misses_it() {
        // Reproduces #56 item 1: solid red "RC" mark mid-frame on a mid-gray background where
        // luma matches the background (Y ≈ 90) so grayscale OCR returns nothing.
        let (w, h) = (320, 180);
        let mut frames = Vec::new();
        for fi in 0..8 {
            let mut y = vec![90u8; w * h];
            let mut uv = vec![128u8; w * (h / 2)];
            // Moving scene texture everywhere except the static red mark.
            for py in 0..h {
                for px in 0..w {
                    y[py * w + px] = (86 + ((px + py + fi * 7) % 10)) as u8;
                }
            }
            // Static solid red mark at mid-frame (~0.45..0.55 x, ~0.42..0.54 y).
            let (mx0, my0, mx1, my1) = (144, 76, 176, 98);
            for py in my0..my1 {
                for px in mx0..mx1 {
                    y[py * w + px] = 90;
                    let c = (py / 2) * w + (px / 2) * 2;
                    uv[c] = 90; // Cb
                    uv[c + 1] = 224; // Cr (strong red)
                }
            }
            frames.push(Frame {
                pts: crate::Time {
                    value: fi as i64,
                    scale: 1,
                },
                w,
                h,
                y,
                uv,
            });
        }

        let (found, _) = detect_with_ignored(&frames, |_| Ok(vec![])).unwrap();
        assert_eq!(found.len(), 1, "expected red mark detection, got {found:?}");
        let d = &found[0];
        assert_eq!(d.kind, Kind::Logo);
        assert!(d.bbox.0 <= 146 && d.bbox.2 >= 174, "bbox x: {:?}", d.bbox);
        assert!(d.bbox.1 <= 78 && d.bbox.3 >= 96, "bbox y: {:?}", d.bbox);
    }

    #[test]
    fn multiline_logo_expands_through_missed_bottom_line_without_clipping() {
        // Reproduces #56 item 2: 3-line top-left serif logo where OCR only boxes lines 1–2
        // (y = 14..52) and misses line 3 ("Stories") sitting at y = 60..76 (8 px below line 2,
        // extending 24 px past b.y1 — previously hard-clipped at b.y1 + 12 = 64).
        let (w, h) = (320, 180);
        let mut frames = Vec::new();
        for fi in 0..8 {
            let mut y = vec![60u8; w * h];
            let uv = vec![128u8; w * (h / 2)];
            // Draw 3 crisp white text-like bars stacked top-left.
            for &(x0, y0, x1, y1) in &[
                (16usize, 14usize, 108usize, 30usize),
                (16, 36, 100, 52),
                (20, 60, 96, 76), // 3rd line ("Stories")
            ] {
                for py in y0..y1 {
                    for px in x0..x1 {
                        if (px + py) % 3 != 0 {
                            y[py * w + px] = 225;
                        }
                    }
                }
            }
            frames.push(Frame {
                pts: crate::Time {
                    value: fi as i64,
                    scale: 1,
                },
                w,
                h,
                y,
                uv,
            });
        }

        let (found, _) = detect_with_ignored(&frames, |_| {
            Ok(vec![TextBox {
                text: "Red Crime".into(),
                confidence: 0.95,
                x0: 16,
                y0: 14,
                x1: 108,
                y1: 52,
            }])
        })
        .unwrap();
        assert_eq!(found.len(), 1, "expected single merged logo, got {found:?}");
        assert!(
            found[0].bbox.3 >= 76,
            "3rd line should not be clipped: {:?}",
            found[0].bbox
        );
    }
}
