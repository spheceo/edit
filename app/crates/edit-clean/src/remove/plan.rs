//! Removal strategy types and resolution (`Method`, `SmoothOptions`, `TimeRangeOverride`, `RemovePlan`).
//!
//! Shared between the `aks` Rust SDK and CLI so both expose the exact same removal options:
//! - a default [`Method`] (`auto`, `math`, `smooth`, or `inpaint`);
//! - per-detection / per-kind overrides (`logo:math`, `subs:smooth`, `logo1:inpaint`);
//! - time-range overrides (`0:00-1:00=inpaint`, `subs@1:00-end=smooth`).

use std::fmt;
use std::str::FromStr;

/// The removal code's version, in every chunk's fingerprint: bump it when what a chunk's frames come
/// out as changes, so chunks cleaned by older code are cleaned again (Dec 2: a fix to where logos
/// are removed was never seen, the old chunks reused as they were). 7 (Dec 4): Dec 3–4's fills
/// (letters, kept scenes, hand boxes) went out without it, and pieces nightly-113 had left
/// untouched came back in nightly-115's cleans (5z2se m9, 260 s). 8 (Dec 5): hand boxes over a
/// see-through mark are undone (`remove/tracked.rs`), `math` on a hand box is no longer a no-op.
/// 10 (Dec 8): explicit inpaint reuses a still shot's model fill instead of running the model on
/// every frame (#62).
pub const CHUNK_VERSION: u32 = 10;

use serde::{Deserialize, Serialize};

use crate::{Detection, Kind, Result, Span};

/// How an overlay is removed from frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    /// Pick automatically per overlay and scene: pure-math un-blending for see-through logos,
    /// `a1-lumen` neural inpainting for dark/indoor/interrogation/in-car scenes, and Option 5
    /// [`Method::Texture`] for bright high-detail outdoor scenes or giant tall captions.
    #[default]
    Auto,
    /// Pure-math un-blending (for see-through logos, and a see-through mark that moves under hand
    /// boxes, learned across them) and before/after view alignment + patch fill (for
    /// static-camera subtitles). Uses no neural model.
    Math,
    /// Instant pure-math texture-preserving fill: smooth low-frequency pull-push color stabilized
    /// across frames + real high-frequency surface texture mirrored from clean pixels immediately
    /// above and below the mask. Uses no neural model.
    Texture,
    /// Instant pure-math soft smooth fill (no texture transfer): erases the masked pixels completely,
    /// fills via pull-push pyramid with wide rounded feathering and temporal stabilization. Ideal
    /// for masks or sections where you specifically want a clean soft blur. Uses no neural model.
    Smooth,
    /// Neural patch-inpainter (e.g. `a1-lumen`, built-in or loaded from a `.aksin` weight file).
    Inpaint,
    /// Leave the original pixels untouched (skip this detection or time range).
    Keep,
}

impl Method {
    /// Canonical lowercase name used in CLI flags, SDK serialization, and job fingerprints.
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Auto => "auto",
            Method::Math => "math",
            Method::Texture => "texture",
            Method::Smooth => "smooth",
            Method::Inpaint => "inpaint",
            Method::Keep => "keep",
        }
    }
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Method {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Method::Auto),
            "math" => Ok(Method::Math),
            "texture" | "tex" | "textured" => Ok(Method::Texture),
            "smooth" | "soft-fill" | "blur" | "fill" => Ok(Method::Smooth),
            "inpaint" | "neural" => Ok(Method::Inpaint),
            "keep" | "off" | "none" | "skip" => Ok(Method::Keep),
            other => Err(format!(
                "unknown method '{other}' (expected auto, math, texture, smooth, inpaint, or keep)"
            )),
        }
    }
}

/// Execution backend for neural inpainting (`a1-lumen`) and chunk decode/encode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputeDevice {
    /// Use hardware GPU (`wgpu` compute + hardware decode/encode) when available,
    /// falling back automatically to pure-Rust CPU when only a software adapter exists.
    #[default]
    Auto,
    /// Require hardware GPU (`wgpu` compute).
    Gpu,
    /// Pure-Rust CPU (`gemm`), no GPU device opened. Ideal for headless CPU farm workers.
    Cpu,
}

