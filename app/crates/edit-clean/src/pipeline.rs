//! Unified frame removal pipeline combining pure-math (`Math`), stabilized smooth fill (`Smooth`),
//! and neural patch inpainting (`Inpaint`, e.g. `a1-lumen`) behind one cross-platform API.
//!
//! Works identically on Linux and macOS on native NV12 [`Frame`]s.

mod caption_mask;

use std::collections::{HashMap, VecDeque};
use std::env;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::inpaint::{pushpull_fill, Inpainter, Scratch};
#[cfg(feature = "gpu")]
use crate::inpaint_gpu::GpuInpainter;
use crate::remove::still::{is_cut_between, Still};
use crate::remove::TrackedMark;
use crate::{
    smooth_fill_region, smooth_fill_temporal, texture_fill_region, texture_fill_temporal,
    Detection, Frame, Gray, Kind, Method, RemovePlan, Remover, Result, SmoothOptions,
    SmoothRemover, Subtitles,
};

/// Number of ready frames accumulated per batched GPU inpaint submission (`push_batched`).
const GPU_BATCH_FRAMES: usize = 16;

/// Default built-in model name when neural inpainting is requested without an explicit path.
pub const DEFAULT_MODEL_NAME: &str = "a1-lumen";

/// Padding around an active detection box when cropping for the neural inpainter (in reference pixels).
const INPAINT_CONTEXT: usize = 20;
/// Reference video height for `a1-lumen` inference: 720p/1080p crops are downscaled to this scale
/// for inference (~6× fewer MACs at 1080p and wider receptive field across big watermarks), then
/// bilinearly upsampled back into ONLY the masked hole while keeping everything outside native res.
const INPAINT_REF_HEIGHT: usize = 432;
/// Seconds before/after a span's detected timestamps to hold the mask steady (catches fades).
const SPAN_MARGIN: f64 = 0.15;

/// Resolve a model name (like `"a1-lumen"`) or file path to an existing `.aksin` weight file.
///
/// Search order for bare names:
/// 1. `$AKS_MODEL_DIR/<name>.aksin`
/// 2. `./models/<name>.aksin`
/// 3. `./runs/<underscored>/<underscored>.aksin` (plus `best.aksin` / `latest.aksin`)
/// 4. User data directory (`~/.local/share/aks/models/` or `~/Library/Application Support/aks/models/`)
pub fn resolve_model(spec: &Path) -> Result<PathBuf> {
    if spec.is_file() {
        return Ok(spec.to_path_buf());
    }
    let raw = spec.to_string_lossy();
    let stem = raw.strip_suffix(".aksin").unwrap_or(&raw);
    let underscored = stem.replace('-', "_");
    let file_dash = format!("{stem}.aksin");
    let file_under = format!("{underscored}.aksin");
    let file_prefixed = format!("aks_inpainter_{underscored}.aksin");

    let mut searched = Vec::new();
    let mut dirs = Vec::new();
    if let Ok(dir) = env::var("AKS_MODEL_DIR") {
        if !dir.is_empty() {
            dirs.push(PathBuf::from(dir));
        }
    }
    dirs.push(PathBuf::from("models"));
    dirs.push(PathBuf::from("runs").join(&underscored));
    dirs.push(PathBuf::from("runs").join(format!("{underscored}_b")));
    if let Ok(home) = env::var("HOME") {
        let home = PathBuf::from(home);
        #[cfg(target_os = "macos")]
        dirs.push(home.join("Library/Application Support/aks/models"));
        dirs.push(home.join(".local/share/aks/models"));
    }

    for dir in dirs {
        for name in [
            &file_dash,
            &file_under,
            &file_prefixed,
            &"best.aksin".to_string(),
            &"latest.aksin".to_string(),
        ] {
            let p = dir.join(name);
            searched.push(p.clone());
            if p.is_file() {
                return Ok(p);
            }
        }
    }

    let hint = searched
        .iter()
        .take(4)
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Err(format!(
        "model '{}' not found (looked in {hint}; pass --model <path> or set AKS_MODEL_DIR)",
        spec.display()
    )
    .into())
}

