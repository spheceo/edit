//! Overlay, subtitle, and watermark detection and removal engine for Edit.
//!
//! Pure Rust, zero `unsafe` code, platform-free: operates on decoded NV12 frames
//! and ships with the built-in `a1-lumen` temporal neural inpainter embedded.
//!
//! Supported removal methods (all selectable globally, per-detection, or per
//! time range):
//! - [`Method::Auto`] — scene-adaptive default: pure-math un-blending for
//!   translucent static watermarks, `a1-lumen` neural inpainting for dark,
//!   night, indoor, interrogation, and in-car scenes, and Option 5 texture
//!   transfer for bright high-detail outdoor scenes or giant tall captions,
//!   locked per subtitle span with hysteresis so it never flickers.
//! - [`Method::Math`] — pure-math alpha un-blending / temporal plate fill.
//! - [`Method::Texture`] — vertical high-frequency mirrored texture transfer
//!   over a soft feathered border fill.
//! - [`Method::Smooth`] — soft feathered border-inward smooth fill.
//! - [`Method::Inpaint`] — temporal neural inpainting (`a1-lumen`).
//! - [`Method::Keep`] — explicitly skip a detection (or time range), leaving
//!   original pixels untouched.

#![deny(unsafe_code)]
// Dense image/tensor pixel loops index pre-validated (w*h, c*h*w) buffers checked at every entry point.
#![allow(clippy::indexing_slicing)]

pub mod detect;
pub mod frame;
pub mod inpaint;
#[cfg(feature = "gpu")]
pub mod inpaint_gpu;
mod mask;
pub mod pipeline;
pub mod remove;

pub use detect::{
    detect, detect_text, detect_text_with_options, detect_with_ignored, detect_with_ignored_color,
    drop_changing_statics, is_camera_stamp, is_corner_hud_candidate, Detection, Kind, Span,
    TextBox,
};
pub use frame::{Frame, Gray, Time};
pub use inpaint::{Inpainter, Scratch, BUILTIN_MODELS};
#[cfg(feature = "gpu")]
pub use inpaint_gpu::GpuInpainter;
pub use pipeline::{
    expand_subtitle_plate, load_model_for_plan, measure_scene_metrics, prefer_texture_in_auto,
    FramePipeline, PipelineStats, RegionStats, SceneMetrics, DEFAULT_MODEL_NAME,
};
pub use remove::{
    parse_custom_region, parse_override, parse_range_override, parse_time, smooth_fill_region,
    smooth_fill_temporal, texture_fill_region, texture_fill_temporal, ComputeDevice, CustomRegion,
    Method, RemovePlan, Remover, SmoothOptions, SmoothQueue, SmoothRemover, Subtitles,
    TimeRangeOverride,
};

use std::path::PathBuf;

/// Any error, with a human-readable message.
pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;

/// High-level removal configuration shared by the CLI, server, and in-app agent.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
pub struct RemoveOptions {
    /// Remove only detections matching these selectors (id, hash, or kind). Empty = all.
    #[serde(default)]
    pub only: Vec<String>,
    /// Keep detections matching these selectors (exclude from removal).
    #[serde(default)]
    pub keep: Vec<String>,
    /// Default removal method (`Method::Auto` unless overridden).
    #[serde(default)]
    pub method: Method,
    /// Per-detection method overrides `(selector, method)`.
    #[serde(default)]
    pub overrides: Vec<(String, Method)>,
    /// Time-range method overrides (highest precedence).
    #[serde(default)]
    pub range_overrides: Vec<TimeRangeOverride>,
    /// Manual custom regions injected alongside auto-detected overlays.
    #[serde(default)]
    pub custom_regions: Vec<CustomRegion>,
    /// Tuning for `Smooth` / `Texture` fill.
    #[serde(default)]
    pub smooth: SmoothOptions,
    /// Extra outward expansion (in source frame pixels) applied to every timed subtitle/text span
    /// box (useful when a subtitle sits inside an unusually wide background plate or border).
    #[serde(default)]
    pub subs_expand: usize,
    /// Optional neural model name (`a1-lumen`) or `.aksin` path.
    #[serde(default)]
    pub model: Option<PathBuf>,
    /// Worker threads (`0` = auto).
    #[serde(default)]
    pub threads: usize,
    /// Compute device (`auto` = GPU by default with CPU fallback, `gpu` = require GPU, `cpu` = pure CPU).
    #[serde(default)]
    pub device: ComputeDevice,
}

impl RemoveOptions {
    /// Set the default removal [`Method`].
    pub fn method(mut self, method: Method) -> Self {
        self.method = method;
        self
    }

    /// Build a validated [`RemovePlan`] for the selected detections (including any
    /// custom regions appended via [`merge_detections`]).
    pub fn build_plan(&self, selected: &[&Detection]) -> Result<RemovePlan> {
        let mut plan = RemovePlan::new(self.method, selected.len());
        for (selector, method) in &self.overrides {
            let mut matched = false;
            for (i, d) in selected.iter().enumerate() {
                if matches_selector(d, selector) {
                    plan.set_detection(i, *method);
                    matched = true;
                }
            }
            if !matched {
                return Err(format!(
                    "override '{selector}:{method}': nothing matches '{selector}'"
                )
                .into());
            }
        }
        for r in &self.range_overrides {
            if let Some(sel) = &r.selector {
                if !selected.iter().any(|d| matches_selector(d, sel)) {
                    return Err(format!("range override '{sel}': nothing matches '{sel}'").into());
                }
            }
            plan.add_range(r.clone());
        }
        Ok(plan)
    }