impl ComputeDevice {
    pub fn as_str(self) -> &'static str {
        match self {
            ComputeDevice::Auto => "auto",
            ComputeDevice::Gpu => "gpu",
            ComputeDevice::Cpu => "cpu",
        }
    }
}

impl fmt::Display for ComputeDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ComputeDevice {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(ComputeDevice::Auto),
            "gpu" => Ok(ComputeDevice::Gpu),
            "cpu" => Ok(ComputeDevice::Cpu),
            other => Err(format!(
                "unknown device '{other}' (expected auto, gpu, or cpu)"
            )),
        }
    }
}

/// Tuning knobs for [`Method::Smooth`] and [`Method::Texture`].
///
/// Pixel distances (`expand`, `feather`, `border_blur`, `texture_radius`) are specified at a
/// 540p reference height and scaled automatically to the actual frame height so 540p, 720p,
/// and 1080p look consistent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct SmoothOptions {
    /// Rounded outward expansion of the core mask before feathering, in 540p reference pixels.
    /// Default: `3` (≈ 4 px at 720p, ≈ 6 px at 1080p).
    pub expand: usize,
    /// Soft feathered transition width outside the expanded core, in 540p reference pixels.
    /// Default: `16` (≈ 21 px at 720p, ≈ 32 px at 1080p).
    pub feather: usize,
    /// Pre-blur radius on clean border pixels before pull-push fill so high-contrast twigs or
    /// pebbles crossing the mask edge don't streak across the hole. Default: `3` (at 540p).
    pub border_blur: usize,
    /// Temporal smoothing radius across neighboring frames (`2` = 5-frame window `t-2..=t+2`,
    /// `0` = single-frame). Default: `2`.
    pub temporal_radius: usize,
    /// High-frequency detail extraction radius for [`Method::Texture`], in 540p reference pixels.
    /// Larger values transfer richer leaves/gravel; smaller values transfer finer grit.
    /// Default: `8` (Option 5: crisp real surface texture).
    pub texture_radius: usize,
    /// Strength of high-frequency surface texture transfer for [`Method::Texture`] (`0..=100`).
    /// Default: `90`.
    pub texture_strength: u8,
}

impl Default for SmoothOptions {
    fn default() -> Self {
        Self {
            expand: 3,
            feather: 16,
            border_blur: 3,
            temporal_radius: 2,
            texture_radius: 8,
            texture_strength: 90,
        }
    }
}

impl SmoothOptions {
    /// Scale a 540p reference pixel radius to `frame_height`, preserving zero as zero.
    pub fn scale_px(ref_px: usize, frame_height: usize) -> usize {
        if ref_px == 0 {
            return 0;
        }
        ((ref_px as f64 * frame_height as f64 / 540.0).round() as usize).max(1)
    }

    /// Stable text summary for job fingerprinting.
    pub fn fingerprint(&self) -> String {
        format!(
            "e{}-f{}-b{}-t{}-tr{}-ts{}",
            self.expand,
            self.feather,
            self.border_blur,
            self.temporal_radius,
            self.texture_radius,
            self.texture_strength
        )
    }
}

/// Override the removal [`Method`] during a time window `[start, end)` in seconds, optionally
/// scoped to a single detection selector (`logo`, `logo1`, `subs`, `a3f9`, …).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct TimeRangeOverride {
    /// Inclusive start timestamp, in seconds.
    pub start: f64,
    /// Exclusive end timestamp, in seconds (`f64::INFINITY` means through the end of the video).
    #[serde(default = "inf_end")]
    pub end: f64,
    /// Optional detection selector (`id`, `hash`, or `kind`). `None` applies to all selected detections.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    /// Removal method to use inside this time window.
    pub method: Method,
}

fn inf_end() -> f64 {
    f64::INFINITY
}

