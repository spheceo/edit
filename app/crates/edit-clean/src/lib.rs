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
pub mod fixed;
pub mod frame;
pub mod inpaint;
#[cfg(feature = "gpu")]
pub mod inpaint_gpu;
mod mask;
pub mod overlays;
pub mod pipeline;
pub mod remove;

pub use detect::{
    camera_stamp_lines, detect, detect_text, detect_text_with_options, detect_with_ignored,
    detect_with_ignored_color, drop_changing_statics, is_camera_stamp, is_corner_hud_candidate,
    Detection, Kind, Span, TextBox,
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
    TimeRangeOverride, TrackedMark,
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

        // Append manual custom regions as synthetic detections, boxes drawn side by side as one
        // (`merge_touching`).
        let mut methods = Vec::new();
        let mut manual = Vec::new();
        for (d, m) in merge_touching(&self.custom_regions, frame_size) {
            manual.push(d);
            methods.push(m);
        }
        share_overlaps(&mut manual);
        combined.extend(manual);

        let refs: Vec<&Detection> = combined.iter().collect();
        let mut plan = self.build_plan(&refs)?;
        // Apply each custom region's explicit method (if specified).
        for (i, m) in methods.into_iter().enumerate() {
            if let Some(m) = m {
                plan.set_detection(base_count + i, m);
            }
        }
        Ok((combined, plan))
    }
}

/// Hand-drawn boxes as detections, those that touch or nearly touch while both are on (and
/// share a method, and weren't named) as one: each box was filled alone, so the box beside it,
/// still showing its overlay, was part of what its fill was made from, and a YouTube
/// Like/Share/Subscribe bar drawn as one box per button came out a flat grey strip with the
/// next button's red in it, whatever the method (Dec 4, 5z2se m9). One detection with a span
/// per box fills their union, the scene between them kept.
fn merge_touching(
    regions: &[CustomRegion],
    frame_size: (usize, usize),
) -> Vec<(Detection, Option<Method>)> {
    let gap = (frame_size.1.max(2) as f64 * 0.04).round() as usize;
    let dets: Vec<Detection> = regions
        .iter()
        .enumerate()
        .map(|(i, r)| r.to_detection(i + 1, frame_size))
        .collect();
    let time = |d: &Detection| {
        d.spans
            .first()
            .map_or((0.0, f64::INFINITY), |s| (s.start, s.end))
    };
    let near = |a: &Detection, b: &Detection| {
        let (a, b) = (a.bbox, b.bbox);
        a.0 <= b.2 + gap && b.0 <= a.2 + gap && a.1 <= b.3 + gap && b.1 <= a.3 + gap
    };
    let mergeable = |i: usize, j: usize| {
        let (ri, rj) = (&regions[i], &regions[j]);
        let ((s0, e0), (s1, e1)) = (time(&dets[i]), time(&dets[j]));
        // On together, for most of the longer one's time: boxes tracking a moving mark second by
        // second, or one beside a long subtitle window, aren't one overlay, and chaining them
        // made one detection of a whole video's boxes that was then mostly skipped (Dec 4,
        // nightly-113, 5z2se m9's ~1,400 tracked watermark boxes). A whole-video box is never
        // joined.
        let both = e0.min(e1) - s0.max(s1);
        let longer = (e0 - s0).max(e1 - s1);
        ri.id.is_none()
            && rj.id.is_none()
            && ri.method == rj.method
            && ri.subs == rj.subs
            && !dets[i].spans.is_empty()
            && !dets[j].spans.is_empty()
            && longer.is_finite()
            && both >= 0.8 * longer
            && near(&dets[i], &dets[j])
    };
    // Union-find over the boxes, a group joined through any pair.
    let mut group: Vec<usize> = (0..dets.len()).collect();
    fn root(g: &mut [usize], mut i: usize) -> usize {
        while g[i] != i {
            g[i] = g[g[i]];
            i = g[i];
        }
        i
    }
    for i in 0..dets.len() {
        for j in i + 1..dets.len() {
            if mergeable(i, j) {
                let (a, b) = (root(&mut group, i), root(&mut group, j));
                group[b.max(a)] = a.min(b);
            }
        }
    }
    let mut out: Vec<(Detection, Option<Method>)> = Vec::new();
    let mut at: Vec<Option<usize>> = vec![None; dets.len()];
    for (i, d) in dets.iter().enumerate() {
        let r = root(&mut group, i);
        match at[r] {
            None => {
                at[r] = Some(out.len());
                out.push((d.clone(), regions[i].method));
            }
            Some(k) => {
                let into = &mut out[k].0;
                let (start, end) = time(d);
                into.spans.push(Span {
                    start,
                    end,
                    bbox: d.bbox,
                });
                into.bbox = (
                    into.bbox.0.min(d.bbox.0),
                    into.bbox.1.min(d.bbox.1),
                    into.bbox.2.max(d.bbox.2),
                    into.bbox.3.max(d.bbox.3),
                );
            }
        }
    }
    out
}

