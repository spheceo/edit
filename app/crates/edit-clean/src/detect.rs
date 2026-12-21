//! Source-space detections and selector identities shared by Edit and the CLI.
//! Pixel evidence is measured in overlays and is never trusted from saved boxes.

use serde::{Deserialize, Serialize};
use std::fmt;
/// What kind of thing a detection is. Its name is used in IDs (`logo1`) and selectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Watermarks and channel logos fixed in screen space while visible.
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
    /// A solid plate hid the picture. The agent should check reconstruction
    /// here, even when the rendered frames come from a previous job.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub opaque: bool,
    pub start: f64,
    pub end: f64,
    pub bbox: (usize, usize, usize, usize),
}

impl Detection {
    /// Whether a selector (`logo`, `logo1` or a hash like `a3f9`) refers to this detection.
    pub fn matches(&self, selector: &str) -> bool {
        selector == self.id || selector == self.hash || selector == self.kind.to_string()
    }

    /// Scale boxes and any pixel mask together.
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
pub(crate) fn fingerprint(parts: &[&str]) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in parts.join("|").bytes() {
        hash = (hash ^ byte as u32).wrapping_mul(0x0100_0193);
    }
    format!("{:04x}", (hash ^ (hash >> 16)) & 0xffff)
}

/// Record a shot on the original clock. Adjacent appearances share a selector.
/// Keep the individual boxes for crop visibility and range-specific cache keys.
/// A logo that drops out must never turn into an always-on rectangle.
pub fn record(
    detections: &mut Vec<Detection>,
    plan: &crate::overlays::Plan,
    offset: f64,
    interval: [f64; 2],
) {
    let frame = plan.size();
    for region in plan.measured_regions() {
        let kind = match region.kind {
            "logo" => Kind::Logo,
            "subtitle" => Kind::Subs,
            "moving_logo" => Kind::MovingLogo,
            _ => continue,
        };
        let (start, end) = (
            (offset + region.span[0]).max(interval[0]),
            (offset + region.span[1]).min(interval[1]),
        );
        if end <= start {
            continue;
        }
        let b = region.bounds;
        let same = |d: &Detection| {
            if d.kind != kind {
                return false;
            }
            if matches!(kind, Kind::Subs | Kind::MovingLogo) {
                return true;
            }
            let a = d.bbox;
            let shared = a.2.min(b.2).saturating_sub(a.0.max(b.0))
                * a.3.min(b.3).saturating_sub(a.1.max(b.1));
            let smaller = ((a.2 - a.0) * (a.3 - a.1)).min((b.2 - b.0) * (b.3 - b.1));
            2 * shared >= smaller
        };
        let span = Span {
            opaque: matches!(region.method, "motion-fill" | "opaque-plate"),
            start,
            end,
            bbox: b,
        };
        if let Some(d) = detections.iter_mut().find(|d| same(d)) {
            d.bbox = crate::mask::union(d.bbox, b);
            if let Some(prev) = d.spans.last_mut().filter(|s| {
                s.opaque == span.opaque
                    && s.bbox == b
                    && s.start <= end + 1e-6
                    && s.end >= start - 1e-6
            }) {
                prev.start = prev.start.min(start);
                prev.end = prev.end.max(end);
            } else {
                d.spans.push(span);
            }
        } else {
            let n = detections.iter().filter(|d| d.kind == kind).count() + 1;
            let id = format!("{kind}{n}");
            detections.push(Detection {
                kind,
                hash: fingerprint(&[&id, &format!("{b:?}")]),
                id,
                text: String::new(),
                bbox: b,
                frame,
                pixels: vec![],
                spans: vec![span],
                manual: false,
            });
        }
    }
}