/// A manual region added alongside auto-detected overlays (e.g. a spot the detector missed,
/// specified by the user on the CLI or by the in-app agent).
///
/// Coordinates `[x0, y0, x1, y1]` are treated as normalized `0.0..=1.0` shares of the frame
/// when every value is `<= 1.0`, otherwise as pixel coordinates in the source video frame.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct CustomRegion {
    /// `[x0, y0, x1, y1]` (normalized `0..=1` if all `<= 1.0`, else source pixels).
    pub bbox: [f64; 4],
    /// Optional start time in seconds (`None` = whole video).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<f64>,
    /// Optional end time in seconds (`None` = end of video).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<f64>,
    /// Optional removal method for this region (`None` = plan's default method).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<Method>,
    /// Optional custom id (`custom1`, `custom2`, … if omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Burned-in subtitles inside the box (`=subs`, `{kind: "subs"}`; #70): its letters are found
    /// in it and filled one by one, with the plate and kept scenes a detected subtitle span gets.
    /// Detection misses about half of some tapes' subtitles (5z2se, nggty), and a plain hand box
    /// over them left a soft blurred band.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub subs: bool,
    /// A moving logo seed (`=track`, or `--track`): the box as it is at `start` (0 without one),
    /// followed through the video and replaced by timed boxes before removal (#65).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub track: bool,
}

impl CustomRegion {
    /// Convert this manual region into a [`Detection`] scaled to `frame_size`.
    pub fn to_detection(&self, ordinal: usize, frame_size: (usize, usize)) -> Detection {
        let (fw, fh) = (frame_size.0.max(2), frame_size.1.max(2));
        let normalized = self.bbox.iter().all(|&v| (0.0..=1.0).contains(&v));
        let (x0, y0, x1, y1) = if normalized {
            (
                (self.bbox[0] * fw as f64).round().clamp(0.0, fw as f64) as usize,
                (self.bbox[1] * fh as f64).round().clamp(0.0, fh as f64) as usize,
                (self.bbox[2] * fw as f64).round().clamp(0.0, fw as f64) as usize,
                (self.bbox[3] * fh as f64).round().clamp(0.0, fh as f64) as usize,
            )
        } else {
            (
                self.bbox[0].round().clamp(0.0, fw as f64) as usize,
                self.bbox[1].round().clamp(0.0, fh as f64) as usize,
                self.bbox[2].round().clamp(0.0, fw as f64) as usize,
                self.bbox[3].round().clamp(0.0, fh as f64) as usize,
            )
        };
        let bbox = (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1));
        let spans = match (self.start, self.end) {
            // Subtitles are a timed span even over the whole video: that's what's filled letter by letter.
            (None, None) if self.subs => vec![Span {
                start: 0.0,
                end: f64::INFINITY,
                bbox,
            }],
            (None, None) => vec![],
            (s, e) => vec![Span {
                start: s.unwrap_or(0.0).max(0.0),
                end: e.unwrap_or(f64::INFINITY),
                bbox,
            }],
        };
        let id = self
            .id
            .clone()
            .unwrap_or_else(|| format!("custom{ordinal}"));
        Detection {
            kind: if spans.is_empty() {
                Kind::Logo
            } else {
                Kind::Subs
            },
            id,
            // Its own hash prefix, so a box marked as subtitles is never a chunk made before it was.
            hash: format!("{}{ordinal:03x}", if self.subs { 's' } else { 'c' }),
            text: String::new(),
            bbox,
            frame: (fw, fh),
            pixels: vec![],
            spans,
            // Marked as subtitles, it's filled as found ones are; otherwise nothing about it is trusted (#68).
            manual: !self.subs,
        }
    }

    /// Stable text summary for chunk fingerprinting.
    pub fn fingerprint(&self) -> String {
        let m = self.method.map_or("default", Method::as_str);
        let s = self
            .start
            .map_or_else(|| "0".to_string(), |v| format!("{v:.3}"));
        let e = self.end.map_or_else(
            || "end".to_string(),
            |v| {
                if v.is_infinite() {
                    "end".to_string()
                } else {
                    format!("{v:.3}")
                }
            },
        );
        format!(
            "{:.4},{:.4},{:.4},{:.4}@{s}-{e}={m}{}{}",
            self.bbox[0],
            self.bbox[1],
            self.bbox[2],
            self.bbox[3],
            if self.subs { ",subs" } else { "" },
            if self.track { ",track" } else { "" }
        )
    }
}