    /// Combine selected auto-detected overlays with any manual [`Self::custom_regions`]
    /// into a unified detection list and build the matching [`RemovePlan`].
    pub fn resolve(
        &self,
        detected: &[Detection],
        frame_size: (usize, usize),
    ) -> Result<(Vec<Detection>, RemovePlan)> {
        let mut combined: Vec<Detection> = select(detected, &self.only, &self.keep)?
            .into_iter()
            .cloned()
            .collect();
        if self.subs_expand > 0 {
            let (fw, fh) = (frame_size.0.max(2), frame_size.1.max(2));
            for d in &mut combined {
                if d.spans.is_empty() {
                    continue;
                }
                let (dw, dh) = if d.frame.0 > 0 && d.frame.1 > 0 {
                    d.frame
                } else {
                    (fw, fh)
                };
                let ex = ((self.subs_expand as f64 * dw as f64) / fw as f64).round() as usize;
                let ey = ((self.subs_expand as f64 * dh as f64) / fh as f64).round() as usize;
                let grow_rect = |r: (usize, usize, usize, usize)| {
                    (
                        r.0.saturating_sub(ex),
                        r.1.saturating_sub(ey),
                        (r.2 + ex).min(dw),
                        (r.3 + ey).min(dh),
                    )
                };
                d.bbox = grow_rect(d.bbox);
                for s in &mut d.spans {
                    s.bbox = grow_rect(s.bbox);
                }
            }
        }
        let base_count = combined.len();

        // Append manual custom regions as synthetic detections.
        for (i, region) in self.custom_regions.iter().enumerate() {
            combined.push(region.to_detection(i + 1, frame_size));
        }

        let refs: Vec<&Detection> = combined.iter().collect();
        let mut plan = self.build_plan(&refs)?;
        // Apply each custom region's explicit method (if specified).
        for (i, region) in self.custom_regions.iter().enumerate() {
            if let Some(m) = region.method {
                plan.set_detection(base_count + i, m);
            }
        }
        Ok((combined, plan))
    }
}

/// Filter `found` by `--only` and `--keep` selectors (id, hash, or kind).
pub fn select<'a>(
    found: &'a [Detection],
    only: &[String],
    keep: &[String],
) -> Result<Vec<&'a Detection>> {
    for list in [only, keep] {
        for sel in list {
            if !found.iter().any(|d| matches_selector(d, sel)) {
                return Err(format!("nothing matches '{sel}'").into());
            }
        }
    }
    Ok(found
        .iter()
        .filter(|d| {
            let wanted = only.is_empty() || only.iter().any(|s| matches_selector(d, s));
            let kept = keep.iter().any(|s| matches_selector(d, s));
            wanted && !kept
        })
        .collect())
}

/// Whether `selector` matches `d` by id (`logo1`), hash (`a3f9`), or kind (`logo`/`subs`/`text`).
pub fn matches_selector(d: &Detection, selector: &str) -> bool {
    let s = selector.trim();
    d.id.eq_ignore_ascii_case(s)
        || d.hash.eq_ignore_ascii_case(s)
        || d.kind.label().eq_ignore_ascii_case(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_region_keep_override_and_chunk_fingerprint_isolation() {
        let detected = vec![Detection {
            kind: Kind::Subs,
            id: "subs1".into(),
            hash: "d4e5".into(),
            text: String::new(),
            bbox: (40, 120, 200, 144),
            frame: (320, 180),
            pixels: vec![],
            spans: vec![
                Span {
                    start: 5.0,
                    end: 12.0,
                    bbox: (40, 120, 200, 144),
                },
                Span {
                    start: 48.0,
                    end: 55.0,
                    bbox: (40, 120, 200, 144),
                },
            ],
            manual: false,
        }];

        let custom = parse_custom_region("0.1,0.1,0.3,0.2@48-55=smooth").unwrap();
        let mut opts_a = RemoveOptions::default().method(Method::Auto);
        let (dets_a, plan_a) = opts_a.resolve(&detected, (320, 180)).unwrap();

        opts_a
            .range_overrides
            .push(parse_range_override("subs1@0:48-0:55=keep").unwrap());
        opts_a.custom_regions.push(custom);
        let (dets_b, plan_b) = opts_a.resolve(&detected, (320, 180)).unwrap();

        // Chunk 0 (0..15s) is unaffected by the 48..55s range override & custom region!
        assert_eq!(
            plan_a.chunk_fingerprint(&dets_a, opts_a.smooth, 0.0, 15.0),
            plan_b.chunk_fingerprint(&dets_b, opts_a.smooth, 0.0, 15.0),
        );
        // Chunk covering 45..60s DOES change fingerprint.
        assert_ne!(
            plan_a.chunk_fingerprint(&dets_a, opts_a.smooth, 45.0, 60.0),
            plan_b.chunk_fingerprint(&dets_b, opts_a.smooth, 45.0, 60.0),
        );

        // Verify `keep` leaves original pixels untouched on subs1 at t=50s while custom1 cleans with smooth.
        assert_eq!(plan_b.method_at(0, &dets_b[0], 50.0), Method::Keep);
        assert_eq!(plan_b.method_at(1, &dets_b[1], 50.0), Method::Smooth);
        assert!(!plan_a.chunk_has_work(&dets_a, 20.0, 35.0));
        assert!(plan_a.chunk_has_work(&dets_a, 0.0, 15.0));
    }
}