/// Optional neural model loader: loads `model_spec` if provided, or tries `DEFAULT_MODEL_NAME`
/// when `required` is true (or opportunistically for `Method::Auto`).
///
/// A bare model name that isn't found on disk falls back to the copy compiled into the binary
/// ([`Inpainter::builtin`], `a1-lumen` by default), reported as the path `builtin:<name>`. Files
/// win over the built-in copy, so a newer export can be dropped in without rebuilding.
pub fn load_model_for_plan(
    plan: &RemovePlan,
    model_spec: Option<&Path>,
) -> Result<Option<(PathBuf, Arc<Inpainter>)>> {
    if let Some(spec) = model_spec {
        return load_named(spec).map(Some);
    }
    if plan.requires_inpaint() {
        return load_named(Path::new(DEFAULT_MODEL_NAME)).map(Some);
    }
    // For Method::Auto with no explicit --model, use a1-lumen automatically (installed or built in).
    if plan.may_use(Method::Inpaint) {
        if let Ok(found) = load_named(Path::new(DEFAULT_MODEL_NAME)) {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// [`resolve_model`] + load, falling back to a built-in model of that name.
fn load_named(spec: &Path) -> Result<(PathBuf, Arc<Inpainter>)> {
    match resolve_model(spec) {
        Ok(path) => {
            let model = Inpainter::load(&path)
                .map_err(|e| format!("failed to load model {}: {e}", path.display()))?;
            Ok((path, Arc::new(model)))
        }
        Err(not_found) => match Inpainter::builtin(&spec.to_string_lossy()) {
            Some(Ok(model)) => Ok((
                PathBuf::from(format!("builtin:{}", spec.display())),
                Arc::new(model),
            )),
            Some(Err(e)) => {
                Err(format!("built-in model {} is corrupt: {e}", spec.display()).into())
            }
            None => Err(not_found),
        },
    }
}

/// A hand box: (start, end, box).
type HandBox = (f64, f64, Rect);

/// Per-method operation counts recorded by a [`FramePipeline`] run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct PipelineStats {
    pub math: usize,
    pub texture: usize,
    pub smooth: usize,
    pub inpaint: usize,
    pub kept: usize,
    /// The same per overlay (its id), so a bad pick on one box shows without a frame-by-frame
    /// search (#68).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub regions: std::collections::BTreeMap<String, RegionStats>,
}

/// One overlay's counts in [`PipelineStats::regions`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct RegionStats {
    pub math: usize,
    pub texture: usize,
    pub smooth: usize,
    pub inpaint: usize,
}

impl PipelineStats {
    /// Add `other`'s counts to these.
    pub fn add(&mut self, other: &PipelineStats) {
        self.math += other.math;
        self.texture += other.texture;
        self.smooth += other.smooth;
        self.inpaint += other.inpaint;
        self.kept += other.kept;
        for (id, r) in &other.regions {
            let m = self.regions.entry(id.clone()).or_default();
            m.math += r.math;
            m.texture += r.texture;
            m.smooth += r.smooth;
            m.inpaint += r.inpaint;
        }
    }
}

/// Which count a fill goes to.
#[derive(Clone, Copy)]
enum Count {
    Math,
    Texture,
    Smooth,
    Inpaint,
}

/// Lightweight local scene metrics around an overlay box, used by [`Method::Auto`] to decide
/// between neural inpainting (`a1-lumen`) and [`Method::Texture`] (Option 5).
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct SceneMetrics {
    /// Mean full-frame luma (`0..255`), indicating overall exposure (night/indoor vs. daylight).
    pub scene_luma: f32,
    /// Mean luma (`0..255`) in the clean border ring around the overlay.
    pub ring_luma: f32,
    /// 80th-percentile local luma gradient in the border ring (high on grass, gravel, leaves;
    /// low on walls, dashboards, interrogation rooms, night shots).
    pub detail_p80: f32,
    /// Overlay box height divided by frame height (`0.0..=1.0`).
    pub height_ratio: f32,
}

/// Per-detection hysteresis & span-lock state so [`Method::Auto`] never flickers mid-sentence.
#[derive(Clone, Debug, Default)]
struct AutoState {
    /// Span index (or `None` for static overlays) currently locked.
    locked_span: Option<usize>,
    /// Locked choice (`Effective::Inpaint` or `Effective::Texture`).
    choice: Option<Effective>,
    /// Timestamp when `choice` was last updated.
    last_switch_t: f64,
    /// Scene luma at the previous frame, for detecting sharp scene cuts.
    prev_scene_luma: Option<f32>,
}

/// Jump in full-frame mean luma that counts as a sharp scene cut (resets `Auto` lock immediately).
const SCENE_CUT_LUMA_JUMP: f32 = 35.0;

/// Unified, cross-platform frame removal pipeline.
///
/// Accepts native NV12 [`Frame`]s via [`push`](Self::push) + [`flush`](Self::flush) (with full
/// centered temporal lookahead for both [`Method::Smooth`] and [`Method::Inpaint`]) or in-place
/// via [`apply_in_place`](Self::apply_in_place) for streaming callbacks.
pub struct FramePipeline {
    frame_size: (usize, usize),
    detections: Vec<Detection>,
    plan: RemovePlan,
    smooth_opts: SmoothOptions,
    /// Per-detection static math remover (`Some` for static detections when sample frames exist).
    math_statics: Vec<Option<Arc<Remover>>>,
    /// Per-detection static-camera subtitle remover (`Some` for timed detections when sample frames exist).
    math_subtitles: Vec<Option<Subtitles>>,
    /// Per hand-boxed detection, the moving see-through mark learned across its boxes
    /// (`remove/tracked.rs`), shared by the boxes of one mark.
    tracked: Vec<Option<Arc<TrackedMark>>>,
    /// Per mark (by its first detection), its boxes in time order: (start, end, detection), so
    /// a frame between two boxes is undone once (both were on there, `SPAN_MARGIN` either side,
    /// and undoing it twice left the mark dark at every box's change).
    tracked_boxes: HashMap<usize, Vec<(f64, f64, usize, Rect)>>,
    /// Per-detection pure smooth remover (reused for causal in-place `Method::Smooth`).
    smooth_removers: Vec<Option<SmoothRemover>>,
    /// Per-detection texture-preserving remover (reused for causal in-place `Method::Texture`).
    texture_removers: Vec<Option<SmoothRemover>>,
    /// Loaded neural inpainter (e.g. `a1-lumen`), shared across threads.
    inpainter: Option<Arc<Inpainter>>,
    /// Cached crop geometry + dilated hole masks for static detections (computed once per pipeline).
    static_inpaint_geom: Vec<Option<Arc<InpaintGeom>>>,
    /// Optional GPU compute runner for `inpainter` (shared across chunk workers).
    #[cfg(feature = "gpu")]
    gpu_inpainter: Option<Arc<GpuInpainter>>,
    scratch: Scratch,
    /// Rolling buffer of decoded frames for centered temporal windows (`push`/`flush`).
    window: VecDeque<Frame>,
    /// Optional per-frame removal mask for each frame in `window` (see [`push_masked`](Self::push_masked)).
    window_masks: VecDeque<Option<Arc<Gray>>>,
    /// Lookahead frames required after the center frame before emitting it.
    lookahead: usize,
    /// Past frames kept before the center frame (for `t - reach .. t`).
    lookbehind: usize,
    /// Index of the next frame inside `window` to emit.
    next_emit: usize,
    /// Past frames (and their optional masks) kept for `apply_in_place` when neural inpainting is
    /// called without lookahead.
    in_place_history: VecDeque<(Frame, Option<Arc<Gray>>)>,
    /// Per-detection scene-adaptive state for [`Method::Auto`].
    auto_states: Vec<AutoState>,
    /// [`Method::Auto`]'s first choice: the real scene kept from before an overlay came on, or a
    /// fill made once and reused while the shot holds still (`remove/still.rs`).
    still: Option<Still>,
    /// Frames that left the window, their buffers reused for the next copies (a 1080p frame is
    /// 3 MB: allocated fresh each time, the page faults and frees of eight chunks at once held
    /// copying a frame to 4.5 ms, Dec 3).
    spare: Vec<Frame>,
    /// Running counts of how many overlay fills used each method.
    stats: PipelineStats,
}

impl FramePipeline {
    /// Pre-fit static math [`Remover`]s once for a video so parallel chunks share them without
    /// refitting on every chunk.
    pub fn fit_static_removers(
        frame_size: (usize, usize),
        sample_frames: &[Frame],
        selected: &[&Detection],
    ) -> Vec<Option<Arc<Remover>>> {
        if sample_frames.is_empty() {
            return vec![None; selected.len()];
        }
        selected
            .iter()
            .map(|d| {
                let scaled = d.at_size(frame_size);
                if scaled.spans.is_empty() && !scaled.pixels.is_empty() {
                    Some(Arc::new(Remover::fit(sample_frames, &[&scaled])))
                } else {
                    None
                }
            })
            .collect()
    }

    /// Learn the moving see-through marks under hand boxes once for a video (#80): boxes of
    /// about one size, filled `math` or `auto`, are taken as one mark followed through the
    /// video. Each such detection gets its mark (`None` for the rest).
    pub fn fit_tracked_marks(
        frame_size: (usize, usize),
        sample_frames: &[Frame],
        selected: &[&Detection],
        plan: &RemovePlan,
    ) -> Vec<Option<Arc<TrackedMark>>> {
        let mut out = vec![None; selected.len()];
        if sample_frames.is_empty() {
            return out;
        }
        // Hand boxes one after another, near each other, are one mark followed through the
        // video (a box a second, as drawn for 5z2se m9); boxes on together are different marks.
        // (members, their boxes (start, end, box)).
        let mut marks: Vec<(Vec<usize>, Vec<HandBox>)> = vec![];
        let follows = |a: &(f64, f64, Rect), b: &(f64, f64, Rect)| {
            let together = a.1.min(b.1) - a.0.max(b.0);
            let gap = a.0.max(b.0) - a.1.min(b.1);
            let shorter = (a.1 - a.0).min(b.1 - b.0);
            let (ra, rb) = (a.2, b.2);
            let reach = (ra.2 - ra.0)
                .max(rb.2 - rb.0)
                .max(ra.3 - ra.1)
                .max(rb.3 - rb.1);
            let near = ra.0 <= rb.2 + reach
                && rb.0 <= ra.2 + reach
                && ra.1 <= rb.3 + reach
                && rb.1 <= ra.3 + reach;
            gap <= 1.0 && together <= 0.5 * shorter && near
        };
        for (idx, d) in selected.iter().enumerate() {
            if !(d.manual || d.kind == Kind::MovingLogo) || d.spans.is_empty() {
                continue;
            }
            let d = d.at_size(frame_size);
            let own = d.spans[0];
            let wanted =
                plan.method_at(idx, &d, (own.start + own.end.min(own.start + 3600.0)) * 0.5);
            if !matches!(wanted, Method::Math | Method::Auto) {
                continue;
            }
            // Its own boxes, not the overlapping ones `share_overlaps` lent it. A detected
            // moving logo is one detection of many spans; a hand track is usually one span a box.
            let mut widths: Vec<usize> = d.spans.iter().map(|s| s.bbox.2 - s.bbox.0).collect();
            widths.sort_unstable();
            let own_w = widths[widths.len() / 2].max(1);
            let boxes: Vec<(f64, f64, Rect)> = d
                .spans
                .iter()
                .filter(|s| (s.bbox.2 - s.bbox.0).abs_diff(own_w) * 5 <= own_w)
                .map(|s| (s.start, s.end, s.bbox))
                .collect();
            let joins: Vec<usize> = (0..marks.len())
                .filter(|&m| {
                    marks[m]
                        .1
                        .iter()
                        .any(|a| boxes.iter().any(|b| follows(a, b)))
                })
                .collect();
            match joins.split_first() {
                None => marks.push((vec![idx], boxes)),
                Some((&first, rest)) => {
                    for &m in rest.iter().rev() {
                        let (members, more) = marks.swap_remove(m);
                        marks[first].0.extend(members);
                        marks[first].1.extend(more);
                    }
                    marks[first].0.push(idx);
                    marks[first].1.extend(boxes);
                }
            }
        }
        for (members, boxes) in marks {
            if let Some(mark) = TrackedMark::fit(sample_frames, &boxes).map(Arc::new) {
                for idx in members {
                    out[idx] = Some(Arc::clone(&mark));
                }
            }
        }
        out
    }

    /// Use moving marks learned once for the video ([`Self::fit_tracked_marks`]).
    pub fn with_tracked_marks(mut self, tracked: Vec<Option<Arc<TrackedMark>>>) -> Self {
        if tracked.len() != self.detections.len() {
            return self;
        }
        self.tracked_boxes.clear();
        for (idx, mark) in tracked.iter().enumerate() {
            let Some(mark) = mark else { continue };
            let first = (0..idx)
                .find(|&j| tracked[j].as_ref().is_some_and(|m| Arc::ptr_eq(m, mark)))
                .unwrap_or(idx);
            for own in &self.detections[idx].spans {
                self.tracked_boxes
                    .entry(first)
                    .or_default()
                    .push((own.start, own.end, idx, own.bbox));
            }
        }
        for boxes in self.tracked_boxes.values_mut() {
            boxes.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
        self.tracked = tracked;
        self
    }

    /// Construct a pipeline for `selected` detections and `plan`.
    ///
    /// `sample_frames` are used to fit pure-math [`Remover`] and [`Subtitles`] (may be empty if
    /// only [`Method::Smooth`] or [`Method::Inpaint`] is needed).
    pub fn new(
        frame_size: (usize, usize),
        sample_frames: &[Frame],
        selected: &[&Detection],
        plan: RemovePlan,
        smooth_opts: SmoothOptions,
        inpainter: Option<Arc<Inpainter>>,
    ) -> Result<Self> {
        let math_statics = Self::fit_static_removers(frame_size, sample_frames, selected);
        let tracked = Self::fit_tracked_marks(frame_size, sample_frames, selected, &plan);
        Ok(Self::new_with_statics(
            frame_size,
            sample_frames,
            selected,
            plan,
            smooth_opts,
            inpainter,
            math_statics,
        )?
        .with_tracked_marks(tracked))
    }

    /// Construct a pipeline reusing pre-fitted static [`Remover`]s across parallel chunks.
    pub fn new_with_statics(
        frame_size: (usize, usize),
        sample_frames: &[Frame],
        selected: &[&Detection],
        plan: RemovePlan,
        smooth_opts: SmoothOptions,
        inpainter: Option<Arc<Inpainter>>,
        math_statics: Vec<Option<Arc<Remover>>>,
    ) -> Result<Self> {
        if plan.requires_inpaint() && inpainter.is_none() {
            return Err("removal plan requires neural inpainting, but no model was loaded".into());
        }
        // At the size the frames are removed at (detection may have run smaller): every remover
        // below reads `pixels` and boxes as this frame's.
        let detections: Vec<Detection> = selected.iter().map(|d| d.at_size(frame_size)).collect();
        let has_samples = !sample_frames.is_empty();

        let mut math_subtitles = Vec::with_capacity(detections.len());
        let mut smooth_removers = Vec::with_capacity(detections.len());
        let mut texture_removers = Vec::with_capacity(detections.len());

        for (idx, d) in detections.iter().enumerate() {
            let needs_math_subs = !d.spans.is_empty()
                && (plan.base_method(idx) == Method::Math
                    || d.spans
                        .iter()
                        .any(|s| plan.method_at(idx, d, (s.start + s.end) * 0.5) == Method::Math));
            if has_samples && needs_math_subs {
                math_subtitles.push(Subtitles::fit(sample_frames, &[d]));
            } else {
                math_subtitles.push(None);
            }
            smooth_removers.push(SmoothRemover::fit(frame_size, &[d], smooth_opts));
            texture_removers.push(SmoothRemover::fit_textured(frame_size, &[d], smooth_opts));
        }

        let math_statics = if math_statics.len() == detections.len() {
            math_statics
        } else {
            vec![None; detections.len()]
        };

        let smooth_r = if plan.may_use(Method::Smooth) || plan.may_use(Method::Texture) {
            smooth_opts.temporal_radius
        } else {
            0
        };
        let inpaint_r = inpainter
            .as_ref()
            .filter(|_| plan.may_use(Method::Inpaint))
            .map_or(0, |m| {
                m.temporal_offsets
                    .iter()
                    .map(|o| o.unsigned_abs())
                    .max()
                    .unwrap_or(0)
            });
        let reach = smooth_r.max(inpaint_r);

        let static_inpaint_geom: Vec<Option<Arc<InpaintGeom>>> = match inpainter.as_deref() {
            Some(model) if plan.may_use(Method::Inpaint) => detections
                .iter()
                .map(|d| {
                    if d.spans.is_empty() {
                        compute_inpaint_geom(model, d, frame_size.0, frame_size.1, 0.0, None, None)
                            .map(Arc::new)
                    } else {
                        None
                    }
                })
                .collect(),
            _ => vec![None; detections.len()],
        };

        // Auto, and explicit model inpaint too, share the still-scene reuse below: a fill the
        // model makes once is kept while the ring around its box is unchanged (#62).
        let still = if plan.may_use(Method::Auto) || plan.may_use(Method::Inpaint) {
            let (w, h) = frame_size;
            let mut timed = vec![];
            let mut statics = vec![];
            // A box drawn by hand gets no plate: what was there before its start time is often
            // the watermark itself, which came back as a ghost (#68).
            for d in detections.iter().filter(|d| !d.manual) {
                if d.spans.is_empty() {
                    if let Some((r, _)) = detection_mask_at(d, w, h, 0.0, None) {
                        statics.push(r);
                    }
                } else {
                    for s in &d.spans {
                        timed.push((s.start, s.end, span_box(s.bbox, d.frame, w, h)));
                    }
                }
            }
            Still::new(
                frame_size,
                &timed,
                &statics,
                detections.iter().any(|d| d.manual),
            )
        } else {
            None
        };

        let det_count = detections.len();
        Ok(Self {
            frame_size,
            detections,
            plan,
            smooth_opts,
            math_statics,
            math_subtitles,
            tracked: vec![None; det_count],
            tracked_boxes: HashMap::new(),
            smooth_removers,
            texture_removers,
            inpainter,
            static_inpaint_geom,
            #[cfg(feature = "gpu")]
            gpu_inpainter: None,
            scratch: Scratch::default(),
            window: VecDeque::with_capacity(reach * 2 + 2),
            window_masks: VecDeque::with_capacity(reach * 2 + 2),
            lookahead: reach,
            lookbehind: reach,
            next_emit: 0,
            in_place_history: VecDeque::with_capacity(inpaint_r + 1),
            auto_states: vec![AutoState::default(); det_count],
            still,
            spare: Vec::new(),
            stats: PipelineStats::default(),
        })
    }

    /// Running per-method operation counts (useful for inspecting how [`Method::Auto`] routed frames).
    pub fn stats(&self) -> PipelineStats {
        self.stats.clone()
    }

    /// Attach a GPU compute runner for neural inpainting (when `Some`, [`push_batched`]
    /// batches frames together into single GPU submissions).
    #[cfg(feature = "gpu")]
    pub fn with_gpu_inpainter(mut self, gpu: Option<Arc<GpuInpainter>>) -> Self {
        self.gpu_inpainter = gpu;
        self
    }

    /// Number of lookahead frames buffered by [`push`](Self::push) before the first frame emits.
    pub fn lookahead(&self) -> usize {
        self.lookahead
    }

    /// Timestamps (seconds, ascending) needed as clean before/after views for pure-math
    /// [`Subtitles`] removal between `from` and `to`. Empty if no detection uses `Method::Math`
    /// on subtitles.
    pub fn views_needed(&self, from: f64, to: f64) -> Vec<f64> {
        let mut times = Vec::new();
        for (idx, sub) in self.math_subtitles.iter().enumerate() {
            if let Some(s) = sub {
                if self.detection_may_use_math_subtitles(idx) {
                    times.extend(s.views_needed(from, to));
                }
            }
        }
        times.sort_by(f64::total_cmp);
        times.dedup();
        times
    }

    /// Load clean before/after view frames for pure-math [`Subtitles`] removal.
    pub fn load_views(&mut self, frames: &[Frame]) {
        for sub in self.math_subtitles.iter_mut().flatten() {
            sub.load_views(frames);
        }
    }

    /// Reset streaming buffers and causal state (e.g. between chunks or after a seek).
    pub fn reset(&mut self) {
        self.window.clear();
        self.window_masks.clear();
        self.next_emit = 0;
        self.in_place_history.clear();
        for s in self.smooth_removers.iter_mut().flatten() {
            s.reset();
        }
        for s in self.texture_removers.iter_mut().flatten() {
            s.reset();
        }
        for a in &mut self.auto_states {
            *a = AutoState::default();
        }
        if let Some(still) = &mut self.still {
            *still = still.emptied();
        }
    }

    /// Look at a frame from before the stretch being cleaned without cleaning it (the history
    /// [`history_wanted`](Self::history_wanted) asks for), in time order before the first `push`.
    pub fn observe(&mut self, frame: &Frame) {
        if let Some(still) = &mut self.still {
            still.observe(frame);
        }
    }

    /// Seconds of video before `t` this pipeline wants to see before cleaning from `t`: where an
    /// overlay is on (or about to be) at `t`, the scene behind it was last seen before that.
    /// Capped at `max`.
    pub fn history_wanted(&self, t: f64, max: f64) -> f64 {
        self.still
            .as_ref()
            .map_or(0.0, |s| s.history_wanted(t, max))
    }

    /// Push the next frame in timestamp order; returns a cleaned frame once the centered temporal
    /// window is ready. Call [`flush`](Self::flush) at EOF to drain the remaining buffered frames.
    pub fn push(&mut self, frame: Frame) -> Option<Frame> {
        self.push_masked(frame, None)
    }

    /// [`push`](Self::push) with a per-frame removal mask: a [`Gray`] image (any size; scaled to
    /// the frame) where nonzero marks overlay pixels in THIS frame, e.g. letter-tight subtitle masks
    /// from a detector. Within each active detection's box, only masked pixels are filled, and the
    /// neural inpainter blanks each window frame by that frame's own mask, so it rebuilds the scene
    /// between the letters instead of repainting the whole box. `None` = whole detection box.
    pub fn push_masked(&mut self, frame: Frame, mask: Option<Gray>) -> Option<Frame> {
        self.window.push_back(frame);
        self.window_masks.push_back(mask.map(Arc::new));
        if self.window.len() <= self.next_emit + self.lookahead {
            return None;
        }
        let out = self.process_buffered_frame(self.next_emit);
        self.next_emit += 1;
        while self.next_emit > self.lookbehind {
            if let Some(f) = self.window.pop_front() {
                self.spare.push(f);
            }
            self.window_masks.pop_front();
            self.next_emit -= 1;
        }
        Some(out)
    }

    /// Drain and clean all remaining frames buffered in the pipeline at EOF.
    pub fn flush(&mut self) -> Vec<Frame> {
        let mut out = Vec::with_capacity(self.window.len().saturating_sub(self.next_emit));
        while self.next_emit < self.window.len() {
            out.push(self.process_buffered_frame(self.next_emit));
            self.next_emit += 1;
        }
        self.window.clear();
        self.window_masks.clear();
        self.next_emit = 0;
        out
    }

    /// Streaming batched version of [`push`](Self::push): when a GPU inpainter is attached,
    /// accumulates up to 16 ready frames and executes neural inpainting across the batch in
    /// one GPU submission per detection; in CPU mode behaves identically to [`push`].
    pub fn push_batched(&mut self, frame: Frame, out: &mut Vec<Frame>) {
        if !self.has_gpu_inpainter() {
            if let Some(clean) = self.push(frame) {
                out.push(clean);
            }
            return;
        }
        self.window.push_back(frame);
        self.window_masks.push_back(None);
        let ready = self
            .window
            .len()
            .saturating_sub(self.next_emit + self.lookahead);
        if ready >= GPU_BATCH_FRAMES {
            self.process_buffered_batch(ready, out);
        }
    }

    /// Drain all remaining frames buffered by [`push_batched`](Self::push_batched) at EOF.
    pub fn flush_batched(&mut self, out: &mut Vec<Frame>) {
        if !self.has_gpu_inpainter() {
            out.extend(self.flush());
            return;
        }
        let remaining = self.window.len().saturating_sub(self.next_emit);
        if remaining > 0 {
            self.process_buffered_batch(remaining, out);
        }
        self.window.clear();
        self.window_masks.clear();
        self.next_emit = 0;
    }

    fn has_gpu_inpainter(&self) -> bool {
        #[cfg(feature = "gpu")]
        {
            self.gpu_inpainter.is_some()
        }
        #[cfg(not(feature = "gpu"))]
        {
            false
        }
    }

    /// Clean `frame` in place with zero lookahead (for callbacks like `export_chunk` that pass
    /// `&mut Frame`). Uses causal smoothing for `Smooth` and causal/edge-clamped history for
    /// `Inpaint`.
    pub fn apply_in_place(&mut self, frame: &mut Frame) {
        self.apply_in_place_masked(frame, None);
    }

    /// [`apply_in_place`](Self::apply_in_place) with a per-frame removal mask (see
    /// [`push_masked`](Self::push_masked)).
    pub fn apply_in_place_masked(&mut self, frame: &mut Frame, mask: Option<Gray>) {
        let t = frame.pts.seconds();
        let mask = mask.map(Arc::new);
        // Keep an untouched copy in causal history before mutating `frame`, if neural inpaint is active.
        let need_hist = self.inpainter.is_some() && self.plan.may_use(Method::Inpaint);
        if need_hist {
            self.in_place_history
                .push_back((frame.clone(), mask.clone()));
            let max_keep = self.lookbehind + 1;
            while self.in_place_history.len() > max_keep {
                self.in_place_history.pop_front();
            }
        }

        let original = self.still.as_ref().map(|_| frame.clone());
        if let (Some(still), Some(f)) = (&mut self.still, &original) {
            still.observe(f);
        }

        let n = self.detections.len();
        for idx in 0..n {
            let active = is_detection_active(&self.detections[idx], t);
            let resolved = self.resolve_effective_for_frame(idx, t, frame);
            if active {
                self.record_stat(idx, resolved);
            }
            match resolved {
                Effective::Keep => {}
                Effective::Still => {
                    if let (true, Some(f)) = (active, &original) {
                        self.apply_still(idx, Around::InPlace(f), frame);
                    }
                }
                Effective::MathStatic => {
                    if let Some(r) = &self.math_statics[idx] {
                        r.apply(frame);
                    }
                }
                Effective::MathSubs => {
                    if let Some(s) = self.math_subtitles[idx].as_mut() {
                        s.apply(frame);
                    }
                }
                Effective::Tracked => self.apply_tracked(idx, t, frame),
                Effective::Texture | Effective::Smooth if mask.is_some() => {
                    // Mask-limited fill (the causal removers only know whole boxes).
                    let d = self.detections[idx].clone();
                    if let Some((rect, m)) = detection_mask_at(&d, frame.w, frame.h, t, Some(frame))
                    {
                        if let Some(m) = restrict_mask(rect, m, mask.as_deref(), frame.w, frame.h) {
                            if resolved == Effective::Texture {
                                texture_fill_region(frame, rect, &m, self.smooth_opts);
                            } else {
                                smooth_fill_region(frame, rect, &m, self.smooth_opts);
                            }
                        }
                    }
                }
                Effective::Texture => {
                    if let Some(s) = self.texture_removers[idx].as_mut() {
                        s.apply(frame);
                    }
                }
                Effective::Smooth => {
                    if let Some(s) = self.smooth_removers[idx].as_mut() {
                        s.apply(frame);
                    }
                }
                Effective::Inpaint => {
                    let center_idx = self.in_place_history.len().saturating_sub(1);
                    let hist_len = self.in_place_history.len();
                    if hist_len > 0 {
                        if let Some(model) = self.inpainter.clone() {
                            #[cfg(feature = "gpu")]
                            let gpu = self.gpu_inpainter.clone();
                            let d = &self.detections[idx];
                            let hist = &self.in_place_history;
                            apply_inpaint_with_lookup(
                                &model,
                                #[cfg(feature = "gpu")]
                                gpu.as_deref(),
                                &mut self.scratch,
                                d,
                                self.frame_size,
                                frame,
                                |off| {
                                    let target = (center_idx as isize + off)
                                        .clamp(0, (hist_len - 1) as isize)
                                        as usize;
                                    (&hist[target].0, hist[target].1.as_deref())
                                },
                            );
                        }
                    }
                }
            }
        }
    }

    fn process_buffered_frame(&mut self, center: usize) -> Frame {
        let mut out = self.copy_of(center);
        let t = out.pts.seconds();
        let n = self.detections.len();
        let win_len = self.window.len();
        if let Some(still) = &mut self.still {
            still.observe(&self.window[center]);
        }

        for idx in 0..n {
            let active = is_detection_active(&self.detections[idx], t);
            let resolved = self.resolve_effective_for_frame(idx, t, &out);
            if active {
                self.record_stat(idx, resolved);
            }
            match resolved {
                Effective::Keep => {}
                Effective::Still => {
                    if active {
                        self.apply_still(idx, Around::Window(center), &mut out);
                    }
                }
                Effective::MathStatic => {
                    if let Some(r) = &self.math_statics[idx] {
                        r.apply(&mut out);
                    }
                }
                Effective::MathSubs => {
                    if let Some(s) = self.math_subtitles[idx].as_mut() {
                        s.apply(&mut out);
                    }
                }
                Effective::Tracked => self.apply_tracked(idx, t, &mut out),
                Effective::Texture => {
                    let d = self.detections[idx].clone();
                    self.apply_centered_fill(center, win_len, &d, &mut out, true);
                }
                Effective::Smooth => {
                    let d = self.detections[idx].clone();
                    self.apply_centered_fill(center, win_len, &d, &mut out, false);
                }
                Effective::Inpaint => {
                    let d = self.detections[idx].clone();
                    let win = &self.window;
                    let masks = &self.window_masks;
                    let inpainter = self.inpainter.clone();
                    #[cfg(feature = "gpu")]
                    let gpu = self.gpu_inpainter.clone();
                    if let Some(model) = inpainter {
                        apply_inpaint_with_lookup(
                            &model,
                            #[cfg(feature = "gpu")]
                            gpu.as_deref(),
                            &mut self.scratch,
                            &d,
                            self.frame_size,
                            &mut out,
                            |off| {
                                let j = (center as isize + off).clamp(0, (win_len - 1) as isize)
                                    as usize;
                                (&win[j], masks[j].as_deref())
                            },
                        );
                    }
                }
            }
        }
        out
    }

    /// Clean `count` consecutive buffered frames starting at `self.next_emit`, batching GPU
    /// `a1-lumen` inference per detection and sharing downsampled+pushpull temporal planes
    /// across overlapping frame windows.
    fn process_buffered_batch(&mut self, count: usize, out: &mut Vec<Frame>) {
        if count == 0 {
            return;
        }
        let start_center = self.next_emit;
        let win_len = self.window.len();
        let mut batch_out: Vec<Frame> =
            (0..count).map(|b| self.copy_of(start_center + b)).collect();
        let n = self.detections.len();

        // `Still` keeps what it saw frame by frame, so it goes through the batch in time order
        // first; the rest below goes detection by detection.
        if self.still.is_some() {
            for (b, frame) in batch_out.iter_mut().enumerate() {
                let center = start_center + b;
                if let Some(still) = &mut self.still {
                    still.observe(&self.window[center]);
                }
                let t = frame.pts.seconds();
                for idx in 0..n {
                    if is_detection_active(&self.detections[idx], t)
                        && self.resolve_effective_for_frame(idx, t, frame) == Effective::Still
                    {
                        self.apply_still(idx, Around::Window(center), frame);
                    }
                }
            }
        }

        for idx in 0..n {
            let mut inpaint_indices: Vec<usize> = Vec::new();
            for (b, frame) in batch_out.iter_mut().enumerate() {
                let center = start_center + b;
                let t = frame.pts.seconds();
                let active = is_detection_active(&self.detections[idx], t);
                let resolved = self.resolve_effective_for_frame(idx, t, frame);
                if active {
                    self.record_stat(idx, resolved);
                }
                match resolved {
                    // Done above, in time order.
                    Effective::Keep | Effective::Still => {}
                    Effective::MathStatic => {
                        if let Some(r) = &self.math_statics[idx] {
                            r.apply(frame);
                        }
                    }
                    Effective::MathSubs => {
                        if let Some(s) = self.math_subtitles[idx].as_mut() {
                            s.apply(frame);
                        }
                    }
                    Effective::Tracked => self.apply_tracked(idx, t, frame),
                    Effective::Texture => {
                        let d = self.detections[idx].clone();
                        self.apply_centered_fill(center, win_len, &d, frame, true);
                    }
                    Effective::Smooth => {
                        let d = self.detections[idx].clone();
                        self.apply_centered_fill(center, win_len, &d, frame, false);
                    }
                    Effective::Inpaint => {
                        inpaint_indices.push(b);
                    }
                }
            }

            if !inpaint_indices.is_empty() {
                if let Some(model) = self.inpainter.clone() {
                    let d = self.detections[idx].clone();
                    // Cache downsampled+pushpull `(3, sw, sh)` planes by `(window_idx, crop_rect, sw, sh, hole_hash)`
                    // so consecutive frames whose 7-frame windows overlap don't redo pushpull 7× redundantly.
                    let mut plane_cache: FramePlaneCache = HashMap::new();
                    let mut prepared: Vec<(usize, PreparedInpaint)> =
                        Vec::with_capacity(inpaint_indices.len());
                    for b in inpaint_indices {
                        let center = start_center + b;
                        let win = &self.window;
                        let masks = &self.window_masks;
                        if let Some(prep) = prepare_inpaint_crop(
                            &model,
                            &d,
                            &batch_out[b],
                            self.static_inpaint_geom[idx].clone(),
                            |off| {
                                let j = (center as isize + off).clamp(0, (win_len - 1) as isize)
                                    as usize;
                                (j, &win[j], masks[j].as_deref())
                            },
                            Some(&mut plane_cache),
                        ) {
                            prepared.push((b, prep));
                        }
                    }

                    // Group prepared crops by `(sw, sh)` so each distinct size runs in one GPU batch.
                    let mut groups: HashMap<(usize, usize), Vec<usize>> = HashMap::new();
                    for (pi, (_, prep)) in prepared.iter().enumerate() {
                        groups
                            .entry((prep.geom.sw, prep.geom.sh))
                            .or_default()
                            .push(pi);
                    }

                    for ((sw, sh), idxs) in groups {
                        let per_in = model.in_channels * sw * sh;
                        let per_out = 3 * sw * sh;
                        let gpu_preds: Option<Vec<f32>> = {
                            #[cfg(feature = "gpu")]
                            {
                                if let Some(gpu) = &self.gpu_inpainter {
                                    let mut packed = Vec::with_capacity(idxs.len() * per_in);
                                    for &pi in &idxs {
                                        packed.extend_from_slice(&prepared[pi].1.x);
                                    }
                                    gpu.forward_batch(&packed, idxs.len(), sh, sw).ok()
                                } else {
                                    None
                                }
                            }
                            #[cfg(not(feature = "gpu"))]
                            {
                                let _ = per_in;
                                None
                            }
                        };

                        if let Some(preds) = gpu_preds {
                            for (gi, &pi) in idxs.iter().enumerate() {
                                let (b, ref prep) = prepared[pi];
                                let slice = &preds[gi * per_out..(gi + 1) * per_out];
                                write_inpaint_crop(prep, slice, &mut batch_out[b]);
                            }
                        } else {
                            for &pi in &idxs {
                                let (b, ref prep) = prepared[pi];
                                let pred = model.forward(&prep.x, sh, sw, &mut self.scratch);
                                write_inpaint_crop(prep, &pred, &mut batch_out[b]);
                            }
                        }
                    }
                }
            }
        }

        self.next_emit += count;
        while self.next_emit > self.lookbehind {
            if let Some(f) = self.window.pop_front() {
                self.spare.push(f);
            }
            self.window_masks.pop_front();
            self.next_emit -= 1;
        }
        out.extend(batch_out);
    }

    fn apply_centered_fill(
        &self,
        center: usize,
        win_len: usize,
        d: &Detection,
        out: &mut Frame,
        with_texture: bool,
    ) {
        let Some((rect, mask)) = detection_mask_at(d, out.w, out.h, out.pts.seconds(), Some(out))
        else {
            return;
        };
        let Some(mask) = restrict_mask(
            rect,
            mask,
            self.window_masks[center].as_deref(),
            out.w,
            out.h,
        ) else {
            return;
        };
        debug_assert_eq!(win_len, self.window.len());
        self.fill_rect_centered(center, rect, &mask, out, with_texture);
    }

    /// Smooth or texture fill of `mask` (over `rect`) in `out`, steadied over the window's
    /// frames around `center`.
    fn fill_rect_centered(
        &self,
        center: usize,
        rect: Rect,
        mask: &[bool],
        out: &mut Frame,
        with_texture: bool,
    ) {
        if !mask.contains(&true) {
            return;
        }
        let win_len = self.window.len();
        // Letter by letter, a fill is made from the scene right beside each stroke; other
        // frames' pixels there are other words (yellow left in the strokes, Dec 3).
        let letters = mask_has_gaps(rect, mask);
        // …and smooth: texture mirrors what's beside a stroke into it, and beside a stroke can
        // be a word the detector missed (a mirrored "on the," over a camera's caption, Dec 4).
        let with_texture = with_texture && !letters;
        let r = if letters {
            0
        } else {
            self.smooth_opts.temporal_radius
        };
        if r == 0 || win_len <= 1 {
            if with_texture {
                texture_fill_region(out, rect, mask, self.smooth_opts);
            } else {
                smooth_fill_region(out, rect, mask, self.smooth_opts);
            }
            return;
        }
        let weights = bell_weights(r);
        // Neighbours from this shot only: across a cut they'd fill with the other shot (a
        // bright patch from the shot before on a dark one, Dec 3).
        let (lo, hi) = self.shot_span(center, r);
        let neighbors: Vec<&Frame> = (0..weights.len())
            .map(|wi| {
                let off = wi as isize - r as isize;
                let j = (center as isize + off).clamp(lo as isize, hi as isize) as usize;
                &self.window[j]
            })
            .collect();
        if with_texture {
            texture_fill_temporal(&neighbors, &weights, out, rect, mask, self.smooth_opts);
        } else {
            smooth_fill_temporal(&neighbors, &weights, out, rect, mask, self.smooth_opts);
        }
    }

    /// [`Method::Auto`] on detection `idx` in `out`: the real scene where `Still` kept it and it
    /// still fits, a fill made once where the shot holds still (the model when there's one), and
    /// an instant fill every frame where it moves.
    fn apply_still(&mut self, idx: usize, around: Around<'_>, out: &mut Frame) {
        let Some(mut still) = self.still.take() else {
            return;
        };
        let t = out.pts.seconds();
        let (w, h) = still.frame_size();
        let decided = {
            let original = self.original(around);
            detection_masks_at(&self.detections[idx], w, h, t, Some(original), true).map(
                |(rect, hole, letters)| {
                    let decision = still.decide(idx, rect, &hole, letters.as_deref(), original);
                    (rect, hole, letters, decision)
                },
            )
        };
        let Some((rect, hole, letters, mut decision)) = decided else {
            self.still = Some(still);
            return;
        };
        let explicit_model = self.plan.method_at(idx, &self.detections[idx], t) == Method::Inpaint;
        if decision.needs_kept_fill() {
            // Once, kept while the shot holds still around it. An explicit inpaint keeps its
            // model meaning; Auto uses texture where there's surface detail to carry through.
            let mut filled = self.original(around).clone();
            let texture = !explicit_model && self.instant_is_texture(idx, t, around);
            if self.inpainter.is_some() && !texture {
                self.count(idx, Count::Inpaint);
                self.model_fill(idx, around, &mut filled);
            } else {
                self.instant_fill(idx, around, &mut filled, texture);
            }
            still.keep(idx, rect, &filled, self.original(around));
            decision.kept_made();
        }
        if decision.needs_instant_fill() {
            // Where it moves, Auto falls back to an instant fill. Explicit inpaint keeps its
            // stronger meaning and reruns the model only on those frames; strips that hold still
            // are still the kept fill rather than the model every frame (#62).
            if explicit_model && self.inpainter.is_some() {
                self.count(idx, Count::Inpaint);
                self.model_fill(idx, around, out);
            } else {
                let texture = self.instant_is_texture(idx, t, around);
                self.count(
                    idx,
                    if texture {
                        Count::Texture
                    } else {
                        Count::Smooth
                    },
                );
                match (around, still.fill_columns(rect, &decision)) {
                    // Only the strips that need it (someone moving through a subtitle).
                    (Around::Window(center), Some((x0, x1))) => {
                        let rw = rect.2 - rect.0;
                        let part = (x0, rect.1, x1, rect.3);
                        let fill = letters.as_deref().unwrap_or(&hole);
                        let mask: Vec<bool> = (rect.1..rect.3)
                            .flat_map(|y| {
                                let row = (y - rect.1) * rw;
                                fill[row + x0 - rect.0..row + x1 - rect.0].iter().copied()
                            })
                            .collect();
                        self.fill_rect_centered(center, part, &mask, out, texture);
                    }
                    _ => self.instant_fill(idx, around, out, texture),
                }
            }
        } else {
            self.count(idx, Count::Math);
        }
        still.paste(idx, rect, &decision, out);
        self.still = Some(still);
        // The plate and a kept fill cover the whole box; only the letters are taken from them:
        // the scene between and around the letters is this frame's own.
        if let Some(letters) = letters.filter(|l| l.iter().any(|&v| !v)) {
            keep_outside(self.original(around), out, rect, &letters);
        }
    }

    /// A copy of the window's frame `j`, in a spare frame's buffers when there is one.
    fn copy_of(&mut self, j: usize) -> Frame {
        let src = &self.window[j];
        match self.spare.pop() {
            Some(mut f) if f.y.len() == src.y.len() && f.uv.len() == src.uv.len() => {
                f.y.copy_from_slice(&src.y);
                f.uv.copy_from_slice(&src.uv);
                f.pts = src.pts;
                f.w = src.w;
                f.h = src.h;
                f
            }
            _ => src.clone(),
        }
    }

    /// The frame being cleaned, as it came in.
    fn original<'a>(&'a self, around: Around<'a>) -> &'a Frame {
        match around {
            Around::Window(center) => &self.window[center],
            Around::InPlace(f) => f,
        }
    }

    /// Whether an instant fill of `idx` at `t` keeps the surface's texture (bright, detailed
    /// outdoor surroundings) or is smooth (dark, plain, indoor): chosen once per subtitle and
    /// kept, so it never flickers mid-sentence.
    fn instant_is_texture(&mut self, idx: usize, t: f64, around: Around<'_>) -> bool {
        let frame = match around {
            Around::Window(center) => &self.window[center],
            Around::InPlace(f) => f,
        };
        let d = &self.detections[idx];
        let Some((rect, _)) = detection_mask_at(d, frame.w, frame.h, t, Some(frame)) else {
            return false;
        };
        let rw = rect.2.saturating_sub(rect.0).max(1) as f32;
        let rh = rect.3.saturating_sub(rect.1).max(1) as f32;
        let edge_margin = (frame.h / 32).max(10);
        let clear_of_edges = rect.1 > edge_margin && rect.3 + edge_margin < frame.h;
        // Vertical texture mirroring scrambles what's behind a tall or static overlay.
        // Never for a hand-drawn box: what's beside it is often more of the watermark, mirrored
        // in ("BODY" beside BODYCAM GOAT, #68).
        let thin_band = !d.spans.is_empty()
            && !d.manual
            && clear_of_edges
            && (rw / rh) >= 2.8
            && (rh / frame.h.max(1) as f32) <= 0.12;
        let span = active_span_index(d, t);
        let state = &mut self.auto_states[idx];
        if state.locked_span == span {
            if let Some(prev) = state.choice {
                return prev == Effective::Texture;
            }
        }
        let texture = thin_band && {
            // Texture wherever there's surface detail around the band to carry through it
            // (foliage, gravel, carpet: smooth leaves a soft box there), unless that detail is
            // another line of text it would mirror in; smooth where it's flat, as good and
            // cheaper. Low on purpose: fine foliage reads 5–7 (Dec 3).
            let m = measure_scene_metrics(frame, rect);
            (3.0..65.0).contains(&m.detail_p80)
        };
        state.locked_span = span;
        state.choice = Some(if texture {
            Effective::Texture
        } else {
            Effective::Smooth
        });
        state.last_switch_t = t;
        texture
    }

    /// Smooth or texture fill of `idx` into `out`, from the frames around it.
    fn instant_fill(&mut self, idx: usize, around: Around<'_>, out: &mut Frame, texture: bool) {
        match around {
            Around::Window(center) => {
                let win_len = self.window.len();
                let d = self.detections[idx].clone();
                self.apply_centered_fill(center, win_len, &d, out, texture);
            }
            Around::InPlace(_) => {
                let removers = if texture {
                    &mut self.texture_removers
                } else {
                    &mut self.smooth_removers
                };
                if let Some(r) = removers[idx].as_mut() {
                    r.apply(out);
                }
            }
        }
    }

    /// The window's frames within `r` of `center` in the same shot (no cut between).
    fn shot_span(&self, center: usize, r: usize) -> (usize, usize) {
        let w = &self.window;
        let (mut lo, mut hi) = (center, center);
        while lo > 0 && center - lo < r && !is_cut_between(&w[lo - 1], &w[lo]) {
            lo -= 1;
        }
        while hi + 1 < w.len() && hi - center < r && !is_cut_between(&w[hi], &w[hi + 1]) {
            hi += 1;
        }
        (lo, hi)
    }

    /// The neural model's fill of `idx` into `out`, from the frames around it (this shot's).
    fn model_fill(&mut self, idx: usize, around: Around<'_>, out: &mut Frame) {
        let Some(model) = self.inpainter.clone() else {
            return;
        };
        #[cfg(feature = "gpu")]
        let gpu = self.gpu_inpainter.clone();
        let d = &self.detections[idx];
        match around {
            Around::Window(center) => {
                let (lo, hi) = self.shot_span(center, self.window.len());
                let (win, masks) = (&self.window, &self.window_masks);
                apply_inpaint_with_lookup(
                    &model,
                    #[cfg(feature = "gpu")]
                    gpu.as_deref(),
                    &mut self.scratch,
                    d,
                    self.frame_size,
                    out,
                    |off| {
                        let j = (center as isize + off).clamp(lo as isize, hi as isize) as usize;
                        (&win[j], masks[j].as_deref())
                    },
                );
            }
            Around::InPlace(_) => {
                let hist = &self.in_place_history;
                let len = hist.len();
                if len == 0 {
                    return;
                }
                apply_inpaint_with_lookup(
                    &model,
                    #[cfg(feature = "gpu")]
                    gpu.as_deref(),
                    &mut self.scratch,
                    d,
                    self.frame_size,
                    out,
                    |off| {
                        let j = ((len - 1) as isize + off).clamp(0, (len - 1) as isize) as usize;
                        (&hist[j].0, hist[j].1.as_deref())
                    },
                );
            }
        }
    }

    /// Undo detection `idx`'s moving mark in `frame` at `t`, looked for around its own box then:
    /// by the box on at `t`, or (between boxes) the first one within `SPAN_MARGIN`, once.
    fn apply_tracked(&self, idx: usize, t: f64, frame: &mut Frame) {
        let (Some(mark), d) = (&self.tracked[idx], &self.detections[idx]) else {
            return;
        };
        let first = (0..=idx)
            .find(|&j| {
                self.tracked[j]
                    .as_ref()
                    .is_some_and(|m| Arc::ptr_eq(m, mark))
            })
            .unwrap_or(idx);
        let owner = self.tracked_boxes.get(&first).and_then(|boxes| {
            let on = boxes.partition_point(|b| b.0 <= t);
            boxes[..on]
                .iter()
                .rev()
                .find(|b| t < b.1)
                .or_else(|| {
                    boxes
                        .iter()
                        .find(|b| b.0 - SPAN_MARGIN <= t && t <= b.1 + SPAN_MARGIN)
                })
                .map(|b| (b.2, b.3))
        });
        let Some((owner_idx, bbox)) = owner else {
            return;
        };
        if owner_idx != idx {
            return;
        }
        mark.apply(frame, span_box(bbox, d.frame, frame.w, frame.h));
    }

    fn detection_may_use_math_subtitles(&self, idx: usize) -> bool {
        let d = &self.detections[idx];
        if d.spans.is_empty() {
            return false;
        }
        self.plan.base_method(idx) == Method::Math || self.plan.may_use(Method::Math)
    }

    fn record_stat(&mut self, idx: usize, eff: Effective) {
        match eff {
            Effective::Keep => self.stats.kept += 1,
            // Counted by `apply_still`, by what each frame was filled with.
            Effective::Still => {}
            Effective::MathStatic | Effective::MathSubs | Effective::Tracked => {
                self.count(idx, Count::Math)
            }
            Effective::Texture => self.count(idx, Count::Texture),
            Effective::Smooth => self.count(idx, Count::Smooth),
            Effective::Inpaint => self.count(idx, Count::Inpaint),
        }
    }

    fn count(&mut self, idx: usize, c: Count) {
        let r = self
            .stats
            .regions
            .entry(self.detections[idx].id.clone())
            .or_default();
        let (total, one) = match c {
            Count::Math => (&mut self.stats.math, &mut r.math),
            Count::Texture => (&mut self.stats.texture, &mut r.texture),
            Count::Smooth => (&mut self.stats.smooth, &mut r.smooth),
            Count::Inpaint => (&mut self.stats.inpaint, &mut r.inpaint),
        };
        *total += 1;
        *one += 1;
    }

    fn resolve_effective_for_frame(&mut self, idx: usize, t: f64, frame: &Frame) -> Effective {
        let is_static = self.detections[idx].spans.is_empty();
        let wanted = self.plan.method_at(idx, &self.detections[idx], t);
        let manual = self.detections[idx].manual;
        let tracked = self.tracked[idx].as_ref().is_some_and(|m| m.confident);
        match wanted {
            Method::Keep => Effective::Keep,
            Method::Texture => Effective::Texture,
            Method::Smooth => Effective::Smooth,
            // `math` on a hand box: its moving mark undone where one was learned; the model
            // (smooth without one) where not. Math meant for a detected logo's exact pixels or a
            // still camera's subtitles did nothing on a loose box (#80), or mirrored it (texture).
            Method::Math | Method::Auto if manual && tracked => Effective::Tracked,
            Method::Math if manual => {
                if self.inpainter.is_some() {
                    Effective::Inpaint
                } else {
                    Effective::Smooth
                }
            }
            Method::Inpaint => {
                if self.inpainter.is_some() {
                    if self.still.is_some() {
                        Effective::Still
                    } else {
                        Effective::Inpaint
                    }
                } else {
                    Effective::Texture
                }
            }
            Method::Math => {
                if is_static {
                    if self.math_statics[idx].is_some() {
                        Effective::MathStatic
                    } else {
                        Effective::Texture
                    }
                } else if self.math_subtitles[idx].is_some() {
                    Effective::MathSubs
                } else {
                    Effective::Texture
                }
            }
            // A hand-drawn box is filled by the model (smooth without one), never from a scene
            // kept from before it came on: boxes tracking a moving watermark are back to back,
            // so what was kept still had the mark in it, a ghost (Dec 4, 5z2se m9).
            Method::Auto if self.detections[idx].manual => {
                if self.inpainter.is_some() {
                    Effective::Inpaint
                } else {
                    Effective::Smooth
                }
            }
            Method::Auto if self.still.is_some() => {
                // A hand-drawn box is loose: un-blending assumes it is the mark's exact shape
                // and left a ghost and black splotches on one (#68).
                if is_static
                    && !self.detections[idx].manual
                    && self.math_statics[idx]
                        .as_ref()
                        .is_some_and(|r| r.is_clean_translucent())
                {
                    // Pure-math un-blending provably recovers real pixels behind this translucent mark.
                    return Effective::MathStatic;
                }
                Effective::Still
            }
            Method::Auto => {
                if is_static {
                    if self.math_statics[idx]
                        .as_ref()
                        .is_some_and(|r| r.is_clean_translucent())
                    {
                        // Pure-math un-blending provably recovers real pixels behind this translucent mark.
                        return Effective::MathStatic;
                    }
                    // Solid labels ("Actual case footage") and heavy/central watermarks
                    // ("daily dose of crime") go to `a1-lumen` (never vertical Texture mirroring,
                    // which scrambles subjects behind tall logos).
                    if self.inpainter.is_some() {
                        return Effective::Inpaint;
                    }
                    return Effective::Smooth;
                }
                if self.inpainter.is_none() {
                    return Effective::Texture;
                }
                // Scene-adaptive Auto for timed subtitles & banners: pick between `a1-lumen`
                // (Inpaint) and Option 5 (Texture) based on exposure, local detail energy, and
                // box geometry — locked per subtitle span so it never flickers mid-shot.
                let Some((rect, _)) =
                    detection_mask_at(&self.detections[idx], frame.w, frame.h, t, Some(frame))
                else {
                    return Effective::Inpaint;
                };
                let rw = rect.2.saturating_sub(rect.0).max(1) as f32;
                let rh = rect.3.saturating_sub(rect.1).max(1) as f32;
                let edge_margin = (frame.h / 32).max(10);
                let clear_of_edges = rect.1 > edge_margin && rect.3 + edge_margin < frame.h;
                let is_thin_band =
                    clear_of_edges && (rw / rh) >= 2.8 && (rh / frame.h.max(1) as f32) <= 0.12;

                let active_span = active_span_index(&self.detections[idx], t);
                let metrics = measure_scene_metrics(frame, rect);
                let state = &mut self.auto_states[idx];

                let scene_cut = state
                    .prev_scene_luma
                    .is_some_and(|prev| (metrics.scene_luma - prev).abs() >= SCENE_CUT_LUMA_JUMP);
                state.prev_scene_luma = Some(metrics.scene_luma);

                // Never lock during the pre-span `SPAN_MARGIN` bleed-in (`t < span.start`),
                // because a scene cut right before a subtitle would otherwise lock onto the
                // previous shot's exposure/detail.
                let in_preroll =
                    active_span.is_some_and(|si| t < self.detections[idx].spans[si].start);
                if !in_preroll && state.locked_span == active_span && !scene_cut {
                    if let Some(prev) = state.choice {
                        return prev;
                    }
                }
                let choice = if is_thin_band && prefer_texture_in_auto(metrics, false) {
                    Effective::Texture
                } else {
                    Effective::Inpaint
                };
                if !in_preroll {
                    state.locked_span = active_span;
                    state.choice = Some(choice);
                    state.last_switch_t = t;
                }
                choice
            }
        }
    }
}

/// Decide whether [`Method::Auto`] should route this overlay to [`Method::Texture`] (Option 5)
/// instead of neural inpainting (`a1-lumen`).
///
/// Calibrated on real bodycam, dashcam, night, and interrogation holdout clips:
/// - Bright outdoor high-detail scenes (`HOLD-01`, `HOLD-08`, sunlit yard) → `Texture`
/// - Very bright sunlit concrete/sky around the mask → `Texture`
/// - Giant tall captions (`height_ratio >= 0.24`, measured on the padded mask rect — normal
///   1–2 line subtitles are ~0.08–0.18 while tall stacked title cards are ≥ 0.24) → `Texture`
/// - Dark, night, indoor, interrogation, and in-car scenes → `Inpaint` (`a1-lumen`)
///
/// When `currently_texture` is true, applies hysteresis (slightly lower exit thresholds) so
/// static overlays don't oscillate near the boundary.
pub fn prefer_texture_in_auto(m: SceneMetrics, currently_texture: bool) -> bool {
    if m.height_ratio >= 0.24 {
        return true;
    }
    // If the ring directly above/below contains sharp high-contrast text edges (e.g. another line
    // of a multi-line subtitle), never mirror vertically with `Texture`.
    if m.detail_p80 >= 65.0 {
        return false;
    }
    if currently_texture {
        // Stay on Texture until scene clearly becomes darker or smoother.
        (m.scene_luma >= 72.0 && m.detail_p80 >= 15.0)
            || (m.ring_luma >= 155.0 && m.detail_p80 >= 11.0)
    } else {
        // Enter Texture on bright, sustained high-detail outdoor scenes or bright textured rings.
        (m.scene_luma >= 85.0 && m.detail_p80 >= 20.0)
            || (m.ring_luma >= 175.0 && m.detail_p80 >= 14.0)
    }
}

/// Fast (`< 0.05 ms`) exposure & local surface-detail probe on the clean border ring around `rect`.
pub fn measure_scene_metrics(frame: &Frame, rect: Rect) -> SceneMetrics {
    let (w, h) = (frame.w, frame.h);
    if w < 16 || h < 16 {
        return SceneMetrics {
            scene_luma: 0.0,
            ring_luma: 0.0,
            detail_p80: 0.0,
            height_ratio: 0.0,
        };
    }
    let scale = (h as f32 / 540.0).max(0.5);
    // Stride roughly equivalent to 2 px at 540p (~4 px at 1080p) so cost is tiny and resolution-independent.
    let step = (2.0 * scale).round().max(1.0) as usize;
    let delta = step; // gradient tap offset (±delta ≈ ±2 px at 540p)
    let inner_pad = (6.0 * scale).round() as usize;
    let outer_pad = (32.0 * scale).round() as usize;

    // 1. Full-frame strided mean luma (overall scene exposure).
    let fstep = (8.0 * scale).round().max(4.0) as usize;
    let mut s_sum = 0u64;
    let mut s_cnt = 0u64;
    let mut y = 0;
    while y < h {
        let row = y * w;
        let mut x = 0;
        while x < w {
            s_sum += frame.y[row + x] as u64;
            s_cnt += 1;
            x += fstep;
        }
        y += fstep;
    }
    let scene_luma = if s_cnt > 0 {
        s_sum as f32 / s_cnt as f32
    } else {
        0.0
    };

    // 2. Clean border ring around `rect`: mean luma + 80th-percentile local gradient.
    let (x0, y0, x1, y1) = rect;
    let ix0 = x0.saturating_sub(inner_pad);
    let iy0 = y0.saturating_sub(inner_pad);
    let ix1 = (x1 + inner_pad).min(w);
    let iy1 = (y1 + inner_pad).min(h);

    let rx0 = x0.saturating_sub(outer_pad).max(delta);
    let ry0 = y0.saturating_sub(outer_pad).max(delta);
    let rx1 = (x1 + outer_pad).min(w.saturating_sub(delta));
    let ry1 = (y1 + outer_pad).min(h.saturating_sub(delta));

    let mut r_sum = 0u64;
    let mut grads: Vec<f32> = Vec::with_capacity(512);
    let mut yy = ry0;
    while yy < ry1 {
        let row = yy * w;
        let row_up = (yy - delta) * w;
        let row_dn = (yy + delta) * w;
        let mut xx = rx0;
        while xx < rx1 {
            if xx >= ix0 && xx < ix1 && yy >= iy0 && yy < iy1 {
                xx += step;
                continue;
            }
            r_sum += frame.y[row + xx] as u64;
            let gx =
                (frame.y[row + xx + delta] as f32 - frame.y[row + xx - delta] as f32).abs() * 0.5;
            let gy = (frame.y[row_dn + xx] as f32 - frame.y[row_up + xx] as f32).abs() * 0.5;
            grads.push(gx + gy);
            xx += step;
        }
        yy += step;
    }

    let (ring_luma, detail_p80) = if grads.is_empty() {
        (scene_luma, 0.0)
    } else {
        let rl = r_sum as f32 / grads.len() as f32;
        let p80_idx = (grads.len() * 80 / 100).min(grads.len() - 1);
        let (_, p80, _) = grads.select_nth_unstable_by(p80_idx, f32::total_cmp);
        (rl, *p80)
    };
    let height_ratio = y1.saturating_sub(y0) as f32 / h as f32;
    SceneMetrics {
        scene_luma,
        ring_luma,
        detail_p80,
        height_ratio,
    }
}

fn active_span_index(d: &Detection, t: f64) -> Option<usize> {
    d.spans
        .iter()
        .position(|s| s.start - SPAN_MARGIN <= t && t <= s.end + SPAN_MARGIN)
}

fn is_detection_active(d: &Detection, t: f64) -> bool {
    d.spans.is_empty() || active_span_index(d, t).is_some()
}

/// Where the frames around the one being cleaned are: the centered window (`push`), or only the
/// past (`apply_in_place`, with the frame as it came in).
#[derive(Clone, Copy)]
enum Around<'a> {
    Window(usize),
    InPlace(&'a Frame),
}

/// A subtitle span's box at `(w, h)`, padded as [`detection_mask_at`] pads it (without the
/// plate found per frame, which `Still` leaves room for).
fn span_box(bbox: Rect, from: (usize, usize), w: usize, h: usize) -> Rect {
    let b = scale_rect(bbox, from, (w, h));
    let line = b.3.saturating_sub(b.1);
    let pad = (line / 6).min(((8.0 * h as f64 / 540.0).round() as usize).max(2))
        + ((2.0 * h as f64 / 540.0).round() as usize).max(1);
    clamp_even(
        (
            b.0.saturating_sub(pad),
            b.1.saturating_sub(pad),
            (b.2 + pad).min(w),
            (b.3 + pad).min(h),
        ),
        w,
        h,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Effective {
    Keep,
    /// [`Method::Auto`]: `remove/still.rs` first, a fill where it can't.
    Still,
    MathStatic,
    MathSubs,
    /// A moving see-through mark under hand boxes, undone (`remove/tracked.rs`).
    Tracked,
    Texture,
    Smooth,
    Inpaint,
}

/// Decoder NV12 is video range (luma 16..235, chroma 16..240: AVFoundation's `VideoRange` buffers,
/// FFmpeg's default for broadcast sources). The inpainter was trained on full-range BT.601 YUV in
/// 0..1, so expand on the way in and compress on the way out; otherwise every fill comes out with
/// the wrong contrast.
#[inline]
fn luma_in(v: u8) -> f32 {
    ((v as f32 - 16.0) / 219.0).clamp(0.0, 1.0)
}
#[inline]
fn chroma_in(v: u8) -> f32 {
    ((v as f32 - 128.0) / 224.0 + 0.5).clamp(0.0, 1.0)
}
#[inline]
fn luma_out(v: f32) -> u8 {
    (16.0 + 219.0 * v.clamp(0.0, 1.0) + 0.5) as u8
}
#[inline]
fn chroma_out(v: f32) -> u8 {
    (128.0 + 224.0 * (v.clamp(0.0, 1.0) - 0.5) + 0.5) as u8
}

/// Whether frame pixel `(x, y)` of a `fw` x `fh` frame is set in `g` (nearest-neighbor scaled).
#[inline]
fn gray_at(g: &Gray, x: usize, y: usize, fw: usize, fh: usize) -> bool {
    let (gx, gy) = if (g.w, g.h) == (fw, fh) {
        (x, y)
    } else {
        (x * g.w / fw.max(1), y * g.h / fh.max(1))
    };
    gx < g.w && gy < g.h && g.px[gy * g.w + gx] > 127
}

/// `mask` (over `rect` in a `fw` x `fh` frame) restricted to the pixels set in the per-frame mask
/// `ext`; `None` when nothing is left to remove. Without `ext` the mask is returned unchanged.
fn restrict_mask(
    rect: Rect,
    mut mask: Vec<bool>,
    ext: Option<&Gray>,
    fw: usize,
    fh: usize,
) -> Option<Vec<bool>> {
    if let Some(g) = ext {
        let rw = (rect.2 - rect.0).max(1);
        for (i, m) in mask.iter_mut().enumerate() {
            if *m {
                *m = gray_at(g, rect.0 + i % rw, rect.1 + i / rw, fw, fh);
            }
        }
    }
    mask.iter().any(|&b| b).then_some(mask)
}

/// Cache of already-downsampled (and push-pull filled) `(3, sw, sh)` planar YUV crops
/// keyed by `(window_frame_idx, cx0, cy0, cw, ch, sw, sh, blank_frame, hole_hash)`.
type FramePlaneKey = (usize, usize, usize, usize, usize, usize, usize, bool, u64);
type FramePlaneCache = HashMap<FramePlaneKey, Vec<f32>>;

struct InpaintGeom {
    rx0: usize,
    ry0: usize,
    rw: usize,
    rh: usize,
    cx0: usize,
    cy0: usize,
    cw: usize,
    ch: usize,
    sw: usize,
    sh: usize,
    extra_pad: usize,
    box_mask: Vec<bool>,
    center_hole: Vec<bool>,
    small_center_hole: Vec<bool>,
    center_hole_hash: u64,
}

struct PreparedInpaint {
    geom: Arc<InpaintGeom>,
    x: Vec<f32>,
}

fn hash_bool_slice(bits: &[bool]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bits.hash(&mut h);
    h.finish()
}

fn downsample_hole_mask(
    full_hole: &[bool],
    cw: usize,
    ch: usize,
    sw: usize,
    sh: usize,
) -> Vec<bool> {
    if (sw, sh) == (cw, ch) {
        return full_hole.to_vec();
    }
    let mut sm = vec![false; sw * sh];
    for sy in 0..sh {
        let fy0 = sy * ch / sh;
        let fy1 = ((sy + 1) * ch / sh).max(fy0 + 1).min(ch);
        for sx in 0..sw {
            let fx0 = sx * cw / sw;
            let fx1 = ((sx + 1) * cw / sw).max(fx0 + 1).min(cw);
            'hit: for fy in fy0..fy1 {
                let row = fy * cw;
                for fx in fx0..fx1 {
                    if full_hole[row + fx] {
                        sm[sy * sw + sx] = true;
                        break 'hit;
                    }
                }
            }
        }
    }
    sm
}

fn build_crop_hole(
    box_mask: &[bool],
    (rx0, ry0, rw, rh): (usize, usize, usize, usize),
    (cx0, cy0, cw, ch): (usize, usize, usize, usize),
    (fw, fh): (usize, usize),
    extra_pad: usize,
    ext: Option<&Gray>,
) -> Vec<bool> {
    let ox = rx0.saturating_sub(cx0);
    let oy = ry0.saturating_sub(cy0);
    let mut m = vec![false; cw * ch];
    for y in 0..rh {
        let dy = oy + y;
        if dy >= ch {
            continue;
        }
        for x in 0..rw {
            let dx = ox + x;
            if dx < cw
                && box_mask[y * rw + x]
                && ext.is_none_or(|g| gray_at(g, rx0 + x, ry0 + y, fw, fh))
            {
                m[dy * cw + dx] = true;
            }
        }
    }
    if extra_pad > 0 {
        crate::mask::grow(&m, cw, ch, extra_pad)
    } else {
        m
    }
}

fn compute_inpaint_geom(
    model: &Inpainter,
    d: &Detection,
    fw: usize,
    fh: usize,
    t: f64,
    frame: Option<&Frame>,
    center_ext: Option<&Gray>,
) -> Option<InpaintGeom> {
    let (rect, box_mask) = detection_mask_at(d, fw, fh, t, frame)?;
    let (rx0, ry0, rx1, ry1) = rect;
    let (rw, rh) = (rx1 - rx0, ry1 - ry0);
    if rw == 0 || rh == 0 {
        return None;
    }
    // Scale context padding and inference crop down toward `a1-lumen`'s native ~540p training
    // resolution on 720p/1080p footage: 4× fewer MACs at 1080p AND wider effective receptive
    // field across large watermarks, while pixels outside the hole stay 100% native resolution.
    let mult = model.size_multiple();
    let downscale = if fh > 600 {
        (fh as f64 / INPAINT_REF_HEIGHT as f64).clamp(1.0, 4.0)
    } else {
        1.0
    };
    let ctx = ((INPAINT_CONTEXT as f64) * downscale).round() as usize;
    let extra_pad = if d.spans.is_empty() && !d.pixels.is_empty() {
        (2.0 * downscale).round() as usize
    } else {
        0
    };

    let (cx0, cx1, cy0, cy1, sw, sh) = if downscale > 1.05 {
        let want_x0 = rx0.saturating_sub(ctx + extra_pad);
        let want_x1 = (rx1 + ctx + extra_pad).min(fw);
        let want_y0 = ry0.saturating_sub(ctx + extra_pad);
        let want_y1 = (ry1 + ctx + extra_pad).min(fh);
        let max_sw = (((fw as f64 / downscale).floor() as usize) / mult) * mult;
        let max_sh = (((fh as f64 / downscale).floor() as usize) / mult) * mult;
        if max_sw < mult || max_sh < mult {
            return None;
        }
        let sw = ((((want_x1 - want_x0) as f64 / downscale).ceil() as usize).div_ceil(mult) * mult)
            .max(32.min(max_sw))
            .min(max_sw);
        let sh = ((((want_y1 - want_y0) as f64 / downscale).ceil() as usize).div_ceil(mult) * mult)
            .max(32.min(max_sh))
            .min(max_sh);
        let cw = (((sw as f64 * downscale).round() as usize) & !1).clamp(2, fw);
        let ch = (((sh as f64 * downscale).round() as usize) & !1).clamp(2, fh);
        let mid_x = (rx0 + rx1) / 2;
        let mid_y = (ry0 + ry1) / 2;
        let cx0 = (mid_x.saturating_sub(cw / 2).min(fw - cw)) & !1;
        let cy0 = (mid_y.saturating_sub(ch / 2).min(fh - ch)) & !1;
        (cx0, (cx0 + cw).min(fw), cy0, (cy0 + ch).min(fh), sw, sh)
    } else {
        let (cx0, cx1) = snap(
            rx0.saturating_sub(ctx + extra_pad),
            (rx1 + ctx + extra_pad).min(fw),
            fw,
            mult,
        );
        let (cy0, cy1) = snap(
            ry0.saturating_sub(ctx + extra_pad),
            (ry1 + ctx + extra_pad).min(fh),
            fh,
            mult,
        );
        let (cw, ch) = (cx1 - cx0, cy1 - cy0);
        if cw < mult || ch < mult {
            return None;
        }
        (cx0, cx1, cy0, cy1, cw, ch)
    };

    let (cw, ch) = (cx1 - cx0, cy1 - cy0);
    if cw < 2 || ch < 2 || sw < mult || sh < mult {
        return None;
    }

    let center_hole = build_crop_hole(
        &box_mask,
        (rx0, ry0, rw, rh),
        (cx0, cy0, cw, ch),
        (fw, fh),
        extra_pad,
        center_ext,
    );
    if !center_hole.iter().any(|&b| b) {
        return None;
    }
    let small_center_hole = downsample_hole_mask(&center_hole, cw, ch, sw, sh);
    let center_hole_hash = hash_bool_slice(&small_center_hole);
    Some(InpaintGeom {
        rx0,
        ry0,
        rw,
        rh,
        cx0,
        cy0,
        cw,
        ch,
        sw,
        sh,
        extra_pad,
        box_mask,
        center_hole,
        small_center_hole,
        center_hole_hash,
    })
}

/// Run the neural [`Inpainter`] (e.g. `a1-lumen`) on one active detection on `out`, pulling each
/// temporal context frame (and its optional per-frame removal mask) from `lookup(offset)`.
fn apply_inpaint_with_lookup<'a>(
    model: &Inpainter,
    #[cfg(feature = "gpu")] gpu: Option<&GpuInpainter>,
    scratch: &mut Scratch,
    d: &Detection,
    _frame_size: (usize, usize),
    out: &mut Frame,
    lookup: impl Fn(isize) -> (&'a Frame, Option<&'a Gray>),
) {
    let Some(prep) = prepare_inpaint_crop(
        model,
        d,
        out,
        None,
        |off| {
            let (f, m) = lookup(off);
            (0usize, f, m)
        },
        None,
    ) else {
        return;
    };
    let (sw, sh) = (prep.geom.sw, prep.geom.sh);
    let y = {
        #[cfg(feature = "gpu")]
        {
            if let Some(g) = gpu {
                g.forward(&prep.x, sh, sw)
                    .unwrap_or_else(|_| model.forward(&prep.x, sh, sw, scratch))
            } else {
                model.forward(&prep.x, sh, sw, scratch)
            }
        }
        #[cfg(not(feature = "gpu"))]
        {
            model.forward(&prep.x, sh, sw, scratch)
        }
    };
    write_inpaint_crop(&prep, &y, out);
}

fn prepare_inpaint_crop<'a>(
    model: &Inpainter,
    d: &Detection,
    out: &Frame,
    cached_static_geom: Option<Arc<InpaintGeom>>,
    lookup: impl Fn(isize) -> (usize, &'a Frame, Option<&'a Gray>),
    mut plane_cache: Option<&mut FramePlaneCache>,
) -> Option<PreparedInpaint> {
    let (fw, fh) = (out.w, out.h);
    let (_, original, center_ext) = lookup(0);
    let geom = match cached_static_geom {
        Some(g) if center_ext.is_none() => g,
        _ => Arc::new(compute_inpaint_geom(
            model,
            d,
            fw,
            fh,
            out.pts.seconds(),
            Some(original),
            center_ext,
        )?),
    };
    let (cx0, cy0, cw, ch, sw, sh) = (geom.cx0, geom.cy0, geom.cw, geom.ch, geom.sw, geom.sh);

    let t_win = model.temporal_frames;
    let half = t_win / 2;
    let opaque = true;
    let s_plane = sw * sh;
    let mut x = vec![0.0f32; model.in_channels * s_plane];

    for (k, &off) in model.temporal_offsets.iter().enumerate() {
        let (win_idx, src, ext) = lookup(off);
        let own_small;
        let hole: &[bool] = if off != 0 && ext.is_some() {
            let full = build_crop_hole(
                &geom.box_mask,
                (geom.rx0, geom.ry0, geom.rw, geom.rh),
                (cx0, cy0, cw, ch),
                (fw, fh),
                geom.extra_pad,
                ext,
            );
            own_small = downsample_hole_mask(&full, cw, ch, sw, sh);
            &own_small
        } else {
            &geom.small_center_hole
        };
        let blank_frame = opaque && (model.mask_all || k == half);

        // Fill mask & opaque-task planes first.
        for (pi, &is_hole) in hole.iter().enumerate() {
            let mv = if is_hole { 1.0f32 } else { 0.0f32 };
            if model.mask_all {
                x[(t_win * 3 + k) * s_plane + pi] = mv;
            } else if k == half {
                x[(t_win * 3) * s_plane + pi] = mv;
            }
            if k == half && opaque {
                x[(model.in_channels - 1) * s_plane + pi] = mv;
            }
        }

        // Reuse the downsampled + pushpull-filled 3-channel YUV crop across overlapping
        // temporal windows in the same batch when no per-frame external mask is attached.
        let cache_key = if plane_cache.is_some() && ext.is_none() {
            Some((
                win_idx,
                cx0,
                cy0,
                cw,
                ch,
                sw,
                sh,
                blank_frame,
                geom.center_hole_hash,
            ))
        } else {
            None
        };
        if let (Some(cache), Some(key)) = (plane_cache.as_deref(), cache_key) {
            if let Some(cached_yuv) = cache.get(&key) {
                x[(k * 3) * s_plane..][..3 * s_plane].copy_from_slice(cached_yuv);
                continue;
            }
        }

        let dst_yuv = &mut x[(k * 3) * s_plane..][..3 * s_plane];
        if (sw, sh) == (cw, ch) {
            for yy in 0..ch {
                let gy = cy0 + yy;
                let yrow = gy * src.w + cx0;
                let uvrow = (gy / 2) * src.w + cx0;
                let crow = yy * cw;
                for xx in 0..cw {
                    let pi = crow + xx;
                    if !(blank_frame && hole[pi]) {
                        dst_yuv[pi] = luma_in(src.y[yrow + xx]);
                        let ci = uvrow + (xx & !1);
                        dst_yuv[s_plane + pi] = chroma_in(src.uv[ci]);
                        dst_yuv[2 * s_plane + pi] = chroma_in(src.uv[ci + 1]);
                    }
                }
            }
        } else {
            // Fast area-average downsample from `(cw, ch)` into `(sw, sh)`.
            for sy in 0..sh {
                let fy0 = sy * ch / sh;
                let fy1 = ((sy + 1) * ch / sh).max(fy0 + 1).min(ch);
                let srow = sy * sw;
                for sx in 0..sw {
                    let pi = srow + sx;
                    if !(blank_frame && hole[pi]) {
                        let fx0 = sx * cw / sw;
                        let fx1 = ((sx + 1) * cw / sw).max(fx0 + 1).min(cw);
                        let (mut ys, mut us, mut vs, mut cnt) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
                        for fy in fy0..fy1 {
                            let gy = cy0 + fy;
                            let yrow = gy * src.w + cx0;
                            let uvrow = (gy / 2) * src.w + cx0;
                            for fx in fx0..fx1 {
                                ys += luma_in(src.y[yrow + fx]);
                                let ci = uvrow + (fx & !1);
                                us += chroma_in(src.uv[ci]);
                                vs += chroma_in(src.uv[ci + 1]);
                                cnt += 1.0;
                            }
                        }
                        let inv = 1.0 / cnt.max(1.0);
                        dst_yuv[pi] = ys * inv;
                        dst_yuv[s_plane + pi] = us * inv;
                        dst_yuv[2 * s_plane + pi] = vs * inv;
                    }
                }
            }
        }
        if model.pushpull && blank_frame {
            pushpull_fill(dst_yuv, hole, sh, sw);
        }
        if let (Some(cache), Some(key)) = (plane_cache.as_deref_mut(), cache_key) {
            cache.insert(key, dst_yuv.to_vec());
        }
    }

    Some(PreparedInpaint { geom, x })
}

fn write_inpaint_crop(prep: &PreparedInpaint, y: &[f32], out: &mut Frame) {
    let g = &prep.geom;
    let (fw, cx0, cy0, cw, ch, sw, sh) = (out.w, g.cx0, g.cy0, g.cw, g.ch, g.sw, g.sh);
    let s_plane = sw * sh;
    let center_hole = &g.center_hole;

    if (sw, sh) == (cw, ch) {
        for yy in 0..ch {
            let yrow = (cy0 + yy) * fw + cx0;
            let crow = yy * cw;
            for xx in 0..cw {
                if center_hole[crow + xx] {
                    out.y[yrow + xx] = luma_out(y[crow + xx]);
                }
            }
        }
        let u_base = s_plane;
        let v_base = 2 * s_plane;
        for cy in 0..(ch / 2) {
            let uvrow = (cy0 / 2 + cy) * fw + cx0;
            let (y0, y1) = (cy * 2, cy * 2 + 1);
            for cx in 0..(cw / 2) {
                let (x0, x1) = (cx * 2, cx * 2 + 1);
                let idx = [y0 * cw + x0, y0 * cw + x1, y1 * cw + x0, y1 * cw + x1];
                if !idx.iter().any(|&i| center_hole[i]) {
                    continue;
                }
                let u = 0.25
                    * (y[u_base + idx[0]]
                        + y[u_base + idx[1]]
                        + y[u_base + idx[2]]
                        + y[u_base + idx[3]]);
                let v = 0.25
                    * (y[v_base + idx[0]]
                        + y[v_base + idx[1]]
                        + y[v_base + idx[2]]
                        + y[v_base + idx[3]]);
                let ci = uvrow + cx * 2;
                out.uv[ci] = chroma_out(u);
                out.uv[ci + 1] = chroma_out(v);
            }
        }
        return;
    }

    // Precompute bilinear axis taps once per crop instead of doing floor/clamp per pixel.
    let taps = |full: usize, small: usize| -> Vec<(usize, usize, f32)> {
        let scale = small as f32 / full as f32;
        let max_s = (small - 1) as f32;
        (0..full)
            .map(|i| {
                let f = ((i as f32 + 0.5) * scale - 0.5).clamp(0.0, max_s);
                let i0 = f.floor() as usize;
                let i1 = (i0 + 1).min(small - 1);
                (i0, i1, f - i0 as f32)
            })
            .collect()
    };
    let tx_lut = taps(cw, sw);
    let ty_lut = taps(ch, sh);

    let sample_at = |base: usize,
                     (x0, x1, tx): (usize, usize, f32),
                     (y0, y1, ty): (usize, usize, f32)|
     -> f32 {
        let r0 = base + y0 * sw;
        let r1 = base + y1 * sw;
        let a = y[r0 + x0] * (1.0 - tx) + y[r0 + x1] * tx;
        let b = y[r1 + x0] * (1.0 - tx) + y[r1 + x1] * tx;
        a * (1.0 - ty) + b * ty
    };

    for (yy, &yt) in ty_lut.iter().enumerate() {
        let yrow = (cy0 + yy) * fw + cx0;
        let crow = yy * cw;
        for (xx, &xt) in tx_lut.iter().enumerate() {
            if center_hole[crow + xx] {
                out.y[yrow + xx] = luma_out(sample_at(0, xt, yt));
            }
        }
    }
    let u_base = s_plane;
    let v_base = 2 * s_plane;
    for cy in 0..(ch / 2) {
        let uvrow = (cy0 / 2 + cy) * fw + cx0;
        let (y0, y1) = (cy * 2, cy * 2 + 1);
        let (yt0, yt1) = (ty_lut[y0], ty_lut[y1]);
        for cx in 0..(cw / 2) {
            let (x0, x1) = (cx * 2, cx * 2 + 1);
            if !(center_hole[y0 * cw + x0]
                || center_hole[y0 * cw + x1]
                || center_hole[y1 * cw + x0]
                || center_hole[y1 * cw + x1])
            {
                continue;
            }
            let (xt0, xt1) = (tx_lut[x0], tx_lut[x1]);
            let u = 0.25
                * (sample_at(u_base, xt0, yt0)
                    + sample_at(u_base, xt1, yt0)
                    + sample_at(u_base, xt0, yt1)
                    + sample_at(u_base, xt1, yt1));
            let v = 0.25
                * (sample_at(v_base, xt0, yt0)
                    + sample_at(v_base, xt1, yt0)
                    + sample_at(v_base, xt0, yt1)
                    + sample_at(v_base, xt1, yt1));
            let ci = uvrow + cx * 2;
            out.uv[ci] = chroma_out(u);
            out.uv[ci + 1] = chroma_out(v);
        }
    }
}

/// Snap `[a, b)` to a multiple of `mult`, clamped inside `0..limit`.
fn snap(a: usize, b: usize, limit: usize, mult: usize) -> (usize, usize) {
    let max_size = (limit / mult) * mult;
    if max_size < mult {
        return (0, 0);
    }
    let size = (b.saturating_sub(a).div_ceil(mult) * mult)
        .max(32.min(max_size))
        .min(max_size);
    let mid = (a + b) / 2;
    let na = (mid.saturating_sub(size / 2).min(limit - size)) & !1;
    (na, (na + size).min(limit))
}

type Rect = (usize, usize, usize, usize);

/// Detect whether a subtitle text box sits inside an opaque or semi-opaque rectangular background
/// box ("plate", e.g. white text on a black caption bar) in `frame`, and if so return the outer
/// plate rectangle plus an anti-aliased edge margin so no dark box edges remain after removal.
///
/// Returns `None` when the text sits directly on the scene (including over a flat unbounded wall,
/// where no bounded box edge terminates within a plausible plate margin).
pub fn expand_subtitle_plate(frame: &Frame, bbox: Rect) -> Option<Rect> {
    let (w, h) = (frame.w, frame.h);
    if w < 16 || h < 16 || frame.y.len() < w * h {
        return None;
    }
    let (x0, y0, x1, y1) = (bbox.0.min(w), bbox.1.min(h), bbox.2.min(w), bbox.3.min(h));
    let (bw, bh) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
    if bw < 6 || bh < 6 {
        return None;
    }
    let has_uv = frame.uv.len() >= w * (h / 2);
    let sample_yuv = |x: usize, y: usize| -> (u8, u8, u8) {
        let yy = frame.y[y * w + x];
        if has_uv {
            let c = (y / 2) * w + (x / 2) * 2;
            (yy, frame.uv[c], frame.uv[c + 1])
        } else {
            (yy, 128, 128)
        }
    };

    // 1. Sample the 2 px ring immediately outside the tight text box to estimate a candidate plate
    //    color `(py, pcb, pcr)`.
    let mut ring: Vec<(u8, u8, u8)> = Vec::with_capacity((bw + bh) * 4);
    for d in 1..=2usize {
        if y0 >= d {
            let y = y0 - d;
            for x in x0..x1 {
                ring.push(sample_yuv(x, y));
            }
        }
        if y1 + d - 1 < h {
            let y = y1 + d - 1;
            for x in x0..x1 {
                ring.push(sample_yuv(x, y));
            }
        }
        if x0 >= d {
            let x = x0 - d;
            for y in y0..y1 {
                ring.push(sample_yuv(x, y));
            }
        }
        if x1 + d - 1 < w {
            let x = x1 + d - 1;
            for y in y0..y1 {
                ring.push(sample_yuv(x, y));
            }
        }
    }
    if ring.len() < 16 {
        return None;
    }

    let mid = ring.len() / 2;
    let mut ys: Vec<u8> = ring.iter().map(|p| p.0).collect();
    let mut cbs: Vec<u8> = ring.iter().map(|p| p.1).collect();
    let mut crs: Vec<u8> = ring.iter().map(|p| p.2).collect();
    let py = *ys.select_nth_unstable(mid).1;
    let pcb = *cbs.select_nth_unstable(mid).1;
    let pcr = *crs.select_nth_unstable(mid).1;

    const PLATE_TOL_Y: u8 = 24;
    const PLATE_TOL_UV: u8 = 14;
    let dark_plate = py <= 52 && pcb.abs_diff(128) <= 18 && pcr.abs_diff(128) <= 18;
    let is_plate_px = |x: usize, y: usize| -> bool {
        let (yy, cb, cr) = sample_yuv(x, y);
        let color_match = yy.abs_diff(py) <= PLATE_TOL_Y
            && cb.abs_diff(pcb) <= PLATE_TOL_UV
            && cr.abs_diff(pcr) <= PLATE_TOL_UV;
        if color_match {
            return true;
        }
        // Semi-transparent dark box over slightly varying background luma.
        dark_plate && yy <= 64 && cb.abs_diff(128) <= 18 && cr.abs_diff(128) <= 18
    };

    let ring_match = ring
        .iter()
        .filter(|&&(yy, cb, cr)| {
            let cm = yy.abs_diff(py) <= PLATE_TOL_Y
                && cb.abs_diff(pcb) <= PLATE_TOL_UV
                && cr.abs_diff(pcr) <= PLATE_TOL_UV;
            cm || (dark_plate && yy <= 64 && cb.abs_diff(128) <= 18 && cr.abs_diff(128) <= 18)
        })
        .count();
    if ring_match * 100 < ring.len() * 70 {
        return None;
    }

    // 2. March outward independently from each of the 4 sides until the plate share drops off
    //    sharply (< 45%), confirming a bounded rectangular subtitle box rather than a flat wall.
    let max_pad_y = (bh * 7 / 10).clamp(10, ((36.0 * h as f64 / 540.0).round() as usize).max(16));
    let max_pad_x = (bh * 9 / 10).clamp(12, ((48.0 * h as f64 / 540.0).round() as usize).max(20));

    let row_is_plate = |y: usize, rx0: usize, rx1: usize| -> bool {
        let len = rx1.saturating_sub(rx0).max(1);
        let hits = (rx0..rx1).filter(|&x| is_plate_px(x, y)).count();
        hits * 100 >= len * 45
    };
    let col_is_plate = |x: usize, ry0: usize, ry1: usize| -> bool {
        let len = ry1.saturating_sub(ry0).max(1);
        let hits = (ry0..ry1).filter(|&y| is_plate_px(x, y)).count();
        hits * 100 >= len * 45
    };

    let mut top = 0usize;
    let mut top_ended = false;
    while top < max_pad_y && y0 > top {
        let y = y0 - 1 - top;
        if row_is_plate(y, x0, x1) {
            top += 1;
        } else {
            top_ended = true;
            break;
        }
    }

    let mut bottom = 0usize;
    let mut bottom_ended = false;
    while bottom < max_pad_y && y1 + bottom < h {
        let y = y1 + bottom;
        if row_is_plate(y, x0, x1) {
            bottom += 1;
        } else {
            bottom_ended = true;
            break;
        }
    }

    let mut left = 0usize;
    let mut left_ended = false;
    while left < max_pad_x && x0 > left {
        let x = x0 - 1 - left;
        if col_is_plate(x, y0, y1) {
            left += 1;
        } else {
            left_ended = true;
            break;
        }
    }

    let mut right = 0usize;
    let mut right_ended = false;
    while right < max_pad_x && x1 + right < w {
        let x = x1 + right;
        if col_is_plate(x, y0, y1) {
            right += 1;
        } else {
            right_ended = true;
            break;
        }
    }

    let ended_count =
        top_ended as usize + bottom_ended as usize + left_ended as usize + right_ended as usize;
    if ended_count < 2 {
        return None;
    }

    // Clamp any side that merged into a same-color background shadow to its opposite side's pad.
    let fallback_pad = (bh / 4).max(4);
    if !top_ended {
        top = if bottom_ended { bottom } else { fallback_pad };
    }
    if !bottom_ended {
        bottom = if top_ended { top } else { fallback_pad };
    }
    if !left_ended {
        left = if right_ended { right } else { fallback_pad };
    }
    if !right_ended {
        right = if left_ended { left } else { fallback_pad };
    }

    // Only treat it as a plate if at least one side actually extended past the text box.
    if top == 0 && bottom == 0 && left == 0 && right == 0 {
        return None;
    }

    // Add anti-alias safety margin outside the plate's hard edge so border context is pure scene.
    let aa = ((3.0 * h as f64 / 540.0).round() as usize).max(2);
    Some((
        x0.saturating_sub(left + aa),
        y0.saturating_sub(top + aa),
        (x1 + right + aa).min(w),
        (y1 + bottom + aa).min(h),
    ))
}

/// Active `(rect, mask)` for detection `d` at `t`, scaled to `(w, h)`. What to fill for detection `d` at `t`: with a frame, text with no box of its own letter by
/// letter (the scene between the letters is real; a whole box filled was the flat block left on
/// moving shots, Dec 3), otherwise its boxes.
fn detection_mask_at(
    d: &Detection,
    w: usize,
    h: usize,
    t: f64,
    frame: Option<&Frame>,
) -> Option<(Rect, Vec<bool>)> {
    detection_masks_at(d, w, h, t, frame, frame.is_some()).map(|(r, m, g)| (r, g.unwrap_or(m)))
}

/// The box mask, and with `glyphs` (and a frame) the part of it that is really the overlay:
/// letter by letter for text with no box of its own (see [`glyph_mask`]), the whole box
/// otherwise. [`detection_mask_at`] is the second when there's a frame to look at.
fn detection_masks_at(
    d: &Detection,
    w: usize,
    h: usize,
    t: f64,
    frame: Option<&Frame>,
    glyphs: bool,
) -> Option<(Rect, Vec<bool>, Option<Vec<bool>>)> {
    if d.spans.is_empty() {
        if !d.pixels.is_empty() && d.frame == (w, h) {
            let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0usize, 0usize);
            for &idx in &d.pixels {
                let (x, y) = (idx % w, idx / w);
                if y < h {
                    x0 = x0.min(x);
                    y0 = y0.min(y);
                    x1 = x1.max(x + 1);
                    y1 = y1.max(y + 1);
                }
            }
            let r = clamp_even((x0, y0, x1, y1), w, h);
            let (rw, rh) = (r.2.saturating_sub(r.0), r.3.saturating_sub(r.1));
            if rw == 0 || rh == 0 {
                return None;
            }
            let mut m = vec![false; rw * rh];
            for &idx in &d.pixels {
                let (x, y) = (idx % w, idx / w);
                if x >= r.0 && x < r.2 && y >= r.1 && y < r.3 {
                    m[(y - r.1) * rw + (x - r.0)] = true;
                }
            }
            return Some((r, m, None));
        }
        let r = clamp_even(scale_rect(d.bbox, d.frame, (w, h)), w, h);
        let (rw, rh) = (r.2.saturating_sub(r.0), r.3.saturating_sub(r.1));
        return (rw > 0 && rh > 0).then(|| (r, vec![true; rw * rh], None));
    }

    let mut active_boxes: Vec<(Rect, Option<&Frame>)> = Vec::new();
    let mut active: Option<Rect> = None;
    for s in d
        .spans
        .iter()
        .filter(|s| s.start - SPAN_MARGIN <= t && t <= s.end + SPAN_MARGIN)
    {
        let b = scale_rect(s.bbox, d.frame, (w, h));
        let line = b.3.saturating_sub(b.1);
        let pad = (line / 6).min(((8.0 * h as f64 / 540.0).round() as usize).max(2))
            + ((2.0 * h as f64 / 540.0).round() as usize).max(1);
        let mut padded = (
            b.0.saturating_sub(pad),
            b.1.saturating_sub(pad),
            (b.2 + pad).min(w),
            (b.3 + pad).min(h),
        );
        // When a subtitle sits inside an opaque/semi-opaque background box, grow its mask past the
        // outer box edge so the dark plate border isn't left behind or smudged into the fill
        // (a few pixels more than found: a box's edge line or shadow stopped the search short and
        // was left as a thin line, Dec 3 Mac trial).
        let mut boxed = d.manual;
        if let Some(f) = frame.filter(|_| !d.manual) {
            if let Some(plate) = expand_subtitle_plate(f, b) {
                // (3 px at 1080p still left it at 480p, where that came to 2, Dec 4.)
                let m = ((5.0 * h as f64 / 1080.0).round() as usize).max(4);
                boxed = true;
                padded = (
                    padded.0.min(plate.0.saturating_sub(m)),
                    padded.1.min(plate.1.saturating_sub(m)),
                    padded.2.max((plate.2 + m).min(w)),
                    padded.3.max((plate.3 + m).min(h)),
                );
            }
        }
        active_boxes.push((padded, if boxed { None } else { frame }));
        active = Some(match active {
            None => padded,
            Some(a) => (
                a.0.min(padded.0),
                a.1.min(padded.1),
                a.2.max(padded.2),
                a.3.max(padded.3),
            ),
        });
    }
    let r = clamp_even(active?, w, h);
    let (rw, rh) = (r.2.saturating_sub(r.0), r.3.saturating_sub(r.1));
    if rw == 0 || rh == 0 {
        return None;
    }
    let mut censor_overlap = None;
    if let Some((x0, y0, x1, _)) = frame
        .filter(|_| d.manual && r.3 == h)
        .and_then(caption_mask::bottom_censor)
    {
        let (left, right) = (x0.max(r.0), x1.min(r.2));
        // A hand box following most of a censor bar would also repaint a strip of scene
        // around it. Skip that box and let any independently detected text be cleaned.
        if right.saturating_sub(left) * 3 >= (x1 - x0).max(rw) * 2 {
            return None;
        }
        if left < right {
            censor_overlap = Some((left - r.0, y0.max(r.1) - r.1, right - r.0));
        }
    }
    // Fill ONLY the union of individual active span boxes (not empty corners of their bounding
    // rect, so a wide line above a narrow centered line never clips a bottom-left GPS stamp).
    let mut mask = vec![false; rw * rh];
    let mut glyph = glyphs.then(|| vec![false; rw * rh]);
    for (b, glyph_frame) in active_boxes {
        let bx0 = b.0.max(r.0) - r.0;
        let by0 = b.1.max(r.1) - r.1;
        let bx1 = b.2.min(r.2).saturating_sub(r.0);
        let by1 = b.3.min(r.3).saturating_sub(r.1);
        let letters = glyph
            .is_some()
            .then(|| {
                glyph_frame
                    .and_then(|f| glyph_mask(f, (bx0 + r.0, by0 + r.1, bx1 + r.0, by1 + r.1)))
            })
            .flatten();
        let bw = bx1.saturating_sub(bx0);
        for y in by0..by1 {
            let row = y * rw;
            for x in bx0..bx1 {
                mask[row + x] = true;
                if let Some(g) = glyph.as_mut() {
                    if letters
                        .as_ref()
                        .is_none_or(|l| l[(y - by0) * bw + (x - bx0)])
                    {
                        g[row + x] = true;
                    }
                }
            }
        }
    }
    if let Some((left, top, right)) = censor_overlap {
        for bits in std::iter::once(&mut mask).chain(glyph.as_mut()) {
            for y in top..rh {
                bits[y * rw + left..y * rw + right].fill(false);
            }
        }
    }
    Some((r, mask, glyph))
}