/// Parse a custom region spec: `x0,y0,x1,y1[@<start>-<end>][=<method>|=subs|=track]`
/// (e.g. `100,800,600,900@0:48-0:55=smooth`, `0.1,0.8,0.9,0.95=inpaint`, `…@1:02-1:05=subs`
/// for subtitles filled letter by letter, #70, or `…@1:02=track` / `…@1:02-2:00=track` for a
/// moving logo seed, #65). A track with one time follows the whole video from that seed; with a
/// span it seeds at the span's start and follows it to the span's end.
pub fn parse_custom_region(raw: &str) -> std::result::Result<CustomRegion, String> {
    let (lhs, method, subs, track) = match raw.rsplit_once('=') {
        Some((l, m)) if m.trim().eq_ignore_ascii_case("subs") => (l.trim(), None, true, false),
        Some((l, m)) if m.trim().eq_ignore_ascii_case("track") => (l.trim(), None, false, true),
        Some((l, m)) => (l.trim(), Some(m.parse::<Method>()?), false, false),
        None => (raw.trim(), None, false, false),
    };
    let (coords_str, start, end) = match lhs.split_once('@') {
        Some((c, span)) => {
            if let Some((s_str, e_str)) = span.split_once('-') {
                let s = parse_time(s_str)?;
                let e = parse_time(e_str)?;
                if e <= s {
                    return Err(format!("custom region end must be after start in '{raw}'"));
                }
                (c.trim(), Some(s), Some(e))
            } else if track {
                (c.trim(), Some(parse_time(span)?), None)
            } else {
                return Err(format!(
                    "invalid time span '{span}' in custom region '{raw}'"
                ));
            }
        }
        None => (lhs, None, None),
    };
    let nums: std::result::Result<Vec<f64>, _> = coords_str
        .split(',')
        .map(|p| p.trim().parse::<f64>())
        .collect();
    let nums =
        nums.map_err(|_| format!("invalid box coordinates in '{raw}' (expected x0,y0,x1,y1)"))?;
    let [x0, y0, x1, y1] = match nums.as_slice() {
        &[a, b, c, d] => [a, b, c, d],
        _ => return Err(format!("expected 4 box numbers x0,y0,x1,y1 in '{raw}'")),
    };
    if !x0.is_finite()
        || !y0.is_finite()
        || !x1.is_finite()
        || !y1.is_finite()
        || x1 <= x0
        || y1 <= y0
    {
        return Err(format!(
            "invalid box geometry in '{raw}' (need x1 > x0 and y1 > y0)"
        ));
    }
    Ok(CustomRegion {
        bbox: [x0, y0, x1, y1],
        start,
        end,
        method,
        id: None,
        subs,
        track,
    })
}

impl TimeRangeOverride {
    /// Create a range override applying to every selected detection in `[start, end)`.
    pub fn new(start: f64, end: f64, method: Method) -> Self {
        Self {
            start,
            end,
            selector: None,
            method,
        }
    }

    /// Create a range override applying only to detections matching `selector` in `[start, end)`.
    pub fn for_selector(selector: impl Into<String>, start: f64, end: f64, method: Method) -> Self {
        Self {
            start,
            end,
            selector: Some(selector.into()),
            method,
        }
    }

    /// Whether `t` falls inside `[start, end)` and `d` matches `selector` (if present).
    pub fn matches(&self, d: &Detection, t: f64) -> bool {
        t >= self.start && t < self.end && self.selector.as_deref().is_none_or(|s| d.matches(s))
    }