/// Each timed hand box also fills, while both are on, any other hand box that overlaps it:
/// boxes on at different times (a subtitle window over a button bar, a tracked mark's next
/// box) were filled one after the other from the frame as it came, so each one's fill was made
/// from the other's overlay and left a flat strip where they met (Dec 4, 5z2se m9). A span of
/// the other's box for the time they share makes each hole their union there; only direct
/// neighbours, so tracked boxes never chain into one.
fn share_overlaps(dets: &mut [Detection]) {
    let own: Vec<Vec<Span>> = dets
        .iter()
        .map(|d| {
            if d.spans.is_empty() {
                vec![Span {
                    start: 0.0,
                    end: f64::INFINITY,
                    bbox: d.bbox,
                }]
            } else {
                d.spans.clone()
            }
        })
        .collect();
    let overlap = |a: (usize, usize, usize, usize), b: (usize, usize, usize, usize)| {
        a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3
    };
    for (i, d) in dets.iter_mut().enumerate() {
        if d.spans.is_empty() {
            continue;
        }
        for mine in &own[i] {
            for (j, theirs) in own.iter().enumerate() {
                if j == i {
                    continue;
                }
                for o in theirs {
                    let (start, end) = (mine.start.max(o.start), mine.end.min(o.end));
                    if start < end && overlap(mine.bbox, o.bbox) {
                        d.spans.push(Span {
                            start,
                            end,
                            bbox: o.bbox,
                        });
                    }
                }
            }
        }
    }
}