/// The pixels of unboxed subtitle text inside `b` (a padded span box) in `f`, grown to take its
/// outline and anti-aliasing: the colours far more common inside the box than in the band
/// around it are the text's. `None` when that isn't clear (text the colour of the scene, a box
/// mostly text or mostly not): the whole box is filled then.
fn glyph_mask(f: &Frame, b: Rect) -> Option<Vec<bool>> {
    let (w, h) = (f.w, f.h);
    let (x0, y0, x1, y1) = (b.0.min(w), b.1.min(h), b.2.min(w), b.3.min(h));
    let (bw, bh) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
    if bw < 8 || bh < 8 || f.uv.len() < w * (h / 2) {
        return None;
    }
    if let Some(outlined) = caption_mask::outlined_glyphs(f, (x0, y0, x1, y1)) {
        return Some(outlined);
    }
    let bin = |x: usize, y: usize| -> usize {
        let c = (y / 2) * w + (x & !1);
        (usize::from(f.y[y * w + x] >> 4) << 6)
            | (usize::from(f.uv[c] >> 5) << 3)
            | usize::from(f.uv[c + 1] >> 5)
    };
    // Inside: every other pixel. Around: a band a box-height tall above and below, and as wide
    // either side, every other pixel.
    let mut inside = vec![0u32; 1024];
    let mut around = vec![0u32; 1024];
    let (mut n_in, mut n_out) = (0u32, 0u32);
    for y in (y0..y1).step_by(2) {
        for x in (x0..x1).step_by(2) {
            inside[bin(x, y)] += 1;
            n_in += 1;
        }
    }
    let (ox0, oy0) = (x0.saturating_sub(bh), y0.saturating_sub(bh));
    let (ox1, oy1) = ((x1 + bh).min(w), (y1 + bh).min(h));
    for y in (oy0..oy1).step_by(2) {
        for x in (ox0..ox1).step_by(2) {
            if (x0..x1).contains(&x) && (y0..y1).contains(&y) {
                continue;
            }
            around[bin(x, y)] += 1;
            n_out += 1;
        }
    }
    if n_in == 0 || n_out < n_in / 2 {
        return None;
    }
    let text: Vec<bool> = (0..1024)
        .map(|i| {
            let pi = inside[i] as f32 / n_in as f32;
            let po = around[i] as f32 / n_out as f32;
            // Subtitle text is bright (white, yellow): a bright colour common in the box is
            // the text's even where the scene has it too (a gold badge beside yellow words).
            let bright = (i >> 6) >= 10;
            (pi > 0.003 && pi > 4.0 * po + 0.002) || (bright && pi > 0.01 && pi > 1.5 * po)
        })
        .collect();
    let mut core = vec![false; bw * bh];
    let mut count = 0usize;
    for y in y0..y1 {
        for x in x0..x1 {
            if text[bin(x, y)] {
                core[(y - y0) * bw + (x - x0)] = true;
                count += 1;
            }
        }
    }
    let share = count as f32 / (bw * bh) as f32;
    if !(0.03..=0.6).contains(&share) {
        return None;
    }
    // An outline up to ~5 px and a soft edge at 1080p.
    let r = ((7.0 * h as f64 / 1080.0).round() as usize).max(3);
    Some(crate::mask::grow(&core, bw, bh, r))
}