    /// Stable text summary for job fingerprinting.
    pub fn fingerprint(&self) -> String {
        let sel = self.selector.as_deref().unwrap_or("*");
        let end = if self.end.is_infinite() {
            "end".to_string()
        } else {
            format!("{:.3}", self.end)
        };
        format!("{sel}@{:.3}-{end}={}", self.start, self.method)
    }
}

/// Parse a timestamp (`90`, `1:30`, `0:01:30.5`, or `end`).
pub fn parse_time(raw: &str) -> std::result::Result<f64, String> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("end") || s.eq_ignore_ascii_case("inf") {
        return Ok(f64::INFINITY);
    }
    let parts: Vec<&str> = s.split(':').collect();
    let parse_f = |p: &str| {
        p.parse::<f64>()
            .map_err(|_| format!("invalid timestamp '{raw}'"))
    };
    let secs = match parts.as_slice() {
        [s] => parse_f(s)?,
        [m, s] => parse_f(m)? * 60.0 + parse_f(s)?,
        [h, m, s] => parse_f(h)? * 3600.0 + parse_f(m)? * 60.0 + parse_f(s)?,
        _ => {
            return Err(format!(
                "invalid timestamp '{raw}' (use seconds or mm:ss / hh:mm:ss)"
            ))
        }
    };
    if !secs.is_finite() || secs < 0.0 {
        return Err(format!("timestamp '{raw}' must be >= 0"));
    }
    Ok(secs)
}

/// Parse a per-detection override: `<selector>:<method>` or `<selector>=<method>`
/// (e.g. `logo:math`, `subs:smooth`, `logo1=inpaint`).
pub fn parse_override(raw: &str) -> std::result::Result<(String, Method), String> {
    let (sel, meth) = raw
        .split_once(':')
        .or_else(|| raw.split_once('='))
        .ok_or_else(|| {
            format!("invalid override '{raw}' (expected <selector>:<method>, e.g. subs:smooth)")
        })?;
    let sel = sel.trim();
    if sel.is_empty() {
        return Err(format!("missing selector in override '{raw}'"));
    }
    Ok((sel.to_string(), meth.parse()?))
}

/// Parse a time-range override: `[<selector>@]<start>-<end>=<method>`
/// (e.g. `0:00-1:00=inpaint`, `1:00-end=smooth`, `subs@0:00-1:00=inpaint`).
pub fn parse_range_override(raw: &str) -> std::result::Result<TimeRangeOverride, String> {
    let (lhs, meth_str) = raw.rsplit_once('=').ok_or_else(|| {
        format!("invalid range '{raw}' (expected [selector@]<start>-<end>=<method>)")
    })?;
    let method: Method = meth_str.parse()?;
    let (selector, span) = match lhs.split_once('@') {
        Some((sel, rest)) => {
            let sel = sel.trim();
            if sel.is_empty() {
                return Err(format!("empty selector before '@' in '{raw}'"));
            }
            (Some(sel.to_string()), rest.trim())
        }
        None => (None, lhs.trim()),
    };
    let (start_s, end_s) = span.split_once('-').ok_or_else(|| {
        format!("invalid range span '{span}' in '{raw}' (expected <start>-<end>)")
    })?;
    let start = parse_time(start_s)?;
    let end = parse_time(end_s)?;
    if end <= start {
        return Err(format!("range end must be after start in '{raw}'"));
    }
    Ok(TimeRangeOverride {
        start,
        end,
        selector,
        method,
    })
}

/// Validated removal plan assigning a [`Method`] to every selected detection at any timestamp.
///
/// Precedence (highest to lowest):
/// 1. Matching [`TimeRangeOverride`] (specific id/hash > kind > unscoped; later rule wins ties).
/// 2. Matching per-detection override (specific id/hash > kind; later rule wins ties).
/// 3. Default [`Method`].
#[derive(Clone, Debug)]
pub struct RemovePlan {
    default_method: Method,
    overrides: Vec<(String, Method)>,
    ranges: Vec<TimeRangeOverride>,
    /// Per-detection base method (before time-range overrides), indexed parallel to `detections`.
    base_methods: Vec<Method>,
}