/// Filter `found` by `--only` and `--keep` selectors (id, hash, or kind).
/// `boxes` is `only`'s manual-regions selector: it never matches a detected overlay,
/// and the hand boxes themselves are appended after this filtering (#168).
pub fn select<'a>(
    found: &'a [Detection],
    only: &[String],
    keep: &[String],
) -> Result<Vec<&'a Detection>> {
    for sel in only {
        if sel.trim().eq_ignore_ascii_case("boxes") {
            continue;
        }
        if !found.iter().any(|d| matches_selector(d, sel)) {
            return Err(format!("nothing matches '{sel}'").into());
        }
    }
    for sel in keep {
        if !found.iter().any(|d| matches_selector(d, sel)) {
            return Err(format!("nothing matches '{sel}'").into());
        }
    }
    Ok(found
        .iter()
        .filter(|d| {
            let wanted = only.is_empty()
                || only
                    .iter()
                    .any(|s| !s.trim().eq_ignore_ascii_case("boxes") && matches_selector(d, s));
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
    #[test]
    fn boxes_drawn_side_by_side_are_filled_as_one() {
        let region = |x0: f64, x1: f64, start: f64| CustomRegion {
            bbox: [x0, 0.765, x1, 0.85],
            start: Some(start),
            end: Some(start + 4.5),
            method: None,
            id: None,
            subs: false,
            track: false,
        };
        // Like / Share / Subscribe, one box each, and a box elsewhere at another time.
        let opts = RemoveOptions {
            custom_regions: vec![
                region(0.26, 0.39, 21.7),
                region(0.395, 0.52, 21.7),
                region(0.53, 0.69, 21.7),
                region(0.26, 0.39, 40.0),
            ],
            ..RemoveOptions::default()
        };
        let (dets, plan) = opts.resolve(&[], (1920, 1080)).unwrap();
        assert_eq!(dets.len(), 2);
        // A watermark tracked second by second, under a long subtitle window: none joined.
        let mut tracked: Vec<CustomRegion> = (0..20)
            .map(|k| CustomRegion {
                bbox: [0.21, 0.545, 0.43, 0.787],
                start: Some(15.0 + k as f64),
                end: Some(16.04 + k as f64),
                method: None,
                id: None,
                subs: false,
                track: false,
            })
            .collect();
        tracked.push(CustomRegion {
            bbox: [0.2, 0.8, 0.8, 0.9],
            start: Some(15.0),
            end: Some(19.0),
            method: None,
            id: None,
            subs: false,
            track: false,
        });
        let opts2 = RemoveOptions {
            custom_regions: tracked,
            ..RemoveOptions::default()
        };
        assert_eq!(opts2.resolve(&[], (1920, 1080)).unwrap().0.len(), 21);
        // A subtitle window over the button bar for part of its time: each takes the other in
        // while both are on.
        let opts3 = RemoveOptions {
            custom_regions: vec![
                region(0.26, 0.39, 21.7),
                CustomRegion {
                    bbox: [0.296, 0.804, 0.732, 0.913],
                    start: Some(21.22),
                    end: Some(23.47),
                    method: None,
                    id: None,
                    subs: false,
                    track: false,
                },
            ],
            ..RemoveOptions::default()
        };
        let d3 = opts3.resolve(&[], (1920, 1080)).unwrap().0;
        assert_eq!(d3.len(), 2);
        assert_eq!(d3[0].spans.len(), 2);
        assert_eq!((d3[0].spans[1].start, d3[0].spans[1].end), (21.7, 23.47));
        assert_eq!(d3[1].spans.len(), 2);
        assert_eq!(dets[0].spans.len(), 3);
        assert!(dets[0].manual);
        assert_eq!(dets[0].bbox.0, 499);
        assert_eq!(dets[0].bbox.2, 1325);
        assert_eq!(dets[1].spans.len(), 1);
        assert_eq!(plan.method_at(0, &dets[0], 22.0), Method::Auto);
    }

    /// A hand box marked as subtitles (#70) is filled as found subtitles are, letter by letter:
    /// not a `manual` box, a timed span even over the whole video, never joined to a plain box,
    /// and never the same chunk as the plain box it was.
    #[test]
    fn a_box_marked_as_subtitles_is_filled_as_found_ones() {
        let plain = remove::plan::parse_custom_region("0.2,0.8,0.8,0.9@1:02-1:05").unwrap();
        let subs = remove::plan::parse_custom_region("0.2,0.8,0.8,0.9@1:02-1:05=subs").unwrap();
        assert!(subs.subs && subs.method.is_none() && !plain.subs);
        let whole = remove::plan::parse_custom_region("0.2,0.8,0.8,0.9=SUBS").unwrap();
        let opts = RemoveOptions {
            custom_regions: vec![plain.clone(), subs.clone(), whole],
            ..RemoveOptions::default()
        };
        let (dets, plan) = opts.resolve(&[], (1920, 1080)).unwrap();
        assert_eq!(dets.len(), 3);
        assert!(dets[0].manual && !dets[1].manual && !dets[2].manual);
        assert_eq!(dets[1].kind, Kind::Subs);
        // Its own span over the whole video (the others' boxes join it while they're on: `share_overlaps`).
        assert!(dets[2].spans[0].start == 0.0 && dets[2].spans[0].end.is_infinite());
        let plain_only = RemoveOptions {
            custom_regions: vec![plain],
            ..RemoveOptions::default()
        };
        let subs_only = RemoveOptions {
            custom_regions: vec![subs],
            ..RemoveOptions::default()
        };
        let (pd, pp) = plain_only.resolve(&[], (1920, 1080)).unwrap();
        let (sd, sp) = subs_only.resolve(&[], (1920, 1080)).unwrap();
        let smooth = SmoothOptions::default();
        assert_ne!(
            pp.chunk_fingerprint(&pd, smooth, 60.0, 75.0),
            sp.chunk_fingerprint(&sd, smooth, 60.0, 75.0)
        );
        assert!(plan.chunk_has_work(&dets, 60.0, 75.0));
    }
}