/// Put `original` back in `out` inside `rect` wherever `keep_out` (rect-sized) is false,
/// blending over a couple of pixels at its edge.
fn keep_outside(original: &Frame, out: &mut Frame, rect: Rect, keep_out: &[bool]) {
    let (x0, y0, x1, y1) = rect;
    let (rw, rh, w) = (x1 - x0, y1 - y0, out.w);
    if original.w != w || original.h != out.h || keep_out.len() != rw * rh {
        return;
    }
    // Weight of the fill: 1 inside the letters, 0 a couple of pixels out from them.
    let r = 2usize;
    let grown = crate::mask::grow(keep_out, rw, rh, r);
    let mut wgt = vec![0u8; rw * rh];
    for k in 0..rw * rh {
        if keep_out[k] {
            wgt[k] = 255;
        } else if grown[k] {
            wgt[k] = 110;
        }
    }
    let mix = |o: u8, f: u8, a: u8| -> u8 {
        ((u16::from(o) * u16::from(255 - a) + u16::from(f) * u16::from(a) + 127) / 255) as u8
    };
    for y in y0..y1 {
        for x in x0..x1 {
            let a = wgt[(y - y0) * rw + (x - x0)];
            if a < 255 {
                let i = y * w + x;
                out.y[i] = mix(original.y[i], out.y[i], a);
            }
        }
    }
    for cy in y0 / 2..y1 / 2 {
        for cx in (x0..x1).step_by(2) {
            let (ly, lx) = (cy * 2 - y0, cx - x0);
            let a = [
                wgt[ly * rw + lx],
                wgt[ly * rw + (lx + 1).min(rw - 1)],
                wgt[(ly + 1).min(rh - 1) * rw + lx],
                wgt[(ly + 1).min(rh - 1) * rw + (lx + 1).min(rw - 1)],
            ]
            .into_iter()
            .max()
            .unwrap_or(0);
            if a < 255 {
                let c = cy * w + cx;
                out.uv[c] = mix(original.uv[c], out.uv[c], a);
                out.uv[c + 1] = mix(original.uv[c + 1], out.uv[c + 1], a);
            }
        }
    }
}