impl RemovePlan {
    /// Create a fresh plan assigning `default_method` to `count` detections.
    pub fn new(default_method: Method, count: usize) -> Self {
        Self {
            default_method,
            overrides: Vec::new(),
            ranges: Vec::new(),
            base_methods: vec![default_method; count],
        }
    }

    /// Assign an explicit base method to detection index `idx`.
    pub fn set_detection(&mut self, idx: usize, method: Method) {
        if let Some(slot) = self.base_methods.get_mut(idx) {
            *slot = method;
        }
    }

    /// Append a time-range override.
    pub fn add_range(&mut self, range: TimeRangeOverride) {
        self.ranges.push(range);
    }

    /// Validate `overrides` and `ranges` against `selected` detections and build a plan.
    ///
    /// Unknown selectors fail loudly so typos in CLI flags or SDK calls aren't silently ignored.
    pub fn build(
        selected: &[&Detection],
        default_method: Method,
        overrides: &[(String, Method)],
        ranges: &[TimeRangeOverride],
    ) -> Result<Self> {
        for (sel, _) in overrides {
            if !selected.iter().any(|d| d.matches(sel)) {
                return Err(format!(
                    "method override '{sel}' doesn't match any selected detection"
                )
                .into());
            }
        }
        for r in ranges {
            if r.end <= r.start || r.start < 0.0 || r.start.is_nan() || r.end.is_nan() {
                return Err(format!("invalid time range {}..{}", r.start, r.end).into());
            }
            if let Some(sel) = &r.selector {
                if !selected.iter().any(|d| d.matches(sel)) {
                    return Err(format!(
                        "range override selector '{sel}' doesn't match any selected detection"
                    )
                    .into());
                }
            }
        }
        let base_methods = selected
            .iter()
            .map(|d| resolve_base(d, default_method, overrides))
            .collect();
        Ok(Self {
            default_method,
            overrides: overrides.to_vec(),
            ranges: ranges.to_vec(),
            base_methods,
        })
    }

    /// Whether any detection in `detections` requires active cleaning (not [`Method::Keep`])
    /// inside `[chunk_start, chunk_end)` (with a small margin for subtitle fade-in/out).
    pub fn chunk_has_work(
        &self,
        detections: &[Detection],
        chunk_start: f64,
        chunk_end: f64,
    ) -> bool {
        const MARGIN: f64 = 0.2;
        for (idx, d) in detections.iter().enumerate() {
            let active_in_chunk = d.spans.is_empty()
                || d.spans
                    .iter()
                    .any(|s| s.end + MARGIN >= chunk_start && s.start - MARGIN <= chunk_end);
            if !active_in_chunk {
                continue;
            }
            let base = self.base_method(idx);
            let any_range_active = self.ranges.iter().any(|r| {
                r.end > chunk_start
                    && r.start < chunk_end
                    && r.selector.as_deref().is_none_or(|s| d.matches(s))
                    && r.method != Method::Keep
            });
            let fully_kept = self.ranges.iter().any(|r| {
                r.start <= chunk_start
                    && r.end >= chunk_end
                    && r.selector.as_deref().is_none_or(|s| d.matches(s))
                    && r.method == Method::Keep
            });
            if (base != Method::Keep && !fully_kept) || any_range_active {
                return true;
            }
        }
        false
    }

    /// Fingerprint covering ONLY the detections and overrides overlapping `[chunk_start, chunk_end)`,
    /// and the removal code's version (`CHUNK_VERSION`).
    ///
    /// Changing a `--range` override at `0:48-0:55` changes this string ONLY for the chunk
    /// containing `0:48-0:55`, leaving every other chunk's cache key untouched.
    pub fn chunk_fingerprint(
        &self,
        detections: &[Detection],
        smooth: SmoothOptions,
        chunk_start: f64,
        chunk_end: f64,
    ) -> String {
        const MARGIN: f64 = 0.2;
        let mut parts = Vec::new();
        for (idx, d) in detections.iter().enumerate() {
            let overlapping_spans: Vec<String> = if d.spans.is_empty() {
                vec![format!("static:{:?}", d.bbox)]
            } else {
                d.spans
                    .iter()
                    .filter(|s| s.end + MARGIN >= chunk_start && s.start - MARGIN <= chunk_end)
                    .map(|s| format!("{:.3}-{:.3}:{:?}", s.start, s.end, s.bbox))
                    .collect()
            };
            if overlapping_spans.is_empty() {
                continue;
            }
            let base = self.base_method(idx);
            let rngs: Vec<String> = self
                .ranges
                .iter()
                .filter(|r| {
                    r.end > chunk_start
                        && r.start < chunk_end
                        && r.selector.as_deref().is_none_or(|s| d.matches(s))
                })
                .map(TimeRangeOverride::fingerprint)
                .collect();
            parts.push(format!(
                "{}({}):{}[{}]|{}",
                d.id,
                d.hash,
                base,
                overlapping_spans.join(","),
                rngs.join(",")
            ));
        }
        format!(
            "v{CHUNK_VERSION}|sm={}|{}",
            smooth.fingerprint(),
            parts.join(";")
        )
    }

    /// Default method when no override matches.
    pub fn default_method(&self) -> Method {
        self.default_method
    }

    /// Base method for detection index `idx` (outside of any time-range override).
    pub fn base_method(&self, idx: usize) -> Method {
        self.base_methods
            .get(idx)
            .copied()
            .unwrap_or(self.default_method)
    }

    /// Resolved [`Method`] for detection `d` (at index `idx` in `selected`) at timestamp `t`.
    pub fn method_at(&self, idx: usize, d: &Detection, t: f64) -> Method {
        let mut best: Option<(u8, Method)> = None;
        for r in &self.ranges {
            if r.matches(d, t) {
                let spec = match &r.selector {
                    None => 0,
                    Some(s) => specificity(d, s),
                };
                if best.is_none_or(|(b, _)| spec >= b) {
                    best = Some((spec, r.method));
                }
            }
        }
        best.map(|(_, m)| m)
            .unwrap_or_else(|| self.base_method(idx))
    }

    /// Whether any selected detection or time range explicitly asks for `target` (or `Auto`).
    pub fn may_use(&self, target: Method) -> bool {
        self.base_methods
            .iter()
            .any(|&m| m == target || m == Method::Auto)
            || self
                .ranges
                .iter()
                .any(|r| r.method == target || r.method == Method::Auto)
    }

    /// Whether any selected detection or time range *explicitly* requests [`Method::Inpaint`].
    pub fn requires_inpaint(&self) -> bool {
        self.base_methods.contains(&Method::Inpaint)
            || self.ranges.iter().any(|r| r.method == Method::Inpaint)
    }

    /// Stable text summary for job fingerprinting.
    pub fn fingerprint(&self) -> String {
        let ovs: Vec<String> = self
            .overrides
            .iter()
            .map(|(s, m)| format!("{s}:{m}"))
            .collect();
        let rngs: Vec<String> = self
            .ranges
            .iter()
            .map(TimeRangeOverride::fingerprint)
            .collect();
        format!(
            "m={}|ov={}|rg={}",
            self.default_method,
            ovs.join(","),
            rngs.join(",")
        )
    }
}

fn specificity(d: &Detection, selector: &str) -> u8 {
    if selector == d.id || selector == d.hash {
        2
    } else {
        1
    }
}