/// Whether `mask` (rect-sized) is letters rather than boxes: a row with filled runs broken by
/// gaps a box mask never has (a union of whole boxes breaks a row at most once).
fn mask_has_gaps(rect: Rect, mask: &[bool]) -> bool {
    let rw = rect.2.saturating_sub(rect.0);
    if rw == 0 {
        return false;
    }
    mask.chunks(rw)
        .any(|row| row.windows(2).filter(|p| p[0] != p[1]).count() > 4)
}

fn scale_rect(
    b: (usize, usize, usize, usize),
    from: (usize, usize),
    to: (usize, usize),
) -> (usize, usize, usize, usize) {
    if from == to || from.0 == 0 || from.1 == 0 {
        return b;
    }
    let sx = to.0 as f64 / from.0 as f64;
    let sy = to.1 as f64 / from.1 as f64;
    (
        (b.0 as f64 * sx).floor() as usize,
        (b.1 as f64 * sy).floor() as usize,
        (b.2 as f64 * sx).ceil() as usize,
        (b.3 as f64 * sy).ceil() as usize,
    )
}

fn clamp_even(
    (x0, y0, x1, y1): (usize, usize, usize, usize),
    w: usize,
    h: usize,
) -> (usize, usize, usize, usize) {
    let ew = w & !1;
    let eh = h & !1;
    (
        (x0 & !1).min(ew),
        (y0 & !1).min(eh),
        ((x1 + 1) & !1).min(ew),
        ((y1 + 1) & !1).min(eh),
    )
}