fn resolve_base(d: &Detection, default_method: Method, overrides: &[(String, Method)]) -> Method {
    let mut best: Option<(u8, Method)> = None;
    for (sel, meth) in overrides {
        if d.matches(sel) {
            let spec = specificity(d, sel);
            if best.is_none_or(|(b, _)| spec >= b) {
                best = Some((spec, *meth));
            }
        }
    }
    best.map(|(_, m)| m).unwrap_or(default_method)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Kind;

    fn det(kind: Kind, id: &str, hash: &str) -> Detection {
        Detection {
            kind,
            id: id.into(),
            hash: hash.into(),
            text: String::new(),
            bbox: (0, 0, 20, 20),
            frame: (640, 360),
            pixels: vec![],
            spans: vec![],
            manual: false,
        }
    }

    #[test]
    fn parses_methods_times_and_overrides() {
        assert_eq!("smooth".parse::<Method>().unwrap(), Method::Smooth);
        assert_eq!("soft-fill".parse::<Method>().unwrap(), Method::Smooth);
        assert_eq!("inpaint".parse::<Method>().unwrap(), Method::Inpaint);
        assert_eq!("math".parse::<Method>().unwrap(), Method::Math);
        assert_eq!("auto".parse::<Method>().unwrap(), Method::Auto);
        assert!("bogus".parse::<Method>().is_err());

        assert_eq!(parse_time("90").unwrap(), 90.0);
        assert_eq!(parse_time("1:30").unwrap(), 90.0);
        assert_eq!(parse_time("1:02:03.5").unwrap(), 3723.5);
        assert!(parse_time("end").unwrap().is_infinite());

        assert_eq!(
            parse_override("subs:smooth").unwrap(),
            ("subs".into(), Method::Smooth)
        );
        assert_eq!(
            parse_override("logo1=inpaint").unwrap(),
            ("logo1".into(), Method::Inpaint)
        );

        let r = parse_range_override("subs@0:00-1:00=inpaint").unwrap();
        assert_eq!(r.selector.as_deref(), Some("subs"));
        assert_eq!(r.start, 0.0);
        assert_eq!(r.end, 60.0);
        assert_eq!(r.method, Method::Inpaint);

        let r2 = parse_range_override("1:00-end=smooth").unwrap();
        assert!(r2.selector.is_none());
        assert!(r2.end.is_infinite());
        assert_eq!(r2.method, Method::Smooth);

        let seed = parse_custom_region("0.1,0.2,0.3,0.4@1:02=track").unwrap();
        assert!(seed.track);
        assert_eq!(seed.start, Some(62.0));
        assert_eq!(seed.end, None);
        let ranged = parse_custom_region("10,20,30,40@1:02-2:00=track").unwrap();
        assert!(ranged.track);
        assert_eq!(ranged.end, Some(120.0));
        assert!(parse_custom_region("10,20,30,40@1:02").is_err());
    }

    #[test]
    fn plan_precedence_and_validation() {
        let d_logo1 = det(Kind::Logo, "logo1", "aaaa");
        let d_logo2 = det(Kind::Logo, "logo2", "bbbb");
        let d_subs1 = det(Kind::Subs, "subs1", "cccc");
        let sel = [&d_logo1, &d_logo2, &d_subs1];

        let plan = RemovePlan::build(
            &sel,
            Method::Smooth,
            &[
                ("logo".into(), Method::Math),
                ("logo2".into(), Method::Inpaint),
            ],
            &[
                TimeRangeOverride::new(0.0, 60.0, Method::Inpaint),
                TimeRangeOverride::for_selector("logo1", 0.0, 60.0, Method::Math),
            ],
        )
        .unwrap();

        // Inside 0..60: logo1's scoped range wins over unscoped range; subs1 gets unscoped Inpaint.
        assert_eq!(plan.method_at(0, &d_logo1, 10.0), Method::Math);
        assert_eq!(plan.method_at(1, &d_logo2, 10.0), Method::Inpaint);
        assert_eq!(plan.method_at(2, &d_subs1, 10.0), Method::Inpaint);

        // Outside 0..60: falls back to per-detection overrides (specific id beats kind) then default.
        assert_eq!(plan.method_at(0, &d_logo1, 90.0), Method::Math);
        assert_eq!(plan.method_at(1, &d_logo2, 90.0), Method::Inpaint);
        assert_eq!(plan.method_at(2, &d_subs1, 90.0), Method::Smooth);

        // Unknown selector fails loudly.
        assert!(
            RemovePlan::build(&sel, Method::Smooth, &[("nope".into(), Method::Math)], &[]).is_err()
        );
    }
}