fn bell_weights(radius: usize) -> Vec<f32> {
    if radius == 0 {
        return vec![1.0];
    }
    if radius == 2 {
        return vec![0.12, 0.22, 0.32, 0.22, 0.12];
    }
    let sigma = (radius as f32 * 0.65).max(0.75);
    let mut w: Vec<f32> = (-(radius as isize)..=(radius as isize))
        .map(|d| (-(d * d) as f32 / (2.0 * sigma * sigma)).exp())
        .collect();
    let s: f32 = w.iter().sum();
    for v in &mut w {
        *v /= s;
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Kind, RemoveOptions, Span, Time};

    fn frame(w: usize, h: usize, i: i64) -> Frame {
        Frame {
            w,
            h,
            y: vec![120; w * h],
            uv: vec![128; w * h / 2],
            pts: Time {
                value: i,
                scale: 30,
            },
        }
    }

    #[test]
    fn masked_inpaint_fills_only_the_mask_and_keeps_video_range_levels() {
        let (w, h) = (192, 96);
        let model = Arc::new(Inpainter::builtin("a1-lumen").unwrap().unwrap());
        let bbox = (32, 40, 160, 64);
        let d = Detection {
            kind: Kind::Subs,
            id: "subs1".into(),
            hash: "0001".into(),
            text: String::new(),
            bbox,
            frame: (w, h),
            pixels: vec![],
            spans: vec![Span {
                start: 0.0,
                end: 10.0,
                bbox,
            }],
            manual: false,
        };
        let sel = [&d];
        let plan = RemoveOptions::default()
            .method(Method::Inpaint)
            .build_plan(&sel)
            .unwrap();
        let mut p = FramePipeline::new(
            (w, h),
            &[],
            &sel,
            plan,
            SmoothOptions::default(),
            Some(model),
        )
        .unwrap();

        // Flat video-range gray scene with a bright "letter" bar burned in; the mask marks only the bar.
        let bar = |x: usize, y: usize| (48..144).contains(&x) && (48..56).contains(&y);
        let mut outs = Vec::new();
        for i in 0..20 {
            let mut f = frame(w, h, i);
            let mut m = Gray {
                w,
                h,
                px: vec![0; w * h],
            };
            for y in 0..h {
                for x in 0..w {
                    if bar(x, y) {
                        f.y[y * w + x] = 235;
                        m.px[y * w + x] = 255;
                    }
                }
            }
            outs.extend(p.push_masked(f, Some(m)));
        }
        outs.extend(p.flush());
        assert_eq!(outs.len(), 20);
        for o in &outs {
            for y in 0..h {
                for x in 0..w {
                    let v = o.y[y * w + x];
                    if bar(x, y) {
                        // Rebuilt from the flat surround at the same level (range round-trip intact).
                        assert!((v as i32 - 120).abs() <= 8, "bar pixel ({x},{y}) = {v}");
                    } else {
                        // Outside the mask (even inside the detection box) nothing changes.
                        assert_eq!(v, 120, "pixel ({x},{y}) outside the mask changed");
                    }
                }
            }
        }
    }

    #[test]
    fn explicit_inpaint_reuses_a_static_frames_model_fill() {
        let (w, h) = (192, 96);
        let model = Arc::new(Inpainter::builtin("a1-lumen").unwrap().unwrap());
        let bbox = (32, 40, 160, 64);
        let d = Detection {
            kind: Kind::Subs,
            id: "subs1".into(),
            hash: "0001".into(),
            text: String::new(),
            bbox,
            frame: (w, h),
            pixels: vec![],
            spans: vec![Span {
                start: 0.0,
                end: 10.0,
                bbox,
            }],
            manual: false,
        };
        let sel = [&d];
        let plan = RemoveOptions::default()
            .method(Method::Inpaint)
            .build_plan(&sel)
            .unwrap();
        let mut p = FramePipeline::new(
            (w, h),
            &[],
            &sel,
            plan,
            SmoothOptions::default(),
            Some(model),
        )
        .unwrap();

        for i in 0..20 {
            let mut f = frame(w, h, i);
            for y in 48..56 {
                for x in 48..144 {
                    f.y[y * w + x] = 235;
                }
            }
            let _ = p.push(f);
        }
        let _ = p.flush();
        let stats = p.stats();
        // The model makes the flat scene's fill once, then the unchanged ring reuses it;
        // before #62 every one of the 20 frames was a model run.
        assert!(
            stats.inpaint <= 3,
            "static explicit inpaint ran the model {} times",
            stats.inpaint
        );
    }

    #[cfg(all(feature = "gpu", feature = "a1-lumen"))]
    #[test]
    fn batched_gpu_pipeline_matches_cpu_pipeline() {
        let model = Arc::new(Inpainter::builtin("a1-lumen").unwrap().unwrap());
        let Some(gpu) = GpuInpainter::try_standalone(&model).map(Arc::new) else {
            return;
        };
        let (w, h) = (256, 128);
        let bbox = (48, 84, 208, 112);
        let d = Detection {
            kind: Kind::Subs,
            id: "subs1".into(),
            hash: "0002".into(),
            text: String::new(),
            bbox,
            frame: (w, h),
            pixels: vec![],
            spans: vec![Span {
                start: 0.0,
                end: 10.0,
                bbox,
            }],
            manual: false,
        };
        let sel = [&d];
        let plan = RemoveOptions::default()
            .method(Method::Inpaint)
            .build_plan(&sel)
            .unwrap();

        let mut cpu_pipe = FramePipeline::new(
            (w, h),
            &[],
            &sel,
            plan.clone(),
            SmoothOptions::default(),
            Some(Arc::clone(&model)),
        )
        .unwrap();
        let mut gpu_pipe = FramePipeline::new(
            (w, h),
            &[],
            &sel,
            plan,
            SmoothOptions::default(),
            Some(model),
        )
        .unwrap()
        .with_gpu_inpainter(Some(gpu));

        let mut cpu_frames = Vec::new();
        let mut gpu_frames = Vec::new();
        for i in 0..24 {
            let mut f = frame(w, h, i);
            for y in 0..h {
                for x in 0..w {
                    let base = (90 + ((x + y + i as usize * 3) % 40)) as u8;
                    f.y[y * w + x] = if (56..200).contains(&x) && (90..106).contains(&y) {
                        230
                    } else {
                        base
                    };
                }
            }
            if let Some(c) = cpu_pipe.push(f.clone()) {
                cpu_frames.push(c);
            }
            gpu_pipe.push_batched(f, &mut gpu_frames);
        }
        cpu_frames.extend(cpu_pipe.flush());
        gpu_pipe.flush_batched(&mut gpu_frames);

        assert_eq!(cpu_frames.len(), 24);
        assert_eq!(gpu_frames.len(), 24);
        let mut max_y_diff = 0i32;
        let mut max_uv_diff = 0i32;
        for (c, g) in cpu_frames.iter().zip(&gpu_frames) {
            assert_eq!(c.pts.value, g.pts.value);
            for (&cy, &gy) in c.y.iter().zip(&g.y) {
                max_y_diff = max_y_diff.max((cy as i32 - gy as i32).abs());
            }
            for (&cuv, &guv) in c.uv.iter().zip(&g.uv) {
                max_uv_diff = max_uv_diff.max((cuv as i32 - guv as i32).abs());
            }
        }
        assert!(max_y_diff <= 1, "GPU vs CPU Y drift: {max_y_diff}");
        assert!(max_uv_diff <= 1, "GPU vs CPU UV drift: {max_uv_diff}");
    }

    #[test]
    fn expand_subtitle_plate_covers_opaque_black_box_and_skips_flat_wall() {
        // Reproduces #56 item 3: white subtitle text at (140, 390, 500, 414) inside an opaque
        // black background box (128, 380, 512, 424) over a mid-tone room (Y = 110).
        let (w, h) = (640, 480);
        let mut f = frame(w, h, 0);
        f.y.fill(110);
        for y in 380..424 {
            for x in 128..512 {
                f.y[y * w + x] = 18;
            }
        }
        // White letters inside the tight text bbox.
        for y in 394..410 {
            for x in (148..492).step_by(6) {
                f.y[y * w + x] = 235;
            }
        }
        let plate = expand_subtitle_plate(&f, (140, 390, 500, 414))
            .expect("should detect opaque black subtitle plate");
        assert!(
            plate.0 <= 126,
            "left edge should clear black box: {plate:?}"
        );
        assert!(plate.1 <= 378, "top edge should clear black box: {plate:?}");
        assert!(
            plate.2 >= 514,
            "right edge should clear black box: {plate:?}"
        );
        assert!(
            plate.3 >= 426,
            "bottom edge should clear black box: {plate:?}"
        );

        // Over an unbounded flat dark wall (no box edge), plate detection must return None.
        let mut dark_wall = frame(w, h, 0);
        dark_wall.y.fill(20);
        assert!(
            expand_subtitle_plate(&dark_wall, (140, 390, 500, 414)).is_none(),
            "flat unbounded dark wall must not trigger plate expansion"
        );
    }

    #[test]
    fn outlined_caption_in_a_loose_box_leaves_bright_scene_detail() {
        let (w, h) = (384, 216);
        let mut f = frame(w, h, 0);
        // As in czs45 at 1:04, two lines of white and saturated red text cross a dark
        // shirt and reflective objects. The wide OCR box also covers scene highlights.
        for y in 126..182 {
            f.y[y * w + 222..y * w + 274].fill(210);
        }
        let glyphs = [
            (100, 140),
            (116, 140),
            (132, 140),
            (148, 140),
            (124, 166),
            (140, 166),
        ];
        for (i, &(x, y)) in glyphs.iter().enumerate() {
            for row in y - 2..y + 14 {
                f.y[row * w + x - 2..row * w + x + 10].fill(17);
            }
            for row in y..y + 12 {
                f.y[row * w + x..row * w + x + 8].fill(if i < 4 { 66 } else { 230 });
            }
            if i < 4 {
                for row in y / 2..(y + 12) / 2 {
                    for x in (x..x + 8).step_by(2) {
                        f.uv[row * w + x + 1] = 218;
                    }
                }
            }
        }

        let b = (86, 124, 284, 184);
        let mask = glyph_mask(&f, b).expect("outlined caption");
        let marked = |x, y| mask[(y - b.1) * (b.2 - b.0) + x - b.0];
        for (x, y) in glyphs {
            assert!(marked(x + 4, y + 6), "glyph at {x}, {y}");
        }
        assert!(!marked(248, 154), "a scene highlight is not ink");
        assert!(!marked(110, 160), "keep the scene between the lines");
    }

    #[test]
    fn bottom_censor_stays_out_of_a_manual_inpaint_hole() {
        let (w, h) = (384, 216);
        let mut f = frame(w, h, 0);
        // The source censor in czs45 changes position and clips against the bottom of
        // the frame. A hand-drawn box cuts across part of it from above.
        for y in 198..h {
            f.y[y * w + 84..y * w + 250].fill(16);
        }
        let region = crate::CustomRegion {
            bbox: [70., 180., 290., h as f64],
            start: Some(0.),
            end: Some(1.),
            method: Some(Method::Inpaint),
            id: None,
            subs: false,
            track: false,
        };
        let model = Inpainter::builtin("a1-lumen").unwrap().unwrap();
        let d = region.to_detection(1, (w, h));
        assert!(compute_inpaint_geom(&model, &d, w, h, 0., Some(&f), None).is_none());

        let d = crate::CustomRegion {
            bbox: [146., 180., 320., h as f64],
            ..region
        }
        .to_detection(1, (w, h));
        let g = compute_inpaint_geom(&model, &d, w, h, 0., Some(&f), None).expect("inpaint crop");
        let in_hole = |x, y| g.center_hole[(y - g.cy0) * g.cw + x - g.cx0];
        assert!(in_hole(150, 186));
        assert!(in_hole(260, h - 1));
        assert!(!in_hole(150, 198));
        assert!(!in_hole(150, h - 1));

        // The full width black matte is a different overlay.
        f.y[198 * w..].fill(16);
        assert!(caption_mask::bottom_censor(&f).is_none());
    }

    #[test]
    fn subs_expand_option_grows_subtitle_spans_only() {
        let logo = Detection {
            kind: crate::Kind::Logo,
            id: "logo1".into(),
            hash: "aaaa".into(),
            text: "Logo".into(),
            bbox: (20, 20, 100, 60),
            frame: (854, 480),
            pixels: vec![],
            spans: vec![],
            manual: false,
        };
        let subs = Detection {
            kind: crate::Kind::Subs,
            id: "subs1".into(),
            hash: "bbbb".into(),
            text: String::new(),
            bbox: (140, 390, 500, 414),
            frame: (854, 480),
            pixels: vec![],
            spans: vec![crate::Span {
                start: 1.0,
                end: 4.0,
                bbox: (140, 390, 500, 414),
            }],
            manual: false,
        };
        let opts = crate::RemoveOptions {
            subs_expand: 8,
            ..Default::default()
        };
        let (resolved, _) = opts.resolve(&[logo, subs], (854, 480)).unwrap();
        assert_eq!(resolved[0].bbox, (20, 20, 100, 60));
        assert_eq!(resolved[1].bbox, (132, 382, 508, 422));
        assert_eq!(resolved[1].spans[0].bbox, (132, 382, 508, 422));
    }

    #[test]
    fn timed_custom_region_between_samples_never_panics() {
        // Reproduces #57: a 90-minute video's 48 samples (every ~112 s) have zero frames inside
        // a short time-ranged `--add 0.3,0.9,0.6,0.96@40-50` span, while a static logo requires
        // sample frames (`has_samples == true`). Previously panicked in `plate()`.
        let (w, h) = (320, 180);
        let samples: Vec<Frame> = [0i64, 112, 225, 337]
            .into_iter()
            .map(|sec| {
                let mut f = frame(w, h, sec);
                f.pts = crate::Time {
                    value: sec * 1000,
                    scale: 1000,
                };
                f
            })
            .collect();
        let logo = Detection {
            kind: crate::Kind::Logo,
            id: "logo1".into(),
            hash: "aaaa".into(),
            text: "Logo".into(),
            bbox: (16, 16, 80, 48),
            frame: (w, h),
            pixels: (16..48)
                .flat_map(|y| (16..80).map(move |x| y * w + x))
                .collect(),
            spans: vec![],
            manual: false,
        };
        let opts = crate::RemoveOptions {
            method: Method::Auto,
            custom_regions: vec![crate::CustomRegion {
                bbox: [0.3, 0.9, 0.6, 0.96],
                start: Some(40.0),
                end: Some(50.0),
                method: None,
                id: None,
                subs: false,
                track: false,
            }],
            ..Default::default()
        };
        let (resolved, plan) = opts.resolve(&[logo], (w, h)).unwrap();
        let refs: Vec<&Detection> = resolved.iter().collect();
        // Both Auto and explicit Math must construct cleanly without panicking.
        let _pipe = FramePipeline::new(
            (w, h),
            &samples,
            &refs,
            plan,
            SmoothOptions::default(),
            None,
        )
        .expect("Auto pipeline should build cleanly");
        let math_plan = RemovePlan::new(Method::Math, refs.len());
        let _math_pipe = FramePipeline::new(
            (w, h),
            &samples,
            &refs,
            math_plan,
            SmoothOptions::default(),
            None,
        )
        .expect("Math pipeline should build cleanly even with 0 samples inside span");
    }
}
